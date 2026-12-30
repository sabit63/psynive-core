use super::*;
use serde_json::{Value, json};
use std::{cell::RefCell, collections::VecDeque};

pub(super) const EMPTY: &str = r#"{"beliefs":[],"values":[],"archive":[],"links":[]}"#;

#[test]
fn model_call_count_includes_cutoff_and_future_calls() {
    let (_dir, sdk) = setup();
    assert_eq!(sdk.count_model_calls_since(0).unwrap(), 0);
    sdk.db
        .execute(
            "INSERT INTO llm_usage(call_id, stage, provider_id, model_id, started_at, duration_ms, result, outcome) VALUES
         (randomblob(16), 'reflection', 'test', 'model', 99, 0, 'completed', 'applied'),
         (randomblob(16), 'reflection', 'test', 'model', 100, 0, 'completed', 'failed'),
         (randomblob(16), 'consolidation', 'test', 'model', ?, 0, 'completed', 'no_proposal')",
            [i64::MAX],
        )
        .unwrap();
    assert_eq!(sdk.count_model_calls_since(100).unwrap(), 2);
    assert_eq!(sdk.count_model_calls_since(101).unwrap(), 1);
}

#[test]
fn seed_fit_reports_minimum_inputs_and_rejects_invalid_seed() {
    let valid = crate::tests::seed();
    let fit = Psynive::seed_fit(&valid).unwrap();
    assert!(fit.reflection_bytes < Fake::new(&[]).limit as usize);
    assert!(fit.consolidation_bytes < Fake::new(&[]).limit as usize);
    let mut enough = Fake::new(&[EMPTY]);
    enough.limit = (fit.reflection_bytes + 1_000) as u32;
    let dir = tempfile::tempdir().unwrap();
    let sdk = Psynive::open(dir.path()).unwrap();
    sdk.import_seed(&valid).unwrap();
    record(&sdk, "alice", "s", 1);
    assert!(matches!(
        enough.run(&sdk).result,
        ReflectionResult::NoProposal
    ));

    let oversized = Seed {
        beliefs: (0..50).map(|i| format!("{i}{}", "x".repeat(400))).collect(),
        ..valid.clone()
    };
    let mut tiny = Fake::new(&[]);
    tiny.limit = (fit.reflection_bytes + 1000) as u32;
    let oversized_fit = Psynive::seed_fit(&oversized).unwrap();
    assert!(oversized_fit.reflection_bytes > tiny.limit as usize);
    let dir = tempfile::tempdir().unwrap();
    let sdk = Psynive::open(dir.path()).unwrap();
    sdk.import_seed(&oversized).unwrap();
    record(&sdk, "alice", "s", 1);
    assert!(matches!(
        sdk.run_reflection_step(&tiny, &Cancel::new()),
        Ok(Some(ReflectionRun {
            result: ReflectionResult::InputTooLarge { .. },
            ..
        }))
    ));

    let mut invalid = valid;
    invalid.traits.push(SeedTrait {
        id: "bad id".into(),
        label: "x".into(),
        description: String::new(),
        baseline: 0.5,
    });
    assert!(matches!(
        Psynive::seed_fit(&invalid),
        Err(Error::Invalid("traits"))
    ));
}

#[test]
fn seed_fit_matches_the_first_reflection_without_its_experience() {
    let seed = Seed {
        revisable_beliefs: vec!["初めての相手には、丁寧に話す。".into()],
        ..crate::tests::seed()
    };
    let generator = Fake::new(&[EMPTY]);
    let fit = Psynive::seed_fit(&seed).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let sdk = Psynive::open(dir.path()).unwrap();
    sdk.import_seed(&seed).unwrap();
    record(&sdk, "alice", "s", 1);
    generator.run(&sdk);
    let mut request = generator.requests.borrow()[0].clone();
    request
        .input
        .truncate(request.input.find("### m1").unwrap() - 1);

    assert_eq!(
        fit.reflection_bytes,
        request.instructions.len() + request.input.len() + request.response_schema.len()
    );
    let fixed_only = Psynive::seed_fit(&crate::tests::seed()).unwrap();
    assert!(fit.consolidation_bytes > fixed_only.consolidation_bytes);
}

#[test]
fn reduced_targets_with_equal_times_are_exactly_the_marked_messages() {
    let (_dir, sdk) = setup();
    let traces: Vec<_> = (0..4).map(|_| record(&sdk, "alice", "s", 1)).collect();
    let probe = Fake::new(&[EMPTY]);
    let (_probe_dir, probe_sdk) = setup();
    for _ in 0..4 {
        record(&probe_sdk, "alice", "s", 1);
    }
    probe.run(&probe_sdk);
    let full = probe.requests.borrow()[0].size();
    let mut limited = Fake::new(&[EMPTY]);
    limited.limit = (full - 1) as u32;
    let Some(PreparedReflection::Ready(material)) = sdk
        .prepare_reflection("alice", limited.limit, &Cancel::new())
        .unwrap()
    else {
        panic!()
    };
    let run = limited.run(&sdk);
    assert!(run.targets.len() < traces.len());
    let input = &limited.requests.borrow()[0].input;
    assert_eq!(&material.request().input, input);
    let marked: Vec<_> = section(input, "conversation")
        .matches("### m")
        .enumerate()
        .map(|(i, _)| {
            let proposal = material
                .proposal(&proposal(&format!("m{}", i + 1)))
                .unwrap();
            let Operation::CreateBelief { links, .. } = &proposal.operations[0] else {
                panic!()
            };
            links[0].trace_id
        })
        .collect();

    let mut sorted = marked.clone();
    sorted.sort_by_key(|id| id.0);
    let mut targets = run.targets.clone();
    targets.sort_by_key(|id| id.0);
    assert_eq!(sorted, targets);
    let pending: Vec<_> = sdk
        .list_traces("alice")
        .unwrap()
        .into_iter()
        .filter(|t| t.reviewed_at.is_none())
        .map(|t| t.trace_id)
        .collect();
    assert!(pending.iter().all(|id| !run.targets.contains(id)));
    assert_eq!(pending.len() + run.targets.len(), traces.len());
}

#[test]
fn reflection_reduces_targets_before_beliefs_and_retries_remaining_traces() {
    let dir = tempfile::tempdir().unwrap();
    let sdk = Psynive::open(dir.path()).unwrap();
    sdk.import_seed(&crate::tests::seed()).unwrap();
    failures::hypothesis(&sdk, 0);
    let traces: Vec<_> = (1..=3).map(|n| record(&sdk, "alice", "s", n)).collect();
    let calibration_dir = tempfile::tempdir().unwrap();
    let calibration_sdk = Psynive::open(calibration_dir.path()).unwrap();
    calibration_sdk.import_seed(&crate::tests::seed()).unwrap();
    failures::hypothesis(&calibration_sdk, 0);
    for n in 1..=3 {
        record(&calibration_sdk, "alice", "s", n);
    }
    let calibration = Fake::new(&[EMPTY]);
    calibration.run(&calibration_sdk);
    let mut request = calibration.requests.borrow()[0].clone();
    request.input = one_target(&request.input);

    request.target_utterances = 1;
    let one_target_size =
        request.instructions.len() + request.input.len() + request.response_schema.len();
    let mut limited = Fake::new(&[EMPTY]);
    limited.limit = one_target_size as u32;
    let first = limited.run(&sdk);
    assert_eq!(first.targets, [TraceId(traces[0])]);
    assert_eq!(limited.requests.borrow()[0].input, request.input);
    assert!(request.input.contains("- kind: `hypothesis`"));

    let remaining = sdk.list_traces("alice").unwrap();
    assert!(traces[1..].iter().all(|id| {
        remaining
            .iter()
            .any(|trace| trace.trace_id.0 == *id && trace.reviewed_at.is_none())
    }));
    let next = Fake::new(&[EMPTY]);
    let second = next.run(&sdk);
    assert_eq!(second.targets, [TraceId(traces[1]), TraceId(traces[2])]);
}
pub(super) const USAGE: TokenUsage = TokenUsage {
    input_tokens: Some(100),
    output_tokens: Some(12),
    cached_input_tokens: Some(7),
    reasoning_output_tokens: None,
};

pub(super) struct Fake {
    pub(super) permitted: std::cell::Cell<bool>,
    pub(super) during_generate: Option<Box<dyn Fn()>>,
    pub(super) replies: RefCell<VecDeque<std::result::Result<ReflectionReply, ApiError>>>,
    pub(super) requests: RefCell<Vec<ReflectionRequest>>,
    pub(super) limit: u32,
}

impl Fake {
    pub(super) fn new(texts: &[&str]) -> Self {
        Self {
            permitted: std::cell::Cell::new(true),
            during_generate: None,
            replies: RefCell::new(
                texts
                    .iter()
                    .map(|s| {
                        Ok(ReflectionReply {
                            text: s.to_string(),
                            usage: USAGE,
                            stop_reason: None,
                        })
                    })
                    .collect(),
            ),
            requests: RefCell::default(),
            limit: u32::MAX,
        }
    }

    pub(super) fn run(&self, sdk: &Psynive) -> ReflectionRun {
        let Some(run) = sdk.run_reflection_step(self, &Cancel::new()).unwrap() else {
            panic!("expected a batch")
        };
        assert_eq!(run.usage, USAGE);
        run
    }
}

impl ReflectionGenerator for Fake {
    fn model_id(&self) -> &str {
        "fake"
    }
    fn input_limit_bytes(&self) -> u32 {
        self.limit
    }
    fn permit(&self, _: &CallRequest<'_>) -> bool {
        self.permitted.get()
    }
    fn generate(
        &self,
        request: &ReflectionRequest,
        _: &Cancel,
    ) -> std::result::Result<ReflectionReply, ApiError> {
        if let Some(action) = &self.during_generate {
            action();
        }
        self.requests.borrow_mut().push(request.clone());
        self.replies
            .borrow_mut()
            .pop_front()
            .expect("unexpected call")
    }
}

fn record(sdk: &Psynive, partner: &str, session: &str, at: i64) -> i64 {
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
    .0
}

#[test]
fn denied_reflection_stays_pending_and_can_be_retried() {
    let (_dir, sdk) = setup();
    record(&sdk, "alice", "s", 1);
    let fake = Fake::new(&[EMPTY]);
    fake.permitted.set(false);
    let Some(run) = sdk.run_reflection_step(&fake, &Cancel::new()).unwrap() else {
        panic!()
    };
    assert_eq!(run.result, ReflectionResult::NotPermitted);
    assert!(fake.requests.borrow().is_empty());
    assert!(sdk.list_model_calls().unwrap().is_empty());
    assert_eq!(sdk.reflection_status().unwrap().pending_traces, 1);
    assert!(sdk.reflection_status().unwrap().failures.is_empty());
    fake.permitted.set(true);
    assert_eq!(fake.run(&sdk).result, ReflectionResult::NoProposal);
}

#[test]
fn records_each_reflection_outcome_and_nullable_usage() {
    let (_dir, sdk) = setup();
    record(&sdk, "alice", "one", 1);
    record(&sdk, "alice", "two", 2);
    record(&sdk, "alice", "three", 3);
    let fake = Fake::new(&[]);
    fake.replies.borrow_mut().extend([
        Ok(ReflectionReply {
            text: proposal("m1"),
            usage: USAGE,
            stop_reason: None,
        }),
        Ok(ReflectionReply {
            text: "not json".into(),
            usage: TokenUsage::default(),
            stop_reason: None,
        }),
        Err(ApiError {
            kind: ApiErrorKind::Timeout,
            usage: TokenUsage::default(),
        }),
    ]);
    fake.run(&sdk);
    let run = sdk
        .run_reflection_step(&fake, &Cancel::new())
        .unwrap()
        .unwrap();
    assert!(matches!(run.result, ReflectionResult::Invalid(_)));
    let run = sdk
        .run_reflection_step(&fake, &Cancel::new())
        .unwrap()
        .unwrap();
    assert_eq!(run.result, ReflectionResult::Failed(ApiErrorKind::Timeout));
    let rows = sdk.list_model_calls().unwrap();
    assert_eq!(
        rows.iter().map(|r| r.outcome.as_str()).collect::<Vec<_>>(),
        ["applied", "invalid", "failed"]
    );
    assert_eq!(
        rows.iter().map(|r| r.kind).collect::<Vec<_>>(),
        [ModelCallKind::Reflection; 3]
    );
    assert_eq!(
        rows.iter()
            .map(|r| r.partner_id.as_deref())
            .collect::<Vec<_>>(),
        [Some("alice"); 3]
    );
    assert_eq!(
        rows.iter().map(|r| r.model_id.as_str()).collect::<Vec<_>>(),
        ["fake"; 3]
    );
    assert_eq!(rows[0].input_tokens, USAGE.input_tokens);
    assert_eq!(rows[1].input_tokens, None);
    assert_eq!(rows[2].output_tokens, None);
}

fn reply(sdk: &Psynive, session: &str, at: i64) {
    sdk.record_turn(
        &TurnInput {
            session_id: session.into(),
            occurred_at: at,
            ..turn()
        },
        &Cancel::new(),
    )
    .unwrap();
}

fn create(message: &str) -> Value {
    json!({"statement": "Likes tea","replaces":null,"evidence":[{"message":message,"stance":"support"}]})
}

fn proposal(message: &str) -> String {
    json!({"beliefs":[create(message)],"values":[],"archive":[],"links":[]}).to_string()
}

#[test]
fn seed_required_and_no_work_skips_sender() {
    let dir = tempdir().unwrap();
    let sdk = Psynive::open(dir.path()).unwrap();
    let fake = Fake::new(&[]);
    assert!(matches!(
        sdk.run_reflection_step(&fake, &Cancel::new()),
        Err(Error::SeedMissing)
    ));
    sdk.import_seed(&seed()).unwrap();
    assert_eq!(
        sdk.run_reflection_step(&fake, &Cancel::new()).unwrap(),
        None
    );
    assert!(fake.requests.borrow().is_empty());
}

#[test]
fn fenced_reply_creates_hypothesis() {
    let (_dir, sdk) = setup();
    let id = record(&sdk, "alice", "one", 1);
    let fake = Fake::new(&[&format!("  ```json\n{}\n```  ", proposal("m1"))]);
    let run = fake.run(&sdk);
    let beliefs = sdk.list_beliefs("alice").unwrap();
    assert_eq!(beliefs[1].status, BeliefStatus::Hypothesis);
    assert_eq!(beliefs[1].scope, BeliefScope::Partner("alice".into()));
    assert!(sdk.list_traces("alice").unwrap()[0].reviewed_at.is_some());
    assert_eq!(
        run.result,
        ReflectionResult::Applied {
            created: vec![beliefs[1].id],
            proposal: Proposal {
                id: proposal_id(&sdk.list_evolution_events().unwrap()[0]),
                base_version: 0,
                reviewed_trace_ids: vec![TraceId(id)],
                read_inputs: vec![sdk.list_traces("alice").unwrap()[0].input_id],
                operations: vec![Operation::CreateBelief {
                    replaces: None,
                    scope: ProposedScope::Partner,
                    statement: "Likes tea".into(),
                    links: vec![Link {
                        trace_id: TraceId(id),
                        stance: Stance::Support
                    }]
                },]
            }
        }
    );
}

#[test]
fn three_sessions_establish_a_belief() {
    let (_dir, sdk) = setup();
    record(&sdk, "alice", "a", 0);
    let b = record(&sdk, "alice", "b", 1);
    let c = record(&sdk, "alice", "c", 86_400_000);
    let first = Fake::new(&[&proposal("m1")]).run(&sdk);
    let ReflectionResult::Applied { .. } = first.result else {
        panic!()
    };
    let support = |message: &str| {
        json!({"beliefs":[],"values":[],"archive":[],"links":[{"belief":"b2","message":message,"stance":"support"}]}).to_string()
    };
    let fake = Fake::new(&[&support("m2"), &support("m3")]);
    for trace in [b, c] {
        let run = fake.run(&sdk);
        assert_eq!(run.targets, [TraceId(trace)]);
        assert!(matches!(run.result, ReflectionResult::Applied { .. }));
    }
    let beliefs = sdk.list_beliefs("alice").unwrap();
    assert_eq!(beliefs[1].evidence.support.sessions, 3);
    assert_eq!(beliefs[1].status, BeliefStatus::Active);
}

#[test]
fn earlier_contains_recent_processed_partner_utterances() {
    let (_dir, sdk) = setup();
    record(&sdk, "alice", "one", 1);
    Fake::new(&[EMPTY]).run(&sdk);
    record(&sdk, "alice", "two", 2);
    let fake = Fake::new(&[EMPTY]);
    fake.run(&sdk);
    let input = &fake.requests.borrow()[0].input;
    assert_eq!(section(input, "earlier"), partner("m1"));
}

#[test]
fn earlier_evidence_counts_but_establishment_waits_for_a_later_link() {
    let (_dir, sdk) = setup();
    record(&sdk, "alice", "one", 0);
    Fake::new(&[EMPTY]).run(&sdk);
    let first_reviewed = sdk.list_traces("alice").unwrap()[0].reviewed_at;
    record(&sdk, "alice", "two", 86_400_000);
    Fake::new(&[EMPTY]).run(&sdk);
    let second_reviewed = sdk.list_traces("alice").unwrap()[1].reviewed_at;
    record(&sdk, "alice", "three", 172_800_000);
    let proposal = json!({
        "beliefs":[{"statement":"A recurring preference","replaces":null,"evidence":[
            {"message":"m1","stance":"support"},
            {"message":"m2","stance":"support"},
            {"message":"m3","stance":"support"}
        ]}], "values":[], "archive":[], "links":[]
    })
    .to_string();
    let run = Fake::new(&[&proposal]).run(&sdk);
    let ReflectionResult::Applied { created, .. } = run.result else {
        panic!("{run:?}")
    };
    let belief = |sdk: &Psynive| {
        sdk.list_beliefs("alice")
            .unwrap()
            .into_iter()
            .find(|b| b.id == created[0])
            .unwrap()
    };
    assert_eq!(belief(&sdk).evidence.support.sessions, 3);
    assert_eq!(belief(&sdk).status, BeliefStatus::Hypothesis);
    let traces = sdk.list_traces("alice").unwrap();
    assert_eq!(traces[0].reviewed_at, first_reviewed);
    assert_eq!(traces[1].reviewed_at, second_reviewed);
    record(&sdk, "alice", "four", 259_200_000);
    let link = json!({"beliefs":[],"values":[],"archive":[],"links":[
        {"belief":"b2","message":"m4","stance":"support"}
    ]})
    .to_string();
    assert!(matches!(
        Fake::new(&[&link]).run(&sdk).result,
        ReflectionResult::Applied { .. }
    ));
    assert_eq!(belief(&sdk).status, BeliefStatus::Active);
    let forgotten = sdk.list_traces("alice").unwrap()[3].input_id;
    sdk.forget_execute("alice", &[forgotten], &Cancel::new())
        .unwrap();
    assert_eq!(belief(&sdk).status, BeliefStatus::Hypothesis);
}

#[test]
fn existing_belief_links_can_use_earlier_traces() {
    let (_dir, sdk) = setup();
    record(&sdk, "alice", "one", 1);
    record(&sdk, "alice", "one", 2);
    let created = Fake::new(&[&proposal("m1")]).run(&sdk);
    let ReflectionResult::Applied { created, .. } = created.result else {
        panic!()
    };
    let reviewed_at = sdk.list_traces("alice").unwrap()[1].reviewed_at;
    record(&sdk, "alice", "two", 3);
    let link = json!({"beliefs":[],"values":[],"archive":[],"links":[
        {"belief":"b2","message":"m2","stance":"support"},
        {"belief":"b2","message":"m3","stance":"support"}
    ]})
    .to_string();
    assert!(matches!(
        Fake::new(&[&link]).run(&sdk).result,
        ReflectionResult::Applied { .. }
    ));
    assert_eq!(
        sdk.list_traces("alice").unwrap()[1].reviewed_at,
        reviewed_at
    );
    assert_eq!(
        sdk.list_belief_traces(created[0]).unwrap().unwrap().len(),
        3
    );
}

#[test]
fn belief_creation_requires_current_support_and_value_links_reject_earlier() {
    let dir = tempdir().unwrap();
    let sdk = Psynive::open(dir.path()).unwrap();
    sdk.import_seed(&Seed {
        values: vec![SeedValue {
            id: "quality".into(),
            statement: "Quality matters".into(),
            rigidity: Rigidity::CoreValue,
            priority: 0.5,
        }],
        ..seed()
    })
    .unwrap();
    record(&sdk, "alice", "one", 1);
    Fake::new(&[EMPTY]).run(&sdk);
    let current = record(&sdk, "alice", "two", 2);
    let old_only = json!({"beliefs":[{"statement":"A trend","replaces":null,"evidence":[{"message":"m1","stance":"support"}]}],"values":[],"archive":[],"links":[]}).to_string();
    assert!(matches!(
        Fake::new(&[&old_only]).run(&sdk).result,
        ReflectionResult::Invalid(_)
    ));
    sdk.clear_reflection_failures("alice").unwrap();
    let old_value = json!({"beliefs":[],"values":[{"value":"v1","message":"m1","stance":"support"}],"archive":[],"links":[]}).to_string();
    assert!(matches!(
        Fake::new(&[&old_value]).run(&sdk).result,
        ReflectionResult::Invalid(_)
    ));
    assert!(
        sdk.list_traces("alice")
            .unwrap()
            .iter()
            .any(|t| t.trace_id == TraceId(current) && t.reviewed_at.is_none())
    );
}

fn check_earlier(sdk: &Psynive, expected: &[i64]) {
    let Some(PreparedReflection::Ready(material)) = sdk
        .prepare_reflection("alice", u32::MAX, &Cancel::new())
        .unwrap()
    else {
        panic!()
    };
    let input = &material.request().input;
    assert_eq!(
        section(input, "earlier").matches("### m").count(),
        expected.len()
    );
    let evidence: Vec<_> = (1..=expected.len() + 1)
        .map(|i| json!({"message":format!("m{i}"),"stance":"support"}))
        .collect();
    let mut item = create("m1");
    item["evidence"] = json!(evidence);
    let reply = json!({"beliefs":[item],"links":[],"archive":[],"values":[]});
    let proposal = material.proposal(&reply.to_string()).unwrap();
    let Operation::CreateBelief { links, .. } = &proposal.operations[0] else {
        panic!()
    };
    assert_eq!(
        links
            .iter()
            .take(expected.len())
            .map(|link| link.trace_id.0)
            .collect::<Vec<_>>(),
        expected
    );
}

#[test]
fn earlier_keeps_reviewed_utterances_from_overlapping_sessions() {
    let (_dir, sdk) = setup();
    let [first, _, c, b, last] = [("a", 60), ("d", 70), ("c", 80), ("b", 90), ("a", 100)]
        .map(|(session, at)| record(&sdk, "alice", session, at));
    for _ in 0..4 {
        Fake::new(&[EMPTY]).run(&sdk);
    }
    record(&sdk, "alice", "current", 110);
    check_earlier(&sdk, &[first, c, b, last]);
}

#[test]
fn earlier_is_limited_to_three_previous_conversations_and_forgets() {
    let (_dir, sdk) = setup();
    let mut traces = Vec::new();
    for day in 0..4 {
        traces.push(record(&sdk, "alice", &format!("session{day}"), day));
        Fake::new(&[EMPTY]).run(&sdk);
    }
    record(&sdk, "alice", "current", 4);
    let proposal = json!({"beliefs":[{"statement":"A trend","replaces":null,"evidence":[{"message":"m4","stance":"support"},{"message":"m99","stance":"support"}]}],"values":[],"archive":[],"links":[]}).to_string();
    assert!(matches!(
        Fake::new(&[&proposal]).run(&sdk).result,
        ReflectionResult::Invalid(_)
    ));
    sdk.clear_reflection_failures("alice").unwrap();
    check_earlier(&sdk, &traces[1..]);
}

#[test]
fn earlier_contains_at_most_twenty_utterances() {
    let (_dir, sdk) = setup();
    let mut traces = Vec::new();
    for day in 0..3 {
        for _ in 0..7 {
            traces.push(record(&sdk, "alice", &format!("session{day}"), day * 10));
        }
        Fake::new(&[EMPTY]).run(&sdk);
    }
    record(&sdk, "alice", "current", 40);
    check_earlier(&sdk, &traces[1..]);
}

#[test]
fn linking_an_earlier_trace_already_on_the_belief_is_dropped() {
    let (_dir, sdk) = setup();
    let first = record(&sdk, "alice", "one", 1);
    let ReflectionResult::Applied { created, .. } = Fake::new(&[&proposal("m1")]).run(&sdk).result
    else {
        panic!()
    };
    let second = record(&sdk, "alice", "two", 2);
    let reply = json!({"beliefs":[],"values":[],"archive":[],"links":[
        {"belief":"b2","message":"m1","stance":"support"},
        {"belief":"b2","message":"m2","stance":"support"}
    ]})
    .to_string();
    assert!(matches!(
        Fake::new(&[&reply]).run(&sdk).result,
        ReflectionResult::Applied { .. }
    ));
    let traces: Vec<_> = sdk
        .list_belief_traces(created[0])
        .unwrap()
        .unwrap()
        .into_iter()
        .map(|t| t.trace_id)
        .collect();
    assert_eq!(traces, [TraceId(first), TraceId(second)]);
}

#[test]
fn reflection_drops_host_linked_target_and_applies_other_operations() {
    let (_dir, sdk) = setup();
    record(&sdk, "alice", "source", 1);
    let ReflectionResult::Applied { created, .. } = Fake::new(&[&proposal("m1")]).run(&sdk).result
    else {
        panic!()
    };
    let belief = created[0];
    let u = record(&sdk, "alice", "current", 2);
    let t = record(&sdk, "alice", "current", 3);
    apply(
        &sdk,
        &[TraceId(u)],
        vec![Operation::LinkBelief {
            belief_id: belief,
            links: vec![Link {
                trace_id: TraceId(t),
                stance: Stance::Support,
            }],
        }],
    );
    let reply = json!({
        "beliefs": [create("m2")], "values": [], "archive": [],
        "links": [{"belief":"b2","message":"m2","stance":"support"}]
    })
    .to_string();
    let run = Fake::new(&[&reply]).run(&sdk);
    let ReflectionResult::Applied { created: added, .. } = run.result else {
        panic!("expected applied reflection")
    };
    assert!(
        sdk.list_traces("alice")
            .unwrap()
            .iter()
            .find(|x| x.trace_id == TraceId(t))
            .unwrap()
            .reviewed_at
            .is_some()
    );
    assert_eq!(
        sdk.list_belief_traces(belief)
            .unwrap()
            .unwrap()
            .iter()
            .filter(|x| x.trace_id == TraceId(t))
            .count(),
        1
    );
    assert_eq!(sdk.list_belief_traces(added[0]).unwrap().unwrap().len(), 1);
    assert!(sdk.reflection_status().unwrap().failures.is_empty());
}

#[test]
fn prepared_proposal_keeps_earlier_link_when_target_duplicate_is_dropped() {
    let (_dir, sdk) = setup();
    record(&sdk, "alice", "source", 1);
    let ReflectionResult::Applied { created, .. } = Fake::new(&[&proposal("m1")]).run(&sdk).result
    else {
        panic!()
    };
    let belief = created[0];
    let earlier = record(&sdk, "alice", "past", 2);
    Fake::new(&[EMPTY]).run(&sdk);
    let u = record(&sdk, "alice", "current", 3);
    let target = record(&sdk, "alice", "current", 4);
    apply(
        &sdk,
        &[TraceId(u)],
        vec![Operation::LinkBelief {
            belief_id: belief,
            links: vec![Link {
                trace_id: TraceId(target),
                stance: Stance::Support,
            }],
        }],
    );
    let PreparedReflection::Ready(material) = sdk
        .prepare_reflection("alice", u32::MAX, &Cancel::new())
        .unwrap()
        .unwrap()
    else {
        panic!("expected material")
    };
    let reply = json!({
        "beliefs": [], "values": [], "archive": [],
        "links": [
            {"belief":"b2","message":"m3","stance":"support"},
            {"belief":"b2","message":"m2","stance":"support"}
        ]
    })
    .to_string();
    let proposal = material.proposal(&reply).unwrap();
    assert!(matches!(
        sdk.apply_proposal(&proposal).unwrap(),
        ApplyOutcome::Applied { .. }
    ));
    assert_eq!(
        sdk.list_belief_traces(belief)
            .unwrap()
            .unwrap()
            .iter()
            .filter(|x| x.trace_id == TraceId(earlier))
            .count(),
        1
    );
    assert_eq!(
        sdk.list_belief_traces(belief)
            .unwrap()
            .unwrap()
            .iter()
            .filter(|x| x.trace_id == TraceId(target))
            .count(),
        1
    );
}

#[test]
fn opposite_stance_host_link_does_not_count_as_current_support() {
    let (_dir, sdk) = setup();
    record(&sdk, "alice", "source", 1);
    let ReflectionResult::Applied { created, .. } = Fake::new(&[&proposal("m1")]).run(&sdk).result
    else {
        panic!()
    };
    let belief = created[0];
    let earlier = record(&sdk, "alice", "past", 2);
    Fake::new(&[EMPTY]).run(&sdk);

    let current = record(&sdk, "alice", "current", 3);
    let target = record(&sdk, "alice", "later", 4);
    apply(
        &sdk,
        &[TraceId(current)],
        vec![Operation::LinkBelief {
            belief_id: belief,
            links: vec![Link {
                trace_id: TraceId(target),
                stance: Stance::Counter,
            }],
        }],
    );
    let reply = json!({
        "beliefs": [], "values": [], "archive": [],
        "links": [
            {"belief":"b2","message":"m3","stance":"support"},
            {"belief":"b2","message":"m2","stance":"support"}
        ]
    })
    .to_string();
    let result = Fake::new(&[&reply]).run(&sdk).result;
    assert!(matches!(result, ReflectionResult::Invalid(_)), "{result:?}");
    let traces = sdk.list_belief_traces(belief).unwrap().unwrap();
    assert_eq!(
        traces
            .iter()
            .filter(|link| link.trace_id == TraceId(earlier))
            .count(),
        0
    );
    assert_eq!(
        traces
            .iter()
            .filter(|link| link.trace_id == TraceId(target) && link.stance == Stance::Counter)
            .count(),
        1
    );
    assert_eq!(traces.len(), 2);
}

#[test]
fn earlier_skips_pending_conversations_with_the_same_time() {
    let (_dir, sdk) = setup();
    let first = record(&sdk, "alice", "s0", 1);
    for session in ["s1", "s2", "s3", "s4"] {
        record(&sdk, "alice", session, 1);
    }
    Fake::new(&[EMPTY]).run(&sdk);
    check_earlier(&sdk, &[first]);
}

#[test]
fn earlier_excludes_utterances_after_the_conversation_began() {
    let (_dir, sdk) = setup();
    let first = record(&sdk, "alice", "a", 1);
    record(&sdk, "alice", "b", 1);
    record(&sdk, "alice", "a", 1);
    Fake::new(&[EMPTY]).run(&sdk);
    check_earlier(&sdk, &[first]);
}

#[test]
fn earlier_links_need_a_current_link_of_the_same_stance() {
    let (_dir, sdk) = setup();
    record(&sdk, "alice", "one", 1);
    let ReflectionResult::Applied { created, .. } = Fake::new(&[&proposal("m1")]).run(&sdk).result
    else {
        panic!()
    };
    record(&sdk, "alice", "two", 2);
    Fake::new(&[EMPTY]).run(&sdk);
    record(&sdk, "alice", "three", 3);
    assert_eq!(created.len(), 1);
    let correction = json!({"beliefs":[],"values":[],"archive":[],"links":[
        {"belief":"b2","message":"m2","stance":"support"},
        {"belief":"b2","message":"m3","stance":"counter"}
    ]})
    .to_string();
    assert!(matches!(
        Fake::new(&[&correction]).run(&sdk).result,
        ReflectionResult::Invalid(_)
    ));
    sdk.clear_reflection_failures("alice").unwrap();
    let created_counter = json!({"beliefs":[{"statement":"A trend","replaces":null,"evidence":[
        {"message":"m3","stance":"support"},{"message":"m2","stance":"counter"}
    ]}],"values":[],"archive":[],"links":[]})
    .to_string();
    assert!(matches!(
        Fake::new(&[&created_counter]).run(&sdk).result,
        ReflectionResult::Invalid(_)
    ));
    assert_eq!(
        sdk.list_belief_traces(created[0]).unwrap().unwrap().len(),
        1
    );
}

#[test]
fn earlier_excludes_other_partners_and_forgotten_traces() {
    let (_dir, sdk) = setup();
    let other = record(&sdk, "bob", "bob-session", 1);
    Fake::new(&[EMPTY]).run(&sdk);
    let forgotten = record(&sdk, "alice", "old", 2);
    Fake::new(&[EMPTY]).run(&sdk);
    let forgotten_input = sdk.list_traces("alice").unwrap()[0].input_id;
    sdk.forget_execute("alice", &[forgotten_input], &Cancel::new())
        .unwrap();
    record(&sdk, "alice", "new", 3);
    for _hidden in [other, forgotten] {
        let reply = json!({"beliefs":[{"statement":"A trend","replaces":null,"evidence":[
            {"message":"m1","stance":"support"},{"message":"m99","stance":"support"}
        ]}],"values":[],"archive":[],"links":[]})
        .to_string();
        let fake = Fake::new(&[&reply]);
        assert!(matches!(
            fake.run(&sdk).result,
            ReflectionResult::Invalid(_)
        ));
        let input = &fake.requests.borrow()[0].input;
        assert_eq!(section(input, "earlier").matches("### m").count(), 0);

        sdk.clear_reflection_failures("alice").unwrap();
    }
}

#[test]
fn empty_reply_marks_targets_reviewed() {
    let (_dir, sdk) = setup();
    record(&sdk, "alice", "a", 1);
    record(&sdk, "alice", "b", 2);
    let fake = Fake::new(&[EMPTY, EMPTY]);
    for _ in 0..2 {
        assert_eq!(fake.run(&sdk).result, ReflectionResult::NoProposal);
    }
    assert!(
        sdk.list_traces("alice")
            .unwrap()
            .iter()
            .all(|t| t.reviewed_at.is_some())
    );
    assert_eq!(
        sdk.run_reflection_step(&fake, &Cancel::new()).unwrap(),
        None
    );
}

#[test]
fn invalid_replies_leave_the_batch_and_state_unchanged() {
    let (_dir, sdk) = setup();
    record(&sdk, "alice", "a", 0);
    Fake::new(&[EMPTY]).run(&sdk);
    let id = record(&sdk, "alice", "a", 1);
    let snapshot = || {
        (
            sdk.list_beliefs("alice").unwrap(),
            sdk.list_traces("alice").unwrap(),
            sdk.db
                .query_row("SELECT state_version FROM persona", [], |r| {
                    r.get::<_, i64>(0)
                })
                .unwrap(),
        )
    };
    let before = snapshot();
    let invalid = [
        r#"{"beliefs":[],"links":[],"values":[]}"#,
        r#"{"beliefs":[],"links":[],"values":[],"archive":["b1","b1"]}"#,
        r#"{"beliefs":[],"links":[],"values":[],"archive":["b999"]}"#,
        "{", r#"{"beliefs":[],"values":[],"archive":[],"links":[],"extra":1}"#,
        "[[],[],[],[]]",
        &proposal("m99"),
        &proposal("m1").replace("\"replaces\"", "\"scope\":\"partner\",\"replaces\""),
        &proposal("m1").replace("\"replaces\"", "\"scope\":\"global\",\"replaces\""), &proposal("m1").replace("support","deny"),
        &proposal("m1").replace("\"stance\"", "\"extra\":1,\"stance\""),
        &json!({"beliefs":[create("m1")],"values":[],"archive":[],"links":[{"belief":"b999","message":"m1","stance":"support"}]}).to_string(),
        &json!({"beliefs":[],"values":[],"archive":[],"links":[{"belief":"b1","message":"context","stance":"counter"}]}).to_string(),
    ];
    let fake = Fake::new(&invalid);
    for text in invalid {
        let run = fake.run(&sdk);
        assert_eq!(run.targets, [TraceId(id)]);
        assert!(
            matches!(run.result,ReflectionResult::Invalid(ref reason) if !reason.is_empty()),
            "{text}: {:?}",
            run.result
        );
        assert_eq!(snapshot(), before);
        assert!(sdk.clear_reflection_failures("alice").unwrap());
    }
}

#[test]
fn gate_rejection_leaves_trace_pending() {
    let (_dir, sdk) = setup();
    record(&sdk, "alice", "a", 1);
    let fake = Fake::new(&[&proposal("m1").replace("support", "counter")]);
    assert!(matches!(
        fake.run(&sdk).result,
        ReflectionResult::Invalid(_)
    ));
    assert!(sdk.list_traces("alice").unwrap()[0].reviewed_at.is_none());
}

#[test]
fn sender_failure_returns_reported_usage() {
    let (_dir, sdk) = setup();
    record(&sdk, "alice", "a", 1);
    let fake = Fake::new(&[]);
    let usage = TokenUsage {
        input_tokens: Some(3),
        ..TokenUsage::default()
    };
    fake.replies.borrow_mut().push_back(Err(ApiError {
        kind: ApiErrorKind::Timeout,
        usage,
    }));
    let Some(run) = sdk.run_reflection_step(&fake, &Cancel::new()).unwrap() else {
        panic!()
    };
    assert_eq!(run.usage, usage);
    assert_eq!(run.result, ReflectionResult::Failed(ApiErrorKind::Timeout));
    assert!(sdk.list_traces("alice").unwrap()[0].reviewed_at.is_none());
}

#[test]
fn oldest_pending_trace_selects_one_partner_and_session() {
    let (_dir, sdk) = setup();
    let b = record(&sdk, "alice", "b", 2);
    let c = record(&sdk, "bob", "b", 2);
    let a = record(&sdk, "alice", "a", 1);
    let d = record(&sdk, "alice", "a", 3);
    let fake = Fake::new(&[EMPTY; 3]);
    for (partner, session, ids) in [
        ("alice", "a", vec![a, d]),
        ("alice", "b", vec![b]),
        ("bob", "b", vec![c]),
    ] {
        let run = fake.run(&sdk);
        assert_eq!(run.partner_id, partner);
        assert_eq!(run.session_id, session);
        assert_eq!(
            run.targets,
            ids.into_iter().map(TraceId).collect::<Vec<_>>()
        );
    }
}

#[test]
fn request_contains_visible_beliefs_and_only_marks_targets() {
    let dir = tempdir().unwrap();
    let sdk = Psynive::open(dir.path()).unwrap();
    sdk.import_seed(&detailed_seed()).unwrap();
    record(&sdk, "bob", "one", 0);
    record(&sdk, "alice", "one", 1);
    let fake = Fake::new(&[&proposal("m1"), &proposal("m1"), EMPTY]);
    fake.run(&sdk);
    fake.run(&sdk);
    reply(&sdk, "one", 2);
    record(&sdk, "alice", "one", 3);
    reply(&sdk, "one", 4);
    reply(&sdk, "one", 5);
    fake.run(&sdk);
    let requests = fake.requests.borrow();
    let request = &requests[2];
    assert_eq!(
        request.instructions,
        include_str!("../prompts/reflection_instructions.md")
    );
    assert_eq!(
        request.response_schema,
        include_str!("../prompts/reflection_schema.json")
    );
    assert_eq!(request.target_utterances, 1);
    assert_eq!(request.open_beliefs, 2);
    assert_eq!(
        request.input,
        format!(
            "# Input data\n\n- persona: `Aoi`\n\n## values\n\n### v1\n\n```text\nrest\n```\n\n## beliefs\n\n### b1\n\n- kind: `seed`\n\n```text\nBe kind.\n```\n\n### b2\n\n- kind: `hypothesis`\n- support: 1\n\n```text\nLikes tea\n```\n\n## earlier\n\n## conversation\n{}{}{}{}",
            partner("context"),
            persona(),
            partner("m1"),
            persona()
        )
    );
}

#[test]
fn byte_limit_includes_both_static_files_and_accepts_exact_fit() {
    let (_dir, sdk) = setup();
    record(&sdk, "alice", "one", 1);
    let mut fake = Fake::new(&["bad", EMPTY]);
    fake.run(&sdk);
    let request = fake.requests.borrow_mut().pop().unwrap();
    let size =
        (request.instructions.len() + request.input.len() + request.response_schema.len()) as u32;
    fake.limit = size - 1;
    assert!(matches!(
        sdk.run_reflection_step(&fake, &Cancel::new()).unwrap().unwrap().result,
        ReflectionResult::InputTooLarge { required_bytes } if required_bytes == size as usize
    ));
    assert!(fake.requests.borrow().is_empty());
    fake.limit = size;
    assert_eq!(fake.run(&sdk).result, ReflectionResult::NoProposal);
}

#[test]
fn twenty_five_messages_split_at_twenty() {
    let (_dir, sdk) = setup();
    let ids: Vec<_> = (0..25)
        .map(|i| TraceId(record(&sdk, "alice", "one", i)))
        .collect();
    let fake = Fake::new(&[EMPTY; 2]);
    assert_eq!(fake.run(&sdk).targets, ids[..20]);
    assert_eq!(fake.run(&sdk).targets, ids[20..]);
    let requests = fake.requests.borrow();
    for (request, count, len) in [(&requests[0], 20, 21), (&requests[1], 5, 15)] {
        let messages = section(&request.input, "conversation");
        assert_eq!(messages.matches("### ").count(), len);
        assert_eq!(request.target_utterances, count);
        assert_eq!(messages.matches("### m").count(), count as usize);
    }
}

#[test]
fn targets_outside_the_conversation_window_stay_pending() {
    let (_dir, sdk) = setup();
    let a = record(&sdk, "alice", "one", 0);
    for i in 1..=50 {
        reply(&sdk, "one", i);
    }
    let b = record(&sdk, "alice", "one", 51);
    let fake = Fake::new(&[EMPTY; 2]);
    assert_eq!(fake.run(&sdk).targets, [TraceId(a)]);
    assert!(sdk.list_traces("alice").unwrap()[1].reviewed_at.is_none());
    assert_eq!(fake.run(&sdk).targets, [TraceId(b)]);
    let requests = fake.requests.borrow();
    assert_eq!(
        section(&requests[0].input, "conversation")
            .matches("### ")
            .count(),
        2
    );
}

#[test]
fn operations_preserve_creation_and_first_link_order() {
    let dir = tempdir().unwrap();
    let sdk = Psynive::open(dir.path()).unwrap();
    sdk.import_seed(&Seed {
        beliefs: vec!["one".into(), "two".into()],
        ..seed()
    })
    .unwrap();
    let a = record(&sdk, "alice", "one", 0);
    let b = record(&sdk, "alice", "one", 1);
    let text = json!({
        "beliefs":[create("m1"),{"statement":"second","replaces":null,"evidence":[{"message":"m2","stance":"support"}]}],
        "values":[],"archive":[],"links":[{"belief":"b2","message":"m1","stance":"counter"},{"belief":"b1","message":"m2","stance":"support"},{"belief":"b2","message":"m2","stance":"support"}],
    }).to_string();
    let run = Fake::new(&[&text]).run(&sdk);
    let ReflectionResult::Applied { proposal, .. } = run.result else {
        panic!()
    };
    let [
        Operation::CreateBelief {
            statement: first, ..
        },
        Operation::CreateBelief {
            statement: second, ..
        },
        Operation::LinkBelief {
            belief_id: BeliefId(2),
            links,
        },
        Operation::LinkBelief {
            belief_id: BeliefId(1),
            ..
        },
    ] = proposal.operations.as_slice()
    else {
        panic!("{proposal:?}")
    };
    assert_eq!(first, "Likes tea");
    assert_eq!(second, "second");
    assert_eq!(
        links,
        &[
            Link {
                trace_id: TraceId(a),
                stance: Stance::Counter
            },
            Link {
                trace_id: TraceId(b),
                stance: Stance::Support
            }
        ]
    );
}

#[test]
fn reflection_rejects_a_version_advanced_by_another_connection_during_generation() {
    let (dir, sdk) = setup();
    record(&sdk, "alice", "one", 1);
    let b = record(&sdk, "bob", "two", 2);
    let mut fake = Fake::new(&[&proposal("m1")]);
    let other_db = Connection::open(dir.path().join("persona.db")).unwrap();
    fake.during_generate = Some(Box::new(move || {
        other_db
            .execute("UPDATE persona SET state_version = 1", [])
            .unwrap();
        other_db
            .execute(
                "INSERT INTO evolution_event(
                    kind, proposal_id, state_version, partner_id, created_at,
                    reviewed_json, changes_json
                 ) VALUES ('proposal', ?, 1, 'bob', 0, ?, '[]')",
                rusqlite::params![
                    ProposalId::new().0.as_bytes(),
                    serde_json::to_string(&[TraceId(b)]).unwrap()
                ],
            )
            .unwrap();
    }));
    let run = fake.run(&sdk);
    assert_eq!(
        run.result,
        ReflectionResult::Rejected(Rejection::StaleVersion {
            expected: 0,
            actual: 1
        })
    );
    assert!(sdk.list_traces("alice").unwrap()[0].reviewed_at.is_none());
    assert_eq!(sdk.list_beliefs("alice").unwrap().len(), 1);
    assert_eq!(sdk.state_version().unwrap(), 1);
    let events = sdk.list_evolution_events().unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].partner_id, "bob");
}

#[test]
fn reflection_archives_after_linking_and_excludes_closed_ids_from_later_requests() {
    let (_dir, sdk) = setup();
    let a = TraceId(record(&sdk, "alice", "one", 1));
    let id = apply(
        &sdk,
        &[a],
        vec![super::create(ProposedScope::Partner, "tea", &[a])],
    )[0];
    record(&sdk, "alice", "two", 2);
    let response = json!({
        "beliefs": [create("m2")],
        "links": [{"belief":"b2","message":"m2","stance":"counter"}],
        "values":[],"archive": ["b2"],
    });
    let run = Fake::new(&[&response.to_string()]).run(&sdk);
    let ReflectionResult::Applied {
        proposal,
        created: _,
    } = run.result
    else {
        panic!()
    };
    assert!(matches!(proposal.operations.as_slice(), [
        Operation::CreateBelief { .. },
        Operation::LinkBelief { belief_id: linked, .. },
        Operation::ArchiveBelief { belief_id: archived },
    ] if *linked == id && *archived == id));
    let beliefs = sdk.list_beliefs("alice").unwrap();
    assert_eq!(beliefs[1].status, BeliefStatus::Archived);
    record(&sdk, "alice", "three", 3);
    let fake = Fake::new(&[
&json!({"beliefs":[],"links":[],"values":[],"archive":["b3"]}).to_string(),
&json!({"beliefs":[],"links":[{"belief":"b3","message":"m3","stance":"support"}],"values":[],"archive":[]}).to_string(),
    ]);
    for _ in 0..2 {
        assert!(matches!(
            fake.run(&sdk).result,
            ReflectionResult::Invalid(_)
        ));
    }
    for request in fake.requests.borrow().iter() {
        assert_eq!(request.open_beliefs, 2);
        assert!(request.input.contains("Likes tea"));
        assert!(!request.input.contains("\ntea\n"));
    }
}

#[test]
fn forgotten_originals_stay_out_of_reflection_recent_and_search() {
    let (_dir, mut sdk) = setup();
    let c = Cancel::new();
    let other = record(&sdk, "alice", "other", 0);
    apply(&sdk, &[TraceId(other)], vec![]);
    let u = UtteranceInput {
        text: "紅茶の秘密".into(),
        ..utterance("alice")
    };
    let a = sdk.record_utterance(&u, &c).unwrap();
    let reply = sdk
        .record_turn(
            &TurnInput {
                text: "紅茶の返事".into(),
                ..turn()
            },
            &c,
        )
        .unwrap();
    record(&sdk, "alice", &u.session_id, u.occurred_at + 500);
    let context = |sdk: &Psynive, session: &str| {
        sdk.prepare_turn_context(
            &TurnContextInput {
                partner_id: "alice".into(),
                session_id: session.into(),
                query: "紅茶".into(),
                belief_budget: None,
                min_similarity: None,
                preferred_directory: None,
                lexical_filter: None,
            },
            None,
            &c,
        )
        .unwrap()
    };
    let hidden = [a.input_id, reply];
    let before = context(&sdk, "other");
    for id in hidden {
        assert!(before.memories.iter().any(|m| m.input_id == id));
    }
    assert_eq!(context(&sdk, &u.session_id).recent.len(), 3);
    interrupt_after_commit(&mut sdk, "alice", &[a.input_id, reply]);
    let scope = sdk.scope("alice").unwrap().unwrap();
    assert_eq!(
        sdk.memory.get(scope, a.input_id, &c).unwrap().unwrap().body,
        u.text
    );
    assert!(matches!(
        sdk.memory_context(&a.partner_id, a.input_id, 0, 0, &c),
        Err(Error::UtteranceMissing)
    ));
    let kept = sdk.list_traces("alice").unwrap().pop().unwrap();
    assert_eq!(
        sdk.memory_context(&kept.partner_id, kept.input_id, 0, 0, &c)
            .unwrap()
            .remove(0)
            .text,
        utterance("alice").text
    );
    assert!(
        context(&sdk, "other")
            .memories
            .iter()
            .all(|m| !hidden.contains(&m.input_id))
    );
    let ctx = context(&sdk, &u.session_id);
    assert_eq!(ctx.recent.len(), 1);
    assert_eq!(ctx.recent[0].text, utterance("alice").text);
    assert!(ctx.memories.is_empty());
    let fake = Fake::new(&[EMPTY]);
    fake.run(&sdk);
    let input = &fake.requests.borrow()[0].input;
    assert_eq!(section(input, "conversation").matches("### ").count(), 1);
    assert!(!input.contains("紅茶"));
}

#[test]
fn replacement_is_required_in_replies_and_only_sent_when_present() {
    let (_dir, sdk) = setup();
    record(&sdk, "alice", "a", 1);
    let fake = Fake::new(&[&proposal("m1")]);
    let ReflectionResult::Applied { created, .. } = fake.run(&sdk).result else {
        panic!("explicit null should be accepted");
    };
    assert_eq!(created.len(), 1);
    record(&sdk, "alice", "b", 2);
    let mut reply = json!({"beliefs":[create("m2")],"values":[],"archive":[],"links":[]});
    reply["beliefs"][0]["statement"] = json!("Likes coffee instead");
    reply["beliefs"][0]
        .as_object_mut()
        .unwrap()
        .remove("replaces");
    let missing = reply.to_string();
    reply["beliefs"][0]["replaces"] = json!("b999");
    let unknown = reply.to_string();
    reply["beliefs"][0]["replaces"] = json!("b2");
    let fake = Fake::new(&[&missing, &unknown, &reply.to_string(), EMPTY]);
    assert!(
        matches!(fake.run(&sdk).result, ReflectionResult::Invalid(reason) if reason.contains("replaces"))
    );
    assert_eq!(
        fake.run(&sdk).result,
        ReflectionResult::Invalid("unknown belief handle b999".into())
    );
    assert!(matches!(
        fake.run(&sdk).result,
        ReflectionResult::Applied { .. }
    ));
    record(&sdk, "alice", "c", 3);
    fake.run(&sdk);
    let requests = fake.requests.borrow();
    assert!(!requests[0].input.contains("- replaces:"));
    assert_eq!(requests[3].input.matches("- replaces:").count(), 1);
    assert!(requests[3].input.contains("- replaces: `b2`"));
}

mod failures;
mod material;
mod read_inputs;
mod retention;

#[test]
fn forgetting_reply_during_generation_invalidates_reflection() {
    let (_dir, sdk) = setup();
    let sdk = std::rc::Rc::new(sdk);
    let c = Cancel::new();
    let reply = turn();
    let id = sdk.record_turn(&reply, &c).unwrap();
    record(&sdk, "alice", &reply.session_id, reply.occurred_at + 1);
    let mut fake = Fake::new(&[&proposal("m1")]);
    let writer = sdk.clone();
    fake.during_generate = Some(Box::new(move || {
        writer.forget_execute("alice", &[id], &c).unwrap();
    }));
    let run = fake.run(&sdk);
    assert!(fake.requests.borrow()[0].input.contains(&reply.text));
    assert_eq!(
        run.result,
        ReflectionResult::Rejected(Rejection::StaleVersion {
            expected: 0,
            actual: 1
        })
    );
    assert!(!sdk.clear_reflection_failures("alice").unwrap());
    assert!(sdk.list_traces("alice").unwrap()[0].reviewed_at.is_none());
    let retry = Fake::new(&[EMPTY]);
    retry.run(&sdk);
    assert!(!retry.requests.borrow()[0].input.contains(&reply.text));
}

fn partner(handle: &str) -> String {
    format!("\n### {handle}\n\n- speaker: `partner`\n\n```text\n  こんにちは。\n\n```\n")
}
fn persona() -> String {
    "\n### context\n\n- speaker: `persona`\n\n```text\nこんにちは！\n```\n".into()
}
fn one_target(input: &str) -> String {
    format!(
        "{}\n## earlier\n\n## conversation\n{}{}",
        input.split_once("\n## earlier").unwrap().0,
        partner("m1"),
        partner("context")
    )
}
