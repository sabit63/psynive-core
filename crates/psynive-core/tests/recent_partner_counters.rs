use super::reflection::Fake;
use super::*;

const DAY: i64 = 86_400_000;

fn recorded(sdk: &Psynive, partner: &str, session: &str, at: i64) -> Trace {
    sdk.record_utterance(
        &UtteranceInput {
            partner_id: partner.into(),
            session_id: session.into(),
            text: "了解しました".into(),
            occurred_at: at,
            dedupe_key: None,
        },
        &Cancel::new(),
    )
    .unwrap()
}

fn traces(sdk: &Psynive, partner: &str, prefix: &str, times: &[i64]) -> Vec<Trace> {
    times
        .iter()
        .enumerate()
        .map(|(i, at)| recorded(sdk, partner, &format!("{prefix}-{i}"), *at))
        .collect()
}

fn ids(traces: &[Trace]) -> Vec<TraceId> {
    traces.iter().map(|trace| trace.trace_id).collect()
}

fn context(sdk: &Psynive, partner: &str) -> TurnContext {
    sdk.prepare_turn_context(
        &TurnContextInput {
            partner_id: partner.into(),
            session_id: "next".into(),
            query: String::new(),
            belief_budget: None,
            min_similarity: None,
            preferred_directory: None,
            lexical_filter: None,
        },
        None,
        &Cancel::new(),
    )
    .unwrap()
}

fn setup_partner_belief() -> (tempfile::TempDir, Psynive, BeliefId, Vec<Trace>) {
    let (dir, sdk) = setup();
    let times: Vec<_> = (0..20).map(|i| DAY * i / 19).collect();
    let supports = traces(&sdk, "alice", "support", &times);
    let belief = apply(
        &sdk,
        &ids(&supports),
        vec![create(
            ProposedScope::Partner,
            "相手に限った考え",
            &ids(&supports),
        )],
    )[0];
    (dir, sdk, belief, supports)
}

#[test]
fn recent_counters_need_one_backing_unit_after_last_support() {
    let (_dir, sdk, belief, _) = setup_partner_belief();
    let recent = traces(
        &sdk,
        "alice",
        "counter",
        &[DAY + 1, DAY + 12 * 3_600_000, 2 * DAY + 1],
    );
    apply(
        &sdk,
        &ids(&recent),
        vec![link(belief, &ids(&recent), Stance::Counter)],
    );
    assert_eq!(
        sdk.list_beliefs("alice")
            .unwrap()
            .iter()
            .find(|b| b.id == belief)
            .unwrap()
            .status,
        BeliefStatus::Contested
    );
    assert!(
        context(&sdk, "alice")
            .beliefs
            .iter()
            .any(|b| b.id == belief && b.contested)
    );

    let (_dir, sdk, belief, _) = setup_partner_belief();
    let recent = traces(&sdk, "alice", "counter", &[DAY + 1, DAY + 12 * 3_600_000]);
    apply(
        &sdk,
        &ids(&recent),
        vec![link(belief, &ids(&recent), Stance::Counter)],
    );
    assert_eq!(
        sdk.list_beliefs("alice")
            .unwrap()
            .iter()
            .find(|b| b.id == belief)
            .unwrap()
            .status,
        BeliefStatus::Active
    );

    let (_dir, sdk, belief, _) = setup_partner_belief();
    let recent = traces(
        &sdk,
        "alice",
        "counter",
        &[DAY + 1, DAY + 12 * 3_600_000, DAY + 23 * 3_600_000],
    );
    apply(
        &sdk,
        &ids(&recent),
        vec![link(belief, &ids(&recent), Stance::Counter)],
    );
    assert_eq!(
        sdk.list_beliefs("alice")
            .unwrap()
            .iter()
            .find(|b| b.id == belief)
            .unwrap()
            .status,
        BeliefStatus::Active
    );

    let (_dir, sdk, belief, _) = setup_partner_belief();
    let recent = traces(
        &sdk,
        "alice",
        "counter",
        &[DAY, DAY + 12 * 3_600_000, 2 * DAY],
    );
    apply(
        &sdk,
        &ids(&recent),
        vec![link(belief, &ids(&recent), Stance::Counter)],
    );
    assert_eq!(
        sdk.list_beliefs("alice")
            .unwrap()
            .iter()
            .find(|b| b.id == belief)
            .unwrap()
            .status,
        BeliefStatus::Active
    );
}

#[test]
fn a_new_support_clears_recent_status_and_forgetting_it_restores_it() {
    let (_dir, sdk, belief, _) = setup_partner_belief();
    let recent = traces(
        &sdk,
        "alice",
        "counter",
        &[DAY + 1, DAY + 12 * 3_600_000, 2 * DAY + 1],
    );
    apply(
        &sdk,
        &ids(&recent),
        vec![link(belief, &ids(&recent), Stance::Counter)],
    );
    let new_support = recorded(&sdk, "alice", "new-support", 3 * DAY);
    apply(
        &sdk,
        &[new_support.trace_id],
        vec![link(belief, &[new_support.trace_id], Stance::Support)],
    );
    assert_eq!(
        sdk.list_beliefs("alice")
            .unwrap()
            .iter()
            .find(|b| b.id == belief)
            .unwrap()
            .status,
        BeliefStatus::Active
    );
    sdk.forget_execute("alice", &[new_support.input_id], &Cancel::new())
        .unwrap();
    assert_eq!(
        sdk.list_beliefs("alice")
            .unwrap()
            .iter()
            .find(|b| b.id == belief)
            .unwrap()
            .status,
        BeliefStatus::Contested
    );
}

#[test]
fn unconfirmed_partner_belief_stays_a_hypothesis() {
    let (_dir, sdk) = setup();
    let support_times: Vec<_> = (0..20).map(|i| DAY * i / 19).collect();
    let support = traces(&sdk, "alice", "support", &support_times);
    apply(&sdk, &ids(&support), vec![]);
    let counters = traces(
        &sdk,
        "alice",
        "counter",
        &[2 * DAY, 2 * DAY + 12 * 3_600_000, 3 * DAY],
    );
    let belief = apply(
        &sdk,
        &ids(&counters),
        vec![create(ProposedScope::Partner, "確認待ち", &ids(&support))],
    )[0];
    let more = traces(
        &sdk,
        "alice",
        "counter-more",
        &[3 * DAY + 1, 3 * DAY + 12 * 3_600_000, 4 * DAY + 1],
    );
    apply(
        &sdk,
        &ids(&more),
        vec![link(belief, &ids(&more), Stance::Counter)],
    );
    assert_eq!(
        sdk.list_beliefs("alice")
            .unwrap()
            .iter()
            .find(|b| b.id == belief)
            .unwrap()
            .status,
        BeliefStatus::Hypothesis
    );
}

#[test]
fn fixed_seed_and_shared_rule_keep_their_existing_ratio_rule() {
    let (_dir, sdk) = setup();
    let support_times: Vec<_> = (0..20).map(|i| DAY * i / 19).collect();
    let support = traces(&sdk, "alice", "seed-support", &support_times);
    let fixed = sdk.list_beliefs("alice").unwrap()[0].id;
    apply(
        &sdk,
        &ids(&support),
        vec![link(fixed, &ids(&support), Stance::Support)],
    );
    let counters = traces(
        &sdk,
        "alice",
        "seed-counter",
        &[DAY + 1, DAY + 12 * 3_600_000, 2 * DAY + 1],
    );
    apply(
        &sdk,
        &ids(&counters),
        vec![link(fixed, &ids(&counters), Stance::Counter)],
    );
    assert_eq!(
        sdk.list_beliefs("alice")
            .unwrap()
            .iter()
            .find(|b| b.id == fixed)
            .unwrap()
            .status,
        BeliefStatus::Active
    );

    let (_dir, sdk) = setup();
    let support = traces(&sdk, "alice", "global-support", &support_times);
    let global = apply(
        &sdk,
        &ids(&support),
        vec![create(
            ProposedScope::Global,
            "共通の経験則",
            &ids(&support),
        )],
    )[0];
    let bob_support = traces(&sdk, "bob", "global-support", &support_times);
    apply(
        &sdk,
        &ids(&bob_support),
        vec![link(global, &ids(&bob_support), Stance::Support)],
    );
    let counters = traces(
        &sdk,
        "alice",
        "global-counter",
        &[DAY + 1, DAY + 12 * 3_600_000, 2 * DAY + 1],
    );
    apply(
        &sdk,
        &ids(&counters),
        vec![link(global, &ids(&counters), Stance::Counter)],
    );
    assert_eq!(
        sdk.list_beliefs("alice")
            .unwrap()
            .iter()
            .find(|b| b.id == global)
            .unwrap()
            .status,
        BeliefStatus::Active
    );
    assert!(
        context(&sdk, "alice")
            .beliefs
            .iter()
            .any(|b| b.id == global && !b.contested)
    );
}

#[test]
fn recent_counters_on_a_successor_keep_the_replacement_for_consolidation() {
    for later_support in [false, true] {
        let (_dir, sdk) = setup();
        let times: Vec<_> = (0..20).map(|i| DAY * i / 19).collect();
        let old_support = traces(&sdk, "alice", "old", &times);
        let old = apply(
            &sdk,
            &ids(&old_support),
            vec![create(
                ProposedScope::Partner,
                "古い考え",
                &ids(&old_support),
            )],
        )[0];
        let next_times: Vec<_> = (0..20).map(|i| 2 * DAY + DAY * i / 19).collect();
        let next_support = traces(&sdk, "alice", "next", &next_times);
        let next = apply(
            &sdk,
            &ids(&next_support),
            vec![replacement(
                ProposedScope::Partner,
                old,
                &ids(&next_support),
            )],
        )[0];
        if later_support {
            let restored = recorded(&sdk, "alice", "old-later", 4 * DAY);
            apply(
                &sdk,
                &[restored.trace_id],
                vec![link(old, &[restored.trace_id], Stance::Support)],
            );
        }
        let counters = traces(
            &sdk,
            "alice",
            "next-counter",
            &[3 * DAY + 1, 3 * DAY + 12 * 3_600_000, 4 * DAY + 1],
        );
        apply(
            &sdk,
            &ids(&counters),
            vec![link(next, &ids(&counters), Stance::Counter)],
        );
        assert_eq!(
            sdk.list_beliefs("alice")
                .unwrap()
                .iter()
                .find(|b| b.id == next)
                .unwrap()
                .status,
            BeliefStatus::Contested
        );
        let visible: Vec<_> = context(&sdk, "alice")
            .beliefs
            .iter()
            .map(|b| b.id)
            .collect();
        assert_eq!(visible.contains(&old), later_support);
        // Recent counters leave the replacement in force for consolidation.
        let fake = Fake::new(&[r#"{"create":[]}"#]);
        sdk.run_consolidation_step(&fake, &Cancel::new()).unwrap();
        let candidate = fake
            .requests
            .borrow()
            .first()
            .is_some_and(|r| r.input.contains("古い考え"));
        assert!(!candidate);
    }
}
