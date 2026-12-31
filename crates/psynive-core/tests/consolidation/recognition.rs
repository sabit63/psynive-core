use super::*;
use ConsolidationResult::Recognized;

const YES: &str = r#"{"narrower_conditions":true,"different_outcome":true}"#;
const NO: &str = r#"{"narrower_conditions":false,"different_outcome":false}"#;

fn shared(sdk: &Psynive, counter: BeliefId, support: BeliefId) {
    let ids = traces(sdk, "alice");
    apply(
        sdk,
        &ids,
        vec![
            link(counter, &ids, Stance::Counter),
            link(support, &ids, Stance::Support),
        ],
    );
}

fn pending(sdk: &Psynive) -> (BeliefId, BeliefId) {
    let (original, rule) = exception::broad(sdk);
    let (source, existing) = exception::broad(sdk);
    shared(sdk, original, source);
    (rule, existing)
}

fn prepare(sdk: &Psynive) -> Option<ConsolidationMaterial> {
    sdk.prepare_consolidation(&Cancel::new()).unwrap()
}

fn cached(sdk: &Psynive) -> i64 {
    sdk.db
        .query_row(
            "SELECT count(*) FROM consolidation_recognition",
            [],
            |row| row.get(0),
        )
        .unwrap()
}

#[test]
fn third_truncation_marks_recognition_considered() {
    let (_dir, sdk) = setup();
    pending(&sdk);
    assert_truncation_limit(&sdk, YES);
    assert_eq!(cached(&sdk), 1);
    assert!(prepare(&sdk).is_none());
}

#[test]
fn recognition_without_candidates_records_only_the_relationship() {
    let (_dir, sdk) = setup();
    let (rule, exception) = pending(&sdk);
    let before = prepare(&sdk).unwrap();
    let sources = sdk.belief_sources(exception).unwrap();
    let beliefs = sdk.list_beliefs("visitor").unwrap();
    assert_eq!(status(&sdk, "visitor", rule), Hypothesis);
    assert_eq!(
        step(&sdk, &Fake::new(&[YES])),
        Some(Recognized { rule, exception })
    );
    let version = before.base_version() + 1;
    assert_eq!(sdk.state_version().unwrap(), version);
    assert_eq!(sdk.belief_sources(exception).unwrap(), sources);
    assert_eq!(sdk.list_beliefs("visitor").unwrap().last(), beliefs.last());
    let events = sdk.list_consolidation_events().unwrap();
    assert_eq!(events.len(), 3);
    assert_eq!(events[2].state_version, version);
    assert_eq!(
        json!(events[1].changes),
        json!([{"belief_id":exception,"sources":sources}])
    );
    assert_eq!(
        json!(events[2].changes),
        json!([{"belief_id":exception,"sources":[],"exception_of":rule,"recognized":true}])
    );
    let calls = sdk.list_model_calls().unwrap();
    let call = calls.last().unwrap();
    assert_eq!(call.kind, ModelCallKind::Consolidation);
    assert_eq!(call.outcome, "applied");
    assert_eq!(cached(&sdk), 1);
    assert!(prepare(&sdk).is_none());
}

#[test]
fn answered_pairs_do_not_suppress_a_new_bundle() {
    for answer in [YES, NO] {
        let (_dir, sdk) = setup();
        let (rule, _) = pending(&sdk);
        let before = sdk.state_version().unwrap();
        let result = step(&sdk, &Fake::new(&[answer]));
        if answer == NO {
            assert_eq!(result, Some(NoProposal));
            assert_eq!(sdk.state_version().unwrap(), before);
        }
        assert!(prepare(&sdk).is_none());
        exception::bundle(&sdk, rule);
        let input = prepare(&sdk).unwrap().request().input.clone();
        assert_eq!(section(&input, "rule"), blocks(&[RULE]));
        assert!(input.contains("## cases"));
    }
}

#[test]
fn recognition_material_requires_both_booleans() {
    let (_dir, sdk) = setup();
    pending(&sdk);
    let material = prepare(&sdk).unwrap();
    let schema: Value = serde_json::from_str(material.request().response_schema).unwrap();
    assert_eq!(
        schema,
        json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["narrower_conditions", "different_outcome"],
            "properties": {
                "narrower_conditions": {"type": "boolean"},
                "different_outcome": {"type": "boolean"}
            }
        })
    );
}

#[test]
fn recognition_requires_both_answers_on_model_and_host_paths() {
    for (answer, recognized) in [
        (YES, true),
        (
            r#"{"narrower_conditions":true,"different_outcome":false}"#,
            false,
        ),
        (
            r#"{"narrower_conditions":false,"different_outcome":true}"#,
            false,
        ),
        (NO, false),
    ] {
        check_recognition(answer, Some(recognized));
    }
}

#[test]
fn invalid_recognition_is_cached_without_registration() {
    for answer in [
        r#"{"exception":true}"#,
        r#"{"narrower_conditions":true}"#,
        r#"{"different_outcome":true}"#,
        r#"{"narrower_conditions":true,"different_outcome":true,"extra":0}"#,
        r#"{"narrower_conditions":true,"narrower_conditions":true,"different_outcome":true}"#,
        r#"{"narrower_conditions":1,"different_outcome":true}"#,
        "[true,true]",
        "{}",
    ] {
        check_recognition(answer, None);
    }
}

fn check_recognition(answer: &str, recognized: Option<bool>) {
    for host in [false, true] {
        let (_dir, sdk) = setup();
        let (rule, exception) = pending(&sdk);
        let material = prepare(&sdk).unwrap();
        let events = sdk.list_consolidation_events().unwrap().len();
        let result = if host {
            sdk.apply_consolidation_reply(&material, answer).unwrap()
        } else {
            step(&sdk, &Fake::new(&[answer])).unwrap()
        };
        match recognized {
            Some(true) => assert_eq!(result, Recognized { rule, exception }),
            Some(false) => assert_eq!(result, NoProposal, "{answer}"),
            None => assert!(matches!(result, Invalid(_)), "{answer}: {result:?}"),
        }
        let applied = recognized == Some(true);
        assert_eq!(
            sdk.state_version().unwrap(),
            material.base_version() + u64::from(applied)
        );
        assert_eq!(
            sdk.list_consolidation_events().unwrap().len(),
            events + usize::from(applied)
        );
        assert_eq!(cached(&sdk), 1);
        assert!(prepare(&sdk).is_none());
    }
}

#[test]
fn stale_denied_and_failed_recognition_are_retried() {
    let (_dir, sdk) = setup();
    let (rule, exception) = pending(&sdk);
    let stale = prepare(&sdk).unwrap();
    apply(&sdk, &traces(&sdk, "bob"), vec![]);
    assert!(matches!(
        sdk.apply_consolidation_reply(&stale, YES).unwrap(),
        Rejected(Rejection::StaleVersion { .. })
    ));
    let fake = Fake::new(&[YES]);
    fake.permitted.set(false);
    assert_eq!(
        sdk.run_consolidation_step(&fake, &Cancel::new())
            .unwrap()
            .unwrap()
            .result,
        ConsolidationResult::NotPermitted
    );
    fake.permitted.set(true);
    fake.replies.borrow_mut().push_front(Err(ApiError {
        kind: ApiErrorKind::Timeout,
        usage: USAGE,
    }));
    assert_eq!(step(&sdk, &fake), Some(Failed(ApiErrorKind::Timeout)));
    assert_eq!(cached(&sdk), 0);
    assert_eq!(prepare(&sdk).unwrap().request(), stale.request());
    assert_eq!(step(&sdk, &fake), Some(Recognized { rule, exception }));
}

#[test]
fn an_older_or_inactive_rule_cannot_be_recognized() {
    let (_dir, sdk) = setup();
    let (_, older) = exception::broad(&sdk);
    let (_, newer) = exception::broad(&sdk);
    shared(&sdk, newer, older);
    assert_eq!(status(&sdk, "visitor", older), Active);
    assert!(prepare(&sdk).is_none());
    shared(&sdk, older, newer);
    add(&sdk, "alice", newer, Stance::Counter);
    assert_ne!(status(&sdk, "visitor", newer), Active);
    assert!(prepare(&sdk).is_none());
}

#[test]
fn the_lowest_rule_wins_and_an_exception_cannot_be_registered_twice() {
    let (_dir, sdk) = setup();
    let (_, rule) = exception::broad(&sdk);
    let (_, second) = exception::broad(&sdk);
    let (_, exception) = exception::broad(&sdk);
    let (_, later) = exception::broad(&sdk);
    let ids = traces(&sdk, "alice");
    apply(
        &sdk,
        &ids,
        vec![
            link(rule, &ids, Stance::Counter),
            link(second, &ids, Stance::Counter),
            link(exception, &ids, Stance::Support),
            link(later, &ids, Stance::Support),
        ],
    );
    for exception in [exception, later] {
        assert_eq!(
            step(&sdk, &Fake::new(&[YES])),
            Some(Recognized { rule, exception })
        );
    }
    assert!(prepare(&sdk).is_none());
}

#[test]
fn unconfirmed_source_support_alone_does_not_qualify() {
    let (_dir, sdk) = setup();
    let (_, rule) = exception::broad(&sdk);
    let (source, existing) = exception::broad(&sdk);
    for _ in 0..2 {
        add(&sdk, "bob", existing, Stance::Support);
    }
    shared(&sdk, rule, source);
    assert!(prepare(&sdk).is_some());
    sdk.db
        .execute(
            "UPDATE belief_trace SET recalled=1 WHERE belief_id=?",
            [source.0],
        )
        .unwrap();
    assert_eq!(status(&sdk, "visitor", existing), Active);
    assert!(prepare(&sdk).is_none());
}

#[test]
fn archived_source_support_does_not_qualify() {
    let (_dir, sdk) = setup();
    let (_, rule) = exception::broad(&sdk);
    let (source, existing) = exception::broad(&sdk);
    for _ in 0..2 {
        add(&sdk, "bob", existing, Stance::Support);
    }
    shared(&sdk, rule, source);
    assert!(prepare(&sdk).is_some());
    sdk.db
        .execute(
            "UPDATE belief SET closed='archived' WHERE belief_id=?",
            [source.0],
        )
        .unwrap();
    assert_eq!(status(&sdk, "visitor", existing), Active);
    assert!(prepare(&sdk).is_none());
}

#[test]
fn revisable_seed_can_receive_an_existing_exception() {
    let dir = tempdir().unwrap();
    let sdk = Psynive::open(dir.path()).unwrap();
    sdk.import_seed(&Seed {
        revisable_beliefs: vec!["Show options first.".into()],
        ..seed()
    })
    .unwrap();
    let rule = sdk.list_beliefs("visitor").unwrap()[1].id;
    let (_, exception) = exception::broad(&sdk);
    shared(&sdk, rule, exception);
    assert_eq!(
        step(&sdk, &Fake::new(&[YES])),
        Some(Recognized { rule, exception })
    );
}

#[test]
fn forgetting_or_deleting_either_endpoint_clears_the_answer() {
    for parent in [false, true] {
        for admin in [false, true] {
            let (_dir, sdk) = setup();
            let (rule, existing) = pending(&sdk);
            let belief_id = if parent { rule } else { existing };
            assert_eq!(step(&sdk, &Fake::new(&[NO])), Some(NoProposal));
            assert_eq!(cached(&sdk), 1);
            if admin {
                assert!(matches!(
                    sdk.apply_admin_change(
                        &AdminChange::DeleteBelief { belief_id },
                        sdk.state_version().unwrap()
                    )
                    .unwrap(),
                    AdminOutcome::Accepted { .. }
                ));
            } else {
                let source = sdk.belief_sources(belief_id).unwrap()[0];
                let trace = sdk
                    .list_belief_traces(source)
                    .unwrap()
                    .unwrap()
                    .into_iter()
                    .find(|t| t.origin)
                    .unwrap();
                let input = sdk
                    .list_traces("alice")
                    .unwrap()
                    .into_iter()
                    .find(|t| t.trace_id == trace.trace_id)
                    .unwrap()
                    .input_id;
                sdk.forget_execute("alice", &[input], &Cancel::new())
                    .unwrap();
            }
            assert_eq!(cached(&sdk), 0);
        }
    }
}

#[test]
fn pending_pair_remains_unanswered_after_reopening() {
    let (dir, sdk) = setup();
    let (rule, exception) = pending(&sdk);
    drop(sdk);
    let sdk = Psynive::open(dir.path()).unwrap();
    assert_eq!(cached(&sdk), 0);
    assert_eq!(
        step(&sdk, &Fake::new(&[YES])),
        Some(Recognized { rule, exception })
    );
}

#[test]
fn a_bundle_precedes_recognition_and_recognition_precedes_a_merge() {
    let (_dir, sdk) = setup();
    let (rule, _) = pending(&sdk);
    exception::bundle(&sdk, rule);
    for (field, answer) in [
        ("cases", exception::DECLINE),
        ("existing", NO),
        ("candidates", NONE),
    ] {
        let input = prepare(&sdk).unwrap().request().input.clone();
        assert!(input.contains(&format!("## {field}")), "{input}");

        assert_eq!(step(&sdk, &Fake::new(&[answer])), Some(NoProposal));
    }
    assert!(prepare(&sdk).is_none());
}

#[test]
fn a_model_call_write_failure_rolls_back_recognition() {
    let (_dir, sdk) = setup();
    let (rule, _) = pending(&sdk);
    let before = prepare(&sdk);
    sdk.db.execute_batch("CREATE TRIGGER fail_call BEFORE INSERT ON llm_usage BEGIN SELECT RAISE(ABORT, 'test'); END;").unwrap();
    assert!(
        sdk.run_consolidation_step(&Fake::new(&[YES]), &Cancel::new())
            .is_err()
    );
    assert_eq!(prepare(&sdk), before);
    assert_eq!(cached(&sdk), 0);
    assert_eq!(sdk.list_consolidation_events().unwrap().len(), 2);
    assert_eq!(status(&sdk, "visitor", rule), Hypothesis);
}

#[test]
fn learning_direction_never_enters_or_reopens_exception_decisions() {
    for recognition in [true, false] {
        let (_dir, sdk) = setup();
        if recognition {
            pending(&sdk);
        } else {
            let (original, _) = exception::broad(&sdk);
            exception::bundle(&sdk, original);
        }
        let before = prepare(&sdk).unwrap();
        let version = before.base_version();
        assert!(matches!(
            sdk.set_learning_direction("Private guidance", version)
                .unwrap(),
            LearningDirectionOutcome::Accepted { changed: true, .. }
        ));
        let directed = prepare(&sdk).unwrap();
        assert_eq!(directed.request(), before.request());
        let decline = if recognition { NO } else { exception::DECLINE };
        assert_eq!(
            sdk.apply_consolidation_reply(&directed, decline).unwrap(),
            NoProposal
        );
        assert!(matches!(
            sdk.reset_learning_direction(version + 1).unwrap(),
            LearningDirectionOutcome::Accepted { changed: true, .. }
        ));
        if recognition {
            assert_eq!(cached(&sdk), 1);
            assert!(prepare(&sdk).is_none());
        } else {
            assert!(
                prepare(&sdk)
                    .unwrap()
                    .request()
                    .input
                    .contains("## candidates")
            );
        }
    }
}
