use crate::{BeliefId, Psynive, Result, TraceId, forget::delete_beliefs, history::version};
use rusqlite::{OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum AdminChange {
    DeleteBelief {
        belief_id: BeliefId,
    },
    RemoveSupport {
        belief_id: BeliefId,
        trace_id: TraceId,
    },
    RemoveCounter {
        belief_id: BeliefId,
        trace_id: TraceId,
    },
    /// Identifies the newer belief.
    RemoveReplacement {
        belief_id: BeliefId,
    },
    /// Identifies the exception belief, leaving both beliefs intact.
    RemoveException {
        belief_id: BeliefId,
    },
    RemoveValueEvidence {
        value_id: String,
        trace_id: TraceId,
    },
    ResetValue {
        value_id: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdminRejection {
    StaleVersion { expected: u64, actual: u64 },
    UnknownBelief,
    SeedBelief,
    NoSupport,
    OriginSupport,
    NoCounter,
    OriginCounter,
    NoReplacement,
    NoException,
    UnknownValue,
    NoValueLink,
    NoEvidence,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdminImpact {
    pub beliefs: Vec<BeliefId>,
    pub links: usize,
    pub replacements: usize,
    #[serde(default)]
    pub exceptions: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdminOutcome {
    Accepted {
        /// Current version for previews, committed version for applications.
        state_version: u64,
        impact: AdminImpact,
    },
    Rejected(AdminRejection),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdminEvent {
    pub state_version: u64,
    pub created_at: i64,
    pub change: AdminChange,
    pub impact: AdminImpact,
}

impl Psynive {
    /// Computes the effect at one snapshot without reserving the records.
    pub fn preview_admin_change(&self, change: &AdminChange) -> Result<AdminOutcome> {
        let tx = self.db.unchecked_transaction()?;
        let outcome = self.admin_plan(change, self.state_version()?)?;
        tx.commit()?;
        Ok(outcome)
    }

    /// Applies a host-selected change only at the version returned by the preview.
    pub fn apply_admin_change(
        &self,
        change: &AdminChange,
        base_version: u64,
    ) -> Result<AdminOutcome> {
        let tx = Transaction::new_unchecked(&self.db, TransactionBehavior::Immediate)?;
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
                    |r| Ok(r.get::<_, i64>(0)? as usize),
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
                    |r| Ok(r.get::<_, i64>(0)? as usize),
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
