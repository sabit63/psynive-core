use super::*;

fn invalid(sdk: &Psynive, n: usize) {
    let fake = Fake::new(&vec!["{"; n]);
    for _ in 0..n {
        assert!(matches!(fake.run(sdk).result, ReflectionResult::Invalid(_)));
    }
}

#[test]
fn three_invalid_replies_stop_generation() {
    let (_dir, sdk) = setup();
    record(&sdk, "alice", "one", 1);
    invalid(&sdk, 3);
    assert_eq!(
        sdk.run_reflection_step(&Fake::new(&[]), &Cancel::new())
            .unwrap(),
        None
    );
    assert!(sdk.list_traces("alice").unwrap()[0].reviewed_at.is_none());
}

fn counts(sdk: &Psynive) -> Vec<(String, u32)> {
    sdk.reflection_status()
        .unwrap()
        .failures
        .into_iter()
        .map(|f| (f.partner_id, f.failures))
        .collect()
}

#[test]
fn skips_later_sessions_of_blocked_partner() {
    let (_dir, sdk) = setup();
    record(&sdk, "alice", "one", 1);
    record(&sdk, "alice", "two", 2);
    record(&sdk, "bob", "three", 3);
    invalid(&sdk, 3);
    assert_eq!(Fake::new(&[EMPTY]).run(&sdk).partner_id, "bob");
    assert!(
        sdk.list_traces("alice")
            .unwrap()
            .iter()
            .all(|t| t.reviewed_at.is_none())
    );
}

#[test]
fn counts_rolled_back_rejection_but_not_stale_version() {
    let (_dir, sdk) = setup();
    let sdk = std::rc::Rc::new(sdk);
    record(&sdk, "alice", "one", 1);
    let other = record(&sdk, "bob", "two", 2);
    let mut bad = create("m1");
    bad["evidence"] = json!([
        {"message":"m1", "stance": "support"},
        {"message":"m1", "stance": "support"}
    ]);
    let reply = json!({"beliefs":[create("m1"),bad],"values":[],"archive":[],"links":[]});
    let before = sdk.list_beliefs("alice").unwrap();
    assert_eq!(
        Fake::new(&[&reply.to_string()]).run(&sdk).result,
        ReflectionResult::Rejected(Rejection::DuplicateLink)
    );
    assert_eq!(sdk.list_beliefs("alice").unwrap(), before);
    assert!(sdk.list_evolution_events().unwrap().is_empty());
    assert_eq!(counts(&sdk), [("alice".into(), 1)]);
    let mut fake = Fake::new(&[EMPTY]);
    let handle = sdk.clone();
    fake.during_generate = Some(Box::new(move || {
        apply(&handle, &[TraceId(other)], vec![]);
    }));
    assert!(matches!(
        fake.run(&sdk).result,
        ReflectionResult::Rejected(Rejection::StaleVersion { .. })
    ));
    assert_eq!(counts(&sdk), [("alice".into(), 1)]);
}

#[test]
fn invalid_response_counts_only_with_reported_output_tokens() {
    let (_dir, sdk) = setup();
    record(&sdk, "alice", "one", 1);
    record(&sdk, "bob", "two", 2);
    let fake = Fake::new(&[]);
    let fail = |output_tokens| {
        let usage = TokenUsage {
            output_tokens,
            ..USAGE
        };
        fake.replies.borrow_mut().push_back(Err(ApiError {
            kind: ApiErrorKind::InvalidResponse,
            usage,
        }));
        let run = sdk
            .run_reflection_step(&fake, &Cancel::new())
            .unwrap()
            .unwrap();
        assert_eq!(run.partner_id, "alice");
        assert_eq!(
            run.result,
            ReflectionResult::Failed(ApiErrorKind::InvalidResponse)
        );
        assert_eq!(run.usage, usage);
    };
    fail(None);
    assert!(counts(&sdk).is_empty());
    for n in 1..=REFLECTION_FAILURE_LIMIT {
        fail(Some(12));
        assert_eq!(counts(&sdk), [("alice".into(), n)]);
    }
    assert_eq!(Fake::new(&[EMPTY]).run(&sdk).partner_id, "bob");
}

#[test]
fn truncated_reflection_json_counts_as_invalid() {
    let (_dir, sdk) = setup();
    record(&sdk, "alice", "one", 1);
    let fake = Fake::new(&[]);
    fake.replies.borrow_mut().push_back(Ok(ReflectionReply {
        text: "{".into(),
        stop_reason: Some("max_tokens".into()),
        usage: USAGE,
    }));
    assert!(matches!(
        fake.run(&sdk).result,
        ReflectionResult::Invalid(_)
    ));
    assert_eq!(counts(&sdk), [("alice".into(), 1)]);
}

#[test]
fn sender_errors_keep_retrying() {
    let (_dir, sdk) = setup();
    let id = record(&sdk, "alice", "one", 1);
    invalid(&sdk, 1);
    let fake = Fake::new(&[]);
    let cancelled = Cancel::new();
    cancelled.cancel();
    assert!(sdk.run_reflection_step(&fake, &cancelled).is_err());
    for kind in [
        ApiErrorKind::Timeout,
        ApiErrorKind::Timeout,
        ApiErrorKind::Timeout,
        ApiErrorKind::Timeout,
        ApiErrorKind::Cancelled,
    ] {
        fake.replies
            .borrow_mut()
            .push_back(Err(ApiError { kind, usage: USAGE }));
        let run = fake.run(&sdk);
        assert_eq!(run.targets, [TraceId(id)]);
        assert_eq!(run.result, ReflectionResult::Failed(kind));
    }
    assert_eq!(counts(&sdk), [("alice".into(), 1)]);
}

fn oversized(sdk: &Psynive, limit: u32) -> usize {
    let mut fake = Fake::new(&[]);
    fake.limit = limit;
    let run = sdk
        .run_reflection_step(&fake, &Cancel::new())
        .unwrap()
        .unwrap();
    let ReflectionResult::InputTooLarge { required_bytes } = run.result else {
        panic!("expected oversized input")
    };
    assert!(counts(sdk).is_empty());
    required_bytes
}

#[test]
fn oversized_input_is_reported_without_counting_failure() {
    let (_dir, sdk) = setup();
    record(&sdk, "alice", "one", 1);
    let required = oversized(&sdk, 1);
    assert_eq!(
        sdk.reflection_status().unwrap().too_large[0].required_bytes,
        required
    );
}

#[test]
fn applied_and_empty_proposals_reset_failures() {
    let (_dir, sdk) = setup();
    record(&sdk, "alice", "one", 1);
    record(&sdk, "alice", "two", 2);
    invalid(&sdk, 2);
    assert!(matches!(
        Fake::new(&[&proposal("m1")]).run(&sdk).result,
        ReflectionResult::Applied { .. }
    ));
    assert!(counts(&sdk).is_empty());
    invalid(&sdk, 2);
    let run = Fake::new(&[EMPTY]).run(&sdk);
    assert_eq!(run.session_id, "two");
    assert_eq!(run.result, ReflectionResult::NoProposal);
    assert!(counts(&sdk).is_empty());
}

#[test]
fn status_includes_blocked_and_retryable_partners() {
    let (dir, sdk) = setup();
    record(&sdk, "alice", "done", 0);
    Fake::new(&[EMPTY]).run(&sdk);
    record(&sdk, "bob", "one", 1);
    record(&sdk, "bob", "one", 2);
    record(&sdk, "alice", "two", 3);
    invalid(&sdk, 4);
    drop(sdk);
    let sdk = Psynive::open(dir.path()).unwrap();
    assert_eq!(sdk.reflection_status().unwrap().pending_traces, 3);
    assert_eq!(counts(&sdk), [("alice".into(), 1), ("bob".into(), 3)]);
}

#[test]
fn clear_only_selected_partner() {
    let (_dir, sdk) = setup();
    record(&sdk, "alice", "one", 1);
    record(&sdk, "bob", "two", 2);
    invalid(&sdk, 6);
    assert!(sdk.clear_reflection_failures("alice").unwrap());
    assert!(!sdk.clear_reflection_failures("alice").unwrap());
    assert_eq!(Fake::new(&[EMPTY]).run(&sdk).partner_id, "alice");
    assert_eq!(counts(&sdk), [("bob".into(), 3)]);
}

#[test]
fn failures_preserve_prepared_proposal() {
    let (_dir, sdk) = setup();
    let id = record(&sdk, "alice", "one", 1);
    let prepared = Proposal {
        id: ProposalId::new(),
        base_version: sdk.state_version().unwrap(),
        reviewed_trace_ids: vec![TraceId(id)],
        read_inputs: Vec::new(),
        operations: vec![],
    };
    invalid(&sdk, 3);
    assert_eq!(sdk.state_version().unwrap(), prepared.base_version);
    assert!(sdk.list_evolution_events().unwrap().is_empty());
    assert!(matches!(
        sdk.apply_proposal(&prepared).unwrap(),
        ApplyOutcome::Applied { .. }
    ));
    assert!(counts(&sdk).is_empty());
}

#[test]
fn forgetting_large_message_retries_remainder() {
    let (_dir, sdk) = setup();
    let large = sdk
        .record_utterance(
            &UtteranceInput {
                text: "x".repeat(32000),
                session_id: "one".into(),
                occurred_at: 1,
                ..utterance("alice")
            },
            &Cancel::new(),
        )
        .unwrap();
    let small = record(&sdk, "alice", "one", 2);
    oversized(&sdk, 24000);
    sdk.forget_execute("alice", &[large.input_id], &Cancel::new())
        .unwrap();
    assert!(counts(&sdk).is_empty());
    let mut fake = Fake::new(&[EMPTY]);
    fake.limit = 24000;
    assert_eq!(fake.run(&sdk).targets, [TraceId(small)]);
}

#[test]
fn invalid_reply_after_forgetting_cannot_restore_count() {
    let (_dir, sdk) = setup();
    let sdk = std::rc::Rc::new(sdk);
    let trace = sdk
        .record_utterance(&utterance("alice"), &Cancel::new())
        .unwrap();
    invalid(&sdk, 1);
    let mut fake = Fake::new(&["{"]);
    let handle = sdk.clone();
    fake.during_generate = Some(Box::new(move || {
        handle
            .forget_execute("alice", &[trace.input_id], &Cancel::new())
            .unwrap();
    }));
    assert!(matches!(
        fake.run(&sdk).result,
        ReflectionResult::Invalid(_)
    ));
    assert!(counts(&sdk).is_empty());
    assert_eq!(sdk.reflection_status().unwrap().pending_traces, 0);
}

#[test]
fn retry_preserves_session_order() {
    let (_dir, sdk) = setup();
    record(&sdk, "alice", "new", 2);
    record(&sdk, "alice", "old", 1);
    invalid(&sdk, 3);
    assert!(sdk.clear_reflection_failures("alice").unwrap());
    let fake = Fake::new(&[&proposal("m1"), &proposal("m2")]);
    assert_eq!(fake.run(&sdk).session_id, "old");
    assert_eq!(fake.run(&sdk).session_id, "new");
}

#[test]
fn records_failure_after_reopening() {
    let (dir, sdk) = setup();
    record(&sdk, "alice", "one", 1);
    drop(sdk);
    let sdk = Psynive::open(dir.path()).unwrap();
    invalid(&sdk, 1);
    assert_eq!(counts(&sdk), [("alice".into(), 1)]);
}

pub(super) fn hypothesis(sdk: &Psynive, day: i64) -> BeliefId {
    let ids = [TraceId(record(sdk, "alice", "past", day * 86_400_000))];
    apply(
        sdk,
        &ids,
        vec![super::super::create(ProposedScope::Partner, "tea", &ids)],
    )[0]
}

pub(super) fn trimmed_run(sdk: &Psynive, omitted: &[BeliefId], reply: &str) -> ReflectionRun {
    let probe = Fake::new(&[]);
    probe.replies.borrow_mut().push_back(Err(ApiError {
        kind: ApiErrorKind::Timeout,
        usage: USAGE,
    }));
    let before = probe.run(sdk);
    let mut expected = probe.requests.borrow_mut().pop().unwrap();
    expected.open_beliefs -= omitted.len() as u32;
    expected.input = sdk.trimmed_example(omitted);

    let mut fake = Fake::new(&[reply]);
    fake.limit = (expected.instructions.len()
        + expected.input.len()
        + expected.response_schema.len()) as u32;
    let run = fake.run(sdk);
    assert_eq!(run.targets, before.targets);
    assert_eq!(*fake.requests.borrow(), [expected]);
    run
}

#[test]
fn trimming_uses_last_support_then_id_and_clears_two_failures() {
    let (_dir, sdk) = setup();
    let renewed = hypothesis(&sdk, 0);
    let tied = hypothesis(&sdk, 2);
    hypothesis(&sdk, 2);
    let oldest = hypothesis(&sdk, 1);
    let ids = [TraceId(record(&sdk, "alice", "past", 3 * 86_400_000))];
    apply(&sdk, &ids, vec![link(renewed, &ids, Stance::Support)]);
    record(&sdk, "alice", "now", 4 * 86_400_000);
    invalid(&sdk, 2);
    assert_eq!(counts(&sdk), [("alice".into(), 2)]);
    assert_eq!(
        trimmed_run(&sdk, &[oldest, tied], EMPTY).result,
        ReflectionResult::NoProposal
    );
    assert!(counts(&sdk).is_empty());
}

#[test]
fn link_to_trimmed_hypothesis_is_invalid_and_counts_once() {
    let (_dir, sdk) = setup();
    let id = hypothesis(&sdk, 0);
    record(&sdk, "alice", "now", 1);
    let mut reply: Value = serde_json::from_str(EMPTY).unwrap();
    reply["links"] = json!([{"belief":"b2","message":"m1","stance":"support"}]);
    assert_eq!(
        trimmed_run(&sdk, &[id], &reply.to_string()).result,
        ReflectionResult::Invalid("unknown belief handle b2".into())
    );
    assert_eq!(counts(&sdk), [("alice".into(), 1)]);
}

#[test]
fn trimming_preserves_seed_established_and_global_beliefs() {
    let (_dir, sdk) = setup();
    let sources = consolidation::pair(&sdk);
    consolidation::merge(&sdk, &sources);
    let id = hypothesis(&sdk, 3);
    record(&sdk, "alice", "now", 4 * 86_400_000);
    assert_eq!(
        trimmed_run(&sdk, &[id], EMPTY).result,
        ReflectionResult::NoProposal
    );
    assert!(counts(&sdk).is_empty());
}

#[test]
fn trimming_prefers_unrelated_hypotheses_then_keeps_replaces_intact() {
    let (_dir, sdk) = setup();
    let t = consolidation::traces(&sdk, "alice");
    let a = apply(
        &sdk,
        &t[..1],
        vec![super::super::create(ProposedScope::Partner, "a", &t[..1])],
    )[0];
    apply(&sdk, &t[1..], vec![link(a, &t[1..], Stance::Support)]);
    consolidation::merge(
        &sdk,
        &[
            a,
            consolidation::source(&sdk, "bob"),
            consolidation::source(&sdk, "carol"),
        ],
    );
    let input = sdk.list_traces("alice").unwrap()[2].input_id;
    sdk.forget_execute("alice", &[input], &Cancel::new())
        .unwrap();
    let old = hypothesis(&sdk, 3);
    let ids = [TraceId(record(&sdk, "alice", "past", 4 * 86_400_000))];
    apply(
        &sdk,
        &ids,
        vec![replacement(ProposedScope::Partner, old, &ids)],
    );
    let unrelated = hypothesis(&sdk, 5);
    record(&sdk, "alice", "now", 6 * 86_400_000);
    assert!(matches!(
        trimmed_run(&sdk, &[unrelated], "{").result,
        ReflectionResult::Invalid(_)
    ));
    assert_eq!(
        trimmed_run(&sdk, &[unrelated, a, old], EMPTY).result,
        ReflectionResult::NoProposal
    );
}

#[test]
fn oversized_after_trimming_all_hypotheses_reports_required_size() {
    let (_dir, sdk) = setup();
    hypothesis(&sdk, 0);
    hypothesis(&sdk, 1);
    record(&sdk, "alice", "now", 2 * 86_400_000);
    let mut fake = Fake::new(&[]);
    fake.limit = 1;
    assert!(matches!(
        sdk.run_reflection_step(&fake, &Cancel::new())
            .unwrap()
            .unwrap()
            .result,
        ReflectionResult::InputTooLarge { .. }
    ));
    assert!(counts(&sdk).is_empty());
}

#[test]
fn oversized_partner_is_skipped_while_other_partner_progresses() {
    let (_dir, sdk) = setup();
    record(&sdk, "q", "s", 2);
    let probe = Fake::new(&[EMPTY]);
    probe.run(&sdk);
    let q_limit = probe.requests.borrow()[0].size() as u32;
    let (_dir, sdk) = setup();
    sdk.record_utterance(
        &UtteranceInput {
            text: "x".repeat(30_000),
            session_id: "s".into(),
            occurred_at: 1,
            ..utterance("p")
        },
        &Cancel::new(),
    )
    .unwrap();
    let p_trace = sdk.list_traces("p").unwrap()[0].trace_id;
    record(&sdk, "q", "s", 2);
    let mut limited = Fake::new(&[EMPTY]);
    limited.limit = q_limit;
    let p_run = sdk
        .run_reflection_step(&limited, &Cancel::new())
        .unwrap()
        .unwrap();
    let ReflectionResult::InputTooLarge { required_bytes } = p_run.result else {
        panic!()
    };
    assert_eq!(p_run.targets.len(), 1);
    assert_eq!(p_run.usage, TokenUsage::default());
    assert!(limited.requests.borrow().is_empty());
    assert!(sdk.list_model_calls().unwrap().is_empty());
    assert!(counts(&sdk).is_empty());
    assert_eq!(
        sdk.reflection_status().unwrap().too_large,
        [ReflectionTooLarge {
            partner_id: "p".into(),
            required_bytes
        }]
    );
    assert_eq!(limited.run(&sdk).partner_id, "q");
    assert_eq!(
        sdk.run_reflection_step(&limited, &Cancel::new()).unwrap(),
        None
    );
    assert!(
        sdk.list_traces("p")
            .unwrap()
            .iter()
            .any(|trace| trace.trace_id == p_trace && trace.reviewed_at.is_none())
    );
}

#[test]
fn oversized_record_retries_at_exact_required_size() {
    let (_dir, sdk) = setup();
    sdk.record_utterance(
        &UtteranceInput {
            text: "x".repeat(10_000),
            session_id: "s".into(),
            occurred_at: 1,
            ..utterance("alice")
        },
        &Cancel::new(),
    )
    .unwrap();
    let required = oversized(&sdk, 1);
    let mut fake = Fake::new(&[EMPTY]);
    fake.limit = (required - 1) as u32;
    assert_eq!(
        sdk.run_reflection_step(&fake, &Cancel::new()).unwrap(),
        None
    );
    fake.limit = required as u32;
    assert_eq!(fake.run(&sdk).result, ReflectionResult::NoProposal);
    assert!(sdk.reflection_status().unwrap().too_large.is_empty());
    assert_eq!(sdk.list_model_calls().unwrap().len(), 1);
}

#[test]
fn oversized_record_is_removed_when_the_input_fits_without_applying() {
    let (_dir, sdk) = setup();
    record(&sdk, "alice", "one", 1);
    let required = oversized(&sdk, 1);
    let mut fake = Fake::new(&[]);
    fake.limit = required as u32;
    fake.replies.borrow_mut().push_back(Err(ApiError {
        kind: ApiErrorKind::Timeout,
        usage: USAGE,
    }));
    assert_eq!(
        fake.run(&sdk).result,
        ReflectionResult::Failed(ApiErrorKind::Timeout)
    );
    assert!(sdk.reflection_status().unwrap().too_large.is_empty());
}

#[test]
fn clear_failures_also_clears_oversized_record() {
    let (_dir, sdk) = setup();
    record(&sdk, "alice", "one", 1);
    oversized(&sdk, 1);
    assert!(sdk.clear_reflection_failures("alice").unwrap());
    assert!(sdk.reflection_status().unwrap().too_large.is_empty());
    let mut retry = Fake::new(&[]);
    retry.limit = 1;
    assert!(matches!(
        sdk.run_reflection_step(&retry, &Cancel::new())
            .unwrap()
            .unwrap()
            .result,
        ReflectionResult::InputTooLarge { .. }
    ));
}

#[test]
fn concurrent_state_change_does_not_record_stale_size_measurement() {
    use std::rc::Rc;

    struct AdvancingGenerator {
        sdk: Rc<Psynive>,
        proposal: Proposal,
        advanced: std::cell::Cell<bool>,
    }
    impl ReflectionGenerator for AdvancingGenerator {
        fn model_id(&self) -> &str {
            "advancing"
        }
        fn input_limit_bytes(&self) -> u32 {
            if !self.advanced.replace(true) {
                self.sdk.apply_proposal(&self.proposal).unwrap();
            }
            1
        }
        fn generate(
            &self,
            _: &ReflectionRequest,
            _: &Cancel,
        ) -> std::result::Result<ReflectionReply, ApiError> {
            panic!("oversized request must not call model")
        }
    }

    let (_dir, sdk) = setup();
    let sdk = Rc::new(sdk);
    sdk.record_utterance(
        &UtteranceInput {
            text: "x".repeat(5_000),
            session_id: "s".into(),
            occurred_at: 1,
            ..utterance("p")
        },
        &Cancel::new(),
    )
    .unwrap();
    let q = record(&sdk, "q", "s", 2);
    let proposal = Proposal {
        id: ProposalId::new(),
        base_version: sdk.state_version().unwrap(),
        reviewed_trace_ids: vec![TraceId(q)],
        read_inputs: Vec::new(),
        operations: vec![],
    };
    let generator = AdvancingGenerator {
        sdk: sdk.clone(),
        proposal,
        advanced: std::cell::Cell::new(false),
    };
    assert!(matches!(
        sdk.run_reflection_step(&generator, &Cancel::new())
            .unwrap()
            .unwrap()
            .result,
        ReflectionResult::InputTooLarge { .. }
    ));
    assert!(sdk.reflection_status().unwrap().too_large.is_empty());
}

#[test]
fn confirmed_rejection_skips_only_its_partner_until_cleared() {
    for status in [400, 413, 422] {
        let (dir, sdk) = setup();
        record(&sdk, "alice", "one", 1);
        record(&sdk, "alice", "two", 2);
        record(&sdk, "bob", "one", 3);
        invalid(&sdk, 1);
        let before = version(&sdk);
        let mut fake = Fake::new(&["not a proposal"]);
        fake.limit = 64000;
        fake.replies
            .borrow_mut()
            .push_front(Err(ApiError::new(ApiErrorKind::HttpStatus(status))));
        let run = sdk
            .run_reflection_step(&fake, &Cancel::new())
            .unwrap()
            .unwrap();
        assert_eq!(run.result, ReflectionResult::InputRejected(status));
        assert_eq!(run.calls(), 2);
        assert_eq!(run.usage, TokenUsage::default());
        assert_eq!(run.probe.as_deref(), Some(&ProbeOutcome::Responded(USAGE)));
        let requests = fake.requests.borrow();
        assert_eq!(requests.len(), 2);
        assert_eq!(
            requests[1],
            ReflectionRequest {
                input: "psynive".into(),
                ..requests[0].clone()
            }
        );
        drop(sdk);
        let sdk = Psynive::open(dir.path()).unwrap();
        let state = sdk.reflection_status().unwrap();
        assert_eq!(state.pending_traces, 3);
        assert_eq!(counts(&sdk), [("alice".into(), 1)]);
        assert_eq!(version(&sdk), before);
        assert_eq!(state.input_rejected.len(), 1);
        let mark = &state.input_rejected[0];
        assert_eq!(mark.partner_id, "alice");
        assert_eq!(mark.session_id, "one");
        assert_eq!(mark.http_status, status);
        assert_eq!(mark.model_id, "fake");
        assert_eq!(mark.input_limit_bytes, 64000);
        assert!(mark.marked_at > 0);
        let rows = sdk.list_model_calls().unwrap();
        assert_eq!(sdk.count_model_calls_since(0).unwrap(), 3);
        assert_eq!(rows[1].outcome, "failed");
        assert_eq!(rows[1].input_tokens, None);
        assert_eq!(rows[2].outcome, "rejected");
        assert_eq!(rows[2].input_tokens, USAGE.input_tokens);
        assert_eq!(
            rows[2].probe,
            Some(ReflectionProbe {
                original_call_id: rows[1].call_id,
                original_status: status
            })
        );
        assert_eq!(Fake::new(&[EMPTY]).run(&sdk).partner_id, "bob");
        assert!(
            sdk.run_reflection_step(&fake, &Cancel::new())
                .unwrap()
                .is_none()
        );
        assert!(matches!(
            sdk.prepare_reflection("alice", u32::MAX, &Cancel::new())
                .unwrap(),
            Some(PreparedReflection::Ready(_))
        ));
        assert!(sdk.clear_reflection_failures("alice").unwrap());
        assert!(!sdk.clear_reflection_failures("alice").unwrap());
        assert_eq!(Fake::new(&[EMPTY]).run(&sdk).session_id, "one");
        assert_eq!(sdk.list_model_calls().unwrap()[2].probe, rows[2].probe);
    }
}

#[test]
fn failed_probe_preserves_primary_failure_and_never_reprobes() {
    use ApiErrorKind::*;
    for kind in [
        HttpStatus(400),
        HttpStatus(429),
        Timeout,
        InvalidResponse,
        Cancelled,
    ] {
        let (_dir, sdk) = setup();
        record(&sdk, "alice", "one", 1);
        let fake = Fake::new(&[]);
        fake.replies.borrow_mut().extend([
            Err(ApiError::new(HttpStatus(422))),
            Err(ApiError { kind, usage: USAGE }),
        ]);
        let run = sdk
            .run_reflection_step(&fake, &Cancel::new())
            .unwrap()
            .unwrap();
        assert_eq!(
            run.result,
            ReflectionResult::Failed(if kind == Cancelled {
                Cancelled
            } else {
                HttpStatus(422)
            })
        );
        assert_eq!(run.calls(), 2);
        let rows = sdk.list_model_calls().unwrap();
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|r| r.outcome == "failed"));
        assert_eq!(rows[1].output_tokens, USAGE.output_tokens);
        assert_eq!(rows[1].probe.unwrap().original_status, 422);
        assert!(counts(&sdk).is_empty());
        assert!(sdk.reflection_status().unwrap().input_rejected.is_empty());
        assert_eq!(Fake::new(&[EMPTY]).run(&sdk).partner_id, "alice");
    }
}

#[test]
fn other_http_errors_never_probe() {
    let (_dir, sdk) = setup();
    record(&sdk, "alice", "one", 1);
    for status in [404, 408, 429, 500] {
        let fake = Fake::new(&[]);
        fake.replies
            .borrow_mut()
            .push_back(Err(ApiError::new(ApiErrorKind::HttpStatus(status))));
        let run = sdk
            .run_reflection_step(&fake, &Cancel::new())
            .unwrap()
            .unwrap();
        assert_eq!(run.calls(), 1);
        assert_eq!(run.probe, None);
    }
}

#[test]
fn probe_needs_its_own_permission() {
    struct DenyProbe(std::cell::Cell<u32>);
    impl ReflectionGenerator for DenyProbe {
        fn model_id(&self) -> &str {
            "test"
        }
        fn input_limit_bytes(&self) -> u32 {
            u32::MAX
        }
        fn permit(&self, call: &CallRequest<'_>) -> bool {
            assert_eq!(call.partner_id, Some("alice"));
            assert_eq!(call.kind, ModelCallKind::Reflection);
            self.0.set(self.0.get() + 1);
            call.request.input != "psynive"
        }
        fn generate(
            &self,
            request: &ReflectionRequest,
            _: &Cancel,
        ) -> std::result::Result<ReflectionReply, ApiError> {
            assert_ne!(request.input, "psynive");
            Err(ApiError::new(ApiErrorKind::HttpStatus(400)))
        }
    }
    let (_dir, sdk) = setup();
    record(&sdk, "alice", "one", 1);
    let generator = DenyProbe(0.into());
    let run = sdk
        .run_reflection_step(&generator, &Cancel::new())
        .unwrap()
        .unwrap();
    assert_eq!(generator.0.get(), 2);
    assert_eq!(run.probe.as_deref(), Some(&ProbeOutcome::NotPermitted));
    assert_eq!(
        run.result,
        ReflectionResult::Failed(ApiErrorKind::HttpStatus(400))
    );
    assert_eq!(sdk.list_model_calls().unwrap().len(), 1);
    assert!(!sdk.clear_reflection_failures("alice").unwrap());
}
