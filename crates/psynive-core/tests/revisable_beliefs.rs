use super::consolidation::{pair, step, traces};
use super::context::context;
use super::reflection::{EMPTY, Fake};
use super::*;

const RULE: &str = "先に候補を見せる";

fn persona() -> (tempfile::TempDir, Psynive, BeliefId, BeliefId) {
    let dir = tempdir().unwrap();
    let sdk = Psynive::open(dir.path()).unwrap();
    sdk.import_seed(&Seed {
        revisable_beliefs: vec![RULE.into()],
        ..seed()
    })
    .unwrap();
    let beliefs = sdk.list_beliefs("alice").unwrap();
    (dir, sdk, beliefs[0].id, beliefs[1].id)
}

#[test]
fn initial_backing_needs_no_evidence_and_only_fixed_seeds_survive_zero_budget() {
    let (_dir, sdk, fixed, rule) = persona();
    let beliefs = sdk.list_beliefs("alice").unwrap();
    assert_eq!(beliefs.len(), 2);
    assert!(
        beliefs
            .iter()
            .all(|b| b.is_seed && b.scope == BeliefScope::Global)
    );
    assert!(!beliefs[0].revisable);
    assert!(beliefs[1].revisable);
    assert_eq!(beliefs[1].statement, RULE);
    assert_eq!(beliefs[1].status, BeliefStatus::Active);
    assert_eq!(beliefs[1].evidence, BeliefEvidence::default());
    let ctx = context(&sdk, "alice", "");
    assert_eq!(
        ctx.beliefs.iter().map(|b| b.id).collect::<Vec<_>>(),
        [fixed, rule]
    );
    assert!(
        ctx.beliefs
            .iter()
            .all(|b| b.is_seed && !b.contested && b.said.is_empty())
    );
    assert!(ctx.withheld.is_empty());
    let ctx = sdk
        .prepare_turn_context(
            &TurnContextInput {
                partner_id: "alice".into(),
                session_id: "now".into(),
                query: String::new(),
                belief_budget: Some(0),
                min_similarity: None,
                preferred_directory: None,
                lexical_filter: None,
            },
            None,
            &Cancel::new(),
        )
        .unwrap();
    assert_eq!(ctx.beliefs.len(), 1);
    assert_eq!(ctx.beliefs[0].id, fixed);
    assert_eq!(ctx.omitted, [rule]);
    assert!(ctx.withheld.is_empty());
}

#[test]
fn a_seed_without_support_time_yields_budget_to_a_supported_belief() {
    let (_dir, sdk, fixed, rule) = persona();
    let learned = consolidation::source(&sdk, "alice");
    let full = context(&sdk, "alice", "");
    let budget = full
        .beliefs
        .iter()
        .filter(|b| b.id != rule)
        .map(|b| {
            b.statement.chars().count()
                + b.said.iter().map(|m| m.text.chars().count()).sum::<usize>()
        })
        .sum();
    let ctx = sdk
        .prepare_turn_context(
            &TurnContextInput {
                partner_id: "alice".into(),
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
        .unwrap();
    assert_eq!(ctx.omitted, [rule]);
    assert_eq!(
        ctx.beliefs.iter().map(|b| b.id).collect::<Vec<_>>(),
        [fixed, learned]
    );
}

// The third and sixth sessions reach exactly 24 and 48 hours respectively.
fn counter(sdk: &Psynive, fixed: BeliefId, rule: BeliefId, hours: [i64; 3]) {
    let ids = hours.map(|hour| {
        sdk.record_utterance(
            &UtteranceInput {
                session_id: format!("s{hour}"),
                occurred_at: hour * 3_600_000,
                dedupe_key: None,
                ..utterance("alice")
            },
            &Cancel::new(),
        )
        .unwrap()
        .trace_id
    });
    apply(
        sdk,
        &ids,
        vec![
            link(fixed, &ids, Stance::Counter),
            link(rule, &ids, Stance::Counter),
        ],
    );
}

fn withheld(sdk: &Psynive, partner: &str, fixed: BeliefId, rule: BeliefId) {
    let ctx = context(sdk, partner, "");
    assert_eq!(ctx.withheld, [rule]);
    assert_eq!(ctx.beliefs.len(), 1);
    let b = &ctx.beliefs[0];
    assert_eq!(b.id, fixed);
    assert!(b.is_seed && !b.contested && b.said.is_empty());
}

fn visible(sdk: &Psynive, partner: &str, rule: BeliefId, contested: bool) -> Vec<Message> {
    let ctx = context(sdk, partner, "");
    assert!(ctx.withheld.is_empty());
    let b = ctx.beliefs.into_iter().find(|b| b.id == rule).unwrap();
    assert!(b.is_seed);
    assert_eq!(b.statement, RULE);
    assert_eq!(b.contested, contested);
    b.said
}

#[test]
fn opposition_withholds_locally_then_globally_until_forgotten() {
    let (_dir, sdk, fixed, rule) = persona();
    counter(&sdk, fixed, rule, [0, 12, 24]);
    assert_eq!(
        sdk.list_beliefs("alice").unwrap()[1].status,
        BeliefStatus::Contested
    );
    withheld(&sdk, "alice", fixed, rule);
    assert!(visible(&sdk, "bob", rule, true).is_empty());

    counter(&sdk, fixed, rule, [32, 40, 48]);
    for p in ["alice", "bob"] {
        withheld(&sdk, p, fixed, rule);
    }
    let inputs: Vec<_> = sdk
        .list_traces("alice")
        .unwrap()
        .iter()
        .map(|t| t.input_id)
        .collect();
    sdk.forget_execute("alice", &inputs, &Cancel::new())
        .unwrap();
    for p in ["alice", "bob"] {
        assert!(visible(&sdk, p, rule, false).is_empty());
        assert_eq!(sdk.list_beliefs(p).unwrap()[1].status, BeliefStatus::Active);
    }
}

#[test]
fn another_partners_support_restores_global_visibility_and_only_their_own_messages() {
    let (_dir, sdk, fixed, rule) = persona();
    counter(&sdk, fixed, rule, [0, 12, 24]);
    counter(&sdk, fixed, rule, [32, 40, 48]);
    let ids = traces(&sdk, "bob");
    apply(&sdk, &ids, vec![link(rule, &ids, Stance::Support)]);
    withheld(&sdk, "alice", fixed, rule);
    let evidence = sdk.list_traces("bob").unwrap();
    super::context::fill_earlier(&sdk, "bob", 300_000_000);
    let said = visible(&sdk, "bob", rule, true);
    assert_eq!(
        said.iter().map(|m| m.input_id).collect::<Vec<_>>(),
        evidence.iter().map(|t| t.input_id).collect::<Vec<_>>()
    );
    assert!(visible(&sdk, "carol", rule, true).is_empty());
}

#[test]
fn withheld_seed_remains_visible_to_both_generators() {
    let (_dir, sdk, fixed, rule) = persona();
    counter(&sdk, fixed, rule, [0, 12, 24]);
    counter(&sdk, fixed, rule, [32, 40, 48]);
    pair(&sdk);
    let fake = Fake::new(&[r#"{"create":[]}"#]);
    assert_eq!(step(&sdk, &fake), Some(ConsolidationResult::NoProposal));
    let input = &fake.requests.borrow()[0].input;
    assert_eq!(section(input, "seeds"), blocks(&["Be kind."]));
    assert_eq!(section(input, "rules"), blocks(&[RULE]));
    assert!(!section(input, "candidates").contains(RULE));

    traces(&sdk, "carol");
    let fake = Fake::new(&[EMPTY]);
    assert_eq!(fake.run(&sdk).result, ReflectionResult::NoProposal);
    let input = &fake.requests.borrow()[0].input;
    assert!(input.contains(&format!("- kind: `seed`\n\n```text\n{RULE}\n```")));
}

#[test]
fn revisable_seed_cannot_be_deleted_replaced_or_archived() {
    let (_dir, sdk, _, rule) = persona();
    let ids = traces(&sdk, "alice");
    let base_version = sdk.state_version().unwrap();
    assert_eq!(
        sdk.apply_admin_change(&AdminChange::DeleteBelief { belief_id: rule }, base_version)
            .unwrap(),
        AdminOutcome::Rejected(AdminRejection::SeedBelief)
    );
    for (op, reason) in [
        (
            replacement(ProposedScope::Partner, rule, &ids),
            Rejection::ReplacesSeed,
        ),
        (
            Operation::ArchiveBelief { belief_id: rule },
            Rejection::SeedBelief,
        ),
    ] {
        assert_eq!(
            sdk.apply_proposal(&Proposal {
                id: ProposalId::new(),
                base_version,
                reviewed_trace_ids: ids.to_vec(),
                read_inputs: Vec::new(),
                operations: vec![op],
            })
            .unwrap(),
            ApplyOutcome::Rejected(reason)
        );
    }
}

#[test]
fn reopening_preserves_fixed_seed_and_revisable_constraint() {
    let (dir, sdk) = setup();
    drop(sdk);
    let sdk = Psynive::open(dir.path()).unwrap();
    assert!(sdk.list_model_calls().unwrap().is_empty());
    let old = seed();
    assert!(old.revisable_beliefs.is_empty());
    assert_eq!(sdk.seed().unwrap(), old);
    sdk.import_seed(&old).unwrap();
    let beliefs = sdk.list_beliefs("alice").unwrap();
    assert_eq!(beliefs.len(), 1);
    assert!(beliefs[0].is_seed && !beliefs[0].revisable);
    assert!(
        sdk.db
            .execute(
                "INSERT INTO belief(statement, is_seed, revisable) VALUES ('invalid', 0, 1)",
                []
            )
            .is_err()
    );
}
