use crate::{
    Credentials,
    cli::{self, TempDir, execute},
    runner::{Call, Llm, Model},
};
use psynive_core::{ApiError, ApiErrorKind, ReflectionReply, TokenUsage};
use serde_json::Value;
#[cfg(all(test, unix))]
use std::time::Duration;
use std::{
    ffi::OsString,
    fs, io,
    path::{Path, PathBuf},
    process::Command,
};

pub struct Codex<'a> {
    pub executable: PathBuf,
    pub credentials: &'a Credentials,
}

fn prompt(system: &str, messages: &[Value]) -> Option<String> {
    let text = format!(
        "The following <system> contains your instructions. <messages> contains the conversation so far. Follow <system> and write only the assistant's reply to the last message in <messages>. Do not use tools.\n\n<system>\n{system}\n</system>\n\n<messages>\n"
    );
    cli::transcript(text, messages)
}

fn arguments(model: &Model, cwd: &Path, schema: Option<&Path>) -> Vec<OsString> {
    let mut args = vec![];
    args.extend(
        [
            "exec",
            "--ignore-user-config",
            "--ephemeral",
            "--skip-git-repo-check",
            "--sandbox",
            "read-only",
        ]
        .map(OsString::from),
    );
    for feature in [
        "memories",
        "apps",
        "plugins",
        "hooks",
        "shell_tool",
        "shell_snapshot",
    ] {
        args.extend(["--disable", feature].map(OsString::from));
    }
    let effort = format!(
        "model_reasoning_effort={}",
        Value::String(model.effort.clone())
    );
    args.extend(
        [
            "-c",
            r#"web_search="disabled""#,
            "-m",
            &model.id,
            "-c",
            &effort,
            "--json",
            "-C",
        ]
        .map(OsString::from),
    );
    args.push(cwd.into());
    if let Some(path) = schema {
        args.push("--output-schema".into());
        args.push(path.into());
    }
    args.push("-".into());
    args
}

fn parse(stdout: &[u8]) -> Call {
    let mut model = None;
    let mut termination = None;
    let mut mixed = false;
    let mut text = None;
    let mut usage = None;
    for line in stdout.split(|b| *b == b'\n') {
        let Ok(event) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        for part in [&event, &event["item"], &event["response"]] {
            termination = termination.or_else(|| crate::runner::incomplete(part));
            if let Some(actual) = part["model"].as_str().filter(|id| !id.is_empty()) {
                mixed |= model.as_deref().is_some_and(|old| old != actual);
                model = Some(actual.to_owned());
            }
        }
        match event["type"].as_str() {
            Some("item.completed") if event["item"]["type"] == "agent_message" => {
                text = event["item"]["text"].as_str().map(str::to_owned);
            }
            Some("turn.completed") => {
                let u = &event["usage"];
                let counts = TokenUsage {
                    input_tokens: u["input_tokens"].as_u64(),
                    cached_input_tokens: u["cached_input_tokens"].as_u64(),
                    output_tokens: u["output_tokens"].as_u64(),
                    reasoning_output_tokens: u["reasoning_output_tokens"].as_u64(),
                };
                usage = (counts != TokenUsage::default()).then_some(counts);
            }
            _ => {}
        }
    }
    let result = match (text, usage) {
        (Some(text), Some(usage)) if !mixed => Ok(ReflectionReply {
            text,
            usage,
            stop_reason: termination.map(str::to_owned),
        }),
        _ => Err(ApiError {
            kind: ApiErrorKind::InvalidResponse,
            usage: usage.unwrap_or_default(),
        }),
    };
    Call::new(if mixed { None } else { model }, result, termination)
}

fn transport_error(error: io::Error) -> ApiError {
    cli::transport_error("Codex", error)
}

impl Codex<'_> {
    fn invoke(&self, model: &Model, input: &str, schema: Option<&str>) -> Result<Call, ApiError> {
        let temp = TempDir::new("codex").map_err(transport_error)?;
        let root = &temp.0;
        let cwd = root.join("work");
        fs::create_dir(&cwd).map_err(transport_error)?;
        let path = root.join("schema.json");
        if let Some(schema) = schema {
            fs::write(&path, schema).map_err(transport_error)?;
        }
        let mut command = Command::new(&self.executable);
        command
            .current_dir(&cwd)
            .args(arguments(model, &cwd, schema.map(|_| path.as_path())));
        let result = execute(command, root, input, cli::TIMEOUT)
            .map_err(transport_error)
            .map(|bytes| parse(&bytes));
        if !matches!(&result,Ok(call) if call.result.is_ok()) {
            cli::print_stderr("Codex", root, self.credentials);
        }
        result
    }
}

impl Llm for Codex<'_> {
    fn version(&self) -> Option<String> {
        let temp = TempDir::new("codex").ok()?;
        let mut command = Command::new(&self.executable);
        command.arg("--version");
        let output = execute(command, &temp.0, "", cli::TIMEOUT).ok()?;
        let text = std::str::from_utf8(&output).ok()?.trim();
        (!text.is_empty()).then(|| self.credentials.redact(text))
    }

    fn send(&self, model: &Model, system: &str, messages: &[Value], schema: Option<&str>) -> Call {
        let result = match prompt(system, messages) {
            None => Err(ApiError::new(ApiErrorKind::InvalidResponse)),
            Some(input) => self.invoke(model, &input, schema),
        };
        result.unwrap_or_else(|error| Call::new(None, Err(error), None))
    }
}

#[cfg(test)]
#[path = "../tests/codex.rs"]
mod tests;
