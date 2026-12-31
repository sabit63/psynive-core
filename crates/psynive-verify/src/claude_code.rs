use crate::{
    Credentials, anthropic,
    cli::{self, TempDir},
    runner::{Call, Llm, Model},
};
use psynive_core::{ApiError, ApiErrorKind, ReflectionReply};
use serde_json::Value;
use std::{env, ffi::OsString, fs, path::PathBuf, process::Command};

pub struct ClaudeCode<'a> {
    pub executable: PathBuf,
    pub credentials: &'a Credentials,
}

const PROGRAM: &str = "Claude Code";

// Inherited API keys override subscription login, and outer sessions can alter CLI behavior.
fn child_env(parent: impl IntoIterator<Item = (OsString, OsString)>) -> Vec<(OsString, OsString)> {
    parent
        .into_iter()
        .filter(|(key, _)| {
            matches!(
                key.to_str().unwrap_or_default(),
                "HOME"
                    | "USER"
                    | "LOGNAME"
                    | "PATH"
                    | "SHELL"
                    | "TMPDIR"
                    | "LANG"
                    | "LC_ALL"
                    | "LC_CTYPE"
                    | "TERM"
                    | "CLAUDE_CONFIG_DIR"
                    | "CLAUDE_CODE_OAUTH_TOKEN"
            )
        })
        .collect()
}

fn arguments<'a>(model: &'a Model, system: &'a str, schema: Option<&'a str>) -> Vec<&'a str> {
    let mut args = vec![
        "-p",
        "--model",
        &model.id,
        "--effort",
        &model.effort,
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
        system,
    ];
    if let Some(schema) = schema {
        args.extend(["--json-schema", schema]);
    }
    args
}

fn prompt(messages: &[Value]) -> Option<String> {
    if let [message] = messages
        && message.as_object()?.len() == 2
        && message["role"] == "user"
    {
        return message["content"].as_str().map(str::to_owned);
    }
    cli::transcript("The following <messages> contains the conversation so far. Write only the assistant's reply to the last message in <messages>.\n\n<messages>\n".into(), messages)
}

fn parse(stdout: &[u8], schema: Option<&str>, credentials: &Credentials) -> Call {
    let value: Value = serde_json::from_slice(stdout).unwrap_or(Value::Null);
    let mut models = value["model"]
        .as_str()
        .into_iter()
        .chain(
            value["modelUsage"]
                .as_object()
                .into_iter()
                .flat_map(|usage| usage.keys().map(String::as_str)),
        )
        .filter(|id| !id.is_empty());
    let model = models.next();
    let mut result = reply(&value, schema, credentials);
    if models.any(|id| Some(id) != model) {
        result = result.and_then(|reply| {
            Err(ApiError {
                kind: ApiErrorKind::InvalidResponse,
                usage: reply.usage,
            })
        });
    }
    Call::new(
        model.map(str::to_owned),
        result,
        crate::runner::incomplete(&value),
    )
}

fn reply(
    value: &Value,
    schema: Option<&str>,
    credentials: &Credentials,
) -> Result<ReflectionReply, ApiError> {
    let usage = anthropic::usage(&value["usage"]);
    let invalid = || ApiError {
        kind: ApiErrorKind::InvalidResponse,
        usage,
    };
    if value["is_error"] == true || value["subtype"] != "success" {
        if let Some(text) = value["result"].as_str() {
            cli::print_tail("Claude Code result", text, credentials);
        }
        return Err(invalid());
    }
    if usage.input_tokens.is_none() {
        return Err(invalid());
    }
    let text = if schema.is_some() {
        let output = &value["structured_output"];
        if output.is_null() {
            return Err(invalid());
        }
        serde_json::to_string(output).map_err(|_| invalid())?
    } else {
        value["result"].as_str().ok_or_else(invalid)?.to_owned()
    };
    Ok(ReflectionReply {
        text,
        usage,
        stop_reason: crate::runner::incomplete(value).map(str::to_owned),
    })
}

impl ClaudeCode<'_> {
    fn command(&self, temp: &TempDir) -> std::io::Result<Command> {
        let cwd = temp.0.join("work");
        fs::create_dir(&cwd)?;
        let mut command = Command::new(&self.executable);
        command
            .env_clear()
            .envs(child_env(env::vars_os()))
            .current_dir(cwd);
        Ok(command)
    }

    fn invoke(
        &self,
        model: &Model,
        system: &str,
        input: &str,
        schema: Option<&str>,
    ) -> Result<Call, ApiError> {
        let transport = |error| cli::transport_error(PROGRAM, error);
        let temp = TempDir::new("claude-code").map_err(transport)?;
        let mut command = self.command(&temp).map_err(transport)?;
        command.args(arguments(model, system, schema));
        let result = cli::execute(command, &temp.0, input, cli::TIMEOUT)
            .map_err(transport)
            .map(|bytes| parse(&bytes, schema, self.credentials));
        if !matches!(&result,Ok(call) if call.result.is_ok()) {
            cli::print_stderr(PROGRAM, &temp.0, self.credentials);
        }
        // A failed login exits non-zero and explains itself only in the result on stdout.
        if let Err(error) = &result
            && error.kind == ApiErrorKind::Connection
            && let Ok(bytes) = cli::read_output(temp.0.join("stdout"))
            && let Some(text) = serde_json::from_slice::<Value>(&bytes)
                .ok()
                .and_then(|value| value["result"].as_str().map(str::to_owned))
        {
            cli::print_tail("Claude Code result", &text, self.credentials);
        }
        result
    }
}

impl Llm for ClaudeCode<'_> {
    fn version(&self) -> Option<String> {
        let temp = TempDir::new("claude-code").ok()?;
        let mut command = self.command(&temp).ok()?;
        command.arg("--version");
        let output = cli::execute(command, &temp.0, "", cli::TIMEOUT).ok()?;
        let text = std::str::from_utf8(&output).ok()?.trim();
        (!text.is_empty()).then(|| self.credentials.redact(text))
    }

    fn send(&self, model: &Model, system: &str, messages: &[Value], schema: Option<&str>) -> Call {
        let result = match prompt(messages) {
            None => Err(ApiError::new(ApiErrorKind::InvalidResponse)),
            Some(input) => self.invoke(model, system, &input, schema),
        };
        result.unwrap_or_else(|error| Call::new(None, Err(error), None))
    }
}

#[cfg(test)]
#[path = "../tests/claude_code.rs"]
mod tests;
