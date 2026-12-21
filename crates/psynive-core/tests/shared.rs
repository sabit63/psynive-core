use super::*;
use std::collections::HashSet;

const PARTNER: &str = "alice-with-a-partner-id-of-forty-letters";

fn message(text: &str) -> TurnMessage<'_> {
    TurnMessage {
        text,
        occurred_at: 123,
        dedupe_key: Some("user"),
    }
}

const REPLY: TurnMessage<'_> = TurnMessage {
    text: "Beacon reply",
    occurred_at: 456,
    dedupe_key: Some("reply"),
};

fn context(sdk: &SharedPersona, c: &Cancel) -> TurnContext {
    sdk.prepare_turn_context(
        &TurnContextInput {
            partner_id: PARTNER.into(),
            session_id: "session".into(),
            query: "Beacon".into(),
            belief_budget: None,
            min_similarity: None,
        },
        c,
    )
    .unwrap()
}

fn host_memory(core: &Core, name: &str, c: &Cancel) -> (ScopeId, InputId) {
    let scope = core.create_scope(name, &[], &[], c).unwrap();
    let id = core
        .save(
            &SaveInput {
                scope_id: scope,
                environment_id: ENVIRONMENT,
                time_zone: None,
                speaker: None,
                body: "Beacon work".into(),
                occurred_at: Some(50),
                source_tag: None,
                conversation_id: None,
                dedupe_key: Some(b"user".to_vec()),
            },
            c,
        )
        .unwrap();
    (scope, id)
}

#[test]
fn shared_personas_isolate_context_search_and_recover_interrupted_forgetting() {
    let root = tempdir().unwrap();
    let dir = root.path().join("a".repeat(40));
    let other_dir = root.path().join("b".repeat(40));
    let path = root.path().join("host.db");
    let core = Arc::new(Core::open(&path).unwrap());
    let c = &Cancel::new();
    let other = SharedPersona::open(&other_dir, core.clone()).unwrap();
    other.import_seed(&seed()).unwrap();
    let work = [
        host_memory(&core, "partner-work", c),
        host_memory(&core, &format!("partner-{PARTNER}"), c),
        host_memory(&core, &format!("notes-{PARTNER}"), c),
        host_memory(&core, "background", c),
        host_memory(&core, &format!("background-{PARTNER}"), c),
        host_memory(&core, "psynive-unbound", c),
    ];
    let (foreign, _) = other
        .commit_turn(PARTNER, "session", message("Beacon other"), REPLY, c)
        .unwrap();
    other
        .record_note(PARTNER, "Beacon other note", 30, Some("note"), c)
        .unwrap();
    other
        .record_note("other-only", "Beacon secret", 31, None, c)
        .unwrap();
    other
        .record_background(
            &BeliefScope::Global,
            "Beacon other background",
            None,
            None,
            c,
        )
        .unwrap();
    let before = context(&other, c);

    assert_eq!(PARTNER.len(), 40);
    let sdk = SharedPersona::open(&dir, core.clone()).unwrap();
    sdk.import_seed(&seed()).unwrap();
    assert!(sdk.list_partners(c).unwrap().is_empty());
    assert!(sdk.scope_bindings(c).unwrap().is_empty());
    let empty = context(&sdk, c);
    assert!(empty.notes.is_empty() && empty.background.is_empty() && empty.recent.is_empty());
    let utterance = message("Beacon first");
    let pair = sdk
        .commit_turn(PARTNER, "session", utterance, REPLY, c)
        .unwrap();
    let (id, reply) = pair;
    let note = sdk
        .record_note(PARTNER, "Beacon note", 5, Some("note"), c)
        .unwrap();
    let global = sdk
        .record_background(&BeliefScope::Global, "Beacon global", None, None, c)
        .unwrap();
    let partner_scope = BeliefScope::Partner(PARTNER.into());
    let personal = sdk
        .record_background(&partner_scope, "Beacon personal", Some(10), None, c)
        .unwrap();
    assert_eq!(sdk.list_partners(c).unwrap(), [PARTNER]);
    let bindings = sdk.scope_bindings(c).unwrap();
    assert_eq!(bindings.len(), 4);
    let all = core.list_scopes(c).unwrap();
    for (purpose, input) in [
        (ScopePurpose::Conversation(PARTNER.into()), id),
        (ScopePurpose::Notes(PARTNER.into()), note),
        (ScopePurpose::Background(BeliefScope::Global), global),
        (ScopePurpose::Background(partner_scope), personal),
    ] {
        let &(scope, _) = bindings.iter().find(|(_, p)| p == &purpose).unwrap();
        let name = &all.iter().find(|s| s.id == scope).unwrap().name;
        assert!(name.starts_with(SHARED_SCOPE_PREFIX) && name.len() <= 64);
        assert!(core.get(scope, input, c).unwrap().is_some());
        assert!(
            other
                .scope_bindings(c)
                .unwrap()
                .iter()
                .all(|(s, _)| *s != scope)
        );
    }
    drop(sdk);
    let mut sdk = SharedPersona::open(&dir, core.clone()).unwrap();
    assert_eq!(sdk.seed().unwrap(), seed());
    assert_eq!(sdk.scope_bindings(c).unwrap(), bindings);
    let next = context(&sdk, c);
    assert_eq!(
        next.recent
            .iter()
            .map(|m| (m.input_id, m.occurred_at))
            .collect::<Vec<_>>(),
        [(id, 123), (reply, 456)]
    );
    assert_eq!(
        next.notes.iter().map(|m| m.input_id).collect::<Vec<_>>(),
        [note]
    );
    assert_eq!(
        next.background
            .iter()
            .map(|m| m.input_id)
            .collect::<HashSet<_>>(),
        HashSet::from([global, personal])
    );
    assert_eq!(
        sdk.commit_turn(PARTNER, "session", utterance, REPLY, c)
            .unwrap(),
        pair
    );
    let changed = TurnMessage {
        occurred_at: 999,
        ..REPLY
    };
    let extra = TurnMessage {
        dedupe_key: Some("extra"),
        ..utterance
    };
    assert!(matches!(
        sdk.commit_turn(PARTNER, "session", extra, changed, c),
        Err(Error::Memory(memnive_core::Error::Conflict))
    ));
    let conversation = sdk.0.scope(PARTNER).unwrap().unwrap();
    assert_eq!(
        core.export_memories(conversation, 10, None, c)
            .unwrap()
            .memories
            .len(),
        2
    );
    let traces = sdk.list_traces(PARTNER).unwrap();
    assert_eq!(traces.len(), 1);
    assert_eq!(traces[0].input_id, id);
    let search = SearchMemoriesInput {
        partner_id: PARTNER.into(),
        query: "Beacon".into(),
        ..Default::default()
    };
    let find = FindMemoriesInput {
        partner_id: PARTNER.into(),
        ..Default::default()
    };
    for items in [
        sdk.search_memories(&search, c).unwrap().items,
        sdk.find_memories(&find, c).unwrap().items,
    ] {
        assert_eq!(
            items.iter().map(|m| m.input_id).collect::<HashSet<_>>(),
            HashSet::from([id, reply, note, global, personal])
        );
    }
    let window = sdk.memory_context(PARTNER, id, 1, 1, c).unwrap();
    assert_eq!(
        window.iter().map(|m| m.input_id).collect::<Vec<_>>(),
        [id, reply]
    );
    for hidden in [foreign, work[0].1, work[2].1] {
        assert!(matches!(
            sdk.memory_context(PARTNER, hidden, 1, 1, c),
            Err(Error::UtteranceMissing)
        ));
        assert!(matches!(
            sdk.forget_preview(PARTNER, &[hidden], c),
            Err(Error::UnknownInput)
        ));
    }
    let preview = sdk.forget_preview(PARTNER, &[id], c).unwrap();
    assert_eq!(preview.traces, [traces[0].trace_id]);
    assert!(matches!(
        sdk.forget_execute_checked(PARTNER, &[note], &preview.check, c),
        Err(Error::ForgetChanged)
    ));
    let report = sdk
        .forget_execute_checked(PARTNER, &[id], &preview.check, c)
        .unwrap();
    assert_eq!((report.traces, report.memories), (1, 1));
    assert!(sdk.list_traces(PARTNER).unwrap().is_empty());
    assert!(core.get(conversation, id, c).unwrap().is_none());
    assert!(sdk.memory_context(PARTNER, id, 0, 0, c).is_err());
    assert!(
        sdk.search_memories(&search, c)
            .unwrap()
            .items
            .iter()
            .all(|m| m.input_id != id)
    );
    interrupt_after_commit(&mut sdk.0, PARTNER, &[note, reply]);
    drop(sdk);
    let sdk = SharedPersona::open(&dir, core.clone()).unwrap();
    assert!(context(&sdk, c).notes.is_empty());
    // Even a stale tombstone pointing outside this persona must never cause
    // the recovery sweep to delete another owner's original.
    for hidden in [foreign, work[0].1] {
        sdk.0
            .db
            .execute("INSERT INTO forgotten_input(input_id) VALUES (?)", [hidden])
            .unwrap();
    }
    assert_eq!(sdk.finish_all_forgetting(c).unwrap(), 2);
    assert_eq!(sdk.finish_forgetting(PARTNER, c).unwrap(), 0);
    assert_eq!(sdk.find_memories(&find, c).unwrap().items.len(), 2);
    for (scope, id) in work {
        assert_eq!(core.get(scope, id, c).unwrap().unwrap().body, "Beacon work");
    }
    assert_eq!(context(&other, c), before);
    assert!(!dir.join("memory.db").exists() && !other_dir.join("memory.db").exists());
    drop(sdk);
    drop(other);
    assert_eq!(Arc::strong_count(&core), 1);
    drop(core);
    let reopened = Arc::new(Core::open(path).unwrap());
    let sdk = SharedPersona::open(&dir, reopened).unwrap();
    assert_eq!(sdk.scope_bindings(c).unwrap(), bindings);
    sdk.commit_turn(PARTNER, "next", message("New message"), REPLY, c)
        .unwrap();
    assert_eq!(sdk.list_traces(PARTNER).unwrap().len(), 1);
}

#[test]
fn standalone_and_shared_personas_cannot_exchange_stores() {
    let root = tempdir().unwrap();
    let core = Arc::new(Core::open(root.path().join("host.db")).unwrap());
    let shared = root.path().join("shared");
    let standalone = root.path().join("standalone");
    let sdk = SharedPersona::open(&shared, core.clone()).unwrap();
    sdk.import_seed(&seed()).unwrap();
    drop(sdk);
    assert!(matches!(
        Psynive::open(&shared),
        Err(Error::UnsupportedSchema { .. })
    ));
    assert!(!shared.join("memory.db").exists());
    Psynive::open(&standalone)
        .unwrap()
        .import_seed(&seed())
        .unwrap();
    assert!(matches!(
        SharedPersona::open(&standalone, core),
        Err(Error::UnsupportedSchema { .. })
    ));
}

#[test]
fn partner_cleanup_keeps_other_partners_pending_and_ignores_host_scopes() {
    let root = tempdir().unwrap();
    let core = Arc::new(Core::open(root.path().join("host.db")).unwrap());
    let dir = root.path().join("notes");
    let c = &Cancel::new();
    let mut sdk = SharedPersona::open(&dir, core.clone()).unwrap();
    sdk.import_seed(&seed()).unwrap();
    let (work, hidden) = host_memory(&core, "notes-work", c);
    for partner in ["alice", "bob"] {
        let id = sdk.record_note(partner, partner, 10, None, c).unwrap();
        interrupt_after_commit(&mut sdk.0, partner, &[id]);
    }
    sdk.0
        .db
        .execute("INSERT INTO forgotten_input(input_id) VALUES (?)", [hidden])
        .unwrap();
    drop(sdk);
    let sdk = SharedPersona::open(&dir, core.clone()).unwrap();
    assert_eq!(sdk.list_partners(c).unwrap(), ["alice", "bob"]);
    assert_eq!(sdk.finish_forgetting("alice", c).unwrap(), 1);
    // A scan of foreign scopes would wrongly keep the host's ID pending.
    let cleaned: bool = sdk
        .0
        .db
        .query_row(
            "SELECT memory_cleaned FROM forgotten_input WHERE input_id = ?",
            [hidden],
            |r| r.get(0),
        )
        .unwrap();
    assert!(cleaned);
    assert_eq!(sdk.finish_forgetting("bob", c).unwrap(), 1);
    assert_eq!(sdk.finish_all_forgetting(c).unwrap(), 0);
    assert_eq!(
        core.get(work, hidden, c).unwrap().unwrap().body,
        "Beacon work"
    );
}

#[test]
fn shared_turn_requires_both_keys_and_recovers_after_provenance_rollback() {
    let root = tempdir().unwrap();
    let core = Arc::new(Core::open(root.path().join("host.db")).unwrap());
    let dir = root.path().join("persona");
    let c = &Cancel::new();
    let sdk = SharedPersona::open(&dir, core.clone()).unwrap();
    sdk.import_seed(&seed()).unwrap();
    let user = message("original");
    for missing in [None, Some("")] {
        for (u, r) in [
            (
                TurnMessage {
                    dedupe_key: missing,
                    ..user
                },
                REPLY,
            ),
            (
                user,
                TurnMessage {
                    dedupe_key: missing,
                    ..REPLY
                },
            ),
        ] {
            assert!(matches!(
                sdk.commit_turn(PARTNER, "session", u, r, c),
                Err(Error::Invalid("dedupe_key"))
            ));
        }
    }
    assert!(core.list_scopes(c).unwrap().is_empty());
    sdk.0
        .db
        .execute_batch(
            "CREATE TRIGGER interrupt_turn BEFORE INSERT ON recorded_input
         WHEN NEW.owner='persona' BEGIN SELECT RAISE(ABORT, 'interrupted'); END;",
        )
        .unwrap();
    assert!(matches!(
        sdk.commit_turn(PARTNER, "session", user, REPLY, c),
        Err(Error::Sqlite(_))
    ));
    let scope = sdk.0.scope(PARTNER).unwrap().unwrap();
    let originals = || core.export_memories(scope, 10, None, c).unwrap().memories;
    let before = originals();
    assert_eq!(before.len(), 2);
    assert!(sdk.list_traces(PARTNER).unwrap().is_empty());
    sdk.0
        .db
        .execute_batch("DROP TRIGGER interrupt_turn")
        .unwrap();
    drop(sdk);
    let sdk = SharedPersona::open(&dir, core.clone()).unwrap();
    let (id, _) = sdk.commit_turn(PARTNER, "session", user, REPLY, c).unwrap();
    assert_eq!(originals(), before);
    assert_eq!(context(&sdk, c).recent.len(), 2);
    let traces = sdk.list_traces(PARTNER).unwrap();
    assert_eq!(traces.len(), 1);
    assert_eq!(traces[0].input_id, id);
}

#[test]
fn standalone_management_rejects_shared_personas_even_with_force() {
    let root = tempdir().unwrap();
    let home = Home::resolve(Some(root.path())).unwrap();
    let dir = home.persona_dir("shared").unwrap();
    let core = Arc::new(Core::open(root.path().join("host.db")).unwrap());
    let c = &Cancel::new();
    let sdk = SharedPersona::open(&dir, core.clone()).unwrap();
    sdk.import_seed(&seed()).unwrap();
    sdk.record_note(PARTNER, "keep", 1, None, c).unwrap();
    let bindings = sdk.scope_bindings(c).unwrap();
    drop(sdk);
    assert!(matches!(
        Persona::preview(&home, "shared"),
        Err(Error::UnsupportedSchema { .. })
    ));
    for force in [false, true] {
        assert!(matches!(
            Persona::delete(&home, "shared", force),
            Err(Error::UnsupportedSchema { .. })
        ));
        for drop_backgrounds in [false, true] {
            let options = ResetOptions {
                force,
                drop_backgrounds,
            };
            assert!(matches!(
                Persona::preview_reset(&home, "shared", options),
                Err(Error::UnsupportedSchema { .. })
            ));
            assert!(matches!(
                Persona::reset(&home, "shared", options, c),
                Err(Error::UnsupportedSchema { .. })
            ));
        }
    }
    assert!(!dir.join("memory.db").exists());
    assert_eq!(
        SharedPersona::open(&dir, core)
            .unwrap()
            .scope_bindings(c)
            .unwrap(),
        bindings
    );
}

#[test]
fn shared_open_requires_every_registered_scope_in_the_supplied_store() {
    let root = tempdir().unwrap();
    let dir = root.path().join("persona");
    let core = Arc::new(Core::open(root.path().join("host.db")).unwrap());
    let other = Arc::new(Core::open(root.path().join("other.db")).unwrap());
    let c = &Cancel::new();
    let sdk = SharedPersona::open(&dir, core.clone()).unwrap();
    sdk.import_seed(&seed()).unwrap();
    sdk.commit_turn(PARTNER, "session", message("hello"), REPLY, c)
        .unwrap();
    drop(sdk);
    assert!(matches!(
        SharedPersona::open(&dir, other.clone()),
        Err(Error::Memory(memnive_core::Error::UnknownScope))
    ));
    assert!(other.list_scopes(c).unwrap().is_empty());
    let sdk = SharedPersona::open(&dir, core.clone()).unwrap();
    sdk.record_note(PARTNER, "note", 1, None, c).unwrap();
    let notes = sdk.0.notes_scope(PARTNER, false, c).unwrap().unwrap();
    drop(sdk);
    core.delete_scope(notes, c).unwrap();
    assert!(matches!(
        SharedPersona::open(&dir, core),
        Err(Error::Memory(memnive_core::Error::UnknownScope))
    ));
}

#[test]
fn shared_handles_reject_new_scopes_when_an_existing_scope_is_missing() {
    let root = tempdir().unwrap();
    let dir = root.path().join("persona");
    let first_core = Arc::new(Core::open(root.path().join("first.db")).unwrap());
    let second_core = Arc::new(Core::open(root.path().join("second.db")).unwrap());
    let c = &Cancel::new();
    let first = SharedPersona::open(&dir, first_core.clone()).unwrap();
    first.import_seed(&seed()).unwrap();
    let second = SharedPersona::open(&dir, second_core.clone()).unwrap();
    assert!(first_core.list_scopes(c).unwrap().is_empty());
    assert!(second_core.list_scopes(c).unwrap().is_empty());

    first
        .commit_turn(PARTNER, "session", message("hello"), REPLY, c)
        .unwrap();
    for result in [
        second.record_note(PARTNER, "note", 1, None, c).map(|_| ()),
        second
            .record_background(&BeliefScope::Global, "background", None, None, c)
            .map(|_| ()),
        second
            .commit_turn("new-partner", "session", message("hello"), REPLY, c)
            .map(|_| ()),
    ] {
        assert!(matches!(
            result,
            Err(Error::Memory(memnive_core::Error::UnknownScope))
        ));
        assert!(second_core.list_scopes(c).unwrap().is_empty());
    }
}
