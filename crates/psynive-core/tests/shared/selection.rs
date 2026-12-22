use super::*;

fn setup(seed: &Seed) -> (tempfile::TempDir, SharedPersona) {
    let dir = tempdir().unwrap();
    let core = Arc::new(Core::open(dir.path().join("host.db")).unwrap());
    let sdk = SharedPersona::open(dir.path(), core).unwrap();
    sdk.import_seed(seed).unwrap();
    (dir, sdk)
}

fn input(session: &str) -> TurnContextInput {
    TurnContextInput {
        partner_id: "alice".into(),
        session_id: session.into(),
        query: "Beacon".into(),
        belief_budget: None,
        min_similarity: None,
    }
}

fn ids(messages: &[Message]) -> Vec<InputId> {
    messages.iter().map(|m| m.input_id).collect()
}

#[test]
fn current_session_is_excluded_before_search_and_evidence_limits() {
    let (_dir, sdk) = setup(&seed());
    let c = &Cancel::new();
    // Both early hits will fall outside the standalone recent window.
    let first = save(&sdk, "now", 1, "Beacon", "Beacon");
    let others = [1, 2, 3].map(|day| {
        save(
            &sdk,
            &format!("other{day}"),
            day * 86_400_000,
            "Beacon question",
            "Beacon reply",
        )
    });
    save(&sdk, "now", 400_000_000, "Beacon", "Beacon");
    let traces: Vec<_> = sdk
        .list_traces("alice")
        .unwrap()
        .iter()
        .map(|t| t.trace_id)
        .collect();
    let belief = apply(
        &sdk.0,
        &traces,
        vec![create(ProposedScope::Partner, "Check the beacon.", &traces)],
    )[0];
    for n in 1..=12 {
        save(&sdk, "now", 400_000_000 + n * 10, "continue", "ok");
    }
    let ctx = sdk.prepare_turn_context(&input("now"), c).unwrap();
    assert!(ctx.recent.is_empty());
    assert!(ctx.earlier.is_empty());
    assert_eq!(ctx.memories.len(), 5);
    assert!(
        ctx.memories
            .iter()
            .all(|m| others.iter().any(|&(u, r)| [u, r].contains(&m.input_id)))
    );
    assert_eq!(ctx.beliefs[1].id, belief);
    assert_eq!(ids(&ctx.beliefs[1].said), others.map(|pair| pair.0));
    let (selected, ()) = sdk
        .prepare_turn_context_with_selection(&input("now"), c, |draft| {
            assert!(draft.recent.is_empty() && draft.earlier.is_empty());
            SharedTurnSelection {
                earlier: EarlierSelection::all(&draft.earlier),
                belief_budget: 1,
                belief_len: move |b: &ContextBelief| {
                    assert_eq!(ids(&b.said), others.map(|pair| pair.0));
                    1
                },
            }
        })
        .unwrap();
    assert_eq!(selected, ctx);
    let other = sdk.prepare_turn_context(&input("other1"), c).unwrap();
    assert_eq!(ids(&other.earlier), [first.0, first.1]);
}

#[test]
fn shared_search_looks_past_current_session_hits() {
    let (_dir, sdk) = setup(&seed());
    let c = &Cancel::new();
    let old_text = format!("Beacon {}", "unrelated details ".repeat(200));
    let old = save(&sdk, "old", 2, &old_text, "Noted");
    let mut now = vec![save(&sdk, "now", 1, "continue", "ok")];
    now.extend((1..=11).map(|n| save(&sdk, "now", 400_000_000 + n * 10, "Beacon", "Beacon")));

    let ctx = sdk.prepare_turn_context(&input("now"), c).unwrap();

    assert!(ctx.memories.iter().any(|message| message.input_id == old.0));
    let now_ids: Vec<_> = now
        .iter()
        .flat_map(|&(user, reply)| [user, reply])
        .collect();
    assert!(
        ctx.memories
            .iter()
            .all(|message| !now_ids.contains(&message.input_id))
    );
}

#[test]
fn selection_sees_fixed_material_and_measures_only_unselected_evidence() {
    let seed = Seed {
        revisable_beliefs: vec!["Check first.".into()],
        ..detailed_seed()
    };
    let (_dir, sdk) = setup(&seed);
    let c = &Cancel::new();
    let note = sdk.record_note("alice", "Remember this.", 1, c).unwrap();
    let long = format!("Beacon {}", "🍵".repeat(500));
    let first = save(&sdk, "before", 2, &long, "Beacon reply");
    let second = save(&sdk, "before", 4, "Beacon kept", "ok");
    let rule = sdk.0.list_beliefs("alice").unwrap()[1].id;
    let traces: Vec<_> = sdk
        .list_traces("alice")
        .unwrap()
        .iter()
        .map(|t| t.trace_id)
        .collect();
    apply(&sdk.0, &traces, vec![link(rule, &traces, Stance::Support)]);
    let default = sdk.prepare_turn_context(&input("new"), c).unwrap();
    assert!(default.beliefs[1].said.is_empty());
    assert_eq!(
        ids(&default.earlier),
        [first.0, first.1, second.0, second.1]
    );
    assert!(!sdk.0.session_exists("alice", "new").unwrap());

    let note_len = default.notes[0].text.encode_utf16().count();
    let quoted_len = 2;
    let exact = note_len + seed.revisable_beliefs[0].encode_utf16().count() + quoted_len;
    for limit in [note_len, exact - 1, exact] {
        let (ctx, output) = sdk
            .prepare_turn_context_with_selection(&input("new"), c, |draft| {
                assert_eq!(draft.profile, seed.profile);
                assert_eq!(draft.traits, default.traits);
                assert_eq!(draft.values, default.values);
                assert_eq!(draft.voice, seed.voice);
                assert_eq!(draft.beliefs, default.beliefs[..1]);
                assert_eq!(ids(&draft.notes), [note]);
                assert_eq!(draft.earlier, default.earlier);
                let kept = &draft.earlier[2..];
                SharedTurnSelection {
                    earlier: EarlierSelection {
                        included: ids(kept).into_iter().collect(),
                        output: kept[0].text.clone(),
                    },
                    belief_budget: limit - draft.notes[0].text.encode_utf16().count(),
                    belief_len: move |b: &ContextBelief| {
                        assert_eq!(b.id, rule);
                        assert_eq!(ids(&b.said), [first.0]);
                        b.statement.encode_utf16().count()
                            + b.said[0].text.encode_utf16().take(quoted_len).count()
                    },
                }
            })
            .unwrap();
        assert_eq!(output, "Beacon kept");
        assert_eq!(ids(&ctx.earlier), [second.0, second.1]);
        assert_eq!(
            ids(&ctx.memories).into_iter().collect::<HashSet<_>>(),
            HashSet::from([first.0, first.1])
        );
        assert_eq!(ctx.beliefs[0], default.beliefs[0]);
        if limit == exact {
            assert_eq!(ctx.beliefs[1].said[0].text, long);
            assert!(ctx.omitted.is_empty());
        } else {
            assert_eq!(ctx.beliefs.len(), 1);
            assert_eq!(ctx.omitted, [rule]);
        }
    }
    assert!(!sdk.0.session_exists("alice", "new").unwrap());
}

#[test]
fn exception_is_measured_with_its_rule_but_can_survive_alone() {
    use crate::tests::consolidation::{
        add,
        exception::{broad, make_exception},
    };
    let (_dir, sdk) = setup(&seed());
    let (original, rule) = broad(&sdk.0);
    let exception = make_exception(&sdk.0, original);
    // The most recently supported rule must still wait for its exception to fit.
    add(&sdk.0, "alice", rule, Stance::Support);
    let request = TurnContextInput {
        partner_id: "visitor".into(),
        ..input("new")
    };
    let c = &Cancel::new();
    for limit in [1, 2, 3] {
        let (ctx, ()) = sdk
            .prepare_turn_context_with_selection(&request, c, |draft| {
                assert!(draft.earlier.is_empty());
                SharedTurnSelection {
                    earlier: EarlierSelection::all(&draft.earlier),
                    belief_budget: limit,
                    belief_len: move |b: &ContextBelief| {
                        if b.id == rule {
                            1
                        } else {
                            assert_eq!(b.id, exception);
                            assert_eq!(b.exception_of, Some(rule));
                            2
                        }
                    },
                }
            })
            .unwrap();
        match limit {
            1 => assert_eq!(ctx.omitted, [rule, exception]),
            2 => {
                assert_eq!(ctx.omitted, [rule]);
                assert_eq!(ctx.beliefs[1].id, exception);
                assert_eq!(ctx.beliefs[1].exception_of, None);
            }
            _ => {
                assert!(ctx.omitted.is_empty());
                assert_eq!(ctx.beliefs[2].exception_of, Some(rule));
            }
        }
    }
    assert!(sdk.0.scope("visitor").unwrap().is_none());
}

#[test]
fn only_selection_rejects_an_input_budget() {
    let (_dir, sdk) = setup(&seed());
    let c = &Cancel::new();
    let request = TurnContextInput {
        belief_budget: Some(0),
        ..input("new")
    };
    assert!(matches!(
        sdk.prepare_turn_context_with_selection::<(), fn(&ContextBelief) -> usize>(
            &request,
            c,
            |_| panic!("invalid input")
        ),
        Err(Error::Invalid("belief_budget"))
    ));
    assert_eq!(
        sdk.prepare_turn_context(&request, c).unwrap().beliefs.len(),
        1
    );
    assert!(sdk.list_partners(c).unwrap().is_empty());
}
