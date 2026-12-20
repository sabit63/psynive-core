use super::*;

fn start() -> (tempfile::TempDir, Conversation, Cancel) {
    let (dir, home, sdk) = setup_persona();
    let chat = Conversation::open(&home, "aoi", "alice", "session").unwrap();
    drop(sdk);
    (dir, chat, Cancel::new())
}

fn search(chat: &mut Conversation, c: &Cancel) -> Vec<InputId> {
    chat.forget_search(None, None, None, c)
        .unwrap()
        .items
        .into_iter()
        .map(|item| item.input_id)
        .collect()
}

#[test]
fn turns_share_context_and_suppress_only_the_latest_duplicate_note() {
    let (dir, mut chat, c) = start();
    for (partner, session) in [("bad id", "s"), ("alice", "")] {
        assert!(matches!(
            Conversation::open(
                &Home::resolve(Some(dir.path())).unwrap(),
                "aoi",
                partner,
                session
            ),
            Err(Error::Invalid(_))
        ));
    }
    assert!(chat.turn("hello", 1, &c).unwrap().saved);
    let sdk = Psynive::open(chat.dir()).unwrap();
    assert_eq!(sdk.list_traces("alice").unwrap()[0].session_id, "session");
    drop(sdk);
    assert!(chat.reply("hi", 2, &c).unwrap());
    assert!(chat.remember("tea", 3, &c).unwrap());
    assert!(!chat.remember("tea", 4, &c).unwrap());
    assert!(chat.remember("cancel tea", 5, &c).unwrap());
    assert!(chat.remember("tea", 6, &c).unwrap());
    let ctx = chat.turn("again", 7, &c).unwrap().context;
    let texts = |messages: Vec<Message>| messages.into_iter().map(|m| m.text).collect::<Vec<_>>();
    assert_eq!(texts(ctx.notes), ["tea", "cancel tea", "tea"]);
    assert_eq!(texts(ctx.recent), ["hello", "hi", "again"]);
    let mut bob = Conversation::open(
        &Home::resolve(Some(dir.path())).unwrap(),
        "aoi",
        "bob",
        "session",
    )
    .unwrap();
    assert!(bob.turn("hello", 8, &c).unwrap().context.notes.is_empty());
    assert_eq!(search(&mut chat, &c).len(), 6);
}

#[test]
fn selection_returns_caller_output_for_prepared_and_saved_turns() {
    let (dir, mut previous, c) = start();
    previous.turn("darjeeling", 1, &c).unwrap();
    let home = Home::resolve(Some(dir.path())).unwrap();
    let mut chat = Conversation::open(&home, "aoi", "alice", "next").unwrap();

    let (ctx, text) = chat
        .prepare_context_with_selection("darjeeling", None, &c, |candidates| EarlierSelection {
            included: [candidates[0].input_id].into(),
            output: candidates[0].text.clone(),
        })
        .unwrap();
    assert_eq!(text, "darjeeling");
    assert_eq!(ctx.earlier[0].text, text);
    assert!(ctx.recent.is_empty() && ctx.memories.is_empty());

    let (turn, id) = chat
        .turn_with_selection("darjeeling", 2, Some("key"), None, &c, |candidates| {
            EarlierSelection {
                included: Default::default(),
                output: candidates[0].input_id,
            }
        })
        .unwrap();
    assert!(turn.saved);
    assert_eq!(turn.context.recent.len(), 1);
    assert!(turn.context.earlier.is_empty());
    assert_eq!(id, ctx.earlier[0].input_id);
    assert_eq!(turn.context.memories[0].input_id, id);

    assert!(matches!(
        chat.turn_with_selection::<()>("changed", 2, Some("key"), None, &c, |_| {
            panic!("selection ran after a save conflict")
        }),
        Err(Error::Memory(memnive_core::Error::Conflict))
    ));
}

#[test]
fn selection_during_forgetting_sees_only_surviving_earlier_messages() {
    let (dir, mut previous, c) = start();
    let forgotten = previous.turn("remove", 1, &c).unwrap().context.recent[0].input_id;
    previous.turn("keep", 2, &c).unwrap();
    let home = Home::resolve(Some(dir.path())).unwrap();
    let mut chat = Conversation::open(&home, "aoi", "alice", "next").unwrap();
    assert!(search(&mut chat, &c).contains(&forgotten));
    let token = chat.forget_preview(&[forgotten], 3, &c).unwrap().token;
    chat.forget_execute(&[forgotten], &token, 4, &c).unwrap();

    chat.begin_search();
    let (turn, candidates) = chat
        .turn_with_selection("forget", 5, None, None, &c, |messages| EarlierSelection {
            included: Default::default(),
            output: messages.iter().map(|m| m.text.clone()).collect::<Vec<_>>(),
        })
        .unwrap();
    assert!(!turn.saved);
    assert_eq!(candidates, ["keep"]);
}

#[test]
fn selection_honors_cancellation_without_a_query_or_conversation() {
    let (_dir, _home, sdk) = setup_persona();
    let c = Cancel::new();
    let input = TurnContextInput {
        partner_id: "alice".into(),
        session_id: "session".into(),
        query: String::new(),
        belief_budget: None,
        min_similarity: None,
    };
    let result = sdk.prepare_turn_context_with_selection(&input, None, &c, |candidates| {
        c.cancel();
        EarlierSelection::all(candidates)
    });
    assert!(matches!(
        result,
        Err(Error::Memory(memnive_core::Error::Cancelled))
    ));
}

#[test]
fn keyed_retry_after_context_failure_reuses_utterance_and_trace() {
    let (_dir, mut chat, c) = start();
    // Make the belief unreadable during context preparation, after the trace commits.
    let db = Connection::open(chat.dir().join("persona.db")).unwrap();
    let original: Vec<(i64, String)> = db
        .prepare("SELECT belief_id, statement FROM belief")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    db.execute("UPDATE belief SET statement = CAST(X'ff' AS TEXT)", [])
        .unwrap();
    assert!(matches!(
        chat.turn_with_dedupe_key("hello", 1, Some("turn-1"), &c),
        Err(Error::Sqlite(rusqlite::Error::Utf8Error(..)))
    ));
    for (id, statement) in original {
        db.execute(
            "UPDATE belief SET statement = ? WHERE belief_id = ?",
            rusqlite::params![statement, id],
        )
        .unwrap();
    }
    let sdk = Psynive::open(chat.dir()).unwrap();
    let before = sdk.list_traces("alice").unwrap();
    assert_eq!(before.len(), 1);
    drop(sdk);

    let turn = chat
        .turn_with_dedupe_key("hello", 1, Some("turn-1"), &c)
        .unwrap();
    assert!(turn.saved);
    assert_eq!(turn.context.recent.len(), 1);
    assert_eq!(turn.context.recent[0].input_id, before[0].input_id);
    let sdk = Psynive::open(chat.dir()).unwrap();
    assert_eq!(sdk.list_traces("alice").unwrap(), before);
}

#[test]
fn keyed_retry_with_a_different_timestamp_conflicts() {
    let (_dir, mut chat, c) = start();
    chat.turn_with_dedupe_key("hello", 1, Some("turn-1"), &c)
        .unwrap();
    assert!(matches!(
        chat.turn_with_dedupe_key("hello", 2, Some("turn-1"), &c),
        Err(Error::Memory(memnive_core::Error::Conflict))
    ));
}

#[test]
fn preview_evicts_all_excerpts_forgotten_by_another_conversation() {
    let (_root, home, sdk) = setup_persona();
    drop(sdk);
    let c = Cancel::new();
    let mut first = Conversation::open(&home, "aoi", "alice", "one").unwrap();
    let mut other = Conversation::open(&home, "aoi", "alice", "two").unwrap();
    first.turn("first", 1, &c).unwrap();
    first.reply("second", 2, &c).unwrap();
    first.remember("third", 3, &c).unwrap();
    let ids = search(&mut first, &c);
    assert_eq!(ids.len(), 3);
    search(&mut other, &c);
    let removed = &ids[..2];
    let token = other.forget_preview(removed, 4, &c).unwrap().token;
    other.forget_execute(removed, &token, 5, &c).unwrap();

    assert!(matches!(
        first.forget_preview(&ids, 6, &c),
        Err(Error::Forgotten)
    ));
    for &id in removed {
        assert!(matches!(
            first.forget_preview(&[id], 7, &c),
            Err(Error::Invalid("input_ids"))
        ));
    }
    assert_eq!(
        first
            .forget_preview(&ids[2..], 8, &c)
            .unwrap()
            .preview
            .inputs,
        1
    );
}

#[test]
fn deletion_pauses_all_writes_through_the_end_of_the_turn() {
    let (_dir, mut chat, c) = start();
    chat.turn("first", 1, &c).unwrap();
    chat.reply("second", 2, &c).unwrap();
    chat.remember("third", 3, &c).unwrap();
    let ids = search(&mut chat, &c);
    assert_eq!(ids.len(), 3);
    assert!(!chat.turn("forget", 4, &c).unwrap().saved);
    assert!(!chat.reply("checking", 5, &c).unwrap());
    assert!(matches!(
        chat.remember("blocked", 6, &c),
        Err(Error::ForgetActive)
    ));
    let plan = chat
        .forget_preview(&[ids[2], ids[0], ids[2]], 7, &c)
        .unwrap();
    assert_eq!(plan.preview.inputs, 2);
    let mut covered = vec![ids[0], ids[2]];
    covered.sort_unstable();
    assert!(plan.candidates.iter().map(|c| c.input_id).eq(covered));
    let report = chat
        .forget_execute(&[ids[0], ids[2]], &plan.token, 8, &c)
        .unwrap();
    assert_eq!((report.memories, report.traces), (2, 1));
    assert!(matches!(
        chat.forget_execute(&ids, &plan.token, 9, &c),
        Err(Error::Invalid(_))
    ));
    assert!(!chat.reply("done", 10, &c).unwrap());
    assert!(matches!(
        chat.remember("blocked", 11, &c),
        Err(Error::ForgetEnding)
    ));
    assert!(chat.turn("next", 12, &c).unwrap().saved);
    assert!(chat.reply("ok", 13, &c).unwrap());
    assert!(chat.remember("new", 14, &c).unwrap());
    let remaining = search(&mut chat, &c);
    assert_eq!(remaining.len(), 4);
    assert!(remaining.contains(&ids[1]));
}

#[test]
fn cancel_revokes_the_ticket_only_after_opening_the_database() {
    let (_dir, mut chat, c) = start();
    assert!(!chat.forget_cancel(&c).unwrap());
    assert!(chat.reply("hello", 1, &c).unwrap());
    let ids = search(&mut chat, &c);
    let token = chat.forget_preview(&ids, 2, &c).unwrap().token;
    let owner = Psynive::open(chat.dir()).unwrap();
    assert!(chat.forget_cancel(&c).unwrap_err().is_in_use());
    assert!(chat.reply("blocked", 3, &c).unwrap_err().is_in_use());
    drop(owner);
    assert!(!chat.turn("still paused", 4, &c).unwrap().saved);
    chat.forget_execute(&ids, &token, 5, &c).unwrap();
    chat.turn("next", 6, &c).unwrap();
    let ids = search(&mut chat, &c);
    let token = chat.forget_preview(&ids, 7, &c).unwrap().token;
    assert!(chat.forget_cancel(&c).unwrap());
    assert!(!chat.forget_cancel(&c).unwrap());
    assert!(matches!(
        chat.forget_execute(&ids, &token, 8, &c),
        Err(Error::InvalidConfirmation)
    ));
    assert!(!chat.reply("cancelled", 9, &c).unwrap());
    assert!(chat.turn("resume", 10, &c).unwrap().saved);
    assert_eq!(search(&mut chat, &c).len(), 2);
}

#[test]
fn invalid_arguments_pause_writes_and_revoke_previews() {
    let (_dir, mut chat, c) = start();
    assert!(matches!(chat.turn(" ", 0, &c), Err(Error::Invalid(_))));
    assert!(matches!(chat.reply("", 0, &c), Err(Error::Invalid(_))));
    assert!(matches!(chat.remember("\n", 0, &c), Err(Error::Invalid(_))));
    let id = chat.turn("hello", 1, &c).unwrap().context.recent[0].input_id;
    // Like every forget operation, previews and executions open the database before checking IDs.
    let owner = Psynive::open(chat.dir()).unwrap();
    assert!(chat.forget_preview(&[id], 2, &c).unwrap_err().is_in_use());
    assert!(
        chat.forget_execute(&[id], "x", 2, &c)
            .unwrap_err()
            .is_in_use()
    );
    drop(owner);
    assert!(matches!(
        chat.forget_preview(&[id], 2, &c),
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        chat.forget_execute(&[id], "x", 2, &c),
        Err(Error::Invalid(_))
    ));
    assert!(!chat.turn("paused", 3, &c).unwrap().saved);
    assert_eq!(search(&mut chat, &c), [id]);
    let token = chat.forget_preview(&[id], 4, &c).unwrap().token;
    assert!(matches!(
        chat.forget_preview(&[], 5, &c),
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        chat.forget_execute(&[id], &token, 6, &c),
        Err(Error::InvalidConfirmation)
    ));
    chat.forget_cancel(&c).unwrap();
    let owner = Psynive::open(chat.dir()).unwrap();
    assert!(matches!(
        chat.forget_search_more("unknown", &c),
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        chat.forget_search(Some(" "), None, None, &c),
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        chat.forget_search(None, Some(2), Some(2), &c),
        Err(Error::Invalid(_))
    ));
    drop(owner);
    assert!(!chat.turn("still paused", 7, &c).unwrap().saved);
}

#[test]
fn confirmations_are_bound_to_selection_time_and_conversation() {
    let (dir, mut chat, c) = start();
    chat.turn("one", 1, &c).unwrap();
    chat.turn("two", 2, &c).unwrap();
    let ids = search(&mut chat, &c);
    let old = chat.forget_preview(&ids, 10, &c).unwrap().token;
    let token = chat.forget_preview(&ids, 10, &c).unwrap().token;
    for (selection, key, now) in [
        (&ids[..], old.as_str(), 10),
        (&ids[..], "wrong", 10),
        (&ids[..1], &token, 10),
        (&ids[..], &token, 9),
        (&ids[..], &token, 3_600_010),
    ] {
        assert!(matches!(
            chat.forget_execute(selection, key, now, &c),
            Err(Error::InvalidConfirmation)
        ));
    }
    let mut restarted = Conversation::open(
        &Home::resolve(Some(dir.path())).unwrap(),
        "aoi",
        "alice",
        "session",
    )
    .unwrap();
    assert_eq!(search(&mut restarted, &c), ids);
    assert!(matches!(
        restarted.forget_execute(&ids, &token, 11, &c),
        Err(Error::InvalidConfirmation)
    ));
    assert_eq!(
        chat.forget_execute(&ids, &token, 3_600_009, &c)
            .unwrap()
            .memories,
        2
    );
}

#[test]
fn changed_plan_consumes_confirmation_without_deleting_or_resuming_writes() {
    let (_dir, mut chat, c) = start();
    chat.turn("hello", 1, &c).unwrap();
    let ids = search(&mut chat, &c);
    let token = chat.forget_preview(&ids, 2, &c).unwrap().token;
    let sdk = Psynive::open(chat.dir()).unwrap();
    let trace = sdk.list_traces("alice").unwrap()[0].trace_id;
    apply(
        &sdk,
        &[trace],
        vec![create(ProposedScope::Partner, "new belief", &[trace])],
    );
    drop(sdk);
    assert!(matches!(
        chat.forget_execute(&ids, &token, 3, &c),
        Err(Error::ForgetChanged)
    ));
    assert!(matches!(
        chat.forget_execute(&ids, &token, 4, &c),
        Err(Error::InvalidConfirmation)
    ));
    assert!(!chat.turn("paused", 5, &c).unwrap().saved);
    let plan = chat.forget_preview(&ids, 6, &c).unwrap();
    assert_eq!(plan.preview.beliefs.len(), 1);
    assert_eq!(search(&mut chat, &c), ids);
    assert_eq!(
        chat.forget_execute(&ids, &plan.token, 7, &c)
            .unwrap()
            .beliefs,
        1
    );
}

#[test]
fn cursor_preserves_filters_and_previous_selections() {
    let (dir, mut chat, c) = start();
    let sdk = Psynive::open(chat.dir()).unwrap();
    for i in 0..23 {
        sdk.record_note("alice", &format!("ORBIT782 excerpt {i}"), i, None, &c)
            .unwrap();
    }
    sdk.record_note("alice", "unrelated", 5, None, &c).unwrap();
    drop(sdk);
    let page = chat
        .forget_search(Some("ORBIT782"), Some(1), Some(22), &c)
        .unwrap();
    assert_eq!(page.items.len(), 20);
    let cursor = page.next_cursor.unwrap();
    let mut other = Conversation::open(
        &Home::resolve(Some(dir.path())).unwrap(),
        "aoi",
        "alice",
        "other",
    )
    .unwrap();
    assert!(matches!(
        other.forget_search_more(&cursor, &c),
        Err(Error::Invalid(_))
    ));
    let rest = chat.forget_search_more(&cursor, &c).unwrap();
    assert_eq!(rest.items.len(), 1);
    assert_eq!(rest.items[0].at, 1);
    let ids = [page.items[0].input_id, rest.items[0].input_id];
    assert_eq!(chat.forget_preview(&ids, 25, &c).unwrap().preview.inputs, 2);
}

#[test]
fn first_operation_and_subsequent_forget_operations_finish_pending_deletions() {
    let (_dir, mut chat, c) = start();
    for i in 0..4 {
        let mut sdk = Psynive::open(chat.dir()).unwrap();
        let note = sdk.record_note("alice", "remove", i, None, &c).unwrap();
        interrupt_after_commit(&mut sdk, "alice", &[note]);
        drop(sdk);
        match i {
            0 => assert!(chat.reply("hello", 3, &c).unwrap()),
            1 => assert!(!chat.forget_cancel(&c).unwrap()),
            2 => assert!(matches!(
                chat.forget_preview(&[note], 4, &c),
                Err(Error::Invalid(_))
            )),
            _ => chat.finish_forgetting(&c).unwrap(),
        }
        let sdk = Psynive::open(chat.dir()).unwrap();
        let scope = sdk.notes_scope("alice", false, &c).unwrap().unwrap();
        assert!(sdk.memory.get(scope, note, &c).unwrap().is_none());
    }
}

#[test]
fn fence_exceeds_every_backtick_run() {
    assert_eq!(fence("plain"), "```");
    assert_eq!(fence("```\n# heading\n````"), "`````");
}

#[test]
fn failed_execution_preserves_the_cause_and_requires_a_new_search() {
    let (_dir, mut chat, c) = start();
    chat.turn("hello", 1, &c).unwrap();
    let ids = search(&mut chat, &c);
    let token = chat.forget_preview(&ids, 2, &c).unwrap().token;
    let sdk = Psynive::open(chat.dir()).unwrap();
    sdk.db
        .execute_batch(
            "CREATE TRIGGER fail_forget BEFORE DELETE ON experience_trace
         BEGIN SELECT RAISE(ABORT, 'forced failure'); END;",
        )
        .unwrap();
    drop(sdk);
    let err = chat.forget_execute(&ids, &token, 3, &c).unwrap_err();
    assert!(matches!(err, Error::ForgetFailed(cause) if matches!(*cause, Error::Sqlite(_))));
    assert!(matches!(
        chat.forget_preview(&ids, 4, &c),
        Err(Error::Invalid(_))
    ));
    assert!(!chat.reply("paused", 5, &c).unwrap());
    assert_eq!(search(&mut chat, &c), ids);
}

#[test]
fn hook_writes_stay_paused_until_the_next_context_after_forgetting() {
    let (_dir, mut chat, c) = start();
    chat.begin_search();
    assert!(
        chat.prepare_context("forget", None, &c)
            .unwrap()
            .recent
            .is_empty()
    );
    for ending in [false, true] {
        if ending {
            assert!(chat.forget_cancel(&c).unwrap());
        }
        assert!(!chat.record_utterance("forget", 1, Some("u"), &c).unwrap());
        assert!(
            !chat
                .reply_with_dedupe_key("done", 2, Some("r"), &c)
                .unwrap()
        );
        assert!(matches!(
            (ending, chat.remember("blocked", 3, &c)),
            (false, Err(Error::ForgetActive)) | (true, Err(Error::ForgetEnding))
        ));
    }
    assert!(matches!(
        chat.prepare_context(" ", None, &c),
        Err(Error::Invalid("message"))
    ));
    assert!(matches!(
        chat.record_utterance("", 1, None, &c),
        Err(Error::Invalid("message"))
    ));
    assert!(matches!(
        chat.reply_with_dedupe_key(" ", 2, None, &c),
        Err(Error::Invalid("text"))
    ));
    assert!(matches!(
        chat.remember("blocked", 3, &c),
        Err(Error::ForgetEnding)
    ));
    assert!(
        chat.prepare_context("next", None, &c)
            .unwrap()
            .recent
            .is_empty()
    );
    assert!(chat.record_utterance("next", 4, Some("u"), &c).unwrap());
    assert!(chat.reply_with_dedupe_key("ok", 5, Some("r"), &c).unwrap());
    assert_eq!(search(&mut chat, &c).len(), 2);
}

#[test]
fn turn_and_hook_retries_reuse_records_and_require_original_timestamps() {
    let (_dir, mut chat, c) = start();
    for _ in 0..2 {
        assert!(
            chat.turn_with_options("first", 1, Some("turn"), None, &c)
                .unwrap()
                .saved
        );
        assert!(
            chat.record_utterance("second", 2, Some("message"), &c)
                .unwrap()
        );
        assert!(
            chat.reply_with_dedupe_key("third", 3, Some("reply"), &c)
                .unwrap()
        );
    }
    assert!(matches!(
        chat.turn_with_options("first", 2, Some("turn"), None, &c),
        Err(Error::Memory(memnive_core::Error::Conflict))
    ));
    assert!(matches!(
        chat.record_utterance("second", 3, Some("message"), &c),
        Err(Error::Memory(memnive_core::Error::Conflict))
    ));
    assert!(matches!(
        chat.reply_with_dedupe_key("third", 4, Some("reply"), &c),
        Err(Error::Memory(memnive_core::Error::Conflict))
    ));
    assert!(matches!(
        chat.reply_with_dedupe_key("reply", 2, Some("message"), &c),
        Err(Error::Memory(memnive_core::Error::Conflict))
    ));
    let ctx = chat.prepare_context("check", None, &c).unwrap();
    assert_eq!(
        ctx.recent
            .iter()
            .map(|m| m.text.as_str())
            .collect::<Vec<_>>(),
        ["first", "second", "third"]
    );
    let sdk = Psynive::open(chat.dir()).unwrap();
    assert_eq!(sdk.list_traces("alice").unwrap().len(), 2);
}

#[test]
fn embedding_loads_only_enabled_vector_settings_and_propagates_errors() {
    use std::fs;
    let (_dir, chat, _c) = start();
    let path = chat.dir().join("models.json");
    let no_key = |_: &str| panic!("unexpected key lookup");
    assert!(chat.load_embedding(&no_key).unwrap().is_none());
    fs::create_dir(&path).unwrap();
    assert!(matches!(chat.load_embedding(&no_key), Err(Error::Io(_))));
    fs::remove_dir(&path).unwrap();
    for json in [
        "{}",
        r#"{"vector":null}"#,
        r#"{"vector":{"enabled":false,"api_key_env":"KEY"}}"#,
    ] {
        fs::write(&path, json).unwrap();
        assert!(chat.load_embedding(&no_key).unwrap().is_none());
    }
    for json in [
        "{",
        r#"{"vector":{"enabled":false,"enabled":false}}"#,
        r#"{"vector":{"enabled":true}}"#,
    ] {
        fs::write(&path, json).unwrap();
        assert!(matches!(chat.load_embedding(&no_key), Err(Error::Json(_))));
    }
    fs::write(
        &path,
        r#"{"vector":{
        "enabled":true,"url":"https://example.com/v1","model":"test","api_key_env":"VECTOR_KEY",
        "dimensions":2,"max_chars":100,"min_similarity":0.6,
        "materials":{"conversation":false,"background":true}
    }}"#,
    )
    .unwrap();
    assert!(matches!(
        chat.load_embedding(&|_| None),
        Err(Error::Invalid("API key"))
    ));
    let http = chat
        .load_embedding(&|name| {
            assert_eq!(name, "VECTOR_KEY");
            Some("test-key".into())
        })
        .unwrap()
        .unwrap();
    let embedding = http.as_embedding();
    assert_eq!(embedding.min_similarity, Some(0.6));
    assert!(!embedding.materials.conversation);
    assert!(embedding.materials.background);
}

#[test]
fn belief_budget_applies_to_both_turn_paths_and_can_be_reset() {
    let (_dir, mut chat, c) = start();
    let sdk = Psynive::open(chat.dir()).unwrap();
    let old = context::preference(&sdk, 0, "古い", None);
    let new = context::preference(&sdk, 3, "新しい", None);
    drop(sdk);

    let full = chat.prepare_context("hello", None, &c).unwrap();
    assert_eq!(full.beliefs.len(), 3);
    assert!(full.omitted.is_empty());
    let latest = &full.beliefs[2];
    let budget = full.beliefs[0].statement.chars().count()
        + latest.statement.chars().count()
        + latest
            .said
            .iter()
            .map(|m| m.text.chars().count())
            .sum::<usize>();
    chat.set_belief_budget(Some(budget));
    let limited = chat.prepare_context("hello", None, &c).unwrap();
    assert_eq!(limited.omitted, [old]);
    assert_eq!(limited.beliefs[1].id, new);

    chat.set_belief_budget(Some(0));
    let fixed = chat
        .turn_with_options("hello", 1, None, None, &c)
        .unwrap()
        .context;
    assert_eq!(fixed.beliefs.len(), 1);
    assert!(fixed.beliefs[0].is_seed);
    assert_eq!(fixed.omitted, [old, new]);
    chat.set_belief_budget(None);
    assert_eq!(chat.turn("hello", 2, &c).unwrap().context.beliefs.len(), 3);
}

#[test]
fn semantic_queries_retrieve_only_this_partners_background_and_claims() {
    let (_dir, mut chat, c) = start();
    let sdk = Psynive::open(chat.dir()).unwrap();
    let generator = knowledge::Fake::default();
    let fake = semantic::FakeEmbedder::new();
    let embedding = all_materials(&fake);
    let publish = |partner: &str| {
        let id = sdk
            .record_background(
                &BeliefScope::Partner(partner.into()),
                "Beacon private",
                None,
                None,
                &c,
            )
            .unwrap();
        for outcome in [LlmStepOutcome::Saved, LlmStepOutcome::Published] {
            assert_eq!(
                sdk.run_knowledge_step(partner, &generator, None, &c)
                    .unwrap()
                    .outcome,
                Some(outcome)
            );
        }
        for _ in 0..10 {
            if sdk.run_vector_step(partner, &embedding, &c).unwrap().idle {
                return id;
            }
        }
        panic!("vector steps did not become idle");
    };
    publish("bob");
    let own = publish("alice");
    drop(sdk);

    // Distinct queries avoid the query-vector cache, and none match the originals lexically.
    let e = Some(&embedding);
    let ctx = chat.prepare_context("unrelated", e, &c).unwrap();
    assert_eq!(ctx.background.len(), 1);
    assert_eq!(ctx.background[0].input_id, own);
    let ctx = chat
        .turn_with_options("distant", 1, None, e, &c)
        .unwrap()
        .context;
    assert_eq!(ctx.background.len(), 1);
    assert_eq!(ctx.background[0].input_id, own);
    let query = MemorySearch {
        query: "different",
        targets: MemoryTargets {
            conversation: false,
            notes: false,
            background: true,
        },
        ..Default::default()
    };
    assert!(
        chat.search_memories(&query, None, &c)
            .unwrap()
            .items
            .is_empty()
    );
    let results = chat.search_memories(&query, e, &c).unwrap();
    assert_eq!(results.items.len(), 1);
    assert_eq!(results.items[0].input_id, own);
    let claims = KnowledgeSearch {
        query: "unconnected",
        ..Default::default()
    };
    assert!(chat.search_knowledge(&claims, None, &c).unwrap().is_empty());
    let hits = chat.search_knowledge(&claims, e, &c).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].evidence, [own]);
}

#[test]
fn memory_reads_are_partner_scoped_and_do_not_authorize_forgetting() {
    let (_dir, mut chat, c) = start();
    let sdk = Psynive::open(chat.dir()).unwrap();
    let foreign = sdk
        .record_utterance(
            &UtteranceInput {
                text: "ORBIT782".into(),
                ..utterance("bob")
            },
            &c,
        )
        .unwrap()
        .input_id;
    drop(sdk);
    chat.record_utterance("ORBIT782", 1, None, &c).unwrap();
    let results = chat
        .search_memories(
            &MemorySearch {
                query: "ORBIT782",
                ..Default::default()
            },
            None,
            &c,
        )
        .unwrap();
    assert_eq!(results.items.len(), 1);
    let own = results.items[0].input_id;
    assert_ne!(own, foreign);
    chat.reply("answer", 2, &c).unwrap();
    let page = chat.find_memories(&MemoryFind::default(), &c).unwrap();
    assert_eq!(page.items.len(), 2);
    let window = chat.memory_context(own, 0, 1, &c).unwrap();
    assert_eq!(window, [page.items[1].clone(), page.items[0].clone()]);
    assert_eq!(window[1].text, "answer");
    assert!(matches!(
        chat.memory_context(foreign, 1, 1, &c),
        Err(Error::UtteranceMissing)
    ));
    assert!(chat.reply("still normal", 3, &c).unwrap());
    for item in window {
        assert!(matches!(
            chat.forget_preview(&[item.input_id], 4, &c),
            Err(Error::Invalid("input_ids"))
        ));
    }
}

#[test]
fn memory_filters_reject_blank_words_and_empty_or_reversed_intervals() {
    let (_dir, mut chat, c) = start();
    let mut query = MemoryFind {
        words: Some(" "),
        ..Default::default()
    };
    assert!(matches!(
        chat.find_memories(&query, &c),
        Err(Error::Invalid("words"))
    ));
    query.words = None;
    query.from = Some(1);
    for to in [0, 1] {
        query.to = Some(to);
        assert!(matches!(
            chat.find_memories(&query, &c),
            Err(Error::Invalid("time range"))
        ));
    }
    assert!(chat.record_utterance("still normal", 2, None, &c).unwrap());
}

#[test]
fn memory_cursors_are_opaque_retryable_and_separate_from_forgetting() {
    let (_dir, home, sdk) = setup_persona();
    let c = Cancel::new();
    for i in 0..43 {
        sdk.record_note("alice", &format!("ORBIT782 {i}"), i, None, &c)
            .unwrap();
    }
    sdk.record_note("bob", "ORBIT782 secret", 1, None, &c)
        .unwrap();
    sdk.record_note("alice", "unrelated", 1, None, &c).unwrap();
    let query = MemoryFind {
        words: Some("ORBIT782"),
        from: Some(1),
        to: Some(42),
        targets: MemoryTargets {
            conversation: false,
            notes: true,
            background: false,
        },
    };
    let raw = sdk
        .find_memories(
            &FindMemoriesInput {
                partner_id: "alice".into(),
                targets: query.targets,
                words: query.words.map(str::to_owned),
                from: query.from,
                to: query.to,
                cursor: None,
            },
            &c,
        )
        .unwrap()
        .next_cursor
        .unwrap();
    drop(sdk);
    let mut chat = Conversation::open(&home, "aoi", "alice", "session").unwrap();
    let mut other = Conversation::open(&home, "aoi", "alice", "session").unwrap();
    let page = chat.find_memories(&query, &c).unwrap();
    assert_eq!(page.items.len(), 20);
    assert_eq!(page.items[0].occurred_at, Some(41));
    let cursor = page.next_cursor.unwrap();
    let uuid = Uuid::parse_str(&cursor).unwrap();
    assert_eq!(uuid.get_version_num(), 4);
    assert_eq!(cursor, uuid.simple().to_string());
    assert!(matches!(
        other.find_memories_more(&cursor, &c),
        Err(Error::Invalid("cursor"))
    ));
    for invalid in ["unknown", &raw] {
        assert!(matches!(
            chat.find_memories_more(invalid, &c),
            Err(Error::Invalid("cursor"))
        ));
    }
    assert!(matches!(
        chat.forget_search_more(&cursor, &c),
        Err(Error::Invalid("cursor"))
    ));
    let forget = chat
        .forget_search(Some("ORBIT782"), Some(1), Some(22), &c)
        .unwrap();
    let forget_cursor = forget.next_cursor.unwrap();
    let ids = [forget.items[0].input_id];
    let ticket = chat.forget_preview(&ids, 23, &c).unwrap();
    assert!(matches!(
        chat.find_memories_more(&forget_cursor, &c),
        Err(Error::Invalid("cursor"))
    ));
    let owner = Psynive::open(chat.dir()).unwrap();
    assert!(
        chat.find_memories_more(&cursor, &c)
            .unwrap_err()
            .is_in_use()
    );
    drop(owner);
    let rest = chat.find_memories_more(&cursor, &c).unwrap();
    assert_eq!(chat.find_memories_more(&cursor, &c).unwrap(), rest);
    let next = rest.next_cursor.unwrap();
    let rest = chat.find_memories_more(&next, &c).unwrap();
    assert_eq!(rest.items.len(), 1);
    assert_eq!(rest.items[0].text, "ORBIT782 1");
    assert!(rest.next_cursor.is_none());
    assert_eq!(chat.find_memories_more(&next, &c).unwrap(), rest);
    assert!(!chat.reply("paused", 24, &c).unwrap());
    assert_eq!(
        chat.forget_search_more(&forget_cursor, &c)
            .unwrap()
            .items
            .len(),
        1
    );
    chat.forget_execute(&ids, &ticket.token, 25, &c).unwrap();
    assert!(matches!(
        chat.find_memories_more(&cursor, &c),
        Err(Error::Invalid("cursor"))
    ));
    chat.find_memories(&query, &c).unwrap();
    assert!(matches!(
        chat.remember("blocked", 26, &c),
        Err(Error::ForgetEnding)
    ));
}

#[test]
fn reads_finish_pending_deletions_and_recheck_the_seed() {
    let (root, home, mut sdk) = setup_persona();
    let c = Cancel::new();
    let note = sdk.record_note("alice", "remove", 1, None, &c).unwrap();
    interrupt_after_commit(&mut sdk, "alice", &[note]);
    drop(sdk);
    let mut chat = Conversation::open(&home, "aoi", "alice", "session").unwrap();
    assert!(
        chat.find_memories(&MemoryFind::default(), &c)
            .unwrap()
            .items
            .is_empty()
    );
    let sdk = Psynive::open(chat.dir()).unwrap();
    let scope = sdk.notes_scope("alice", false, &c).unwrap().unwrap();
    assert!(sdk.memory.get(scope, note, &c).unwrap().is_none());
    drop(sdk);

    std::fs::rename(chat.dir(), root.path().join("old")).unwrap();
    assert!(matches!(
        chat.load_embedding(&|_| None),
        Err(Error::PersonaMissing)
    ));
    let mut other = seed();
    other.name.push('2');
    Persona::create(&home, "aoi", &other, &[], None, &c).unwrap();
    assert!(matches!(
        chat.load_embedding(&|_| None),
        Err(Error::SeedMismatch)
    ));
    assert!(matches!(
        chat.find_memories(&MemoryFind::default(), &c),
        Err(Error::SeedMismatch)
    ));
    assert!(matches!(
        chat.search_memories(
            &MemorySearch {
                query: "test",
                ..Default::default()
            },
            None,
            &c
        ),
        Err(Error::SeedMismatch)
    ));
    assert!(matches!(
        chat.search_knowledge(
            &KnowledgeSearch {
                query: "test",
                ..Default::default()
            },
            None,
            &c
        ),
        Err(Error::SeedMismatch)
    ));
    assert!(matches!(
        chat.memory_context(note, 0, 0, &c),
        Err(Error::SeedMismatch)
    ));
}

#[test]
fn reads_validate_search_and_window_before_opening_memory() {
    let (_dir, mut chat, c) = start();
    let sdk = Psynive::open(chat.dir()).unwrap();
    let id = sdk.record_note("alice", "test", 1, None, &c).unwrap();
    for (query, min_similarity, field) in [
        (" \t　", None, "query"),
        ("test", Some(-0.1), "min_similarity"),
        ("test", Some(1.1), "min_similarity"),
        ("test", Some(f64::NAN), "min_similarity"),
    ] {
        assert!(matches!(
            chat.search_memories(&MemorySearch { query, min_similarity, ..Default::default() }, None, &c),
            Err(Error::Invalid(name)) if name == field
        ));
        assert!(matches!(
            chat.search_knowledge(&KnowledgeSearch { query, min_similarity, ..Default::default() }, None, &c),
            Err(Error::Invalid(name)) if name == field
        ));
    }
    for (before, after) in [(51, 0), (0, 51)] {
        assert!(matches!(
            chat.memory_context(id, before, after, &c),
            Err(Error::Invalid("window"))
        ));
    }
}

#[test]
fn turn_keeps_lexical_matches_when_embedding_fails() {
    struct Offline;
    impl Embedder for Offline {
        fn target(&self) -> VectorTarget {
            semantic::FakeEmbedder::new().target()
        }

        fn embed(&self, _: &[&str], _: &Cancel) -> std::result::Result<Vec<Vec<f32>>, ApiError> {
            Err(ApiError::new(ApiErrorKind::Connection))
        }
    }

    let (_dir, mut chat, c) = start();
    let sdk = Psynive::open(chat.dir()).unwrap();
    let id = sdk
        .record_background(&BeliefScope::Global, "ORBIT782 private", None, None, &c)
        .unwrap();
    drop(sdk);
    let turn = chat
        .turn_with_options("ORBIT782", 1, None, Some(&all_materials(&Offline)), &c)
        .unwrap();
    assert!(turn.saved);
    assert_eq!(
        turn.context.semantic,
        SemanticSearch::Failed(ApiError::new(ApiErrorKind::Connection))
    );
    assert_eq!(turn.context.background[0].input_id, id);
}

const UTTERANCE: TurnMessage<'static> = TurnMessage {
    text: "hello",
    occurred_at: 11,
    dedupe_key: Some("u:1"),
};
const REPLY: TurnMessage<'static> = TurnMessage {
    text: "hi",
    occurred_at: 12,
    dedupe_key: Some("r:1"),
};

#[test]
fn commit_turn_reuses_both_records_and_recovers_an_existing_utterance() {
    for previously_saved in [false, true] {
        let (_dir, mut chat, c) = start();
        if previously_saved {
            chat.record_utterance("hello", 11, Some("u:1"), &c).unwrap();
        }
        for _ in 0..2 {
            assert!(chat.commit_turn(UTTERANCE, REPLY, &c).unwrap());
        }
        let ctx = chat.prepare_context("next", None, &c).unwrap();
        assert_eq!(ctx.recent.len(), 2);
        for (actual, expected) in ctx.recent.iter().zip([UTTERANCE, REPLY]) {
            assert_eq!(actual.text, expected.text);
            assert_eq!(actual.occurred_at, expected.occurred_at);
        }
        let sdk = Psynive::open(chat.dir()).unwrap();
        let traces = sdk.list_traces("alice").unwrap();
        assert_eq!(traces.len(), 1);
        assert_eq!(traces[0].input_id, ctx.recent[0].input_id);
    }
}

#[test]
fn commit_turn_validates_before_writing_and_respects_both_paused_modes() {
    let (_dir, mut chat, c) = start();
    for bad in [
        TurnMessage { text: " ", ..REPLY },
        TurnMessage {
            text: "bad\0",
            ..REPLY
        },
        TurnMessage {
            occurred_at: -1,
            ..REPLY
        },
        TurnMessage {
            dedupe_key: UTTERANCE.dedupe_key,
            ..REPLY
        },
    ] {
        assert!(chat.commit_turn(UTTERANCE, bad, &c).is_err());
    }
    chat.begin_search();
    assert!(!chat.commit_turn(UTTERANCE, REPLY, &c).unwrap());
    assert!(chat.forget_cancel(&c).unwrap());
    assert!(!chat.commit_turn(UTTERANCE, REPLY, &c).unwrap());
    assert!(
        chat.prepare_context("next", None, &c)
            .unwrap()
            .recent
            .is_empty()
    );
    assert!(
        chat.commit_turn(
            TurnMessage {
                dedupe_key: None,
                ..UTTERANCE
            },
            TurnMessage {
                dedupe_key: None,
                ..REPLY
            },
            &c
        )
        .unwrap()
    );
}

#[test]
fn commit_turn_rejects_conflicts_without_saving_the_other_side() {
    let (_dir, mut chat, c) = start();
    chat.commit_turn(UTTERANCE, REPLY, &c).unwrap();
    for (u, r) in [
        (
            TurnMessage {
                text: "different",
                ..UTTERANCE
            },
            REPLY,
        ),
        (
            TurnMessage {
                occurred_at: 0,
                ..UTTERANCE
            },
            REPLY,
        ),
        (
            TurnMessage {
                dedupe_key: None,
                ..UTTERANCE
            },
            TurnMessage {
                text: "different",
                ..REPLY
            },
        ),
        (
            UTTERANCE,
            TurnMessage {
                occurred_at: 100,
                ..REPLY
            },
        ),
    ] {
        assert!(matches!(
            chat.commit_turn(u, r, &c),
            Err(Error::Memory(memnive_core::Error::Conflict))
        ));
    }
    let sdk = Psynive::open(chat.dir()).unwrap();
    let scope = sdk.scope("alice").unwrap().unwrap();
    assert_eq!(
        sdk.memory
            .export_memories(scope, 100, None, &c)
            .unwrap()
            .memories
            .len(),
        2
    );
}

#[test]
fn commit_turn_retries_after_persona_transaction_rolls_back() {
    let (_dir, mut chat, c) = start();
    let db = Connection::open(chat.dir().join("persona.db")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER interrupt_turn BEFORE INSERT ON recorded_input
        WHEN NEW.owner='persona' BEGIN SELECT RAISE(ABORT, 'interrupted'); END;",
    )
    .unwrap();
    assert!(matches!(
        chat.commit_turn(UTTERANCE, REPLY, &c),
        Err(Error::Sqlite(_))
    ));
    let count: i64 = db
        .query_row("SELECT count(*) FROM recorded_input", [], |row| row.get(0))
        .unwrap();
    assert_eq!(count, 0);
    db.execute_batch("DROP TRIGGER interrupt_turn").unwrap();
    assert!(chat.commit_turn(UTTERANCE, REPLY, &c).unwrap());
    assert_eq!(
        chat.prepare_context("next", None, &c).unwrap().recent.len(),
        2
    );
}

struct ReopeningEmbedder {
    persona: Persona,
    queries: std::sync::Mutex<Vec<String>>,
}

impl Embedder for ReopeningEmbedder {
    fn target(&self) -> VectorTarget {
        semantic::FakeEmbedder::new().target()
    }

    fn embed(&self, texts: &[&str], _: &Cancel) -> std::result::Result<Vec<Vec<f32>>, ApiError> {
        self.persona.operate(Psynive::seed).unwrap();
        assert_eq!(texts.len(), 1);
        self.queries.lock().unwrap().push(texts[0].into());
        Ok(vec![vec![0.0, 1.0]])
    }
}

#[test]
fn conversation_releases_the_store_for_each_query_and_shares_the_vector() {
    let (_dir, home, sdk) = setup_persona();
    let c = Cancel::new();
    let probe = ReopeningEmbedder {
        persona: Persona::open(&home, "aoi").unwrap(),
        queries: Default::default(),
    };
    sdk.record_background(&BeliefScope::Global, "Beacon", None, None, &c)
        .unwrap();
    sdk.run_vector_step("alice", &all_materials(&semantic::FakeEmbedder::new()), &c)
        .unwrap();
    drop(sdk);
    let mut chat = Conversation::open(&home, "aoi", "alice", "s").unwrap();
    let embedding = all_materials(&probe);
    let e = Some(&embedding);
    let turn = chat.turn_with_options("first", 1, None, e, &c).unwrap();
    assert_eq!(turn.context.semantic, SemanticSearch::Cached);
    let ctx = chat.prepare_context("second", e, &c).unwrap();
    assert_eq!(ctx.semantic, SemanticSearch::Cached);
    let memories = chat
        .search_memories(
            &MemorySearch {
                query: "third",
                ..Default::default()
            },
            e,
            &c,
        )
        .unwrap();
    assert_eq!(memories.semantic, SemanticSearch::Used);
    chat.search_knowledge(
        &KnowledgeSearch {
            query: "fourth",
            ..Default::default()
        },
        e,
        &c,
    )
    .unwrap();
    assert_eq!(
        *probe.queries.lock().unwrap(),
        ["first", "second", "third", "fourth"]
    );
}

#[test]
fn semantic_preflight_skips_ineligible_scopes_and_invalid_queries() {
    let (_dir, home, sdk) = setup_persona();
    let c = Cancel::new();
    let probe = ReopeningEmbedder {
        persona: Persona::open(&home, "aoi").unwrap(),
        queries: Default::default(),
    };
    sdk.record_note("alice", "private", 1, None, &c).unwrap();
    sdk.record_background(
        &BeliefScope::Partner("bob".into()),
        "secret",
        None,
        None,
        &c,
    )
    .unwrap();
    drop(sdk);
    let mut chat = Conversation::open(&home, "aoi", "alice", "s").unwrap();
    let mut embedding = all_materials(&probe);
    let e = Some(&embedding);
    let memories = MemorySearch {
        query: "private",
        ..Default::default()
    };
    let knowledge = KnowledgeSearch {
        query: "private",
        ..Default::default()
    };
    assert_eq!(
        chat.prepare_context("private", e, &c).unwrap().semantic,
        SemanticSearch::NotRequested
    );
    assert_eq!(
        chat.search_memories(&memories, e, &c).unwrap().semantic,
        SemanticSearch::NotRequested
    );
    chat.search_knowledge(&knowledge, e, &c).unwrap();
    let first = chat.turn_with_options("first", 1, None, e, &c).unwrap();
    assert!(first.saved);
    assert_eq!(first.context.semantic, SemanticSearch::NotRequested);
    embedding.materials.conversation = false;
    let turn = chat
        .turn_with_options("private", 2, None, Some(&embedding), &c)
        .unwrap();
    assert_eq!(turn.context.semantic, SemanticSearch::NotRequested);
    embedding.materials.conversation = true;
    let e = Some(&embedding);
    chat.search_memories(
        &MemorySearch {
            targets: MemoryTargets {
                conversation: false,
                ..Default::default()
            },
            ..memories
        },
        e,
        &c,
    )
    .unwrap();
    assert!(
        chat.search_memories(
            &MemorySearch {
                limit: Some(0),
                ..memories
            },
            e,
            &c
        )
        .is_err()
    );
    assert!(chat.prepare_context("bad\0", e, &c).is_err());
    probe
        .persona
        .operate(|sdk| sdk.record_background(&BeliefScope::Global, "Beacon", None, None, &c))
        .unwrap();
    assert!(
        chat.search_knowledge(
            &KnowledgeSearch {
                limit: Some(101),
                ..knowledge
            },
            e,
            &c
        )
        .is_err()
    );
    embedding.materials.background = false;
    chat.search_knowledge(&knowledge, Some(&embedding), &c)
        .unwrap();
    assert!(probe.queries.lock().unwrap().is_empty());
}

#[test]
fn semantic_search_checks_the_seed_before_and_after_embedding() {
    struct ReplaceSeed(std::path::PathBuf);
    impl Embedder for ReplaceSeed {
        fn target(&self) -> VectorTarget {
            semantic::FakeEmbedder::new().target()
        }

        fn embed(
            &self,
            texts: &[&str],
            _: &Cancel,
        ) -> std::result::Result<Vec<Vec<f32>>, ApiError> {
            assert_eq!(texts, ["first"]);
            let mut replacement = seed();
            replacement.name.push('2');
            Connection::open(&self.0)
                .unwrap()
                .execute(
                    "UPDATE persona SET seed_json = ? WHERE id = 1",
                    [serde_json::to_string(&replacement).unwrap()],
                )
                .unwrap();
            Ok(vec![vec![0.0, 1.0]])
        }
    }

    let (_dir, mut chat, c) = start();
    chat.record_utterance("hello", 1, None, &c).unwrap();
    let probe = ReplaceSeed(chat.dir().join("persona.db"));
    for query in ["first", "must stay local"] {
        assert!(matches!(
            chat.prepare_context(query, Some(&all_materials(&probe)), &c),
            Err(Error::SeedMismatch)
        ));
    }
}

#[test]
fn turn_retries_only_the_reopen_and_never_saves_before_embedding() {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    struct ContendedEmbedder {
        persona: Persona,
        calls: AtomicUsize,
        hold_until_return: bool,
        held: Mutex<Option<Psynive>>,
    }

    impl Embedder for ContendedEmbedder {
        fn target(&self) -> VectorTarget {
            semantic::FakeEmbedder::new().target()
        }

        fn embed(&self, _: &[&str], _: &Cancel) -> std::result::Result<Vec<Vec<f32>>, ApiError> {
            assert_eq!(self.calls.fetch_add(1, Ordering::SeqCst), 0);
            let sdk = Psynive::open(self.persona.dir()).unwrap();
            assert!(sdk.list_traces("alice").unwrap().is_empty());
            if self.hold_until_return {
                *self.held.lock().unwrap() = Some(sdk);
            } else {
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(75));
                    drop(sdk);
                });
            }
            Ok(vec![vec![0.0, 1.0]])
        }
    }

    for hold_until_return in [false, true] {
        let (_dir, home, sdk) = setup_persona();
        let c = Cancel::new();
        sdk.record_background(&BeliefScope::Global, "Beacon", None, None, &c)
            .unwrap();
        drop(sdk);
        let probe = ContendedEmbedder {
            persona: Persona::open(&home, "aoi").unwrap(),
            calls: AtomicUsize::new(0),
            hold_until_return,
            held: Mutex::default(),
        };
        let mut chat = Conversation::open(&home, "aoi", "alice", "s").unwrap();
        let result = chat.turn_with_options("query", 1, None, Some(&all_materials(&probe)), &c);
        drop(probe.held.lock().unwrap().take());
        assert_eq!(probe.calls.load(Ordering::SeqCst), 1);
        if hold_until_return {
            assert!(result.unwrap_err().is_in_use());
        } else {
            let turn = result.unwrap();
            assert!(turn.saved);
            assert_eq!(turn.context.recent.len(), 1);
        }
        let traces = probe
            .persona
            .operate(|sdk| sdk.list_traces("alice"))
            .unwrap();
        assert_eq!(traces.len(), usize::from(!hold_until_return));
    }
}
