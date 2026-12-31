use super::context::{check_visible, context, preference};
use super::reflection::{EMPTY, Fake, USAGE};
use super::*;
use BeliefStatus::{Active, Contested, Hypothesis};
use ConsolidationResult::{Applied, Failed, Invalid, NoProposal, Rejected};
use serde_json::{Value, json};

#[test]
fn fenced_merge_matches_plain_json() {
    let run = |fenced| {
        let (_dir, sdk) = setup();
        let answer = reply(&sdk, &pair(&sdk));
        let wrapped = format!("  ```json\n{answer}\n``` \n");
        step(&sdk, &Fake::new(&[if fenced { &wrapped } else { &answer }]))
    };
    let plain = run(false);
    assert!(matches!(plain, Some(Applied { .. })));
    assert_eq!(run(true), plain);
}

fn truncated(reason: &str, text: &str) -> ReflectionReply {
    ReflectionReply {
        text: text.into(),
        stop_reason: Some(reason.into()),
        usage: USAGE,
    }
}

fn truncations(sdk: &Psynive) -> u32 {
    sdk.db
        .query_row(
            "SELECT coalesce(sum(attempts), 0) FROM consolidation_truncation",
            [],
            |row| row.get(0),
        )
        .unwrap()
}

fn assert_truncation_limit(sdk: &Psynive, complete: &str) {
    let prepared = sdk.prepare_consolidation(&Cancel::new()).unwrap().unwrap();
    let fake = Fake::new(&[]);
    let before = sdk.list_model_calls().unwrap().len();
    // Even a syntactically complete answer can be cut short by the provider.
    for (attempts, reason, text) in [
        (1, "max_tokens", "{"),
        (2, "length", complete),
        (0, "max_tokens", complete),
    ] {
        assert_eq!(
            sdk.prepare_consolidation(&Cancel::new()).unwrap().unwrap(),
            prepared
        );
        fake.replies
            .borrow_mut()
            .push_back(Ok(truncated(reason, text)));
        assert_eq!(
            step(sdk, &fake),
            Some(Failed(ApiErrorKind::InvalidResponse))
        );
        assert_eq!(truncations(sdk), attempts);
    }
    assert_eq!(sdk.state_version().unwrap(), prepared.base_version());
    let calls = sdk.list_model_calls().unwrap();
    assert_eq!(calls.len(), before + 3);
    for call in &calls[before..] {
        assert_eq!(call.outcome, "failed");
        assert_eq!(call.input_tokens, USAGE.input_tokens);
        assert_eq!(call.output_tokens, USAGE.output_tokens);
        assert_eq!(call.cached_input_tokens, USAGE.cached_input_tokens);
        assert_eq!(call.reasoning_output_tokens, USAGE.reasoning_output_tokens);
    }
}

#[test]
fn limits_truncated_merges_after_reopening() {
    let (dir, sdk) = setup();
    let answer = reply(&sdk, &pair(&sdk));
    drop(sdk);
    let sdk = Psynive::open(dir.path()).unwrap();
    assert_truncation_limit(&sdk, &answer);
    assert_eq!(step(&sdk, &Fake::new(&[])), None);
}

#[test]
fn third_billable_empty_response_marks_merge_considered() {
    let (_dir, sdk) = setup();
    pair(&sdk);
    let fake = Fake::new(&[]);
    let usage = TokenUsage {
        output_tokens: Some(128_000),
        ..USAGE
    };
    for attempts in [1, 2, 0] {
        fake.replies.borrow_mut().push_back(Err(ApiError {
            kind: ApiErrorKind::InvalidResponse,
            usage,
        }));
        let run = sdk
            .run_consolidation_step(&fake, &Cancel::new())
            .unwrap()
            .unwrap();
        assert_eq!(run.result, Failed(ApiErrorKind::InvalidResponse));
        assert_eq!(run.usage, usage);
        assert_eq!(truncations(&sdk), attempts);
    }
    assert_eq!(step(&sdk, &fake), None);
    let calls = sdk.list_model_calls().unwrap();
    assert_eq!(calls.len(), 3);
    for call in calls {
        assert_eq!(call.outcome, "failed");
        assert_eq!(call.output_tokens, usage.output_tokens);
    }
}

fn reserve(sdk: &Psynive) -> ConsolidationLease {
    let AcquireConsolidation::Acquired(lease) = sdk
        .acquire_consolidation_lease(u32::MAX, Duration::ZERO, &Cancel::new())
        .unwrap()
    else {
        panic!("no lease")
    };
    lease
}

#[test]
fn nonbillable_or_unowned_empty_responses_leave_truncation_count_unchanged() {
    let (_dir, sdk) = setup();
    pair(&sdk);
    let prepare = || sdk.prepare_consolidation(&Cancel::new()).unwrap().unwrap();
    let material = prepare();
    let outcome = LeaseOutcome::Reply(truncated("length", NONE));
    sdk.commit_consolidation_lease(&reserve(&sdk), &outcome, "test")
        .unwrap();
    assert_eq!(truncations(&sdk), 1);
    for output_tokens in [None, Some(128_000)] {
        let lease = reserve(&sdk);
        if output_tokens.is_some() {
            lease.token().abort(&sdk.db).unwrap();
        }
        let usage = TokenUsage {
            output_tokens,
            ..USAGE
        };
        let outcome = LeaseOutcome::Failed(ApiError {
            kind: ApiErrorKind::InvalidResponse,
            usage,
        });
        let run = sdk
            .commit_consolidation_lease(&lease, &outcome, "test")
            .unwrap();
        assert_eq!(run.result, Failed(ApiErrorKind::InvalidResponse));
        assert_eq!(run.usage, usage);
        assert_eq!(truncations(&sdk), 1);
        assert_eq!(prepare(), material);
    }
}

#[test]
fn forgetting_clears_exception_truncations() {
    let (_dir, sdk) = setup();
    let (original, _) = exception::broad(&sdk);
    exception::bundle(&sdk, original);
    let fake = Fake::new(&[]);
    fake.replies
        .borrow_mut()
        .push_back(Ok(truncated("length", NONE)));
    assert_eq!(
        step(&sdk, &fake),
        Some(Failed(ApiErrorKind::InvalidResponse))
    );
    assert_eq!(truncations(&sdk), 1);
    let forgotten = sdk.list_traces("alice").unwrap()[0].input_id;
    sdk.forget_execute("alice", &[forgotten], &Cancel::new())
        .unwrap();
    assert_eq!(truncations(&sdk), 0);
}

#[test]
fn complete_reply_clears_truncations_after_reopening() {
    let (dir, sdk) = setup();
    pair(&sdk);
    let fake = Fake::new(&[NONE]);
    fake.replies
        .borrow_mut()
        .push_front(Ok(truncated("length", NONE)));
    assert_eq!(
        step(&sdk, &fake),
        Some(Failed(ApiErrorKind::InvalidResponse))
    );
    drop(sdk);
    let sdk = Psynive::open(dir.path()).unwrap();
    assert_eq!(truncations(&sdk), 1);
    assert_eq!(step(&sdk, &fake), Some(NoProposal));
    assert_eq!(truncations(&sdk), 0);
}

#[test]
fn answering_a_changed_merge_clears_only_its_own_truncations() {
    let (_dir, sdk) = setup();
    pair(&sdk);
    let fake = Fake::new(&[]);
    let truncate = || {
        fake.replies
            .borrow_mut()
            .push_back(Ok(truncated("length", NONE)));
        assert_eq!(
            step(&sdk, &fake),
            Some(Failed(ApiErrorKind::InvalidResponse))
        );
    };
    truncate();
    truncate();
    source(&sdk, "carol");
    truncate();
    assert_eq!(truncations(&sdk), 3);
    let changed = sdk.prepare_consolidation(&Cancel::new()).unwrap().unwrap();
    assert_eq!(
        sdk.apply_consolidation_reply(&changed, NONE).unwrap(),
        NoProposal
    );
    assert_eq!(truncations(&sdk), 2);
}

#[test]
fn stale_or_unowned_truncations_are_rejected_without_counting() {
    let (_dir, sdk) = setup();
    pair(&sdk);
    let prepare = || sdk.prepare_consolidation(&Cancel::new()).unwrap().unwrap();
    let material = prepare();
    let outcome = LeaseOutcome::Reply(truncated("length", NONE));
    let lost = reserve(&sdk);
    let stale = reserve(&sdk);
    let finish = |lease: &ConsolidationLease| {
        let run = sdk
            .commit_consolidation_lease(lease, &outcome, "test")
            .unwrap();
        assert_eq!(run.usage, USAGE);
        assert_eq!(truncations(&sdk), 0);
        run.result
    };
    assert_eq!(finish(&lost), Rejected(Rejection::LeaseLost));
    assert_eq!(prepare(), material);
    assert_eq!(
        sdk.apply_consolidation_reply(&material, NONE).unwrap(),
        NoProposal
    );
    assert_eq!(finish(&stale), Rejected(Rejection::StaleMaterial));
    let (_dir, other) = setup();
    pair(&other);
    let old = reserve(&other);
    apply(&other, &traces(&other, "bob"), vec![]);
    assert!(matches!(
        other
            .commit_consolidation_lease(&old, &outcome, "test")
            .unwrap()
            .result,
        Rejected(Rejection::StaleVersion { .. })
    ));
    assert_eq!(finish(&lost), Rejected(Rejection::LeaseLost));
}

#[test]
fn denied_consolidation_retries_same_input() {
    let (_dir, sdk) = setup();
    pair(&sdk);
    let fake = Fake::new(&[NONE]);
    fake.permitted.set(false);
    let Some(run) = sdk.run_consolidation_step(&fake, &Cancel::new()).unwrap() else {
        panic!()
    };
    assert_eq!(run.result, ConsolidationResult::NotPermitted);
    assert!(fake.requests.borrow().is_empty());
    assert!(sdk.list_model_calls().unwrap().is_empty());
    fake.permitted.set(true);
    assert_eq!(step(&sdk, &fake), Some(NoProposal));
    let rows = sdk.list_model_calls().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].kind, ModelCallKind::Consolidation);
    assert_eq!(rows[0].partner_id, None);
    assert_eq!(rows[0].outcome, "no_proposal");
}

const RULE: &str =
    "相談では、条件を細かく尋ねる前に、候補を見せるほうが、相手が考えやすいことが多い";
const NONE: &str = r#"{"create":[]}"#;

pub(super) fn traces(sdk: &Psynive, partner: &str) -> [TraceId; 3] {
    let start = sdk.list_traces(partner).unwrap().len();
    std::array::from_fn(|i| {
        sdk.record_utterance(
            &UtteranceInput {
                session_id: format!("s{}", start + i),
                occurred_at: (start + i) as i64 * 86_400_000,
                dedupe_key: None,
                ..utterance(partner)
            },
            &Cancel::new(),
        )
        .unwrap()
        .trace_id
    })
}

pub(super) fn source(sdk: &Psynive, partner: &str) -> BeliefId {
    let ids = traces(sdk, partner);
    let statement =
        format!("{partner} は、質問に細かく答えていくより、候補を見ながら考えるほうが進めやすい");
    apply(
        sdk,
        &ids,
        vec![create(ProposedScope::Partner, &statement, &ids)],
    )[0]
}

pub(super) fn pair(sdk: &Psynive) -> [BeliefId; 2] {
    ["alice", "bob"].map(|p| source(sdk, p))
}

pub(super) fn step(sdk: &Psynive, fake: &Fake) -> Option<ConsolidationResult> {
    sdk.run_consolidation_step(fake, &Cancel::new())
        .unwrap()
        .map(|run| {
            assert_eq!(run.usage, USAGE);
            run.result
        })
}

fn sources(sdk: &Psynive, ids: &[BeliefId]) -> Vec<String> {
    let offered = candidates(sdk);
    ids.iter()
        .map(|id| {
            format!(
                "b{}",
                offered
                    .iter()
                    .position(|(candidate, _)| candidate == id)
                    .unwrap_or(offered.len())
                    + 1
            )
        })
        .collect()
}

pub(super) fn reply(sdk: &Psynive, ids: &[BeliefId]) -> String {
    json!({"create":[{"statement":RULE,"sources":sources(sdk,ids)}]}).to_string()
}

pub(super) fn merge(sdk: &Psynive, ids: &[BeliefId]) -> BeliefId {
    let fake = Fake::new(&[&reply(sdk, ids)]);
    let Some(Applied { created }) = step(sdk, &fake) else {
        panic!("expected consolidation")
    };
    assert_eq!(created.len(), 1);
    created[0]
}

fn status(sdk: &Psynive, partner: &str, id: BeliefId) -> BeliefStatus {
    sdk.list_beliefs(partner)
        .unwrap()
        .into_iter()
        .find(|b| b.id == id)
        .unwrap()
        .status
}

#[test]
fn recalled_support_needs_a_fresh_confirmation_here_and_in_merges() {
    let (_dir, sdk) = setup();
    let old = traces(&sdk, "alice");
    apply(&sdk, &old, vec![]);
    let new = traces(&sdk, "alice");
    let alice = apply(
        &sdk,
        &[new[0]],
        vec![create(
            ProposedScope::Partner,
            "alice は、候補を見て考える",
            &old,
        )],
    )[0];
    assert_eq!(status(&sdk, "alice", alice), BeliefStatus::Hypothesis);
    let early = traces(&sdk, "carol");
    apply(&sdk, &early, vec![]);
    let late = traces(&sdk, "carol");
    let carol = BeliefId(alice.0 + 1);
    apply(
        &sdk,
        &[late[0]],
        vec![
            create(ProposedScope::Partner, "carol は、候補を見て考える", &early),
            link(carol, &[late[0]], Stance::Support),
        ],
    );
    assert_eq!(status(&sdk, "carol", carol), BeliefStatus::Hypothesis);
    apply(
        &sdk,
        &[new[1]],
        vec![link(alice, &[new[0]], Stance::Support)],
    );
    assert_eq!(status(&sdk, "alice", alice), BeliefStatus::Hypothesis);
    apply(
        &sdk,
        &[new[2]],
        vec![link(alice, &[new[2]], Stance::Support)],
    );
    assert_eq!(status(&sdk, "alice", alice), BeliefStatus::Active);
    let rule = merge(&sdk, &[alice, source(&sdk, "bob")]);
    assert_eq!(status(&sdk, "bob", rule), BeliefStatus::Active);
    let confirming = sdk
        .list_traces("alice")
        .unwrap()
        .into_iter()
        .find(|t| t.trace_id == new[2])
        .unwrap()
        .input_id;
    sdk.forget_execute("alice", &[confirming], &Cancel::new())
        .unwrap();
    assert_eq!(status(&sdk, "alice", alice), BeliefStatus::Hypothesis);
    assert_eq!(status(&sdk, "bob", rule), BeliefStatus::Hypothesis);
}

fn visible(sdk: &Psynive, partner: &str, id: BeliefId) -> bool {
    context(sdk, partner, "").beliefs.iter().any(|b| b.id == id)
}

pub(super) fn replace(sdk: &Psynive, id: BeliefId) -> InputId {
    let ids = traces(sdk, "alice");
    let op = Operation::CreateBelief {
        scope: ProposedScope::Partner,
        statement: "alice は、候補を見る前に質問に答えるほうが考えやすい".into(),
        replaces: Some(id),
        links: links(&ids[..1], Stance::Support),
    };
    let new = apply(sdk, &ids[..1], vec![op])[0];
    apply(sdk, &ids[1..], vec![link(new, &ids[1..], Stance::Support)]);
    sdk.list_traces("alice").unwrap().last().unwrap().input_id
}

fn reflect(sdk: &Psynive, id: BeliefId) -> Option<()> {
    traces(sdk, "carol");
    let fake = Fake::new(&[EMPTY]);
    assert_eq!(fake.run(sdk).result, ReflectionResult::NoProposal);
    let input = &fake.requests.borrow()[0].input;
    let statement = sdk
        .list_beliefs("carol")
        .unwrap()
        .into_iter()
        .find(|b| b.id == id)?
        .statement;
    section(input, "beliefs")
        .contains(&format!("- kind: `rule`\n\n```text\n{statement}\n```"))
        .then_some(())
}

#[test]
fn only_changed_inputs_with_enough_backing_are_sent_and_failures_retry() {
    let (_dir, sdk) = setup();
    source(&sdk, "bob");
    let mut fake = Fake::new(&[NONE, NONE]);
    assert_eq!(step(&sdk, &fake), None);
    source(&sdk, "bob");
    source(&sdk, "alice");
    let required_bytes = sdk
        .prepare_consolidation(&Cancel::new())
        .unwrap()
        .unwrap()
        .request()
        .size();
    fake.limit = 1;
    let before_version = version(&sdk);
    let before_calls = sdk.list_model_calls().unwrap();
    let error = sdk
        .run_consolidation_step(&fake, &Cancel::new())
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        format!(
            "consolidation input needs {required_bytes} bytes, above the generator limit of 1 bytes; no model was called"
        )
    );
    assert!(matches!(
        error,
        Error::ConsolidationInputTooLarge {
            required_bytes: bytes,
            limit_bytes: 1,
        } if bytes == required_bytes
    ));
    assert_eq!(version(&sdk), before_version);
    assert_eq!(sdk.list_model_calls().unwrap(), before_calls);
    assert!(fake.requests.borrow().is_empty());
    fake.limit = u32::MAX;
    fake.replies.borrow_mut().push_front(Err(ApiError {
        kind: ApiErrorKind::Timeout,
        usage: USAGE,
    }));
    let before = version(&sdk);
    assert_eq!(step(&sdk, &fake), Some(Failed(ApiErrorKind::Timeout)));
    assert_eq!(step(&sdk, &fake), Some(NoProposal));
    assert_eq!(step(&sdk, &fake), None);
    assert_eq!(version(&sdk), before);
    assert!(sdk.list_consolidation_events().unwrap().is_empty());
    source(&sdk, "carol");
    assert_eq!(step(&sdk, &fake), Some(NoProposal));
    let requests = fake.requests.borrow();
    assert_eq!(requests.len(), 3);
    let request = &requests[0];
    assert_eq!((request.open_beliefs, request.target_utterances), (3, 0));
    assert_eq!(
        request.instructions,
        include_str!("../prompts/consolidation_instructions.md")
    );
    assert!(section(&request.input, "rules").is_empty());
    let candidates = section(&request.input, "candidates");
    assert!(candidates.starts_with("\n### b1\n\n- partner: `p2`\n- backing: 1\n\n```text\nbob は、質問に細かく答えていくより、候補を見ながら考えるほうが進めやすい\n```\n"));
    assert!(candidates.contains("### b2\n\n- partner: `p2`"));
    assert!(candidates.contains("### b3\n\n- partner: `p1`"));
}

#[test]
fn seed_statements_are_sent_in_order_or_as_an_empty_list() {
    for beliefs in [vec!["Z".into(), "A".into()], vec![]] {
        let dir = tempdir().unwrap();
        let sdk = Psynive::open(dir.path()).unwrap();
        let seed = Seed { beliefs, ..seed() };
        sdk.import_seed(&seed).unwrap();
        pair(&sdk);
        let fake = Fake::new(&[NONE]);
        assert_eq!(step(&sdk, &fake), Some(NoProposal));
        let requests = fake.requests.borrow();
        assert_eq!(
            section(&requests[0].input, "seeds"),
            blocks(&seed.beliefs.iter().map(String::as_str).collect::<Vec<_>>())
        );

        assert_eq!(requests[0].open_beliefs, 2);
    }
}

#[test]
fn unchanged_candidates_with_seeds_skip_the_second_call() {
    let (_dir, sdk) = setup();
    pair(&sdk);
    let fake = Fake::new(&[NONE]);
    assert_eq!(step(&sdk, &fake), Some(NoProposal));
    assert_eq!(step(&sdk, &fake), None);
    assert_eq!(fake.requests.borrow().len(), 1);
}

#[test]
fn consolidation_input_above_the_limit_skips_generation() {
    let (_dir, sdk) = setup();
    pair(&sdk);
    let required_bytes = sdk
        .prepare_consolidation(&Cancel::new())
        .unwrap()
        .unwrap()
        .request()
        .size();
    let mut fake = Fake::new(&[]);
    fake.limit = (required_bytes - 1) as u32;
    let error = sdk
        .run_consolidation_step(&fake, &Cancel::new())
        .unwrap_err();
    assert!(matches!(
        error,
        Error::ConsolidationInputTooLarge {
            required_bytes: bytes,
            limit_bytes,
        } if bytes == required_bytes && limit_bytes == fake.limit
    ));
    assert!(fake.requests.borrow().is_empty());
}

#[test]
fn consolidation_input_at_the_limit_calls_the_model() {
    let (_dir, sdk) = setup();
    pair(&sdk);
    let required_bytes = sdk
        .prepare_consolidation(&Cancel::new())
        .unwrap()
        .unwrap()
        .request()
        .size();
    let mut fake = Fake::new(&[NONE]);
    fake.limit = required_bytes as u32;

    assert_eq!(step(&sdk, &fake), Some(NoProposal));
    assert_eq!(fake.requests.borrow().len(), 1);
    assert_eq!(sdk.list_model_calls().unwrap().len(), 1);
}

fn overlapping_sources(sdk: &Psynive) -> Vec<BeliefId> {
    let t = traces(sdk, "alice");
    apply(
        sdk,
        &t,
        vec![
            create(ProposedScope::Partner, "one", &t),
            create(ProposedScope::Partner, "two", &t),
        ],
    )
}

fn candidates(sdk: &Psynive) -> Vec<(BeliefId, u32)> {
    let material = sdk.prepare_consolidation(&Cancel::new()).unwrap().unwrap();
    material.candidates()
}

fn active_and_hypothesis(sdk: &Psynive) -> [BeliefId; 2] {
    let active = source(sdk, "alice");
    let t = traces(sdk, "alice");
    let hypothesis = apply(
        sdk,
        &t[..2],
        vec![
            link(active, &t[..1], Stance::Support),
            create(ProposedScope::Partner, "another topic", &t[1..2]),
        ],
    )[0];
    apply(
        sdk,
        &t[2..],
        vec![link(hypothesis, &t[2..], Stance::Support)],
    );
    assert_eq!(status(sdk, "alice", hypothesis), Hypothesis);
    [active, hypothesis]
}

#[test]
fn a_hypothesis_completes_two_units_and_both_sources_stay_merged() {
    let (_dir, sdk) = setup();
    let ids = active_and_hypothesis(&sdk);
    assert_eq!(candidates(&sdk), [(ids[0], 1), (ids[1], 0)]);
    let id = merge(&sdk, &ids);
    assert_eq!(status(&sdk, "visitor", id), Active);
    assert_eq!(sdk.belief_sources(id).unwrap(), ids);
    let fresh = pair(&sdk);
    assert_eq!(candidates(&sdk), fresh.map(|id| (id, 1)));
}

#[test]
fn forgetting_later_support_on_a_hypothesis_weakens_the_merge() {
    let (_dir, sdk) = setup();
    let ids = active_and_hypothesis(&sdk);
    let id = merge(&sdk, &ids);
    let input = sdk.list_traces("alice").unwrap()[5].input_id;
    sdk.forget_execute("alice", &[input], &Cancel::new())
        .unwrap();
    assert_eq!(status(&sdk, "visitor", id), Hypothesis);
}

#[test]
fn hypotheses_alone_are_rejected_even_with_two_combined_units() {
    let (_dir, sdk) = setup();
    let ids = ["one", "two", "three"].map(|statement| {
        let t = traces(&sdk, "alice");
        apply(
            &sdk,
            &t,
            vec![create(ProposedScope::Partner, statement, &t[..2])],
        )[0]
    });
    source(&sdk, "alice");
    let fake = Fake::new(&[&reply(&sdk, &ids)]);
    assert_eq!(
        step(&sdk, &fake),
        Some(Rejected(Rejection::InsufficientBacking))
    );
    assert!(sdk.list_consolidation_events().unwrap().is_empty());
    assert!(sdk.prepare_consolidation(&Cancel::new()).unwrap().is_none());
}

#[test]
fn hypotheses_need_confirmation_and_an_active_candidate_for_the_same_partner() {
    let (_dir, sdk) = setup();
    let old = traces(&sdk, "alice");
    apply(&sdk, &old, vec![]);
    let new = traces(&sdk, "alice");
    apply(
        &sdk,
        &new,
        vec![create(ProposedScope::Partner, "recalled", &old)],
    );
    let t = traces(&sdk, "carol");
    apply(
        &sdk,
        &t,
        vec![create(ProposedScope::Partner, "alone", &t[..1])],
    );
    let ids = pair(&sdk);
    assert_eq!(candidates(&sdk), ids.map(|id| (id, 1)));
}

#[test]
fn an_opposed_hypothesis_is_not_a_candidate() {
    let (_dir, sdk) = setup();
    let active = source(&sdk, "alice");
    let t = traces(&sdk, "alice");
    let hypothesis = apply(
        &sdk,
        &t,
        vec![create(ProposedScope::Partner, "refuted", &t[..1])],
    )[0];
    let t = traces(&sdk, "alice");
    apply(&sdk, &t, vec![link(hypothesis, &t, Stance::Counter)]);
    let t = traces(&sdk, "alice");
    apply(
        &sdk,
        &t,
        vec![
            link(hypothesis, &t[..1], Stance::Support),
            link(active, &t[1..], Stance::Support),
        ],
    );
    assert_eq!(status(&sdk, "alice", hypothesis), Hypothesis);
    let bob = source(&sdk, "bob");
    assert_eq!(candidates(&sdk), [(active, 1), (bob, 1)]);
}

#[test]
fn two_single_unit_sources_from_one_partner_can_establish_a_rule() {
    let (_dir, sdk) = setup();
    let ids = [source(&sdk, "alice"), source(&sdk, "alice")];
    assert_eq!(candidates(&sdk), ids.map(|id| (id, 1)));
    let id = merge(&sdk, &ids);
    assert_eq!(status(&sdk, "visitor", id), Active);
}

#[test]
fn overlapping_sources_are_underbacked_and_rejection_is_remembered() {
    let (_dir, sdk) = setup();
    let ids = overlapping_sources(&sdk);
    assert!(sdk.prepare_consolidation(&Cancel::new()).unwrap().is_none());
    assert_eq!(step(&sdk, &Fake::new(&[])), None);
    source(&sdk, "bob");
    let before = (version(&sdk), sdk.list_beliefs("alice").unwrap());
    let fake = Fake::new(&[&reply(&sdk, &ids)]);
    assert_eq!(
        step(&sdk, &fake),
        Some(Rejected(Rejection::InsufficientBacking))
    );
    assert_eq!(before, (version(&sdk), sdk.list_beliefs("alice").unwrap()));
    assert!(sdk.list_consolidation_events().unwrap().is_empty());
    assert_eq!(step(&sdk, &fake), None);
}

#[test]
fn combined_support_rising_without_a_backing_change_is_reconsidered() {
    let (_dir, sdk) = setup();
    let active = source(&sdk, "alice");
    let t = traces(&sdk, "alice");
    let hypothesis = apply(
        &sdk,
        &t[..1],
        vec![create(ProposedScope::Partner, "another topic", &t[..1])],
    )[0];
    source(&sdk, "bob");
    let ids = [active, hypothesis];
    assert_eq!(
        step(&sdk, &Fake::new(&[&reply(&sdk, &ids)])),
        Some(Rejected(Rejection::InsufficientBacking))
    );
    assert_eq!(step(&sdk, &Fake::new(&[])), None);
    apply(&sdk, &t[1..], vec![link(active, &t[1..], Stance::Support)]);
    assert_eq!(status(&sdk, "alice", hypothesis), Hypothesis);
    assert_eq!(candidates(&sdk)[..2], [(active, 1), (hypothesis, 0)]);
    let id = merge(&sdk, &ids);
    assert_eq!(status(&sdk, "visitor", id), Active);
}

#[test]
fn one_underbacked_rule_rejects_the_entire_batch() {
    let (_dir, sdk) = setup();
    let valid = pair(&sdk);
    let invalid = overlapping_sources(&sdk);
    let text = json!({"create":[
        {"statement":"valid","sources":sources(&sdk,&valid)},
        {"statement":"invalid","sources":sources(&sdk,&invalid)}
    ]})
    .to_string();
    let before = version(&sdk);
    let fake = Fake::new(&[&text]);
    assert_eq!(
        step(&sdk, &fake),
        Some(Rejected(Rejection::InsufficientBacking))
    );
    assert_eq!(version(&sdk), before);
    assert!(sdk.list_consolidation_events().unwrap().is_empty());
    assert_eq!(sdk.list_beliefs("visitor").unwrap().len(), 1);
}

#[test]
fn a_two_unit_source_allows_another_source_from_the_same_partner() {
    let (_dir, sdk) = setup();
    let ids = [source(&sdk, "alice"), source(&sdk, "alice")];
    add(&sdk, "alice", ids[1], Stance::Support);
    let id = merge(&sdk, &ids);
    assert_eq!(sdk.belief_sources(id).unwrap(), ids);
}

#[test]
fn global_status_history_and_stale_reflection() {
    let (_dir, sdk) = setup();
    let ids = pair(&sdk);
    let pending = traces(&sdk, "carol");
    let proposal = Proposal {
        id: ProposalId::new(),
        base_version: sdk.state_version().unwrap(),
        reviewed_trace_ids: pending.to_vec(),
        read_inputs: Vec::new(),
        operations: vec![],
    };
    let id = merge(&sdk, &ids);
    assert_eq!(sdk.belief_sources(id).unwrap(), ids);
    assert_eq!(status(&sdk, "carol", id), Active);
    assert!(visible(&sdk, "carol", id));
    assert_eq!(sdk.state_version().unwrap(), proposal.base_version + 1);
    assert!(matches!(
        sdk.apply_proposal(&proposal).unwrap(),
        ApplyOutcome::Rejected(Rejection::StaleVersion { .. })
    ));
    let events = sdk.list_consolidation_events().unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].state_version, proposal.base_version + 1);
    assert!(events[0].created_at > 0);
    assert_eq!(
        events[0].changes,
        [ConsolidationChange {
            exception_of: None,
            recognized: false,
            belief_id: id,
            sources: ids.to_vec()
        }]
    );
    assert_eq!(sdk.list_evolution_events().unwrap().len(), 2);
    assert!(reflect(&sdk, id).is_some());
}

#[test]
fn losing_a_source_hides_the_hypothesis_until_the_replacement_weakens() {
    let (_dir, sdk) = setup();
    let ids = pair(&sdk);
    let id = merge(&sdk, &ids);
    let support = replace(&sdk, ids[0]);
    for p in ["alice", "bob", "carol"] {
        assert_eq!(status(&sdk, p, id), Hypothesis);
        assert!(!visible(&sdk, p, id));
        assert!(context(&sdk, p, "").withheld.is_empty());
    }
    assert_eq!(reflect(&sdk, id), None);
    sdk.forget_execute("alice", &[support], &Cancel::new())
        .unwrap();
    assert_eq!(status(&sdk, "bob", id), Active);
    assert!(visible(&sdk, "alice", id));
}

#[test]
fn three_sources_withhold_only_for_the_departing_partner() {
    for contested in [false, true] {
        let (_dir, sdk) = setup();
        let ids = ["alice", "bob", "carol"].map(|p| source(&sdk, p));
        let id = merge(&sdk, &ids);
        if contested {
            let t = traces(&sdk, "alice");
            apply(&sdk, &t, vec![link(ids[0], &t, Stance::Counter)]);
        } else {
            replace(&sdk, ids[0]);
        }
        assert_eq!(status(&sdk, "alice", id), Contested);
        assert!(!visible(&sdk, "alice", id));
        assert_eq!(context(&sdk, "alice", "").withheld, [id]);
        assert!(visible(&sdk, "bob", id));
        assert!(visible(&sdk, "dan", id));
    }
}

#[test]
fn forgetting_removes_only_merges_shown_the_source_or_unused_candidate() {
    for partner in ["alice", "carol"] {
        let (_dir, sdk) = setup();
        let [a, b] = pair(&sdk);
        let c = source(&sdk, "carol");
        let first = merge(&sdk, &[a, b]);
        let t = traces(&sdk, "bob");
        apply(&sdk, &t, vec![link(first, &t, Stance::Support)]);
        let d = source(&sdk, "dan");
        let e = source(&sdk, "erin");
        let fake = Fake::new(&[&reply(&sdk, &[d, e])]);
        let Some(Applied { created }) = step(&sdk, &fake) else {
            panic!()
        };
        let input = &fake.requests.borrow()[0].input;
        assert_eq!(section(input, "rules"), blocks(&[RULE]));
        assert_eq!(section(input, "candidates").matches("### b").count(), 3);

        // The second merge also saw carol. Only the first saw alice directly.
        let forgotten = sdk.list_traces(partner).unwrap()[0].input_id;
        let cancel = Cancel::new();
        let preview = sdk.forget_preview(partner, &[forgotten], &cancel).unwrap();
        if partner == "alice" {
            assert_eq!(preview.beliefs, [a, first]);
        } else {
            assert_eq!(preview.beliefs, [c, first, created[0]]);
        }
        assert_eq!(preview.links, 6);
        let report = sdk.forget_execute(partner, &[forgotten], &cancel).unwrap();
        assert_eq!(
            (report.beliefs, report.links, report.traces),
            (preview.beliefs.len(), preview.links, preview.traces.len())
        );
        assert!(sdk.belief_sources(first).unwrap().is_empty());
        let other = if partner == "alice" { c } else { d };
        let next = merge(&sdk, &[b, other]);
        assert_eq!(sdk.belief_sources(next).unwrap(), [b, other]);
        let events = sdk.list_consolidation_events().unwrap();
        assert_eq!(events.len(), 3);
        assert!(
            events
                .windows(2)
                .all(|p| p[0].state_version < p[1].state_version)
        );
    }
}

#[test]
fn malformed_and_rejected_replies_are_atomic_and_remembered() {
    for case in 0..13 {
        let (_dir, sdk) = setup();
        let [a, b] = pair(&sdk);
        let other = source(&sdk, "alice");
        let text = match case {
            0 => reply(&sdk,&[a]),
            1 => json!({"create":[{"statement":"　 ","sources":sources(&sdk,&[a,b])}]}).to_string(),
            2 => json!({"create":[{"statement":"文".repeat(501),"sources":sources(&sdk,&[a,b])}]}).to_string(),
            11 => json!({"create":[{"statement":"前\n後","sources":sources(&sdk,&[a,b])}]}).to_string(),
            12 => json!({"create":[{"statement":"前\r後","sources":sources(&sdk,&[a,b])}]}).to_string(),
            3 => reply(&sdk,&[]),
            4 => reply(&sdk,&[a,BeliefId(1)]),
            5 => reply(&sdk,&[a,b,a]),
            6 => json!({"create":[{"statement":RULE,"sources":sources(&sdk,&[a,b])},{"statement":RULE,"sources":sources(&sdk,&[other,b])}]}).to_string(),
            7 => json!({"create":[{"statement":RULE,"sources":sources(&sdk,&[a,b]),"extra":1}]}).to_string(),
            8 => "[[]]".into(),
            9 => json!({"create":[[RULE,["b1","b2"]]]}).to_string(),
            _ => "{}".into(),
        };
        let before = (version(&sdk), sdk.list_beliefs("alice").unwrap());
        let fake = Fake::new(&[&text]);
        let result = step(&sdk, &fake).unwrap();
        match case {
            0 => assert_eq!(result, Rejected(Rejection::InsufficientBacking)),
            1 | 2 | 11 | 12 => assert_eq!(result, Rejected(Rejection::InvalidStatement)),
            _ => assert!(matches!(result, Invalid(_))),
        }
        assert_eq!(step(&sdk, &fake), None);
        assert_eq!(before, (version(&sdk), sdk.list_beliefs("alice").unwrap()));
        assert!(sdk.list_consolidation_events().unwrap().is_empty());
    }
}

#[test]
fn stale_consolidation_is_rejected_and_asked_again() {
    let (_dir, sdk) = setup();
    let sdk = std::rc::Rc::new(sdk);
    let ids = pair(&sdk);
    let before = sdk.list_beliefs("alice").unwrap();
    let other = sdk.clone();
    let mut fake = Fake::new(&[&reply(&sdk, &ids)]);
    fake.during_generate = Some(Box::new(move || {
        let t = traces(&other, "bob");
        apply(&other, &t, vec![]);
    }));
    assert!(matches!(
        step(&sdk, &fake),
        Some(Rejected(Rejection::StaleVersion { .. }))
    ));
    assert_eq!(sdk.list_beliefs("alice").unwrap(), before);
    assert!(sdk.list_consolidation_events().unwrap().is_empty());
    let calls = sdk.list_model_calls().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].outcome, "rejected");
    merge(&sdk, &ids);
}

#[test]
fn direct_opposition_contests_a_merge_without_allowing_archiving() {
    let (_dir, sdk) = setup();
    let ids = pair(&sdk);
    let id = merge(&sdk, &ids);
    for stance in [Stance::Support, Stance::Counter] {
        let t = traces(&sdk, "dan");
        apply(&sdk, &t, vec![link(id, &t, stance)]);
    }
    assert_eq!(status(&sdk, "carol", id), Contested);
    assert!(
        context(&sdk, "carol", "")
            .beliefs
            .iter()
            .any(|b| b.id == id && b.contested)
    );
    for expected in [Contested, Hypothesis] {
        let t = traces(&sdk, "bob");
        let proposal = Proposal {
            id: ProposalId::new(),
            base_version: sdk.state_version().unwrap(),
            reviewed_trace_ids: t.to_vec(),
            read_inputs: Vec::new(),
            operations: vec![Operation::ArchiveBelief { belief_id: id }],
        };
        assert_eq!(
            sdk.apply_proposal(&proposal).unwrap(),
            ApplyOutcome::Rejected(Rejection::GlobalBelief)
        );
        assert_eq!(status(&sdk, "carol", id), expected);
        if expected == Contested {
            replace(&sdk, ids[0]);
        }
    }
}

#[test]
fn multiple_merges_share_one_version_and_withheld_ids_are_ordered() {
    let (_dir, sdk) = setup();
    let [a, b] = pair(&sdk);
    let c = source(&sdk, "carol");
    let [d, e] = pair(&sdk);
    let f = source(&sdk, "carol");
    let fake = Fake::new(&[&json!({"create":[
        {"statement":RULE, "sources":sources(&sdk,&[c,b,a])},
        {"statement":"贈り物選びでは、候補を見せると相手が考えやすいことが多い", "sources":sources(&sdk,&[d,e,f])}
    ]})
    .to_string()]);
    let before = version(&sdk);
    let Some(Applied { created }) = step(&sdk, &fake) else {
        panic!()
    };
    assert_eq!(created.len(), 2);
    assert_eq!(version(&sdk), before + 1);
    assert_eq!(sdk.belief_sources(created[0]).unwrap(), [a, b, c]);
    assert_eq!(
        sdk.list_consolidation_events().unwrap()[0].changes[0].sources,
        [c, b, a]
    );
    let t = traces(&sdk, "alice");
    apply(
        &sdk,
        &t,
        vec![link(d, &t, Stance::Counter), link(a, &t, Stance::Counter)],
    );
    assert_eq!(context(&sdk, "alice", "").withheld, created);
    assert!(context(&sdk, "bob", "").withheld.is_empty());
}

#[test]
fn replaced_and_global_beliefs_are_not_candidates() {
    let (_dir, sdk) = setup();
    let [a, b] = pair(&sdk);
    replace(&sdk, a);
    let t = traces(&sdk, "alice");
    let global = apply(&sdk, &t, vec![create(ProposedScope::Global, RULE, &t)])[0];
    let fake = Fake::new(&[&reply(&sdk, &[global, b])]);
    assert!(matches!(step(&sdk, &fake), Some(Invalid(_))));
    let input = &fake.requests.borrow()[0].input;
    let offered = section(input, "candidates");
    assert_eq!(offered.matches("### b").count(), 2);
    assert!(!offered.contains(RULE));
    assert_eq!(section(input, "rules"), blocks(&[RULE]));
}

#[test]
fn restored_source_still_loses_standing_and_withholds_the_merge() {
    for count in [2, 3] {
        let (_dir, sdk) = setup();
        let mut ids = pair(&sdk).to_vec();
        if count == 3 {
            ids.push(source(&sdk, "carol"));
        }
        let merged = merge(&sdk, &ids);
        assert!(visible(&sdk, "alice", merged));
        replace(&sdk, ids[0]);
        assert!(!visible(&sdk, "alice", ids[0]));
        let check = || {
            assert!(!visible(&sdk, "alice", merged));
            if count == 2 {
                assert_eq!(status(&sdk, "bob", merged), Hypothesis);
                assert!(!visible(&sdk, "bob", merged));
            } else {
                assert_eq!(context(&sdk, "alice", "").withheld, [merged]);
                assert!(visible(&sdk, "bob", merged));
            }
        };
        check();
        let later = [traces(&sdk, "alice")[0]];
        apply(&sdk, &later, vec![link(ids[0], &later, Stance::Support)]);
        assert!(visible(&sdk, "alice", ids[0]));
        check();
    }
}

#[test]
fn backing_thresholds_are_inclusive() {
    let policy = Policy::default();
    let double = EvidenceTotals {
        traces: 6,
        sessions: 6,
        span_hours: 48.0,
        weight: 3.0,
    };
    assert_eq!(policy.backing_units(&double), 2);
    for totals in [
        EvidenceTotals {
            traces: 3,
            sessions: 3,
            span_hours: 24.0,
            weight: 1.5,
        },
        EvidenceTotals {
            sessions: 5,
            ..double
        },
        EvidenceTotals {
            span_hours: 47.999,
            ..double
        },
        EvidenceTotals {
            weight: 2.999,
            ..double
        },
    ] {
        assert_eq!(policy.backing_units(&totals), 1);
    }
}

pub(super) fn add(sdk: &Psynive, partner: &str, id: BeliefId, stance: Stance) {
    let t = traces(sdk, partner);
    apply(sdk, &t, vec![link(id, &t, stance)]);
}

#[test]
fn later_support_restores_context_and_candidacy_under_a_contested_replacement() {
    let (_dir, sdk) = setup();
    let old = source(&sdk, "alice");
    add(&sdk, "alice", old, Stance::Support);
    let new = preference(&sdk, 6, "先に質問してほしい", Some(old));
    add(&sdk, "alice", new, Stance::Counter);
    assert_eq!(status(&sdk, "alice", new), Contested);
    check_visible(&sdk, &[new], &[old]);
    let fake = Fake::new(&[NONE]);
    assert_eq!(step(&sdk, &fake), None);
    assert!(fake.requests.borrow().is_empty());

    add(&sdk, "alice", old, Stance::Support);
    check_visible(&sdk, &[old, new], &[]);
    assert_eq!(step(&sdk, &fake), Some(NoProposal));
    let input = &fake.requests.borrow()[0].input;
    assert!(
        section(input, "candidates").contains(
            &sdk.list_beliefs("alice")
                .unwrap()
                .into_iter()
                .find(|b| b.id == old)
                .unwrap()
                .statement
        )
    );
}

#[test]
fn contested_replacement_opposes_the_merge_until_the_source_regains_support() {
    let (_dir, sdk) = setup();
    let ids = ["alice", "bob", "carol"].map(|p| source(&sdk, p));
    let merged = merge(&sdk, &ids);
    let new = preference(&sdk, 3, "先に質問してほしい", Some(ids[0]));
    add(&sdk, "alice", new, Stance::Counter);
    assert_eq!(status(&sdk, "alice", new), Contested);
    assert_eq!(status(&sdk, "alice", merged), Contested);
    assert_eq!(context(&sdk, "alice", "").withheld, [merged]);

    add(&sdk, "alice", ids[0], Stance::Support);
    assert_eq!(status(&sdk, "alice", merged), Active);
    assert!(visible(&sdk, "alice", merged));
}

#[test]
fn recent_counters_on_a_replacement_keep_the_source_replaced_for_the_merge() {
    let (_dir, sdk) = setup();
    let ids = ["alice", "bob", "carol"].map(|p| source(&sdk, p));
    let merged = merge(&sdk, &ids);
    let new = preference(&sdk, 3, "先に質問してほしい", Some(ids[0]));
    add(&sdk, "alice", new, Stance::Support);
    add(&sdk, "alice", new, Stance::Support);
    add(&sdk, "alice", ids[0], Stance::Support);
    add(&sdk, "alice", new, Stance::Counter);
    assert_eq!(status(&sdk, "alice", new), Contested);
    assert_eq!(status(&sdk, "alice", merged), Contested);
    assert_eq!(context(&sdk, "alice", "").withheld, [merged]);
}

#[test]
fn a_source_contested_by_recent_counters_still_dates_the_merge() {
    let (_dir, sdk) = setup();
    let [a, b] = pair(&sdk);
    add(&sdk, "alice", a, Stance::Support);
    add(&sdk, "alice", a, Stance::Support);
    let merged = merge(&sdk, &[a, b]);
    let dated = sdk.read_beliefs(Some("bob"), true).unwrap().last_support[&merged];
    add(&sdk, "alice", a, Stance::Counter);
    assert_eq!(status(&sdk, "alice", a), Contested);
    assert_eq!(status(&sdk, "bob", merged), Active);
    assert_eq!(
        sdk.read_beliefs(Some("bob"), true).unwrap().last_support[&merged],
        dated
    );
}

#[test]
fn a_later_counter_blocks_consolidation_until_supported_or_forgotten() {
    for forget in [false, true] {
        let (_dir, sdk) = setup();
        let id = source(&sdk, "alice");
        add(&sdk, "alice", id, Stance::Support);
        let counter = [traces(&sdk, "alice")[2]];
        apply(&sdk, &counter, vec![link(id, &counter, Stance::Counter)]);
        assert_eq!(status(&sdk, "alice", id), Active);
        let fake = Fake::new(&[NONE]);
        assert_eq!(step(&sdk, &fake), None);
        assert!(fake.requests.borrow().is_empty());

        if forget {
            let input = sdk.list_traces("alice").unwrap().last().unwrap().input_id;
            sdk.forget_execute("alice", &[input], &Cancel::new())
                .unwrap();
        } else {
            add(&sdk, "alice", id, Stance::Support);
        }
        assert_eq!(step(&sdk, &fake), Some(NoProposal));
        let input = &fake.requests.borrow()[0].input;
        assert!(
            section(input, "candidates").contains(
                &sdk.list_beliefs("alice")
                    .unwrap()
                    .into_iter()
                    .find(|b| b.id == id)
                    .unwrap()
                    .statement
            )
        );
    }
}

#[test]
fn counters_before_or_at_the_last_support_keep_the_source_eligible() {
    for start in [2, 1] {
        let (_dir, sdk) = setup();
        let a = preference(&sdk, start, "候補を先に見たい", None);
        let counter = [traces(&sdk, "alice")[0]];
        apply(&sdk, &counter, vec![link(a, &counter, Stance::Counter)]);
        let b = source(&sdk, "bob");
        merge(&sdk, &[a, b]);
    }
}

#[test]
fn a_source_excluded_by_a_later_counter_invalidates_the_entire_batch() {
    let (_dir, sdk) = setup();
    let [a, b] = pair(&sdk);
    let [c, d] = ["carol", "dan"].map(|p| source(&sdk, p));
    let counter = [traces(&sdk, "alice")[0]];
    apply(&sdk, &counter, vec![link(a, &counter, Stance::Counter)]);
    let text = json!({"create":[
        {"statement":"valid","sources":sources(&sdk,&[c,d])},
        {"statement":"excluded","sources":sources(&sdk,&[a,b])}
    ]})
    .to_string();
    let fake = Fake::new(&[&text]);
    let before = version(&sdk);
    assert!(matches!(step(&sdk, &fake), Some(Invalid(_))));
    assert_eq!(version(&sdk), before);
    assert!(sdk.list_consolidation_events().unwrap().is_empty());
    assert_eq!(sdk.list_beliefs("visitor").unwrap().len(), 1);
}

#[test]
fn single_source_needs_two_units_and_loses_standing_on_replacement() {
    let (_dir, sdk) = setup();
    let a = source(&sdk, "alice");
    assert_eq!(step(&sdk, &Fake::new(&[])), None);
    add(&sdk, "alice", a, Stance::Support);
    let id = merge(&sdk, &[a]);
    assert_eq!(status(&sdk, "bob", id), Active);
    let ctx = context(&sdk, "bob", "");
    assert_eq!(ctx.beliefs[1].id, id);
    assert_eq!(ctx.beliefs[1].scope, BeliefScope::Global);
    replace(&sdk, a);
    for partner in ["alice", "bob"] {
        assert_eq!(status(&sdk, partner, id), Hypothesis);
        assert!(!visible(&sdk, partner, id));
    }
}

#[test]
fn balanced_opposition_withholds_globally_until_support_recovers() {
    let (_dir, sdk) = setup();
    let source_id = source(&sdk, "alice");
    add(&sdk, "alice", source_id, Stance::Support);
    let id = merge(&sdk, &[source_id]);

    add(&sdk, "bob", id, Stance::Counter);
    assert_eq!(status(&sdk, "visitor", id), Contested);
    for partner in ["visitor", "alice"] {
        let ctx = context(&sdk, partner, "");
        assert!(ctx.beliefs.iter().any(|b| b.id == id && b.contested));
        assert!(ctx.withheld.is_empty());
    }

    add(&sdk, "dan", id, Stance::Counter);
    assert_eq!(status(&sdk, "visitor", id), Contested);
    for partner in ["visitor", "alice"] {
        assert_eq!(context(&sdk, partner, "").withheld, [id]);
        assert!(!visible(&sdk, partner, id));
    }
    assert!(reflect(&sdk, id).is_some());

    add(&sdk, "erin", id, Stance::Support);
    assert_eq!(status(&sdk, "visitor", id), Contested);
    let ctx = context(&sdk, "visitor", "");
    assert!(ctx.withheld.is_empty());
    assert!(ctx.beliefs.iter().any(|b| b.id == id && b.contested));
    for partner in ["bob", "dan"] {
        assert_eq!(context(&sdk, partner, "").withheld, [id]);
        assert!(!visible(&sdk, partner, id));
    }
}

#[test]
fn opposition_withholds_locally_and_contests_at_half() {
    for (n, expected) in [(2, Contested), (5, Active)] {
        let (_dir, sdk) = setup();
        let ids: Vec<_> = ["a", "b", "c", "d", "e"]
            .into_iter()
            .take(n)
            .map(|p| source(&sdk, p))
            .collect();
        let id = merge(&sdk, &ids);
        add(&sdk, "other", id, Stance::Counter);
        assert_eq!(status(&sdk, "other", id), expected);
        assert_eq!(context(&sdk, "other", "").withheld, [id]);
        assert!(!visible(&sdk, "other", id));
        let ctx = context(&sdk, "visitor", "");
        assert_eq!(ctx.beliefs[1].id, id);
        assert_eq!(ctx.beliefs[1].contested, expected == Contested);
    }
}

#[test]
fn direct_support_survives_replacement_of_the_only_source() {
    for (n, expected) in [(2, Contested), (3, Active)] {
        let (_dir, sdk) = setup();
        let a = source(&sdk, "alice");
        add(&sdk, "alice", a, Stance::Support);
        let id = merge(&sdk, &[a]);
        for p in ["b", "c", "d"].into_iter().take(n) {
            add(&sdk, p, id, Stance::Support);
        }
        replace(&sdk, a);
        assert_eq!(status(&sdk, "b", id), expected);
        assert_eq!(context(&sdk, "alice", "").withheld, [id]);
    }
}

#[test]
fn forgetting_support_does_not_erase_opposition() {
    let (_dir, sdk) = setup();
    let t = traces(&sdk, "alice");
    let a = apply(
        &sdk,
        &t[..1],
        vec![create(ProposedScope::Partner, "a", &t[..1])],
    )[0];
    apply(&sdk, &t[1..], vec![link(a, &t[1..], Stance::Support)]);
    let input = sdk.list_traces("alice").unwrap()[2].input_id;
    let id = merge(&sdk, &[a, source(&sdk, "b"), source(&sdk, "c")]);
    add(&sdk, "alice", a, Stance::Counter);
    assert_eq!(status(&sdk, "alice", a), Contested);
    assert_eq!(context(&sdk, "alice", "").withheld, [id]);
    sdk.forget_execute("alice", &[input], &Cancel::new())
        .unwrap();
    assert_eq!(status(&sdk, "alice", a), Hypothesis);
    assert_eq!(context(&sdk, "alice", "").withheld, [id]);
    assert_eq!(status(&sdk, "b", id), Contested);
}

#[test]
fn host_globals_require_backing_and_cannot_be_archived() {
    for second in ["alice", "bob"] {
        let (_dir, sdk) = setup();
        let t = traces(&sdk, "alice");
        let id = apply(&sdk, &t, vec![create(ProposedScope::Global, RULE, &t)])[0];
        assert_eq!(status(&sdk, "alice", id), Hypothesis);
        assert_eq!(reflect(&sdk, id), None);
        let t = traces(&sdk, second);
        let proposal = Proposal {
            id: ProposalId::new(),
            base_version: sdk.state_version().unwrap(),
            reviewed_trace_ids: t.to_vec(),
            read_inputs: Vec::new(),
            operations: vec![Operation::ArchiveBelief { belief_id: id }],
        };
        assert_eq!(
            sdk.apply_proposal(&proposal).unwrap(),
            ApplyOutcome::Rejected(Rejection::GlobalBelief)
        );
        apply(&sdk, &t, vec![link(id, &t, Stance::Support)]);
        assert_eq!(status(&sdk, "alice", id), Active);
        add(&sdk, "dan", id, Stance::Counter);
        assert_eq!(context(&sdk, "dan", "").withheld, [id]);
        assert_eq!(status(&sdk, "alice", id), Contested);
    }
}

#[test]
fn host_globals_are_shown_as_merged_without_cascading_deletion() {
    const HOST_RULE: &str = "相手の都合を先に聞くと、話が進みやすい";
    let (_dir, sdk) = setup();
    let t = traces(&sdk, "carol");
    let global = apply(&sdk, &t, vec![create(ProposedScope::Global, HOST_RULE, &t)])[0];
    let ids = pair(&sdk);
    let fake = Fake::new(&[&reply(&sdk, &ids)]);
    let Some(Applied { created }) = step(&sdk, &fake) else {
        panic!("expected consolidation")
    };
    let input = &fake.requests.borrow()[0].input;
    assert_eq!(section(input, "rules"), blocks(&[HOST_RULE]));

    let carol = sdk.list_traces("carol").unwrap()[0].input_id;
    sdk.forget_execute("carol", &[carol], &Cancel::new())
        .unwrap();
    let left: Vec<_> = sdk
        .list_beliefs("visitor")
        .unwrap()
        .into_iter()
        .map(|b| b.id)
        .collect();
    assert!(!left.contains(&global));
    assert!(left.contains(&created[0]));
}

#[test]
fn backing_change_resubmits_the_same_ids() {
    let (_dir, sdk) = setup();
    let [a, _] = pair(&sdk);
    let fake = Fake::new(&[NONE, NONE]);
    assert_eq!(step(&sdk, &fake), Some(NoProposal));
    assert_eq!(step(&sdk, &fake), None);
    add(&sdk, "alice", a, Stance::Support);
    assert_eq!(step(&sdk, &fake), Some(NoProposal));
    assert_eq!(step(&sdk, &fake), None);
    for (request, units) in fake.requests.borrow().iter().zip([1, 2]) {
        assert!(section(&request.input, "candidates").contains(&format!("- backing: {units}")));
    }
}

#[test]
fn overlapping_ledgers_count_each_trace_once_per_stance() {
    let (_dir, sdk) = setup();
    let [a, b] = pair(&sdk);
    let c = source(&sdk, "c");
    let id = merge(&sdk, &[a, b, c]);
    let first: Vec<_> = sdk
        .list_traces("alice")
        .unwrap()
        .iter()
        .map(|t| t.trace_id)
        .collect();
    let second = traces(&sdk, "alice");
    // Six supports on the source, three repeated and three opposed on the global.
    apply(
        &sdk,
        &second,
        vec![
            link(a, &second, Stance::Support),
            link(id, &first, Stance::Support),
            link(id, &second, Stance::Counter),
        ],
    );
    assert_eq!(context(&sdk, "alice", "").withheld, [id]);
    assert_eq!(status(&sdk, "b", id), Contested);
    // All six source supports must still count, including the three opposed above.
    let more = traces(&sdk, "alice");
    apply(&sdk, &more, vec![link(a, &more[..1], Stance::Support)]);
    assert_eq!(status(&sdk, "b", id), Active);
    assert!(visible(&sdk, "alice", id));
}

#[test]
fn combined_source_opposition_rejects_the_entire_batch() {
    let (_dir, sdk) = setup();
    let counters = traces(&sdk, "alice");
    let t = traces(&sdk, "alice");
    let ids = apply(
        &sdk,
        &t,
        vec![
            create(ProposedScope::Partner, "one", &t),
            create(ProposedScope::Partner, "two", &t),
        ],
    );
    apply(
        &sdk,
        &counters,
        vec![
            link(ids[0], &counters[..2], Stance::Counter),
            link(ids[1], &counters[2..], Stance::Counter),
        ],
    );
    let [b, c, d] = ["b", "c", "d"].map(|p| source(&sdk, p));
    let text = json!({"create":[
        {"statement":"valid","sources":sources(&sdk,&[c,d])},
        {"statement":"opposed","sources":sources(&sdk,&[ids[0],ids[1],b])}
    ]})
    .to_string();
    let fake = Fake::new(&[&text]);
    let before = version(&sdk);
    assert_eq!(
        step(&sdk, &fake),
        Some(Rejected(Rejection::InsufficientBacking))
    );
    assert_eq!(version(&sdk), before);
    assert!(sdk.list_consolidation_events().unwrap().is_empty());
    assert_eq!(step(&sdk, &fake), None);
    assert_eq!(sdk.list_beliefs("visitor").unwrap().len(), 1);
}

pub(super) mod exception;
mod incremental;
mod material;
mod recognition;
mod related;
mod relearn;

#[test]
fn forgetting_a_withheld_merge_preserves_the_next_merge_and_its_direct_evidence() {
    let (_dir, sdk) = setup();
    let first = merge(&sdk, &pair(&sdk));
    add(&sdk, "carol", first, Stance::Counter);
    add(&sdk, "dan", first, Stance::Counter);
    assert_eq!(context(&sdk, "visitor", "").withheld, [first]);

    let sources = ["erin", "frank"].map(|p| source(&sdk, p));
    let fake = Fake::new(&[&reply(&sdk, &sources)]);
    let Some(Applied { created }) = step(&sdk, &fake) else {
        panic!()
    };
    let input = &fake.requests.borrow()[0].input;
    assert_eq!(section(input, "rules"), blocks(&[RULE]));

    let second = created[0];
    add(&sdk, "grace", second, Stance::Support);
    let evidence = sdk.list_belief_traces(second).unwrap().unwrap();
    assert_eq!(evidence.len(), 3);

    let forgotten = sdk.list_traces("alice").unwrap()[0].input_id;
    sdk.forget_execute("alice", &[forgotten], &Cancel::new())
        .unwrap();
    assert!(sdk.list_belief_traces(first).unwrap().is_none());
    assert_eq!(sdk.belief_sources(second).unwrap(), sources);
    assert_eq!(sdk.list_belief_traces(second).unwrap().unwrap(), evidence);
}

#[test]
fn deletion_preserves_unrelated_truncations() {
    let (_dir, sdk) = setup();
    let [a, b] = pair(&sdk);
    let c = &Cancel::new();
    let note = sdk.record_note("alice", "note", 1, None, c).unwrap();
    let a = a.0;
    let b = b.0;
    for (kind, key) in [
        ("merge", format!("[[[{a},1]],[],[]]")),
        ("merge", format!("[[[{b},{a}]],[],[{a}]]")),
        ("recognition", format!("{a}:{b}")),
        ("recognition", format!("{b}:999")),
        ("exception", format!("[{b},\"bob\",[{a}]]")),
        ("exception", format!("[{b},\"{a}\",[999]]")),
    ] {
        sdk.db
            .execute(
                "INSERT INTO consolidation_truncation VALUES (?,?,1)",
                [kind, &key],
            )
            .unwrap();
    }
    for _ in 0..2 {
        sdk.forget_execute("alice", &[note], c).unwrap();
        assert_eq!(truncations(&sdk), 6);
    }
    let id = sdk.list_traces("alice").unwrap()[0].input_id;
    sdk.forget_execute("alice", &[id], c).unwrap();
    assert_eq!(truncations(&sdk), 3);
}
