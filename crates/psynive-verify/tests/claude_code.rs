use super::*;
use serde_json::json;

fn model() -> Model {
    Model {
        id: "chosen".into(),
        effort: "low".into(),
    }
}

#[test]
fn isolates_print_mode_with_optional_schema() {
    let mut expected = vec![
        "-p",
        "--model",
        "chosen",
        "--effort",
        "low",
        "--output-format",
        "json",
        "--safe-mode",
        "--setting-sources",
        "",
        "--strict-mcp-config",
        "--no-session-persistence",
        "--disable-slash-commands",
        "--tools",
        "",
        "--system-prompt",
        "system text",
    ];
    assert_eq!(arguments(&model(), "system text", None), expected);
    expected.extend(["--json-schema", "schema"]);
    assert_eq!(arguments(&model(), "system text", Some("schema")), expected);
}

#[test]
fn validates_messages_before_formatting() {
    let user = json!({"role":"user","content":" ask\n"});
    assert_eq!(prompt(std::slice::from_ref(&user)).unwrap(), " ask\n");
    assert_eq!(
        prompt(&[json!({"role":"assistant","content":"before"}), user]).unwrap(),
        r#"The following <messages> contains the conversation so far. Write only the assistant's reply to the last message in <messages>.

<messages>
<message role="assistant">
before
</message>
<message role="user">
 ask

</message>
</messages>"#
    );
    for invalid in [
        Value::Null,
        json!({"role":0,"content":"a"}),
        json!({"role":"user","content":[]}),
        json!({"role":"user","content":"x","extra":1}),
    ] {
        assert_eq!(prompt(&[invalid]), None);
    }
}

#[test]
fn passes_only_subscription_and_shell_environment() {
    let allowed = [
        "HOME",
        "USER",
        "LOGNAME",
        "PATH",
        "SHELL",
        "TMPDIR",
        "LANG",
        "LC_ALL",
        "LC_CTYPE",
        "TERM",
        "CLAUDE_CONFIG_DIR",
        "CLAUDE_CODE_OAUTH_TOKEN",
    ]
    .map(|key| (OsString::from(key), OsString::from(format!("value-{key}"))));
    let blocked = [
        "ANTHROPIC_API_KEY",
        "ANTHROPIC_BASE_URL",
        "ANTHROPIC_AUTH_TOKEN",
        "CLAUDE_CODE_ENTRYPOINT",
        "CLAUDE_CODE_SIMPLE",
        "CLAUDE_EFFORT",
        "OTHER",
    ]
    .map(|key| (OsString::from(key), OsString::from("blocked")));
    assert_eq!(
        child_env(allowed.clone().into_iter().chain(blocked)),
        allowed
    );
}

fn result() -> Value {
    json!({"subtype":"success","is_error":false,"usage":{"input_tokens":3,"cache_read_input_tokens":5,"output_tokens":2},"result":"plain"})
}

#[test]
fn selects_reply_by_schema_and_counts_cached_tokens() {
    let mut value = result();
    value["structured_output"] = json!({"answer":1});
    let bytes = serde_json::to_vec(&value).unwrap();
    let credentials = Credentials::default();
    let reply = parse(&bytes, Some("schema"), &credentials).result.unwrap();
    assert_eq!(reply.text, r#"{"answer":1}"#);
    assert_eq!(reply.usage.input_tokens, Some(8));
    assert_eq!(reply.usage.cached_input_tokens, Some(5));
    assert_eq!(
        parse(&bytes, None, &credentials).result.unwrap().text,
        "plain"
    );
}

#[test]
fn rejects_errors_and_incomplete_results_preserving_usage() {
    for (key, field, schema) in [
        ("is_error", json!(true), None),
        ("subtype", json!("failed"), None),
        ("result", Value::Null, None),
        ("structured_output", Value::Null, Some("schema")),
    ] {
        let mut value = result();
        value[key] = field;
        let error = parse(
            &serde_json::to_vec(&value).unwrap(),
            schema,
            &Credentials::default(),
        )
        .result
        .unwrap_err();
        assert_eq!(error.kind, ApiErrorKind::InvalidResponse);
        assert_eq!(error.usage.input_tokens, Some(8));
    }
    for (value, schema) in [
        (result(), Some("schema")),
        (json!({"subtype":"success","result":"plain"}), None),
        (
            json!({"subtype":"success","result":"plain","usage":{"output_tokens":1}}),
            None,
        ),
    ] {
        assert_eq!(
            parse(
                &serde_json::to_vec(&value).unwrap(),
                schema,
                &Credentials::default()
            )
            .result
            .unwrap_err()
            .kind,
            ApiErrorKind::InvalidResponse
        );
    }
}

#[cfg(unix)]
fn script(dir: &std::path::Path, body: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join("fake");
    fs::write(&path, format!("#!/bin/sh\nset -eu\n{body}\n")).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    path
}

#[cfg(unix)]
#[test]
fn runs_fake_cli_in_empty_directory() {
    let tmp = tempfile::tempdir().unwrap();
    let executable = script(
        tmp.path(),
        r#"
test -z "$(ls -A)"
test -z "${ANTHROPIC_API_KEY+x}${CLAUDE_CODE_ENTRYPOINT+x}"
if [ "$1" = --version ]; then test "$#" = 1; echo fake-v1; exit; fi
test "$#" = 19
test "$*" = '-p --model chosen --effort low --output-format json --safe-mode --setting-sources  --strict-mcp-config --no-session-persistence --disable-slash-commands --tools  --system-prompt system text --json-schema {"type":"object"}'
test "$(cat)" = question
echo '{"subtype":"success","usage":{"input_tokens":1},"structured_output":{"answer":1}}'
"#,
    );
    let cli = ClaudeCode {
        executable,
        credentials: &Credentials::default(),
    };
    assert_eq!(cli.version().as_deref(), Some("fake-v1"));
    let call = cli.send(
        &model(),
        "system text",
        &[json!({"role":"user","content":"question"})],
        Some(r#"{"type":"object"}"#),
    );
    assert!(call.model.is_none());
    assert_eq!(call.result.unwrap().text, r#"{"answer":1}"#);
}

#[cfg(unix)]
#[test]
fn rejects_invalid_input_before_spawn_and_maps_nonzero_exit_to_connection() {
    let tmp = tempfile::tempdir().unwrap();
    let cli = ClaudeCode {
        executable: script(tmp.path(), "touch \"$0.called\"; echo error >&2; exit 2"),
        credentials: &Credentials::default(),
    };
    assert_eq!(
        cli.send(&model(), "", &[Value::Null], None)
            .result
            .unwrap_err()
            .kind,
        ApiErrorKind::InvalidResponse
    );
    assert!(!tmp.path().join("fake.called").exists());
    assert_eq!(
        cli.send(&model(), "", &[], None).result.unwrap_err().kind,
        ApiErrorKind::Connection
    );
    assert!(tmp.path().join("fake.called").exists());
    assert_eq!(cli.version(), None);
}

#[cfg(unix)]
#[test]
fn non_utf8_arguments_and_environment_do_not_panic() {
    use std::os::unix::ffi::OsStringExt;
    let invalid = OsString::from_vec(vec![0xff]);
    assert_eq!(
        crate::execute_os([invalid.clone()].into_iter())
            .unwrap_err()
            .to_string(),
        "Command arguments must be valid UTF-8."
    );
    let home = (OsString::from("HOME"), invalid.clone());
    assert_eq!(
        child_env([home.clone(), (invalid, "blocked".into())]),
        [home]
    );
}

#[test]
fn reads_actual_model_and_rejects_max_tokens() {
    let mut value = result();
    value["modelUsage"] = json!({"actual":{}});
    value["stop_reason"] = json!("max_tokens");
    let call = parse(value.to_string().as_bytes(), None, &Credentials::default());
    assert_eq!(call.model.as_deref(), Some("actual"));
    assert_eq!(call.termination, Some("max_tokens"));
    assert_eq!(
        call.result.as_ref().unwrap().stop_reason.as_deref(),
        call.termination
    );
    assert_eq!(
        call.checked().result.unwrap_err().usage.output_tokens,
        Some(2)
    );
}
