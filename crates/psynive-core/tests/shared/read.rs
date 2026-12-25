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

    save(&sdk, "released", 3, "gone", "gone");
    for n in 4..=23 {
        save(&sdk, "recent", n, "question", "reply");
    }
    assert_eq!(sdk.release_turn_text("alice", false, c).unwrap(), 1);
    let beliefs = sdk.list_beliefs("alice").unwrap();
    assert_eq!(beliefs[0].evidence.support.traces, 2);
    assert_eq!(beliefs[0].evidence.counter.traces, 1);
    let evidence = sdk.list_belief_evidence("alice", seed_id, c).unwrap();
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
        sdk.list_belief_evidence("bob", seed_id, c).unwrap()[0]
            .utterance
            .input_id,
        bob.0
    );
    assert_eq!(
        other.list_belief_evidence("alice", seed_id, c).unwrap()[0]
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
    let remaining = sdk.list_belief_evidence("alice", seed_id, c).unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].utterance.input_id, one.0);
    assert_eq!(remaining[0].reply, None);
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
    sdk.list_belief_evidence("alice", seed, c).unwrap();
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
