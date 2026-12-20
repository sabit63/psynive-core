use crate::{Result, Target, USAGE, option};
use psynive_core::{
    BeliefScope, Cancel, FindMemoriesInput, InputId, MemorySource, MemoryTargets, Psynive,
};
use std::io::{BufRead, Write};

pub(super) fn command(
    mut args: impl Iterator<Item = String>,
    out: &mut dyn Write,
    input: &mut dyn BufRead,
    interactive: bool,
    cancel: &Cancel,
) -> Result<String> {
    let action = args.next().ok_or(USAGE)?;
    let (mut home, mut id, mut path, mut partner, mut input_id, mut confirm) =
        (None, None, None, None, None, None);
    let mut dry_run = false;
    while let Some(arg) = args.next() {
        if action == "delete" && arg == "--dry-run" && !dry_run {
            dry_run = true;
            continue;
        }
        let (name, value) = option(&arg, &mut args)?;
        match name {
            "--home" if home.is_none() => home = Some(value),
            "--persona" if id.is_none() => id = Some(value),
            "--backgrounds" if action == "add" && path.is_none() => path = Some(value),
            "--partner" if action == "ls" && partner.is_none() => partner = Some(value),
            "--id" if action == "delete" && input_id.is_none() => input_id = Some(value),
            "--confirm" if action == "delete" && confirm.is_none() => confirm = Some(value),
            _ => return Err(USAGE.into()),
        }
    }
    let target = Target::resolve(home, id)?;
    match action.as_str() {
        "add" => {
            let path = path.ok_or(USAGE)?;
            let persona = target.open()?;
            let docs = crate::create::backgrounds(&path)?;
            persona.operate(|sdk| sdk.record_backgrounds(&docs, cancel))?;
            let counts = crate::create::background_counts(&docs);
            Ok(format!(
                "Recorded: {counts}. Backgrounds already present are not saved twice."
            ))
        }
        "ls" => {
            let rows = target
                .open()?
                .operate(|sdk| backgrounds(sdk, partner, None, cancel))?;
            if rows.is_empty() {
                return Ok("No backgrounds.".into());
            }
            Ok(rows
                .into_iter()
                .map(|(_, line)| line)
                .collect::<Vec<_>>()
                .join("\n"))
        }
        "delete" => {
            let id = input_id.ok_or(USAGE)?;
            let key = id
                .parse::<InputId>()
                .map_err(|_| "Invalid background input_id.")?;
            if confirm.as_ref().is_some_and(|value| value != &id) {
                return Err("The --confirm value does not match the background input_id.".into());
            }
            if !dry_run && confirm.is_none() && !interactive {
                return Err(
                    "Confirmation required. Run it in a terminal or pass --confirm <input_id>."
                        .into(),
                );
            }
            let persona = target.open()?;
            let (scope, line) = persona
                .operate(|sdk| backgrounds(sdk, None, Some(key), cancel))?
                .pop()
                .ok_or_else(|| format!("Background {key} not found."))?;
            let summary = format!("Delete background from persona '{}': {line}", target.id);
            if dry_run {
                return Ok(format!("Dry run: {summary}"));
            }
            if confirm.is_none() {
                writeln!(out, "{summary}")?;
                write!(out, "Type {id} to delete this background: ")?;
                crate::manage::confirm_line(out, input, &id)?;
            }
            cancel.check()?;
            let deleted = persona.operate(|sdk| sdk.forget_background(&scope, &[key], cancel))?;
            if !deleted.contains(&key) {
                return Err(format!("Background {key} not found.").into());
            }
            Ok(format!("Deleted background {key}."))
        }
        _ => Err(USAGE.into()),
    }
}

fn backgrounds(
    sdk: &Psynive,
    partner: Option<String>,
    wanted: Option<InputId>,
    cancel: &Cancel,
) -> psynive_core::Result<Vec<(BeliefScope, String)>> {
    let mut partners = match partner {
        Some(id) => vec![id],
        None => sdk.list_partners(cancel)?,
    };
    // find_memories requires a valid partner even in a global-only store.
    if partners.is_empty() {
        partners.push("global".into());
    }
    let mut rows = Vec::new();
    for (index, partner_id) in partners.into_iter().enumerate() {
        let mut query = FindMemoriesInput {
            partner_id,
            targets: MemoryTargets {
                conversation: false,
                notes: false,
                background: true,
            },
            ..Default::default()
        };
        loop {
            let page = sdk.find_memories(&query, cancel)?;
            for item in page.items {
                let MemorySource::Background(scope) = item.source else {
                    continue;
                };
                if wanted.is_some_and(|id| id != item.input_id) {
                    continue;
                }
                let label = match &scope {
                    BeliefScope::Global if index != 0 => continue,
                    BeliefScope::Global => "global".to_owned(),
                    BeliefScope::Partner(id) => format!("partner:{id}"),
                };
                let at = item.occurred_at.map_or_else(
                    || "none".into(),
                    |ms| {
                        chrono::DateTime::from_timestamp_millis(ms).map_or_else(
                            || ms.to_string(),
                            |date| date.to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true),
                        )
                    },
                );
                let line = format!(
                    "input_id={} scope={label} occurred_at={at} {}",
                    item.input_id,
                    crate::admin::excerpt(&item.text)
                );
                rows.push((scope, line));
                if wanted.is_some() {
                    return Ok(rows);
                }
            }
            query.cursor = page.next_cursor;
            if query.cursor.is_none() {
                break;
            }
        }
    }
    Ok(rows)
}

#[cfg(test)]
#[path = "../tests/background.rs"]
mod tests;
