use crate::Result;
use psynive_core::{
    BackgroundsJson, BeliefScope, Cancel, GeneratorSettings, Learning, ModelsJson, NewBackground,
    Persona, Psynive, Seed,
};
use serde::{
    Deserialize, Deserializer,
    de::{MapAccess, Visitor, value::MapAccessDeserializer},
};
use std::{fmt, fs, marker::PhantomData};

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

// Missing fields default to None. An explicit null is not a string.
pub(super) fn present_string<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<String>, D::Error> {
    String::deserialize(deserializer).map(Some)
}

pub(crate) fn backgrounds(path: &str) -> Result<Vec<NewBackground>> {
    read_input(
        path,
        |bytes| Ok(BackgroundsJson::parse(&bytes)?.backgrounds),
    )
}

pub(crate) fn background_counts(docs: &[NewBackground]) -> String {
    let global = docs
        .iter()
        .filter(|doc| doc.scope == BeliefScope::Global)
        .count();
    let partner = docs.len() - global;
    format!("{global} global backgrounds, {partner} partner backgrounds")
}

#[cfg(test)]
pub(super) fn command(args: impl Iterator<Item = String>) -> Result<String> {
    run(&crate::test_args("create", args)?)
}

pub(super) fn run(matches: &clap::ArgMatches) -> Result<String> {
    let target = crate::Target::from_args(matches)?;
    let seed_path = crate::cli::required(matches, "seed")?;
    let seed = read_seed(seed_path)?;
    let docs = matches
        .get_one::<String>("backgrounds")
        .map(String::as_str)
        .map(backgrounds)
        .transpose()?
        .unwrap_or_default();
    let models_path = matches.get_one::<String>("models").map(String::as_str);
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
    let sizes = check_seed_fit(&seed, seed_path, models_path, limits)?;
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
