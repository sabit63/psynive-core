use super::context::context;
use super::reflection::Fake;
use super::*;
use BeliefStatus::Active;
use LevelLabel::{Low, Neutral};

const DAY: i64 = 86_400_000;

fn say(sdk: &Psynive, partner: &str, session: &str, at: i64, text: &str) -> Trace {
    sdk.record_utterance(
        &UtteranceInput {
            partner_id: partner.into(),
            session_id: session.into(),
            text: text.into(),
            occurred_at: at,
            dedupe_key: None,
        },
        &Cancel::new(),
    )
    .unwrap()
}

fn three(sdk: &Psynive, partner: &str, start: i64) -> [Trace; 3] {
    std::array::from_fn(|i| {
        say(
            sdk,
            partner,
            &format!("{partner}-{i}"),
            start + i as i64 * DAY,
            "候補を見ながらだと、決めやすかったです",
        )
    })
}

fn ids(traces: &[Trace]) -> Vec<TraceId> {
    traces.iter().map(|trace| trace.trace_id).collect()
}

fn challenge(sdk: &Psynive) -> ValueState {
    sdk.list_values()
        .unwrap()
        .into_iter()
        .find(|value| value.id == "challenge")
        .unwrap()
}

#[test]
fn basic_features_run_without_any_model_call() {
    let (_dir, sdk) = super::values::setup();
    let seed = context(&sdk, "alice", "");
    assert_eq!(seed.profile, super::seed().profile);
    assert_eq!(seed.beliefs.len(), 1);
    assert!(seed.beliefs[0].is_seed);
    assert_eq!(seed.values[1].level, Low);
    assert_eq!(challenge(&sdk).level, Low);

    say(&sdk, "dave", "old", 0, "犬の散歩が日課です");
    say(&sdk, "dave", "now", DAY, "今日は雨です");
    let dave = context(&sdk, "dave", "散歩");
    assert_eq!(dave.recent.len(), 1);
    assert_eq!(dave.recent[0].text, "今日は雨です");
    assert!(
        dave.earlier
            .iter()
            .any(|message| message.text == "犬の散歩が日課です")
    );
    assert_eq!(dave.beliefs.len(), 1);

    let alice_traces = three(&sdk, "alice", 2 * DAY);
    let alice_ids = ids(&alice_traces);
    assert_eq!(sdk.state_version().unwrap(), 0);
    assert_eq!(sdk.list_beliefs("alice").unwrap().len(), 1);
    assert!(
        sdk.list_traces("alice")
            .unwrap()
            .iter()
            .all(|trace| trace.reviewed_at.is_none())
    );
    let alice_created = apply(
        &sdk,
        &alice_ids,
        vec![
            create(
                ProposedScope::Partner,
                "alice は、候補を見ながら考えるほうが決めやすい",
                &alice_ids,
            ),
            Operation::LinkValue {
                value_id: "challenge".into(),
                links: links(&alice_ids, Stance::Support),
            },
            create(
                ProposedScope::Global,
                "候補を見せると、相手は考えやすいことが多い",
                &alice_ids,
            ),
        ],
    );
    let alice = alice_created[0];
    let global = alice_created[1];
    let bob_traces = three(&sdk, "bob", 10 * DAY);
    let bob_ids = ids(&bob_traces);
    let bob = apply(
        &sdk,
        &bob_ids,
        vec![
            create(
                ProposedScope::Partner,
                "bob は、候補を見ながら考えるほうが決めやすい",
                &bob_ids,
            ),
            Operation::LinkValue {
                value_id: "challenge".into(),
                links: links(&bob_ids, Stance::Support),
            },
            link(global, &bob_ids, Stance::Support),
        ],
    )[0];
    for (partner, id) in [("alice", alice), ("bob", bob)] {
        assert_eq!(
            sdk.list_beliefs(partner)
                .unwrap()
                .into_iter()
                .find(|belief| belief.id == id)
                .unwrap()
                .status,
            Active
        );
        let ctx = context(&sdk, partner, "");
        assert_eq!(ctx.earlier.len(), 3);
        let belief = ctx.beliefs.iter().find(|belief| belief.id == id).unwrap();
        assert!(belief.said.is_empty());
    }

    assert_eq!(
        sdk.list_beliefs("carol")
            .unwrap()
            .into_iter()
            .find(|belief| belief.id == global)
            .unwrap()
            .status,
        Active
    );
    assert!(
        context(&sdk, "carol", "")
            .beliefs
            .iter()
            .any(|belief| belief.id == global)
    );
    assert_eq!(challenge(&sdk).up_units, 2);
    assert_eq!(challenge(&sdk).level, Neutral);
    assert_eq!(sdk.reflection_status().unwrap().pending_traces, 2);

    sdk.forget_execute("alice", &[alice_traces[0].input_id], &Cancel::new())
        .unwrap();
    assert!(
        !sdk.list_beliefs("alice")
            .unwrap()
            .iter()
            .any(|belief| belief.id == alice)
    );
    assert!(
        !sdk.list_beliefs("carol")
            .unwrap()
            .iter()
            .any(|belief| belief.id == global)
    );
    assert_eq!(challenge(&sdk).up_units, 1);
    assert_eq!(challenge(&sdk).level, Low);
    assert!(sdk.list_model_calls().unwrap().is_empty());
}

#[test]
fn consolidation_uses_host_made_beliefs_without_reflection() {
    let (_dir, sdk) = super::values::setup();
    let alice_traces = three(&sdk, "alice", 0);
    let alice_ids = ids(&alice_traces);
    let a = apply(
        &sdk,
        &alice_ids,
        vec![create(
            ProposedScope::Partner,
            "alice は、候補を見ながら考えるほうが進めやすい",
            &alice_ids,
        )],
    )[0];
    let bob_traces = three(&sdk, "bob", 10 * DAY);
    let bob_ids = ids(&bob_traces);
    let b = apply(
        &sdk,
        &bob_ids,
        vec![create(
            ProposedScope::Partner,
            "bob は、候補を見ながら考えるほうが進めやすい",
            &bob_ids,
        )],
    )[0];

    let merger = Fake::new(&[&super::consolidation::reply(&sdk, &[a, b])]);
    let run = sdk
        .run_consolidation_step(&merger, &Cancel::new())
        .unwrap()
        .unwrap();
    let ConsolidationResult::Applied { created } = run.result else {
        panic!("{:?}", run.result)
    };
    let rule = created[0];
    assert!(
        context(&sdk, "carol", "")
            .beliefs
            .iter()
            .any(|belief| belief.id == rule)
    );

    sdk.forget_execute("alice", &[alice_traces[0].input_id], &Cancel::new())
        .unwrap();
    assert!(
        !sdk.list_beliefs("alice")
            .unwrap()
            .iter()
            .any(|belief| belief.id == a)
    );
    assert!(
        !sdk.list_beliefs("carol")
            .unwrap()
            .iter()
            .any(|belief| belief.id == rule)
    );
    let calls = sdk.list_model_calls().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].kind, ModelCallKind::Consolidation);
}
