use super::reflection::{Fake, USAGE};
use super::*;
use LlmUsageStage::{Consolidation, Reflection};
use std::time::{Duration, SystemTime};

fn now() -> i64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

#[test]
fn usage_groups_by_api_result_and_delivery_in_half_open_intervals() {
    let (_dir, sdk) = setup();
    let c = &Cancel::new();
    assert!(!sdk.db.table_exists(None, "model_call").unwrap());
    for (at, stage, model, completed, batch) in [
        (30, "consolidation", "a", true, false),
        (10, "reflection", "z", true, false),
        (10, "reflection", "a", true, true),
        (10, "reflection", "a", true, false),
        (19, "reflection", "a", true, false),
        (10, "reflection", "a", false, false),
        (30, "reflection", "a", true, false),
        (40, "reflection", "a", true, false),
        (9, "reflection", "a", true, false),
        (i64::MAX, "reflection", "a", true, false),
    ] {
        sdk.db.execute(
            "INSERT INTO llm_usage(call_id, stage, model_id, provider_id, started_at, batch, result,
                    failure_reason, outcome, duration_ms, input_tokens, cached_input_tokens, reasoning_output_tokens)
             VALUES (randomblob(16), ?, ?, 'provider', ?, ?, ?, ?, 'rejected', 8, 10, 3, 2)",
            params![stage, model, at, batch, if completed { "completed" } else { "failed" },
                    (!completed).then_some("TIMEOUT")],
        ).unwrap();
    }
    let rows = sdk.llm_usage_by_interval(&[10, 20, 30, 40], c).unwrap();
    assert_eq!(
        rows.iter()
            .map(|r| {
                let s = &r.summary;
                (
                    r.interval,
                    s.stage,
                    s.model_id.as_str(),
                    s.completed,
                    s.batch,
                    s.calls,
                )
            })
            .collect::<Vec<_>>(),
        [
            (0, Reflection, "a", false, false, 1),
            (0, Reflection, "a", true, false, 2),
            (0, Reflection, "a", true, true, 1),
            (0, Reflection, "z", true, false, 1),
            (2, Reflection, "a", true, false, 1),
            (2, Consolidation, "a", true, false, 1),
        ]
    );
    let period = Period {
        from: Some(10),
        to: Some(40),
    };
    let totals = sdk.llm_usage(period, c).unwrap();
    assert_eq!(totals.len(), 5);
    assert_eq!(
        totals[1],
        LlmUsageSummary {
            stage: Reflection,
            model_id: "a".into(),
            completed: true,
            batch: false,
            calls: 3,
            duration_ms: 24,
            input_tokens: 30,
            output_tokens: 0,
            cached_input_tokens: 9,
            reasoning_output_tokens: 6,
        }
    );
    let count = |from, to| {
        sdk.llm_usage(Period { from, to }, c)
            .unwrap()
            .iter()
            .map(|s| s.calls)
            .sum::<u64>()
    };
    assert_eq!(count(None, Some(i64::MIN)), 0);
    assert_eq!(count(None, Some(10)), 1);
    assert_eq!(count(Some(40), None), 2);
    assert_eq!(count(Some(i64::MAX), None), 1);
    assert_eq!(count(None, None), 10);
    sdk.db
        .execute(
            "UPDATE llm_usage SET duration_ms = ?1, output_tokens = ?1",
            [i64::MAX],
        )
        .unwrap();
    let totals = sdk.llm_usage(period, c).unwrap();
    assert_eq!(totals[1].duration_ms, u64::MAX);
    assert_eq!(totals[1].output_tokens, u64::MAX);
}

#[test]
fn usage_rejects_invalid_ranges_and_honors_cancellation_even_without_rows() {
    let (_dir, sdk) = setup();
    let c = &Cancel::new();
    for to in [3, 4] {
        assert!(matches!(
            sdk.llm_usage(
                Period {
                    from: Some(4),
                    to: Some(to)
                },
                c
            ),
            Err(Error::Invalid("period"))
        ));
    }
    let bounds: Vec<_> = (0..=367).collect();
    assert_eq!(MAX_USAGE_INTERVALS, 366);
    for invalid in [&[][..], &[0], &[2, 1], &[0, 1, 1], &bounds] {
        assert!(matches!(
            sdk.llm_usage_by_interval(invalid, c),
            Err(Error::Invalid("bounds"))
        ));
    }
    assert!(
        sdk.llm_usage_by_interval(&bounds[..367], c)
            .unwrap()
            .is_empty()
    );
    c.cancel();
    assert!(matches!(
        sdk.llm_usage(Period::default(), c),
        Err(Error::Memory(memnive_core::Error::Cancelled))
    ));
    assert!(matches!(
        sdk.llm_usage_by_interval(&[1, 2], c),
        Err(Error::Memory(memnive_core::Error::Cancelled))
    ));
}

#[test]
fn usage_records_each_sent_probe_once_and_drops_overflowing_counts() {
    let (_dir, sdk) = setup();
    let c = &Cancel::new();
    sdk.record_utterance(&utterance("alice"), c).unwrap();
    let AcquireReflection::Acquired(lease) = sdk
        .acquire_reflection_lease(u32::MAX, Duration::from_secs(60), c)
        .unwrap()
    else {
        panic!()
    };
    let mut fake = Fake::new(&["discard"]);
    fake.during_generate = Some(Box::new(|| std::thread::sleep(Duration::from_millis(5))));
    fake.replies.borrow_mut().push_front(Err(ApiError {
        kind: ApiErrorKind::HttpStatus(413),
        usage: TokenUsage {
            input_tokens: Some(u64::MAX),
            output_tokens: Some(i64::MAX as u64),
            cached_input_tokens: Some(u64::MAX),
            reasoning_output_tokens: Some(u64::MAX),
        },
    }));
    let before = now();
    let attempt = lease.generate(&fake, std::num::NonZeroU32::MAX, c);
    let after = now();
    std::thread::sleep(Duration::from_millis(5));
    sdk.commit_reflection_attempt(&attempt).unwrap();
    sdk.commit_reflection_attempt(&attempt).unwrap();
    let calls = sdk.list_model_calls().unwrap();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].input_tokens, None);
    assert_eq!(calls[0].output_tokens, Some(i64::MAX as u64));
    assert_eq!(calls[0].cached_input_tokens, None);
    assert_eq!(calls[0].reasoning_output_tokens, None);
    assert_eq!(calls[1].probe.unwrap().original_call_id, calls[0].call_id);
    assert!(calls[0].called_at >= before && calls[1].called_at <= after);
    assert!(calls[0].called_at < calls[1].called_at);
    let mut stmt = sdk.db.prepare("SELECT call_id, provider_id, result, failure_reason, outcome, duration_ms FROM llm_usage ORDER BY row_id").unwrap();
    let mut rows = stmt.query([]).unwrap();
    for (api, reason, outcome) in [
        ("failed", Some("HTTP_ERROR"), "failed"),
        ("completed", None, "rejected"),
    ] {
        let row = rows.next().unwrap().unwrap();
        let id = Uuid::from_slice(row.get_ref(0).unwrap().as_blob().unwrap()).unwrap();
        assert_eq!(id.get_version_num(), 4);
        assert_eq!(row.get::<_, String>(1).unwrap(), "unknown");
        assert_eq!(row.get::<_, String>(2).unwrap(), api);
        assert_eq!(row.get::<_, Option<String>>(3).unwrap().as_deref(), reason);
        assert_eq!(row.get::<_, String>(4).unwrap(), outcome);
        assert!(row.get::<_, i64>(5).unwrap() >= 5);
    }
    let totals = sdk.llm_usage(Period::default(), c).unwrap();
    assert_eq!(totals.len(), 2);
    assert!(!totals[0].completed && totals[1].completed);
    assert_eq!(totals[1].input_tokens, 100);
}

#[test]
fn consolidation_usage_tracks_the_api_even_when_both_outcomes_are_failed() {
    let (_dir, sdk) = setup();
    let c = &Cancel::new();
    super::consolidation::pair(&sdk);
    let fake = Fake::new(&[]);
    fake.replies.borrow_mut().extend([
        Ok(ReflectionReply {
            text: String::new(),
            stop_reason: Some("length".into()),
            usage: USAGE,
        }),
        Err(ApiError {
            kind: ApiErrorKind::InvalidResponse,
            usage: USAGE,
        }),
    ]);
    for _ in 0..2 {
        let run = sdk.run_consolidation_step(&fake, c).unwrap().unwrap();
        assert_eq!(
            run.result,
            ConsolidationResult::Failed(ApiErrorKind::InvalidResponse)
        );
    }
    assert_eq!(
        sdk.db
            .query_row(
                "SELECT failure_reason FROM llm_usage WHERE result = 'failed'",
                [],
                |r| r.get::<_, String>(0)
            )
            .unwrap(),
        "INVALID_RESPONSE"
    );
    let totals = sdk.llm_usage(Period::default(), c).unwrap();
    assert_eq!(totals.len(), 2);
    assert!(!totals[0].completed && totals[1].completed);
    for summary in totals {
        assert_eq!(summary.stage, Consolidation);
        assert_eq!((summary.calls, summary.output_tokens), (1, 12));
    }
}

#[test]
fn stale_billable_api_failure_is_rejected_but_never_completed() {
    let (_dir, sdk) = setup();
    let c = &Cancel::new();
    super::consolidation::pair(&sdk);
    let AcquireConsolidation::Acquired(lease) = sdk
        .acquire_consolidation_lease(u32::MAX, Duration::from_secs(60), c)
        .unwrap()
    else {
        panic!()
    };
    let fake = Fake::new(&[]);
    fake.replies.borrow_mut().push_back(Err(ApiError {
        kind: ApiErrorKind::InvalidResponse,
        usage: USAGE,
    }));
    let attempt = lease.generate(&fake, c);
    sdk.apply_consolidation_reply(lease.material(), r#"{"create":[]}"#)
        .unwrap();
    let run = sdk
        .commit_consolidation_lease(&lease, attempt, "fake")
        .unwrap();
    assert_eq!(
        run.result,
        ConsolidationResult::Rejected(Rejection::StaleMaterial)
    );
    assert!(
        sdk.db
            .prepare(
                "SELECT 1 FROM llm_usage WHERE outcome = 'rejected' AND result = 'failed'
        AND failure_reason = 'INVALID_RESPONSE' AND output_tokens = 12"
            )
            .unwrap()
            .exists([])
            .unwrap()
    );
    assert!(!sdk.llm_usage(Period::default(), c).unwrap()[0].completed);
}

#[test]
fn failed_probe_records_its_own_error_code() {
    let (_dir, sdk) = setup();
    let c = &Cancel::new();
    sdk.record_utterance(&utterance("alice"), c).unwrap();
    let fake = Fake::new(&[]);
    fake.replies
        .borrow_mut()
        .extend([400, 404].map(|status| Err(ApiError::new(ApiErrorKind::HttpStatus(status)))));
    sdk.run_reflection_step(&fake, c).unwrap();
    let mut stmt = sdk
        .db
        .prepare("SELECT failure_reason FROM llm_usage ORDER BY row_id")
        .unwrap();
    let reasons = stmt
        .query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(reasons, ["HTTP_ERROR", "MODEL_UNAVAILABLE"]);
    let totals = sdk.llm_usage(Period::default(), c).unwrap();
    assert_eq!(totals.len(), 1);
    assert_eq!(totals[0].calls, 2);
    assert!(!totals[0].completed);
}
