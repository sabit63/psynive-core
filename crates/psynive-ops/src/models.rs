use crate::{Result, Target, USAGE, create, single_line};
use psynive_core::{KnowledgeSettings, Learning, ModelsJson, Seed, VectorSettings};
use serde_json::{Value, json};
use std::{
    fs,
    io::{self, Write},
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
};

const REDACTED: &str = "[redacted]";

pub(super) const SECTIONS: [&str; 5] = [
    "reflection",
    "consolidation",
    "vector",
    "knowledge",
    "worker",
];

pub(super) fn command(matches: &clap::ArgMatches) -> Result<String> {
    let (action, args) = matches.subcommand().ok_or(USAGE)?;
    let target = Target::from_args(args)?;
    let persona = target.open()?;
    let path = persona.dir().join("models.json");
    let json = args.get_flag("json");
    if action == "show" {
        let mut value = read(&path)?;
        if let Some(config) = &mut value {
            redact(config);
        }
        return match value {
            value if json => Ok(serde_json::to_string(&value)?),
            Some(value) => Ok(serde_json::to_string_pretty(&value)?),
            None => Ok("models.json is not configured. Run psynive-ops help models set to install settings.".into()),
        };
    }

    let dry_run = args.get_flag("dry-run");
    let (file, toggle) = match action {
        "set" => (
            Some(args.get_one::<String>("file").ok_or(USAGE)?.as_str()),
            None,
        ),
        "enable" | "disable" => {
            let name = args.get_one::<String>("section").ok_or(USAGE)?;
            (None, Some((name.as_str(), action == "enable")))
        }
        _ => return Err(USAGE.into()),
    };
    // Hold the same store lock for validation and atomic replacement.
    persona.operate(|sdk| Ok(update(&path, &sdk.seed()?, file, toggle, dry_run)))??;
    if json {
        return Ok(json!({
            "action": action, "persona":target.id, "dry_run":dry_run,
            "path":path.to_string_lossy(), "file":file, "section":toggle.map(|(name, _)| name),
            "enabled":toggle.map(|(_, enabled)| enabled)
        })
        .to_string());
    }
    let path = single_line(&path.to_string_lossy());
    if dry_run {
        let change = match toggle {
            Some((section, enabled)) => format!("set {section}.enabled to {enabled} in {path}"),
            None => format!("replace {path} with {}", single_line(file.ok_or(USAGE)?)),
        };
        return Ok(format!("Dry run: would {change}. Omit --dry-run to apply."));
    }
    Ok(format!("Updated {path}."))
}

fn valid_env_name(value: &Value) -> bool {
    value.as_str().is_some_and(|name| {
        let mut bytes = name.bytes();
        matches!(bytes.next(), Some(b'A'..=b'Z' | b'a'..=b'z' | b'_'))
            && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
    })
}

// Check disabled sections too, before typed parsing skips them.
fn validate_references(value: &Value) -> Result<()> {
    match value {
        Value::Object(fields) => {
            for (key, value) in fields {
                match key.as_str() {
                    "url" | "base_url"
                        if value.as_str().is_some_and(|url| url.contains(REDACTED)) =>
                    {
                        return Err("Replace the redacted URL with the original url or base_url before applying these settings.".into());
                    }
                    "api_key_env" if !valid_env_name(value) => {
                        return Err("Set api_key_env to an environment variable name matching [A-Za-z_][A-Za-z0-9_]*.".into());
                    }
                    _ => validate_references(value)?,
                }
            }
        }
        Value::Array(items) => items.iter().try_for_each(validate_references)?,
        _ => {}
    }
    Ok(())
}

// Never display inline credentials from hand-edited or disabled sections.
fn redact(value: &mut Value) {
    match value {
        Value::Object(fields) => {
            for (key, value) in fields {
                let key = key.to_ascii_lowercase();
                let sensitive = [
                    "api_key",
                    "api-key",
                    "headers",
                    "apikey",
                    "password",
                    "token",
                    "secret",
                    "authorization",
                ]
                .iter()
                .any(|suffix| key.ends_with(suffix));
                if sensitive
                    || (key == "api_key_env" && !valid_env_name(value))
                    || (key.ends_with("url")
                        && value.as_str().is_some_and(|s| s.contains(['@', '?', '#'])))
                {
                    *value = json!(REDACTED);
                } else {
                    redact(value);
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(redact),
        _ => {}
    }
}

fn update(
    path: &Path,
    seed: &Seed,
    file: Option<&str>,
    toggle: Option<(&str, bool)>,
    dry_run: bool,
) -> Result<()> {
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
            None => return Err("models.json is not configured. Run psynive-ops help models set to install settings.".into()),
        };
        if section == "worker" && value.get("worker").is_none() {
            value["worker"] = json!({});
        }
        let settings = value
            .get_mut(section)
            .and_then(Value::as_object_mut)
            .ok_or_else(|| format!("No {section} section in models.json. Run psynive-ops help models set to install settings."))?;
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
    if !dry_run {
        replace(path, &bytes)?;
    }
    Ok(())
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
    for (name, section) in &sections {
        if !SECTIONS.contains(&name.as_str()) {
            return Err("Unknown models.json section. Use reflection, consolidation, vector, knowledge or worker.".into());
        }
        validate_references(section)?;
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
                _ => {
                    return Err(
                        "Invalid worker setting. Check enabled and max_calls_24h in models.json."
                            .into(),
                    );
                }
            }
        }
    }
    // Serde's type errors may include an entire rejected string.
    let limits = create::generator_limits(&models).map_err(|_| {
        "Invalid reflection or consolidation settings. Check the generator fields and types in models.json."
    })?;
    models
        .section::<VectorSettings>(Learning::Vector { partner_id: "" })
        .map_err(
            |_| "Invalid vector settings. Check the vector fields and types in models.json.",
        )?;
    models
        .section::<KnowledgeSettings>(Learning::Knowledge { partner_id: "" })
        .map_err(
            |_| "Invalid knowledge settings. Check the knowledge fields and types in models.json.",
        )?;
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
