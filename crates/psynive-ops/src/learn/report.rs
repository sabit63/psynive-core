use super::{Failure, Outcome, StageError};
use crate::Result;
use psynive_core::Error as CoreError;
use psynive_core::{
    ConsolidationResult, LearnStep, LlmStepOutcome, Persona, ProbeOutcome, ReflectionResult,
    Rejection,
};
use std::io::Write;

pub(crate) fn utc_timestamp(millis: i64) -> String {
    chrono::DateTime::from_timestamp_millis(millis).map_or_else(
        || millis.to_string(),
        |time| time.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
    )
}

pub(super) fn report(
    step: LearnStep,
    stage: &str,
    target: &crate::Target,
    out: &mut dyn Write,
    cycle: bool,
) -> Result<Outcome> {
    let mut outcome = Outcome::Done;
    let result = match step {
        LearnStep::Leased { kind, expires_at } => {
            outcome = Outcome::Leased;
            format!(
                "leased by {} until {}",
                kind.as_str(),
                utc_timestamp(expires_at)
            )
        }
        LearnStep::Idle => {
            outcome = Outcome::Idle;
            "idle".into()
        }
        LearnStep::Vector(report) => {
            writeln!(out, "{report:?}")?;
            if cycle && let Some(error) = report.api_error {
                return Err(StageError::Api("vector", error.kind).into());
            }
            return Ok(Outcome::Done);
        }
        LearnStep::Knowledge(report) => {
            writeln!(
                out,
                "{:?} calls={} invalid={}",
                report.outcome, report.calls, report.invalid
            )?;
            if cycle && let Some(LlmStepOutcome::ApiFailed(error)) = report.outcome {
                return Err(StageError::Api("knowledge", error.kind).into());
            }
            return Ok(Outcome::Done);
        }
        LearnStep::Reflection(run) => match run.result {
            ReflectionResult::Applied { .. } => "applied".to_owned(),
            ReflectionResult::NoProposal => "no proposal".into(),
            ReflectionResult::InputRejected(status) => {
                let partner = &run.partner_id;
                writeln!(
                    out,
                    "reflection input rejected (HTTP {status}), partner_id={partner}, session_id={}, calls=2. Skipping this partner.",
                    run.session_id
                )?;
                if let Ok(args) = target.args() {
                    let separator = if partner.starts_with("--") { "=" } else { " " };
                    writeln!(
                        out,
                        "To retry, run psynive-ops reflection clear {args} --partner{separator}{}.",
                        crate::shell_arg(partner)
                    )?;
                }
                return Ok(Outcome::Done);
            }
            ReflectionResult::Failed(kind) => {
                outcome = Outcome::Failed(Failure {
                    kind,
                    probe_budget_exhausted: matches!(
                        run.probe.as_deref(),
                        Some(ProbeOutcome::BudgetExhausted)
                    ),
                    partner_id: run.partner_id,
                    session_id: run.session_id,
                });
                match run.probe.as_deref() {
                    Some(ProbeOutcome::BudgetExhausted) => {
                        format!("failed {kind:?} (probe skipped, call limit reached)")
                    }
                    Some(ProbeOutcome::NotPermitted) => {
                        format!("failed {kind:?} (probe not permitted)")
                    }
                    Some(ProbeOutcome::Failed(error)) => {
                        format!("failed {kind:?} (probe failed {:?}, calls=2)", error.kind)
                    }
                    _ => format!("failed {kind:?}"),
                }
            }
            ReflectionResult::InputTooLarge { required_bytes } => {
                for line in reflection_input_too_large_note(target, &run.partner_id, required_bytes)
                {
                    writeln!(out, "{line}")?;
                }
                return Ok(Outcome::Done);
            }
            ReflectionResult::Invalid(_) => "invalid".into(),
            ReflectionResult::Rejected(reason) => {
                let conflict = |change: &str| {
                    format!(
                        "rejected ({change} during probe), partner_id={}, session_id={}, calls=2",
                        run.partner_id, run.session_id
                    )
                };
                match (reason, run.probe.as_deref()) {
                    (Rejection::StaleVersion { .. }, Some(ProbeOutcome::Responded(_))) => {
                        conflict("version changed")
                    }
                    (Rejection::StaleMaterial, Some(ProbeOutcome::Responded(_))) => {
                        conflict("input changed")
                    }
                    (Rejection::LeaseLost, Some(ProbeOutcome::Responded(_))) => {
                        conflict("lease lost")
                    }
                    (Rejection::LeaseLost, _) => "rejected (lease lost)".into(),
                    _ => "rejected".into(),
                }
            }
            ReflectionResult::NotPermitted => "not permitted".into(),
            _ => "unknown".into(),
        },
        LearnStep::Consolidation(run) => match run.result {
            ConsolidationResult::Applied { .. } => "applied".to_owned(),
            ConsolidationResult::Recognized { exception, rule } => format!(
                "recognized belief {} as exception of {}",
                exception.0, rule.0
            ),
            ConsolidationResult::NoProposal => "no proposal".into(),
            ConsolidationResult::Failed(kind) => {
                // Consolidation spans partners and has no individual session.
                outcome = Outcome::Failed(Failure {
                    kind,
                    probe_budget_exhausted: false,
                    partner_id: "n/a".into(),
                    session_id: "n/a".into(),
                });
                format!("failed {kind:?}")
            }
            ConsolidationResult::Invalid(_) => "invalid".into(),
            ConsolidationResult::Rejected(Rejection::LeaseLost) => "rejected (lease lost)".into(),
            ConsolidationResult::Rejected(_) => "rejected".into(),
            ConsolidationResult::NotPermitted => "not permitted".into(),
            _ => "unknown".into(),
        },
        _ => "unknown".into(),
    };
    writeln!(out, "{stage} {result}")?;

    Ok(outcome)
}

/// Names the `models.json` field to raise, since consolidation does not shrink its input.
pub(super) fn step_error(error: CoreError) -> Box<dyn std::error::Error> {
    match error {
        CoreError::ConsolidationInputTooLarge {
            required_bytes,
            limit_bytes,
        } => format!(
            "Consolidation input needs {required_bytes} bytes, above consolidation.input_limit_bytes {limit_bytes} in models.json. No model was called. Raise the limit or, for an ordinary merge, shorten or clear learning_direction if set."
        )
        .into(),
        error => error.into(),
    }
}

pub(super) fn reflection_input_too_large_note(
    target: &crate::Target,
    partner: &str,
    required_bytes: usize,
) -> Vec<String> {
    let separator = if partner.starts_with("--") { "=" } else { " " };
    let partner = crate::shell_arg(partner);
    let mut lines = vec![format!(
        "reflection input too large for partner {partner}: needs {required_bytes} bytes"
    )];
    if let Ok(args) = target.args() {
        lines.push(format!(
            "Reflection skips {partner} while reflection.input_limit_bytes in models.json is below {required_bytes}. If you reduce the input instead, run psynive-ops reflection clear {args} --partner{separator}{partner} to resume."
        ));
    }
    lines
}

pub(super) fn pending_traces(persona: &Persona) -> psynive_core::Result<usize> {
    persona.operate(|sdk| Ok(sdk.reflection_status()?.pending_traces))
}

pub(super) fn idle_note(pending: usize, target: &crate::Target) -> Option<String> {
    if pending == 0 {
        return None;
    }
    let mut note = format!("Unreviewed traces: {pending}.");
    if let Ok(args) = target.args() {
        note.push_str(&format!(
            " Run psynive-ops reflection status {args} to see skipped partners."
        ));
    }
    Some(note)
}
