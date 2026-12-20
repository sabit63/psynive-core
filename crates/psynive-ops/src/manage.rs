use crate::{Result, Target, USAGE, option, single_line};
use psynive_core::{Cancel, Persona, PersonaTargetInfo, ResetOptions};
use std::io::{BufRead, Write};

pub(super) fn command(
    action: &str,
    mut args: impl Iterator<Item = String>,
    out: &mut dyn Write,
    input: &mut dyn BufRead,
    interactive: bool,
    cancel: &Cancel,
) -> Result<String> {
    let (mut home, mut id, mut confirm) = (None, None, None);
    let mut dry_run = false;
    let mut options = ResetOptions::default();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--dry-run" if !dry_run => dry_run = true,
            "--force" if !options.force => options.force = true,
            "--drop-backgrounds" if action == "reset" && !options.drop_backgrounds => {
                options.drop_backgrounds = true;
            }
            _ => {
                let (name, value) = option(&arg, &mut args)?;
                match name {
                    "--home" if home.is_none() => home = Some(value),
                    "--persona" if id.is_none() => id = Some(value),
                    "--confirm" if confirm.is_none() => confirm = Some(value),
                    _ => return Err(USAGE.into()),
                }
            }
        }
    }

    let target = Target::resolve(home, id)?;
    let Target { home, id } = &target;
    if confirm.as_ref().is_some_and(|value| value != id) {
        return Err("The --confirm value does not match the persona ID.".into());
    }
    if dry_run || confirm.is_none() {
        if !dry_run && !interactive {
            return Err(
                "Confirmation required. Run it in a terminal or pass --confirm <persona_id>."
                    .into(),
            );
        }
        let info = if action == "reset" && !dry_run {
            Persona::preview_reset(home, id, options)
        } else {
            Persona::preview(home, id)
        }
        .map_err(|error| target.error(error))?;
        let summary = summary(action, info, options);
        if dry_run {
            return Ok(format!("Dry run: {summary}"));
        }
        writeln!(out, "{summary}")?;
        write!(out, "Type {id} to {action} persona '{id}': ")?;
        confirm_line(out, input, id)?;
    }

    cancel.check()?;
    if action == "delete" {
        let report =
            Persona::delete(home, id, options.force).map_err(|error| target.error(error))?;
        return Ok(if report.removed_symlink {
            format!("Removed symlink for persona '{id}'.")
        } else {
            format!("Deleted persona '{id}'.")
        });
    }
    let report = Persona::reset(home, id, options, cancel).map_err(|error| target.error(error))?;
    Ok(format!(
        "Reset persona '{id}'. Kept {} global and {} partner backgrounds.",
        report.global_backgrounds, report.partner_backgrounds
    ))
}

fn summary(action: &str, info: PersonaTargetInfo, options: ResetOptions) -> String {
    let id = info.id;
    let name = info
        .seed_name
        .unwrap_or_else(|reason| format!("({reason})"));
    let mut lines = vec![
        format!("{action} persona '{id}'"),
        format!("Path: {}", single_line(&info.dir.to_string_lossy())),
        format!("Seed: {}", single_line(&name)),
        format!("Symlink: {}", info.is_symlink),
    ];
    if let Some(lease) = info.active_lease {
        lines.push(format!(
            "Active lease: {} until {} (Unix ms)",
            lease.kind.as_str(),
            lease.expires_at
        ));
    }
    if info.is_symlink {
        lines.push(if action == "delete" {
            "Remove the link only. Keep the target.".into()
        } else {
            "Cannot reset a symlinked persona.".into()
        });
    } else if action == "reset" {
        let models = if info.has_models_json {
            "keep"
        } else {
            "absent"
        };
        let backgrounds = if options.drop_backgrounds {
            "drop"
        } else {
            "keep"
        };
        lines.push(format!(
            "Keep Seed. models.json: {models}. Backgrounds: {backgrounds}. Erase all other data."
        ));
    } else {
        lines.push("Remove the persona and all its data.".into());
    }
    lines.join("\n")
}

pub(super) fn confirm_line(out: &mut dyn Write, input: &mut dyn BufRead, id: &str) -> Result<()> {
    out.flush()?;
    let mut line = String::new();
    input.read_line(&mut line)?;
    if line.trim_end_matches(['\r', '\n']) != id {
        return Err("Cancelled.".into());
    }
    Ok(())
}
