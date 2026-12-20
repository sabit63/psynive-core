//! Command interface shared by the CLI and the measurement runner.
mod admin;
mod background;
mod cli;
mod create;
mod forgetting;
mod inspect;
mod learn;
mod manage;
mod models;
mod record;
mod reflection;
#[cfg(test)]
#[path = "../tests/mod.rs"]
mod tests;
mod ui;

use psynive_core::{Cancel, Error, Home, Persona};
use std::{io::Write, path::Path};

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const USAGE: &str = "Usage: psynive-ops <COMMAND> [OPTIONS]\nRun psynive-ops --help to list commands or psynive-ops help <command> for details.";

struct Target {
    home: Home,
    id: String,
}

impl Target {
    fn from_args(args: &clap::ArgMatches) -> Result<Self> {
        Self::resolve(
            args.get_one::<String>("home").cloned(),
            args.get_one::<String>("persona").cloned(),
        )
    }

    fn resolve(home: Option<String>, id: Option<String>) -> Result<Self> {
        let id = id.ok_or(USAGE)?;
        let home = Home::resolve(home.as_deref().map(Path::new))?;
        Ok(Self { home, id })
    }

    fn open(&self) -> Result<Persona> {
        Persona::open(&self.home, &self.id).map_err(|error| self.error(error))
    }

    fn error(&self, error: Error) -> Box<dyn std::error::Error> {
        match error {
            Error::PersonaMissing => {
                let dir = self.home.dir();
                let message = match dir.to_str() {
                    Some(home) => format!(
                        "No persona '{}' in {home}. Run psynive-ops ls --home {}.",
                        self.id,
                        shell_arg(home)
                    ),
                    None => format!("No persona '{}' in {dir:?}.", self.id),
                };
                message.into()
            }
            error => error.into(),
        }
    }

    fn args(&self) -> Result<String> {
        let home = self
            .home
            .dir()
            .to_str()
            .ok_or("Cannot generate a command because the home path is not valid UTF-8.")?;
        Ok(format!(
            "--home {} --persona {}",
            shell_arg(home),
            shell_arg(&self.id)
        ))
    }
}

// Only an explicit '=' disambiguates a value beginning with '--' from a missing value.
fn option<'a>(arg: &'a str, args: &mut impl Iterator<Item = String>) -> Result<(&'a str, String)> {
    let (name, value) = match arg.split_once('=') {
        Some((name @ ("--partner" | "--text" | "--query"), value)) => (name, value.to_owned()),
        Some(_) => return Err(USAGE.into()),
        None => (
            arg,
            args.next().filter(|v| !v.starts_with("--")).ok_or(USAGE)?,
        ),
    };
    if value.is_empty() {
        return Err(USAGE.into());
    }
    Ok((name, value))
}

fn list(args: &clap::ArgMatches) -> Result<String> {
    let home = Home::resolve(args.get_one::<String>("home").map(Path::new))?;
    let entries = home.list()?;
    if args.get_flag("json") {
        let rows = entries
            .into_iter()
            .map(|entry| match entry.name {
                Ok(name) => serde_json::json!({"id":entry.id,"name":name}),
                Err(reason) => serde_json::json!({"id":entry.id,"name":null,"error":reason}),
            })
            .collect::<Vec<_>>();
        return Ok(serde_json::to_string(&rows)?);
    }
    let mut lines = Vec::new();
    for entry in entries {
        let label = entry.name.unwrap_or_else(|reason| format!("({reason})"));
        lines.push(format!("{}  {}", entry.id, single_line(&label)));
    }
    if lines.is_empty() {
        return Ok(format!("No personas in {}.", home.dir().display()));
    }
    Ok(lines.join("\n"))
}

pub(crate) fn single_line(text: &str) -> String {
    let mut line = String::with_capacity(text.len());
    for c in text.chars() {
        if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') {
            line.extend(c.escape_debug());
        } else {
            line.push(c);
        }
    }
    line
}

pub(crate) fn shell_arg(s: &str) -> String {
    if s.bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"._/-".contains(&b))
    {
        s.to_owned()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

pub use learn::Hooks;

/// Execute arguments without the program name. Injected learning bypasses models.json
/// and sends each step to its observer instead of printing it.
///
/// # Errors
/// Returns argument, command, observer and output errors to the caller.
pub fn execute(
    args: impl Iterator<Item = String>,
    out: &mut dyn Write,
    err: &mut dyn Write,
    hooks: Option<Hooks<'_>>,
) -> Result<()> {
    execute_with_cancel(args, out, err, hooks, &Cancel::new())
}

/// Like [`execute`], with caller-controlled cancellation for learning and its waits.
///
/// # Errors
/// Returns execution errors, including cancellation, to the caller.
pub fn execute_with_cancel(
    args: impl Iterator<Item = String>,
    out: &mut dyn Write,
    err: &mut dyn Write,
    hooks: Option<Hooks<'_>>,
    cancel: &Cancel,
) -> Result<()> {
    execute_with_io(args, out, err, hooks, cancel, &mut std::io::empty(), false)
}

/// Like [`execute_with_cancel`], with exact-ID line confirmation on the supplied streams.
/// Only [`execute_cli`] can open terminal prompts.
///
/// # Errors
/// Returns execution, input and confirmation errors to the caller.
pub fn execute_with_io(
    args: impl Iterator<Item = String>,
    out: &mut dyn Write,
    err: &mut dyn Write,
    hooks: Option<Hooks<'_>>,
    cancel: &Cancel,
    input: &mut dyn std::io::BufRead,
    interactive: bool,
) -> Result<()> {
    let prompt = if interactive {
        ui::Prompt::Line(input)
    } else {
        ui::Prompt::Disabled
    };
    run(
        args,
        out,
        err,
        hooks,
        cancel,
        prompt,
        cli::Diagnostics::Library,
    )
}

/// Execute the CLI with the process streams, enabling terminal prompts when available.
///
/// # Errors
/// Returns argument, command and terminal I/O errors.
pub fn execute_cli(args: impl Iterator<Item = String>, cancel: &Cancel) -> Result<()> {
    run(
        args,
        &mut std::io::stdout(),
        &mut std::io::stderr(),
        None,
        cancel,
        ui::Prompt::terminal(),
        cli::Diagnostics::Cli,
    )
}

fn run(
    args: impl Iterator<Item = String>,
    out: &mut dyn Write,
    err: &mut dyn Write,
    hooks: Option<Hooks<'_>>,
    cancel: &Cancel,
    prompt: ui::Prompt<'_>,
    diagnostics: cli::Diagnostics,
) -> Result<()> {
    let args: Vec<_> = args.collect();
    let Some((command, matches)) = cli::parse(&args, out, diagnostics)? else {
        return Ok(());
    };
    let args = args.into_iter().skip(1);
    if command == "learn" {
        let result = learn::command(args, out, err, hooks, cancel);
        if result.is_err() && cancel.is_cancelled() && matches!(prompt, ui::Prompt::Terminal) {
            let _ = cliclack::outro_cancel(ui::CANCELLED_PARTIAL);
        }
        return result;
    }
    if hooks.is_some() {
        return Err(USAGE.into());
    }
    let output = match command.as_str() {
        "ls" => list(&matches)?,
        "create" => create::command(args)?,
        "delete" | "reset" => {
            return manage::command(&command, &matches, out, prompt, cancel);
        }
        "background" => return background::command(&matches, out, prompt, cancel),
        kind @ ("note" | "conversation") => record::command(kind, args, cancel)?,
        "models" => models::command(&matches)?,
        "admin" => admin::command(args)?,
        "reflection" => reflection::run(&matches)?,
        "inspect" => inspect::command(args)?,
        "finish-forgetting" => forgetting::command(args)?,
        _ => return Err(USAGE.into()),
    };
    writeln!(out, "{output}")?;
    Ok(())
}

// Keep the iterator-based unit fixtures on the same parser as the binary.
#[cfg(test)]
fn test_args(command: &str, args: impl Iterator<Item = String>) -> Result<clap::ArgMatches> {
    let args = std::iter::once(command.to_owned())
        .chain(args)
        .collect::<Vec<_>>();
    Ok(
        cli::parse(&args, &mut std::io::sink(), cli::Diagnostics::Library)?
            .ok_or(USAGE)?
            .1,
    )
}

#[cfg(test)]
fn ls(args: impl Iterator<Item = String>) -> Result<String> {
    list(&test_args("ls", args)?)
}

fn lease_json(lease: &psynive_core::LearningLeaseInfo) -> serde_json::Value {
    serde_json::json!({
        "kind": lease.kind.as_str(), "partner_id": lease.partner_id, "session_id": lease.session_id,
        "acquired_at": lease.acquired_at, "expires_at": lease.expires_at
    })
}
