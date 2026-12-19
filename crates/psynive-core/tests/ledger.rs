use super::*;
use BeliefStatus::{Active, Contested, Hypothesis};
use Operation::CreateBelief;
use ProposedScope::{Global, Partner};
use Stance::{Counter, Support};

const DAY: i64 = 86_400_000;

fn trace(sdk: &Psynive, partner: &str, session: &str, at: i64) -> TraceId {
    sdk.record_utterance(
        &UtteranceInput {
            session_id: session.into(),
            occurred_at: at,
            dedupe_key: None,
            ..utterance(partner)
        },
        &Cancel::new(),
    )
    .unwrap()
    .trace_id
}

fn reject(sdk: &Psynive, ids: &[TraceId], operations: Vec<Operation>, reason: Rejection) {
    let snapshot = || {
        (
            version(sdk),
            sdk.list_evolution_events().unwrap(),
            ["alice", "bob"].map(|p| (sdk.list_beliefs(p).unwrap(), sdk.list_traces(p).unwrap())),
        )
    };
    let before = snapshot();
    let outcome = sdk
        .apply_proposal(&Proposal {
            id: ProposalId::new(),
            base_version: sdk.state_version().unwrap(),
            reviewed_trace_ids: ids.to_vec(),
            read_inputs: Vec::new(),
            operations,
        })
        .unwrap();
    assert_eq!(outcome, ApplyOutcome::Rejected(reason));
    assert_eq!(snapshot(), before, "{reason}");
}

#[test]
fn seed_order_and_atomic_import() {
    let dir = tempdir().unwrap();
    let sdk = Psynive::open(dir.path()).unwrap();
    let seed = Seed {
        beliefs: vec!["Z".into(), "A".into()],
        ..seed()
    };
    sdk.db
        .execute_batch(
            "CREATE TEMP TRIGGER fail_seed BEFORE INSERT ON belief WHEN NEW.statement = 'A'
        BEGIN SELECT RAISE(ABORT, 'interrupted'); END;",
        )
        .unwrap();
    assert!(matches!(sdk.import_seed(&seed), Err(Error::Sqlite(_))));
    assert!(matches!(sdk.seed(), Err(Error::SeedMissing)));
    assert!(sdk.list_beliefs("alice").unwrap().is_empty());
    sdk.db.execute_batch("DROP TRIGGER fail_seed").unwrap();
    sdk.import_seed(&seed).unwrap();
    sdk.import_seed(&seed).unwrap();
    let beliefs = sdk.list_beliefs("alice").unwrap();
    assert_eq!(beliefs.len(), 2);
    for (item, statement) in beliefs.iter().zip(seed.beliefs) {
        assert_eq!(item.statement, statement);
        assert!(item.is_seed && item.created_at > 0);
        assert_eq!(item.scope, BeliefScope::Global);
        assert_eq!(item.status, Active);
        assert_eq!(item.evidence, BeliefEvidence::default());
    }
    assert_eq!(version(&sdk), 0);
}

#[test]
fn support_across_partners_counts_distinct_session_pairs() {
    let (_dir, sdk) = setup();
    let a = trace(&sdk, "alice", "same", 0);
    let b = trace(&sdk, "bob", "same", 1);
    let c = trace(&sdk, "alice", "other", DAY);
    let id = apply(&sdk, &[a], vec![create(Global, "  shared  ", &[a])])[0];
    let read = || sdk.list_beliefs("bob").unwrap().pop().unwrap();
    let belief = read();
    assert_eq!(belief.id, id);
    assert!(!belief.is_seed && belief.created_at > 0);
    assert_eq!(belief.statement, "shared");
    assert_eq!(belief.status, Hypothesis);
    assert_eq!(
        belief.evidence.support,
        EvidenceTotals {
            traces: 1,
            sessions: 1,
            span_hours: 0.0,
            weight: 0.5
        }
    );
    assert_eq!(version(&sdk), 1);
    let traces = sdk.list_traces("alice").unwrap();
    assert!(traces[0].reviewed_at.unwrap() > 0);
    assert!(traces[1].reviewed_at.is_none());
    apply(&sdk, &[b], vec![link(id, &[b], Support)]);
    let review = trace(&sdk, "alice", "review", DAY + 1);
    apply(&sdk, &[review], vec![link(id, &[c], Support)]);
    assert_eq!(read().status, Hypothesis);
    assert_eq!(
        read().evidence.support,
        EvidenceTotals {
            traces: 3,
            sessions: 3,
            span_hours: 24.0,
            weight: 1.5
        }
    );
    assert!(sdk.list_traces("alice").unwrap()[1].reviewed_at.is_none());
    let origins: Vec<bool> = sdk
        .db
        .prepare("SELECT origin FROM belief_trace ORDER BY trace_id")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(origins, [true, false, false]);
}

#[test]
fn short_span_and_repeated_session_remain_hypotheses() {
    let (_dir, sdk) = setup();
    let a = trace(&sdk, "alice", "a", 0);
    let b = trace(&sdk, "alice", "b", 1);
    let c = trace(&sdk, "alice", "c", DAY - 1);
    let d = trace(&sdk, "alice", "a", DAY);
    let ids = apply(
        &sdk,
        &[a, b, c, d],
        vec![
            create(Global, "short", &[a, b, c]),
            create(Partner, "repeated", &[a, b, d]),
        ],
    );
    let beliefs = sdk.list_beliefs("alice").unwrap();
    assert_eq!(ids, [beliefs[1].id, beliefs[2].id]);
    assert_eq!(beliefs[1].status, Hypothesis);
    assert_eq!(beliefs[2].status, Hypothesis);
    assert_eq!(beliefs[2].evidence.support.sessions, 2);
    assert_eq!(beliefs[2].evidence.support.span_hours, 24.0);
    assert!(
        sdk.list_traces("alice")
            .unwrap()
            .iter()
            .all(|t| t.reviewed_at.is_some())
    );
}

#[test]
fn diverse_counters_contest_seed_and_learned_beliefs() {
    let (_dir, sdk) = setup();
    let seed_id = sdk.list_beliefs("alice").unwrap()[0].id;
    let support = [
        trace(&sdk, "alice", "a", 0),
        trace(&sdk, "alice", "b", 1),
        trace(&sdk, "alice", "c", DAY),
    ];
    let id = apply(&sdk, &support, vec![create(Global, "learned", &support)])[0];
    for partner in ["bob", "carol"] {
        let t = super::consolidation::traces(&sdk, partner);
        apply(&sdk, &t, vec![link(id, &t, Support)]);
    }
    let counter = [
        trace(&sdk, "alice", "d", 0),
        trace(&sdk, "alice", "e", 1),
        trace(&sdk, "alice", "e", DAY),
    ];
    let add = |ids: &[TraceId]| {
        apply(
            &sdk,
            ids,
            vec![link(id, ids, Counter), link(seed_id, ids, Counter)],
        );
        sdk.list_beliefs("alice").unwrap()
    };
    for item in add(&counter) {
        assert_eq!(item.status, Active);
        assert_eq!(item.evidence.counter.sessions, 2);
    }
    for item in add(&[trace(&sdk, "alice", "f", DAY)]) {
        assert_eq!(item.status, Contested);
        assert_eq!(
            item.evidence.counter,
            EvidenceTotals {
                traces: 4,
                sessions: 3,
                span_hours: 24.0,
                weight: 2.0
            }
        );
    }
}

#[test]
fn partner_beliefs_restrict_visibility_and_evidence() {
    let (_dir, sdk) = setup();
    let a = trace(&sdk, "alice", "one", 0);
    let b = trace(&sdk, "bob", "one", 0);
    reject(
        &sdk,
        &[a],
        vec![create(Partner, "wrong", &[b])],
        Rejection::WrongPartner,
    );
    let id = apply(&sdk, &[a], vec![create(Partner, "private", &[a])])[0];
    assert_eq!(
        sdk.list_beliefs("alice").unwrap()[1].scope,
        BeliefScope::Partner("alice".into())
    );
    assert_eq!(sdk.list_beliefs("bob").unwrap().len(), 1);
    reject(
        &sdk,
        &[b],
        vec![link(id, &[b], Counter)],
        Rejection::WrongPartner,
    );
}

#[test]
fn empty_operations_review_traces_that_can_later_supply_evidence() {
    let (_dir, sdk) = setup();
    let old = trace(&sdk, "alice", "old", 0);
    assert!(apply(&sdk, &[old], vec![]).is_empty());
    let reviewed_at = sdk.list_traces("alice").unwrap()[0].reviewed_at;
    assert!(reviewed_at.is_some());
    let new = trace(&sdk, "alice", "new", 1);
    let seed_id = sdk.list_beliefs("alice").unwrap()[0].id;
    apply(
        &sdk,
        &[new],
        vec![
            create(Partner, "past", &[old]),
            link(seed_id, &[old], Counter),
        ],
    );
    assert_eq!(
        sdk.list_traces("alice").unwrap()[0].reviewed_at,
        reviewed_at
    );
    let beliefs = sdk.list_beliefs("alice").unwrap();
    assert_eq!(beliefs[0].evidence.counter.traces, 1);
    assert_eq!(beliefs[1].evidence.support.traces, 1);
}

#[test]
fn rejected_reviews_and_operations_preserve_all_state() {
    use Rejection::*;
    let (_dir, sdk) = setup();
    let a = trace(&sdk, "alice", "one", 0);
    let b = trace(&sdk, "bob", "one", 0);
    let old = trace(&sdk, "alice", "one", 1);
    let missing = TraceId(-1);
    let id = apply(&sdk, &[old], vec![create(Global, "existing", &[old])])[0];
    for (ids, reason) in [
        (vec![], EmptyReview),
        (vec![a, a], DuplicateReviewTrace),
        (vec![a, missing], MissingTrace),
        (vec![a, old], AlreadyReviewed),
        (vec![a, b], MixedPartners),
    ] {
        reject(&sdk, &ids, vec![], reason);
    }
    for (op, reason) in [
        (create(Global, "missing", &[missing]), MissingTrace),
        (create(Global, "duplicate", &[a, a]), DuplicateLink),
        (create(Global, " \t\n", &[a]), InvalidStatement),
        (create(Global, &"文".repeat(501), &[a]), InvalidStatement),
        (create(Global, "前\n後", &[a]), InvalidStatement),
        (create(Global, "前\r後", &[a]), InvalidStatement),
        (
            CreateBelief {
                replaces: None,
                scope: Global,
                statement: "counter only".into(),
                links: links(&[a], Counter),
            },
            MissingSupport,
        ),
        (link(id, &[missing], Support), MissingTrace),
        (link(BeliefId(-1), &[a], Support), MissingBelief),
        (link(id, &[], Support), EmptyLinks),
        (link(id, &[old], Counter), DuplicateLink),
        (link(id, &[a, a], Support), DuplicateLink),
    ] {
        reject(&sdk, &[a], vec![op], reason);
    }
    let id = apply(&sdk, &[a], vec![create(Global, "文\n", &[a])])[0];
    assert_eq!(
        sdk.list_beliefs("alice")
            .unwrap()
            .into_iter()
            .find(|belief| belief.id == id)
            .unwrap()
            .statement,
        "文"
    );
}

#[test]
fn later_operations_see_earlier_links_and_roll_back_the_entire_proposal() {
    let (_dir, sdk) = setup();
    let a = trace(&sdk, "alice", "one", 0);
    let id = sdk.list_beliefs("alice").unwrap()[0].id;
    reject(
        &sdk,
        &[a],
        vec![
            create(Partner, "temporary", &[a]),
            link(id, &[a], Support),
            link(id, &[a], Counter),
        ],
        Rejection::DuplicateLink,
    );
    apply(&sdk, &[a], vec![link(id, &[a], Support)]);
}

#[test]
fn missing_seed_prevents_review_without_a_version_increment() {
    let dir = tempdir().unwrap();
    let sdk = Psynive::open(dir.path()).unwrap();
    assert!(matches!(
        sdk.record_utterance(&utterance("alice"), &Cancel::new()),
        Err(Error::SeedMissing)
    ));
    assert!(matches!(sdk.state_version(), Err(Error::SeedMissing)));
    let proposal = Proposal {
        id: ProposalId::new(),
        base_version: 0,
        reviewed_trace_ids: vec![TraceId(1)],
        read_inputs: Vec::new(),
        operations: vec![],
    };
    assert!(matches!(
        sdk.apply_proposal(&proposal),
        Err(Error::SeedMissing)
    ));
    assert!(sdk.list_traces("alice").unwrap().is_empty());
}

#[test]
fn retry_returns_original_created_ids_even_with_different_content() {
    let (_dir, sdk) = setup();
    let a = trace(&sdk, "alice", "one", 1);
    let b = trace(&sdk, "alice", "two", 2);
    let mut proposal = Proposal {
        id: ProposalId::new(),
        base_version: 0,
        reviewed_trace_ids: vec![a],
        read_inputs: Vec::new(),
        operations: vec![
            create(Global, "First", &[a]),
            create(Partner, "Second", &[a]),
        ],
    };
    let snapshot = || {
        (
            sdk.list_beliefs("alice").unwrap(),
            sdk.db
                .query_row("SELECT count(*) FROM belief_trace", [], |r| {
                    r.get::<_, i64>(0)
                })
                .unwrap(),
            sdk.state_version().unwrap(),
            sdk.list_evolution_events().unwrap(),
            sdk.list_traces("alice").unwrap(),
        )
    };
    let outcome = sdk.apply_proposal(&proposal).unwrap();
    let before = snapshot();
    assert_eq!(
        outcome,
        ApplyOutcome::Applied {
            created: vec![before.0[1].id, before.0[2].id]
        }
    );
    assert_eq!(sdk.apply_proposal(&proposal).unwrap(), outcome);
    assert_eq!(snapshot(), before);
    proposal.base_version = 1;
    proposal.reviewed_trace_ids = vec![b];
    proposal.operations = vec![create(Global, "Different", &[b])];
    assert_eq!(sdk.apply_proposal(&proposal).unwrap(), outcome);
    assert_eq!(snapshot(), before);
}

#[test]
fn stale_review_can_be_corrected_and_retried_with_the_same_id() {
    let (_dir, sdk) = setup();
    let a = trace(&sdk, "alice", "one", 1);
    let b = trace(&sdk, "alice", "two", 2);
    let mut proposal = Proposal {
        id: ProposalId::new(),
        base_version: 0,
        reviewed_trace_ids: vec![b],
        read_inputs: Vec::new(),
        operations: vec![],
    };
    apply(&sdk, &[a], vec![]);
    let before = sdk.list_evolution_events().unwrap();
    assert_eq!(
        sdk.apply_proposal(&proposal).unwrap(),
        ApplyOutcome::Rejected(Rejection::StaleVersion {
            expected: 0,
            actual: 1
        })
    );
    assert!(sdk.list_traces("alice").unwrap()[1].reviewed_at.is_none());
    assert_eq!(sdk.state_version().unwrap(), 1);
    assert_eq!(sdk.list_evolution_events().unwrap(), before);
    proposal.base_version = 1;
    assert_eq!(
        sdk.apply_proposal(&proposal).unwrap(),
        ApplyOutcome::Applied { created: vec![] }
    );
    assert_eq!(
        proposal_id(&sdk.list_evolution_events().unwrap()[1]),
        proposal.id
    );
}

#[test]
fn evolution_event_count_includes_proposals_and_forgets() {
    let (_dir, sdk) = setup();
    assert_eq!(sdk.evolution_event_count().unwrap(), 0);
    let t = message(&sdk, 1);
    apply(&sdk, &[t.trace_id], vec![]);
    assert_eq!(sdk.evolution_event_count().unwrap(), 1);
    sdk.forget_execute("alice", &[t.input_id], &Cancel::new())
        .unwrap();
    assert_eq!(sdk.evolution_event_count().unwrap(), 2);
}

#[test]
fn history_preserves_order_without_copying_text() {
    let (dir, sdk) = setup();
    let a = trace(&sdk, "alice", "one", 1);
    let b = trace(&sdk, "alice", "two", 2);
    let c = trace(&sdk, "alice", "three", 3);
    let seed_id = sdk.list_beliefs("alice").unwrap()[0].id;
    apply(&sdk, &[a], vec![]);
    let statement = "I prefer tea to coffee.";
    let proposal = Proposal {
        id: ProposalId::new(),
        base_version: 1,
        reviewed_trace_ids: vec![c, b],
        read_inputs: Vec::new(),
        operations: vec![
            create(Partner, statement, &[b, c]),
            link(seed_id, &[c], Counter),
        ],
    };
    let ApplyOutcome::Applied { created } = sdk.apply_proposal(&proposal).unwrap() else {
        panic!()
    };
    let events = sdk.list_evolution_events().unwrap();
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].state_version, 1);
    assert_eq!(
        events[1],
        EvolutionEvent {
            state_version: 2,
            partner_id: "alice".into(),
            created_at: sdk.list_traces("alice").unwrap()[1].reviewed_at.unwrap(),
            kind: EventKind::Proposal {
                proposal_id: proposal.id,
                reviewed_trace_ids: vec![c, b],
                changes: vec![
                    Change::BeliefCreated {
                        replaces: None,
                        belief_id: created[0],
                        scope: Partner,
                        links: links(&[b, c], Support)
                    },
                    Change::BeliefLinked {
                        belief_id: seed_id,
                        links: links(&[c], Counter)
                    },
                ],
            }
        }
    );
    let json: [String; 2] = sdk
        .db
        .query_row(
            "SELECT reviewed_json, changes_json FROM evolution_event WHERE state_version = 2",
            [],
            |r| Ok([r.get(0)?, r.get(1)?]),
        )
        .unwrap();
    for field in json {
        assert!(!field.contains(statement));
        assert!(!field.contains(utterance("alice").text.trim()));
    }
    drop(sdk);
    let reopened = Psynive::open(dir.path()).unwrap();
    assert_eq!(reopened.state_version().unwrap(), 2);
    assert_eq!(reopened.list_evolution_events().unwrap(), events);
    assert_eq!(
        reopened.apply_proposal(&proposal).unwrap(),
        ApplyOutcome::Applied { created }
    );
}

#[test]
fn empty_review_after_reopening_appends_one_event_at_the_next_version() {
    let (dir, sdk) = setup();
    let a = trace(&sdk, "alice", "one", 1);
    sdk.db
        .execute("UPDATE persona SET state_version = 7", [])
        .unwrap();
    drop(sdk);
    let sdk = Psynive::open(dir.path()).unwrap();
    assert!(sdk.list_evolution_events().unwrap().is_empty());
    apply(&sdk, &[a], vec![]);
    let events = sdk.list_evolution_events().unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(sdk.evolution_event_count().unwrap(), 1);
    let EventKind::Proposal {
        reviewed_trace_ids,
        changes,
        ..
    } = &events[0].kind
    else {
        panic!()
    };
    assert_eq!(reviewed_trace_ids, &[a]);
    assert!(changes.is_empty());
    assert_eq!(events[0].state_version, 8);
    assert_eq!(sdk.state_version().unwrap(), 8);
}

#[test]
fn failed_history_insert_rolls_back_the_whole_review() {
    let (_dir, sdk) = setup();
    let a = trace(&sdk, "alice", "one", 1);
    sdk.db
        .execute_batch(
            "CREATE TEMP TRIGGER fail_history BEFORE INSERT ON evolution_event
        BEGIN SELECT RAISE(ABORT, 'history failed'); END;",
        )
        .unwrap();
    let proposal = Proposal {
        id: ProposalId::new(),
        base_version: 0,
        reviewed_trace_ids: vec![a],
        read_inputs: Vec::new(),
        operations: vec![create(Global, "New", &[a])],
    };
    assert!(matches!(
        sdk.apply_proposal(&proposal),
        Err(Error::Sqlite(_))
    ));
    assert_eq!(sdk.state_version().unwrap(), 0);
    assert!(sdk.list_evolution_events().unwrap().is_empty());
    assert_eq!(sdk.list_beliefs("alice").unwrap().len(), 1);
    assert!(sdk.list_traces("alice").unwrap()[0].reviewed_at.is_none());
}

fn archive(belief_id: BeliefId) -> Operation {
    Operation::ArchiveBelief { belief_id }
}

#[test]
fn archive_checks_ownership_and_retains_global_evidence_in_trace_order() {
    let (_dir, sdk) = setup();
    let seed = sdk.list_beliefs("alice").unwrap()[0].id;
    assert_eq!(sdk.list_belief_traces(seed).unwrap(), Some(vec![]));
    let missing = BeliefId(999);
    assert_eq!(sdk.list_belief_traces(missing).unwrap(), None);
    let a = trace(&sdk, "alice", "one", DAY);
    let b = trace(&sdk, "bob", "two", 1);
    let c = trace(&sdk, "bob", "two", 1);
    let ids = apply(
        &sdk,
        &[a],
        vec![
            create(Partner, "private", &[a]),
            create(Global, "shared", &[a]),
        ],
    );
    let private = ids[0];
    let shared = ids[1];
    for (id, reason) in [
        (missing, Rejection::MissingBelief),
        (private, Rejection::WrongPartner),
        (shared, Rejection::GlobalBelief),
        (seed, Rejection::SeedBelief),
    ] {
        reject(&sdk, &[b], vec![archive(id)], reason);
    }
    let origin = trace(&sdk, "bob", "private", 2);
    let local = apply(&sdk, &[origin], vec![create(Partner, "local", &[origin])])[0];
    let proposal = Proposal {
        id: ProposalId::new(),
        base_version: sdk.state_version().unwrap(),
        reviewed_trace_ids: vec![b, c],
        read_inputs: Vec::new(),
        operations: vec![link(shared, &[c, b], Counter), archive(local)],
    };
    let first = sdk.apply_proposal(&proposal).unwrap();
    assert_eq!(first, ApplyOutcome::Applied { created: vec![] });
    let events = sdk.list_evolution_events().unwrap();
    let EventKind::Proposal { changes, .. } = &events[2].kind else {
        panic!()
    };
    assert_eq!(
        changes.as_slice(),
        [
            Change::BeliefLinked {
                belief_id: shared,
                links: links(&[c, b], Counter)
            },
            Change::BeliefArchived { belief_id: local }
        ]
    );
    assert_eq!(sdk.apply_proposal(&proposal).unwrap(), first);
    assert_eq!(sdk.list_evolution_events().unwrap(), events);
    // Simulate a global archived under the previous policy.
    sdk.db
        .execute(
            "UPDATE belief SET closed = 'archived' WHERE belief_id = ?",
            [shared.0],
        )
        .unwrap();
    let belief = &sdk.list_beliefs("bob").unwrap()[1];
    assert_eq!(belief.id, shared);
    assert_eq!(belief.status, BeliefStatus::Archived);
    assert_eq!(belief.evidence.support.traces, 1);
    assert_eq!(belief.evidence.counter.traces, 2);
    assert_eq!(
        sdk.list_belief_traces(shared).unwrap().unwrap(),
        [
            BeliefTrace {
                trace_id: b,
                stance: Counter,
                origin: false
            },
            BeliefTrace {
                trace_id: c,
                stance: Counter,
                origin: false
            },
            BeliefTrace {
                trace_id: a,
                stance: Support,
                origin: true
            },
        ]
    );
    let d = trace(&sdk, "alice", "three", DAY * 2);
    for op in [archive(shared), link(shared, &[d], Support)] {
        reject(&sdk, &[d], vec![op], Rejection::ClosedBelief);
    }
    let new = apply(&sdk, &[d], vec![create(Global, "shared", &[d])])[0];
    assert_ne!(new, shared);
    assert_eq!(
        sdk.list_belief_traces(new).unwrap().unwrap(),
        [BeliefTrace {
            trace_id: d,
            stance: Support,
            origin: true
        }]
    );
}

#[test]
fn archive_observes_prior_operations_and_rolls_back_on_rejection() {
    let (_dir, sdk) = setup();
    let a = trace(&sdk, "alice", "one", 0);
    let b = trace(&sdk, "alice", "two", 1);
    let c = trace(&sdk, "alice", "three", DAY);
    let id = apply(&sdk, &[a, b], vec![create(Partner, "tea", &[a, b])])[0];
    for (ops, reason) in [
        (
            vec![link(id, &[c], Support), archive(id)],
            Rejection::EstablishedBelief,
        ),
        (
            vec![archive(id), link(id, &[c], Counter)],
            Rejection::ClosedBelief,
        ),
        (vec![archive(id), archive(id)], Rejection::ClosedBelief),
    ] {
        reject(&sdk, &[c], ops, reason);
        assert_eq!(sdk.list_belief_traces(id).unwrap().unwrap().len(), 2);
        assert_eq!(sdk.list_beliefs("alice").unwrap()[1].status, Hypothesis);
    }
    apply(&sdk, &[c], vec![link(id, &[c], Support)]);
    let counters = [("four", DAY), ("five", DAY + 1), ("six", DAY * 2)]
        .map(|(session, at)| trace(&sdk, "alice", session, at));
    reject(
        &sdk,
        &counters,
        vec![archive(id)],
        Rejection::EstablishedBelief,
    );
    apply(&sdk, &counters, vec![link(id, &counters, Counter)]);
    assert_eq!(sdk.list_beliefs("alice").unwrap()[1].status, Contested);
    let d = trace(&sdk, "alice", "seven", DAY * 3);
    reject(&sdk, &[d], vec![archive(id)], Rejection::EstablishedBelief);
}

#[test]
fn wrong_partner_precedes_closed_belief() {
    let (_dir, sdk) = setup();
    let a = trace(&sdk, "alice", "one", 0);
    let id = apply(&sdk, &[a], vec![create(Partner, "tea", &[a])])[0];
    let b = trace(&sdk, "alice", "two", 1);
    apply(&sdk, &[b], vec![archive(id)]);
    let c = trace(&sdk, "bob", "one", 2);
    reject(&sdk, &[c], vec![archive(id)], Rejection::WrongPartner);
}

#[test]
fn invalid_replacements_roll_back_the_entire_proposal() {
    use Rejection::{ClosedBelief, MissingBelief, ReplacesOutOfScope, ReplacesSeed};
    let (_dir, sdk) = setup();
    let seed = sdk.list_beliefs("alice").unwrap()[0].id;
    let a = trace(&sdk, "alice", "a", 0);
    let ids = apply(
        &sdk,
        &[a],
        vec![
            create(Global, "shared", &[a]),
            create(Partner, "private", &[a]),
            create(Partner, "closed", &[a]),
        ],
    );
    let b = trace(&sdk, "bob", "b", 1);
    let other = apply(&sdk, &[b], vec![create(Partner, "other", &[b])])[0];
    let c = trace(&sdk, "alice", "c", 2);
    apply(&sdk, &[c], vec![archive(ids[2])]);
    let pending = [trace(&sdk, "alice", "d", 3)];
    for (scope, target, reason) in [
        (Partner, seed, ReplacesSeed),
        (Partner, ids[0], ReplacesOutOfScope),
        (Global, ids[1], ReplacesOutOfScope),
        (Global, BeliefId(-1), ReplacesOutOfScope),
        (Partner, other, ReplacesOutOfScope),
        (Partner, ids[2], ClosedBelief),
        (Partner, BeliefId(-1), MissingBelief),
    ] {
        reject(
            &sdk,
            &pending,
            vec![
                replacement(Partner, ids[1], &pending),
                replacement(scope, target, &pending),
            ],
            reason,
        );
    }
}

#[test]
fn reopening_preserves_replacements_and_retries() {
    let (dir, sdk) = setup();
    let a = trace(&sdk, "alice", "a", 0);
    let old = apply(&sdk, &[a], vec![create(Partner, "old", &[a])])[0];
    assert_eq!(sdk.list_beliefs("alice").unwrap()[1].replaces, None);
    let b = trace(&sdk, "alice", "b", 1);
    let proposal = Proposal {
        id: ProposalId::new(),
        base_version: sdk.state_version().unwrap(),
        reviewed_trace_ids: vec![b],
        read_inputs: Vec::new(),
        operations: vec![replacement(Partner, old, &[b])],
    };
    let outcome = sdk.apply_proposal(&proposal).unwrap();
    drop(sdk);
    let sdk = Psynive::open(dir.path()).unwrap();
    let beliefs = sdk.list_beliefs("alice").unwrap();
    assert_eq!(beliefs[2].replaces, Some(old));
    assert_eq!(
        outcome,
        ApplyOutcome::Applied {
            created: vec![beliefs[2].id]
        }
    );
    assert_eq!(sdk.apply_proposal(&proposal).unwrap(), outcome);
    assert!(matches!(&sdk.list_evolution_events().unwrap()[1].kind,
        EventKind::Proposal { changes, .. } if matches!(changes.as_slice(), [Change::BeliefCreated { replaces: Some(id), .. }] if *id == old)));
}

#[test]
fn legacy_creation_history_round_trips_without_replaces() {
    let json = serde_json::json!({"BeliefCreated":{"belief_id":7,"scope":"Partner","links":[]}});
    let change: Change = serde_json::from_value(json.clone()).unwrap();
    assert!(matches!(
        change,
        Change::BeliefCreated { replaces: None, .. }
    ));
    assert_eq!(serde_json::to_value(change).unwrap(), json);
}

#[test]
fn proposal_cannot_link_another_partners_belief() {
    let (_dir, sdk) = setup();
    let a = trace(&sdk, "alice", "one", 0);
    let b = trace(&sdk, "bob", "one", 1);
    let other = trace(&sdk, "bob", "two", 2);
    let id = apply(&sdk, &[b], vec![create(Partner, "private", &[b])])[0];
    reject(
        &sdk,
        &[a],
        vec![link(id, &[other], Support)],
        Rejection::WrongPartner,
    );
}

#[test]
fn global_links_require_the_review_partner() {
    let (_dir, sdk) = setup();
    let a = trace(&sdk, "alice", "one", 0);
    let b = trace(&sdk, "bob", "one", 1);
    let other = trace(&sdk, "alice", "two", 2);
    let id = sdk.list_beliefs("alice").unwrap()[0].id;
    reject(
        &sdk,
        &[a],
        vec![create(Global, "shared", &[a, b])],
        Rejection::WrongPartner,
    );
    reject(
        &sdk,
        &[a],
        vec![link(id, &[other, b], Support)],
        Rejection::WrongPartner,
    );
    apply(&sdk, &[a], vec![link(id, &[other], Support)]);
    assert_eq!(
        sdk.list_beliefs("alice").unwrap()[0]
            .evidence
            .support
            .traces,
        1
    );
    assert!(sdk.list_traces("alice").unwrap()[1].reviewed_at.is_none());
}
