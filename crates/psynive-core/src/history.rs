use crate::{BeliefId, Error, Link, ProposalId, ProposedScope, Psynive, Result, Stance, TraceId};
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};

/// One committed review or forgetting operation in version order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvolutionEvent {
    /// Persona version resulting from this operation.
    pub state_version: u64,
    /// Partner whose experience was processed.
    pub partner_id: String,
    /// Event time in Unix milliseconds.
    pub created_at: i64,
    /// Recorded changes or removal counts.
    pub kind: EventKind,
}

/// Audit payload for a partner's change in state.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum EventKind {
    /// A review was accepted, possibly without new beliefs.
    Proposal {
        /// Idempotency identifier of the applied proposal.
        proposal_id: ProposalId,
        /// Traces marked reviewed by this proposal.
        reviewed_trace_ids: Vec<TraceId>,
        /// Changes in application order.
        changes: Vec<Change>,
    },
    /// Originals and dependent state were selected for removal.
    Forget {
        /// Number of original inputs selected.
        inputs: u64,
        /// Number of traces removed.
        traces: u64,
        /// Number of beliefs removed, including dependents.
        beliefs: u64,
        /// Number of evidence links removed.
        links: u64,
    },
}

#[derive(Serialize, Deserialize)]
pub(crate) struct ForgetCounts {
    #[serde(default)]
    pub inputs: u64,
    pub traces: u64,
    pub beliefs: u64,
    pub links: u64,
}

/// Historical effect of one operation in an accepted proposal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum Change {
    /// A new statement entered the belief store.
    BeliefCreated {
        /// Identifier assigned at creation.
        belief_id: BeliefId,
        /// Audience relative to the event's partner.
        scope: ProposedScope,
        /// Earlier belief targeted for replacement, if any.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        replaces: Option<BeliefId>,
        /// Evidence recorded at creation.
        links: Vec<Link>,
    },
    /// Additional evidence was attached to an existing statement.
    BeliefLinked {
        /// Belief receiving the new evidence.
        belief_id: BeliefId,
        /// Contributions added by this operation.
        links: Vec<Link>,
    },
    /// A value received evidence from this review.
    ValueLinked {
        /// Seed identifier of the affected value.
        value_id: String,
        /// Contributions added by this operation.
        links: Vec<Link>,
    },
    /// A partner belief was closed.
    BeliefArchived {
        /// Identifier of the archived statement.
        belief_id: BeliefId,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "Stance")]
pub(crate) enum StoredStance {
    Support,
    Counter,
}

pub(crate) fn version(value: i64) -> Result<u64> {
    value
        .try_into()
        .map_err(|_| Error::Invalid("state_version"))
}

impl Psynive {
    /// Returns the current version, or [`Error::SeedMissing`] before seed import.
    ///
    /// # Errors
    /// Fails for a missing seed, unreadable row or invalid stored version.
    pub fn state_version(&self) -> Result<u64> {
        let value = self
            .db
            .query_row(
                "SELECT state_version FROM persona WHERE id = 1",
                [],
                |row| row.get(0),
            )
            .optional()?
            .ok_or(Error::SeedMissing)?;
        version(value)
    }

    pub(crate) fn advance_version(&self) -> Result<i64> {
        Ok(self.db.query_row(
            "UPDATE persona SET state_version = state_version + 1 WHERE id = 1 RETURNING state_version",
            [], |row| row.get(0),
        )?)
    }

    /// Counts proposal and forget events without loading their contents.
    ///
    /// # Errors
    /// Fails if the count cannot be read or represented as a platform size.
    pub fn evolution_event_count(&self) -> Result<usize> {
        let count: i64 = self
            .db
            .query_row("SELECT count(*) FROM evolution_event", [], |row| row.get(0))?;
        usize::try_from(count).map_err(|_| Error::Invalid("evolution_event_count"))
    }

    /// Returns proposal and forget events in application order.
    ///
    /// # Errors
    /// Fails if event rows cannot be read or their payloads cannot be decoded.
    pub fn list_evolution_events(&self) -> Result<Vec<EvolutionEvent>> {
        let mut stmt = self.db.prepare(
            "SELECT proposal_id, state_version, partner_id, created_at, reviewed_json, changes_json, forget_json
             FROM evolution_event ORDER BY state_version",
        )?;
        let mut rows = stmt.query([])?;
        let mut events = Vec::new();
        while let Some(row) = rows.next()? {
            events.push(EvolutionEvent::from_row(row)?);
        }
        Ok(events)
    }
}

impl EvolutionEvent {
    pub(crate) fn from_row(row: &rusqlite::Row<'_>) -> Result<Self> {
        Ok(Self {
            kind: match row.get::<_, Option<[u8; 16]>>("proposal_id")? {
                Some(id) => EventKind::Proposal {
                    proposal_id: ProposalId(uuid::Uuid::from_bytes(id)),
                    reviewed_trace_ids: serde_json::from_str(
                        &row.get::<_, String>("reviewed_json")?,
                    )?,
                    changes: serde_json::from_str(&row.get::<_, String>("changes_json")?)?,
                },
                None => {
                    let ForgetCounts {
                        inputs,
                        traces,
                        beliefs,
                        links,
                    } = serde_json::from_str(&row.get::<_, String>("forget_json")?)?;
                    EventKind::Forget {
                        inputs,
                        traces,
                        beliefs,
                        links,
                    }
                }
            },
            state_version: version(row.get("state_version")?)?,
            partner_id: row.get("partner_id")?,
            created_at: row.get("created_at")?,
        })
    }
}
