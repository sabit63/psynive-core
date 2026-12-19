use super::*;
use ProposedScope::Partner;

fn utterance(sdk: &Psynive, partner: &str, session: &str) -> Trace {
    let occurred_at =
        1_700_000_000_000 + sdk.list_traces(partner).unwrap().len() as i64 * 86_400_000;
    sdk.record_utterance(
        &UtteranceInput {
            partner_id: partner.into(),
            session_id: session.into(),
            text: "紅茶が好きです。".into(),
            occurred_at,
            dedupe_key: None,
        },
        &Cancel::new(),
    )
    .unwrap()
}

#[test]
fn forgetting_host_read_input_removes_created_belief_and_value_evidence() {
    let (_dir, sdk) = super::values::setup();
    let read = utterance(&sdk, "alice", "read");
    let keep_trace = utterance(&sdk, "alice", "keep");
    let reviewed: Vec<_> = (0..3)
        .map(|index| utterance(&sdk, "alice", &format!("reviewed-{index}")))
        .collect();
    let unrelated = apply(
        &sdk,
        &[keep_trace.trace_id],
        vec![create(Partner, "preserved", &[keep_trace.trace_id])],
    )[0];
    let original_value = sdk
        .list_values()
        .unwrap()
        .into_iter()
        .find(|value| value.id == "challenge")
        .unwrap();
    let proposal = Proposal {
        id: ProposalId::new(),
        base_version: sdk.state_version().unwrap(),
        reviewed_trace_ids: reviewed.iter().map(|trace| trace.trace_id).collect(),
        read_inputs: vec![read.input_id],
        operations: vec![
            create(
                Partner,
                "removed",
                &reviewed
                    .iter()
                    .map(|trace| trace.trace_id)
                    .collect::<Vec<_>>(),
            ),
            Operation::LinkValue {
                value_id: "challenge".into(),
                links: links(
                    &reviewed
                        .iter()
                        .map(|trace| trace.trace_id)
                        .collect::<Vec<_>>(),
                    Stance::Support,
                ),
            },
        ],
    };
    let outcome = sdk.apply_proposal(&proposal).unwrap();
    let ApplyOutcome::Applied { created } = outcome else {
        panic!("{outcome:?}")
    };
    let before = sdk
        .list_values()
        .unwrap()
        .into_iter()
        .find(|value| value.id == "challenge")
        .unwrap();
    assert_eq!(before.up_units, original_value.up_units + 1);

    sdk.forget_execute("alice", &[read.input_id], &Cancel::new())
        .unwrap();

    assert!(
        sdk.list_beliefs("alice")
            .unwrap()
            .iter()
            .all(|b| b.id != created[0])
    );
    assert!(
        sdk.list_beliefs("alice")
            .unwrap()
            .iter()
            .any(|b| b.id == unrelated)
    );
    let after = sdk
        .list_values()
        .unwrap()
        .into_iter()
        .find(|value| value.id == "challenge")
        .unwrap();
    assert_eq!(
        (after.up_units, after.level),
        (original_value.up_units, original_value.level)
    );
}

#[test]
fn forgetting_a_read_persona_reply_removes_the_created_belief() {
    let (_dir, sdk) = setup();
    let reviewed = utterance(&sdk, "alice", "reviewed");
    let reply = sdk
        .record_turn(
            &TurnInput {
                partner_id: "alice".into(),
                session_id: "reviewed".into(),
                text: "そうですね。".into(),
                occurred_at: 1_700_000_000_001,
                dedupe_key: None,
            },
            &Cancel::new(),
        )
        .unwrap();
    let proposal = Proposal {
        id: ProposalId::new(),
        base_version: sdk.state_version().unwrap(),
        reviewed_trace_ids: vec![reviewed.trace_id],
        read_inputs: vec![reply],
        operations: vec![create(Partner, "reply sourced", &[reviewed.trace_id])],
    };
    let ApplyOutcome::Applied { created } = sdk.apply_proposal(&proposal).unwrap() else {
        panic!()
    };

    sdk.forget_execute("alice", &[reply], &Cancel::new())
        .unwrap();

    assert!(
        sdk.list_beliefs("alice")
            .unwrap()
            .iter()
            .all(|b| b.id != created[0])
    );
}

#[test]
fn read_input_on_link_belief_does_not_make_it_deletable() {
    let (_dir, sdk) = setup();
    let source = utterance(&sdk, "alice", "source");
    let origin = utterance(&sdk, "alice", "origin");
    let reviewed = utterance(&sdk, "alice", "reviewed");
    let existing = apply(
        &sdk,
        &[origin.trace_id],
        vec![create(Partner, "existing", &[origin.trace_id])],
    )[0];
    let other = utterance(&sdk, "alice", "other");
    apply(
        &sdk,
        &[other.trace_id],
        vec![link(existing, &[other.trace_id], Stance::Support)],
    );
    let before = sdk.list_belief_traces(existing).unwrap().unwrap();
    let proposal = Proposal {
        id: ProposalId::new(),
        base_version: sdk.state_version().unwrap(),
        reviewed_trace_ids: vec![reviewed.trace_id],
        read_inputs: vec![source.input_id],
        operations: vec![link(existing, &[reviewed.trace_id], Stance::Support)],
    };
    assert!(matches!(
        sdk.apply_proposal(&proposal).unwrap(),
        ApplyOutcome::Applied { .. }
    ));

    let report = sdk
        .forget_execute("alice", &[source.input_id], &Cancel::new())
        .unwrap();
    assert_eq!(report.links, 1);
    assert_eq!(sdk.list_belief_traces(existing).unwrap().unwrap(), before);
    let report = sdk
        .forget_execute("alice", &[other.input_id], &Cancel::new())
        .unwrap();
    assert_eq!(report.links, 1);
}

#[test]
fn invalid_read_inputs_reject_without_reviewing_traces_or_advancing_version() {
    let (_dir, sdk) = setup();
    let reviewed = utterance(&sdk, "alice", "reviewed");
    let other_partner = utterance(&sdk, "bob", "other");
    let note = sdk
        .record_note("alice", "note", 1_700_000_000_000, None, &Cancel::new())
        .unwrap();
    let background = sdk
        .record_background(
            &BeliefScope::Partner("alice".into()),
            "reference",
            None,
            None,
            &Cancel::new(),
        )
        .unwrap();
    let forgotten_trace = utterance(&sdk, "alice", "forgotten");
    sdk.forget_execute("alice", &[forgotten_trace.input_id], &Cancel::new())
        .unwrap();
    let orphan = response(&sdk, 2);
    remove_recorded_input(&sdk, orphan);
    let invalid = [
        orphan,
        other_partner.input_id,
        note,
        background,
        forgotten_trace.input_id,
        InputId::from_bytes([u8::MAX; 16]),
    ];

    for input in invalid {
        let before = version(&sdk);
        let proposal = Proposal {
            id: ProposalId::new(),
            base_version: sdk.state_version().unwrap(),
            reviewed_trace_ids: vec![reviewed.trace_id],
            read_inputs: vec![input],
            operations: vec![],
        };
        assert_eq!(
            sdk.apply_proposal(&proposal).unwrap(),
            ApplyOutcome::Rejected(Rejection::MissingReadInput)
        );
        assert_eq!(version(&sdk), before);
        assert_eq!(sdk.list_traces("alice").unwrap()[0].reviewed_at, None);
    }
}

#[test]
fn duplicate_read_inputs_are_recorded_once_and_accepted() {
    let (_dir, sdk) = setup();
    let read = utterance(&sdk, "alice", "read");
    let reviewed = utterance(&sdk, "alice", "reviewed");
    let proposal = Proposal {
        id: ProposalId::new(),
        base_version: sdk.state_version().unwrap(),
        reviewed_trace_ids: vec![reviewed.trace_id],
        read_inputs: vec![read.input_id, read.input_id],
        operations: vec![create(Partner, "once", &[reviewed.trace_id])],
    };
    let ApplyOutcome::Applied { created } = sdk.apply_proposal(&proposal).unwrap() else {
        panic!()
    };
    sdk.forget_execute("alice", &[read.input_id], &Cancel::new())
        .unwrap();
    assert!(
        sdk.list_beliefs("alice")
            .unwrap()
            .iter()
            .all(|b| b.id != created[0])
    );
}

fn link_reads(sdk: &Psynive) -> i64 {
    sdk.db
        .query_row("SELECT count(*) FROM belief_trace_read_input", [], |r| {
            r.get(0)
        })
        .unwrap()
}

fn linked_belief(sdk: &Psynive) -> (BeliefId, Trace, Trace, InputId) {
    let origin = message(sdk, 1);
    let id = apply(
        sdk,
        &[origin.trace_id],
        vec![create(Partner, "existing", &[origin.trace_id])],
    )[0];
    let evidence = message(sdk, 2);
    let reply = response(sdk, 3);
    let proposal = Proposal {
        id: ProposalId::new(),
        base_version: sdk.state_version().unwrap(),
        reviewed_trace_ids: vec![evidence.trace_id],
        read_inputs: vec![origin.input_id, evidence.input_id, reply],
        operations: vec![link(id, &[evidence.trace_id], Stance::Support)],
    };
    assert!(matches!(
        sdk.apply_proposal(&proposal).unwrap(),
        ApplyOutcome::Applied { .. }
    ));
    assert_eq!(link_reads(sdk), 3);
    (id, origin, evidence, reply)
}

#[test]
fn overlapping_link_deletions_count_once() {
    for remove_belief in [false, true] {
        let (_dir, sdk) = setup();
        let (_, origin, evidence, reply) = linked_belief(&sdk);
        let ids = [
            reply,
            if remove_belief {
                origin.input_id
            } else {
                evidence.input_id
            },
        ];
        let cancel = Cancel::new();
        let preview = sdk.forget_preview("alice", &ids, &cancel).unwrap();
        assert_eq!(preview.links, if remove_belief { 2 } else { 1 });
        let report = sdk.forget_execute("alice", &ids, &cancel).unwrap();
        assert_eq!(report.links, preview.links);
        assert_eq!(link_reads(&sdk), 0);
    }
}

#[test]
fn deleting_belief_by_hand_cascades_to_link_reads() {
    let (_dir, sdk) = setup();
    let (belief_id, ..) = linked_belief(&sdk);
    let impact = admin::commit(&sdk, AdminChange::DeleteBelief { belief_id });
    assert_eq!(impact.links, 2);
    assert_eq!(link_reads(&sdk), 0);
}

#[test]
fn same_proposal_links_use_only_belief_reads() {
    let (_dir, sdk) = setup();
    let a = message(&sdk, 1);
    let b = message(&sdk, 2);
    let reply = response(&sdk, 3);
    // The seed owns the first belief in this fresh database.
    let id = BeliefId(2);
    let proposal = Proposal {
        id: ProposalId::new(),
        base_version: sdk.state_version().unwrap(),
        reviewed_trace_ids: vec![a.trace_id, b.trace_id],
        read_inputs: vec![reply],
        operations: vec![
            create(Partner, "new", &[a.trace_id]),
            link(id, &[b.trace_id], Stance::Support),
        ],
    };
    assert_eq!(
        sdk.apply_proposal(&proposal).unwrap(),
        ApplyOutcome::Applied { created: vec![id] }
    );
    assert_eq!(link_reads(&sdk), 0);
    let report = sdk
        .forget_execute("alice", &[reply], &Cancel::new())
        .unwrap();
    assert_eq!((report.beliefs, report.links), (1, 2));
}
