use super::*;
use serde_json::{Value, json};
use std::fs;

#[test]
fn all_scripts_load_with_or_without_judges() {
    for entry in fs::read_dir("scripts").unwrap() {
        let path = entry.unwrap().path();
        if path.ends_with("seed.json") || path.extension().is_none_or(|ext| ext != "json") {
            continue;
        }
        let data: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let judges = data.get("judge").cloned().unwrap_or(json!([]));
        let script: Script =
            serde_json::from_value(data).unwrap_or_else(|err| panic!("{}: {err}", path.display()));
        assert_eq!(json!(script.judge), judges);
    }
}

#[test]
fn invalid_judges_fail_when_reading_script() {
    let judge = json!({
        "id": "tone-1", "question": "口調は？",
        "options": [{"mark": "A", "text": "丁寧"}, {"mark": "B", "text": "くだけた"}]
    });
    let mut script = json!({
        "name": "test", "about": "", "partner_id": "alice", "sessions": [],
        "probe": {"id": "s1", "day": 1, "hour": 12, "partner": "こんにちは"},
        "judge": [judge, judge]
    });
    assert!(serde_json::from_value::<Script>(script.clone()).is_err());
    script["judge"][1]["id"] = json!("tone-2");
    serde_json::from_value::<Script>(script.clone()).unwrap();
    for (path, value) in [
        ("/id", json!("")),
        ("/id", json!("Tone")),
        ("/id", json!("tone_1")),
        ("/question", json!("")),
        ("/options", json!([judge["options"][0]])),
        ("/options/1/mark", json!("A")),
        ("/options/1/mark", json!("")),
        ("/options/1/mark", json!("A　B")),
        ("/options/1/text", json!("")),
    ] {
        let mut invalid = script.clone();
        *invalid["judge"][0].pointer_mut(path).unwrap() = value;
        assert!(serde_json::from_value::<Script>(invalid).is_err(), "{path}");
    }
}

#[test]
fn direction_actions() {
    for (value, expected) in [
        (json!("clear"), DirectionAction::Clear),
        (json!("reset"), DirectionAction::Reset),
        (json!({"set":"Learn"}), DirectionAction::Set("Learn".into())),
    ] {
        assert_eq!(
            serde_json::from_value::<DirectionAction>(value).unwrap(),
            expected
        );
    }
    for value in [
        json!({"set":""}),
        json!({"set":"  "}),
        json!({"set":"a\0b"}),
        json!({"set":"学".repeat(2001)}),
        json!("unknown"),
    ] {
        assert!(serde_json::from_value::<DirectionAction>(value).is_err());
    }
}

#[test]
fn unknown_fields_including_untagged_branches_are_rejected() {
    let mut script = json!({
        "name":"test","about":"","partner_id":"alice",
        "sessions":[{"id":"s","day":1,"hour":2,"turns":[{"partner":"p","persona":"a"}]}],
        "probe":{"id":"probe","day":2,"hour":2,"partner":"p"},
        "forget":[{"session":"s","turn":1,"speaker":"both"}],
        "judge":[{"id":"tone","question":"?","options":[{"mark":"a","text":"A"},{"mark":"b","text":"B"}]}]
    });
    serde_json::from_value::<Script>(script.clone()).unwrap();
    for field in [
        "",
        "/sessions/0",
        "/sessions/0/turns/0",
        "/probe",
        "/forget/0",
        "/judge/0",
        "/judge/0/options/0",
    ] {
        let mut invalid = script.clone();
        invalid.pointer_mut(field).unwrap()["unexpected"] = json!(true);
        assert!(
            serde_json::from_value::<Script>(invalid).is_err(),
            "{field}"
        );
    }
    let branch = json!({"after":{"session":"s","turn":1},"question":"?",
        "options":[{"mark":"a","text":"A","partner":"p"}]});
    serde_json::from_value::<Partner>(branch.clone()).unwrap();
    for field in ["", "/after", "/options/0"] {
        script = branch.clone();
        script.pointer_mut(field).unwrap()["unexpected"] = json!(true);
        assert!(
            serde_json::from_value::<Partner>(script.clone()).is_err(),
            "{field}"
        );
    }
}
