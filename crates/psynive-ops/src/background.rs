use crate::{Result, Target, USAGE, ui};
use psynive_core::{
    BeliefScope, Cancel, FindMemoriesInput, InputId, MemorySource, MemoryTargets, Psynive,
};
use serde_json::{Value, json};
use std::io::Write;

pub(super) fn command(
    matches: &clap::ArgMatches,
    out: &mut dyn Write,
    prompt: ui::Prompt<'_>,
    cancel: &Cancel,
) -> Result<()> {
    let (action, args) = matches.subcommand().ok_or(USAGE)?;
    let target = Target::from_args(args)?;
    match action {
        "add" => {
            let path = args
                .get_one::<String>("backgrounds")
                .ok_or("Specify --backgrounds <file>.")?;
            let persona = target.open()?;
            let docs = crate::create::backgrounds(path)?;
            persona.operate(|sdk| sdk.record_backgrounds(&docs, cancel))?;
            let counts = crate::create::background_counts(&docs);
            writeln!(
                out,
                "Recorded: {counts}. Backgrounds already present are not saved twice."
            )?;
        }
        "ls" => {
            let partner = args.get_one::<String>("partner").cloned();
            let rows = target
                .open()?
                .operate(|sdk| backgrounds(sdk, partner, None, cancel))?;
            if args.get_flag("json") {
                writeln!(
                    out,
                    "{}",
                    Value::Array(rows.iter().map(Background::json).collect())
                )?;
            } else if rows.is_empty() {
                writeln!(out, "No backgrounds.")?;
            } else {
                for row in rows {
                    writeln!(out, "{}", row.line())?;
                }
            }
        }
        "delete" => {
            let id = args
                .get_one::<String>("id")
                .ok_or("Specify the input_id from background ls.")?;
            let list_hint = || match target.args() {
                Ok(args) => format!("Run psynive-ops background ls {args} to check the ID."),
                Err(_) => "Check the ID with psynive-ops background ls.".into(),
            };
            let key = id
                .parse::<InputId>()
                .map_err(|_| format!("Invalid background input_id. {}", list_hint()))?;
            let confirmation = ui::Confirmation::new(args, prompt, id, true)?;
            let persona = target.open()?;
            let row = persona
                .operate(|sdk| backgrounds(sdk, None, Some(key), cancel))?
                .pop()
                .ok_or_else(|| format!("Background {key} not found. {}", list_hint()))?;
            let title = format!("Delete background from persona '{}'", target.id);
            let preview = |terminal| {
                let lines = if terminal {
                    vec![title, row.line()]
                } else {
                    vec![format!("{title}: {}", row.line())]
                };
                let plan = json!({"action":"delete", "persona":target.id, "dry_run":true,
                    "input_id":id, "background":row.json()});
                Ok((lines, plan))
            };
            let execute = || {
                let deleted =
                    persona.operate(|sdk| sdk.forget_background(&row.scope, &[key], cancel))?;
                if !deleted.contains(&key) {
                    return Err(format!("Background {key} not found.").into());
                }
                let report =
                    json!({"action":"delete","persona":target.id,"input_id":id,"dry_run":false});
                Ok((format!("Deleted background {key}."), report))
            };
            confirmation.run(out, cancel, "delete", "this background", preview, execute)?;
        }
        _ => return Err(USAGE.into()),
    }
    Ok(())
}

struct Background {
    scope: BeliefScope,
    input_id: String,
    occurred_at: Option<i64>,
    excerpt: String,
}

impl Background {
    fn json(&self) -> Value {
        let (scope, partner) = match &self.scope {
            BeliefScope::Global => ("global", None),
            BeliefScope::Partner(id) => ("partner", Some(id)),
        };
        json!({"input_id":self.input_id, "scope":scope, "partner_id":partner,
            "occurred_at":self.occurred_at, "excerpt":self.excerpt})
    }

    fn line(&self) -> String {
        let label = match &self.scope {
            BeliefScope::Global => "global".to_owned(),
            BeliefScope::Partner(id) => format!("partner:{id}"),
        };
        let at = self.occurred_at.map_or_else(
            || "none".into(),
            |ms| {
                chrono::DateTime::from_timestamp_millis(ms).map_or_else(
                    || ms.to_string(),
                    |date| date.to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true),
                )
            },
        );
        format!(
            "input_id={} scope={label} occurred_at={at} {}",
            self.input_id, self.excerpt
        )
    }
}

fn backgrounds(
    sdk: &Psynive,
    partner: Option<String>,
    wanted: Option<InputId>,
    cancel: &Cancel,
) -> psynive_core::Result<Vec<Background>> {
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
                if index != 0 && matches!(scope, BeliefScope::Global) {
                    continue;
                }
                rows.push(Background {
                    scope,
                    input_id: item.input_id.to_string(),
                    occurred_at: item.occurred_at,
                    excerpt: crate::admin::excerpt(&item.text),
                });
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
