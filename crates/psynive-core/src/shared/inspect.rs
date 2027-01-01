use super::{ScopePurpose, SharedPersona, parse_bindings, shared_scopes};
use crate::{
    Cancel, EffectiveLearningDirection, Error, LearningLeaseToken, LlmUsageInterval,
    LlmUsageSummary, Period, Psynive, Result, Seed, learning_direction,
};
use memnive_core::ScopeId;
use rusqlite::{Connection, OpenFlags, TransactionBehavior};
use std::path::Path;
use std::time::Duration;

/// Persona state for host access checks, read in one transaction.
#[derive(Debug, Clone, PartialEq)]
pub struct SharedAccessSnapshot {
    /// The imported seed.
    pub seed: Seed,
    /// All registered scopes and their purposes, across partners.
    pub bindings: Vec<(ScopeId, ScopePurpose)>,
    /// Whether any forgotten input still needs cleanup in the host store.
    pub has_uncleaned_forgetting: bool,
    /// Whether the requested partner has a turn awaiting text release.
    pub has_pending_release: bool,
    /// Present only when requested, including for a cleared direction.
    pub learning_direction: Option<EffectiveLearningDirection>,
}

fn with_shared_db<T>(
    dir: &Path,
    flags: OpenFlags,
    operation: impl FnOnce(&Connection, i32) -> Result<T>,
) -> Result<T> {
    let run = || -> Result<T> {
        // NOFOLLOW also rejects system aliases such as /var on macOS.
        // Resolve only ancestors, keeping the persona directory and file protected.
        let dir = match (dir.parent(), dir.file_name()) {
            (Some(parent), Some(name)) if !parent.as_os_str().is_empty() => {
                parent.canonicalize().map_err(Error::Io)?.join(name)
            }
            _ => dir.to_path_buf(),
        };
        let mut db = Connection::open_with_flags(
            dir.join("persona.db"),
            flags | OpenFlags::SQLITE_OPEN_NOFOLLOW | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        db.busy_timeout(Duration::from_secs(5))?;
        let read_only = flags.contains(OpenFlags::SQLITE_OPEN_READ_ONLY);
        let behavior = if read_only {
            TransactionBehavior::Deferred
        } else {
            db.pragma_update(None, "secure_delete", true)?;
            db.pragma_update(None, "synchronous", "FULL")?;
            TransactionBehavior::Immediate
        };
        let tx = db.transaction_with_behavior(behavior)?;
        let version = crate::check_schema(&tx, crate::SHARED_VERSION, read_only)?;
        let result = operation(&tx, version)?;
        tx.commit()?;
        Ok(result)
    };
    // SQLite diagnostics can include schema text or trigger messages.
    run().map_err(|error| match error {
        Error::Sqlite(e) => match e.sqlite_error() {
            Some(code) => Error::Sqlite(rusqlite::Error::SqliteFailure(*code, None)),
            None => Error::Invalid("persona.db"),
        },
        other => other,
    })
}

fn inspected_seed(db: &Connection, version: i32) -> Result<Seed> {
    if version == 0 {
        return Err(Error::SeedMissing);
    }
    Psynive::read_seed(db)
}

impl SharedPersona {
    /// Reads this persona's seed without opening the host store or resuming releases.
    ///
    /// # Errors
    /// Returns [`Error::SeedMissing`] when the database has no imported seed.
    pub fn inspect_seed(dir: &Path) -> Result<Seed> {
        with_shared_db(dir, OpenFlags::SQLITE_OPEN_READ_ONLY, inspected_seed)
    }

    /// Reads the icon without opening the host store or repairing older schemas.
    ///
    /// # Errors
    /// Fails if the database cannot be read or uses an unsupported schema.
    pub fn inspect_icon(dir: &Path) -> Result<Option<Vec<u8>>> {
        with_shared_db(dir, OpenFlags::SQLITE_OPEN_READ_ONLY, |db, _| {
            if !db.table_exists(None, "persona_icon")? {
                return Ok(None);
            }
            Psynive::read_icon(db)
        })
    }

    /// Reads access state from `persona.db` without opening the host store,
    /// migrating the database or resuming releases or forgetting.
    /// `has_pending_release` covers only `partner`. Another partner's pending
    /// release can still trigger recovery or [`Error::Leased`] on [`Self::open`].
    /// SQLite may update WAL read marks in `persona.db-shm`. Inspection leaves
    /// persona state, `persona.db` and existing WAL contents unchanged.
    ///
    /// # Errors
    /// Returns [`Error::SeedMissing`] for an empty, unversioned database or a
    /// missing seed. Fails for an invalid partner or binding, cancellation,
    /// an unsupported schema, an empty database file with a WAL or a read error.
    pub fn inspect_access(
        dir: &Path,
        partner: &str,
        include_direction: bool,
        cancel: &Cancel,
    ) -> Result<SharedAccessSnapshot> {
        Psynive::validate_partner_id(partner)?;
        cancel.check()?;
        // SQLite can discard a recovery WAL when opening a zero-length database.
        if dir
            .join("persona.db")
            .symlink_metadata()
            .map_err(Error::Io)?
            .len()
            == 0
            && dir.join("persona.db-wal").try_exists().map_err(Error::Io)?
        {
            return Err(Error::Invalid("persona.db"));
        }
        with_shared_db(dir, OpenFlags::SQLITE_OPEN_READ_ONLY, |db, version| {
            let seed = inspected_seed(db, version)?;
            let bindings = parse_bindings(shared_scopes(db, cancel)?)?;
            let (has_uncleaned_forgetting, has_pending_release) = db.query_row(
                "SELECT EXISTS (SELECT 1 FROM forgotten_input WHERE memory_cleaned = 0),
                        EXISTS (SELECT 1 FROM shared_turn
                                WHERE partner_id = ?1 AND text_state = 'releasing')",
                [partner],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            let learning_direction = if include_direction {
                Some(learning_direction::effective_direction(db, || {
                    Ok(seed.learning_direction.clone())
                })?)
            } else {
                None
            };
            cancel.check()?;
            Ok(SharedAccessSnapshot {
                seed,
                bindings,
                has_uncleaned_forgetting,
                has_pending_release,
                learning_direction,
            })
        })
    }

    /// Reads registered bindings without opening the host store or migrating `persona.db`.
    /// An empty, unversioned database has no bindings.
    ///
    /// # Errors
    /// Fails for an inaccessible database, unsupported schema, invalid name or repeated scope ID.
    pub fn inspect_scope_bindings(dir: &Path) -> Result<Vec<(ScopeId, ScopePurpose)>> {
        with_shared_db(dir, OpenFlags::SQLITE_OPEN_READ_ONLY, |db, version| {
            if version == 0 {
                return Ok(Vec::new());
            }
            parse_bindings(shared_scopes(db, &Cancel::new())?)
        })
    }

    /// Reads this persona's calls without resuming releases. See [`crate::Psynive::llm_usage`].
    ///
    /// # Errors
    /// Fails for an empty or reversed period, cancellation or a database read error.
    pub fn llm_usage(&self, period: Period, cancel: &Cancel) -> Result<Vec<LlmUsageSummary>> {
        self.0.llm_usage(period, cancel)
    }

    /// Reads interval totals without resuming releases. See [`crate::Psynive::llm_usage_by_interval`].
    ///
    /// # Errors
    /// Fails for invalid interval counts, non-increasing bounds, cancellation or a database
    /// read error.
    pub fn llm_usage_by_interval(
        &self,
        bounds: &[i64],
        cancel: &Cancel,
    ) -> Result<Vec<LlmUsageInterval>> {
        self.0.llm_usage_by_interval(bounds, cancel)
    }

    /// Reads [`Self::llm_usage`] from `persona.db` alone, without writing or resuming releases.
    /// An empty, unversioned database has no calls.
    ///
    /// # Errors
    /// Fails for an empty or reversed period, cancellation or a database read error.
    pub fn inspect_llm_usage(
        dir: &Path,
        period: Period,
        cancel: &Cancel,
    ) -> Result<Vec<LlmUsageSummary>> {
        cancel.check()?;
        with_shared_db(dir, OpenFlags::SQLITE_OPEN_READ_ONLY, |db, version| {
            crate::usage::summaries((version != 0).then_some(db), period, cancel)
        })
    }

    /// Reads [`Self::llm_usage_by_interval`] with the same safeguards as [`Self::inspect_llm_usage`].
    ///
    /// # Errors
    /// Fails for invalid interval counts, non-increasing bounds, cancellation or a database
    /// read error.
    pub fn inspect_llm_usage_by_interval(
        dir: &Path,
        bounds: &[i64],
        cancel: &Cancel,
    ) -> Result<Vec<LlmUsageInterval>> {
        cancel.check()?;
        with_shared_db(dir, OpenFlags::SQLITE_OPEN_READ_ONLY, |db, version| {
            crate::usage::intervals((version != 0).then_some(db), bounds, cancel)
        })
    }

    /// Releases only the matching lease without opening the host store or resuming releases.
    /// Returns `false` if the lease has already ended or been replaced.
    ///
    /// # Errors
    /// Returns `Error::Invalid("generation_id")` for a token from a different generation.
    /// Fails if `persona.db` cannot be read or updated or its schema is unsupported.
    pub fn abort_learning_lease(dir: &Path, token: &LearningLeaseToken) -> Result<bool> {
        with_shared_db(dir, OpenFlags::SQLITE_OPEN_READ_WRITE, |db, _| {
            token.abort(db)
        })
    }
}
