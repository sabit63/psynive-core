use super::*;
use crate::tests::{setup_consolidation_persona, setup_persona, utterance};
use crate::{
    ApiError, ApiErrorKind, CallRequest, ConsolidationResult, Embedder, ReflectionReply,
    ReflectionRequest, TargetId, VectorTarget,
};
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
            ModelCallKind::Vector => unreachable!(),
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
        ModelCallKind::Vector => unreachable!(),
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
        .operate(|sdk| sdk.commit_reflection_lease(&lease, &LeaseOutcome::Aborted, ""))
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
    let mut attempts = 0;
    cancel.cancel();
    let attempt = lease.generate(learner.generator(generator), NonZeroU32::MAX, &cancel);
    assert!(matches!(attempt.primary, LeaseOutcome::Aborted));
    assert_eq!(commit_timeout(&attempt.primary), Duration::from_secs(5));
    let result = retry_commit(commit_timeout(&attempt.primary), || {
        attempts += 1;
        if attempts == 1 {
            return Err(memnive_core::Error::InUse.into());
        }
        persona.operate(|sdk| sdk.commit_reflection_attempt(&attempt))
    });
    assert!(matches!(
        result,
        Err(Error::Memory(memnive_core::Error::Cancelled))
    ));
    assert_eq!(attempts, 2);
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
        sdk.commit_reflection_lease(&lease, &outcome, "test")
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

type EmbedReply = mpsc::SyncSender<std::result::Result<(), ApiError>>;

struct BlockingEmbedder(mpsc::SyncSender<EmbedReply>);

impl Embedder for BlockingEmbedder {
    fn target(&self) -> VectorTarget {
        VectorTarget {
            id: TargetId::from_bytes([42; 32]),
            dimensions: 2,
            max_chars: 512,
        }
    }

    fn embed(&self, texts: &[&str], _: &Cancel) -> std::result::Result<Vec<Vec<f32>>, ApiError> {
        let (reply, response) = mpsc::sync_channel(0);
        self.0
            .send(reply)
            .expect("unexpected second embedding call");
        response.recv_timeout(Duration::from_secs(5)).unwrap()?;
        Ok(vec![vec![1.0, 0.0]; texts.len()])
    }
}

fn start_vector_step(
    persona: &Persona,
) -> (
    mpsc::Receiver<EmbedReply>,
    mpsc::Receiver<Result<LearnStep>>,
) {
    let settings = serde_json::json!({
        "vector": {
            "enabled": true, "url": "http://127.0.0.1/v1", "model": "test",
            "dimensions": 2, "max_chars": 512,
            "materials": {"conversation": true, "background": false}
        }
    });
    fs::write(persona.dir().join("models.json"), settings.to_string()).unwrap();
    let mut learner = persona
        .learner(
            Learning::Vector {
                partner_id: "alice",
            },
            &|_| None,
        )
        .unwrap()
        .unwrap();
    let (started, call) = mpsc::sync_channel(0);
    learner.test_embedder = Some(Box::new(BlockingEmbedder(started)));
    let (done, result) = mpsc::channel();
    thread::spawn(move || done.send(learner.step(&Cancel::new())).unwrap());
    (call, result)
}

fn blocked_vector_step(persona: &Persona) -> (EmbedReply, mpsc::Receiver<Result<LearnStep>>) {
    let (call, result) = start_vector_step(persona);
    // Dropping the receiver after the first call makes any re-embedding fail.
    (call.recv_timeout(Duration::from_secs(5)).unwrap(), result)
}

fn vector_report(result: mpsc::Receiver<Result<LearnStep>>) -> VectorReport {
    let step = result
        .recv_timeout(Duration::from_secs(5))
        .unwrap()
        .unwrap();
    let LearnStep::Vector(report) = step else {
        panic!("expected a vector report, got {step:?}");
    };
    assert!(!report.idle);
    assert_eq!(report.calls, 1);
    assert_eq!(report.failed, 0);
    report
}

#[test]
fn vector_embedding_allows_conversation_and_retries_only_commit() {
    let (_root, home, sdk) = setup_persona();
    let c = Cancel::new();
    sdk.record_utterance(&utterance("alice"), &c).unwrap();
    drop(sdk);
    let persona = Persona::open(&home, "aoi").unwrap();
    let (reply, result) = blocked_vector_step(&persona);
    persona
        .operate(|sdk| {
            sdk.prepare_turn_context(
                &crate::TurnContextInput {
                    partner_id: "alice".into(),
                    session_id: "new".into(),
                    query: "hello".into(),
                    belief_budget: None,
                    min_similarity: None,
                    preferred_directory: None,
                    lexical_filter: None,
                },
                None,
                &c,
            )
        })
        .unwrap();

    let held = Psynive::open(persona.dir()).unwrap();
    reply.send(Ok(())).unwrap();
    assert!(matches!(
        result.recv_timeout(Duration::from_millis(120)),
        Err(mpsc::RecvTimeoutError::Timeout)
    ));
    drop(held);
    let report = vector_report(result);
    assert_eq!(report.saved, 1);
    assert_eq!(report.api_error, None);
}

#[test]
fn vector_api_failure_returns_while_another_handle_holds_memory() {
    let (_root, home, sdk) = setup_persona();
    sdk.record_utterance(&utterance("alice"), &Cancel::new())
        .unwrap();
    drop(sdk);
    let persona = Persona::open(&home, "aoi").unwrap();
    let (reply, result) = blocked_vector_step(&persona);
    let held = Psynive::open(persona.dir()).unwrap();
    let error = ApiError::new(ApiErrorKind::Timeout);
    reply.send(Err(error)).unwrap();
    let report = vector_report(result);
    assert_eq!(report.api_error, Some(error));
    assert!(
        Persona::preview(&home, "aoi")
            .unwrap()
            .active_lease
            .is_none()
    );
    assert_eq!(report.saved, 0);
    drop(held);
}

#[test]
fn vector_commit_skips_an_utterance_forgotten_during_embedding() {
    let (_root, home, sdk) = setup_persona();
    let c = Cancel::new();
    let input = sdk.record_utterance(&utterance("alice"), &c).unwrap();
    drop(sdk);
    let persona = Persona::open(&home, "aoi").unwrap();
    let (reply, result) = blocked_vector_step(&persona);
    let forgotten = persona
        .operate(|sdk| sdk.forget_execute("alice", &[input.input_id], &c))
        .unwrap();
    assert_eq!(forgotten.memories, 1);
    reply.send(Ok(())).unwrap();
    let report = vector_report(result);
    assert_eq!(report.saved, 0);
    assert_eq!(report.api_error, None);
}

#[test]
fn deleting_vectors_during_embedding_makes_the_batch_stale() {
    let (_root, home, sdk) = setup_persona();
    let persona = Persona::open(&home, "aoi").unwrap();
    let c = Cancel::new();
    let (started, call) = mpsc::sync_channel(0);
    let embedder = BlockingEmbedder(started);
    let embedding = Embedding {
        embedder: &embedder,
        materials: crate::VectorMaterials {
            conversation: true,
            background: false,
        },
        texts_per_call: 8,
        min_similarity: None,
    };
    let target = embedder.target().id;
    sdk.record_utterance(&utterance("alice"), &c).unwrap();
    drop(sdk);

    let run = |delete| {
        let work = persona
            .operate(|sdk| sdk.prepare_vector_step("alice", &embedding, &c))
            .unwrap()
            .unwrap();
        let completed = thread::scope(|scope| {
            let worker = scope.spawn(|| work.embed(&c));
            let reply = call.recv_timeout(Duration::from_secs(5)).unwrap();
            if delete {
                let other = Psynive::open(persona.dir()).unwrap();
                assert_eq!(other.memory.delete_vectors(target, &c).unwrap(), 1);
            }
            reply.send(Ok(())).unwrap();
            worker.join().unwrap().unwrap()
        });
        persona
            .operate(|sdk| sdk.commit_vector_step(&completed))
            .unwrap()
    };
    use memnive_core::VectorStepOutcome;
    assert!(matches!(
        run(false).outcome,
        VectorStepOutcome::Saved { saved: 1, .. }
    ));
    let mut next = utterance("alice");
    next.dedupe_key = None;
    next.text = "another message".into();
    persona
        .operate(|sdk| sdk.record_utterance(&next, &c))
        .unwrap();
    assert_eq!(run(true).outcome, VectorStepOutcome::Stale);
    let sdk = Psynive::open(persona.dir()).unwrap();
    assert_eq!(sdk.memory.delete_vectors(target, &c).unwrap(), 0);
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

const PLAN: &str = r#"{"claims":[{"id":"c1","text":"Beacon shared","memoryIds":["m1"],"position":null,"validTime":{"from":{"kind":"unknown"},"to":{"kind":"unknown"}},"occurredTime":null}]}"#;

struct ReopeningGenerator {
    limit: u32,
    persona: Persona,
    result: std::result::Result<&'static str, ApiError>,
    probe: Option<std::result::Result<&'static str, ApiError>>,
    cancel_on_return: bool,
}

impl Generator for ReopeningGenerator {
    fn provider_id(&self) -> &str {
        "test"
    }
    fn model_id(&self) -> &str {
        "test"
    }
    fn generator_id(&self, _: memnive_core::Stage) -> memnive_core::GeneratorId {
        memnive_core::GeneratorId::from_bytes([1; 32])
    }
    fn input_limit_bytes(&self, _: memnive_core::Stage) -> u32 {
        self.limit
    }

    fn generate(
        &self,
        request: &memnive_core::LlmRequest,
        cancel: &Cancel,
    ) -> std::result::Result<memnive_core::Reply, ApiError> {
        self.persona.operate(Psynive::seed).unwrap();
        let result = if request.input == "memnive" {
            self.probe.expect("unexpected probe")
        } else {
            if self.cancel_on_return {
                cancel.cancel();
            }
            self.result
        };
        Ok(memnive_core::Reply {
            generator_id: self.generator_id(request.stage),
            text: result?.into(),
            usage: crate::TokenUsage {
                input_tokens: Some(12),
                ..Default::default()
            },
            stop_reason: None,
        })
    }
}

fn knowledge_learner(
    persona: &Persona,
    result: std::result::Result<&'static str, ApiError>,
) -> Learner {
    knowledge_learner_with_options(persona, result, None, result.is_err())
}

fn knowledge_learner_with_options(
    persona: &Persona,
    result: std::result::Result<&'static str, ApiError>,
    probe: Option<std::result::Result<&'static str, ApiError>>,
    cancel_on_return: bool,
) -> Learner {
    let generator = ReopeningGenerator {
        limit: 65_536,
        persona: persona.clone(),
        result,
        probe,
        cancel_on_return,
    };
    Learner {
        generation: persona.with_lease_db(crate::generation).unwrap(),
        job: Job::Knowledge("alice".into(), Box::new(generator), None),
        persona: persona.clone(),
        test_generator: None,
        test_embedder: None,
        warning: None,
    }
}

#[test]
fn knowledge_reopens_during_generation_and_accounts_for_failure_after_cancel() {
    let (_dir, home, sdk) = setup_persona();
    let persona = Persona::open(&home, "aoi").unwrap();
    let c = Cancel::new();
    sdk.record_background(&crate::BeliefScope::Global, "Beacon shared", None, None, &c)
        .unwrap();
    let scope = *sdk
        .background_scopes("alice", &c)
        .unwrap()
        .keys()
        .next()
        .unwrap();
    drop(sdk);
    let aborted = knowledge_learner(&persona, Err(ApiError::new(ApiErrorKind::Cancelled)));
    assert!(matches!(
        aborted.step(&Cancel::new()),
        Err(Error::Memory(memnive_core::Error::Cancelled))
    ));
    let failure = ApiError {
        kind: ApiErrorKind::Timeout,
        usage: crate::TokenUsage {
            input_tokens: Some(5),
            ..Default::default()
        },
    };
    let failed = knowledge_learner(&persona, Err(failure));
    let LearnStep::Knowledge(report) = failed.step(&c).unwrap() else {
        panic!()
    };
    assert!(c.is_cancelled());
    assert_eq!(report.outcome, Some(LlmStepOutcome::ApiFailed(failure)));
    assert_eq!(report.usage, [failure.usage]);
    assert_eq!(report.calls, 1);

    let c = Cancel::new();

    let contents = r#"{"topics":[],"entities":[{"id":"e1","name":"Beacon","description":"Summary","claimIds":["c1"],"targetClaimIds":["c1"]}]}"#;
    for (reply, outcome) in [
        (PLAN, LlmStepOutcome::Saved),
        (contents, LlmStepOutcome::Published),
    ] {
        let LearnStep::Knowledge(report) = knowledge_learner(&persona, Ok(reply)).step(&c).unwrap()
        else {
            panic!()
        };
        assert_eq!(report.outcome, Some(outcome));
        assert_eq!(report.calls, 1);
        assert_eq!(report.usage[0].input_tokens, Some(12));
    }
    assert!(matches!(failed.step(&c).unwrap(), LearnStep::Idle));
    assert!(
        persona
            .operate(|sdk| sdk.llm_usage(Default::default(), &c))
            .unwrap()
            .is_empty()
    );
    let usage = persona
        .operate(|sdk| Ok(sdk.memory.llm_usage(scope, Default::default(), &c)?))
        .unwrap();
    assert_eq!(usage.iter().map(|row| row.calls).sum::<u64>(), 3);
    assert_eq!(
        usage
            .iter()
            .find(|row| !row.completed)
            .unwrap()
            .input_tokens,
        5
    );
}

#[test]
fn knowledge_retries_invalid_replies_with_separate_usage() {
    let (_dir, home, sdk) = setup_persona();
    let c = Cancel::new();
    sdk.record_background(&crate::BeliefScope::Global, "Beacon shared", None, None, &c)
        .unwrap();
    drop(sdk);
    let learner = knowledge_learner(&Persona::open(&home, "aoi").unwrap(), Ok("?"));
    let LearnStep::Knowledge(report) = learner.step(&c).unwrap() else {
        panic!()
    };
    assert_eq!(
        report.outcome,
        Some(LlmStepOutcome::Marked(LlmMarkReason::InvalidResponse))
    );
    assert_eq!(
        (report.calls, report.invalid, report.usage.len()),
        (3, 3, 3)
    );
}

fn rejection(status: u16) -> ApiError {
    ApiError {
        kind: ApiErrorKind::HttpStatus(status),
        usage: crate::TokenUsage {
            input_tokens: Some(5),
            ..Default::default()
        },
    }
}

#[test]
fn knowledge_confirmed_rejection_marks_one_item_and_allows_progress() {
    for status in [400, 413, 422] {
        let (_dir, home, sdk) = setup_persona();
        let c = Cancel::new();
        let persona = Persona::open(&home, "aoi").unwrap();
        sdk.record_background(&crate::BeliefScope::Global, "Beacon shared", None, None, &c)
            .unwrap();
        let scope = *sdk
            .background_scopes("alice", &c)
            .unwrap()
            .keys()
            .next()
            .unwrap();
        drop(sdk);
        let learner = knowledge_learner_with_options(
            &persona,
            Err(rejection(status)),
            Some(Ok("discard")),
            false,
        );
        let LearnStep::Knowledge(report) = learner.step(&c).unwrap() else {
            panic!()
        };
        assert_eq!(
            report.outcome,
            Some(LlmStepOutcome::Marked(LlmMarkReason::InputRejected(status)))
        );
        assert_eq!((report.calls, report.invalid), (2, 0));
        assert_eq!(
            report
                .usage
                .iter()
                .map(|u| u.input_tokens)
                .collect::<Vec<_>>(),
            [Some(5), Some(12)]
        );
        let usage = persona
            .operate(|sdk| Ok(sdk.memory.llm_usage(scope, Default::default(), &c)?))
            .unwrap();
        assert_eq!(usage.iter().map(|r| r.calls).sum::<u64>(), 2);
        assert_eq!(usage.iter().map(|r| r.input_tokens).sum::<u64>(), 17);
        assert!(matches!(learner.step(&c).unwrap(), LearnStep::Idle));
        persona
            .operate(|sdk| {
                sdk.record_background(
                    &crate::BeliefScope::Partner("alice".into()),
                    "Beacon shared",
                    None,
                    None,
                    &c,
                )
            })
            .unwrap();
        let LearnStep::Knowledge(next) = knowledge_learner(&persona, Ok(PLAN)).step(&c).unwrap()
        else {
            panic!()
        };
        assert_eq!(next.outcome, Some(LlmStepOutcome::Saved));
    }
}

#[test]
fn knowledge_failed_probe_preserves_original_error_and_releases_work() {
    let (_dir, home, sdk) = setup_persona();
    let c = Cancel::new();
    let persona = Persona::open(&home, "aoi").unwrap();
    sdk.record_background(&crate::BeliefScope::Global, "Beacon shared", None, None, &c)
        .unwrap();
    drop(sdk);
    let original = rejection(400);
    let probe = rejection(422);
    let learner = knowledge_learner_with_options(&persona, Err(original), Some(Err(probe)), false);
    let LearnStep::Knowledge(report) = learner.step(&c).unwrap() else {
        panic!()
    };
    assert_eq!(report.outcome, Some(LlmStepOutcome::ApiFailed(original)));
    assert_eq!((report.calls, report.invalid), (2, 0));
    assert_eq!(report.usage, [original.usage, probe.usage]);
    let LearnStep::Knowledge(next) = knowledge_learner(&persona, Ok(PLAN)).step(&c).unwrap() else {
        panic!()
    };
    assert_eq!(next.outcome, Some(LlmStepOutcome::Saved));
}

#[test]
fn knowledge_cancellation_bounds_release_and_interrupts_lease_wait() {
    assert_eq!(knowledge_commit_timeout(None), Duration::from_secs(5));
    let (_dir, home, _held) = setup_persona();
    let persona = Persona::open(&home, "aoi").unwrap();
    let cancel = Cancel::new();
    let mut attempts = 0;
    let result = retry_knowledge_lease(&cancel, || {
        attempts += 1;
        assert_eq!(attempts, 1, "retried a cancelled lease");
        let error = persona.operate(Psynive::seed).unwrap_err();
        assert!(error.is_in_use());
        cancel.cancel();
        Err::<(), _>(error)
    });
    assert!(matches!(
        result,
        Err(Error::Memory(memnive_core::Error::Cancelled))
    ));
}

#[test]
fn knowledge_cancellation_after_invalid_reply_commits_without_calling_again() {
    let (_dir, home, sdk) = setup_persona();
    let c = Cancel::new();
    let persona = Persona::open(&home, "aoi").unwrap();
    sdk.record_background(&crate::BeliefScope::Global, "Beacon shared", None, None, &c)
        .unwrap();
    drop(sdk);
    let learner = knowledge_learner_with_options(&persona, Ok("?"), None, true);
    assert!(matches!(
        learner.step(&c),
        Err(Error::Memory(memnive_core::Error::Cancelled))
    ));
    // The first rejection counted. Only two calls remain before the failure mark.
    let LearnStep::Knowledge(report) = knowledge_learner(&persona, Ok("?"))
        .step(&Cancel::new())
        .unwrap()
    else {
        panic!()
    };
    assert_eq!((report.calls, report.invalid), (2, 2));
    assert_eq!(
        report.outcome,
        Some(LlmStepOutcome::Marked(LlmMarkReason::InvalidResponse))
    );
}

#[test]
fn reflection_exclusions_skip_the_oldest_partner_without_marking_it() {
    let (_root, home, sdk) = setup_persona();
    let cancel = Cancel::new();
    let alice = sdk.record_utterance(&utterance("alice"), &cancel).unwrap();
    let bob = sdk.record_utterance(&utterance("bob"), &cancel).unwrap();
    drop(sdk);
    let persona = Persona::open(&home, "aoi").unwrap();
    let (learner, calls) = learner_for(&persona, ModelCallKind::Reflection);
    let LearnStep::Reflection(run) = learner
        .step_excluding_partners(&cancel, NonZeroU32::MIN, &["alice"])
        .unwrap()
    else {
        panic!("expected Bob's reflection")
    };
    assert_eq!(run.partner_id, "bob");
    assert_eq!(run.targets, [bob.trace_id]);
    assert!(matches!(
        learner
            .step_excluding_partners(&Cancel::new(), NonZeroU32::MIN, &["alice"])
            .unwrap(),
        LearnStep::Idle
    ));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let sdk = Psynive::open(persona.dir()).unwrap();
    assert_eq!(sdk.list_traces("alice").unwrap(), [alice]);
    assert!(sdk.list_traces("bob").unwrap()[0].reviewed_at.is_some());
    let status = sdk.reflection_status().unwrap();
    assert_eq!(status.pending_traces, 1);
    assert!(
        status.failures.is_empty()
            && status.too_large.is_empty()
            && status.input_rejected.is_empty()
    );
    assert!(status.lease.is_none());
}

#[test]
fn vector_lease_blocks_other_embeddings_and_removal_but_allows_reflection() {
    let (_root, home, sdk) = setup_persona();
    let cancel = Cancel::new();
    sdk.record_utterance(&utterance("alice"), &cancel).unwrap();
    drop(sdk);
    let persona = Persona::open(&home, "aoi").unwrap();
    let (reply, result) = blocked_vector_step(&persona);
    let info = Persona::preview(&home, "aoi")
        .unwrap()
        .active_lease
        .unwrap();
    assert_eq!(info.kind, ModelCallKind::Vector);
    for partner_id in ["alice", "bob"] {
        let mut other = persona
            .learner(Learning::Vector { partner_id }, &|_| None)
            .unwrap()
            .unwrap();
        let (started, receiver) = mpsc::sync_channel(0);
        drop(receiver);
        other.test_embedder = Some(Box::new(BlockingEmbedder(started)));
        assert!(matches!(other.step(&cancel).unwrap(),
            LearnStep::Leased { kind: ModelCallKind::Vector, expires_at } if expires_at == info.expires_at));
    }
    assert!(matches!(
        Persona::delete(&home, "aoi", false),
        Err(Error::Leased)
    ));
    for drop_backgrounds in [false, true] {
        let options = crate::ResetOptions {
            drop_backgrounds,
            force: false,
        };
        assert!(matches!(
            Persona::reset(&home, "aoi", options, &cancel),
            Err(Error::Leased)
        ));
    }
    let AcquireReflection::Acquired(lease) = persona
        .operate(|sdk| sdk.acquire_reflection_lease(u32::MAX, Duration::from_secs(60), &cancel))
        .unwrap()
    else {
        panic!("reflection should be independent")
    };
    persona
        .operate(|sdk| sdk.commit_reflection_lease(&lease, &LeaseOutcome::Aborted, ""))
        .unwrap();
    reply.send(Ok(())).unwrap();
    assert_eq!(vector_report(result).saved, 1);
    assert!(
        Persona::preview(&home, "aoi")
            .unwrap()
            .active_lease
            .is_none()
    );
}

#[test]
fn cancelled_embedding_releases_its_lease() {
    let (_root, home, sdk) = setup_persona();
    sdk.record_utterance(&utterance("alice"), &Cancel::new())
        .unwrap();
    drop(sdk);
    let persona = Persona::open(&home, "aoi").unwrap();
    let (reply, result) = blocked_vector_step(&persona);
    let held = rusqlite::Connection::open(persona.dir().join("persona.db")).unwrap();
    held.execute_batch("BEGIN IMMEDIATE").unwrap();
    reply
        .send(Err(ApiError::new(ApiErrorKind::Cancelled)))
        .unwrap();
    assert!(matches!(
        result.recv_timeout(Duration::from_millis(100)),
        Err(mpsc::RecvTimeoutError::Timeout)
    ));
    held.execute_batch("ROLLBACK").unwrap();
    assert!(matches!(
        result.recv_timeout(Duration::from_secs(5)).unwrap(),
        Err(Error::Memory(memnive_core::Error::Cancelled))
    ));
    assert!(
        Persona::preview(&home, "aoi")
            .unwrap()
            .active_lease
            .is_none()
    );
}

#[test]
fn expired_vector_worker_cannot_commit_or_release_a_replacement_lease() {
    let (_root, home, sdk) = setup_persona();
    sdk.record_utterance(&utterance("alice"), &Cancel::new())
        .unwrap();
    drop(sdk);
    let persona = Persona::open(&home, "aoi").unwrap();
    let (old_reply, old_result) = blocked_vector_step(&persona);
    persona
        .with_lease_db(|db| {
            db.execute("UPDATE vector_lease SET expires_at = 0", [])?;
            Ok(())
        })
        .unwrap();
    let (new_reply, new_result) = blocked_vector_step(&persona);
    old_reply.send(Ok(())).unwrap();
    assert!(matches!(
        old_result.recv_timeout(Duration::from_secs(5)).unwrap(),
        Err(Error::Leased)
    ));
    assert_eq!(
        Persona::preview(&home, "aoi")
            .unwrap()
            .active_lease
            .unwrap()
            .kind,
        ModelCallKind::Vector
    );
    new_reply.send(Ok(())).unwrap();
    assert_eq!(vector_report(new_result).saved, 1);
}

#[test]
fn vector_probe_renews_the_lease_without_opening_memory() {
    let (_root, home, sdk) = setup_persona();
    sdk.record_utterance(&utterance("alice"), &Cancel::new())
        .unwrap();
    drop(sdk);
    let persona = Persona::open(&home, "aoi").unwrap();
    let (calls, result) = start_vector_step(&persona);
    let first = calls.recv_timeout(Duration::from_secs(5)).unwrap();
    let held = Psynive::open(persona.dir()).unwrap();
    held.db
        .execute(
            "UPDATE vector_lease SET expires_at = acquired_at + 30000",
            [],
        )
        .unwrap();
    first.send(Err(rejection(413))).unwrap();
    let probe = calls.recv_timeout(Duration::from_secs(5)).unwrap();
    let lease = Persona::preview(&home, "aoi")
        .unwrap()
        .active_lease
        .unwrap();
    assert!(lease.expires_at - lease.acquired_at >= 750_000);
    drop(held);
    probe.send(Ok(())).unwrap();
    let LearnStep::Vector(report) = result
        .recv_timeout(Duration::from_secs(5))
        .unwrap()
        .unwrap()
    else {
        panic!("expected a probe report")
    };
    assert_eq!(report.calls, 2);
    assert_eq!(report.failed, 1);
    assert!(
        Persona::preview(&home, "aoi")
            .unwrap()
            .active_lease
            .is_none()
    );
}

#[test]
fn cancelled_oversized_knowledge_input_remains_eligible() {
    let (_dir, home, sdk) = setup_persona();
    let cancel = Cancel::new();
    sdk.record_background(
        &crate::BeliefScope::Global,
        "Beacon shared",
        None,
        None,
        &cancel,
    )
    .unwrap();
    let generator = ReopeningGenerator {
        limit: 1,
        persona: Persona::open(&home, "aoi").unwrap(),
        result: Ok(PLAN),
        probe: None,
        cancel_on_return: false,
    };
    let work = sdk
        .lease_knowledge("alice", &generator, None, &cancel)
        .unwrap()
        .unwrap();
    assert!(work.request.is_none());
    cancel.cancel();
    assert!(
        sdk.commit_knowledge(&work, None, &cancel)
            .unwrap_err()
            .is_cancelled()
    );
    let next = sdk
        .lease_knowledge("alice", &generator, None, &Cancel::new())
        .unwrap()
        .unwrap();
    assert_eq!(work.work_hash, next.work_hash);
    assert!(next.request.is_none());
    assert_eq!(
        sdk.commit_knowledge(&next, None, &Cancel::new()).unwrap(),
        Some(LlmStepOutcome::Marked(LlmMarkReason::InputTooLarge))
    );
}

#[test]
fn direct_vector_step_retires_expired_worker_even_when_idle() {
    let (_dir, home, sdk) = setup_persona();
    sdk.record_utterance(&utterance("alice"), &Cancel::new())
        .unwrap();
    drop(sdk);
    let persona = Persona::open(&home, "aoi").unwrap();
    let (reply, result) = blocked_vector_step(&persona);
    persona
        .operate(|sdk| {
            sdk.db
                .execute("UPDATE vector_lease SET expires_at = 0", [])?;
            let embedding = Embedding {
                embedder: &BlockingEmbedder(mpsc::sync_channel(0).0),
                materials: crate::VectorMaterials {
                    conversation: true,
                    background: false,
                },
                texts_per_call: 8,
                min_similarity: None,
            };
            assert_eq!(
                sdk.run_vector_step("bob", &embedding, &Cancel::new())?
                    .calls,
                0
            );
            Ok(())
        })
        .unwrap();
    reply.send(Ok(())).unwrap();
    assert!(matches!(
        result.recv_timeout(Duration::from_secs(5)).unwrap(),
        Err(Error::Leased)
    ));
}

#[test]
fn failed_vector_release_preserves_paid_result_until_expiry() {
    let (_root, home, sdk) = setup_persona();
    sdk.record_utterance(&utterance("alice"), &Cancel::new())
        .unwrap();
    sdk.db.execute_batch("CREATE TRIGGER block_release BEFORE DELETE ON vector_lease BEGIN SELECT raise(ABORT,'blocked'); END;").unwrap();
    drop(sdk);
    let persona = Persona::open(&home, "aoi").unwrap();
    let (reply, result) = blocked_vector_step(&persona);
    reply.send(Ok(())).unwrap();
    assert_eq!(vector_report(result).saved, 1);
    persona
        .operate(|sdk| {
            assert!(sdk.reclaim_vector_lease()?.is_some());
            sdk.db.execute_batch(
                "DROP TRIGGER block_release; UPDATE vector_lease SET expires_at = 0;",
            )?;
            assert!(sdk.reclaim_vector_lease()?.is_none());
            Ok(())
        })
        .unwrap();
}

#[test]
fn unsent_steps_release_while_conversation_still_holds_memory() {
    struct Deny(mpsc::Sender<mpsc::Sender<()>>);
    impl ReflectionGenerator for Deny {
        fn model_id(&self) -> &str {
            "test"
        }
        fn input_limit_bytes(&self) -> u32 {
            u32::MAX
        }
        fn permit(&self, _: &CallRequest<'_>) -> bool {
            let (resume, wait) = mpsc::channel();
            self.0.send(resume).unwrap();
            wait.recv().unwrap();
            false
        }
        fn generate(
            &self,
            _: &ReflectionRequest,
            _: &Cancel,
        ) -> std::result::Result<ReflectionReply, ApiError> {
            panic!("unsent request")
        }
    }

    let (_root, persona) = setup_consolidation_persona();
    persona
        .operate(|sdk| sdk.record_utterance(&utterance("carol"), &Cancel::new()))
        .unwrap();
    for kind in [ModelCallKind::Reflection, ModelCallKind::Consolidation] {
        for abort in [true, false] {
            let (mut learner, _) = learner_for(&persona, kind);
            let (ready, waiting) = mpsc::channel();
            learner.test_generator = Some(Box::new(Deny(ready)));
            let cancel = Cancel::new();
            let flag = cancel.clone();
            let worker = thread::spawn(move || learner.step(&flag));
            let resume = waiting.recv_timeout(Duration::from_secs(5)).unwrap();
            let sdk = Psynive::open(persona.dir()).unwrap();
            assert_eq!(sdk.active_lease().unwrap().unwrap().kind, kind);
            if abort {
                cancel.cancel();
            }
            resume.send(()).unwrap();
            let result = worker.join().unwrap();
            if abort {
                assert!(result.unwrap_err().is_cancelled());
            } else {
                match result.unwrap() {
                    LearnStep::Reflection(run) => {
                        assert!(matches!(run.result, ReflectionResult::NotPermitted))
                    }
                    LearnStep::Consolidation(run) => {
                        assert_eq!(run.result, ConsolidationResult::NotPermitted)
                    }
                    other => panic!("unexpected step {other:?}"),
                }
            }
            assert!(sdk.active_lease().unwrap().is_none());
        }
    }
}

#[test]
fn learner_rejects_reused_folder_before_generation() {
    let (_root, home, sdk) = setup_persona();
    drop(sdk);
    let persona = Persona::open(&home, "aoi").unwrap();
    let (learner, calls) = learner_for(&persona, ModelCallKind::Reflection);
    let c = &Cancel::new();
    Persona::reset(&home, "aoi", crate::ResetOptions::default(), c).unwrap();
    assert!(matches!(
        learner.step(c),
        Err(Error::Invalid("generation_id"))
    ));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}
