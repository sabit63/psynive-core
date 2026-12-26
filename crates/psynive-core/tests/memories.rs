use super::*;

fn search(sdk: &Psynive, partner: &str, query: &str, targets: MemoryTargets) -> Vec<MemoryItem> {
    sdk.search_memories(
        &SearchMemoriesInput {
            partner_id: partner.into(),
            query: query.into(),
            targets,
            ..Default::default()
        },
        None,
        &Cancel::new(),
    )
    .unwrap()
    .items
}

fn find(sdk: &Psynive, partner: &str, targets: MemoryTargets) -> Vec<MemoryItem> {
    sdk.find_memories(
        &FindMemoriesInput {
            partner_id: partner.into(),
            targets,
            ..Default::default()
        },
        &Cancel::new(),
    )
    .unwrap()
    .items
}

fn ids(items: &[MemoryItem]) -> Vec<InputId> {
    items.iter().map(|i| i.input_id).collect()
}

#[test]
fn reads_are_partner_scoped_and_filter_by_material() {
    let (_dir, sdk) = setup();
    let c = Cancel::new();
    let utterance = message(&sdk, 1).input_id;
    let note = sdk.record_note("alice", "こんにちは", 2, None, &c).unwrap();
    let private = sdk
        .record_background(
            &BeliefScope::Partner("alice".into()),
            "こんにちは",
            Some(3),
            None,
            &c,
        )
        .unwrap();
    let public = sdk
        .record_background(&BeliefScope::Global, "こんにちは", None, None, &c)
        .unwrap();
    for partner in ["bob", "alice"] {
        let both = partner == "alice";
        let all = MemoryTargets::default();
        for items in [
            find(&sdk, partner, all),
            search(&sdk, partner, "こんにちは", all),
        ] {
            assert_eq!(items.len(), if both { 4 } else { 1 });
            let shared = items.iter().find(|m| m.input_id == public).unwrap();
            assert_eq!(shared.source, MemorySource::Background(BeliefScope::Global));
            assert_eq!(shared.occurred_at, None);
            if both {
                for (id, source) in [
                    (utterance, MemorySource::Utterance),
                    (note, MemorySource::Note),
                    (
                        private,
                        MemorySource::Background(BeliefScope::Partner("alice".into())),
                    ),
                ] {
                    assert_eq!(
                        items.iter().find(|m| m.input_id == id).unwrap().source,
                        source
                    );
                }
            }
        }
        for id in [note, private, public] {
            assert!(sdk.memory_context(partner, id, 0, 0, &c).is_err());
        }
    }
    sdk.record_utterance(&super::utterance("bob"), &c).unwrap();
    assert!(sdk.memory_context("bob", utterance, 1, 1, &c).is_err());
    let none = MemoryTargets {
        conversation: false,
        notes: false,
        background: false,
    };
    for (targets, expected) in [
        (
            MemoryTargets {
                conversation: true,
                ..none
            },
            vec![utterance],
        ),
        (
            MemoryTargets {
                notes: true,
                ..none
            },
            vec![note],
        ),
        (
            MemoryTargets {
                background: true,
                ..none
            },
            vec![private, public],
        ),
    ] {
        for items in [
            find(&sdk, "alice", targets),
            search(&sdk, "alice", "こんにちは", targets),
        ] {
            assert_eq!(items.len(), expected.len());
            assert!(ids(&items).iter().all(|id| expected.contains(id)));
        }
    }
}

#[test]
fn context_and_search_use_recorded_speakers_and_full_text() {
    let dir = tempdir().unwrap();
    let sdk = Psynive::open(dir.path()).unwrap();
    sdk.import_seed(&Seed {
        name: "Aoi".into(),
        ..seed()
    })
    .unwrap();
    let c = Cancel::new();
    let text = "original ".repeat(300);
    let id = sdk
        .record_utterance(
            &UtteranceInput {
                text: text.clone(),
                occurred_at: 1,
                ..utterance("alice")
            },
            &c,
        )
        .unwrap()
        .input_id;
    let reply = sdk
        .record_turn(
            &TurnInput {
                text: "original".into(),
                occurred_at: 2,
                ..turn()
            },
            &c,
        )
        .unwrap();
    let window = sdk.memory_context("alice", reply, 50, 0, &c).unwrap();
    assert_eq!(ids(&window), [id, reply]);
    assert_eq!(window[0].source, MemorySource::Utterance);
    assert_eq!(window[0].occurred_at, Some(1));
    assert_eq!(window[0].text, text);
    assert_eq!(window[1].source, MemorySource::Reply);
    for items in [
        search(&sdk, "alice", "original", MemoryTargets::default()),
        find(&sdk, "alice", MemoryTargets::default()),
    ] {
        assert_eq!(items.len(), 2);
        assert!(window.iter().all(|item| items.contains(item)));
    }
    for (before, after) in [(51, 0), (0, 51)] {
        assert!(
            sdk.memory_context("alice", reply, before, after, &c)
                .is_err()
        );
    }
}

#[test]
fn orphan_and_interrupted_forget_are_hidden_even_in_neighbours() {
    let (_dir, mut sdk) = setup();
    let c = Cancel::new();
    let first = message(&sdk, 1).input_id;
    let orphan = response(&sdk, 2);
    remove_recorded_input(&sdk, orphan);
    let anchor = response(&sdk, 3);
    let forgotten = message(&sdk, 4).input_id;
    let last = response(&sdk, 5);
    let note = sdk.record_note("alice", "こんにちは", 6, None, &c).unwrap();
    interrupt_after_commit(&mut sdk, "alice", &[forgotten, note]);
    for _ in 0..2 {
        let all = MemoryTargets::default();
        assert_eq!(ids(&find(&sdk, "alice", all)), [last, anchor, first]);
        let hits = search(&sdk, "alice", "こんにちは", all);
        assert_eq!(hits.len(), 3);
        assert!(
            ids(&hits)
                .iter()
                .all(|id| [first, anchor, last].contains(id))
        );
        for id in [orphan, forgotten, note] {
            assert!(matches!(
                sdk.memory_context("alice", id, 50, 50, &c),
                Err(Error::UtteranceMissing)
            ));
        }
        assert_eq!(
            ids(&sdk.memory_context("alice", anchor, 50, 50, &c).unwrap()),
            [first, anchor, last]
        );
        assert!(
            sdk.find_forget_candidates(
                &ForgetCandidateInput {
                    partner_id: "alice".into(),
                    ..Default::default()
                },
                &c
            )
            .unwrap()
            .items
            .iter()
            .any(|m| m.input_id == orphan && !m.recorded)
        );
        sdk.finish_forgetting("alice", &c).unwrap();
    }
}

#[test]
fn cursor_binds_filters_even_for_shared_background_only() {
    let (_dir, sdk) = setup();
    let c = Cancel::new();
    let mut originals = Vec::new();
    for at in 0..24 {
        originals.push(
            sdk.record_background(&BeliefScope::Global, "test", Some(at), None, &c)
                .unwrap(),
        );
    }
    let mut input = FindMemoriesInput {
        partner_id: "alice".into(),
        words: Some("test".into()),
        from: Some(1),
        to: Some(23),
        ..Default::default()
    };
    let page = sdk.find_memories(&input, &c).unwrap();
    assert_eq!(
        ids(&page.items),
        originals[3..23].iter().rev().copied().collect::<Vec<_>>()
    );
    input.cursor = Some(page.next_cursor.unwrap());
    let mut oversized = input.clone();
    oversized
        .cursor
        .as_mut()
        .unwrap()
        .push_str(&"x".repeat(1025));
    assert!(matches!(
        sdk.find_memories(&oversized, &c),
        Err(Error::Invalid("cursor"))
    ));
    for changed in [
        FindMemoriesInput {
            partner_id: "bob".into(),
            ..input.clone()
        },
        FindMemoriesInput {
            targets: MemoryTargets {
                notes: false,
                ..input.targets
            },
            ..input.clone()
        },
        FindMemoriesInput {
            words: None,
            ..input.clone()
        },
        FindMemoriesInput {
            from: None,
            ..input.clone()
        },
        FindMemoriesInput {
            to: None,
            ..input.clone()
        },
    ] {
        assert!(matches!(
            sdk.find_memories(&changed, &c),
            Err(Error::Invalid("cursor"))
        ));
    }
    let page = sdk.find_memories(&input, &c).unwrap();
    assert_eq!(ids(&page.items), [originals[2], originals[1]]);
    assert_eq!(page.next_cursor, None);
}

#[test]
fn continuation_rechecks_provenance_and_skips_empty_pages() {
    let (_dir, sdk) = setup();
    let c = Cancel::new();
    let originals: Vec<_> = (1..=41).map(|at| response(&sdk, at)).collect();
    let mut input = FindMemoriesInput {
        partner_id: "alice".into(),
        ..Default::default()
    };
    let page = sdk.find_memories(&input, &c).unwrap();
    input.cursor = Some(page.next_cursor.unwrap());
    for id in &originals[1..21] {
        remove_recorded_input(&sdk, *id);
    }
    let page = sdk.find_memories(&input, &c).unwrap();
    assert_eq!(ids(&page.items), [originals[0]]);
    assert_eq!(page.next_cursor, None);
    let mut query = SearchMemoriesInput {
        partner_id: "alice".into(),
        query: "こんにちは".into(),
        ..Default::default()
    };
    assert_eq!(
        sdk.search_memories(&query, None, &c).unwrap().items.len(),
        20
    );
    for limit in [0, 101] {
        query.limit = Some(limit);
        assert!(sdk.search_memories(&query, None, &c).is_err());
    }
}
