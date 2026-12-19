use super::*;
use psynive_core::{Cancel, Psynive};

fn script() -> Value {
    json!({
        "name":"branch","about":"","partner_id":"alice",
        "sessions":[
            {"id":"c1","day":0,"hour":10,"turns":[
                {"partner":"どちらがいい？","persona":{"generate":true}},
                {"partner":"ありがとう","persona":"どういたしまして"}
            ]},
            {"id":"c2","day":1,"hour":10,"turns":[
                {"partner":{
                    "after":{"session":"c1","turn":1},
                    "question":"どちらを勧めたか。",
                    "options":[
                        {"mark":"A","text":"慣れた方","partner":"いつも通りだった"},
                        {"mark":"B","text":"新しい方","partner":"初めてだけどうまくいった"}
                    ]
                },"persona":"よかったです"}
            ]},
            {"id":"c3","day":2,"hour":10,"turns":[]}
        ],
        "probe":{"id":"p","day":3,"hour":10,"partner":"最後の問い"}
    })
}

#[test]
fn rejects_invalid_branches_on_load() {
    for (path, value, reason) in [
        ("/after/session", json!("c3"), "previous conversation"),
        ("/after/session", json!("c2"), "previous conversation"),
        ("/after/session", json!("unknown"), "target"),
        ("/after/turn", json!(0), "target"),
        ("/after/turn", json!(3), "target"),
        ("/after/turn", json!(2), "generate"),
        ("/question", json!(" "), "question"),
        ("/options/0/mark", json!("B"), "Duplicate"),
        ("/options/0/mark", json!(""), "mark"),
        ("/options/0/mark", json!("A B"), "mark"),
        ("/options/0/text", json!("　"), "description"),
        ("/options/0/partner", json!(" "), "message"),
        (
            "/options",
            json!([{"mark":"A","text":"説明","partner":"発言"}]),
            "At least 2",
        ),
    ] {
        let mut data = script();
        *data["sessions"][1]["turns"][0]["partner"]
            .pointer_mut(path)
            .unwrap() = value;
        let error = serde_json::from_value::<Script>(data)
            .err()
            .unwrap()
            .to_string();
        assert!(error.contains(reason), "{path}: {error}");
    }
}

fn play(root: &Path, replies: &[&str]) -> (Fake, Value) {
    let mut opts = options(root, &[]);
    let path = root.join("input.json");
    fs::write(&path, script().to_string()).unwrap();
    opts.scripts.push(path);
    let fake = Fake::new(replies);
    run(&opts, &fake, &Credentials::default()).unwrap();
    (fake, read_json(root.join("extra/branch.json")))
}

const B: &str = r#"{"mark":"B"}"#;
const UNKNOWN: &str = r#"{"mark":"X"}"#;

#[test]
fn chosen_partner_reaches_trace_reflection_and_reports() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    let (fake, record) = play(
        root,
        &["新しい方がおすすめ", EMPTY, B, EMPTY, "答え", "答え"],
    );
    assert_eq!(record["stopped"], Value::Null);
    let inputs = fake.inputs.borrow();
    assert_eq!(
        inputs[1],
        json!({
            "partner_message":"どちらがいい？","response":"新しい方がおすすめ","question":"どちらを勧めたか。",
            "options":[{"mark":"A","text":"慣れた方"},{"mark":"B","text":"新しい方"}]
        }).to_string()
    );
    assert_eq!(
        fake.schemas.borrow()[1]["properties"]["mark"]["enum"],
        json!(["A", "B"])
    );
    let chosen = "初めてだけどうまくいった";
    assert!(inputs[2].contains(chosen));
    let sdk = Psynive::open(&root.join("work/personas/branch")).unwrap();
    let trace = &sdk.list_traces("alice").unwrap()[2];
    assert_eq!(
        sdk.memory_context("alice", trace.input_id, 0, 0, &Cancel::new())
            .unwrap()[0]
            .text,
        chosen
    );
    assert!(record["turns"][0].get("branch").is_none());
    let turn = &record["turns"][2];
    assert_eq!(turn["partner"], chosen);
    let branch = &turn["branch"];
    assert_eq!(branch["after"], json!({"session":"c1","turn":1}));
    assert_eq!(branch["mark"], "B");
    assert_eq!(branch["retried"], false);
    assert_eq!(branch["attempts"][0]["reply"], B);
    assert_eq!(branch["attempts"][0]["model"], "actual-model");
    assert_eq!(branch["attempts"][0]["usage"]["input_tokens"], 10);
    let report = fs::read_to_string(root.join("branch.md")).unwrap();
    assert!(report.contains("branch B") && report.contains(chosen));
    assert!(
        fs::read_to_string(root.join("summary.md"))
            .unwrap()
            .contains("c2, turn 1, branch B")
    );
}

#[test]
fn retries_once_and_keeps_both_replies() {
    let tmp = tempdir().unwrap();
    let (_, record) = play(
        tmp.path(),
        &["新しい方", EMPTY, UNKNOWN, B, EMPTY, "答え", "答え"],
    );
    assert_eq!(record["stopped"], Value::Null);
    let branch = &record["turns"][2]["branch"];
    assert_eq!(branch["retried"], true);
    assert_eq!(branch["mark"], "B");
    assert_eq!(branch["attempts"][0]["reply"], UNKNOWN);
    assert_eq!(branch["attempts"][1]["reply"], B);
    assert!(
        fs::read_to_string(tmp.path().join("branch.md"))
            .unwrap()
            .contains("| Branch scoring | 2 | 30")
    );
}

#[test]
fn stops_before_recording_an_unresolved_branch() {
    let tmp = tempdir().unwrap();
    let (_, record) = play(tmp.path(), &["新しい方", EMPTY, "bad", UNKNOWN]);
    assert!(
        record["stopped"]
            .as_str()
            .unwrap()
            .contains("Branch scoring failed")
    );
    assert_eq!(record["turns"].as_array().unwrap().len(), 2);
    assert_eq!(record["failed_branch"]["attempts"][1]["reply"], UNKNOWN);
}

#[test]
fn rejects_arrays_even_when_they_contain_a_valid_mark() {
    let tmp = tempdir().unwrap();
    let (_, record) = play(tmp.path(), &["新しい方", EMPTY, r#"["B"]"#, "bad"]);
    assert_eq!(record["failed_branch"]["retried"], true);
    assert_eq!(record["turns"].as_array().unwrap().len(), 2);
}
