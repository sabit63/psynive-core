use super::{SEED, create, home_of};
use psynive_core::{BeliefScope, Cancel, Home, MemorySource, Persona, Psynive};
use serde_json::{Value, json};
use std::{fs, path::Path};
use tempfile::tempdir;

fn invoke(dir: &Path, args: &[&str], line: Option<&str>) -> crate::Result<String> {
    let mut out = Vec::new();
    let args = args
        .iter()
        .copied()
        .chain(["--persona", "aoi", "--home", home_of(dir)])
        .map(str::to_owned);
    crate::execute_with_io(
        args,
        &mut out,
        &mut std::io::sink(),
        None,
        &Cancel::new(),
        &mut line.unwrap_or_default().as_bytes(),
        line.is_some(),
    )?;
    Ok(String::from_utf8(out)?)
}

fn run(dir: &Path, args: &[&str]) -> crate::Result<String> {
    invoke(dir, args, None)
}

#[test]
fn note_records_literal_options_and_millisecond_time() {
    let root = tempdir().unwrap();
    let dir = create(root.path());
    run(
        &dir,
        &[
            "note",
            "add",
            "--partner=--alice",
            "--text=--help",
            "--at",
            "1970-01-01T09:00:00.123+09:00",
        ],
    )
    .unwrap();
    run(
        &dir,
        &["note", "add", "--partner", "bob", "--text", "hello"],
    )
    .unwrap();
    for at in ["invalid", "1960-01-01T00:00:00Z"] {
        let error = run(
            &dir,
            &["note", "add", "--partner", "bob", "--text", "x", "--at", at],
        )
        .unwrap_err();
        assert!(error.to_string().contains("--at"), "{error}");
    }
    for args in [
        vec![
            "note",
            "add",
            "--partner",
            "bob",
            "--text",
            " ",
            "--at",
            "1970-01-01T00:00:00Z",
        ],
        vec![
            "note",
            "add",
            "--partner",
            "bob",
            "--text",
            "x",
            "--at",
            "bad",
        ],
        vec!["note", "add", "--partner", "bob", "--text", "--help"],
        vec![
            "note",
            "add",
            "--partner",
            "bob",
            "--text",
            "x",
            "--text",
            "y",
        ],
        vec!["note", "add", "--partner", "BAD", "--text", "hello"],
    ] {
        assert!(run(&dir, &args).is_err(), "{args:?}");
    }
    let sdk = Psynive::open(&dir).unwrap();
    let notes = sdk.list_notes("--alice", &Cancel::new()).unwrap();
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0].text, "--help");
    assert_eq!(notes[0].occurred_at, 123);
    let notes = sdk.list_notes("bob", &Cancel::new()).unwrap();
    assert_eq!(notes.len(), 1);
    assert!(notes[0].occurred_at > 0);
}

fn message() -> Value {
    json!({"partner_id":"alice","session_id":"one","role":"partner",
        "text":"question","occurred_at":"1970-01-01T09:00:00.001+09:00"})
}

fn import(dir: &Path, data: &str) -> crate::Result<String> {
    let file = dir.join("conversations.json");
    fs::write(&file, data)?;
    run(
        dir,
        &["conversation", "import", "--file", file.to_str().unwrap()],
    )
}

#[test]
fn import_preserves_sessions_roles_and_retry_keys() {
    let root = tempdir().unwrap();
    let dir = create(root.path());
    let mut reply = message();
    reply["role"] = json!("persona");
    reply["occurred_at"] = json!("1970-01-01T00:00:00.002Z");
    reply["text"] = json!("answer");
    reply["dedupe_key"] = json!("custom");
    let mut other = message();
    other["session_id"] = json!("two");
    let mut bob = message();
    bob["partner_id"] = json!("bob");
    bob["dedupe_key"] = json!("custom");
    let data = json!([message(), reply, other, bob]).to_string();
    import(&dir, &data).unwrap();
    import(&dir, &data).unwrap();
    import(&dir, &json!([reply]).to_string()).unwrap();
    let sdk = Psynive::open(&dir).unwrap();
    let traces = sdk.list_traces("alice").unwrap();
    assert_eq!(traces.len(), 2);
    assert_eq!(traces[0].session_id, "one");
    assert_eq!(traces[0].occurred_at, 1);
    assert_eq!(traces[1].session_id, "two");
    assert_eq!(sdk.list_traces("bob").unwrap().len(), 1);
    let items = sdk
        .memory_context("alice", traces[0].input_id, 10, 10, &Cancel::new())
        .unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].source, MemorySource::Utterance);
    assert_eq!(items[1].source, MemorySource::Reply);
    assert_eq!(items[1].text, "answer");
    assert_eq!(items[1].occurred_at, Some(2));
}

#[test]
fn validation_rejects_seed_name_and_bad_later_rows_before_writing() {
    let root = tempdir().unwrap();
    let home = Home::resolve(Some(root.path())).unwrap();
    let mut seed = crate::create::read_seed(SEED).unwrap();
    seed.name = "blue".into();
    let persona = Persona::create(&home, "aoi", &seed, &[], None, &Cancel::new()).unwrap();
    let dir = persona.dir();
    assert!(
        run(
            dir,
            &["note", "add", "--partner", "blue", "--text", "hello"]
        )
        .is_err()
    );
    for (key, value) in [
        ("partner_id", json!("blue")),
        ("partner_id", json!("A")),
        ("session_id", json!("")),
        ("session_id", json!("bad id")),
        ("text", json!("")),
        ("text", json!("x\0y")),
        ("role", json!("assistant")),
        ("role", json!({"persona":null})),
        ("occurred_at", json!("yesterday")),
        ("occurred_at", json!("1960-01-01T00:00:00Z")),
        ("dedupe_key", Value::Null),
        ("extra", json!(true)),
    ] {
        let mut bad = message();
        bad[key] = value;
        let data = json!([message(), bad]).to_string();
        assert!(import(dir, &data).is_err(), "{data}");
    }
    let mut first = message();
    first["dedupe_key"] = json!("shared");
    let mut second = first.clone();
    second["role"] = json!("persona");
    let mut collision = second.clone();
    collision["dedupe_key"] = json!(
        [
            "conversation",
            "0",
            "alice",
            "one",
            "partner",
            "1",
            "question"
        ]
        .join("\0")
    );
    for bad in [
        json!([message(), collision]).to_string(),
        message().to_string(),
        json!([first, second]).to_string(),
        format!(
            r#"[{},["alice","one","partner","text","1970-01-01T00:00:00Z","key"]]"#,
            message()
        ),
        format!(
            r#"[{},{{"text":"dup",{}]"#,
            message(),
            &message().to_string()[1..]
        ),
        format!("[{}] null", message()),
    ] {
        assert!(import(dir, &bad).is_err(), "{bad}");
    }
    assert!(
        Psynive::open(dir)
            .unwrap()
            .list_partners(&Cancel::new())
            .unwrap()
            .is_empty()
    );
}

#[test]
fn background_listing_pages_filters_and_confirms_only_the_selected_background() {
    let root = tempdir().unwrap();
    let dir = create(root.path());
    let c = Cancel::new();
    let global = Psynive::open(&dir)
        .unwrap()
        .record_background(&BeliefScope::Global, "shared", None, None, &c)
        .unwrap()
        .to_string();
    let list = || run(&dir, &["background", "ls"]).unwrap();
    assert!(list().contains(&format!("{global} scope=global occurred_at=none shared")));
    let sdk = Psynive::open(&dir).unwrap();
    let note = sdk
        .record_note("bob", "private", 1, None, &c)
        .unwrap()
        .to_string();
    let alice = BeliefScope::Partner("--alice".into());
    let id = sdk
        .record_background(
            &alice,
            &format!("{}\nx", "界".repeat(79)),
            Some(123),
            None,
            &c,
        )
        .unwrap()
        .to_string();
    for n in 0..22 {
        sdk.record_background(&alice, &format!("item {n}"), Some(200 + n), None, &c)
            .unwrap();
    }
    sdk.record_background(
        &BeliefScope::Partner("bob".into()),
        "bob only",
        None,
        None,
        &c,
    )
    .unwrap();
    drop(sdk);
    let all = list();
    assert_eq!(all.lines().count(), 25);
    assert_eq!(all.matches("scope=global").count(), 1);
    assert!(!all.contains("private"));
    let filtered = run(&dir, &["background", "ls", "--partner=--alice"]).unwrap();
    assert_eq!(filtered.lines().count(), 24);
    assert!(!filtered.contains("bob only"));
    assert!(filtered.contains(&format!(
        "{id} scope=partner:--alice occurred_at=1970-01-01T00:00:00.123Z {}\\n…",
        "界".repeat(79)
    )));
    let delete = ["background", "delete", "--id", &id];
    for flags in [
        vec![],
        vec!["--confirm", &global],
        vec!["--dry-run", "--dry-run"],
    ] {
        assert!(run(&dir, &[&delete[..], &flags].concat()).is_err());
    }
    assert!(
        run(
            &dir,
            &["background", "delete", "--id", &note, "--confirm", &note]
        )
        .is_err()
    );
    let preview = run(
        &dir,
        &[
            "background",
            "delete",
            "--id",
            &id,
            "--dry-run",
            "--confirm",
            &id,
        ],
    )
    .unwrap();
    assert!(
        preview.contains("Dry run") && preview.contains(&id) && preview.contains("partner:--alice")
    );
    assert!(invoke(&dir, &delete, Some(&format!("{id} \n"))).is_err());
    assert_eq!(list(), all);
    let prompt = invoke(&dir, &delete, Some(&format!("{id}\r\n"))).unwrap();
    assert!(prompt.contains(&format!("Type {id}")));
    assert!(!list().contains(&id));
    let confirmed = [
        "background",
        "delete",
        "--id",
        &global,
        "--confirm",
        &global,
    ];
    run(&dir, &confirmed).unwrap();
    assert!(run(&dir, &confirmed).is_err());
    assert_eq!(list().lines().count(), 23);
    assert_eq!(
        Psynive::open(&dir)
            .unwrap()
            .list_notes("bob", &c)
            .unwrap()
            .len(),
        1
    );
}

fn models() -> Value {
    let generator = json!({"enabled":true, "provider":"openai", "api_key_env":"TEST_KEY",
        "model":"test", "timeout_secs":30, "input_limit_bytes":1_000_000});
    json!({
        "reflection":generator, "consolidation":generator,
        "vector":{"enabled":true, "url":"https://example.test", "model":"embedding",
            "dimensions":32,"max_chars":100, "materials":{"conversation":false,"background":true}},
        "knowledge":{"enabled":true,"model":"test"}
    })
}

fn set(dir: &Path, source: &str) -> crate::Result<String> {
    let file = dir.join("candidate.json");
    fs::write(&file, source)?;
    run(dir, &["models", "set", "--file", file.to_str().unwrap()])
}

#[test]
fn models_round_trip_and_toggle_only_selected_section() {
    let root = tempdir().unwrap();
    let dir = create(root.path());
    let path = dir.join("models.json");
    let show = || run(&dir, &["models", "show"]).unwrap();
    assert!(show().contains("not configured"));
    assert!(run(&dir, &["models", "enable", "vector"]).is_err());
    assert!(!path.exists());
    run(&dir, &["models", "disable", "worker"]).unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&show()).unwrap(),
        json!({"worker":{"enabled":false}})
    );
    for section in [
        "reflection",
        "consolidation",
        "knowledge",
        "vector",
        "bogus",
    ] {
        assert!(run(&dir, &["models", "enable", section]).is_err());
    }
    let mut expected = models();
    let source = format!("{expected}\n");
    set(&dir, &source).unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), source);
    let old_file = fs::File::open(&path).unwrap();
    for section in [
        "worker",
        "reflection",
        "consolidation",
        "knowledge",
        "vector",
    ] {
        for (action, enabled) in [("disable", false), ("enable", true)] {
            run(&dir, &["models", action, section]).unwrap();
            expected[section]["enabled"] = json!(enabled);
            assert_eq!(serde_json::from_str::<Value>(&show()).unwrap(), expected);
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let metadata = fs::metadata(&path).unwrap();
        assert_ne!(old_file.metadata().unwrap().ino(), metadata.ino());
        assert_eq!(metadata.mode() & 0o777, 0o600);
    }
    drop(old_file);
}

#[test]
fn invalid_models_never_overwrite_the_installed_file() {
    let root = tempdir().unwrap();
    let dir = create(root.path());
    let path = dir.join("models.json");
    set(&dir, "{}").unwrap();
    for invalid in [
        "[]",
        "{}{}",
        r#"{"relfection":{"enabled":false}}"#,
        r#"{"worker":{"max_calls_24h":0}}"#,
        r#"{"reflection":null,"reflection":null}"#,
        r#"{"extra":[{"x":true,"x":false}]}"#,
        r#"{"reflection":{"enabled":true}}"#,
        r#"{"consolidation":[]}"#,
        r#"{"knowledge":{"enabled":true,"model":123}}"#,
        r#"{"vector":{"enabled":true,"materials":[]}}"#,
        r#"{"worker":[]}"#,
        r#"{"worker":{"enabled":"yes"}}"#,
    ] {
        assert!(set(&dir, invalid).is_err(), "{invalid}");
        assert_eq!(fs::read_to_string(&path).unwrap(), "{}");
    }
    let duplicate = r#"{"worker":{"enabled":false,"enabled":true}}"#;
    fs::write(&path, duplicate).unwrap();
    for args in [vec!["models", "enable", "worker"], vec!["models", "show"]] {
        assert!(run(&dir, &args).is_err());
    }
    assert_eq!(fs::read_to_string(&path).unwrap(), duplicate);
}

#[test]
fn models_enforce_each_seed_limit_on_install_and_enable() {
    let root = tempdir().unwrap();
    let dir = create(root.path());
    let path = dir.join("models.json");
    let fit = Psynive::seed_fit(&crate::create::read_seed(SEED).unwrap()).unwrap();
    for (section, bytes) in [
        ("reflection", fit.reflection_bytes),
        ("consolidation", fit.consolidation_bytes),
    ] {
        let mut value = models();
        value[section]["input_limit_bytes"] = json!(bytes);
        let installed = value.to_string();
        set(&dir, &installed).unwrap();
        value[section]["input_limit_bytes"] = json!(bytes - 1);
        let error = set(&dir, &value.to_string()).unwrap_err().to_string();
        assert!(
            error.contains(section) && error.contains("input_limit_bytes"),
            "{error}"
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), installed);
        value[section]["enabled"] = json!(false);
        let disabled = value.to_string();
        set(&dir, &disabled).unwrap();
        let error = run(&dir, &["models", "enable", section])
            .unwrap_err()
            .to_string();
        assert!(error.contains("input_limit_bytes"), "{error}");
        assert_eq!(fs::read_to_string(&path).unwrap(), disabled);
    }
}

#[test]
fn toggles_validate_only_the_section_being_enabled() {
    let root = tempdir().unwrap();
    let dir = create(root.path());
    let path = dir.join("models.json");
    let mut config = models();
    config["reflection"] = json!({"enabled": true,"provider":0});
    config["vector"] = json!({"enabled": true,"materials":[]});
    config["consolidation"]["enabled"] = json!(false);
    fs::write(&path, config.to_string()).unwrap();
    run(&dir, &["models", "enable", "consolidation"]).unwrap();
    config["consolidation"]["enabled"] = json!(true);
    for section in ["reflection", "vector"] {
        run(&dir, &["models", "disable", section]).unwrap();
        config[section]["enabled"] = json!(false);
        assert!(run(&dir, &["models", "enable", section]).is_err());
        assert_eq!(
            serde_json::from_slice::<Value>(&fs::read(&path).unwrap()).unwrap(),
            config
        );
    }
    for (section, invalid) in [
        ("worker", r#"{"worker":null}"#),
        ("vector", r#"{"vector":[]}"#),
        ("vector", r#"{"vector":{},"other":{"a":1,"a":2}}"#),
        ("vector", "{"),
    ] {
        fs::write(&path, invalid).unwrap();
        assert!(run(&dir, &["models", "disable", section]).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), invalid);
    }
}

#[test]
fn model_writes_leave_stale_temp_files_alone() {
    let root = tempdir().unwrap();
    let dir = create(root.path());
    let pid = std::process::id();
    for name in [
        format!(".models.json.{pid}.tmp"),
        format!(".models.json.{pid}.0.tmp"),
    ] {
        fs::write(dir.join(name), "stale").unwrap();
    }
    set(&dir, r#"{"worker":{"max_calls_24h":10}}"#).unwrap();
    run(&dir, &["models", "enable", "worker"]).unwrap();
    assert_eq!(
        fs::read_to_string(dir.join(format!(".models.json.{pid}.0.tmp"))).unwrap(),
        "stale"
    );
}

#[cfg(unix)]
#[test]
fn model_writes_reject_symlinks_including_dangling_links() {
    let root = tempdir().unwrap();
    let dir = create(root.path());
    let path = dir.join("models.json");
    let target = root.path().join("other.json");
    std::os::unix::fs::symlink(&target, &path).unwrap();
    for existing in [false, true] {
        if existing {
            fs::write(&target, "{}").unwrap();
        }
        assert!(set(&dir, "{}").is_err());
        assert!(run(&dir, &["models", "enable", "worker"]).is_err());
        assert_eq!(fs::read_link(&path).unwrap(), target);
        assert_eq!(target.exists(), existing);
    }
    assert_eq!(fs::read_to_string(target).unwrap(), "{}");
}
