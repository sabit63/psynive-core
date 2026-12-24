use super::*;
use crate::tests::{create, home_of, record};
use psynive_core::Psynive;
use serde_json::{Value, json};
use std::{cell::Cell, fs, path::Path};

fn models() -> Value {
    // Use a non-secret key. Any attempted persona call fails locally on port zero.
    let generator = json!({
        "enabled": true, "provider": "openai", "model": "test",
        "api_key_env": "CARGO_PKG_NAME", "base_url": "http://127.0.0.1:0",
        "timeout_secs": 1, "input_limit_bytes": 262_144
    });
    json!({
        "reflection": generator, "consolidation": generator,
        "knowledge": {"enabled":true, "model":"gpt-6-luna", "api_key_env":"CARGO_PKG_NAME"},
        "vector": {"enabled":true, "url":"http://127.0.0.1:0", "model":"test", "dimensions":2,
            "max_chars":100, "materials":{"conversation":false, "background":true}}
    })
}

fn configure(dir: &Path, settings: Value) {
    fs::write(dir.join("models.json"), settings.to_string()).unwrap();
}

fn run(dir: &Path, options: &[&str]) -> (Result<()>, String, String) {
    let mut out = Vec::new();
    let mut err = Vec::new();
    let args = ["learn", "run", "--home", home_of(dir), "--persona", "aoi"];
    let result = crate::execute(
        args.into_iter()
            .chain(options.iter().copied())
            .map(String::from),
        &mut out,
        &mut err,
        None,
    );
    (
        result,
        String::from_utf8(out).unwrap(),
        String::from_utf8(err).unwrap(),
    )
}

#[test]
fn run_validates_options_and_rejects_hooks() {
    let root = tempfile::tempdir().unwrap();
    let dir = create(root.path());
    for flag in [
        "--deadline-secs",
        "--wait-in-use",
        "--max-steps",
        "--retry-api",
        "--max-calls-24h",
    ] {
        for value in ["0", "-1", "18446744073709551616", "abc"] {
            assert_eq!(run(&dir, &[flag, value]).0.unwrap_err().to_string(), USAGE);
        }
        assert_eq!(
            run(&dir, &[flag, "1", flag, "2"])
                .0
                .unwrap_err()
                .to_string(),
            USAGE
        );
    }
    for args in [
        vec!["learn", "run"],
        vec![
            "learn",
            "reflection",
            "--persona",
            "aoi",
            "--deadline-secs",
            "1",
        ],
        vec!["learn", "run", "--persona", "aoi", "--partner="],
        vec![
            "learn",
            "run",
            "--persona",
            "aoi",
            "--partner",
            "a",
            "--partner=b",
        ],
    ] {
        assert_eq!(
            crate::tests::execute(args.into_iter().map(String::from))
                .unwrap_err()
                .to_string(),
            USAGE
        );
    }
    let settings = models();
    let generator =
        serde_json::from_value::<psynive_core::GeneratorSettings>(settings["reflection"].clone())
            .unwrap()
            .build(&|_| Some("test".into()))
            .unwrap()
            .unwrap();
    let error = crate::execute(
        ["learn", "run", "--home", home_of(&dir), "--persona", "aoi"]
            .into_iter()
            .map(String::from),
        &mut Vec::new(),
        &mut Vec::new(),
        Some(Hooks::Reflection(&generator, &mut |_| unreachable!())),
    )
    .unwrap_err();
    assert_eq!(error.to_string(), USAGE);
    run(
        &dir,
        &[
            "--deadline-secs",
            "18446744073709551615",
            "--partner=--alice",
            "--wait-in-use",
            "1",
            "--retry-api",
            "1",
            "--max-calls-24h",
            "1",
            "--max-steps",
            "2",
        ],
    )
    .0
    .unwrap();
}

#[test]
fn invalid_partner_fails_before_any_model_call() {
    let root = tempfile::tempdir().unwrap();
    let dir = create(root.path());
    record(&dir, "alice");
    configure(&dir, models());
    for options in [vec!["--partner", "Alice"], vec!["--partner=a/b"]] {
        let (result, out, err) = run(&dir, &options);
        assert_eq!(result.unwrap_err().to_string(), "invalid partner_id");
        assert!(out.is_empty() && err.is_empty());
    }
    assert!(
        Psynive::open(&dir)
            .unwrap()
            .list_model_calls()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn missing_and_disabled_models_skip_discovery_even_when_locked() {
    let root = tempfile::tempdir().unwrap();
    let dir = create(root.path());
    let _owner = Psynive::open(&dir).unwrap();
    for settings in [
        None,
        Some(json!({"reflection":null,"knowledge":{"enabled":false},"vector":{"enabled":false}})),
    ] {
        if let Some(settings) = settings {
            configure(&dir, settings);
        }
        let (result, out, err) = run(&dir, &[]);
        result.unwrap();
        assert_eq!(out.matches("is not configured or is disabled.").count(), 4);
        assert!(err.is_empty());
    }
}

#[test]
fn all_knowledge_precedes_vector_and_explicit_partner_overrides_discovery() {
    let root = tempfile::tempdir().unwrap();
    let dir = create(root.path());
    configure(&dir, models());
    let (result, out, _) = run(&dir, &[]);
    result.unwrap();
    assert!(out.contains("No known partners."));
    let owner = Psynive::open(&dir).unwrap();
    for id in ["zoe", "alice"] {
        owner
            .record_note(id, "note", 1, None, &Cancel::new())
            .unwrap();
    }
    drop(owner);
    let (result, out, err) = run(&dir, &["--max-steps", "2"]);
    result.unwrap();
    assert!(err.is_empty(), "{err}");
    assert_eq!(
        out,
        concat!(
            "reflection idle\nconsolidation idle\n",
            "knowledge partner_id=alice\nknowledge idle\nknowledge partner_id=zoe\nknowledge idle\n",
            "vector partner_id=alice\nvector idle\nvector partner_id=zoe\nvector idle\n"
        )
    );
    let (result, out, _) = run(&dir, &["--partner=--other"]);
    result.unwrap();
    assert_eq!(out.matches("partner_id=--other").count(), 2);
    assert!(!out.contains("alice"));
    assert_eq!(
        run(&dir, &["--partner", "--other"])
            .0
            .unwrap_err()
            .to_string(),
        USAGE
    );
}

#[test]
fn api_failures_count_without_limits_and_other_stages_continue() {
    let root = tempfile::tempdir().unwrap();
    let dir = create(root.path());
    record(&dir, "alice");
    let mut settings = models();
    settings["knowledge"]["model"] = json!("bad");
    configure(&dir, settings);
    let (result, out, err) = run(&dir, &["--partner", "bob"]);
    assert!(
        out.starts_with("reflection failed Connection\nconsolidation idle\n"),
        "{out}"
    );
    assert!(
        out.ends_with("vector partner_id=bob\nvector idle\n"),
        "{out}"
    );
    assert!(
        err.contains("reflection stopped") && err.contains("invalid knowledge model"),
        "{err}"
    );
    assert_eq!(
        result.unwrap_err().to_string(),
        "Learning failed for reflection, knowledge partner_id=bob."
    );
}

#[test]
fn call_limit_is_shared_but_partner_jobs_still_run() {
    let root = tempfile::tempdir().unwrap();
    let dir = create(root.path());
    record(&dir, "alice");
    configure(&dir, models());
    let (result, out, _) = run(&dir, &["--max-calls-24h", "1", "--retry-api", "1"]);
    assert!(result.is_err());
    assert_eq!(
        out.matches("Model calls in the last 24 hours: 1 (limit 1).")
            .count(),
        2,
        "{out}"
    );
    assert!(!out.contains("Waiting"));
    assert!(out.contains("knowledge idle") && out.contains("vector idle"));
    let (result, out, err) = run(&dir, &["--max-calls-24h", "1"]);
    result.unwrap();
    assert!(err.is_empty());
    assert_eq!(out.matches("Model calls in the last 24 hours:").count(), 2);
    assert_eq!(
        Psynive::open(&dir)
            .unwrap()
            .list_model_calls()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn shared_wait_exhaustion_reports_stages_and_discovery_once() {
    let root = tempfile::tempdir().unwrap();
    let dir = create(root.path());
    configure(&dir, models());
    let _owner = Psynive::open(&dir).unwrap();
    let (result, out, err) = run(&dir, &["--wait-in-use", "1"]);
    assert_eq!(out.matches("Folder in use.").count(), 1);
    assert_eq!(err.lines().count(), 3, "{err}");
    assert_eq!(
        result.unwrap_err().to_string(),
        "Learning failed for reflection, consolidation, partner discovery."
    );
}

// Simulate the last fraction of a second without waiting for the system clock.
fn run_until_deadline(dir: &Path) -> (Result<()>, String, String) {
    let target = crate::Target::resolve(Some(home_of(dir).into()), Some("aoi".into())).unwrap();
    let persona = target.open().unwrap();
    let mut out = Vec::new();
    let mut err = Vec::new();
    let limits = Limits {
        wait_in_use: NonZeroU64::new(3),
        retry_api: NonZeroU32::new(1),
        ..Limits::default()
    };
    let remaining = Cell::new(Duration::from_nanos(654_321_000));
    let mut sleep = |duration| {
        assert_eq!(duration, remaining.get());
        remaining.set(Duration::ZERO);
    };
    let time_left = || remaining.get();
    let budget = Budget::new(limits, &time_left, &mut sleep);
    let result = Cycle {
        cancel: &Cancel::new(),
        target: &target,
        persona: &persona,
        max_steps: 1,
        limits,
        budget,
        out: &mut out,
        err: &mut err,
        failures: Vec::new(),
    }
    .run(None);
    assert!(remaining.get().is_zero());
    (
        result,
        String::from_utf8(out).unwrap(),
        String::from_utf8(err).unwrap(),
    )
}

#[test]
fn deadline_stops_discovery_wait_cleanly() {
    let root = tempfile::tempdir().unwrap();
    let dir = create(root.path());
    configure(&dir, json!({"vector":models()["vector"]}));
    let _owner = Psynive::open(&dir).unwrap();
    let (result, out, err) = run_until_deadline(&dir);
    result.unwrap();
    assert!(
        out.ends_with("Folder in use. Waiting 0.7s.\nLearning deadline reached.\n"),
        "{out}"
    );
    assert!(err.is_empty());
}

#[test]
fn deadline_clips_api_backoff_and_preserves_failure_without_another_stage() {
    let root = tempfile::tempdir().unwrap();
    let dir = create(root.path());
    record(&dir, "alice");
    configure(&dir, models());
    let (result, out, err) = run_until_deadline(&dir);
    assert_eq!(
        result.unwrap_err().to_string(),
        "Learning failed for reflection."
    );
    assert_eq!(
        out,
        concat!(
            "reflection failed Connection\n",
            "Waiting 0.7s after transient API failure Connection.\n",
            "Learning deadline reached.\n"
        )
    );
    assert!(
        err.contains(
            "deadline reached after API failure (Connection), partner_id=alice, session_id=session."
        ),
        "{err}"
    );
}

#[test]
fn deadline_before_retry_or_during_call_count_keeps_last_failure() {
    let root = tempfile::tempdir().unwrap();
    let dir = create(root.path());
    let target = crate::Target::resolve(Some(home_of(&dir).into()), Some("aoi".into())).unwrap();
    let persona = target.open().unwrap();
    let limits = Limits {
        retry_api: NonZeroU32::new(1),
        max_calls_24h: NonZeroU32::new(2),
        ..Limits::default()
    };
    for during_count in [false, true] {
        let remaining = Cell::new(Duration::from_secs(5));
        let time_left = || remaining.get();
        let mut sleep = |_| panic!("unexpected sleep");
        let mut budget = Budget::new(limits, &time_left, &mut sleep);
        let mut reads = 0;
        let error = LearningRun {
            cycle: true,
            cancel: &Cancel::new(),
            stage: "consolidation",
            persona: &persona,
            target: &target,
            limits,
            max_steps: 1,
        }
        .run_steps(
            &mut budget,
            &mut Vec::new(),
            |_| {
                if !during_count {
                    remaining.set(Duration::ZERO);
                }
                Ok(LearnStep::Consolidation(ConsolidationRun {
                    usage: Default::default(),
                    result: ConsolidationResult::Failed(ApiErrorKind::Timeout),
                }))
            },
            || {
                reads += 1;
                if reads == 2 {
                    remaining.set(Duration::ZERO);
                }
                0
            },
        )
        .unwrap_err();
        assert_eq!(reads, if during_count { 2 } else { 1 });
        assert!(
            error
                .to_string()
                .contains("deadline reached after API failure (Timeout)"),
            "{error}"
        );
    }
}

#[test]
fn cancellation_during_discovery_aborts_without_summary() {
    struct CancelOnWait(Cancel);
    impl Write for CancelOnWait {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if bytes.starts_with(b"Folder in use") {
                self.0.cancel();
            }
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let root = tempfile::tempdir().unwrap();
    let dir = create(root.path());
    configure(&dir, json!({"vector":models()["vector"]}));
    let _owner = Psynive::open(&dir).unwrap();
    let cancel = Cancel::new();
    let mut err = Vec::new();
    let error = crate::execute_with_cancel(
        [
            "learn",
            "run",
            "--home",
            home_of(&dir),
            "--persona",
            "aoi",
            "--wait-in-use",
            "1",
        ]
        .into_iter()
        .map(String::from),
        &mut CancelOnWait(cancel.clone()),
        &mut err,
        None,
        &cancel,
    )
    .unwrap_err();
    assert_eq!(error.to_string(), cancel.check().unwrap_err().to_string());
    assert!(err.is_empty());
}

#[test]
fn exhausted_persona_lock_stops_the_stage_while_partner_errors_do_not() {
    let root = tempfile::tempdir().unwrap();
    let dir = create(root.path());
    let target = crate::Target::resolve(Some(home_of(&dir).into()), Some("aoi".into())).unwrap();
    let persona = target.open().unwrap();
    let _owner = Psynive::open(&dir).unwrap();
    let error = persona
        .operate(|sdk| sdk.list_partners(&Cancel::new()))
        .unwrap_err();
    assert!(error.is_in_use());
    assert!(stops_partner_stage(&error));
    assert!(stops_partner_stage(&CoreError::CommitInUse));
    assert!(!stops_partner_stage(&CoreError::UnknownPartner));
    assert!(!stops_partner_stage(&CoreError::ForgetChanged));
}

#[test]
fn broken_partner_configuration_is_reported_once_per_stage() {
    let root = tempfile::tempdir().unwrap();
    let dir = create(root.path());
    record(&dir, "alice");
    record(&dir, "bob");
    let mut settings =
        json!({"knowledge":{"enabled":true,"model":"bad"}, "vector":models()["vector"]});
    configure(&dir, settings.clone());
    let (result, out, err) = run(&dir, &[]);
    assert_eq!(
        result.unwrap_err().to_string(),
        "Learning failed for knowledge partner_id=alice."
    );
    assert_eq!(err.matches("invalid knowledge model").count(), 1);
    assert!(!out.contains("knowledge partner_id=bob"), "{out}");
    assert_eq!(out.matches("vector idle").count(), 2, "{out}");

    settings["vector"]["api_key_env"] = json!("PSYNIVE_TEST_NONEXISTENT_CREDENTIAL");
    configure(&dir, settings);
    let (result, out, err) = run(&dir, &[]);
    assert_eq!(
        result.unwrap_err().to_string(),
        "Learning failed for knowledge partner_id=alice, vector partner_id=alice."
    );
    assert_eq!(err.matches("invalid API key").count(), 1);
    assert!(!out.contains("partner_id=bob"), "{out}");
}

#[test]
fn unresolved_knowledge_api_errors_stop_the_stage() {
    let root = tempfile::tempdir().unwrap();
    let target = crate::Target::resolve(
        Some(root.path().to_str().unwrap().into()),
        Some("aoi".into()),
    )
    .unwrap();
    for kind in [
        ApiErrorKind::Authentication,
        ApiErrorKind::Timeout,
        ApiErrorKind::HttpStatus(408),
        ApiErrorKind::HttpStatus(429),
        ApiErrorKind::HttpStatus(503),
        ApiErrorKind::InvalidResponse,
    ] {
        let step = LearnStep::Knowledge(psynive_core::KnowledgeReport {
            outcome: Some(LlmStepOutcome::ApiFailed(kind.into())),
            ..Default::default()
        });
        let result = report(step, "knowledge", &target, &mut Vec::new(), true);
        assert!(
            matches!(result, Err(e) if stops_partner_stage(e.as_ref())),
            "{kind:?}"
        );
    }
}

#[test]
fn vector_api_failure_skips_remaining_partners_but_preserves_standalone_success() {
    let root = tempfile::tempdir().unwrap();
    let dir = create(root.path());
    record(&dir, "alice");
    record(&dir, "bob");
    Psynive::open(&dir)
        .unwrap()
        .record_background(
            &psynive_core::BeliefScope::Global,
            "shared",
            None,
            None,
            &Cancel::new(),
        )
        .unwrap();
    configure(&dir, json!({"vector":models()["vector"]}));
    let (result, out, err) = run(&dir, &[]);
    assert_eq!(
        result.unwrap_err().to_string(),
        "Learning failed for vector partner_id=alice."
    );
    assert!(!out.contains("vector partner_id=bob"), "{out}");
    assert!(err.contains("vector API failure (Connection)"), "{err}");
    crate::tests::execute(
        [
            "learn",
            "vector",
            "--home",
            home_of(&dir),
            "--persona",
            "aoi",
            "--partner",
            "alice",
        ]
        .into_iter()
        .map(String::from),
    )
    .unwrap();
}

#[test]
fn max_steps_bounds_reflection_even_with_multiple_pending_partners() {
    for (flags, expected) in [(vec![], 1), (vec!["--max-steps", "2"], 2)] {
        let root = tempfile::tempdir().unwrap();
        let dir = create(root.path());
        for partner in ["alice", "bob", "carol"] {
            record(&dir, partner);
        }
        let mut settings = models();
        settings["reflection"]["input_limit_bytes"] = json!(1);
        configure(&dir, settings);
        let (result, out, _) = run(&dir, &flags);
        result.unwrap();
        assert_eq!(
            out.matches("reflection input too large").count(),
            expected,
            "{out}"
        );
        assert_eq!(out.matches("knowledge idle").count(), 3);
        assert_eq!(out.matches("vector idle").count(), 3);
    }
}
