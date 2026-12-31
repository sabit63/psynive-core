use crate::{Error, Psynive, Result, history::version};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};

/// How the current guidance was selected, even when the seed has no direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LearningDirectionSource {
    /// Follow the immutable seed.
    Seed,
    /// Use an explicit host statement.
    Override,
    /// Suppress guidance regardless of the seed.
    Cleared,
}

impl LearningDirectionSource {
    /// Stable lowercase name used in storage and inspection.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Seed => "seed",
            Self::Override => "override",
            Self::Cleared => "cleared",
        }
    }
}

/// Reply and ordinary merge guidance at a single persona snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveLearningDirection {
    /// Pass this persona-wide version as the next update's `base_version`.
    pub state_version: u64,
    /// Resolved text, absent for a cleared direction or an undirected seed.
    pub statement: Option<String>,
    /// Distinguishes an explicit choice from a matching seed value.
    pub source: LearningDirectionSource,
    /// Number of direction changes, including resets, initially zero.
    pub revision: u64,
    /// Unix milliseconds of the last change, absent before the first change.
    pub updated_at: Option<i64>,
}

/// Kind of committed direction change. The audit trail omits the text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LearningDirectionAction {
    /// Install or replace an override.
    Set,
    /// Disable guidance.
    Clear,
    /// Resume following the seed.
    Reset,
}

impl LearningDirectionAction {
    /// Stable lowercase action name used in history.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Set => "set",
            Self::Clear => "clear",
            Self::Reset => "reset",
        }
    }
}

/// Result of a version-checked direction update.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use]
pub enum LearningDirectionOutcome {
    /// The requested choice is now in effect.
    Accepted {
        /// Persona-wide version after the operation.
        state_version: u64,
        /// Direction revision after the operation.
        revision: u64,
        /// False for an identical stored choice, which leaves both counters and history intact.
        changed: bool,
    },
    /// The update was rejected before checking for an identical choice.
    StaleVersion {
        /// Version supplied by the caller.
        expected: u64,
        /// Version observed during the transaction.
        actual: u64,
    },
}

/// Text-free audit entry for a change to the persona's direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LearningDirectionEvent {
    /// Persona-wide version immediately after the change.
    pub state_version: u64,
    /// Commit time in Unix milliseconds.
    pub created_at: i64,
    /// Operation requested by the host.
    pub action: LearningDirectionAction,
    /// Direction revision immediately after the change.
    pub revision: u64,
}

fn direction_revision(raw: i64) -> Result<u64> {
    raw.try_into()
        .map_err(|_| Error::Invalid("learning_direction.revision"))
}

impl LearningDirectionEvent {
    pub(crate) fn from_row(row: &rusqlite::Row<'_>) -> Result<Self> {
        Ok(Self {
            state_version: version(row.get("state_version")?)?,
            created_at: row.get("created_at")?,
            action: match row.get::<_, String>("action")?.as_str() {
                "set" => LearningDirectionAction::Set,
                "clear" => LearningDirectionAction::Clear,
                "reset" => LearningDirectionAction::Reset,
                _ => return Err(Error::Invalid("learning_direction_event.action")),
            },
            revision: direction_revision(row.get("revision")?)?,
        })
    }
}

pub(crate) fn effective_direction(
    db: &Connection,
    seed_direction: impl FnOnce() -> Result<Option<String>>,
) -> Result<EffectiveLearningDirection> {
    // Older stores acquire the override table on their next writable open.
    let sql = if db.table_exists(None, "learning_direction_override")? {
        "SELECT p.state_version, coalesce(d.mode, 'seed'), d.statement,
                coalesce(d.revision, 0), d.updated_at
         FROM persona p LEFT JOIN learning_direction_override d ON d.id = p.id
         WHERE p.id = 1"
    } else {
        "SELECT state_version, 'seed', NULL, 0, NULL FROM persona WHERE id = 1"
    };
    let mut query = db.prepare_cached(sql)?;
    let mut rows = query.query([])?;
    let row = rows.next()?.ok_or(Error::SeedMissing)?;
    use LearningDirectionSource::*;
    let (source, statement) = match row.get::<_, String>(1)?.as_str() {
        "seed" => (Seed, seed_direction()?),
        "override" => (Override, Some(row.get(2)?)),
        "cleared" => (Cleared, None),
        _ => return Err(Error::Invalid("learning_direction_override.mode")),
    };
    Ok(EffectiveLearningDirection {
        state_version: version(row.get(0)?)?,
        statement,
        source,
        revision: direction_revision(row.get(3)?)?,
        updated_at: row.get(4)?,
    })
}

impl Psynive {
    /// Checks seed or override text without opening a persona. Multiple lines are allowed.
    ///
    /// # Errors
    /// Rejects blank text, NUL and more than 2,000 Unicode scalar values.
    pub fn validate_learning_direction(statement: &str) -> Result<()> {
        if statement.trim().is_empty()
            || statement.contains('\0')
            || statement.chars().count() > 2000
        {
            return Err(Error::Invalid("learning_direction"));
        }
        Ok(())
    }

    /// Reads the effective direction and the version to use when changing it.
    ///
    /// # Errors
    /// Fails for a missing seed or unreadable persona state.
    pub fn effective_learning_direction(&self) -> Result<EffectiveLearningDirection> {
        effective_direction(&self.db, || Ok(self.seed_ref()?.learning_direction.clone()))
    }

    /// Overrides the direction for future replies and ordinary merges.
    /// Use the version from [`Self::effective_learning_direction`]. Setting the seed
    /// text explicitly still counts as a change when following the seed.
    /// Changes apply prospectively. Already considered inputs stay closed
    /// until candidates, rules or backing units change.
    ///
    /// # Errors
    /// Rejects blank text, NUL and more than 2,000 Unicode scalar values.
    /// Also fails for an active learning lease or a store error.
    pub fn set_learning_direction(
        &self,
        statement: &str,
        base_version: u64,
    ) -> Result<LearningDirectionOutcome> {
        Self::validate_learning_direction(statement)?;
        self.write_learning_direction(LearningDirectionAction::Set, Some(statement), base_version)
    }

    /// Disables guidance even when the seed supplies it. This applies prospectively.
    /// Already considered inputs stay closed until candidates, rules or backing units change.
    ///
    /// # Errors
    /// Fails for an active learning lease or a store error.
    pub fn clear_learning_direction(&self, base_version: u64) -> Result<LearningDirectionOutcome> {
        self.write_learning_direction(LearningDirectionAction::Clear, None, base_version)
    }

    /// Resumes following the seed, preserving the revision sequence. This applies prospectively.
    /// Already considered inputs stay closed until candidates, rules or backing units change.
    ///
    /// # Errors
    /// Fails for an active learning lease or a store error.
    pub fn reset_learning_direction(&self, base_version: u64) -> Result<LearningDirectionOutcome> {
        self.write_learning_direction(LearningDirectionAction::Reset, None, base_version)
    }

    fn write_learning_direction(
        &self,
        action: LearningDirectionAction,
        statement: Option<&str>,
        base_version: u64,
    ) -> Result<LearningDirectionOutcome> {
        let tx = Transaction::new_unchecked(&self.db, TransactionBehavior::Immediate)?;
        self.ensure_unleased()?;
        let actual = self.state_version()?;
        if actual != base_version {
            return Ok(LearningDirectionOutcome::StaleVersion {
                expected: base_version,
                actual,
            });
        }
        let source = match action {
            LearningDirectionAction::Set => LearningDirectionSource::Override,
            LearningDirectionAction::Clear => LearningDirectionSource::Cleared,
            LearningDirectionAction::Reset => LearningDirectionSource::Seed,
        };
        let (unchanged, revision) = tx.query_row(
            "SELECT mode = ? AND statement IS ?, revision FROM learning_direction_override WHERE id = 1",
            params![source.as_str(), statement],
            |row| Ok((row.get::<_, bool>(0)?, row.get::<_, i64>(1)?)),
        ).optional()?.unwrap_or((source == LearningDirectionSource::Seed, 0));
        if unchanged {
            return Ok(LearningDirectionOutcome::Accepted {
                state_version: actual,
                revision: direction_revision(revision)?,
                changed: false,
            });
        }
        let revision = revision
            .checked_add(1)
            .ok_or(Error::Invalid("learning_direction.revision"))?;
        let created_at: i64 = tx.query_row(
            "INSERT INTO learning_direction_override(id, mode, statement, revision, updated_at)
             VALUES (1, ?, ?, ?, CAST(round(unixepoch('subsec') * 1000) AS INTEGER))
             ON CONFLICT(id) DO UPDATE SET mode = excluded.mode, statement = excluded.statement,
                revision = excluded.revision, updated_at = excluded.updated_at
             RETURNING updated_at",
            params![source.as_str(), statement, revision],
            |row| row.get(0),
        )?;
        tx.execute(
            "DELETE FROM consolidation_truncation WHERE kind = 'merge'",
            [],
        )?;
        let state_version = self.advance_version()?;
        tx.execute(
            "INSERT INTO learning_direction_event(state_version, created_at, action, revision)
             VALUES (?, ?, ?, ?)",
            params![state_version, created_at, action.as_str(), revision],
        )?;
        let outcome = LearningDirectionOutcome::Accepted {
            state_version: version(state_version)?,
            revision: direction_revision(revision)?,
            changed: true,
        };
        tx.commit()?;
        self.truncate_wal_after_delete();
        Ok(outcome)
    }

    /// Lists committed changes in ascending state version, without historical text.
    ///
    /// # Errors
    /// Fails if the audit rows cannot be read or decoded.
    pub fn list_learning_direction_events(&self) -> Result<Vec<LearningDirectionEvent>> {
        let mut query = self.db.prepare(
            "SELECT state_version, created_at, action, revision FROM learning_direction_event ORDER BY state_version",
        )?;
        let mut rows = query.query([])?;
        let mut events = Vec::new();
        while let Some(row) = rows.next()? {
            events.push(LearningDirectionEvent::from_row(row)?);
        }
        Ok(events)
    }
}
