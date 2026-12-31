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
    let options = ResetOptions {
        force: args.get_flag("force"),
        drop_backgrounds: action == "reset" && args.get_flag("drop-backgrounds"),
    };
    let preview = |terminal| {
        let info = if action == "reset" && !dry_run {
            Persona::preview_reset(home, id, options)
        } else {
            Persona::preview(home, id)
        }
        .map_err(|error| target.error(error))?;
        let plan = json!({
            "action":action, "persona":id, "dry_run":true, "path":info.dir.to_string_lossy(),
            "is_symlink":info.is_symlink, "has_models_json":info.has_models_json,
            "seed_name":info.seed_name.as_ref().ok(), "error":info.seed_name.as_ref().err(),
            "active_lease":info.active_lease.as_ref().map(crate::lease_json),
            "force":options.force, "drop_backgrounds":options.drop_backgrounds,
        });
        Ok((summary(action, info, options, terminal), plan))
    };
    let execute = || {
        if action == "delete" {
            let report =
                Persona::delete(home, id, options.force).map_err(|error| target.error(error))?;
            let message = if report.removed_symlink {
                format!("Removed symlink for persona '{id}'.")
            } else {
                format!("Deleted persona '{id}'.")
            };
            let result = json!({"action":action,"persona":id,"dry_run":false,"removed_symlink":report.removed_symlink});
            Ok((message, result))
        } else {
            let report =
                Persona::reset(home, id, options, cancel).map_err(|error| target.error(error))?;
            let message = format!(
                "Reset persona '{id}'. Kept {} global and {} partner backgrounds.",
                report.global_backgrounds, report.partner_backgrounds
            );
            let result = json!({"action":action,"persona":id,"dry_run":false,
                "global_backgrounds":report.global_backgrounds,"partner_backgrounds":report.partner_backgrounds,
                "drop_backgrounds":options.drop_backgrounds});
            Ok((message, result))
        }
    };
    ui::Confirmation::new(args, prompt, id, false)?.run(
        out,
        cancel,
        action,
        &format!("persona '{id}'"),
        preview,
        execute,
    )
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
        lines.push("The learning direction override is not carried over.".into());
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
