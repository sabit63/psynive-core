use crate::{Result, USAGE};
use psynive_core::{Persona, Psynive, REFLECTION_FAILURE_LIMIT};

#[cfg(test)]
pub fn command(args: impl Iterator<Item = String>) -> Result<String> {
    run(&crate::test_args("reflection", args)?)
}

pub(super) fn run(matches: &clap::ArgMatches) -> Result<String> {
    let (action, args) = matches.subcommand().ok_or(USAGE)?;
    let persona = crate::Target::from_args(args)?.open()?;
    match action {
        "status" => status(&persona, args.get_flag("json")),
        "clear" => clear(&persona, args.get_one::<String>("partner").ok_or(USAGE)?),
        _ => Err(USAGE.into()),
    }
}

fn status(persona: &Persona, json: bool) -> Result<String> {
    let status = persona.operate(Psynive::reflection_status)?;
    if json {
        use serde_json::json;
        return Ok(json!({
            "pending_traces": status.pending_traces,
            "failure_limit": REFLECTION_FAILURE_LIMIT,
            "failures": status.failures.iter().map(|f| json!({
                "partner_id": f.partner_id, "failures": f.failures
            })).collect::<Vec<_>>(),
            "too_large": status.too_large.iter().map(|t| json!({
                "partner_id": t.partner_id, "required_bytes": t.required_bytes
            })).collect::<Vec<_>>(),
            "input_rejected": status.input_rejected.iter().map(|r| json!({
                "partner_id": r.partner_id, "session_id": r.session_id, "http_status": r.http_status,
                "model_id": r.model_id, "input_limit_bytes": r.input_limit_bytes, "marked_at": r.marked_at
            })).collect::<Vec<_>>(),
            "lease": status.lease.as_ref().map(crate::lease_json)
        }).to_string());
    }
    let failures = status
        .failures
        .iter()
        .map(|f| format!("{}: {}", f.partner_id, f.failures));
    let too_large = status
        .too_large
        .iter()
        .map(|t| format!("{}: {}", t.partner_id, t.required_bytes));
    let rejected = status.input_rejected.iter().map(|r| {
        format!(
            "partner_id={} session_id={} HTTP {} model={} input_limit_bytes={} marked_at={}",
            r.partner_id,
            r.session_id,
            r.http_status,
            crate::single_line(&r.model_id),
            r.input_limit_bytes,
            crate::learn::utc_timestamp(r.marked_at)
        )
    });
    let lease = match status.lease {
        Some(info) => {
            let expires_at = crate::learn::utc_timestamp(info.expires_at);
            format!(
                "  kind: {}\n  partner_id: {}\n  session_id: {}\n  expires_at: {expires_at}",
                info.kind.as_str(),
                info.partner_id.as_deref().unwrap_or("none"),
                info.session_id.as_deref().unwrap_or("none")
            )
        }
        None => "  none".to_owned(),
    };
    Ok(format!(
        "Unreviewed traces: {}\nFailures (reflection skips a partner at {REFLECTION_FAILURE_LIMIT}):\n{}\nRequired input bytes (reflection skips a partner above input_limit_bytes in models.json):\n{}\nRejected inputs (reflection skips these partners until cleared):\n{}\nActive lease:\n{lease}",
        status.pending_traces,
        indent(failures),
        indent(too_large),
        indent(rejected)
    ))
}

fn indent(lines: impl Iterator<Item = String>) -> String {
    let lines: Vec<_> = lines.map(|line| format!("  {line}")).collect();
    if lines.is_empty() {
        "  none".into()
    } else {
        lines.join("\n")
    }
}

fn clear(persona: &Persona, partner: &str) -> Result<String> {
    let cleared = match persona.operate(|sdk| sdk.clear_reflection_failures(partner)) {
        Err(psynive_core::Error::Invalid("partner_id")) => return Err(USAGE.into()),
        result => result?,
    };
    Ok(if cleared {
        format!(
            "Cleared the reflection failures, required input bytes and rejected inputs for {partner}."
        )
    } else {
        format!("No reflection failures, required input bytes or rejected inputs for {partner}.")
    })
}

#[cfg(test)]
#[path = "../tests/reflection.rs"]
mod tests;
