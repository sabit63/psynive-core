use crate::{BeliefScope, NewBackground, Psynive, reflection::Object};
use serde::{
    Deserialize, Deserializer,
    de::{Error, SeqAccess, Visitor},
};
use std::{collections::HashSet, fmt};

/// Validated contents of a `backgrounds.json` array.
#[derive(Debug, Clone)]
pub struct BackgroundsJson {
    /// Number of input elements, including duplicates.
    pub input_count: usize,
    /// Unique backgrounds in first occurrence order. Use `backgrounds.len()` for the import count.
    pub backgrounds: Vec<NewBackground>,
}

impl BackgroundsJson {
    /// Parses UTF-8 JSON without opening a persona or saving any documents.
    ///
    /// Each object requires `text` (1 to 1,048,576 Unicode scalars without NUL).
    /// Omitting `partner_id` makes the background global. Optional RFC 3339
    /// timestamps in `occurred_at` must be at or after the Unix epoch.
    /// Equal scopes, texts and timestamps in milliseconds count as one background.
    ///
    /// # Errors
    /// Rejects malformed JSON, unknown or duplicate fields, nulls and invalid values.
    /// Element errors identify the original zero-based index as `background[n]`
    /// and omit the document text.
    pub fn parse(bytes: &[u8]) -> serde_json::Result<Self> {
        let mut json = serde_json::Deserializer::from_slice(bytes);
        let parsed = json.deserialize_seq(Backgrounds).map_err(redact_string)?;
        json.end()?;
        Ok(parsed)
    }
}

// serde_json quotes a bare string when it expected the array or an object.
// Retain the index and source position, but never echo the misplaced document.
fn redact_string(error: serde_json::Error) -> serde_json::Error {
    let message = error.to_string();
    let Some((prefix, _)) = message.split_once("invalid type: string ") else {
        return error;
    };
    let expected = match prefix {
        "" => "an array of backgrounds",
        index if index.starts_with("background[") && index.ends_with("]: ") => "a JSON object",
        _ => return error,
    };
    serde_json::Error::custom(format!(
        "{prefix}invalid type: string, expected {expected} at line {} column {}",
        error.line(),
        error.column()
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fields {
    text: String,
    #[serde(default, deserialize_with = "present_string")]
    partner_id: Option<String>,
    #[serde(default, deserialize_with = "present_string")]
    occurred_at: Option<String>,
}

fn present_string<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
    String::deserialize(deserializer).map(Some)
}

impl Fields {
    fn into_document(self) -> Result<NewBackground, String> {
        if let Some(id) = &self.partner_id {
            Psynive::validate_partner_id(id).map_err(|error| error.to_string())?;
        }
        if self.text.is_empty() || self.text.contains('\0') || self.text.chars().count() > 1_048_576
        {
            return Err("invalid text".into());
        }
        let occurred_at = self
            .occurred_at
            .as_deref()
            .map(chrono::DateTime::parse_from_rfc3339)
            .transpose()
            .map_err(|error| format!("invalid occurred_at: {error}"))?
            .map(|time| time.timestamp_millis());
        if occurred_at.is_some_and(|time| time < 0) {
            return Err("invalid occurred_at: before the Unix epoch".into());
        }
        Ok(NewBackground {
            scope: self
                .partner_id
                .map_or(BeliefScope::Global, BeliefScope::Partner),
            text: self.text,
            occurred_at,
        })
    }
}

struct Backgrounds;

impl<'de> Visitor<'de> for Backgrounds {
    type Value = BackgroundsJson;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("an array of backgrounds")
    }

    fn visit_seq<S: SeqAccess<'de>>(self, mut seq: S) -> Result<Self::Value, S::Error> {
        let mut backgrounds = Vec::new();
        let mut seen = HashSet::new();
        let mut input_count = 0;
        while let Some(Object(item)) = seq
            .next_element::<Object<Fields>>()
            .map_err(|error| S::Error::custom(format!("background[{input_count}]: {error}")))?
        {
            let doc = item
                .into_document()
                .map_err(|error| S::Error::custom(format!("background[{input_count}]: {error}")))?;
            let partner = match &doc.scope {
                BeliefScope::Global => None,
                BeliefScope::Partner(id) => Some(id.clone()),
            };
            if seen.insert((partner, doc.text.clone(), doc.occurred_at)) {
                backgrounds.push(doc);
            }
            input_count += 1;
        }
        Ok(BackgroundsJson {
            input_count,
            backgrounds,
        })
    }
}
