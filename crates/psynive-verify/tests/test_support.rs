use psynive_core::{BeliefId, ContextBelief, InputId, Message, SemanticSearch, TurnContext};
use serde_json::{Value, json};

pub fn prompt_context() -> TurnContext {
    let message = |speaker: &str, text: &str| Message {
        input_id: InputId::from_bytes([0; 16]),
        speaker: speaker.into(),
        text: text.into(),
        occurred_at: 1_767_254_400_000, // 2026-01-01 08:00 UTC
    };
    TurnContext {
        learning_direction: None,
        learning_direction_revision: 0,
        replaced: Vec::new(),
        withheld: Vec::new(),
        omitted: Vec::new(),
        profile: "人格".into(),
        traits: vec![],
        values: vec![],
        voice: Value::Null,
        has_belief_candidates: true,
        beliefs: vec![
            ContextBelief {
                scope: psynive_core::BeliefScope::Global,
                id: BeliefId(1),
                statement: "固定".into(),
                is_seed: true,
                said: vec![],
                exception_of: None,
                contested: false,
            },
            ContextBelief {
                scope: psynive_core::BeliefScope::Global,
                id: BeliefId(2),
                statement: "学習".into(),
                is_seed: false,
                said: vec![],
                exception_of: None,
                contested: true,
            },
        ],
        notes: vec![],
        background: vec![],
        memories: vec![message("alice", "昔")],
        earlier_deduped_memories: 0,
        earlier: vec![],
        same_directory_earlier: Default::default(),
        earlier_pairs: Default::default(),
        previously_available_earlier: None,
        host_replies: Default::default(),
        recent: vec![
            message("A", "先頭"),
            message("A", "先頭2"),
            message("alice", "質問"),
            message("A", "回答"),
            message("alice", "次"),
        ],
        semantic: SemanticSearch::NotRequested,
    }
}

pub fn invalid_voices() -> [Value; 6] {
    [
        json!([]),
        json!("私"),
        json!({"unknown":true}),
        json!({"first_person":null}),
        json!({"style":"文"}),
        json!({"style":["文",1]}),
    ]
}
