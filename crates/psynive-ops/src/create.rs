use crate::Result;
use psynive_core::{
    BackgroundsJson, BeliefScope, Cancel, GeneratorSettings, Learning, ModelsJson, NewBackground,
    Persona, Psynive, Seed, SeedTemplate,
};
use serde::{
    Deserialize, Deserializer,
    de::{MapAccess, Visitor, value::MapAccessDeserializer},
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
        validate_voice(&seed.voice)?;
        Ok(seed)
    })
}

/// Accepts a null voice or an object containing optional `first_person` and `style` fields.
///
/// # Errors
/// Rejects unknown fields, a non-string first person or a style other than an array of strings.
pub fn validate_voice(voice: &serde_json::Value) -> std::result::Result<(), &'static str> {
    // The adapters render voice as a first person and lines of style.
    let valid = match voice {
        serde_json::Value::Null => true,
        serde_json::Value::Object(fields) => fields.iter().all(|(key, value)| match key.as_str() {
            "first_person" => value.is_string(),
            "style" => value
                .as_array()
                .is_some_and(|lines| lines.iter().all(serde_json::Value::is_string)),
            _ => false,
        }),
        _ => false,
    };
    if !valid {
        return Err("Invalid voice format in Seed.");
    }
    Ok(())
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
    let mut seen = HashSet::new();
    let mut global = 0;
    for doc in docs {
        let partner = match &doc.scope {
            BeliefScope::Global => None,
            BeliefScope::Partner(id) => Some(id),
        };
        if seen.insert((partner, &doc.text, doc.occurred_at)) && partner.is_none() {
            global += 1;
        }
    }
    let partner = seen.len() - global;
    format!("{global} global backgrounds, {partner} partner backgrounds")
}

#[cfg(test)]
pub(super) fn command(args: impl Iterator<Item = String>) -> Result<String> {
    run(&crate::test_args("create", args)?, &Cancel::new())
}

pub(super) fn run(matches: &clap::ArgMatches, cancel: &Cancel) -> Result<String> {
    let target = crate::Target::from_args(matches)?;
    let from = matches.get_one::<String>("from");
    let models_path = matches.get_one::<String>("models").map(String::as_str);
    let models = models_path
        .map(|path| {
            read_input(path, |bytes| {
                let models = ModelsJson::parse(&bytes).map_err(crate::models::safe_error)?;
                // Check the shape of the permissions without building a vector client.
                if let Some(vector) = models
                    .section::<serde_json::Value>(Learning::Vector { partner_id: "" })
                    .map_err(crate::models::safe_error)?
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
    let already_exists = || {
        format!(
            "Persona '{}' already exists in {}. Create the corrected persona under a new ID.",
            target.id,
            target.home.dir().display()
        )
    };
    let (seed, docs, source) = if let Some(id) = from {
        if id == &target.id {
            return Err("--from and --persona must specify different IDs.".into());
        }
        let dir = target.home.persona_dir(&target.id)?;
        match fs::symlink_metadata(dir) {
            Ok(_) => return Err(already_exists().into()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        let source = format!("Source persona '{}'", crate::single_line(id));
        let SeedTemplate { seed, backgrounds } = Persona::open(&target.home, id)
            .and_then(|persona| persona.operate(|sdk| sdk.seed_template(cancel)))
            .map_err(|error| {
                if error.is_in_use() {
                    format!("{source} is in use. Wait and try again.")
                } else {
                    format!("{source}: {error}")
                }
            })?;
        validate_voice(&seed.voice).map_err(|error| format!("{source}: {error}"))?;
        (seed, backgrounds, source)
    } else {
        let path = crate::cli::required(matches, "seed")?;
        let seed = read_seed(path)?;
        let docs = matches
            .get_one::<String>("backgrounds")
            .map(String::as_str)
            .map(backgrounds)
            .transpose()?
            .unwrap_or_default();
        (seed, docs, path.to_owned())
    };
    let limits = models.as_ref().map_or([None, None], |(_, limits)| *limits);
    let sizes = check_seed_fit(&seed, &source, models_path, limits, from.is_some())?;
    Persona::create(
        &target.home,
        &target.id,
        &seed,
        &docs,
        models.as_ref().map(|(bytes, _)| bytes.as_slice()),
        cancel,
    )
    .map_err(|error| -> Box<dyn std::error::Error> {
        match error {
            psynive_core::Error::Io(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                already_exists().into()
            }
            error => error.into(),
        }
    })?;
    let counts = background_counts(&docs);
    let imported = format!(
        "Imported: {} fixed beliefs, {} revisable beliefs, {} traits, {} values, {counts}.",
        seed.beliefs.len(),
        seed.revisable_beliefs.len(),
        seed.traits.len(),
        seed.values.len(),
    );
    let mut output = format!("{imported}\n{sizes}");
    if from.is_some() {
        output.push_str(
            "\nPartner backgrounds and model settings were not copied from the source persona.\nThe learning direction override is not carried over.",
        );
    }
    Ok(output)
}

pub(super) fn generator_limits(models: &ModelsJson) -> Result<[Option<u32>; 2]> {
    let reflection_limit = models
        .section::<GeneratorSettings>(Learning::Reflection)
        .map_err(crate::models::safe_error)?
        .map(|settings| settings.input_limit_bytes);
    let consolidation_limit = models
        .section::<GeneratorSettings>(Learning::Consolidation)
        .map_err(crate::models::safe_error)?
        .map(|settings| settings.input_limit_bytes);
    Ok([reflection_limit, consolidation_limit])
}

pub(super) fn check_seed_fit(
    seed: &Seed,
    seed_source: &str,
    models_path: Option<&str>,
    [reflection_limit, consolidation_limit]: [Option<u32>; 2],
    from_persona: bool,
) -> Result<String> {
    let advice = if from_persona {
        "Raise the limit or choose a different source persona with --from."
    } else {
        "Shorten the Seed or raise the limit."
    };
    let fit = Psynive::seed_fit(seed).map_err(|error| format!("{seed_source}: {error}"))?;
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
                "{seed_source}: The Seed needs {bytes} bytes of {section} input before any experience, above input_limit_bytes {limit} in models.json ({path}). {advice}"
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
