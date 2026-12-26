use crate::{Error, Result, folder, validate_id};
use std::{
    env, fs, io,
    path::{self, Path, PathBuf},
};

/// An absolute home directory, resolved without creating anything.
#[derive(Debug, Clone)]
pub struct Home(PathBuf);

/// A candidate in the home, including incomplete personas.
#[derive(Debug)]
pub struct PersonaEntry {
    /// Directory name to pass to persona operations.
    pub id: String,
    /// The seed name or the reason the persona could not be read.
    pub name: std::result::Result<String, String>,
}

fn choose(
    explicit: Option<&Path>,
    configured: Option<&Path>,
    user: Option<&Path>,
) -> Result<PathBuf> {
    if let Some(path) = explicit.or(configured) {
        if path.as_os_str().is_empty() {
            return Err(Error::Invalid("home"));
        }
        return Ok(path.to_owned());
    }
    user.filter(|p| !p.as_os_str().is_empty())
        .map(|p| p.join(".psynive"))
        .ok_or(Error::Invalid("home"))
}

fn validate_persona_id(id: &str) -> Result<()> {
    if id.starts_with(['-', '_']) {
        return Err(Error::Invalid("persona_id"));
    }
    validate_id("persona_id", id)
}

impl Home {
    /// Uses an explicit path, `PSYNIVE_HOME` or the user's .psynive directory, in order.
    ///
    /// # Errors
    /// Fails for an empty path, no available home or failure to make the path absolute.
    pub fn resolve(explicit: Option<&Path>) -> Result<Self> {
        let configured = env::var_os("PSYNIVE_HOME").map(PathBuf::from);
        let dir = choose(explicit, configured.as_deref(), env::home_dir().as_deref())?;
        Ok(Self(path::absolute(dir).map_err(Error::Io)?))
    }

    /// Returns the resolved path even if the directory does not yet exist.
    pub fn dir(&self) -> &Path {
        &self.0
    }

    /// Resolves a valid ID even if the persona has not been created yet.
    ///
    /// # Errors
    /// Fails for an invalid identifier, including one starting with a hyphen or underscore.
    pub fn persona_dir(&self, id: &str) -> Result<PathBuf> {
        validate_persona_id(id)?;
        Ok(self.0.join("personas").join(id))
    }

    /// Reads seed names in ID order without locking the memory stores.
    ///
    /// # Errors
    /// Fails if directory enumeration fails. A missing directory yields an empty list and
    /// individual seed errors stay in their entries.
    pub fn list(&self) -> Result<Vec<PersonaEntry>> {
        let entries = match fs::read_dir(self.0.join("personas")) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(Error::Io(e)),
        };
        let mut personas = Vec::new();
        for entry in entries {
            let entry = entry.map_err(Error::Io)?;
            let Ok(id) = entry.file_name().into_string() else {
                continue;
            };
            if validate_persona_id(&id).is_err() {
                continue;
            }
            let dir = entry.path();
            let name = folder::seed_name(&dir, folder::read_seed(&dir));
            personas.push(PersonaEntry { id, name });
        }
        personas.sort_unstable_by(|a, b| a.id.cmp(&b.id));
        Ok(personas)
    }
}

#[cfg(test)]
#[path = "../tests/home.rs"]
mod tests;
