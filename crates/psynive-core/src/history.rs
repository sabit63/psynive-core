use crate::{BeliefId, Error, Link, ProposalId, ProposedScope, Psynive, Result, Stance, TraceId};
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvolutionEvent {
    pub state_version: u64,
    pub partner_id: String,
    pub created_at: i64,
    pub kind: EventKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EventKind {
    Proposal {
        proposal_id: ProposalId,
        reviewed_trace_ids: Vec<TraceId>,
        changes: Vec<Change>,
    },
    Forget {
        inputs: u64,
        traces: u64,
        beliefs: u64,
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Change {
    BeliefCreated {
        belief_id: BeliefId,
        scope: ProposedScope,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        replaces: Option<BeliefId>,
        links: Vec<Link>,
    },
    BeliefLinked {
        belief_id: BeliefId,
        links: Vec<Link>,
    },
    ValueLinked {
        value_id: String,
        links: Vec<Link>,
    },
    BeliefArchived {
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
    pub fn evolution_event_count(&self) -> Result<usize> {
        let count: i64 = self
            .db
            .query_row("SELECT count(*) FROM evolution_event", [], |row| row.get(0))?;
        usize::try_from(count).map_err(|_| Error::Invalid("evolution_event_count"))
    }

    /// Returns proposal and forget events in application order.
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
