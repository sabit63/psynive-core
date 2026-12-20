//! Only the binary can opt in to cliclack's process-wide stderr and keyboard.
use crate::{Result, single_line};
use std::{
    io::{self, BufRead, IsTerminal, Write},
    path::Path,
};

pub(super) const CANCELLED_UNCHANGED: &str = "Cancelled. Nothing was changed.";
pub(super) const CANCELLED_PARTIAL: &str = "Cancelled. Completed steps are retained.";

pub(super) enum Prompt<'a> {
    Disabled,
    Line(&'a mut dyn BufRead),
    Terminal,
}

impl Prompt<'_> {
    pub(super) fn terminal() -> Self {
        if io::stdin().is_terminal()
            && io::stdout().is_terminal()
            && io::stderr().is_terminal()
            && std::env::var_os("TERM").is_none_or(|term| term != "dumb")
        {
            Self::Terminal
        } else {
            Self::Disabled
        }
    }

    pub(super) fn available(&self) -> bool {
        !matches!(self, Self::Disabled)
    }

    pub(super) fn confirm(
        self,
        out: &mut dyn Write,
        action: &str,
        target: &str,
        id: &str,
        lines: &[String],
    ) -> Result<bool> {
        match self {
            Self::Disabled => Err("Confirmation required.".into()),
            Self::Line(input) => {
                writeln!(out, "{}", lines.join("\n"))?;
                write!(out, "Type {id} to {action} {target}: ")?;
                out.flush()?;
                let mut line = String::new();
                input.read_line(&mut line)?;
                if line.trim_end_matches(['\r', '\n']) != id {
                    return Err("Cancelled.".into());
                }
                Ok(true)
            }
            Self::Terminal => {
                let verb = if action == "reset" { "Reset" } else { "Delete" };
                cliclack::intro(format!("Psynive — {verb}"))?;
                note_lines(&format!("{verb} plan"), lines)?;
                cliclack::log::warning("This change cannot be undone.")?;
                cliclack::log::remark("Press Enter to cancel or use the arrow keys to choose.")?;
                let choice = cliclack::select("How would you like to proceed?")
                    .item(false, "Cancel", "Keep all data")
                    .item(true, format!("{verb} {target}"), "Review confirmation")
                    .initial_value(false)
                    .interact()
                    .and_then(|proceed| {
                        if proceed {
                            cliclack::input(format!("Type {id} to {action} {target}"))
                                .required(false)
                                .interact::<String>()
                                .map(|answer| answer == id)
                        } else {
                            Ok(false)
                        }
                    });
                match choice {
                    Ok(true) => return Ok(true),
                    Err(e) if e.kind() != io::ErrorKind::Interrupted => return Err(e.into()),
                    _ => cliclack::outro_cancel(CANCELLED_UNCHANGED)?,
                }
                Ok(false)
            }
        }
    }
}

fn note_lines(title: &str, lines: &[String]) -> io::Result<()> {
    cliclack::note(
        title,
        lines
            .iter()
            .map(|line| single_line(line))
            .collect::<Vec<_>>()
            .join("\n"),
    )
}

pub(super) fn short_path(home: &Path, path: &Path) -> String {
    let canonical = home.canonicalize().ok();
    match path
        .strip_prefix(home)
        .ok()
        .or_else(|| path.strip_prefix(canonical.as_ref()?).ok())
    {
        Some(relative) if relative.as_os_str().is_empty() => "~".into(),
        Some(relative) => Path::new("~").join(relative).display().to_string(),
        None => path.display().to_string(),
    }
}

/// Validate explicit confirmation before touching the target. JSON never reads input.
pub(super) fn needs_confirmation(
    args: &clap::ArgMatches,
    prompt: &Prompt<'_>,
    id: &str,
    background: bool,
) -> Result<bool> {
    if let Some(value) = args.get_one::<String>("confirm") {
        if value != id {
            return Err(if background {
                "The --confirm value does not match the background input_id."
            } else {
                "The --confirm value does not match the persona ID."
            }
            .into());
        }
        return Ok(false);
    }
    if args.get_flag("dry-run") {
        return Ok(false);
    }
    let placeholder = if background { "input_id" } else { "persona_id" };
    if args.get_flag("json") {
        return Err(format!(
            "Confirmation required. Use --dry-run to preview or pass --confirm <{placeholder}>."
        )
        .into());
    }
    if !prompt.available() {
        return Err(format!(
            "Confirmation required. Run it in a terminal or pass --confirm <{placeholder}>."
        )
        .into());
    }
    Ok(true)
}

pub(super) fn finish(out: &mut dyn Write, interactive: bool, message: &str) -> Result<()> {
    if interactive {
        cliclack::log::success(message)?;
        cliclack::outro("Done.")?;
    } else {
        writeln!(out, "{message}")?;
    }
    Ok(())
}
