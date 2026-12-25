use crate::markdown;
use crate::reflection::{Object, proposal_json};
use crate::{
    ApiErrorKind, BeliefEvidence, BeliefId, BeliefScope, BeliefStatus, CallRequest, Cancel, Error,
    LeaseOutcome, ModelCallKind, Psynive, ReflectionGenerator, ReflectionRequest, Rejection,
    Result, TokenUsage,
};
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsolidationRun {
    pub usage: TokenUsage,
    pub result: ConsolidationResult,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConsolidationResult {
    NotPermitted,
    Applied { created: Vec<BeliefId> },
    Recognized { exception: BeliefId, rule: BeliefId },
    NoProposal,
    Rejected(Rejection),
    Invalid(String),
    Failed(ApiErrorKind),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConsolidationChange {
    pub belief_id: BeliefId,
    pub sources: Vec<BeliefId>,
    /// The original rule for an exception.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exception_of: Option<BeliefId>,
    /// The exception already existed as a rule.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub recognized: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsolidationEvent {
    pub state_version: u64,
    pub created_at: i64,
    pub changes: Vec<ConsolidationChange>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Proposal {
    create: Vec<Object<Create<String>>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Create<T = BeliefId> {
    statement: String,
    sources: Vec<T>,
}

#[derive(Debug, Clone, PartialEq)]
struct Input {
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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RecognitionReply {
    narrower_conditions: bool,
    different_outcome: bool,
}

#[derive(Debug, Clone, PartialEq)]
struct Exception {
    partner: String,
    rule: Related,
    cases: Vec<Related>,
    merged: Vec<Related>,
    seeds: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExceptionProposal {
    #[serde(deserialize_with = "Deserialize::deserialize")]
    statement: Option<String>,
}

fn validate_statement(text: &str) -> std::result::Result<(), ConsolidationResult> {
    if crate::belief::is_valid_statement(text) {
        Ok(())
    } else {
        Err(ConsolidationResult::Rejected(Rejection::InvalidStatement))
    }
}

impl Exception {
    fn ids(&self) -> Vec<BeliefId> {
        self.cases.iter().map(|c| c.id).collect()
    }

    fn validate(&self, text: &str) -> std::result::Result<Vec<Create>, ConsolidationResult> {
        use ConsolidationResult::Invalid;
        let Object(proposal): Object<ExceptionProposal> =
            serde_json::from_str(proposal_json(text)).map_err(|e| Invalid(e.to_string()))?;
        let Some(statement) = proposal.statement else {
            return Ok(Vec::new());
        };
        validate_statement(&statement)?;
        Ok(vec![Create {
            statement,
            sources: self.ids(),
        }])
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

    fn request(&self) -> Result<ReflectionRequest> {
        let count = match self {
            Self::Merge(input) => input.candidates.len(),
            Self::Exception(input) => input.cases.len(),
            Self::Recognition(_) => 2,
        };
        let open_beliefs = count
            .try_into()
            .map_err(|_| Error::ReflectionInputTooLarge)?;
        Ok(match self {
            Self::Merge(input) => ReflectionRequest::consolidation(input.markdown(), open_beliefs),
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
        })
    }
}

fn statements<'a>(out: &mut String, heading: &str, items: impl IntoIterator<Item = &'a str>) {
    writeln!(out, "\n{heading}").unwrap();
    for item in items {
        out.push('\n');
        markdown::text(out, item);
    }
}

impl Recognition {
    fn markdown(&self) -> String {
        let mut out = String::from(markdown::TITLE);
        statements(&mut out, "## rule", [self.rule.statement.as_str()]);
        statements(&mut out, "## existing", [self.existing.statement.as_str()]);
        out
    }
}

impl Exception {
    fn markdown(&self) -> String {
        let mut out = String::from(markdown::TITLE);
        statements(&mut out, "## rule", [self.rule.statement.as_str()]);
        statements(
            &mut out,
            "## cases",
            self.cases.iter().map(|c| c.statement.as_str()),
        );
        if !self.merged.is_empty() {
            statements(
                &mut out,
                "## rules",
                self.merged.iter().map(|c| c.statement.as_str()),
            );
        }
        statements(&mut out, "## seeds", self.seeds.iter().map(String::as_str));
        out
    }
}

impl Input {
    // The material's ordered candidates are the handle map for this call.
    fn handles(&self) -> impl Iterator<Item = (String, &Candidate)> {
        self.candidates
            .iter()
            .enumerate()
            .map(|(i, c)| (format!("b{}", i + 1), c))
    }

    fn markdown(&self) -> String {
        let mut out = String::from(markdown::TITLE);
        out.push_str("\n## candidates\n");
        for (handle, c) in self.handles() {
            writeln!(out, "\n### {handle}\n").unwrap();
            markdown::fields(&mut out, &[("partner", Some(&c.partner))]);
            writeln!(out, "- backing: {}\n", c.backing).unwrap();
            markdown::text(&mut out, &c.statement);
            if !c.related.is_empty() {
                statements(
                    &mut out,
                    "#### related",
                    c.related.iter().map(|r| r.statement.as_str()),
                );
            }
        }
        statements(
            &mut out,
            "## rules",
            self.merged.iter().map(|c| c.statement.as_str()),
        );
        statements(&mut out, "## seeds", self.seeds.iter().map(String::as_str));
        out
    }

    fn considered_json(&self) -> Result<String> {
        let candidates: Vec<_> = self.candidates.iter().map(|c| (c.id, c.backing)).collect();
        let merged: Vec<_> = self.merged.iter().map(|m| m.id).collect();
        Ok(serde_json::to_string(&(candidates, merged, &self.units))?)
    }

    fn read_ids_json(&self) -> Result<String> {
        let mut ids = HashSet::new();
        for candidate in &self.candidates {
            ids.insert(candidate.id);
            ids.extend(candidate.related.iter().map(|r| r.id));
        }
        Ok(serde_json::to_string(&ids)?)
    }

    fn validate(&self, text: &str) -> std::result::Result<Vec<Create>, ConsolidationResult> {
        use ConsolidationResult::{Invalid, Rejected};
        let Object(proposal): Object<Proposal> =
            serde_json::from_str(proposal_json(text)).map_err(|e| Invalid(e.to_string()))?;
        let candidates: HashMap<_, _> = self.handles().collect();
        let mut seen = HashSet::new();
        for Object(item) in &proposal.create {
            if item.sources.is_empty() {
                return Err(Invalid("empty sources".into()));
            }
            for id in &item.sources {
                if !candidates.contains_key(id) || !seen.insert(id) {
                    return Err(Invalid(format!("unknown or duplicate source: {id}")));
                }
            }
        }
        for Object(item) in &proposal.create {
            validate_statement(&item.statement)?;
        }
        for Object(item) in &proposal.create {
            if item.sources.iter().all(|id| candidates[id].backing == 0) {
                return Err(Rejected(Rejection::InsufficientBacking));
            }
        }
        Ok(proposal
            .create
            .into_iter()
            .map(|Object(item)| Create {
                statement: item.statement,
                sources: item
                    .sources
                    .iter()
                    .map(|name| candidates[name].id)
                    .collect(),
            })
            .collect())
    }
}

/// Revisable seed beliefs are imported after the fixed ones and are sent as merged rules.
pub(crate) fn seed_consolidation_input(seed: &crate::Seed) -> String {
    Input {
        candidates: Vec::new(),
        merged: seed
            .revisable_beliefs
            .iter()
            .enumerate()
            .map(|(i, statement)| Merged {
                id: BeliefId((seed.beliefs.len() + i + 1) as i64),
                statement: statement.clone(),
            })
            .collect(),
        seeds: seed.beliefs.clone(),
        units: Vec::new(),
    }
    .markdown()
}

impl ReflectionRequest {
    pub(crate) fn consolidation(input: String, open_beliefs: u32) -> Self {
        Self {
            instructions: include_str!("../prompts/consolidation_instructions.md"),
            input,
            response_schema: include_str!("../prompts/consolidation_schema.json"),
            target_utterances: 0,
            open_beliefs,
        }
    }
}

impl Psynive {
    fn consolidation_pool(&self) -> Result<Pool> {
        let view = self.read_beliefs(None, true)?;
        let mut candidates = Vec::new();
        let mut partners = BTreeSet::new();
        let mut references = HashMap::new();
        let mut merged = Vec::new();
        let mut seeds = Vec::new();
        let mut open_sources = HashMap::<_, Vec<_>>::new();
        let mut recognition_ledgers = HashMap::new();
        for b in view.beliefs {
            if let Some(&rule) = view.sources.get(&b.id) {
                open_sources.entry(rule).or_default().push(b.id);
            }
            if b.is_seed && !b.revisable {
                seeds.push(b.statement);
            } else if b.scope == BeliefScope::Global {
                if !b.is_seed
                    && b.status == BeliefStatus::Active
                    && !view.active_exception_of.contains_key(&b.id)
                {
                    recognition_ledgers.insert(b.id, b.id);
                }
                merged.push(Merged {
                    id: b.id,
                    statement: b.statement,
                });
            } else if let BeliefScope::Partner(partner) = b.scope
                && !view.replaced.contains(&b.id)
            {
                let eligible = b.status == BeliefStatus::Active
                    || (b.status == BeliefStatus::Hypothesis
                        && b.evidence.support.traces > 0
                        && !view.unconfirmed.contains(&b.id)
                        && !self.policy.opposed(&b.evidence));
                if eligible
                    && !view.counter_after_support.contains(&b.id)
                    && !view.sources.contains_key(&b.id)
                {
                    if b.status == BeliefStatus::Active {
                        partners.insert(partner.clone());
                    }
                    candidates.push(Candidate {
                        id: b.id,
                        partner,
                        backing: self.policy.backing_units(&b.evidence.support),
                        statement: b.statement,
                        related: Vec::new(),
                    });
                } else if matches!(b.status, BeliefStatus::Active | BeliefStatus::Contested) {
                    references.insert(b.id, (partner, b.statement));
                }
            }
        }
        for (&rule, sources) in &open_sources {
            if recognition_ledgers.contains_key(&rule) {
                for &source in sources {
                    if !view.unconfirmed.contains(&source) {
                        recognition_ledgers.insert(source, rule);
                    }
                }
            }
        }
        candidates.retain(|c| partners.contains(&c.partner));
        Ok(Pool {
            candidates,
            partners,
            references,
            merged,
            seeds,
            open_sources,
            rule_evidence: view.rule_evidence,
            recognition_ledgers,
        })
    }

    fn shared_support(&self, pool: &Pool) -> Result<SharedSupport> {
        let mut shared = SharedSupport::new();
        if pool.candidates.is_empty() && pool.recognition_ledgers.is_empty() {
            return Ok(shared);
        }
        // Each JSON key is a rule ID. Both checks share its counter ledgers.
        let mut ledgers = HashMap::new();
        for (&rule, partners) in &pool.rule_evidence {
            for (partner, evidence) in partners {
                if self.policy.backing_units(&evidence.counter) > 0 {
                    shared
                        .entry(rule)
                        .or_default()
                        .entry(partner.clone())
                        .or_default();
                    ledgers.entry(rule).or_insert_with(|| pool.ledgers(rule));
                }
            }
        }
        if ledgers.is_empty() {
            return Ok(shared);
        }
        let mut stmt = self.db.prepare_cached(SHARED_SUPPORT)?;
        let mut rows = stmt.query([serde_json::to_string(&ledgers)?])?;
        while let Some(row) = rows.next()? {
            let rule = BeliefId(row.get(0)?);
            let partner: String = row.get(1)?;
            if let Some(ids) = shared
                .get_mut(&rule)
                .and_then(|partners| partners.get_mut(&partner))
            {
                ids.insert(BeliefId(row.get(2)?));
            }
        }
        Ok(shared)
    }

    fn unanswered_exception(
        &self,
        pool: &Pool,
        shared: &SharedSupport,
    ) -> Result<Option<Exception>> {
        if pool.candidates.is_empty() || shared.is_empty() {
            return Ok(None);
        }
        let mut previous = HashMap::<BeliefId, HashMap<String, String>>::new();
        let mut stmt = self.db.prepare_cached(
            "SELECT rule_id, partner_id, considered_json FROM consolidation_exception
             WHERE rule_id IN (SELECT value FROM json_each(?))",
        )?;
        let rules: Vec<_> = shared.keys().collect();
        let mut rows = stmt.query([serde_json::to_string(&rules)?])?;
        while let Some(row) = rows.next()? {
            previous
                .entry(BeliefId(row.get(0)?))
                .or_default()
                .insert(row.get(1)?, row.get(2)?);
        }
        for rule in pool.rules_by_id() {
            let Some(support) = shared.get(&rule.id) else {
                continue;
            };
            for partner in &pool.partners {
                let Some(matched) = support.get(partner) else {
                    continue;
                };
                let mut cases: Vec<_> = pool
                    .candidates
                    .iter()
                    .filter(|c| &c.partner == partner && matched.contains(&c.id))
                    .collect();
                if !cases.iter().any(|c| c.backing > 0) {
                    continue;
                }
                cases.sort_by_key(|c| c.id.0);
                let ids: Vec<_> = cases.iter().map(|c| c.id).collect();
                if let Some(record) = previous.get(&rule.id).and_then(|p| p.get(partner)) {
                    let answered: HashSet<BeliefId> = serde_json::from_str(record)?;
                    if ids.iter().all(|id| answered.contains(id)) {
                        continue;
                    }
                }
                if !self.established(&ids)? {
                    continue;
                }
                return Ok(Some(Exception {
                    partner: partner.clone(),
                    rule: rule.related(),
                    cases: cases
                        .into_iter()
                        .map(|c| Related {
                            id: c.id,
                            statement: c.statement.clone(),
                        })
                        .collect(),
                    merged: pool
                        .merged
                        .iter()
                        .filter(|r| r.id != rule.id)
                        .map(Merged::related)
                        .collect(),
                    seeds: pool.seeds.clone(),
                }));
            }
        }
        Ok(None)
    }

    fn unanswered_recognition(
        &self,
        pool: &Pool,
        shared: &SharedSupport,
    ) -> Result<Option<Recognition>> {
        let Some(newest) = pool.recognition_ledgers.values().map(|id| id.0).max() else {
            return Ok(None);
        };
        let older: Vec<_> = shared.keys().filter(|id| id.0 < newest).collect();
        if older.is_empty() {
            return Ok(None);
        }
        let answered = self
            .db
            .prepare_cached(
                "SELECT rule_id, belief_id FROM consolidation_recognition
                 WHERE rule_id IN (SELECT value FROM json_each(?))",
            )?
            .query_map([serde_json::to_string(&older)?], |row| {
                Ok((BeliefId(row.get(0)?), BeliefId(row.get(1)?)))
            })?
            .collect::<rusqlite::Result<HashSet<_>>>()?;
        let rules = pool.rules_by_id();
        for rule in rules.iter().take_while(|r| r.id.0 < newest) {
            let Some(support) = shared.get(&rule.id) else {
                continue;
            };
            let mut matches = HashSet::new();
            for id in support.values().flatten() {
                if let Some(&existing) = pool.recognition_ledgers.get(id)
                    && existing.0 > rule.id.0
                    && !answered.contains(&(rule.id, existing))
                {
                    matches.insert(existing);
                }
            }
            if matches.is_empty() {
                continue;
            }
            if let Some(existing) = rules.iter().find(|r| matches.contains(&r.id)) {
                return Ok(Some(Recognition {
                    rule: rule.related(),
                    existing: existing.related(),
                }));
            }
        }
        Ok(None)
    }

    fn established(&self, sources: &[BeliefId]) -> Result<bool> {
        Ok(self
            .global_status(&self.global_evidence(sources)?, 0, &HashSet::new(), None)
            .0
            != BeliefStatus::Hypothesis)
    }

    fn consolidation_input(&self, pool: Pool) -> Result<Option<Input>> {
        let Pool {
            mut candidates,
            partners,
            references,
            merged,
            seeds,
            ..
        } = pool;
        // Count all distinct support here. Opposition depends on the proposed subset.
        let ids: Vec<_> = candidates.iter().map(|c| c.id).collect();
        let evidence = self.global_evidence(&ids)?;
        let units: Vec<u32> = partners
            .iter()
            .map(|p| {
                evidence
                    .get(p)
                    .map_or(0, |e| self.policy.backing_units(&e.support))
            })
            .collect();
        if units.iter().sum::<u32>() < self.policy.min_backing_units {
            return Ok(None);
        }
        if !references.is_empty() {
            let mut shared = self.db.prepare_cached(
                "SELECT DISTINCT candidate.belief_id, other.belief_id
                 FROM belief_trace candidate JOIN belief_trace other USING (trace_id)
                 WHERE candidate.belief_id IN (SELECT value FROM json_each(?))
                 ORDER BY candidate.belief_id, other.belief_id",
            )?;
            let mut by_id: HashMap<_, _> = candidates.iter_mut().map(|c| (c.id, c)).collect();
            let mut rows = shared.query([serde_json::to_string(&ids)?])?;
            while let Some(row) = rows.next()? {
                let candidate_id = BeliefId(row.get(0)?);
                let id = BeliefId(row.get(1)?);
                if let Some((partner, statement)) = references.get(&id)
                    && let Some(candidate) = by_id.get_mut(&candidate_id)
                    && partner == &candidate.partner
                {
                    candidate.related.push(Related {
                        id,
                        statement: statement.clone(),
                    });
                }
            }
        }
        let labels: HashMap<_, _> = partners
            .into_iter()
            .enumerate()
            .map(|(i, p)| (p, format!("p{}", i + 1)))
            .collect();
        for c in &mut candidates {
            c.partner = labels[&c.partner].clone();
        }
        Ok(Some(Input {
            candidates,
            merged,
            seeds,
            units,
        }))
    }

    /// Builds the consolidation input without calling a model.
    /// Candidates can include beliefs about other partners. Keep this input out of
    /// model calls that generate a reply to a partner.
    /// Ignores learning leases and returns `None` when no unanswered input is ready.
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
        let request = input.request()?;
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
    pub fn run_consolidation_step(
        &self,
        generator: &dyn ReflectionGenerator,
        cancel: &Cancel,
    ) -> Result<Option<ConsolidationRun>> {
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
        self.finish_consolidation(&material, None, &outcome, generator.model_id())
            .map(Some)
    }

    pub(crate) fn finish_consolidation(
        &self,
        material: &ConsolidationMaterial,
        token: Option<&str>,
        outcome: &LeaseOutcome,
        model_id: &str,
    ) -> Result<ConsolidationRun> {
        let (tx, owned) = self.begin_learning_commit(token, outcome, Some(model_id))?;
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
                Some(model_id),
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

    fn recognize_exception(
        &self,
        tx: &Transaction<'_>,
        input: &Recognition,
        reply: &str,
    ) -> Result<ConsolidationResult> {
        let rule = input.rule.id;
        let exception = input.existing.id;
        match serde_json::from_str::<Object<RecognitionReply>>(proposal_json(reply)) {
            Err(error) => return Ok(ConsolidationResult::Invalid(error.to_string())),
            Ok(Object(answer)) if answer.narrower_conditions && answer.different_outcome => {}
            Ok(_) => return Ok(ConsolidationResult::NoProposal),
        }
        tx.execute(
            "INSERT INTO belief_exception(belief_id, rule_id) VALUES (?, ?)",
            [exception.0, rule.0],
        )?;
        self.record_consolidation(
            tx,
            &[ConsolidationChange {
                belief_id: exception,
                sources: Vec::new(),
                exception_of: Some(rule),
                recognized: true,
            }],
        )?;
        Ok(ConsolidationResult::Recognized { exception, rule })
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
