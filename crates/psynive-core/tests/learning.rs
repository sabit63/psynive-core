use super::*;
use crate::tests::{setup_consolidation_persona, setup_persona, utterance};
use crate::{ApiError, ApiErrorKind, ConsolidationResult, ReflectionReply, ReflectionRequest};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
    mpsc,
};

#[test]
fn models_json_preserves_values_and_allows_keys_in_separate_objects() {
    let bytes = br#"{"reflection":{"items":[{"x":-1},{"x":1.5},null,true,"text",2]}}"#;
    let models = ModelsJson::parse(bytes).unwrap();
    let expected: Value = serde_json::from_slice(bytes).unwrap();
    assert_eq!(
        models
            .section::<Value>(Learning::Reflection)
            .unwrap()
            .unwrap(),
        expected["reflection"]
    );
}

#[test]
fn models_json_rejects_duplicate_sections() {
    let bytes = br#"{"reflection":{},"reflection":null}"#;
    assert!(matches!(ModelsJson::parse(bytes), Err(Error::Json(_))));
}

#[test]
fn models_json_rejects_duplicate_nested_keys() {
    for bytes in [
        br#"{"reflection":{"enabled":true,"enabled":false}}"#.as_slice(),
        br#"{"other":[{"key":1,"\u006bey":2}]}"#,
    ] {
        assert!(matches!(ModelsJson::parse(bytes), Err(Error::Json(_))));
    }
}

struct ContendedGenerator {
    persona: Persona,
    calls: Arc<AtomicUsize>,
    kind: ModelCallKind,
}

impl ReflectionGenerator for ContendedGenerator {
    fn model_id(&self) -> &str {
        "test"
    }

    fn input_limit_bytes(&self) -> u32 {
        u32::MAX
    }

    fn permit(&self, call: &CallRequest<'_>) -> bool {
        let sdk = Psynive::open(self.persona.dir()).unwrap();
        let info = sdk.reflection_status().unwrap().lease.unwrap();
        assert_eq!(call.kind, self.kind);
        assert_eq!(info.kind, self.kind);
        assert_eq!(
            info.expires_at - info.acquired_at,
            if self.kind == ModelCallKind::Reflection {
                726_000
            } else {
                723_000
            }
        );
        true
    }

    fn generate(
        &self,
        _: &ReflectionRequest,
        cancel: &Cancel,
    ) -> std::result::Result<ReflectionReply, ApiError> {
        assert_eq!(self.calls.fetch_add(1, Ordering::SeqCst), 0);
        let persona = self.persona.clone();
        let (ready, held) = mpsc::sync_channel(0);
        thread::spawn(move || {
            let _sdk = Psynive::open(persona.dir()).unwrap();
            ready.send(()).unwrap();
            thread::sleep(Duration::from_millis(120));
        });
        held.recv().unwrap();
        assert!(matches!(Psynive::open(self.persona.dir()), Err(e) if e.is_in_use()));
        let text = match self.kind {
            ModelCallKind::Reflection => {
                // Cancellation after a reply is available must not interrupt commit retries.
                cancel.cancel();
                r#"{"beliefs":[],"values":[],"archive":[],"links":[]}"#
            }
            ModelCallKind::Consolidation => r#"{"create":[]}"#,
        };
        Ok(ReflectionReply {
            text: text.into(),
            stop_reason: None,
            usage: Default::default(),
        })
    }
}

fn learner_for(persona: &Persona, kind: ModelCallKind) -> (Learner, Arc<AtomicUsize>) {
    let settings = serde_json::json!({
        (kind.as_str()): {
            "enabled": true, "provider": "anthropic", "model": "test", "api_key_env": "KEY",
            "timeout_secs": 3, "input_limit_bytes": 64000
        }
    });
    fs::write(persona.dir().join("models.json"), settings.to_string()).unwrap();
    let job = match kind {
        ModelCallKind::Reflection => Learning::Reflection,
        ModelCallKind::Consolidation => Learning::Consolidation,
    };
    let mut learner = persona
        .learner(job, &|_| Some("test-key".into()))
        .unwrap()
        .unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    learner.test_generator = Some(Box::new(ContendedGenerator {
        persona: persona.clone(),
        calls: calls.clone(),
        kind,
    }));
    (learner, calls)
}

#[test]
fn cancelled_step_retries_only_commit_and_records_the_reply() {
    let (_root, home, sdk) = setup_persona();
    let cancel = Cancel::new();
    sdk.record_utterance(&utterance("alice"), &cancel).unwrap();
    let persona = Persona::open(&home, "aoi").unwrap();
    let (learner, calls) = learner_for(&persona, ModelCallKind::Reflection);
    assert!(learner.step(&cancel).unwrap_err().is_in_use());
    let AcquireReflection::Acquired(lease) = sdk
        .acquire_reflection_lease(u32::MAX, Duration::from_secs(60), &cancel)
        .unwrap()
    else {
        panic!()
    };
    drop(sdk);
    assert!(matches!(
        learner.step(&cancel).unwrap(),
        LearnStep::Leased { .. }
    ));
    persona
        .operate(|sdk| sdk.commit_reflection_lease(&lease, LeaseOutcome::Aborted, ""))
        .unwrap();
    let LearnStep::Reflection(run) = learner.step(&cancel).unwrap() else {
        panic!()
    };
    assert!(cancel.is_cancelled());
    assert_eq!(run.result, ReflectionResult::NoProposal);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(persona.operate(Psynive::list_model_calls).unwrap().len(), 1);
    assert!(matches!(
        learner.step(&Cancel::new()).unwrap(),
        LearnStep::Idle
    ));
}

#[test]
fn consolidation_step_releases_the_store_during_permit_and_generation() {
    let (_root, persona) = setup_consolidation_persona();
    let (learner, calls) = learner_for(&persona, ModelCallKind::Consolidation);
    let cancel = Cancel::new();
    let LearnStep::Consolidation(run) = learner.step(&cancel).unwrap() else {
        panic!("expected a consolidation run")
    };
    assert_eq!(run.result, ConsolidationResult::NoProposal);
    assert!(matches!(learner.step(&cancel).unwrap(), LearnStep::Idle));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let log = persona.operate(Psynive::list_model_calls).unwrap();
    assert_eq!(log.len(), 1);
    assert_eq!(log[0].kind, ModelCallKind::Consolidation);
    assert_eq!(log[0].outcome, "no_proposal");
    assert!(
        persona
            .operate(Psynive::reflection_status)
            .unwrap()
            .lease
            .is_none()
    );
}

#[test]
fn aborted_step_retries_release_before_returning_cancellation() {
    let (_root, home, sdk) = setup_persona();
    let cancel = Cancel::new();
    sdk.record_utterance(&utterance("alice"), &cancel).unwrap();
    let AcquireReflection::Acquired(lease) = sdk
        .acquire_reflection_lease(u32::MAX, Duration::from_secs(60), &cancel)
        .unwrap()
    else {
        panic!("expected a lease")
    };
    drop(sdk);
    let persona = Persona::open(&home, "aoi").unwrap();
    let (learner, calls) = learner_for(&persona, ModelCallKind::Reflection);
    let Job::Reflection(generator) = &learner.job else {
        panic!()
    };
    let call = CallRequest {
        kind: ModelCallKind::Reflection,
        partner_id: Some(lease.material().partner_id()),
        request: lease.material().request(),
    };
    let attempts = std::cell::Cell::new(0);
    cancel.cancel();
    let result = learner.generate_and_commit(generator, call, &cancel, |sdk, outcome| {
        assert!(matches!(outcome, LeaseOutcome::Aborted));
        assert_eq!(commit_timeout(outcome), Duration::from_secs(5));
        attempts.set(attempts.get() + 1);
        if attempts.get() == 1 {
            return Err(memnive_core::Error::InUse.into());
        }
        sdk.commit_reflection_ref(&lease, outcome, "test")
            .map(LearnStep::Reflection)
    });
    assert!(matches!(
        result,
        Err(Error::Memory(memnive_core::Error::Cancelled))
    ));
    assert_eq!(attempts.get(), 2);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert!(
        persona
            .operate(Psynive::reflection_status)
            .unwrap()
            .lease
            .is_none()
    );
    assert!(
        persona
            .operate(Psynive::list_model_calls)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn reflection_lease_survives_contention_through_the_commit_wait() {
    let (_root, _home, sdk) = setup_persona();
    let cancel = Cancel::new();
    sdk.record_utterance(&utterance("alice"), &cancel).unwrap();
    let AcquireReflection::Acquired(lease) = sdk
        .acquire_reflection_lease(u32::MAX, lease_ttl(2 * 3), &cancel)
        .unwrap()
    else {
        panic!("expected a lease")
    };
    let info = sdk.active_lease().unwrap().unwrap();
    let outcome = LeaseOutcome::Reply(ReflectionReply {
        text: r#"{"beliefs":[],"values":[],"archive":[],"links":[]}"#.into(),
        stop_reason: None,
        usage: Default::default(),
    });
    let mut contended = true;
    let run = retry_commit(commit_timeout(&outcome), || {
        if contended {
            contended = false;
            return Err(memnive_core::Error::InUse.into());
        }
        // Simulate a competing worker just before the 660s wait ends.
        let now = info.acquired_at + 6_000 + 659_000;
        assert_eq!(sdk.reclaim_lease_at(now)?.as_ref(), Some(&info));
        sdk.commit_reflection_ref(&lease, &outcome, "test")
    })
    .unwrap();
    assert_eq!(run.result, ReflectionResult::NoProposal);
}

#[test]
fn commit_wait_depends_on_whether_the_model_was_called() {
    let reply = LeaseOutcome::Reply(ReflectionReply {
        text: String::new(),
        stop_reason: None,
        usage: Default::default(),
    });
    let failed = LeaseOutcome::Failed(ApiError::new(ApiErrorKind::Timeout));
    for outcome in [reply, failed] {
        assert_eq!(commit_timeout(&outcome), Duration::from_secs(660));
    }
    for outcome in [LeaseOutcome::Aborted, LeaseOutcome::NotPermitted] {
        assert_eq!(commit_timeout(&outcome), Duration::from_secs(5));
    }
}

#[test]
fn exhausted_commit_wait_is_not_retryable_as_a_step() {
    let err =
        retry_commit::<()>(Duration::ZERO, || Err(memnive_core::Error::InUse.into())).unwrap_err();
    assert!(matches!(err, Error::CommitInUse));
    assert!(!err.is_in_use());
}

#[test]
fn vector_materials_require_an_object_with_unique_fields() {
    let job = Learning::Vector {
        partner_id: "alice",
    };
    for materials in [
        "[true,false]",
        r#"{"conversation":true,"background":false,"background":true}"#,
    ] {
        let vector = format!(
            r#"{{"enabled":true,"url":"http://localhost","model":"test","dimensions":2,"max_chars":100,"materials":{materials}}}"#
        );
        assert!(
            serde_json::from_str::<VectorSettings>(&vector).is_err(),
            "{vector}"
        );
        let source = format!(r#"{{"vector":{vector}}}"#);
        assert!(
            matches!(
                ModelsJson::parse(source.as_bytes())
                    .and_then(|models| models.section::<VectorSettings>(job)),
                Err(Error::Json(_))
            ),
            "{source}"
        );
    }
}

#[test]
fn learner_releases_both_calls_and_retries_only_the_probe_commit() {
    struct Check {
        persona: Persona,
        permits: Arc<AtomicUsize>,
        calls: Arc<AtomicUsize>,
    }
    impl ReflectionGenerator for Check {
        fn model_id(&self) -> &str {
            "test"
        }
        fn input_limit_bytes(&self) -> u32 {
            64000
        }
        fn permit(&self, call: &CallRequest<'_>) -> bool {
            let info = self
                .persona
                .operate(Psynive::reflection_status)
                .unwrap()
                .lease
                .unwrap();
            assert_eq!(info.expires_at - info.acquired_at, 726_000);
            assert_eq!(call.partner_id, Some("alice"));
            self.permits.fetch_add(1, Ordering::SeqCst);
            true
        }
        fn generate(
            &self,
            r: &ReflectionRequest,
            _: &Cancel,
        ) -> std::result::Result<ReflectionReply, ApiError> {
            assert!(
                self.persona
                    .operate(Psynive::reflection_status)
                    .unwrap()
                    .lease
                    .is_some()
            );
            self.calls.fetch_add(1, Ordering::SeqCst);
            if r.input != "psynive" {
                return Err(ApiError::new(ApiErrorKind::HttpStatus(400)));
            }
            let persona = self.persona.clone();
            let (send, recv) = mpsc::sync_channel(0);
            thread::spawn(move || {
                let _sdk = Psynive::open(persona.dir()).unwrap();
                send.send(()).unwrap();
                thread::sleep(Duration::from_millis(120));
            });
            recv.recv().unwrap();
            Ok(ReflectionReply {
                text: "ignored".into(),
                usage: Default::default(),
                stop_reason: None,
            })
        }
    }
    let (_root, home, sdk) = setup_persona();
    let c = Cancel::new();
    sdk.record_utterance(&utterance("alice"), &c).unwrap();
    drop(sdk);
    let persona = Persona::open(&home, "aoi").unwrap();
    let (mut learner, calls) = learner_for(&persona, ModelCallKind::Reflection);
    let permits = Arc::new(AtomicUsize::new(0));
    learner.test_generator = Some(Box::new(Check {
        persona: persona.clone(),
        permits: permits.clone(),
        calls: calls.clone(),
    }));
    for n in [1, 2] {
        let LearnStep::Reflection(run) = learner
            .step_with_call_budget(&c, NonZeroU32::new(n).unwrap())
            .unwrap()
        else {
            panic!()
        };
        assert_eq!(run.calls(), n);
        if n == 1 {
            assert_eq!(
                run.result,
                ReflectionResult::Failed(ApiErrorKind::HttpStatus(400))
            );
            assert_eq!(
                run.probe.as_deref(),
                Some(&crate::ProbeOutcome::BudgetExhausted)
            );
        } else {
            assert_eq!(run.result, ReflectionResult::InputRejected(400));
        }
    }
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    assert_eq!(permits.load(Ordering::SeqCst), 3);
    assert_eq!(persona.operate(Psynive::list_model_calls).unwrap().len(), 3);
}
