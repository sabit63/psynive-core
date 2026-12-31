use super::*;
use std::fmt::Write;

fn blind(out: &Path, keys: &Path, dirs: &[&Path]) -> Result<String> {
    let args = [
        "blind",
        "--out",
        out.to_str().unwrap(),
        "--keys",
        keys.to_str().unwrap(),
    ];
    measure::command(
        args.into_iter()
            .chain(dirs.iter().map(|p| p.to_str().unwrap()))
            .map(str::to_owned),
    )
}

fn tally(key: &Path, judgments: &Path) -> Result<String> {
    let args = [
        "tally",
        "--key",
        key.to_str().unwrap(),
        judgments.to_str().unwrap(),
    ];
    measure::command(args.into_iter().map(str::to_owned))
}

#[test]
fn from_shared_input_to_blind_sheet_and_tally() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let opts = Options::parse(
        [
            "run",
            "--seed",
            SEED,
            "--out",
            root.to_str().unwrap(),
            "--label",
            "実験 secret",
            "--answers",
            "5",
            "--no-fallbacks",
            "--model",
            "actual-model",
            "--effort",
            "low",
            "--reflection-model",
            "reflection-model",
            "--reflection-effort",
            "high",
            "scripts/02-style-lasting.json",
        ]
        .into_iter()
        .map(str::to_owned),
    )
    .unwrap();
    let credentials = Credentials {
        key: Some("secret".into()),
        token: Some("token\"x".into()),
        oauth_token: None,
        openai_key: None,
    };
    let replies = [
        EMPTY,
        EMPTY,
        "一",
        "二番",
        "三 secret",
        "四 token\"x",
        "五\n````\n末尾",
    ];
    run(&opts, &Fake::new(&replies), &credentials).unwrap();
    let script = read_json(&opts.scripts[0]);
    let record = read_json(root.join("style-lasting.json"));
    let run_id = record["run_id"].as_str().unwrap();
    assert_eq!(run_id.len(), 16);
    assert!(run_id.bytes().all(|b| b.is_ascii_hexdigit()));
    assert_eq!(record["kind"], "psynive-run");
    assert_eq!(record["version"], 1);
    assert_eq!(record["script"], script["name"]);
    assert_eq!(record["label"], "実験 [REDACTED]");
    assert_eq!(record["judge"], script["judge"]);
    assert_eq!(record["stopped"], Value::Null);
    assert_eq!(measure::fingerprint(b"hello"), "a430d84680aabd0b");
    assert_eq!(
        record["settings"],
        json!({
            "provider":"anthropic",
            "script_hash": measure::fingerprint(&fs::read(&opts.scripts[0]).unwrap()),
            "seed_hash": measure::fingerprint(&fs::read(&opts.seed).unwrap()),
            "answer_model": "actual-model", "answer_effort": "low",
            "reflection_model": "reflection-model", "reflection_effort": "high",
            "answers": 5, "no_fallbacks": true
        })
    );
    assert_eq!(record["inputs"].as_array().unwrap().len(), 1);
    let input = &record["inputs"][0];
    assert_eq!(
        input["conditions"],
        json!([
            {"state": "sdk", "search": true}, {"state": "none", "search": true},
            {"state": "sdk", "search": false}, {"state": "none", "search": false}
        ])
    );
    assert_eq!(input["planned"], 5);
    let answers = input["answers"].as_array().unwrap();
    assert_eq!(answers.len(), 5);
    assert_eq!(answers[2]["text"], "三 [REDACTED]");
    assert_eq!(answers[3]["text"], "四 [REDACTED]");

    let out = root.join("sheets");
    let keys = root.join("keys");
    let summary = blind(&out, &keys, &[root]).unwrap();
    let id = summary.split_whitespace().next().unwrap();
    assert_eq!(id.len(), 12);
    assert!(id.bytes().all(|b| b.is_ascii_hexdigit()));
    assert_eq!(
        summary,
        format!("{id}\tstyle-lasting\ttone\truns: 1\tresponses: 5\n")
    );
    let sheet = fs::read_to_string(out.join(format!("{id}.md"))).unwrap();
    assert_eq!(fs::read_dir(&out).unwrap().count(), 1);
    assert!(sheet.starts_with(&format!("# {id}\n")));
    assert!(sheet.contains(&format!("id: {id}")));
    assert!(sheet.contains(script["judge"][0]["question"].as_str().unwrap()));
    assert!(sheet.contains("`````\n五\n````\n末尾\n`````"));
    for hidden in [
        "style-lasting",
        script["about"].as_str().unwrap(),
        "実験",
        "with state",
        "without state",
        "with search",
        "without search",
        run_id,
        "actual-model",
        "answer-model",
        "reflection-model",
        "attempt",
        "Tokens",
        "secret",
        "token",
        "tone",
    ] {
        assert!(!sheet.contains(hidden), "{hidden}");
    }
    let path = keys.join(format!("{id}.json"));
    let key = read_json(&path);
    assert_eq!(key["judge"], script["judge"][0]);
    assert_eq!(key["runs"][0]["settings"], record["settings"]);
    assert_eq!(key["runs"][0]["actual_model"], "actual-model");
    assert_eq!(key["runs"][0]["inputs"][0]["success"], 5);
    assert_eq!(key["numbers"].as_array().unwrap().len(), 5);
    assert!(!key.to_string().contains("末尾"));
    let mut marks = format!("id: {id}\n");
    for (i, n) in key["numbers"].as_array().unwrap().iter().enumerate() {
        let number = i + 1;
        assert_eq!(n["number"], number);
        assert_eq!(n["run_id"], run_id);
        assert_eq!(n["input"], 1);
        let text = answers[n["index"].as_u64().unwrap() as usize - 1]["text"]
            .as_str()
            .unwrap();
        assert_eq!(n["chars"], text.chars().count());
        assert!(sheet.contains(&format!("## {number}\n\n{}", report::block(text))));
        writeln!(marks, "{number} A").unwrap();
    }
    let judgments = root.join("judgments.txt");
    fs::write(&judgments, marks).unwrap();
    let result = tally(&path, &judgments).unwrap();
    assert!(result.contains("Responses actually generated: 5."));
    assert!(result.contains("| 実験 [REDACTED] | 0 / 1 | 0 / 1 |"));

    let before = fs::read(root.join("style-lasting.md")).unwrap();
    let summary = fs::read(root.join("summary.md")).unwrap();
    let mut opts = opts;
    opts.label = "別のラベル".into();
    run(&opts, &Fake::new(&replies), &credentials).unwrap();
    assert_ne!(read_json(root.join("style-lasting.json"))["run_id"], run_id);
    assert_eq!(fs::read(root.join("style-lasting.md")).unwrap(), before);
    assert_eq!(fs::read(root.join("summary.md")).unwrap(), summary);
}

fn input(conditions: &[(&str, bool)], texts: &[&str]) -> Value {
    let conditions: Vec<_> = conditions
        .iter()
        .map(|(state, search)| json!({ "state": state, "search": search }))
        .collect();
    let answers: Vec<_> = texts
        .iter()
        .enumerate()
        .map(|(i, text)| {
            json!({
                "index": i + 1, "model": "answer", "text": text
            })
        })
        .collect();
    json!({"conditions": conditions, "planned": 2, "answers": answers})
}

fn record(run_id: &str) -> Value {
    json!({
        "kind":"psynive-run", "version":1, "run_id":run_id, "script":"demo", "label":"alpha",
        "settings":{
            "script_hash":"0123456789abcdef", "seed_hash":"0123456789abcdef",
            "answer_model":"answer", "answer_effort":"low",
            "reflection_model":"reflect", "reflection_effort":"high",
            "answers":2, "no_fallbacks":true
        },
        "judge":[{"id":"tone", "question":"口調は？", "options":[
            {"mark":"A", "text":"丁寧"}, {"mark":"B", "text":"くだけた"}
        ]}],
        "stopped":null, "inputs":[
            input(&[("sdk",false)], &["春","桜の花"]),
            input(&[("none",false)], &["なつ","あき"]),
            input(&[("sdk",true),("none",true)], &["冬","雪の日"])
        ]
    })
}

fn save(dir: &Path, file: &str, value: &Value) {
    fs::create_dir_all(dir).unwrap();
    fs::write(dir.join(file), value.to_string()).unwrap();
}

#[test]
fn counts_each_success_once_across_labels_shared_partial_and_stopped_runs() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let a = root.join("a");
    let b = root.join("b");
    let out = root.join("out");
    let keys = root.join("keys");
    let mut other = record("0000000000000000");
    other["label"] = json!("beta");
    other["settings"]["answer_model"] = json!("another");
    other["inputs"] = json!([
        input(&[("sdk", false), ("none", false)], &["夏", "空"]),
        input(&[("sdk", true)], &["雨", "風"]),
        input(&[("none", true)], &["雪", "月"])
    ]);
    for input in other["inputs"].as_array_mut().unwrap() {
        for answer in input["answers"].as_array_mut().unwrap() {
            answer["model"] = json!("another");
        }
    }
    let complete = record("1111111111111111");
    let mut partial = record("2222222222222222");
    partial["stopped"] = json!("応答失敗");
    partial["inputs"] = json!([
        input(&[("sdk", false), ("none", false)], &["さくらさくよ"]),
        input(&[("sdk", true)], &[]),
        input(&[("none", true)], &["夏空"])
    ]);
    let mut stopped = record("3333333333333333");
    stopped["stopped"] = json!("内省失敗");
    stopped["inputs"] = json!([]);
    save(&a, "first.json", &stopped);
    save(&a, "second.json", &partial);
    save(&b, "third.json", &complete);
    save(&b, "fourth.json", &other);
    let summary = blind(&out, &keys, &[&b, &a]).unwrap();
    let id = summary.split_whitespace().next().unwrap();
    assert_eq!(
        summary,
        format!("{id}\tdemo\ttone\truns: 4\tresponses: 14\n")
    );
    let path = keys.join(format!("{id}.json"));
    let key = read_json(&path);
    assert_eq!(key["runs"].as_array().unwrap().len(), 4);
    assert_eq!(key["runs"][2]["stopped"], "内省失敗");
    let mut marks = format!("id: {id}\n");
    for n in key["numbers"].as_array().unwrap().iter().rev() {
        let mark = if n["index"] == 1 { "A" } else { "B" };
        writeln!(marks, "{} {mark}", n["number"]).unwrap();
    }
    let judgments = root.join("judgments.txt");
    fs::write(&judgments, marks).unwrap();
    let result = tally(&path, &judgments).unwrap();
    for row in [
        "# demo / tone",
        "口調は？",
        "- A 丁寧",
        "- B くだけた",
        "## By run",
        "| alpha | 1 (111111) | with state, without search | 2 | 2 | 2.0 | 1 | 1 |",
        "| alpha | 2 (222222) | with state, without search = without state, without search (same input) | 2 | 1 | 6.0 | 1 | 0 |",
        "| alpha | 2 (222222) | with state, with search | 2 | 0 | - | 0 | 0 |",
        "| alpha | 3 (333333) | Stopped (内省失敗) | 0 | 0 | - | 0 | 0 |",
        "| beta | 1 (000000) | without state, with search | 2 | 2 | 1.0 | 1 | 1 |",
        "## Totals by condition",
        "| alpha | with state, without search | 2 | 3 | 3.3 | 2 | 1 | 1 |",
        "| alpha | without state, without search | 2 | 3 | 3.3 | 2 | 1 | 1 |",
        "| alpha | with state, with search | 2 | 2 | 2.0 | 1 | 1 | 1 |",
        "| alpha | without state, with search | 2 | 3 | 2.0 | 2 | 1 | 1 |",
        "| beta | with state, without search | 1 | 2 | 1.0 | 1 | 1 | 1 |",
        "| beta | without state, with search | 1 | 2 | 1.0 | 1 | 1 | 0 |",
        "| alpha | 1 / 3 | 1 / 3 |",
        "| beta | 0 / 1 | 1 / 1 |",
        "Responses actually generated: 14.",
    ] {
        assert!(
            result.lines().any(|line| line == row),
            "missing {row}\n{result}"
        );
    }
    assert!(result.contains("Some conditions share inputs"));
    assert!(result.find("111111").unwrap() < result.find("000000").unwrap());
    let other_out = root.join("out2");
    let other_keys = root.join("keys2");
    assert_eq!(blind(&other_out, &other_keys, &[&a, &b]).unwrap(), summary);
    assert_eq!(
        fs::read(&path).unwrap(),
        fs::read(other_keys.join(format!("{id}.json"))).unwrap()
    );
    assert_eq!(
        fs::read(out.join(format!("{id}.md"))).unwrap(),
        fs::read(other_out.join(format!("{id}.md"))).unwrap()
    );
}

#[test]
fn shuffles_each_judge_separately_and_preflights_all_files() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let out = root.join("out");
    let keys = root.join("keys");
    let runs = root.join("runs");
    let mut first = record("abcdabcdabcdabcd");
    let mut second = first["judge"][0].clone();
    second["id"] = json!("tone-alt");
    first["judge"].as_array_mut().unwrap().push(second);
    save(&runs, "one.json", &first);
    let mut skipped = record("1111111111111111");
    skipped["judge"] = json!([]);
    save(&runs, "skipped.json", &skipped);
    save(&runs.join("nested"), "ignored.json", &json!(null));
    let summary = blind(&out, &keys, &[&runs]).unwrap();
    let ids: Vec<_> = summary
        .lines()
        .map(|line| line.split_whitespace().next().unwrap())
        .collect();
    assert_eq!(ids.len(), 2);
    assert_ne!(ids[0], ids[1]);
    let read = |id| read_json(keys.join(format!("{id}.json")));
    let one = read(ids[0]);
    let two = read(ids[1]);
    assert_eq!(one["runs"].as_array().unwrap().len(), 1);
    assert_eq!(one["numbers"].as_array().unwrap().len(), 6);
    assert_ne!(one["numbers"], two["numbers"]);

    for (folder, ext) in [("out", "md"), ("keys", "json")] {
        let target = root.join(format!("existing-{folder}"));
        let existing = target.join(folder).join(format!("{}.{ext}", ids[1]));
        fs::create_dir_all(existing.parent().unwrap()).unwrap();
        fs::write(&existing, "保存済み").unwrap();
        let err = blind(&target.join("out"), &target.join("keys"), &[&runs]).unwrap_err();
        assert!(err.to_string().contains("already exists"));
        assert_eq!(fs::read_to_string(existing).unwrap(), "保存済み");
        assert!(!target.join(format!("out/{}.md", ids[0])).exists());
        assert!(!target.join(format!("keys/{}.json", ids[0])).exists());
    }
}

#[test]
fn blind_rejects_overlapping_output_folders() {
    let dir = tempdir().unwrap();
    let out = dir.path().join("out");
    let runs = dir.path().join("runs");
    save(&runs, "one.json", &record("abcdef0123456789"));
    for (a, b) in [("", ""), ("", "child"), ("child", ""), ("", "child/..")] {
        assert!(
            blind(&out.join(a), &out.join(b), &[&runs])
                .unwrap_err()
                .to_string()
                .contains("nested")
        );
    }
    #[cfg(unix)]
    {
        let alias = dir.path().join("alias");
        std::os::unix::fs::symlink(&out, &alias).unwrap();
        assert!(blind(&out, &alias.join("keys"), &[&runs]).is_err());
    }
}

#[test]
fn blind_rejects_duplicate_runs_mixed_settings_or_inconsistent_judges() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let runs = root.join("runs");
    let check = || {
        blind(&root.join("out"), &root.join("keys"), &[&runs])
            .unwrap_err()
            .to_string()
    };
    save(&runs, "one.json", &record("1111111111111111"));
    for (field, value, expected) in [
        ("/run_id", json!("1111111111111111"), "run_id"),
        (
            "/inputs/0/answers/0/model",
            json!("fallback"),
            "response model",
        ),
        (
            "/inputs/0/answers/1/model",
            json!("unknown"),
            "response model",
        ),
        ("/settings/seed_hash", json!("0123456789abcdee"), "settings"),
        ("/settings/no_fallbacks", json!(false), "settings"),
        ("/settings/reflection_effort", json!("low"), "settings"),
        ("/judge/0/question", json!("長さは？"), "definitions"),
        (
            "/judge/0/options/0/text",
            json!("別の選択肢"),
            "definitions",
        ),
    ] {
        let mut other = record("2222222222222222");
        *other.pointer_mut(field).unwrap() = value;
        save(&runs, "two.json", &other);
        let error = check();
        assert!(error.contains(expected), "{field} {error}");
    }
}

#[test]
fn blind_identifies_unreadable_records_and_rejects_groups_without_answers() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let runs = root.join("runs");
    let check = || {
        blind(&root.join("out"), &root.join("keys"), &[&runs])
            .unwrap_err()
            .to_string()
    };
    let mut stopped = record("ffffffffffffffff");
    stopped["inputs"] = json!([]);
    stopped["stopped"] = json!("内省失敗");
    save(&runs, "bad.json", &stopped);
    assert!(check().contains("No responses at all"));
    for (field, value) in [("kind", json!("foreign")), ("version", json!(2))] {
        let mut bad = stopped.clone();
        bad[field] = value;
        save(&runs, "bad.json", &bad);
        assert!(check().contains("bad.json"));
    }
    fs::write(runs.join("bad.json"), "{broken").unwrap();
    assert!(check().contains("bad.json"));
}

#[test]
fn command_requires_distinct_flags_and_the_right_number_of_paths() {
    for args in [
        "blind --out out --keys keys",
        "blind --out out runs",
        "blind --keys keys runs",
        "blind --key key runs",
        "tally --key key",
        "tally --key key marks more",
        "tally --keys keys marks",
        "tally --key --out marks",
    ] {
        assert_eq!(
            measure::command(args.split_whitespace().map(str::to_owned))
                .unwrap_err()
                .to_string(),
            USAGE,
            "{args}"
        );
    }
}

#[test]
fn run_does_not_replace_its_own_script_or_seed_with_a_record() {
    let dir = tempdir().unwrap();
    let mut opts = options(dir.path(), &["02-style-lasting.json"]);
    let mut script = read_json(&opts.scripts[0]);
    let seed = fs::read(&opts.seed).unwrap();
    opts.seed = dir.path().join("seed.json");
    opts.scripts[0] = dir.path().join("script.json");
    fs::write(&opts.seed, &seed).unwrap();
    for name in ["script", "seed"] {
        script["name"] = json!(name);
        save(dir.path(), "script.json", &script);
        let err = run(&opts, &Fake::new(&[]), &Credentials::default()).unwrap_err();
        assert!(err.to_string().contains("overlaps"));
        assert_eq!(read_json(&opts.scripts[0]), script);
        assert_eq!(fs::read(&opts.seed).unwrap(), seed);
    }
}

#[test]
fn tally_checks_the_key_before_counting_and_reports_the_judgment_line() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let runs = root.join("runs");
    let keys = root.join("keys");
    save(&runs, "run.json", &record("0123456789abcdef"));
    let summary = blind(&root.join("out"), &keys, &[&runs]).unwrap();
    let id = summary.split_whitespace().next().unwrap();
    let path = keys.join(format!("{id}.json"));
    let judgments = root.join("marks.txt");
    fs::write(
        &judgments,
        format!("id: {id}\n1 A\n\n2 B\n3 A\n4 B\n5 A\n6 B\n"),
    )
    .unwrap();
    let key = read_json(&path);
    for (field, value) in [
        ("/runs/0/actual_model", json!("fallback")),
        ("/runs/0/actual_model", Value::Null),
        ("/runs/0/inputs/0/success", json!(1)),
        ("/numbers/0/input", json!(5)),
        ("/numbers/0/index", json!(0)),
        ("/numbers/0/number", json!(2)),
        ("/judge/question", json!("変更後の問い")),
    ] {
        let mut bad = key.clone();
        *bad.pointer_mut(field).unwrap() = value;
        save(root, "bad-key.json", &bad);
        let error = tally(&root.join("bad-key.json"), &judgments).unwrap_err();
        assert!(error.to_string().contains("bad-key.json"), "{field}");
    }
    fs::write(&judgments, format!("id: {id}\n1 A\n\n1 A\n")).unwrap();
    let error = tally(&path, &judgments).unwrap_err().to_string();
    assert!(error.contains("marks.txt") && error.contains("Line 4"));
}

#[test]
fn blind_and_tally_accept_judge_first_without_showing_judgment() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let mut opts = options(root, &FILES[1..2]);
    opts.judge_first = true;
    opts.answer.id = "actual-model".into();
    let fake = Fake::new(&[EMPTY, EMPTY, "非公開の判断", "返事だけ"]);
    run(&opts, &fake, &Credentials::default()).unwrap();
    let out = root.join("sheets");
    let keys = root.join("keys");
    let summary = blind(&out, &keys, &[root]).unwrap();
    let id = summary.split_whitespace().next().unwrap();
    let sheet = fs::read_to_string(out.join(format!("{id}.md"))).unwrap();
    assert!(sheet.contains("返事だけ"));
    assert!(!sheet.contains("非公開の判断"));
    let marks = root.join("marks.txt");
    fs::write(&marks, format!("id: {id}\n1 A\n")).unwrap();
    let result = tally(&keys.join(format!("{id}.json")), &marks).unwrap();
    assert!(result.contains("Responses actually generated: 1."));
}

#[test]
fn blind_distinguishes_saved_starting_states_and_legacy_settings() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let runs = root.join("runs");
    let mut one = record("1111111111111111");
    one["settings"]["base_run_id"] = json!("aaaaaaaaaaaaaaaa");
    save(&runs, "one.json", &one);
    let mut other = record("2222222222222222");
    for id in [None, Some("bbbbbbbbbbbbbbbb")] {
        if let Some(id) = id {
            other["settings"]["base_run_id"] = json!(id);
        }
        save(&runs, "two.json", &other);
        let error = blind(&root.join("out"), &root.join("keys"), &[&runs]).unwrap_err();
        assert!(error.to_string().contains("Different settings"));
    }
}

#[test]
fn every_output_is_checked_against_all_inputs_before_play() {
    for output in [
        "preference.md",
        "preference.json",
        "extra/preference.json",
        "summary.md",
    ] {
        let dir = tempdir().unwrap();
        let mut opts = options(dir.path(), &FILES[..2]);
        let source = dir.path().join(output);
        fs::create_dir_all(source.parent().unwrap()).unwrap();
        let bytes = fs::read(&opts.scripts[1]).unwrap();
        fs::write(&source, &bytes).unwrap();
        opts.scripts[1] = source.clone();
        let err = run(&opts, &Fake::new(&[]), &Credentials::default()).unwrap_err();
        assert!(err.to_string().contains("overlaps"), "{err}");
        assert_eq!(fs::read(source).unwrap(), bytes);
        assert!(!dir.path().join("work").exists());
    }
}

#[cfg(unix)]
#[test]
fn rejects_dangling_output_symlinks_and_hard_links_to_inputs_before_play() {
    for output in [
        "preference.md",
        "preference.json",
        "extra/preference.json",
        "summary.md",
        "extra",
    ] {
        let dir = tempdir().unwrap();
        let opts = options(dir.path(), &FILES[..1]);
        let path = dir.path().join(output);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let target = dir.path().join("missing");
        std::os::unix::fs::symlink(&target, &path).unwrap();
        let err = run(&opts, &Fake::new(&[]), &Credentials::default()).unwrap_err();
        assert!(err.to_string().contains("symbolic link"), "{err}");
        assert!(!target.exists() && !dir.path().join("work").exists());
    }
    let dir = tempdir().unwrap();
    let mut opts = options(dir.path(), &FILES[..1]);
    opts.seed = dir.path().join("source");
    fs::copy(SEED, &opts.seed).unwrap();
    fs::hard_link(&opts.seed, dir.path().join("summary.md")).unwrap();
    let err = run(&opts, &Fake::new(&[]), &Credentials::default()).unwrap_err();
    assert!(err.to_string().contains("overlaps"));
    assert!(!dir.path().join("work").exists());
}

#[cfg(unix)]
#[test]
fn output_directory_symlink_is_rejected_before_play_with_or_without_slash() {
    let dir = tempdir().unwrap();
    let link = dir.path().join("link");
    std::os::unix::fs::symlink(dir.path(), &link).unwrap();
    for suffix in ["", "/"] {
        let out = format!("{}{suffix}", link.display());
        let opts = Options::parse(
            [
                "run",
                "--seed",
                SEED,
                "--out",
                &out,
                "scripts/01-preference.json",
            ]
            .into_iter()
            .map(str::to_owned),
        )
        .unwrap();
        let fake = Fake::new(&[]);
        let err = run(&opts, &fake, &Credentials::default()).unwrap_err();
        assert!(err.to_string().contains("symbolic link"), "{err}");
        assert!(fake.inputs.borrow().is_empty() && fake.messages.borrow().is_empty());
        assert!(!dir.path().join("work").exists());
    }
}

#[test]
fn report_replaces_the_file_and_cleans_up_after_rename_failure() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("report");
    fs::write(&path, "old").unwrap();
    let alias = dir.path().join("alias");
    fs::hard_link(&path, &alias).unwrap();
    write_report(&path, "new").unwrap();
    assert_eq!(fs::read(&alias).unwrap(), b"old");
    assert_eq!(fs::read(&path).unwrap(), b"new");
    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();
    assert!(write_report(&path, "new").is_err());
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
}

#[test]
fn cli_without_reported_model_is_unverified_through_blind_and_tally() {
    for provider in [Provider::Codex, Provider::ClaudeCode] {
        let dir = tempdir().unwrap();
        let root = dir.path();
        let mut opts = options(root, &FILES[1..2]);
        opts.provider = provider;
        opts.answers = 2;
        let fake = Fake::new(&[EMPTY, EMPTY, "one", "two"]);
        fake.replies.borrow_mut()[3].model = None;
        run(&opts, &fake, &Credentials::default()).unwrap();
        let record = read_json(root.join("style-lasting.json"));
        let answer = &record["inputs"][0]["answers"][1];
        assert_eq!(answer["model"], opts.answer.id);
        assert_eq!(answer["model_unverified"], true);
        let keys = root.join("keys");
        let summary = blind(&root.join("sheets"), &keys, &[root]).unwrap();
        let id = summary.split_whitespace().next().unwrap();
        let path = keys.join(format!("{id}.json"));
        let key = read_json(&path);
        assert!(key["runs"][0]["actual_model"].is_null());
        assert_eq!(key["runs"][0]["model_unverified"], true);
        let marks = root.join("marks.txt");
        fs::write(&marks, format!("id: {id}\n1 A\n2 B\n")).unwrap();
        assert!(
            tally(&path, &marks)
                .unwrap()
                .contains("Responses actually generated: 2.")
        );
    }
}

#[test]
fn mismatched_model_stops_before_another_answer_or_judgment() {
    for judge_first in [true, false] {
        let dir = tempdir().unwrap();
        let mut opts = options(dir.path(), &FILES[1..2]);
        opts.provider = Provider::Codex;
        opts.judge_first = judge_first;
        opts.answers = 2;
        let fake = Fake::new(&[EMPTY, EMPTY, "wrong model"]);
        fake.replies.borrow_mut()[2].model = Some("fallback".into());
        let error = run(&opts, &fake, &Credentials::default()).unwrap_err();
        assert!(error.to_string().contains("mismatched response model"));
        assert_eq!(fake.systems.borrow().len(), 1);
    }
}

#[test]
fn old_key_requires_only_blind_key_regeneration() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let runs = root.join("runs");
    let keys = root.join("keys");
    save(&runs, "run.json", &record("0123456789abcdef"));
    let summary = blind(&root.join("out"), &keys, &[&runs]).unwrap();
    let id = summary.split_whitespace().next().unwrap();
    let path = keys.join(format!("{id}.json"));
    let mut key = read_json(&path);
    key["runs"][0]
        .as_object_mut()
        .unwrap()
        .remove("actual_model");
    save(&keys, &format!("{id}.json"), &key);
    let marks = root.join("marks.txt");
    fs::write(&marks, format!("id: {id}\n")).unwrap();
    let error = tally(&path, &marks).unwrap_err().to_string();
    assert!(error.contains("Regenerate only the blind key"), "{error}");
}
