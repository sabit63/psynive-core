use super::*;
use crate::tests::{create, record, reflect};
use psynive_core::{ApiErrorKind::*, Psynive};

impl LearningRun<'_> {
    fn run(
        &self,
        out: &mut dyn Write,
        step: impl FnMut(NonZeroU32) -> psynive_core::Result<LearnStep>,
        mut sleep: impl FnMut(Duration),
        now_ms: impl FnMut() -> i64,
    ) -> Result<()> {
        self.run_steps(
            &mut Budget::new(self.limits, &|| Duration::MAX, &mut sleep),
            out,
            step,
            now_ms,
        )
    }
}

struct Fixture {
    cancel: Cancel,
    _home: tempfile::TempDir,
    target: crate::Target,
    persona: Persona,
}

impl Fixture {
    fn new() -> Self {
        let home = tempfile::tempdir().unwrap();
        create(home.path());
        let target = crate::Target::resolve(
            Some(home.path().to_str().unwrap().into()),
            Some("aoi".into()),
        )
        .unwrap();
        let persona = target.open().unwrap();
        Self {
            cancel: Cancel::new(),
            _home: home,
            target,
            persona,
        }
    }

    fn job<'a>(&'a self, stage: &'a str, max_steps: u32, limits: Limits) -> LearningRun<'a> {
        LearningRun {
            cycle: false,
            cancel: &self.cancel,
            stage,
            persona: &self.persona,
            target: &self.target,
            limits,
            max_steps,
        }
    }
}

fn reflection(result: ReflectionResult) -> LearnStep {
    LearnStep::Reflection(ReflectionRun {
        partner_id: "alice".into(),
        session_id: "session-7".into(),
        targets: vec![],
        probe: None,
        usage: Default::default(),
        result,
    })
}

fn consolidation(result: ConsolidationResult) -> LearnStep {
    LearnStep::Consolidation(ConsolidationRun {
        usage: Default::default(),
        result,
    })
}

fn retry(n: u32) -> Limits {
    Limits {
        retry_api: NonZeroU32::new(n),
        ..Limits::default()
    }
}

fn simulate(
    job: LearningRun<'_>,
    steps: impl IntoIterator<Item = LearnStep>,
) -> (Result<()>, String, Vec<u64>) {
    let mut out = Vec::new();
    let mut waits = Vec::new();
    let mut steps = steps.into_iter();
    let result = job.run(
        &mut out,
        |_| Ok(steps.next().expect("unexpected step")),
        |duration| waits.push(duration.as_secs()),
        || panic!("unexpected call count check"),
    );
    assert!(steps.next().is_none());
    (result, String::from_utf8(out).unwrap(), waits)
}

#[test]
#[cfg(unix)]
fn non_utf8_home_omits_commands_and_continues_reflection_until_idle() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

    let mut fixture = Fixture::new();
    record(fixture.persona.dir(), "alice");
    let path = fixture
        .target
        .home
        .dir()
        .join(OsStr::from_bytes(b"bad\xff"));
    fixture.target.home = psynive_core::Home::resolve(Some(&path)).unwrap();
    let (result, out, _) = simulate(
        fixture.job("reflection", 2, Limits::default()),
        [
            reflection(ReflectionResult::InputTooLarge {
                required_bytes: 1234,
            }),
            LearnStep::Idle,
        ],
    );
    result.unwrap();
    assert_eq!(
        out,
        "reflection input too large for partner alice: needs 1234 bytes\nreflection idle\nUnreviewed traces: 1.\n"
    );
}

#[test]
fn default_keeps_going_and_returns_success_even_after_a_final_failure() {
    let fixture = Fixture::new();
    let (result, out, waits) = simulate(
        fixture.job("reflection", 3, Limits::default()),
        [
            reflection(ReflectionResult::Failed(Authentication)),
            reflection(ReflectionResult::NoProposal),
            reflection(ReflectionResult::Failed(Connection)),
        ],
    );
    result.unwrap();
    assert_eq!(
        out,
        "reflection failed Authentication\nreflection no proposal\nreflection failed Connection\n"
    );
    assert!(waits.is_empty());

    let (result, out, waits) = simulate(
        fixture.job("consolidation", 2, Limits::default()),
        [
            consolidation(ConsolidationResult::Failed(Timeout)),
            consolidation(ConsolidationResult::Failed(HttpStatus(503))),
        ],
    );
    result.unwrap();
    assert_eq!(
        out,
        "consolidation failed Timeout\nconsolidation failed HttpStatus(503)\n"
    );
    assert!(waits.is_empty());
}

#[test]
fn transient_failures_back_off_until_the_last_retry() {
    let fixture = Fixture::new();
    let failures = [
        Connection,
        Timeout,
        HttpStatus(408),
        HttpStatus(429),
        HttpStatus(500),
        HttpStatus(599),
        HttpStatus(503),
    ];
    let (result, out, waits) = simulate(
        fixture.job("reflection", 2, retry(6)),
        failures.map(|kind| reflection(ReflectionResult::Failed(kind))),
    );
    assert_eq!(waits, [30, 60, 120, 240, 300, 300]);
    assert_eq!(out.lines().count(), 13);
    assert!(out.starts_with(
        "reflection failed Connection\nWaiting 30s after transient API failure Connection.\n"
    ));
    assert!(out.ends_with("reflection failed HttpStatus(503)\n"));
    assert_eq!(
        result.unwrap_err().to_string(),
        "reflection stopped: API retries exhausted (HttpStatus(503)), partner_id=alice, session_id=session-7."
    );
}

#[test]
fn permanent_failures_stop_immediately() {
    let fixture = Fixture::new();
    for kind in [
        Authentication,
        HttpStatus(200),
        HttpStatus(302),
        HttpStatus(400),
        HttpStatus(499),
        HttpStatus(600),
        InvalidResponse,
        InputLimitMismatch,
        Cancelled,
    ] {
        let (result, out, waits) = simulate(
            fixture.job("consolidation", 3, retry(2)),
            [consolidation(ConsolidationResult::Failed(kind))],
        );
        assert_eq!(out, format!("consolidation failed {kind:?}\n"));
        assert!(waits.is_empty());
        assert_eq!(
            result.unwrap_err().to_string(),
            format!(
                "consolidation stopped: permanent API failure ({kind:?}), partner_id=n/a, session_id=n/a."
            )
        );
    }
}

#[test]
fn non_failed_results_reset_both_retry_count_and_delay_without_spending_steps_on_retries() {
    let fixture = Fixture::new();
    let (result, out, waits) = simulate(
        fixture.job("consolidation", 2, retry(2)),
        [
            consolidation(ConsolidationResult::Failed(Connection)),
            consolidation(ConsolidationResult::Failed(Timeout)),
            consolidation(ConsolidationResult::Invalid("bad".into())),
            consolidation(ConsolidationResult::Failed(HttpStatus(429))),
            consolidation(ConsolidationResult::NoProposal),
        ],
    );
    result.unwrap();
    assert_eq!(waits, [30, 60, 30]);
    assert!(out.ends_with("consolidation no proposal\n"));
}

#[test]
fn without_api_retries_only_the_last_failure_stops_the_run() {
    let fixture = Fixture::new();
    let limits = || Limits {
        wait_in_use: NonZeroU64::new(1),
        ..Limits::default()
    };
    let failed = || reflection(ReflectionResult::Failed(Authentication));
    let (result, _, waits) = simulate(
        fixture.job("reflection", 2, limits()),
        [failed(), reflection(ReflectionResult::NoProposal)],
    );
    result.unwrap();
    assert!(waits.is_empty());
    let (result, out, waits) =
        simulate(fixture.job("reflection", 2, limits()), [failed(), failed()]);
    assert_eq!(out, "reflection failed Authentication\n".repeat(2));
    assert!(waits.is_empty());
    assert_eq!(
        result.unwrap_err().to_string(),
        "reflection stopped: API failure on the last step (Authentication), partner_id=alice, session_id=session-7."
    );
}

#[test]
fn in_use_backoff_is_capped_and_clipped_to_the_remaining_seconds() {
    let fixture = Fixture::new();
    let _owner = Psynive::open(fixture.persona.dir()).unwrap();
    for (stage, seconds) in [("vector", 65), ("knowledge", 0)] {
        let limits = Limits {
            wait_in_use: NonZeroU64::new(seconds),
            ..Limits::default()
        };
        let mut waits = Vec::new();
        let mut out = Vec::new();
        let error = fixture
            .job(stage, 1, limits)
            .run(
                &mut out,
                |_| fixture.persona.operate(|_| Ok(LearnStep::Idle)),
                |d| waits.push(d.as_secs()),
                || unreachable!(),
            )
            .unwrap_err();
        assert!(error.downcast_ref::<CoreError>().unwrap().is_in_use());
        if seconds == 0 {
            assert!(waits.is_empty() && out.is_empty());
        } else {
            assert_eq!(waits, [1, 2, 4, 8, 16, 30, 4]);
            assert_eq!(
                String::from_utf8(out).unwrap(),
                waits
                    .iter()
                    .map(|s| format!("Folder in use. Waiting {s}s.\n"))
                    .collect::<String>()
            );
        }
    }
}

#[test]
fn in_use_wait_is_shared_across_steps_and_the_idle_note() {
    let fixture = Fixture::new();
    let dir = fixture.persona.dir();
    record(dir, "alice");
    let _owner = Psynive::open(dir).unwrap();
    let limits = Limits {
        wait_in_use: NonZeroU64::new(3),
        ..Limits::default()
    };
    let mut steps = [
        Err(fixture.persona.operate(|_| Ok(())).unwrap_err()),
        Ok(reflection(ReflectionResult::NoProposal)),
        Ok(LearnStep::Idle),
    ]
    .into_iter();
    let mut waits = Vec::new();
    let mut out = Vec::new();
    let error = fixture
        .job("reflection", 2, limits)
        .run(
            &mut out,
            |_| steps.next().unwrap(),
            |d| waits.push(d.as_secs()),
            || unreachable!(),
        )
        .unwrap_err();
    assert!(error.downcast_ref::<CoreError>().unwrap().is_in_use());
    assert_eq!(waits, [1, 1, 1]);
    assert_eq!(out, b"Folder in use. Waiting 1s.\nreflection no proposal\nreflection idle\nFolder in use. Waiting 1s.\nFolder in use. Waiting 1s.\n");
}

#[test]
fn call_limit_waits_for_the_store_and_counts_reflections_before_consolidation() {
    let fixture = Fixture::new();
    let dir = fixture.persona.dir();
    record(dir, "alice");
    reflect(dir, u32::MAX);
    let mut owner = Some(Psynive::open(dir).unwrap());
    let called_at = owner.as_ref().unwrap().list_model_calls().unwrap()[0].called_at;
    let limits = Limits {
        max_calls_24h: NonZeroU32::new(1),
        wait_in_use: NonZeroU64::new(1),
        ..Limits::default()
    };
    let job = fixture.job("consolidation", 1, limits);
    let mut out = Vec::new();
    job.run(
        &mut out,
        |_| panic!("call limit was reached"),
        |d| {
            assert_eq!(d, Duration::from_secs(1));
            drop(owner.take().unwrap());
        },
        || called_at + 86_400_000,
    )
    .unwrap();
    assert_eq!(
        out,
        b"Folder in use. Waiting 1s.\nModel calls in the last 24 hours: 1 (limit 1).\n"
    );
    out.clear();
    job.run(
        &mut out,
        |_| Ok(LearnStep::Idle),
        |_| unreachable!(),
        || called_at + 86_400_001,
    )
    .unwrap();
    assert_eq!(out, b"consolidation idle\n");

    out.clear();
    job.run(
        &mut out,
        |_| panic!("clock rollback must not free a call"),
        |_| unreachable!(),
        || called_at - 1,
    )
    .unwrap();
    assert_eq!(out, b"Model calls in the last 24 hours: 1 (limit 1).\n");
}

#[test]
fn call_limit_is_read_again_before_each_step_and_retry() {
    for failed in [false, true] {
        let fixture = Fixture::new();
        let dir = fixture.persona.dir();
        record(dir, "alice");
        let limits = Limits {
            max_calls_24h: NonZeroU32::new(1),
            ..retry(1)
        };
        let mut out = Vec::new();
        let mut waits = Vec::new();
        let mut steps = 0;
        let mut times = 0;
        let result = fixture.job("reflection", 2, limits).run(
            &mut out,
            |_| {
                steps += 1;
                assert_eq!(steps, 1);
                let run = reflect(dir, u32::MAX);
                Ok(if failed {
                    reflection(ReflectionResult::Failed(Timeout))
                } else {
                    LearnStep::Reflection(run)
                })
            },
            |d| waits.push(d.as_secs()),
            || {
                times += 1;
                chrono::Utc::now().timestamp_millis() + 1000
            },
        );
        assert_eq!(times, 2);
        assert!(waits.is_empty());
        assert!(out.ends_with(b"Model calls in the last 24 hours: 1 (limit 1).\n"));
        if failed {
            assert_eq!(
                result.unwrap_err().to_string(),
                "reflection stopped: 24-hour call limit reached after API failure (Timeout), partner_id=alice, session_id=session-7."
            );
        } else {
            result.unwrap();
        }
    }
}

#[test]
fn cli_rejects_invalid_or_repeated_limits_before_opening_a_persona() {
    let home = tempfile::tempdir().unwrap();
    let args = ["--home", home.path().to_str().unwrap(), "--persona", "aoi"];
    let check = |extra: &[&str]| {
        let error = super::command(
            args.into_iter()
                .chain(extra.iter().copied())
                .map(String::from),
            &mut std::io::sink(),
            &mut std::io::sink(),
            None,
            &Cancel::new(),
        )
        .unwrap_err();
        assert_eq!(error.to_string(), USAGE, "{extra:?}");
    };
    for option in ["--wait-in-use", "--retry-api", "--max-calls-24h"] {
        check(&["reflection", option]);
        check(&["reflection", option, "1", option, "2"]);
        for value in ["0", "-1", "1.5", "abc", "18446744073709551616"] {
            check(&["consolidation", option, value]);
        }
        if option != "--wait-in-use" {
            check(&["reflection", option, "4294967296"]);
            for stage in ["knowledge", "vector"] {
                check(&[stage, "--partner", "alice", option, "1"]);
            }
        }
    }
    create(home.path());
    for stage in ["reflection", "consolidation", "vector", "knowledge"] {
        let mut extra = vec![stage, "--wait-in-use", "18446744073709551615"];
        if matches!(stage, "reflection" | "consolidation") {
            extra.extend(["--retry-api", "4294967295", "--max-calls-24h", "1"]);
        } else {
            extra.extend(["--partner", "alice"]);
        }
        super::command(
            args.into_iter().chain(extra).map(String::from),
            &mut std::io::sink(),
            &mut std::io::sink(),
            None,
            &Cancel::new(),
        )
        .unwrap();
    }
}

#[test]
fn call_limit_is_rechecked_if_the_step_finds_the_folder_in_use() {
    let fixture = Fixture::new();
    let dir = fixture.persona.dir();
    record(dir, "alice");
    let limits = Limits {
        max_calls_24h: NonZeroU32::new(1),
        wait_in_use: NonZeroU64::new(1),
        ..Limits::default()
    };
    let mut out = Vec::new();
    fixture
        .job("reflection", 1, limits)
        .run(
            &mut out,
            |_| {
                let _owner = Psynive::open(dir).unwrap();
                fixture.persona.operate(|_| Ok(LearnStep::Idle))
            },
            |d| {
                assert_eq!(d, Duration::from_secs(1));
                reflect(dir, u32::MAX);
            },
            || chrono::Utc::now().timestamp_millis() + 1000,
        )
        .unwrap();
    assert_eq!(
        out,
        b"Folder in use. Waiting 1s.\nModel calls in the last 24 hours: 1 (limit 1).\n"
    );
}

#[test]
fn cli_runs_configured_reflection_and_reports_the_failed_session() {
    let fixture = Fixture::new();
    let dir = fixture.persona.dir();
    record(dir, "alice");
    // Port zero cannot have a listening service. Use a non-secret Cargo variable as the key.
    let models = serde_json::json!({
        "reflection": {
            "enabled": true, "provider": "openai", "model": "test",
            "api_key_env": "CARGO_PKG_NAME", "base_url": "http://127.0.0.1:0",
            "timeout_secs": 1, "input_limit_bytes": 262_144
        }
    });
    std::fs::write(dir.join("models.json"), models.to_string()).unwrap();
    let mut out = Vec::new();
    let error = super::command(
        [
            "reflection",
            "--home",
            crate::tests::home_of(dir),
            "--persona",
            "aoi",
            "--wait-in-use",
            "1",
        ]
        .into_iter()
        .map(String::from),
        &mut out,
        &mut std::io::sink(),
        None,
        &Cancel::new(),
    )
    .unwrap_err();
    assert_eq!(out, b"reflection failed Connection\n");
    assert_eq!(
        error.to_string(),
        "reflection stopped: API failure on the last step (Connection), partner_id=alice, session_id=session."
    );
    assert_eq!(
        fixture
            .persona
            .operate(Psynive::list_model_calls)
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn call_limit_after_a_step_without_api_retries_uses_only_the_latest_result() {
    for recovered in [false, true] {
        let fixture = Fixture::new();
        let dir = fixture.persona.dir();
        record(dir, "alice");
        let limits = Limits {
            max_calls_24h: NonZeroU32::new(if recovered { 2 } else { 1 }),
            ..Limits::default()
        };
        let mut out = Vec::new();
        let mut steps = 0;
        let result = fixture.job("reflection", 3, limits).run(
            &mut out,
            |_| {
                steps += 1;
                let run = reflect(dir, u32::MAX);
                Ok(if steps == 1 {
                    reflection(ReflectionResult::Failed(Connection))
                } else {
                    LearnStep::Reflection(run)
                })
            },
            |_| unreachable!(),
            || chrono::Utc::now().timestamp_millis(),
        );
        if recovered {
            result.unwrap();
            assert!(out.ends_with(b"Model calls in the last 24 hours: 2 (limit 2).\n"));
        } else {
            assert_eq!(
                result.unwrap_err().to_string(),
                "reflection stopped: 24-hour call limit reached after API failure (Connection), partner_id=alice, session_id=session-7."
            );
            assert!(out.ends_with(b"Model calls in the last 24 hours: 1 (limit 1).\n"));
        }
    }
}

#[test]
fn retry_checks_the_limit_after_lock_contention_and_again_after_api_wait() {
    let fixture = Fixture::new();
    let dir = fixture.persona.dir();
    record(dir, "alice");
    let limits = Limits {
        wait_in_use: NonZeroU64::new(1),
        max_calls_24h: NonZeroU32::new(1),
        ..retry(1)
    };
    let owner = std::cell::Cell::new(None);
    let mut out = Vec::new();
    let mut waits = Vec::new();
    let error = fixture
        .job("reflection", 1, limits)
        .run(
            &mut out,
            |_| {
                owner.set(Some(Psynive::open(dir).unwrap()));
                Ok(reflection(ReflectionResult::Failed(Timeout)))
            },
            |d| {
                waits.push(d.as_secs());
                match d.as_secs() {
                    1 => drop(owner.take().unwrap()),
                    30 => {
                        reflect(dir, u32::MAX);
                    }
                    _ => unreachable!(),
                }
            },
            || chrono::Utc::now().timestamp_millis(),
        )
        .unwrap_err();
    assert_eq!(waits, [1, 30]);
    assert_eq!(out, b"reflection failed Timeout\nFolder in use. Waiting 1s.\nWaiting 30s after transient API failure Timeout.\nModel calls in the last 24 hours: 1 (limit 1).\n");
    assert_eq!(
        error.to_string(),
        "reflection stopped: 24-hour call limit reached after API failure (Timeout), partner_id=alice, session_id=session-7."
    );
}

#[test]
fn in_use_on_an_api_retry_does_not_consume_a_step_or_retry() {
    let fixture = Fixture::new();
    let dir = fixture.persona.dir();
    let limits = Limits {
        wait_in_use: NonZeroU64::new(1),
        max_calls_24h: NonZeroU32::new(2),
        ..retry(1)
    };
    let mut steps = 0;
    let mut waits = Vec::new();
    let mut out = Vec::new();
    fixture
        .job("reflection", 1, limits)
        .run(
            &mut out,
            |_| {
                steps += 1;
                match steps {
                    1 => Ok(reflection(ReflectionResult::Failed(Connection))),
                    2 => {
                        let _owner = Psynive::open(dir).unwrap();
                        fixture.persona.operate(|_| Ok(LearnStep::Idle))
                    }
                    3 => Ok(reflection(ReflectionResult::NoProposal)),
                    _ => unreachable!(),
                }
            },
            |d| waits.push(d.as_secs()),
            || chrono::Utc::now().timestamp_millis(),
        )
        .unwrap();
    assert_eq!(waits, [30, 1]);
    assert_eq!(out, b"reflection failed Connection\nWaiting 30s after transient API failure Connection.\nFolder in use. Waiting 1s.\nreflection no proposal\n");
}

#[test]
fn leased_stops_immediately_and_preserves_a_previous_api_failure() {
    let fixture = Fixture::new();
    let leased = || LearnStep::Leased {
        kind: psynive_core::ModelCallKind::Reflection,
        expires_at: 123,
    };
    let (result, out, waits) = simulate(
        fixture.job("consolidation", 3, Limits::default()),
        [leased()],
    );
    result.unwrap();
    assert_eq!(
        out,
        "consolidation leased by reflection until 1970-01-01T00:00:00.123Z\n"
    );
    assert!(waits.is_empty());

    let (result, out, waits) = simulate(
        fixture.job("reflection", 3, retry(1)),
        [reflection(ReflectionResult::Failed(Timeout)), leased()],
    );
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("leased after API failure")
    );
    assert_eq!(
        out,
        "reflection failed Timeout\nWaiting 30s after transient API failure Timeout.\nreflection leased by reflection until 1970-01-01T00:00:00.123Z\n"
    );
    assert_eq!(waits, [30]);
}

#[test]
fn default_limits_allow_leased_after_failure_and_show_unrepresentable_expiry() {
    let fixture = Fixture::new();
    let (result, out, waits) = simulate(
        fixture.job("reflection", 3, Limits::default()),
        [
            reflection(ReflectionResult::Failed(Timeout)),
            LearnStep::Leased {
                kind: psynive_core::ModelCallKind::Consolidation,
                expires_at: i64::MAX,
            },
        ],
    );
    result.unwrap();
    assert_eq!(
        out,
        format!(
            "reflection failed Timeout\nreflection leased by consolidation until {}\n",
            i64::MAX
        )
    );
    assert!(waits.is_empty());
}

#[test]
fn without_probe_only_lease_loss_adds_a_reason_to_rejection_lines() {
    let fixture = Fixture::new();
    for stage in ["reflection", "consolidation"] {
        let steps = [Rejection::LeaseLost, Rejection::StaleMaterial].map(|reason| {
            if stage == "reflection" {
                reflection(ReflectionResult::Rejected(reason))
            } else {
                consolidation(ConsolidationResult::Rejected(reason))
            }
        });
        let (result, out, _) = simulate(fixture.job(stage, 2, Limits::default()), steps);
        result.unwrap();
        assert_eq!(
            out,
            format!("{stage} rejected (lease lost)\n{stage} rejected\n")
        );
    }
}

#[test]
fn conflicts_after_a_successful_probe_report_both_calls_and_continue() {
    let fixture = Fixture::new();
    for (reason, change) in [
        (
            Rejection::StaleVersion {
                expected: 1,
                actual: 2,
            },
            "version changed",
        ),
        (Rejection::StaleMaterial, "input changed"),
        (Rejection::LeaseLost, "lease lost"),
    ] {
        for limits in [Limits::default(), retry(1)] {
            let LearnStep::Reflection(mut run) = reflection(ReflectionResult::Rejected(reason))
            else {
                panic!()
            };
            run.probe = Some(Box::new(ProbeOutcome::Responded(Default::default())));
            let (result, out, waits) = simulate(
                fixture.job("reflection", 2, limits),
                [
                    LearnStep::Reflection(run),
                    reflection(ReflectionResult::NoProposal),
                ],
            );
            result.unwrap();
            assert!(waits.is_empty());
            assert_eq!(
                out,
                format!(
                    "reflection rejected ({change} during probe), partner_id=alice, session_id=session-7, calls=2\nreflection no proposal\n"
                )
            );
        }
    }
}

#[test]
fn cancellation_interrupts_api_backoff_before_another_attempt() {
    let fixture = Fixture::new();
    let mut out = Vec::new();
    let mut attempts = 0;
    let error = fixture
        .job("reflection", 1, retry(1))
        .run(
            &mut out,
            |_| {
                attempts += 1;
                Ok(reflection(ReflectionResult::Failed(Timeout)))
            },
            |duration| {
                assert_eq!(duration, Duration::from_secs(30));
                let cancel = fixture.cancel.clone();
                let interrupt = std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(75));
                    cancel.cancel();
                });
                let start = Instant::now();
                sleep_until_cancelled(duration, &fixture.cancel);
                assert!(start.elapsed() < Duration::from_secs(5));
                interrupt.join().unwrap();
            },
            || unreachable!(),
        )
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        fixture.cancel.check().unwrap_err().to_string()
    );
    assert_eq!(attempts, 1);
    assert!(out.ends_with(b"Waiting 30s after transient API failure Timeout.\n"));
}

#[test]
fn cancellation_stops_the_folder_wait_before_reopening() {
    let fixture = Fixture::new();
    let _owner = Psynive::open(fixture.persona.dir()).unwrap();
    let limits = Limits {
        wait_in_use: NonZeroU64::new(10),
        ..Limits::default()
    };
    let mut out = Vec::new();
    let error = fixture
        .job("vector", 1, limits)
        .run(
            &mut out,
            |_| fixture.persona.operate(|_| Ok(LearnStep::Idle)),
            |_| fixture.cancel.cancel(),
            || unreachable!(),
        )
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        fixture.cancel.check().unwrap_err().to_string()
    );
    assert_eq!(out, b"Folder in use. Waiting 1s.\n");
}

#[test]
fn idle_reports_pending_traces_and_preserves_api_failure_only_with_limits() {
    let fixture = Fixture::new();
    record(fixture.persona.dir(), "alice");
    let steps = || {
        [
            reflection(ReflectionResult::Failed(Timeout)),
            LearnStep::Idle,
        ]
    };
    let (result, out, waits) = simulate(fixture.job("reflection", 2, retry(1)), steps());
    assert_eq!(waits, [30]);
    assert!(
        out.contains("reflection idle\nUnreviewed traces: 1."),
        "{out}"
    );
    assert_eq!(
        result.unwrap_err().to_string(),
        "reflection stopped: idle after API failure (Timeout), partner_id=alice, session_id=session-7."
    );
    let (result, _, waits) = simulate(fixture.job("reflection", 2, Limits::default()), steps());
    result.unwrap();
    assert!(waits.is_empty());
}

#[test]
fn injected_generator_can_cancel_the_callers_learning_loop() {
    use psynive_core::{ApiError, ReflectionReply, ReflectionRequest};

    struct Interrupt;
    impl ReflectionGenerator for Interrupt {
        fn model_id(&self) -> &str {
            "test"
        }

        fn input_limit_bytes(&self) -> u32 {
            u32::MAX
        }

        fn generate(
            &self,
            _: &ReflectionRequest,
            cancel: &Cancel,
        ) -> std::result::Result<ReflectionReply, ApiError> {
            cancel.cancel();
            Err(Cancelled.into())
        }
    }

    let fixture = Fixture::new();
    let dir = fixture.persona.dir();
    record(dir, "alice");
    let mut observed = 0;
    let error = crate::execute_with_cancel(
        [
            "learn",
            "reflection",
            "--home",
            crate::tests::home_of(dir),
            "--persona",
            "aoi",
            "--max-steps",
            "2",
        ]
        .into_iter()
        .map(String::from),
        &mut std::io::sink(),
        &mut std::io::sink(),
        Some(Hooks::Reflection(&Interrupt, &mut |run| {
            observed += 1;
            assert_eq!(run.result, ReflectionResult::Failed(Cancelled));
            Ok(ControlFlow::Continue(()))
        })),
        &fixture.cancel,
    )
    .unwrap_err();
    assert_eq!(observed, 1);
    assert_eq!(
        error.to_string(),
        fixture.cancel.check().unwrap_err().to_string()
    );
}

#[test]
fn confirmed_rejection_continues_without_retry_or_failure() {
    let fixture = Fixture::new();
    for limits in [Limits::default(), retry(2)] {
        let (result, out, waits) = simulate(
            fixture.job("reflection", 2, limits),
            [
                reflection(ReflectionResult::InputRejected(413)),
                reflection(ReflectionResult::NoProposal),
            ],
        );
        result.unwrap();
        assert!(waits.is_empty());
        assert!(out.contains("HTTP 413"));
        assert!(out.contains("partner_id=alice, session_id=session-7, calls=2"));
        assert!(out.contains("psynive-ops reflection clear"));
        assert!(out.ends_with("reflection no proposal\n"));
    }
}

#[test]
fn last_available_call_cannot_probe_and_reports_both_limits_and_failure() {
    let fixture = Fixture::new();
    for mut limits in [Limits::default(), retry(1)] {
        limits.max_calls_24h = NonZeroU32::new(1);
        let mut out = Vec::new();
        let error = fixture
            .job("reflection", 2, limits)
            .run(
                &mut out,
                |budget| {
                    assert_eq!(budget.get(), 1);
                    let LearnStep::Reflection(mut run) =
                        reflection(ReflectionResult::Failed(HttpStatus(422)))
                    else {
                        panic!()
                    };
                    run.probe = Some(Box::new(ProbeOutcome::BudgetExhausted));
                    Ok(LearnStep::Reflection(run))
                },
                |_| panic!(),
                || 0,
            )
            .unwrap_err();
        assert!(error.to_string().contains("HttpStatus(422)"));
        let out = String::from_utf8(out).unwrap();
        assert!(out.contains("probe skipped"));
        assert!(out.ends_with("24-hour call limit leaves no call for the probe (limit 1).\n"));
        assert!(!out.contains("Model calls in the last 24 hours"));
    }
}

#[test]
fn transient_probe_failure_keeps_the_original_permanent_http_failure() {
    let fixture = Fixture::new();
    let failed = || {
        let LearnStep::Reflection(mut run) = reflection(ReflectionResult::Failed(HttpStatus(400)))
        else {
            panic!()
        };
        run.probe = Some(Box::new(ProbeOutcome::Failed(psynive_core::ApiError::new(
            Timeout,
        ))));
        LearnStep::Reflection(run)
    };
    let (result, out, waits) = simulate(fixture.job("reflection", 3, retry(2)), [failed()]);
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("permanent API failure (HttpStatus(400))")
    );
    assert!(out.contains("probe failed Timeout, calls=2"));
    assert!(waits.is_empty());
    let (result, _, waits) = simulate(
        fixture.job("reflection", 2, Limits::default()),
        [failed(), failed()],
    );
    result.unwrap();
    assert!(waits.is_empty());
}
