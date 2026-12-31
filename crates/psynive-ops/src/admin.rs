use crate::{Result, USAGE, shell_arg, single_line};
use psynive_core::{
    AdminChange, AdminOutcome, AdminRejection, BeliefId, BeliefScope, BeliefStatus, Cancel,
    LearningDirectionOutcome, LevelLabel, Psynive, Stance, TraceId,
};
use std::collections::HashMap;

fn positive_id(id: &str) -> Result<i64> {
    id.parse::<i64>()
        .ok()
        .filter(|n| *n > 0)
        .ok_or_else(|| USAGE.into())
}

#[cfg(test)]
pub(super) fn command(args: impl Iterator<Item = String>) -> Result<String> {
    run(&crate::test_args("admin", args)?)
}

pub(super) fn run(matches: &clap::ArgMatches) -> Result<String> {
    let (action, args) = matches.subcommand().ok_or(USAGE)?;
    if action == "direction" {
        return direction(args);
    }
    if action == "ls" {
        let partner = crate::cli::required(args, "partner")?;
        let target = crate::Target::from_args(args)?;
        return match target.open()?.operate(|sdk| ls(sdk, partner)) {
            Err(psynive_core::Error::Invalid("partner_id")) => Err(USAGE.into()),
            result => Ok(result?),
        };
    }
    let version = if action == "apply" {
        Some(
            crate::cli::required(args, "version")?
                .parse::<psynive_core::AdminVersion>()
                .map_err(|_| "Use --version N@UUID from admin preview.")?,
        )
    } else {
        None
    };
    let name = crate::cli::required(args, "operation")?;
    let id = crate::cli::required(args, "id")?;
    let trace = args.get_one::<String>("trace_id");
    // Keep the operation and its positional arguments contiguous.
    let index = args.index_of("operation").ok_or(USAGE)?;
    if id.is_empty()
        || args.index_of("id") != Some(index + 1)
        || args.index_of("trace_id").is_some_and(|i| i != index + 2)
    {
        return Err(USAGE.into());
    }
    let belief = || positive_id(id).map(BeliefId);
    let change = match (name, trace) {
        ("delete-belief", None) => AdminChange::DeleteBelief {
            belief_id: belief()?,
        },
        ("remove-support", Some(trace)) => AdminChange::RemoveSupport {
            belief_id: belief()?,
            trace_id: TraceId(positive_id(trace)?),
        },
        ("remove-counter", Some(trace)) => AdminChange::RemoveCounter {
            belief_id: belief()?,
            trace_id: TraceId(positive_id(trace)?),
        },
        ("remove-replacement", None) => AdminChange::RemoveReplacement {
            belief_id: belief()?,
        },
        ("remove-exception", None) => AdminChange::RemoveException {
            belief_id: belief()?,
        },
        ("remove-value-evidence", Some(trace)) => AdminChange::RemoveValueEvidence {
            value_id: id.to_owned(),
            trace_id: TraceId(positive_id(trace)?),
        },
        ("reset-value", None) => AdminChange::ResetValue {
            value_id: id.to_owned(),
        },
        _ => return Err(USAGE.into()),
    };
    let operation = match trace {
        Some(trace) => format!("{name} {} {}", shell_arg(id), shell_arg(trace)),
        None => format!("{name} {}", shell_arg(id)),
    };
    let target = crate::Target::from_args(args)?;
    let preview_args = version.is_none().then(|| target.args()).transpose()?;
    let (outcome, confirmation) = target.open()?.operate(|sdk| match version {
        Some(v) => Ok((sdk.apply_admin_change_checked(&change, v)?, v)),
        None => sdk.preview_admin_change_checked(&change),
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
            "Current version: {state_version}.\n{effects}\npsynive-ops admin apply {args} --version {confirmation} {operation}"
        ))
    } else {
        Ok(format!(
            "Version after applying: {state_version}.\n{effects}"
        ))
    }
}

fn direction(matches: &clap::ArgMatches) -> Result<String> {
    let (action, args) = matches.subcommand().ok_or(USAGE)?;
    let target = crate::Target::from_args(args)?;
    if action == "show" {
        return Ok(target
            .open()?
            .operate(crate::inspect::direction_state)?
            .to_string());
    }
    let statement = match action {
        "set" => Some(match args.get_one::<String>("file") {
            Some(path) => crate::create::read_input(path, |bytes| {
                let mut text = String::from_utf8(bytes)?;
                if text.ends_with('\n') {
                    text.pop();
                    if text.ends_with('\r') {
                        text.pop();
                    }
                }
                Ok(text)
            })?,
            None => crate::cli::required(args, "text")?.to_owned(),
        }),
        "clear" | "reset" => None,
        _ => return Err(USAGE.into()),
    };
    if let Some(text) = &statement {
        Psynive::validate_learning_direction(text)?;
    }
    let outcome = target.open()?.operate(|sdk| {
        let base = match args.get_one::<u64>("version") {
            Some(&version) => version,
            None => sdk.effective_learning_direction()?.state_version,
        };
        match statement {
            Some(text) => sdk.set_learning_direction(&text, base),
            None if action == "clear" => sdk.clear_learning_direction(base),
            None => sdk.reset_learning_direction(base),
        }
    })?;
    match outcome {
        LearningDirectionOutcome::Accepted { state_version, revision, changed } => {
            let status = if changed { "updated" } else { "unchanged" };
            Ok(format!("Version after applying: {state_version}.\nLearning direction {status}. Revision: {revision}."))
        }
        LearningDirectionOutcome::StaleVersion { expected, actual } => Err(format!(
            "Version mismatch. Requested version: {expected}. Current version: {actual}. Run admin direction show and retry."
        ).into()),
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
        _ => "Admin change rejected (unknown reason).".into(),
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
