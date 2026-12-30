use super::*;
use crate::tests::{admin, consolidation, context::check_visible, forget::absent};

fn reflect(sdk: &Psynive, trace: &Trace) -> BeliefId {
    let run = Fake::new(&[&proposal("m1")]).run(sdk);
    assert_eq!(run.targets.first(), Some(&trace.trace_id));
    let ReflectionResult::Applied { created, .. } = run.result else {
        panic!()
    };
    created[0]
}

fn forget(sdk: &Psynive, input: InputId, beliefs: &[BeliefId], links: usize) {
    let c = Cancel::new();
    let preview = sdk.forget_preview("alice", &[input], &c).unwrap();
    assert_eq!(preview.beliefs, beliefs);
    assert_eq!(preview.links, links);
    let report = sdk.forget_execute("alice", &[input], &c).unwrap();
    assert_eq!(report.beliefs, beliefs.len());
    assert_eq!(report.links, links);
    assert_eq!(report.traces, preview.traces.len());
    for &id in beliefs {
        absent(sdk, id);
    }
}

#[test]
fn forgetting_reply_removes_belief_in_one_event() {
    let (_dir, sdk) = setup();
    let t = message(&sdk, 1);
    let reply = response(&sdk, 2);
    let id = reflect(&sdk, &t);
    let before = sdk.state_version().unwrap();
    forget(&sdk, reply, &[id], 1);
    assert_eq!(sdk.state_version().unwrap(), before + 1);
    let events = sdk.list_evolution_events().unwrap();
    assert_eq!(events.len(), 2);
    assert_eq!(
        events[1].kind,
        EventKind::Forget {
            inputs: 1,
            traces: 0,
            beliefs: 1,
            links: 1
        }
    );
}

fn check_reads(sdk: &Psynive, id: BeliefId, expected: &[InputId]) {
    let inputs = sdk
        .db
        .prepare("SELECT input_id FROM belief_read_input WHERE belief_id = ?")
        .unwrap()
        .query_map([id.0], |r| r.get::<_, InputId>(0))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(inputs.len(), expected.len());
    assert!(expected.iter().all(|input| inputs.contains(input)));
}

#[test]
fn input_limit_drops_leading_context_and_records_only_shown_inputs() {
    let (_cal_dir, cal) = setup();
    message(&cal, 0);
    Fake::new(&[EMPTY]).run(&cal);
    for at in 1..=3 {
        message(&cal, at);
    }
    let full = Fake::new(&[EMPTY]);
    full.run(&cal);
    let mut request = full.requests.borrow()[0].clone();
    assert_eq!(
        section(&request.input, "conversation")
            .matches("### ")
            .count(),
        4
    );
    request.input = one_target(&request.input);

    request.target_utterances = 1;
    let limit = request.instructions.len() + request.input.len() + request.response_schema.len();

    let (_dir, sdk) = setup();
    let prior = message(&sdk, 0);
    Fake::new(&[EMPTY]).run(&sdk);
    let target = message(&sdk, 1);
    let following = message(&sdk, 2);
    message(&sdk, 3);
    let mut fake = Fake::new(&[&proposal("m1")]);
    fake.limit = limit as u32;
    let run = fake.run(&sdk);
    assert_eq!(run.targets, [target.trace_id]);
    assert_eq!(fake.requests.borrow()[0].input, request.input);

    let ReflectionResult::Applied { created, .. } = run.result else {
        panic!()
    };
    check_reads(&sdk, created[0], &[target.input_id, following.input_id]);
    assert_ne!(prior.input_id, target.input_id);
}

#[test]
fn prior_non_target_and_one_following_reply_are_recorded() {
    let (_dir, sdk) = setup();
    let prior = message(&sdk, 1);
    apply(&sdk, &[prior.trace_id], vec![]);
    let t = message(&sdk, 2);
    let next = response(&sdk, 3);
    response(&sdk, 4);
    let fake = Fake::new(&[&proposal("m1")]);
    let run = fake.run(&sdk);
    assert_eq!(run.targets, [t.trace_id]);
    let input = &fake.requests.borrow()[0].input;
    assert_eq!(section(input, "conversation").matches("### ").count(), 3);

    let ReflectionResult::Applied { created, .. } = run.result else {
        panic!()
    };
    check_reads(&sdk, created[0], &[prior.input_id, t.input_id, next]);
    forget(&sdk, prior.input_id, &created, 1);
}

#[test]
fn forgetting_shown_earlier_input_removes_the_created_belief() {
    let (_dir, sdk) = setup();
    record(&sdk, "alice", "one", 1);
    Fake::new(&[EMPTY]).run(&sdk);
    record(&sdk, "alice", "two", 86_400_000);
    Fake::new(&[EMPTY]).run(&sdk);
    record(&sdk, "alice", "three", 172_800_000);
    let traces = sdk.list_traces("alice").unwrap();
    let reply = json!({"beliefs":[{"statement":"Recurring","replaces":null,"evidence":[
        {"message":"m1","stance":"support"},
        {"message":"m2","stance":"support"},
        {"message":"m3","stance":"support"}
    ]}],"values":[],"archive":[],"links":[]})
    .to_string();
    let ReflectionResult::Applied { created, .. } = Fake::new(&[&reply]).run(&sdk).result else {
        panic!()
    };
    check_reads(
        &sdk,
        created[0],
        &[traces[0].input_id, traces[1].input_id, traces[2].input_id],
    );
    forget(&sdk, traces[0].input_id, &created, 3);
}

#[test]
fn earlier_is_removed_before_hypotheses_to_fit_input_limit() {
    let (_dir, sdk) = setup();
    record(&sdk, "alice", "one", 1);
    let prior = Fake::new(&[&proposal("m1")]).run(&sdk);
    let ReflectionResult::Applied { created, .. } = prior.result else {
        panic!()
    };
    record(&sdk, "alice", "two", 2);
    let baseline = Fake::new(&[EMPTY]);
    baseline.run(&sdk);
    let baseline = &baseline.requests.borrow()[0];
    let required = baseline.size() - section(&baseline.input, "earlier").len();

    record(&sdk, "alice", "three", 3);
    let mut fake = Fake::new(&[&proposal("m1")]);
    fake.limit = required as u32;
    assert!(matches!(
        fake.run(&sdk).result,
        ReflectionResult::Applied { .. }
    ));
    let input = &fake.requests.borrow()[0].input;
    assert_eq!(section(input, "earlier").matches("### m").count(), 0);
    assert_eq!(section(input, "beliefs").matches("### b").count(), 2);

    assert!(
        sdk.list_beliefs("alice")
            .unwrap()
            .iter()
            .any(|belief| belief.id == created[0])
    );
}

#[test]
fn eleventh_preceding_message_is_outside_window() {
    let (_dir, sdk) = setup();
    let outside = response(&sdk, 0);
    for i in 1..=10 {
        response(&sdk, i);
    }
    let id = reflect(&sdk, &message(&sdk, 11));
    forget(&sdk, outside, &[], 0);
    assert!(sdk.list_belief_traces(id).unwrap().is_some());
}

#[test]
fn shared_window_only_cascades_on_input_forget() {
    for case in 0..=3 {
        let (_dir, sdk) = setup();
        let a = message(&sdk, 1);
        let b = message(&sdk, 2);
        let inputs = [a.input_id, b.input_id, response(&sdk, 3)];
        let mut reply: Value = serde_json::from_str(EMPTY).unwrap();
        reply["beliefs"] = json!([create("m1"), create("m2")]);
        let run = Fake::new(&[&reply.to_string()]).run(&sdk);
        let ReflectionResult::Applied { created, .. } = run.result else {
            panic!()
        };
        assert_eq!(created.len(), 2);
        if let Some(&input) = inputs.get(case) {
            forget(&sdk, input, &created, 2);
        } else {
            let impact = admin::commit(
                &sdk,
                AdminChange::DeleteBelief {
                    belief_id: created[0],
                },
            );
            assert_eq!(impact.beliefs, [created[0]]);
            assert_eq!(impact.links, 1);
            absent(&sdk, created[0]);
            check_reads(&sdk, created[0], &[]);
            check_reads(&sdk, created[1], &inputs);
            assert!(sdk.list_belief_traces(created[1]).unwrap().is_some());
        }
    }
}

fn establish(sdk: &Psynive, id: BeliefId) {
    let ids = consolidation::traces(sdk, "alice");
    apply(sdk, &ids, vec![link(id, &ids, Stance::Support)]);
}

#[test]
fn unused_candidate_removes_only_the_merge_that_saw_it_as_a_candidate() {
    let (_dir, sdk) = setup();
    let t = message(&sdk, 0);
    let reply = response(&sdk, 1);
    let id = reflect(&sdk, &t);
    establish(&sdk, id);
    let [a, b] = ["bob", "carol"].map(|p| consolidation::source(&sdk, p));
    let first = consolidation::merge(&sdk, &[a, b]);
    // Only the first merge sees the unused candidate.
    let counter = [consolidation::traces(&sdk, "alice")[2]];
    apply(&sdk, &counter, vec![link(id, &counter, Stance::Counter)]);
    let [d, e] = ["dan", "erin"].map(|p| consolidation::source(&sdk, p));
    let fake = Fake::new(&[&consolidation::reply(&sdk, &[d, e])]);
    let Some(ConsolidationResult::Applied { created }) = consolidation::step(&sdk, &fake) else {
        panic!()
    };
    let input = &fake.requests.borrow()[0].input;
    assert_eq!(section(input, "rules").matches("```text").count(), 1);
    assert_eq!(section(input, "candidates").matches("### b").count(), 2);

    forget(&sdk, reply, &[id, first], 5);
    assert_eq!(sdk.belief_sources(created[0]).unwrap(), [d, e]);
    for source in [a, b, d, e] {
        assert_eq!(sdk.list_belief_traces(source).unwrap().unwrap().len(), 3);
    }
}

fn support(sdk: &Psynive, message: &str) {
    let mut reply: Value = serde_json::from_str(EMPTY).unwrap();
    reply["links"] = json!([{"belief":"b2","message":message,"stance":"support"}]);
    let run = Fake::new(&[&reply.to_string()]).run(sdk);
    assert!(matches!(run.result, ReflectionResult::Applied { .. }));
}

#[test]
fn later_link_does_not_extend_creation_window() {
    let (_dir, sdk) = setup();
    let id = reflect(&sdk, &message(&sdk, 1));
    let t = message(&sdk, 2);
    let reply = response(&sdk, 3);
    support(&sdk, "m1");
    let before = sdk.list_belief_traces(id).unwrap().unwrap();
    assert_eq!(before.len(), 2);
    forget(&sdk, reply, &[], 1);
    assert_eq!(sdk.list_belief_traces(id).unwrap().unwrap(), before[..1]);
    forget(&sdk, t.input_id, &[], 0);
    assert_eq!(sdk.list_belief_traces(id).unwrap().unwrap().len(), 1);
}

#[test]
fn forgetting_reply_undoes_support_and_counter_from_only_that_reflection() {
    let (_dir, sdk) = setup();
    let [a, b, c] = consolidation::traces(&sdk, "alice");
    let id = apply(
        &sdk,
        &[a],
        vec![super::super::create(
            ProposedScope::Partner,
            "existing",
            &[a],
        )],
    )[0];
    apply(&sdk, &[b, c], vec![link(id, &[b], Stance::Support)]);
    let before = sdk.list_belief_traces(id).unwrap().unwrap();
    message(&sdk, 3 * 86_400_000);
    message(&sdk, 3 * 86_400_000 + 1);
    let reply = response(&sdk, 3 * 86_400_000 + 2);
    let mut output: Value = serde_json::from_str(EMPTY).unwrap();
    output["links"] = json!([
        {"belief":"b2","message":"m4","stance":"support"},
        {"belief":"b2","message":"m5","stance":"counter"}
    ]);
    let run = Fake::new(&[&output.to_string()]).run(&sdk);
    assert!(matches!(run.result, ReflectionResult::Applied { .. }));
    let status = || {
        sdk.list_beliefs("alice")
            .unwrap()
            .into_iter()
            .find(|b| b.id == id)
            .unwrap()
            .status
    };
    assert_eq!(status(), BeliefStatus::Active);
    forget(&sdk, reply, &[], 2);
    assert_eq!(status(), BeliefStatus::Hypothesis);
    assert_eq!(sdk.list_belief_traces(id).unwrap().unwrap(), before);
}

#[test]
fn interrupted_link_forget_retries_without_double_counting() {
    let (_dir, mut sdk) = setup();
    let id = reflect(&sdk, &message(&sdk, 1));
    message(&sdk, 2);
    let reply = response(&sdk, 3);
    support(&sdk, "m1");
    interrupt_after_commit(&mut sdk, "alice", &[reply]);
    let events = sdk.list_evolution_events().unwrap();
    assert!(matches!(
        events.last().unwrap().kind,
        EventKind::Forget { links: 1, .. }
    ));
    assert_eq!(sdk.list_belief_traces(id).unwrap().unwrap().len(), 1);
    let report = sdk
        .forget_execute("alice", &[reply], &Cancel::new())
        .unwrap();
    assert_eq!((report.links, report.memories), (0, 1));
    assert_eq!(sdk.list_evolution_events().unwrap(), events);
}

#[test]
fn later_evidence_already_read_at_creation_removes_belief() {
    let (_dir, sdk) = setup();
    let traces: Vec<_> = (1..=21).map(|at| message(&sdk, at)).collect();
    let id = reflect(&sdk, &traces[0]);
    support(&sdk, "m1");
    forget(&sdk, traces[20].input_id, &[id], 2);
}

#[test]
fn host_proposal_has_no_read_inputs() {
    let (_dir, sdk) = setup();
    let t = message(&sdk, 1);
    let reply = response(&sdk, 2);
    let ids = [t.trace_id];
    let id = apply(
        &sdk,
        &ids,
        vec![crate::tests::create(ProposedScope::Partner, "tea", &ids)],
    )[0];
    check_reads(&sdk, id, &[]);
    forget(&sdk, reply, &[], 0);
    assert!(sdk.list_belief_traces(id).unwrap().is_some());
}

#[test]
fn replay_never_rewrites_read_inputs() {
    let (_dir, sdk) = setup();
    let t = message(&sdk, 1);
    let reply = response(&sdk, 2);
    let ReflectionResult::Applied { proposal, created } =
        Fake::new(&[&proposal("m1")]).run(&sdk).result
    else {
        panic!()
    };
    let id = created[0];
    let expected = ApplyOutcome::Applied { created };
    assert_eq!(sdk.apply_proposal(&proposal).unwrap(), expected);
    check_reads(&sdk, id, &[t.input_id, reply]);
    forget(&sdk, reply, &[id], 1);
    assert_eq!(sdk.apply_proposal(&proposal).unwrap(), expected);
    check_reads(&sdk, id, &[]);
    absent(&sdk, id);
}

#[test]
fn rejected_second_creation_rolls_back_window() {
    let (_dir, sdk) = setup();
    let t = message(&sdk, 1);
    let reply = response(&sdk, 2);
    let mut bad = create("m1");
    bad["evidence"][0]["stance"] = json!("counter");
    let mut output: Value = serde_json::from_str(EMPTY).unwrap();
    output["beliefs"] = json!([create("m1"), bad]);
    let before = sdk.list_beliefs("alice").unwrap();
    let run = Fake::new(&[&output.to_string()]).run(&sdk);
    assert!(matches!(run.result, ReflectionResult::Invalid(_)));
    assert_eq!(sdk.list_beliefs("alice").unwrap(), before);
    assert_eq!(sdk.list_traces("alice").unwrap(), [t]);
    assert_eq!(sdk.state_version().unwrap(), 0);
    assert!(sdk.list_evolution_events().unwrap().is_empty());
    forget(&sdk, reply, &[], 0);
}

#[test]
fn reply_unrecorded_before_reflection_is_excluded_from_belief() {
    let (_dir, sdk) = setup();
    let t = message(&sdk, 1);
    let reply = response(&sdk, 2);
    remove_recorded_input(&sdk, reply);
    let material = prepare(&sdk);
    assert_eq!(
        section(&material.request().input, "conversation")
            .matches("### ")
            .count(),
        1
    );

    assert_eq!(material.read_inputs(), &[t.input_id]);
    let id = reflect(&sdk, &t);
    check_reads(&sdk, id, &[t.input_id]);
    forget(&sdk, reply, &[], 0);
    assert!(
        sdk.list_beliefs("alice")
            .unwrap()
            .iter()
            .any(|b| b.id == id)
    );
}

#[test]
fn reply_unrecorded_after_reflection_still_removes_belief() {
    let (_dir, sdk) = setup();
    let t = message(&sdk, 1);
    let reply = response(&sdk, 2);
    let id = reflect(&sdk, &t);
    check_reads(&sdk, id, &[t.input_id, reply]);
    remove_recorded_input(&sdk, reply);
    forget(&sdk, reply, &[id], 1);
}

#[test]
fn forgotten_original_is_not_recorded() {
    let (_dir, mut sdk) = setup();
    let t = message(&sdk, 1);
    let reply = response(&sdk, 2);
    interrupt_after_commit(&mut sdk, "alice", &[reply]);
    let id = reflect(&sdk, &t);
    check_reads(&sdk, id, &[t.input_id]);
    forget(&sdk, reply, &[], 0);
}

#[test]
fn forgetting_successor_reply_restores_previous_context() {
    let (_dir, sdk) = setup();
    let old = consolidation::source(&sdk, "alice");
    let t = message(&sdk, 3 * 86_400_000);
    let reply = response(&sdk, t.occurred_at + 1);
    let mut output: Value = serde_json::from_str(&proposal("m4")).unwrap();
    output["beliefs"][0]["replaces"] = json!("b2");
    let run = Fake::new(&[&output.to_string()]).run(&sdk);
    let ReflectionResult::Applied { created, .. } = run.result else {
        panic!()
    };
    establish(&sdk, created[0]);
    check_visible(&sdk, &created, &[old]);
    forget(&sdk, reply, &created, 4);
    check_visible(&sdk, &[old], &[]);
}

#[test]
fn input_trimming_records_only_the_conversation_that_fits() {
    let (_dir, sdk) = setup();
    let omitted = failures::hypothesis(&sdk, 0);
    let prior = response(&sdk, 1);
    let t = message(&sdk, 2);
    let next = response(&sdk, 3);
    let run = failures::trimmed_run(&sdk, &[omitted], &proposal("m1"));
    let ReflectionResult::Applied { created, .. } = run.result else {
        panic!()
    };
    check_reads(&sdk, created[0], &[t.input_id, next]);
    assert_ne!(prior, t.input_id);
}

#[test]
fn archived_belief_keeps_reply_dependency() {
    let (_dir, sdk) = setup();
    let t = message(&sdk, 1);
    let reply = response(&sdk, 2);
    let id = reflect(&sdk, &t);
    apply(
        &sdk,
        &[message(&sdk, 3).trace_id],
        vec![Operation::ArchiveBelief { belief_id: id }],
    );
    assert_eq!(
        sdk.list_beliefs("alice").unwrap()[1].status,
        BeliefStatus::Archived
    );
    forget(&sdk, reply, &[id], 1);
}

#[test]
fn interrupted_reply_forget_retries_without_another_event() {
    let (_dir, mut sdk) = setup();
    let t = message(&sdk, 1);
    let reply = response(&sdk, 2);
    let id = reflect(&sdk, &t);
    interrupt_after_commit(&mut sdk, "alice", &[reply]);
    absent(&sdk, id);
    let events = sdk.list_evolution_events().unwrap();
    assert_eq!(events.len(), 2);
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

fn prepare(sdk: &Psynive) -> ReflectionMaterial {
    let PreparedReflection::Ready(material) = sdk
        .prepare_reflection("alice", u32::MAX, &Cancel::new())
        .unwrap()
        .unwrap()
    else {
        panic!()
    };
    material
}

#[test]
fn earlier_includes_immediate_replies_and_the_final_reply_once() {
    let (_dir, sdk) = setup();
    response(&sdk, 1);
    let reply = response(&sdk, 2);
    let first = message(&sdk, 3);
    let middle = response(&sdk, 4);
    let second = message(&sdk, 5);
    let last = response(&sdk, 6);
    Fake::new(&[EMPTY]).run(&sdk);
    record(&sdk, "alice", "next", 7);
    let material = prepare(&sdk);
    assert_eq!(
        section(&material.request().input, "earlier"),
        [
            persona(),
            partner("m1"),
            persona(),
            partner("m2"),
            persona()
        ]
        .concat()
    );

    assert_eq!(
        &material.read_inputs()[1..],
        &[reply, first.input_id, middle, second.input_id, last]
    );
    let fake = Fake::new(&[EMPTY]);
    fake.run(&sdk);
    assert_eq!(material.request(), &fake.requests.borrow()[0]);
}

#[test]
fn earlier_does_not_repeat_a_reply_when_retry_reverses_equal_time_traces() {
    let (_dir, sdk) = setup();
    let cancel = Cancel::new();
    let first = UtteranceInput {
        occurred_at: 1,
        ..utterance("alice")
    };
    fail_trace_insert(&sdk);
    assert!(matches!(
        sdk.record_utterance(&first, &cancel),
        Err(Error::Sqlite(_))
    ));
    sdk.db.execute_batch("DROP TRIGGER fail_insert").unwrap();
    let middle = response(&sdk, 1);
    let second = message(&sdk, 1);
    let retried = sdk.record_utterance(&first, &cancel).unwrap();
    Fake::new(&[EMPTY]).run(&sdk);
    record(&sdk, "alice", "next", 2);
    let material = prepare(&sdk);
    assert_eq!(
        &material.read_inputs()[1..],
        &[middle, second.input_id, retried.input_id]
    );
    assert_eq!(
        section(&material.request().input, "earlier")
            .matches("### ")
            .count(),
        3
    );
}

#[test]
fn earlier_excludes_unreadable_final_replies() {
    for forgotten in [true, false] {
        let (_dir, mut sdk) = setup();
        let old = message(&sdk, 1);
        let last = response(&sdk, 2);
        Fake::new(&[EMPTY]).run(&sdk);
        record(&sdk, "alice", "next", 3);
        if forgotten {
            interrupt_after_commit(&mut sdk, "alice", &[last]);
        } else {
            remove_recorded_input(&sdk, last);
        }
        let material = prepare(&sdk);
        assert_eq!(section(&material.request().input, "earlier"), partner("m1"));

        assert_eq!(&material.read_inputs()[1..], &[old.input_id]);
    }
}

#[test]
fn shrinking_drops_only_the_oldest_pair_of_utterance_and_final_reply() {
    let (_dir, sdk) = setup();
    let old = message(&sdk, 1);
    let last = response(&sdk, 2);
    Fake::new(&[EMPTY]).run(&sdk);
    record(&sdk, "alice", "second", 3);
    reply(&sdk, "second", 4);
    Fake::new(&[EMPTY]).run(&sdk);
    record(&sdk, "alice", "third", 5);
    let full = prepare(&sdk);
    assert_eq!(&full.read_inputs()[1..3], &[old.input_id, last]);
    let limit = (full.request().size() - 1) as u32;
    let PreparedReflection::Ready(trimmed) = sdk
        .prepare_reflection("alice", limit, &Cancel::new())
        .unwrap()
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(
        section(&trimmed.request().input, "earlier"),
        partner("m1") + &persona()
    );
    assert!(trimmed.proposal(&proposal("m3")).is_err());
    assert!(trimmed.proposal(&proposal("m2")).is_ok());

    assert_eq!(&trimmed.read_inputs()[1..], &full.read_inputs()[3..]);
}

#[test]
fn reflection_reads_choice_and_outcome_and_establishes_a_belief() {
    let dir = tempdir().unwrap();
    let sdk = Psynive::open(dir.path()).unwrap();
    sdk.import_seed(&detailed_seed()).unwrap();
    let cancel = Cancel::new();
    let say = |session: &str, text: &str, at| {
        sdk.record_utterance(
            &UtteranceInput {
                session_id: session.into(),
                text: text.into(),
                occurred_at: at,
                dedupe_key: None,
                ..utterance("alice")
            },
            &cancel,
        )
        .unwrap()
    };
    let question = say("monday", "転職で迷っている", 1);
    let choice = "私は、挑戦する方を選ぶ";
    let last = sdk
        .record_turn(
            &TurnInput {
                session_id: "monday".into(),
                text: choice.into(),
                occurred_at: 2,
                ..turn()
            },
            &cancel,
        )
        .unwrap();
    Fake::new(&[EMPTY]).run(&sdk);
    let outcome = "決めたけど、もう少し考える時間が要った";
    let result = say("friday", outcome, 4 * 86_400_000);
    let output = json!({
        "beliefs":[{"statement":"助言の前に考える時間をとる方がよい","replaces":null,
            "evidence":[{"message":"m2","stance":"support"}]}],
        "values":[{"value":"v1","message":"m2","stance":"support"}],
        "archive":[], "links":[]
    });
    let fake = Fake::new(&[&output.to_string()]);
    let ReflectionResult::Applied { created, proposal } = fake.run(&sdk).result else {
        panic!()
    };
    let input = &fake.requests.borrow()[0].input;
    assert_eq!(
        section(input, "earlier"),
        format!(
            "\n### m1\n\n- speaker: `partner`\n{}\n### context\n\n- speaker: `persona`\n{}",
            blocks(&["転職で迷っている"]),
            blocks(&[choice])
        )
    );
    assert_eq!(
        section(input, "conversation"),
        format!("\n### m2\n\n- speaker: `partner`\n{}", blocks(&[outcome]))
    );

    assert_eq!(
        proposal.read_inputs,
        [result.input_id, question.input_id, last]
    );
    check_reads(&sdk, created[0], &proposal.read_inputs);
    say("saturday", "次もゆっくり考えたい", 5 * 86_400_000);
    support(&sdk, "m3");
    say("sunday", "待ってくれて助かった", 6 * 86_400_000);
    support(&sdk, "m4");

    check_visible(&sdk, &created, &[]);
    forget(&sdk, last, &created, 4);
}

#[test]
fn forgetting_earlier_reply_removes_belief_and_value_link() {
    let dir = tempdir().unwrap();
    let sdk = Psynive::open(dir.path()).unwrap();
    sdk.import_seed(&detailed_seed()).unwrap();
    let reply = response(&sdk, 1);
    let old = message(&sdk, 2);
    Fake::new(&[EMPTY]).run(&sdk);
    record(&sdk, "alice", "next", 3);
    let mut output: Value = serde_json::from_str(&proposal("m2")).unwrap();
    output["values"] = json!([{"value":"v1","message":"m2","stance":"support"}]);
    let run = Fake::new(&[&output.to_string()]).run(&sdk);
    let ReflectionResult::Applied { created, proposal } = run.result else {
        panic!()
    };
    assert_eq!(&proposal.read_inputs[1..], &[reply, old.input_id]);
    check_reads(&sdk, created[0], &proposal.read_inputs);
    forget(&sdk, reply, &created, 2);
}

#[test]
fn earlier_skips_forgotten_reply_without_looking_further_back() {
    let (_dir, mut sdk) = setup();
    response(&sdk, 1);
    let reply = response(&sdk, 2);
    let old = message(&sdk, 3);
    Fake::new(&[EMPTY]).run(&sdk);
    record(&sdk, "alice", "next", 4);
    interrupt_after_commit(&mut sdk, "alice", &[reply]);
    let material = prepare(&sdk);
    assert_eq!(section(&material.request().input, "earlier"), partner("m1"));

    assert_eq!(&material.read_inputs()[1..], &[old.input_id]);
}

#[test]
fn shrinking_drops_oldest_utterance_and_reply_together() {
    let (_dir, sdk) = setup();
    let reply = response(&sdk, 1);
    message(&sdk, 2);
    let newer = message(&sdk, 3);
    Fake::new(&[EMPTY]).run(&sdk);
    record(&sdk, "alice", "next", 4);
    let full = prepare(&sdk);
    assert!(full.read_inputs().contains(&reply));
    let mut fake = Fake::new(&[&proposal("m2")]);
    fake.limit = (full.request().size() - 1) as u32;
    let ReflectionResult::Applied { created, proposal } = fake.run(&sdk).result else {
        panic!()
    };
    let input = &fake.requests.borrow()[0].input;
    assert_eq!(section(input, "earlier"), partner("m1"));

    assert_eq!(
        proposal.read_inputs,
        [full.read_inputs()[0], newer.input_id]
    );
    check_reads(&sdk, created[0], &proposal.read_inputs);
}

#[test]
fn earlier_reply_cannot_be_linked_as_evidence() {
    let (_dir, sdk) = setup();
    let reply = response(&sdk, 1);
    message(&sdk, 2);
    Fake::new(&[EMPTY]).run(&sdk);
    record(&sdk, "alice", "next", 3);
    let material = prepare(&sdk);
    assert!(material.read_inputs().contains(&reply));
    let mut output: Value = serde_json::from_str(&proposal("m2")).unwrap();
    output["beliefs"][0]["evidence"]
        .as_array_mut()
        .unwrap()
        .push(json!({"message":"m99","stance":"support"}));
    assert_eq!(
        material.proposal(&output.to_string()).unwrap_err(),
        "unknown message handle m99"
    );
}

#[test]
fn failed_utterance_is_hidden_until_retry() {
    let (_dir, sdk) = setup();
    let cancel = Cancel::new();
    let now = record(&sdk, "alice", "now", 0);
    apply(&sdk, &[TraceId(now)], vec![]);
    let anchor = message(&sdk, 1);
    let input = UtteranceInput {
        text: "紅茶が好きです。".into(),
        occurred_at: 2,
        ..utterance("alice")
    };
    fail_trace_insert(&sdk);
    assert!(matches!(
        sdk.record_utterance(&input, &cancel),
        Err(Error::Sqlite(_))
    ));
    let check = |visible: bool| {
        let recent = sdk
            .prepare_turn_context(
                &TurnContextInput {
                    partner_id: input.partner_id.clone(),
                    session_id: input.session_id.clone(),
                    query: String::new(),
                    belief_budget: None,
                    min_similarity: None,
                    preferred_directory: None,
                    lexical_filter: None,
                },
                None,
                &cancel,
            )
            .unwrap()
            .recent;
        assert_eq!(recent[0].input_id, anchor.input_id);
        assert_eq!(recent.iter().any(|m| m.text == input.text), visible);
        // A different session keeps recent messages from suppressing search hits.
        let hits = crate::tests::context::context(&sdk, "alice", "紅茶").memories;
        assert_eq!(hits.iter().any(|m| m.text == input.text), visible);
        let material = prepare(&sdk);
        assert_eq!(
            section(&material.request().input, "conversation").contains(&input.text),
            visible
        );
    };
    check(false);
    sdk.db.execute_batch("DROP TRIGGER fail_insert").unwrap();
    sdk.record_utterance(&input, &cancel).unwrap();
    check(true);
}

#[test]
fn earlier_skips_unrecorded_reply_without_looking_further_back() {
    let (_dir, sdk) = setup();
    response(&sdk, 1);
    let reply = response(&sdk, 2);
    remove_recorded_input(&sdk, reply);
    let old = message(&sdk, 3);
    Fake::new(&[EMPTY]).run(&sdk);
    record(&sdk, "alice", "next", 4);
    let material = prepare(&sdk);
    assert_eq!(section(&material.request().input, "earlier"), partner("m1"));

    assert_eq!(&material.read_inputs()[1..], &[old.input_id]);
}
