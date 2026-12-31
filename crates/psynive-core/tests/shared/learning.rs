use super::*;
use crate::tests::reflection::{EMPTY, Fake};
use serde_json::json;
use std::{num::NonZeroU32, sync::mpsc, thread, time::Duration};

const TTL: Duration = Duration::from_secs(90);
const DAY: i64 = 86_400_000;

fn setup() -> (tempfile::TempDir, Arc<Core>, SharedPersona) {
    let dir = tempdir().unwrap();
    let core = Arc::new(Core::open(dir.path().join("host.db")).unwrap());
    let sdk = SharedPersona::open(dir.path(), core.clone()).unwrap();
    sdk.import_seed(&seed()).unwrap();
    (dir, core, sdk)
}

#[test]
fn inspect_seed_reads_registered_seed_without_changing_data_version() {
    let (dir, _core, _sdk) = setup();
    let db = rusqlite::Connection::open(dir.path().join("persona.db")).unwrap();
    let data_version = || {
        db.pragma_query_value(None, "data_version", |row| row.get::<_, i64>(0))
            .unwrap()
    };
    let before = data_version();

    assert_eq!(SharedPersona::inspect_seed(dir.path()).unwrap(), seed());
    assert_eq!(data_version(), before);
}

#[test]
fn inspect_seed_reports_missing_seed_for_unregistered_and_empty_databases() {
    let unregistered = tempdir().unwrap();
    let core = Arc::new(Core::open(unregistered.path().join("host.db")).unwrap());
    let _sdk = SharedPersona::open(unregistered.path(), core).unwrap();
    assert!(matches!(
        SharedPersona::inspect_seed(unregistered.path()),
        Err(Error::SeedMissing)
    ));

    let empty = tempdir().unwrap();
    rusqlite::Connection::open(empty.path().join("persona.db")).unwrap();
    assert!(matches!(
        SharedPersona::inspect_seed(empty.path()),
        Err(Error::SeedMissing)
    ));
}

fn acquire(sdk: &SharedPersona, limit: u32) -> ReflectionLease {
    let result = sdk
        .acquire_reflection_lease(limit, TTL, &Cancel::new())
        .unwrap();
    let AcquireReflection::Acquired(lease) = result else {
        panic!("{result:?}")
    };
    lease
}

fn commit(sdk: &SharedPersona, lease: ReflectionLease, reply: &str) -> ReflectionResult {
    let attempt = lease.generate(&Fake::new(&[reply]), NonZeroU32::MAX, &Cancel::new());
    sdk.commit_reflection_attempt(&attempt).unwrap().result
}

fn create(statement: &str, message: &str) -> serde_json::Value {
    json!({"statement":statement,"replaces":null,"evidence":[{"message":message,"stance":"support"}]})
}

fn learn(sdk: &SharedPersona, reply: serde_json::Value) -> Vec<BeliefId> {
    let result = commit(sdk, acquire(sdk, u32::MAX), &reply.to_string());
    let ReflectionResult::Applied { created, .. } = result else {
        panic!("{result:?}")
    };
    created
}

#[test]
fn reflection_runs_off_thread_while_saves_and_forgetting_continue() {
    let (dir, core, mut sdk) = setup();
    let c = &Cancel::new();
    save(&sdk, "chat", 1, "first", "ok");
    for forget in [false, true] {
        let lease = acquire(&sdk, u32::MAX);
        drop(sdk);
        assert_eq!(Arc::strong_count(&core), 1);
        let (started, waiting) = mpsc::channel();
        let (resume, paused) = mpsc::channel();
        let worker = thread::spawn(move || {
            let mut fake = Fake::new(&[EMPTY]);
            fake.during_generate = Some(Box::new(move || {
                started.send(()).unwrap();
                paused.recv().unwrap();
            }));
            lease.generate(&fake, NonZeroU32::MAX, &Cancel::new())
        });
        waiting.recv().unwrap();
        sdk = SharedPersona::open(dir.path(), core.clone()).unwrap();
        assert!(matches!(
            sdk.acquire_consolidation_lease(u32::MAX, TTL, c).unwrap(),
            AcquireConsolidation::Leased { .. }
        ));
        assert!(matches!(
            sdk.release_turn_text("alice", true, c),
            Err(Error::Leased)
        ));
        if forget {
            let pair = sdk.turn_inputs("alice", "u3").unwrap().unwrap();
            let check = sdk.forget_preview("alice", &[pair.1], c).unwrap().check;
            sdk.forget_execute_checked("alice", &[pair.1], &check, c)
                .unwrap();
        } else {
            save(&sdk, "chat", 3, "next", "ok");
        }
        drop(sdk);
        resume.send(()).unwrap();
        let attempt = worker.join().unwrap();
        assert_eq!(Arc::strong_count(&core), 1);
        sdk = SharedPersona::open(dir.path(), core.clone()).unwrap();
        let run = sdk.commit_reflection_attempt(&attempt).unwrap();
        if forget {
            assert!(matches!(
                run.result,
                ReflectionResult::Rejected(Rejection::StaleVersion { .. })
            ));
        } else {
            assert_eq!(run.result, ReflectionResult::NoProposal);
        }
        let status = sdk.reflection_status().unwrap();
        assert_eq!(status.pending_traces, 1);
        assert!(status.lease.is_none());
    }
}

fn piece_text(lease: &ReflectionLease, before: bool, after: bool) -> &str {
    let input = &lease.material().request().input;
    let (_, target) = input.split_once("## conversation\n\n### m1\n\n").unwrap();
    let (fields, block) = target.split_once("\n\n").unwrap();
    assert_eq!(
        fields,
        format!("- speaker: `partner`\n- continuesBefore: {before}\n- continuesAfter: {after}")
    );
    let (fence, body) = block.split_once("text\n").unwrap();
    body.split_once(&format!("\n{fence}\n")).unwrap().0
}

#[test]
fn a_large_paste_uses_fenced_pieces_and_only_excerpts_context() {
    let (_dir, _core, sdk) = setup();
    let c = &Cancel::new();
    let text = format!("先頭{}中央{}末尾", "`".repeat(3000), "🍵".repeat(500_000));
    let reply = format!("開始{}終了", "返答".repeat(1000));
    let pair = save(&sdk, "old", 1, &text, &reply);
    let limit = 32_000;
    let lease = acquire(&sdk, limit);
    let request = lease.material().request().clone();
    assert!(request.size() <= limit as usize);
    assert_eq!(request.input.matches("\n[omitted]\n").count(), 1);
    assert!(request.input.contains("開始返") && request.input.contains("答終了"));
    let prefix = piece_text(&lease, false, true);
    assert!(text.starts_with(prefix));
    assert!(prefix.contains("中央"));
    assert!(
        request
            .input
            .contains(&format!("{}text\n先頭", "`".repeat(3001)))
    );
    assert!(
        request
            .instructions
            .contains("Do not infer the missing text")
    );
    let consumed = prefix.len();
    let fake = Fake::new(&[EMPTY]);
    fake.replies
        .borrow_mut()
        .push_front(Err(ApiError::new(ApiErrorKind::HttpStatus(413))));
    let attempt = lease.generate(&fake, NonZeroU32::MAX, c);
    assert_eq!(
        sdk.commit_reflection_attempt(&attempt).unwrap().result,
        ReflectionResult::InputRejected(413)
    );
    let status = sdk.reflection_status().unwrap();
    assert_eq!(status.input_rejected.len(), 1);
    assert_eq!(status.pending_traces, 1);
    assert!(matches!(
        sdk.acquire_reflection_lease(limit, TTL, c).unwrap(),
        AcquireReflection::Idle
    ));
    assert!(sdk.clear_reflection_failures("alice").unwrap());
    let lease = acquire(&sdk, limit);
    assert_eq!(lease.material().request(), &request);
    let proposal = json!({"beliefs":[create("Tea.", "m1")],"links":[],"archive":[],"values":[]});
    assert!(matches!(
        commit(&sdk, lease, &proposal.to_string()),
        ReflectionResult::Applied { .. }
    ));
    assert_eq!(
        sdk.memory_context("alice", pair.0, 0, 0, c).unwrap()[0].text,
        text
    );
    let tail = acquire(&sdk, u32::MAX);
    assert_eq!(piece_text(&tail, true, false), &text[consumed..]);
    assert!(tail.material().request().input.contains(&reply));
    assert_eq!(commit(&sdk, tail, EMPTY), ReflectionResult::NoProposal);
    save(&sdk, "new", 3, "next", "ok");
    let lease = acquire(&sdk, 32_000);
    assert_eq!(lease.material().read_inputs().len(), 4);
    assert_eq!(
        lease
            .material()
            .request()
            .input
            .matches("[omitted]")
            .count(),
        2
    );
    assert_eq!(commit(&sdk, lease, EMPTY), ReflectionResult::NoProposal);
    assert_eq!(sdk.reflection_status().unwrap().pending_traces, 0);
    let context = sdk
        .prepare_turn_context(
            &TurnContextInput {
                partner_id: "alice".into(),
                session_id: "new".into(),
                query: "next".into(),
                belief_budget: None,
                min_similarity: None,
                preferred_directory: None,
                lexical_filter: None,
            },
            c,
        )
        .unwrap();
    assert!(context.earlier.iter().any(|m| m.text == text));
    let impact = sdk.forget_preview("alice", &[pair.1], c).unwrap();
    assert_eq!(impact.beliefs.len(), 1);
    assert_eq!(
        sdk.forget_execute_checked("alice", &[pair.1], &impact.check, c)
            .unwrap()
            .beliefs,
        1
    );
}

#[test]
fn shared_only_caps_context_on_overflow_before_dropping_targets() {
    let (_dir, _core, sdk) = setup();
    let body = "a".repeat(8000);
    let reply = "b".repeat(8000);
    save(&sdk, "chat", 1, &body, &reply);
    save(&sdk, "chat", 3, "next", "ok");
    let lease = acquire(&sdk, u32::MAX);
    let full = lease.material().request();
    assert!(full.input.contains(&reply));
    let limit = full.size() as u32 - 1;
    assert!(matches!(
        commit(&sdk, lease, "invalid"),
        ReflectionResult::Invalid(_)
    ));
    let lease = acquire(&sdk, limit);
    assert_eq!(lease.material().targets().len(), 2);
    let input = &lease.material().request().input;
    assert!(input.contains(&body));
    assert!(!input.contains("continues"));
    assert!(input.contains(&format!(
        "{}\n[omitted]\n{}",
        "b".repeat(2042),
        "b".repeat(2043)
    )));
    assert_eq!(commit(&sdk, lease, EMPTY), ReflectionResult::NoProposal);
}

fn required(sdk: &SharedPersona) -> u32 {
    let AcquireReflection::InputTooLarge { required_bytes, .. } = sdk
        .acquire_reflection_lease(1, TTL, &Cancel::new())
        .unwrap()
    else {
        panic!("expected a size requirement")
    };
    required_bytes as u32
}

#[test]
fn pieces_reconstruct_the_original_across_reopens_and_count_support_once() {
    let (dir, core, mut sdk) = setup();
    let c = &Cancel::new();
    let text = format!("{}。\n\n{}終", "前".repeat(1100), "tea🍵".repeat(3500));
    let first = save(&sdk, "chat", 1, &text, &"b".repeat(9000));
    let next = save(&sdk, "chat", 3, "next", "ok");
    let limit = required(&sdk);
    assert!(sdk.clear_reflection_failures("alice").unwrap());
    assert!(matches!(
        sdk.acquire_reflection_lease(limit - 1, TTL, c).unwrap(),
        AcquireReflection::InputTooLarge {required_bytes,..} if required_bytes == limit as usize
    ));
    let status = sdk.reflection_status().unwrap();
    assert_eq!(status.pending_traces, 2);
    assert!(status.lease.is_none());
    let lease = acquire(&sdk, limit);
    assert_eq!(lease.material().read_inputs(), [first.0, first.1]);
    let mut seen = piece_text(&lease, false, true).to_owned();
    assert!(seen.ends_with("\n\n"));
    assert!(lease.material().request().input.contains(&format!(
        "{}\n[omitted]\n{}",
        "b".repeat(2042),
        "b".repeat(2043)
    )));
    let original_version = lease.material().base_version();
    let reply =
        json!({"beliefs":[create("Tea.", "m1")],"links":[],"archive":[],"values":[]}).to_string();
    let attempt = lease.generate(&Fake::new(&[&reply]), NonZeroU32::MAX, c);
    let ReflectionResult::Applied { proposal, created } =
        sdk.commit_reflection_attempt(&attempt).unwrap().result
    else {
        panic!()
    };
    assert!(proposal.reviewed_trace_ids.is_empty());
    assert_eq!(
        sdk.commit_reflection_attempt(&attempt).unwrap().result,
        ReflectionResult::Rejected(Rejection::LeaseLost)
    );
    assert!(sdk.list_traces("alice").unwrap()[0].reviewed_at.is_none());
    drop(sdk);
    sdk = SharedPersona::open(dir.path(), core).unwrap();
    let second_limit = required(&sdk);
    assert_eq!(sdk.reflection_status().unwrap().pending_traces, 2);
    let lease = acquire(&sdk, second_limit);
    assert_eq!(lease.material().base_version(), original_version + 1);
    let piece = piece_text(&lease, true, true);
    assert!(text[seen.len()..].starts_with(piece));
    seen.push_str(piece);
    assert_eq!(commit(&sdk, lease, EMPTY), ReflectionResult::NoProposal);
    let link = r#"{"beliefs":[],"links":[{"belief":"b2","message":"m1","stance":"support"}],"archive":[],"values":[]}"#;
    let mut pieces = 2;
    while seen.len() < text.len() {
        let lease = acquire(&sdk, limit + 1000);
        let request = lease.material().request();
        assert!(request.size() <= (limit + 1000) as usize);
        assert!(request.input.contains("Tea.") && request.input.contains("- support: 1\n"));
        let more = request.input.contains("- continuesAfter: true");
        let part = piece_text(&lease, true, more);
        assert!(!part.is_empty());
        seen.push_str(part);
        assert_eq!(more, seen.len() < text.len());
        assert_eq!(commit(&sdk, lease, link), ReflectionResult::NoProposal);
        let traces = sdk.list_traces("alice").unwrap();
        assert_eq!(traces[0].reviewed_at.is_none(), more);
        pieces += 1;
    }
    assert!(pieces >= 4);
    assert_eq!(seen, text);
    let impact = sdk.forget_preview("alice", &[first.0], c).unwrap();
    assert_eq!(impact.beliefs, created);
    assert_eq!(impact.links, 1);
    assert_eq!(sdk.reflection_status().unwrap().pending_traces, 1);
    let lease = acquire(&sdk, 32_000);
    assert!(lease.material().read_inputs().contains(&next.0));
    let input = &lease.material().request().input;
    assert!(!input.contains("continuesBefore"));
    assert_eq!(input.matches("[omitted]").count(), 2);
    assert_eq!(commit(&sdk, lease, EMPTY), ReflectionResult::NoProposal);
    assert_eq!(sdk.reflection_status().unwrap().pending_traces, 0);
}

#[test]
fn repeated_value_links_across_pieces_are_skipped_but_reply_duplicates_are_rejected() {
    let dir = tempdir().unwrap();
    let core = Arc::new(Core::open(dir.path().join("host.db")).unwrap());
    let sdk = SharedPersona::open(dir.path(), core).unwrap();
    sdk.import_seed(&Seed {
        values: vec![SeedValue {
            id: "care".into(),
            statement: "Care for people.".into(),
            rigidity: Rigidity::Preference,
            priority: 0.5,
        }],
        ..seed()
    })
    .unwrap();

    let text = "x".repeat(20_000);
    let pair = save(&sdk, "chat", 1, &text, "ok");
    let limit = required(&sdk) + 1000;
    let link = r#"{"beliefs":[],"links":[],"archive":[],"values":[{"value":"v1","message":"m1","stance":"support"}]}"#;

    let lease = acquire(&sdk, limit);
    let first_piece = piece_text(&lease, false, true).to_owned();
    assert!(text.starts_with(&first_piece));
    assert!(matches!(
        commit(&sdk, lease, link),
        ReflectionResult::Applied { .. }
    ));
    assert_eq!(sdk.0.list_value_traces("care").unwrap().unwrap().len(), 1);

    let lease = acquire(&sdk, limit);
    let second_piece = piece_text(&lease, true, true).to_owned();
    assert!(text[first_piece.len()..].starts_with(&second_piece));
    let duplicate = r#"{"beliefs":[],"links":[],"archive":[],"values":[{"value":"v1","message":"m1","stance":"support"},{"value":"v1","message":"m1","stance":"counter"}]}"#;
    assert_eq!(
        commit(&sdk, lease, duplicate),
        ReflectionResult::Rejected(Rejection::DuplicateLink)
    );
    assert_eq!(sdk.0.list_value_traces("care").unwrap().unwrap().len(), 1);

    let lease = acquire(&sdk, limit);
    assert_eq!(piece_text(&lease, true, true), second_piece);
    assert_eq!(commit(&sdk, lease, link), ReflectionResult::NoProposal);
    assert_eq!(sdk.0.list_value_traces("care").unwrap().unwrap().len(), 1);

    let lease = acquire(&sdk, limit);
    let third_piece = piece_text(&lease, true, true);
    assert!(text[first_piece.len() + second_piece.len()..].starts_with(third_piece));
    assert_eq!(sdk.turn_inputs("alice", "u1").unwrap(), Some(pair));
}

#[test]
fn a_late_save_cannot_restart_or_finish_a_partially_read_turn() {
    let (_dir, _core, sdk) = setup();
    let text = "a".repeat(4300);
    save(&sdk, "chat", 10, &text, "ok");
    let limit = required(&sdk);
    let lease = acquire(&sdk, limit);
    assert_eq!(piece_text(&lease, false, true), &text[..4096]);
    assert_eq!(commit(&sdk, lease, EMPTY), ReflectionResult::NoProposal);

    let older = save(&sdk, "chat", 1, "earlier", "ok");
    let lease = acquire(&sdk, u32::MAX);
    assert_eq!(lease.material().targets().len(), 1);
    assert!(lease.material().read_inputs().contains(&older.0));
    assert_eq!(commit(&sdk, lease, EMPTY), ReflectionResult::NoProposal);
    assert_eq!(sdk.reflection_status().unwrap().pending_traces, 1);

    // Even this short tail needs room for a full piece.
    assert_eq!(required(&sdk), limit);
    let lease = acquire(&sdk, limit);
    assert_eq!(piece_text(&lease, true, false), &text[4096..]);
    assert_eq!(commit(&sdk, lease, EMPTY), ReflectionResult::NoProposal);
    assert_eq!(sdk.reflection_status().unwrap().pending_traces, 0);
}

#[test]
fn failed_rejected_and_lost_attempts_leave_the_same_piece_for_forgetting() {
    let (_dir, _core, sdk) = setup();
    let c = &Cancel::new();
    let pair = save(&sdk, "chat", 1, &"abc".repeat(12000), "ok");
    let limit = 23_000;
    let reply =
        json!({"beliefs":[create("Tea.", "m1")],"links":[],"archive":[],"values":[]}).to_string();
    let ReflectionResult::Applied { created, .. } = commit(&sdk, acquire(&sdk, limit), &reply)
    else {
        panic!()
    };
    let AcquireReflection::Acquired(lease) = sdk
        .acquire_reflection_lease(limit, Duration::ZERO, c)
        .unwrap()
    else {
        panic!()
    };
    let expected = lease.material().clone();
    let replacement = acquire(&sdk, limit);
    assert_eq!(
        commit(&sdk, lease, EMPTY),
        ReflectionResult::Rejected(Rejection::LeaseLost)
    );
    assert_eq!(replacement.material(), &expected);
    let fake = Fake::new(&[]);
    fake.replies
        .borrow_mut()
        .push_back(Err(ApiError::new(ApiErrorKind::HttpStatus(503))));
    let failed = replacement.generate(&fake, NonZeroU32::MAX, c);
    assert_eq!(
        sdk.commit_reflection_attempt(&failed).unwrap().result,
        ReflectionResult::Failed(ApiErrorKind::HttpStatus(503))
    );
    let lease = acquire(&sdk, limit);
    assert_eq!(lease.material(), &expected);
    let bad =
        json!({"beliefs":[create(" ", "m1")],"links":[],"archive":[],"values":[]}).to_string();
    assert_eq!(
        commit(&sdk, lease, &bad),
        ReflectionResult::Rejected(Rejection::InvalidStatement)
    );
    let lease = acquire(&sdk, limit);
    assert_eq!(lease.material(), &expected);
    let preview = sdk.forget_preview("alice", &[pair.0], c).unwrap();
    assert_eq!(preview.beliefs, created);
    let report = sdk
        .forget_execute_checked("alice", &[pair.0], &preview.check, c)
        .unwrap();
    assert_eq!(report.beliefs, 1);
    assert!(matches!(
        commit(&sdk, lease, EMPTY),
        ReflectionResult::Rejected(Rejection::StaleVersion { .. })
    ));
    assert_eq!(sdk.reflection_status().unwrap().pending_traces, 0);
}

#[test]
fn pending_piece_is_kept_only_while_learning_is_enabled() {
    let (_dir, _core, sdk) = setup();
    let c = &Cancel::new();
    let pair = save(&sdk, "old", 1, &"x".repeat(40_000), "ok");
    assert_eq!(
        commit(&sdk, acquire(&sdk, 23_000), EMPTY),
        ReflectionResult::NoProposal
    );
    for n in 1..=20 {
        save(&sdk, "new", 10 * n, "new", "ok");
    }
    assert_eq!(sdk.release_turn_text("alice", true, c).unwrap(), 0);
    assert_eq!(sdk.reflection_status().unwrap().pending_traces, 21);
    assert_eq!(sdk.release_turn_text("alice", false, c).unwrap(), 1);
    assert_eq!(sdk.reflection_status().unwrap().pending_traces, 20);
    assert!(matches!(
        sdk.memory_context("alice", pair.0, 0, 0, c),
        Err(Error::UtteranceMissing)
    ));
}

#[test]
fn failure_limit_keeps_the_target_pending_until_cleared() {
    let (_dir, _core, sdk) = setup();
    let c = &Cancel::new();
    let next = save(&sdk, "chat", 3, "next", "ok");
    let limit = u32::MAX;
    for _ in 0..REFLECTION_FAILURE_LIMIT {
        let lease = acquire(&sdk, limit);
        assert_eq!(lease.material().read_inputs(), [next.0, next.1]);
        assert!(matches!(
            commit(&sdk, lease, "invalid"),
            ReflectionResult::Invalid(_)
        ));
    }
    let status = sdk.reflection_status().unwrap();
    assert_eq!(status.failures[0].failures, REFLECTION_FAILURE_LIMIT);
    assert_eq!(status.pending_traces, 1);
    assert!(matches!(
        sdk.acquire_reflection_lease(limit, TTL, c).unwrap(),
        AcquireReflection::Idle
    ));
    assert!(sdk.clear_reflection_failures("alice").unwrap());
    assert_eq!(
        commit(&sdk, acquire(&sdk, limit), EMPTY),
        ReflectionResult::NoProposal
    );
    assert_eq!(sdk.reflection_status().unwrap().pending_traces, 0);
}

#[test]
fn standalone_keeps_the_original_bytes_or_reports_the_full_size() {
    let dir = tempdir().unwrap();
    let sdk = Psynive::open(dir.path()).unwrap();
    let c = &Cancel::new();
    sdk.import_seed(&seed()).unwrap();
    let text = "発言".repeat(2000);
    sdk.record_utterance(
        &UtteranceInput {
            text: text.clone(),
            ..utterance("alice")
        },
        c,
    )
    .unwrap();
    let Some(PreparedReflection::Ready(material)) =
        sdk.prepare_reflection("alice", u32::MAX, c).unwrap()
    else {
        panic!()
    };
    let request = material.request();
    assert_eq!(
        request.instructions,
        include_str!("../../prompts/reflection_instructions.md")
    );
    assert_eq!(
        request.response_schema,
        include_str!("../../prompts/reflection_schema.json")
    );
    assert_eq!(
        request.input,
        format!(
            "# Input data\n\n- persona: `Aoi`\n\n## values\n\n## beliefs\n\n### b1\n\n- kind: `seed`\n\n```text\nBe kind.\n```\n\n## earlier\n\n## conversation\n\n### m1\n\n- speaker: `partner`\n\n```text\n{text}\n```\n"
        )
    );
    assert!(
        matches!(sdk.acquire_reflection_lease(request.size() as u32 - 1, TTL, c).unwrap(), AcquireReflection::InputTooLarge {required_bytes,..} if required_bytes == request.size())
    );
}

#[test]
fn expiry_uses_reviewed_utterance_time_and_last_support_and_releases_text_once() {
    let (_dir, _core, sdk) = setup();
    let c = &Cancel::new();
    let first = save(&sdk, "first", DAY, "first", "reply");
    let created = learn(
        &sdk,
        json!({
            "beliefs":[create("Open.", "m1"), create("Archived.", "m1")],
            "links":[], "archive":[], "values":[]
        }),
    );
    let last = save(&sdk, "second", 2 * DAY, "again", "reply");
    learn(
        &sdk,
        json!({
            "beliefs":[], "links":[
                {"belief":"b2","message":"m2","stance":"support"},
                {"belief":"b3","message":"m2","stance":"support"}],
            "archive":["b3"], "values":[]
        }),
    );
    let boundary = 92 * DAY;
    for n in (0..20).rev() {
        save(&sdk, "recent", boundary - 1 - n * 10, "recent", "reply");
    }
    assert_eq!(
        commit(&sdk, acquire(&sdk, u32::MAX), EMPTY),
        ReflectionResult::NoProposal
    );
    let impact = || sdk.forget_preview("alice", &[first.0], c).unwrap();
    assert_eq!(sdk.release_turn_text("alice", true, c).unwrap(), 0);
    assert_eq!(impact().beliefs, created);
    save(&sdk, "now", boundary, &"now".repeat(10000), "reply");
    assert_eq!(sdk.release_turn_text("alice", true, c).unwrap(), 0);
    assert_eq!(impact().beliefs, created);
    let partial = acquire(&sdk, 23_000);
    assert!(
        partial
            .material()
            .request()
            .input
            .contains("- continuesAfter: true")
    );
    assert_eq!(commit(&sdk, partial, EMPTY), ReflectionResult::NoProposal);
    assert_eq!(sdk.release_turn_text("alice", true, c).unwrap(), 0);
    assert_eq!(impact().beliefs, created);
    let lease = acquire(&sdk, u32::MAX);
    let version = lease.material().base_version();
    assert_eq!(commit(&sdk, lease, EMPTY), ReflectionResult::NoProposal);
    // Two pairs lost their only evidence links and one aged out of the latest 20.
    assert_eq!(sdk.release_turn_text("alice", true, c).unwrap(), 3);
    assert_eq!(sdk.release_turn_text("alice", true, c).unwrap(), 0);
    assert!(impact().beliefs.is_empty());
    assert_eq!(impact().links, 0);
    for id in [first.0, first.1, last.0, last.1] {
        assert!(matches!(
            sdk.memory_context("alice", id, 0, 0, c),
            Err(Error::UtteranceMissing)
        ));
    }
    save(&sdk, "next", boundary + DAY, "next", "reply");
    let lease = acquire(&sdk, u32::MAX);
    assert_eq!(lease.material().base_version(), version + 2);
    assert!(!lease.material().request().input.contains("Open."));
}

fn prepare_merge(sdk: &SharedPersona) -> (BeliefId, (InputId, InputId), BeliefId) {
    save(sdk, "day1", DAY, "one", "reply");
    learn(
        sdk,
        json!({"beliefs":[create("Established.", "m1")],"links":[],"archive":[],"values":[]}),
    );
    for day in 2..=6 {
        save(sdk, &format!("day{day}"), day * DAY, "again", "reply");
        learn(
            sdk,
            json!({"beliefs":[],"links":[{"belief":"b2","message":format!("m{}", day.min(4)),"stance":"support"}],"archive":[],"values":[]}),
        );
    }
    let hypothesis = |day, statement| {
        let pair = save(sdk, &format!("day{day}"), day * DAY, statement, "reply");
        let ids = learn(
            sdk,
            json!({"beliefs":[create(statement, "m4")],"links":[],"archive":[],"values":[]}),
        );
        (pair, ids[0])
    };
    let (_, source) = hypothesis(7, "Source.");
    let (read_pair, read) = hypothesis(8, "Only read.");
    (source, read_pair, read)
}

#[test]
fn consolidation_status_matches_acquisition_without_writing_or_reclaiming() {
    let (_dir, _core, sdk) = setup();
    let c = &Cancel::new();
    let status = |limit| {
        sdk.0.db.pragma_update(None, "query_only", true).unwrap();
        let result = sdk.consolidation_status(limit, c).unwrap();
        assert_eq!(
            sdk.has_active_learning_lease().unwrap(),
            matches!(result, ConsolidationStatus::Leased { .. })
        );
        sdk.0.db.pragma_update(None, "query_only", false).unwrap();
        result
    };
    assert_eq!(status(0), ConsolidationStatus::Idle);
    prepare_merge(&sdk);
    let Err(Error::ConsolidationInputTooLarge {
        required_bytes,
        limit_bytes,
    }) = sdk.acquire_consolidation_lease(0, TTL, c)
    else {
        panic!("expected oversized input")
    };
    assert_eq!(
        status(0),
        ConsolidationStatus::InputTooLarge {
            required_bytes,
            limit_bytes
        }
    );
    let exact = u32::try_from(required_bytes).unwrap();
    assert_eq!(status(exact), ConsolidationStatus::Pending);
    let AcquireConsolidation::Acquired(lease) =
        sdk.acquire_consolidation_lease(exact, TTL, c).unwrap()
    else {
        panic!("expected consolidation lease")
    };
    assert_eq!(
        status(0),
        ConsolidationStatus::Leased {
            kind: ModelCallKind::Consolidation,
            expires_at: lease.expires_at(),
        }
    );
    sdk.0
        .db
        .execute("UPDATE learning_lease SET expires_at = acquired_at", [])
        .unwrap();
    assert_eq!(status(exact), ConsolidationStatus::Pending);
    // Expiry alone leaves the token valid until the next acquisition.
    let run = sdk
        .commit_consolidation_lease(&lease, &LeaseOutcome::Aborted, "test")
        .unwrap();
    assert_eq!(run.result, ConsolidationResult::NotPermitted);
    save(&sdk, "later", 9 * DAY, "new", "ok");
    let reflection = acquire(&sdk, u32::MAX);
    assert_eq!(
        status(exact),
        ConsolidationStatus::Leased {
            kind: ModelCallKind::Reflection,
            expires_at: reflection.expires_at(),
        }
    );
    c.cancel();
    assert!(matches!(
        sdk.consolidation_status(exact, c),
        Err(Error::Memory(memnive_core::Error::Cancelled))
    ));
}

#[test]
fn consolidation_off_thread_protects_sources_and_other_reads_for_later_forgetting() {
    let (dir, core, sdk) = setup();
    let c = &Cancel::new();
    let (source, read_pair, read) = prepare_merge(&sdk);
    let AcquireConsolidation::Acquired(lease) =
        sdk.acquire_consolidation_lease(u32::MAX, TTL, c).unwrap()
    else {
        panic!()
    };
    assert!(lease.material().request().input.contains("Only read."));
    assert!(matches!(
        sdk.release_turn_text("alice", true, c),
        Err(Error::Leased)
    ));
    drop(sdk);
    assert_eq!(Arc::strong_count(&core), 1);
    let attempt = thread::spawn(move || {
        let fake = Fake::new(&[r#"{"create":[{"statement":"Rule.","sources":["b1","b2"]}]}"#]);
        lease.generate(&fake, &Cancel::new())
    })
    .join()
    .unwrap();
    assert_eq!(Arc::strong_count(&core), 1);
    let sdk = SharedPersona::open(dir.path(), core).unwrap();
    let run = sdk.commit_consolidation_attempt(&attempt).unwrap();
    let ConsolidationResult::Applied { created } = run.result else {
        panic!("{run:?}")
    };
    let rule = created[0];
    assert_eq!(
        sdk.list_history("alice", None).unwrap().events[0],
        HistoryEvent::Consolidation(sdk.0.list_consolidation_events().unwrap().remove(0))
    );
    let evidence = sdk
        .list_belief_evidence("alice", rule, None, c)
        .unwrap()
        .items;
    assert_eq!(evidence.len(), 7);
    assert_eq!(evidence[6].utterance.text, "Source.");
    assert_eq!(evidence[6].links[0].0, source);
    assert_eq!(evidence[6].links[0].1.stance, Stance::Support);
    assert!(
        sdk.list_belief_evidence("bob", rule, None, c)
            .unwrap()
            .items
            .is_empty()
    );
    save(&sdk, "day9", 9 * DAY, "other", "reply");
    learn(
        &sdk,
        json!({"beliefs":[create("Unprotected.", "m4")],"links":[],"archive":[],"values":[]}),
    );
    save(&sdk, "late", 100 * DAY, "later", "reply");
    assert_eq!(
        commit(&sdk, acquire(&sdk, u32::MAX), EMPTY),
        ReflectionResult::NoProposal
    );
    assert_eq!(sdk.release_turn_text("alice", false, c).unwrap(), 0);
    save(&sdk, "next", 101 * DAY, "next", "reply");
    let lease = acquire(&sdk, u32::MAX);
    let input = &lease.material().request().input;
    for kept in ["Be kind.", "Established.", "Source.", "Only read.", "Rule."] {
        assert!(input.contains(kept), "{input}");
    }
    assert!(!input.contains("Unprotected."));
    let preview = sdk.forget_preview("alice", &[read_pair.1], c).unwrap();
    assert_eq!(preview.beliefs, [read, rule]);
    assert!(!preview.beliefs.contains(&source));
    let report = sdk
        .forget_execute_checked("alice", &[read_pair.1], &preview.check, c)
        .unwrap();
    assert_eq!(report.beliefs, 2);
}

#[test]
fn established_partner_belief_survives_without_a_rule() {
    let (_dir, _core, sdk) = setup();
    let first = save(&sdk, "day1", DAY, "first", "ok");
    let ids = learn(
        &sdk,
        json!({"beliefs":[create("Established.", "m1")],"links":[],"archive":[],"values":[]}),
    );
    for day in 2..=3 {
        save(&sdk, &format!("day{day}"), day * DAY, "again", "ok");
        learn(
            &sdk,
            json!({"beliefs":[],"links":[{"belief":"b2","message":format!("m{day}"),"stance":"support"}],"archive":[],"values":[]}),
        );
    }
    save(&sdk, "late", 100 * DAY, "later", "ok");
    assert_eq!(
        commit(&sdk, acquire(&sdk, u32::MAX), EMPTY),
        ReflectionResult::NoProposal
    );
    let c = &Cancel::new();
    sdk.release_turn_text("alice", true, c).unwrap();
    assert_eq!(
        sdk.forget_preview("alice", &[first.0], c).unwrap().beliefs,
        ids
    );
}

#[test]
fn reflection_earlier_stops_at_the_first_turn_of_the_session() {
    let (_dir, _core, sdk) = setup();
    for (session, at, text) in [
        ("old", 10, "Before"),
        ("now", 20, "Start"),
        ("other", 30, "Parallel"),
    ] {
        save(&sdk, session, at, text, "Reply");
        assert_eq!(
            commit(&sdk, acquire(&sdk, u32::MAX), EMPTY),
            ReflectionResult::NoProposal
        );
    }
    save(&sdk, "now", 40, "Continue", "Done");
    let lease = acquire(&sdk, u32::MAX);
    let input = &lease.material().request().input;
    let (_, rest) = input.split_once("## earlier").unwrap();
    let (earlier, _) = rest.split_once("## conversation").unwrap();
    assert!(earlier.contains("Before"), "{input}");
    assert!(!earlier.contains("Parallel"), "{input}");
}

#[test]
fn abort_learning_lease_preserves_a_replacement_without_core() {
    let (dir, core, sdk) = setup();
    save(&sdk, "chat", 1, "first", "ok");
    let old = acquire(&sdk, u32::MAX).token();
    assert!(SharedPersona::abort_learning_lease(dir.path(), &old).unwrap());
    let current = acquire(&sdk, u32::MAX).token();
    drop((sdk, core));
    assert!(!SharedPersona::abort_learning_lease(dir.path(), &old).unwrap());
    assert!(SharedPersona::abort_learning_lease(dir.path(), &current).unwrap());
    assert!(!SharedPersona::abort_learning_lease(dir.path(), &current).unwrap());
}

#[test]
fn abort_learning_lease_checks_version_and_redacts_trigger_errors() {
    let (dir, core, sdk) = setup();
    prepare_merge(&sdk);
    let AcquireConsolidation::Acquired(lease) = sdk
        .acquire_consolidation_lease(u32::MAX, TTL, &Cancel::new())
        .unwrap()
    else {
        panic!("expected consolidation lease")
    };
    let token = lease.token();
    drop((sdk, core));
    let db = rusqlite::Connection::open(dir.path().join("persona.db")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER fail BEFORE DELETE ON learning_lease
                      BEGIN SELECT RAISE(ABORT, 'private message'); END;",
    )
    .unwrap();
    let err = SharedPersona::abort_learning_lease(dir.path(), &token).unwrap_err();
    assert!(!err.to_string().contains("private message"));
    db.execute_batch("DROP TRIGGER fail; PRAGMA user_version = 1")
        .unwrap();
    assert!(matches!(
        SharedPersona::abort_learning_lease(dir.path(), &token),
        Err(Error::UnsupportedSchema {
            found: 1,
            expected: SHARED_VERSION
        })
    ));
    db.pragma_update(None, "user_version", SHARED_VERSION)
        .unwrap();
    assert!(SharedPersona::abort_learning_lease(dir.path(), &token).unwrap());
}

#[test]
fn shared_usage_reads_do_not_resume_releases_or_need_a_host_handle() {
    let (dir, core, sdk) = setup();
    let c = &Cancel::new();
    save(&sdk, "chat", 1, "hello", "ok");
    assert_eq!(
        commit(&sdk, acquire(&sdk, u32::MAX), EMPTY),
        ReflectionResult::NoProposal
    );
    sdk.0
        .db
        .execute_batch("UPDATE shared_turn SET text_state = 'releasing'; PRAGMA query_only = ON")
        .unwrap();
    let totals = sdk.llm_usage(Period::default(), c).unwrap();
    assert_eq!(totals.len(), 1);
    assert_eq!(
        (totals[0].stage, totals[0].calls),
        (LlmUsageStage::Reflection, 1)
    );
    let bounds = [0, i64::MAX];
    let intervals = sdk.llm_usage_by_interval(&bounds, c).unwrap();
    assert_eq!(
        intervals,
        [LlmUsageInterval {
            interval: 0,
            summary: totals[0].clone()
        }]
    );
    drop(sdk);
    drop(core);

    let db = Connection::open(dir.path().join("persona.db")).unwrap();
    db.execute_batch("BEGIN IMMEDIATE").unwrap();
    assert_eq!(
        SharedPersona::inspect_llm_usage(dir.path(), Period::default(), c).unwrap(),
        totals
    );
    assert_eq!(
        SharedPersona::inspect_llm_usage_by_interval(dir.path(), &bounds, c).unwrap(),
        intervals
    );
    assert_eq!(
        db.query_row("SELECT text_state FROM shared_turn", [], |r| r
            .get::<_, String>(0))
            .unwrap(),
        "releasing"
    );
    c.cancel();
    assert!(matches!(
        SharedPersona::inspect_llm_usage(dir.path(), Period::default(), c),
        Err(Error::Memory(memnive_core::Error::Cancelled))
    ));
    assert!(matches!(
        SharedPersona::inspect_llm_usage_by_interval(dir.path(), &bounds, c),
        Err(Error::Memory(memnive_core::Error::Cancelled))
    ));
}

#[test]
fn inspect_usage_never_creates_or_upgrades_a_database() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("persona.db");
    let c = &Cancel::new();
    let read = || SharedPersona::inspect_llm_usage(dir.path(), Period::default(), c);
    assert!(read().is_err());
    assert!(!path.exists());
    let db = Connection::open(&path).unwrap();
    assert!(read().unwrap().is_empty());
    assert!(
        SharedPersona::inspect_llm_usage_by_interval(dir.path(), &[1, 2], c)
            .unwrap()
            .is_empty()
    );
    assert!(matches!(
        SharedPersona::inspect_llm_usage_by_interval(dir.path(), &[1, 1], c),
        Err(Error::Invalid("bounds"))
    ));
    assert_eq!(path.metadata().unwrap().len(), 0);
    db.pragma_update(None, "user_version", 0x5053_0004).unwrap();
    assert!(matches!(
        read(),
        Err(Error::UnsupportedSchema {
            found: 0x5053_0004,
            expected: 0x5053_0005
        })
    ));
    assert!(!db.table_exists(None, "llm_usage").unwrap());
}

#[test]
fn consolidation_usage_survives_reopening_and_retry_without_a_second_charge() {
    struct Timeout;
    impl ReflectionGenerator for Timeout {
        fn provider_id(&self) -> &str {
            "test-provider"
        }
        fn model_id(&self) -> &str {
            "timeout-model"
        }
        fn input_limit_bytes(&self) -> u32 {
            u32::MAX
        }
        fn generate(
            &self,
            _: &ReflectionRequest,
            _: &Cancel,
        ) -> std::result::Result<ReflectionReply, ApiError> {
            thread::sleep(Duration::from_millis(5));
            Err(ApiError::new(ApiErrorKind::Timeout))
        }
    }
    let (dir, core, sdk) = setup();
    let c = &Cancel::new();
    prepare_merge(&sdk);
    let AcquireConsolidation::Acquired(lease) =
        sdk.acquire_consolidation_lease(u32::MAX, TTL, c).unwrap()
    else {
        panic!()
    };
    drop(sdk);
    let attempt = lease.generate(&Timeout, c);
    let after = std::time::SystemTime::now()
        .duration_since(std::time::SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    thread::sleep(Duration::from_millis(5));
    let sdk = SharedPersona::open(dir.path(), core).unwrap();
    for _ in 0..2 {
        let run = sdk.commit_consolidation_attempt(&attempt).unwrap();
        assert_eq!(
            run.result,
            ConsolidationResult::Failed(ApiErrorKind::Timeout)
        );
    }
    let totals = sdk
        .llm_usage(
            Period {
                from: None,
                to: Some(after),
            },
            c,
        )
        .unwrap();
    let group = totals
        .iter()
        .find(|s| s.stage == LlmUsageStage::Consolidation)
        .unwrap();
    assert_eq!(group.model_id, "timeout-model");
    assert_eq!(group.calls, 1);
    assert!(!group.completed);
    assert!(group.duration_ms >= 5);
    assert!(
        sdk.0
            .db
            .prepare(
                "SELECT 1 FROM llm_usage WHERE provider_id = 'test-provider'
        AND failure_reason = 'TIMEOUT' AND partner_id IS NULL"
            )
            .unwrap()
            .exists([])
            .unwrap()
    );
}

#[test]
fn detached_value_stays_detached_through_final_piece() {
    for reset in [false, true] {
        let dir = tempdir().unwrap();
        let core = Arc::new(Core::open(dir.path().join("host.db")).unwrap());
        let sdk = SharedPersona::open(dir.path(), core).unwrap();
        sdk.import_seed(&Seed {
            values: vec![SeedValue {
                id: "care".into(),
                statement: "Care for people.".into(),
                rigidity: Rigidity::Preference,
                priority: 0.5,
            }],
            ..seed()
        })
        .unwrap();
        save(&sdk, "chat", 1, &"x".repeat(4300), "ok");
        let link = r#"{"beliefs":[],"links":[],"archive":[],"values":[{"value":"v1","message":"m1","stance":"support"}]}"#;
        let lease = acquire(&sdk, required(&sdk));
        let trace_id = lease.material().targets()[0];
        assert!(matches!(
            commit(&sdk, lease, link),
            ReflectionResult::Applied { .. }
        ));
        let change = if reset {
            AdminChange::ResetValue {
                value_id: "care".into(),
            }
        } else {
            AdminChange::RemoveValueEvidence {
                value_id: "care".into(),
                trace_id,
            }
        };
        let c = &Cancel::new();
        let (_, version) = sdk.preview_admin_change_checked(&change, c).unwrap();
        assert!(matches!(
            sdk.apply_admin_change_checked(&change, version, c).unwrap(),
            AdminOutcome::Accepted { .. }
        ));
        let count = || {
            sdk.0
                .db
                .query_row("SELECT count(*) FROM removed_piece_value", [], |r| {
                    r.get::<_, i64>(0)
                })
                .unwrap()
        };
        assert_eq!(count(), 1);
        assert_eq!(
            commit(&sdk, acquire(&sdk, u32::MAX), link),
            ReflectionResult::NoProposal
        );
        assert!(sdk.0.list_value_traces("care").unwrap().unwrap().is_empty());
        assert_eq!(count(), 0);
    }
}

#[test]
fn detached_belief_evidence_stays_detached_through_final_piece() {
    for (stance, forget) in [("support", false), ("counter", false), ("support", true)] {
        let (_dir, _core, sdk) = setup();
        let pair = save(&sdk, "chat", 1, &"x".repeat(4300), "ok");
        let link = json!({"beliefs":[],"links":[{"belief":"b1","message":"m1","stance":stance}],"archive":[],"values":[]}).to_string();
        let lease = acquire(&sdk, required(&sdk));
        let trace_id = lease.material().targets()[0];
        assert!(matches!(
            commit(&sdk, lease, &link),
            ReflectionResult::Applied { .. }
        ));
        let belief_id = BeliefId(1);
        let change = if stance == "support" {
            AdminChange::RemoveSupport {
                belief_id,
                trace_id,
            }
        } else {
            AdminChange::RemoveCounter {
                belief_id,
                trace_id,
            }
        };
        let c = &Cancel::new();
        let (_, version) = sdk.preview_admin_change_checked(&change, c).unwrap();
        assert!(matches!(
            sdk.apply_admin_change_checked(&change, version, c).unwrap(),
            AdminOutcome::Accepted { .. }
        ));
        if forget {
            let preview = sdk.forget_preview("alice", &[pair.0], c).unwrap();
            sdk.forget_execute_checked("alice", &[pair.0], &preview.check, c)
                .unwrap();
        } else {
            let lease = acquire(&sdk, u32::MAX);
            let opposite = if stance == "support" {
                "counter"
            } else {
                "support"
            };
            let proposal = lease
                .material()
                .proposal(&link.replace(stance, opposite))
                .unwrap();
            assert!(proposal.operations.is_empty());
            assert_eq!(commit(&sdk, lease, &link), ReflectionResult::NoProposal);
        }
        assert!(
            !sdk.0
                .db
                .prepare("SELECT 1 FROM belief_trace UNION ALL SELECT 1 FROM removed_piece_belief")
                .unwrap()
                .exists([])
                .unwrap()
        );
    }
}
