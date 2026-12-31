use super::context::{context, fill_earlier};
use super::*;

const SUPPORT: &str = "Alice prefers the second approach.";
const COUNTER: &str = "Alice needs a question before any suggestions.";
const REPLY: &str = "Which constraint matters most to Alice?";

fn assert_bob_context(ctx: &TurnContext) {
    assert!(
        ctx.recent
            .iter()
            .any(|m| m.text == "Bob's current conversation.")
    );
    assert!(ctx.earlier.iter().any(|m| m.speaker == "bob"));
    let check = |text: &str| {
        for private in [SUPPORT, COUNTER, REPLY] {
            assert!(!text.contains(private), "Alice's text reached Bob: {text}");
        }
    };
    let messages = ctx
        .beliefs
        .iter()
        .flat_map(|b| &b.said)
        .chain(&ctx.recent)
        .chain(&ctx.earlier)
        .chain(&ctx.memories)
        .chain(&ctx.notes);
    for message in messages {
        check(&message.text);
    }
    for document in &ctx.background {
        check(&document.text);
    }
}

fn bob_conversation(sdk: &Psynive, at: i64) {
    sdk.record_utterance(
        &UtteranceInput {
            session_id: "bob-old".into(),
            occurred_at: at,
            text: "Bob's old conversation.".into(),
            dedupe_key: None,
            ..utterance("bob")
        },
        &Cancel::new(),
    )
    .unwrap();
    fill_earlier(sdk, "bob", at + 1);
    sdk.record_utterance(
        &UtteranceInput {
            session_id: "now".into(),
            occurred_at: at + 2,
            text: "Bob's current conversation.".into(),
            dedupe_key: None,
            ..utterance("bob")
        },
        &Cancel::new(),
    )
    .unwrap();
}

fn budgeted(sdk: &Psynive, partner: &str, budget: usize) -> TurnContext {
    sdk.prepare_turn_context(
        &TurnContextInput {
            partner_id: partner.into(),
            session_id: "now".into(),
            query: String::new(),
            belief_budget: Some(budget),
            min_similarity: None,
            preferred_directory: None,
            lexical_filter: None,
        },
        None,
        &Cancel::new(),
    )
    .unwrap()
}

#[test]
fn one_support_swaps_only_bobs_budgeted_seed_until_forgotten() {
    let dir = tempdir().unwrap();
    let sdk = Psynive::open(dir.path()).unwrap();
    let seed = Seed {
        revisable_beliefs: vec!["Ask first.".into(), "Act first.".into()],
        ..seed()
    };
    sdk.import_seed(&seed).unwrap();
    let beliefs = sdk.list_beliefs("alice").unwrap();
    assert_eq!(beliefs[0].statement, seed.beliefs[0]);
    assert_eq!(beliefs[1].statement, seed.revisable_beliefs[0]);
    assert_eq!(beliefs[2].statement, seed.revisable_beliefs[1]);
    let [fixed, r1, r2] = [0, 1, 2].map(|i| beliefs[i].id);
    let width = seed.revisable_beliefs[0].chars().count();
    assert_eq!(width, seed.revisable_beliefs[1].chars().count());
    let budget = seed.beliefs[0].chars().count() + width;

    // Keep the conversation windows stable across linking and forgetting.
    let trace = sdk
        .record_utterance(
            &UtteranceInput {
                session_id: "old".into(),
                occurred_at: 1,
                text: SUPPORT.into(),
                dedupe_key: None,
                ..utterance("alice")
            },
            &Cancel::new(),
        )
        .unwrap();
    fill_earlier(&sdk, "alice", 2);
    bob_conversation(&sdk, 1);

    let read = |partner: &str, kept, omitted| {
        let listed = sdk.list_beliefs(partner).unwrap();
        for id in [r1, r2] {
            let belief = listed.iter().find(|b| b.id == id).unwrap();
            assert_eq!(belief.status, BeliefStatus::Active);
        }
        let full = context(&sdk, partner, "");
        let limited = budgeted(&sdk, partner, budget);
        let ids = |ctx: &TurnContext| ctx.beliefs.iter().map(|b| b.id).collect::<Vec<_>>();
        assert_eq!(ids(&full), [fixed, r1, r2]);
        assert!(full.omitted.is_empty());
        assert_eq!(ids(&limited), [fixed, kept]);
        assert_eq!(limited.omitted, [omitted]);
        if partner == "bob" {
            assert_bob_context(&full);
            assert_bob_context(&limited);
        }
        (full, limited)
    };

    let alice = read("alice", r1, r2);
    let bob = read("bob", r1, r2);
    let ids = [trace.trace_id];
    apply(&sdk, &ids, vec![link(r2, &ids, Stance::Support)]);

    let (alice_full, alice_limited) = read("alice", r1, r2);
    assert_eq!(alice_limited, alice.1);
    // Only evidence outside recent and earlier can appear in said.
    let mut expected_alice = alice.0.clone();
    assert!(expected_alice.beliefs[2].said.is_empty());
    expected_alice.beliefs[2].said.push(Message {
        input_id: trace.input_id,
        speaker: "alice".into(),
        text: SUPPORT.into(),
        occurred_at: 1,
    });
    assert_eq!(alice_full, expected_alice);

    let mut expected_bob = bob.1.clone();
    expected_bob.beliefs[1] = bob.0.beliefs[2].clone();
    expected_bob.omitted = vec![r1];
    assert_eq!(read("bob", r2, r1), (bob.0.clone(), expected_bob));

    sdk.forget_execute("alice", &[trace.input_id], &Cancel::new())
        .unwrap();
    assert_eq!(read("alice", r1, r2), alice);
    assert_eq!(read("bob", r1, r2), bob);
}

const DAY: i64 = 86_400_000;

// Six sessions give Alice two units. Keep these messages outside both windows
// so forgetting one never changes which conversations the host receives.
fn alice_history(sdk: &Psynive) -> [Trace; 6] {
    let traces = std::array::from_fn(|i| {
        sdk.record_utterance(
            &UtteranceInput {
                session_id: format!("alice-{i}"),
                occurred_at: i as i64 * DAY,
                text: COUNTER.into(),
                dedupe_key: None,
                ..utterance("alice")
            },
            &Cancel::new(),
        )
        .unwrap()
    });
    fill_earlier(sdk, "alice", 6 * DAY);
    bob_conversation(sdk, 6 * DAY);
    traces
}

fn contexts(sdk: &Psynive) -> [TurnContext; 2] {
    let bob = context(sdk, "bob", "");
    assert_bob_context(&bob);
    [context(sdk, "alice", ""), bob]
}

fn alice_belief(id: BeliefId, statement: &str, traces: &[Trace; 6]) -> ContextBelief {
    ContextBelief {
        id,
        statement: statement.into(),
        scope: BeliefScope::Partner("alice".into()),
        is_seed: false,
        contested: false,
        exception_of: None,
        said: traces[3..]
            .iter()
            .map(|t| Message {
                input_id: t.input_id,
                speaker: "alice".into(),
                text: COUNTER.into(),
                occurred_at: t.occurred_at,
            })
            .collect(),
    }
}

fn consolidate(
    sdk: &Psynive,
    material: &ConsolidationMaterial,
    reply: serde_json::Value,
) -> BeliefId {
    let result = sdk
        .apply_consolidation_reply(material, &reply.to_string())
        .unwrap();
    let ConsolidationResult::Applied { created } = result else {
        panic!("unexpected consolidation result: {result:?}")
    };
    let [id] = created[..] else {
        panic!("expected one belief: {created:?}")
    };
    id
}

#[test]
fn alices_exception_restores_the_rule_for_bob_only_when_both_fit() {
    use BeliefStatus::{Active, Contested};
    const RULE: &str = "Show options first.";
    const CASE: &str = "Alice wants constraints clarified first.";
    const EXCEPTION: &str = "When constraints are unclear, ask about them before offering options.";
    let dir = tempdir().unwrap();
    let sdk = Psynive::open(dir.path()).unwrap();
    sdk.import_seed(&Seed {
        revisable_beliefs: vec![RULE.into()],
        ..seed()
    })
    .unwrap();
    let traces = alice_history(&sdk);
    let ids = traces.each_ref().map(|t| t.trace_id);
    let [mut alice, mut bob] = contexts(&sdk);
    let rule = bob.beliefs[1].id;
    assert_eq!(bob.beliefs[1].statement, RULE);
    let limit = seed().beliefs[0].chars().count() + RULE.chars().count();
    let pair_limit = limit + EXCEPTION.chars().count();
    let check = |alice: &TurnContext, bob: &TurnContext, status, omitted: [&[BeliefId]; 2]| {
        assert_eq!(contexts(&sdk).each_ref(), [alice, bob]);
        for (partner, full, skipped) in [("alice", alice, omitted[0]), ("bob", bob, omitted[1])] {
            let listed = sdk.list_beliefs(partner).unwrap();
            assert_eq!(listed.len(), full.beliefs.len() + full.withheld.len());
            assert_eq!(listed.iter().find(|b| b.id == rule).unwrap().status, status);
            assert!(
                listed
                    .iter()
                    .filter(|b| b.id != rule)
                    .all(|b| b.status == Active)
            );
            let mut limited = full.clone();
            limited.beliefs.retain(|b| !skipped.contains(&b.id));
            limited.omitted = skipped.to_vec();
            // Alice's three quoted messages alone exceed even the pair budget.
            let larger = if partner == "alice" { &limited } else { full };
            for (budget, expected) in [(limit, &limited), (pair_limit, larger)] {
                let actual = budgeted(&sdk, partner, budget);
                if partner == "bob" {
                    assert_bob_context(&actual);
                }
                assert_eq!(&actual, expected, "{partner} at {budget} characters");
            }
        }
    };
    check(&alice, &bob, Active, [&[], &[]]);

    let rule_evidence = |partner: &str| {
        sdk.list_beliefs(partner)
            .unwrap()
            .into_iter()
            .find(|b| b.id == rule)
            .unwrap()
            .evidence
    };
    let case = apply(
        &sdk,
        &ids,
        vec![
            link(rule, &ids, Stance::Counter),
            create(ProposedScope::Partner, CASE, &ids),
        ],
    )[0];
    let expected_rule_evidence = [rule_evidence("alice"), rule_evidence("bob")];
    let local = alice_belief(case, CASE, &traces);
    let mut seed_rule = bob.beliefs.remove(1);
    alice.beliefs.remove(1);
    alice.beliefs.push(local.clone());
    alice.withheld.push(rule);
    bob.withheld.push(rule);
    bob.has_belief_candidates = false;
    check(&alice, &bob, Contested, [&[case], &[]]);

    let material = sdk.prepare_consolidation(&Cancel::new()).unwrap().unwrap();
    let exception = consolidate(&sdk, &material, serde_json::json!({"statement": EXCEPTION}));
    assert_eq!(sdk.belief_sources(exception).unwrap(), [case]);
    assert_eq!(sdk.belief_exception_of(exception).unwrap(), Some(rule));
    assert_eq!(
        [rule_evidence("alice"), rule_evidence("bob")],
        expected_rule_evidence
    );
    let global = ContextBelief {
        id: exception,
        statement: EXCEPTION.into(),
        scope: BeliefScope::Global,
        exception_of: Some(rule),
        said: vec![],
        ..local.clone()
    };
    bob.withheld.clear();
    alice.withheld.clear();
    bob.has_belief_candidates = true;
    bob.beliefs.push(seed_rule.clone());
    seed_rule.said = local.said.clone();
    alice.beliefs.insert(1, seed_rule);
    bob.beliefs.push(global.clone());
    alice.beliefs.push(ContextBelief {
        said: local.said,
        ..global
    });
    check(
        &alice,
        &bob,
        Active,
        [&[rule, case, exception], &[rule, exception]],
    );

    let impact = admin::commit(
        &sdk,
        AdminChange::RemoveException {
            belief_id: exception,
        },
    );
    assert_eq!(
        impact,
        AdminImpact {
            beliefs: vec![],
            links: 0,
            replacements: 0,
            exceptions: 1,
        }
    );
    assert_eq!(sdk.belief_exception_of(exception).unwrap(), None);
    assert_eq!(sdk.belief_sources(exception).unwrap(), [case]);
    assert_eq!(
        [rule_evidence("alice"), rule_evidence("bob")],
        expected_rule_evidence
    );
    for ctx in [&mut alice, &mut bob] {
        ctx.beliefs.remove(1);
        ctx.withheld.push(rule);
        ctx.beliefs.last_mut().unwrap().exception_of = None;
    }
    check(&alice, &bob, Contested, [&[case, exception], &[exception]]);
}

#[test]
fn forgetting_alices_unused_candidate_deletes_bobs_merge() {
    const CASE: &str = "Alice prefers a question first.";
    const RULE: &str = "Showing examples can help with comparisons.";
    let (_dir, sdk) = setup();
    let source = consolidation::source(&sdk, "bob");
    consolidation::add(&sdk, "bob", source, Stance::Support);
    let traces = alice_history(&sdk);
    let ids = traces.each_ref().map(|t| t.trace_id);
    let before = contexts(&sdk);
    let states = ["alice", "bob"].map(|p| sdk.list_beliefs(p).unwrap());
    assert_eq!(states[1][1].id, source);
    assert_eq!(states[1][1].status, BeliefStatus::Active);
    let [mut alice, mut bob] = before.clone();
    let candidate = apply(&sdk, &ids, vec![create(ProposedScope::Partner, CASE, &ids)])[0];
    alice.beliefs.push(alice_belief(candidate, CASE, &traces));
    alice.has_belief_candidates = true;
    assert_eq!(contexts(&sdk).each_ref(), [&alice, &bob]);
    assert_eq!(sdk.list_beliefs("bob").unwrap(), states[1]);

    let material = sdk.prepare_consolidation(&Cancel::new()).unwrap().unwrap();
    assert_eq!(material.candidates(), [(source, 2), (candidate, 2)]);
    assert!(section(&material.request().input, "candidates").contains(CASE));
    let rule = consolidate(
        &sdk,
        &material,
        serde_json::json!({
            "create": [{"statement": RULE, "sources": ["b1"]}]
        }),
    );
    assert_eq!(sdk.belief_sources(rule).unwrap(), [source]);
    for partner in ["alice", "bob"] {
        let beliefs = sdk.list_beliefs(partner).unwrap();
        assert!(beliefs.iter().all(|b| b.status == BeliefStatus::Active));
        assert_eq!(beliefs.last().unwrap().id, rule);
    }
    let global = ContextBelief {
        id: rule,
        statement: RULE.into(),
        scope: BeliefScope::Global,
        said: vec![],
        ..bob.beliefs[1].clone()
    };
    alice.beliefs.push(global.clone());
    bob.beliefs.push(ContextBelief {
        said: bob.beliefs[1].said.clone(),
        ..global
    });
    assert_eq!(contexts(&sdk), [alice, bob]);

    let forgotten = [traces[0].input_id];
    let cancel = Cancel::new();
    assert_eq!(
        sdk.forget_preview("alice", &forgotten, &cancel)
            .unwrap()
            .beliefs,
        [candidate, rule]
    );
    let report = sdk.forget_execute("alice", &forgotten, &cancel).unwrap();
    assert_eq!(report.beliefs, 2);
    assert!(sdk.belief_sources(rule).unwrap().is_empty());
    assert_eq!(
        ["alice", "bob"].map(|p| sdk.list_beliefs(p).unwrap()),
        states
    );
    assert_eq!(contexts(&sdk), before);
}

#[test]
fn forgetting_one_reply_to_alice_unmasks_bobs_value_support() {
    use LevelLabel::{High, Neutral};
    let (_dir, sdk) = values::setup();
    values::evidence(&sdk, "bob", 0..6, Stance::Support);
    let support = sdk.list_value_traces("quality").unwrap().unwrap();
    assert_eq!(support.len(), 6);
    assert!(support.iter().all(|t| t.stance == Stance::Support));
    let traces = alice_history(&sdk);
    let reply = sdk
        .record_turn(
            &TurnInput {
                session_id: traces[5].session_id.clone(),
                occurred_at: traces[5].occurred_at + 1,
                text: REPLY.into(),
                ..turn()
            },
            &Cancel::new(),
        )
        .unwrap();
    let before = contexts(&sdk);
    let values = sdk.list_values().unwrap();
    assert_eq!(values[0].id, "quality");
    assert_eq!(values[0].seed_level, Neutral);
    assert_eq!(
        (values[0].up_units, values[0].down_units, values[0].level),
        (2, 0, High)
    );
    for ctx in &before {
        assert_eq!(ctx.values[0].level, High);
    }

    let ids = traces.each_ref().map(|t| t.trace_id);
    let outcome = sdk
        .apply_proposal(&Proposal {
            id: ProposalId::new(),
            base_version: sdk.state_version().unwrap(),
            reviewed_trace_ids: ids.to_vec(),
            read_inputs: vec![reply],
            operations: vec![Operation::LinkValue {
                value_id: "quality".into(),
                links: links(&ids, Stance::Counter),
            }],
        })
        .unwrap();
    assert_eq!(outcome, ApplyOutcome::Applied { created: vec![] });
    let mut tied = values.clone();
    tied[0].down_units = 2;
    tied[0].level = Neutral;
    assert_eq!(sdk.list_values().unwrap(), tied);
    let mut expected = before.clone();
    for ctx in &mut expected {
        ctx.values[0].level = Neutral;
    }
    assert_eq!(contexts(&sdk), expected);

    let report = sdk
        .forget_execute("alice", &[reply], &Cancel::new())
        .unwrap();
    assert_eq!((report.traces, report.links, report.beliefs), (0, 6, 0));
    assert_eq!(sdk.list_value_traces("quality").unwrap().unwrap(), support);
    assert_eq!(sdk.list_values().unwrap(), values);
    assert_eq!(contexts(&sdk), before);
}
