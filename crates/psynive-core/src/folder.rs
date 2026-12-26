use crate::{
    BeliefScope, Cancel, Error, Home, LearningLeaseInfo, ModelsJson, Psynive, Result, Seed,
};
use memnive_core::{Core, Error as MemoryError, FindInput, FindRecord};
use rusqlite::{Connection, ErrorCode, OpenFlags, ffi};
use std::{
    collections::HashSet,
    fs, io,
    path::{Path, PathBuf},
};

/// A persona directory without an open database or memory store lock.
#[derive(Debug, Clone)]
pub struct Persona {
    dir: PathBuf,
}

/// A document to import alongside the seed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewBackground {
    pub scope: BeliefScope,
    pub text: String,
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
    /// Extracts the original seed and global backgrounds for [Persona::create].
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
            let mut after = None;
            loop {
                let page = self.memory.export_memories(scope_id, 100, after, cancel)?;
                memories.extend(page.memories);
                after = page.next;
                if after.is_none() {
                    break;
                }
            }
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
    /// `models` is written unchanged as models.json.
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
        let _guard = exclusive_lock(&dir)?;
        ensure_absent(&dir)?;
        fs::rename(staging.path(), &dir).map_err(Error::Io)?;
        let _ = staging.keep();
        Ok(Self { dir })
    }

    /// Checks the seed and memory file without locking the memory store.
    pub fn open(home: &Home, id: &str) -> Result<Self> {
        let dir = home.persona_dir(id)?;
        read_seed(&dir)?;
        Ok(Self { dir })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    // Vector lease maintenance must work while a conversation holds memory.db.
    pub(crate) fn with_lease_db<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let _guard = shared_lock(&self.dir)?;
        let db =
            Connection::open_with_flags(database(&self.dir)?, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        f(&db)
    }

    /// Holds the memory store lock only for this operation.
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
    let seed = seed_from(&open_database(dir)?)?;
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

fn exclusive_lock(dir: &Path) -> Result<fs::File> {
    let file = lock_file(dir)?;
    file.lock().map_err(Error::Io)?;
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
    pub id: String,
    pub dir: PathBuf,
    pub is_symlink: bool,
    /// Uses the same damage descriptions as [`Home::list`].
    pub seed_name: std::result::Result<String, String>,
    pub active_lease: Option<LearningLeaseInfo>,
    pub has_models_json: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeleteReport {
    pub removed_symlink: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ResetOptions {
    pub drop_backgrounds: bool,
    /// Skip lease checks. Keeping backgrounds still requires exclusive access.
    pub force: bool,
}

/// Counts of backgrounds retained in the fresh persona.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResetReport {
    pub seed_name: String,
    pub kept_models_json: bool,
    pub global_backgrounds: usize,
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

fn target_metadata(dir: &Path) -> Result<fs::Metadata> {
    fs::symlink_metadata(dir).map_err(|e| match e.kind() {
        io::ErrorKind::NotFound => Error::PersonaMissing,
        _ => Error::Io(e),
    })
}

fn locked_target(
    home: &Home,
    id: &str,
    lock: fn(&Path) -> Result<fs::File>,
) -> Result<(PathBuf, fs::FileType, fs::File)> {
    let dir = home.persona_dir(id)?;
    target_metadata(&dir)?;
    let guard = lock(&dir)?;
    // Another mutation may have finished while we waited.
    let kind = target_metadata(&dir)?.file_type();
    Ok((dir, kind, guard))
}

fn inspect_database<T>(dir: &Path, read: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
    let path = database(dir)?;
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY;
    let wal = dir.join("persona.db-wal");
    // SQLite can create sidecars even in read-only mode. Read a live WAL
    // normally, but rebuild a missing WAL index only on a private copy.
    let has_wal = wal.try_exists().map_err(Error::Io)?;
    if has_wal && !dir.join("persona.db-shm").try_exists().map_err(Error::Io)? {
        let temp = tempfile::tempdir().map_err(Error::Io)?;
        let copy = temp.path().join("persona.db");
        fs::copy(&path, &copy).map_err(Error::Io)?;
        fs::copy(wal, temp.path().join("persona.db-wal")).map_err(Error::Io)?;
        let db = Connection::open_with_flags(copy, flags)?;
        return read(&db);
    }
    if has_wal
        || dir
            .join("persona.db-journal")
            .try_exists()
            .map_err(Error::Io)?
    {
        return read(&Connection::open_with_flags(path, flags)?);
    }
    // No WAL to replay. Immutable mode avoids creating an empty WAL and index.
    let mut url = reqwest::Url::from_file_path(path).map_err(|_| Error::Invalid("persona path"))?;
    url.set_query(Some("immutable=1"));
    let db = Connection::open_with_flags(url.as_str(), flags | OpenFlags::SQLITE_OPEN_URI)?;
    read(&db)
}

fn reject_shared(db: &Connection) -> Result<()> {
    let found: i32 = db.pragma_query_value(None, "user_version", |row| row.get(0))?;
    // Protect the entire shared namespace, including versions this SDK cannot open.
    if found >> 16 == crate::SHARED_VERSION >> 16 {
        return Err(Error::UnsupportedSchema {
            found,
            expected: crate::STANDALONE_VERSION,
        });
    }
    Ok(())
}

fn lease(db: &Connection) -> Result<Option<LearningLeaseInfo>> {
    if db.table_exists(None, "learning_lease")?
        && let Some(info) = Psynive::read_active_lease(db)?
    {
        return Ok(Some(info));
    }
    if db.table_exists(None, "vector_lease")? {
        return Psynive::active_vector_lease(db);
    }
    Ok(None)
}

fn corrupt(code: Option<ErrorCode>) -> bool {
    matches!(
        code,
        Some(ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase)
    )
}

fn damaged_memory(error: &MemoryError) -> bool {
    match error {
        MemoryError::Corrupt(_)
        | MemoryError::NotCoreDatabase
        | MemoryError::SchemaMismatch
        | MemoryError::NewerDatabase => true,
        // Memnive exposes the underlying SQLite failure through the error source.
        MemoryError::Sqlite(error) => corrupt(
            std::error::Error::source(error)
                .and_then(|source| source.downcast_ref::<rusqlite::ffi::Error>())
                .map(|failure| failure.code),
        ),
        _ => false,
    }
}

// Inspect all stages, including Entity, without depending on current model
// settings. Hold the memory lock from this check through the directory swap.
fn check_knowledge_leases(memory: &Core, cancel: &Cancel) -> Result<()> {
    let scopes: Vec<_> = memory
        .list_scopes(cancel)?
        .into_iter()
        .filter(|scope| scope.name == "background" || scope.name.starts_with("background-"))
        .map(|scope| scope.id)
        .collect();
    if !scopes.is_empty() && !memory.list_active_llm_requests(&scopes, cancel)?.is_empty() {
        return Err(Error::Leased);
    }
    Ok(())
}

// Missing or corrupt stores must remain removable. Return the memory
// lock so the caller can hold it until the platform permits the move.
fn removal_lock(dir: &Path, force: bool) -> Result<Option<Core>> {
    if force {
        return Ok(None);
    }
    let lock = match require_memory(dir) {
        Err(Error::MemoryMissing) => Ok(None),
        Err(e) => return Err(e),
        Ok(()) => match Core::open(dir.join("memory.db")) {
            Ok(core) => match check_knowledge_leases(&core, &Cancel::new()) {
                Ok(()) => Ok(Some(core)),
                Err(Error::Memory(error)) if damaged_memory(&error) => Ok(Some(core)),
                Err(error) => Err(error),
            },
            Err(error) if damaged_memory(&error) => Ok(None),
            Err(error) => Err(Error::Memory(error)),
        },
    };
    match inspect_database(dir, lease) {
        Ok(Some(_)) => Err(Error::Leased),
        Ok(None) | Err(Error::PersonaMissing | Error::SeedMissing) => lock,
        Err(Error::Sqlite(error)) if corrupt(error.sqlite_error_code()) => lock,
        Err(error) => Err(error),
    }
}

// The caller holds the exclusive sibling lock throughout the move.
// Windows requires closing memory.db first. Unix can keep it locked across rename.
fn move_to_backup<T>(dir: &Path, backup: &Path, lock: Option<T>) -> Result<()> {
    #[cfg(not(unix))]
    drop(lock);
    fs::rename(dir, backup).map_err(Error::Io)?;
    #[cfg(unix)]
    drop(lock);
    Ok(())
}

fn remove_backup(backup: &Path) -> Result<()> {
    fs::remove_dir_all(backup).map_err(|error| {
        Error::Io(io::Error::new(
            error.kind(),
            format!(
                "persona already moved, failed to remove leftover directory {}: {error}",
                backup.display()
            ),
        ))
    })
}

impl Persona {
    /// Inspect even a damaged folder or dangling link without opening memory.db.
    pub fn preview(home: &Home, id: &str) -> Result<PersonaTargetInfo> {
        Self::inspect(home, id, None)
    }

    /// Read-only preview that rejects a symlink or missing reset inputs before confirmation.
    pub fn preview_reset(
        home: &Home,
        id: &str,
        options: ResetOptions,
    ) -> Result<PersonaTargetInfo> {
        Self::inspect(home, id, Some(options))
    }

    fn inspect(home: &Home, id: &str, reset: Option<ResetOptions>) -> Result<PersonaTargetInfo> {
        let dir = home.persona_dir(id)?;
        let kind = target_metadata(&dir)?.file_type();
        if reset.is_some() && kind.is_symlink() {
            return Err(Error::PersonaSymlink);
        }
        let mut active_lease = None;
        let seed = inspect_database(&dir, |db| {
            reject_shared(db)?;
            active_lease = lease(db).ok().flatten();
            let seed = seed_from(db)?;
            if !reset.is_some_and(|options| options.drop_backgrounds) {
                require_memory(&dir)?;
            }
            Ok(seed)
        });
        // A shared store is never a candidate, even for damaged-folder removal.
        if let Err(error @ Error::UnsupportedSchema { .. }) = seed {
            return Err(error);
        }
        let seed_name = if reset.is_some() {
            Ok(seed?.name)
        } else {
            seed_name(&dir, seed)
        };
        Ok(PersonaTargetInfo {
            id: id.into(),
            is_symlink: kind.is_symlink(),
            seed_name,
            active_lease,
            has_models_json: dir.join("models.json").is_file(),
            dir,
        })
    }

    /// Permanently remove the persona, or just the link for a symlink.
    /// Force bypasses both the learning lease and the memory lock.
    pub fn delete(home: &Home, id: &str, force: bool) -> Result<DeleteReport> {
        let (dir, kind, guard) = locked_target(home, id, exclusive_lock)?;
        // A directory in place of persona.db cannot hold a shared schema.
        // Leave it to removal_lock so force can still remove a damaged folder.
        if (kind.is_dir() || (kind.is_symlink() && dir.is_dir()))
            && !dir.join("persona.db").is_dir()
        {
            match inspect_database(&dir, reject_shared) {
                Ok(()) | Err(Error::SeedMissing) => {}
                Err(Error::Sqlite(error))
                    if error.sqlite_extended_error_code()
                        == Some(ffi::SQLITE_READONLY_ROLLBACK) =>
                {
                    reject_shared(&open_database(&dir)?)?;
                }
                Err(Error::Sqlite(error)) if corrupt(error.sqlite_error_code()) => {}
                Err(error) => return Err(error),
            }
        }
        if kind.is_dir() {
            let lock = removal_lock(&dir, force)?;
            let backup = dir.with_file_name(format!(".deleting-{}", uuid::Uuid::new_v4()));
            move_to_backup(&dir, &backup, lock)?;
            drop(guard);
            remove_backup(&backup)?;
        } else {
            let _lock = if kind.is_symlink() && !force {
                match fs::metadata(&dir) {
                    Ok(meta) if meta.is_dir() => removal_lock(&dir, false)?,
                    Ok(_) => None,
                    Err(e) if e.kind() == io::ErrorKind::NotFound => None,
                    Err(e) => return Err(Error::Io(e)),
                }
            } else {
                None
            };
            #[cfg(windows)]
            use std::os::windows::fs::FileTypeExt;
            match kind {
                #[cfg(windows)]
                kind if kind.is_symlink_dir() => fs::remove_dir(dir),
                _ => fs::remove_file(dir),
            }
            .map_err(Error::Io)?;
        }
        Ok(DeleteReport {
            removed_symlink: kind.is_symlink(),
        })
    }

    /// Replace all experience with a fresh import of the seed and retained files.
    /// Symlinked personas cannot be reset, even with force.
    pub fn reset(
        home: &Home,
        id: &str,
        options: ResetOptions,
        cancel: &Cancel,
    ) -> Result<ResetReport> {
        // On Unix we can pin the original directory and verify its identity at
        // publication. Other platforms serialize the full reset instead.
        #[cfg(unix)]
        let (dir, kind, guard) = locked_target(home, id, shared_lock)?;
        #[cfg(not(unix))]
        let (dir, kind, guard) = locked_target(home, id, exclusive_lock)?;
        if kind.is_symlink() {
            return Err(Error::PersonaSymlink);
        }
        cancel.check()?;
        let db = open_database(&dir)?;
        reject_shared(&db)?;
        let seed = seed_from(&db)?;
        if !options.force && lease(&db)?.is_some() {
            return Err(Error::Leased);
        }
        drop(db);
        let (lock, backgrounds) = if options.drop_backgrounds {
            (
                removal_lock(&dir, options.force)?.map(std::sync::Arc::new),
                Vec::new(),
            )
        } else {
            let sdk = Psynive::open_existing(&dir)?;
            // Recheck after acquiring memory.db in case a worker just finished preparation.
            if !options.force {
                if lease(&sdk.db)?.is_some() {
                    return Err(Error::Leased);
                }
                check_knowledge_leases(&sdk.memory, cancel)?;
            }
            let backgrounds = sdk.all_backgrounds(cancel)?;
            (Some(sdk.memory), backgrounds)
        };
        let models = match fs::read(dir.join("models.json")) {
            Ok(bytes) => Some(bytes),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(Error::Io(e)),
        };
        #[cfg(unix)]
        let original = {
            let original = fs::File::open(&dir).map_err(Error::Io)?;
            drop(guard);
            original
        };
        let staging = stage(
            &home.dir().join("personas"),
            &seed,
            models.as_deref(),
            cancel,
            |sdk| sdk.restore_backgrounds(&backgrounds, cancel),
        )?;
        #[cfg(unix)]
        let guard = {
            use std::os::unix::fs::MetadataExt;
            let guard = exclusive_lock(&dir)?;
            let before = original.metadata().map_err(Error::Io)?;
            let current = target_metadata(&dir)?;
            if (before.dev(), before.ino()) != (current.dev(), current.ino()) {
                return Err(Error::Io(io::Error::other(
                    "persona directory changed during reset",
                )));
            }
            guard
        };
        cancel.check()?;
        let backup = dir.with_file_name(format!(".resetting-{id}-{}", uuid::Uuid::new_v4()));
        move_to_backup(&dir, &backup, lock)?;
        // Keep the exclusive guard through publication and any rollback.
        if let Err(error) = fs::rename(staging.path(), &dir) {
            if let Err(rollback) = fs::rename(&backup, &dir) {
                return Err(Error::Io(io::Error::other(format!(
                    "reset failed ({error}), rollback failed ({rollback}), original at {}",
                    backup.display()
                ))));
            }
            return Err(Error::Io(error));
        }
        let _ = staging.keep();
        drop(guard);
        remove_backup(&backup)?;
        let global_backgrounds = backgrounds
            .iter()
            .filter(|b| b.scope == BeliefScope::Global)
            .count();
        Ok(ResetReport {
            seed_name: seed.name,
            kept_models_json: models.is_some(),
            global_backgrounds,
            partner_backgrounds: backgrounds.len() - global_backgrounds,
        })
    }
}

impl Psynive {
    fn restore_backgrounds(&self, backgrounds: &[NewBackground], cancel: &Cancel) -> Result<()> {
        let ids = self.record_backgrounds(backgrounds, cancel)?;
        // Individual record_background calls can save multiple identical originals.
        // The bulk API returns the same ID for those, so restore the extra copies.
        let mut seen = HashSet::new();
        for (doc, id) in backgrounds.iter().zip(ids) {
            if !seen.insert(id) {
                self.record_background(&doc.scope, &doc.text, doc.occurred_at, None, cancel)?;
            }
        }
        Ok(())
    }

    fn all_backgrounds(&self, cancel: &Cancel) -> Result<Vec<NewBackground>> {
        let mut backgrounds = Vec::new();
        for (name, scope_id) in self.local_scopes(cancel)? {
            let owner = if name == "background" {
                BeliefScope::Global
            } else if let Some(partner) = name.strip_prefix("background-") {
                BeliefScope::Partner(partner.into())
            } else {
                continue;
            };
            let mut query = FindInput {
                scope_ids: vec![scope_id],
                limit: Some(100),
                ..Default::default()
            };
            loop {
                let page = self.memory.find(&query, cancel)?;
                for hit in page.hits {
                    let FindRecord::Memory(attributes) = hit.record else {
                        return Err(Error::Invalid("record"));
                    };
                    let item = self
                        .memory
                        .get(scope_id, attributes.input_id, cancel)?
                        .ok_or(Error::Invalid("background"))?;
                    backgrounds.push(NewBackground {
                        scope: owner.clone(),
                        text: item.body,
                        occurred_at: item.attributes.occurred_at,
                    });
                }
                if page.next_cursor.is_none() {
                    break;
                }
                query.cursor = page.next_cursor;
            }
        }
        // find returns newest first. Import older documents first.
        backgrounds.reverse();
        Ok(backgrounds)
    }
}
