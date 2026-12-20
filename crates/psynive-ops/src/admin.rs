use crate::{Result, USAGE, shell_arg, single_line};
use psynive_core::{
    AdminChange, AdminOutcome, AdminRejection, BeliefId, BeliefScope, BeliefStatus, Cancel,
    LevelLabel, Psynive, Stance, TraceId,
};
use std::collections::HashMap;

fn positive_id(id: &str) -> Result<i64> {
    id.parse::<i64>()
        .ok()
        .filter(|n| *n > 0)
        .ok_or_else(|| USAGE.into())
}

pub fn command(mut args: impl Iterator<Item = String>) -> Result<String> {
    let action = args.next().ok_or(USAGE)?;
    let mut home = None;
    let mut id = None;
    let mut partner = None;
    let mut version = None;
    let mut operation = None;
    while let Some(arg) = args.next() {
        let mut next = |allow_flag: bool| {
            args.next()
                .filter(|s| !s.is_empty() && (allow_flag || !s.starts_with("--")))
                .ok_or(USAGE)
        };
        match arg.as_str() {
            flag if flag.starts_with("--") => {
                let (name, value) = crate::option(flag, &mut args)?;
                match name {
                    "--home" if home.is_none() => home = Some(value),
                    "--persona" if id.is_none() => id = Some(value),
                    "--partner" if partner.is_none() => partner = Some(value),
                    "--version" if version.is_none() => {
                        version = Some(value.parse::<u64>().map_err(|_| USAGE)?)
                    }
                    _ => return Err(USAGE.into()),
                }
            }
            _ if operation.is_none() => {
                let (change, command_args) = match arg.as_str() {
                    "delete-belief" => {
                        let id = next(false)?;
                        (
                            AdminChange::DeleteBelief {
                                belief_id: BeliefId(positive_id(&id)?),
                            },
                            format!("{arg} {}", shell_arg(&id)),
                        )
                    }
                    "remove-support" => {
                        let id = next(false)?;
                        let trace = next(false)?;
                        (
                            AdminChange::RemoveSupport {
                                belief_id: BeliefId(positive_id(&id)?),
                                trace_id: TraceId(positive_id(&trace)?),
                            },
                            format!("{arg} {} {}", shell_arg(&id), shell_arg(&trace)),
                        )
                    }
                    "remove-counter" => {
                        let id = next(false)?;
                        let trace = next(false)?;
                        (
                            AdminChange::RemoveCounter {
                                belief_id: BeliefId(positive_id(&id)?),
                                trace_id: TraceId(positive_id(&trace)?),
                            },
                            format!("{arg} {} {}", shell_arg(&id), shell_arg(&trace)),
                        )
                    }
                    "remove-replacement" => {
                        let id = next(false)?;
                        (
                            AdminChange::RemoveReplacement {
                                belief_id: BeliefId(positive_id(&id)?),
                            },
                            format!("{arg} {}", shell_arg(&id)),
                        )
                    }
                    "remove-exception" => {
                        let id = next(false)?;
                        (
                            AdminChange::RemoveException {
                                belief_id: BeliefId(positive_id(&id)?),
                            },
                            format!("{arg} {}", shell_arg(&id)),
                        )
                    }
                    "remove-value-evidence" => {
                        let id = next(true)?;
                        let trace = next(false)?;
                        (
                            AdminChange::RemoveValueEvidence {
                                value_id: id.clone(),
                                trace_id: TraceId(positive_id(&trace)?),
                            },
                            format!("{arg} {} {}", shell_arg(&id), shell_arg(&trace)),
                        )
                    }
                    "reset-value" => {
                        let id = next(true)?;
                        let cmd = format!("{arg} {}", shell_arg(&id));
                        (AdminChange::ResetValue { value_id: id }, cmd)
                    }
                    _ => return Err(USAGE.into()),
                };
                operation = Some((change, command_args));
            }
            _ => return Err(USAGE.into()),
        }
    }
    let target = crate::Target::resolve(home, id)?;
    let (change, operation) = match (action.as_str(), partner, version, operation) {
        ("ls", Some(partner), None, None) => {
            return match target.open()?.operate(|sdk| ls(sdk, &partner)) {
                Err(psynive_core::Error::Invalid("partner_id")) => Err(USAGE.into()),
                result => Ok(result?),
            };
        }
        ("preview", None, None, Some(op)) | ("apply", None, Some(_), Some(op)) => op,
        _ => return Err(USAGE.into()),
    };
    let preview_args = version.is_none().then(|| target.args()).transpose()?;
    let outcome = target.open()?.operate(|sdk| match version {
        Some(v) => sdk.apply_admin_change(&change, v),
        None => sdk.preview_admin_change(&change),
    })?;
    let (state_version, impact) = match outcome {
        AdminOutcome::Accepted {
            state_version,
            impact,
        } => (state_version, impact),
        AdminOutcome::Rejected(reason) => return Err(rejection(reason).into()),
    };
    let deleted = if impact.beliefs.is_empty() {
        "none".into()
    } else {
        impact
            .beliefs
            .iter()
            .map(|id| id.0.to_string())
            .collect::<Vec<_>>()
            .join(", ")
    };
    let effects = format!(
        "Belief IDs to delete: {deleted}. Evidence links: {}. Replacement links: {}. Exception links: {}.",
        impact.links, impact.replacements, impact.exceptions
    );
    if let Some(args) = preview_args {
        Ok(format!(
            "Current version: {state_version}.\n{effects}\npsynive-ops admin apply {args} --version {state_version} {operation}"
        ))
    } else {
        Ok(format!(
            "Version after applying: {state_version}.\n{effects}"
        ))
    }
}

fn rejection(reason: AdminRejection) -> String {
    match reason {
        AdminRejection::StaleVersion { expected, actual } => format!(
            "Version mismatch. Requested version: {expected}. Current version: {actual}. Run preview again."
        ),
        AdminRejection::UnknownBelief => "Belief not found.".into(),
        AdminRejection::SeedBelief => "Cannot revoke a Seed belief.".into(),
        AdminRejection::NoSupport => {
            "No support link between the specified belief and trace.".into()
        }
        AdminRejection::OriginSupport => "Cannot remove the original support.".into(),
        AdminRejection::NoCounter => {
            "No counterevidence link between the specified belief and trace.".into()
        }
        AdminRejection::OriginCounter => "Cannot remove the original counterevidence.".into(),
        AdminRejection::NoException => "No exception link to remove.".into(),
        AdminRejection::NoReplacement => "No replacement link to remove.".into(),
        AdminRejection::UnknownValue => "Value not found.".into(),
        AdminRejection::NoValueLink => {
            "No evidence link between the specified value and trace.".into()
        }
        AdminRejection::NoEvidence => "No evidence for the specified value.".into(),
    }
}

pub(crate) fn belief_origin(b: &psynive_core::Belief) -> &'static str {
    if !b.is_seed {
        "non-Seed"
    } else if b.revisable {
        "revisable Seed"
    } else {
        "fixed Seed"
    }
}

pub(crate) fn level(label: LevelLabel) -> &'static str {
    match label {
        LevelLabel::VeryLow => "very low",
        LevelLabel::Low => "low",
        LevelLabel::Neutral => "neutral",
        LevelLabel::High => "high",
        LevelLabel::VeryHigh => "very high",
    }
}

pub(crate) fn belief_line(b: &psynive_core::Belief, exception_of: Option<BeliefId>) -> String {
    let origin = belief_origin(b);
    let scope = match &b.scope {
        BeliefScope::Global => "global".into(),
        BeliefScope::Partner(id) => format!("partner {id}"),
    };
    let status = match b.status {
        BeliefStatus::Hypothesis => "hypothesis",
        BeliefStatus::Active => "established",
        BeliefStatus::Contested => "contested",
        BeliefStatus::Archived => "archived",
    };
    let replaces = b
        .replaces
        .map_or_else(|| "none".into(), |id| format!("ID {}", id.0));
    let exception_of = exception_of.map_or_else(|| "none".into(), |id| format!("ID {}", id.0));
    format!(
        "ID {} ({scope}, {origin}, {status}, replaces {replaces}, exception of {exception_of}) {}",
        b.id.0,
        single_line(&b.statement)
    )
}

fn ls(sdk: &Psynive, partner: &str) -> psynive_core::Result<String> {
    let beliefs = sdk.list_beliefs(partner)?;
    let steps = sdk.seed()?.value_shift_steps;
    let mut lines = vec![format!("Values (range: {steps} steps)")];
    let traces: HashMap<_, _> = sdk
        .list_traces(partner)?
        .into_iter()
        .map(|t| (t.trace_id, t))
        .collect();
    let cancel = Cancel::new();
    for v in sdk.list_values()? {
        lines.push(format!(
            "ID {} (current: {}, Seed: {}, units up: {}, units down: {}) {}",
            v.id,
            level(v.level),
            level(v.seed_level),
            v.up_units,
            v.down_units,
            single_line(&v.statement)
        ));
        let mut others = 0;
        for link in sdk.list_value_traces(&v.id)?.unwrap_or_default() {
            let Some(trace) = traces.get(&link.trace_id) else {
                others += 1;
                continue;
            };
            let stance = match link.stance {
                Stance::Support => "support",
                Stance::Counter => "counterevidence",
            };
            let excerpt = trace_excerpt(sdk, partner, trace.input_id, &cancel)?;
            lines.push(format!(
                "  Trace ID {} ({stance}, conversation ID {}) {excerpt}",
                link.trace_id.0, trace.session_id
            ));
        }
        if others > 0 {
            lines.push(format!("  Links for other partners: {others}."));
        }
    }
    lines.push("Beliefs".into());
    for b in beliefs {
        lines.push(belief_line(&b, sdk.belief_exception_of(b.id)?));
        let sources = sdk.belief_sources(b.id)?;
        if !sources.is_empty() {
            let ids = sources
                .iter()
                .map(|id| id.0.to_string())
                .collect::<Vec<_>>()
                .join(", ");
            lines.push(format!("  Source belief IDs for consolidation: {ids}."));
        }
        let mut others = 0;
        for link in sdk.list_belief_traces(b.id)?.unwrap_or_default() {
            let Some(trace) = traces.get(&link.trace_id) else {
                others += 1;
                continue;
            };
            let stance = match link.stance {
                Stance::Support => "support",
                Stance::Counter => "counterevidence",
            };
            let origin = if link.origin {
                "original"
            } else {
                "non-original"
            };
            let excerpt = trace_excerpt(sdk, partner, trace.input_id, &cancel)?;
            lines.push(format!(
                "  Trace ID {} ({stance}, {origin}, conversation ID {}) {excerpt}",
                link.trace_id.0, trace.session_id
            ));
        }
        if others > 0 {
            lines.push(format!("  Links for other partners: {others}."));
        }
    }
    Ok(lines.join("\n"))
}

pub(crate) fn trace_excerpt(
    sdk: &Psynive,
    partner: &str,
    input: psynive_core::InputId,
    cancel: &Cancel,
) -> psynive_core::Result<String> {
    let items = sdk.memory_context(partner, input, 0, 0, cancel)?;
    let item = items.first().ok_or(psynive_core::Error::UtteranceMissing)?;
    Ok(excerpt(&item.text))
}

pub(super) fn excerpt(text: &str) -> String {
    let mut chars = text.chars();
    let mut excerpt: String = chars.by_ref().take(80).collect();
    if chars.next().is_some() {
        excerpt.push('…');
    }
    single_line(&excerpt)
}
