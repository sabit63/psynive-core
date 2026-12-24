use super::*;
use ProposedScope::{Global, Partner};

fn record(sdk: &Psynive, partner: &str) -> Trace {
    sdk.record_utterance(
        &UtteranceInput {
            dedupe_key: None,
            ..utterance(partner)
        },
        &Cancel::new(),
    )
    .unwrap()
}

fn memory_cleaned(sdk: &Psynive, id: InputId) -> bool {
    sdk.db
        .query_row(
            "SELECT memory_cleaned FROM forgotten_input WHERE input_id = ?",
            [id],
            |row| row.get(0),
        )
        .unwrap()
}

pub(super) fn remove_original(sdk: &Psynive, trace: &Trace) {
    let scope = sdk.scope(&trace.partner_id).unwrap().unwrap();
    assert_eq!(
        sdk.memory
            .forget(scope, &[trace.input_id], &Cancel::new())
            .unwrap(),
        [trace.input_id]
    );
}

pub(super) fn absent(sdk: &Psynive, id: BeliefId) {
    assert!(
        sdk.list_beliefs("alice")
            .unwrap()
            .iter()
            .all(|b| b.id != id)
    );
    assert_eq!(sdk.list_belief_traces(id).unwrap(), None);
}

fn proposal(trace: &Trace) -> Proposal {
    Proposal {
        id: ProposalId::new(),
        base_version: 0,
        reviewed_trace_ids: vec![trace.trace_id],
        read_inputs: Vec::new(),
        operations: vec![create(Partner, "original", &[trace.trace_id])],
    }
}

#[test]
fn forget_removes_origins_and_preserves_other_state() {
    let (_dir, sdk) = setup();
    let c = Cancel::new();
    let a = record(&sdk, "alice");
    let b = record(&sdk, "alice");
    let seed = sdk.list_beliefs("alice").unwrap()[0].id;
    let keep = apply(
        &sdk,
        &[a.trace_id],
        vec![create(Partner, "keep", &[a.trace_id])],
    )[0];
    let ids = [b.trace_id];
    let remove = apply(
        &sdk,
        &ids,
        vec![
            create(Partner, "remove", &ids),
            link(keep, &ids, Stance::Support),
            link(seed, &ids, Stance::Counter),
        ],
    )[0];
    let history = sdk.list_evolution_events().unwrap();
    let inputs = [b.input_id, b.input_id];
    let preview = sdk.forget_preview("alice", &inputs, &c).unwrap();
    assert_eq!(preview.inputs, 1);
    assert_eq!(preview.traces, ids);
    assert_eq!(preview.beliefs, [remove]);
    assert_eq!(preview.links, 3);
    assert!(sdk.list_belief_traces(remove).unwrap().is_some());
    assert_eq!(
        sdk.memory_context(&b.partner_id, b.input_id, 0, 0, &c)
            .unwrap()
            .remove(0)
            .text,
        utterance("alice").text
    );
    assert_eq!(
        sdk.forget_execute("alice", &inputs, &c).unwrap(),
        ForgetReport {
            traces: 1,
            beliefs: 1,
            links: 3,
            memories: 1
        }
    );
    assert!(memory_cleaned(&sdk, b.input_id));
    assert!(matches!(
        sdk.memory_context(&b.partner_id, b.input_id, 0, 0, &c),
        Err(Error::UtteranceMissing)
    ));
    let remaining = sdk.list_traces("alice").unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].trace_id, a.trace_id);
    absent(&sdk, remove);
    let beliefs = sdk.list_beliefs("alice").unwrap();
    assert_eq!(beliefs.len(), 2);
    assert_eq!(beliefs[0].id, seed);
    assert!(sdk.list_belief_traces(seed).unwrap().unwrap().is_empty());
    assert_eq!(beliefs[1].id, keep);
    assert_eq!(beliefs[1].statement, "keep");
    assert_eq!(sdk.list_belief_traces(keep).unwrap().unwrap().len(), 1);
    assert_eq!(sdk.state_version().unwrap(), 3);
    let events = sdk.list_evolution_events().unwrap();
    assert_eq!(events.len(), 3);
    assert_eq!(events[..2], history);
    assert_eq!(events[2].state_version, 3);
    assert_eq!(events[2].partner_id, "alice");
    assert_eq!(
        events[2].kind,
        EventKind::Forget {
            inputs: 1,
            traces: 1,
            beliefs: 1,
            links: 3
        }
    );
}

#[test]
fn archived_origin_is_deleted() {
    let (_dir, sdk) = setup();
    let a = record(&sdk, "alice");
    let b = record(&sdk, "alice");
    let id = apply(
        &sdk,
        &[a.trace_id],
        vec![create(Partner, "closed", &[a.trace_id])],
    )[0];
    apply(
        &sdk,
        &[b.trace_id],
        vec![Operation::ArchiveBelief { belief_id: id }],
    );
    assert_eq!(
        sdk.list_beliefs("alice").unwrap()[1].status,
        BeliefStatus::Archived
    );
    sdk.forget_execute("alice", &[a.input_id], &Cancel::new())
        .unwrap();
    absent(&sdk, id);
}

#[test]
fn global_origin_removes_links_across_partners() {
    let (_dir, sdk) = setup();
    let c = Cancel::new();
    let a = record(&sdk, "alice");
    let b = record(&sdk, "bob");
    let id = apply(
        &sdk,
        &[a.trace_id],
        vec![create(Global, "shared", &[a.trace_id])],
    )[0];
    apply(
        &sdk,
        &[b.trace_id],
        vec![link(id, &[b.trace_id], Stance::Support)],
    );
    assert_eq!(
        sdk.forget_execute("alice", &[a.input_id], &c).unwrap(),
        ForgetReport {
            traces: 1,
            beliefs: 1,
            links: 2,
            memories: 1
        }
    );
    absent(&sdk, id);
    assert_eq!(sdk.list_traces("bob").unwrap()[0].trace_id, b.trace_id);
    assert_eq!(
        sdk.memory_context(&b.partner_id, b.input_id, 0, 0, &c)
            .unwrap()
            .remove(0)
            .text,
        utterance("bob").text
    );
}

#[test]
fn invalid_batch_is_atomic() {
    let (_dir, sdk) = setup();
    let c = Cancel::new();
    for p in ["alice", "bob"] {
        assert!(matches!(
            sdk.forget_execute(p, &[], &c),
            Err(Error::UnknownPartner)
        ));
    }
    let save = |p| sdk.record_utterance(&utterance(p), &c).unwrap();
    let a = save("alice");
    let b = save("bob");
    for bad in [b.input_id, InputId::from_bytes([0; 16])] {
        let ids = [a.input_id, bad];
        assert!(matches!(
            sdk.forget_preview("alice", &ids, &c),
            Err(Error::UnknownInput)
        ));
        assert!(matches!(
            sdk.forget_execute("alice", &ids, &c),
            Err(Error::UnknownInput)
        ));
    }
    assert_eq!(
        sdk.forget_execute("alice", &[], &c).unwrap(),
        ForgetReport {
            traces: 0,
            beliefs: 0,
            links: 0,
            memories: 0
        }
    );
    assert_eq!(save("alice"), a);
    assert_eq!(save("bob"), b);
    assert_eq!(sdk.state_version().unwrap(), 0);
    assert!(sdk.list_evolution_events().unwrap().is_empty());
}

#[test]
fn replay_keeps_deleted_ids_without_reuse() {
    let (_dir, sdk) = setup();
    let a = record(&sdk, "alice");
    let p = proposal(&a);
    let outcome = sdk.apply_proposal(&p).unwrap();
    let ApplyOutcome::Applied { ref created } = outcome else {
        panic!()
    };
    sdk.forget_execute("alice", &[a.input_id], &Cancel::new())
        .unwrap();
    let b = record(&sdk, "alice");
    let next = apply(
        &sdk,
        &[b.trace_id],
        vec![create(Partner, "new", &[b.trace_id])],
    )[0];
    assert!(b.trace_id.0 > a.trace_id.0 && next.0 > created[0].0);
    assert_eq!(sdk.apply_proposal(&p).unwrap(), outcome);
    absent(&sdk, created[0]);
}

#[test]
fn reply_only_advances_version_once() {
    let (_dir, sdk) = setup();
    let c = Cancel::new();
    let id = sdk.record_turn(&turn(), &c).unwrap();
    let scope = sdk.scope("alice").unwrap().unwrap();
    let owner = || {
        sdk.db
            .query_row(
                "SELECT owner FROM recorded_input WHERE input_id = ?",
                [id],
                |r| r.get::<_, String>(0),
            )
            .optional()
            .unwrap()
    };
    assert_eq!(owner().as_deref(), Some("persona"));
    assert_eq!(
        sdk.forget_execute("alice", &[id], &c).unwrap(),
        ForgetReport {
            traces: 0,
            beliefs: 0,
            links: 0,
            memories: 1
        }
    );
    assert_eq!(owner(), None);
    assert!(sdk.memory.get(scope, id, &c).unwrap().is_none());
    let events = sdk.list_evolution_events().unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].state_version, 1);
    assert_eq!(
        events[0].kind,
        EventKind::Forget {
            inputs: 1,
            traces: 0,
            beliefs: 0,
            links: 0
        }
    );
    sdk.forget_execute("alice", &[id], &c).unwrap();
    assert_eq!(sdk.state_version().unwrap(), 1);
    assert_eq!(sdk.list_evolution_events().unwrap(), events);
}

#[test]
fn legacy_forget_defaults_to_zero_inputs() {
    let (_dir, sdk) = setup();
    let t = record(&sdk, "alice");
    sdk.forget_execute("alice", &[t.input_id], &Cancel::new())
        .unwrap();
    sdk.db
        .execute(
            "UPDATE evolution_event SET forget_json=json_remove(forget_json,'$.inputs')",
            [],
        )
        .unwrap();
    assert_eq!(
        sdk.list_evolution_events().unwrap()[0].kind,
        EventKind::Forget {
            inputs: 0,
            traces: 1,
            beliefs: 0,
            links: 0
        }
    );
}

#[test]
fn interrupted_forget_blocks_registration_and_retries_once() {
    let (_dir, mut sdk) = setup();
    let c = Cancel::new();
    let u = utterance("alice");
    let a = sdk.record_utterance(&u, &c).unwrap();
    let reply = TurnInput {
        dedupe_key: Some("reply".into()),
        ..turn()
    };
    let ids = [a.input_id, sdk.record_turn(&reply, &c).unwrap()];
    interrupt_after_commit(&mut sdk, "alice", &ids);
    let scope = sdk.scope("alice").unwrap().unwrap();
    assert_eq!(
        sdk.memory.get(scope, a.input_id, &c).unwrap().unwrap().body,
        u.text
    );
    assert!(matches!(
        sdk.memory_context(&a.partner_id, a.input_id, 0, 0, &c),
        Err(Error::UtteranceMissing)
    ));
    assert!(sdk.list_traces("alice").unwrap().is_empty());
    assert!(matches!(
        sdk.record_utterance(&u, &c),
        Err(Error::Forgotten)
    ));
    assert!(matches!(sdk.record_turn(&reply, &c), Err(Error::Forgotten)));
    let events = sdk.list_evolution_events().unwrap();
    assert_eq!(events.len(), 1);
    for memories in [2, 0] {
        assert_eq!(
            sdk.forget_execute("alice", &ids, &c).unwrap(),
            ForgetReport {
                traces: 0,
                beliefs: 0,
                links: 0,
                memories
            }
        );
        assert_eq!(sdk.state_version().unwrap(), 1);
        assert_eq!(sdk.list_evolution_events().unwrap(), events);
    }
    assert!(matches!(
        sdk.memory_context(&a.partner_id, a.input_id, 0, 0, &c),
        Err(Error::UtteranceMissing)
    ));
    assert_ne!(sdk.record_utterance(&u, &c).unwrap().input_id, a.input_id);
    assert_ne!(sdk.record_turn(&reply, &c).unwrap(), ids[1]);
}

#[test]
fn pending_forget_invalidates_proposal_and_recomputes_preview() {
    let (_dir, sdk) = setup();
    let c = Cancel::new();
    let a = record(&sdk, "alice");
    let b = record(&sdk, "alice");
    let mut p = proposal(&b);
    sdk.forget_execute("alice", &[a.input_id], &c).unwrap();
    assert_eq!(
        sdk.apply_proposal(&p).unwrap(),
        ApplyOutcome::Rejected(Rejection::StaleVersion {
            expected: 0,
            actual: 1
        })
    );
    let ids = [b.input_id];
    assert!(
        sdk.forget_preview("alice", &ids, &c)
            .unwrap()
            .beliefs
            .is_empty()
    );
    p.base_version = 1;
    let ApplyOutcome::Applied { created } = sdk.apply_proposal(&p).unwrap() else {
        panic!()
    };
    assert_eq!(sdk.forget_execute("alice", &ids, &c).unwrap().beliefs, 1);
    absent(&sdk, created[0]);
}

#[test]
fn orphan_requires_original_in_mapped_scope() {
    let (_dir, sdk) = setup();
    let c = Cancel::new();
    let a = record(&sdk, "alice");
    let b = record(&sdk, "bob");
    sdk.db
        .execute(
            "DELETE FROM recorded_input WHERE input_id = ?",
            [b.input_id],
        )
        .unwrap();
    sdk.db
        .execute(
            "DELETE FROM experience_trace WHERE input_id = ?",
            [b.input_id],
        )
        .unwrap();
    assert!(matches!(
        sdk.forget_execute("alice", &[b.input_id], &c),
        Err(Error::UnknownInput)
    ));
    assert_eq!(
        sdk.forget_execute("bob", &[b.input_id], &c)
            .unwrap()
            .memories,
        1
    );
    assert_eq!(sdk.state_version().unwrap(), 1);
    sdk.db
        .execute(
            "UPDATE partner SET scope_id = zeroblob(16) WHERE partner_id = 'alice'",
            [],
        )
        .unwrap();
    assert!(matches!(
        sdk.forget_execute("alice", &[a.input_id], &c),
        Err(Error::Memory(memnive_core::Error::UnknownScope))
    ));
    assert_eq!(sdk.list_traces("alice").unwrap(), [a]);
    assert_eq!(sdk.state_version().unwrap(), 1);
}

#[test]
fn missing_reviewed_utterance_rejects_proposal_atomically() {
    let (_dir, sdk) = setup();
    let trace = record(&sdk, "alice");
    let proposal = proposal(&trace);
    remove_original(&sdk, &trace);

    assert_eq!(
        sdk.apply_proposal(&proposal).unwrap(),
        ApplyOutcome::Rejected(Rejection::MissingUtterance)
    );
    assert_eq!(sdk.state_version().unwrap(), 0);
    assert!(sdk.list_evolution_events().unwrap().is_empty());
    assert_eq!(sdk.list_beliefs("alice").unwrap().len(), 1);
    assert_eq!(sdk.list_traces("alice").unwrap()[0].reviewed_at, None);
}

#[test]
fn missing_link_only_utterance_rejects_proposal_atomically() {
    let (_dir, sdk) = setup();
    let reviewed = record(&sdk, "alice");
    let linked = record(&sdk, "alice");
    let seed = sdk.list_beliefs("alice").unwrap()[0].id;
    let proposal = Proposal {
        id: ProposalId::new(),
        base_version: 0,
        reviewed_trace_ids: vec![reviewed.trace_id],
        read_inputs: Vec::new(),
        operations: vec![link(seed, &[linked.trace_id], Stance::Support)],
    };
    remove_original(&sdk, &linked);

    assert_eq!(
        sdk.apply_proposal(&proposal).unwrap(),
        ApplyOutcome::Rejected(Rejection::MissingUtterance)
    );
    assert_eq!(sdk.state_version().unwrap(), 0);
    assert!(sdk.list_evolution_events().unwrap().is_empty());
    assert_eq!(sdk.list_belief_traces(seed).unwrap().unwrap().len(), 0);
    assert!(
        sdk.list_traces("alice")
            .unwrap()
            .iter()
            .all(|t| t.reviewed_at.is_none())
    );
}

#[test]
fn applied_proposal_retry_skips_missing_utterance_check() {
    let (_dir, sdk) = setup();
    let trace = record(&sdk, "alice");
    let proposal = proposal(&trace);
    let applied = sdk.apply_proposal(&proposal).unwrap();
    remove_original(&sdk, &trace);

    assert_eq!(sdk.apply_proposal(&proposal).unwrap(), applied);
}

fn candidates() -> ForgetCandidateInput {
    ForgetCandidateInput {
        partner_id: "alice".into(),
        ..Default::default()
    }
}

#[test]
fn candidates_filter_partner_words_and_time_and_keep_missing_provenance() {
    let (_dir, mut sdk) = setup();
    let c = Cancel::new();
    let mut query = candidates();
    assert_eq!(
        sdk.find_forget_candidates(&query, &c).unwrap(),
        ForgetCandidates::default()
    );
    let first = message(&sdk, 10);
    let reply = response(&sdk, 20);
    let note = sdk
        .record_note("alice", "blue ocean", 30, None, &c)
        .unwrap();
    let older = sdk.record_note("alice", "blue sky", 5, None, &c).unwrap();
    sdk.record_note("bob", "blue ocean", 40, None, &c).unwrap();
    record(&sdk, "bob");
    let hidden = message(&sdk, 50);
    interrupt_after_commit(&mut sdk, "alice", &[hidden.input_id]);
    remove_recorded_input(&sdk, reply);
    let page = sdk.find_forget_candidates(&query, &c).unwrap();
    assert_eq!(
        page.items
            .iter()
            .map(|item| (item.input_id, item.kind, item.at, item.recorded))
            .collect::<Vec<_>>(),
        [
            (note, CandidateKind::Note, 30, true),
            (reply, CandidateKind::Reply, 20, false),
            (first.input_id, CandidateKind::Utterance, 10, true),
            (older, CandidateKind::Note, 5, true),
        ]
    );
    assert_eq!(page.items[0].excerpt, "blue ocean");
    query.words = Some("ocean blue".into());
    assert_eq!(
        sdk.find_forget_candidates(&query, &c).unwrap().items,
        page.items[..1]
    );
    query.words = None;
    query.from = Some(10);
    query.to = Some(30);
    assert_eq!(
        sdk.find_forget_candidates(&query, &c).unwrap().items,
        page.items[1..3]
    );
}

#[test]
fn candidate_cursor_preserves_snapshot_and_rejects_changed_filters() {
    let (_dir, sdk) = setup();
    let c = Cancel::new();
    let mut ids: Vec<_> = (0..45).map(|_| response(&sdk, 10)).collect();
    ids.reverse();
    record(&sdk, "bob");
    let mut query = candidates();
    let first = sdk.find_forget_candidates(&query, &c).unwrap();
    assert_eq!(first.items.len(), 20);
    query.cursor = Some(first.next_cursor.unwrap());
    for changed in [
        ForgetCandidateInput {
            partner_id: "bob".into(),
            ..query.clone()
        },
        ForgetCandidateInput {
            partner_id: "unknown".into(),
            ..query.clone()
        },
        ForgetCandidateInput {
            words: Some("hello".into()),
            ..query.clone()
        },
        ForgetCandidateInput {
            from: Some(1),
            ..query.clone()
        },
    ] {
        assert!(matches!(
            sdk.find_forget_candidates(&changed, &c),
            Err(Error::Invalid("cursor"))
        ));
    }
    response(&sdk, 3);
    let mut items = first.items;
    while query.cursor.is_some() {
        let page = sdk.find_forget_candidates(&query, &c).unwrap();
        items.extend(page.items);
        query.cursor = page.next_cursor;
    }
    assert_eq!(
        items.iter().map(|item| item.input_id).collect::<Vec<_>>(),
        ids
    );
}

#[test]
fn candidates_skip_fully_forgotten_pages() {
    let (_dir, mut sdk) = setup();
    let c = Cancel::new();
    let keep = response(&sdk, 1);
    let ids: Vec<_> = (2..42).map(|at| response(&sdk, at)).collect();
    interrupt_after_commit(&mut sdk, "alice", &ids);
    let page = sdk.find_forget_candidates(&candidates(), &c).unwrap();
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].input_id, keep);
    assert!(page.next_cursor.is_none());
}

#[test]
fn checked_forget_rejects_new_readers_without_deleting() {
    let (_dir, sdk) = setup();
    let c = Cancel::new();
    let read = message(&sdk, 1);
    let evidence = message(&sdk, 2);
    let ids = [read.input_id];
    let preview = sdk.forget_preview("alice", &ids, &c).unwrap();
    let mut change = proposal(&evidence);
    change.read_inputs = ids.to_vec();
    assert!(matches!(
        sdk.apply_proposal(&change).unwrap(),
        ApplyOutcome::Applied { .. }
    ));
    let before = version(&sdk);
    let current = sdk.forget_preview("alice", &ids, &c).unwrap();
    assert_eq!(current.beliefs.len(), 1);
    assert!(matches!(
        sdk.forget_execute_checked("alice", &ids, &preview.check, &c),
        Err(Error::ForgetChanged)
    ));
    assert_eq!(version(&sdk), before);
    assert_eq!(
        sdk.memory_context(&read.partner_id, read.input_id, 0, 0, &c)
            .unwrap()
            .remove(0)
            .text,
        utterance("alice").text
    );
    assert_eq!(sdk.forget_preview("alice", &ids, &c).unwrap(), current);
}

#[test]
fn checked_forget_detects_replaced_evidence_at_equal_counts() {
    let (_dir, sdk) = setup();
    let c = Cancel::new();
    let origin = message(&sdk, 1);
    let other = message(&sdk, 2);
    let replacement = message(&sdk, 3);
    let belief = apply(
        &sdk,
        &[origin.trace_id],
        vec![create(Partner, "thought", &[origin.trace_id])],
    )[0];
    apply(
        &sdk,
        &[other.trace_id],
        vec![link(belief, &[other.trace_id], Stance::Support)],
    );
    let ids = [origin.input_id];
    let preview = sdk.forget_preview("alice", &ids, &c).unwrap();
    assert_eq!(
        sdk.db
            .execute(
                "UPDATE belief_trace SET trace_id = ? WHERE belief_id = ? AND trace_id = ?",
                rusqlite::params![replacement.trace_id.0, belief.0, other.trace_id.0]
            )
            .unwrap(),
        1
    );
    let current = sdk.forget_preview("alice", &ids, &c).unwrap();
    assert_ne!(preview.check.digest(), current.check.digest());
    assert_eq!(preview.links, current.links);
    assert_eq!(preview.beliefs, current.beliefs);
    assert_eq!(preview.traces, current.traces);
    assert!(matches!(
        sdk.forget_execute_checked("alice", &ids, &preview.check, &c),
        Err(Error::ForgetChanged)
    ));
}

#[test]
fn checked_forget_accepts_reordered_and_repeated_ids() {
    let (_dir, sdk) = setup();
    let c = Cancel::new();
    let a = message(&sdk, 1).input_id;
    let b = message(&sdk, 2).input_id;
    let note = sdk.record_note("alice", "note", 3, None, &c).unwrap();
    let preview = sdk.forget_preview("alice", &[b, note, a, b], &c).unwrap();
    let reordered = sdk.forget_preview("alice", &[a, b, note], &c).unwrap();
    assert_eq!(preview.check.digest(), reordered.check.digest());
    let subset = sdk.forget_preview("alice", &[a, b], &c).unwrap();
    assert_ne!(preview.check.digest(), subset.check.digest());
    let report = sdk
        .forget_execute_checked("alice", &[a, b, note], &preview.check, &c)
        .unwrap();
    assert_eq!(
        report,
        ForgetReport {
            traces: 2,
            beliefs: 0,
            links: 0,
            memories: 3
        }
    );
    assert!(
        sdk.find_forget_candidates(&candidates(), &c)
            .unwrap()
            .items
            .is_empty()
    );
}

#[test]
fn finish_forgetting_cleans_both_scopes_once_without_history() {
    let (_dir, mut sdk) = setup();
    let c = Cancel::new();
    let id = message(&sdk, 1).input_id;
    let note = sdk.record_note("alice", "note", 2, None, &c).unwrap();
    interrupt_after_commit(&mut sdk, "alice", &[id, note]);
    let before = version(&sdk);
    let history = sdk.list_evolution_events().unwrap();
    assert_eq!(sdk.finish_forgetting("bob", &c).unwrap(), 0);
    assert_eq!(sdk.finish_forgetting("alice", &c).unwrap(), 2);
    assert_eq!(sdk.finish_forgetting("alice", &c).unwrap(), 0);
    for (scope, input) in [
        (sdk.scope("alice").unwrap(), id),
        (sdk.notes_scope("alice", false, &c).unwrap(), note),
    ] {
        assert!(sdk.memory.get(scope.unwrap(), input, &c).unwrap().is_none());
    }
    assert_eq!(version(&sdk), before);
    assert_eq!(sdk.list_evolution_events().unwrap(), history);
}

#[test]
fn finish_forgetting_marks_only_the_partner_inputs_it_deleted() {
    let (_dir, mut sdk) = setup();
    let c = Cancel::new();
    let alice = record(&sdk, "alice").input_id;
    let bob = record(&sdk, "bob").input_id;
    interrupt_after_commit(&mut sdk, "alice", &[alice]);
    interrupt_after_commit(&mut sdk, "bob", &[bob]);
    assert!(!memory_cleaned(&sdk, alice));
    assert!(!memory_cleaned(&sdk, bob));

    assert_eq!(sdk.finish_forgetting("alice", &c).unwrap(), 1);
    assert!(memory_cleaned(&sdk, alice));
    assert!(!memory_cleaned(&sdk, bob));
    let scope = sdk.scope("bob").unwrap().unwrap();
    assert!(sdk.memory.get(scope, bob, &c).unwrap().is_some());
    assert_eq!(sdk.finish_forgetting("bob", &c).unwrap(), 1);
    assert!(memory_cleaned(&sdk, bob));
    assert!(sdk.memory.get(scope, bob, &c).unwrap().is_none());
}

#[test]
fn opening_legacy_v1_preserves_pending_forgetting() {
    let (dir, mut sdk) = setup();
    let id = record(&sdk, "alice").input_id;
    interrupt_after_commit(&mut sdk, "alice", &[id]);
    sdk.db
        .execute_batch(
            "DROP INDEX forgotten_input_uncleaned;
             ALTER TABLE forgotten_input DROP COLUMN memory_cleaned;",
        )
        .unwrap();
    drop(sdk);

    let sdk = Psynive::open(dir.path()).unwrap();
    assert_eq!(
        sdk.db
            .pragma_query_value(None, "user_version", |row| row.get::<_, i32>(0))
            .unwrap(),
        1
    );
    assert!(
        sdk.db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_index_list('forgotten_input')
                 WHERE name = 'forgotten_input_uncleaned')",
                [],
                |row| row.get::<_, bool>(0),
            )
            .unwrap()
    );
    assert!(!memory_cleaned(&sdk, id));
    assert_eq!(sdk.finish_forgetting("alice", &Cancel::new()).unwrap(), 1);
    assert!(memory_cleaned(&sdk, id));
}

#[test]
fn finish_all_forgetting_cleans_partner_and_notes_only_scopes() {
    let (_dir, mut sdk) = setup();
    let c = Cancel::new();
    let alice_input = message(&sdk, 1).input_id;
    let alice_kept = message(&sdk, 2).input_id;
    let already_deleted = message(&sdk, 3);
    let bob_note = sdk.record_note("bob", "note", 3, None, &c).unwrap();
    let bob_kept = sdk.record_note("bob", "kept", 4, None, &c).unwrap();
    let background = sdk
        .record_background(&BeliefScope::Global, "background", None, None, &c)
        .unwrap();
    interrupt_after_commit(&mut sdk, "alice", &[alice_input, already_deleted.input_id]);
    remove_original(&sdk, &already_deleted);
    interrupt_after_commit(&mut sdk, "bob", &[bob_note]);

    let alice_scope = sdk.scope("alice").unwrap().unwrap();
    assert!(sdk.scope("bob").unwrap().is_none());
    let bob_notes_scope = sdk.notes_scope("bob", false, &c).unwrap().unwrap();
    let background_name = crate::background_name(&BeliefScope::Global).unwrap();
    let background_scope = sdk
        .named_scope(&background_name, false, &c)
        .unwrap()
        .unwrap();
    let present = |scope, id| sdk.memory.get(scope, id, &c).unwrap().is_some();
    assert_eq!(sdk.finish_all_forgetting(&c).unwrap(), 2);
    for id in [alice_input, bob_note, already_deleted.input_id] {
        assert!(memory_cleaned(&sdk, id));
    }
    assert!(!present(alice_scope, alice_input));
    assert!(!present(bob_notes_scope, bob_note));
    assert!(present(alice_scope, alice_kept));
    assert!(present(bob_notes_scope, bob_kept));
    assert!(present(background_scope, background));
    assert_eq!(sdk.finish_all_forgetting(&c).unwrap(), 0);
}

#[test]
fn note_retry_after_interrupted_forget_returns_forgotten() {
    let (_dir, mut sdk) = setup();
    let c = Cancel::new();
    let save = |sdk: &Psynive| sdk.record_note("alice", "tea", 1, Some("note-1"), &c);
    let id = save(&sdk).unwrap();
    assert_eq!(save(&sdk).unwrap(), id);
    interrupt_after_commit(&mut sdk, "alice", &[id]);
    assert!(matches!(save(&sdk), Err(Error::Forgotten)));
    assert!(sdk.list_notes("alice", &c).unwrap().is_empty());
}

#[test]
fn list_notes_matches_context_in_save_order_after_interruption() {
    let (_dir, mut sdk) = setup();
    let c = Cancel::new();
    assert!(sdk.list_notes("alice", &c).unwrap().is_empty());
    let first = sdk.record_note("alice", "first", 30, None, &c).unwrap();
    let gone = sdk.record_note("alice", "gone", 20, None, &c).unwrap();
    let last = sdk.record_note("alice", "last", 10, None, &c).unwrap();
    interrupt_after_commit(&mut sdk, "alice", &[gone]);
    let notes = sdk.list_notes("alice", &c).unwrap();
    assert_eq!(
        notes.iter().map(|note| note.input_id).collect::<Vec<_>>(),
        [first, last]
    );
    assert_eq!(notes, super::context::context(&sdk, "alice", "").notes);
}

#[test]
fn forget_execute_for_other_partner_does_not_mark_uncleaned_original_cleaned() {
    let (_dir, mut sdk) = setup();
    let c = Cancel::new();
    let _alice = record(&sdk, "alice").input_id;
    let bob = record(&sdk, "bob").input_id;
    interrupt_after_commit(&mut sdk, "bob", &[bob]);
    assert!(!memory_cleaned(&sdk, bob));

    let report = sdk.forget_execute("alice", &[bob], &c).unwrap();
    assert_eq!(report.memories, 0);
    assert!(!memory_cleaned(&sdk, bob));
    assert_eq!(sdk.finish_forgetting("bob", &c).unwrap(), 1);
    assert!(memory_cleaned(&sdk, bob));
    let bob_scope = sdk.scope("bob").unwrap().unwrap();
    assert!(sdk.memory.get(bob_scope, bob, &c).unwrap().is_none());
}

#[test]
fn finish_forgetting_retires_already_absent_tombstones_across_scopes() {
    let (_dir, sdk) = setup();
    let c = Cancel::new();
    let alice = record(&sdk, "alice").input_id;
    let _bob = record(&sdk, "bob").input_id;
    sdk.forget_execute("alice", &[alice], &c).unwrap();
    // Simulate a legacy v1 migrated tombstone whose original was already deleted.
    sdk.db
        .execute(
            "UPDATE forgotten_input SET memory_cleaned = 0 WHERE input_id = ?",
            [alice],
        )
        .unwrap();
    assert!(!memory_cleaned(&sdk, alice));

    assert_eq!(sdk.finish_forgetting("alice", &c).unwrap(), 0);
    assert!(memory_cleaned(&sdk, alice));
}

#[test]
fn opening_legacy_v1_renames_recorded_input_speaker_to_owner() {
    let (dir, sdk) = setup();
    let c = Cancel::new();
    let utterance = record(&sdk, "alice").input_id;
    let reply = sdk.record_turn(&turn(), &c).unwrap();
    sdk.db
        .execute_batch("ALTER TABLE recorded_input RENAME COLUMN owner TO speaker;")
        .unwrap();
    drop(sdk);

    let sdk = Psynive::open(dir.path()).unwrap();
    assert!(
        sdk.db
            .column_exists(None, "recorded_input", "owner")
            .unwrap()
    );
    assert!(
        !sdk.db
            .column_exists(None, "recorded_input", "speaker")
            .unwrap()
    );
    assert_eq!(
        sdk.conversation_source("alice", utterance).unwrap(),
        Some(crate::MemorySource::Utterance)
    );
    assert_eq!(
        sdk.conversation_source("alice", reply).unwrap(),
        Some(crate::MemorySource::Reply)
    );
}

#[test]
fn only_newly_forgotten_conversation_inputs_clear_a_rejection() {
    use super::reflection::{EMPTY, Fake};
    let (_dir, sdk) = setup();
    let c = Cancel::new();
    let trace = record(&sdk, "alice");
    let reply = sdk.record_turn(&turn(), &c).unwrap();
    let note = sdk.record_note("alice", "note", 1, None, &c).unwrap();
    let reject = || {
        let fake = Fake::new(&[EMPTY]);
        fake.replies
            .borrow_mut()
            .push_front(Err(ApiError::new(ApiErrorKind::HttpStatus(400))));
        let run = sdk.run_reflection_step(&fake, &c).unwrap().unwrap();
        assert_eq!(run.result, ReflectionResult::InputRejected(400));
    };
    let forget = |id| {
        sdk.forget_execute("alice", &[id], &c).unwrap();
        sdk.reflection_status().unwrap().input_rejected.len()
    };
    reject();
    assert_eq!(forget(note), 1);
    assert_eq!(forget(reply), 0);
    reject();
    assert_eq!(forget(reply), 1);
    assert_eq!(forget(trace.input_id), 0);
}
