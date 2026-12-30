use super::*;

const HERE: [u8; 32] = [1; 32];
const AWAY: [u8; 32] = [2; 32];

fn commit(
    sdk: &SharedPersona,
    session: &str,
    at: i64,
    key: [u8; 32],
    text: &str,
    reply: &str,
) -> (InputId, InputId) {
    sdk.commit_turn_with_directory(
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
        Some(key),
        &Cancel::new(),
    )
    .unwrap()
}

fn key_of(sdk: &SharedPersona, id: InputId) -> Option<[u8; 32]> {
    use rusqlite::OptionalExtension;
    sdk.0
        .db
        .query_row(
            "SELECT directory_key FROM shared_turn_directory WHERE utterance_id = ?",
            [id],
            |row| row.get(0),
        )
        .optional()
        .unwrap()
}

#[test]
fn writable_v5_open_adds_directory_metadata_without_changing_existing_turns() {
    let (dir, sdk) = setup(&seed());
    let core = sdk.0.memory.clone();
    let old = save(&sdk, "past", 1, "Old", "Reply");
    sdk.0
        .db
        .execute_batch("DROP TABLE shared_turn_directory")
        .unwrap();
    drop(sdk);
    SharedPersona::inspect_scope_bindings(dir.path()).unwrap();
    let db = Connection::open(dir.path().join("persona.db")).unwrap();
    assert!(!db.table_exists(None, "shared_turn_directory").unwrap());
    let sdk = SharedPersona::open(dir.path(), core).unwrap();
    assert_eq!(
        db.pragma_query_value(None, "user_version", |row| row.get::<_, i32>(0))
            .unwrap(),
        0x5053_0005
    );
    let index: bool = db
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE type='index'
                            AND name='shared_turn_directory_by_key')",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(index);
    assert_eq!(commit(&sdk, "past", 1, HERE, "Old", "Reply"), old);
    assert_eq!(key_of(&sdk, old.0), None);
    let new = commit(&sdk, "past", 3, HERE, "New", "Reply");
    assert_eq!(commit(&sdk, "past", 3, AWAY, "New", "Reply"), new);
    assert_eq!(key_of(&sdk, new.0), Some(HERE));
}

#[test]
fn directory_write_failure_rolls_back_turn_provenance() {
    let (_dir, sdk) = setup(&seed());
    sdk.0
        .db
        .execute_batch(
            "CREATE TRIGGER interrupt_directory AFTER INSERT ON shared_turn_directory
         BEGIN SELECT RAISE(ABORT, 'interrupted'); END;",
        )
        .unwrap();
    let retry = || {
        sdk.commit_turn_with_directory(
            "alice",
            "past",
            message("Old"),
            REPLY,
            Supplied,
            Some(HERE),
            &Cancel::new(),
        )
    };
    assert!(retry().is_err());
    assert_eq!(sdk.turn_inputs("alice", "user").unwrap(), None);
    assert!(sdk.list_traces("alice").unwrap().is_empty());
    sdk.0
        .db
        .execute_batch("DROP TRIGGER interrupt_directory")
        .unwrap();
    let (id, _) = retry().unwrap();
    assert_eq!(key_of(&sdk, id), Some(HERE));
    assert_eq!(sdk.list_traces("alice").unwrap().len(), 1);
}

#[test]
fn forgetting_either_side_and_releasing_text_remove_only_affected_keys() {
    let (_dir, sdk) = setup(&seed());
    let c = &Cancel::new();
    let first = commit(&sdk, "past", 1, HERE, "First", "Reply");
    let second = commit(&sdk, "past", 3, HERE, "Second", "Reply");
    let old = commit(&sdk, "past", 5, HERE, "Old", "Reply");
    sdk.0
        .forget_execute("alice", &[first.0, second.1], c)
        .unwrap();
    assert_eq!(key_of(&sdk, first.0), None);
    assert_eq!(key_of(&sdk, second.0), None);
    assert_eq!(key_of(&sdk, old.0), Some(HERE));
    for i in 1..=20 {
        commit(&sdk, "now", i * 10, AWAY, "New", "Reply");
    }
    assert_eq!(sdk.release_turn_text("alice", false, c).unwrap(), 3);
    assert_eq!(commit(&sdk, "past", 5, HERE, "Old", "Reply"), old);
    assert_eq!(key_of(&sdk, old.0), None);
    let remaining: i64 = sdk
        .0
        .db
        .query_row("SELECT count(*) FROM shared_turn_directory", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(remaining, 20);
}

#[test]
fn earlier_prefers_old_sessions_before_the_session_cap_and_tracks_retained_ids() {
    let (_dir, sdk) = setup(&seed());
    let c = &Cancel::new();
    let old = commit(&sdk, "a", 1, HERE, "Old", "Reply");
    save(&sdk, "b", 3, "Other", "Reply");
    let other = commit(&sdk, "c", 5, AWAY, "Other", "Reply");
    let legacy = save(&sdk, "d", 7, "Legacy", "Reply");
    let start = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
        + 1000;
    commit(&sdk, "now", start, HERE, "Current", "Reply");
    let mut request = input("now");
    let plain = sdk.prepare_turn_context(&request, c).unwrap();
    assert!(!ids(&plain.earlier).contains(&old.0));
    assert!(plain.same_directory_earlier.is_empty());
    request.preferred_directory = Some([3; 32]);
    assert_eq!(sdk.prepare_turn_context(&request, c).unwrap(), plain);
    request.preferred_directory = Some(HERE);
    let (ctx, ()) = sdk
        .prepare_turn_context_with_selection(&request, c, |draft| {
            let all = [old.0, old.1, other.0, other.1, legacy.0, legacy.1];
            assert_eq!(ids(&draft.earlier), all);
            assert_eq!(draft.same_directory_earlier, HashSet::from([old.0, old.1]));
            assert_eq!(draft.previously_available_earlier, Some(HashSet::from(all)));
            SharedTurnSelection {
                earlier: EarlierSelection {
                    included: HashSet::from([old.1, legacy.0]),
                    output: (),
                },
                belief_budget: 0,
                belief_len: |_: &ContextBelief| 0,
            }
        })
        .unwrap();
    assert_eq!(ctx.same_directory_earlier, HashSet::from([old.1]));
    assert_eq!(
        ctx.previously_available_earlier,
        Some(HashSet::from([old.1, legacy.0]))
    );
}

#[test]
fn full_preferred_session_window_still_fills_from_those_sessions() {
    let (_dir, sdk) = setup(&seed());
    for (i, session) in ["a", "b", "c", "d"].into_iter().enumerate() {
        commit(&sdk, session, 10 * i as i64, HERE, "Old", "Reply");
    }
    commit(&sdk, "b", 40, AWAY, "Other", "Reply");
    commit(&sdk, "e", 50, AWAY, "Outside", "Reply");
    let request = TurnContextInput {
        preferred_directory: Some(HERE),
        ..input("now")
    };
    let ctx = sdk.prepare_turn_context(&request, &Cancel::new()).unwrap();
    assert_eq!(
        ctx.earlier
            .iter()
            .map(|m| m.occurred_at)
            .collect::<Vec<_>>(),
        [10, 11, 20, 21, 30, 31, 40, 41]
    );
    assert_eq!(ctx.same_directory_earlier.len(), 6);
}

#[test]
fn earlier_prefers_turns_before_the_utterance_cap_even_in_a_mixed_session() {
    let (_dir, sdk) = setup(&seed());
    let old = commit(&sdk, "mixed", 1, HERE, "Old", "Reply");
    for n in 1..=22 {
        commit(&sdk, "mixed", n * 10, AWAY, "Away", "Reply");
    }
    let request = TurnContextInput {
        preferred_directory: Some(HERE),
        ..input("now")
    };
    let ctx = sdk.prepare_turn_context(&request, &Cancel::new()).unwrap();
    let times: Vec<_> = ctx
        .earlier
        .iter()
        .filter(|m| m.speaker == "alice")
        .map(|m| m.occurred_at)
        .collect();
    assert_eq!(
        times,
        std::iter::once(1)
            .chain((4..=22).map(|n| n * 10))
            .collect::<Vec<_>>()
    );
    assert_eq!(ctx.same_directory_earlier, HashSet::from([old.0, old.1]));
    assert!(
        ctx.earlier
            .windows(2)
            .all(|w| w[0].occurred_at <= w[1].occurred_at)
    );
}

#[test]
fn memories_promote_both_roles_before_the_cap_and_keep_relevance_and_pairs() {
    let (_dir, sdk) = setup(&seed());
    let c = &Cancel::new();
    let pair = commit(
        &sdk,
        "past",
        1,
        HERE,
        "Beacon among many unrelated words in a very long question with plenty of additional text",
        "Answer",
    );
    let single = commit(
        &sdk,
        "past",
        3,
        HERE,
        "Question",
        "Beacon with several other words and a few more",
    );
    let others: Vec<_> = (1..=6)
        .map(|i| {
            commit(
                &sdk,
                "past",
                10 * i,
                AWAY,
                &format!("Beacon{}", " word".repeat(i as usize)),
                "Reply",
            )
        })
        .collect();
    commit(&sdk, "now", 100, HERE, "Beacon", "Beacon");
    let prepare = |preferred_directory, lexical_filter| {
        let request = TurnContextInput {
            preferred_directory,
            lexical_filter,
            ..input("now")
        };
        let (ctx, ()) = sdk
            .prepare_turn_context_with_selection(&request, c, |_| SharedTurnSelection {
                // Ordinary search can also hit adjacent messages. Keep the two
                // non-query sides in earlier only for the unfiltered comparison.
                earlier: EarlierSelection {
                    included: if lexical_filter.is_none() {
                        HashSet::from([pair.1, single.0])
                    } else {
                        HashSet::new()
                    },
                    output: (),
                },
                belief_budget: 0,
                belief_len: |_: &ContextBelief| 0,
            })
            .unwrap();
        ids(&ctx.memories)
    };
    let plain = prepare(None, None);
    assert_eq!(plain.len(), 5);
    assert!(plain.iter().all(|&id| others.iter().any(|p| p.0 == id)));
    assert_eq!(
        prepare(Some(HERE), None),
        [single.1, pair.0, plain[0], plain[1], plain[2]]
    );
    let top = others.iter().find(|p| p.0 == plain[0]).unwrap();
    assert_eq!(
        prepare(Some(HERE), Some(FULL_COVERAGE)),
        [single.1, pair.0, pair.1, top.0, top.1]
    );
}
