use super::*;
use crate::tests::consolidation::{
    add,
    exception::{broad, bundle, make_exception},
    merge, source, step,
};
use crate::tests::reflection::Fake;

fn budget(sdk: &Psynive, partner: &str, limit: usize) -> TurnContext {
    let mut request = input(partner, "");
    request.belief_budget = Some(limit);
    sdk.prepare_turn_context(&request, None, &Cancel::new())
        .unwrap()
}

fn learned(sdk: &Psynive, remaining: usize) -> TurnContext {
    budget(sdk, "alice", seed().beliefs[0].chars().count() + remaining)
}

fn ids(ctx: &TurnContext) -> Vec<BeliefId> {
    ctx.beliefs
        .iter()
        .filter(|b| !b.is_seed)
        .map(|b| b.id)
        .collect()
}

fn cost(belief: &ContextBelief) -> usize {
    belief.statement.chars().count()
        + belief
            .said
            .iter()
            .map(|message| message.text.chars().count())
            .sum::<usize>()
}

#[test]
fn unlimited_preserves_context() {
    let (_dir, sdk) = setup();
    let (old, _, _) = preference_change(&sdk);
    record(&sdk, "alice", "now", "紅茶", 500_000_000);
    let ctx = context(&sdk, "alice", "紅茶");
    assert_eq!(ids(&ctx), [old]);
    assert_eq!(ctx.beliefs[1].said.len(), 3);
    assert!(!ctx.memories.is_empty());
    assert_eq!(ctx.recent.len(), 1);
    assert!(ctx.omitted.is_empty());
    let mut request = input("alice", "紅茶");
    request.belief_budget = Some(usize::MAX);
    assert_eq!(
        ctx,
        sdk.prepare_turn_context(&request, None, &Cancel::new())
            .unwrap()
    );
}

#[test]
fn exact_fit_keeps_creation_order() {
    let (_dir, sdk) = setup();
    let a = preference(&sdk, 0, "ab", None);
    let b = preference(&sdk, 3, "c", None);
    let ctx = context(&sdk, "alice", "");
    let total = cost(&ctx.beliefs[1]) + cost(&ctx.beliefs[2]);
    for limit in [total, total + 1] {
        let ctx = learned(&sdk, limit);
        assert_eq!(ids(&ctx), [a, b]);
        assert!(ctx.omitted.is_empty());
    }
}

#[test]
fn latest_support_beats_evidence_count() {
    let (_dir, sdk) = setup();
    let first = preference(&sdk, 0, "a", None);
    let old = preference(&sdk, 3, "b", None);
    let middle = preference(&sdk, 6, "c", None);
    let second = preference(&sdk, 9, "d", None);
    for day in [4, 5] {
        support(&sdk, old, preference_trace(&sdk, day, "more"));
    }
    support(&sdk, first, preference_trace(&sdk, 10, "again"));
    let current = context(&sdk, "alice", "");
    let ctx = learned(&sdk, cost(&current.beliefs[1]) + cost(&current.beliefs[4]));
    assert_eq!(ids(&ctx), [first, second]);
    assert_eq!(ctx.omitted, [old, middle]);
}

#[test]
fn skips_oversized_belief() {
    let (_dir, sdk) = setup();
    let small = preference(&sdk, 0, "a", None);
    let large = preference(&sdk, 3, "ab", None);
    fill_earlier(&sdk, "alice", 600_000_000);
    let current = context(&sdk, "alice", "");
    let ctx = learned(&sdk, cost(&current.beliefs[1]));
    assert_eq!(ids(&ctx), [small]);
    assert_eq!(ctx.omitted, [large]);
}

#[test]
fn seeds_always_take_priority() {
    let dir = tempdir().unwrap();
    let sdk = Psynive::open(dir.path()).unwrap();
    sdk.import_seed(&Seed {
        beliefs: vec!["ab".into(), "c".into()],
        ..seed()
    })
    .unwrap();
    let id = preference(&sdk, 0, "d", None);
    for limit in [0, 2, 3] {
        let ctx = budget(&sdk, "alice", limit);
        assert_eq!(
            ctx.beliefs
                .iter()
                .map(|b| b.statement.as_str())
                .collect::<Vec<_>>(),
            ["ab", "c"]
        );
        assert_eq!(ctx.omitted, [id]);
    }
}

#[test]
fn said_stays_with_statement() {
    let (_dir, sdk) = setup();
    let id = preference(&sdk, 0, "a", None);
    let counter = preference_traces(&sdk, 3, "撤回");
    apply(&sdk, &counter, vec![link(id, &counter, Stance::Counter)]);
    fill_earlier(&sdk, "alice", 600_000_000);
    let short = learned(&sdk, 6);
    assert!(ids(&short).is_empty());
    assert_eq!(short.omitted, [id]);
    let exact = learned(&sdk, 7);
    assert_eq!(ids(&exact), [id]);
    assert!(exact.beliefs[1].contested);
    assert_eq!(exact.beliefs[1].said.len(), 3);
}

#[test]
fn merged_uses_latest_standing_support() {
    for origin in ["alice", "bob", "merged"] {
        let (_dir, sdk) = setup();
        let alice = preference(&sdk, 0, &"長い説明".repeat(20), None);
        let bob = source(&sdk, "bob");
        let rival = preference(&sdk, 4, "x", None);
        let merged = merge(&sdk, &[alice, bob]);
        support(&sdk, merged, preference_trace(&sdk, 1, "early"));
        let ctx = context(&sdk, "alice", "");
        let size = cost(ctx.beliefs.iter().find(|b| b.id == merged).unwrap());
        assert!(ids(&learned(&sdk, size)).contains(&rival));
        let (target, partner) = match origin {
            "alice" => (alice, "alice"),
            "bob" => (bob, "bob"),
            _ => (merged, "alice"),
        };
        support(
            &sdk,
            target,
            record(&sdk, partner, "latest", "yes", 10 * 86_400_000),
        );
        let final_context = context(&sdk, "alice", "");
        let final_size = cost(
            final_context
                .beliefs
                .iter()
                .find(|b| b.id == merged)
                .unwrap(),
        );
        assert_eq!(ids(&learned(&sdk, final_size)), [merged], "{origin}");
    }
}

#[test]
fn merged_ignores_replaced_source() {
    let (_dir, sdk) = setup();
    let sources = ["alice", "bob", "carol"].map(|p| source(&sdk, p));
    let rival = preference(&sdk, 4, "x", None);
    let merged = merge(&sdk, &sources);
    support(
        &sdk,
        sources[1],
        record(&sdk, "bob", "latest", "yes", 10 * 86_400_000),
    );
    let current = context(&sdk, "alice", "");
    let size = cost(current.beliefs.iter().find(|b| b.id == merged).unwrap());
    assert_eq!(ids(&learned(&sdk, size)), [merged]);
    let traces = [11, 12, 13]
        .map(|day| record(&sdk, "bob", &day.to_string(), "change", day * 86_400_000).trace_id);
    apply(
        &sdk,
        &traces,
        vec![replacement(ProposedScope::Partner, sources[1], &traces)],
    );
    let ctx = learned(&sdk, size);
    assert!(ids(&ctx).contains(&rival));
    assert!(ctx.omitted.contains(&merged));
    support(
        &sdk,
        sources[1],
        record(&sdk, "bob", "later", "yes", 14 * 86_400_000),
    );
    assert_eq!(ids(&learned(&sdk, size)), ids(&ctx));
    assert_eq!(learned(&sdk, size).omitted, ctx.omitted);
}

#[test]
fn counts_unicode_scalars() {
    let (_dir, sdk) = setup();
    let id = preference(&sdk, 0, "茶🍵e\u{301}", None);
    assert_eq!(learned(&sdk, 3).omitted, [id]);
    let size = cost(&context(&sdk, "alice", "").beliefs[1]);
    assert_eq!(ids(&learned(&sdk, size)), [id]);
}

#[test]
fn equal_times_favor_lower_id() {
    let (_dir, sdk) = setup();
    let a = preference(&sdk, 0, "a", None);
    let b = preference(&sdk, 0, "b", None);
    let current = context(&sdk, "alice", "");
    let ctx = learned(&sdk, cost(&current.beliefs[1]));
    assert_eq!(ids(&ctx), [a]);
    assert_eq!(ctx.omitted, [b]);
}

#[test]
fn excludes_replaced_and_withheld_before_budgeting() {
    let (_dir, sdk) = setup();
    let sources = ["alice", "bob", "carol"].map(|p| source(&sdk, p));
    let merged = merge(&sdk, &sources);
    let new = preference(&sdk, 4, "x", Some(sources[0]));
    let size = cost(&context(&sdk, "alice", "").beliefs[1]);
    for limit in [0, size] {
        let ctx = learned(&sdk, limit);
        assert_eq!(ctx.replaced, [sources[0]]);
        assert_eq!(ctx.withheld, [merged]);
        if limit == 0 {
            assert!(ids(&ctx).is_empty());
            assert_eq!(ctx.omitted, [new]);
        } else {
            assert_eq!(ids(&ctx), [new]);
            assert!(ctx.omitted.is_empty());
        }
    }
}

#[test]
fn budgets_globals_without_partner_scope() {
    let (_dir, sdk) = setup();
    let id = shared_belief(&sdk);
    assert_eq!(ids(&context(&sdk, "unknown", "")), [id]);
    let ctx = budget(&sdk, "unknown", 0);
    assert_eq!(ctx.beliefs.len(), 1);
    assert!(ctx.beliefs[0].is_seed);
    assert_eq!(ctx.omitted, [id]);
    assert_eq!(sdk.scope("unknown").unwrap(), None);
}

#[test]
fn global_budget_includes_unique_source_said() {
    let (_dir, sdk) = setup();
    let a = preference(&sdk, 0, &"長".repeat(100), None);
    let id = merge(&sdk, &[a, source(&sdk, "bob")]);
    let t = preference_traces(&sdk, 3, "撤回");
    apply(
        &sdk,
        &t,
        vec![
            link(a, &t[..2], Stance::Counter),
            link(id, &t[..1], Stance::Counter),
        ],
    );
    fill_earlier(&sdk, "alice", 600_000_000);
    let ctx = context(&sdk, "alice", "");
    let local = &ctx.beliefs[1];
    let global = &ctx.beliefs[2];
    assert_eq!(local.scope, BeliefScope::Partner("alice".into()));
    assert_eq!(global.scope, BeliefScope::Global);
    assert_eq!(global.said, local.said);
    assert_eq!(global.said.len(), 3);
    assert_ne!(global.said[0].input_id, global.said[1].input_id);
    assert!(context(&sdk, "visitor", "").beliefs[1].said.is_empty());
    let size = cost(global);
    assert!(ids(&learned(&sdk, size - 1)).is_empty());
    assert_eq!(ids(&learned(&sdk, size)), [id]);
}

fn long_exception(sdk: &Psynive, ledger: BeliefId) -> BeliefId {
    bundle(sdk, ledger);
    let reply = r#"{"statement":"急いでいても、条件がすでに明らかで、相手が候補を比較したいときは、質問を重ねずに候補を先に見せる。"}"#;
    let Some(ConsolidationResult::Applied { created }) = step(sdk, &Fake::new(&[reply])) else {
        panic!("expected exception")
    };
    created[0]
}

#[test]
fn rule_is_omitted_when_its_longer_exception_does_not_fit() {
    let (_dir, sdk) = setup();
    let (original, rule) = broad(&sdk);
    let exception = long_exception(&sdk, original);
    let current = context(&sdk, "visitor", "");
    let ctx = budget(&sdk, "visitor", current.beliefs[..2].iter().map(cost).sum());
    assert!(ids(&ctx).is_empty());
    assert_eq!(ctx.omitted, [rule, exception]);
}

#[test]
fn rule_and_exception_fit_together_at_exact_budget() {
    let (_dir, sdk) = setup();
    let (original, rule) = broad(&sdk);
    let exception = make_exception(&sdk, original);
    let current = context(&sdk, "visitor", "");
    let limit = current.beliefs.iter().map(cost).sum();
    assert_eq!(budget(&sdk, "visitor", limit), current);

    // Force selection with the rule first and an older candidate left over.
    add(&sdk, "alice", rule, Stance::Support);
    let other = source(&sdk, "visitor");
    let ctx = budget(&sdk, "visitor", limit);
    assert_eq!(ids(&ctx), [rule, exception]);
    assert_eq!(ctx.beliefs[2].exception_of, Some(rule));
    assert_eq!(ctx.omitted, [other]);
}

#[test]
fn exception_fits_without_its_longer_rule() {
    let (_dir, sdk) = setup();
    let (original, rule) = broad(&sdk);
    let exception = make_exception(&sdk, original);
    let current = context(&sdk, "visitor", "");
    let ctx = budget(
        &sdk,
        "visitor",
        cost(&current.beliefs[0]) + cost(&current.beliefs[2]),
    );
    assert_eq!(ids(&ctx), [exception]);
    assert_eq!(ctx.beliefs[1].exception_of, None);
    assert_eq!(ctx.omitted, [rule]);
}

#[test]
fn skipping_newer_rule_leaves_room_for_its_exception() {
    let (_dir, sdk) = setup();
    let (original, rule) = broad(&sdk);
    let exception = make_exception(&sdk, original);
    add(&sdk, "alice", rule, Stance::Support);
    let view = sdk.open_beliefs("visitor").unwrap();
    assert!(view.last_support[&rule] > view.last_support[&exception]);
    let current = context(&sdk, "visitor", "");
    let ctx = budget(&sdk, "visitor", current.beliefs[..2].iter().map(cost).sum());
    assert_eq!(ids(&ctx), [exception]);
    assert_eq!(ctx.omitted, [rule]);
}

#[test]
fn missing_nested_exception_omits_both_ancestors() {
    let (_dir, sdk) = setup();
    let (original, rule) = broad(&sdk);
    let first = make_exception(&sdk, original);
    let second = long_exception(&sdk, first);
    // The middle exception is tried first, so it is skipped for lack of room for its own exception.
    add(&sdk, "alice", first, Stance::Support);
    let view = sdk.open_beliefs("visitor").unwrap();
    assert!(view.last_support[&first] > view.last_support[&second]);
    let current = context(&sdk, "visitor", "");
    assert_eq!(ids(&current), [rule, first, second]);
    let ctx = budget(&sdk, "visitor", current.beliefs[..3].iter().map(cost).sum());
    assert_eq!(ids(&ctx), [second]);
    assert_eq!(ctx.omitted, [rule, first]);
}

#[test]
fn withheld_exception_does_not_block_rule() {
    let (_dir, sdk) = setup();
    let other = source(&sdk, "visitor");
    let (original, rule) = broad(&sdk);
    let exception = make_exception(&sdk, original);
    add(&sdk, "bob", exception, Stance::Support);
    add(&sdk, "visitor", exception, Stance::Counter);
    let current = context(&sdk, "visitor", "");
    assert_eq!(ids(&current), [other, rule]);
    let view = sdk.open_beliefs("visitor").unwrap();
    assert!(view.active_exception_of.contains_key(&exception));
    let ctx = budget(
        &sdk,
        "visitor",
        cost(&current.beliefs[0]) + cost(&current.beliefs[2]),
    );
    assert_eq!(ctx.withheld, [exception]);
    assert_eq!(ids(&ctx), [rule]);
    assert_eq!(ctx.omitted, [other]);
}
