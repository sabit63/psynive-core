use crate::{BeliefId, Psynive, Result, Stance, TraceId, forget::delete_beliefs, history::version};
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

/// Confirmation for an administrative operation across database opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AdminVersion {
    generation_id: uuid::Uuid,
    state_version: u64,
}

impl AdminVersion {
    pub(crate) fn check(self, db: &rusqlite::Connection) -> Result<()> {
        crate::check_generation(db, self.generation_id)
    }
}

impl std::fmt::Display for AdminVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}@{}", self.state_version, self.generation_id)
    }
}

impl std::str::FromStr for AdminVersion {
    type Err = crate::Error;
    fn from_str(value: &str) -> Result<Self> {
        let invalid = || crate::Error::Invalid("admin version");
        let (version, generation) = value.split_once('@').ok_or_else(invalid)?;
        Ok(Self {
            generation_id: generation.parse().map_err(|_| invalid())?,
            state_version: version.parse().map_err(|_| invalid())?,
        })
    }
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

fn remove_evidence(
    shared: bool,
    tx: &Transaction<'_>,
    belief: BeliefId,
    trace: TraceId,
    stance: Stance,
) -> Result<()> {
    if shared {
        tx.execute(
            "INSERT INTO removed_piece_belief(trace_id, belief_id)
             SELECT t.trace_id, ?1 FROM experience_trace t
             JOIN shared_turn s ON s.utterance_id = t.input_id
             WHERE t.trace_id = ?2 AND t.reviewed_at IS NULL
               AND s.read_bytes > 0 AND s.text_state = 'present'",
            params![belief.0, trace.0],
        )?;
    }
    let deleted = tx.execute(
        "DELETE FROM belief_trace
         WHERE belief_id = ? AND trace_id = ? AND stance = ? AND origin = 0",
        params![belief.0, trace.0, stance.as_str()],
    )?;
    debug_assert_eq!(deleted, 1);
    Ok(())
}

impl Psynive {
    /// Computes the effect at one snapshot without reserving the records.
    ///
    /// # Errors
    /// Fails if the current version, targets or dependencies cannot be read.
    pub fn preview_admin_change(&self, change: &AdminChange) -> Result<AdminOutcome> {
        self.preview_admin_change_checked(change)
            .map(|(outcome, _)| outcome)
    }

    /// Returns the plan and its generation-bound confirmation in one snapshot.
    ///
    /// # Errors
    /// Fails if the generation, version or plan cannot be read.
    pub fn preview_admin_change_checked(
        &self,
        change: &AdminChange,
    ) -> Result<(AdminOutcome, AdminVersion)> {
        let tx = self.db.unchecked_transaction()?;
        let version = AdminVersion {
            generation_id: crate::generation(&tx)?,
            state_version: self.state_version()?,
        };
        let outcome = self.admin_plan(change, version.state_version)?;
        tx.commit()?;
        Ok((outcome, version))
    }

    /// Applies a correction on this open persona. Across opens use
    /// [`Self::apply_admin_change_checked`] to detect resets and ID reuse.
    ///
    /// # Errors
    /// Fails on an active learning lease or storage error.
    pub fn apply_admin_change(
        &self,
        change: &AdminChange,
        base_version: u64,
    ) -> Result<AdminOutcome> {
        self.apply_admin_change_checked(
            change,
            AdminVersion {
                generation_id: crate::generation(&self.db)?,
                state_version: base_version,
            },
        )
    }

    /// Applies only to the generation and version returned by the checked preview.
    ///
    /// # Errors
    /// Fails for another generation, an active learning lease or a storage error.
    pub fn apply_admin_change_checked(
        &self,
        change: &AdminChange,
        confirmation: AdminVersion,
    ) -> Result<AdminOutcome> {
        let tx = Transaction::new_unchecked(&self.db, TransactionBehavior::Immediate)?;
        confirmation.check(&tx)?;
        let base_version = confirmation.state_version;
        // Reclaim expired leases only if the correction commits.
        self.ensure_unleased()?;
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
                remove_evidence(self.shared, &tx, *belief_id, *trace_id, Stance::Support)?;
            }
            AdminChange::RemoveCounter {
                belief_id,
                trace_id,
            } => {
                remove_evidence(self.shared, &tx, *belief_id, *trace_id, Stance::Counter)?;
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
                self.detach_value(&tx, value_id, Some(*trace_id))?
            }
            AdminChange::ResetValue { value_id } => self.detach_value(&tx, value_id, None)?,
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

    fn detach_value(
        &self,
        tx: &Transaction<'_>,
        value: &str,
        trace: Option<TraceId>,
    ) -> Result<()> {
        let id = trace.map(|t| t.0);
        if self.shared {
            tx.execute(
                "INSERT INTO removed_piece_value(trace_id, value_id)
                SELECT v.trace_id, v.value_id FROM value_trace v
                JOIN experience_trace t USING(trace_id)
                JOIN shared_turn s ON s.utterance_id = t.input_id
                WHERE v.value_id = ?1 AND (?2 IS NULL OR v.trace_id = ?2)
                  AND t.reviewed_at IS NULL AND s.read_bytes > 0 AND s.text_state = 'present'",
                params![value, id],
            )?;
        }
        tx.execute(
            "DELETE FROM value_trace WHERE value_id = ?1 AND (?2 IS NULL OR trace_id = ?2)",
            params![value, id],
        )?;
        Ok(())
    }

    fn check_evidence(
        &self,
        belief_id: BeliefId,
        trace_id: TraceId,
        stance: Stance,
    ) -> Result<Option<AdminRejection>> {
        use AdminRejection::*;
        let origin = self
            .db
            .query_row(
                "SELECT origin FROM belief_trace
             WHERE belief_id = ? AND trace_id = ? AND stance = ?",
                params![belief_id.0, trace_id.0, stance.as_str()],
                |row| row.get(0),
            )
            .optional()?;
        Ok(match (origin, stance) {
            (None, Stance::Support) => Some(NoSupport),
            (None, Stance::Counter) => Some(NoCounter),
            (Some(true), Stance::Support) => Some(OriginSupport),
            (Some(true), Stance::Counter) => Some(OriginCounter),
            (Some(false), _) => None,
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
            }
            | AdminChange::RemoveCounter {
                belief_id,
                trace_id,
            } => {
                let stance = if matches!(change, AdminChange::RemoveSupport { .. }) {
                    Stance::Support
                } else {
                    Stance::Counter
                };
                if let Some(reason) = self.check_evidence(*belief_id, *trace_id, stance)? {
                    return Ok(Rejected(reason));
                }
                impact.links = 1;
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
