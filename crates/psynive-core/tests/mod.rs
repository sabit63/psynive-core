use super::*;
use tempfile::tempdir;

fn seed() -> Seed {
    serde_json::from_str(r#"{"name":"Aoi","profile":"I listen.","beliefs":["Be kind."]}"#).unwrap()
}

#[test]
fn models_json_sections_follow_learner_rules() {
    let config = |value: &str| ModelsJson::parse(value.as_bytes()).unwrap();
    for json in [
        "{}",
        r#"{"reflection":null}"#,
        r#"{"reflection":{"enabled":false}}"#,
    ] {
        assert!(
            config(json)
                .section::<GeneratorSettings>(Learning::Reflection)
                .unwrap()
                .is_none()
        );
    }
    let enabled = config(
        r#"{"reflection":{"enabled":true,"provider":"anthropic","model":"one","api_key_env":"REFLECT","base_url":null,"effort":null,"timeout_secs":90,"input_limit_bytes":64000}}"#,
    );
    assert_eq!(
        enabled
            .section::<GeneratorSettings>(Learning::Reflection)
            .unwrap()
            .unwrap()
            .input_limit_bytes,
        64000
    );
    assert!(
        config(r#"{"reflection":{"enabled":true}}"#)
            .section::<GeneratorSettings>(Learning::Reflection)
            .is_err()
    );
}

pub(crate) fn utterance(partner: &str) -> UtteranceInput {
    UtteranceInput {
        partner_id: partner.into(),
        session_id: "chat_1-2".into(),
        text: "  こんにちは。\n".into(),
        occurred_at: 1_700_000_000_123,
        dedupe_key: Some("message-1".into()),
    }
}

fn turn() -> TurnInput {
    TurnInput {
        partner_id: "alice".into(),
        session_id: "chat_1-2".into(),
        text: "こんにちは！".into(),
        occurred_at: 1_700_000_000_456,
        dedupe_key: None,
    }
}

#[test]
fn both_stores_survive_reopening() {
    let dir = tempdir().unwrap();
    let cancel = Cancel::new();
    let input = utterance("alice");
    let trace = {
        let sdk = Psynive::open(dir.path()).unwrap();
        assert!(dir.path().join("memory.db").is_file());
        assert!(dir.path().join("persona.db").is_file());
        sdk.import_seed(&seed()).unwrap();
        sdk.record_utterance(&input, &cancel).unwrap()
    };
    let sdk = Psynive::open(dir.path()).unwrap();
    assert_eq!(sdk.seed().unwrap(), seed());
    assert_eq!(
        sdk.memory_context(&trace.partner_id, trace.input_id, 0, 0, &cancel)
            .unwrap()
            .remove(0)
            .text,
        input.text
    );
    assert_eq!(sdk.record_utterance(&input, &cancel).unwrap(), trace);
    assert_eq!(sdk.list_traces("alice").unwrap(), [trace]);
}

#[test]
fn seed_import_and_fit_reject_invalid_names() {
    let dir = tempdir().unwrap();
    let sdk = Psynive::open(dir.path()).unwrap();
    for name in ["", " \t　", "前\r後", "前\n後", "前\0後", &"名".repeat(129)] {
        let seed = Seed {
            name: name.into(),
            ..seed()
        };
        assert!(matches!(
            sdk.import_seed(&seed),
            Err(Error::Invalid("name"))
        ));
        assert!(matches!(
            Psynive::seed_fit(&seed),
            Err(Error::Invalid("name"))
        ));
    }
}

#[test]
fn seed_name_of_128_scalars_allows_recording_a_turn() {
    let dir = tempdir().unwrap();
    let sdk = Psynive::open(dir.path()).unwrap();
    let seed = Seed {
        name: "名".repeat(128),
        ..seed()
    };
    Psynive::seed_fit(&seed).unwrap();
    sdk.import_seed(&seed).unwrap();
    sdk.record_turn(&turn(), &Cancel::new()).unwrap();
}

#[test]
fn seed_is_cached_after_import_and_after_first_read() {
    use rusqlite::hooks::{AuthContext, Authorization};

    fn deny_sql(sdk: &mut Psynive) {
        sdk.db
            .authorizer(Some(|_: AuthContext<'_>| Authorization::Deny))
            .unwrap();
    }

    let dir = tempdir().unwrap();
    let mut sdk = Psynive::open(dir.path()).unwrap();
    assert!(matches!(sdk.seed(), Err(Error::SeedMissing)));
    sdk.import_seed(&seed()).unwrap();
    deny_sql(&mut sdk);
    assert_eq!(sdk.seed().unwrap(), seed());
    assert_eq!(sdk.seed().unwrap(), seed());
    drop(sdk);

    let mut reopened = Psynive::open(dir.path()).unwrap();
    assert_eq!(reopened.seed().unwrap(), seed());
    deny_sql(&mut reopened);
    assert_eq!(reopened.seed().unwrap(), seed());
}

#[test]
fn seed_is_immutable() {
    let dir = tempdir().unwrap();
    let sdk = Psynive::open(dir.path()).unwrap();
    assert!(matches!(sdk.seed(), Err(Error::SeedMissing)));
    sdk.import_seed(&seed()).unwrap();
    sdk.import_seed(&seed()).unwrap();
    let other = Seed {
        beliefs: vec![],
        ..seed()
    };
    assert!(matches!(sdk.import_seed(&other), Err(Error::SeedMismatch)));
    assert_eq!(sdk.seed().unwrap(), seed());
}

#[test]
fn seed_beliefs_reject_line_breaks() {
    let dir = tempdir().unwrap();
    let sdk = Psynive::open(dir.path()).unwrap();
    for (beliefs, revisable_beliefs, field) in [
        (vec!["前\n後".into()], vec![], "beliefs"),
        (vec!["前\r後".into()], vec![], "beliefs"),
        (vec![], vec!["前\n後".into()], "revisable_beliefs"),
        (vec![], vec!["前\r後".into()], "revisable_beliefs"),
    ] {
        let seed = Seed {
            beliefs,
            revisable_beliefs,
            ..seed()
        };
        assert!(matches!(sdk.import_seed(&seed), Err(Error::Invalid(actual)) if actual == field));
    }
    assert!(matches!(sdk.seed(), Err(Error::SeedMissing)));
}

#[test]
fn sdk_environment_id_is_stable() {
    assert_eq!(
        ENVIRONMENT.as_bytes(),
        uuid::uuid!("593e21e9-4397-427f-84d6-d2eeafe8e3f3").as_bytes()
    );
}

#[test]
fn utterance_preserves_text_and_attributes() {
    let dir = tempdir().unwrap();
    let sdk = Psynive::open(dir.path()).unwrap();
    sdk.import_seed(&seed()).unwrap();
    let cancel = Cancel::new();
    let input = utterance("alice");
    let trace = sdk.record_utterance(&input, &cancel).unwrap();
    assert_eq!(trace.partner_id, input.partner_id);
    assert_eq!(trace.session_id, input.session_id);
    assert_eq!(trace.occurred_at, input.occurred_at);
    assert_eq!(trace.weight, 0.5);
    assert_eq!(trace.reviewed_at, None);
    assert_eq!(
        sdk.memory_context(&trace.partner_id, trace.input_id, 0, 0, &cancel)
            .unwrap()
            .remove(0)
            .text,
        input.text
    );
    let scopes = sdk.memory.list_scopes(&cancel).unwrap();
    assert_eq!(scopes.len(), 1);
    assert_eq!(scopes[0].name, "partner-alice");
    let stored = sdk
        .memory
        .get(scopes[0].id, trace.input_id, &cancel)
        .unwrap()
        .unwrap();
    assert_eq!(stored.attributes.environment_id, ENVIRONMENT);
    assert_eq!(stored.attributes.speaker.as_deref(), Some("alice"));
    assert_eq!(stored.attributes.occurred_at, Some(input.occurred_at));
    let conversation: ConversationId = sdk
        .db
        .query_row(
            "SELECT conversation_id FROM session WHERE partner_id = ? AND session_id = ?",
            [&input.partner_id, &input.session_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(stored.attributes.conversation_id, Some(conversation));
    assert_eq!(sdk.list_traces("alice").unwrap(), [trace]);
}

fn remove_recorded_input(sdk: &Psynive, id: InputId) {
    assert_eq!(
        sdk.db
            .execute("DELETE FROM recorded_input WHERE input_id = ?", [id])
            .unwrap(),
        1
    );
}

fn fail_trace_insert(sdk: &Psynive) {
    sdk.db
        .execute_batch(
            "CREATE TEMP TRIGGER fail_insert BEFORE INSERT ON experience_trace
        BEGIN SELECT RAISE(ABORT, 'interrupted'); END;",
        )
        .unwrap();
}

#[test]
fn retry_repairs_a_failed_trace_insert() {
    let dir = tempdir().unwrap();
    let cancel = Cancel::new();
    let input = utterance("alice");
    let sdk = Psynive::open(dir.path()).unwrap();
    sdk.import_seed(&seed()).unwrap();
    fail_trace_insert(&sdk);
    assert!(matches!(
        sdk.record_utterance(&input, &cancel),
        Err(Error::Sqlite(_))
    ));
    assert!(sdk.list_traces("alice").unwrap().is_empty());
    let scope = sdk.scope("alice").unwrap().unwrap();
    assert_eq!(
        sdk.memory.dedupe_scopes(&[b"message-1"], &cancel).unwrap(),
        [vec![scope]]
    );
    drop(sdk);
    let sdk = Psynive::open(dir.path()).unwrap();
    let trace = sdk.record_utterance(&input, &cancel).unwrap();
    assert_eq!(sdk.record_utterance(&input, &cancel).unwrap(), trace);
    assert_eq!(sdk.list_traces("alice").unwrap(), [trace]);
}

#[test]
fn turn_shares_the_conversation_without_creating_a_trace() {
    let dir = tempdir().unwrap();
    let sdk = Psynive::open(dir.path()).unwrap();
    let cancel = Cancel::new();
    assert!(matches!(
        sdk.record_turn(&turn(), &cancel),
        Err(Error::SeedMissing)
    ));
    sdk.import_seed(&seed()).unwrap();
    let id = sdk.record_turn(&turn(), &cancel).unwrap();
    assert!(sdk.list_traces("alice").unwrap().is_empty());
    let scope = sdk.scope("alice").unwrap().unwrap();
    let reply = sdk.memory.get(scope, id, &cancel).unwrap().unwrap();
    assert_eq!(reply.attributes.speaker, Some(seed().name));
    assert_eq!(reply.attributes.occurred_at, Some(turn().occurred_at));
    assert_eq!(reply.body, turn().text);
    let trace = sdk.record_utterance(&utterance("alice"), &cancel).unwrap();
    let message = sdk
        .memory
        .get(scope, trace.input_id, &cancel)
        .unwrap()
        .unwrap();
    assert!(reply.attributes.conversation_id.is_some());
    assert_eq!(
        reply.attributes.conversation_id,
        message.attributes.conversation_id
    );
    let other = TurnInput {
        session_id: "next".into(),
        ..turn()
    };
    let next = sdk.record_turn(&other, &cancel).unwrap();
    let next = sdk.memory.get(scope, next, &cancel).unwrap().unwrap();
    assert_ne!(
        reply.attributes.conversation_id,
        next.attributes.conversation_id
    );
    assert_eq!(sdk.list_traces("alice").unwrap(), [trace]);
}

#[test]
fn partners_have_separate_scopes_and_traces() {
    let dir = tempdir().unwrap();
    let sdk = Psynive::open(dir.path()).unwrap();
    sdk.import_seed(&seed()).unwrap();
    let cancel = Cancel::new();
    let alice = sdk.record_utterance(&utterance("alice"), &cancel).unwrap();
    let bob = sdk.record_utterance(&utterance("bob"), &cancel).unwrap();
    assert_ne!(sdk.scope("alice").unwrap(), sdk.scope("bob").unwrap());
    let wrong = Trace {
        partner_id: "bob".into(),
        ..alice.clone()
    };
    assert!(matches!(
        sdk.memory_context(&wrong.partner_id, wrong.input_id, 0, 0, &cancel),
        Err(Error::UtteranceMissing)
    ));
    assert_eq!(sdk.list_traces("alice").unwrap(), [alice]);
    assert_eq!(sdk.list_traces("bob").unwrap(), [bob]);
}

#[test]
fn invalid_ids_do_not_create_scopes() {
    let dir = tempdir().unwrap();
    let sdk = Psynive::open(dir.path()).unwrap();
    sdk.import_seed(&seed()).unwrap();

    let cancel = Cancel::new();
    for bad in ["", "A", "a b", "あ", "a/b", &"a".repeat(41)] {
        assert!(matches!(
            sdk.record_utterance(&utterance(bad), &cancel),
            Err(Error::Invalid("partner_id"))
        ));
        assert!(matches!(
            sdk.list_traces(bad),
            Err(Error::Invalid("partner_id"))
        ));
        let input = TurnInput {
            session_id: bad.into(),
            ..turn()
        };
        assert!(matches!(
            sdk.record_turn(&input, &cancel),
            Err(Error::Invalid("session_id"))
        ));
    }
    assert!(sdk.memory.list_scopes(&cancel).unwrap().is_empty());
    sdk.record_utterance(&utterance(&"a".repeat(40)), &cancel)
        .unwrap();
}

#[test]
fn persona_name_cannot_be_used_as_partner_id() {
    let dir = tempdir().unwrap();
    let sdk = Psynive::open(dir.path()).unwrap();
    let cancel = Cancel::new();
    let mut persona = seed();
    persona.name = "aoi".into();
    sdk.import_seed(&persona).unwrap();

    assert!(matches!(
        sdk.record_utterance(&utterance("aoi"), &cancel),
        Err(Error::Invalid("partner_id"))
    ));
    assert!(matches!(
        sdk.record_turn(
            &TurnInput {
                partner_id: "aoi".into(),
                ..turn()
            },
            &cancel
        ),
        Err(Error::Invalid("partner_id"))
    ));
    assert!(sdk.list_traces("aoi").unwrap().is_empty());
    assert!(
        sdk.find_memories(
            &FindMemoriesInput {
                partner_id: "aoi".into(),
                ..FindMemoriesInput::default()
            },
            &cancel
        )
        .unwrap()
        .items
        .is_empty()
    );
    assert!(sdk.memory.list_scopes(&cancel).unwrap().is_empty());

    let trace = sdk.record_utterance(&utterance("alice"), &cancel).unwrap();
    let mut reply_input = turn();
    reply_input.text = "A reply.".into();
    let reply_id = sdk.record_turn(&reply_input, &cancel).unwrap();
    let found = sdk
        .find_memories(
            &FindMemoriesInput {
                partner_id: "alice".into(),
                ..FindMemoriesInput::default()
            },
            &cancel,
        )
        .unwrap();
    assert_eq!(found.items.len(), 2);
    assert!(
        found
            .items
            .iter()
            .any(|item| item.input_id == trace.input_id)
    );
    assert!(found.items.iter().any(|item| item.input_id == reply_id));
}

#[test]
fn recovers_scope_created_before_the_partner_mapping() {
    let dir = tempdir().unwrap();
    let sdk = Psynive::open(dir.path()).unwrap();
    sdk.import_seed(&seed()).unwrap();
    let cancel = Cancel::new();
    let scope = sdk
        .memory
        .create_scope("partner-alice", &[], &[], &cancel)
        .unwrap();
    let trace = sdk.record_utterance(&utterance("alice"), &cancel).unwrap();
    assert_eq!(sdk.scope("alice").unwrap(), Some(scope));
    assert!(
        sdk.memory
            .get(scope, trace.input_id, &cancel)
            .unwrap()
            .is_some()
    );
}

pub(crate) fn setup_persona() -> (tempfile::TempDir, Home, Psynive) {
    let root = tempdir().unwrap();
    let home = Home::resolve(Some(root.path())).unwrap();
    let persona = Persona::create(&home, "aoi", &seed(), &[], None, &Cancel::new()).unwrap();
    let sdk = Psynive::open(persona.dir()).unwrap();
    (root, home, sdk)
}

pub(crate) fn setup_consolidation_persona() -> (tempfile::TempDir, Persona) {
    let (root, home, sdk) = setup_persona();
    consolidation::pair(&sdk);
    (root, Persona::open(&home, "aoi").unwrap())
}

fn setup() -> (tempfile::TempDir, Psynive) {
    let dir = tempdir().unwrap();
    let sdk = Psynive::open(dir.path()).unwrap();
    sdk.import_seed(&seed()).unwrap();
    (dir, sdk)
}

fn version(sdk: &Psynive) -> i64 {
    sdk.db
        .query_row("SELECT state_version FROM persona", [], |row| row.get(0))
        .unwrap()
}

fn apply(sdk: &Psynive, ids: &[TraceId], operations: Vec<Operation>) -> Vec<BeliefId> {
    let before = version(sdk);
    let outcome = sdk
        .apply_proposal(&Proposal {
            id: ProposalId::new(),
            base_version: sdk.state_version().unwrap(),
            reviewed_trace_ids: ids.to_vec(),
            read_inputs: Vec::new(),
            operations,
        })
        .unwrap();
    assert_eq!(version(sdk), before + 1);
    let ApplyOutcome::Applied { created } = outcome else {
        panic!("{outcome:?}")
    };
    created
}

fn links(ids: &[TraceId], stance: Stance) -> Vec<Link> {
    ids.iter()
        .map(|&trace_id| Link { trace_id, stance })
        .collect()
}

fn create(scope: ProposedScope, statement: &str, ids: &[TraceId]) -> Operation {
    Operation::CreateBelief {
        replaces: None,
        scope,
        statement: statement.into(),
        links: links(ids, Stance::Support),
    }
}

fn replacement(scope: ProposedScope, target: BeliefId, ids: &[TraceId]) -> Operation {
    Operation::CreateBelief {
        scope,
        replaces: Some(target),
        statement: "新しい好み".into(),
        links: links(ids, Stance::Support),
    }
}

fn link(belief_id: BeliefId, ids: &[TraceId], stance: Stance) -> Operation {
    Operation::LinkBelief {
        belief_id,
        links: links(ids, stance),
    }
}

fn proposal_id(event: &EvolutionEvent) -> ProposalId {
    let EventKind::Proposal { proposal_id, .. } = event.kind else {
        panic!()
    };
    proposal_id
}

mod context;
#[cfg(feature = "drift")]
mod drift;
mod learning_direction;
mod lease;
mod ledger;
mod memories;
mod no_model;
mod query_plans;
mod recent_partner_counters;
mod reflection;
mod revisable_beliefs;
mod semantic;
mod shared;
mod values;
mod whole;

pub(crate) fn detailed_seed() -> Seed {
    serde_json::from_value(serde_json::json!({
        "name":"Aoi", "profile":"I listen.", "beliefs":["Be kind."],
        "traits":[
            {"id":"playful", "label":"playful", "description":"jokes", "baseline":0.3},
            {"id":"calm", "label":"calm", "baseline":0.7}
        ],
        "values":[
            {"id":"honesty", "statement":"honesty", "rigidity":"hard_boundary", "priority":1.0},
            {"id":"rest", "statement":"rest", "rigidity":"preference", "priority":0.1}
        ],
        "voice":{"custom":[1, true, null]}
    }))
    .unwrap()
}

#[test]
fn level_boundaries() {
    use LevelLabel::*;
    let level = LevelLabel::from_score;
    assert_eq!(level(0.0), VeryLow);
    for (boundary, below, at) in [
        (0.2_f64, VeryLow, Low),
        (0.4, Low, Neutral),
        (0.6, Neutral, High),
        (0.8, High, VeryHigh),
        (1.0, VeryHigh, VeryHigh),
    ] {
        assert_eq!(level(boundary.next_down()), below);
        assert_eq!(level(boundary), at);
    }
}

#[test]
fn seed_scores_round_trip() {
    for score in [0.1, 0.3, 0.35, 0.7, 0.123_456_789, 0.8_f64.next_down()] {
        let dir = tempdir().unwrap();
        let sdk = Psynive::open(dir.path()).unwrap();
        let mut seed = detailed_seed();
        seed.traits[0].baseline = score;
        seed.values[0].priority = score;
        sdk.import_seed(&seed).unwrap();
        sdk.import_seed(&seed).unwrap();
        assert_eq!(sdk.seed().unwrap(), seed);
    }
}

#[test]
fn invalid_persona_is_never_saved() {
    let dir = tempdir().unwrap();
    let sdk = Psynive::open(dir.path()).unwrap();
    let reject = |seed: Seed, field| {
        assert!(matches!(sdk.import_seed(&seed), Err(Error::Invalid(f)) if f == field));
        assert!(matches!(sdk.seed(), Err(Error::SeedMissing)));
    };
    for score in [-0.1, 1.1, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let mut seed = detailed_seed();
        seed.traits[0].baseline = score;
        reject(seed, "traits");
        let mut seed = detailed_seed();
        seed.values[0].priority = score;
        reject(seed, "values");
    }
    for blank in ["", "　 "] {
        let mut seed = detailed_seed();
        seed.traits[0].label = blank.into();
        reject(seed, "traits");
        let mut seed = detailed_seed();
        seed.values[0].statement = blank.into();
        reject(seed, "values");
    }
}

#[test]
fn seed_item_ids_are_required_valid_and_unique_within_their_kind() {
    let dir = tempdir().unwrap();
    let sdk = Psynive::open(dir.path()).unwrap();
    let reject = |seed: Seed, field| {
        assert!(matches!(sdk.import_seed(&seed), Err(Error::Invalid(f)) if f == field));
        assert!(matches!(sdk.seed(), Err(Error::SeedMissing)));
    };

    let long_id = "a".repeat(41);
    for id in ["", "Upper", "white space", "日本語", long_id.as_str()] {
        let mut seed = detailed_seed();
        seed.traits[0].id = id.to_owned();
        reject(seed, "traits");
    }
    for id in ["", "Upper", "white space", "日本語", long_id.as_str()] {
        let mut seed = detailed_seed();
        seed.values[0].id = id.to_owned();
        reject(seed, "values");
    }

    let mut seed = detailed_seed();
    seed.traits[1].id = seed.traits[0].id.clone();
    reject(seed, "traits");

    let mut seed = detailed_seed();
    seed.values[1].id = seed.values[0].id.clone();
    reject(seed, "values");

    let mut seed = detailed_seed();
    seed.traits[1].label = seed.traits[0].label.clone();
    seed.values[0].id = seed.traits[0].id.clone();
    sdk.import_seed(&seed).unwrap();
}

#[test]
fn seed_trait_without_id_fails_to_deserialize() {
    let result = serde_json::from_str::<Seed>(
        r#"{"name":"Aoi","profile":"I listen.","beliefs":[],"traits":[{"label":"calm","baseline":0.5}]}"#,
    );
    assert!(result.is_err());
}

#[test]
fn icon_survives_reopening_and_can_be_replaced_and_cleared() {
    let (dir, sdk) = setup();
    assert_eq!(sdk.icon().unwrap(), None);
    sdk.set_icon(b"first").unwrap();
    sdk.set_icon(b"second").unwrap();
    assert!(sdk.set_icon(&vec![0; 96 * 1024 + 1]).is_err());
    drop(sdk);
    let reopened = Psynive::open(dir.path()).unwrap();
    assert_eq!(reopened.icon().unwrap().unwrap(), b"second");
    reopened.clear_icon().unwrap();
    reopened.clear_icon().unwrap();
    assert_eq!(reopened.icon().unwrap(), None);
}

#[test]
fn opening_current_schema_repairs_the_missing_icon_table() {
    let (dir, sdk) = setup();
    sdk.db.execute("DROP TABLE persona_icon", []).unwrap();
    drop(sdk);
    let reopened = Psynive::open(dir.path()).unwrap();
    assert_eq!(reopened.seed().unwrap(), seed());
    assert_eq!(reopened.icon().unwrap(), None);
    reopened.set_icon(b"icon").unwrap();
    assert_eq!(reopened.icon().unwrap().unwrap(), b"icon");
    assert_eq!(
        reopened
            .db
            .pragma_query_value(None, "user_version", |row| row.get::<_, i32>(0))
            .unwrap(),
        2
    );
}

#[test]
fn persona_schema_version_is_set_and_survives_reopening() {
    let (dir, sdk) = setup();
    let schema_version = |sdk: &Psynive| {
        sdk.db
            .pragma_query_value(None, "user_version", |row| row.get::<_, i32>(0))
            .unwrap()
    };
    assert_eq!(schema_version(&sdk), 2);
    drop(sdk);
    let reopened = Psynive::open(dir.path()).unwrap();
    assert_eq!(schema_version(&reopened), 2);
    assert_eq!(reopened.seed().unwrap(), seed());
}

#[test]
fn opening_current_schema_restores_missing_indexes_without_changing_version() {
    let indexes = [
        "trace_unreviewed",
        "trace_unreviewed_by_partner",
        "belief_source_by_belief",
        "value_trace_by_trace",
        "belief_replacement_by_replaces",
        "belief_read_by_read",
        "consolidation_recognition_by_belief",
        "llm_usage_by_started_at",
        "forgotten_input_uncleaned",
    ];
    let (dir, sdk) = setup();
    for name in indexes {
        sdk.db.execute(&format!("DROP INDEX {name}"), []).unwrap();
    }
    drop(sdk);

    let reopened = Psynive::open(dir.path()).unwrap();
    assert_eq!(
        reopened
            .db
            .pragma_query_value(None, "user_version", |row| row.get::<_, i32>(0))
            .unwrap(),
        2
    );
    for name in indexes {
        assert!(
            reopened
                .db
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type = 'index' AND name = ?)",
                    [name],
                    |row| row.get::<_, bool>(0),
                )
                .unwrap(),
            "missing index {name}"
        );
    }
    assert_eq!(reopened.seed().unwrap(), seed());
}

#[test]
fn opening_current_schema_does_not_require_a_persona_write_lock() {
    let (dir, sdk) = setup();
    drop(sdk);
    let writer = Connection::open(dir.path().join("persona.db")).unwrap();
    writer.execute_batch("BEGIN IMMEDIATE").unwrap();
    let reopened = Psynive::open(dir.path()).unwrap();
    assert_eq!(reopened.seed().unwrap(), seed());
}

#[test]
fn locked_memory_leaves_persona_uninitialized() {
    let dir = tempdir().unwrap();
    let _memory = Core::open(dir.path().join("memory.db")).unwrap();
    assert!(Psynive::open(dir.path()).is_err());
    let db = Connection::open(dir.path().join("persona.db")).unwrap();
    assert_eq!(
        db.pragma_query_value(None, "user_version", |r| r.get::<_, i32>(0))
            .unwrap(),
        0
    );
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM sqlite_schema WHERE type = 'table'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
}

#[test]
fn unsupported_schema_leaves_both_stores_untouched() {
    for version in [-1, 0, 1, 3, 18, 19, 20, 21] {
        let dir = tempdir().unwrap();
        let persona = dir.path().join("persona.db");
        let memory = dir.path().join("memory.db");
        let db = Connection::open(&persona).unwrap();
        if version == 0 {
            db.execute_batch("CREATE TABLE legacy(id INTEGER)").unwrap();
        } else {
            db.pragma_update(None, "user_version", version).unwrap();
            std::fs::write(&memory, b"untouched").unwrap();
        }
        drop(db);
        let before = std::fs::read(&persona).unwrap();
        assert!(
            matches!(Psynive::open(dir.path()), Err(Error::UnsupportedSchema { found, expected: 2 }) if found == version)
        );
        assert_eq!(std::fs::read(persona).unwrap(), before);
        if version == 0 {
            assert!(!memory.exists());
        } else {
            assert_eq!(std::fs::read(memory).unwrap(), b"untouched");
        }
    }
}

mod consolidation;
mod forget;
mod host_read_inputs;
mod usage;

fn message(sdk: &Psynive, at: i64) -> Trace {
    sdk.record_utterance(
        &UtteranceInput {
            occurred_at: at,
            dedupe_key: None,
            ..utterance("alice")
        },
        &Cancel::new(),
    )
    .unwrap()
}

fn response(sdk: &Psynive, at: i64) -> InputId {
    sdk.record_turn(
        &TurnInput {
            occurred_at: at,
            ..turn()
        },
        &Cancel::new(),
    )
    .unwrap()
}

fn interrupt_after_commit(sdk: &mut Psynive, partner: &str, ids: &[InputId]) {
    let cancel = Cancel::new();
    let flag = cancel.clone();
    sdk.db
        .commit_hook(Some(move || {
            flag.cancel();
            false
        }))
        .unwrap();
    let result = sdk.forget_execute(partner, ids, &cancel);
    sdk.db.commit_hook(None::<fn() -> bool>).unwrap();
    assert!(matches!(
        result,
        Err(Error::Memory(memnive_core::Error::Cancelled))
    ));
}

#[test]
fn utterance_requires_seed_before_saving() {
    let dir = tempdir().unwrap();
    let sdk = Psynive::open(dir.path()).unwrap();
    let c = Cancel::new();
    assert!(matches!(
        sdk.record_utterance(&utterance("alice"), &c),
        Err(Error::SeedMissing)
    ));
    assert!(sdk.memory.list_scopes(&c).unwrap().is_empty());
}
mod admin;
mod background;

fn all_materials(embedder: &dyn Embedder) -> Embedding<'_> {
    Embedding {
        embedder,
        materials: VectorMaterials {
            conversation: true,
            background: true,
        },
        texts_per_call: 8,
        min_similarity: None,
    }
}
mod knowledge;
mod models;

mod folder;

fn section<'a>(input: &'a str, name: &str) -> &'a str {
    input
        .split_once(&format!("\n## {name}\n"))
        .unwrap()
        .1
        .split("\n## ")
        .next()
        .unwrap()
}

fn blocks(items: &[&str]) -> String {
    items
        .iter()
        .map(|s| format!("\n```text\n{s}\n```\n"))
        .collect()
}

#[test]
fn opening_current_schema_repairs_missing_tables() {
    let (dir, mut sdk) = setup();
    for table in [
        "reflection_input_rejected",
        "learning_direction_override",
        "learning_direction_event",
        "reflection_probe",
        "vector_lease",
    ] {
        sdk.db.execute(&format!("DROP TABLE {table}"), []).unwrap();
        drop(sdk);
        sdk = Psynive::open(dir.path()).unwrap();
        assert!(sdk.db.table_exists(None, table).unwrap());
        assert_eq!(
            sdk.db
                .pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
                .unwrap(),
            2
        );
        assert_eq!(sdk.seed().unwrap(), seed());
    }
}
