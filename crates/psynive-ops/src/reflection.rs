use crate::{Result, USAGE};
use psynive_core::{Persona, Psynive, REFLECTION_FAILURE_LIMIT};

pub fn command(mut args: impl Iterator<Item = String>) -> Result<String> {
    let action = args.next().ok_or(USAGE)?;
    let mut home = None;
    let mut id = None;
    let mut partner = None;
    while let Some(arg) = args.next() {
        let (name, value) = crate::option(&arg, &mut args)?;
        match name {
            "--home" if home.is_none() => home = Some(value),
            "--persona" if id.is_none() => id = Some(value),
            "--partner" if partner.is_none() => partner = Some(value),
            _ => return Err(USAGE.into()),
        }
    }
    let target = crate::Target::resolve(home, id)?;
    match (action.as_str(), partner) {
        ("status", None) => status(&target.open()?),
        ("clear", Some(partner)) => clear(&target.open()?, &partner),
        _ => Err(USAGE.into()),
    }
}

fn status(persona: &Persona) -> Result<String> {
    let status = persona.operate(Psynive::reflection_status)?;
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
