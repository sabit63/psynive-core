//! Exercises the operations binary through subprocesses on Unix.

#![cfg(unix)]

use std::{ffi::OsStr, os::unix::ffi::OsStrExt, process::Command};

const CLI: &str = env!("CARGO_BIN_EXE_psynive-ops");

#[test]
fn non_utf8_arguments_fail_cleanly() {
    let output = Command::new(CLI)
        .args(["ls", "--home"])
        .arg(OsStr::from_bytes(b"bad\xff"))
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stderr, b"Command arguments must be valid UTF-8.\n");
}

#[test]
fn non_utf8_home_never_produces_a_lossy_apply_command() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join(OsStr::from_bytes(b"bad\xff"));
    let output = Command::new(CLI)
        .env("PSYNIVE_HOME", &home)
        .args(["admin", "preview", "--persona", "aoi", "delete-belief", "1"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(error.contains("UTF-8"), "{error}");
    assert!(!error.contains("admin apply") && !error.contains('\u{fffd}'));

    let missing = Command::new(CLI)
        .env("PSYNIVE_HOME", &home)
        .args(["inspect", "calls", "--persona", "missing"])
        .output()
        .unwrap();
    assert_eq!(missing.status.code(), Some(1));
    let error = String::from_utf8(missing.stderr).unwrap();
    assert!(error.contains("No persona 'missing' in "), "{error}");
    assert!(!error.contains("psynive-ops ls") && !error.contains('\u{fffd}'));
}

#[test]
fn closed_stderr_does_not_turn_usage_errors_into_panics() {
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let status = Command::new(CLI)
        .arg("unknown")
        .stderr(writer)
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(1));
}

#[test]
fn destructive_commands_require_explicit_confirmation_on_pipes() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("personas/aoi");
    std::fs::create_dir_all(&dir).unwrap();
    for action in ["delete", "reset"] {
        let invoke = |args: &[&str]| {
            Command::new(CLI)
                .env("PSYNIVE_HOME", root.path())
                .args([action, "--persona", "aoi"])
                .args(args)
                .output()
                .unwrap()
        };
        let preview = invoke(&["--dry-run"]);
        assert!(preview.status.success());
        assert!(
            String::from_utf8(preview.stdout)
                .unwrap()
                .contains("missing persona.db")
        );
        let missing = invoke(&[]);
        assert_eq!(missing.status.code(), Some(1));
        assert_eq!(
            missing.stderr,
            b"Confirmation required. Run it in a terminal or pass --confirm <persona_id>.\n"
        );
        let mismatch = invoke(&["--confirm", "wrong"]);
        assert_eq!(mismatch.status.code(), Some(1));
        assert_eq!(
            mismatch.stderr,
            b"The --confirm value does not match the persona ID.\n"
        );
        assert_eq!(dir.read_dir().unwrap().count(), 0);
    }
}

#[test]
fn rejected_input_is_visible_while_pending_and_probe_history_survives_clear() {
    use psynive_core::{
        ApiError, ApiErrorKind, Cancel, Home, Persona, ReflectionGenerator, ReflectionReply,
        ReflectionRequest, UtteranceInput,
    };
    struct Reject;
    impl ReflectionGenerator for Reject {
        fn model_id(&self) -> &str {
            "model"
        }
        fn input_limit_bytes(&self) -> u32 {
            64000
        }
        fn generate(
            &self,
            request: &ReflectionRequest,
            _: &Cancel,
        ) -> Result<ReflectionReply, ApiError> {
            if request.input != "psynive" {
                return Err(ApiError::new(ApiErrorKind::HttpStatus(413)));
            }
            Ok(ReflectionReply {
                text: "discard".into(),
                usage: Default::default(),
                stop_reason: None,
            })
        }
    }
    let root = tempfile::tempdir().unwrap();
    let home = Home::resolve(Some(root.path())).unwrap();
    let seed =
        serde_json::from_str(include_str!("../../psynive-verify/scripts/seed.json")).unwrap();
    let c = Cancel::new();
    let models = br#"{"reflection":{"enabled":true,"provider":"openai","model":"new-model","api_key_env":"TEST_KEY","base_url":"http://127.0.0.1:0","timeout_secs":1,"input_limit_bytes":128000}}"#;
    let persona = Persona::create(&home, "aoi", &seed, &[], Some(models), &c).unwrap();
    persona
        .operate(|sdk| {
            sdk.record_utterance(
                &UtteranceInput {
                    partner_id: "alice".into(),
                    session_id: "one".into(),
                    text: "Hello".into(),
                    occurred_at: 1,
                    dedupe_key: None,
                },
                &c,
            )?;
            sdk.run_reflection_step(&Reject, &c)?;
            Ok(())
        })
        .unwrap();
    let invoke = |args: &[&str], code| {
        let output = Command::new(CLI)
            .env("PSYNIVE_HOME", root.path())
            .env("TEST_KEY", "dummy")
            .args(args)
            .args(["--persona", "aoi"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(code), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    let status = invoke(&["reflection", "status"], 0);
    assert!(status.contains(
        "partner_id=alice session_id=one HTTP 413 model=model input_limit_bytes=64000 marked_at="
    ));
    for args in [
        vec!["learn", "reflection"],
        vec!["learn", "reflection", "--retry-api", "1"],
    ] {
        let idle = invoke(&args, 0);
        assert!(idle.contains("idle") && idle.contains("Unreviewed traces: 1"));
    }
    assert!(invoke(&["reflection", "clear", "--partner", "alice"], 0).contains("Cleared"));
    assert!(!invoke(&["reflection", "status"], 0).contains("HTTP 413"));
    let calls = invoke(&["inspect", "calls"], 0);
    assert!(calls.contains("outcome=rejected probe_of=1 original_status=413"));
    assert!(calls.contains("model=model calls=2"));
    assert!(invoke(&["learn", "reflection", "--max-calls-24h", "2"], 0).contains("limit 2"));
    // No listener can be reached on port zero.
    assert!(
        invoke(
            &[
                "learn",
                "reflection",
                "--retry-api",
                "1",
                "--max-calls-24h",
                "3"
            ],
            1
        )
        .contains("failed")
    );
}

#[test]
fn models_show_never_expands_api_key_env() {
    let root = tempfile::tempdir().unwrap();
    let seed = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../psynive-verify/scripts/seed.json"
    );
    let models = root.path().join("candidate.json");
    let source = serde_json::json!({"knowledge":{"enabled":true,"model":"test","api_key_env":"OPS_TEST_KEY"}});
    std::fs::write(&models, source.to_string()).unwrap();
    let invoke = |args: &[&str]| {
        let output = Command::new(CLI)
            .env("PSYNIVE_HOME", root.path())
            .env("OPS_TEST_KEY", "secret-value")
            .args(args)
            .args(["--persona", "aoi"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert!(output.stderr.is_empty());
        let text = String::from_utf8(output.stdout).unwrap();
        assert!(!text.contains("secret-value"));
        text
    };
    invoke(&["create", "--seed", seed]);
    invoke(&["models", "set", "--file", models.to_str().unwrap()]);
    let shown = invoke(&["models", "show"]);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&shown).unwrap(),
        source
    );
}

#[test]
fn grouped_help_topics_and_version_are_stdout_only() {
    let invoke = |args: &[&str]| {
        let output = Command::new(CLI).args(args).output().unwrap();
        assert!(output.status.success(), "{output:?}");
        assert!(output.stderr.is_empty());
        String::from_utf8(output.stdout).unwrap()
    };
    let root = invoke(&["--help"]);
    assert_eq!(invoke(&["-h"]), root);
    assert_eq!(invoke(&["help"]), root);
    let mut rest = root.as_str();
    for label in [
        "Setup:",
        "ls ",
        "create ",
        "delete ",
        "reset ",
        "Data & models:",
        "background ",
        "note ",
        "conversation ",
        "models ",
        "Learning:",
        "learn ",
        "reflection ",
        "Inspection & maintenance:",
        "inspect ",
        "admin ",
        "finish-forgetting ",
        "help ",
    ] {
        rest = rest
            .split_once(label)
            .unwrap_or_else(|| panic!("{label} missing from {rest}"))
            .1;
    }
    assert!(invoke(&["help", "delete"]).contains("--confirm"));
    assert!(invoke(&["help", "inspect"]).contains("Show beliefs, state version and event count"));
    let learn = invoke(&["help", "learn"])
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        learn.contains("24 hours for reflection, consolidation or run"),
        "{learn}"
    );
    assert!(!invoke(&["help", "models"]).contains("worker"));
    for action in ["enable", "disable"] {
        let topic = invoke(&["help", "models", action]);
        for section in ["reflection", "consolidation", "vector", "knowledge"] {
            assert!(topic.contains(section), "{topic}");
        }
        assert!(!topic.contains("worker"), "{topic}");
    }
    let topic = invoke(&["help", "models", "set"]);
    assert!(topic.contains("--dry-run") && topic.contains("--json"));
    assert_eq!(topic, invoke(&["models", "set", "--help"]));
    assert!(invoke(&["admin", "apply", "-h"]).contains("--version <N@UUID>"));
    for flag in ["--version", "-V"] {
        assert_eq!(
            invoke(&[flag]),
            concat!("psynive-ops ", env!("CARGO_PKG_VERSION"), "\n")
        );
    }
    let bad = Command::new(CLI)
        .args(["help", "unknown"])
        .output()
        .unwrap();
    assert_eq!(bad.status.code(), Some(1));
    assert!(bad.stdout.is_empty());
}

#[test]
fn json_model_plans_validate_without_writing_or_resolving_keys() {
    use serde_json::{Value, json};
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("personas/aoi/models.json");
    let file = root.path().join("settings.json");
    let seed = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../psynive-verify/scripts/seed.json"
    );
    let invoke = |args: &[&str]| {
        let output = Command::new(CLI)
            .env("PSYNIVE_HOME", root.path())
            .env("OPS_TEST_KEY", "secret-value")
            .args(args)
            .args(["--persona", "aoi"])
            .output()
            .unwrap();
        for stream in [&output.stdout, &output.stderr] {
            assert!(!String::from_utf8_lossy(stream).contains("secret-value"));
        }
        output
    };
    let models = |args: &[&str]| -> Value {
        let output = invoke(&[&["models"][..], args, &["--json"]].concat());
        assert!(output.status.success(), "{output:?}");
        assert!(output.stderr.is_empty());
        serde_json::from_slice(&output.stdout).unwrap()
    };
    assert!(invoke(&["create", "--seed", seed]).status.success());
    assert_eq!(models(&["show"]), Value::Null);
    let set = ["set", "--file", file.to_str().unwrap()];
    let source = json!({"knowledge":{"enabled":true,"model":"test","api_key_env":"OPS_TEST_KEY"}});
    std::fs::write(&file, source.to_string()).unwrap();
    let plan = models(&[&set[..], &["--dry-run"]].concat());
    assert_eq!(plan["dry_run"], true);
    assert_eq!(plan["file"], file.to_str().unwrap());
    assert!(!path.exists());
    assert_eq!(models(&set)["dry_run"], false);
    assert_eq!(models(&["show"]), source);
    for (action, enabled) in [("disable", false), ("enable", true)] {
        let before = std::fs::read(&path).unwrap();
        let plan = models(&[action, "knowledge", "--dry-run"]);
        assert_eq!(plan["section"], "knowledge");
        assert_eq!(plan["enabled"], enabled);
        assert_eq!(plan["dry_run"], true);
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert_eq!(models(&[action, "knowledge"])["dry_run"], false);
        assert_eq!(models(&["show"])["knowledge"]["enabled"], enabled);
    }
    for invalid_settings in [
        r#"{"worker":{"enabled":true}}"#,
        r#"{"knowledge":{"model":"test","enabled":"secret-value"}}"#,
        r#"{"reflection":{"input_limit_bytes":"secret-value"}}"#,
        r#"{"vector":{"dimensions":"secret-value"}}"#,
    ] {
        std::fs::write(&file, invalid_settings).unwrap();
        let invalid = invoke(&[
            "models",
            "set",
            "--file",
            file.to_str().unwrap(),
            "--dry-run",
            "--json",
        ]);
        assert_eq!(invalid.status.code(), Some(1));
        assert!(invalid.stdout.is_empty());
    }
    assert_eq!(models(&["show"]), source);
    std::fs::write(&path, r#"{"knowledge":{"api_key":"secret-value"}}"#).unwrap();
    assert_eq!(models(&["show"])["knowledge"]["api_key"], "[redacted]");
}

#[test]
fn argument_errors_only_name_known_commands_and_options() {
    let home = tempfile::tempdir().unwrap();
    for (args, reason, help) in [
        (
            &["delete", "--dry-run"][..],
            "Missing required option: --persona.",
            "help delete",
        ),
        (
            &["create", "--persona", "new"],
            "either --seed or --from",
            "help create",
        ),
        (
            &[
                "create",
                "--persona",
                "new",
                "--seed",
                "private-value",
                "--from",
                "old",
            ],
            "--from cannot be combined with --seed",
            "help create",
        ),
        (
            &[
                "create",
                "--persona",
                "new",
                "--from",
                "old",
                "--backgrounds",
                "private-value",
            ],
            "--from cannot be combined with --seed or --backgrounds",
            "help create",
        ),
        (
            &["models", "set", "--persona", "private-value"],
            "--file",
            "help models set",
        ),
        (
            &["models", "enable", "private-value", "--persona", "aoi"],
            "section",
            "help models enable",
        ),
        (
            &["models", "enable", "worker", "--persona", "aoi"],
            "section",
            "help models enable",
        ),
        (
            &["models", "disable", "worker", "--persona", "aoi"],
            "section",
            "help models disable",
        ),
        (
            &[
                "note",
                "add",
                "--text",
                "private-value",
                "--partner",
                "alice",
            ],
            "--persona",
            "help note add",
        ),
        (
            &["delete", "--persona", "private-value", "--persona", "aoi"],
            "--persona",
            "help delete",
        ),
        (
            &["reset", "--persona", "--private-value"],
            "--persona",
            "help reset",
        ),
        (&["ls", "--private-value"], "Unexpected argument", "help ls"),
        (
            &["help", "models", "private-value"],
            "Unknown command",
            "help models",
        ),
    ] {
        let output = Command::new(CLI)
            .env("PSYNIVE_HOME", home.path())
            .args(args)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1));
        assert!(output.stdout.is_empty());
        let message = String::from_utf8(output.stderr).unwrap();
        assert!(!message.contains("private-value"), "{message}");
        assert!(message.contains(reason), "{args:?}: {message}");
        assert!(
            message.contains(&format!("Run psynive-ops {help}.")),
            "{message}"
        );
    }
}

#[test]
fn model_errors_never_echo_rejected_keys_or_values_in_create_or_learn() {
    let root = tempfile::tempdir().unwrap();
    let seed = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../psynive-verify/scripts/seed.json"
    );
    let models = root.path().join("candidate.json");
    let invoke = |args: &[&str]| {
        let output = Command::new(CLI)
            .env("PSYNIVE_HOME", root.path())
            .args(args)
            .args(["--persona", "aoi"])
            .output()
            .unwrap();
        for stream in [&output.stdout, &output.stderr] {
            assert!(!String::from_utf8_lossy(stream).contains("sk-secret"));
        }
        output
    };
    let invalid = [
        r#"{"sk-secret":1,"sk-secret":2}"#,
        r#"{"reflection":{"enabled":true,"provider":"sk-secret"}}"#,
        r#"{"reflection":{"enabled":"sk-secret"}}"#,
    ];
    for config in invalid {
        std::fs::write(&models, config).unwrap();
        let output = invoke(&[
            "create",
            "--seed",
            seed,
            "--models",
            models.to_str().unwrap(),
        ]);
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("models.json"));
    }
    assert!(invoke(&["create", "--seed", seed]).status.success());
    for config in invalid {
        std::fs::write(root.path().join("personas/aoi/models.json"), config).unwrap();
        for stage in ["reflection", "run"] {
            let output = invoke(&["learn", stage]);
            assert!(!output.status.success());
            assert!(String::from_utf8_lossy(&output.stderr).contains("models.json"));
        }
    }
}

#[test]
fn learning_direction_commands_report_state_and_text_free_history() {
    use serde_json::{Value, json};
    let root = tempfile::tempdir().unwrap();
    let seed = root.path().join("seed.json");
    std::fs::write(
        &seed,
        json!({
            "name":"Aoi", "profile":"Listen", "beliefs":[], "learning_direction":"Initial",
        })
        .to_string(),
    )
    .unwrap();
    let invoke = |args: &[&str], code| {
        let output = Command::new(CLI)
            .args(args)
            .args(["--persona", "aoi", "--home"])
            .arg(root.path())
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(code), "{output:?}");
        if code == 0 {
            String::from_utf8(output.stdout).unwrap()
        } else {
            assert!(output.stdout.is_empty());
            String::from_utf8(output.stderr).unwrap()
        }
    };
    invoke(&["create", "--seed", seed.to_str().unwrap()], 0);
    let state = || {
        serde_json::from_str::<Value>(&invoke(&["inspect", "state", "--partner", "alice"], 0))
            .unwrap()
    };
    assert_eq!(
        state()["learning_direction"],
        json!({
            "statement":"Initial", "source":"seed", "revision":0, "updated_at": null,
        })
    );
    let text = "Private\nLine two";
    let show =
        || serde_json::from_str::<Value>(&invoke(&["admin", "direction", "show"], 0)).unwrap();
    assert_eq!(
        show(),
        json!({"state_version":0, "learning_direction":state()["learning_direction"]})
    );
    let set = ["admin", "direction", "set", text, "--version", "0"];
    assert!(invoke(&set, 0).contains("Revision: 1."));
    let snapshot = state();
    assert_eq!(snapshot["state_version"], 1);
    assert_eq!(
        show(),
        json!({"state_version":1, "learning_direction":snapshot["learning_direction"]})
    );
    for args in [
        &set[..],
        &["admin", "direction", "clear", "--version", "0"],
        &["admin", "direction", "reset", "--version", "0"],
    ] {
        let message = invoke(args, 1);
        assert!(
            message.contains("Requested version: 0. Current version: 1."),
            "{message}"
        );
        assert!(!message.contains(text));
    }
    assert_eq!(state(), snapshot);
    assert_eq!(snapshot["event_count"], 0);
    assert_eq!(snapshot["learning_direction"]["source"], "override");
    assert_eq!(snapshot["learning_direction"]["statement"], text);
    assert!(snapshot["learning_direction"]["updated_at"].is_i64());
    assert!(
        invoke(&["inspect", "context", "--partner", "alice"], 0)
            .contains("Learning direction\n  Private\n    Line two")
    );
    let file = root.path().join("direction file");
    std::fs::write(&file, format!("{text}\r\n")).unwrap();
    let path = file.to_str().unwrap();
    assert!(invoke(&["admin", "direction", "set", "--file", path], 0).contains("unchanged"));
    assert_eq!(state(), snapshot);
    for args in [
        &["admin", "direction", "set"][..],
        &["admin", "direction", "set", "Private", "--file", path],
        &["admin", "direction", "set", "  "],
        &["admin", "direction", "clear", "--version", "invalid"],
        &["admin", "direction", "set", &"学".repeat(2001)],
    ] {
        assert!(!invoke(args, 1).contains("Private"));
    }
    std::fs::write(&file, "private\0text").unwrap();
    assert!(
        invoke(&["admin", "direction", "set", "--file", path], 1)
            .contains("invalid learning_direction")
    );
    assert_eq!(state(), snapshot);
    invoke(&["admin", "direction", "clear", "--version", "1"], 0);
    let cleared = state();
    assert_eq!(cleared["learning_direction"]["statement"], Value::Null);
    assert_eq!(cleared["learning_direction"]["source"], "cleared");
    invoke(&["admin", "direction", "reset", "--version", "2"], 0);
    let reset = state();
    assert_eq!(reset["learning_direction"]["statement"], "Initial");
    assert_eq!(reset["learning_direction"]["source"], "seed");
    assert_eq!(reset["learning_direction"]["revision"], 3);
    assert_eq!(reset["state_version"], 3);
    let history = invoke(&["inspect", "history"], 0);
    assert!(!history.contains("Private") && !history.contains("Initial"));
    assert_eq!(history.lines().count(), 3);
    for (index, action) in ["set", "clear", "reset"].iter().enumerate() {
        let version = index + 1;
        let line = history.lines().nth(index).unwrap();
        assert!(line.starts_with(&format!("Version {version} ")));
        assert!(line.ends_with(&format!(" direction {action} revision={version}")));
    }
}
