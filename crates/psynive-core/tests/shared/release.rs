use super::*;
use crate::tests::reflection::{EMPTY, Fake};
use serde_json::json;
use std::time::Duration;

type Pair = (InputId, InputId);

fn setup() -> (tempfile::TempDir, SharedPersona) {
    let dir = tempdir().unwrap();
    let host = Arc::new(Core::open(dir.path().join("host.db")).unwrap());
    let sdk = SharedPersona::open(dir.path(), host).unwrap();
    sdk.import_seed(&Seed {
        beliefs: vec![],
        values: vec![SeedValue {
            id: "quality".into(),
            statement: "Check quality before sharing.".into(),
            priority: 0.5,
            rigidity: Rigidity::CoreValue,
        }],
        ..seed()
    })
    .unwrap();
    (dir, sdk)
}

fn pair(
    sdk: &SharedPersona,
    session: &str,
    at: i64,
    end: i64,
    text: &str,
    delivery: ContextDelivery,
) -> Pair {
    sdk.commit_turn(
        "alice",
        session,
        TurnMessage {
            text,
            occurred_at: at,
            dedupe_key: Some(&format!("u{at}")),
        },
        TurnMessage {
            text: &format!("Answer{at}"),
            occurred_at: end,
            dedupe_key: Some(&format!("r{at}")),
        },
        delivery,
        &Cancel::new(),
    )
    .unwrap()
}

fn turns(sdk: &SharedPersona, session: &str, range: std::ops::RangeInclusive<i64>) -> Vec<Pair> {
    range
        .map(|n| {
            pair(
                sdk,
                session,
                n * 10,
                n * 10 + 1,
                &format!("Question{n}"),
                Supplied,
            )
        })
        .collect()
}

fn originals(sdk: &SharedPersona) -> HashSet<InputId> {
    let scope = sdk.0.scope("alice").unwrap().unwrap();
    sdk.0
        .memory
        .export_memories(scope, 100, None, &Cancel::new())
        .unwrap()
        .memories
        .into_iter()
        .map(|m| m.attributes.input_id)
        .collect()
}

fn ids(pairs: &[Pair]) -> HashSet<InputId> {
    pairs.iter().flat_map(|&(u, r)| [u, r]).collect()
}

fn input(session: &str) -> TurnContextInput {
    TurnContextInput {
        partner_id: "alice".into(),
        session_id: session.into(),
        query: "Question1".into(),
        belief_budget: None,
        min_similarity: None,
        preferred_directory: None,
        lexical_filter: None,
    }
}

fn material(sdk: &SharedPersona) -> ReflectionMaterial {
    let Some(PreparedReflection::Ready(material)) = sdk
        .0
        .prepare_reflection("alice", u32::MAX, &Cancel::new())
        .unwrap()
    else {
        panic!("expected reflection material")
    };
    material
}

#[test]
fn disabled_keeps_twenty_and_released_ids_still_reach_forgetting() {
    let (_dir, sdk) = setup();
    let c = &Cancel::new();
    let old = turns(&sdk, "old", 1..=10);
    let kept = turns(&sdk, "current", 11..=30);
    let other = sdk
        .commit_turn("bob", "old", message("Other"), REPLY, Supplied, c)
        .unwrap();
    let traces = sdk.list_traces("alice").unwrap();
    assert_eq!(sdk.release_turn_text("alice", false, c).unwrap(), 10);
    assert_eq!(sdk.release_turn_text("alice", false, c).unwrap(), 0);
    assert_eq!(sdk.turn_of_input("alice", old[0].0).unwrap(), Some(old[0]));
    assert_eq!(sdk.turn_of_input("alice", old[0].1).unwrap(), Some(old[0]));
    assert_eq!(originals(&sdk), ids(&kept));
    assert_eq!(traces, sdk.list_traces("alice").unwrap());
    assert_eq!(
        sdk.prepare_turn_context(&input("old"), c)
            .unwrap()
            .previously_available_earlier,
        Some(HashSet::new())
    );
    assert!(traces.iter().all(|t| t.reviewed_at.is_none()));
    assert_eq!(sdk.0.evolution_event_count().unwrap(), 0);
    assert_eq!(sdk.0.reflection_status().unwrap().pending_traces, 21);
    assert!(sdk.memory_context("bob", other.1, 0, 0, c).is_ok());
    let context = sdk.prepare_turn_context(&input("current"), c).unwrap();
    assert!(context.earlier.is_empty());
    assert!(context.memories.is_empty());
    let search = SearchMemoriesInput {
        partner_id: "alice".into(),
        query: "Question1".into(),
        ..Default::default()
    };
    let find = FindMemoriesInput {
        partner_id: "alice".into(),
        words: Some("Question1".into()),
        ..Default::default()
    };
    assert!(sdk.search_memories(&search, c).unwrap().items.is_empty());
    assert!(sdk.find_memories(&find, c).unwrap().items.is_empty());
    for id in [old[0].0, old[0].1] {
        assert!(matches!(
            sdk.memory_context("alice", id, 1, 1, c),
            Err(Error::UtteranceMissing)
        ));
    }
    assert_eq!(turns(&sdk, "old", 1..=1), [old[0]]);
    assert_eq!(originals(&sdk), ids(&kept));
    let ready = material(&sdk);
    assert_eq!(ready.session_id(), "current");
    assert_eq!(
        ready.read_inputs().iter().copied().collect::<HashSet<_>>(),
        ids(&kept)
    );
    assert!(!ready.request().input.contains("Question1\n"));
    assert_eq!(ready.targets().len(), 20);
    let pair = [old[0].0, old[0].1];
    let preview = sdk.forget_preview("alice", &pair, c).unwrap();
    assert_eq!(preview.traces, [traces[0].trace_id]);
    let report = sdk
        .forget_execute_checked("alice", &pair, &preview.check, c)
        .unwrap();
    assert_eq!((report.traces, report.memories), (1, 0));
    assert_eq!(sdk.finish_forgetting("alice", c).unwrap(), 0);
    assert_eq!(sdk.turn_inputs("alice", "u10").unwrap(), Some(old[0]));
    assert_eq!(sdk.turn_of_input("alice", old[0].0).unwrap(), Some(old[0]));
    assert_eq!(sdk.turn_of_input("alice", old[0].1).unwrap(), Some(old[0]));
}

#[test]
fn a_new_turn_from_a_slow_clock_survives_release() {
    let (_dir, sdk) = setup();
    let c = &Cancel::new();
    let mut saved = turns(&sdk, "normal", 1..=20);
    saved.push(pair(&sdk, "slow", 1, 2, "Just saved", Supplied));

    assert_eq!(sdk.release_turn_text("alice", false, c).unwrap(), 1);
    assert_eq!(originals(&sdk), ids(&saved[1..]));
}

#[test]
fn twenty_turns_from_a_fast_clock_do_not_evict_a_later_normal_turn() {
    let (_dir, sdk) = setup();
    let c = &Cancel::new();
    let mut saved = turns(&sdk, "fast", 1001..=1020);
    saved.push(pair(&sdk, "normal", 100, 101, "Just saved", Supplied));

    assert_eq!(sdk.release_turn_text("alice", false, c).unwrap(), 1);
    assert_eq!(originals(&sdk), ids(&saved[1..]));
}

fn forget_one(sdk: &SharedPersona, id: InputId) {
    let c = &Cancel::new();
    let preview = sdk.forget_preview("alice", &[id], c).unwrap();
    sdk.forget_execute_checked("alice", &[id], &preview.check, c)
        .unwrap();
}

#[test]
fn incomplete_turns_age_out_without_taking_a_window_slot() {
    let (_dir, sdk) = setup();
    let c = &Cancel::new();
    let all = turns(&sdk, "chat", 1..=23);
    forget_one(&sdk, all[0].0);
    forget_one(&sdk, all[1].1);
    forget_one(&sdk, all[3].1);

    // The fourth turn has only 19 complete successors. Keep its surviving
    // utterance and all 20 complete pairs, including the third turn.
    assert_eq!(sdk.release_turn_text("alice", false, c).unwrap(), 2);
    let mut expected = ids(&all[2..]);
    expected.remove(&all[3].1);
    assert_eq!(originals(&sdk), expected);
    assert_eq!(sdk.0.reflection_status().unwrap().pending_traces, 21);
    assert!(!material(&sdk).read_inputs().contains(&all[1].0));
    assert_eq!(sdk.release_turn_text("alice", false, c).unwrap(), 0);

    let next = turns(&sdk, "chat", 24..=24);
    assert_eq!(sdk.release_turn_text("alice", false, c).unwrap(), 2);
    assert_eq!(originals(&sdk), ids(&[&all[4..], &next].concat()));
}

#[test]
fn incomplete_turns_keep_pending_and_evidence_utterances() {
    let (_dir, sdk) = setup();
    let c = &Cancel::new();
    let old = turns(&sdk, "old", 1..=3);
    forget_one(&sdk, old[0].0);
    forget_one(&sdk, old[1].1);
    forget_one(&sdk, old[2].1);
    let newer = turns(&sdk, "new", 4..=23);
    // The surviving reply has no pending trace. Both utterances still do.
    assert_eq!(sdk.release_turn_text("alice", true, c).unwrap(), 1);
    let mut expected = ids(&newer);
    expected.extend([old[1].0, old[2].0]);
    assert_eq!(originals(&sdk), expected);
    assert_eq!(material(&sdk).read_inputs(), &[old[1].0, old[2].0]);
    let proposal = observe("m1", "Likes tea.");
    assert!(matches!(
        Fake::new(&[&proposal]).run(&sdk.0).result,
        ReflectionResult::Applied { .. }
    ));
    Fake::new(&[EMPTY]).run(&sdk.0);
    assert_eq!(sdk.release_turn_text("alice", true, c).unwrap(), 1);
    expected.remove(&old[2].0);
    assert_eq!(originals(&sdk), expected);
    assert_eq!(sdk.release_turn_text("alice", false, c).unwrap(), 0);
}

#[test]
fn a_missing_reply_without_a_forgetting_record_aborts_release() {
    let (_dir, sdk) = setup();
    let c = &Cancel::new();
    let all = turns(&sdk, "chat", 1..=22);
    let scope = sdk.0.scope("alice").unwrap().unwrap();
    sdk.0.memory.forget(scope, &[all[1].1], c).unwrap();
    let before = originals(&sdk);
    assert!(matches!(
        sdk.release_turn_text("alice", false, c),
        Err(Error::UtteranceMissing)
    ));
    assert_eq!(originals(&sdk), before);
    assert_eq!(sdk.0.reflection_status().unwrap().pending_traces, 22);
}

#[test]
fn releasing_an_oversized_input_keeps_the_partner_blocked() {
    let (_dir, sdk) = setup();
    let c = &Cancel::new();
    let old = pair(&sdk, "old", 1, 2, &"large ".repeat(2000), NotSupplied);
    let ttl = Duration::from_secs(60);
    let AcquireReflection::InputTooLarge { required_bytes, .. } =
        sdk.acquire_reflection_lease(1, ttl, c).unwrap()
    else {
        panic!("expected oversized input")
    };
    let status = sdk.reflection_status().unwrap();
    assert_eq!(status.too_large[0].required_bytes, required_bytes);
    assert!(status.lease.is_none());
    turns(&sdk, "next", 1..=20);
    assert_eq!(sdk.release_turn_text("alice", true, c).unwrap(), 0);
    assert_eq!(sdk.reflection_status().unwrap().pending_traces, 21);
    assert_eq!(sdk.release_turn_text("alice", false, c).unwrap(), 1);
    assert!(matches!(
        sdk.memory_context("alice", old.0, 0, 0, c),
        Err(Error::UtteranceMissing)
    ));
    assert!(matches!(
        sdk.acquire_reflection_lease(1, ttl, c).unwrap(),
        AcquireReflection::Idle
    ));
    assert!(sdk.clear_reflection_failures("alice").unwrap());
    let AcquireReflection::Acquired(lease) =
        sdk.acquire_reflection_lease(u32::MAX, ttl, c).unwrap()
    else {
        panic!("expected next batch")
    };
    assert_eq!(lease.material().targets().len(), 20);
}

#[test]
fn pending_and_twenty_reviewed_survive_even_when_blocked() {
    let (_dir, sdk) = setup();
    let c = &Cancel::new();
    let mut reviewed = turns(&sdk, "past", 2..=25);
    // The last saved pair has the earliest timestamp in the reviewed window.
    reviewed.extend(turns(&sdk, "past", 1..=1));
    for _ in 0..2 {
        Fake::new(&[EMPTY]).run(&sdk.0);
    }
    let pending = turns(&sdk, "next", 26..=55);
    sdk.0
        .db
        .execute(
            "INSERT INTO reflection_failure(partner_id, failures) VALUES ('alice', 3)",
            [],
        )
        .unwrap();
    assert_eq!(sdk.release_turn_text("alice", true, c).unwrap(), 5);
    assert_eq!(originals(&sdk), ids(&[&reviewed[5..], &pending].concat()));
    let status = sdk.0.reflection_status().unwrap();
    assert_eq!(
        (status.pending_traces, status.failures[0].failures),
        (30, 3)
    );
    assert_eq!(sdk.release_turn_text("alice", false, c).unwrap(), 30);
    assert_eq!(originals(&sdk), ids(&pending[10..]));
    assert_eq!(sdk.0.reflection_status().unwrap().failures, status.failures);
    sdk.0.clear_reflection_failures("alice").unwrap();
    let fake = Fake::new(&[EMPTY]);
    assert_eq!(fake.run(&sdk.0).targets.len(), 20);
    assert!(!fake.requests.borrow()[0].input.contains("Question26"));
    assert_eq!(sdk.0.reflection_status().unwrap().pending_traces, 0);
    assert!(
        sdk.0
            .prepare_reflection("alice", u32::MAX, c)
            .unwrap()
            .is_none()
    );
    assert!(sdk.0.run_reflection_step(&fake, c).unwrap().is_none());
    assert!(
        sdk.list_traces("alice").unwrap()[25..35]
            .iter()
            .all(|t| t.reviewed_at.is_none())
    );
}

#[test]
fn save_order_and_surviving_anchors_precede_session_and_message_limits() {
    let (_dir, sdk) = setup();
    let c = &Cancel::new();
    // The latest utterance timestamps belong to older saves. They must not consume session slots.
    pair(&sdk, "tie", 0, 200, "gone", Supplied);
    for at in 21..=24 {
        pair(&sdk, &format!("old{at}"), at, 100, "gone", Supplied);
    }
    pair(&sdk, "mixed", 25, 100, "gone", Supplied);
    let mut kept = vec![];
    for at in 1..=20 {
        kept.push(pair(
            &sdk,
            if at == 1 { "mixed" } else { "keep" },
            at,
            200,
            "kept",
            Supplied,
        ));
    }
    assert_eq!(sdk.release_turn_text("alice", false, c).unwrap(), 6);
    assert_eq!(originals(&sdk), ids(&kept));
    let window = sdk.memory_context("alice", kept[0].0, 1, 1, c).unwrap();
    assert_eq!(
        window.iter().map(|m| m.input_id).collect::<Vec<_>>(),
        [kept[0].0, kept[0].1]
    );
    let earlier = sdk.prepare_turn_context(&input("new"), c).unwrap().earlier;
    assert_eq!(earlier.iter().filter(|m| m.text == "kept").count(), 20);
    assert!(earlier.iter().all(|m| m.text != "gone"));
}

#[test]
fn an_unexpectedly_missing_anchor_is_never_treated_as_released() {
    let (_dir, sdk) = setup();
    let c = &Cancel::new();
    let missing = turns(&sdk, "first", 1..=1)[0];
    let scope = sdk.0.scope("alice").unwrap().unwrap();
    sdk.0.memory.forget(scope, &[missing.0], c).unwrap();
    assert!(matches!(
        sdk.prepare_turn_context(&input("next"), c),
        Err(Error::UtteranceMissing)
    ));
    assert!(matches!(
        sdk.memory_context("alice", missing.0, 0, 0, c),
        Err(Error::UtteranceMissing)
    ));
    assert!(matches!(
        sdk.0.prepare_reflection("alice", u32::MAX, c),
        Err(Error::UtteranceMissing)
    ));
    turns(&sdk, "later", 2..=22);
    let before = originals(&sdk);
    assert!(matches!(
        sdk.release_turn_text("alice", false, c),
        Err(Error::UtteranceMissing)
    ));
    assert_eq!(sdk.0.reflection_status().unwrap().pending_traces, 22);
    assert_eq!(originals(&sdk), before);
}

#[test]
fn lease_blocks_release_until_reclaimed_and_forgetting_finishes_first() {
    let (_dir, mut sdk) = setup();
    let c = &Cancel::new();
    let all = turns(&sdk, "chat", 1..=22);
    let AcquireReflection::Acquired(lease) = sdk
        .0
        .acquire_reflection_lease(u32::MAX, Duration::from_secs(60), c)
        .unwrap()
    else {
        panic!()
    };
    assert!(matches!(
        sdk.release_turn_text("alice", false, c),
        Err(Error::Leased)
    ));
    assert_eq!(originals(&sdk), ids(&all));
    sdk.0
        .db
        .execute(
            "UPDATE learning_lease SET acquired_at = 0, expires_at = 1",
            [],
        )
        .unwrap();
    interrupt_after_commit(&mut sdk.0, "alice", &[all[21].0, all[21].1]);
    assert_eq!(sdk.release_turn_text("alice", false, c).unwrap(), 1);
    assert_eq!(originals(&sdk), ids(&all[1..21]));
    assert_eq!(sdk.finish_all_forgetting(c).unwrap(), 0);
    assert!(
        !sdk.0
            .db
            .prepare("SELECT 1 FROM learning_lease")
            .unwrap()
            .exists([])
            .unwrap()
    );
    let outcome = LeaseOutcome::Reply(ReflectionReply {
        text: EMPTY.into(),
        usage: TokenUsage::default(),
        stop_reason: None,
    });
    let run = sdk
        .0
        .commit_reflection_lease(&lease, &outcome, "fake")
        .unwrap();
    assert!(matches!(
        run.result,
        ReflectionResult::Rejected(Rejection::LeaseLost)
    ));
}

#[test]
fn interrupted_mark_resumes_before_read_learning_or_reopen() {
    for next in ["read", "learn", "open", "notes", "backgrounds"] {
        let (dir, mut sdk) = setup();
        let all = turns(&sdk, "chat", 1..=21);
        let c = Cancel::new();
        let flag = c.clone();
        sdk.0
            .db
            .commit_hook(Some(move || {
                flag.cancel();
                false
            }))
            .unwrap();
        assert!(matches!(
            sdk.release_turn_text("alice", false, &c),
            Err(Error::Memory(memnive_core::Error::Cancelled))
        ));
        sdk.0.db.commit_hook(None::<fn() -> bool>).unwrap();
        assert_eq!(originals(&sdk), ids(&all));
        let c = &Cancel::new();
        assert_eq!(
            sdk.consolidation_status(u32::MAX, c).unwrap(),
            ConsolidationStatus::Idle
        );
        assert_eq!(originals(&sdk), ids(&all));
        match next {
            "read" => assert!(matches!(
                sdk.memory_context("alice", all[0].0, 0, 0, c),
                Err(Error::UtteranceMissing)
            )),
            "learn" => assert!(!material(&sdk).read_inputs().contains(&all[0].0)),
            "notes" => assert!(sdk.export_notes("alice", c).unwrap().is_empty()),
            "backgrounds" => assert!(sdk.export_backgrounds("alice", c).unwrap().is_empty()),
            _ => {
                let host = sdk.0.memory.clone();
                drop(sdk);
                sdk = SharedPersona::open(dir.path(), host).unwrap();
            }
        }
        assert_eq!(originals(&sdk), ids(&all[1..]));
        assert_eq!(sdk.release_turn_text("alice", false, c).unwrap(), 0);
    }
}

#[test]
fn interrupted_confirmation_retries_an_already_deleted_pair() {
    let (dir, sdk) = setup();
    let all = turns(&sdk, "chat", 1..=21);
    sdk.0
        .db
        .execute_batch(
            "CREATE TEMP TRIGGER interrupt BEFORE UPDATE OF text_state ON shared_turn
        WHEN NEW.text_state = 'released' BEGIN SELECT RAISE(ABORT, 'interrupted'); END",
        )
        .unwrap();
    assert!(matches!(
        sdk.release_turn_text("alice", false, &Cancel::new()),
        Err(Error::Sqlite(_))
    ));
    assert_eq!(originals(&sdk), ids(&all[1..]));
    let host = sdk.0.memory.clone();
    drop(sdk);
    let sdk = SharedPersona::open(dir.path(), host).unwrap();
    assert_eq!(
        sdk.0
            .db
            .query_row(
                "SELECT text_state FROM shared_turn WHERE turn_id = 1",
                [],
                |r| r.get::<_, String>(0)
            )
            .unwrap(),
        "released"
    );
}

#[test]
fn host_replies_remain_context_and_forgotten_reads_still_remove_derivations() {
    let (_dir, sdk) = setup();
    let c = &Cancel::new();
    let first = pair(&sdk, "before", 1, 2, "First", NotSupplied);
    let second = pair(&sdk, "before", 3, 4, "Second", NotSupplied);
    Fake::new(&[EMPTY]).run(&sdk.0);
    let belief = pair(&sdk, "now", 5, 6, "I like tea.", NotSupplied);
    let value = pair(&sdk, "now", 7, 8, "Check quality.", Supplied);
    let ready = material(&sdk);
    let (earlier, conversation) = ready.request().input.split_once("## conversation").unwrap();
    assert!(earlier.contains("do not represent the persona's own choices"));
    for (section, role, body) in [
        (earlier, "host", "Answer1"),
        (earlier, "host", "Answer3"),
        (conversation, "host", "Answer5"),
        (conversation, "persona", "Answer7"),
    ] {
        assert!(section.contains(&format!("- speaker: `{role}`\n\n```text\n{body}\n")));
    }
    assert_eq!(
        ready.read_inputs().iter().copied().collect::<HashSet<_>>(),
        ids(&[first, second, belief, value])
    );
    let proposal = json!({
        "beliefs": [{"statement":"Likes tea.", "replaces": null, "evidence":[{"message":"m3","stance":"support"}]}],
        "values": [{"value":"v1","message":"m4","stance":"counter"}],
        "archive": [], "links": []
    });
    let mut fake = Fake::new(&[&proposal.to_string()]);
    fake.limit = ready.request().size() as u32;
    let Some(PreparedReflection::Ready(smaller)) = sdk
        .0
        .prepare_reflection("alice", fake.limit - 1, c)
        .unwrap()
    else {
        panic!("expected trimmed reflection material");
    };
    assert!(smaller.read_inputs().len() < ready.read_inputs().len());
    assert!(matches!(
        fake.run(&sdk.0).result,
        ReflectionResult::Applied { .. }
    ));
    let requests = fake.requests.borrow();
    let sent = &requests[0];
    assert_eq!(sent, ready.request());
    assert!(
        sent.instructions
            .contains("a `speaker` of `partner`, `persona`, or `host`")
    );
    assert!(
        sent.instructions
            .contains("Never attribute a `host` reply or its choices to the persona.")
    );
    assert!(
        !sent
            .instructions
            .contains("a `speaker` of `partner` or `persona`")
    );
    assert_eq!(
        sent.size(),
        sent.instructions.len() + sent.input.len() + sent.response_schema.len()
    );
    let before = sdk.forget_preview("alice", &[first.1], c).unwrap();
    assert_eq!((before.beliefs.len(), before.links), (1, 2));
    let mut kept = turns(&sdk, "routine", 1..=20);
    assert_eq!(sdk.release_turn_text("alice", false, c).unwrap(), 2);
    kept.extend([belief, value]);
    assert_eq!(originals(&sdk), ids(&kept));
    let after = sdk.forget_preview("alice", &[first.1], c).unwrap();
    assert_eq!(before.check, after.check);
    let report = sdk
        .forget_execute_checked("alice", &[first.1], &after.check, c)
        .unwrap();
    assert_eq!((report.beliefs, report.links, report.memories), (1, 2, 0));
    assert_eq!(sdk.release_turn_text("alice", false, c).unwrap(), 2);
}

fn observe(message: &str, statement: &str) -> String {
    if statement.is_empty() {
        return EMPTY.into();
    }
    if statement == "support" {
        return json!({"beliefs":[],"values":[],"archive":[],
            "links":[{"belief":"b1","message":message,"stance":"support"}]})
        .to_string();
    }
    json!({"beliefs":[{"statement":statement,"replaces":null,
        "evidence":[{"message":message,"stance":"support"}]}],
        "values":[],"archive":[],"links":[]})
    .to_string()
}

#[test]
fn shared_retention_across_ten_sessions() {
    const TEA: &str = "I like tea.";
    let schedules: &[(&[(i64, &str)], usize)] = &[
        (&[], 20),
        (&[(10, TEA)], 20),
        (
            &[
                (2, TEA),
                (4, "I play piano."),
                (6, "I keep cats."),
                (8, "I cycle to work."),
                (10, "I speak French."),
            ],
            24,
        ),
        (&[(1, TEA), (2, "support"), (3, "support")], 23),
        (&[(2, TEA), (6, "support"), (10, "support")], 22),
    ];
    for &(schedule, expected) in schedules {
        let (_dir, sdk) = setup();
        let c = &Cancel::new();
        let mut retained = Vec::new();
        let mut released = 0;
        for day in 1..=10 {
            let session = format!("session-{day}");
            let observation = schedule
                .iter()
                .find(|(d, _)| *d == day)
                .map_or("", |(_, o)| *o);
            for turn in 1..=20 {
                let at = day * 86_500_000 + turn * 1000;
                let cited = turn == 10 && !observation.is_empty();
                let text = match (cited, observation) {
                    (false, _) => "Run the tests.",
                    (true, "support") => TEA,
                    (true, text) => text,
                };
                let saved = pair(&sdk, &session, at, at + 1, text, Supplied);
                if day == 10 || cited {
                    retained.push(saved);
                }
            }
            assert_eq!(sdk.release_turn_text("alice", true, c).unwrap(), 0);
            let output = observe(if day == 1 { "m10" } else { "m30" }, observation);
            let run = Fake::new(&[&output]).run(&sdk.0);
            assert_eq!(run.targets.len(), 20);
            assert!(matches!(
                run.result,
                ReflectionResult::NoProposal | ReflectionResult::Applied { .. }
            ));
            released += sdk.release_turn_text("alice", true, c).unwrap();
        }
        let remaining = originals(&sdk);
        assert_eq!(remaining, ids(&retained));
        assert_eq!(remaining.len(), expected * 2);
        assert_eq!(released, 200 - expected);
        assert_eq!(sdk.list_traces("alice").unwrap().len(), 200);
        if expected == 23 {
            // The latest session fills earlier, so all three older supports belong in said.
            let context = sdk.prepare_turn_context(&input("new"), c).unwrap();
            let said = &context.beliefs[0].said;
            assert_eq!(
                said.iter().map(|m| m.input_id).collect::<Vec<_>>(),
                retained[..3].iter().map(|pair| pair.0).collect::<Vec<_>>()
            );
            let scope = sdk.0.scope("alice").unwrap().unwrap();
            sdk.0.memory.forget(scope, &[retained[0].0], c).unwrap();
            assert!(matches!(
                sdk.prepare_turn_context(&input("new"), c),
                Err(Error::UtteranceMissing)
            ));
        }
    }
}
