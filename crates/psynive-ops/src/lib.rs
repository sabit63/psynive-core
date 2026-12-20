//! Command interface shared by the CLI and the measurement runner.
mod admin;
mod background;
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

use psynive_core::{Cancel, Error, Home, Persona};
use std::{io::Write, path::Path};

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const USAGE: &str = "Usage
  psynive-ops ls [--home <dir>]
  psynive-ops create --seed <seed.json> --persona <id> [--home <dir>] [--backgrounds <backgrounds.json>] [--models <models.json>]
  psynive-ops delete --persona <id> [--home <dir>] [--dry-run] [--confirm <id>] [--force]
  psynive-ops reset --persona <id> [--home <dir>] [--dry-run] [--confirm <id>] [--force] [--drop-backgrounds]
  psynive-ops background add --persona <id> [--home <dir>] --backgrounds <backgrounds.json>
  psynive-ops background ls --persona <id> [--home <dir>] [--partner <id>]
  psynive-ops background delete --persona <id> [--home <dir>] --id <input_id> [--dry-run] [--confirm <input_id>]
  psynive-ops note add --persona <id> [--home <dir>] --partner <id> --text <text> [--at <rfc3339>]
  psynive-ops conversation import --persona <id> [--home <dir>] --file <conversations.json>
  psynive-ops models show --persona <id> [--home <dir>]
  psynive-ops models set --persona <id> [--home <dir>] --file <models.json>
  psynive-ops models enable|disable <reflection|consolidation|vector|knowledge|worker> --persona <id> [--home <dir>]
  psynive-ops learn <reflection|consolidation|vector|knowledge> --persona <id> [--home <dir>] [--partner <id>] [--max-steps <N>] [--wait-in-use <seconds>] [--retry-api <N>] [--max-calls-24h <N>]
  psynive-ops learn run --persona <id> [--home <dir>] [--partner <id>] [--max-steps <N>] [--deadline-secs <seconds>] [--wait-in-use <seconds>] [--retry-api <N>] [--max-calls-24h <N>]
  psynive-ops reflection status --persona <id> [--home <dir>]
  psynive-ops reflection clear --persona <id> [--home <dir>] --partner <id>
  psynive-ops inspect state --persona <id> [--home <dir>] --partner <id>
  psynive-ops inspect context --persona <id> [--home <dir>] --partner <id> [--query <text>]
  psynive-ops inspect calls --persona <id> [--home <dir>]
  psynive-ops inspect history --persona <id> [--home <dir>]
  psynive-ops inspect traces --persona <id> [--home <dir>] --partner <id>
  psynive-ops finish-forgetting --persona <id> [--home <dir>]
  psynive-ops admin ls --persona <id> [--home <dir>] --partner <id>
  psynive-ops admin preview --persona <id> [--home <dir>] <operation>
  psynive-ops admin apply --persona <id> [--home <dir>] --version <N> <operation>

For values starting with --, use --partner=<id>, --text=<text> or --query=<text>.

<operation> = delete-belief <belief_id> | remove-support <belief_id> <trace_id> | remove-counter <belief_id> <trace_id> | remove-replacement <belief_id> | remove-exception <belief_id> | remove-value-evidence <value_id> <trace_id> | reset-value <value_id>";

struct Target {
    home: Home,
    id: String,
}

impl Target {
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

fn ls(mut args: impl Iterator<Item = String>) -> Result<String> {
    let explicit = match args.next().as_deref() {
        None => None,
        Some("--home") => Some(args.next().filter(|v| !v.starts_with("--")).ok_or(USAGE)?),
        _ => return Err(USAGE.into()),
    };
    if args.next().is_some() {
        return Err(USAGE.into());
    }
    let home = Home::resolve(explicit.as_deref().map(Path::new))?;
    let mut lines = Vec::new();
    for entry in home.list()? {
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

/// Like [`execute_with_cancel`], allowing interactive confirmation on a terminal.
///
/// # Errors
/// Returns execution, input and confirmation errors to the caller.
pub fn execute_with_io(
    mut args: impl Iterator<Item = String>,
    out: &mut dyn Write,
    err: &mut dyn Write,
    hooks: Option<Hooks<'_>>,
    cancel: &Cancel,
    input: &mut dyn std::io::BufRead,
    interactive: bool,
) -> Result<()> {
    let command = args.next();
    if command.as_deref() == Some("learn") {
        return learn::command(args, out, err, hooks, cancel);
    }
    if hooks.is_some() {
        return Err(USAGE.into());
    }
    let output = match command.as_deref() {
        Some("ls") => ls(args)?,
        Some("create") => create::command(args)?,
        Some(action @ ("delete" | "reset")) => {
            manage::command(action, args, out, input, interactive, cancel)?
        }
        Some("background") => background::command(args, out, input, interactive, cancel)?,
        Some(kind @ ("note" | "conversation")) => record::command(kind, args, cancel)?,
        Some("models") => models::command(args)?,
        Some("admin") => admin::command(args)?,
        Some("reflection") => reflection::command(args)?,
        Some("inspect") => inspect::command(args)?,
        Some("finish-forgetting") => forgetting::command(args)?,
        _ => return Err(USAGE.into()),
    };
    writeln!(out, "{output}")?;
    Ok(())
}
