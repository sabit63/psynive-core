mod exception;
mod merge;
mod pool;
mod recognition;

use crate::{
    ApiErrorKind, BeliefEvidence, BeliefId, BeliefStatus, CallRequest, Cancel, Error, LeaseOutcome,
    ModelCallKind, Psynive, ReflectionGenerator, ReflectionRequest, Rejection, Result, TokenUsage,
    markdown,
};
pub(crate) use merge::seed_consolidation_request;
use rusqlite::{OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt::Write;

type SharedSupport = HashMap<BeliefId, HashMap<String, HashSet<BeliefId>>>;

pub(super) const SHARED_SUPPORT: &str = "
    SELECT DISTINCT CAST(rule.key AS INTEGER), t.partner_id, support.belief_id
    FROM json_each(?) rule
    CROSS JOIN json_each(rule.value) ledger
    CROSS JOIN belief_trace counter ON counter.belief_id = ledger.value
    CROSS JOIN experience_trace t ON t.trace_id = counter.trace_id
    CROSS JOIN belief_trace support ON support.trace_id = t.trace_id
    WHERE counter.stance = 'counter' AND support.stance = 'support'";

/// Baseline instructions for ordinary consolidation without learning guidance.
pub const CONSOLIDATION_INSTRUCTIONS: &str =
    include_str!("../prompts/consolidation_instructions.md");
const DIRECTED_INSTRUCTIONS: &str = concat!(
    include_str!("../prompts/consolidation_instructions.md"),
    "\n",
    include_str!("../prompts/consolidation_direction.md"),
);

/// Number of truncated or billable empty responses that marks an input as considered.
pub const CONSOLIDATION_TRUNCATION_LIMIT: u32 = 3;

/// Model-free consolidation input for the current candidate set.
#[derive(Debug, Clone, PartialEq)]
pub struct ConsolidationMaterial {
    base_version: u64,
    request: ReflectionRequest,
    input: MaterialInput,
}

impl ConsolidationMaterial {
    /// State version the input was built from.
    pub fn base_version(&self) -> u64 {
        self.base_version
    }

    /// The same request `run_consolidation_step` would send.
    pub fn request(&self) -> &ReflectionRequest {
        &self.request
    }
}

/// Usage and disposition of a single consolidation step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsolidationRun {
    /// Provider token counts for the request, empty when no call was sent.
    pub usage: TokenUsage,
    /// Effect of the reply on the belief store.
    pub result: ConsolidationResult,
}

/// Disposition of an attempted merge or exception decision.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ConsolidationResult {
    /// No generation was authorized.
    NotPermitted,
    /// New statements were committed.
    Applied {
        /// Identifiers assigned to the new beliefs.
        created: Vec<BeliefId>,
    },
    /// An existing belief was recognized as an exception.
    Recognized {
        /// Belief narrowing the rule.
        exception: BeliefId,
        /// Belief qualified by the exception.
        rule: BeliefId,
    },
    /// No new belief or exception relation was proposed.
    NoProposal,
    /// State or evidence checks prevented application.
    Rejected(Rejection),
    /// The response could not be interpreted as a valid decision.
    Invalid(String),
    /// The generator reported a request failure.
    Failed(ApiErrorKind),
}

/// Provenance of one consolidated belief or recognized relation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConsolidationChange {
    /// Belief created or recognized as an exception.
    pub belief_id: BeliefId,
    /// Beliefs contributing to the consolidated statement.
    pub sources: Vec<BeliefId>,
    /// The original rule for an exception.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exception_of: Option<BeliefId>,
    /// The exception already existed as a rule.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub recognized: bool,
}

/// Audit entry for a committed consolidation decision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsolidationEvent {
    /// Version resulting from the decision.
    pub state_version: u64,
    /// Commit time in Unix milliseconds.
    pub created_at: i64,
    /// Statements and relations affected by this decision.
    pub changes: Vec<ConsolidationChange>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Create<T = BeliefId> {
    statement: String,
    sources: Vec<T>,
}

#[derive(Debug, Clone, PartialEq)]
struct Input {
    learning_direction: Option<String>,
    candidates: Vec<Candidate>,
    merged: Vec<Merged>,
    seeds: Vec<String>,
    /// Combined support units of each partner's candidates, in label order.
    units: Vec<u32>,
}

#[derive(Debug, Clone, PartialEq)]
struct Candidate {
    id: BeliefId,
    partner: String,
    backing: u32,
    statement: String,
    related: Vec<Related>,
}

#[derive(Debug, Clone, PartialEq)]
struct Related {
    id: BeliefId,
    statement: String,
}

#[derive(Debug, Clone, PartialEq)]
struct Merged {
    id: BeliefId,
    statement: String,
}

impl Merged {
    fn related(&self) -> Related {
        Related {
            id: self.id,
            statement: self.statement.clone(),
        }
    }
}

struct Pool {
    candidates: Vec<Candidate>,
    partners: BTreeSet<String>,
    references: HashMap<BeliefId, (String, String)>,
    merged: Vec<Merged>,
    seeds: Vec<String>,
    open_sources: HashMap<BeliefId, Vec<BeliefId>>,
    rule_evidence: HashMap<BeliefId, HashMap<String, BeliefEvidence>>,
    /// Maps each confirmed support ledger to its eligible global rule.
    recognition_ledgers: HashMap<BeliefId, BeliefId>,
}

impl Pool {
    fn rules_by_id(&self) -> Vec<&Merged> {
        let mut rules: Vec<_> = self.merged.iter().collect();
        rules.sort_by_key(|r| r.id.0);
        rules
    }

    fn ledgers(&self, rule: BeliefId) -> Vec<BeliefId> {
        let mut ids = self.open_sources.get(&rule).cloned().unwrap_or_default();
        ids.push(rule);
        ids
    }
}

#[derive(Debug, Clone, PartialEq)]
enum MaterialInput {
    Merge(Input),
    Exception(Exception),
    Recognition(Recognition),
}

#[derive(Debug, Clone, PartialEq)]
struct Recognition {
    rule: Related,
    existing: Related,
}

#[derive(Debug, Clone, PartialEq)]
struct Exception {
    partner: String,
    rule: Related,
    cases: Vec<Related>,
    merged: Vec<Related>,
    seeds: Vec<String>,
}

fn validate_statement(text: &str) -> std::result::Result<(), ConsolidationResult> {
    if crate::belief::is_valid_statement(text) {
        Ok(())
    } else {
        Err(ConsolidationResult::Rejected(Rejection::InvalidStatement))
    }
}

enum Answer<'a> {
    Complete(&'a str),
    Truncated,
}

impl MaterialInput {
    fn truncation_key(&self) -> Result<(&'static str, String)> {
        Ok(match self {
            Self::Merge(input) => ("merge", input.considered_json()?),
            Self::Exception(input) => (
                "exception",
                serde_json::to_string(&(input.rule.id.0, &input.partner, input.ids()))?,
            ),
            Self::Recognition(input) => (
                "recognition",
                format!("{}:{}", input.rule.id.0, input.existing.id.0),
            ),
        })
    }

    fn request(&self) -> ReflectionRequest {
        let count = match self {
            Self::Merge(input) => input.candidates.len(),
            Self::Exception(input) => input.cases.len(),
            Self::Recognition(_) => 2,
        };
        let open_beliefs = u32::try_from(count).unwrap_or(u32::MAX);
        match self {
            Self::Merge(input) => input.request(open_beliefs),
            Self::Recognition(input) => ReflectionRequest {
                instructions: include_str!("../prompts/recognition_instructions.md"),
                input: input.markdown(),
                response_schema: include_str!("../prompts/recognition_schema.json"),
                target_utterances: 0,
                open_beliefs,
            },
            Self::Exception(input) => ReflectionRequest {
                instructions: include_str!("../prompts/exception_instructions.md"),
                input: input.markdown(),
                response_schema: include_str!("../prompts/exception_schema.json"),
                target_utterances: 0,
                open_beliefs,
            },
        }
    }
}

fn statements<'a>(out: &mut String, heading: &str, items: impl IntoIterator<Item = &'a str>) {
    writeln!(out, "\n{heading}").unwrap();
    for item in items {
        out.push('\n');
        markdown::text(out, item);
    }
}

impl Input {
    fn request(&self, open_beliefs: u32) -> ReflectionRequest {
        ReflectionRequest {
            instructions: if self.learning_direction.is_some() {
                DIRECTED_INSTRUCTIONS
            } else {
                CONSOLIDATION_INSTRUCTIONS
            },
            input: self.markdown(),
            response_schema: include_str!("../prompts/consolidation_schema.json"),
            target_utterances: 0,
            open_beliefs,
        }
    }
}

impl Psynive {
    fn established(&self, sources: &[BeliefId]) -> Result<bool> {
        Ok(self
            .global_status(&self.global_evidence(sources)?, 0, &HashSet::new(), None)
            .0
            != BeliefStatus::Hypothesis)
    }

    /// Builds the consolidation input without calling a model.
    /// Candidates can include beliefs about other partners. Keep this input out of
    /// model calls that generate a reply to a partner.
    /// Ignores learning leases and returns `None` when no unanswered input is ready.
    ///
    /// # Errors
    /// Fails on cancellation, missing seed, release recovery errors or failure to read and
    /// render candidates.
    pub fn prepare_consolidation(&self, cancel: &Cancel) -> Result<Option<ConsolidationMaterial>> {
        cancel.check()?;
        self.finish_releases(cancel)?;
        self.read_consolidation()
    }

    // Consolidation reads evidence, never turn text. A status check can therefore
    // inspect the same input without resuming an interrupted text release.
    pub(super) fn read_consolidation(&self) -> Result<Option<ConsolidationMaterial>> {
        let read = self.db.unchecked_transaction()?;
        let base_version = self.state_version()?;
        let input = self.unanswered_input()?;
        read.commit()?;
        let Some(input) = input else {
            return Ok(None);
        };
        let request = input.request();
        Ok(Some(ConsolidationMaterial {
            base_version,
            request,
            input,
        }))
    }

    /// The current input, unless backing is too low or the same set was already answered.
    fn unanswered_input(&self) -> Result<Option<MaterialInput>> {
        let pool = self.consolidation_pool()?;
        let shared = self.shared_support(&pool)?;
        if let Some(input) = self.unanswered_exception(&pool, &shared)? {
            return Ok(Some(MaterialInput::Exception(input)));
        }
        if let Some(input) = self.unanswered_recognition(&pool, &shared)? {
            return Ok(Some(MaterialInput::Recognition(input)));
        }
        let Some(input) = self.consolidation_input(pool)? else {
            return Ok(None);
        };
        let considered: bool = self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM consolidation_state WHERE id = 1 AND json(considered_json) = ?)",
            [&input.considered_json()?],
            |r| r.get(0),
        )?;
        Ok((!considered).then_some(MaterialInput::Merge(input)))
    }

    /// Applies a reply to this material under the rules of `run_consolidation_step`.
    ///
    /// # Errors
    /// Fails if the current material cannot be checked or the decision cannot be committed.
    /// Invalid replies and stale inputs are returned as outcomes.
    pub fn apply_consolidation_reply(
        &self,
        material: &ConsolidationMaterial,
        reply: &str,
    ) -> Result<ConsolidationResult> {
        let tx = Transaction::new_unchecked(&self.db, TransactionBehavior::Immediate)?;
        let result = self.answer_consolidation(&tx, material, Answer::Complete(reply))?;
        tx.commit()?;
        Ok(result)
    }

    fn answer_consolidation(
        &self,
        tx: &Transaction<'_>,
        material: &ConsolidationMaterial,
        answer: Answer<'_>,
    ) -> Result<ConsolidationResult> {
        let actual = self.state_version()?;
        let rejection = if actual != material.base_version {
            // The reply answered an outdated input, so the next step may ask again.
            Some(Rejection::StaleVersion {
                expected: material.base_version,
                actual,
            })
        } else if self.unanswered_input()?.as_ref() != Some(&material.input) {
            // Answered meanwhile, or prepared from another persona's different input.
            Some(Rejection::StaleMaterial)
        } else {
            None
        };
        if let Some(rejection) = rejection {
            return Ok(ConsolidationResult::Rejected(rejection));
        }
        let (kind, key) = material.input.truncation_key()?;
        if matches!(answer, Answer::Truncated) {
            let attempts: u32 = tx.query_row(
                "INSERT INTO consolidation_truncation(kind, material_key, attempts)
                 VALUES (?, ?, 1) ON CONFLICT(kind, material_key)
                 DO UPDATE SET attempts = attempts + 1 RETURNING attempts",
                [kind, &key],
                |row| row.get(0),
            )?;
            if attempts < CONSOLIDATION_TRUNCATION_LIMIT {
                return Ok(ConsolidationResult::Failed(ApiErrorKind::InvalidResponse));
            }
        }

        // A final truncation consumes the same material as a complete reply, without parsing it.
        tx.execute(
            "DELETE FROM consolidation_truncation WHERE kind = ? AND material_key = ?",
            [kind, &key],
        )?;
        self.mark_considered(tx, &material.input, &key)?;
        let Answer::Complete(reply) = answer else {
            return Ok(ConsolidationResult::Failed(ApiErrorKind::InvalidResponse));
        };
        match &material.input {
            MaterialInput::Recognition(input) => self.recognize_exception(tx, input, reply),
            MaterialInput::Merge(input) => {
                self.apply_consolidation(tx, input.validate(reply), &input.read_ids_json()?, None)
            }
            MaterialInput::Exception(input) => self.apply_consolidation(
                tx,
                input.validate(reply),
                &serde_json::to_string(&input.ids())?,
                Some(input.rule.id),
            ),
        }
    }

    fn mark_considered(
        &self,
        tx: &Transaction<'_>,
        input: &MaterialInput,
        key: &str,
    ) -> Result<()> {
        match input {
            MaterialInput::Merge(_) => self.save_considered(key)?,
            MaterialInput::Exception(input) => {
                let ids = serde_json::to_string(&input.ids())?;
                tx.execute(
                    "INSERT INTO consolidation_exception(rule_id, partner_id, considered_json)
                     VALUES (?, ?, ?) ON CONFLICT(rule_id, partner_id)
                     DO UPDATE SET considered_json = excluded.considered_json",
                    params![input.rule.id.0, input.partner, ids],
                )?;
            }
            MaterialInput::Recognition(input) => {
                tx.execute(
                    "INSERT INTO consolidation_recognition(rule_id, belief_id) VALUES (?, ?)",
                    [input.rule.id.0, input.existing.id.0],
                )?;
            }
        }
        Ok(())
    }

    pub(super) fn check_consolidation_step(
        material: Option<ConsolidationMaterial>,
        limit_bytes: impl FnOnce() -> u32,
        cancel: &Cancel,
    ) -> Result<Option<ConsolidationMaterial>> {
        let Some(material) = material else {
            return Ok(None);
        };
        let limit_bytes = limit_bytes();
        let required_bytes = material.request.size();
        if required_bytes > limit_bytes as usize {
            return Err(Error::ConsolidationInputTooLarge {
                required_bytes,
                limit_bytes,
            });
        }
        cancel.check()?;
        Ok(Some(material))
    }

    /// Considers one changed set of candidates, without reviewing any utterances.
    /// Three consecutive truncated or billable empty responses mark the material as considered.
    /// Returns [`Error::Leased`] if this persona has an active learning lease.
    ///
    /// # Errors
    /// Fails on an active lease, oversized input, invalid generator identifiers, cancellation
    /// or store errors.
    pub fn run_consolidation_step(
        &self,
        generator: &dyn ReflectionGenerator,
        cancel: &Cancel,
    ) -> Result<Option<ConsolidationRun>> {
        cancel.check()?;
        self.ensure_unleased()?;
        let Some(material) = Self::check_consolidation_step(
            self.prepare_consolidation(cancel)?,
            || generator.input_limit_bytes(),
            cancel,
        )?
        else {
            return Ok(None);
        };
        let outcome = LeaseOutcome::generate(
            generator,
            CallRequest {
                kind: ModelCallKind::Consolidation,
                partner_id: None,
                request: material.request(),
            },
            cancel,
        );
        if matches!(outcome, LeaseOutcome::Aborted) {
            cancel.check()?;
        }
        self.finish_consolidation(&material, None, &outcome, None)
            .map(Some)
    }

    pub(crate) fn finish_consolidation(
        &self,
        material: &ConsolidationMaterial,
        token: Option<&crate::LearningLeaseToken>,
        outcome: &LeaseOutcome,
        model_id: Option<&str>,
    ) -> Result<ConsolidationRun> {
        let (tx, owned) = self.begin_learning_commit(token, outcome, model_id)?;
        let (usage, result) = match outcome.response() {
            None => (TokenUsage::default(), ConsolidationResult::NotPermitted),
            Some(Err(error)) => {
                let result = if owned
                    && error.kind == ApiErrorKind::InvalidResponse
                    && error.usage.output_tokens.is_some()
                {
                    self.answer_consolidation(&tx, material, Answer::Truncated)?
                } else {
                    ConsolidationResult::Failed(error.kind)
                };
                (error.usage, result)
            }
            Some(Ok(reply)) if !owned => (
                reply.usage,
                ConsolidationResult::Rejected(Rejection::LeaseLost),
            ),
            Some(Ok(reply)) => {
                let answer = match reply.stop_reason.as_deref() {
                    Some("max_tokens" | "length") => Answer::Truncated,
                    _ => Answer::Complete(&reply.text),
                };
                (
                    reply.usage,
                    self.answer_consolidation(&tx, material, answer)?,
                )
            }
        };
        let label = match &result {
            ConsolidationResult::Applied { .. } | ConsolidationResult::Recognized { .. } => {
                Some("applied")
            }
            ConsolidationResult::NoProposal => Some("no_proposal"),
            ConsolidationResult::Rejected(_) => Some("rejected"),
            ConsolidationResult::Invalid(_) => Some("invalid"),
            ConsolidationResult::Failed(_) => Some("failed"),
            ConsolidationResult::NotPermitted => None,
        };
        if let Some(label) = label {
            outcome.record(
                &self.db,
                crate::LlmUsageStage::Consolidation,
                None,
                model_id.zip(token),
                label,
            )?;
        }
        tx.commit()?;
        Ok(ConsolidationRun { usage, result })
    }

    pub(crate) fn consider_remaining_input(&self, mut seen: HashSet<BeliefId>) -> Result<()> {
        if let Some(input) = self.consolidation_input(self.consolidation_pool()?)? {
            let previous: Option<String> = self
                .db
                .query_row(
                    "SELECT considered_json FROM consolidation_state WHERE id = 1",
                    [],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(record) = previous {
                type Considered = (Vec<(BeliefId, u32)>, Vec<BeliefId>, Vec<u32>);
                let (candidates, _, _): Considered = serde_json::from_str(&record)?;
                seen.extend(candidates.into_iter().map(|(id, _)| id));
            }
            if input.candidates.iter().all(|c| seen.contains(&c.id)) {
                self.save_considered(&input.considered_json()?)?;
            }
        } else {
            self.db
                .execute("DELETE FROM consolidation_state WHERE id = 1", [])?;
        }
        Ok(())
    }

    fn save_considered(&self, record: &str) -> Result<()> {
        self.db.execute(
            "INSERT INTO consolidation_state(id, considered_json) VALUES (1, ?)
                    ON CONFLICT(id) DO UPDATE SET considered_json = excluded.considered_json",
            [record],
        )?;
        Ok(())
    }

    fn apply_consolidation(
        &self,
        tx: &Transaction<'_>,
        proposal: std::result::Result<Vec<Create>, ConsolidationResult>,
        read_ids: &str,
        exception_of: Option<BeliefId>,
    ) -> Result<ConsolidationResult> {
        let items = match proposal {
            Err(result) => return Ok(result),
            Ok(items) if items.is_empty() => return Ok(ConsolidationResult::NoProposal),
            Ok(items) => items,
        };
        // Candidates are open, unreplaced sources. A new global has no direct links yet.
        for item in &items {
            if !self.established(&item.sources)? {
                return Ok(ConsolidationResult::Rejected(
                    Rejection::InsufficientBacking,
                ));
            }
        }
        let mut changes = Vec::new();
        for item in items {
            let belief_id = BeliefId(tx.query_row(
                "INSERT INTO belief(statement, is_seed) VALUES (?, 0) RETURNING belief_id",
                [item.statement.trim()],
                |r| r.get(0),
            )?);
            if let Some(rule) = exception_of {
                tx.execute(
                    "INSERT INTO belief_exception(belief_id, rule_id) VALUES (?, ?)",
                    [belief_id.0, rule.0],
                )?;
            }
            for source in &item.sources {
                tx.execute(
                    "INSERT INTO belief_source(source_id, belief_id) VALUES (?, ?)",
                    [source.0, belief_id.0],
                )?;
            }
            tx.execute(
                "INSERT INTO belief_read(belief_id, read_id) SELECT ?, value FROM json_each(?)",
                params![belief_id.0, read_ids],
            )?;
            changes.push(ConsolidationChange {
                belief_id,
                sources: item.sources,
                exception_of,
                recognized: false,
            });
        }
        self.record_consolidation(tx, &changes)?;
        Ok(ConsolidationResult::Applied {
            created: changes.iter().map(|change| change.belief_id).collect(),
        })
    }

    fn record_consolidation(
        &self,
        tx: &Transaction<'_>,
        changes: &[ConsolidationChange],
    ) -> Result<()> {
        let version = self.advance_version()?;
        tx.execute(
            "INSERT INTO consolidation_event(state_version, created_at, changes_json)
                    VALUES (?, CAST(round(unixepoch('subsec') * 1000) AS INTEGER), ?)",
            params![version, serde_json::to_string(changes)?],
        )?;
        Ok(())
    }

    /// Lists ID-only changes, including beliefs since forgotten, in version order.
    ///
    /// # Errors
    /// Fails if stored decisions cannot be read or decoded.
    pub fn list_consolidation_events(&self) -> Result<Vec<ConsolidationEvent>> {
        let mut stmt = self.db.prepare("SELECT state_version, created_at, changes_json FROM consolidation_event ORDER BY state_version")?;
        let mut rows = stmt.query([])?;
        let mut events = Vec::new();
        while let Some(row) = rows.next()? {
            events.push(ConsolidationEvent::from_row(row)?);
        }
        Ok(events)
    }
}

impl ConsolidationEvent {
    pub(crate) fn from_row(row: &rusqlite::Row<'_>) -> Result<Self> {
        Ok(Self {
            state_version: crate::history::version(row.get("state_version")?)?,
            created_at: row.get("created_at")?,
            changes: serde_json::from_str(&row.get::<_, String>("changes_json")?)?,
        })
    }
}

#[cfg(test)]
#[path = "../tests/consolidation/examples.rs"]
mod examples;
