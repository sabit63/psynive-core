use super::*;
use crate::generate::Options as GenerateOptions;

fn generate(root: &Path, cases: Value, flags: &str, fake: &Fake) -> Result<()> {
    let input = root.join("cases.json");
    let out = root.join("out.json");
    fs::write(&input, serde_json::to_vec(&cases)?)?;
    let args = [
        "--cases",
        input.to_str().unwrap(),
        "--out",
        out.to_str().unwrap(),
    ];
    GenerateOptions::parse(
        args.into_iter()
            .chain(flags.split_whitespace())
            .map(str::to_owned),
    )?
    .generate(
        fake,
        &Credentials {
            key: Some("secret".into()),
            ..Credentials::default()
        },
    )
}

fn cases() -> Value {
    json!([
        {"id":"a","system":" 指示\n","messages":[{"role":"user","content":"問い"}]},
        {"id":"b","system":"別の指示","messages":[
            {"role":"user","content":"前の問い"},
            {"role":"assistant","content":"前の答え"},
            {"role":"user","content":" 続き\n"}
        ]}
    ])
}

#[test]
fn generates_answers_for_each_case_verbatim() {
    let dir = tempdir().unwrap();
    let fake = Fake::new(&["一", "二", "三", "四"]);
    let mut expected = cases();
    generate(
        dir.path(),
        expected.clone(),
        "--model requested --effort high --answers 2 --no-fallbacks",
        &fake,
    )
    .unwrap();
    assert_eq!(
        *fake.systems.borrow(),
        [" 指示\n", " 指示\n", "別の指示", "別の指示"]
    );
    assert_eq!(fake.messages.borrow().len(), 4);
    for (i, messages) in fake.messages.borrow().iter().enumerate() {
        assert_eq!(json!(messages), expected[i / 2]["messages"]);
    }
    for (i, [first, second]) in [["一", "二"], ["三", "四"]].into_iter().enumerate() {
        expected[i]["answers"] = json!([
            {"index":1,"model":"actual-model","text":first},
            {"index":2,"model":"actual-model","text":second}
        ]);
    }
    assert_eq!(
        read_json(dir.path().join("out.json")),
        json!({
            "kind":"psynive-generate","version":1,
            "settings":{"provider":"anthropic","answer_model":"requested","answer_effort":"high","answers":2,"no_fallbacks":true},
            "stopped":null,"cases":expected
        })
    );
}

#[test]
fn stops_and_saves_partial_answers() {
    let dir = tempdir().unwrap();
    let fake = Fake::new(&["first", "second", "third"]);
    fake.replies
        .borrow_mut()
        .push_back(Call::failed(psynive_core::ApiErrorKind::Timeout));
    let mut input = cases();
    input[1]["id"] = json!("secret");
    input
        .as_array_mut()
        .unwrap()
        .push(json!({"id":"c","system":"未着手","messages":[{"role":"user","content":"?"}]}));
    let err = generate(dir.path(), input, "--answers 2", &fake).unwrap_err();
    let record = read_json(dir.path().join("out.json"));
    assert_eq!(record["stopped"], err.to_string());
    assert!(err.to_string().contains("Timeout"));
    assert!(!record.to_string().contains("secret"));
    assert_eq!(record["cases"].as_array().unwrap().len(), 2);
    assert_eq!(record["cases"][0]["answers"].as_array().unwrap().len(), 2);
    assert_eq!(
        record["cases"][1]["answers"],
        json!([{"index":1,"model":"actual-model","text":"third"}])
    );
}

#[test]
fn rejects_invalid_cases_before_sending() {
    let dir = tempdir().unwrap();
    let fake = Fake::new(&[]);
    for (key, value) in [
        ("id", json!("a")),
        ("system", json!("")),
        ("messages", json!([])),
    ] {
        let mut input = cases();
        input[1][key] = value;
        assert!(generate(dir.path(), input, "", &fake).is_err());
        assert!(!dir.path().join("out.json").exists());
    }
    assert!(generate(dir.path(), json!([]), "", &fake).is_err());
    assert!(!dir.path().join("out.json").exists());
}

#[test]
fn refuses_existing_output_before_sending() {
    let dir = tempdir().unwrap();
    let out = dir.path().join("out.json");
    fs::write(&out, "existing").unwrap();
    assert!(generate(dir.path(), cases(), "", &Fake::new(&[])).is_err());
    assert_eq!(fs::read_to_string(out).unwrap(), "existing");
}

#[test]
fn uses_run_defaults_and_redacts_credentials() {
    let dir = tempdir().unwrap();
    let opts = Options::parse(
        ["run", "--seed", SEED, "--out", "out", "test.json"]
            .into_iter()
            .map(str::to_owned),
    )
    .unwrap();
    let mut input = cases();
    input[0]["system"] = json!("secret");
    input[1]["messages"][0]["content"] = json!("secret");
    generate(dir.path(), input, "", &Fake::new(&["secret", "ok"])).unwrap();
    let record = read_json(dir.path().join("out.json"));
    assert!(!record.to_string().contains("secret"));
    assert_eq!(
        record["settings"],
        json!({
            "provider":"anthropic","answer_model":opts.answer.id,"answer_effort":opts.answer.effort,
            "answers":opts.answers,"no_fallbacks":opts.no_fallbacks
        })
    );
}

#[test]
fn records_unavailable_cli_version_as_null() {
    for (provider, model) in [("codex", "chosen"), ("claude-code", "claude-haiku-5-5")] {
        let dir = tempdir().unwrap();
        let fake = Fake::new(&["a", "b"]);
        fake.replies.borrow_mut()[0].model = None;
        fake.replies.borrow_mut()[1].model = Some(model.into());
        generate(
            dir.path(),
            cases(),
            &format!("--provider {provider} --model {model}"),
            &fake,
        )
        .unwrap();
        let record = read_json(dir.path().join("out.json"));
        assert_eq!(record["settings"]["provider"], provider);
        assert_eq!(record["cases"][0]["answers"][0]["model"], model);
        assert_eq!(record["cases"][0]["answers"][0]["model_unverified"], true);
        assert!(record["stopped"].is_null());
        assert_eq!(record["settings"].get("cli_version"), Some(&Value::Null));
    }
}
