use super::*;

fn command(args: impl Iterator<Item = String>) -> Result<()> {
    crate::tests::execute(std::iter::once("learn".to_owned()).chain(args))
}
use crate::tests::{create, record, reflect};
use std::fs;

#[test]
fn idle_reflection_points_to_status_while_traces_remain() {
    let root = tempfile::tempdir().unwrap();
    let dir = create(root.path());
    let target = crate::Target::resolve(
        Some(root.path().to_str().unwrap().into()),
        Some("aoi".into()),
    )
    .unwrap();
    let persona = target.open().unwrap();
    assert_eq!(idle_note(pending_traces(&persona).unwrap(), &target), None);
    record(&dir, "alice");
    for _ in 0..3 {
        reflect(&dir, u32::MAX);
    }
    assert_eq!(
        idle_note(pending_traces(&persona).unwrap(), &target).unwrap(),
        format!(
            "Unreviewed traces: 1. Run psynive-ops reflection status --home {} --persona aoi to see skipped partners.",
            crate::shell_arg(&root.path().display().to_string())
        )
    );
}

#[test]
fn reflection_input_too_large_notes_show_bytes_and_clear_command() {
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("persona with spaces");
    let target =
        crate::Target::resolve(Some(data.to_str().unwrap().into()), Some("aoi".into())).unwrap();
    assert_eq!(
        reflection_input_too_large_note(&target, "alice smith", 1234),
        [
            "reflection input too large for partner 'alice smith': needs 1234 bytes".to_owned(),
            format!(
                "Reflection skips 'alice smith' while reflection.input_limit_bytes in models.json is below 1234. If you reduce the input instead, run psynive-ops reflection clear --home {} --persona aoi --partner 'alice smith' to resume.",
                crate::shell_arg(&data.display().to_string())
            ),
        ]
    );
}

#[test]
fn consolidation_input_too_large_names_the_limit_to_raise() {
    let error = step_error(psynive_core::Error::ConsolidationInputTooLarge {
        required_bytes: 278_430,
        limit_bytes: 262_144,
    });
    assert_eq!(
        error.to_string(),
        "Consolidation input needs 278430 bytes, above consolidation.input_limit_bytes 262144 in models.json. No model was called. Raise the limit or, for an ordinary merge, shorten or clear learning_direction if set."
    );
    assert_eq!(
        step_error(psynive_core::Error::SeedMissing).to_string(),
        psynive_core::Error::SeedMissing.to_string()
    );
}

#[test]
fn missing_persona_fails_before_reading_settings() {
    let root = tempfile::tempdir().unwrap();
    let missing = root.path().join("missing");
    for dir in [missing.as_path(), root.path()] {
        let args = [
            "learn",
            "reflection",
            "--persona",
            "aoi",
            "--home",
            dir.to_str().unwrap(),
        ];
        assert!(crate::tests::execute(args.into_iter().map(String::from)).is_err());
    }
    assert_eq!(root.path().read_dir().unwrap().count(), 0);
}

#[test]
fn unrelated_malformed_section_does_not_stop_vector() {
    let root = tempfile::tempdir().unwrap();
    let dir = create(root.path());
    fs::write(dir.join("models.json"),serde_json::json!({
            "knowledge":{"model":123},
            "vector":{"enabled":true,"url":"http://127.0.0.1:1","model":"test","dimensions":2,"max_chars":5,"materials":{"background":true,"conversation":true}}
        }).to_string()).unwrap();
    let args = [
        "learn",
        "--persona",
        "aoi",
        "--home",
        root.path().to_str().unwrap(),
        "vector",
        "--partner=--alice",
        "--max-steps",
        "2",
    ];
    let mut out = Vec::new();
    crate::execute(
        args.into_iter().map(String::from),
        &mut out,
        &mut Vec::new(),
        None,
    )
    .unwrap();
    assert_eq!(out, b"vector idle\n");
    assert!(dir.join("persona.db").exists());
}

#[test]
fn absent_and_disabled_stages_do_not_even_open_the_store() {
    let root = tempfile::tempdir().unwrap();
    let dir = create(root.path());
    let _owner = psynive_core::Psynive::open(&dir).unwrap();
    let run = || {
        for stage in ["reflection", "consolidation", "knowledge", "vector"] {
            let mut args = vec![
                "learn",
                stage,
                "--persona",
                "aoi",
                "--home",
                root.path().to_str().unwrap(),
            ];
            if matches!(stage, "knowledge" | "vector") {
                args.extend(["--partner", "x"])
            }
            let mut out = Vec::new();
            let mut err = Vec::new();
            crate::execute(args.into_iter().map(String::from), &mut out, &mut err, None).unwrap();
            assert_eq!(
                String::from_utf8(out).unwrap(),
                format!("{stage} is not configured or is disabled.\n")
            );
            assert!(err.is_empty());
        }
    };
    run();
    let generator = serde_json::json!({"enabled":false,"provider":"openai","model":"","api_key_env":"","timeout_secs":0,"input_limit_bytes":0});
    fs::write(dir.join("models.json"),serde_json::json!({
            "reflection":generator,"consolidation":generator,
            "knowledge":{"enabled":false,"model":"unknown"},
            "vector":{"enabled":false,"url":"","model":"","dimensions":0,"max_chars":0,"materials":{"background":true,"conversation":true}}
        }).to_string()).unwrap();
    run();
}

#[test]
fn repeated_options_fail_before_opening_a_persona() {
    let root = tempfile::tempdir().unwrap();
    let data = root.path().to_str().unwrap();
    let other = root.path().join("other");
    let args = [
        "vector",
        "--persona",
        "aoi",
        "--home",
        data,
        "--partner",
        "alice",
        "--max-steps",
        "2",
    ];
    for extra in [
        ["--home", data],
        ["--persona", "aoi"],
        ["--home", other.to_str().unwrap()],
        ["--partner", "alice"],
        ["--partner", "bob"],
        ["--max-steps", "2"],
        ["--max-steps", "3"],
    ] {
        let error = command(args.into_iter().chain(extra).map(String::from)).unwrap_err();
        assert_eq!(error.to_string(), USAGE, "{extra:?}");
    }
}

#[test]
fn max_steps_is_optional_and_must_be_positive() {
    let root = tempfile::tempdir().unwrap();
    create(root.path());
    let args = [
        "reflection",
        "--persona",
        "aoi",
        "--home",
        root.path().to_str().unwrap(),
    ];
    command(args.into_iter().map(String::from)).unwrap();
    for steps in ["2", "0", "-1", "abc"] {
        let result = command(
            args.into_iter()
                .chain(["--max-steps", steps])
                .map(String::from),
        );
        if steps == "2" {
            result.unwrap();
        } else {
            assert_eq!(result.unwrap_err().to_string(), USAGE, "{steps}");
        }
    }
}

#[cfg(unix)]
#[test]
fn printed_recovery_commands_work_for_the_same_home_and_persona() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("Rei's home");
    let dir = create(&path);
    let target =
        crate::Target::resolve(Some(path.to_str().unwrap().into()), Some("aoi".into())).unwrap();
    let persona = target.open().unwrap();
    record(&dir, "--alice");
    reflect(&dir, 1);
    let status = idle_note(pending_traces(&persona).unwrap(), &target).unwrap();
    let clear = reflection_input_too_large_note(&target, "--alice", 1);
    assert!(clear[1].contains("--partner=--alice"));
    for note in [&status, &clear[1]] {
        let start = note.find("psynive-ops").unwrap();
        let command = note[start..].split_once(" to ").unwrap().0;
        crate::tests::execute(crate::tests::shell_words(command).into_iter()).unwrap();
    }
    let status = crate::reflection::command(
        [
            "status",
            "--home",
            path.to_str().unwrap(),
            "--persona",
            "aoi",
        ]
        .into_iter()
        .map(String::from),
    )
    .unwrap();
    assert!(!status.contains("--alice"));
}

#[test]
fn knowledge_warns_about_positional_background_embedding_settings() {
    let root = tempfile::tempdir().unwrap();
    let dir = create(root.path());
    let settings = serde_json::json!({
        "knowledge": {"enabled":true, "model":"gpt-6-luna"},
        "vector": [true, "http://127.0.0.1:1", "test", null, 2, 5, 30, 1, null,
                   {"background":true, "conversation":true}]
    });
    fs::write(dir.join("models.json"), settings.to_string()).unwrap();
    let home = psynive_core::Home::resolve(Some(root.path())).unwrap();
    let learner = Persona::open(&home, "aoi")
        .unwrap()
        .learner(
            Learning::Knowledge {
                partner_id: "alice",
            },
            &|_| Some("fake".into()),
        )
        .unwrap()
        .unwrap();
    assert!(matches!(learner.warning(), Some(CoreError::Json(_))));
}
