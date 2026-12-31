mod manage;

use crate::{
    BeliefScope, Cancel, Error, Home, LearningLeaseInfo, ModelsJson, Psynive, Result, Seed,
};
use memnive_core::Error as MemoryError;
use rusqlite::{Connection, ErrorCode, OpenFlags};
use std::path::{Path, PathBuf};
use std::{fs, io};

/// A persona directory without an open database or memory store lock.
#[derive(Debug, Clone)]
pub struct Persona {
    dir: PathBuf,
}

/// A document to import alongside the seed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewBackground {
    /// Selects all partners or restricts retrieval to one partner.
    pub scope: BeliefScope,
    /// Original body preserved during import.
    pub text: String,
    /// Source time in Unix milliseconds, if known.
    pub occurred_at: Option<i64>,
}

/// The starting material for a new persona, without experience or model settings.
#[derive(Debug, Clone, PartialEq)]
pub struct SeedTemplate {
    /// The original seed, including its initial revisable beliefs.
    pub seed: Seed,
    /// Remaining global backgrounds, oldest first, including duplicates.
    pub backgrounds: Vec<NewBackground>,
}

impl Psynive {
    /// Extracts the original seed and global backgrounds for [`Persona::create`].
    ///
    /// Undated backgrounds sort by save time but remain undated. Ties retain
    /// save order. Only the subsequent import deduplicates equal documents.
    ///
    /// # Errors
    /// Returns an error if cancelled or if the seed or backgrounds cannot be read.
    pub fn seed_template(&self, cancel: &Cancel) -> Result<SeedTemplate> {
        let seed = self.seed()?;
        let mut memories = Vec::new();
        if let Some(scope_id) = self.named_scope("background", false, cancel)? {
            self.for_each_material(scope_id, cancel, |item| {
                memories.push(item);
                Ok(())
            })?;
        }
        memories.sort_by_key(|item| {
            item.attributes
                .occurred_at
                .unwrap_or(item.attributes.saved_at)
        });
        let backgrounds = memories
            .into_iter()
            .map(|item| NewBackground {
                scope: BeliefScope::Global,
                text: item.body,
                occurred_at: item.attributes.occurred_at,
            })
            .collect();
        Ok(SeedTemplate { seed, backgrounds })
    }
}

impl Persona {
    /// Publishes the directory only after all imports and both database closes.
    /// `models` is written unchanged as `models.json`.
    ///
    /// # Errors
    /// Fails on invalid inputs, cancellation, an occupied ID, or failure to stage, lock or
    /// publish the persona.
    pub fn create(
        home: &Home,
        id: &str,
        seed: &Seed,
        backgrounds: &[NewBackground],
        models: Option<&[u8]>,
        cancel: &Cancel,
    ) -> Result<Self> {
        let dir = home.persona_dir(id)?;
        if let Some(models) = models {
            ModelsJson::parse(models)?;
        }
        seed.validate()?;
        cancel.check()?;
        ensure_absent(&dir)?;
        let parent = home.dir().join("personas");
        let mut dirs = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            dirs.mode(0o700);
        }
        dirs.recursive(true).create(&parent).map_err(Error::Io)?;
        let staging = stage(&parent, seed, models, cancel, |sdk| {
            sdk.record_backgrounds(backgrounds, cancel)?;
            Ok(())
        })?;
        // A reset briefly vacates this name between its two renames.
        let _guard = target_lock(&dir, id, true)?;
        cancel.check()?;
        ensure_absent(&dir)?;
        cancel.check()?;
        fs::rename(staging.path(), &dir).map_err(Error::Io)?;
        let _ = staging.keep();
        Ok(Self { dir })
    }

    /// Checks the seed and memory file without locking the memory store.
    ///
    /// # Errors
    /// Fails for an invalid ID or an incomplete, inaccessible or incompatible persona.
    pub fn open(home: &Home, id: &str) -> Result<Self> {
        let dir = home.persona_dir(id)?;
        let _guard = inspection_guard(&dir, id)?;
        read_seed(&dir)?;
        Ok(Self { dir })
    }

    /// Returns the path used to reopen this persona for each operation.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    // Pin the directory while reading both the model settings and their generation.
    pub(crate) fn learner_settings(
        &self,
        job: crate::Learning<'_>,
    ) -> Result<Option<(ModelsJson, uuid::Uuid)>> {
        let _guard = shared_lock(&self.dir)?;
        let Some(settings) = ModelsJson::read(self.dir())?.filter(|s| s.is_enabled(job)) else {
            return Ok(None);
        };
        let db = self.lease_db()?;
        Ok(Some((settings, crate::generation(&db)?)))
    }

    // Lease maintenance must work while a conversation holds memory.db.
    pub(crate) fn with_lease_db<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let _guard = shared_lock(&self.dir)?;
        f(&self.lease_db()?)
    }

    fn lease_db(&self) -> Result<Connection> {
        let mut db =
            Connection::open_with_flags(database(&self.dir)?, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        db.busy_timeout(std::time::Duration::from_secs(5))?;
        let found = crate::check_schema(&db, crate::SCHEMA_VERSION, false)?;
        crate::ensure_schema(&mut db, crate::SCHEMA_VERSION, found)?;
        Ok(db)
    }

    // Let the caller retry a contended folder lock.
    pub(crate) fn try_with_lease_db<T>(
        &self,
        f: impl FnOnce(&Connection) -> Result<T>,
    ) -> Result<T> {
        let guard = lock_file(&self.dir)?;
        guard.try_lock_shared().map_err(|error| match error {
            fs::TryLockError::WouldBlock => Error::from(MemoryError::InUse),
            fs::TryLockError::Error(error) => Error::Io(error),
        })?;
        match self.lease_db().and_then(|db| f(&db)) {
            Err(Error::Sqlite(error))
                if matches!(
                    error.sqlite_error_code(),
                    Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
                ) =>
            {
                Err(MemoryError::InUse.into())
            }
            result => result,
        }
    }

    /// Holds the memory store lock only for this operation.
    ///
    /// # Errors
    /// Propagates lock and database opening failures and any error returned by the callback.
    pub fn operate<T>(&self, f: impl FnOnce(&Psynive) -> Result<T>) -> Result<T> {
        f(&open_existing(&self.dir)?)
    }
}

fn stage(
    parent: &Path,
    seed: &Seed,
    models: Option<&[u8]>,
    cancel: &Cancel,
    import_backgrounds: impl FnOnce(&Psynive) -> Result<()>,
) -> Result<tempfile::TempDir> {
    let temp = &mut tempfile::Builder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        temp.permissions(fs::Permissions::from_mode(0o700));
    }
    let staging = temp.tempdir_in(parent).map_err(Error::Io)?;
    if let Some(models) = models {
        fs::write(staging.path().join("models.json"), models).map_err(Error::Io)?;
    }
    {
        let sdk = Psynive::open(staging.path())?;
        import_backgrounds(&sdk)?;
        sdk.import_seed(seed)?;
    }
    cancel.check()?;
    Ok(staging)
}

// Check the full suffix so a reset of "a-b" never blocks creation of "a".
fn reset_backup(dir: &Path, id: &str) -> Result<Option<PathBuf>> {
    let parent = dir.parent().ok_or(Error::Invalid("persona path"))?;
    let entries = match fs::read_dir(parent) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(Error::Io(e)),
    };
    let prefix = format!(".resetting-{id}-");
    for entry in entries {
        let entry = entry.map_err(Error::Io)?;
        let name = entry.file_name();
        if let Some(suffix) = name.to_str().and_then(|s| s.strip_prefix(&prefix))
            && suffix.len() == 36
            && uuid::Uuid::parse_str(suffix).is_ok()
        {
            return Ok(Some(entry.path()));
        }
    }
    Ok(None)
}

// Readers need no new lock file for a missing home or a legacy read-only persona.
fn inspection_guard(dir: &Path, id: &str) -> Result<Option<fs::File>> {
    match fs::File::open(dir.with_file_name(format!(".{id}.lock"))) {
        Ok(file) => lock_and_check(file, dir, id, false).map(Some),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            // Older folders may have no sibling lock until their first mutation.
            if reset_backup(dir, id)?.is_none() {
                return Ok(None);
            }
            target_lock(dir, id, false).map(Some)
        }
        Err(e) => Err(Error::Io(e)),
    }
}

fn ensure_absent(dir: &Path) -> Result<()> {
    match fs::symlink_metadata(dir) {
        Ok(_) => Err(Error::Io(io::ErrorKind::AlreadyExists.into())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(Error::Io(e)),
    }
}

fn database(dir: &Path) -> Result<PathBuf> {
    let path = dir.join("persona.db");
    if !path.try_exists().map_err(Error::Io)? {
        if !dir.try_exists().map_err(Error::Io)? {
            return Err(Error::PersonaMissing);
        }
        return Err(Error::SeedMissing);
    }
    Ok(path)
}

fn open_database(dir: &Path) -> Result<Connection> {
    let path = database(dir)?;
    // SQLite needs write access to roll back a hot journal before the first read.
    let db =
        Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_WRITE).or_else(|error| {
            match error.sqlite_error_code() {
                Some(ErrorCode::CannotOpen | ErrorCode::ReadOnly) => {
                    Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY)
                }
                _ => Err(error),
            }
        })?;
    db.busy_timeout(std::time::Duration::from_secs(5))?;
    db.pragma_update(None, "query_only", true)?;
    Ok(db)
}

fn seed_from(db: &Connection) -> Result<Seed> {
    if !db.table_exists(None, "persona")? {
        return Err(Error::SeedMissing);
    }
    Psynive::read_seed(db)
}

pub(super) fn read_seed(dir: &Path) -> Result<Seed> {
    let db = open_database(dir)?;
    crate::check_schema(&db, crate::SCHEMA_VERSION, true)?;
    let seed = seed_from(&db)?;
    require_memory(dir)?;
    Ok(seed)
}

fn require_memory(dir: &Path) -> Result<()> {
    match fs::metadata(dir.join("memory.db")) {
        Ok(metadata) if metadata.is_file() && metadata.len() > 0 => Ok(()),
        Ok(_) => Err(Error::MemoryMissing),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Err(Error::MemoryMissing),
        Err(e) => Err(Error::Io(e)),
    }
}

// Keep this file across deletion and ID reuse. Unlinking it would let
// waiters on the old inode and new callers acquire independent locks.
fn lock_file(dir: &Path) -> Result<fs::File> {
    let id = dir
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or(Error::Invalid("persona_id"))?;
    let mut options = fs::OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.with_file_name(format!(".{id}.lock")))
        .map_err(Error::Io)
}

fn target_lock(dir: &Path, id: &str, exclusive: bool) -> Result<fs::File> {
    let file = lock_file(dir).map_err(|error| match error {
        Error::Io(e) if e.kind() == io::ErrorKind::NotFound => Error::PersonaMissing,
        other => other,
    })?;
    lock_and_check(file, dir, id, exclusive)
}

fn lock_and_check(file: fs::File, dir: &Path, id: &str, exclusive: bool) -> Result<fs::File> {
    let acquired = if exclusive {
        file.try_lock()
    } else {
        file.try_lock_shared()
    };
    match acquired {
        Ok(()) => {}
        Err(fs::TryLockError::Error(error)) => return Err(Error::Io(error)),
        Err(fs::TryLockError::WouldBlock) => {
            if reset_backup(dir, id)?.is_some() {
                return Err(Error::Io(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    format!("Reset of {id} in progress. Retry later."),
                )));
            }
            if exclusive {
                file.lock()
            } else {
                file.lock_shared()
            }
            .map_err(Error::Io)?;
        }
    }
    // Only a missing target under the sibling lock requires manual recovery.
    if let Err(error) = fs::symlink_metadata(dir) {
        if error.kind() != io::ErrorKind::NotFound {
            return Err(Error::Io(error));
        }
        if let Some(backup) = reset_backup(dir, id)? {
            return Err(Error::Io(io::Error::other(format!(
                "Incomplete reset of {id}. Stop all users and back up {}. Verify it before restoring it to {} if still missing.",
                backup.display(),
                dir.display()
            ))));
        }
    }
    Ok(file)
}

fn shared_lock(dir: &Path) -> Result<fs::File> {
    let file = lock_file(dir)?;
    file.lock_shared().map_err(Error::Io)?;
    Ok(file)
}

pub(super) fn open_existing(dir: &Path) -> Result<Psynive> {
    if !dir.try_exists().map_err(Error::Io)? {
        return Err(Error::PersonaMissing);
    }
    let _guard = shared_lock(dir)?;
    Psynive::open_existing(dir)
}

impl Psynive {
    // Caller holds the shared or exclusive persona lock through both opens.
    fn open_existing(dir: &Path) -> Result<Self> {
        let path = database(dir)?;
        require_memory(dir)?;
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let db = match Connection::open_with_flags(path, flags) {
            Ok(db) => db,
            Err(error) => {
                // Translate a concurrent unlink without masking other SQLite errors.
                database(dir)?;
                return Err(error.into());
            }
        };
        Self::from_connection(dir, db, None)
    }
}

/// Read-only inspection shared by deletion and reset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersonaTargetInfo {
    /// Validated directory name within the home.
    pub id: String,
    /// Path inspected before taking action.
    pub dir: PathBuf,
    /// Whether the path itself is a symbolic link.
    pub is_symlink: bool,
    /// Uses the same damage descriptions as [`Home::list`].
    pub seed_name: std::result::Result<String, String>,
    /// Current learning reservation, if detected.
    pub active_lease: Option<LearningLeaseInfo>,
    /// Whether a `models.json` file is present.
    pub has_models_json: bool,
}

/// Describes what was removed from the home.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeleteReport {
    /// True when only a symbolic link was removed and its target was left intact.
    pub removed_symlink: bool,
}

/// Controls which material survives a reset and which locks must be checked.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ResetOptions {
    /// Discard both global and partner backgrounds without reading their originals.
    pub drop_backgrounds: bool,
    /// Skip lease checks. Keeping backgrounds still requires exclusive access.
    pub force: bool,
}

/// Counts of backgrounds retained in the fresh persona.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResetReport {
    /// Speaker name from the restored seed.
    pub seed_name: String,
    /// Whether the original `models.json` was copied.
    pub kept_models_json: bool,
    /// Documents retained for all partners.
    pub global_backgrounds: usize,
    /// Documents retained across partner-specific scopes.
    pub partner_backgrounds: usize,
}

pub(super) fn seed_name(dir: &Path, seed: Result<Seed>) -> std::result::Result<String, String> {
    seed.map(|seed| seed.name).map_err(|error| match error {
        Error::SeedMissing if !dir.join("persona.db").exists() => "missing persona.db".into(),
        Error::SeedMissing => "missing Seed".into(),
        Error::MemoryMissing => "missing or empty memory.db".into(),
        error => error.to_string(),
    })
}
