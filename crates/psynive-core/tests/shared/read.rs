use super::*;
use std::time::Duration;

fn open(dir: &std::path::Path, core: Arc<Core>) -> SharedPersona {
    let sdk = SharedPersona::open(dir, core).unwrap();
    sdk.import_seed(&detailed_seed()).unwrap();
    sdk
}

fn fixture() -> (tempfile::TempDir, SharedPersona) {
    let dir = tempdir().unwrap();
    let core = Arc::new(Core::open(dir.path().join("host.db")).unwrap());
    let sdk = open(dir.path(), core);
    (dir, sdk)
}

fn alice_traces(sdk: &SharedPersona) -> Vec<TraceId> {
    sdk.list_traces("alice")
        .unwrap()
        .into_iter()
        .map(|t| t.trace_id)
        .collect()
}

#[test]
fn growth_matches_standalone_and_history_pages_by_version() {
    let (_dir, sdk) = fixture();
    let c = &Cancel::new();
    for day in 1..=43 {
        save(
            &sdk,
            &format!("s{day}"),
            day * 86_400_000,
            "question",
            "reply",
        );
    }
    let ids = alice_traces(&sdk);
    let first = apply(
        &sdk.0,
        &ids[..6],
        vec![
            create(ProposedScope::Partner, "Old.", &ids[..1]),
            Operation::LinkValue {
                value_id: "rest".into(),
                links: links(&ids[..6], Stance::Support),
            },
        ],
    )[0];
    apply(
        &sdk.0,
        &ids[6..7],
        vec![
            replacement(ProposedScope::Partner, first, &ids[6..7]),
            Operation::ArchiveBelief { belief_id: first },
        ],
    );
    let beliefs = sdk.list_beliefs("alice").unwrap();
    assert_eq!(beliefs, sdk.0.list_beliefs("alice").unwrap());
    assert!(beliefs[0].is_seed);
    assert_eq!(beliefs[1].status, BeliefStatus::Archived);
    assert_eq!(beliefs[2].replaces, Some(first));
    assert_eq!(sdk.list_beliefs("bob").unwrap(), beliefs[..1]);
    let values = sdk.list_values().unwrap();
    assert_eq!(values, sdk.0.list_values().unwrap());
    assert_eq!(
        (values[1].seed_level, values[1].level),
        (LevelLabel::VeryLow, LevelLabel::Low)
    );
    for id in &ids[7..27] {
        apply(&sdk.0, &[*id], vec![]);
    }
    let admin = AdminChange::ResetValue {
        value_id: "rest".into(),
    };
    assert!(matches!(
        sdk.0
            .apply_admin_change(&admin, sdk.0.state_version().unwrap())
            .unwrap(),
        AdminOutcome::Accepted { .. }
    ));
    for id in &ids[27..] {
        apply(&sdk.0, &[*id], vec![]);
    }
    let last = sdk.list_traces("alice").unwrap().last().unwrap().input_id;
    sdk.0.forget_execute("alice", &[last], c).unwrap();
    let bob = sdk
        .commit_turn("bob", "s1", message("bob"), REPLY, Supplied, c)
        .unwrap();
    sdk.0.forget_execute("bob", &[bob.0], c).unwrap();

    let mut expected: Vec<_> = sdk
        .0
        .list_evolution_events()
        .unwrap()
        .into_iter()
        .filter(|e| e.partner_id == "alice")
        .rev()
        .map(HistoryEvent::Evolution)
        .collect();
    assert!(matches!(
        expected[0],
        HistoryEvent::Evolution(EvolutionEvent {
            kind: EventKind::Forget { .. },
            ..
        })
    ));
    let admin = sdk.0.list_admin_events().unwrap().remove(0);
    expected.insert(17, HistoryEvent::Admin(admin));
    assert_eq!(expected.len(), 40);
    let first = sdk.list_history("alice", None).unwrap();
    assert_eq!(first.events, expected[..20]);
    assert!(first.next_before_version.is_some());
    let rest = sdk
        .list_history("alice", first.next_before_version)
        .unwrap();
    assert_eq!(rest.events, expected[20..]);
    assert_eq!(rest.next_before_version, None);
}

#[test]
fn evidence_is_partner_local_survives_release_and_hides_forgotten_originals() {
    let (dir, mut sdk) = fixture();
    let c = &Cancel::new();
    let seed_id = sdk.list_beliefs("alice").unwrap()[0].id;
    let one = save(&sdk, "old", 1, "support", "answer");
    let two = save(&sdk, "old", 2, "counter", "other answer");
    let ids = alice_traces(&sdk);
    apply(
        &sdk.0,
        &ids,
        vec![
            link(seed_id, &ids[..1], Stance::Support),
            link(seed_id, &ids[1..], Stance::Counter),
        ],
    );
    let bob = sdk
        .commit_turn("bob", "old", message("private"), REPLY, Supplied, c)
        .unwrap();
    let trace = sdk.list_traces("bob").unwrap()[0].trace_id;
    apply(
        &sdk.0,
        &[trace],
        vec![link(seed_id, &[trace], Stance::Support)],
    );
    let other = open(&dir.path().join("other"), sdk.0.memory.clone());
    save(&other, "old", 1, "foreign", "reply");
    let foreign = alice_traces(&other);
    apply(
        &other.0,
        &foreign,
        vec![link(seed_id, &foreign, Stance::Support)],
    );

    let released = save(&sdk, "released", 3, "gone", "gone");
    for n in 4..=23 {
        save(&sdk, "recent", n, "question", "reply");
    }
    assert_eq!(sdk.release_turn_text("alice", false, c).unwrap(), 1);
    assert_eq!(sdk.get_memory("alice", released.0, c).unwrap(), None);
    assert_eq!(sdk.get_memory("alice", released.1, c).unwrap(), None);
    let beliefs = sdk.list_beliefs("alice").unwrap();
    assert_eq!(beliefs[0].evidence.support.traces, 2);
    assert_eq!(beliefs[0].evidence.counter.traces, 1);
    let evidence = sdk
        .list_belief_evidence("alice", seed_id, None, c)
        .unwrap()
        .items;
    assert_eq!(evidence.len(), 2);
    assert_eq!(evidence[0].links[0].1.stance, Stance::Support);
    assert_eq!(evidence[0].session_id, "old");
    assert_eq!(evidence[0].utterance.input_id, one.0);
    assert_eq!(evidence[0].utterance.occurred_at, Some(1));
    assert_eq!(evidence[0].utterance.text, "support");
    assert_eq!(evidence[0].reply.as_ref().unwrap().text, "answer");
    assert_eq!(evidence[1].links[0].1.stance, Stance::Counter);
    assert_eq!(evidence[1].utterance.input_id, two.0);
    assert_eq!(
        sdk.list_belief_evidence("bob", seed_id, None, c)
            .unwrap()
            .items[0]
            .utterance
            .input_id,
        bob.0
    );
    assert_eq!(
        other
            .list_belief_evidence("alice", seed_id, None, c)
            .unwrap()
            .items[0]
            .utterance
            .text,
        "foreign"
    );

    let page = sdk.list_conversations("alice", None, c).unwrap();
    assert_eq!(page.sessions.len(), 1);
    assert_eq!(page.sessions[0].session_id, "recent");
    let cursor = page.next_cursor.as_deref().unwrap();
    for (persona, partner) in [(&sdk, "bob"), (&other, "alice")] {
        assert!(matches!(
            persona.list_conversations(partner, Some(cursor), c),
            Err(Error::Invalid("cursor"))
        ));
    }
    let old = sdk.list_conversations("alice", Some(cursor), c).unwrap();
    assert_eq!(old.sessions.len(), 1);
    assert_eq!(old.sessions[0].session_id, "old");
    assert_eq!(old.sessions[0].turns.len(), 2);
    assert_eq!(old.sessions[0].turns[0].reply.input_id, two.1);
    assert_eq!(old.next_cursor, None);

    interrupt_after_commit(&mut sdk.0, "alice", &[one.1, two.0]);
    let remaining = sdk
        .list_belief_evidence("alice", seed_id, None, c)
        .unwrap()
        .items;
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].utterance.input_id, one.0);
    assert_eq!(remaining[0].reply, None);
    assert_eq!(remaining[0].context_delivery, Supplied);
    assert_eq!(
        sdk.list_conversations("alice", Some(cursor), c).unwrap(),
        ConversationPage::default()
    );
    assert_eq!(
        sdk.list_conversations("alice", None, c)
            .unwrap()
            .next_cursor,
        None
    );
    assert_eq!(sdk.finish_forgetting("alice", c).unwrap(), 2);
}

#[test]
fn conversation_pages_group_interleaved_sessions_break_ties_and_allow_a_lease() {
    let (_dir, sdk) = fixture();
    let c = &Cancel::new();
    let mut expected = [Vec::new(), Vec::new()];
    for n in 0..43 {
        let i = n % 2;
        let pair = sdk
            .commit_turn(
                "alice",
                ["a", "b"][i],
                TurnMessage {
                    text: &format!("q{n}"),
                    occurred_at: n as i64,
                    dedupe_key: Some(&format!("q{n}")),
                },
                TurnMessage {
                    text: &format!("r{n}"),
                    occurred_at: if n == 0 { 200 } else { 100 },
                    dedupe_key: Some(&format!("r{n}")),
                },
                Supplied,
                c,
            )
            .unwrap();
        if n == 35 {
            sdk.0.forget_execute("alice", &[pair.1], c).unwrap();
        } else {
            expected[i].push(pair);
        }
    }
    for pairs in &mut expected {
        pairs.reverse();
    }
    expected[0].rotate_right(1);
    let AcquireReflection::Acquired(_lease) = sdk
        .acquire_reflection_lease(u32::MAX, Duration::from_secs(90), c)
        .unwrap()
    else {
        panic!()
    };
    let changes = sdk.0.db.total_changes();
    let seed = sdk.list_beliefs("alice").unwrap()[0].id;
    sdk.list_values().unwrap();
    sdk.list_history("alice", None).unwrap();
    sdk.list_belief_evidence("alice", seed, None, c).unwrap();
    let mut page = sdk.list_conversations("alice", None, c).unwrap();
    assert_eq!(sdk.0.db.total_changes(), changes);
    save(&sdk, "backdated", 50, "later save", "reply");
    let mut actual = [Vec::new(), Vec::new()];
    for size in [20, 20, 2] {
        assert_eq!(page.sessions.len(), 2);
        assert_eq!(
            page.sessions.iter().map(|s| s.turns.len()).sum::<usize>(),
            size
        );
        for session in page.sessions {
            let i = match session.session_id.as_str() {
                "a" => 0,
                "b" => 1,
                _ => panic!(),
            };
            for pair in session.turns {
                actual[i].push((pair.utterance.input_id, pair.reply.input_id));
            }
        }
        if size == 2 {
            assert_eq!(page.next_cursor, None);
            break;
        }
        page = sdk
            .list_conversations("alice", Some(&page.next_cursor.unwrap()), c)
            .unwrap();
    }
    assert_eq!(actual, expected);
}

#[test]
fn get_memory_checks_visibility_for_each_source() {
    let (dir, mut sdk) = fixture();
    let c = &Cancel::new();
    let (question, answer) = save(&sdk, "s", 1, "question", "answer");
    let note = sdk.record_note("alice", "note", 2, c).unwrap();
    let alice = BeliefScope::Partner("alice".into());
    let personal = sdk
        .record_background(&alice, "personal", None, None, c)
        .unwrap();
    let global = sdk
        .record_background(&BeliefScope::Global, "global", None, None, c)
        .unwrap();
    let other = open(&dir.path().join("other"), sdk.0.memory.clone());
    for (id, source, text) in [
        (question, MemorySource::Utterance, "question"),
        (answer, MemorySource::Reply, "answer"),
        (note, MemorySource::Note, "note"),
        (personal, MemorySource::Background(alice), "personal"),
        (
            global,
            MemorySource::Background(BeliefScope::Global),
            "global",
        ),
    ] {
        let item = sdk.get_memory("alice", id, c).unwrap().unwrap();
        assert_eq!(item.source, source);
        assert_eq!(item.text, text);
        assert_eq!(item.input_id, id);
        assert_eq!(
            sdk.get_memory("bob", id, c).unwrap(),
            (id == global).then_some(item)
        );
        assert_eq!(other.get_memory("alice", id, c).unwrap(), None);
    }
    let conversation = sdk.0.scope("alice").unwrap().unwrap();
    let notes = sdk.ensure_notes_scope("alice", c).unwrap();
    interrupt_after_commit(&mut sdk.0, "alice", &[question, note]);
    for (scope, id) in [(conversation, question), (notes, note)] {
        assert!(sdk.0.memory.get(scope, id, c).unwrap().is_some());
        assert_eq!(sdk.get_memory("alice", id, c).unwrap(), None);
    }
    assert!(sdk.get_memory("alice", answer, c).unwrap().is_some());
}

#[test]
fn evidence_pages_keep_source_links_together_and_check_cursor_ownership() {
    let (dir, sdk) = fixture();
    let c = &Cancel::new();
    for day in 1..=19 {
        save(
            &sdk,
            &format!("s{day}"),
            day * 86_400_000,
            "question",
            "reply",
        );
    }
    let at = 20 * 86_400_000;
    let boundary = save(&sdk, "s20", at, "boundary", "reply");
    let last = sdk
        .commit_turn(
            "alice",
            "s21",
            TurnMessage {
                occurred_at: at,
                ..message("last")
            },
            TurnMessage {
                occurred_at: at + 1,
                ..REPLY
            },
            NotSupplied,
            c,
        )
        .unwrap();
    let ids = alice_traces(&sdk);
    let sources = apply(
        &sdk.0,
        &ids,
        vec![
            create(ProposedScope::Partner, "First.", &ids[..20]),
            create(ProposedScope::Partner, "Second.", &ids[19..]),
        ],
    );
    let rule = consolidation::merge(&sdk.0, &sources);
    let exact = sdk
        .list_belief_evidence("alice", sources[0], None, c)
        .unwrap();
    assert_eq!(exact.items.len(), 20);
    assert_eq!(exact.next_cursor, None);
    assert!(matches!(
        sdk.list_belief_evidence("alice", rule, Some("invalid"), c),
        Err(Error::Invalid("cursor"))
    ));
    let first = sdk.list_belief_evidence("alice", rule, None, c).unwrap();
    assert_eq!(first.items.len(), 20);
    let item = &first.items[19];
    assert_eq!(item.utterance.input_id, boundary.0);
    assert_eq!(item.context_delivery, Supplied);
    assert_eq!(item.links.iter().map(|l| l.0).collect::<Vec<_>>(), sources);
    let cursor = first.next_cursor.as_deref().unwrap();
    let rest = sdk
        .list_belief_evidence("alice", rule, Some(cursor), c)
        .unwrap();
    assert_eq!(rest.items.len(), 1);
    assert_eq!(rest.items[0].utterance.input_id, last.0);
    assert_eq!(rest.items[0].context_delivery, NotSupplied);
    assert_eq!(rest.next_cursor, None);
    let conversations = sdk.list_conversations("alice", None, c).unwrap();
    assert_eq!(
        conversations.sessions[0].turns[0].context_delivery,
        NotSupplied
    );
    assert_eq!(
        conversations.sessions[1].turns[0].context_delivery,
        Supplied
    );
    let other = open(&dir.path().join("other"), sdk.0.memory.clone());
    save(&other, "s", 1, "foreign", "reply");
    sdk.commit_turn("bob", "s", message("bob"), REPLY, Supplied, c)
        .unwrap();
    for (persona, partner, belief) in [
        (&sdk, "alice", sources[0]),
        (&sdk, "bob", rule),
        (&other, "alice", rule),
        (&sdk, "unknown", rule),
    ] {
        assert!(matches!(
            persona.list_belief_evidence(partner, belief, Some(cursor), c),
            Err(Error::Invalid("cursor"))
        ));
    }
}

#[test]
fn evidence_refills_one_slot_without_skipping_the_rest_of_the_batch() {
    let (_dir, sdk) = fixture();
    let c = &Cancel::new();
    let seed = sdk.list_beliefs("alice").unwrap()[0].id;
    let pairs: Vec<_> = (1..=42)
        .map(|at| save(&sdk, "s", at, "question", "reply"))
        .collect();
    let ids = alice_traces(&sdk);
    apply(&sdk.0, &ids, vec![link(seed, &ids, Stance::Support)]);
    for &(utterance, _) in &pairs[19..40] {
        remove_recorded_input(&sdk.0, utterance);
    }
    let first = sdk.list_belief_evidence("alice", seed, None, c).unwrap();
    assert_eq!(first.items.len(), 20);
    assert_eq!(first.items[19].utterance.input_id, pairs[40].0);
    let cursor = first.next_cursor.as_deref().unwrap();
    let rest = sdk
        .list_belief_evidence("alice", seed, Some(cursor), c)
        .unwrap();
    assert_eq!(rest.items.len(), 1);
    assert_eq!(rest.items[0].utterance.input_id, pairs[41].0);
    assert_eq!(rest.next_cursor, None);
}

#[test]
fn cursor_limits_apply_before_decoding_and_ids_must_be_consistent() {
    use serde_json::json;
    let (_dir, sdk) = fixture();
    save(&sdk, "s", 1, "question", "reply");
    let scope = sdk.0.scope("alice").unwrap().unwrap().to_string();
    let c = &Cancel::new();
    let conversation = json!({"scope":scope, "max_turn_id":1, "completed_at":0, "turn_id":1});
    let evidence = json!({"scope":scope, "belief_id":1, "occurred_at":0, "trace_id":1});
    for (cursor, invalid) in [
        (
            &conversation,
            vec![
                ("turn_id", -1),
                ("max_turn_id", -1),
                ("turn_id", 2),
                ("unknown", 1),
            ],
        ),
        (
            &evidence,
            vec![("belief_id", -1), ("trace_id", -1), ("unknown", 1)],
        ),
    ] {
        let read = |value: &str| {
            if cursor.get("turn_id").is_some() {
                sdk.list_conversations("alice", Some(value), c).map(|_| ())
            } else {
                sdk.list_belief_evidence("alice", BeliefId(1), Some(value), c)
                    .map(|_| ())
            }
        };
        let positional = json!([scope, 1, 0, 1]).to_string();
        assert!(matches!(read(&positional), Err(Error::Invalid("cursor"))));
        let boundary = format!("{:<1024}", cursor.to_string());
        read(&boundary).unwrap();
        assert!(matches!(
            read(&(boundary + " ")),
            Err(Error::Invalid("cursor"))
        ));
        for (field, value) in invalid {
            let mut bad = cursor.clone();
            bad[field] = json!(value);
            assert!(matches!(
                read(&bad.to_string()),
                Err(Error::Invalid("cursor"))
            ));
        }
    }
}

#[test]
fn admin_delete_records_single_and_cascading_impacts() {
    for cascade in [false, true] {
        let (_dir, sdk) = fixture();
        let c = &Cancel::new();
        for day in 1..=6 {
            save(
                &sdk,
                &format!("s{day}"),
                day * 86_400_000,
                "question",
                "reply",
            );
        }
        let ids = alice_traces(&sdk);
        let sources = apply(
            &sdk.0,
            &ids,
            vec![
                create(ProposedScope::Partner, "First.", &ids[..3]),
                create(ProposedScope::Partner, "Second.", &ids[3..]),
            ],
        );
        let mut beliefs = vec![sources[0]];
        if cascade {
            beliefs.push(consolidation::merge(&sdk.0, &sources));
        }
        let change = AdminChange::DeleteBelief {
            belief_id: sources[0],
        };
        let expected = AdminImpact {
            beliefs,
            links: 3,
            replacements: 0,
            exceptions: 0,
        };
        let before = sdk.list_beliefs("alice").unwrap();
        let base = sdk.0.state_version().unwrap();
        let AdminOutcome::Accepted {
            state_version,
            impact,
        } = sdk.preview_admin_change(&change, c).unwrap()
        else {
            panic!("expected valid deletion")
        };
        assert_eq!(state_version, base);
        assert_eq!(impact, expected);
        assert_eq!(sdk.list_beliefs("alice").unwrap(), before);
        assert_eq!(
            sdk.apply_admin_change(&change, state_version, c).unwrap(),
            AdminOutcome::Accepted {
                state_version: base + 1,
                impact: expected.clone()
            }
        );
        assert_eq!(sdk.0.state_version().unwrap(), base + 1);
        let remaining: Vec<_> = sdk
            .list_beliefs("alice")
            .unwrap()
            .into_iter()
            .map(|b| b.id)
            .collect();
        assert_eq!(remaining, [before[0].id, sources[1]]);
        let history = sdk.list_history("alice", None).unwrap();
        let HistoryEvent::Admin(event) = &history.events[0] else {
            panic!("missing admin event")
        };
        assert_eq!(event.state_version, base + 1);
        assert_eq!(event.change, change);
        assert_eq!(event.impact, expected);
        assert_eq!(
            sdk.apply_admin_change(&change, base, c).unwrap(),
            AdminOutcome::Rejected(AdminRejection::StaleVersion {
                expected: base,
                actual: base + 1
            })
        );
    }
}

#[test]
fn admin_delete_rejects_seed_and_unknown_beliefs() {
    let (_dir, sdk) = fixture();
    let c = &Cancel::new();
    let base = sdk.0.state_version().unwrap();
    let seed = sdk.list_beliefs("alice").unwrap()[0].id;
    for (belief_id, reason) in [
        (seed, AdminRejection::SeedBelief),
        (BeliefId(999), AdminRejection::UnknownBelief),
    ] {
        let change = AdminChange::DeleteBelief { belief_id };
        let rejected = AdminOutcome::Rejected(reason);
        assert_eq!(sdk.preview_admin_change(&change, c).unwrap(), rejected);
        assert_eq!(sdk.apply_admin_change(&change, base, c).unwrap(), rejected);
    }
    assert_eq!(sdk.0.state_version().unwrap(), base);
}

fn learned_deletion(sdk: &SharedPersona) -> AdminChange {
    save(sdk, "s1", 1, "question", "reply");
    let ids = alice_traces(sdk);
    let belief_id = apply(
        &sdk.0,
        &ids,
        vec![create(ProposedScope::Partner, "First.", &ids)],
    )[0];
    AdminChange::DeleteBelief { belief_id }
}

fn pending_reply(sdk: &SharedPersona, ttl: Duration) -> ReflectionAttempt {
    use crate::tests::reflection::{EMPTY, Fake};
    let c = &Cancel::new();
    save(sdk, "s2", 3, "another question", "reply");
    let AcquireReflection::Acquired(lease) =
        sdk.acquire_reflection_lease(u32::MAX, ttl, c).unwrap()
    else {
        panic!("expected reflection lease")
    };
    lease.generate(&Fake::new(&[EMPTY]), std::num::NonZeroU32::MAX, c)
}

#[test]
fn admin_delete_can_preview_but_cannot_apply_during_learning() {
    let (_dir, sdk) = fixture();
    let c = &Cancel::new();
    let change = learned_deletion(&sdk);
    let attempt = pending_reply(&sdk, Duration::from_secs(90));
    let AdminOutcome::Accepted { state_version, .. } =
        sdk.preview_admin_change(&change, c).unwrap()
    else {
        panic!("expected valid deletion")
    };
    assert!(matches!(
        sdk.apply_admin_change(&change, state_version, c),
        Err(Error::Leased)
    ));
    assert_eq!(sdk.0.state_version().unwrap(), state_version);
    assert_eq!(
        sdk.commit_reflection_attempt(&attempt).unwrap().result,
        ReflectionResult::NoProposal
    );
}

#[test]
fn rejected_admin_delete_preserves_expired_reply() {
    let (_dir, sdk) = fixture();
    let change = learned_deletion(&sdk);
    let attempt = pending_reply(&sdk, Duration::ZERO);
    let actual = sdk.0.state_version().unwrap();
    let expected = actual - 1;
    assert_eq!(
        sdk.apply_admin_change(&change, expected, &Cancel::new())
            .unwrap(),
        AdminOutcome::Rejected(AdminRejection::StaleVersion { expected, actual })
    );
    assert_eq!(
        sdk.commit_reflection_attempt(&attempt).unwrap().result,
        ReflectionResult::NoProposal
    );
}

#[test]
fn accepted_admin_delete_reclaims_expired_lease() {
    let (_dir, sdk) = fixture();
    let change = learned_deletion(&sdk);
    let attempt = pending_reply(&sdk, Duration::ZERO);
    let base = sdk.0.state_version().unwrap();
    assert!(matches!(
        sdk.apply_admin_change(&change, base, &Cancel::new())
            .unwrap(),
        AdminOutcome::Accepted { .. }
    ));
    assert_eq!(
        sdk.commit_reflection_attempt(&attempt).unwrap().result,
        ReflectionResult::Rejected(Rejection::LeaseLost)
    );
}

#[test]
fn cancelled_admin_delete_preserves_version_and_history() {
    let (_dir, sdk) = fixture();
    let change = learned_deletion(&sdk);
    let base = sdk.0.state_version().unwrap();
    let events = sdk.0.list_admin_events().unwrap();
    let c = Cancel::new();
    c.cancel();
    assert!(matches!(
        sdk.apply_admin_change(&change, base, &c),
        Err(Error::Memory(memnive_core::Error::Cancelled))
    ));
    assert_eq!(sdk.0.state_version().unwrap(), base);
    assert_eq!(sdk.0.list_admin_events().unwrap(), events);
}

#[test]
fn learning_direction_backfill_versioning_history_and_lease() {
    use LearningDirectionOutcome::{Accepted, StaleVersion};
    let (dir, sdk) = fixture();
    let host = sdk.0.memory.clone();
    sdk.0
        .db
        .execute_batch(
            "DROP TABLE learning_direction_override; DROP TABLE learning_direction_event;",
        )
        .unwrap();
    drop(sdk);
    let sdk = open(dir.path(), host);
    assert_eq!(
        sdk.0
            .db
            .pragma_query_value(None, "user_version", |r| r.get::<_, i32>(0))
            .unwrap(),
        SHARED_VERSION
    );
    let cancel = &Cancel::new();
    let base = sdk.effective_learning_direction().unwrap().state_version;
    assert_eq!(
        sdk.set_learning_direction("shared", base, cancel).unwrap(),
        Accepted {
            state_version: base + 1,
            revision: 1,
            changed: true,
        }
    );
    assert_eq!(
        context(&sdk, &Cancel::new()).learning_direction.as_deref(),
        Some("shared")
    );
    assert_eq!(
        sdk.clear_learning_direction(base, cancel).unwrap(),
        StaleVersion {
            expected: base,
            actual: base + 1
        }
    );
    assert!(matches!(
        sdk.set_learning_direction("shared", base + 1, cancel)
            .unwrap(),
        Accepted { changed: false, .. }
    ));
    assert!(matches!(
        sdk.clear_learning_direction(base + 1, cancel).unwrap(),
        Accepted { revision: 2, .. }
    ));
    assert_eq!(
        sdk.effective_learning_direction().unwrap().source,
        LearningDirectionSource::Cleared
    );
    assert!(matches!(
        sdk.reset_learning_direction(base + 2, cancel).unwrap(),
        Accepted { revision: 3, .. }
    ));
    let current = sdk.effective_learning_direction().unwrap();
    assert_eq!(current.source, LearningDirectionSource::Seed);
    let history = sdk.list_history("bob", None).unwrap();
    let expected: Vec<_> = sdk
        .0
        .list_learning_direction_events()
        .unwrap()
        .into_iter()
        .rev()
        .map(HistoryEvent::LearningDirection)
        .collect();
    assert_eq!(expected.len(), 3);
    assert_eq!(history.events, expected);
    assert_eq!(
        sdk.list_history("alice", Some(current.state_version))
            .unwrap()
            .events,
        expected[1..]
    );
    let cancelled = &Cancel::new();
    cancelled.cancel();
    for result in [
        sdk.set_learning_direction("new", current.state_version, cancelled),
        sdk.clear_learning_direction(current.state_version, cancelled),
        sdk.reset_learning_direction(current.state_version, cancelled),
    ] {
        assert!(result.unwrap_err().is_cancelled());
    }
    assert_eq!(sdk.effective_learning_direction().unwrap(), current);
    assert_eq!(sdk.list_history("bob", None).unwrap(), history);
    let attempt = pending_reply(&sdk, Duration::from_secs(90));
    assert!(matches!(
        sdk.set_learning_direction(" ", base, cancel),
        Err(Error::Invalid("learning_direction"))
    ));
    assert!(matches!(
        sdk.set_learning_direction("private", base, cancel),
        Err(Error::Leased)
    ));
    assert!(matches!(
        sdk.reset_learning_direction(current.state_version, cancel),
        Err(Error::Leased)
    ));
    assert_eq!(sdk.effective_learning_direction().unwrap(), current);
    assert_eq!(
        sdk.commit_reflection_attempt(&attempt).unwrap().result,
        ReflectionResult::NoProposal
    );
}
