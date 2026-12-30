use crate::{BeliefId, Psynive, Result, TraceId, forget::delete_beliefs, history::version};
use rusqlite::{OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

/// Host-requested correction to learned state, leaving conversation originals intact.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum AdminChange {
    /// Delete a learned belief and any dependent beliefs.
    DeleteBelief {
        /// Root of the deletion cascade.
        belief_id: BeliefId,
    },
    /// Detach one supporting link added after creation.
    RemoveSupport {
        /// Belief whose evidence should change.
        belief_id: BeliefId,
        /// Utterance trace to detach.
        trace_id: TraceId,
    },
    /// Detach one opposing link added after creation.
    RemoveCounter {
        /// Belief whose evidence should change.
        belief_id: BeliefId,
        /// Utterance trace to detach.
        trace_id: TraceId,
    },
    /// Identifies the newer belief.
    RemoveReplacement {
        /// Belief that should stop replacing its predecessor.
        belief_id: BeliefId,
    },
    /// Identifies the exception belief, leaving both beliefs intact.
    RemoveException {
        /// Belief that should stop qualifying a rule.
        belief_id: BeliefId,
    },
    /// Detach a single trace from a seed value.
    RemoveValueEvidence {
        /// Identifier from the original seed.
        value_id: String,
        /// Evidence to remove regardless of stance.
        trace_id: TraceId,
    },
    /// Remove all accumulated evidence for a value.
    ResetValue {
        /// Identifier from the original seed.
        value_id: String,
    },
}

/// Reason a requested correction cannot be applied to the current state.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum AdminRejection {
    /// State changed after preview.
    StaleVersion {
        /// Version confirmed by the caller.
        expected: u64,
        /// Version observed during application.
        actual: u64,
    },
    /// Target belief no longer exists or was never created.
    UnknownBelief,
    /// The operation would modify a protected seed belief.
    SeedBelief,
    /// The trace does not support this belief.
    NoSupport,
    /// Support supplied at creation cannot be detached independently.
    OriginSupport,
    /// The trace is not counterevidence for this belief.
    NoCounter,
    /// Counterevidence supplied at creation cannot be detached independently.
    OriginCounter,
    /// The target does not replace another belief.
    NoReplacement,
    /// The target is not a recorded exception.
    NoException,
    /// No value in the seed has this identifier.
    UnknownValue,
    /// No link joins the selected value and trace.
    NoValueLink,
    /// The value already has no evidence to reset.
    NoEvidence,
}

/// Records that a correction would remove or has removed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdminImpact {
    /// Belief IDs selected for deletion, including dependents.
    pub beliefs: Vec<BeliefId>,
    /// Evidence links removed by the change.
    pub links: usize,
    /// Replacement relations removed.
    pub replacements: usize,
    /// Exception relations removed.
    #[serde(default)]
    pub exceptions: usize,
}

/// Decision for a preview or a version-checked application.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdminOutcome {
    /// The change is valid at the reported version.
    Accepted {
        /// Current version for previews, committed version for applications.
        state_version: u64,
        /// Deletions computed for this version.
        impact: AdminImpact,
    },
    /// State was left unchanged for the given reason.
    Rejected(AdminRejection),
}

/// Audit entry for a committed host correction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdminEvent {
    /// Version immediately after the change.
    pub state_version: u64,
    /// Commit time in Unix milliseconds.
    pub created_at: i64,
    /// Operation requested by the host.
    pub change: AdminChange,
    /// Records removed when the operation was applied.
    pub impact: AdminImpact,
}

impl Psynive {
    /// Computes the effect at one snapshot without reserving the records.
    ///
    /// # Errors
    /// Fails if the current version, targets or dependencies cannot be read.
    pub fn preview_admin_change(&self, change: &AdminChange) -> Result<AdminOutcome> {
        let tx = self.db.unchecked_transaction()?;
        let outcome = self.admin_plan(change, self.state_version()?)?;
        tx.commit()?;
        Ok(outcome)
    }

    /// Applies a host-selected change only at the version returned by the preview.
    ///
    /// # Errors
    /// Fails if the correction or audit entry cannot be persisted or the state cannot be read.
    /// Version conflicts are returned as rejections.
    pub fn apply_admin_change(
        &self,
        change: &AdminChange,
        base_version: u64,
    ) -> Result<AdminOutcome> {
        self.apply_admin_change_inner(change, base_version, false)
    }

    pub(crate) fn apply_admin_change_inner(
        &self,
        change: &AdminChange,
        base_version: u64,
        check_lease: bool,
    ) -> Result<AdminOutcome> {
        let tx = Transaction::new_unchecked(&self.db, TransactionBehavior::Immediate)?;
        if check_lease {
            // Reclaim expired leases only if the correction commits.
            self.ensure_unleased()?;
        }
        let actual = self.state_version()?;
        if actual != base_version {
            return Ok(AdminOutcome::Rejected(AdminRejection::StaleVersion {
                expected: base_version,
                actual,
            }));
        }
        let outcome = self.admin_plan(change, actual)?;
        let AdminOutcome::Accepted { impact, .. } = outcome else {
            return Ok(outcome);
        };
        match change {
            AdminChange::DeleteBelief { .. } => {
                let removed = delete_beliefs(&tx, &impact.beliefs, "[]")?;
                if !removed.sources.is_empty() {
                    self.consider_remaining_input(removed.sources)?;
                }
            }
            AdminChange::RemoveSupport {
                belief_id,
                trace_id,
            } => {
                let deleted = tx.execute(
                    "DELETE FROM belief_trace
                     WHERE belief_id = ? AND trace_id = ? AND stance = 'support' AND origin = 0",
                    params![belief_id.0, trace_id.0],
                )?;
                debug_assert_eq!(deleted, 1);
            }
            AdminChange::RemoveCounter {
                belief_id,
                trace_id,
            } => {
                let deleted = tx.execute(
                    "DELETE FROM belief_trace
                     WHERE belief_id = ? AND trace_id = ? AND stance = 'counter' AND origin = 0",
                    params![belief_id.0, trace_id.0],
                )?;
                debug_assert_eq!(deleted, 1);
            }
            AdminChange::RemoveReplacement { belief_id } => {
                tx.execute(
                    "DELETE FROM belief_replacement WHERE belief_id = ?",
                    [belief_id.0],
                )?;
            }
            AdminChange::RemoveException { belief_id } => {
                let rule_id: i64 = tx.query_row(
                    "DELETE FROM belief_exception WHERE belief_id = ? RETURNING rule_id",
                    [belief_id.0],
                    |row| row.get(0),
                )?;
                // Exceptions created from counterevidence may never have been asked about.
                tx.execute(
                    "INSERT OR IGNORE INTO consolidation_recognition(rule_id, belief_id) VALUES (?, ?)",
                    params![rule_id, belief_id.0],
                )?;
            }
            AdminChange::RemoveValueEvidence { value_id, trace_id } => {
                let deleted = tx.execute(
                    "DELETE FROM value_trace WHERE value_id = ? AND trace_id = ?",
                    params![value_id, trace_id.0],
                )?;
                debug_assert_eq!(deleted, 1);
            }
            AdminChange::ResetValue { value_id } => {
                tx.execute("DELETE FROM value_trace WHERE value_id = ?", [value_id])?;
            }
        }
        let raw_version = self.advance_version()?;
        let state_version = version(raw_version)?;
        tx.execute(
            "INSERT INTO admin_event(state_version, created_at, change_json)
             VALUES (?, CAST(round(unixepoch('subsec') * 1000) AS INTEGER), ?)",
            params![raw_version, serde_json::to_string(&(change, &impact))?],
        )?;
        tx.commit()?;
        self.truncate_wal_after_delete();
        Ok(AdminOutcome::Accepted {
            state_version,
            impact,
        })
    }

    fn admin_plan(&self, change: &AdminChange, state_version: u64) -> Result<AdminOutcome> {
        use AdminOutcome::Rejected;
        use AdminRejection::*;
        let mut impact = AdminImpact {
            beliefs: Vec::new(),
            links: 0,
            replacements: 0,
            exceptions: 0,
        };
        if let AdminChange::DeleteBelief { belief_id }
        | AdminChange::RemoveSupport { belief_id, .. }
        | AdminChange::RemoveCounter { belief_id, .. }
        | AdminChange::RemoveReplacement { belief_id }
        | AdminChange::RemoveException { belief_id } = change
        {
            let seed = self
                .db
                .query_row(
                    "SELECT is_seed FROM belief WHERE belief_id = ?",
                    [belief_id.0],
                    |r| r.get(0),
                )
                .optional()?;
            let reject_seed = matches!(
                change,
                AdminChange::DeleteBelief { .. }
                    | AdminChange::RemoveReplacement { .. }
                    | AdminChange::RemoveException { .. }
            );
            match seed {
                None => return Ok(Rejected(UnknownBelief)),
                Some(true) if reject_seed => return Ok(Rejected(SeedBelief)),
                Some(_) => {}
            }
        }
        match change {
            AdminChange::DeleteBelief { belief_id } => {
                impact.beliefs = self.beliefs_to_delete("[]", &[*belief_id])?;
                (impact.links, impact.replacements, impact.exceptions) =
                    self.deletion_counts(&impact.beliefs)?;
            }
            AdminChange::RemoveSupport {
                belief_id,
                trace_id,
            } => {
                let origin = self
                    .db
                    .query_row(
                        "SELECT origin FROM belief_trace
                         WHERE belief_id = ? AND trace_id = ? AND stance = 'support'",
                        params![belief_id.0, trace_id.0],
                        |r| r.get(0),
                    )
                    .optional()?;
                match origin {
                    None => return Ok(Rejected(NoSupport)),
                    Some(true) => return Ok(Rejected(OriginSupport)),
                    Some(false) => impact.links = 1,
                }
            }
            AdminChange::RemoveCounter {
                belief_id,
                trace_id,
            } => {
                let origin = self
                    .db
                    .query_row(
                        "SELECT origin FROM belief_trace
                         WHERE belief_id = ? AND trace_id = ? AND stance = 'counter'",
                        params![belief_id.0, trace_id.0],
                        |r| r.get(0),
                    )
                    .optional()?;
                match origin {
                    None => return Ok(Rejected(NoCounter)),
                    Some(true) => return Ok(Rejected(OriginCounter)),
                    Some(false) => impact.links = 1,
                }
            }
            AdminChange::RemoveReplacement { belief_id } => {
                impact.replacements = self.db.query_row(
                    "SELECT count(*) FROM belief_replacement WHERE belief_id = ?",
                    [belief_id.0],
                    |r| crate::read_usize(r, 0),
                )?;
                if impact.replacements == 0 {
                    return Ok(Rejected(NoReplacement));
                }
            }
            AdminChange::RemoveException { belief_id } => {
                if self.belief_exception_of(*belief_id)?.is_none() {
                    return Ok(Rejected(NoException));
                }
                impact.exceptions = 1;
            }
            AdminChange::RemoveValueEvidence { value_id, trace_id } => {
                if !self.seed()?.values.iter().any(|v| v.id == *value_id) {
                    return Ok(Rejected(UnknownValue));
                }
                let exists = self
                    .db
                    .query_row(
                        "SELECT 1 FROM value_trace WHERE value_id = ? AND trace_id = ?",
                        params![value_id, trace_id.0],
                        |_| Ok(()),
                    )
                    .optional()?;
                if exists.is_none() {
                    return Ok(Rejected(NoValueLink));
                }
                impact.links = 1;
            }
            AdminChange::ResetValue { value_id } => {
                if !self.seed()?.values.iter().any(|v| v.id == *value_id) {
                    return Ok(Rejected(UnknownValue));
                }
                impact.links = self.db.query_row(
                    "SELECT count(*) FROM value_trace WHERE value_id = ?",
                    [value_id],
                    |r| crate::read_usize(r, 0),
                )?;
                if impact.links == 0 {
                    return Ok(Rejected(NoEvidence));
                }
            }
        }
        Ok(AdminOutcome::Accepted {
            state_version,
            impact,
        })
    }

    /// Lists committed changes in version order, without belief or utterance text.
    ///
    /// # Errors
    /// Fails if stored corrections cannot be read or decoded.
    pub fn list_admin_events(&self) -> Result<Vec<AdminEvent>> {
        let mut stmt = self.db.prepare(
            "SELECT state_version, created_at, change_json FROM admin_event ORDER BY state_version",
        )?;
        let mut rows = stmt.query([])?;
        let mut events = Vec::new();
        while let Some(row) = rows.next()? {
            events.push(AdminEvent::from_row(row)?);
        }
        Ok(events)
    }
}

impl AdminEvent {
    pub(crate) fn from_row(row: &rusqlite::Row<'_>) -> Result<Self> {
        let (change, impact) = serde_json::from_str(&row.get::<_, String>("change_json")?)?;
        Ok(Self {
            state_version: version(row.get("state_version")?)?,
            created_at: row.get("created_at")?,
            change,
            impact,
        })
    }
}
