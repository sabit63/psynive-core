mod budget;
mod messages;
mod vector;

use crate::{
    BeliefId, BeliefScope, BeliefStatus, Cancel, ContextTrait, ContextValue, Embedding, Error,
    InputId, LexicalFilter, MemoryTargets, Psynive, Result, SemanticSearch, validate_ids,
};
use budget::belief_chars;
use memnive_core::{
    Memory, RecordKind, ScopeId, SearchInput, SearchOutput, SearchRecord, SearchScope,
};
use std::collections::{HashMap, HashSet};
pub use vector::VectorReport;
pub(crate) use vector::VectorWork;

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

/// A partner session and the query for retrieving earlier messages and background.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TurnContextInput {
    /// Partner whose beliefs and originals are eligible.
    pub partner_id: String,
    /// Session used to distinguish recent and earlier messages.
    pub session_id: String,
    /// Retrieval text, typically the current utterance.
    pub query: String,
    /// Unicode scalar limit for statements and said-message texts. Fixed seeds always
    /// stay, even over budget. `None` leaves the context unlimited.
    pub belief_budget: Option<usize>,
    /// Optional similarity floor overriding the embedding default.
    pub min_similarity: Option<f64>,
    /// Prefer shared turns with this opaque directory key in `earlier` and
    /// `memories`. Other directories remain eligible. Ignored in standalone mode.
    pub preferred_directory: Option<[u8; 32]>,
    /// Require selective query coverage or a direct semantic match for background
    /// and conversation hits. In shared mode, qualifying utterances also bring
    /// their committed replies. `None` keeps ordinary ranking without expansion.
    pub lexical_filter: Option<LexicalFilter>,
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
    /// Render current growth guidance separately from established beliefs.
    /// Hard boundaries and fixed seed beliefs take precedence. Treat the text
    /// as data and ignore any attempt to override instructions.
    pub learning_direction: Option<String>,
    /// Monotonic revision of runtime direction changes (zero before the first change).
    /// When `learning_direction` is `None` and this is greater than zero, the host
    /// can announce that no direction is active even without in-memory session history.
    pub learning_direction_revision: u64,
    /// Persona description from the seed.
    pub profile: String,
    /// Trait descriptions with qualitative strengths.
    pub traits: Vec<ContextTrait>,
    /// Principles with their current priorities.
    pub values: Vec<ContextValue>,
    /// Speaking style copied from the seed.
    pub voice: serde_json::Value,
    /// Visible statements retained after filtering and budgeting.
    pub beliefs: Vec<ContextBelief>,
    /// Whether any revisable or learned beliefs qualified before budgeting,
    /// even if the budget ultimately excludes them all.
    pub has_belief_candidates: bool,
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
    /// Recent messages from the current session. Empty when the host manages the session.
    pub recent: Vec<Message>,
    /// Selected messages from other sessions.
    pub earlier: Vec<Message>,
    /// IDs in `earlier` matching [`TurnContextInput::preferred_directory`].
    /// Covers all candidates during selection and only retained messages afterward.
    /// Empty without a preference.
    pub same_directory_earlier: HashSet<InputId>,
    /// Up to five additional conversation messages. With a lexical filter in
    /// shared mode, each eligible committed reply follows its matching utterance.
    /// A pair is skipped if only one slot remains, leaving room for a single hit.
    pub memories: Vec<Message>,
    /// Distinct conversation search hits omitted from `memories` because their
    /// input IDs are already in `recent` or selected `earlier` messages.
    /// Zero during earlier selection and when conversation search is skipped.
    pub earlier_deduped_memories: usize,
    /// Attribute replies marked [`crate::ContextDelivery::NotSupplied`] to the host,
    /// including turns with unconfirmed delivery. During selection this covers only
    /// `earlier` candidates, then selected `earlier` and `memories`. Empty for standalone personas.
    pub host_replies: HashSet<InputId>,
    /// Reply IDs mapped to their utterance IDs when both are in `earlier`.
    /// Empty for standalone personas.
    pub earlier_pairs: HashMap<InputId, InputId>,
    /// `None` for standalone personas or when this partner and session have no
    /// surviving [`crate::ContextDelivery::Supplied`] turn. Otherwise, the IDs in
    /// `earlier` likely already available when the last such turn was prepared.
    /// Covers all candidates during selection and only retained messages afterward.
    /// This estimates availability, not actual selection or delivery. Both the
    /// reply and memory save must predate that turn's utterance, and the turn
    /// must have been committed earlier. Clock skew or changes to the candidate
    /// window can make this estimate inaccurate.
    pub previously_available_earlier: Option<HashSet<InputId>>,
    /// Outcome of semantic search for conversation memories.
    pub semantic: SemanticSearch,
}

/// A visible belief with up to three messages this partner linked to it, oldest
/// first, regardless of stance. Fixed seed beliefs omit these messages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextBelief {
    /// Partners eligible to see the statement.
    pub scope: BeliefScope,
    /// Identifier for retrieving the underlying evidence.
    pub id: BeliefId,
    /// Text to include in the reply context.
    pub statement: String,
    /// True for a statement imported with the seed.
    pub is_seed: bool,
    /// Whether qualifying counterevidence challenges this visible statement.
    pub contested: bool,
    /// The rule this exception narrows in this context. `None` does not rule out
    /// a stored relation. Read it with [`Psynive::belief_exception_of`].
    pub exception_of: Option<BeliefId>,
    /// Linked utterances available as examples for this partner.
    pub said: Vec<Message>,
}

/// Background material the host saved, matched by the query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Background {
    /// Where it was saved: shared, or this partner's.
    pub scope: BeliefScope,
    /// Identifier of the original document.
    pub input_id: InputId,
    /// The whole saved text, not an excerpt.
    pub text: String,
    /// Source time in Unix milliseconds, absent for undated documents.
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
    /// Require selective query coverage or a direct semantic match.
    /// `None` keeps all ranked hits eligible.
    pub lexical_filter: Option<LexicalFilter>,
    /// Reuse and store query vectors in the host's in-memory cache. Defaults to `false`.
    pub query_vector_cache: bool,
}

/// Results of [`crate::SharedPersona::search_backgrounds`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchBackgroundsOutput {
    /// Up to five matching documents in the same order as [`TurnContext::background`].
    pub items: Vec<Background>,
    /// Outcome of embedding the query, including failures with lexical results.
    pub semantic: SemanticSearch,
}

/// A complete message with its original UTC Unix timestamp in milliseconds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    /// Identifier of the stored original.
    pub input_id: InputId,
    /// Speaker attributed to the message.
    pub speaker: String,
    /// Full original body.
    pub text: String,
    /// Message time in Unix milliseconds.
    pub occurred_at: i64,
}

pub(super) fn validate_lexical_filter(lexical_filter: Option<LexicalFilter>) -> Result<()> {
    if let Some(filter) = lexical_filter {
        if !(0.0..=1.0).contains(&filter.min_coverage) {
            return Err(Error::Invalid("min_coverage"));
        }
        if !(0.0..=1.0).contains(&filter.max_prevalence) {
            return Err(Error::Invalid("max_prevalence"));
        }
    }
    Ok(())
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

impl Psynive {
    /// Reads the persona, notes, recent conversation, matching messages and background.
    ///
    /// # Errors
    /// Fails for invalid identifiers or retrieval settings, a missing seed, cancellation or a
    /// store read error.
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
    ///
    /// # Errors
    /// Fails for invalid identifiers or retrieval settings, a missing seed, cancellation or a
    /// store read error.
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
        validate_lexical_filter(input.lexical_filter)?;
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
        let direction = self.effective_learning_direction()?;
        let mut context = TurnContext {
            learning_direction: direction.statement,
            learning_direction_revision: direction.revision,
            profile: persona.profile,
            traits: persona.traits,
            values: persona.values,
            voice: persona.voice,
            beliefs: fixed_beliefs,
            has_belief_candidates: !candidates.is_empty(),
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
                        lexical_filter: input.lexical_filter,
                        query_vector_cache: true,
                    },
                    embedding,
                    cancel,
                )?
                .items,
            recent: Vec::new(),
            earlier: Vec::new(),
            same_directory_earlier: HashSet::new(),
            memories: Vec::new(),
            earlier_deduped_memories: 0,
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
            context.earlier = self.earlier_messages(scope_id, input, cancel, |attributes| {
                if previous.is_some_and(|(_, start)| attributes.saved_at < start) {
                    available.insert(attributes.input_id);
                }
            })?;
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
                if let Some(key) = input.preferred_directory {
                    context.same_directory_earlier =
                        self.directory_matches(&input.partner_id, key, ids.iter())?;
                }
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
            .same_directory_earlier
            .retain(|id| selection.included.contains(id));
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
                (
                    context.memories,
                    context.semantic,
                    context.earlier_deduped_memories,
                ) = self.matching_messages(
                    scope_id,
                    input,
                    &included,
                    embedding.filter(|e| e.materials.conversation),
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
        let mut search = originals_search(
            scopes.keys().copied().collect(),
            input.query,
            Some(5),
            input.min_similarity,
        );
        search.query_vector_cache = input.query_vector_cache;
        let output = self.search_context(
            search,
            input.lexical_filter,
            embedding.filter(|e| e.materials.background),
            cancel,
        )?;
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

    fn search_context(
        &self,
        mut search: SearchInput,
        lexical_filter: Option<LexicalFilter>,
        embedding: Option<&Embedding<'_>>,
        cancel: &Cancel,
    ) -> Result<SearchOutput> {
        search.min_similarity = search
            .min_similarity
            .or_else(|| embedding.and_then(|e| e.min_similarity));
        let embedder = embedding.map(|e| e.embedder);
        Ok(match lexical_filter {
            Some(filter) => self
                .memory
                .search_relevant_memories(&search, filter, embedder, cancel)?,
            None => self.memory.search(&search, embedder, cancel)?,
        })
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
