use super::context::context;
use super::reflection::{EMPTY, Fake};
use super::*;
use BeliefScope::{Global, Partner};

#[test]
fn backgrounds_json_counts_inputs_and_keeps_first_occurrences() {
    let parsed = BackgroundsJson::parse(
        br#"[
        {"text":"same"},
        {"text":"same","partner_id":"memnive-user"},
        {"text":"same"},
        {"text":"same","occurred_at":"1970-01-01T09:00:00.042+09:00"},
        {"text":"same","occurred_at":"1970-01-01T00:00:00.0429Z"},
        {"text":"other"}
    ]"#,
    )
    .unwrap();
    assert_eq!(parsed.input_count, 6);
    let docs = parsed.backgrounds;
    assert_eq!(docs.len(), 4);
    assert_eq!(docs[0].scope, Global);
    assert_eq!(docs[0].occurred_at, None);
    assert_eq!(docs[1].scope, Partner("memnive-user".into()));
    assert_eq!(docs[2].occurred_at, Some(42));
    assert_eq!(docs[3].text, "other");
}

#[test]
fn backgrounds_json_reports_original_index_and_reason_without_body() {
    for (bad, reason) in [
        (
            r#"{"text":"PRIVATE","partner_id":"bad id"}"#,
            "invalid partner_id",
        ),
        (
            r#"{"text":"PRIVATE","occurred_at":"yesterday"}"#,
            "invalid occurred_at",
        ),
        (
            r#"{"text":"PRIVATE","occurred_at":"1969-12-31T23:59:59Z"}"#,
            "before the Unix epoch",
        ),
        (
            r#"{"text":"PRIVATE","partner_id":null}"#,
            "expected a string",
        ),
        (
            r#"{"text":"PRIVATE","occurred_at":null}"#,
            "expected a string",
        ),
        (r#"{"text":"PRIVATE","extra":true}"#, "unknown field"),
        (
            r#"{"text":"PRIVATE","t\u0065xt":"other"}"#,
            "duplicate field",
        ),
        (r#"{"text":"PRIVATE\u0000"}"#, "invalid text"),
        (r#"{"text":""}"#, "invalid text"),
        (r#"["PRIVATE"]"#, "expected a JSON object"),
        (r#""PRIVATE""#, "expected a JSON object"),
        (r#"{"text":"PRIVATE","partner_id":}"#, "expected value"),
    ] {
        let json = format!(r#"[{{"text":"a"}},{{"text":"a"}},{bad}]"#);
        let error = BackgroundsJson::parse(json.as_bytes())
            .unwrap_err()
            .to_string();
        assert!(error.starts_with("background[2]: "), "{error}");
        assert!(error.contains(reason), "{error}");
        assert!(!error.contains("PRIVATE"), "{error}");
    }
    for json in [r#""PRIVATE""#, r#"{"text":"PRIVATE"}"#, "[] []"] {
        let error = BackgroundsJson::parse(json.as_bytes()).unwrap_err();
        assert!(!error.to_string().contains("PRIVATE"));
    }
}

#[test]
fn backgrounds_json_limits_text_by_unicode_scalars() {
    let text = "茶".repeat(1_048_576);
    let json = format!(r#"[{{"text":"{text}"}}]"#);
    let parsed = BackgroundsJson::parse(json.as_bytes()).unwrap();
    assert_eq!(parsed.backgrounds[0].text, text);
    let too_long = format!(r#"[{{"text":"{text}茶"}}]"#);
    let error = BackgroundsJson::parse(too_long.as_bytes()).unwrap_err();
    assert!(error.to_string().starts_with("background[0]: invalid text"));
}

#[test]
fn background_preserves_scope_full_text_and_optional_time_without_conversations() {
    let dir = tempdir().unwrap();
    let sdk = Psynive::open(dir.path()).unwrap();
    let cancel = Cancel::new();
    let alice = Partner("alice".into());
    let text = format!("  紅茶の資料\n{}末尾  ", "長い文章。".repeat(500));
    let save = || {
        sdk.record_background(&Global, &text, None, Some("sheet"), &cancel)
            .unwrap()
    };
    let shared = save();
    assert_eq!(save(), shared);
    sdk.import_seed(&seed()).unwrap();
    let private = sdk
        .record_background(&alice, "紅茶の台詞", Some(123), None, &cancel)
        .unwrap();
    sdk.record_background(&Partner("bob".into()), "紅茶の秘密", None, None, &cancel)
        .unwrap();
    sdk.record_background(&Global, "珈琲", None, None, &cancel)
        .unwrap();

    let ctx = sdk
        .prepare_turn_context(
            &TurnContextInput {
                partner_id: "alice".into(),
                session_id: "now".into(),
                query: "紅茶".into(),
                belief_budget: Some(0),
                min_similarity: None,
                preferred_directory: None,
                lexical_filter: None,
            },
            None,
            &cancel,
        )
        .unwrap();
    assert_eq!(ctx.background.len(), 2);
    let common = Background {
        scope: Global,
        input_id: shared,
        text,
        occurred_at: None,
    };
    assert!(ctx.background.contains(&common));
    assert!(ctx.background.contains(&Background {
        scope: alice,
        input_id: private,
        text: "紅茶の台詞".into(),
        occurred_at: Some(123),
    }));
    assert_eq!(context(&sdk, "carol", "紅茶").background, [common]);
    for query in ["", " \t\n　"] {
        assert!(context(&sdk, "alice", query).background.is_empty());
    }
}

#[test]
fn background_has_one_limit_across_scopes() {
    let (_dir, sdk) = setup();
    let cancel = Cancel::new();
    let alice = Partner("alice".into());
    for i in 0..8 {
        let scope = if i < 4 { &Global } else { &alice };
        sdk.record_background(scope, &format!("紅茶の資料 {i}"), None, None, &cancel)
            .unwrap();
    }
    assert_eq!(context(&sdk, "alice", "紅茶").background.len(), 5);
}

#[test]
fn background_stays_separate_from_conversation_notes_and_reflection() {
    let (_dir, sdk) = setup();
    let cancel = Cancel::new();
    let mut input = utterance("alice");
    input.text = "紅茶の会話".into();
    let old = sdk.record_utterance(&input, &cancel).unwrap();
    input.session_id = "now".into();
    input.dedupe_key = None;
    input.text = "紅茶の続き".into();
    let recent = sdk.record_utterance(&input, &cancel).unwrap();
    let note = sdk
        .record_note("alice", "紅茶の覚え書き", 123, None, &cancel)
        .unwrap();
    let id = sdk
        .record_background(
            &Partner("alice".into()),
            "紅茶の原作資料",
            None,
            None,
            &cancel,
        )
        .unwrap();
    let ctx = context(&sdk, "alice", "紅茶");
    let ids = |messages: &[Message]| messages.iter().map(|m| m.input_id).collect::<Vec<_>>();
    assert_eq!(ids(&ctx.earlier), [old.input_id]);
    assert!(ctx.memories.is_empty());
    assert_eq!(ids(&ctx.recent), [recent.input_id]);
    assert_eq!(ids(&ctx.notes), [note]);
    assert_eq!(ctx.background.len(), 1);
    assert_eq!(ctx.background[0].input_id, id);

    let fake = Fake::new(&[EMPTY]);
    fake.run(&sdk);
    let requests = fake.requests.borrow();
    assert!(requests[0].input.contains("紅茶の会話"));
    assert!(!requests[0].input.contains("原作資料"));
}

#[test]
fn background_removal_respects_scope_and_preserves_persona() {
    let (_dir, sdk) = setup();
    let cancel = Cancel::new();
    sdk.record_utterance(&utterance("alice"), &cancel).unwrap();
    let state = || {
        (
            sdk.state_version().unwrap(),
            sdk.list_traces("alice").unwrap(),
            sdk.list_evolution_events().unwrap(),
        )
    };
    let before = state();
    let alice = Partner("alice".into());
    let shared = sdk
        .record_background(&Global, "紅茶の資料", None, None, &cancel)
        .unwrap();
    let private = sdk
        .record_background(&alice, "紅茶の台詞", None, None, &cancel)
        .unwrap();
    assert_eq!(state(), before);
    assert!(matches!(
        sdk.forget_execute("alice", &[private], &cancel),
        Err(Error::UnknownInput)
    ));
    for scope in [&alice, &Partner("bob".into())] {
        assert!(
            sdk.forget_background(scope, &[shared], &cancel)
                .unwrap()
                .is_empty()
        );
    }
    assert_eq!(context(&sdk, "alice", "紅茶").background.len(), 2);
    assert_eq!(
        sdk.forget_background(&alice, &[private, shared], &cancel)
            .unwrap(),
        [private]
    );
    let remaining = context(&sdk, "alice", "紅茶").background;
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].input_id, shared);
    assert_eq!(
        sdk.forget_background(&Global, &[shared], &cancel).unwrap(),
        [shared]
    );
    assert!(context(&sdk, "alice", "紅茶").background.is_empty());
    assert_eq!(state(), before);
}

#[test]
fn background_rejects_invalid_partner_ids() {
    let (_dir, sdk) = setup();
    let cancel = Cancel::new();
    let scope = Partner("bad/id".into());
    assert!(matches!(
        sdk.record_background(&scope, "資料", None, None, &cancel),
        Err(Error::Invalid("partner_id"))
    ));
    assert!(matches!(
        sdk.forget_background(&scope, &[], &cancel),
        Err(Error::Invalid("partner_id"))
    ));
}

#[test]
fn record_backgrounds_deduplicates_and_returns_existing_ids() {
    let (_dir, sdk) = setup();
    let cancel = Cancel::new();
    let docs = [
        NewBackground {
            scope: Global,
            text: "BATCH938 shared material".into(),
            occurred_at: Some(42),
        },
        NewBackground {
            scope: Partner("alice".into()),
            text: "BATCH938 private material".into(),
            occurred_at: None,
        },
    ];
    let first = sdk.record_backgrounds(&docs, &cancel).unwrap();
    assert_eq!(sdk.record_backgrounds(&docs, &cancel).unwrap(), first);

    let result = context(&sdk, "alice", "BATCH938");
    assert_eq!(result.background.len(), 2);
    assert!(
        result
            .background
            .iter()
            .any(|item| { item.input_id == first[0] && item.text == "BATCH938 shared material" })
    );
    assert!(
        result
            .background
            .iter()
            .any(|item| { item.input_id == first[1] && item.text == "BATCH938 private material" })
    );
}

#[test]
fn record_backgrounds_validates_all_scopes_before_saving() {
    let (_dir, sdk) = setup();
    let docs = [
        NewBackground {
            scope: Global,
            text: "PREFLIGHT284 should not be saved".into(),
            occurred_at: None,
        },
        NewBackground {
            scope: Partner("bad/id".into()),
            text: "invalid scope".into(),
            occurred_at: None,
        },
    ];
    assert!(matches!(
        sdk.record_backgrounds(&docs, &Cancel::new()),
        Err(Error::Invalid("partner_id"))
    ));
    assert!(context(&sdk, "alice", "PREFLIGHT284").background.is_empty());
}

#[test]
fn create_and_record_backgrounds_share_keys_but_different_times_are_distinct() {
    let root = tempdir().unwrap();
    let home = Home::resolve(Some(root.path())).unwrap();
    let original = NewBackground {
        scope: Partner("alice".into()),
        text: "CREATED391 source material".into(),
        occurred_at: Some(123),
    };
    let persona = Persona::create(
        &home,
        "aoi",
        &seed(),
        std::slice::from_ref(&original),
        None,
        &Cancel::new(),
    )
    .unwrap();
    let created = persona
        .operate(|sdk| Ok(context(sdk, "alice", "CREATED391").background[0].input_id))
        .unwrap();
    let later = NewBackground {
        occurred_at: Some(124),
        ..original.clone()
    };
    let ids = persona
        .operate(|sdk| sdk.record_backgrounds(&[original, later], &Cancel::new()))
        .unwrap();
    assert_eq!(ids[0], created);
    assert_ne!(ids[1], created);
    assert_eq!(
        persona
            .operate(|sdk| Ok(context(sdk, "alice", "CREATED391").background.len()))
            .unwrap(),
        2
    );
}

#[test]
fn list_partners_unions_scopes_and_registrations_without_creating_sessions() {
    let (_dir, sdk) = setup();
    let cancel = Cancel::new();
    sdk.record_background(&Global, "shared", None, None, &cancel)
        .unwrap();
    for name in ["internal", "internal-joe", "partner-", "background-a.b"] {
        sdk.create_named_scope(name, &cancel).unwrap();
    }
    assert!(sdk.list_partners(&cancel).unwrap().is_empty());

    sdk.record_utterance(&utterance("zoe"), &cancel).unwrap();
    for id in ["zoe", "--alice", "bob-jr"] {
        sdk.record_background(&Partner(id.into()), "private", None, None, &cancel)
            .unwrap();
    }
    sdk.record_note("carol", "note", 1, None, &cancel).unwrap();
    sdk.create_named_scope("partner-dan", &cancel).unwrap();
    let other = sdk.create_named_scope("legacy", &cancel).unwrap();
    sdk.db
        .execute(
            "INSERT INTO partner(partner_id, scope_id) VALUES ('eve', ?)",
            [other],
        )
        .unwrap();
    let before = sdk.db.total_changes();
    let scope_count = sdk.memory.list_scopes(&cancel).unwrap().len();
    for _ in 0..2 {
        assert_eq!(
            sdk.list_partners(&cancel).unwrap(),
            ["--alice", "bob-jr", "carol", "dan", "eve", "zoe"]
        );
    }
    assert_eq!(sdk.db.total_changes(), before);
    assert_eq!(sdk.memory.list_scopes(&cancel).unwrap().len(), scope_count);
    assert_eq!(sdk.scope("dan").unwrap(), None);
    cancel.cancel();
    assert_eq!(
        sdk.list_partners(&cancel).unwrap_err().to_string(),
        Error::from(cancel.check().unwrap_err()).to_string()
    );
}
