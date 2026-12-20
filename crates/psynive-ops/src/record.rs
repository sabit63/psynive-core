use crate::{
    Result, Target, USAGE,
    create::{Object, present_string, read_input},
    option,
};
use psynive_core::{Cancel, Error, Psynive, TurnInput, UtteranceInput};
use serde::Deserialize;
use std::collections::HashMap;

pub(super) fn command(
    kind: &str,
    mut args: impl Iterator<Item = String>,
    cancel: &Cancel,
) -> Result<String> {
    let note = match (kind, args.next().as_deref()) {
        ("note", Some("add")) => true,
        ("conversation", Some("import")) => false,
        _ => return Err(USAGE.into()),
    };
    let (mut home, mut id, mut partner, mut text, mut at, mut file) =
        (None, None, None, None, None, None);
    while let Some(arg) = args.next() {
        let (name, value) = option(&arg, &mut args)?;
        match name {
            "--home" if home.is_none() => home = Some(value),
            "--persona" if id.is_none() => id = Some(value),
            "--partner" if note && partner.is_none() => partner = Some(value),
            "--text" if note && text.is_none() => text = Some(value),
            "--at" if note && at.is_none() => at = Some(value),
            "--file" if !note && file.is_none() => file = Some(value),
            _ => return Err(USAGE.into()),
        }
    }
    let target = Target::resolve(home, id)?;
    if note {
        let partner = partner.ok_or(USAGE)?;
        let text = text.ok_or(USAGE)?;
        validate_text(&text)?;
        let at = at
            .as_deref()
            .map(|value| timestamp(value, "--at"))
            .transpose()?
            .unwrap_or_else(|| chrono::Utc::now().timestamp_millis());
        let input = target.open()?.operate(|sdk| {
            validate_partner(&partner, &sdk.seed()?.name)?;
            sdk.record_note(&partner, &text, at, None, cancel)
        })?;
        return Ok(format!("Recorded note input_id={input}."));
    }

    let path = file.ok_or(USAGE)?;
    let persona = target.open()?;
    let rows: Vec<Object<Message>> =
        read_input(&path, |bytes| Ok(serde_json::from_slice(&bytes)?))?;
    let count = rows.len();
    persona
        .operate(|sdk| {
            let seed = sdk.seed()?;
            Ok(import(sdk, &seed.name, rows, cancel))
        })?
        .map_err(|error| format!("{path}: {error}"))?;
    Ok(format!("Processed {count} conversation messages."))
}

fn validate_partner(partner: &str, seed_name: &str) -> psynive_core::Result<()> {
    Psynive::validate_partner_id(partner)?;
    if partner == seed_name {
        return Err(Error::Invalid("partner_id (matches the Seed name)"));
    }
    Ok(())
}

fn validate_text(text: &str) -> Result<()> {
    if text.trim().is_empty() || text.contains('\0') || text.chars().count() > 1_048_576 {
        return Err("invalid text".into());
    }
    Ok(())
}

fn timestamp(value: &str, field: &str) -> Result<i64> {
    let ms = chrono::DateTime::parse_from_rfc3339(value)
        .map_err(|err| format!("invalid {field} (expected RFC 3339): {err}"))?
        .timestamp_millis();
    if ms < 0 {
        return Err(format!("invalid {field}: before the Unix epoch").into());
    }
    Ok(ms)
}

#[derive(Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Message {
    partner_id: String,
    session_id: String,
    role: String,
    text: String,
    #[serde(deserialize_with = "read_timestamp")]
    occurred_at: i64,
    #[serde(default, deserialize_with = "present_string")]
    dedupe_key: Option<String>,
}

fn read_timestamp<'de, D: serde::Deserializer<'de>>(de: D) -> std::result::Result<i64, D::Error> {
    timestamp(&String::deserialize(de)?, "occurred_at").map_err(serde::de::Error::custom)
}

impl Message {
    fn validate(&self, seed_name: &str) -> Result<()> {
        validate_partner(&self.partner_id, seed_name)?;
        // Core applies the same ID grammar to both parts of a session.
        Psynive::validate_partner_id(&self.session_id).map_err(|_| "invalid session_id")?;
        if !matches!(self.role.as_str(), "partner" | "persona") {
            return Err("invalid role (expected partner or persona)".into());
        }
        validate_text(&self.text)
    }

    fn ensure_key(&mut self, index: usize) {
        // Include the position to keep repeated messages in the same millisecond distinct.
        let Self {
            partner_id,
            session_id,
            role,
            occurred_at,
            text,
            dedupe_key,
        } = self;
        dedupe_key.get_or_insert_with(|| {
            format!(
                "conversation\0{index}\0{partner_id}\0{session_id}\0{role}\0{occurred_at}\0{text}"
            )
        });
    }
}

fn import(
    sdk: &Psynive,
    seed_name: &str,
    mut rows: Vec<Object<Message>>,
    cancel: &Cancel,
) -> Result<()> {
    let mut keys = HashMap::new();
    for (index, Object(row)) in rows.iter_mut().enumerate() {
        cancel.check()?;
        row.validate(seed_name)
            .map_err(|e| format!("conversation[{index}]: {e}"))?;
        row.ensure_key(index);
        // Both roles share the partner's dedupe namespace.
        let key = (&row.partner_id, &row.dedupe_key);
        if let Some(previous) = keys.insert(key, &*row)
            && previous != row
        {
            return Err(format!("conversation[{index}]: conflicting dedupe_key").into());
        }
    }
    drop(keys);
    for (index, Object(row)) in rows.into_iter().enumerate() {
        let Message {
            partner_id,
            session_id,
            role,
            text,
            occurred_at,
            dedupe_key,
        } = row;
        let result = if role == "partner" {
            sdk.record_utterance(
                &UtteranceInput {
                    partner_id,
                    session_id,
                    text,
                    occurred_at,
                    dedupe_key,
                },
                cancel,
            )
            .map(|trace| trace.input_id)
        } else {
            sdk.record_turn(
                &TurnInput {
                    partner_id,
                    session_id,
                    text,
                    occurred_at,
                    dedupe_key,
                },
                cancel,
            )
        };
        result.map_err(|e| format!("conversation[{index}]: {e}"))?;
    }
    Ok(())
}
