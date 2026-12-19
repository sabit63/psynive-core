use super::*;

pub(super) const DECLINE: &str = r#"{"statement":null}"#;
const ANSWER: &str = r#"{"statement":"  急ぐときは先に条件を聞く。  "}"#;

pub(crate) fn broad(sdk: &Psynive) -> (BeliefId, BeliefId) {
    let original = source(sdk, "alice");
    add(sdk, "alice", original, Stance::Support);
    (original, merge(sdk, &[original]))
}

fn six(sdk: &Psynive, partner: &str) -> [TraceId; 6] {
    let start = sdk.list_traces(partner).unwrap().len();
    std::array::from_fn(|i| {
        sdk.record_utterance(
            &UtteranceInput {
                session_id: format!("s{}", start + i),
                occurred_at: start as i64 * 86_400_000 + i as i64 * 43_200_000,
                dedupe_key: None,
                ..utterance(partner)
            },
            &Cancel::new(),
        )
        .unwrap()
        .trace_id
    })
}

fn case(text: &str, ids: &[TraceId]) -> Operation {
    create(ProposedScope::Partner, text, ids)
}

pub(crate) fn bundle(sdk: &Psynive, ledger: BeliefId) -> Vec<BeliefId> {
    let ids @ [a, b, c, d, e, f] = six(sdk, "alice");
    apply(
        sdk,
        &ids,
        vec![
            link(ledger, &ids[..3], Stance::Counter),
            case("急ぎの旅行", &[a, d, e]),
            case("急ぎの買い物", &[b, c, f]),
        ],
    )
}

fn material(sdk: &Psynive) -> ConsolidationMaterial {
    sdk.prepare_consolidation(&Cancel::new()).unwrap().unwrap()
}

fn input(sdk: &Psynive) -> String {
    material(sdk).request().input.clone()
}

#[test]
fn third_truncation_marks_exception_considered() {
    let (_dir, sdk) = setup();
    let (original, _) = broad(&sdk);
    bundle(&sdk, original);
    assert_truncation_limit(&sdk, ANSWER);
    assert!(input(&sdk).contains("## candidates"));
}

#[test]
fn fenced_exception_matches_plain_json() {
    let run = |fenced| {
        let (_dir, sdk) = setup();
        let (original, _) = broad(&sdk);
        bundle(&sdk, original);
        let answer = ANSWER;
        let wrapped = format!("  ```json\n{answer}\n``` \n");
        step(&sdk, &Fake::new(&[if fenced { &wrapped } else { answer }]))
    };
    let plain = run(false);
    assert!(matches!(plain, Some(Applied { .. })));
    assert_eq!(run(true), plain);
}

#[test]
fn active_exception_restores_the_rule_for_both_visitor_and_countering_partner() {
    let (_dir, sdk) = setup();
    let (original, rule) = broad(&sdk);
    let sources = bundle(&sdk, original);
    let counter = &sdk.global_evidence(&[rule, original]).unwrap()["alice"].counter;
    assert_eq!(
        (counter.sessions, counter.span_hours, counter.weight),
        (3, 24.0, 1.5)
    );
    let beliefs = || sdk.list_beliefs("visitor").unwrap();
    let mut old = beliefs();
    let parent = old.iter_mut().find(|b| b.id == rule).unwrap();
    assert_eq!(parent.status, Hypothesis);
    for partner in ["visitor", "alice"] {
        assert!(!visible(&sdk, partner, rule));
    }
    parent.status = Active;
    let ledger = sdk.list_belief_traces(original).unwrap();
    let prepared = material(&sdk);
    assert_eq!(
        input(&sdk),
        format!(
            "# Input data\n\n## rule\n\n```text\n{RULE}\n```\n\n## cases\n\n```text\n急ぎの旅行\n```\n\n```text\n急ぎの買い物\n```\n\n## seeds\n\n```text\nBe kind.\n```\n"
        )
    );

    assert_eq!(prepared.request().target_utterances, 0);
    assert_eq!(prepared.request().open_beliefs, 2);
    let fake = Fake::new(&[ANSWER]);
    let Some(Applied { created }) = step(&sdk, &fake) else {
        panic!("expected exception")
    };
    assert_eq!(prepared.request(), &fake.requests.borrow()[0]);
    assert_eq!(sdk.state_version().unwrap(), prepared.base_version() + 1);
    let [id] = created[..] else { panic!() };
    let after = beliefs();
    assert_eq!(after[..old.len()], old);
    assert_eq!(sdk.list_belief_traces(original).unwrap(), ledger);
    let new = after.last().unwrap();
    assert_eq!(new.id, id);
    assert_eq!(new.statement, "急ぐときは先に条件を聞く。");
    assert_eq!(new.scope, BeliefScope::Global);
    assert_eq!(new.status, Active);
    for partner in ["visitor", "alice"] {
        let ctx = context(&sdk, partner, "");
        for expected in [rule, id] {
            assert!(ctx.beliefs.iter().any(|b| b.id == expected));
            assert!(!ctx.withheld.contains(&expected));
        }
    }
    assert!(sdk.list_belief_traces(id).unwrap().unwrap().is_empty());
    assert_eq!(sdk.belief_sources(id).unwrap(), sources);
    let reads = sdk
        .db
        .prepare("SELECT read_id FROM belief_read WHERE belief_id=? ORDER BY read_id")
        .unwrap()
        .query_map([id.0], |r| Ok(BeliefId(r.get(0)?)))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(reads, sources);
    let events = sdk.list_consolidation_events().unwrap();
    assert!(json!(events[0].changes[0]).get("exception_of").is_none());
    assert_eq!(
        events[1].changes,
        [ConsolidationChange {
            belief_id: id,
            sources,
            exception_of: Some(rule),
            recognized: false,
        }]
    );
    assert!(sdk.prepare_consolidation(&Cancel::new()).unwrap().is_none());
}

#[test]
fn distinct_counters_and_established_backing_are_both_required() {
    let (_dir, sdk) = setup();
    let (original, rule) = broad(&sdk);
    let ids = six(&sdk, "alice");
    apply(
        &sdk,
        &ids,
        vec![
            link(rule, &ids[..2], Stance::Counter),
            link(original, &ids[..2], Stance::Counter),
            case("支持は十分", &ids),
        ],
    );
    assert!(input(&sdk).contains("## candidates"));

    let (_dir, sdk) = setup();
    let (original, _) = broad(&sdk);
    let ids = traces(&sdk, "alice");
    apply(
        &sdk,
        &ids,
        vec![
            link(original, &ids, Stance::Counter),
            case("重複１", &ids),
            case("重複２", &ids),
        ],
    );
    assert!(sdk.prepare_consolidation(&Cancel::new()).unwrap().is_none());
    source(&sdk, "alice");
    assert!(input(&sdk).contains("## candidates"));

    let (_dir, sdk) = setup();
    let (original, _) = broad(&sdk);
    source(&sdk, "alice");
    let ids = six(&sdk, "alice");
    apply(
        &sdk,
        &ids,
        vec![
            link(original, &ids, Stance::Counter),
            case("仮説１", &ids[..2]),
            case("仮説２", &ids[2..4]),
            case("仮説３", &ids[4..]),
        ],
    );
    assert_eq!(input(&sdk).matches("### b").count(), 4);
}

#[test]
fn non_opposing_counters_trigger_only_eligible_support() {
    let (_dir, sdk) = setup();
    let (original, rule) = broad(&sdk);
    add(&sdk, "alice", original, Stance::Support);
    source(&sdk, "bob");
    let ids = six(&sdk, "alice");
    let excluded = apply(
        &sdk,
        &ids,
        vec![
            link(original, &ids[..3], Stance::Counter),
            case("対象", &ids),
            case("後に反証", &ids[..3]),
            case("交代", &ids[..3]),
            case("共有なし", &ids[3..]),
        ],
    );
    let fresh = traces(&sdk, "alice");
    apply(
        &sdk,
        &fresh,
        vec![
            link(excluded[1], &fresh[..1], Stance::Counter),
            replacement(ProposedScope::Partner, excluded[2], &fresh),
            case("確認待ち", &ids[..3]),
        ],
    );
    assert_eq!(status(&sdk, "visitor", rule), Active);
    assert_eq!(section(&input(&sdk), "cases"), blocks(&["対象"]));
}

#[test]
fn all_answered_outcomes_leave_the_normal_merge_pending() {
    for (reply, expected) in [
        (DECLINE, Some(NoProposal)),
        ("{}", None),
        (r#"{"statement":null,"extra":1}"#, None),
        (r#"{"create":[{"statement":"a"},{"statement":"b"}]}"#, None),
        (r#"{"create":[{"statement":"a","sources":[]}]}"#, None),
        ("broken", None),
        (
            r#"{"statement":" "}"#,
            Some(Rejected(Rejection::InvalidStatement)),
        ),
        (
            &json!({"statement":"字".repeat(501)}).to_string(),
            Some(Rejected(Rejection::InvalidStatement)),
        ),
        (
            r#"{"statement":"前\n後"}"#,
            Some(Rejected(Rejection::InvalidStatement)),
        ),
        (
            r#"{"statement":"前\r後"}"#,
            Some(Rejected(Rejection::InvalidStatement)),
        ),
    ] {
        let (_dir, sdk) = setup();
        let (original, _) = broad(&sdk);
        bundle(&sdk, original);
        let prepared = material(&sdk);
        let result = sdk.apply_consolidation_reply(&prepared, reply).unwrap();
        if let Some(expected) = expected {
            assert_eq!(result, expected);
        } else {
            assert!(matches!(result, Invalid(_)));
        }
        assert_eq!(sdk.state_version().unwrap(), prepared.base_version());
        assert!(input(&sdk).contains("## candidates"));
        assert_eq!(step(&sdk, &Fake::new(&[super::NONE])), Some(NoProposal));
        assert!(sdk.prepare_consolidation(&Cancel::new()).unwrap().is_none());
    }
}

#[test]
fn forgetting_a_case_does_not_reopen_the_bundle_but_a_new_id_does() {
    let (dir, sdk) = setup();
    let (original, _) = broad(&sdk);
    let ids = six(&sdk, "alice");
    let extra = traces(&sdk, "alice")[0];
    apply(
        &sdk,
        &[&ids[..], &[extra]].concat(),
        vec![
            link(original, &ids[..3], Stance::Counter),
            case("残す", &ids),
            case("忘れる", &[ids[0], extra]),
        ],
    );
    assert_eq!(section(&input(&sdk), "cases"), blocks(&["残す", "忘れる"]));
    assert_eq!(step(&sdk, &Fake::new(&[DECLINE])), Some(NoProposal));
    drop(sdk);
    let sdk = Psynive::open(dir.path()).unwrap();
    let forgotten = sdk
        .list_traces("alice")
        .unwrap()
        .into_iter()
        .find(|t| t.trace_id == extra)
        .unwrap()
        .input_id;
    sdk.forget_execute("alice", &[forgotten], &Cancel::new())
        .unwrap();
    assert_eq!(input(&sdk).matches("### b").count(), 1);
    let fresh = traces(&sdk, "alice");
    apply(
        &sdk,
        &fresh,
        vec![
            link(original, &fresh, Stance::Counter),
            case("追加", &fresh),
        ],
    );
    assert_eq!(section(&input(&sdk), "cases"), blocks(&["残す", "追加"]));
}

#[test]
fn stale_version_and_changed_bundle_do_not_consume_the_current_exception() {
    let (_dir, sdk) = setup();
    let (original, _) = broad(&sdk);
    let cases = bundle(&sdk, original);
    let prepared = material(&sdk);
    add(&sdk, "alice", cases[0], Stance::Support);
    assert!(matches!(
        sdk.apply_consolidation_reply(&prepared, ANSWER),
        Ok(Rejected(Rejection::StaleVersion { .. }))
    ));
    let prepared = material(&sdk);
    sdk.db
        .execute(
            "UPDATE belief SET closed = 'archived' WHERE belief_id = ?",
            [cases[1].0],
        )
        .unwrap();
    assert_eq!(
        sdk.apply_consolidation_reply(&prepared, ANSWER).unwrap(),
        Rejected(Rejection::StaleMaterial)
    );
    assert_eq!(section(&input(&sdk), "cases"), blocks(&["急ぎの旅行"]));
}

#[test]
fn fixed_seed_is_skipped_and_revisable_rules_then_partners_are_ordered() {
    let dir = tempdir().unwrap();
    let sdk = Psynive::open(dir.path()).unwrap();
    sdk.import_seed(&Seed {
        revisable_beliefs: vec!["甲".into(), "乙".into()],
        ..seed()
    })
    .unwrap();
    for partner in ["bob", "alice"] {
        let ids = six(&sdk, partner);
        let mut ops: Vec<_> = sdk
            .list_beliefs(partner)
            .unwrap()
            .iter()
            .filter(|b| b.is_seed)
            .map(|b| link(b.id, &ids[..3], Stance::Counter))
            .collect();
        ops.push(case(if partner == "alice" { "先" } else { "後" }, &ids));
        apply(&sdk, &ids, ops);
    }
    for (rule, other) in [("甲", "乙"), ("乙", "甲")] {
        for text in ["先", "後"] {
            assert_eq!(
                input(&sdk),
                format!(
                    "# Input data\n\n## rule\n\n```text\n{rule}\n```\n\n## cases\n\n```text\n{text}\n```\n\n## rules\n\n```text\n{other}\n```\n\n## seeds\n\n```text\nBe kind.\n```\n"
                )
            );

            assert_eq!(step(&sdk, &Fake::new(&[DECLINE])), Some(NoProposal));
        }
    }
    assert!(input(&sdk).contains("## candidates"));
}

#[test]
fn a_used_source_is_excluded_even_when_it_shares_the_counter_traces() {
    let (_dir, sdk) = setup();
    let (original, _) = broad(&sdk);
    let ids = six(&sdk, "alice");
    let sources = apply(
        &sdk,
        &ids,
        vec![case("使用済み", &ids), case("未使用", &ids)],
    );
    merge(&sdk, &sources[..1]);
    let fresh = traces(&sdk, "alice");
    apply(
        &sdk,
        &fresh,
        vec![link(original, &ids[..3], Stance::Counter)],
    );
    assert_eq!(section(&input(&sdk), "cases"), blocks(&["未使用"]));
    sdk.db
        .execute(
            "UPDATE belief SET closed = 'archived' WHERE belief_id = ?",
            [original.0],
        )
        .unwrap();
    assert!(input(&sdk).contains("## candidates"));
}

#[test]
fn denied_and_failed_calls_retry_the_exception_and_log_only_actual_calls() {
    let (_dir, sdk) = setup();
    let (original, _) = broad(&sdk);
    bundle(&sdk, original);
    let prepared = material(&sdk);
    let fake = Fake::new(&[DECLINE]);
    fake.permitted.set(false);
    let before = sdk.list_model_calls().unwrap().len();
    let run = sdk
        .run_consolidation_step(&fake, &Cancel::new())
        .unwrap()
        .unwrap();
    assert_eq!(run.result, ConsolidationResult::NotPermitted);
    assert_eq!(sdk.list_model_calls().unwrap().len(), before);
    fake.permitted.set(true);
    fake.replies.borrow_mut().push_front(Err(ApiError {
        kind: ApiErrorKind::Timeout,
        usage: USAGE,
    }));
    assert_eq!(step(&sdk, &fake), Some(Failed(ApiErrorKind::Timeout)));
    assert_eq!(material(&sdk), prepared);
    assert_eq!(step(&sdk, &fake), Some(NoProposal));
    let calls = sdk.list_model_calls().unwrap();
    let [failed, answered] = &calls[before..] else {
        panic!()
    };
    for call in [failed, answered] {
        assert_eq!(call.kind, ModelCallKind::Consolidation);
        assert_eq!(call.partner_id, None);
    }
    assert_eq!(failed.outcome, "failed");
    assert_eq!(answered.outcome, "no_proposal");
}

pub(crate) fn make_exception(sdk: &Psynive, ledger: BeliefId) -> BeliefId {
    bundle(sdk, ledger);
    let Some(Applied { created }) = step(sdk, &Fake::new(&[ANSWER])) else {
        panic!("expected exception")
    };
    let [id] = created[..] else { panic!() };
    id
}

fn exception_links(sdk: &Psynive) -> Vec<(BeliefId, BeliefId)> {
    sdk.db
        .prepare("SELECT belief_id, rule_id FROM belief_exception ORDER BY belief_id")
        .unwrap()
        .query_map([], |row| Ok((BeliefId(row.get(0)?), BeliefId(row.get(1)?))))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

#[test]
fn unexplained_counters_still_need_half_the_support_weight() {
    let (_dir, sdk) = setup();
    let (original, rule) = broad(&sdk);
    let exception = make_exception(&sdk, original);
    add(&sdk, "alice", rule, Stance::Support);
    // Nine supports. Four unexplained counters are below half, five are above.
    let ids = six(&sdk, "alice");
    apply(
        &sdk,
        &ids[..4],
        vec![link(rule, &ids[..4], Stance::Counter)],
    );
    assert_eq!(status(&sdk, "visitor", rule), Active);
    apply(
        &sdk,
        &ids[4..],
        vec![link(rule, &ids[4..5], Stance::Counter)],
    );
    assert_eq!(status(&sdk, "visitor", rule), Hypothesis);
    assert_eq!(status(&sdk, "visitor", exception), Active);
    let ctx = context(&sdk, "visitor", "");
    assert!(!ctx.beliefs.iter().any(|b| b.id == rule));
    assert_eq!(
        ctx.beliefs
            .iter()
            .find(|b| b.id == exception)
            .unwrap()
            .exception_of,
        None
    );
}

#[test]
fn context_exception_requires_a_visible_rule_even_when_contested() {
    let (_dir, sdk) = setup();
    let (original, rule) = broad(&sdk);
    let exception = make_exception(&sdk, original);
    add(&sdk, "bob", rule, Stance::Counter);
    assert_eq!(status(&sdk, "visitor", rule), Contested);
    for (partner, expected) in [("visitor", Some(rule)), ("bob", None)] {
        let ctx = context(&sdk, partner, "");
        assert_eq!(ctx.withheld.contains(&rule), expected.is_none());
        assert_eq!(ctx.beliefs.iter().any(|b| b.id == rule), expected.is_some());
        let child = ctx.beliefs.iter().find(|b| b.id == exception).unwrap();
        assert_eq!(child.exception_of, expected);
    }
}

#[test]
fn contested_exception_cannot_leave_the_rule_visible_on_its_own() {
    let (_dir, sdk) = setup();
    let (original, rule) = broad(&sdk);
    let exception = make_exception(&sdk, original);
    assert_eq!(status(&sdk, "visitor", rule), Active);
    for _ in 0..2 {
        add(&sdk, "bob", exception, Stance::Counter);
        assert_eq!(status(&sdk, "visitor", exception), Contested);
        assert_eq!(status(&sdk, "visitor", rule), Hypothesis);
        assert!(!visible(&sdk, "visitor", rule));
        assert!(!visible(&sdk, "bob", rule));
    }
    assert!(!visible(&sdk, "visitor", exception));
}

#[test]
fn explaining_one_partners_counters_restores_a_two_partner_rule() {
    let (_dir, sdk) = setup();
    let sources = pair(&sdk);
    let rule = merge(&sdk, &sources);
    make_exception(&sdk, sources[0]);
    assert_eq!(status(&sdk, "visitor", rule), Active);
    assert!(visible(&sdk, "alice", rule));
    assert_eq!(status(&sdk, "alice", sources[0]), Contested);
}

#[test]
fn declining_to_create_an_exception_leaves_counters_in_force() {
    let (_dir, sdk) = setup();
    let (original, rule) = broad(&sdk);
    bundle(&sdk, original);
    assert_eq!(step(&sdk, &Fake::new(&[DECLINE])), Some(NoProposal));
    assert_eq!(status(&sdk, "visitor", rule), Hypothesis);
    assert!(exception_links(&sdk).is_empty());
}

fn delete(sdk: &Psynive, belief_id: BeliefId) {
    assert!(matches!(
        sdk.apply_admin_change(
            &AdminChange::DeleteBelief { belief_id },
            sdk.state_version().unwrap()
        )
        .unwrap(),
        AdminOutcome::Accepted { .. }
    ));
}

#[test]
fn deleting_either_endpoint_removes_only_the_exception_relationship_between_them() {
    for remove_parent in [false, true] {
        let (_dir, sdk) = setup();
        let (original, rule) = broad(&sdk);
        let exception = make_exception(&sdk, original);
        assert_eq!(exception_links(&sdk), [(exception, rule)]);
        assert_eq!(status(&sdk, "visitor", rule), Active);
        if remove_parent {
            delete(&sdk, rule);
            assert_eq!(status(&sdk, "visitor", exception), Active);
        } else {
            delete(&sdk, exception);
            assert_eq!(status(&sdk, "visitor", rule), Hypothesis);
        }
        assert!(exception_links(&sdk).is_empty());
    }
}

#[test]
fn forgetting_a_case_only_utterance_restores_the_rules_counters() {
    let (_dir, sdk) = setup();
    let (original, rule) = broad(&sdk);
    let exception = make_exception(&sdk, original);
    assert_eq!(status(&sdk, "visitor", rule), Active);
    let forgotten = sdk
        .list_traces("alice")
        .unwrap()
        .into_iter()
        .max_by_key(|t| t.trace_id.0)
        .unwrap()
        .input_id;
    sdk.forget_execute("alice", &[forgotten], &Cancel::new())
        .unwrap();
    assert!(exception_links(&sdk).is_empty());
    assert!(
        !sdk.list_beliefs("visitor")
            .unwrap()
            .iter()
            .any(|b| b.id == exception)
    );
    assert_eq!(status(&sdk, "visitor", rule), Hypothesis);
}

#[test]
fn nested_exception_restores_its_parent_before_the_outer_rule_is_resolved() {
    let (_dir, sdk) = setup();
    let (original, rule) = broad(&sdk);
    let exception = make_exception(&sdk, original);
    bundle(&sdk, exception);
    for id in [exception, rule] {
        assert_eq!(status(&sdk, "visitor", id), Hypothesis);
    }
    let reply = r#"{"statement":"急いでいても条件が明らかなら候補を先に出す。"}"#;
    let Some(Applied { created }) = step(&sdk, &Fake::new(&[reply])) else {
        panic!()
    };
    assert_eq!(
        exception_links(&sdk),
        [(exception, rule), (created[0], exception)]
    );
    for id in [created[0], exception, rule] {
        assert_eq!(status(&sdk, "visitor", id), Active);
    }

    // Keep the outer rule visible even when the middle stops explaining counters.
    add(&sdk, "alice", rule, Stance::Support);
    for contested in [false, true] {
        if contested {
            add(&sdk, "bob", exception, Stance::Counter);
        }
        let ctx = context(&sdk, "visitor", "");
        let belief = |id| ctx.beliefs.iter().find(|b| b.id == id).unwrap();
        assert_eq!(belief(rule).exception_of, None);
        assert_eq!(belief(exception).contested, contested);
        assert_eq!(belief(exception).exception_of, (!contested).then_some(rule));
        assert_eq!(belief(created[0]).exception_of, Some(exception));
    }
}

#[test]
fn active_exception_restores_a_revisable_seed() {
    let dir = tempdir().unwrap();
    let sdk = Psynive::open(dir.path()).unwrap();
    sdk.import_seed(&Seed {
        revisable_beliefs: vec![RULE.into()],
        ..seed()
    })
    .unwrap();
    let rule = sdk
        .list_beliefs("alice")
        .unwrap()
        .into_iter()
        .find(|b| b.revisable)
        .unwrap()
        .id;
    bundle(&sdk, rule);
    assert_eq!(status(&sdk, "alice", rule), Contested);
    assert!(!visible(&sdk, "alice", rule));
    assert!(matches!(
        step(&sdk, &Fake::new(&[ANSWER])),
        Some(Applied { .. })
    ));
    assert_eq!(status(&sdk, "alice", rule), Active);
    assert!(visible(&sdk, "alice", rule));
}

#[test]
fn reopening_preserves_surviving_exception_links_and_status() {
    for removed in [None, Some(true), Some(false)] {
        let (dir, sdk) = setup();
        let (original, rule) = broad(&sdk);
        let exception = make_exception(&sdk, original);
        if let Some(parent) = removed {
            delete(&sdk, if parent { rule } else { exception });
        }
        drop(sdk);
        let sdk = Psynive::open(dir.path()).unwrap();
        if removed.is_none() {
            assert_eq!(exception_links(&sdk), [(exception, rule)]);
            assert_eq!(status(&sdk, "visitor", rule), Active);
            assert!(visible(&sdk, "alice", rule));
        } else {
            assert!(exception_links(&sdk).is_empty());
        }
    }
}

#[test]
fn direct_exception_support_explains_only_counters_even_on_a_shared_trace() {
    let (_dir, sdk) = setup();
    let (original, rule) = broad(&sdk);
    let exception = make_exception(&sdk, original);
    let shared = traces(&sdk, "alice");
    apply(
        &sdk,
        &shared,
        vec![
            link(original, &shared, Stance::Counter),
            link(rule, &shared, Stance::Support),
            link(exception, &shared, Stance::Support),
        ],
    );
    // Counting the shared supports leaves nine supports against three counters.
    add(&sdk, "alice", rule, Stance::Counter);
    assert_eq!(status(&sdk, "visitor", rule), Active);
    assert_eq!(
        sdk.global_evidence(&[rule, original]).unwrap()["alice"]
            .counter
            .traces,
        9
    );
    sdk.db
        .execute(
            "UPDATE belief SET closed = 'archived' WHERE belief_id = ?",
            [exception.0],
        )
        .unwrap();
    assert_eq!(status(&sdk, "visitor", rule), Hypothesis);
    assert!(!visible(&sdk, "visitor", rule));
}

#[test]
fn unconfirmed_sources_cannot_explain_counters_even_when_the_exception_is_active() {
    let (_dir, sdk) = setup();
    let (original, rule) = broad(&sdk);
    let exception = make_exception(&sdk, original);
    // Give the exception independent backing, then simulate unconfirmed origins.
    for _ in 0..2 {
        add(&sdk, "alice", exception, Stance::Support);
    }
    sdk.db
        .execute(
            "UPDATE belief_trace SET recalled = 1 WHERE belief_id IN
        (SELECT source_id FROM belief_source WHERE belief_id = ?)",
            [exception.0],
        )
        .unwrap();
    assert_eq!(status(&sdk, "visitor", exception), Active);
    assert_eq!(status(&sdk, "visitor", rule), Hypothesis);
}
