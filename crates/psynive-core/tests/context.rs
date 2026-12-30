use super::*;
use memnive_core::{TargetId, VectorTarget};

fn input(partner: &str, query: &str) -> TurnContextInput {
    TurnContextInput {
        partner_id: partner.into(),
        session_id: "now".into(),
        query: query.into(),
        belief_budget: None,
        min_similarity: None,
        preferred_directory: None,
        lexical_filter: None,
    }
}

pub(super) fn context(sdk: &Psynive, partner: &str, query: &str) -> TurnContext {
    sdk.prepare_turn_context(&input(partner, query), None, &Cancel::new())
        .unwrap()
}

fn record(sdk: &Psynive, partner: &str, session: &str, text: &str, at: i64) -> Trace {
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

fn diverse(sdk: &Psynive) -> [TraceId; 3] {
    [("a", 0), ("b", 1), ("c", 86_400_000)]
        .map(|(session, at)| record(sdk, "alice", session, "紅茶が好きです。", at).trace_id)
}

#[test]
fn context_requires_seed() {
    let dir = tempdir().unwrap();
    let sdk = Psynive::open(dir.path()).unwrap();
    assert!(matches!(
        sdk.prepare_turn_context(&input("alice", "紅茶"), None, &Cancel::new()),
        Err(Error::SeedMissing)
    ));
}

#[test]
fn unknown_partner_gets_only_seed() {
    let (_dir, sdk) = setup();
    let ctx = context(&sdk, "unknown", "紅茶");
    assert_eq!(ctx.profile, seed().profile);
    assert_eq!(ctx.beliefs.len(), 1);
    assert_eq!(ctx.beliefs[0].statement, seed().beliefs[0]);
    assert!(ctx.beliefs[0].is_seed);
    assert!(ctx.memories.is_empty() && ctx.recent.is_empty());
    assert_eq!(ctx.semantic, SemanticSearch::NotRequested);
    assert_eq!(sdk.scope("unknown").unwrap(), None);
}

#[test]
fn includes_established_beliefs_in_order_and_respects_partner_scope() {
    let (_dir, sdk) = setup();
    let ids = diverse(&sdk);
    let created = apply(
        &sdk,
        &ids,
        vec![
            create(ProposedScope::Partner, "private", &ids),
            create(ProposedScope::Global, "tentative", &ids[..1]),
            create(ProposedScope::Global, "shared", &ids),
        ],
    );
    back_global(&sdk, created[2], "carol");
    fill_earlier(&sdk, "alice", 90_000_000);
    let alice = context(&sdk, "alice", "");
    assert_eq!(alice.beliefs.len(), 3);
    assert!(alice.beliefs[0].is_seed);
    assert_eq!(alice.beliefs[1].id, created[0]);
    assert_eq!(alice.beliefs[2].id, created[2]);
    assert!(alice.beliefs.iter().all(|b| !b.contested));
    assert_eq!(alice.beliefs[2].said.len(), 3);
    let bob = context(&sdk, "bob", "");
    assert_eq!(bob.beliefs.len(), 2);
    assert_eq!(bob.beliefs[0], alice.beliefs[0]);
    assert_eq!(bob.beliefs[1].id, alice.beliefs[2].id);
    assert!(bob.beliefs[1].said.is_empty());
}

#[test]
fn only_learned_beliefs_show_contestation() {
    let (_dir, sdk) = setup();
    let seed_id = sdk.list_beliefs("alice").unwrap()[0].id;
    let support = diverse(&sdk);
    let id = apply(
        &sdk,
        &support,
        vec![create(ProposedScope::Global, "shared", &support)],
    )[0];
    back_global(&sdk, id, "bob");
    back_global(&sdk, id, "carol");
    let counter = diverse(&sdk);
    apply(
        &sdk,
        &counter,
        vec![
            link(seed_id, &counter, Stance::Counter),
            link(id, &counter, Stance::Counter),
        ],
    );
    assert!(
        sdk.list_beliefs("alice")
            .unwrap()
            .iter()
            .all(|b| b.status == BeliefStatus::Contested)
    );
    assert_eq!(context(&sdk, "alice", "").withheld, [id]);
    let ctx = context(&sdk, "bob", "");
    assert!(!ctx.beliefs[0].contested);
    assert!(ctx.beliefs[1].contested);
}

#[test]
fn recent_keeps_both_speakers_and_trailing_replies_in_time_order() {
    let (_dir, sdk) = setup();
    record(&sdk, "alice", "other", "elsewhere", 3);
    let last = record(&sdk, "alice", "now", "second", 4);
    let first = record(&sdk, "alice", "now", "first", 1);
    let reply = |at| {
        sdk.record_turn(
            &TurnInput {
                session_id: "now".into(),
                occurred_at: at,
                ..turn()
            },
            &Cancel::new(),
        )
        .unwrap()
    };
    let middle = reply(2);
    let end = reply(5);
    let recent = context(&sdk, "alice", "").recent;
    assert_eq!(
        recent.iter().map(|m| m.input_id).collect::<Vec<_>>(),
        [first.input_id, middle, last.input_id, end]
    );
    assert_eq!(recent[0].speaker, "alice");
    assert_eq!(recent[1].speaker, seed().name);
    assert_eq!(recent[3].text, turn().text);
    assert_eq!(recent[3].occurred_at, 5);
}

#[test]
fn recent_window_uses_latest_trace_even_when_reviewed() {
    let (_dir, sdk) = setup();
    for at in 0..22 {
        record(&sdk, "alice", "now", "before", at);
    }
    let latest = record(&sdk, "alice", "now", "latest", 21);
    apply(&sdk, &[latest.trace_id], vec![]);
    let recent = context(&sdk, "alice", "").recent;
    assert_eq!(recent.len(), 21);
    assert_eq!(recent[0].occurred_at, 2);
    assert_eq!(recent.last().unwrap().input_id, latest.input_id);
}

#[test]
fn japanese_search_returns_full_text_without_recent_or_other_partners() {
    let (_dir, sdk) = setup();
    let text = format!(
        "{}紅茶を飲んだ。{}",
        "静かな朝。".repeat(150),
        "散歩した。".repeat(150)
    );
    let old = record(&sdk, "alice", "old", &text, 1);
    record(&sdk, "bob", "old", "紅茶", 2);
    fill_earlier(&sdk, "alice", 2);
    record(&sdk, "alice", "now", "紅茶は好き？", 3);
    let ctx = context(&sdk, "alice", "紅茶");
    assert_eq!(ctx.semantic, SemanticSearch::NotRequested);
    assert_eq!(
        ctx.memories,
        [Message {
            input_id: old.input_id,
            speaker: "alice".into(),
            text,
            occurred_at: 1
        }]
    );
}

#[test]
fn excludes_recent_before_taking_five_hits() {
    let (_dir, sdk) = setup();
    for i in 0..8 {
        record(&sdk, "alice", "old", "darjeeling", i);
    }
    fill_earlier(&sdk, "alice", 7);
    for i in 8..15 {
        record(&sdk, "alice", "now", "darjeeling", i);
    }
    let ctx = context(&sdk, "alice", "darjeeling");
    assert_eq!(ctx.memories.len(), 5);
    assert!(ctx.memories.iter().all(|m| m.occurred_at < 8));
}

struct FailingEmbedder;

impl Embedder for FailingEmbedder {
    fn target(&self) -> VectorTarget {
        VectorTarget {
            id: TargetId::from_bytes([1; 32]),
            dimensions: 3,
            max_chars: 512,
        }
    }
    fn embed(&self, texts: &[&str], _: &Cancel) -> std::result::Result<Vec<Vec<f32>>, ApiError> {
        assert_eq!(texts, ["紅茶"]);
        Err(ApiError::new(ApiErrorKind::Connection))
    }
}

#[test]
fn whitespace_skips_search_even_with_embedder() {
    let (_dir, sdk) = setup();
    record(&sdk, "alice", "old", "紅茶", 0);
    let ctx = sdk
        .prepare_turn_context(
            &input("alice", " \t　\n"),
            Some(&all_materials(&FailingEmbedder)),
            &Cancel::new(),
        )
        .unwrap();
    assert!(ctx.memories.is_empty());
    assert_eq!(ctx.semantic, SemanticSearch::NotRequested);
}

#[test]
fn embedding_failure_preserves_lexical_results_and_semantic_outcome() {
    let (_dir, sdk) = setup();
    let old = record(&sdk, "alice", "old", "紅茶", 0);
    fill_earlier(&sdk, "alice", 1);
    let ctx = sdk
        .prepare_turn_context(
            &input("alice", "紅茶"),
            Some(&all_materials(&FailingEmbedder)),
            &Cancel::new(),
        )
        .unwrap();
    assert_eq!(
        ctx.semantic,
        SemanticSearch::Failed(ApiError::new(ApiErrorKind::Connection))
    );
    assert_eq!(ctx.memories[0].input_id, old.input_id);
    assert!(ctx.recent.is_empty());
}

#[test]
fn persona_preserves_seed_order_and_opaque_voice() {
    let dir = tempdir().unwrap();
    let sdk = Psynive::open(dir.path()).unwrap();
    let seed = detailed_seed();
    sdk.import_seed(&seed).unwrap();
    let ctx = context(&sdk, "alice", "");
    assert_eq!(ctx.profile, seed.profile);
    assert_eq!(ctx.voice, seed.voice);
    assert_eq!(
        ctx.traits,
        [
            ContextTrait {
                label: "playful".into(),
                description: "jokes".into(),
                level: LevelLabel::Low
            },
            ContextTrait {
                label: "calm".into(),
                description: String::new(),
                level: LevelLabel::High
            },
        ]
    );
    assert_eq!(
        ctx.values,
        [
            ContextValue {
                statement: "honesty".into(),
                rigidity: Rigidity::HardBoundary,
                level: LevelLabel::VeryHigh
            },
            ContextValue {
                statement: "rest".into(),
                rigidity: Rigidity::Preference,
                level: LevelLabel::VeryLow
            },
        ]
    );
}

#[test]
fn legacy_seed_has_no_extra_persona_material() {
    let (_dir, sdk) = setup();
    let ctx = context(&sdk, "alice", "");
    assert!(ctx.traits.is_empty());
    assert!(ctx.values.is_empty());
    assert!(ctx.voice.is_null());
}

#[test]
fn archived_beliefs_stay_out_of_turn_context() {
    let (_dir, sdk) = setup();
    let a = record(&sdk, "alice", "one", "tea", 1).trace_id;
    let belief_id = apply(
        &sdk,
        &[a],
        vec![create(ProposedScope::Partner, "tea", &[a])],
    )[0];
    let b = record(&sdk, "alice", "two", "only today", 2).trace_id;
    apply(&sdk, &[b], vec![Operation::ArchiveBelief { belief_id }]);
    let ctx = context(&sdk, "alice", "tea");
    assert_eq!(ctx.beliefs.len(), 1);
    assert!(ctx.beliefs[0].is_seed);
}

fn back_global(sdk: &Psynive, id: BeliefId, partner: &str) {
    let t = super::consolidation::traces(sdk, partner);
    apply(sdk, &t, vec![link(id, &t, Stance::Support)]);
}

fn shared_belief(sdk: &Psynive) -> BeliefId {
    let support = diverse(sdk);
    let id = apply(
        sdk,
        &support,
        vec![create(ProposedScope::Global, "shared", &support)],
    )[0];
    back_global(sdk, id, "carol");
    id
}

#[test]
fn said_messages_are_partner_specific_and_exclude_seeds() {
    let (_dir, sdk) = setup();
    let id = shared_belief(&sdk);
    let seed_id = sdk.list_beliefs("alice").unwrap()[0].id;
    let alice = record(&sdk, "alice", "old", "紅茶はもう飲みません。", 90_000_000);
    let ids = [alice.trace_id];
    apply(
        &sdk,
        &ids,
        vec![
            link(id, &ids, Stance::Counter),
            link(seed_id, &ids, Stance::Counter),
        ],
    );
    let bob = record(&sdk, "bob", "old", "coffee", 91_000_000);
    let ids = [bob.trace_id];
    apply(&sdk, &ids, vec![link(id, &ids, Stance::Counter)]);

    fill_earlier(&sdk, "alice", 92_000_000);
    fill_earlier(&sdk, "bob", 92_000_000);
    let ctx = context(&sdk, "alice", "紅茶");
    assert!(ctx.beliefs[0].said.is_empty());
    assert_eq!(
        ctx.beliefs[1]
            .said
            .iter()
            .map(|m| m.text.as_str())
            .collect::<Vec<_>>(),
        [
            "紅茶が好きです。",
            "紅茶が好きです。",
            "紅茶はもう飲みません。"
        ]
    );
    assert!(ctx.memories.contains(&ctx.beliefs[1].said[0]));
    assert_eq!(
        context(&sdk, "bob", "").beliefs[1].said[0].input_id,
        bob.input_id
    );
    assert!(context(&sdk, "unknown", "").beliefs[1].said.is_empty());
}

#[test]
fn said_includes_both_stances_keeps_latest_three_and_is_partner_specific() {
    let (_dir, sdk) = setup();
    let id = shared_belief(&sdk);
    for (day, stance, text) in [
        (3, Stance::Counter, "撤回1"),
        (4, Stance::Support, "支持1"),
        (5, Stance::Counter, "撤回2"),
        (6, Stance::Support, "支持2"),
    ] {
        let trace = record(&sdk, "alice", &format!("day{day}"), text, day * 86_400_000);
        let ids = [trace.trace_id];
        apply(&sdk, &ids, vec![link(id, &ids, stance)]);
    }
    let bob = record(&sdk, "bob", "bob", "別の相手", 7 * 86_400_000);
    let ids = [bob.trace_id];
    apply(&sdk, &ids, vec![link(id, &ids, Stance::Counter)]);
    fill_earlier(&sdk, "alice", 700_000_000);
    fill_earlier(&sdk, "bob", 700_000_000);
    let ctx = context(&sdk, "alice", "");
    let said = &ctx.beliefs[1].said;
    assert_eq!(
        said.iter().map(|m| m.text.as_str()).collect::<Vec<_>>(),
        ["支持1", "撤回2", "支持2"]
    );
    let bob_said = context(&sdk, "bob", "").beliefs[1].said.clone();
    assert_eq!(bob_said.len(), 1);
    assert_eq!(bob_said[0].input_id, bob.input_id);
}

#[test]
fn returning_to_previous_preference_is_said_for_both_beliefs() {
    let (_dir, sdk) = setup();
    let (old, new, traces) = preference_change(&sdk);
    establish(&sdk, new, &traces);
    check_visible(&sdk, &[new], &[old]);
    let back = preference_trace(&sdk, 5, "紅茶に戻ります");
    let ids = [back.trace_id];
    apply(
        &sdk,
        &ids,
        vec![
            link(old, &ids, Stance::Support),
            link(new, &ids, Stance::Counter),
        ],
    );
    check_visible(&sdk, &[old, new], &[]);
    fill_earlier(&sdk, "alice", 600_000_000);
    let ctx = context(&sdk, "alice", "");
    assert_eq!(ctx.beliefs[1].said.last().unwrap().input_id, back.input_id);
    assert_eq!(ctx.beliefs[2].said.last().unwrap().input_id, back.input_id);
}

#[test]
fn global_said_uses_partner_scope_across_open_sources_and_direct_links() {
    use super::consolidation::{merge, pair};
    let (_dir, sdk) = setup();
    let sources = pair(&sdk);
    let global = merge(&sdk, &sources);
    let add = |partner, id, day: i64, stance| {
        let t = record(&sdk, partner, "old", "tea", day * 86_400_000);
        let ids = [t.trace_id];
        apply(&sdk, &ids, vec![link(id, &ids, stance)]);
        t.input_id
    };
    fill_earlier(&sdk, "alice", 700_000_000);
    fill_earlier(&sdk, "carol", 700_000_000);
    let said_ids = |partner| {
        context(&sdk, partner, "")
            .beliefs
            .into_iter()
            .find(|b| b.id == global)
            .unwrap()
            .said
            .into_iter()
            .map(|m| m.input_id)
            .collect::<Vec<_>>()
    };
    let first_alice = add("alice", global, 3, Stance::Counter);
    let middle_alice = add("alice", sources[0], 4, Stance::Support);
    let later = add("alice", sources[0], 5, Stance::Counter);
    add("bob", sources[1], 8, Stance::Support);
    assert_eq!(said_ids("alice"), [first_alice, middle_alice, later]);
    let newest = add("alice", global, 6, Stance::Support);
    assert_eq!(said_ids("alice"), [middle_alice, later, newest]);
    let first = add("carol", global, 1, Stance::Counter);
    let second = add("carol", global, 2, Stance::Counter);
    assert_eq!(said_ids("carol"), [first, second]);
}

#[test]
fn forgetting_later_support_does_not_remove_the_earlier_statement() {
    let (_dir, sdk) = setup();
    let id = preference(&sdk, 0, PLAN, None);
    let counter = preference_trace(&sdk, 3, "no");
    let ids = [counter.trace_id];
    apply(&sdk, &ids, vec![link(id, &ids, Stance::Counter)]);
    let later = support(&sdk, id, preference_trace(&sdk, 4, "yes"));
    fill_earlier(&sdk, "alice", 500_000_000);
    let said = &context(&sdk, "alice", "").beliefs[1].said;
    assert_eq!(said.len(), 3);
    assert_eq!(said[1].input_id, counter.input_id);
    assert_eq!(said[2].input_id, later);
    sdk.forget_execute("alice", &[later], &Cancel::new())
        .unwrap();
    assert_eq!(
        context(&sdk, "alice", "").beliefs[1]
            .said
            .last()
            .unwrap()
            .input_id,
        counter.input_id
    );
}

#[test]
fn said_keeps_latest_three_in_chronological_order_after_exclusions() {
    let (_dir, sdk) = setup();
    let id = shared_belief(&sdk);
    let traces = [
        ("old", "first", 1),
        ("old", "last", 3),
        ("old", "second", 1),
        ("old", "third", 2),
        ("old", "forgotten", 4),
        ("now", "recent", 5),
    ]
    .map(|(session, text, at)| record(&sdk, "alice", session, text, 86_400_000 + at));
    let ids = traces.each_ref().map(|t| t.trace_id);
    apply(&sdk, &ids, vec![link(id, &ids, Stance::Counter)]);
    fill_earlier(&sdk, "alice", 86_400_004);
    assert_eq!(
        context(&sdk, "alice", "").beliefs[1]
            .said
            .last()
            .unwrap()
            .input_id,
        traces[4].input_id
    );
    sdk.forget_execute("alice", &[traces[4].input_id], &Cancel::new())
        .unwrap();
    let ctx = context(&sdk, "alice", "");
    assert_eq!(ctx.recent[0].input_id, traces[5].input_id);
    assert_eq!(
        ctx.beliefs[1]
            .said
            .iter()
            .map(|m| m.text.as_str())
            .collect::<Vec<_>>(),
        ["second", "third", "last"]
    );
}

fn preference_change(sdk: &Psynive) -> (BeliefId, BeliefId, [Trace; 3]) {
    let ids = diverse(sdk);
    let old = apply(
        sdk,
        &ids,
        vec![create(ProposedScope::Partner, "紅茶派", &ids)],
    )[0];
    let traces = [("d", 2), ("e", 3), ("f", 4)].map(|(session, day)| {
        record(
            sdk,
            "alice",
            session,
            "今はコーヒー派です。",
            day * 86_400_000,
        )
    });
    let origin = [traces[0].trace_id];
    let new = apply(
        sdk,
        &origin,
        vec![
            replacement(ProposedScope::Partner, old, &origin),
            link(old, &origin, Stance::Counter),
        ],
    )[0];
    (old, new, traces)
}

fn establish(sdk: &Psynive, new: BeliefId, traces: &[Trace; 3]) {
    let ids = [traces[1].trace_id, traces[2].trace_id];
    apply(sdk, &ids, vec![link(new, &ids, Stance::Support)]);
}

pub(super) fn check_visible(sdk: &Psynive, visible: &[BeliefId], replaced: &[BeliefId]) {
    let ctx = context(sdk, "alice", "");
    assert!(ctx.beliefs[0].is_seed);
    assert_eq!(
        ctx.beliefs[1..].iter().map(|b| b.id).collect::<Vec<_>>(),
        visible
    );
    assert_eq!(ctx.replaced, replaced);
}

#[test]
fn forgetting_support_restores_the_previous_belief_when_the_replacement_weakens() {
    let (_dir, sdk) = setup();
    let (old, new, traces) = preference_change(&sdk);
    fill_earlier(&sdk, "alice", 500_000_000);
    check_visible(&sdk, &[old], &[]);
    assert!(
        context(&sdk, "alice", "").beliefs[1]
            .said
            .iter()
            .any(|message| message.input_id == traces[0].input_id)
    );
    establish(&sdk, new, &traces);
    check_visible(&sdk, &[new], &[old]);
    let report = sdk
        .forget_execute("alice", &[traces[1].input_id], &Cancel::new())
        .unwrap();
    assert_eq!((report.beliefs, report.links), (0, 1));
    let beliefs = sdk.list_beliefs("alice").unwrap();
    assert_eq!(beliefs[2].status, BeliefStatus::Hypothesis);
    assert_eq!(beliefs[2].replaces, Some(old));
    check_visible(&sdk, &[old], &[]);
    let id = record(&sdk, "alice", "g", "撤回", 500_000_000).trace_id;
    apply(
        &sdk,
        &[id],
        vec![Operation::ArchiveBelief { belief_id: new }],
    );
    check_visible(&sdk, &[old], &[]);
}

#[test]
fn contested_replacement_hides_the_previous_belief_without_later_support() {
    let (_dir, sdk) = setup();
    let (old, new, traces) = preference_change(&sdk);
    establish(&sdk, new, &traces);
    let counter = diverse(&sdk);
    apply(&sdk, &counter, vec![link(new, &counter, Stance::Counter)]);
    check_visible(&sdk, &[new], &[old]);
    assert!(context(&sdk, "alice", "").beliefs[1].contested);
}

#[test]
fn forgetting_either_origin_removes_the_relation_and_keeps_the_other_belief() {
    for forget_new in [true, false] {
        let (_dir, sdk) = setup();
        let (old, new, traces) = preference_change(&sdk);
        establish(&sdk, new, &traces);
        check_visible(&sdk, &[new], &[old]);
        let (origin, remaining) = if forget_new {
            (traces[0].input_id, old)
        } else {
            (sdk.list_traces("alice").unwrap()[0].input_id, new)
        };
        let report = sdk
            .forget_execute("alice", &[origin], &Cancel::new())
            .unwrap();
        assert_eq!(report.beliefs, 1);
        let beliefs = sdk.list_beliefs("alice").unwrap();
        assert_eq!(beliefs.len(), 2);
        assert_eq!(beliefs[1].replaces, None);
        assert_eq!(
            sdk.db
                .query_row("SELECT count(*) FROM belief_replacement", [], |row| row
                    .get::<_, i64>(0))
                .unwrap(),
            0
        );
        check_visible(&sdk, &[remaining], &[]);
    }
}

#[test]
fn hidden_active_belief_still_replaces_its_predecessor() {
    let (_dir, sdk) = setup();
    let (old, new, traces) = preference_change(&sdk);
    let ids = preference_traces(&sdk, 5, "やはり紅茶が好きです。");
    let latest = apply(
        &sdk,
        &ids,
        vec![replacement(ProposedScope::Partner, new, &ids)],
    )[0];
    check_visible(&sdk, &[old, latest], &[]);
    establish(&sdk, new, &traces);
    check_visible(&sdk, &[latest], &[old, new]);
    let counter = diverse(&sdk);
    apply(&sdk, &counter, vec![link(new, &counter, Stance::Counter)]);
    check_visible(&sdk, &[latest], &[old, new]);
}

const PLAN: &str = "alice は、案が先のほうが進めやすい";
const QUESTIONS: &str = "alice は、いまは先に質問してほしい";
const COMPLEX: &str = "alice は、仕組みがややこしい話のときは、先に質問してほしい";

fn preference_trace(sdk: &Psynive, day: i64, text: &str) -> Trace {
    record(sdk, "alice", &format!("day{day}"), text, day * 86_400_000)
}

fn preference_traces(sdk: &Psynive, start: i64, text: &str) -> [TraceId; 3] {
    [start, start + 1, start + 2].map(|day| preference_trace(sdk, day, text).trace_id)
}

pub(super) fn preference(
    sdk: &Psynive,
    day: i64,
    statement: &str,
    replaces: Option<BeliefId>,
) -> BeliefId {
    let ids = preference_traces(sdk, day, statement);
    let op = Operation::CreateBelief {
        scope: ProposedScope::Partner,
        statement: statement.into(),
        replaces,
        links: links(&ids, Stance::Support),
    };
    apply(sdk, &ids, vec![op])[0]
}

fn support(sdk: &Psynive, id: BeliefId, trace: Trace) -> InputId {
    let ids = [trace.trace_id];
    apply(sdk, &ids, vec![link(id, &ids, Stance::Support)]);
    trace.input_id
}

#[test]
fn one_exception_keeps_the_preference_active() {
    let (_dir, sdk) = setup();
    let old = preference(&sdk, 0, PLAN, None);
    let check = || {
        assert_eq!(
            sdk.list_beliefs("alice").unwrap()[1].status,
            BeliefStatus::Active
        );
        check_visible(&sdk, &[old], &[]);
    };
    check();
    let ids = [preference_trace(&sdk, 3, "今回は、先に質問してほしい").trace_id];
    apply(&sdk, &ids, vec![link(old, &ids, Stance::Counter)]);
    check();
}

#[test]
fn conditional_preference_keeps_the_general_one_visible() {
    for counter in [false, true] {
        let (_dir, sdk) = setup();
        let old = preference(&sdk, 0, PLAN, None);
        let ids = preference_traces(&sdk, 3, COMPLEX);
        let mut ops = vec![create(ProposedScope::Partner, COMPLEX, &ids)];
        if counter {
            ops.push(link(old, &ids, Stance::Counter));
        }
        let narrow = apply(&sdk, &ids, ops)[0];
        check_visible(&sdk, &[old, narrow], &[]);
        let ctx = context(&sdk, "alice", "");
        assert_eq!(ctx.beliefs[1].contested, counter);
        assert!(!ctx.beliefs[2].contested);
    }
}

#[test]
fn only_support_after_the_latest_origin_restores_context() {
    let (_dir, sdk) = setup();
    let old = preference(&sdk, 0, PLAN, None);
    let earlier = preference_trace(&sdk, 4, PLAN);
    let new = preference(&sdk, 3, COMPLEX, Some(old));
    check_visible(&sdk, &[new], &[old]);
    support(&sdk, old, earlier);
    check_visible(&sdk, &[new], &[old]);
    support(&sdk, old, preference_trace(&sdk, 5, PLAN));
    check_visible(&sdk, &[new], &[old]);
    support(&sdk, old, preference_trace(&sdk, 6, PLAN));
    check_visible(&sdk, &[old, new], &[]);
    support(&sdk, new, preference_trace(&sdk, 7, COMPLEX));
    check_visible(&sdk, &[old, new], &[]);
    assert_eq!(sdk.list_beliefs("alice").unwrap()[2].replaces, Some(old));
}

#[test]
fn origin_counter_does_not_delay_restoration() {
    let (_dir, sdk) = setup();
    let old = preference(&sdk, 0, PLAN, None);
    let mut ids = preference_traces(&sdk, 3, QUESTIONS).to_vec();
    let mut origin = links(&ids, Stance::Support);
    let counter = preference_trace(&sdk, 7, PLAN).trace_id;
    ids.push(counter);
    origin.push(Link {
        trace_id: counter,
        stance: Stance::Counter,
    });
    let op = Operation::CreateBelief {
        scope: ProposedScope::Partner,
        statement: QUESTIONS.into(),
        replaces: Some(old),
        links: origin,
    };
    let new = apply(&sdk, &ids, vec![op])[0];
    check_visible(&sdk, &[new], &[old]);
    support(&sdk, old, preference_trace(&sdk, 6, PLAN));
    check_visible(&sdk, &[old, new], &[]);
}

#[test]
fn forgetting_later_support_reactivates_the_replacement() {
    let (_dir, sdk) = setup();
    let old = preference(&sdk, 0, PLAN, None);
    let new = preference(&sdk, 3, COMPLEX, Some(old));
    let input = support(&sdk, old, preference_trace(&sdk, 6, PLAN));
    check_visible(&sdk, &[old, new], &[]);
    sdk.forget_execute("alice", &[input], &Cancel::new())
        .unwrap();
    check_visible(&sdk, &[new], &[old]);
}

#[test]
fn one_effective_replacement_still_hides_the_preference() {
    let (_dir, sdk) = setup();
    let old = preference(&sdk, 0, PLAN, None);
    let first = preference(&sdk, 7, QUESTIONS, Some(old));
    let second = preference(&sdk, 3, COMPLEX, Some(old));
    support(&sdk, old, preference_trace(&sdk, 6, PLAN));
    check_visible(&sdk, &[first, second], &[old]);
    support(&sdk, old, preference_trace(&sdk, 10, PLAN));
    check_visible(&sdk, &[old, first, second], &[]);
}

#[test]
fn renewed_counters_need_a_new_replacement_to_hide_the_preference() {
    let (_dir, sdk) = setup();
    let old = preference(&sdk, 0, PLAN, None);
    let narrow = preference(&sdk, 3, COMPLEX, Some(old));
    support(&sdk, old, preference_trace(&sdk, 6, PLAN));
    check_visible(&sdk, &[old, narrow], &[]);
    let ids = preference_traces(&sdk, 7, QUESTIONS);
    apply(&sdk, &ids, vec![link(old, &ids, Stance::Counter)]);
    check_visible(&sdk, &[old, narrow], &[]);
    assert!(context(&sdk, "alice", "").beliefs[1].contested);
    let new = preference(&sdk, 10, QUESTIONS, Some(old));
    check_visible(&sdk, &[narrow, new], &[old]);
}

#[test]
fn notes_are_partner_scoped_ordered_deduplicated_and_forgotten() {
    let (_dir, sdk) = setup();
    let before = sdk.state_version().unwrap();
    let first = sdk
        .record_note(
            "alice",
            "父の話は、今後もしないでほしい",
            10,
            Some("note-1"),
            &Cancel::new(),
        )
        .unwrap();
    assert_eq!(
        sdk.record_note(
            "alice",
            "父の話は、今後もしないでほしい",
            10,
            Some("note-1"),
            &Cancel::new()
        )
        .unwrap(),
        first
    );
    let other = sdk
        .record_note("alice", "取り下げます", 20, None, &Cancel::new())
        .unwrap();
    assert_eq!(sdk.state_version().unwrap(), before);
    assert_eq!(
        sdk.db
            .query_row(
                "SELECT count(*) FROM recorded_input WHERE input_id IN (?, ?)",
                [first, other],
                |row| row.get::<_, i64>(0),
            )
            .unwrap(),
        0
    );
    assert_eq!(
        sdk.db
            .query_row(
                "SELECT count(*) FROM experience_trace WHERE input_id IN (?, ?)",
                [first, other],
                |row| row.get::<_, i64>(0),
            )
            .unwrap(),
        0
    );

    let alice = sdk
        .prepare_turn_context(
            &TurnContextInput {
                partner_id: "alice".into(),
                session_id: "different_session".into(),
                query: "父".into(),
                belief_budget: None,
                min_similarity: None,
                preferred_directory: None,
                lexical_filter: None,
            },
            None,
            &Cancel::new(),
        )
        .unwrap();
    assert_eq!(
        alice
            .notes
            .iter()
            .map(|m| m.text.as_str())
            .collect::<Vec<_>>(),
        ["父の話は、今後もしないでほしい", "取り下げます"]
    );
    assert!(
        alice
            .beliefs
            .iter()
            .all(|b| b.statement != "父の話は、今後もしないでほしい")
    );
    assert!(alice.recent.is_empty() && alice.memories.is_empty());
    assert!(context(&sdk, "bob", "").notes.is_empty());
    sdk.record_utterance(&utterance("alice-notes"), &Cancel::new())
        .unwrap();
    assert_eq!(context(&sdk, "alice", "").notes.len(), 2);

    let mut saved = vec![
        "父の話は、今後もしないでほしい".to_owned(),
        "取り下げます".to_owned(),
    ];
    for n in 0..120 {
        // Later saves carry earlier times, so time order would reverse them.
        let text = format!("note-{n}");
        sdk.record_note("alice", &text, 1000 - n, None, &Cancel::new())
            .unwrap();
        saved.push(text);
    }
    let notes = context(&sdk, "alice", "").notes;
    assert_eq!(
        notes.iter().map(|m| m.text.as_str()).collect::<Vec<_>>(),
        saved
    );

    assert_eq!(
        sdk.forget_preview("alice", &[first], &Cancel::new())
            .unwrap()
            .inputs,
        1
    );
    assert_eq!(
        sdk.forget_execute("alice", &[first], &Cancel::new())
            .unwrap()
            .memories,
        1
    );
    assert!(
        context(&sdk, "alice", "")
            .notes
            .iter()
            .all(|m| m.input_id != first)
    );
    assert!(
        context(&sdk, "alice", "")
            .notes
            .iter()
            .any(|m| m.input_id == other)
    );
}

pub(super) fn fill_earlier(sdk: &Psynive, partner: &str, at: i64) {
    for session in ["intervening1", "intervening2", "intervening3"] {
        record(sdk, partner, session, "別の話題", at);
    }
}

mod budget;
mod earlier;
