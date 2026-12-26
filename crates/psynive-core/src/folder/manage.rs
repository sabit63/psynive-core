use super::{
    DeleteReport, NewBackground, Persona, PersonaTargetInfo, ResetOptions, ResetReport, database,
    exclusive_lock, open_database, require_memory, seed_from, seed_name, stage,
};
use crate::{BeliefScope, Cancel, Error, Home, LearningLeaseInfo, Psynive, Result};
use memnive_core::{Core, Error as MemoryError, FindInput, FindRecord};
use rusqlite::{Connection, ErrorCode, OpenFlags, ffi};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::{fs, io};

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
        // memnive-core exposes the underlying SQLite failure through the error source.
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
    /// Inspect even a damaged folder or dangling link without opening `memory.db`.
    ///
    /// # Errors
    /// Fails for an invalid ID, missing or inaccessible target, or incompatible schema.
    pub fn preview(home: &Home, id: &str) -> Result<PersonaTargetInfo> {
        Self::inspect(home, id, None)
    }

    /// Read-only preview that rejects a symlink or missing reset inputs before confirmation.
    ///
    /// # Errors
    /// Also fails for invalid IDs, inaccessible targets and unsupported schemas.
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
    ///
    /// # Errors
    /// Fails for invalid or shared targets, conflicting locks or leases, or filesystem errors.
    /// Cleanup can fail after the directory has been moved.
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
    ///
    /// # Errors
    /// Fails on cancellation, invalid targets, missing material, conflicting locks or leases,
    /// or failure to stage, replace or clean up the directory.
    pub fn reset(
        home: &Home,
        id: &str,
        options: ResetOptions,
        cancel: &Cancel,
    ) -> Result<ResetReport> {
        // On Unix we can pin the original directory and verify its identity at
        // publication. Other platforms serialize the full reset instead.
        #[cfg(unix)]
        let (dir, kind, guard) = locked_target(home, id, super::shared_lock)?;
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
