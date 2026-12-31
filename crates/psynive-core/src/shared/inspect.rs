use super::{ScopePurpose, SharedPersona, parse_bindings, shared_scopes};
use crate::{
    Cancel, Error, LearningLeaseToken, LlmUsageInterval, LlmUsageSummary, Period, Result, Seed,
};
use memnive_core::ScopeId;
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior};
use std::path::Path;
use std::time::Duration;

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

impl SharedPersona {
    /// Reads this persona's seed without opening the host store or resuming releases.
    ///
    /// # Errors
    /// Returns [`Error::SeedMissing`] when the database has no imported seed.
    pub fn inspect_seed(dir: &Path) -> Result<Seed> {
        with_shared_db(dir, OpenFlags::SQLITE_OPEN_READ_ONLY, |db, version| {
            if version == 0 {
                return Err(Error::SeedMissing);
            }
            let json: String = db
                .query_row("SELECT seed_json FROM persona WHERE id = 1", [], |row| {
                    row.get(0)
                })
                .optional()?
                .ok_or(Error::SeedMissing)?;
            Ok(serde_json::from_str(&json)?)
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
