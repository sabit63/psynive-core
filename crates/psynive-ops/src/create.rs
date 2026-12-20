use crate::{Result, USAGE};
use psynive_core::{
    BeliefScope, Cancel, GeneratorSettings, Learning, ModelsJson, NewBackground, Persona, Psynive,
    Seed,
};
use serde::{
    Deserialize, Deserializer,
    de::{Error as _, MapAccess, SeqAccess, Visitor, value::MapAccessDeserializer},
};
use std::{collections::HashSet, fmt, fs, marker::PhantomData};

// Deserialize directly from the map so duplicate fields reach the struct's visitor.
pub(super) struct Object<T>(pub(super) T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Object<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct ObjectVisitor<T>(PhantomData<T>);

        impl<'de, T: Deserialize<'de>> Visitor<'de> for ObjectVisitor<T> {
            type Value = Object<T>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a JSON object")
            }

            fn visit_map<M: MapAccess<'de>>(
                self,
                map: M,
            ) -> std::result::Result<Self::Value, M::Error> {
                T::deserialize(MapAccessDeserializer::new(map)).map(Object)
            }
        }

        deserializer.deserialize_map(ObjectVisitor(PhantomData))
    }
}

pub(super) fn read_input<T>(path: &str, parse: impl FnOnce(Vec<u8>) -> Result<T>) -> Result<T> {
    fs::read(path)
        .map_err(Into::into)
        .and_then(parse)
        .map_err(|error| format!("{path}: {error}").into())
}

pub(crate) fn read_seed(path: &str) -> Result<Seed> {
    read_input(path, |bytes| {
        let Object(seed): Object<Seed> = serde_json::from_slice(&bytes)?;
        // The adapters render voice as a first person and lines of style.
        let valid = match &seed.voice {
            serde_json::Value::Null => true,
            serde_json::Value::Object(fields) => {
                fields.iter().all(|(key, value)| match key.as_str() {
                    "first_person" => value.is_string(),
                    "style" => value
                        .as_array()
                        .is_some_and(|lines| lines.iter().all(serde_json::Value::is_string)),
                    _ => false,
                })
            }
            _ => false,
        };
        if !valid {
            return Err("Invalid voice format in Seed.".into());
        }
        Ok(seed)
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Background {
    text: String,
    #[serde(default, deserialize_with = "present_string")]
    partner_id: Option<String>,
    #[serde(default, deserialize_with = "present_string")]
    occurred_at: Option<String>,
}

// Missing fields default to None. An explicit null is not a string.
pub(super) fn present_string<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<String>, D::Error> {
    String::deserialize(deserializer).map(Some)
}

impl Background {
    fn into_document(self) -> Result<NewBackground> {
        // Validate before the bulk write, while the original array index is known.
        if let Some(id) = &self.partner_id
            && (!(1..=40).contains(&id.len())
                || !id
                    .bytes()
                    .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-')))
        {
            return Err("invalid partner_id".into());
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
    type Value = Vec<NewBackground>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("an array of backgrounds")
    }

    fn visit_seq<S: SeqAccess<'de>>(
        self,
        mut seq: S,
    ) -> std::result::Result<Self::Value, S::Error> {
        let mut docs = Vec::new();
        let mut seen = HashSet::new();
        let mut index = 0;
        loop {
            let Some(Object(item)) = seq
                .next_element::<Object<Background>>()
                .map_err(|error| S::Error::custom(format!("background[{index}]: {error}")))?
            else {
                return Ok(docs);
            };
            let doc = item
                .into_document()
                .map_err(|error| S::Error::custom(format!("background[{index}]: {error}")))?;
            let partner = match &doc.scope {
                BeliefScope::Global => None,
                BeliefScope::Partner(id) => Some(id.clone()),
            };
            if seen.insert((partner, doc.text.clone(), doc.occurred_at)) {
                docs.push(doc);
            }
            index += 1;
        }
    }
}

pub(crate) fn backgrounds(path: &str) -> Result<Vec<NewBackground>> {
    read_input(path, |bytes| {
        let mut json = serde_json::Deserializer::from_slice(&bytes);
        let docs = json.deserialize_seq(Backgrounds)?;
        json.end()?;
        Ok(docs)
    })
}

pub(crate) fn background_counts(docs: &[NewBackground]) -> String {
    let global = docs
        .iter()
        .filter(|doc| doc.scope == BeliefScope::Global)
        .count();
    let partner = docs.len() - global;
    format!("{global} global backgrounds, {partner} partner backgrounds")
}

pub fn command(mut args: impl Iterator<Item = String>) -> Result<String> {
    let mut seed = None;
    let mut home = None;
    let mut id = None;
    let mut docs = None;
    let mut models = None;
    while let Some(arg) = args.next() {
        let value = args
            .next()
            .filter(|s| !s.is_empty() && !s.starts_with("--"))
            .ok_or(USAGE)?;
        match arg.as_str() {
            "--seed" if seed.is_none() => seed = Some(value),
            "--home" if home.is_none() => home = Some(value),
            "--persona" if id.is_none() => id = Some(value),
            "--backgrounds" if docs.is_none() => docs = Some(value),
            "--models" if models.is_none() => models = Some(value),
            _ => return Err(USAGE.into()),
        }
    }
    let target = crate::Target::resolve(home, id)?;
    let seed_path = seed.ok_or(USAGE)?;
    let seed = read_seed(&seed_path)?;
    let docs = docs
        .as_deref()
        .map(backgrounds)
        .transpose()?
        .unwrap_or_default();
    let models_path = models.as_deref();
    let models = models_path
        .map(|path| {
            read_input(path, |bytes| {
                let models = ModelsJson::parse(&bytes)?;
                // Check the shape of the permissions without building a vector client.
                if let Some(vector) =
                    models.section::<serde_json::Value>(Learning::Vector { partner_id: "" })?
                    && vector
                        .get("materials")
                        .is_some_and(|value| !value.is_object())
                {
                    return Err("expected a JSON object for vector.materials".into());
                }
                Ok((bytes, generator_limits(&models)?))
            })
        })
        .transpose()?;
    let limits = models.as_ref().map_or([None, None], |(_, limits)| *limits);
    let sizes = check_seed_fit(&seed, &seed_path, models_path, limits)?;
    Persona::create(
        &target.home,
        &target.id,
        &seed,
        &docs,
        models.as_ref().map(|(bytes, _)| bytes.as_slice()),
        &Cancel::new(),
    )
    .map_err(|error| -> Box<dyn std::error::Error> {
        match error {
            psynive_core::Error::Io(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                let home = target.home.dir().display();
                format!(
                    "Persona '{}' already exists in {home}. Create the corrected persona under a new ID.",
                    target.id
                )
                .into()
            }
            error => error.into(),
        }
    })?;
    let imported = format!(
        "Imported: {} fixed beliefs, {} revisable beliefs, {} traits, {} values, {}.",
        seed.beliefs.len(),
        seed.revisable_beliefs.len(),
        seed.traits.len(),
        seed.values.len(),
        background_counts(&docs)
    );
    Ok(format!("{imported}\n{sizes}"))
}

pub(super) fn generator_limits(models: &ModelsJson) -> Result<[Option<u32>; 2]> {
    let reflection_limit = models
        .section::<GeneratorSettings>(Learning::Reflection)?
        .map(|settings| settings.input_limit_bytes);
    let consolidation_limit = models
        .section::<GeneratorSettings>(Learning::Consolidation)?
        .map(|settings| settings.input_limit_bytes);
    Ok([reflection_limit, consolidation_limit])
}

pub(super) fn check_seed_fit(
    seed: &Seed,
    seed_path: &str,
    models_path: Option<&str>,
    [reflection_limit, consolidation_limit]: [Option<u32>; 2],
) -> Result<String> {
    let fit = Psynive::seed_fit(seed).map_err(|error| format!("{seed_path}: {error}"))?;
    let inputs = [
        (
            "Reflection",
            "reflection",
            fit.reflection_bytes,
            reflection_limit,
        ),
        (
            "Consolidation",
            "consolidation",
            fit.consolidation_bytes,
            consolidation_limit,
        ),
    ];
    let too_large: Vec<_> = inputs
        .iter()
        .filter_map(|&(_, section, bytes, limit)| {
            let limit = limit.filter(|&limit| bytes > limit as usize)?;
            let path = models_path?;
            Some(format!(
                "{seed_path}: The Seed needs {bytes} bytes of {section} input before any experience, above input_limit_bytes {limit} in models.json ({path}). Shorten the Seed or raise the limit."
            ))
        })
        .collect();
    if !too_large.is_empty() {
        return Err(too_large.join("\n").into());
    }
    let sizes = inputs
        .iter()
        .map(|&(name, _, bytes, limit)| {
            let limit = limit.map_or_else(String::new, |limit| format!(" (limit {limit})"));
            format!("{name} input before any experience: {bytes} bytes{limit}.")
        })
        .collect::<Vec<_>>()
        .join("\n");
    Ok(sizes)
}

#[cfg(test)]
#[path = "../tests/create.rs"]
mod tests;
