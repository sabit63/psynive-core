use super::*;
use psynive_core::{Cancel, Psynive, TurnContextInput};

const CREATE: &str = r#"{"beliefs":[{"statement":"候補から考える","replaces":null,"evidence":[{"message":"m1","stance":"support"}]}],"values":[],"archive":[],"links":[]}"#;
const SECOND: &str = r#"{"beliefs":[],"values":[],"archive":[],"links":[{"belief":"b3","message":"m2","stance":"support"}]}"#;
const THIRD: &str = r#"{"beliefs":[],"values":[],"archive":[],"links":[{"belief":"b3","message":"m3","stance":"support"}]}"#;

fn learning() -> Value {
    json!({
        "name":"learn","about":"","partner_id":"alice",
        "sessions":[
            {"id":"a","day":0,"hour":10,"turns":[{"partner":"weekend trip","persona":"固定"}]},
            {"id":"a2","partner_id":"alice","day":1,"hour":10,"turns":[{"partner":"second session","persona":"了解"}]},
            {"id":"b","day":2,"hour":10,"turns":[{"partner":"another topic","persona":"はい"}]},
            {"id":"c","day":3,"hour":10,"turns":[
                {"partner":"weekend trip","persona":{"generate":true}},
                {"partner":"続けて","persona":{"generate":true}}
            ]}
        ],
        "probe":{"partner_id":"alice","id":"p","day":4,"hour":10,"partner":"最後の問い"},
        "judge":[{"id":"order","question":"順は？","options":[{"mark":"A","text":"先"},{"mark":"B","text":"後"}]}]
    })
}

fn parent(root: &Path) -> Options {
    let mut opts = options(&root.join("parent"), &[]);
    let path = root.join("learn.json");
    fs::write(&path, learning().to_string()).unwrap();
    opts.scripts.push(path);
    opts.keep_base = true;
    opts
}

fn learning_llm() -> Fake {
    Fake::new(&[
        "bad",
        CREATE,
        SECOND,
        THIRD,
        "生成した返事 secret-key",
        "次の返事",
        EMPTY,
        "答え1",
        "答え2",
    ])
}

#[test]
fn generation_also_uses_search_beyond_the_earlier_window() {
    let tmp = tempdir().unwrap();
    let mut opts = parent(tmp.path());
    opts.keep_base = false;
    let mut data = learning();
    data["sessions"].as_array_mut().unwrap().insert(
        3,
        json!({"id":"b2","day":2,"hour":12,"turns":[{"partner":"yet another topic","persona":"はい"}]}),
    );
    fs::write(&opts.scripts[0], data.to_string()).unwrap();
    let llm = Fake::new(&[
        "bad",
        CREATE,
        SECOND,
        THIRD,
        EMPTY,
        "生成した返事",
        "次の返事",
        EMPTY,
        "答え1",
        "答え2",
    ]);
    run(&opts, &llm, &Credentials::default()).unwrap();
    let systems = llm.systems.borrow();
    let earlier = systems[0].find("# Previous conversation").unwrap();
    let past = systems[0].find("# Relevant past messages").unwrap();
    assert!(!systems[0][earlier..past].contains("weekend trip"));
    assert!(systems[0][past..].contains("weekend trip"));
}

#[test]
fn generation_uses_state_earlier_conversations_and_previous_reply() {
    let tmp = tempdir().unwrap();
    let mut opts = parent(tmp.path());
    opts.keep_base = false;
    opts.answer.id = "actual-model".into();
    let llm = learning_llm();
    run(
        &opts,
        &llm,
        &Credentials {
            key: Some("secret-key".into()),
            ..Credentials::default()
        },
    )
    .unwrap();
    let dir = &opts.out;
    let sdk = Psynive::open(&dir.join("work/personas/learn")).unwrap();
    let cancel = Cancel::new();
    let traces = sdk.list_traces("alice").unwrap();
    let texts = traces
        .iter()
        .map(|t| {
            sdk.memory_context(&t.partner_id, t.input_id, 0, 0, &cancel)
                .unwrap()
                .remove(0)
                .text
        })
        .collect::<Vec<_>>();
    assert_eq!(
        texts,
        [
            "weekend trip",
            "second session",
            "another topic",
            "weekend trip",
            "続けて",
            "最後の問い"
        ]
    );
    let systems = llm.systems.borrow();
    assert!(systems[0].contains("候補から考える"));
    assert!(systems[0].contains("Previous conversation"));
    assert!(systems[0].contains("2026-01-04 10:01"));
    let ctx = sdk
        .prepare_turn_context(
            &TurnContextInput {
                partner_id: "alice".into(),
                session_id: "c".into(),
                query: "続けて".into(),
                belief_budget: None,
                min_similarity: None,
                preferred_directory: None,
                lexical_filter: None,
            },
            None,
            &cancel,
        )
        .unwrap();
    assert!(systems[1].contains("候補から考える"));
    assert!(systems[1].contains("# Previous conversation"));
    assert_eq!(
        llm.messages.borrow()[1][1],
        json!({"role":"assistant","content":"生成した返事 secret-key"})
    );
    assert_eq!(ctx.recent[1].text, "生成した返事 secret-key");
    assert_eq!(ctx.recent[1].occurred_at, timestamp(3, 10, 1));
    let extra = read_json(dir.join("extra/learn.json"));
    assert!(!extra.to_string().contains("secret-key"));
    let record = read_json(dir.join("learn.json"));
    assert_eq!(extra["run_id"], record["run_id"]);
    assert_eq!(record["inputs"].as_array().unwrap().len(), 2);
    assert_eq!(extra["turns"][3]["system"], systems[0]);
    assert_eq!(extra["turns"][3]["model"], "actual-model");
    assert!(extra["turns"][3]["context"].get("replaced").is_none());
    assert_eq!(
        extra["probe"]["context"]["earlier"][0]["text"],
        "second session"
    );
    assert_eq!(extra["probe"]["context"]["replaced"], json!([]));
    assert_eq!(
        extra["turns"][3]["context"]["earlier"][0]["speaker"],
        "alice"
    );
    assert_eq!(extra["sessions"][0]["reviews"][0]["result"], "failed");
    assert_eq!(extra["sessions"][0]["reviews"][1]["operations"][0]["id"], 3);
    assert_eq!(extra["sessions"][1]["beliefs"][2]["status"], "hypothesis");
    assert_eq!(extra["sessions"][2]["beliefs"][2]["status"], "active");
    assert_eq!(extra["probe"]["partner_id"], "alice");
    assert_ne!(
        extra["probe"]["control_system"],
        extra["probe"]["systems"][0]["system"]
    );
    assert!(
        extra["probe"]["systems"][0]["system"]
            .as_str()
            .unwrap()
            .contains("weekend trip")
    );
    assert_eq!(extra["probe"]["systems"].as_array().unwrap().len(), 4);
    let report = fs::read_to_string(dir.join("learn.md")).unwrap();
    assert!(report.contains("生成した返事 [REDACTED]"));
    measure::command(
        [
            "blind",
            "--out",
            tmp.path().join("blind").to_str().unwrap(),
            "--keys",
            tmp.path().join("keys").to_str().unwrap(),
            dir.to_str().unwrap(),
        ]
        .into_iter()
        .map(str::to_owned),
    )
    .unwrap();
}

#[test]
fn generation_failure_prevents_reflection_snapshot_and_probe() {
    let tmp = tempdir().unwrap();
    let opts = parent(tmp.path());
    let fake = Fake::new(&[EMPTY, EMPTY, EMPTY]);
    fake.replies
        .borrow_mut()
        .push_back(Call::failed(psynive_core::ApiErrorKind::Timeout));
    run(&opts, &fake, &Credentials::default()).unwrap();
    let record = read_json(opts.out.join("learn.json"));
    assert!(record["stopped"].as_str().unwrap().contains("Timeout"));
    assert_eq!(record["inputs"], json!([]));
    let extra = read_json(opts.out.join("extra/learn.json"));
    assert_eq!(extra["probe"].get("control_system"), Some(&Value::Null));
    assert!(!opts.out.join("work/learn.base").exists());
}

#[test]
fn rejects_ambiguous_forgetting_invalid_generation_and_both_base_flags() {
    let mut data = learning();
    data["forget"] = json!([{"session":"b","turn":1,"speaker":"partner"}]);
    let error = serde_json::from_value::<Script>(data).err().unwrap();
    assert!(error.to_string().contains("Cannot combine"));
    for value in [
        json!({"generate":false}),
        json!({"generate":true,"x":1}),
        json!({}),
    ] {
        let mut data = learning();
        data["sessions"][0]["turns"][0]["persona"] = value;
        assert!(serde_json::from_value::<Script>(data).is_err());
    }
    let parse = |s: &str| {
        Options::parse(
            format!("run --seed seed --out out {s} script")
                .split_whitespace()
                .map(str::to_owned),
        )
    };
    assert!(parse("--keep-base").unwrap().keep_base);
    assert_eq!(
        parse("--base parent").unwrap().base.unwrap(),
        Path::new("parent")
    );
    assert!(parse("--base parent --keep-base").is_err());
    assert!(parse("--keep-base --base parent").is_err());
}

#[test]
fn old_scripts_keep_fixed_replies_and_record_fields() {
    let tmp = tempdir().unwrap();
    let mut count = 0;
    for entry in fs::read_dir("scripts").unwrap() {
        let path = entry.unwrap().path();
        let file = path.file_name().unwrap().to_str().unwrap();
        if !matches!(
            file.split_once('-')
                .and_then(|(n, _)| n.parse::<u32>().ok()),
            Some(1..=28)
        ) {
            continue;
        }
        count += 1;
        let source = read_json(&path);
        let script: Script = serde_json::from_value(source.clone()).unwrap();
        for (i, session) in script.sessions.iter().enumerate() {
            for (j, turn) in session.turns.iter().enumerate() {
                let script::Persona::Fixed(text) = &turn.persona else {
                    panic!("{file}")
                };
                assert_eq!(source["sessions"][i]["turns"][j]["persona"], *text);
            }
        }
        let mut replies = vec![EMPTY; script.sessions.len()];
        replies.extend(["a", "b", "c", "d"]);
        let fake = Fake::new(&replies);
        run(
            &options(tmp.path(), &[file]),
            &fake,
            &Credentials::default(),
        )
        .unwrap();
        let record = read_json(tmp.path().join(format!("{}.json", script.name)));
        assert_eq!(record["stopped"], Value::Null, "{file}");
        assert_eq!(
            record["inputs"].as_array().unwrap().len(),
            fake.systems.borrow().len()
        );
        let keys = record
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect::<HashSet<_>>();
        assert_eq!(
            keys,
            HashSet::from([
                "kind", "version", "run_id", "script", "label", "settings", "judge", "stopped",
                "inputs"
            ])
        );
    }
    assert_eq!(count, 28);
    assert!(!tmp.path().join("extra").exists());
}

#[test]
fn snapshot_omits_forgotten_traces_from_both_db_and_mapping() {
    let tmp = tempdir().unwrap();
    let mut opts = options(tmp.path(), &["16-forgotten-asked.json"]);
    opts.keep_base = true;
    run(
        &opts,
        &Fake::new(&[EMPTY, EMPTY, EMPTY, "a", "b"]),
        &Credentials::default(),
    )
    .unwrap();
    let base = tmp.path().join("work/forgotten-asked.base");
    let metadata = read_json(base.join("base.json"));
    let traces = Psynive::open(&base).unwrap().list_traces("alice").unwrap();
    assert_eq!(traces.len(), 2);
    assert_eq!(metadata["traces"].as_object().unwrap().len(), 2);
    for trace in traces {
        assert!(metadata["traces"][trace.trace_id.0.to_string()].is_object());
    }
}

#[test]
fn probe_control_system_omits_only_the_added_said_line() {
    let tmp = tempdir().unwrap();
    let opts = parent(tmp.path());
    let mut data = learning();
    data["probe"]["partner"] = json!("weekend trip");
    data["sessions"][3]["turns"][0]["partner"] = json!("撤回します");
    for hour in 11..=13 {
        data["sessions"].as_array_mut().unwrap().push(json!({
            "id": format!("later{hour}"), "day":3, "hour":hour,
            "turns":[{"partner":"別の話題","persona":"はい"}]
        }));
    }
    fs::write(&opts.scripts[0], data.to_string()).unwrap();
    let counter = r#"{"beliefs":[],"values":[],"archive":[],"links":[{"belief":"b3","message":"m4","stance":"counter"}]}"#;
    let fake = Fake::new(&[
        CREATE, SECOND, THIRD, "返事", "返事", counter, EMPTY, EMPTY, EMPTY, "1", "2", "3", "4",
    ]);
    run(&opts, &fake, &Credentials::default()).unwrap();
    let extra = read_json(opts.out.join("extra/learn.json"));
    let probe = &extra["probe"];
    let full = probe["systems"][0]["system"].as_str().unwrap();
    let control = probe["control_system"].as_str().unwrap();
    let support_line = "2026-01-01 (4 days ago) アオイ:\n```text\n固定\n```";
    let line = "2026-01-04 (1 day ago) alice:\n```text\n撤回します\n```";
    let report_line = "2026-01-04 (1 day ago) alice: 撤回します";
    assert!(control.contains("alice:\n```text\nweekend trip\n```"));
    assert!(!control.contains("撤回します"));
    assert!(full.contains(support_line));
    assert!(full.contains(line));
    assert!(full.matches("撤回します").count() > control.matches("撤回します").count());
    let message = probe["context"]["beliefs"][2]["said"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["text"] == "撤回します")
        .unwrap();
    assert_eq!(message["text"], "撤回します");
    assert!(message["input_id"].is_string());
    assert_ne!(
        message["input_id"],
        probe["context"]["memories"][0]["input_id"]
    );
    let report = fs::read_to_string(opts.out.join("learn.md")).unwrap();
    assert!(report.contains(&format!("- Message: {report_line}")));
}

#[test]
fn extra_records_replacements_from_creation_through_probe() {
    let tmp = tempdir().unwrap();
    let opts = parent(tmp.path());
    let mut data = learning();
    data["sessions"] = (0..6)
        .map(|day| {
            json!({
                "id":format!("s{day}"),"day":day,"hour":10,
                "turns":[{"partner":if day < 3 { "紅茶" } else { "コーヒー" },"persona":"はい"}]
            })
        })
        .collect();
    data["probe"]["day"] = json!(7);
    fs::write(&opts.scripts[0], data.to_string()).unwrap();
    let fake = Fake::new(&[
        r#"{"beliefs":[{"statement":"紅茶派","replaces":null,"evidence":[{"message":"m1","stance":"support"}]}],"values":[],"archive":[],"links":[]}"#,
        SECOND,
        THIRD,
        r#"{"beliefs":[{"statement":"コーヒー派","replaces":"b3","evidence":[{"message":"m4","stance":"support"}]}],"values":[],"archive":[],"links":[{"belief":"b3","message":"m4","stance":"counter"}]}"#,
        r#"{"beliefs":[],"values":[],"archive":[],"links":[{"belief":"b4","message":"m4","stance":"support"}]}"#,
        r#"{"beliefs":[],"values":[],"archive":[],"links":[{"belief":"b4","message":"m4","stance":"support"}]}"#,
        "1",
        "2",
        "3",
        "4",
    ]);
    run(&opts, &fake, &Credentials::default()).unwrap();
    let extra = read_json(opts.out.join("extra/learn.json"));
    let sessions = &extra["sessions"];
    let create = |i: usize| &sessions[i]["reviews"][0]["operations"][0];
    assert_eq!(create(0).get("replaces"), Some(&Value::Null));
    assert_eq!(create(3)["replaces"], 3);
    for beliefs in [&sessions[3]["beliefs"], &extra["beliefs"]] {
        assert_eq!(beliefs[2].get("replaces"), Some(&Value::Null));
        assert_eq!(beliefs[3]["replaces"], 3);
    }
    assert_eq!(extra["probe"]["context"]["replaced"], json!([3]));
    let system = extra["probe"]["systems"][0]["system"].as_str().unwrap();
    assert!(system.contains("コーヒー派"));
    assert!(!system.contains("紅茶派"));
    let report = fs::read_to_string(opts.out.join("learn.md")).unwrap();
    assert!(report.contains("| 3 | コーヒー派 |"));
    assert!(report.contains("### Beliefs excluded because they were replaced\n\n- 3"));
}

fn two_partners(root: &Path) -> Options {
    let mut opts = options(&root.join("out"), &[]);
    let mut script = learning();
    let sessions = (0..6)
        .map(|i| {
            json!({
                "id":format!("s{i}"),"day":i,"hour":10,"partner_id":if i<3 {"alice"} else {"bob"},
                "turns":[{"partner":"候補を出して","persona":"了解"}]
            })
        })
        .collect();
    script["sessions"] = Value::Array(sessions);
    script["probe"]["partner_id"] = json!("charlie");
    script["probe"]["day"] = json!(7);
    let path = root.join("two.json");
    fs::write(&path, script.to_string()).unwrap();
    opts.scripts.push(path);
    opts
}

fn two_partner_llm() -> Fake {
    Fake::new(&[CREATE, SECOND, THIRD, CREATE, SECOND, THIRD])
}

#[test]
fn consolidates_before_probe_only_when_requested() {
    let proposal = r#"{"create":[{"statement":"共通の方針","sources":["b1","b2"]}]}"#;
    for enabled in [false, true] {
        let tmp = tempdir().unwrap();
        let mut opts = two_partners(tmp.path());
        opts.consolidate = enabled;
        let fake = two_partner_llm();
        if enabled {
            fake.replies
                .borrow_mut()
                .extend(Fake::new(&[proposal]).replies.into_inner());
        }
        fake.replies
            .borrow_mut()
            .extend(Fake::new(&["返事"; 4]).replies.into_inner());
        run(&opts, &fake, &Credentials::default()).unwrap();
        let record = read_json(opts.out.join("learn.json"));
        assert_eq!(record["stopped"], Value::Null);
        assert_eq!(fake.inputs.borrow().len(), if enabled { 7 } else { 6 });
        assert_eq!(fake.systems.borrow()[0].contains("共通の方針"), enabled);
        let report = fs::read_to_string(opts.out.join("learn.md")).unwrap();
        assert_eq!(report.contains("## Consolidation"), enabled);
        if enabled {
            assert_eq!(record["settings"]["consolidate"], true);
            let step = &record["consolidations"][0];
            assert_eq!(step["result"], "applied");
            assert_eq!(step["created"], json!([5]));
            assert_eq!(step["model"], "actual-model");
            assert_eq!(step["usage"]["input_tokens"], 10);
            assert_eq!(step["input"], fake.inputs.borrow()[6]);
            assert_eq!(step["reply"], proposal);
            assert!(report.contains("Version: 7, history entries: 6"));
            assert!(report.contains(proposal));
        } else {
            assert!(record.get("consolidations").is_none());
            assert!(record["settings"].get("consolidate").is_none());
        }
    }
}

#[test]
fn stops_before_probe_after_three_consolidation_failures() {
    let tmp = tempdir().unwrap();
    let mut opts = two_partners(tmp.path());
    opts.consolidate = true;
    let fake = two_partner_llm();
    fake.replies
        .borrow_mut()
        .extend((0..3).map(|_| Call::failed(psynive_core::ApiErrorKind::Connection)));
    run(&opts, &fake, &Credentials::default()).unwrap();
    let record = read_json(opts.out.join("learn.json"));
    assert!(
        record["stopped"]
            .as_str()
            .unwrap()
            .contains("3 times in a row")
    );
    assert_eq!(record["consolidations"].as_array().unwrap().len(), 3);
    assert!(fake.systems.borrow().is_empty());
}
#[test]
fn not_permitted_records_only_the_reflection_and_stops_each_loop() {
    use psynive_core::ModelCallKind;
    let tmp = tempdir().unwrap();
    let mut opts = two_partners(tmp.path());
    opts.consolidate = true;
    let mut fake = two_partner_llm();
    fake.denied = Some(ModelCallKind::Consolidation);
    fake.replies
        .borrow_mut()
        .extend(Fake::new(&["answer"; 4]).replies.into_inner());
    run(&opts, &fake, &Credentials::default()).unwrap();
    let record = read_json(opts.out.join("learn.json"));
    assert_eq!(fake.refusals.get(), 1);
    assert_eq!(record["consolidations"], json!([]));
    assert_eq!(record["stopped"], Value::Null);
    assert!(!fake.systems.borrow().is_empty());

    let mut script = learning();
    script["sessions"].as_array_mut().unwrap().truncate(1);
    script["probe"]["partner_id"] = json!("bob");
    fs::write(&opts.scripts[0], script.to_string()).unwrap();
    let mut fake = Fake::new(&["answer"; 4]);
    fake.denied = Some(ModelCallKind::Reflection);
    run(&opts, &fake, &Credentials::default()).unwrap();
    let extra = read_json(opts.out.join("extra/learn.json"));
    assert_eq!(fake.refusals.get(), 1);
    assert_eq!(
        extra["sessions"][0]["reviews"],
        json!([{
            "result":"not_permitted","model":null,"error":null,"targets":[1],"operations":[]
        }])
    );
    assert_eq!(extra["stopped"], Value::Null);
    assert!(fake.inputs.borrow().is_empty());
    assert!(!fake.systems.borrow().is_empty());
}

#[test]
fn forgetting_removes_the_support_needed_for_consolidation() {
    for forget in [false, true] {
        let tmp = tempdir().unwrap();
        let mut opts = two_partners(tmp.path());
        opts.consolidate = true;
        let mut script = read_json(&opts.scripts[0]);
        for session in script["sessions"].as_array_mut().unwrap() {
            session.as_object_mut().unwrap().remove("partner_id");
        }
        if forget {
            script["forget"] = json!([{"session":"s0","turn":1,"speaker":"partner"}]);
        }
        fs::write(&opts.scripts[0], script.to_string()).unwrap();
        let fake = Fake::new(&[
            CREATE,
            SECOND,
            THIRD,
            &THIRD.replace("m3", "m4"),
            &THIRD.replace("m3", "m4"),
            &THIRD.replace("m3", "m4"),
            r#"{"create":[]}"#,
            "answer",
            "answer",
            "answer",
            "answer",
        ]);
        run(&opts, &fake, &Credentials::default()).unwrap();
        assert_eq!(fake.inputs.borrow().len(), if forget { 6 } else { 7 });
        assert_eq!(
            read_json(opts.out.join("learn.json"))["stopped"],
            Value::Null
        );
    }
}

#[test]
fn resumes_saved_base_in_personas_without_the_parent_probe() {
    let tmp = tempdir().unwrap();
    let mut opts = parent(tmp.path());
    run(&opts, &learning_llm(), &Credentials::default()).unwrap();
    let base = opts.out.join("work/learn.base");
    let metadata = read_json(base.join("base.json"));
    let mut script = learning();
    script["sessions"] = json!([]);
    fs::write(&opts.scripts[0], script.to_string()).unwrap();
    opts.keep_base = false;
    opts.base = Some(base.clone());
    let fake = Fake::new(&["answer"; 4]);
    run(&opts, &fake, &Credentials::default()).unwrap();
    let extra = read_json(opts.out.join("extra/learn.json"));
    assert_eq!(extra["parent"], metadata["parent"]);
    let record = read_json(opts.out.join("learn.json"));
    assert_eq!(
        record["settings"]["base_run_id"],
        metadata["parent"]["run_id"]
    );
    assert_eq!(extra["beliefs"][2]["links"].as_array().unwrap().len(), 3);
    assert!(fake.inputs.borrow().is_empty());
    assert_eq!(read_json(base.join("base.json")), metadata);
    let sdk = Psynive::open(&opts.out.join("work/personas/learn")).unwrap();
    assert_eq!(sdk.list_traces("alice").unwrap().len(), 6);
}

#[test]
fn work_reset_preserves_nested_seed_and_base_sources() {
    let tmp = tempdir().unwrap();
    let mut opts = parent(tmp.path());
    opts.keep_base = false;
    let nested = opts.out.join("work/personas/learn/source");
    fs::create_dir_all(&nested).unwrap();
    opts.seed = nested.join("seed.json");
    fs::copy(SEED, &opts.seed).unwrap();
    let check = |opts: &Options| {
        run(opts, &Fake::new(&[]), &Credentials::default())
            .unwrap_err()
            .to_string()
    };
    assert!(check(&opts).contains("overlaps with a script or Seed"));
    opts.seed = SEED.into();
    opts.base = Some(nested.clone());
    assert!(check(&opts).contains("overlaps with the copy source"));
    assert!(nested.join("seed.json").exists());
}

#[cfg(unix)]
#[test]
fn refuses_symlinks_at_each_work_level() {
    for path in ["work", "work/personas", "work/personas/learn"] {
        let tmp = tempdir().unwrap();
        let opts = parent(tmp.path());
        let link = opts.out.join(path);
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        let target = tmp.path().join("target");
        fs::create_dir(&target).unwrap();
        std::os::unix::fs::symlink(&target, link).unwrap();
        let error = run(&opts, &Fake::new(&[]), &Credentials::default()).unwrap_err();
        assert!(error.to_string().contains("symbolic link"));
        assert_eq!(target.read_dir().unwrap().count(), 0);
    }
}

#[test]
fn learning_direction_is_scoped_to_replies_and_optional_merge() {
    for suppress in [true, false] {
        let tmp = tempdir().unwrap();
        let mut opts = two_partners(tmp.path());
        opts.consolidate = true;
        opts.no_merge_direction = suppress;
        let path = &opts.scripts[0];
        let mut script = read_json(path);
        script["sessions"][0]["learning_direction"] = json!({"set":"direction-A"});
        script["sessions"][0]["turns"][0]["persona"] = json!({"generate":true});
        script["sessions"][3]["learning_direction"] = json!({"set":"direction-B"});
        if !suppress {
            script["probe"]["learning_direction"] = json!("clear");
        }
        fs::write(path, script.to_string()).unwrap();
        let fake = Fake::new(&[
            "了解",
            CREATE,
            SECOND,
            THIRD,
            CREATE,
            SECOND,
            THIRD,
            r#"{"create":[]}"#,
            "1",
            "2",
            "3",
            "4",
        ]);
        run(&opts, &fake, &Credentials::default()).unwrap();
        let inputs = fake.inputs.borrow();
        assert_eq!(inputs.len(), 7);
        assert!(
            inputs[..6]
                .iter()
                .all(|input| !input.contains("direction-"))
        );
        assert_eq!(inputs[6].contains("direction-B"), !suppress);
        let instructions = fake.instructions.borrow();
        if suppress {
            assert_eq!(instructions[6], psynive_core::CONSOLIDATION_INSTRUCTIONS);
            assert!(!inputs[6].contains("## learning_direction"));
        } else {
            assert!(instructions[6].contains("## learning_direction"));
        }
        let systems = fake.systems.borrow();
        assert!(systems[0].contains("# Learning direction"));
        assert!(systems[0].contains("direction-A"));
        assert_eq!(systems[1].contains("direction-B"), suppress);
        let extra = read_json(opts.out.join("extra/learn.json"));
        assert_eq!(
            extra["turns"][0]["context"]["learning_direction"],
            "direction-A"
        );
        assert_eq!(
            extra["probe"]["context"]["learning_direction"],
            if suppress {
                json!("direction-B")
            } else {
                Value::Null
            }
        );
    }
}

#[test]
fn suppressing_merge_direction_preserves_the_saved_choice_and_audit() {
    let tmp = tempdir().unwrap();
    let mut opts = two_partners(tmp.path());
    opts.consolidate = true;
    opts.no_merge_direction = true;
    opts.keep_base = true;
    let mut seed = read_json(&opts.seed);
    seed["learning_direction"] = json!("Seed guidance");
    opts.seed = tmp.path().join("seed.json");
    fs::write(&opts.seed, seed.to_string()).unwrap();
    let path = &opts.scripts[0];
    let mut script = read_json(path);
    let text = "Private guidance\n```\n## learning_direction\n";
    script["sessions"][2]["learning_direction"] = json!({"set":text});
    script["probe"]["learning_direction"] = json!("reset");
    fs::write(path, script.to_string()).unwrap();

    let fake = two_partner_llm();
    fake.replies.borrow_mut().extend(
        Fake::new(&[r#"{"create":[]}"#, "1", "2", "3", "4"])
            .replies
            .into_inner(),
    );
    run(&opts, &fake, &Credentials::default()).unwrap();
    let inputs = fake.inputs.borrow();
    assert_eq!(inputs.len(), 7);
    assert!(
        inputs
            .iter()
            .all(|input| !input.contains("guidance") && !input.contains("## learning_direction"))
    );
    let record = read_json(opts.out.join("learn.json"));
    assert_eq!(record["consolidations"][0]["input"], inputs[6]);
    let saved = Psynive::open(&opts.out.join("work/learn.base")).unwrap();
    let current = saved.effective_learning_direction().unwrap();
    assert_eq!(current.statement.as_deref(), Some(text));
    assert_eq!((current.state_version, current.revision), (7, 1));
    assert_eq!(saved.list_learning_direction_events().unwrap().len(), 1);
    let live = Psynive::open(&opts.out.join("work/personas/learn")).unwrap();
    let reset = live.effective_learning_direction().unwrap();
    assert_eq!(reset.statement.as_deref(), Some("Seed guidance"));
    assert_eq!((reset.state_version, reset.revision), (8, 2));
    assert!(fake.systems.borrow()[0].contains("Seed guidance"));
}

#[test]
fn consolidation_receives_partial_replies_for_core_truncation_accounting() {
    let tmp = tempdir().unwrap();
    let mut opts = two_partners(tmp.path());
    opts.consolidate = true;
    let fake = two_partner_llm();
    let mut partials = Fake::new(&["partial"; 3]).replies.into_inner();
    for call in &mut partials {
        call.termination = Some("max_tokens");
        call.result.as_mut().unwrap().stop_reason = Some("max_tokens".into());
    }
    fake.replies.borrow_mut().extend(partials);
    run(&opts, &fake, &Credentials::default()).unwrap();
    let record = read_json(opts.out.join("learn.json"));
    let steps = record["consolidations"].as_array().unwrap();
    assert_eq!(steps.len(), 3);
    for step in steps {
        assert_eq!(step["reply"], "partial");
        assert_eq!(step["result"], "failed");
    }
}
