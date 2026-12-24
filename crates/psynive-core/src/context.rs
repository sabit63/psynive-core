use crate::{
    ApiError, BeliefId, BeliefScope, BeliefStatus, Cancel, ContextTrait, ContextValue, Embedding,
    Error, InputId, MemoryTargets, Psynive, Result, SemanticSearch, validate_id, validate_ids,
};
use memnive_core::{
    CompletedVectorStep, ConversationContextInput, Memory, PreparedVectorStep, RecordKind, ScopeId,
    SearchInput, SearchRecord, SearchScope, VectorPolicy, VectorStepOutcome, VectorStepReport,
    VectorSubject,
};
use rusqlite::OptionalExtension;
use std::cell::Cell;
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};

// Keep ledger lookups outside the trace lookup, even for partners with a long history.
pub(super) const SAID_MESSAGES: &str = "
    WITH ledgers(pos, belief_id) AS (
        SELECT key, value FROM json_each(?1)
        UNION ALL
        SELECT j.key, s.source_id FROM json_each(?1) j
        CROSS JOIN belief_source s ON s.belief_id = j.value
        CROSS JOIN belief src ON src.belief_id = s.source_id
        WHERE src.closed IS NULL
    )
    SELECT l.pos, t.input_id FROM ledgers l
    CROSS JOIN belief_trace b ON b.belief_id = l.belief_id
    CROSS JOIN experience_trace t ON t.trace_id = b.trace_id
    WHERE t.partner_id = ?2 AND t.session_id IS NOT ?3
      AND EXISTS (SELECT 1 FROM recorded_input r WHERE r.input_id = t.input_id AND r.partner_id = ?2)
      AND NOT EXISTS (SELECT 1 FROM forgotten_input f WHERE f.input_id = t.input_id)
    ORDER BY l.pos, t.occurred_at DESC, t.trace_id DESC";

/// Work performed by one embedding step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VectorReport {
    pub idle: bool,
    pub calls: u32,
    pub saved: u32,
    /// Records marked failed, excluding failures of the whole batch.
    pub failed: usize,
    pub api_error: Option<ApiError>,
}

impl VectorReport {
    fn idle() -> Self {
        Self {
            idle: true,
            calls: 0,
            saved: 0,
            failed: 0,
            api_error: None,
        }
    }

    pub(crate) fn from_report(batch: VectorStepReport) -> Self {
        let mut report = Self {
            idle: false,
            calls: batch.calls,
            ..Self::idle()
        };
        match batch.outcome {
            VectorStepOutcome::Saved { saved, marked } => {
                report.saved = saved;
                report.failed = marked.len();
            }
            VectorStepOutcome::ApiFailed(error) => report.api_error = Some(error),
            VectorStepOutcome::Stale | VectorStepOutcome::NotAdmitted => {}
        }
        report
    }
}

pub(crate) struct VectorWork<'a> {
    prepared: PreparedVectorStep,
    embedder: &'a dyn crate::Embedder,
    conversation: Option<ScopeId>,
}

impl VectorWork<'_> {
    pub(crate) fn embed(self, cancel: &Cancel) -> Result<CompletedVectorStep> {
        self.embed_with_renewal(cancel, || Ok(()))
    }

    pub(crate) fn embed_with_renewal(
        self,
        cancel: &Cancel,
        renew: impl Fn() -> Result<()>,
    ) -> Result<CompletedVectorStep> {
        let first = Cell::new(true);
        let failure = Cell::new(None);
        let admit = |scope, subject| {
            // Only background scopes may supply claims and entities.
            if subject != VectorSubject::Memory && Some(scope) == self.conversation {
                return false;
            }
            // A split batch or provider check has its own HTTP timeout.
            if !first.replace(false)
                && let Err(error) = renew()
            {
                failure.set(Some(error));
                return false;
            }
            true
        };
        let completed = self.prepared.embed(self.embedder, &admit, cancel)?;
        match failure.into_inner() {
            Some(error) => Err(error),
            None => Ok(completed),
        }
    }
}

/// A partner session and the query for retrieving earlier messages and background.
#[derive(Debug, Clone, PartialEq)]
pub struct TurnContextInput {
    pub partner_id: String,
    pub session_id: String,
    pub query: String,
    /// Unicode scalar limit for statements and said-message texts. Fixed seeds always
    /// stay, even over budget. None leaves the context unlimited.
    pub belief_budget: Option<usize>,
    pub min_similarity: Option<f64>,
}

/// Selected earlier messages to keep in reply context, paired with caller-defined output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EarlierSelection<T> {
    /// IDs outside the supplied candidates are ignored.
    pub included: HashSet<InputId>,
    /// Returned alongside the prepared context.
    pub output: T,
}

impl EarlierSelection<()> {
    pub(crate) fn all(candidates: &[Message]) -> Self {
        Self {
            included: candidates.iter().map(|m| m.input_id).collect(),
            output: (),
        }
    }
}

/// Materials for the host to use when composing a reply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnContext {
    pub profile: String,
    pub traits: Vec<ContextTrait>,
    pub values: Vec<ContextValue>,
    pub voice: serde_json::Value,
    pub beliefs: Vec<ContextBelief>,
    /// Otherwise visible beliefs omitted due to effective replacements, in ID order.
    pub replaced: Vec<BeliefId>,
    /// Otherwise visible global beliefs omitted for this partner, in ID order.
    pub withheld: Vec<BeliefId>,
    /// Otherwise visible beliefs excluded by the character budget, in ID order.
    pub omitted: Vec<BeliefId>,
    /// Every remaining note the host saved for this partner, in save order.
    pub notes: Vec<Message>,
    /// Up to five matching documents across shared and partner background.
    pub background: Vec<Background>,
    pub recent: Vec<Message>,
    pub earlier: Vec<Message>,
    pub memories: Vec<Message>,
    /// Attribute replies marked [crate::ContextDelivery::NotSupplied] to the host,
    /// including turns with unconfirmed delivery. During selection this covers only
    /// `earlier` candidates, then selected `earlier` and `memories`. Empty for standalone personas.
    pub host_replies: HashSet<InputId>,
    /// Reply IDs mapped to their utterance IDs when both are in `earlier`.
    /// Empty for standalone personas.
    pub earlier_pairs: HashMap<InputId, InputId>,
    /// `None` for standalone personas or when this partner and session have no
    /// surviving [crate::ContextDelivery::Supplied] turn. Otherwise, the IDs in
    /// `earlier` likely already available when the last such turn was prepared.
    /// Covers all candidates during selection and only retained messages afterward.
    /// This estimates availability, not actual selection or delivery. Both the
    /// reply and memory save must predate that turn's utterance, and the turn
    /// must have been committed earlier. Clock skew or changes to the candidate
    /// window can make this estimate inaccurate.
    pub previously_available_earlier: Option<HashSet<InputId>>,
    pub semantic: SemanticSearch,
}

/// A visible belief with up to three messages this partner linked to it, oldest
/// first, regardless of stance. Fixed seed beliefs omit these messages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextBelief {
    pub scope: BeliefScope,
    pub id: BeliefId,
    pub statement: String,
    pub is_seed: bool,
    pub contested: bool,
    /// The rule this exception narrows in this context. `None` does not rule out
    /// a stored relation. Read it with [`Psynive::belief_exception_of`].
    pub exception_of: Option<BeliefId>,
    pub said: Vec<Message>,
}

/// Background material the host saved, matched by the query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Background {
    /// Where it was saved: shared, or this partner's.
    pub scope: BeliefScope,
    pub input_id: InputId,
    /// The whole saved text, not an excerpt.
    pub text: String,
    pub occurred_at: Option<i64>,
}

/// A background search independent of any session or turn.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct SearchBackgroundsInput<'a> {
    /// Include this partner's background alongside global documents.
    pub partner_id: &'a str,
    /// Text used for both lexical and optional semantic search.
    pub query: &'a str,
    /// Overrides the embedding's similarity floor, then the memory store's default.
    pub min_similarity: Option<f64>,
    /// Reuse and store query vectors in the host's in-memory cache. Defaults to false.
    pub query_vector_cache: bool,
}

/// Results of [crate::SharedPersona::search_backgrounds].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchBackgroundsOutput {
    /// Up to five matching documents in the same order as [TurnContext::background].
    pub items: Vec<Background>,
    /// Outcome of embedding the query, including failures with lexical results.
    pub semantic: SemanticSearch,
}

/// A complete message with its original UTC Unix timestamp in milliseconds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    pub input_id: InputId,
    pub speaker: String,
    pub text: String,
    pub occurred_at: i64,
}

pub(super) fn message(memory: Memory) -> Result<Message> {
    let attributes = memory.attributes;
    Ok(Message {
        input_id: attributes.input_id,
        speaker: attributes.speaker.ok_or(Error::Invalid("speaker"))?,
        text: memory.body,
        occurred_at: attributes
            .occurred_at
            .ok_or(Error::Invalid("occurred_at"))?,
    })
}

fn belief_chars(belief: &ContextBelief) -> usize {
    belief.statement.chars().count()
        + belief
            .said
            .iter()
            .map(|m| m.text.chars().count())
            .sum::<usize>()
}

impl TurnContext {
    fn apply_belief_budget(
        &mut self,
        mut remaining: usize,
        fixed_count: usize,
        last_support: &HashMap<BeliefId, i64>,
        mut measure: impl FnMut(&ContextBelief) -> usize,
    ) {
        let beliefs = &self.beliefs[fixed_count..];
        let mut candidates: Vec<_> = beliefs.iter().map(|b| (b.id, measure(b))).collect();
        if candidates
            .iter()
            .try_fold(remaining, |left, (_, size)| left.checked_sub(*size))
            .is_some()
        {
            return;
        }
        candidates.sort_unstable_by_key(|(id, _)| (Reverse(last_support.get(id)), id.0));
        let mut pending: HashMap<_, _> = candidates.iter().copied().collect();
        let mut exceptions = HashMap::<_, Vec<_>>::new();
        for belief in beliefs {
            if let Some(rule) = belief.exception_of {
                exceptions.entry(rule).or_default().push(belief.id);
            }
        }
        // Each exception has one earlier rule, so a group visits each ID at most once.
        let mut group = Vec::new();
        'candidate: for (id, _) in candidates {
            if !pending.contains_key(&id) {
                continue;
            }
            group.clear();
            group.push(id);
            let mut left = remaining;
            let mut index = 0;
            while let Some(&member) = group.get(index) {
                let Some(next) = left.checked_sub(pending[&member]) else {
                    continue 'candidate;
                };
                left = next;
                if let Some(children) = exceptions.get(&member) {
                    group.extend(children.iter().filter(|id| pending.contains_key(id)));
                }
                index += 1;
            }
            remaining = left;
            for member in &group {
                pending.remove(member);
            }
        }
        // The view lists budget candidates in ID order.
        self.beliefs.retain_mut(|b| {
            if pending.contains_key(&b.id) {
                self.omitted.push(b.id);
                return false;
            }
            b.exception_of = b.exception_of.filter(|rule| !pending.contains_key(rule));
            true
        });
    }
}

impl Psynive {
    /// Reads the persona, notes, recent conversation, matching messages and background.
    pub fn prepare_turn_context(
        &self,
        input: &TurnContextInput,
        embedding: Option<&Embedding<'_>>,
        cancel: &Cancel,
    ) -> Result<TurnContext> {
        self.prepare_turn_context_with_selection(input, embedding, cancel, EarlierSelection::all)
            .map(|(context, ())| context)
    }

    /// Prepares reply context and returns the caller's output alongside it.
    ///
    /// `select` receives earlier messages in chronological order, or an empty
    /// slice if there is no conversation scope. Messages omitted from `earlier`
    /// remain eligible for `memories` and belief evidence (`said`). The text of
    /// any additional `said` messages counts toward `belief_budget`.
    ///
    /// `select` runs at most once per call while the persona database is open.
    /// Keep it fast and avoid external I/O or reopening the same persona.
    /// If an earlier step fails, `select` is skipped. Avoid side effects because
    /// retrying the call may run `select` again.
    pub fn prepare_turn_context_with_selection<T>(
        &self,
        input: &TurnContextInput,
        embedding: Option<&Embedding<'_>>,
        cancel: &Cancel,
        select: impl FnOnce(&[Message]) -> EarlierSelection<T>,
    ) -> Result<(TurnContext, T)> {
        self.prepare_context(input, embedding, cancel, |context| {
            let budget = input.belief_budget.map(|limit| {
                let fixed = context.beliefs.iter().map(belief_chars).sum::<usize>();
                (limit.saturating_sub(fixed), belief_chars)
            });
            (select(&context.earlier), budget)
        })
    }

    pub(super) fn prepare_context<T, F>(
        &self,
        input: &TurnContextInput,
        embedding: Option<&Embedding<'_>>,
        cancel: &Cancel,
        select: impl FnOnce(&TurnContext) -> (EarlierSelection<T>, Option<(usize, F)>),
    ) -> Result<(TurnContext, T)>
    where
        F: FnMut(&ContextBelief) -> usize,
    {
        let persona = self.seed()?.into_persona(self, |v| ContextValue {
            statement: v.statement,
            rigidity: v.rigidity,
            level: v.level,
        })?;
        validate_ids(&input.partner_id, &input.session_id)?;
        cancel.check()?;
        let open = self.open_beliefs(&input.partner_id)?;
        let mut withheld = Vec::new();
        let mut replaced = Vec::new();
        let mut fixed_beliefs = Vec::new();
        let mut candidates = Vec::new();
        for b in open.beliefs {
            let fixed = b.is_seed && !b.revisable;
            let beliefs = if fixed {
                &mut fixed_beliefs
            } else {
                if !matches!(b.status, BeliefStatus::Active | BeliefStatus::Contested) {
                    continue;
                }
                if open.withheld.contains(&b.id) {
                    withheld.push(b.id);
                    continue;
                }
                if open.hidden_by_replacement.contains(&b.id) {
                    replaced.push(b.id);
                    continue;
                }
                &mut candidates
            };
            beliefs.push(ContextBelief {
                scope: b.scope,
                id: b.id,
                statement: b.statement,
                is_seed: b.is_seed,
                said: Vec::new(),
                exception_of: None,
                contested: !fixed && b.status == BeliefStatus::Contested,
            });
        }
        let has_query = !input.query.trim().is_empty();
        let scopes = self.read_scopes(
            &input.partner_id,
            MemoryTargets {
                background: has_query,
                ..MemoryTargets::default()
            },
            cancel,
        )?;
        let mut context = TurnContext {
            profile: persona.profile,
            traits: persona.traits,
            values: persona.values,
            voice: persona.voice,
            beliefs: fixed_beliefs,
            replaced,
            withheld,
            omitted: Vec::new(),
            notes: match scopes.notes {
                Some(scope) => self.note_messages(scope, cancel)?,
                None => Vec::new(),
            },
            background: self
                .matching_background(
                    &scopes.background,
                    &SearchBackgroundsInput {
                        partner_id: &input.partner_id,
                        query: &input.query,
                        min_similarity: input.min_similarity,
                        query_vector_cache: true,
                    },
                    embedding,
                    cancel,
                )?
                .items,
            recent: Vec::new(),
            earlier: Vec::new(),
            memories: Vec::new(),
            host_replies: HashSet::new(),
            earlier_pairs: HashMap::new(),
            previously_available_earlier: None,
            semantic: SemanticSearch::NotRequested,
        };
        if let Some(scope_id) = scopes.conversation {
            if !self.shared {
                context.recent = self.recent_messages(scope_id, input, cancel)?;
            }
            let previous = if self.shared {
                self.last_supplied_turn(&input.partner_id, &input.session_id)?
            } else {
                None
            };
            let mut available = HashSet::new();
            context.earlier = self.earlier_messages(
                scope_id,
                &input.partner_id,
                &input.session_id,
                cancel,
                |attributes| {
                    if previous.is_some_and(|(_, start)| attributes.saved_at < start) {
                        available.insert(attributes.input_id);
                    }
                },
            )?;
            if let Some((turn, start)) = previous {
                let mut ids = HashSet::new();
                for message in &context.earlier {
                    let id = message.input_id;
                    if available.contains(&id) && self.turn_precedes(id, turn, start)? {
                        ids.insert(id);
                    }
                }
                context.previously_available_earlier = Some(ids);
            }
            if self.shared {
                let ids: HashSet<_> = context.earlier.iter().map(|m| m.input_id).collect();
                for &reply in &ids {
                    if let Some((utterance, host)) = self.shared_reply(reply)? {
                        if host {
                            context.host_replies.insert(reply);
                        }
                        if ids.contains(&utterance) {
                            context.earlier_pairs.insert(reply, utterance);
                        }
                    }
                }
            }
        }
        let (selection, budget) = select(&context);
        context
            .earlier
            .retain(|m| selection.included.contains(&m.input_id));
        context
            .host_replies
            .retain(|id| selection.included.contains(id));
        if let Some(ids) = &mut context.previously_available_earlier {
            ids.retain(|id| selection.included.contains(id));
        }
        context.earlier_pairs.retain(|reply, utterance| {
            selection.included.contains(reply) && selection.included.contains(utterance)
        });
        if let Some(scope_id) = scopes.conversation {
            let included: HashSet<_> = context
                .recent
                .iter()
                .chain(&context.earlier)
                .map(|m| m.input_id)
                .collect();
            self.said_messages(scope_id, input, &mut candidates, &included, cancel)?;
            if has_query {
                (context.memories, context.semantic) = self.matching_messages(
                    scope_id,
                    input,
                    &included,
                    embedding.filter(|e| e.materials.conversation).copied(),
                    cancel,
                )?;
                if self.shared {
                    for message in &context.memories {
                        if matches!(self.shared_reply(message.input_id)?, Some((_, true))) {
                            context.host_replies.insert(message.input_id);
                        }
                    }
                }
            }
        }
        cancel.check()?;
        let fixed_count = context.beliefs.len();
        context.beliefs.extend(candidates);
        if !open.active_exception_of.is_empty() {
            let visible: HashSet<_> = context.beliefs.iter().map(|b| b.id).collect();
            for belief in &mut context.beliefs {
                belief.exception_of = open
                    .active_exception_of
                    .get(&belief.id)
                    .copied()
                    .filter(|rule| visible.contains(rule));
            }
        }
        if let Some((remaining, measure)) = budget {
            context.apply_belief_budget(remaining, fixed_count, &open.last_support, measure);
        }
        Ok((context, selection.output))
    }

    pub(super) fn background_scopes(
        &self,
        partner_id: &str,
        cancel: &Cancel,
    ) -> Result<HashMap<ScopeId, BeliefScope>> {
        Ok(self
            .read_scopes(partner_id, MemoryTargets::BACKGROUND, cancel)?
            .background)
    }

    pub(super) fn matching_background(
        &self,
        scopes: &HashMap<ScopeId, BeliefScope>,
        input: &SearchBackgroundsInput<'_>,
        embedding: Option<&Embedding<'_>>,
        cancel: &Cancel,
    ) -> Result<SearchBackgroundsOutput> {
        if scopes.is_empty() || input.query.trim().is_empty() {
            return Ok(SearchBackgroundsOutput {
                items: Vec::new(),
                semantic: SemanticSearch::NotRequested,
            });
        }
        let embedding = embedding.filter(|e| e.materials.background);
        let mut search = originals_search(
            scopes.keys().copied().collect(),
            input.query,
            Some(5),
            input
                .min_similarity
                .or_else(|| embedding.and_then(|e| e.min_similarity)),
        );
        search.query_vector_cache = input.query_vector_cache;
        let output = self
            .memory
            .search(&search, embedding.map(|e| e.embedder), cancel)?;
        let mut hits = Vec::new();
        for hit in output.hits {
            let SearchRecord::Memory { attributes, .. } = hit.record else {
                continue;
            };
            let Some(scope) = scopes.get(&hit.scope_id) else {
                continue;
            };
            hits.push((hit.scope_id, attributes.input_id, scope));
        }
        let items = self
            .read_hits(hits, cancel)?
            .into_iter()
            .map(|(memory, scope)| Background {
                scope: scope.clone(),
                input_id: memory.attributes.input_id,
                text: memory.body,
                occurred_at: memory.attributes.occurred_at,
            })
            .collect();
        Ok(SearchBackgroundsOutput {
            items,
            semantic: output.semantic,
        })
    }

    /// Embeds missing vectors in the partner and background scopes, one step at a time.
    /// First deletes originals an interrupted forget left behind, so they are never embedded.
    /// Returns [`Error::Leased`] while a learner holds the persona's vector lease.
    pub fn run_vector_step(
        &self,
        partner_id: &str,
        embedding: &Embedding<'_>,
        cancel: &Cancel,
    ) -> Result<VectorReport> {
        if Self::active_vector_lease(&self.db)?.is_some() {
            return Err(Error::Leased);
        }
        let Some(work) = self.prepare_vector_step(partner_id, embedding, cancel)? else {
            return Ok(VectorReport::idle());
        };
        let completed = work.embed(cancel)?;
        self.commit_vector_step(&completed)
            .map(VectorReport::from_report)
    }

    pub(crate) fn prepare_vector_step<'a>(
        &self,
        partner_id: &str,
        embedding: &Embedding<'a>,
        cancel: &Cancel,
    ) -> Result<Option<VectorWork<'a>>> {
        validate_id("partner_id", partner_id)?;
        self.finish_forgetting(partner_id, cancel)?;
        let conversation = if embedding.materials.conversation {
            self.scope(partner_id)?
        } else {
            None
        };
        let mut scopes = Vec::from_iter(conversation);
        if embedding.materials.background {
            scopes.extend(self.background_scopes(partner_id, cancel)?.into_keys());
        }
        if scopes.is_empty() {
            return Ok(None);
        }
        let prepared = self.memory.prepare_vector_step(
            &scopes,
            &embedding.embedder.target(),
            &VectorPolicy {
                texts_per_call: embedding.texts_per_call,
                ..Default::default()
            },
            cancel,
        )?;
        Ok(prepared.map(|prepared| VectorWork {
            prepared,
            embedder: embedding.embedder,
            conversation,
        }))
    }

    pub(crate) fn commit_vector_step(
        &self,
        completed: &CompletedVectorStep,
    ) -> Result<VectorStepReport> {
        Ok(self.memory.commit_vector_step(completed)?)
    }

    /// Lists every remaining note for this partner in save order.
    pub fn list_notes(&self, partner_id: &str, cancel: &Cancel) -> Result<Vec<Message>> {
        validate_id("partner_id", partner_id)?;
        match self.notes_scope(partner_id, false, cancel)? {
            Some(scope) => self.note_messages(scope, cancel),
            None => Ok(Vec::new()),
        }
    }

    fn note_messages(&self, scope_id: ScopeId, cancel: &Cancel) -> Result<Vec<Message>> {
        let mut notes = Vec::new();
        self.for_each_note(scope_id, cancel, |note| notes.push(note))?;
        Ok(notes)
    }

    pub(super) fn for_each_note(
        &self,
        scope_id: ScopeId,
        cancel: &Cancel,
        mut visit: impl FnMut(Message),
    ) -> Result<()> {
        let mut position = None;
        loop {
            let page = self
                .memory
                .export_memories(scope_id, 100, position, cancel)?;
            let ids: Vec<_> = page
                .memories
                .iter()
                .map(|m| m.attributes.input_id)
                .collect();
            let forgotten = self.forgotten_inputs(&ids)?;
            for memory in page.memories {
                if !forgotten.contains(&memory.attributes.input_id) {
                    visit(Message {
                        input_id: memory.attributes.input_id,
                        speaker: memory.attributes.speaker.unwrap_or_default(),
                        text: memory.body,
                        occurred_at: memory
                            .attributes
                            .occurred_at
                            .ok_or(Error::Invalid("occurred_at"))?,
                    });
                }
            }
            position = page.next;
            if position.is_none() {
                break;
            }
        }
        Ok(())
    }

    fn recent_messages(
        &self,
        scope_id: ScopeId,
        input: &TurnContextInput,
        cancel: &Cancel,
    ) -> Result<Vec<Message>> {
        let anchor = self
            .db
            .query_row(
                &format!(
                    "SELECT input_id FROM {} WHERE partner_id = ? AND session_id = ?
                 ORDER BY occurred_at DESC, trace_id DESC LIMIT 1",
                    self.text_traces()
                ),
                [&input.partner_id, &input.session_id],
                |row| row.get(0),
            )
            .optional()?;
        let Some(input_id) = anchor else {
            return Ok(Vec::new());
        };
        let window = self
            .memory
            .conversation_context(
                &ConversationContextInput {
                    scope_id,
                    input_id,
                    before: 20,
                    after: 50,
                    known_at: None,
                },
                cancel,
            )?
            .ok_or(Error::UtteranceMissing)?;
        let ids: Vec<_> = window
            .memories
            .iter()
            .map(|m| m.attributes.input_id)
            .collect();
        let mut sources = self.conversation_sources(&input.partner_id, &ids)?;
        let mut recent = Vec::new();
        for memory in window.memories {
            if sources.get(memory.attributes.input_id)?.is_some() {
                recent.push(message(memory)?);
            }
        }
        Ok(recent)
    }

    fn said_messages(
        &self,
        scope_id: ScopeId,
        input: &TurnContextInput,
        beliefs: &mut [ContextBelief],
        included: &HashSet<InputId>,
        cancel: &Cancel,
    ) -> Result<()> {
        const SAID_LIMIT: usize = 3;
        if beliefs.is_empty() {
            return Ok(());
        }
        let ids: Vec<_> = beliefs.iter().map(|b| b.id).collect();
        let mut statement = self.db.prepare_cached(SAID_MESSAGES)?;
        let excluded = self.shared.then_some(&input.session_id);
        let mut rows =
            statement.query((serde_json::to_string(&ids)?, &input.partner_id, excluded))?;
        let mut selected = vec![Vec::new(); beliefs.len()];
        while let Some(row) = rows.next()? {
            let said = &mut selected[row.get::<_, u32>(0)? as usize];
            if said.len() == SAID_LIMIT {
                continue;
            }
            let id = row.get::<_, InputId>(1)?;
            if included.contains(&id) || said.contains(&id) {
                continue;
            }
            said.push(id);
        }
        let needed_ids: Vec<_> = selected.iter().flatten().copied().collect();
        if needed_ids.is_empty() {
            return Ok(());
        }
        let memories: HashMap<_, _> = self
            .memory
            .get_many(scope_id, &needed_ids, cancel)?
            .into_iter()
            .map(|memory| (memory.attributes.input_id, memory))
            .collect();
        for (belief, ids) in beliefs.iter_mut().zip(selected) {
            for id in ids {
                let memory = memories.get(&id).ok_or(Error::UtteranceMissing)?;
                belief.said.push(message(memory.clone())?);
            }
            belief.said.reverse();
        }
        Ok(())
    }

    fn matching_messages(
        &self,
        scope_id: ScopeId,
        input: &TurnContextInput,
        included: &HashSet<InputId>,
        embedding: Option<Embedding<'_>>,
        cancel: &Cancel,
    ) -> Result<(Vec<Message>, SemanticSearch)> {
        // The current session is dropped after the search, so look past its hits.
        let limit = if self.shared { 100 } else { 20 };
        let output = self.memory.search(
            &originals_search(
                vec![scope_id],
                &input.query,
                Some(limit),
                input
                    .min_similarity
                    .or_else(|| embedding.and_then(|e| e.min_similarity)),
            ),
            embedding.map(|e| e.embedder),
            cancel,
        )?;
        // Replies have no trace, but both sides carry the stored conversation ID.
        let excluded = if self.shared {
            self.stored_conversation(&input.partner_id, &input.session_id)?
        } else {
            None
        };
        let ids: Vec<_> = output
            .hits
            .into_iter()
            .filter_map(|hit| match hit.record {
                SearchRecord::Memory { attributes, .. }
                    if excluded.is_none() || attributes.conversation_id != excluded =>
                {
                    Some(attributes.input_id)
                }
                _ => None,
            })
            .collect();
        let mut sources = self.conversation_sources(&input.partner_id, &ids)?;
        let mut selected_ids = Vec::new();
        for id in ids {
            if sources.get(id)?.is_none() || included.contains(&id) {
                continue;
            }
            selected_ids.push(id);
            if selected_ids.len() == 5 {
                break;
            }
        }
        if selected_ids.is_empty() {
            return Ok((Vec::new(), output.semantic));
        }
        let mut memories: HashMap<_, _> = self
            .memory
            .get_many(scope_id, &selected_ids, cancel)?
            .into_iter()
            .map(|memory| (memory.attributes.input_id, memory))
            .collect();
        let mut messages = Vec::with_capacity(selected_ids.len());
        for id in selected_ids {
            let memory = memories.remove(&id).ok_or(Error::UtteranceMissing)?;
            messages.push(message(memory)?);
        }
        Ok((messages, output.semantic))
    }
}

pub(super) fn originals_search(
    scope_ids: Vec<ScopeId>,
    query: &str,
    limit: Option<u32>,
    min_similarity: Option<f64>,
) -> SearchInput {
    SearchInput {
        scope_ids,
        query: query.to_owned(),
        scope: SearchScope {
            kinds: vec![RecordKind::Memory],
            include_represented: true,
        },
        limit,
        query_vector_cache: true,
        min_similarity,
        ..SearchInput::default()
    }
}
