use super::*;
use crate::tests::admin;
use std::collections::HashSet;

fn output(traces: &[TraceId], earlier: usize) -> Value {
    let mut reply: Value = serde_json::from_str(EMPTY).unwrap();
    reply["values"] = traces
        .iter()
        .enumerate()
        .map(|(i, _)| json!({"value":"v1","message":format!("m{}",earlier+i+1),"stance":"support"}))
        .collect();
    reply
}

fn reflect(sdk: &Psynive, traces: &[TraceId]) -> Proposal {
    reflect_after(sdk, traces, 0)
}
fn reflect_after(sdk: &Psynive, traces: &[TraceId], earlier: usize) -> Proposal {
    let reply = output(traces, earlier);
    let run = Fake::new(&[&reply.to_string()]).run(sdk);
    let ReflectionResult::Applied { proposal, .. } = run.result else {
        panic!("unexpected result: {:?}", run.result)
    };
    proposal
}

fn check_reads(sdk: &Psynive, value: &str, trace: TraceId, expected: &[InputId]) {
    let reads = sdk
        .db
        .prepare("SELECT input_id FROM value_read_input WHERE value_id = ? AND trace_id = ?")
        .unwrap()
        .query_map(rusqlite::params![value, trace.0], |r| {
            r.get::<_, InputId>(0)
        })
        .unwrap()
        .collect::<rusqlite::Result<HashSet<_>>>()
        .unwrap();
    assert_eq!(reads, expected.iter().copied().collect::<HashSet<_>>());
}

fn check_empty(sdk: &Psynive) {
    assert_eq!(count(sdk), 0);
    let reads: i64 = sdk
        .db
        .query_row("SELECT count(*) FROM value_read_input", [], |r| r.get(0))
        .unwrap();
    assert_eq!(reads, 0);
}

fn forget(sdk: &Psynive, inputs: &[InputId], links: usize) {
    let c = Cancel::new();
    let preview = sdk.forget_preview("alice", inputs, &c).unwrap();
    assert_eq!(preview.links, links);
    let report = sdk.forget_execute("alice", inputs, &c).unwrap();
    assert_eq!(report.links, links);
    assert_eq!(report.traces, preview.traces.len());
    assert_eq!(report.beliefs, preview.beliefs.len());
    assert_eq!(
        sdk.list_evolution_events().unwrap().last().unwrap().kind,
        EventKind::Forget {
            inputs: preview.inputs as u64,
            traces: report.traces as u64,
            beliefs: report.beliefs as u64,
            links: links as u64,
        }
    );
}

fn reset_quality(sdk: &Psynive) -> usize {
    admin::commit(
        sdk,
        AdminChange::ResetValue {
            value_id: "quality".into(),
        },
    )
    .links
}

#[test]
fn each_link_records_the_full_window() {
    let (_dir, sdk) = setup();
    let prior = message(&sdk, 1);
    apply(&sdk, &[prior.trace_id], vec![]);
    let a = message(&sdk, 2);
    let b = message(&sdk, 3);
    let reply = response(&sdk, 4);
    response(&sdk, 5);
    let ids = [a.trace_id, b.trace_id];
    assert_eq!(reflect(&sdk, &ids).reviewed_trace_ids, ids);
    for trace in ids {
        check_reads(
            &sdk,
            "quality",
            trace,
            &[prior.input_id, a.input_id, b.input_id, reply],
        );
    }
}

#[test]
fn forgetting_reply_restores_seed_level() {
    let (_dir, sdk) = setup();
    evidence(&sdk, "bob", 0..3, Support);
    evidence(&sdk, "alice", 0..2, Support);
    let t = message(&sdk, 2 * 86_400_000);
    let reply = response(&sdk, t.occurred_at + 1);
    reflect_after(&sdk, &[t.trace_id], 2);
    check(&sdk, 2, 0, High);
    let before = sdk.list_traces("alice").unwrap();
    assert!(before.iter().all(|t| t.reviewed_at.is_some()));
    forget(&sdk, &[reply], 1);
    check(&sdk, 1, 0, Neutral);
    assert_eq!(sdk.list_traces("alice").unwrap(), before);
    check_reads(&sdk, "quality", t.trace_id, &[]);
}

#[test]
fn forgetting_prior_message_keeps_reviewed_target() {
    let (_dir, sdk) = setup();
    let a = message(&sdk, 1);
    apply(&sdk, &[a.trace_id], vec![]);
    let b = message(&sdk, 2);
    reflect(&sdk, &[b.trace_id]);
    check_reads(&sdk, "quality", b.trace_id, &[a.input_id, b.input_id]);
    forget(&sdk, &[a.input_id], 1);
    check_empty(&sdk);
    let traces = sdk.list_traces("alice").unwrap();
    assert_eq!(traces.len(), 1);
    assert_eq!(traces[0].trace_id, b.trace_id);
    assert!(traces[0].reviewed_at.is_some());
}

#[test]
fn eleventh_preceding_message_is_outside_window() {
    let (_dir, sdk) = setup();
    let outside = response(&sdk, 0);
    let mut window: Vec<_> = (1..=10).map(|i| response(&sdk, i)).collect();
    let t = message(&sdk, 11);
    window.push(t.input_id);
    reflect(&sdk, &[t.trace_id]);
    forget(&sdk, &[outside], 0);
    assert_eq!(count(&sdk), 1);
    check_reads(&sdk, "quality", t.trace_id, &window);
}

#[test]
fn reset_is_selective_but_forget_removes_both_values() {
    for reset in [true, false] {
        let (_dir, sdk) = setup();
        let t = message(&sdk, 1);
        let reply = response(&sdk, 2);
        let mut out = output(&[t.trace_id], 0);
        out["values"]
            .as_array_mut()
            .unwrap()
            .push(json!({"value":"v2","message":"m1","stance":"counter"}));
        let run = Fake::new(&[&out.to_string()]).run(&sdk);
        assert!(matches!(run.result, ReflectionResult::Applied { .. }));
        for value in ["quality", "challenge"] {
            check_reads(&sdk, value, t.trace_id, &[t.input_id, reply]);
        }
        if reset {
            assert_eq!(reset_quality(&sdk), 1);
            assert_eq!(count(&sdk), 1);
            check_reads(&sdk, "quality", t.trace_id, &[]);
            check_reads(&sdk, "challenge", t.trace_id, &[t.input_id, reply]);
        } else {
            forget(&sdk, &[reply], 2);
            check_empty(&sdk);
        }
    }
}

#[test]
fn forgetting_target_cascades_only_its_trace() {
    let (_dir, sdk) = setup();
    let a = message(&sdk, 1);
    let b = message(&sdk, 2);
    reflect(&sdk, &[a.trace_id]);
    forget(&sdk, &[a.input_id], 1);
    check_empty(&sdk);
    let traces = sdk.list_traces("alice").unwrap();
    assert_eq!(traces.len(), 1);
    assert_eq!(traces[0].trace_id, b.trace_id);
}

#[test]
fn rejected_second_operation_rolls_back_reads() {
    let (_dir, sdk) = setup();
    let t = message(&sdk, 1);
    response(&sdk, 2);
    let mut out = output(&[t.trace_id], 0);
    let duplicate = json!({"value":"v2","message":"m1","stance":"counter"});
    out["values"]
        .as_array_mut()
        .unwrap()
        .extend([duplicate.clone(), duplicate]);
    assert_eq!(
        Fake::new(&[&out.to_string()]).run(&sdk).result,
        ReflectionResult::Rejected(Rejection::DuplicateLink)
    );
    check_empty(&sdk);
    assert_eq!(sdk.list_traces("alice").unwrap(), [t]);
}

#[test]
fn host_link_depends_only_on_target() {
    let (_dir, sdk) = setup();
    let prior = response(&sdk, 1);
    let t = message(&sdk, 2);
    let reply = response(&sdk, 3);
    let ids = [t.trace_id];
    apply(&sdk, &ids, vec![operation("quality", &ids, Support)]);
    check_reads(&sdk, "quality", t.trace_id, &[]);
    forget(&sdk, &[prior, reply], 0);
    assert_eq!(count(&sdk), 1);
    forget(&sdk, &[t.input_id], 1);
    check_empty(&sdk);
}

#[test]
fn forget_counts_distinct_value_links_and_belief_links() {
    let (_dir, sdk) = setup();
    let host = message(&sdk, 1);
    let ids = [host.trace_id];
    apply(
        &sdk,
        &ids,
        vec![
            operation("quality", &ids, Support),
            create(ProposedScope::Partner, "tea", &ids),
        ],
    );
    let a = message(&sdk, 2);
    let b = message(&sdk, 3);
    let reply = response(&sdk, 4);
    reflect(&sdk, &[a.trace_id, b.trace_id]);
    let inputs = [host.input_id, a.input_id, reply, a.input_id];
    let preview = sdk
        .forget_preview("alice", &inputs, &Cancel::new())
        .unwrap();
    assert_eq!(preview.inputs, 3);
    assert_eq!(preview.beliefs.len(), 1);
    assert_eq!(preview.traces, [host.trace_id, a.trace_id]);
    forget(&sdk, &inputs, 4);
    check_empty(&sdk);
}

#[test]
fn reset_counts_links_and_clears_reads() {
    let (_dir, sdk) = setup();
    let ids = [message(&sdk, 1).trace_id, message(&sdk, 2).trace_id];
    response(&sdk, 3);
    reflect(&sdk, &ids);
    assert_eq!(reset_quality(&sdk), 2);
    check_empty(&sdk);
}

#[test]
fn replay_new_proposal_and_retry_cannot_restore_link() {
    let (_dir, sdk) = setup();
    let t = message(&sdk, 1);
    let reply = response(&sdk, 2);
    let proposal = reflect(&sdk, &[t.trace_id]);
    forget(&sdk, &[reply], 1);
    assert_eq!(
        sdk.apply_proposal(&proposal).unwrap(),
        ApplyOutcome::Applied { created: vec![] }
    );
    check_empty(&sdk);
    let new = Proposal {
        id: ProposalId::new(),
        base_version: sdk.state_version().unwrap(),
        ..proposal
    };
    assert_eq!(
        sdk.apply_proposal(&new).unwrap(),
        ApplyOutcome::Rejected(Rejection::AlreadyReviewed)
    );
    assert_eq!(
        sdk.run_reflection_step(&Fake::new(&[]), &Cancel::new())
            .unwrap(),
        None
    );
    check_empty(&sdk);
}

#[test]
fn shared_reply_removes_only_overlapping_windows() {
    let (_dir, sdk) = setup();
    let prior = message(&sdk, 0);
    reflect(&sdk, &[prior.trace_id]);
    let a = message(&sdk, 1);
    let reply = response(&sdk, 2);
    reflect(&sdk, &[a.trace_id]);
    let b = message(&sdk, 3);
    reflect(&sdk, &[b.trace_id]);
    let c = record(&sdk, "alice", 1);
    reflect_after(&sdk, &[c], 3);
    let mut shown: Vec<_> = sdk
        .list_traces("alice")
        .unwrap()
        .iter()
        .map(|t| t.input_id)
        .collect();
    shown.push(reply);
    check_reads(&sdk, "quality", c, &shown);
    forget(&sdk, &[reply], 3);
    assert_eq!(count(&sdk), 1);
    check_reads(&sdk, "quality", prior.trace_id, &[prior.input_id]);
}

#[test]
fn forgetting_during_generation_excludes_reply_on_retry() {
    let (_dir, sdk) = setup();
    let sdk = std::rc::Rc::new(sdk);
    let t = message(&sdk, 1);
    let reply = response(&sdk, 2);
    let out = output(&[t.trace_id], 0).to_string();
    let writer = sdk.clone();
    let mut fake = Fake::new(&[&out]);
    fake.during_generate = Some(Box::new(move || {
        writer
            .forget_execute("alice", &[reply], &Cancel::new())
            .unwrap();
    }));
    assert!(matches!(
        fake.run(&sdk).result,
        ReflectionResult::Rejected(Rejection::StaleVersion { .. })
    ));
    assert!(fake.requests.borrow()[0].input.contains(&turn().text));
    check_empty(&sdk);
    let retry = Fake::new(&[&out]);
    assert!(matches!(
        retry.run(&sdk).result,
        ReflectionResult::Applied { .. }
    ));
    assert!(!retry.requests.borrow()[0].input.contains(&turn().text));
    check_reads(&sdk, "quality", t.trace_id, &[t.input_id]);
}

#[test]
fn interrupted_forget_retries_without_double_counting() {
    let (_dir, mut sdk) = setup();
    let t = message(&sdk, 1);
    let reply = response(&sdk, 2);
    reflect(&sdk, &[t.trace_id]);
    interrupt_after_commit(&mut sdk, "alice", &[reply]);
    check_empty(&sdk);
    let events = sdk.list_evolution_events().unwrap();
    assert_eq!(events.len(), 2);
    assert_eq!(
        events[1].kind,
        EventKind::Forget {
            inputs: 1,
            traces: 0,
            beliefs: 0,
            links: 1
        }
    );
    assert_eq!(sdk.state_version().unwrap(), 2);
    assert_eq!(
        sdk.forget_execute("alice", &[reply], &Cancel::new())
            .unwrap(),
        ForgetReport {
            traces: 0,
            beliefs: 0,
            links: 0,
            memories: 1
        }
    );
    assert_eq!(sdk.state_version().unwrap(), 2);
    assert_eq!(sdk.list_evolution_events().unwrap(), events);
}

#[test]
fn reply_unrecorded_before_reflection_is_excluded_from_value_link() {
    let (_dir, sdk) = setup();
    let t = message(&sdk, 1);
    let reply = response(&sdk, 2);
    remove_recorded_input(&sdk, reply);
    let fake = Fake::new(&[&output(&[t.trace_id], 0).to_string()]);
    let run = fake.run(&sdk);
    let input = &fake.requests.borrow()[0].input;
    assert_eq!(section(input, "conversation").matches("### ").count(), 1);

    let ReflectionResult::Applied { proposal, .. } = run.result else {
        panic!()
    };
    assert_eq!(proposal.read_inputs, [t.input_id]);
    check_reads(&sdk, "quality", t.trace_id, &[t.input_id]);
    forget(&sdk, &[reply], 0);
    assert_eq!(count(&sdk), 1);
}

#[test]
fn reply_unrecorded_after_reflection_still_removes_value_link() {
    let (_dir, mut sdk) = setup();
    let t = message(&sdk, 1);
    let reply = response(&sdk, 2);
    reflect(&sdk, &[t.trace_id]);
    check_reads(&sdk, "quality", t.trace_id, &[t.input_id, reply]);
    remove_recorded_input(&sdk, reply);
    forget(&sdk, &[reply], 1);
    check_empty(&sdk);
    let next = message(&sdk, 3);
    let forgotten = response(&sdk, 4);
    interrupt_after_commit(&mut sdk, "alice", &[forgotten]);
    reflect(&sdk, &[next.trace_id]);
    check_reads(&sdk, "quality", next.trace_id, &[t.input_id, next.input_id]);
}
