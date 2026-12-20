use crate::{Result, Target, single_line, ui};
use psynive_core::{Cancel, Persona, PersonaTargetInfo, ResetOptions};
use serde_json::json;
use std::io::Write;

pub(super) fn command(
    action: &str,
    args: &clap::ArgMatches,
    out: &mut dyn Write,
    prompt: ui::Prompt<'_>,
    cancel: &Cancel,
) -> Result<()> {
    let target = Target::from_args(args)?;
    let Target { home, id } = &target;
    let dry_run = args.get_flag("dry-run");
    let json = args.get_flag("json");
    let options = ResetOptions {
        force: args.get_flag("force"),
        drop_backgrounds: action == "reset" && args.get_flag("drop-backgrounds"),
    };
    let confirm = ui::needs_confirmation(args, &prompt, id, false)?;
    let terminal = confirm && matches!(prompt, ui::Prompt::Terminal);
    if dry_run || confirm {
        let info = if action == "reset" && !dry_run {
            Persona::preview_reset(home, id, options)
        } else {
            Persona::preview(home, id)
        }
        .map_err(|error| target.error(error))?;
        if json {
            let plan = json!({
                "action":action, "persona":id, "dry_run":true, "path":info.dir.to_string_lossy(),
                "is_symlink":info.is_symlink, "has_models_json":info.has_models_json,
                "seed_name":info.seed_name.as_ref().ok(), "error":info.seed_name.as_ref().err(),
                "active_lease":info.active_lease.as_ref().map(crate::lease_json),
                "force":options.force, "drop_backgrounds":options.drop_backgrounds,
            });
            writeln!(out, "{plan}")?;
            return Ok(());
        }
        let lines = summary(action, info, options, terminal);
        if dry_run {
            writeln!(out, "Dry run: {}", lines.join("\n"))?;
            return Ok(());
        }
        if !prompt.confirm(out, action, &format!("persona '{id}'"), id, &lines)? {
            return Ok(());
        }
    }

    cancel.check()?;
    let message = if action == "delete" {
        let report =
            Persona::delete(home, id, options.force).map_err(|error| target.error(error))?;
        if json {
            json!({"action":action, "persona":id, "dry_run":false, "removed_symlink":report.removed_symlink}).to_string()
        } else if report.removed_symlink {
            format!("Removed symlink for persona '{id}'.")
        } else {
            format!("Deleted persona '{id}'.")
        }
    } else {
        let report =
            Persona::reset(home, id, options, cancel).map_err(|error| target.error(error))?;
        if json {
            json!({"action":action, "persona":id, "dry_run":false,
                "global_backgrounds":report.global_backgrounds, "partner_backgrounds":report.partner_backgrounds,
                "drop_backgrounds":options.drop_backgrounds}).to_string()
        } else {
            format!(
                "Reset persona '{id}'. Kept {} global and {} partner backgrounds.",
                report.global_backgrounds, report.partner_backgrounds
            )
        }
    };
    ui::finish(out, terminal, &message)
}

fn summary(
    action: &str,
    info: PersonaTargetInfo,
    options: ResetOptions,
    terminal: bool,
) -> Vec<String> {
    let id = info.id;
    let name = info
        .seed_name
        .unwrap_or_else(|reason| format!("({reason})"));
    let path = match std::env::home_dir().filter(|_| terminal) {
        Some(home) => ui::short_path(&home, &info.dir),
        None => info.dir.display().to_string(),
    };
    let mut lines = vec![
        format!("{action} persona '{id}'"),
        format!("Path: {}", single_line(&path)),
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
    if options.force {
        lines.push(
            "Force enabled. Bypassing busy and lease checks can disrupt other processes.".into(),
        );
    }
    lines
}
