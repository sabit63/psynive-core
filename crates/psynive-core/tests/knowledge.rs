use super::*;
use memnive_core::{
    Generator, GeneratorId, LlmMarkReason, LlmRequest, LlmStepOutcome as Outcome, Reply, Stage,
};
use serde_json::json;
use std::sync::Mutex;

#[derive(Default)]
pub(super) struct Fake {
    calls: Mutex<Vec<LlmRequest>>,
    invalid: bool,
    fail: bool,
}

impl Generator for Fake {
    fn provider_id(&self) -> &str {
        "test"
    }
    fn model_id(&self) -> &str {
        "fake"
    }
    fn generator_id(&self, _: Stage) -> GeneratorId {
        GeneratorId::from_bytes([1; 32])
    }
    fn input_limit_bytes(&self, _: Stage) -> u32 {
        65536
    }
    fn generate(&self, r: &LlmRequest, _: &Cancel) -> std::result::Result<Reply, ApiError> {
        self.calls.lock().unwrap().push(r.clone());
        let usage = TokenUsage {
            input_tokens: Some(12),
            ..Default::default()
        };
        if self.fail {
            return Err(ApiError {
                kind: ApiErrorKind::Connection,
                usage,
            });
        }
        let text = if self.invalid {
            "?".into()
        } else {
            match r.stage{
            Stage::Plan=>{
                let text=if r.input.contains("shared"){"Beacon shared"}else{"Beacon private"};
                json!({"claims":[{"id":"c1","text":text,"memoryIds":["m1"],"position":null,
                    "validTime":{"from":{"kind":"unknown"},"to":{"kind":"unknown"}},"occurredTime":null}]}).to_string()
            }
            Stage::Contents=>json!({"topics":[],"entities":[{"id":"e1","name":"Beacon","description":"Summary","claimIds":["c1"],"targetClaimIds":["c1"]}]}).to_string(),
            Stage::Entity=>json!({"profileId":"p1","name":null}).to_string()
        }
        };
        Ok(Reply {
            generator_id: self.generator_id(r.stage),
            text,
            usage,
            stop_reason: None,
        })
    }
}

#[test]
fn only_authorized_background_is_sent_and_claims_follow_their_evidence() {
    let (_dir, sdk) = setup();
    let c = Cancel::new();
    let fake = Fake::default();
    let step = || sdk.run_knowledge_step("x", &fake, None, &c).unwrap();
    sdk.record_note("x", "secret note", 1, None, &c).unwrap();
    sdk.record_utterance(&utterance("x"), &c).unwrap();
    sdk.record_background(
        &BeliefScope::Partner("y".into()),
        "secret y",
        None,
        None,
        &c,
    )
    .unwrap();
    assert_eq!(step(), KnowledgeReport::default());
    let own = BeliefScope::Partner("x".into());
    let shared = sdk
        .record_background(&BeliefScope::Global, "Beacon shared", None, None, &c)
        .unwrap();
    let private = sdk
        .record_background(&own, "Beacon private", None, None, &c)
        .unwrap();
    for outcome in [
        Outcome::Saved,
        Outcome::Published,
        Outcome::Saved,
        Outcome::Published,
    ] {
        let report = step();
        assert_eq!(report.outcome, Some(outcome), "{report:?}");
        assert_eq!(report.calls, 1);
        assert_eq!(report.usage[0].input_tokens, Some(12));
        assert!(!format!("{report:?}").contains("scope"));
    }
    assert_eq!(step(), KnowledgeReport::default());
    let calls = fake.calls.lock().unwrap();
    assert!(
        calls
            .iter()
            .all(|r| !r.input.contains("secret") && !r.input.contains("こんにちは"))
    );
    let search = |partner: &str| {
        sdk.search_knowledge(
            &SearchKnowledgeInput {
                partner_id: partner.into(),
                query: "Beacon".into(),
                ..Default::default()
            },
            None,
            &c,
        )
        .unwrap()
    };
    let global = KnowledgeItem {
        text: "Beacon shared".into(),
        source: MemorySource::Background(BeliefScope::Global),
        evidence: vec![shared],
    };
    assert_eq!(search("y"), std::slice::from_ref(&global));
    let items = search("x");
    assert_eq!(items.len(), 2);
    assert!(items.contains(&KnowledgeItem {
        text: "Beacon private".into(),
        source: MemorySource::Background(own.clone()),
        evidence: vec![private]
    }));
    sdk.forget_background(&own, &[private], &c).unwrap();
    assert_eq!(search("x"), [global]);
}

#[test]
fn api_failure_and_invalid_retries_have_separate_outcomes() {
    let (_dir, sdk) = setup();
    let c = Cancel::new();
    sdk.record_background(&BeliefScope::Global, "Beacon shared", None, None, &c)
        .unwrap();
    let run = |fake: &Fake| sdk.run_knowledge_step("x", fake, None, &c).unwrap();
    let failure = run(&Fake {
        fail: true,
        ..Default::default()
    });
    assert!(matches!(
        failure.outcome,
        Some(Outcome::ApiFailed(ApiError {
            kind: ApiErrorKind::Connection,
            ..
        }))
    ));
    assert_eq!(failure.usage[0].input_tokens, Some(12));
    let invalid = run(&Fake {
        invalid: true,
        ..Default::default()
    });
    assert_eq!(
        invalid.outcome,
        Some(Outcome::Marked(LlmMarkReason::InvalidResponse))
    );
    assert_eq!(invalid.invalid, 3);
    assert_eq!(invalid.calls, 3);
    assert_eq!(invalid.usage.len(), 3);
}

#[test]
fn entity_judgment_requires_background_vectors_and_permission() {
    let (_dir, sdk) = setup();
    let c = Cancel::new();
    let fake = Fake::default();
    let embedder = super::semantic::FakeEmbedder::new();
    let mut embedding = all_materials(&embedder);
    let run = |e: Option<&Embedding<'_>>| sdk.run_knowledge_step("x", &fake, e, &c).unwrap();
    for text in ["Beacon shared", "Beacon private"] {
        sdk.record_background(&BeliefScope::Global, text, None, None, &c)
            .unwrap();
        assert_eq!(run(None).outcome, Some(Outcome::Saved));
        assert_eq!(run(None).outcome, Some(Outcome::Published));
    }
    assert_eq!(run(Some(&embedding)), KnowledgeReport::default());
    for _ in 0..10 {
        if sdk.run_vector_step("x", &embedding, &c).unwrap().idle {
            break;
        }
    }
    assert_eq!(run(None), KnowledgeReport::default());
    embedding.materials.background = false;
    assert_eq!(run(Some(&embedding)), KnowledgeReport::default());
    let query = SearchKnowledgeInput {
        partner_id: "x".into(),
        query: "unrelated".into(),
        ..Default::default()
    };
    assert!(
        sdk.search_knowledge(&query, Some(&embedding), &c)
            .unwrap()
            .is_empty()
    );
    embedding.materials.background = true;
    assert_eq!(
        sdk.search_knowledge(&query, Some(&embedding), &c)
            .unwrap()
            .len(),
        2
    );
    assert_eq!(run(Some(&embedding)).outcome, Some(Outcome::Published));
    assert_eq!(
        fake.calls.lock().unwrap().last().unwrap().stage,
        Stage::Entity
    );
}
