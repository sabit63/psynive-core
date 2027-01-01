use super::*;
use ContextDelivery::{NotSupplied, Supplied};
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

fn save(
    sdk: &SharedPersona,
    session: &str,
    at: i64,
    text: &str,
    reply: &str,
) -> (InputId, InputId) {
    sdk.commit_turn(
        "alice",
        session,
        TurnMessage {
            text,
            occurred_at: at,
            dedupe_key: Some(&format!("u{at}")),
        },
        TurnMessage {
            text: reply,
            occurred_at: at + 1,
            dedupe_key: Some(&format!("r{at}")),
        },
        Supplied,
        &Cancel::new(),
    )
    .unwrap()
}

fn context(sdk: &SharedPersona, c: &Cancel) -> TurnContext {
    sdk.prepare_turn_context(
        &TurnContextInput {
            partner_id: PARTNER.into(),
            session_id: "next".into(),
            query: "Beacon".into(),
            belief_budget: None,
            min_similarity: None,
            preferred_directory: None,
            lexical_filter: None,
        },
        c,
    )
    .unwrap()
}

#[test]
fn shared_icon_inspection_leaves_older_stores_untouched() {
    let dir = tempdir().unwrap();
    let core = Arc::new(Core::open(dir.path().join("host.db")).unwrap());
    let sdk = SharedPersona::open(dir.path(), core).unwrap();
    sdk.import_seed(&seed()).unwrap();
    sdk.set_icon(b"icon").unwrap();
    assert_eq!(
        SharedPersona::inspect_icon(dir.path()).unwrap(),
        sdk.icon().unwrap()
    );
    sdk.clear_icon().unwrap();
    assert_eq!(SharedPersona::inspect_icon(dir.path()).unwrap(), None);
    sdk.0.db.execute("DROP TABLE persona_icon", []).unwrap();
    assert_eq!(SharedPersona::inspect_icon(dir.path()).unwrap(), None);
    assert!(!sdk.0.db.table_exists(None, "persona_icon").unwrap());
}

#[test]
fn shared_background_import_resumes_after_reopening_without_duplicates() {
    let dir = tempdir().unwrap();
    let core = Arc::new(Core::open(dir.path().join("host.db")).unwrap());
    let c = &Cancel::new();
    let global = NewBackground {
        scope: BeliefScope::Global,
        text: "Beacon manual".into(),
        occurred_at: None,
    };
    let docs = [
        global.clone(),
        NewBackground {
            occurred_at: Some(42),
            ..global.clone()
        },
        NewBackground {
            scope: BeliefScope::Partner(PARTNER.into()),
            ..global
        },
    ];
    let sdk = SharedPersona::open(dir.path(), core.clone()).unwrap();
    sdk.import_seed(&seed()).unwrap();
    let partial = sdk.record_backgrounds(&docs[..1], c).unwrap();
    drop(sdk);

    let sdk = SharedPersona::open(dir.path(), core).unwrap();
    let ids = sdk.record_backgrounds(&docs, c).unwrap();
    assert_eq!(ids.len(), docs.len());
    assert_eq!(ids[..1], partial);
    assert_eq!(sdk.record_backgrounds(&docs, c).unwrap(), ids);
    let background = context(&sdk, c).background;
    assert_eq!(background.len(), docs.len());
    for (id, doc) in ids.iter().zip(&docs) {
        let item = background.iter().find(|b| b.input_id == *id).unwrap();
        assert_eq!(item.scope, doc.scope);
        assert_eq!(item.occurred_at, doc.occurred_at);
    }
}

#[test]
fn shared_scope_name_format_is_exact() {
    for name in [
        "psynive-core",
        "psynive-log-abc123",
        "psynive-",
        "psynive-0123456789abcdef0123456789abcde",
        "psynive-0123456789abcdef0123456789abcdef0",
        "psynive-0123456789abcdef0123456789abcdeF",
        "psynive-0123456789abcdef0123456789abcdef-log-abc123",
    ] {
        assert!(!is_shared_scope_name(name), "{name}");
    }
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
        .commit_turn(
            PARTNER,
            "session",
            message("Beacon other"),
            REPLY,
            Supplied,
            c,
        )
        .unwrap();
    other
        .record_note(PARTNER, "Beacon other note", 30, c)
        .unwrap();
    other
        .record_note("other-only", "Beacon secret", 31, c)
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
    assert!(empty.notes.is_empty() && empty.background.is_empty() && empty.earlier.is_empty());
    let utterance = message("Beacon first");
    let pair = sdk
        .commit_turn(PARTNER, "session", utterance, REPLY, Supplied, c)
        .unwrap();
    let (id, reply) = pair;
    let note = sdk.record_note(PARTNER, "Beacon note", 5, c).unwrap();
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
        assert!(is_shared_scope_name(name));
        let stored = core.get(scope, input, c).unwrap().unwrap();
        assert_eq!(stored.attributes.environment_id, ENVIRONMENT);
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
        next.earlier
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
        sdk.commit_turn(PARTNER, "session", utterance, REPLY, Supplied, c)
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
        sdk.commit_turn(PARTNER, "session", extra, changed, Supplied, c),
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
    assert!(matches!(
        sdk.commit_turn(PARTNER, "session", utterance, REPLY, Supplied, c),
        Err(Error::Forgotten)
    ));
    assert_eq!(sdk.turn_inputs(PARTNER, "user").unwrap(), Some(pair));
    assert!(sdk.memory_context(PARTNER, id, 0, 0, c).is_err());
    assert!(
        sdk.search_memories(&search, c)
            .unwrap()
            .items
            .iter()
            .all(|m| m.input_id != id)
    );
    let after = context(&sdk, c);
    assert!(after.earlier.is_empty());
    assert_eq!(
        after
            .memories
            .iter()
            .map(|m| m.input_id)
            .collect::<Vec<_>>(),
        [reply]
    );
    interrupt_after_commit(&mut sdk.0, PARTNER, &[note, reply]);
    drop(sdk);
    let sdk = SharedPersona::open(&dir, core.clone()).unwrap();
    let pending = context(&sdk, c);
    assert!(pending.notes.is_empty() && pending.memories.is_empty());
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
    assert_eq!(sdk.turn_inputs(PARTNER, "user").unwrap(), Some(pair));
    assert!(matches!(
        sdk.commit_turn(PARTNER, "session", utterance, REPLY, Supplied, c),
        Err(Error::Forgotten)
    ));
    let next = TurnMessage {
        dedupe_key: Some("next-user"),
        ..message("New message")
    };
    let reply = TurnMessage {
        dedupe_key: Some("next-reply"),
        ..REPLY
    };
    sdk.commit_turn(PARTNER, "next", next, reply, Supplied, c)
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
        let id = sdk.record_note(partner, partner, 10, c).unwrap();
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
                sdk.commit_turn(PARTNER, "session", u, r, Supplied, c),
                Err(Error::Invalid("dedupe_key"))
            ));
        }
    }
    assert!(core.list_scopes(c).unwrap().is_empty());
    sdk.0
        .db
        .execute_batch(
            "CREATE TRIGGER interrupt_turn AFTER INSERT ON shared_turn
             BEGIN SELECT RAISE(ABORT, 'interrupted'); END;",
        )
        .unwrap();
    assert!(matches!(
        sdk.commit_turn(PARTNER, "session", user, REPLY, Supplied, c),
        Err(Error::Sqlite(_))
    ));
    let scope = sdk.0.scope(PARTNER).unwrap().unwrap();
    let originals = || core.export_memories(scope, 10, None, c).unwrap().memories;
    let before = originals();
    assert_eq!(before.len(), 2);
    assert_eq!(sdk.turn_inputs(PARTNER, "user").unwrap(), None);
    assert_eq!(
        sdk.list_conversations(PARTNER, None, c).unwrap(),
        ConversationPage::default()
    );
    assert!(context(&sdk, c).earlier.is_empty());
    assert!(sdk.list_traces(PARTNER).unwrap().is_empty());
    sdk.0
        .db
        .execute_batch("DROP TRIGGER interrupt_turn")
        .unwrap();
    drop(sdk);
    let sdk = SharedPersona::open(&dir, core.clone()).unwrap();
    let fresh_user = TurnMessage {
        dedupe_key: Some("fresh-user"),
        ..user
    };
    let fresh_reply = TurnMessage {
        dedupe_key: Some("fresh-reply"),
        ..REPLY
    };
    let changes = sdk.0.db.total_changes();
    for (u, r) in [(user, fresh_reply), (fresh_user, REPLY)] {
        for session in ["session", "unused"] {
            assert!(matches!(
                sdk.commit_turn(PARTNER, session, u, r, Supplied, c),
                Err(Error::Memory(memnive_core::Error::Conflict))
            ));
        }
    }
    assert_eq!(sdk.0.db.total_changes(), changes);
    assert_eq!(originals(), before);
    assert_eq!(sdk.turn_inputs(PARTNER, "user").unwrap(), None);
    let pair = sdk
        .commit_turn(PARTNER, "session", user, REPLY, NotSupplied, c)
        .unwrap();
    assert_eq!(
        pair,
        (before[0].attributes.input_id, before[1].attributes.input_id)
    );
    assert_eq!(sdk.turn_inputs(PARTNER, "user").unwrap(), Some(pair));
    let (id, _) = pair;
    assert_eq!(originals(), before);
    assert_eq!(context(&sdk, c).earlier.len(), 2);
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
    sdk.record_note(PARTNER, "keep", 1, c).unwrap();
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
    sdk.commit_turn(PARTNER, "session", message("hello"), REPLY, Supplied, c)
        .unwrap();
    drop(sdk);
    assert!(matches!(
        SharedPersona::open(&dir, other.clone()),
        Err(Error::Memory(memnive_core::Error::UnknownScope))
    ));
    assert!(other.list_scopes(c).unwrap().is_empty());
    let sdk = SharedPersona::open(&dir, core.clone()).unwrap();
    sdk.record_note(PARTNER, "note", 1, c).unwrap();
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
        .commit_turn(PARTNER, "session", message("hello"), REPLY, Supplied, c)
        .unwrap();
    for result in [
        second.record_note(PARTNER, "note", 1, c).map(|_| ()),
        second
            .record_background(&BeliefScope::Global, "background", None, None, c)
            .map(|_| ()),
        second
            .commit_turn(
                "new-partner",
                "session",
                message("hello"),
                REPLY,
                Supplied,
                c,
            )
            .map(|_| ()),
    ] {
        assert!(matches!(
            result,
            Err(Error::Memory(memnive_core::Error::UnknownScope))
        ));
        assert!(second_core.list_scopes(c).unwrap().is_empty());
    }
}

#[test]
fn shared_turn_keeps_first_delivery_and_completion_order_across_reopen() {
    let dir = tempdir().unwrap();
    let core = Arc::new(Core::open(dir.path().join("host.db")).unwrap());
    let c = &Cancel::new();
    let sdk = SharedPersona::open(dir.path(), core.clone()).unwrap();
    sdk.import_seed(&seed()).unwrap();
    let first = message("first");
    let next = TurnMessage {
        dedupe_key: Some("user2"),
        ..message("second")
    };
    let reply = TurnMessage {
        dedupe_key: Some("reply2"),
        ..REPLY
    };
    let a = sdk
        .commit_turn(PARTNER, "session", first, REPLY, NotSupplied, c)
        .unwrap();
    let b = sdk
        .commit_turn(PARTNER, "session", next, reply, Supplied, c)
        .unwrap();
    drop(sdk);

    let sdk = SharedPersona::open(dir.path(), core).unwrap();
    assert_eq!(sdk.turn_inputs(PARTNER, "user").unwrap(), Some(a));
    assert_eq!(sdk.turn_inputs(PARTNER, "reply").unwrap(), None);
    assert_eq!(sdk.turn_inputs("bob", "user").unwrap(), None);
    assert_eq!(sdk.turn_of_input(PARTNER, a.0).unwrap(), Some(a));
    assert_eq!(sdk.turn_of_input(PARTNER, a.1).unwrap(), Some(a));
    assert_eq!(sdk.turn_of_input("bob", a.0).unwrap(), None);
    assert_eq!(
        sdk.turn_of_input(PARTNER, InputId::from_bytes([0; 16]))
            .unwrap(),
        None
    );
    assert_eq!(
        sdk.commit_turn(PARTNER, "session", first, REPLY, Supplied, c)
            .unwrap(),
        a
    );
    assert_eq!(
        sdk.commit_turn(PARTNER, "session", next, reply, NotSupplied, c)
            .unwrap(),
        b
    );
    let rows = sdk
        .0
        .db
        .prepare(
            "SELECT utterance_id, reply_id, completed_at, context_supplied, text_state = 'present'
             FROM shared_turn ORDER BY completed_at, turn_id",
        )
        .unwrap()
        .query_map([], |row| {
            Ok((
                (row.get(0)?, row.get(1)?),
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
            ))
        })
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(rows, [(a, 456_i64, false, true), (b, 456_i64, true, true)]);
    for (u, r) in [
        (message("changed"), REPLY),
        (first, reply),
        (next, REPLY),
        (REPLY, first),
    ] {
        assert!(matches!(
            sdk.commit_turn(PARTNER, "session", u, r, Supplied, c),
            Err(Error::Memory(memnive_core::Error::Conflict))
        ));
    }
}

#[test]
fn released_turn_reserves_both_keys_without_restoring_originals() {
    let dir = tempdir().unwrap();
    let core = Arc::new(Core::open(dir.path().join("host.db")).unwrap());
    let sdk = SharedPersona::open(dir.path(), core.clone()).unwrap();
    sdk.import_seed(&seed()).unwrap();
    let c = &Cancel::new();
    let pair = sdk
        .commit_turn(PARTNER, "session", message("first"), REPLY, Supplied, c)
        .unwrap();
    let scope = sdk.0.scope(PARTNER).unwrap().unwrap();
    core.forget(scope, &[pair.0, pair.1], c).unwrap();
    sdk.0
        .db
        .execute(
            "UPDATE shared_turn SET text_state = 'released' WHERE utterance_id = ?",
            [pair.0],
        )
        .unwrap();
    drop(sdk);

    let sdk = SharedPersona::open(dir.path(), core.clone()).unwrap();
    let retry = |u, r| sdk.commit_turn(PARTNER, "other", u, r, NotSupplied, c);
    assert_eq!(retry(message("changed"), REPLY).unwrap(), pair);
    assert_eq!(sdk.turn_inputs(PARTNER, "user").unwrap(), Some(pair));
    let new = TurnMessage {
        dedupe_key: Some("new"),
        ..REPLY
    };
    let user = message("first");
    for (u, r) in [
        (user, new),
        (new, REPLY),
        (REPLY, new),
        (new, user),
        (REPLY, user),
    ] {
        assert!(matches!(
            retry(u, r),
            Err(Error::Memory(memnive_core::Error::Conflict))
        ));
    }
    assert!(!sdk.0.session_exists(PARTNER, "other").unwrap());
    assert!(
        core.export_memories(scope, 10, None, c)
            .unwrap()
            .memories
            .is_empty()
    );
    let preview = sdk.forget_preview(PARTNER, &[pair.1], c).unwrap();
    sdk.forget_execute_checked(PARTNER, &[pair.1], &preview.check, c)
        .unwrap();
    assert!(matches!(retry(user, REPLY), Err(Error::Forgotten)));
    assert_eq!(sdk.turn_inputs(PARTNER, "user").unwrap(), Some(pair));
}

#[test]
fn standalone_management_rejects_future_shared_versions() {
    let root = tempdir().unwrap();
    let home = Home::resolve(Some(root.path())).unwrap();
    let dir = home.persona_dir("shared").unwrap();
    let core = Arc::new(Core::open(root.path().join("host.db")).unwrap());
    let sdk = SharedPersona::open(&dir, core).unwrap();
    sdk.import_seed(&seed()).unwrap();
    sdk.0
        .db
        .pragma_update(None, "user_version", 0x5053_ffff)
        .unwrap();
    drop(sdk);
    let options = ResetOptions {
        force: true,
        drop_backgrounds: true,
    };
    assert!(matches!(
        Persona::reset(&home, "shared", options, &Cancel::new()),
        Err(Error::UnsupportedSchema {
            found: 0x5053_ffff,
            ..
        })
    ));
    assert!(matches!(
        Persona::delete(&home, "shared", true),
        Err(Error::UnsupportedSchema {
            found: 0x5053_ffff,
            ..
        })
    ));
}

#[test]
fn previous_shared_version_is_rejected_without_migration() {
    let root = tempdir().unwrap();
    let home = Home::resolve(Some(root.path())).unwrap();
    let dir = home.persona_dir("shared").unwrap();
    let core = Arc::new(Core::open(root.path().join("host.db")).unwrap());
    let sdk = SharedPersona::open(&dir, core.clone()).unwrap();
    sdk.0.db.execute_batch("DROP TABLE shared_turn").unwrap();
    sdk.0
        .db
        .pragma_update(None, "user_version", 0x5053_0001)
        .unwrap();
    drop(sdk);
    assert!(matches!(
        SharedPersona::open(&dir, core),
        Err(Error::UnsupportedSchema {
            found: 0x5053_0001,
            expected: 0x5053_0005
        })
    ));
    assert!(matches!(
        Persona::delete(&home, "shared", true),
        Err(Error::UnsupportedSchema { .. })
    ));
    let db = Connection::open(dir.join("persona.db")).unwrap();
    assert!(!db.table_exists(None, "shared_turn").unwrap());
}

#[test]
fn notes_scope_precedes_notes_and_only_the_latest_surviving_text_is_reused() {
    let dir = tempdir().unwrap();
    let core = Arc::new(Core::open(dir.path().join("host.db")).unwrap());
    let sdk = SharedPersona::open(dir.path(), core.clone()).unwrap();
    sdk.import_seed(&seed()).unwrap();
    let c = &Cancel::new();
    let scope = sdk.ensure_notes_scope(PARTNER, c).unwrap();
    assert_eq!(
        sdk.scope_bindings(c).unwrap(),
        [(scope, ScopePurpose::Notes(PARTNER.into()))]
    );
    assert!(
        core.export_memories(scope, 10, None, c)
            .unwrap()
            .memories
            .is_empty()
    );
    drop(sdk);
    let mut sdk = SharedPersona::open(dir.path(), core.clone()).unwrap();
    assert_eq!(sdk.ensure_notes_scope(PARTNER, c).unwrap(), scope);
    let first = sdk.record_note(PARTNER, "A", 4, c).unwrap();
    assert_eq!(sdk.record_note(PARTNER, "A", 3, c).unwrap(), first);
    let withdrawal = sdk.record_note(PARTNER, "withdrawal", 2, c).unwrap();
    let last = sdk.record_note(PARTNER, "A", 1, c).unwrap();
    assert_ne!(first, last);
    let notes = sdk.0.list_notes(PARTNER, c).unwrap();
    assert_eq!(
        notes
            .iter()
            .map(|n| (n.input_id, n.occurred_at))
            .collect::<Vec<_>>(),
        [(first, 4), (withdrawal, 2), (last, 1)]
    );
    assert_ne!(sdk.record_note("bob", "A", 1, c).unwrap(), last);
    interrupt_after_commit(&mut sdk.0, PARTNER, &[last]);
    assert!(core.get(scope, last, c).unwrap().is_some());
    assert_eq!(
        sdk.record_note(PARTNER, "withdrawal", 5, c).unwrap(),
        withdrawal
    );
    assert_eq!(
        core.export_memories(scope, 10, None, c)
            .unwrap()
            .memories
            .len(),
        3
    );
}

mod learning;
mod read;
mod release;
mod selection;

#[test]
fn shared_open_rejects_the_format_without_release_indexes_and_view() {
    let dir = tempdir().unwrap();
    let core = Arc::new(Core::open(dir.path().join("host.db")).unwrap());
    let sdk = SharedPersona::open(dir.path(), core.clone()).unwrap();
    sdk.0
        .db
        .execute_batch(
            "DROP VIEW shared_text_trace;
         DROP INDEX shared_turn_releasing;
         DROP INDEX shared_turn_by_completion;
         CREATE INDEX shared_turn_by_completion ON shared_turn(partner_id, completed_at, turn_id);
         PRAGMA user_version = 0x50530002",
        )
        .unwrap();
    drop(sdk);
    assert!(matches!(
        SharedPersona::open(dir.path(), core),
        Err(Error::UnsupportedSchema {
            found: 0x5053_0002,
            expected: 0x5053_0005
        })
    ));
    let db = Connection::open(dir.path().join("persona.db")).unwrap();
    assert_eq!(
        db.pragma_query_value(None, "user_version", |row| row.get::<_, i32>(0))
            .unwrap(),
        0x5053_0002
    );
}

#[test]
fn shared_open_rejects_the_version_without_piece_progress() {
    let dir = tempdir().unwrap();
    let core = Arc::new(Core::open(dir.path().join("host.db")).unwrap());
    let sdk = SharedPersona::open(dir.path(), core.clone()).unwrap();
    sdk.0
        .db
        .execute_batch(
            "ALTER TABLE shared_turn DROP COLUMN read_bytes;
         PRAGMA user_version = 0x50530003",
        )
        .unwrap();
    drop(sdk);
    assert!(matches!(
        SharedPersona::open(dir.path(), core),
        Err(Error::UnsupportedSchema {
            found: 0x5053_0003,
            expected: 0x5053_0005
        })
    ));
}

#[test]
fn inspect_access_rejects_invalid_or_cancelled_requests_before_opening() {
    let root = tempdir().unwrap();
    let dir = root.path().join("missing");
    let c = &Cancel::new();
    assert!(matches!(
        SharedPersona::inspect_access(&dir, "Alice", false, c),
        Err(Error::Invalid("partner_id"))
    ));
    c.cancel();
    assert!(matches!(
        SharedPersona::inspect_access(&dir, "alice", true, c),
        Err(Error::Memory(memnive_core::Error::Cancelled))
    ));
    assert!(SharedPersona::inspect_access(&dir, "alice", true, &Cancel::new()).is_err());
    assert!(!dir.exists());
}

#[test]
fn inspect_access_requires_an_imported_seed_without_creating_files() {
    let root = tempdir().unwrap();
    let dir = root.path().join("persona");
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join("persona.db");
    let inspect = || SharedPersona::inspect_access(&dir, "alice", true, &Cancel::new());
    assert!(inspect().is_err());
    assert!(!path.exists());
    std::fs::File::create(&path).unwrap();
    assert!(matches!(inspect(), Err(Error::SeedMissing)));
    assert_eq!(path.metadata().unwrap().len(), 0);
    assert_eq!(dir.read_dir().unwrap().count(), 1);

    let core = Arc::new(Core::open(root.path().join("host.db")).unwrap());
    let _sdk = SharedPersona::open(&dir, core).unwrap();
    let before = dir.read_dir().unwrap().count();
    assert!(matches!(inspect(), Err(Error::SeedMissing)));
    assert_eq!(dir.read_dir().unwrap().count(), before);
}

#[test]
fn inspect_access_preserves_a_wal_beside_an_empty_database() {
    let dir = tempdir().unwrap();
    let db = dir.path().join("persona.db");
    let wal = dir.path().join("persona.db-wal");
    std::fs::File::create(&db).unwrap();
    std::fs::write(&wal, b"recovery evidence").unwrap();
    assert!(matches!(
        SharedPersona::inspect_access(dir.path(), "alice", false, &Cancel::new()),
        Err(Error::Invalid("persona.db"))
    ));
    assert_eq!(std::fs::read(wal).unwrap(), b"recovery evidence");
    assert_eq!(db.metadata().unwrap().len(), 0);
}

#[test]
fn inspect_access_uses_seed_without_migrating_a_missing_direction_table() {
    let dir = tempdir().unwrap();
    let core = Arc::new(Core::open(dir.path().join("host.db")).unwrap());
    let sdk = SharedPersona::open(dir.path(), core).unwrap();
    sdk.import_seed(&Seed {
        learning_direction: Some("Listen first".into()),
        ..seed()
    })
    .unwrap();
    let expected = sdk.effective_learning_direction().unwrap();
    sdk.0
        .db
        .execute("DROP TABLE learning_direction_override", [])
        .unwrap();
    let snapshot =
        SharedPersona::inspect_access(dir.path(), "alice", true, &Cancel::new()).unwrap();
    let direction = snapshot.learning_direction.unwrap();
    assert_eq!(direction, expected);
    assert_eq!(direction.source, LearningDirectionSource::Seed);
    assert_eq!(direction.revision, 0);
    assert_eq!(direction.updated_at, None);
    assert!(
        !sdk.0
            .db
            .table_exists(None, "learning_direction_override")
            .unwrap()
    );
}

#[test]
fn inspect_access_reads_committed_state_during_a_live_wal_write() {
    let dir = tempdir().unwrap();
    let core = Arc::new(Core::open(dir.path().join("host.db")).unwrap());
    let sdk = SharedPersona::open(dir.path(), core).unwrap();
    sdk.import_seed(&seed()).unwrap();
    save(&sdk, "chat", 1, "first", "ok");
    // Keep all file access inside SQLite so closing a raw fd cannot drop POSIX locks.
    let inspect =
        || SharedPersona::inspect_access(dir.path(), "alice", false, &Cancel::new()).unwrap();
    let tx = sdk.0.db.unchecked_transaction().unwrap();
    tx.execute("UPDATE shared_turn SET text_state = 'releasing'", [])
        .unwrap();
    assert!(!inspect().has_pending_release);
    tx.commit().unwrap();
    assert!(inspect().has_pending_release);
    sdk.0.finish_releases(&Cancel::new()).unwrap();
    assert!(!inspect().has_pending_release);
}

#[test]
fn inspect_access_matches_seed_bindings_and_each_direction_source() {
    let dir = tempdir().unwrap();
    let c = &Cancel::new();
    let core = Arc::new(Core::open(dir.path().join("host.db")).unwrap());
    let sdk = SharedPersona::open(dir.path(), core).unwrap();
    sdk.import_seed(&Seed {
        learning_direction: Some("Listen first".into()),
        ..seed()
    })
    .unwrap();
    save(&sdk, "chat", 1, "first", "ok");
    sdk.ensure_notes_scope("bob", c).unwrap();
    let check = |source| {
        let direction = sdk.effective_learning_direction().unwrap();
        assert_eq!(direction.source, source);
        let snapshot = SharedPersona::inspect_access(dir.path(), "alice", true, c).unwrap();
        assert_eq!(
            snapshot.seed,
            SharedPersona::inspect_seed(dir.path()).unwrap()
        );
        assert_eq!(
            snapshot.bindings,
            SharedPersona::inspect_scope_bindings(dir.path()).unwrap()
        );
        assert!(!snapshot.has_uncleaned_forgetting);
        assert!(!snapshot.has_pending_release);
        assert_eq!(snapshot.learning_direction.as_ref(), Some(&direction));
        assert_eq!(
            SharedPersona::inspect_access(dir.path(), "alice", false, c).unwrap(),
            SharedAccessSnapshot {
                learning_direction: None,
                ..snapshot
            }
        );
        direction.state_version
    };
    let version = check(LearningDirectionSource::Seed);
    let _ = sdk
        .set_learning_direction("Ask questions", version, c)
        .unwrap();
    let version = check(LearningDirectionSource::Override);
    let _ = sdk.clear_learning_direction(version, c).unwrap();
    check(LearningDirectionSource::Cleared);
}

#[test]
fn inspect_access_reports_pending_work_without_changing_files_or_resuming_it() {
    let root = tempdir().unwrap();
    let dir = root.path().join("persona");
    let core = Arc::new(Core::open(root.path().join("host.db")).unwrap());
    let c = &Cancel::new();
    let mut sdk = SharedPersona::open(&dir, core.clone()).unwrap();
    sdk.import_seed(&seed()).unwrap();
    save(&sdk, "chat", 1, "first", "ok");
    let id = sdk.record_note("bob", "forget me", 10, c).unwrap();
    interrupt_after_commit(&mut sdk.0, "bob", &[id]);
    let pending = SharedPersona::inspect_access(&dir, "alice", false, c).unwrap();
    assert!(pending.has_uncleaned_forgetting);
    assert!(!pending.has_pending_release);
    sdk.0
        .db
        .execute("UPDATE shared_turn SET text_state = 'releasing'", [])
        .unwrap();

    // Leave the committed WAL on disk, then close all handles before reading bytes.
    sdk.0
        .db
        .set_db_config(
            rusqlite::config::DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE,
            true,
        )
        .unwrap();
    drop(sdk);
    let files = || {
        ["persona.db", "persona.db-wal"].map(|name| {
            let path = dir.join(name);
            let modified = path.metadata().unwrap().modified().unwrap();
            (modified, std::fs::read(path).unwrap())
        })
    };
    let before = files();
    for include_direction in [false, true] {
        for partner in ["alice", "bob"] {
            let snapshot =
                SharedPersona::inspect_access(&dir, partner, include_direction, c).unwrap();
            assert!(snapshot.has_uncleaned_forgetting);
            assert_eq!(snapshot.has_pending_release, partner == "alice");
            assert!(
                files() == before,
                "inspection changed persona.db or its WAL"
            );
        }
    }

    // A normal open completes both the release and its prerequisite cleanup.
    let _sdk = SharedPersona::open(&dir, core).unwrap();
    let snapshot = SharedPersona::inspect_access(&dir, "alice", false, c).unwrap();
    assert!(!snapshot.has_pending_release);
    assert!(!snapshot.has_uncleaned_forgetting);
}

#[test]
fn inspect_scope_bindings_without_core_rejects_cross_table_duplicates() {
    let dir = tempdir().unwrap();
    let c = &Cancel::new();
    let core = Arc::new(Core::open(dir.path().join("host.db")).unwrap());
    let sdk = SharedPersona::open(dir.path(), core).unwrap();
    sdk.import_seed(&seed()).unwrap();
    save(&sdk, "chat", 1, "first", "ok");
    sdk.ensure_notes_scope(PARTNER, c).unwrap();
    let expected = sdk.scope_bindings(c).unwrap();
    drop(sdk);
    std::fs::remove_file(dir.path().join("host.db")).unwrap();
    assert_eq!(
        SharedPersona::inspect_scope_bindings(dir.path()).unwrap(),
        expected
    );
    let db = rusqlite::Connection::open(dir.path().join("persona.db")).unwrap();
    db.execute("UPDATE shared_material SET scope_id = (SELECT scope_id FROM partner WHERE partner_id = 'alice')", []).unwrap();
    assert!(matches!(
        SharedPersona::inspect_scope_bindings(dir.path()),
        Err(Error::Invalid("scope binding"))
    ));
    assert!(matches!(
        SharedPersona::inspect_access(dir.path(), "alice", false, c),
        Err(Error::Invalid("scope binding"))
    ));
}

#[test]
fn inspect_scope_bindings_does_not_create_or_migrate() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("persona.db");
    assert!(SharedPersona::inspect_scope_bindings(dir.path()).is_err());
    assert!(!path.exists());
    let db = rusqlite::Connection::open(&path).unwrap();
    assert!(
        SharedPersona::inspect_scope_bindings(dir.path())
            .unwrap()
            .is_empty()
    );
    assert_eq!(std::fs::metadata(&path).unwrap().len(), 0);
    db.execute("CREATE TABLE unknown(id)", []).unwrap();
    for version in [0, 1, 2, 0x5053_0004] {
        db.pragma_update(None, "user_version", version).unwrap();
        assert!(matches!(
            SharedPersona::inspect_access(dir.path(), "alice", false, &Cancel::new()),
            Err(Error::UnsupportedSchema { found, expected: SHARED_VERSION }) if found == version
        ));
        assert!(matches!(SharedPersona::inspect_scope_bindings(dir.path()),
            Err(Error::UnsupportedSchema { found, expected: SHARED_VERSION }) if found == version));
    }
}

#[cfg(unix)]
#[test]
fn inspect_scope_bindings_refuses_symlinks() {
    let dir = tempdir().unwrap();
    let target = dir.path().join("target.db");
    std::fs::File::create(&target).unwrap();
    std::os::unix::fs::symlink(target, dir.path().join("persona.db")).unwrap();
    assert!(SharedPersona::inspect_scope_bindings(dir.path()).is_err());
    assert!(matches!(
        SharedPersona::inspect_access(dir.path(), "alice", false, &Cancel::new()),
        Err(Error::Sqlite(rusqlite::Error::SqliteFailure(_, None)))
    ));
}

#[test]
fn note_batches_validate_all_fields_before_creating_a_scope() {
    let dir = tempdir().unwrap();
    let core = Arc::new(Core::open(dir.path().join("host.db")).unwrap());
    let sdk = SharedPersona::open(dir.path(), core).unwrap();
    let c = &Cancel::new();
    let note = |text: &str, occurred_at, key: &str| NewNote {
        text: text.into(),
        occurred_at,
        dedupe_key: key.into(),
    };
    let first = note("first", 0, "1");
    assert!(sdk.record_notes(PARTNER, &[], c).unwrap().is_empty());
    assert!(sdk.export_notes(PARTNER, c).unwrap().is_empty());
    assert!(sdk.export_backgrounds(PARTNER, c).unwrap().is_empty());
    assert!(sdk.scope_bindings(c).unwrap().is_empty());
    assert!(matches!(
        sdk.record_notes("bad id", std::slice::from_ref(&first), c),
        Err(Error::Invalid("partner_id"))
    ));
    for (invalid, field) in [
        (note("second", 1, ""), "dedupe_key"),
        (note("second", -1, "2"), "occurred_at"),
        (note("", 1, "2"), "text"),
        (note("x\0", 1, "2"), "text"),
        (note(&"茶".repeat(1_048_577), 1, "2"), "text"),
    ] {
        assert!(matches!(
            sdk.record_notes(PARTNER, &[first.clone(), invalid], c),
            Err(Error::Invalid(actual)) if actual == field
        ));
    }
    let conflict = note("first", 1, "1");
    assert!(matches!(
        sdk.record_notes(PARTNER, &[first, conflict], c),
        Err(Error::Memory(memnive_core::Error::Conflict))
    ));
    assert!(sdk.scope_bindings(c).unwrap().is_empty());
}

#[test]
fn shared_note_retries_keep_the_raw_key_private_to_the_host() {
    let dir = tempdir().unwrap();
    let core = Arc::new(Core::open(dir.path().join("host.db")).unwrap());
    let sdk = SharedPersona::open(dir.path(), core.clone()).unwrap();
    let c = &Cancel::new();
    let notes = [NewNote {
        text: "private".into(),
        occurred_at: 1,
        dedupe_key: "user".into(),
    }];
    let ids = sdk.record_notes(PARTNER, &notes, c).unwrap();
    assert!(core.dedupe_scopes(&["user"], c).unwrap()[0].is_empty());
    let (host, _) = host_memory(&core, "work", c);
    assert_eq!(sdk.record_notes(PARTNER, &notes, c).unwrap(), ids);
    assert_eq!(core.dedupe_scopes(&["user"], c).unwrap(), [vec![host]]);
    assert_eq!(sdk.export_notes(PARTNER, c).unwrap().len(), 1);
}

#[test]
fn note_import_resumes_in_save_order_and_preserves_repeated_text_across_pages() {
    let dir = tempdir().unwrap();
    let core = Arc::new(Core::open(dir.path().join("host.db")).unwrap());
    let sdk = SharedPersona::open(dir.path(), core.clone()).unwrap();
    sdk.import_seed(&seed()).unwrap();
    let c = &Cancel::new();
    let notes: Vec<_> = (0..103)
        .map(|i| NewNote {
            text: ["A", "B", "C", "A"][i % 4].into(),
            occurred_at: 103 - i as i64 / 5,
            dedupe_key: format!("source-{i}"),
        })
        .collect();
    let prefix = sdk.record_notes(PARTNER, &notes[..2], c).unwrap();
    drop(sdk);

    let mut sdk = SharedPersona::open(dir.path(), core.clone()).unwrap();
    let ids = sdk.record_notes(PARTNER, &notes, c).unwrap();
    assert_eq!(ids[..2], prefix);
    assert_eq!(ids.iter().collect::<HashSet<_>>().len(), notes.len());
    assert_eq!(sdk.record_notes(PARTNER, &notes, c).unwrap(), ids);
    sdk.record_notes("bob", &notes[..1], c).unwrap();
    let scope = sdk.ensure_notes_scope(PARTNER, c).unwrap();
    let exported = sdk.export_notes(PARTNER, c).unwrap();
    assert_eq!(exported.len(), notes.len());
    for ((item, note), id) in exported.iter().zip(&notes).zip(&ids) {
        assert_eq!(item.input_id, *id);
        assert_eq!(item.text, note.text);
        assert_eq!(item.occurred_at, Some(note.occurred_at));
    }
    let original = core.get(scope, ids[0], c).unwrap().unwrap();
    assert_eq!(exported[0].saved_at, original.attributes.saved_at);

    interrupt_after_commit(&mut sdk.0, PARTNER, &ids[..1]);
    assert!(matches!(
        sdk.record_notes(PARTNER, &notes, c),
        Err(Error::Forgotten)
    ));
    assert_eq!(sdk.export_notes(PARTNER, c).unwrap(), exported[1..]);

    assert_eq!(sdk.finish_all_forgetting(c).unwrap(), 1);
    let recreated = sdk.record_notes(PARTNER, &notes[..1], c).unwrap();
    assert_ne!(recreated[0], ids[0]);
    let after = sdk.export_notes(PARTNER, c).unwrap();
    assert_eq!(after[..notes.len() - 1], exported[1..]);
    assert_eq!(after.last().unwrap().input_id, recreated[0]);
}

#[test]
fn background_export_is_scoped_stable_and_independent_of_seed_template() {
    let dir = tempdir().unwrap();
    let core = Arc::new(Core::open(dir.path().join("host.db")).unwrap());
    let sdk = SharedPersona::open(dir.path(), core).unwrap();
    sdk.import_seed(&seed()).unwrap();
    let c = &Cancel::new();
    let private = BeliefScope::Partner(PARTNER.into());
    let global = BeliefScope::Global;
    let save = |scope: &BeliefScope, text: &str, time| {
        sdk.record_background(scope, text, time, None, c).unwrap()
    };
    let first = save(&private, "private", None);
    save(&BeliefScope::Partner("bob".into()), "other", None);
    let late = save(&global, "late", Some(20));
    let gone = save(&global, "gone", None);
    let early = save(&global, "early", Some(10));
    let duplicate = save(&private, "private", None);
    sdk.0.forget_background(&global, &[gone], c).unwrap();

    let docs = sdk.export_backgrounds(PARTNER, c).unwrap();
    assert_eq!(docs, sdk.export_backgrounds(PARTNER, c).unwrap());
    assert_eq!(
        docs.iter()
            .map(|doc| (doc.input_id, &doc.scope, doc.text.as_str(), doc.occurred_at))
            .collect::<Vec<_>>(),
        [
            (late, &global, "late", Some(20)),
            (early, &global, "early", Some(10)),
            (first, &private, "private", None),
            (duplicate, &private, "private", None),
        ]
    );
    let scopes = sdk.0.background_scopes(PARTNER, c).unwrap();
    for doc in &docs {
        let (&id, _) = scopes
            .iter()
            .find(|(_, scope)| **scope == doc.scope)
            .unwrap();
        let original = sdk.0.memory.get(id, doc.input_id, c).unwrap().unwrap();
        assert_eq!(doc.saved_at, original.attributes.saved_at);
    }
    assert_eq!(
        sdk.seed_template(c)
            .unwrap()
            .backgrounds
            .iter()
            .map(|doc| doc.text.as_str())
            .collect::<Vec<_>>(),
        ["early", "late"]
    );
}
