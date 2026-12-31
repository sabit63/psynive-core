use super::*;
use serde_json::json;

fn model() -> Model {
    Model {
        id: "chosen".into(),
        effort: "low".into(),
    }
}

#[test]
fn formats_conversation_and_rejects_invalid_messages() {
    let messages = [
        json!({"role":"assistant","content":"前"}),
        json!({"role":"user","content":"問い"}),
    ];
    assert_eq!(
        prompt("指示", &messages).unwrap(),
        r#"The following <system> contains your instructions. <messages> contains the conversation so far. Follow <system> and write only the assistant's reply to the last message in <messages>. Do not use tools.

<system>
指示
</system>

<messages>
<message role="assistant">
前
</message>
<message role="user">
問い
</message>
</messages>"#
    );
    for invalid in [
        json!(null),
        json!({"role":1,"content":"a"}),
        json!({"role":"user","content":[]}),
        json!({"role":"user","content":"x","extra":1}),
    ] {
        assert!(prompt("", &[invalid]).is_none());
    }
}

#[test]
fn builds_isolated_arguments_with_optional_schema() {
    let cwd = Path::new("empty");
    let mut expected:Vec<_>=r#"exec --ignore-user-config --ephemeral --skip-git-repo-check --sandbox read-only --disable memories --disable apps --disable plugins --disable hooks --disable shell_tool --disable shell_snapshot -c web_search="disabled" -m chosen -c model_reasoning_effort="low" --json -C empty -"#.split_whitespace().collect();
    assert_eq!(arguments(&model(), cwd, None), expected);
    expected.pop();
    expected.extend(["--output-schema", "schema.json", "-"]);
    assert_eq!(
        arguments(&model(), cwd, Some(Path::new("schema.json"))),
        expected
    );
}

const MESSAGE: &str = r#"{"type":"item.completed","item":{"type":"agent_message","text":"最後"}}"#;
const USAGE: &str = r#"{"type":"turn.completed","usage":{"input_tokens":20,"cached_input_tokens":15,"output_tokens":9,"reasoning_output_tokens":3}}"#;

#[test]
fn reads_last_message_and_inclusive_usage_amid_noise() {
    let events = format!(
        r#"{{"type":"item.completed","item":{{"type":"agent_message","text":"前"}}}}
{MESSAGE}
bad json
{{"type":"item.completed","item":{{"type":"other","text":"別"}}}}
{USAGE}"#
    );
    let reply = parse(events.as_bytes()).result.unwrap();
    assert_eq!(reply.text, "最後");
    assert_eq!(reply.stop_reason, None);
    assert_eq!(
        reply.usage,
        TokenUsage {
            input_tokens: Some(20),
            cached_input_tokens: Some(15),
            output_tokens: Some(9),
            reasoning_output_tokens: Some(3)
        }
    );
}

#[test]
fn rejects_missing_message_or_usage() {
    for event in [MESSAGE, USAGE] {
        assert_eq!(
            parse(event.as_bytes()).result.unwrap_err().kind,
            ApiErrorKind::InvalidResponse
        );
    }
}

#[cfg(unix)]
fn script(dir: &Path, body: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join("fake");
    fs::write(&path, format!("#!/bin/sh\nset -eu\n{body}\n")).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    path
}

#[cfg(unix)]
#[test]
fn sends_prompt_and_schema_to_fake_cli() {
    let tmp = tempfile::tempdir().unwrap();
    let executable = script(
        tmp.path(),
        &format!(
            r#"
if [ "$1" = --version ]; then echo fake-v1; exit; fi
while [ "$1" != -C ]; do shift; done
test -d "$2"
test -z "$(ls -A "$2")"
test "$3" = --output-schema
test "$(cat "$4")" = schema
test "$5" = -
echo "$2" > "$0.cwd"
cat > "$0.input"
echo '{MESSAGE}'
echo '{USAGE}'"#
        ),
    );
    let cli = Codex {
        executable,
        credentials: &Credentials::default(),
    };
    assert_eq!(cli.version().as_deref(), Some("fake-v1"));
    let messages = [json!({"role":"user","content":"問い"})];
    let call = cli.send(&model(), "指示", &messages, Some("schema"));
    assert!(call.model.is_none());
    assert_eq!(call.result.unwrap().text, "最後");
    assert_eq!(
        fs::read_to_string(tmp.path().join("fake.input")).unwrap(),
        prompt("指示", &messages).unwrap()
    );
    let cwd = fs::read_to_string(tmp.path().join("fake.cwd")).unwrap();
    assert!(!Path::new(cwd.trim()).exists());
}

#[cfg(unix)]
#[test]
fn nonzero_exit_is_connection_failure() {
    let tmp = tempfile::tempdir().unwrap();
    let cli = Codex {
        executable: script(tmp.path(), "echo error >&2; exit 2"),
        credentials: &Credentials::default(),
    };
    assert_eq!(
        cli.send(&model(), "", &[], None).result.unwrap_err().kind,
        ApiErrorKind::Connection
    );
    assert_eq!(cli.version(), None);
}

#[cfg(unix)]
#[test]
fn terminates_timed_out_child() {
    let tmp = tempfile::tempdir().unwrap();
    let command = Command::new(script(tmp.path(), "exec sleep 10"));
    let error = execute(command, tmp.path(), "", Duration::ZERO).unwrap_err();
    assert_eq!(transport_error(error).kind, ApiErrorKind::Timeout);
}

#[test]
fn checks_termination_and_actual_model_across_events() {
    let call = parse(
        format!("{MESSAGE}\n{{\"model\":\"actual\",\"finish_reason\":\"length\"}}\n{USAGE}")
            .as_bytes(),
    );
    assert_eq!(call.model.as_deref(), Some("actual"));
    assert_eq!(call.termination, Some("length"));
    assert_eq!(
        call.result.as_ref().unwrap().stop_reason.as_deref(),
        call.termination
    );
    assert_eq!(
        call.checked().result.unwrap_err().usage.output_tokens,
        Some(9)
    );
}
