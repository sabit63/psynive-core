use crate::{
    BeliefScope, Cancel, Embedding, Error, InputId, Psynive, Result, SemanticSearch,
    background_name, context::originals_search, validate_id,
};
use memnive_core::{
    ConversationContextInput, FindInput, FindRecord, Memory, Period, ScopeId, SearchRecord,
};
use rusqlite::{OptionalExtension, params_from_iter};
use std::collections::{HashMap, HashSet};

const INPUT_BATCH_SIZE: usize = 500;
pub(crate) const MAX_CURSOR_BYTES: usize = 1024;

/// Materials to include. All three are enabled by default.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemoryTargets {
    /// Include utterances and replies.
    pub conversation: bool,
    /// Include notes saved for this partner.
    pub notes: bool,
    /// Include partner-specific and global background.
    pub background: bool,
}

impl MemoryTargets {
    pub(super) const BACKGROUND: Self = Self {
        conversation: false,
        notes: false,
        background: true,
    };
}

impl Default for MemoryTargets {
    fn default() -> Self {
        Self {
            conversation: true,
            notes: true,
            background: true,
        }
    }
}

/// Provenance recorded when the original was saved.
/// Treat unknown variants as private.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum MemorySource {
    /// An original from the partner.
    Utterance,
    /// A saved response to the partner.
    Reply,
    /// A host-authored partner note.
    Note,
    /// A background document with the indicated audience.
    Background(BeliefScope),
}

fn conversation_owner(owner: &str) -> Result<MemorySource> {
    match owner {
        "partner" => Ok(MemorySource::Utterance),
        "persona" => Ok(MemorySource::Reply),
        _ => Err(Error::Invalid("owner")),
    }
}

#[derive(Default)]
pub(super) struct ConversationSources {
    sources: HashMap<InputId, MemorySource>,
    // Report owner errors in caller order, only for hits actually consumed.
    errors: HashMap<InputId, Error>,
}

impl ConversationSources {
    pub(super) fn readable(&self, id: InputId) -> bool {
        self.sources.contains_key(&id)
    }

    pub(super) fn get(&mut self, id: InputId) -> Result<Option<MemorySource>> {
        if let Some(error) = self.errors.remove(&id) {
            return Err(error);
        }
        Ok(self.sources.get(&id).cloned())
    }
}

/// Readable original and its provenance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryItem {
    /// Store identifier for retrieving this original again.
    pub input_id: InputId,
    /// Role or document scope of the original.
    pub source: MemorySource,
    /// Original UTC Unix milliseconds, absent for undated background.
    pub occurred_at: Option<i64>,
    /// Complete body as stored.
    pub text: String,
}

impl MemoryItem {
    pub(super) fn new(memory: Memory, source: MemorySource) -> Self {
        Self {
            input_id: memory.attributes.input_id,
            source,
            occurred_at: memory.attributes.occurred_at,
            text: memory.body,
        }
    }
}

/// Ranked search over a partner's selected sources.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SearchMemoriesInput {
    /// Partner whose accessible scopes are searched.
    pub partner_id: String,
    /// Text used to rank matching originals.
    pub query: String,
    /// Sources to include in the search.
    pub targets: MemoryTargets,
    /// 1 to 100, default 20.
    pub limit: Option<u32>,
    /// Optional minimum similarity for semantic matches.
    pub min_similarity: Option<f64>,
}

/// Ranked originals with the status of semantic retrieval.
#[derive(Debug, Clone, PartialEq)]
pub struct SearchMemoriesOutput {
    /// Readable matches in ranking order.
    pub items: Vec<MemoryItem>,
    /// Whether semantic retrieval contributed or failed.
    pub semantic: SemanticSearch,
}

/// Filters and continuation for browsing originals by time.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FindMemoriesInput {
    /// Partner whose accessible scopes are searched.
    pub partner_id: String,
    /// Sources to include in the search.
    pub targets: MemoryTargets,
    /// Require all supplied words, or omit to browse without a text filter.
    pub words: Option<String>,
    /// Inclusive start in UTC Unix milliseconds.
    pub from: Option<i64>,
    /// Exclusive end in UTC Unix milliseconds.
    pub to: Option<i64>,
    /// Continuation from the previous page with identical filters.
    pub cursor: Option<String>,
}

/// One page of readable originals in reverse chronological order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MemoryPage {
    /// Up to twenty matching originals.
    pub items: Vec<MemoryItem>,
    /// Opaque continuation for the same partner and filters.
    pub next_cursor: Option<String>,
}

pub(super) struct Scopes {
    pub(super) conversation: Option<ScopeId>,
    pub(super) notes: Option<ScopeId>,
    pub(super) background: HashMap<ScopeId, BeliefScope>,
}

impl Scopes {
    pub(super) fn supports(&self, embedding: &Embedding<'_>) -> bool {
        (embedding.materials.conversation && self.conversation.is_some())
            || (embedding.materials.background && !self.background.is_empty())
    }

    pub(super) fn ids(&self) -> Vec<ScopeId> {
        self.conversation
            .into_iter()
            .chain(self.notes)
            .chain(self.background.keys().copied())
            .collect()
    }
}

impl Psynive {
    pub(super) fn read_scopes(
        &self,
        partner: &str,
        targets: MemoryTargets,
        cancel: &Cancel,
    ) -> Result<Scopes> {
        validate_id("partner_id", partner)?;
        cancel.check()?;
        let mut scopes = Scopes {
            conversation: if targets.conversation {
                self.scope(partner)?
            } else {
                None
            },
            notes: None,
            background: HashMap::new(),
        };
        if targets.notes || targets.background {
            let note_name = format!("notes-{partner}");
            let owner = BeliefScope::Partner(partner.to_owned());
            let shared_name = background_name(&BeliefScope::Global)?;
            let partner_name = background_name(&owner)?;
            for (name, id) in self.local_scopes(cancel)? {
                if targets.notes && name == note_name {
                    scopes.notes = Some(id);
                } else if targets.background && name == shared_name {
                    scopes.background.insert(id, BeliefScope::Global);
                } else if targets.background && name == partner_name {
                    scopes.background.insert(id, owner.clone());
                }
            }
        }
        Ok(scopes)
    }

    pub(super) fn conversation_source(
        &self,
        partner: &str,
        id: InputId,
    ) -> Result<Option<MemorySource>> {
        let owner = self
            .db
            .prepare_cached(
                "SELECT owner FROM recorded_input WHERE partner_id = ?1 AND input_id = ?2
             AND NOT EXISTS (SELECT 1 FROM forgotten_input WHERE input_id = ?2)",
            )?
            .query_row((partner, id), |row| row.get::<_, String>(0))
            .optional()?;
        owner.as_deref().map(conversation_owner).transpose()
    }

    pub(super) fn conversation_sources(
        &self,
        partner: &str,
        ids: &[InputId],
    ) -> Result<ConversationSources> {
        let mut result = ConversationSources::default();
        for chunk in ids.chunks(INPUT_BATCH_SIZE) {
            let placeholders = vec!["?"; chunk.len()].join(",");
            let mut stmt = self.db.prepare_cached(&format!(
                "SELECT r.owner, r.input_id FROM recorded_input r
                 WHERE r.partner_id = ? AND r.input_id IN ({placeholders})
                   AND NOT EXISTS (SELECT 1 FROM forgotten_input f WHERE f.input_id = r.input_id)"
            ))?;
            let params = rusqlite::params![partner];
            let ids = chunk.iter().map(|id| id as &dyn rusqlite::ToSql);
            let mut rows = stmt.query(params_from_iter(params.iter().copied().chain(ids)))?;
            while let Some(row) = rows.next()? {
                let id = row.get(1)?;
                let owner = row.get::<_, String>(0).map_err(Error::from);
                match owner.and_then(|owner| conversation_owner(&owner)) {
                    Ok(source) => {
                        result.sources.insert(id, source);
                    }
                    Err(error) => {
                        result.errors.insert(id, error);
                    }
                }
            }
        }
        Ok(result)
    }

    pub(super) fn forgotten_inputs(&self, ids: &[InputId]) -> Result<HashSet<InputId>> {
        let mut forgotten = HashSet::new();
        for chunk in ids.chunks(INPUT_BATCH_SIZE) {
            let placeholders = vec!["?"; chunk.len()].join(",");
            let mut stmt = self.db.prepare_cached(&format!(
                "SELECT input_id FROM forgotten_input WHERE input_id IN ({placeholders})"
            ))?;
            let mut rows = stmt.query(params_from_iter(chunk))?;
            while let Some(row) = rows.next()? {
                forgotten.insert(row.get(0)?);
            }
        }
        Ok(forgotten)
    }

    pub(super) fn read_item(
        &self,
        partner: &str,
        scopes: &Scopes,
        scope: ScopeId,
        id: InputId,
        cancel: &Cancel,
    ) -> Result<Option<MemoryItem>> {
        let source = if Some(scope) == scopes.conversation {
            let Some(source) = self.conversation_source(partner, id)? else {
                return Ok(None);
            };
            source
        } else if Some(scope) == scopes.notes {
            if self.is_forgotten(id)? {
                return Ok(None);
            }
            MemorySource::Note
        } else if let Some(background) = scopes.background.get(&scope) {
            MemorySource::Background(background.clone())
        } else {
            return Ok(None);
        };
        Ok(self
            .memory
            .get(scope, id, cancel)?
            .map(|memory| MemoryItem::new(memory, source)))
    }

    /// Fetch each scope once, keeping the caller's ranking and provenance.
    pub(super) fn read_hits<T>(
        &self,
        hits: Vec<(ScopeId, InputId, T)>,
        cancel: &Cancel,
    ) -> Result<Vec<(Memory, T)>> {
        let mut by_scope = HashMap::<_, Vec<_>>::new();
        for (scope, id, _) in &hits {
            by_scope.entry(*scope).or_default().push(*id);
        }
        let mut memories = HashMap::with_capacity(hits.len());
        for (scope, ids) in by_scope {
            for memory in self.memory.get_many(scope, &ids, cancel)? {
                memories.insert((scope, memory.attributes.input_id), memory);
            }
        }
        Ok(hits
            .into_iter()
            .filter_map(|(scope, id, source)| {
                memories.remove(&(scope, id)).map(|memory| (memory, source))
            })
            .collect())
    }

    /// Reads full originals in match order. Only conversations and background have vectors.
    ///
    /// # Errors
    /// Fails for invalid search parameters, cancellation or an error reading scopes or
    /// originals.
    pub fn search_memories(
        &self,
        input: &SearchMemoriesInput,
        embedding: Option<&Embedding<'_>>,
        cancel: &Cancel,
    ) -> Result<SearchMemoriesOutput> {
        let partner = &input.partner_id;
        let scopes = self.read_scopes(partner, input.targets, cancel)?;
        if input.limit.is_some_and(|n| !(1..=100).contains(&n)) {
            return Err(Error::Invalid("limit"));
        }
        let ids = scopes.ids();
        if ids.is_empty() {
            return Ok(SearchMemoriesOutput {
                items: Vec::new(),
                semantic: SemanticSearch::NotRequested,
            });
        }
        let embedding = embedding.filter(|e| scopes.supports(e));
        let output = self.memory.search(
            &originals_search(
                ids,
                &input.query,
                input.limit,
                input
                    .min_similarity
                    .or_else(|| embedding.and_then(|e| e.min_similarity)),
            ),
            embedding.map(|e| e.embedder),
            cancel,
        )?;
        let mut hits = Vec::new();
        let mut conversation = Vec::new();
        let mut notes = Vec::new();
        for hit in output.hits {
            let SearchRecord::Memory { attributes, .. } = hit.record else {
                continue;
            };
            let id = attributes.input_id;
            if Some(hit.scope_id) == scopes.conversation {
                conversation.push(id);
            } else if Some(hit.scope_id) == scopes.notes {
                notes.push(id);
            }
            hits.push((hit.scope_id, id));
        }
        let mut sources = self.conversation_sources(partner, &conversation)?;
        let forgotten = self.forgotten_inputs(&notes)?;
        let mut readable = Vec::new();
        for (scope, id) in hits {
            let source = if Some(scope) == scopes.conversation {
                sources.get(id)?
            } else if Some(scope) == scopes.notes {
                (!forgotten.contains(&id)).then_some(MemorySource::Note)
            } else {
                scopes
                    .background
                    .get(&scope)
                    .cloned()
                    .map(MemorySource::Background)
            };
            if let Some(source) = source {
                readable.push((scope, id, source));
            }
        }
        let items = self
            .read_hits(readable, cancel)?
            .into_iter()
            .map(|(memory, source)| MemoryItem::new(memory, source))
            .collect();
        Ok(SearchMemoriesOutput {
            items,
            semantic: output.semantic,
        })
    }

    /// Reads up to 20 originals, newest first, skipping unreadable pages.
    ///
    /// # Errors
    /// Fails for invalid filters, a mismatched cursor, cancellation or a store read error.
    pub fn find_memories(&self, input: &FindMemoriesInput, cancel: &Cancel) -> Result<MemoryPage> {
        let partner = &input.partner_id;
        let targets = input.targets;
        let scopes = self.read_scopes(partner, targets, cancel)?;
        // Different partners or target selections can resolve to the same set of scopes.
        let prefix = format!(
            "{partner}:{}{}{}:",
            targets.conversation, targets.notes, targets.background
        );
        let cursor = input
            .cursor
            .as_deref()
            .map(|c| {
                if c.len() > prefix.len().saturating_add(MAX_CURSOR_BYTES) {
                    return Err(Error::Invalid("cursor"));
                }
                c.strip_prefix(&prefix)
                    .map(str::to_owned)
                    .ok_or(Error::Invalid("cursor"))
            })
            .transpose()?;
        let scope_ids = scopes.ids();
        if scope_ids.is_empty() {
            if cursor.is_some() {
                return Err(Error::Invalid("cursor"));
            }
            return Ok(MemoryPage::default());
        }
        let query = FindInput {
            scope_ids,
            words: input.words.clone(),
            period: Some(Period {
                from: input.from,
                to: input.to,
            }),
            cursor,
            ..FindInput::default()
        };
        let (items, next_cursor) = self.find_page(query, cancel, |hit| {
            let FindRecord::Memory(attributes) = hit.record else {
                return Err(Error::Invalid("record"));
            };
            self.read_item(partner, &scopes, hit.scope_id, attributes.input_id, cancel)
        })?;
        Ok(MemoryPage {
            items,
            next_cursor: next_cursor.map(|c| format!("{prefix}{c}")),
        })
    }

    /// Reads the anchor and up to 50 originals on each side in conversation order.
    ///
    /// # Errors
    /// Fails for invalid bounds or partner, an unavailable anchor, cancellation or store
    /// errors.
    pub fn memory_context(
        &self,
        partner: &str,
        input_id: InputId,
        before: u32,
        after: u32,
        cancel: &Cancel,
    ) -> Result<Vec<MemoryItem>> {
        validate_id("partner_id", partner)?;
        let scope_id = self.scope(partner)?.ok_or(Error::UtteranceMissing)?;
        let window = self
            .memory
            .conversation_context(
                &ConversationContextInput {
                    scope_id,
                    input_id,
                    before,
                    after,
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
        let mut sources = self.conversation_sources(partner, &ids)?;
        let mut items = Vec::new();
        for (index, memory) in window.memories.into_iter().enumerate() {
            if let Some(source) = sources.get(memory.attributes.input_id)? {
                items.push(MemoryItem::new(memory, source));
            } else if index == window.anchor {
                return Err(Error::UtteranceMissing);
            }
        }
        Ok(items)
    }
}
