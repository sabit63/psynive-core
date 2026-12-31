use crate::{BeliefId, Cancel, Change, InputId, Psynive, Result, Stance, TraceId};
use rusqlite::{OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    fmt,
};

/// Evidence to attach to a belief or value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Link {
    /// Trace of the partner's original utterance.
    pub trace_id: TraceId,
    /// Direction of the contribution.
    #[serde(with = "crate::history::StoredStance")]
    pub stance: Stance,
}

/// Intended audience relative to the partner under review.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProposedScope {
    /// Propose a belief across partners.
    Global,
    /// Restrict the belief to the partner under review.
    Partner,
}

/// One ordered change in a review proposal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Operation {
    /// Introduce a statement with initial evidence.
    CreateBelief {
        /// Audience of the new statement.
        scope: ProposedScope,
        /// Single line of 1 to 500 characters after trimming.
        statement: String,
        /// An open, non-seed belief belonging to the same partner.
        replaces: Option<BeliefId>,
        /// Initial evidence, including at least one supporting trace.
        links: Vec<Link>,
    },
    /// Evidence for a partner belief must belong to that belief's partner.
    LinkBelief {
        /// Open belief to receive evidence.
        belief_id: BeliefId,
        /// Additional evidence distinct from existing links.
        links: Vec<Link>,
    },
    /// Attach reviewed traces to a revisable value.
    LinkValue {
        /// Identifier from the seed.
        value_id: String,
        /// Contributions drawn from this review.
        links: Vec<Link>,
    },
    /// Close an unestablished partner belief.
    ArchiveBelief {
        /// Target to exclude from future context and linking.
        belief_id: BeliefId,
    },
}

/// Identifier shared by retries of one logical proposal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ProposalId(pub uuid::Uuid);

impl ProposalId {
    /// Generates a fresh random identifier for a new proposal.
    pub fn new() -> Self {
        Self(uuid::Uuid::new_v4())
    }
}

impl Default for ProposalId {
    fn default() -> Self {
        Self::new()
    }
}

/// An ordered set of operations reviewing one partner's pending traces.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Proposal {
    /// Reuse only for retries. An applied ID always returns its original result.
    pub id: ProposalId,
    /// State version read before assembling the proposal.
    pub base_version: u64,
    /// Only these traces are marked reviewed. Belief links may reference other traces.
    pub reviewed_trace_ids: Vec<TraceId>,
    /// Conversation inputs read while assembling the proposal. Forgetting one removes the
    /// beliefs this proposal created and the evidence it linked to beliefs and values.
    pub read_inputs: Vec<InputId>,
    /// Changes to validate and apply in order.
    pub operations: Vec<Operation>,
}

/// Decision returned for an attempted proposal, including retries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApplyOutcome {
    /// The proposal was committed or its earlier result was recovered.
    Applied {
        /// IDs created at application time. They may no longer exist and are never reused.
        created: Vec<BeliefId>,
    },
    /// The proposal was declined without applying its changes.
    Rejected(Rejection),
}

/// Reason a learning result could not be applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Rejection {
    /// The learning reservation is no longer valid.
    LeaseLost,
    /// The stored state changed during preparation.
    StaleVersion {
        /// Version used for preparation.
        expected: u64,
        /// Version found when committing.
        actual: u64,
    },
    /// No traces were selected for review.
    EmptyReview,
    /// A trace appears twice in the review list.
    DuplicateReviewTrace,
    /// A referenced trace is absent.
    MissingTrace,
    /// A selected trace has already been processed.
    AlreadyReviewed,
    /// The review spans multiple partners.
    MixedPartners,
    /// The trimmed statement is empty, exceeds 500 characters or spans lines.
    InvalidStatement,
    /// A new belief lacks a supporting trace.
    MissingSupport,
    /// A trace would be linked twice to the same target.
    DuplicateLink,
    /// A belief or trace belongs to another partner.
    WrongPartner,
    /// The seed contains no such value.
    MissingValue,
    /// The value cannot accept evidence.
    HardBoundary,
    /// Value evidence was not selected for review.
    TraceOutsideReview,
    /// A referenced belief is absent.
    MissingBelief,
    /// The target belief no longer accepts evidence.
    ClosedBelief,
    /// A seed belief cannot be replaced.
    ReplacesSeed,
    /// Replacement requires two beliefs belonging to the same partner.
    ReplacesOutOfScope,
    /// Seed beliefs cannot be archived.
    SeedBelief,
    /// Established beliefs cannot be archived by review.
    EstablishedBelief,
    /// Global beliefs cannot be archived by review.
    GlobalBelief,
    /// Evidence does not meet the required backing threshold.
    InsufficientBacking,
    /// An evidence operation supplied no links.
    EmptyLinks,
    /// A trace has lost its original utterance.
    MissingUtterance,
    /// An input listed as read is unavailable in this partner's conversation.
    MissingReadInput,
    /// The prepared material changed or is no longer pending.
    StaleMaterial,
}

impl std::error::Error for Rejection {}

impl fmt::Display for Rejection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::LeaseLost => "learning lease lost",
            Self::StaleVersion { expected, actual } => {
                return write!(
                    f,
                    "stale state version: expected {expected}, actual {actual}"
                );
            }
            Self::EmptyReview => "no traces selected for review",
            Self::DuplicateReviewTrace => "a trace was selected for review twice",
            Self::MissingTrace => "trace does not exist",
            Self::AlreadyReviewed => "a selected trace was already reviewed",
            Self::MixedPartners => "selected traces belong to different partners",
            Self::InvalidStatement => {
                "trimmed statement must contain 1 to 500 characters and no line breaks"
            }
            Self::MissingSupport => "a new belief needs at least one supporting trace",
            Self::DuplicateLink => "trace already linked to this belief or value",
            Self::WrongPartner => {
                "belief or trace belongs to a different partner than the proposal"
            }
            Self::MissingValue => "value is not in the seed",
            Self::HardBoundary => "cannot link evidence to a hard boundary",
            Self::TraceOutsideReview => "value evidence must be selected for review",
            Self::MissingBelief => "belief does not exist",
            Self::ClosedBelief => "belief is closed",
            Self::ReplacesSeed => "cannot replace a seed belief",
            Self::ReplacesOutOfScope => "replacement requires two beliefs for the same partner",
            Self::SeedBelief => "cannot archive a seed belief",
            Self::GlobalBelief => "cannot archive a global belief",
            Self::InsufficientBacking => "insufficient backing",
            Self::EstablishedBelief => "cannot archive an established belief",
            Self::EmptyLinks => "no links supplied",
            Self::MissingUtterance => "trace has no original utterance in memory",
            Self::MissingReadInput => {
                "read input is not an original in this partner's conversation"
            }
            Self::StaleMaterial => "material changed or is no longer pending",
        })
    }
}

fn applied(changes: &[Change]) -> ApplyOutcome {
    let created = changes
        .iter()
        .filter_map(|change| match change {
            Change::BeliefCreated { belief_id, .. } => Some(*belief_id),
            _ => None,
        })
        .collect();
    ApplyOutcome::Applied { created }
}

impl Psynive {
    /// Applies all operations atomically. Rejection leaves the selected traces pending.
    ///
    /// # Errors
    /// Returns [`crate::Error::SeedMissing`] if there is no persona to update, or a database
    /// error if the transaction fails.
    pub fn apply_proposal(&self, proposal: &Proposal) -> Result<ApplyOutcome> {
        let tx = Transaction::new_unchecked(&self.db, TransactionBehavior::Immediate)?;
        let outcome = self.apply_in_transaction(&tx, proposal, None)?;
        match outcome {
            ApplyOutcome::Applied { .. } => tx.commit()?,
            ApplyOutcome::Rejected(_) => tx.rollback()?,
        }
        Ok(outcome)
    }

    pub(crate) fn apply_in_transaction(
        &self,
        tx: &rusqlite::Connection,
        proposal: &Proposal,
        piece: Option<crate::reflection::Piece>,
    ) -> Result<ApplyOutcome> {
        use ApplyOutcome::Rejected;
        let proposal_id = proposal.id.0.as_bytes();
        if let Some(json) = tx
            .query_row(
                "SELECT changes_json FROM evolution_event WHERE proposal_id = ?",
                [proposal_id],
                |row| row.get::<_, String>(0),
            )
            .optional()?
        {
            return Ok(applied(&serde_json::from_str::<Vec<Change>>(&json)?));
        }
        let actual = self.state_version()?;
        if proposal.base_version != actual {
            return Ok(Rejected(Rejection::StaleVersion {
                expected: proposal.base_version,
                actual,
            }));
        }

        let mut seen = HashSet::new();
        let mut partner = None;
        let mut lookup = tx.prepare(
            "SELECT partner_id, reviewed_at IS NOT NULL FROM experience_trace WHERE trace_id = ?",
        )?;
        // A partial piece is a valid target for evidence but does not yet
        // belong in the event's list of completed reviews.
        let targets = match &piece {
            Some(part) => std::slice::from_ref(&part.trace),
            None => &proposal.reviewed_trace_ids[..],
        };
        for id in targets {
            if !seen.insert(*id) {
                return Ok(Rejected(Rejection::DuplicateReviewTrace));
            }
            let Some((owner, reviewed)) = lookup
                .query_row([id.0], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, bool>(1)?))
                })
                .optional()?
            else {
                return Ok(Rejected(Rejection::MissingTrace));
            };
            if reviewed {
                return Ok(Rejected(Rejection::AlreadyReviewed));
            }
            if partner.as_ref().is_some_and(|p| p != &owner) {
                return Ok(Rejected(Rejection::MixedPartners));
            }
            partner = Some(owner);
        }
        let Some(partner) = partner else {
            return Ok(Rejected(Rejection::EmptyReview));
        };

        let cancel = Cancel::new();
        let mut read_inputs = Vec::new();
        let mut seen_inputs = HashSet::new();
        for input in &proposal.read_inputs {
            if seen_inputs.insert(*input) {
                read_inputs.push(*input);
            }
        }
        let mut scopes = HashMap::new();
        if !read_inputs.is_empty() {
            let Some(read_scope) = self.scope(&partner)? else {
                return Ok(Rejected(Rejection::MissingReadInput));
            };
            scopes.insert(partner.clone(), read_scope);
            let mut sources = self.conversation_sources(&partner, &read_inputs)?;
            // A missing original takes precedence over a later owner error.
            let readable = read_inputs
                .iter()
                .take_while(|id| sources.readable(**id))
                .count();
            if readable > 0
                && self
                    .memory
                    .get_many(read_scope, &read_inputs[..readable], &cancel)?
                    .len()
                    != readable
            {
                return Ok(Rejected(Rejection::MissingReadInput));
            }
            if let Some(id) = read_inputs.get(readable) {
                sources.get(*id)?;
                return Ok(Rejected(Rejection::MissingReadInput));
            }
        }

        let mut changes = Vec::with_capacity(proposal.operations.len());
        let mut seed = None;
        for operation in &proposal.operations {
            let rejection = match operation {
                Operation::CreateBelief {
                    scope,
                    statement,
                    replaces,
                    links,
                } => {
                    if let Some(target) = replaces {
                        if *scope == ProposedScope::Global {
                            return Ok(Rejected(Rejection::ReplacesOutOfScope));
                        }
                        let Some(info) = belief_info(tx, *target)? else {
                            return Ok(Rejected(Rejection::MissingBelief));
                        };
                        if info.closed {
                            return Ok(Rejected(Rejection::ClosedBelief));
                        }
                        if info.seed {
                            return Ok(Rejected(Rejection::ReplacesSeed));
                        }
                        if info.owner.as_deref() != Some(partner.as_str()) {
                            return Ok(Rejected(Rejection::ReplacesOutOfScope));
                        }
                    }
                    if !crate::belief::is_valid_statement(statement) {
                        return Ok(Rejected(Rejection::InvalidStatement));
                    }
                    let statement = statement.trim();
                    if !links.iter().any(|l| l.stance == Stance::Support) {
                        return Ok(Rejected(Rejection::MissingSupport));
                    }
                    let owner = match scope {
                        ProposedScope::Global => None,
                        ProposedScope::Partner => Some(partner.as_str()),
                    };
                    let id = BeliefId(tx.query_row(
                        "INSERT INTO belief(statement, is_seed, partner_id) VALUES (?, 0, ?)
                         RETURNING belief_id",
                        params![statement, owner],
                        |row| row.get(0),
                    )?);
                    if let Some(target) = replaces {
                        tx.execute(
                            "INSERT INTO belief_replacement(belief_id, replaces_id) VALUES (?, ?)",
                            [id.0, target.0],
                        )?;
                    }
                    if !read_inputs.is_empty() {
                        let mut insert = tx.prepare_cached(
                            "INSERT INTO belief_read_input(belief_id, input_id) VALUES (?, ?)",
                        )?;
                        for input in &read_inputs {
                            insert.execute(params![id.0, input])?;
                        }
                    }
                    changes.push(Change::BeliefCreated {
                        replaces: *replaces,
                        belief_id: id,
                        scope: *scope,
                        links: links.clone(),
                    });
                    insert_links(tx, id, &partner, links, true, &[])?
                }
                Operation::LinkBelief { belief_id, links } => {
                    let Some(BeliefInfo { owner, closed, .. }) = belief_info(tx, *belief_id)?
                    else {
                        return Ok(Rejected(Rejection::MissingBelief));
                    };
                    if owner.as_ref().is_some_and(|p| p != &partner) {
                        return Ok(Rejected(Rejection::WrongPartner));
                    }
                    if closed {
                        return Ok(Rejected(Rejection::ClosedBelief));
                    }
                    if links.is_empty() {
                        return Ok(Rejected(Rejection::EmptyLinks));
                    }
                    // Links to a belief created by this proposal are part of its creation.
                    let origin = changes.iter().any(|change| {
                        matches!(change, Change::BeliefCreated { belief_id: id, .. } if id == belief_id)
                    });
                    changes.push(Change::BeliefLinked {
                        belief_id: *belief_id,
                        links: links.clone(),
                    });
                    insert_links(tx, *belief_id, &partner, links, origin, &read_inputs)?
                }
                Operation::LinkValue { value_id, links } => {
                    let seed = match &seed {
                        Some(seed) => seed,
                        None => seed.insert(self.seed()?),
                    };
                    let Some(value) = seed.values.iter().find(|v| v.id == *value_id) else {
                        return Ok(Rejected(Rejection::MissingValue));
                    };
                    if value.rigidity == crate::Rigidity::HardBoundary {
                        return Ok(Rejected(Rejection::HardBoundary));
                    }
                    if links.is_empty() {
                        return Ok(Rejected(Rejection::EmptyLinks));
                    }
                    let mut insert = tx.prepare_cached(
                        "INSERT INTO value_trace(value_id, trace_id, stance)
                         SELECT ?1, ?2, ?3 WHERE NOT EXISTS (
                           SELECT 1 FROM removed_piece_value WHERE value_id = ?1 AND trace_id = ?2
                         )
                         ON CONFLICT(value_id, trace_id) DO NOTHING",
                    )?;
                    for link in links {
                        if !seen.contains(&link.trace_id) {
                            return Ok(Rejected(Rejection::TraceOutsideReview));
                        }
                        if insert.execute(params![
                            value_id,
                            link.trace_id.0,
                            link.stance.as_str()
                        ])? == 0
                        {
                            return Ok(Rejected(Rejection::DuplicateLink));
                        }
                        if !read_inputs.is_empty() {
                            let mut record = tx.prepare_cached(
                                "INSERT INTO value_read_input(value_id, trace_id, input_id) VALUES (?, ?, ?)",
                            )?;
                            for input in &read_inputs {
                                record.execute(params![value_id, link.trace_id.0, input])?;
                            }
                        }
                    }
                    changes.push(Change::ValueLinked {
                        value_id: value_id.clone(),
                        links: links.clone(),
                    });
                    None
                }
                Operation::ArchiveBelief { belief_id } => {
                    let Some(BeliefInfo {
                        owner,
                        closed,
                        seed,
                    }) = belief_info(tx, *belief_id)?
                    else {
                        return Ok(Rejected(Rejection::MissingBelief));
                    };
                    if owner.as_ref().is_some_and(|p| p != &partner) {
                        return Ok(Rejected(Rejection::WrongPartner));
                    }
                    if closed {
                        return Ok(Rejected(Rejection::ClosedBelief));
                    }
                    if seed {
                        return Ok(Rejected(Rejection::SeedBelief));
                    }
                    if owner.is_none() {
                        return Ok(Rejected(Rejection::GlobalBelief));
                    }
                    if self.partner_belief_established(*belief_id)? {
                        return Ok(Rejected(Rejection::EstablishedBelief));
                    }
                    tx.execute(
                        "UPDATE belief SET closed = 'archived' WHERE belief_id = ?",
                        [belief_id.0],
                    )?;
                    changes.push(Change::BeliefArchived {
                        belief_id: *belief_id,
                    });
                    None
                }
            };
            if let Some(reason) = rejection {
                return Ok(Rejected(reason));
            }
        }

        let mut evidence = seen.clone();
        for operation in &proposal.operations {
            let links = match operation {
                Operation::CreateBelief { links, .. }
                | Operation::LinkBelief { links, .. }
                | Operation::LinkValue { links, .. } => links,
                Operation::ArchiveBelief { .. } => continue,
            };
            evidence.extend(links.iter().map(|link| link.trace_id));
        }
        let mut trace_input =
            tx.prepare("SELECT partner_id, input_id FROM experience_trace WHERE trace_id = ?")?;
        let mut evidence_by_scope = HashMap::<_, Vec<_>>::new();
        for trace_id in evidence {
            let Some((trace_partner, input_id)) = trace_input
                .query_row([trace_id.0], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, InputId>(1)?))
                })
                .optional()?
            else {
                return Ok(Rejected(Rejection::MissingTrace));
            };
            let scope = if let Some(&scope) = scopes.get(&trace_partner) {
                scope
            } else {
                let Some(scope) = self.scope(&trace_partner)? else {
                    return Ok(Rejected(Rejection::MissingUtterance));
                };
                scopes.insert(trace_partner, scope);
                scope
            };
            evidence_by_scope.entry(scope).or_default().push(input_id);
        }
        // Evidence is a set of trace IDs and experience_trace.input_id is unique.
        for (scope, ids) in evidence_by_scope {
            if !self.forgotten_inputs(&ids)?.is_empty()
                || self.memory.get_many(scope, &ids, &cancel)?.len() != ids.len()
            {
                return Ok(Rejected(Rejection::MissingUtterance));
            }
        }

        let now: i64 = tx.query_row(
            "SELECT CAST(round(unixepoch('subsec') * 1000) AS INTEGER)",
            [],
            |r| r.get(0),
        )?;
        if let Some(part) = piece {
            let updated = tx.execute(
                "UPDATE shared_turn SET read_bytes = ? WHERE read_bytes = ? AND text_state = 'present'
                 AND utterance_id = (SELECT input_id FROM experience_trace WHERE trace_id = ?)",
                params![part.end as i64, part.start as i64, part.trace.0],
            )?;
            if updated != 1 {
                return Ok(Rejected(Rejection::StaleMaterial));
            }
        }
        let mut mark =
            tx.prepare("UPDATE experience_trace SET reviewed_at = ? WHERE trace_id = ?")?;
        for id in &proposal.reviewed_trace_ids {
            mark.execute([now, id.0])?;
            if self.shared {
                tx.prepare_cached("DELETE FROM removed_piece_belief WHERE trace_id = ?")?
                    .execute([id.0])?;
                tx.prepare_cached("DELETE FROM removed_piece_value WHERE trace_id = ?")?
                    .execute([id.0])?;
            }
        }
        self.clear_reflection_records(&partner)?;
        let version = self.advance_version()?;
        tx.execute(
            "INSERT INTO evolution_event(kind, proposal_id, state_version, partner_id, created_at, reviewed_json, changes_json)
             VALUES ('proposal', ?, ?, ?, ?, ?, ?)",
            params![
                proposal_id,
                version,
                partner,
                now,
                serde_json::to_string(&proposal.reviewed_trace_ids)?,
                serde_json::to_string(&changes)?,
            ],
        )?;
        Ok(applied(&changes))
    }
}

struct BeliefInfo {
    owner: Option<String>,
    closed: bool,
    seed: bool,
}

fn belief_info(tx: &rusqlite::Connection, id: BeliefId) -> rusqlite::Result<Option<BeliefInfo>> {
    tx.query_row(
        "SELECT partner_id, closed IS NOT NULL, is_seed FROM belief WHERE belief_id = ?",
        [id.0],
        |row| {
            Ok(BeliefInfo {
                owner: row.get(0)?,
                closed: row.get(1)?,
                seed: row.get(2)?,
            })
        },
    )
    .optional()
}

fn insert_links(
    tx: &rusqlite::Connection,
    id: BeliefId,
    review_partner: &str,
    links: &[Link],
    origin: bool,
    read_inputs: &[InputId],
) -> Result<Option<Rejection>> {
    // Targets are marked reviewed after the links, so a reviewed trace here was reviewed earlier.
    let mut lookup = tx.prepare(
        "SELECT partner_id, reviewed_at IS NOT NULL FROM experience_trace WHERE trace_id = ?",
    )?;
    let mut insert = tx.prepare(
        "INSERT INTO belief_trace(belief_id, trace_id, origin, stance, recalled)
         SELECT ?1, ?2, ?3, ?4, ?5 WHERE NOT EXISTS (
           SELECT 1 FROM removed_piece_belief WHERE belief_id = ?1 AND trace_id = ?2
         )
         ON CONFLICT(belief_id, trace_id) DO NOTHING",
    )?;
    for link in links {
        let Some((partner, recalled)) = lookup
            .query_row([link.trace_id.0], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, bool>(1)?))
            })
            .optional()?
        else {
            return Ok(Some(Rejection::MissingTrace));
        };
        if review_partner != partner {
            return Ok(Some(Rejection::WrongPartner));
        }
        let stance = link.stance.as_str();
        if insert.execute(params![id.0, link.trace_id.0, origin, stance, recalled])? == 0 {
            return Ok(Some(Rejection::DuplicateLink));
        }
        if !origin && !read_inputs.is_empty() {
            let mut record = tx.prepare_cached(
                "INSERT INTO belief_trace_read_input(belief_id, trace_id, input_id) VALUES (?, ?, ?)",
            )?;
            for input in read_inputs {
                record.execute(params![id.0, link.trace_id.0, input])?;
            }
        }
    }
    Ok(None)
}
