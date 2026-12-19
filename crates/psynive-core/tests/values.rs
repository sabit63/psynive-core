use super::context::context;
use super::reflection::{EMPTY, Fake};
use super::*;
use crate::{AdminChange, AdminOutcome, ValueTrace};
use LevelLabel::{High, Low, Neutral, VeryHigh, VeryLow};
use Stance::{Counter, Support};
use serde_json::{Value, json};

mod means;
mod read_inputs;
mod shift_steps;

const QUALITY: &str = "人に見せるものは、完成度を大事にする。";
const CHALLENGE: &str = "うまくいくか分からなくても、新しいことに挑むのを大事にする。";

fn with_values(priority: f64, other: f64, rigidity: Rigidity) -> (tempfile::TempDir, Psynive) {
    with_shift_steps(priority, other, rigidity, 1)
}

fn with_shift_steps(
    priority: f64,
    other: f64,
    rigidity: Rigidity,
    value_shift_steps: u8,
) -> (tempfile::TempDir, Psynive) {
    let dir = tempdir().unwrap();
    let sdk = Psynive::open(dir.path()).unwrap();
    sdk.import_seed(&Seed {
        value_shift_steps,
        values: vec![
            SeedValue {
                id: "quality".into(),
                statement: QUALITY.into(),
                priority,
                rigidity: Rigidity::CoreValue,
            },
            SeedValue {
                id: "challenge".into(),
                statement: CHALLENGE.into(),
                priority: other,
                rigidity,
            },
        ],
        ..seed()
    })
    .unwrap();
    (dir, sdk)
}

pub(super) fn setup() -> (tempfile::TempDir, Psynive) {
    with_values(0.5, 0.3, Rigidity::Preference)
}

fn record(sdk: &Psynive, partner: &str, day: i64) -> TraceId {
    sdk.record_utterance(
        &UtteranceInput {
            session_id: format!("day{day}"),
            occurred_at: day * 86_400_000,
            dedupe_key: None,
            ..utterance(partner)
        },
        &Cancel::new(),
    )
    .unwrap()
    .trace_id
}

fn operation(id: &str, traces: &[TraceId], stance: Stance) -> Operation {
    Operation::LinkValue {
        value_id: id.into(),
        links: links(traces, stance),
    }
}

pub(super) fn evidence(
    sdk: &Psynive,
    partner: &str,
    days: std::ops::Range<i64>,
    stance: Stance,
) -> Proposal {
    let ids: Vec<_> = days.map(|day| record(sdk, partner, day)).collect();
    let proposal = Proposal {
        id: ProposalId::new(),
        base_version: sdk.state_version().unwrap(),
        operations: vec![operation("quality", &ids, stance)],
        reviewed_trace_ids: ids,
        read_inputs: Vec::new(),
    };
    assert_eq!(
        sdk.apply_proposal(&proposal).unwrap(),
        ApplyOutcome::Applied { created: vec![] }
    );
    proposal
}

fn check(sdk: &Psynive, up: u32, down: u32, level: LevelLabel) {
    let v = &sdk.list_values().unwrap()[0];
    assert_eq!((v.up_units, v.down_units, v.level), (up, down, level));
    assert_eq!(v.seed_level, Neutral);
}

fn count(sdk: &Psynive) -> i64 {
    sdk.db
        .query_row("SELECT count(*) FROM value_trace", [], |r| r.get(0))
        .unwrap()
}

#[test]
fn seed_levels_without_links() {
    let (_dir, sdk) = setup();
    check(&sdk, 0, 0, Neutral);
    let values = sdk.list_values().unwrap();
    assert_eq!(
        values.iter().map(|v| v.id.as_str()).collect::<Vec<_>>(),
        ["quality", "challenge"]
    );
    assert_eq!(values[1].seed_level, Low);
    assert_eq!(values[1].level, Low);
    assert_eq!(
        context(&sdk, "alice", "").values,
        [
            ContextValue {
                statement: QUALITY.into(),
                rigidity: Rigidity::CoreValue,
                level: Neutral
            },
            ContextValue {
                statement: CHALLENGE.into(),
                rigidity: Rigidity::Preference,
                level: Low
            }
        ]
    );
}

#[test]
fn lists_value_traces_across_partners_in_trace_order_and_after_reset() {
    let (_dir, sdk) = setup();
    assert_eq!(sdk.list_value_traces("missing").unwrap(), None);

    let support = evidence(&sdk, "alice", 2..3, Support).reviewed_trace_ids[0];
    let counter = evidence(&sdk, "bob", 1..2, Counter).reviewed_trace_ids[0];
    assert_eq!(
        sdk.list_value_traces("quality").unwrap(),
        Some(vec![
            ValueTrace {
                trace_id: counter,
                stance: Counter,
            },
            ValueTrace {
                trace_id: support,
                stance: Support,
            },
        ])
    );

    let change = AdminChange::ResetValue {
        value_id: "quality".into(),
    };
    let AdminOutcome::Accepted { state_version, .. } = sdk.preview_admin_change(&change).unwrap()
    else {
        panic!("reset preview should be accepted");
    };
    assert!(matches!(
        sdk.apply_admin_change(&change, state_version).unwrap(),
        AdminOutcome::Accepted { .. }
    ));
    assert_eq!(sdk.list_value_traces("quality").unwrap(), Some(vec![]));
}

#[test]
fn one_partner_contributes_at_most_two_units() {
    let (_dir, mut sdk) = setup();
    evidence(&sdk, "a", 0..3, Support);
    check(&sdk, 1, 0, Neutral);
    sdk.policy.min_backing_units = 1;
    check(&sdk, 1, 0, High);
    sdk.policy.min_backing_units = 2;
    evidence(&sdk, "a", 3..6, Support);
    check(&sdk, 2, 0, High);
    evidence(&sdk, "a", 6..9, Support);
    check(&sdk, 2, 0, High);
    evidence(&sdk, "b", 0..6, Counter);
    check(&sdk, 2, 2, Neutral);
}

#[test]
fn two_diverse_partners_raise_all_views() {
    let (_dir, sdk) = setup();
    evidence(&sdk, "a", 0..3, Support);
    evidence(&sdk, "b", 0..2, Support);
    check(&sdk, 1, 0, Neutral);
    evidence(&sdk, "b", 2..3, Support);
    check(&sdk, 2, 0, High);
    assert_eq!(context(&sdk, "c", "").values[0].level, High);
    record(&sdk, "c", 3);
    let fake = Fake::new(&[EMPTY]);
    assert_eq!(fake.run(&sdk).result, ReflectionResult::NoProposal);
    let input = &fake.requests.borrow()[0].input;
    assert_eq!(
        section(input, "values"),
        format!(
            "\n### v1\n{}\n### v2\n{}",
            blocks(&[QUALITY]),
            blocks(&[CHALLENGE])
        )
    );

    assert_eq!(sdk.seed().unwrap().values[0].priority, 0.5);
}

#[test]
fn counters_lower_until_both_sides_qualify() {
    let (_dir, sdk) = setup();
    for p in ["a", "b"] {
        evidence(&sdk, p, 0..3, Counter);
    }
    check(&sdk, 0, 2, Low);
    for p in ["c", "d"] {
        evidence(&sdk, p, 0..3, Support);
    }
    check(&sdk, 2, 2, Neutral);
}

#[test]
fn contested_ratio_is_inclusive() {
    let (_dir, sdk) = setup();
    evidence(&sdk, "a", 0..6, Support);
    evidence(&sdk, "a", 6..9, Counter);
    check(&sdk, 0, 0, Neutral);
    evidence(&sdk, "b", 0..6, Counter);
    evidence(&sdk, "b", 6..9, Support);
    check(&sdk, 0, 0, Neutral);
    evidence(&sdk, "a", 9..10, Support);
    check(&sdk, 2, 0, High);
    evidence(&sdk, "b", 9..10, Counter);
    check(&sdk, 2, 2, Neutral);
}

#[test]
fn levels_stop_at_endpoints() {
    let (_dir, sdk) = with_values(1.0, 0.0, Rigidity::Preference);
    for p in ["a", "b"] {
        let ids = [0, 1, 2].map(|day| record(&sdk, p, day));
        apply(
            &sdk,
            &ids,
            vec![
                operation("quality", &ids, Support),
                operation("challenge", &ids, Counter),
            ],
        );
    }
    let states = sdk.list_values().unwrap();
    assert_eq!((states[0].up_units, states[0].level), (2, VeryHigh));
    assert_eq!((states[1].down_units, states[1].level), (2, VeryLow));
}

#[test]
fn invalid_links_roll_back_every_operation() {
    use Rejection::{DuplicateLink, EmptyLinks, HardBoundary, MissingValue, TraceOutsideReview};
    let (_dir, sdk) = with_values(0.5, 0.3, Rigidity::HardBoundary);
    let old = record(&sdk, "a", 0);
    apply(&sdk, &[old], vec![]);
    let other = record(&sdk, "b", 1);
    let id = record(&sdk, "a", 1);
    let second = record(&sdk, "a", 2);
    let before = sdk.list_evolution_events().unwrap();
    for (bad, reason) in [
        (operation("missing", &[id], Support), MissingValue),
        (operation("challenge", &[id], Support), HardBoundary),
        (operation("quality", &[], Support), EmptyLinks),
        (operation("quality", &[old], Support), TraceOutsideReview),
        (operation("quality", &[other], Support), TraceOutsideReview),
        (
            operation("quality", &[second, second], Counter),
            DuplicateLink,
        ),
        (operation("quality", &[id], Counter), DuplicateLink),
    ] {
        let proposal = Proposal {
            id: ProposalId::new(),
            base_version: 1,
            reviewed_trace_ids: vec![id, second],
            read_inputs: Vec::new(),
            operations: vec![
                create(ProposedScope::Partner, "test", &[id]),
                operation("quality", &[id], Support),
                bad,
            ],
        };
        assert_eq!(
            sdk.apply_proposal(&proposal).unwrap(),
            ApplyOutcome::Rejected(reason)
        );
        assert_eq!(version(&sdk), 1);
        assert_eq!(sdk.list_beliefs("a").unwrap().len(), 1);
        assert_eq!(count(&sdk), 0);
        assert_eq!(sdk.list_evolution_events().unwrap(), before);
        assert!(
            sdk.list_traces("a").unwrap()[1..]
                .iter()
                .all(|t| t.reviewed_at.is_none())
        );
    }
}

#[test]
fn forgetting_removes_shift_and_retry_cannot_restore_it() {
    let (_dir, sdk) = setup();
    evidence(&sdk, "a", 0..3, Support);
    let proposal = evidence(&sdk, "b", 0..3, Support);
    check(&sdk, 2, 0, High);
    let inputs: Vec<_> = sdk
        .list_traces("b")
        .unwrap()
        .iter()
        .map(|t| t.input_id)
        .collect();
    let cancel = Cancel::new();
    let before = version(&sdk);
    let preview = sdk.forget_preview("b", &inputs, &cancel).unwrap();
    assert_eq!(preview.links, 3);
    assert_eq!(version(&sdk), before);
    let report = sdk.forget_execute("b", &inputs, &cancel).unwrap();
    assert_eq!(report.links, preview.links);
    assert_eq!(version(&sdk), before + 1);
    check(&sdk, 1, 0, Neutral);
    assert_eq!(
        sdk.apply_proposal(&proposal).unwrap(),
        ApplyOutcome::Applied { created: vec![] }
    );
    assert_eq!(version(&sdk), before + 1);
    assert_eq!(count(&sdk), 3);
    check(&sdk, 1, 0, Neutral);
}

#[test]
fn reflection_requires_values_and_accepts_empty_values() {
    let (_dir, sdk) = setup();
    record(&sdk, "a", 0);
    let reply = json!({"beliefs":[{"statement":"test","replaces":null,
        "evidence":[{"message":"m1","stance":"support"}]}],"links":[],"archive":[],
        "values":[{"value":"v1","message":"m1","stance":"support"}]});
    let mut missing = reply.clone();
    missing.as_object_mut().unwrap().remove("values");
    let mut outside = reply.clone();
    outside["values"][0]["message"] = json!("m999");
    let valid = reply.to_string();
    let fake = Fake::new(&[
        &missing.to_string(),
        &valid.replace("v1", "v999"),
        &outside.to_string(),
        &valid,
    ]);
    for _ in 0..3 {
        assert!(matches!(
            fake.run(&sdk).result,
            ReflectionResult::Invalid(_)
        ));
        assert_eq!(version(&sdk), 0);
    }
    assert!(sdk.clear_reflection_failures("a").unwrap());
    assert!(matches!(
        fake.run(&sdk).result,
        ReflectionResult::Applied { .. }
    ));
    assert_eq!(count(&sdk), 1);
    let requests = fake.requests.borrow();
    let schema: Value = serde_json::from_str(requests[0].response_schema).unwrap();
    assert!(
        schema["required"]
            .as_array()
            .unwrap()
            .contains(&json!("values"))
    );
    assert_eq!(
        schema["properties"]["values"]["items"]["required"],
        json!(["value", "message", "stance"])
    );
    let cancel = Cancel::new();
    let inputs = [sdk.list_traces("a").unwrap()[0].input_id];
    assert_eq!(sdk.forget_preview("a", &inputs, &cancel).unwrap().links, 2);
    assert_eq!(sdk.forget_execute("a", &inputs, &cancel).unwrap().links, 2);
    record(&sdk, "a", 1);
    let mut empty = reply;
    empty["values"] = json!([]);

    let fake = Fake::new(&[&empty.to_string(), EMPTY]);
    assert!(matches!(
        fake.run(&sdk).result,
        ReflectionResult::Applied { created, .. } if created.len() == 1
    ));
    record(&sdk, "a", 2);
    assert_eq!(fake.run(&sdk).result, ReflectionResult::NoProposal);
    assert_eq!(count(&sdk), 0);
}

#[test]
fn history_records_links_once() {
    let (dir, sdk) = setup();
    let proposal = evidence(&sdk, "a", 0..3, Support);
    drop(sdk);
    let sdk = Psynive::open(dir.path()).unwrap();
    let events = sdk.list_evolution_events().unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(
        events[0].kind,
        EventKind::Proposal {
            proposal_id: proposal.id,
            reviewed_trace_ids: proposal.reviewed_trace_ids.clone(),
            changes: vec![Change::ValueLinked {
                value_id: "quality".into(),
                links: links(&proposal.reviewed_trace_ids, Support)
            }]
        }
    );
    assert_eq!(
        sdk.apply_proposal(&proposal).unwrap(),
        ApplyOutcome::Applied { created: vec![] }
    );
    assert_eq!(sdk.list_evolution_events().unwrap(), events);
    assert_eq!(count(&sdk), 3);
    assert_eq!(version(&sdk), 1);
}

#[test]
fn one_partner_can_reverse_the_shift() {
    let (_dir, sdk) = setup();
    evidence(&sdk, "a", 0..3, Support);
    evidence(&sdk, "b", 0..3, Support);
    evidence(&sdk, "c", 0..3, Counter);
    check(&sdk, 2, 1, High);
    evidence(&sdk, "b", 3..10, Counter);
    check(&sdk, 1, 3, Low);
}

#[test]
fn hard_boundary_ignores_two_units() {
    for steps in [0, 1, 2] {
        let (_dir, sdk) = with_shift_steps(0.5, 0.3, Rigidity::HardBoundary, steps);
        let ids: Vec<_> = (0..6).map(|day| record(&sdk, "alice", day)).collect();
        let proposal = Proposal {
            id: ProposalId::new(),
            base_version: sdk.state_version().unwrap(),
            operations: vec![operation("challenge", &ids, Support)],
            reviewed_trace_ids: ids,
            read_inputs: Vec::new(),
        };
        assert_eq!(
            sdk.apply_proposal(&proposal).unwrap(),
            ApplyOutcome::Rejected(Rejection::HardBoundary)
        );
        let v = &sdk.list_values().unwrap()[1];
        assert_eq!((v.up_units, v.down_units, v.level), (0, 0, Low));
    }
}
