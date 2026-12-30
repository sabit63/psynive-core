use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

pub(super) struct FakeEmbedder(AtomicUsize, std::sync::Mutex<Vec<String>>, u8);

#[test]
fn embedding_similarity_default_is_overridden_by_search_input() {
    let (_dir, sdk) = setup();
    let fake = FakeEmbedder::new();
    let cancel = Cancel::new();
    let id = sdk
        .record_background(
            &BeliefScope::Global,
            "引っ越しを考えている",
            None,
            None,
            &cancel,
        )
        .unwrap();
    vectorize(&sdk, "alice", &fake);
    let mut embedding = all_materials(&fake);
    embedding.min_similarity = Some(0.9);
    let mut input = SearchMemoriesInput {
        partner_id: "alice".into(),
        query: "住まいについて".into(),
        ..Default::default()
    };
    let search = |input: &SearchMemoriesInput, embedding: &Embedding<'_>| {
        sdk.search_memories(input, Some(embedding), &cancel)
            .unwrap()
    };
    assert!(search(&input, &embedding).items.is_empty());

    input.min_similarity = Some(0.7);
    assert_eq!(search(&input, &embedding).items[0].input_id, id);

    input.min_similarity = None;
    embedding.min_similarity = Some(0.7);
    assert_eq!(search(&input, &embedding).items[0].input_id, id);
}

impl FakeEmbedder {
    pub(super) fn new() -> Self {
        Self(AtomicUsize::new(0), std::sync::Mutex::new(Vec::new()), 42)
    }

    fn calls(&self) -> usize {
        self.0.load(Ordering::SeqCst)
    }

    fn reset(&self) {
        self.0.store(0, Ordering::SeqCst);
    }

    fn vector(text: &str) -> Vec<f32> {
        if text == "zero" {
            vec![0.0, 0.0]
        } else if text.contains("引っ越し") {
            vec![1.0, 0.0]
        } else if text.contains("住まい") {
            vec![0.8, 0.6]
        } else {
            vec![0.0, 1.0]
        }
    }
}

impl Embedder for FakeEmbedder {
    fn target(&self) -> VectorTarget {
        VectorTarget {
            id: TargetId::from_bytes([self.2; 32]),
            dimensions: 2,
            max_chars: 512,
        }
    }

    fn embed(&self, texts: &[&str], _: &Cancel) -> std::result::Result<Vec<Vec<f32>>, ApiError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        self.1
            .lock()
            .unwrap()
            .extend(texts.iter().map(|text| (*text).to_owned()));
        Ok(texts.iter().map(|text| Self::vector(text)).collect())
    }
}

fn prepare(
    sdk: &Psynive,
    partner: &str,
    query: &str,
    embedder: Option<&Embedding<'_>>,
) -> TurnContext {
    sdk.prepare_turn_context(
        &TurnContextInput {
            partner_id: partner.into(),
            session_id: "now".into(),
            query: query.into(),
            belief_budget: None,
            min_similarity: None,
            preferred_directory: None,
            lexical_filter: None,
        },
        embedder,
        &Cancel::new(),
    )
    .unwrap()
}

pub(super) fn vectorize(sdk: &Psynive, partner: &str, embedder: &dyn Embedder) {
    for _ in 0..20 {
        if sdk
            .run_vector_step(partner, &all_materials(embedder), &Cancel::new())
            .unwrap()
            .idle
        {
            return;
        }
    }
    panic!("vector steps did not become idle");
}

#[test]
fn semantic_search_is_optional_partner_scoped_cached_and_forgotten() {
    let (_dir, sdk) = setup();
    let fake = FakeEmbedder::new();
    let saved = sdk
        .record_utterance(
            &UtteranceInput {
                partner_id: "alice".into(),
                session_id: "old".into(),
                text: "引っ越しを考えている".into(),
                occurred_at: 1,
                dedupe_key: None,
            },
            &Cancel::new(),
        )
        .unwrap();
    sdk.record_utterance(
        &UtteranceInput {
            partner_id: "bob".into(),
            session_id: "old".into(),
            text: "別の話".into(),
            occurred_at: 1,
            dedupe_key: None,
        },
        &Cancel::new(),
    )
    .unwrap();
    sdk.record_background(
        &BeliefScope::Partner("alice".into()),
        "引っ越しの資料",
        None,
        None,
        &Cancel::new(),
    )
    .unwrap();

    assert!(
        prepare(&sdk, "alice", "住まいのこと", None)
            .memories
            .is_empty()
    );
    vectorize(&sdk, "alice", &fake);
    assert_eq!(
        prepare(&sdk, "alice", "住まいのこと", None).memories.len(),
        0
    );

    fake.reset();
    super::context::fill_earlier(&sdk, "alice", 2);
    let context = prepare(&sdk, "alice", "住まいのこと", Some(&all_materials(&fake)));
    assert_eq!(
        context
            .memories
            .iter()
            .map(|m| m.input_id)
            .collect::<Vec<_>>(),
        [saved.input_id]
    );
    assert_eq!(context.semantic, SemanticSearch::Cached);
    assert_eq!(fake.calls(), 1);
    assert!(
        prepare(&sdk, "bob", "住まいのこと", Some(&all_materials(&fake)))
            .memories
            .is_empty()
    );

    let mut high = TurnContextInput {
        partner_id: "alice".into(),
        session_id: "now".into(),
        query: "住まいのこと".into(),
        belief_budget: None,
        min_similarity: Some(0.95),
        preferred_directory: None,
        lexical_filter: Some(LexicalFilter {
            min_coverage: 1.0,
            max_prevalence: 1.0,
        }),
    };
    assert!(
        sdk.prepare_turn_context(&high, Some(&all_materials(&fake)), &Cancel::new())
            .unwrap()
            .memories
            .is_empty()
    );
    high.min_similarity = Some(0.0);
    assert_eq!(
        sdk.prepare_turn_context(&high, Some(&all_materials(&fake)), &Cancel::new())
            .unwrap()
            .memories
            .len(),
        1
    );

    sdk.forget_execute("alice", &[saved.input_id], &Cancel::new())
        .unwrap();
    assert!(
        prepare(&sdk, "alice", "住まいのこと", Some(&all_materials(&fake)))
            .memories
            .is_empty()
    );
}

#[test]
fn vector_step_includes_existing_shared_background() {
    let (_dir, sdk) = setup();
    let fake = FakeEmbedder::new();
    let id = sdk
        .record_background(
            &BeliefScope::Global,
            "引っ越しの資料",
            None,
            None,
            &Cancel::new(),
        )
        .unwrap();
    vectorize(&sdk, "alice", &fake);
    let context = prepare(&sdk, "alice", "住まいのこと", Some(&all_materials(&fake)));
    assert!(context.background.iter().any(|item| item.input_id == id));
}

#[test]
fn vector_step_finishes_an_interrupted_forget_before_embedding() {
    let (_dir, sdk) = setup();
    let fake = FakeEmbedder::new();
    let forgotten = sdk
        .record_utterance(
            &UtteranceInput {
                partner_id: "alice".into(),
                session_id: "old".into(),
                text: "引っ越しを忘れてほしい".into(),
                occurred_at: 1,
                dedupe_key: None,
            },
            &Cancel::new(),
        )
        .unwrap();
    // The persona side commits a forget before the original is deleted from memory.
    sdk.db
        .execute(
            "INSERT INTO forgotten_input(input_id) VALUES (?)",
            [forgotten.input_id],
        )
        .unwrap();
    let c = Cancel::new();
    let note = sdk
        .record_note("alice", "forgotten note", 2, None, &c)
        .unwrap();
    sdk.db
        .execute("INSERT INTO forgotten_input(input_id) VALUES (?)", [note])
        .unwrap();
    vectorize(&sdk, "alice", &fake);
    let notes = sdk.notes_scope("alice", false, &c).unwrap().unwrap();
    assert!(sdk.memory.get(notes, note, &c).unwrap().is_none());
    assert!(
        !fake
            .1
            .lock()
            .unwrap()
            .iter()
            .any(|text| text.contains("忘れてほしい"))
    );
    let scope = sdk.scope("alice").unwrap().unwrap();
    assert!(
        sdk.memory
            .get(scope, forgotten.input_id, &Cancel::new())
            .unwrap()
            .is_none()
    );
}

#[test]
fn vector_report_counts_work_and_notes_stay_lexical() {
    let (_dir, sdk) = setup();
    let fake = FakeEmbedder::new();
    let c = Cancel::new();
    let step = || {
        sdk.run_vector_step("alice", &all_materials(&fake), &c)
            .unwrap()
    };
    let idle = VectorReport {
        idle: true,
        calls: 0,
        saved: 0,
        failed: 0,
        api_error: None,
    };
    sdk.record_note("alice", "引っ越し", 1, None, &c).unwrap();
    assert_eq!(step(), idle);
    let id = sdk
        .record_background(&BeliefScope::Global, "引っ越し", None, None, &c)
        .unwrap();
    assert_eq!(
        step(),
        VectorReport {
            idle: false,
            calls: 1,
            saved: 1,
            ..idle.clone()
        }
    );
    assert_eq!(step(), idle);
    let mut query = SearchMemoriesInput {
        partner_id: "alice".into(),
        query: "住まい".into(),
        ..Default::default()
    };
    let search = |input: &SearchMemoriesInput| {
        sdk.search_memories(input, Some(&all_materials(&fake)), &c)
            .unwrap()
    };
    let output = search(&query);
    assert_eq!(output.semantic, SemanticSearch::Used);
    assert_eq!(output.items.len(), 1);
    assert_eq!(output.items[0].input_id, id);
    query.min_similarity = Some(0.95);
    let output = search(&query);
    assert_eq!(output.semantic, SemanticSearch::Cached);
    assert!(output.items.is_empty());
    query.targets.background = false;
    query.query = "引っ越し".into();
    let output = search(&query);
    assert_eq!(output.semantic, SemanticSearch::NotRequested);
    assert_eq!(output.items[0].source, MemorySource::Note);
    assert_eq!(fake.calls(), 2);
    sdk.record_background(&BeliefScope::Global, "zero", None, None, &c)
        .unwrap();
    assert_eq!(
        step(),
        VectorReport {
            idle: false,
            calls: 1,
            failed: 1,
            ..idle.clone()
        }
    );
    assert_eq!(step(), idle);
}

#[test]
fn storage_and_context_filter_materials_but_joint_search_uses_all_existing_vectors() {
    let (_dir, sdk) = setup();
    let c = Cancel::new();
    let fake = FakeEmbedder::new();
    let mut conversation = all_materials(&fake);
    conversation.materials.background = false;
    let mut background = all_materials(&fake);
    background.materials.conversation = false;
    let mut input = utterance("alice");
    input.text = "引っ越しの会話".into();
    sdk.record_utterance(&input, &c).unwrap();
    sdk.record_background(&BeliefScope::Global, "引っ越しの資料", None, None, &c)
        .unwrap();
    for (embedding, expected) in [(&background, "資料"), (&conversation, "会話")] {
        fake.1.lock().unwrap().clear();
        assert_eq!(
            sdk.run_vector_step("alice", embedding, &c).unwrap().saved,
            1
        );
        assert!(sdk.run_vector_step("alice", embedding, &c).unwrap().idle);
        let sent = fake.1.lock().unwrap();
        assert_eq!(sent.len(), 1);
        assert!(sent[0].contains(expected));
    }
    sdk.record_background(
        &BeliefScope::Partner("alice".into()),
        "追加資料",
        None,
        None,
        &c,
    )
    .unwrap();
    assert!(
        sdk.run_vector_step("alice", &conversation, &c)
            .unwrap()
            .idle
    );
    super::context::fill_earlier(&sdk, "alice", input.occurred_at + 1);
    let ctx = prepare(&sdk, "alice", "住まい", Some(&background));
    assert_eq!(ctx.semantic, SemanticSearch::NotRequested);
    assert!(ctx.memories.is_empty());
    assert_eq!(ctx.background.len(), 1);
    let ctx = prepare(&sdk, "alice", "住まい", Some(&conversation));
    assert_eq!(ctx.memories.len(), 1);
    assert!(ctx.background.is_empty());
    let mut search = SearchMemoriesInput {
        partner_id: "alice".into(),
        query: "住まい".into(),
        ..Default::default()
    };
    assert_eq!(
        sdk.search_memories(&search, Some(&background), &c)
            .unwrap()
            .items
            .len(),
        2
    );
    search.targets.background = false;
    let output = sdk.search_memories(&search, Some(&background), &c).unwrap();
    assert_eq!(output.semantic, SemanticSearch::NotRequested);
    assert!(output.items.is_empty());
}

#[test]
fn switching_vector_targets_reuses_saved_vectors() {
    let (_dir, sdk) = setup();
    let c = Cancel::new();
    let a = FakeEmbedder::new();
    let mut b = FakeEmbedder::new();
    b.2 = 43;
    sdk.record_utterance(&utterance("alice"), &c).unwrap();
    for f in [&a, &b, &a] {
        vectorize(&sdk, "alice", f)
    }
    assert_eq!((a.calls(), b.calls()), (1, 1));
}
