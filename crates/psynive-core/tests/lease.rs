use super::consolidation::{pair, reply};
use super::reflection::{EMPTY, Fake, USAGE};
use super::*;
use std::time::Duration;

const TTL: Duration = Duration::from_secs(90);

fn reflect(sdk: &Psynive, ttl: Duration) -> ReflectionLease {
    let AcquireReflection::Acquired(lease) = sdk
        .acquire_reflection_lease(u32::MAX, ttl, &Cancel::new())
        .unwrap()
    else {
        panic!("expected reflection lease")
    };
    lease
}

fn consolidate(sdk: &Psynive, ttl: Duration) -> ConsolidationLease {
    let AcquireConsolidation::Acquired(lease) = sdk
        .acquire_consolidation_lease(u32::MAX, ttl, &Cancel::new())
        .unwrap()
    else {
        panic!("expected consolidation lease")
    };
    lease
}

fn answer(text: &str) -> LeaseOutcome {
    LeaseOutcome::Reply(ReflectionReply {
        text: text.into(),
        usage: USAGE,
        stop_reason: None,
    })
}

#[test]
fn cross_worker_exclusion_after_reopening() {
    let (dir, sdk) = setup();
    let c = Cancel::new();
    sdk.record_utterance(&utterance("alice"), &c).unwrap();
    let before = version(&sdk);
    let lease = reflect(&sdk, TTL);
    drop(sdk);

    let sdk = Psynive::open(dir.path()).unwrap();
    let info = sdk.reflection_status().unwrap().lease.unwrap();
    assert_eq!(info.kind, ModelCallKind::Reflection);
    assert_eq!(info.partner_id.as_deref(), Some("alice"));
    assert_eq!(info.session_id.as_deref(), Some("chat_1-2"));
    assert_eq!(info.expires_at - info.acquired_at, 90_000);
    assert_eq!(info.expires_at, lease.expires_at());
    assert!(
        matches!(sdk.acquire_reflection_lease(1, TTL, &c).unwrap(), AcquireReflection::Leased { kind: ModelCallKind::Reflection, expires_at } if expires_at == info.expires_at)
    );
    assert!(
        matches!(sdk.acquire_consolidation_lease(1, TTL, &c).unwrap(), AcquireConsolidation::Leased { kind: ModelCallKind::Reflection, expires_at } if expires_at == info.expires_at)
    );
    let fake = Fake::new(&[]);
    assert!(matches!(
        sdk.run_reflection_step(&fake, &c),
        Err(Error::Leased)
    ));
    assert!(matches!(
        sdk.run_consolidation_step(&fake, &c),
        Err(Error::Leased)
    ));
    assert_eq!(version(&sdk), before);
    let run = sdk
        .commit_reflection_lease(&lease, &answer(EMPTY), "model")
        .unwrap();
    assert_eq!(run.result, ReflectionResult::NoProposal);
    assert_eq!(run.targets, lease.material().targets());
    assert_eq!(sdk.reflection_status().unwrap().pending_traces, 0);
    assert!(sdk.reflection_status().unwrap().lease.is_none());
    assert_eq!(sdk.list_model_calls().unwrap()[0].outcome, "no_proposal");
}

#[test]
fn expiry_and_clock_rollback_reclaim_tokens_without_counting_rejections() {
    let (_dir, sdk) = setup();
    let ids = pair(&sdk);
    let merge = reply(&sdk, &ids);
    sdk.record_utterance(&utterance("carol"), &Cancel::new())
        .unwrap();
    let before = version(&sdk);
    let expired = reflect(&sdk, Duration::ZERO);
    assert!(sdk.reflection_status().unwrap().lease.is_none());
    let replaced = consolidate(&sdk, TTL);
    let active = sdk.reflection_status().unwrap().lease.unwrap();
    assert_eq!(active.kind, ModelCallKind::Consolidation);
    assert_eq!(
        (active.partner_id.clone(), active.session_id.clone()),
        (None, None)
    );
    let run = sdk
        .commit_reflection_lease(&expired, &answer(EMPTY), "old")
        .unwrap();
    assert_eq!(run.result, ReflectionResult::Rejected(Rejection::LeaseLost));
    let status = sdk.reflection_status().unwrap();
    let acquired_at = active.acquired_at;
    assert_eq!(status.lease, Some(active));
    assert!(status.failures.is_empty());
    assert_eq!(status.pending_traces, 1);

    assert_eq!(
        sdk.reclaim_lease_at(acquired_at - 5_000).unwrap(),
        status.lease
    );
    assert!(matches!(
        sdk.acquire_reflection_lease(u32::MAX, TTL, &Cancel::new())
            .unwrap(),
        AcquireReflection::Leased {
            kind: ModelCallKind::Consolidation,
            ..
        }
    ));
    assert!(sdk.reclaim_lease_at(acquired_at - 5_001).unwrap().is_none());
    assert!(sdk.reflection_status().unwrap().lease.is_none());
    let current = consolidate(&sdk, TTL);
    let run = sdk
        .commit_consolidation_lease(&replaced, &answer(&merge), "old")
        .unwrap();
    assert_eq!(
        run.result,
        ConsolidationResult::Rejected(Rejection::LeaseLost)
    );
    assert_eq!(version(&sdk), before);
    let calls = sdk.list_model_calls().unwrap();
    assert_eq!(calls.len(), 2);
    for call in calls {
        assert_eq!(call.outcome, "rejected");
        assert_eq!(call.input_tokens, USAGE.input_tokens);
        assert_eq!(call.output_tokens, USAGE.output_tokens);
    }
    assert!(sdk.reflection_status().unwrap().lease.is_some());
    let run = sdk
        .commit_consolidation_lease(&current, &answer(&merge), "new")
        .unwrap();
    assert!(matches!(run.result, ConsolidationResult::Applied { .. }));
    assert!(sdk.reflection_status().unwrap().lease.is_none());
    assert_eq!(sdk.list_model_calls().unwrap()[2].outcome, "applied");
}

#[test]
fn invalid_response_on_lost_lease_does_not_count_as_a_reflection_failure() {
    let (_dir, sdk) = setup();
    sdk.record_utterance(&utterance("alice"), &Cancel::new())
        .unwrap();
    let expired = reflect(&sdk, Duration::ZERO);
    let _current = reflect(&sdk, TTL);
    let active = sdk.reflection_status().unwrap().lease.unwrap();
    let outcome = LeaseOutcome::Failed(ApiError {
        kind: ApiErrorKind::InvalidResponse,
        usage: TokenUsage {
            output_tokens: Some(10),
            ..TokenUsage::default()
        },
    });
    sdk.commit_reflection_lease(&expired, &outcome, "old")
        .unwrap();

    let status = sdk.reflection_status().unwrap();
    assert!(status.failures.is_empty());
    assert_eq!(status.lease, Some(active));
    assert_eq!(sdk.list_model_calls().unwrap()[0].output_tokens, Some(10));
}

#[test]
fn expired_but_unclaimed_reply_applies_and_commits_atomically() {
    let (_dir, sdk) = setup();
    sdk.record_utterance(&utterance("alice"), &Cancel::new())
        .unwrap();
    let before = version(&sdk);
    let lease = reflect(&sdk, Duration::ZERO);
    let text = r#"{"beliefs":[{"statement":"Likes tea","replaces":null,"evidence":[{"message":"m1","stance":"support"}]}],"values":[],"archive":[],"links":[]}"#;
    let outcome = answer(text);
    sdk.db.execute_batch("CREATE TRIGGER fail_call BEFORE INSERT ON llm_usage BEGIN SELECT RAISE(ABORT, 'stop'); END;").unwrap();
    assert!(matches!(
        sdk.commit_reflection_lease(&lease, &outcome, "test"),
        Err(Error::Sqlite(_))
    ));
    assert_eq!(version(&sdk), before);
    assert_eq!(sdk.reflection_status().unwrap().pending_traces, 1);
    sdk.db.execute_batch("DROP TRIGGER fail_call").unwrap();
    let run = sdk
        .commit_reflection_lease(&lease, &outcome, "test")
        .unwrap();
    assert!(matches!(run.result, ReflectionResult::Applied { .. }));
    assert_eq!(sdk.list_model_calls().unwrap().len(), 1);
    assert_eq!(sdk.reflection_status().unwrap().pending_traces, 0);
}

#[test]
fn uncalled_and_failed_outcomes_release_without_advancing_state() {
    let (_dir, sdk) = setup();
    pair(&sdk);
    sdk.record_utterance(&utterance("carol"), &Cancel::new())
        .unwrap();
    let before = version(&sdk);
    let outcomes = || {
        [
            LeaseOutcome::Aborted,
            LeaseOutcome::NotPermitted,
            LeaseOutcome::Failed(ApiError {
                kind: ApiErrorKind::Timeout,
                usage: USAGE,
            }),
        ]
    };
    for outcome in outcomes() {
        sdk.commit_reflection_lease(&reflect(&sdk, TTL), &outcome, "test")
            .unwrap();
        assert!(sdk.reflection_status().unwrap().lease.is_none());
    }
    for outcome in outcomes() {
        sdk.commit_consolidation_lease(&consolidate(&sdk, TTL), &outcome, "test")
            .unwrap();
        assert!(sdk.reflection_status().unwrap().lease.is_none());
    }
    let calls = sdk.list_model_calls().unwrap();
    assert_eq!(calls.len(), 2);
    for call in calls {
        assert_eq!(call.outcome, "failed");
        assert_eq!(call.cached_input_tokens, USAGE.cached_input_tokens);
    }
    assert!(sdk.reflection_status().unwrap().failures.is_empty());
    assert_eq!(version(&sdk), before);
}

#[test]
fn only_ready_material_is_leased() {
    let (_dir, sdk) = setup();
    let c = Cancel::new();
    assert!(matches!(
        sdk.acquire_reflection_lease(1, TTL, &c).unwrap(),
        AcquireReflection::Idle
    ));
    assert!(matches!(
        sdk.acquire_consolidation_lease(1, TTL, &c).unwrap(),
        AcquireConsolidation::Idle
    ));
    pair(&sdk);
    assert!(matches!(
        sdk.acquire_consolidation_lease(1, TTL, &c),
        Err(Error::ConsolidationInputTooLarge { .. })
    ));
    sdk.record_utterance(&utterance("carol"), &c).unwrap();
    assert!(matches!(
        sdk.acquire_reflection_lease(1, TTL, &c).unwrap(),
        AcquireReflection::InputTooLarge { .. }
    ));
    let status = sdk.reflection_status().unwrap();
    assert_eq!(status.too_large.len(), 1);
    assert!(status.lease.is_none());
    let lease = reflect(&sdk, TTL);
    assert!(sdk.reflection_status().unwrap().too_large.is_empty());
    sdk.commit_reflection_lease(&lease, &answer("invalid"), "test")
        .unwrap();
    assert_eq!(sdk.reflection_status().unwrap().failures[0].failures, 1);
}

fn checked(lease: ReflectionLease) -> ReflectionAttempt {
    let fake = Fake::new(&[EMPTY]);
    fake.replies
        .borrow_mut()
        .push_front(Err(ApiError::new(ApiErrorKind::HttpStatus(413))));
    lease.generate(&fake, std::num::NonZeroU32::MAX, &Cancel::new())
}

#[test]
fn probe_checks_ownership_version_and_material_before_marking() {
    for expected in [
        Rejection::LeaseLost,
        Rejection::StaleVersion {
            expected: 0,
            actual: 1,
        },
        Rejection::StaleMaterial,
    ] {
        let (_dir, sdk) = setup();
        let c = Cancel::new();
        let trace = sdk.record_utterance(&utterance("alice"), &c).unwrap();
        let lease = reflect(&sdk, Duration::ZERO);
        let attempt = checked(lease);
        match expected {
            Rejection::LeaseLost => {
                reflect(&sdk, TTL);
            }
            Rejection::StaleVersion { .. } => {
                sdk.forget_execute("alice", &[trace.input_id], &c).unwrap();
            }
            Rejection::StaleMaterial => {
                sdk.record_turn(&turn(), &c).unwrap();
            }
            _ => unreachable!(),
        }
        let run = sdk.commit_reflection_attempt(&attempt).unwrap();
        assert_eq!(run.result, ReflectionResult::Rejected(expected));
        let status = sdk.reflection_status().unwrap();
        assert!(status.failures.is_empty() && status.input_rejected.is_empty());
        assert_eq!(status.lease.is_some(), expected == Rejection::LeaseLost);
        assert_eq!(sdk.list_model_calls().unwrap().len(), 2);
    }
}

#[test]
fn missing_original_during_probe_commits_both_calls_and_releases_lease() {
    let (_dir, sdk) = setup();
    let cancel = Cancel::new();
    let trace = sdk.record_utterance(&utterance("alice"), &cancel).unwrap();
    let lease = reflect(&sdk, TTL);
    let attempt = checked(lease);
    super::forget::remove_original(&sdk, &trace);
    assert!(matches!(
        sdk.prepare_reflection("alice", u32::MAX, &cancel),
        Err(Error::UtteranceMissing)
    ));

    let run = sdk.commit_reflection_attempt(&attempt).unwrap();
    assert_eq!(
        run.result,
        ReflectionResult::Rejected(Rejection::StaleMaterial)
    );
    assert_eq!(
        Rejection::StaleMaterial.to_string(),
        "material changed or is no longer pending"
    );
    let status = sdk.reflection_status().unwrap();
    assert!(status.lease.is_none());
    assert!(status.failures.is_empty() && status.input_rejected.is_empty());
    let calls = sdk.list_model_calls().unwrap();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].outcome, "failed");
    assert_eq!(calls[1].outcome, "rejected");
    assert_eq!(
        calls[1].probe,
        Some(ReflectionProbe {
            original_call_id: calls[0].call_id,
            original_status: 413,
        })
    );
}

#[test]
fn probe_logging_rolls_back_both_calls_and_keeps_unclaimed_expired_lease() {
    let (_dir, sdk) = setup();
    let c = Cancel::new();
    let trace = sdk.record_utterance(&utterance("alice"), &c).unwrap();
    let lease = reflect(&sdk, Duration::ZERO);
    let attempt = checked(lease);
    sdk.db.execute_batch("CREATE TRIGGER fail_probe BEFORE INSERT ON llm_usage WHEN NEW.outcome='rejected' BEGIN SELECT RAISE(ABORT,'stop'); END;").unwrap();
    assert!(matches!(
        sdk.commit_reflection_attempt(&attempt),
        Err(Error::Sqlite(_))
    ));
    assert_eq!(sdk.count_model_calls_since(0).unwrap(), 0);
    assert!(sdk.reflection_status().unwrap().input_rejected.is_empty());
    sdk.db.execute_batch("DROP TRIGGER fail_probe").unwrap();
    assert_eq!(
        sdk.commit_reflection_attempt(&attempt).unwrap().result,
        ReflectionResult::InputRejected(413)
    );
    apply(&sdk, &[trace.trace_id], vec![]);
    assert!(sdk.reflection_status().unwrap().input_rejected.is_empty());
    assert_eq!(sdk.count_model_calls_since(0).unwrap(), 2);
}

#[test]
fn cancellation_before_probe_releases_after_logging_original() {
    let (_dir, sdk) = setup();
    let c = Cancel::new();
    sdk.record_utterance(&utterance("alice"), &c).unwrap();
    let lease = reflect(&sdk, TTL);
    let mut fake = Fake::new(&[]);
    fake.replies
        .borrow_mut()
        .push_front(Err(ApiError::new(ApiErrorKind::HttpStatus(400))));
    let stop = c.clone();
    fake.during_generate = Some(Box::new(move || stop.cancel()));
    let attempt = lease.generate(&fake, std::num::NonZeroU32::MAX, &c);
    assert!(matches!(
        sdk.commit_reflection_attempt(&attempt),
        Err(Error::Memory(memnive_core::Error::Cancelled))
    ));
    let state = sdk.reflection_status().unwrap();
    assert!(state.lease.is_none() && state.input_rejected.is_empty());
    assert_eq!(sdk.count_model_calls_since(0).unwrap(), 1);
}

#[test]
fn committing_a_bare_http_failure_never_claims_a_probe_succeeded() {
    let (_dir, sdk) = setup();
    sdk.record_utterance(&utterance("alice"), &Cancel::new())
        .unwrap();
    let kind = ApiErrorKind::HttpStatus(400);
    let run = sdk
        .commit_reflection_lease(
            &reflect(&sdk, TTL),
            &LeaseOutcome::Failed(ApiError::new(kind)),
            "manual",
        )
        .unwrap();
    assert_eq!(run.result, ReflectionResult::Failed(kind));
    assert_eq!(run.calls(), 1);
    assert!(run.probe.is_none());
    assert!(sdk.reflection_status().unwrap().input_rejected.is_empty());
    assert_eq!(sdk.list_model_calls().unwrap().len(), 1);
}

struct IdentifiedGenerator<'a> {
    provider: &'a str,
    model: &'a str,
    sender: Fake,
}

impl ReflectionGenerator for IdentifiedGenerator<'_> {
    fn provider_id(&self) -> &str {
        // Simulate a custom generator losing its provider before a probe.
        if self.sender.requests.borrow().is_empty() {
            self.provider
        } else {
            ""
        }
    }
    fn model_id(&self) -> &str {
        self.model
    }
    fn input_limit_bytes(&self) -> u32 {
        u32::MAX
    }
    fn generate(
        &self,
        request: &ReflectionRequest,
        cancel: &Cancel,
    ) -> std::result::Result<ReflectionReply, ApiError> {
        self.sender.generate(request, cancel)
    }
}

#[test]
fn invalid_usage_ids_prevent_direct_and_leased_sends() {
    let (_dir, sdk) = setup();
    let c = &Cancel::new();
    pair(&sdk);
    sdk.record_utterance(&utterance("carol"), c).unwrap();
    for bad in ["", &"界".repeat(257), "a\0b"] {
        for (provider, model, field) in [(bad, "m", "provider_id"), ("p", bad, "model_id")] {
            let generator = IdentifiedGenerator {
                provider,
                model,
                sender: Fake::new(&[]),
            };
            assert!(
                matches!(sdk.run_reflection_step(&generator, c), Err(Error::Invalid(f)) if f == field)
            );
            assert!(
                matches!(sdk.run_consolidation_step(&generator, c), Err(Error::Invalid(f)) if f == field)
            );

            let attempt = reflect(&sdk, TTL).generate(&generator, std::num::NonZeroU32::MAX, c);
            assert!(
                matches!(sdk.commit_reflection_attempt(&attempt), Err(Error::Invalid(f)) if f == field)
            );
            let lease = consolidate(&sdk, TTL);
            let outcome = lease.generate(&generator, c);
            assert!(
                matches!(sdk.commit_consolidation_attempt(&outcome), Err(Error::Invalid(f)) if f == field)
            );
            assert!(generator.sender.requests.borrow().is_empty());
            assert!(sdk.active_lease().unwrap().is_none());
        }
    }
    assert!(sdk.list_model_calls().unwrap().is_empty());
    let id = "界".repeat(256);
    let valid = IdentifiedGenerator {
        provider: &id,
        model: &id,
        sender: Fake::new(&[EMPTY]),
    };
    sdk.run_reflection_step(&valid, c).unwrap().unwrap();
    assert_eq!(sdk.list_model_calls().unwrap()[0].model_id, id);
}

#[test]
fn invalid_manual_model_ids_leave_both_leases_retryable() {
    let (_dir, sdk) = setup();
    pair(&sdk);
    sdk.record_utterance(&utterance("carol"), &Cancel::new())
        .unwrap();
    let bad_ids = ["", &"x".repeat(257), "a\0b"];
    let reflection = reflect(&sdk, TTL);
    for model in bad_ids {
        assert!(matches!(
            sdk.commit_reflection_lease(&reflection, &answer(EMPTY), model),
            Err(Error::Invalid("model_id"))
        ));
    }
    assert!(sdk.list_model_calls().unwrap().is_empty());
    assert_eq!(
        sdk.commit_reflection_lease(&reflection, &answer(EMPTY), "corrected")
            .unwrap()
            .result,
        ReflectionResult::NoProposal
    );

    let lease = consolidate(&sdk, TTL);
    for model in bad_ids {
        let failure = LeaseOutcome::Failed(ApiError::new(ApiErrorKind::Timeout));
        assert!(matches!(
            sdk.commit_consolidation_lease(&lease, &failure, model),
            Err(Error::Invalid("model_id"))
        ));
    }
    assert_eq!(sdk.list_model_calls().unwrap().len(), 1);
    assert_eq!(
        sdk.commit_consolidation_lease(&lease, &answer(r#"{"create":[]}"#), "corrected")
            .unwrap()
            .result,
        ConsolidationResult::NoProposal
    );
}

#[test]
fn invalid_probe_id_keeps_the_sent_primary_and_releases_the_lease() {
    let (_dir, sdk) = setup();
    let c = &Cancel::new();
    sdk.record_utterance(&utterance("alice"), c).unwrap();
    let generator = IdentifiedGenerator {
        provider: "p",
        model: "m",
        sender: Fake::new(&[]),
    };
    generator
        .sender
        .replies
        .borrow_mut()
        .push_back(Err(ApiError::new(ApiErrorKind::HttpStatus(413))));
    let attempt = reflect(&sdk, TTL).generate(&generator, std::num::NonZeroU32::MAX, c);
    assert!(matches!(
        sdk.commit_reflection_attempt(&attempt),
        Err(Error::Invalid("provider_id"))
    ));
    assert!(sdk.active_lease().unwrap().is_none());
    assert_eq!(generator.sender.requests.borrow().len(), 1);
    let calls = sdk.list_model_calls().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].outcome, "failed");
    assert!(calls[0].probe.is_none());
}

#[test]
fn lease_debug_hides_token_and_material() {
    let (_dir, sdk) = setup();
    let mut input = utterance("alice");
    input.text = "private message".into();
    sdk.record_utterance(&input, &Cancel::new()).unwrap();
    let lease = reflect(&sdk, TTL);
    let token: String = sdk
        .db
        .query_row("SELECT token FROM learning_lease", [], |row| row.get(0))
        .unwrap();
    assert!(lease.material().request().input.contains(&input.text));
    let debug = format!("{lease:?}");
    assert!(!debug.contains(&token));
    assert!(!debug.contains(&input.text));
    assert!(debug.contains(&lease.expires_at().to_string()));
}

#[test]
fn consolidation_attempt_retries_only_its_own_token_and_usage() {
    let (_dir, sdk) = setup();
    let ids = pair(&sdk);
    let merge = reply(&sdk, &ids);
    let fake = Fake::new(&[&merge, &merge]);
    let c = Cancel::new();
    let old = consolidate(&sdk, Duration::ZERO).generate(&fake, &c);
    let lease = consolidate(&sdk, TTL);
    assert!(matches!(
        sdk.commit_consolidation_lease(&lease, old.outcome(), "fake"),
        Err(Error::Invalid("outcome"))
    ));
    let current = lease.generate(&fake, &c);
    assert_eq!(current.usage(), Some(USAGE));
    assert_eq!(current.outcome().response().unwrap().unwrap().text, merge);
    for _ in 0..2 {
        assert_eq!(
            sdk.commit_consolidation_attempt(&old).unwrap().result,
            ConsolidationResult::Rejected(Rejection::LeaseLost)
        );
        assert!(sdk.active_lease().unwrap().is_some());
    }
    assert_eq!(sdk.list_model_calls().unwrap().len(), 1);
    sdk.db.execute_batch("CREATE TEMP TRIGGER busy BEFORE INSERT ON llm_usage BEGIN SELECT raise(ABORT,'busy'); END;").unwrap();
    assert!(matches!(
        sdk.commit_consolidation_attempt(&current),
        Err(Error::Sqlite(_))
    ));
    assert!(sdk.active_lease().unwrap().is_some());
    sdk.db.execute_batch("DROP TRIGGER busy").unwrap();
    assert!(matches!(
        sdk.commit_consolidation_attempt(&current).unwrap().result,
        ConsolidationResult::Applied { .. }
    ));
    let after = version(&sdk);
    assert_eq!(
        sdk.commit_consolidation_attempt(&current).unwrap().result,
        ConsolidationResult::Rejected(Rejection::LeaseLost)
    );
    assert_eq!(version(&sdk), after);
    assert_eq!(sdk.list_model_calls().unwrap().len(), 2);
    assert_eq!(fake.requests.borrow().len(), 2);
}

#[test]
fn cancellation_during_permit_releases_both_stages_without_sending() {
    struct Stop(Cancel);
    impl ReflectionGenerator for Stop {
        fn model_id(&self) -> &str {
            "test"
        }
        fn input_limit_bytes(&self) -> u32 {
            u32::MAX
        }
        fn permit(&self, _: &CallRequest<'_>) -> bool {
            self.0.cancel();
            true
        }
        fn generate(
            &self,
            _: &ReflectionRequest,
            _: &Cancel,
        ) -> std::result::Result<ReflectionReply, ApiError> {
            panic!("cancelled before sending")
        }
    }
    let (_dir, sdk) = setup();
    pair(&sdk);
    sdk.record_utterance(&utterance("carol"), &Cancel::new())
        .unwrap();
    let stop = Stop(Cancel::new());
    let attempt = reflect(&sdk, TTL).generate(&stop, std::num::NonZeroU32::MAX, &stop.0);
    assert!(
        sdk.commit_reflection_attempt(&attempt)
            .unwrap_err()
            .is_cancelled()
    );
    let stop = Stop(Cancel::new());
    let attempt = consolidate(&sdk, TTL).generate(&stop, &stop.0);
    assert!(matches!(attempt.outcome(), LeaseOutcome::Aborted));
    assert_eq!(attempt.usage(), None);
    assert!(
        sdk.commit_consolidation_attempt(&attempt)
            .unwrap_err()
            .is_cancelled()
    );
    assert!(sdk.active_lease().unwrap().is_none());
    assert!(sdk.list_model_calls().unwrap().is_empty());
}

#[test]
fn unknown_lease_kind_and_usage_stage_are_invalid() {
    let (_dir, sdk) = setup();
    sdk.record_utterance(&utterance("alice"), &Cancel::new())
        .unwrap();
    let lease = reflect(&sdk, TTL);
    sdk.db
        .execute_batch(
            "PRAGMA ignore_check_constraints = ON; UPDATE learning_lease SET kind = 'other';",
        )
        .unwrap();
    assert!(matches!(sdk.active_lease(), Err(Error::Invalid("kind"))));
    sdk.db
        .execute_batch("UPDATE learning_lease SET kind = 'reflection';")
        .unwrap();
    sdk.commit_reflection_lease(&lease, &answer(EMPTY), "test")
        .unwrap();
    sdk.db
        .execute_batch("UPDATE llm_usage SET stage = 'other';")
        .unwrap();
    assert!(matches!(
        sdk.list_model_calls(),
        Err(Error::Invalid("stage"))
    ));
}

#[test]
fn manual_retries_record_one_send_per_lease() {
    let (_dir, sdk) = setup();
    sdk.record_utterance(&utterance("alice"), &Cancel::new())
        .unwrap();
    let failed = LeaseOutcome::Failed(ApiError::new(ApiErrorKind::Timeout));
    let first = reflect(&sdk, TTL);
    for _ in 0..2 {
        sdk.commit_reflection_lease(&first, &failed, "manual")
            .unwrap();
    }
    let next = reflect(&sdk, TTL);
    for _ in 0..2 {
        sdk.commit_reflection_lease(&next, &answer(EMPTY), "manual")
            .unwrap();
    }
    assert_eq!(sdk.list_model_calls().unwrap().len(), 2);
}

#[test]
fn cancelled_acquisition_preserves_expired_token() {
    let (_dir, sdk) = setup();
    sdk.record_utterance(&utterance("alice"), &Cancel::new())
        .unwrap();
    let lease = reflect(&sdk, Duration::ZERO);
    let c = Cancel::new();
    c.cancel();
    assert!(sdk.acquire_consolidation_lease(u32::MAX, TTL, &c).is_err());
    assert!(sdk.acquire_reflection_lease(u32::MAX, TTL, &c).is_err());
    assert_eq!(
        sdk.commit_reflection_lease(&lease, &answer(EMPTY), "manual")
            .unwrap()
            .result,
        ReflectionResult::NoProposal
    );
}

#[test]
fn attempts_and_admin_versions_do_not_cross_personas_or_resets() {
    let (_root, home, sdk) = setup_persona();
    let c = &Cancel::new();
    let change = AdminChange::DeleteBelief {
        belief_id: BeliefId(1),
    };
    let (_, version) = sdk.preview_admin_change_checked(&change).unwrap();
    sdk.record_utterance(&utterance("alice"), c).unwrap();
    let lease = reflect(&sdk, TTL);
    assert!(matches!(
        sdk.apply_admin_change(&change, 0),
        Err(Error::Leased)
    ));
    let attempt = lease.generate(&Fake::new(&[EMPTY]), std::num::NonZeroU32::MAX, c);
    drop(sdk);
    Persona::reset(
        &home,
        "aoi",
        ResetOptions {
            force: true,
            ..Default::default()
        },
        c,
    )
    .unwrap();
    let (_dir, other) = setup();
    let reset = Psynive::open(&home.persona_dir("aoi").unwrap()).unwrap();
    for target in [&reset, &other] {
        assert!(matches!(
            target.commit_reflection_attempt(&attempt),
            Err(Error::Invalid("generation_id"))
        ));
        assert!(matches!(
            target.apply_admin_change_checked(&change, version),
            Err(Error::Invalid("generation_id"))
        ));
        assert!(target.list_model_calls().unwrap().is_empty());
    }
}

#[test]
fn consolidation_rejects_another_generation_before_usage_or_release() {
    let (_dir, sdk) = setup();
    let (_other_dir, other) = setup();
    pair(&sdk);
    pair(&other);
    let lease = consolidate(&sdk, TTL);
    let current = consolidate(&other, TTL);
    let outcome = answer(r#"{"create":[]}"#);
    assert!(matches!(
        other.commit_consolidation_lease(&lease, &outcome, "model"),
        Err(Error::Invalid("generation_id"))
    ));
    let attempt = lease.generate(&Fake::new(&[r#"{"create":[]}"#]), &Cancel::new());
    assert!(matches!(
        other.commit_consolidation_attempt(&attempt),
        Err(Error::Invalid("generation_id"))
    ));
    assert!(other.has_active_learning_lease().unwrap());
    assert!(other.list_model_calls().unwrap().is_empty());
    for _ in 0..2 {
        other
            .commit_consolidation_lease(&current, &outcome, "model")
            .unwrap();
    }
    assert_eq!(other.list_model_calls().unwrap().len(), 1);
}

#[test]
fn failed_reservation_rolls_back_reclamation_for_both_stages() {
    let (_dir, sdk) = setup();
    consolidation::pair(&sdk);
    let c = &Cancel::new();
    sdk.record_utterance(&utterance("alice"), c).unwrap();
    let lease = reflect(&sdk, Duration::ZERO);
    sdk.db
        .execute_batch(
            "CREATE TEMP TRIGGER fail_reservation BEFORE INSERT ON learning_lease
         BEGIN SELECT RAISE(ABORT, 'reservation failed'); END;",
        )
        .unwrap();
    assert!(matches!(
        sdk.acquire_reflection_lease(u32::MAX, TTL, c),
        Err(Error::Sqlite(_))
    ));
    assert!(matches!(
        sdk.acquire_consolidation_lease(u32::MAX, TTL, c),
        Err(Error::Sqlite(_))
    ));
    assert_eq!(
        sdk.commit_reflection_lease(&lease, &answer(EMPTY), "manual")
            .unwrap()
            .result,
        ReflectionResult::NoProposal
    );
}
