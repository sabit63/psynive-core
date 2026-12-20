use crate::{Result, Target, USAGE, create, option};
use psynive_core::{KnowledgeSettings, Learning, ModelsJson, Seed, VectorSettings};
use serde_json::{Value, json};
use std::{
    fs,
    io::{self, Write},
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
};

const SECTIONS: [&str; 5] = [
    "reflection",
    "consolidation",
    "vector",
    "knowledge",
    "worker",
];

pub(super) fn command(mut args: impl Iterator<Item = String>) -> Result<String> {
    let action = args.next().ok_or(USAGE)?;
    let toggle = match action.as_str() {
        "show" | "set" => None,
        "enable" | "disable" => {
            let section = args.next().ok_or(USAGE)?;
            if !SECTIONS.contains(&section.as_str()) {
                return Err(USAGE.into());
            }
            Some((section, action == "enable"))
        }
        _ => return Err(USAGE.into()),
    };
    let (mut home, mut id, mut file) = (None, None, None);
    while let Some(arg) = args.next() {
        let (name, value) = option(&arg, &mut args)?;
        match name {
            "--home" if home.is_none() => home = Some(value),
            "--persona" if id.is_none() => id = Some(value),
            "--file" if action == "set" && file.is_none() => file = Some(value),
            _ => return Err(USAGE.into()),
        }
    }
    if action == "set" && file.is_none() {
        return Err(USAGE.into());
    }
    let persona = Target::resolve(home, id)?.open()?;
    let path = persona.dir().join("models.json");
    if action == "show" {
        return match read(&path)? {
            Some(value) => Ok(serde_json::to_string_pretty(&value)?),
            None => Ok("models.json is not configured.".into()),
        };
    }

    // Serialize read-modify-write operations with the persona's store lock.
    persona.operate(|sdk| Ok(update(&path, &sdk.seed()?, file.as_deref(), toggle)))?
}

fn update(
    path: &Path,
    seed: &Seed,
    file: Option<&str>,
    toggle: Option<(String, bool)>,
) -> Result<String> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_symlink() => {
            return Err("Cannot replace a symlinked models.json.".into());
        }
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error.into()),
        _ => {}
    }
    let bytes = if let Some((section, enabled)) = toggle {
        let mut value = match read(path)? {
            Some(value) => value,
            None if section == "worker" => json!({}),
            None => return Err("models.json is not configured.".into()),
        };
        if section == "worker" && value.get("worker").is_none() {
            value["worker"] = json!({});
        }
        let settings = value
            .get_mut(&section)
            .and_then(Value::as_object_mut)
            .ok_or_else(|| format!("No {section} section in models.json."))?;
        settings.insert("enabled".into(), Value::Bool(enabled));
        // A broken sibling must not prevent repairing this section.
        if enabled {
            let target = json!({ (section): settings });
            validate(&serde_json::to_vec(&target)?, seed, "models.json")?;
        }
        serde_json::to_vec_pretty(&value)?
    } else {
        let source = file.ok_or(USAGE)?;
        create::read_input(source, |bytes| {
            validate(&bytes, seed, source)?;
            Ok(bytes)
        })?
    };
    replace(path, &bytes)?;
    Ok(format!("Updated {}.", path.display()))
}

// Parse before converting to Value, which would silently collapse duplicate keys.
// No client is built and api_key_env is never resolved.
fn read(path: &Path) -> Result<Option<Value>> {
    match fs::read(path) {
        Ok(bytes) => {
            ModelsJson::parse(&bytes)?;
            Ok(Some(serde_json::from_slice(&bytes)?))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn validate(bytes: &[u8], seed: &Seed, source: &str) -> Result<()> {
    let models = ModelsJson::parse(bytes)?;
    let sections: serde_json::Map<String, Value> = serde_json::from_slice(bytes)?;
    for name in sections.keys() {
        if !SECTIONS.contains(&name.as_str()) {
            return Err(format!("Unknown models.json section {name:?}.").into());
        }
    }
    if let Some(worker) = sections.get("worker").filter(|w| !w.is_null()) {
        let fields = worker
            .as_object()
            .ok_or("Expected a JSON object for worker.")?;
        for (key, value) in fields {
            match key.as_str() {
                "enabled" if value.is_null() || value.is_boolean() => {}
                "max_calls_24h"
                    if value.is_null()
                        || value
                            .as_u64()
                            .is_some_and(|n| (1..=u64::from(u32::MAX)).contains(&n)) => {}
                _ => return Err(format!("Invalid worker setting {key:?}.").into()),
            }
        }
    }
    let limits = create::generator_limits(&models)?;
    models.section::<VectorSettings>(Learning::Vector { partner_id: "" })?;
    models.section::<KnowledgeSettings>(Learning::Knowledge { partner_id: "" })?;
    create::check_seed_fit(seed, "Persona", Some(source), limits)?;
    Ok(())
}

fn replace(path: &Path, bytes: &[u8]) -> io::Result<()> {
    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let (temp, mut file) = loop {
        let suffix = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let temp = path.with_file_name(format!(".models.json.{}.{suffix}.tmp", std::process::id()));
        match options.open(&temp) {
            Ok(file) => break (temp, file),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    };
    let result = file
        .write_all(bytes)
        .and_then(|()| file.sync_all())
        .and_then(|()| fs::rename(&temp, path));
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}
