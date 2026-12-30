use super::{reflection::Fake, *};
use BeliefStatus::{Active, Contested};
use ConsolidationResult::Applied as Consolidated;
use ReflectionResult::{Applied, NotPermitted};
use serde_json::json;

const DAY: i64 = 86_400_000;
const THOUGHT: &str = "私は、この人が迷っていると、結論を急ぎすぎる";
const ORIGINAL: &str = "結論を急がれて困りました。私はまだ迷っています。";
const COMMON_RULE: &str = "私は、迷っている相手には、結論を急ぎすぎることがある";

fn utterance(sdk: &Psynive, partner: &str, session: &str, at: i64, text: &str) -> Trace {
    let cancel = Cancel::new();
    sdk.record_utterance(
        &UtteranceInput {
            partner_id: partner.into(),
            session_id: session.into(),
            text: text.into(),
            occurred_at: at,
            dedupe_key: None,
        },
        &cancel,
    )
    .unwrap()
}

fn reflection_create(message: &str, statement: &str, replaces: Option<&str>) -> String {
    json!({
        "beliefs": [{
            "statement": statement,
    "replaces":replaces,
            "evidence": [{"message":message, "stance": "support"}]
        }],
        "values": [], "archive": [], "links": []
    })
    .to_string()
}

fn reflection_link(message: &str, belief: &str, stance: &str) -> String {
    json!({
        "beliefs": [], "values": [], "archive": [],
        "links": [{"belief":belief, "message":message, "stance": stance}]
    })
    .to_string()
}

fn reflect(fake: &Fake, sdk: &Psynive) -> ReflectionRun {
    sdk.run_reflection_step(fake, &Cancel::new())
        .unwrap()
        .expect("pending reflection")
}

fn context(sdk: &Psynive, partner: &str, query: &str) -> TurnContext {
    sdk.prepare_turn_context(
        &TurnContextInput {
            partner_id: partner.into(),
            session_id: "now".into(),
            query: query.into(),
            belief_budget: None,
            min_similarity: None,
            preferred_directory: None,
            lexical_filter: None,
        },
        None,
        &Cancel::new(),
    )
    .unwrap()
}

fn establish_partner_thought(
    sdk: &Psynive,
    partner: &str,
    statement: &str,
    start: i64,
    deny_first: bool,
) -> (BeliefId, [Trace; 3]) {
    let traces = std::array::from_fn(|i| {
        let session = format!("{partner}-{}", i + 1);
        let at = start + i as i64 * DAY;
        sdk.record_turn(
            &TurnInput {
                partner_id: partner.into(),
                session_id: session.clone(),
                text: "I will listen.".into(),
                occurred_at: at + 1,
                dedupe_key: None,
            },
            &Cancel::new(),
        )
        .unwrap();
        utterance(sdk, partner, &session, at, ORIGINAL)
    });
    let fake = Fake::new(&[&reflection_create("m1", statement, None)]);
    if deny_first {
        fake.permitted.set(false);
        assert_eq!(reflect(&fake, sdk).result, NotPermitted);
        fake.permitted.set(true);
    }
    let first = reflect(&fake, sdk);
    let Applied { created, .. } = first.result else {
        panic!("expected first belief creation: {:?}", first.result)
    };
    let belief_id = created[0];
    for (i, _) in traces[1..].iter().enumerate() {
        fake.replies.borrow_mut().push_back(Ok(ReflectionReply {
            text: reflection_link(&format!("m{}", i + 2), "b2", "support"),
            usage: super::reflection::USAGE,
            stop_reason: None,
        }));
        assert!(matches!(reflect(&fake, sdk).result, Applied { .. }));
    }
    let belief = sdk
        .list_beliefs(partner)
        .unwrap()
        .into_iter()
        .find(|belief| belief.id == belief_id)
        .unwrap();
    assert_eq!(belief.status, Active);
    assert_eq!(belief.evidence.support.sessions, 3);
    (belief_id, traces)
}

#[test]
fn experience_consolidates_across_partners_and_forgetting_cascades() {
    let (_dir, sdk) = super::setup();
    let (a_belief, a_traces) = establish_partner_thought(&sdk, "alice", THOUGHT, 0, true);
    assert!(
        context(&sdk, "alice", "")
            .beliefs
            .iter()
            .any(|belief| belief.id == a_belief)
    );
    let (b_belief, _) = establish_partner_thought(&sdk, "bob", THOUGHT, 10 * DAY, false);

    let merge_reply =
        json!({"create":[{"statement":COMMON_RULE,"sources":["b1","b2"]}]}).to_string();
    let merger = Fake::new(&[&merge_reply]);
    let result = sdk
        .run_consolidation_step(&merger, &Cancel::new())
        .unwrap()
        .unwrap();
    let Consolidated { created } = result.result else {
        panic!("expected a consolidation")
    };
    let common = created[0];
    assert!(sdk.belief_sources(common).unwrap().contains(&a_belief));
    assert!(sdk.belief_sources(common).unwrap().contains(&b_belief));
    assert_eq!(
        sdk.list_beliefs("carol")
            .unwrap()
            .iter()
            .find(|b| b.id == common)
            .unwrap()
            .status,
        Active
    );

    let own = "結論を急がれると、私も迷っています。";
    utterance(&sdk, "carol", "carol-1", 20 * DAY, own);
    let query = "結論を急がれて迷っています";
    assert!(
        context(&sdk, "alice", query)
            .earlier
            .iter()
            .any(|message| message.text == ORIGINAL)
    );
    let carol = context(&sdk, "carol", query);
    utterance(&sdk, "alice", "shared", 21 * DAY, "アリスの今の発言");
    utterance(&sdk, "carol", "shared", 21 * DAY, "キャロルの今の発言");
    let shared = sdk
        .prepare_turn_context(
            &TurnContextInput {
                partner_id: "carol".into(),
                session_id: "shared".into(),
                query: String::new(),
                belief_budget: None,
                min_similarity: None,
                preferred_directory: None,
                lexical_filter: None,
            },
            None,
            &Cancel::new(),
        )
        .unwrap();
    let recent: Vec<_> = shared.recent.iter().map(|m| m.text.as_str()).collect();
    assert_eq!(recent, ["キャロルの今の発言"]);
    assert!(carol.earlier.iter().any(|message| message.text == own));
    let ids: Vec<_> = carol.beliefs.iter().map(|belief| belief.id).collect();
    assert!(ids.contains(&common));
    assert!(!ids.contains(&a_belief));
    assert!(!ids.contains(&b_belief));
    assert!(!carol.recent.iter().any(|message| message.text == ORIGINAL));
    assert!(
        !carol
            .memories
            .iter()
            .chain(&carol.earlier)
            .any(|message| message.text == ORIGINAL)
    );

    let input = a_traces[0].input_id;
    let preview = sdk
        .forget_preview("alice", &[input], &Cancel::new())
        .unwrap();
    assert_eq!(preview.inputs, 1);
    assert_eq!(preview.traces, [a_traces[0].trace_id]);
    assert_eq!(preview.beliefs, [a_belief, common]);
    assert_eq!(preview.links, 3);
    assert_eq!(
        sdk.forget_execute("alice", &[input], &Cancel::new())
            .unwrap(),
        ForgetReport {
            traces: 1,
            beliefs: 2,
            links: 3,
            memories: 1
        }
    );
    assert!(
        sdk.list_beliefs("alice")
            .unwrap()
            .iter()
            .all(|belief| belief.id != a_belief)
    );
    assert!(
        sdk.list_beliefs("carol")
            .unwrap()
            .iter()
            .all(|belief| belief.id != common)
    );
    assert!(
        sdk.list_beliefs("bob")
            .unwrap()
            .iter()
            .any(|belief| belief.id == b_belief)
    );

    let calls = sdk.list_model_calls().unwrap();
    assert_eq!(calls.len(), 7);
    assert_eq!(
        calls
            .iter()
            .filter(|call| call.kind == ModelCallKind::Reflection)
            .count(),
        6
    );
    assert_eq!(
        calls
            .iter()
            .filter(|call| call.kind == ModelCallKind::Consolidation)
            .count(),
        1
    );
}

#[test]
fn counterevidence_contests_a_belief_and_established_replacement_hides_it() {
    let (_dir, sdk) = super::setup();
    let (old, _) = establish_partner_thought(&sdk, "alice", THOUGHT, 0, false);
    let _counter_traces: [Trace; 3] = std::array::from_fn(|i| {
        utterance(
            &sdk,
            "alice",
            &format!("change-{}", i + 1),
            4 * DAY + i as i64 * DAY,
            "最近は待ってくれるから、自分で決められています。",
        )
    });
    let replies = vec![reflection_link("m4", "b2", "counter"); 3];

    let counter = Fake::new(&[]);
    for reply in replies {
        counter.replies.borrow_mut().push_back(Ok(ReflectionReply {
            text: reply,
            usage: super::reflection::USAGE,
            stop_reason: None,
        }));
    }
    for _ in 0..3 {
        assert!(matches!(reflect(&counter, &sdk).result, Applied { .. }));
    }
    assert_eq!(
        sdk.list_beliefs("alice")
            .unwrap()
            .into_iter()
            .find(|b| b.id == old)
            .unwrap()
            .status,
        Contested
    );

    let replacement_traces: [Trace; 3] = std::array::from_fn(|i| {
        utterance(
            &sdk,
            "alice",
            &format!("improved-{}", i + 1),
            8 * DAY + i as i64 * DAY,
            "今は先に気持ちを聞いてくれるので、自分で決められます。",
        )
    });
    let first_reply = reflection_create(
        "m4",
        "私は、この人が迷っているとき、先に気持ちを聞けるようになった",
        Some("b2"),
    );
    let successor_fake = Fake::new(&[&first_reply]);
    let created = reflect(&successor_fake, &sdk).result;
    let Applied { created, .. } = created else {
        panic!()
    };
    let replacement = created[0];
    for _trace in &replacement_traces[1..] {
        successor_fake
            .replies
            .borrow_mut()
            .push_back(Ok(ReflectionReply {
                text: reflection_link("m4", "b3", "support"),
                usage: super::reflection::USAGE,
                stop_reason: None,
            }));
        assert!(matches!(
            reflect(&successor_fake, &sdk).result,
            Applied { .. }
        ));
    }
    let beliefs = sdk.list_beliefs("alice").unwrap();
    let successor = beliefs
        .iter()
        .find(|belief| belief.id == replacement)
        .unwrap();
    assert_eq!(successor.replaces, Some(old));
    assert_eq!(successor.status, Active);
    assert_eq!(
        beliefs
            .iter()
            .find(|belief| belief.id == old)
            .unwrap()
            .status,
        Contested
    );
    let ctx = context(&sdk, "alice", "");
    assert!(ctx.beliefs.iter().any(|belief| belief.id == replacement));
    assert!(!ctx.beliefs.iter().any(|belief| belief.id == old));
    assert!(ctx.replaced.contains(&old));
}
