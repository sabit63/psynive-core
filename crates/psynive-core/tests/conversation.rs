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
