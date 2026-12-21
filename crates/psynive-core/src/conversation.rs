use crate::{
    ApiError, Cancel, EarlierSelection, Embedder, Embedding, Error, FindMemoriesInput,
    ForgetCandidate, ForgetCandidateInput, ForgetCandidates, ForgetCheck, ForgetPreview,
    ForgetReport, Home, HttpEmbedding, InputId, KnowledgeItem, MemoryItem, MemoryPage,
    MemoryTargets, Message, ModelsJson, Psynive, Result, SearchKnowledgeInput, SearchMemoriesInput,
    SearchMemoriesOutput, Seed, TurnContext, TurnContextInput, TurnInput, UtteranceInput,
    VectorTarget, folder, validate_ids,
};
use memnive_core::{ConversationId, SaveInput, SaveManyOutcome, ScopeId};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};
use uuid::Uuid;

/// A single partner and session. Confirmation state lasts only for this handle.
pub struct Conversation {
    dir: PathBuf,
    partner: String,
    session: String,
    seed: Seed,
    belief_budget: Option<usize>,
    memory_pages: HashMap<String, FindMemoriesInput>,
    cleaned: bool,
    mode: Mode,
    shown: HashMap<InputId, ForgetCandidate>,
    pages: HashMap<String, ForgetCandidateInput>,
    ticket: Option<Ticket>,
}

#[derive(PartialEq, Eq)]
enum Mode {
    Normal,
    Forgetting,
    Ending,
}

struct Ticket {
    token: String,
    ids: Vec<InputId>,
    check: ForgetCheck,
    issued: i64,
}

/// Search originals visible to this conversation's partner.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct MemorySearch<'a> {
    pub query: &'a str,
    pub targets: MemoryTargets,
    pub limit: Option<u32>,
    pub min_similarity: Option<f64>,
}

/// Filter originals by words and a half-open interval of Unix milliseconds.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MemoryFind<'a> {
    pub targets: MemoryTargets,
    pub words: Option<&'a str>,
    pub from: Option<i64>,
    pub to: Option<i64>,
}

/// Search claims derived from shared and partner-specific background.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct KnowledgeSearch<'a> {
    pub query: &'a str,
    pub limit: Option<u32>,
    pub min_similarity: Option<f64>,
}

/// One side of a turn, with its original UTC Unix timestamp in milliseconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TurnMessage<'a> {
    pub text: &'a str,
    pub occurred_at: i64,
    pub dedupe_key: Option<&'a str>,
}

impl TurnMessage<'_> {
    fn validate(&self, field: &'static str) -> Result<()> {
        required(self.text, field)?;
        // save_many skips invalid entries, so check both bodies before saving either.
        if self.text.contains('\0') || self.text.chars().count() > 1_048_576 {
            return Err(Error::Invalid(field));
        }
        if self.occurred_at < 0 {
            return Err(Error::Invalid("occurred_at"));
        }
        Ok(())
    }

    pub(super) fn validate_pair(self, reply: TurnMessage<'_>) -> Result<()> {
        self.validate("message")?;
        reply.validate("text")?;
        if self.dedupe_key.is_some() && self.dedupe_key == reply.dedupe_key {
            return Err(memnive_core::Error::Conflict.into());
        }
        Ok(())
    }

    pub(super) fn save_input(
        self,
        scope_id: ScopeId,
        conversation_id: ConversationId,
        speaker: String,
        tag: &str,
    ) -> SaveInput {
        SaveInput {
            scope_id,
            environment_id: crate::ENVIRONMENT,
            time_zone: None,
            speaker: Some(speaker),
            body: self.text.into(),
            occurred_at: Some(self.occurred_at),
            source_tag: Some(tag.into()),
            conversation_id: Some(conversation_id),
            dedupe_key: self.dedupe_key.map(|s| s.as_bytes().to_vec()),
        }
    }
}

/// Reply context and whether the partner's message was recorded.
#[derive(Debug)]
pub struct Turn {
    pub context: TurnContext,
    pub saved: bool,
}

/// A deletion plan, the shown candidates it covers, and the single-use token for confirming it.
#[derive(Debug)]
pub struct Confirmation {
    pub preview: ForgetPreview,
    pub candidates: Vec<ForgetCandidate>,
    pub token: String,
}

// The reopened Core still validates vectors, caches them across searches
// and reports semantic failures alongside lexical results.
struct PrecomputedEmbedder {
    target: VectorTarget,
    result: std::result::Result<Vec<Vec<f32>>, ApiError>,
}

impl Embedder for PrecomputedEmbedder {
    fn target(&self) -> VectorTarget {
        self.target
    }

    fn embed(&self, _: &[&str], _: &Cancel) -> std::result::Result<Vec<Vec<f32>>, ApiError> {
        self.result.clone()
    }
}

// dedupe_scopes looks across the store. Keep host keys private to their scope.
fn shared_turn_key(scope: ScopeId, key: &[u8]) -> Vec<u8> {
    [b"psynive\0".as_slice(), scope.as_bytes(), key].concat()
}

impl Psynive {
    pub(super) fn save_pair(
        &self,
        partner: &str,
        session_id: &str,
        utterance: TurnMessage<'_>,
        reply: TurnMessage<'_>,
        cancel: &Cancel,
    ) -> Result<(InputId, InputId)> {
        let (tx, message_id, reply_id) =
            self.record_pair(partner, session_id, utterance, reply, cancel)?;
        tx.commit()?;
        Ok((message_id, reply_id))
    }

    // Leave provenance uncommitted so a shared persona can record the turn atomically.
    pub(super) fn record_pair(
        &self,
        partner: &str,
        session_id: &str,
        utterance: TurnMessage<'_>,
        reply: TurnMessage<'_>,
        cancel: &Cancel,
    ) -> Result<(rusqlite::Transaction<'_>, InputId, InputId)> {
        let name = self.seed()?.name;
        crate::validate_distinct_partner(partner, &name)?;
        // A shared save writes both originals together, even if provenance later
        // rolls back. Reject a partial retry before session() can register a new ID.
        let shared_retry = if self.shared
            && let Some(scope) = self.scope(partner)?
        {
            let (Some(u), Some(r)) = (utterance.dedupe_key, reply.dedupe_key) else {
                return Err(Error::Invalid("dedupe_key"));
            };
            let keys = [u, r].map(|key| shared_turn_key(scope, key.as_bytes()));
            let scopes = self.memory.dedupe_scopes(&keys, cancel)?;
            let known = scopes[0].contains(&scope);
            if known != scopes[1].contains(&scope) {
                return Err(memnive_core::Error::Conflict.into());
            }
            known
        } else {
            false
        };
        let (scope, session) = self.session(partner, session_id, cancel)?;
        let mut inputs = [
            utterance.save_input(scope, session, partner.to_owned(), "utterance"),
            reply.save_input(scope, session, name, "turn"),
        ];
        // A conflict in save_many would skip only that side. With one writer
        // per persona, save on a known key can only match or reject it.
        for input in &mut inputs {
            let Some(key) = &mut input.dedupe_key else {
                continue;
            };
            let known = if self.shared {
                *key = shared_turn_key(scope, key);
                shared_retry
            } else {
                self.memory.dedupe_scopes(&[key], cancel)?[0].contains(&scope)
            };
            if known {
                let id = self.memory.save(input, cancel)?;
                if self.is_forgotten(id)? {
                    return Err(Error::Forgotten);
                }
            }
        }
        let saved = self.memory.save_many(&inputs, cancel)?;
        let id = |outcome: &SaveManyOutcome| match outcome {
            SaveManyOutcome::Saved(id) | SaveManyOutcome::Duplicate(id) => Ok(*id),
            SaveManyOutcome::Conflict => Err(memnive_core::Error::Conflict),
            SaveManyOutcome::Invalid(invalid) => Err(memnive_core::Error::Invalid(*invalid)),
        };
        let message_id = id(&saved[0])?;
        let reply_id = id(&saved[1])?;
        let tx = self.record_input(message_id, partner, "partner")?;
        self.insert_owner(&tx, reply_id, partner, "persona")?;
        self.insert_trace(&tx, partner, session_id, message_id, utterance.occurred_at)?;
        Ok((tx, message_id, reply_id))
    }
}

impl Conversation {
    /// Reads the immutable seed without locking the memory store.
    pub fn open(home: &Home, persona_id: &str, partner_id: &str, session_id: &str) -> Result<Self> {
        let dir = home.persona_dir(persona_id)?;
        validate_ids(partner_id, session_id)?;
        Ok(Self {
            seed: folder::read_seed(&dir)?,
            dir,
            partner: partner_id.into(),
            session: session_id.into(),
            belief_budget: None,
            memory_pages: HashMap::new(),
            cleaned: false,
            mode: Mode::Normal,
            shown: HashMap::new(),
            pages: HashMap::new(),
            ticket: None,
        })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn seed(&self) -> &Seed {
        &self.seed
    }

    /// Builds the optional vector model from models.json without opening memory.db.
    pub fn load_embedding(
        &self,
        key: &dyn Fn(&str) -> Option<String>,
    ) -> Result<Option<HttpEmbedding>> {
        if folder::read_seed(&self.dir)? != self.seed {
            return Err(Error::SeedMismatch);
        }
        let Some(settings) = ModelsJson::read(&self.dir)? else {
            return Ok(None);
        };
        settings.embedding(&self.partner, key)
    }

    /// Limits characters in beliefs and supporting messages. Fixed seeds always remain.
    pub fn set_belief_budget(&mut self, budget: Option<usize>) {
        self.belief_budget = budget;
    }

    fn database(&mut self, forgetting: bool, cancel: &Cancel) -> Result<Psynive> {
        let sdk = folder::open_existing(&self.dir)?;
        // The folder may have been replaced since open.
        if sdk.seed()? != self.seed {
            return Err(Error::SeedMismatch);
        }
        if !self.cleaned || forgetting {
            sdk.finish_forgetting(&self.partner, cancel)?;
            self.cleaned = true;
        }
        Ok(sdk)
    }

    /// Starts a turn at the given Unix millisecond, resuming writes after forgetting ends.
    pub fn turn(&mut self, message: &str, now: i64, cancel: &Cancel) -> Result<Turn> {
        self.turn_with_dedupe_key(message, now, None, cancel)
    }

    /// Starts a turn with an optional key for retrying the same utterance.
    /// If context preparation fails after saving, retry with the same
    /// `dedupe_key`, `message`, and `now`. Changing either the message or the
    /// timestamp for a saved key returns `Error::Memory(memnive_core::Error::Conflict)`.
    pub fn turn_with_dedupe_key(
        &mut self,
        message: &str,
        now: i64,
        dedupe_key: Option<&str>,
        cancel: &Cancel,
    ) -> Result<Turn> {
        self.turn_with_options(message, now, dedupe_key, None, cancel)
    }

    /// Starts a turn with optional retry identification and semantic search.
    pub fn turn_with_options(
        &mut self,
        message: &str,
        now: i64,
        dedupe_key: Option<&str>,
        embedding: Option<&Embedding<'_>>,
        cancel: &Cancel,
    ) -> Result<Turn> {
        self.turn_with_selection(
            message,
            now,
            dedupe_key,
            embedding,
            cancel,
            EarlierSelection::all,
        )
        .map(|(turn, ())| turn)
    }

    /// Starts a turn like [`Self::turn_with_options`] and returns the selector's output.
    /// Selection runs during [`Psynive::prepare_turn_context_with_selection`] after
    /// the utterance is saved or writes are skipped.
    ///
    /// `select` runs at most once per call while the persona database is open.
    /// Keep it fast and avoid external I/O or reopening the same persona.
    /// If an earlier step fails, `select` is skipped. Avoid side effects because
    /// retrying the call may run `select` again.
    pub fn turn_with_selection<T>(
        &mut self,
        message: &str,
        now: i64,
        dedupe_key: Option<&str>,
        embedding: Option<&Embedding<'_>>,
        cancel: &Cancel,
        select: impl FnOnce(&[Message]) -> EarlierSelection<T>,
    ) -> Result<(Turn, T)> {
        let sdk = self.start_turn(message, cancel)?;
        if self.mode == Mode::Normal && embedding.is_some() {
            crate::validate_distinct_partner(&self.partner, &self.seed.name)?;
            TurnMessage {
                text: message,
                occurred_at: now,
                dedupe_key,
            }
            .validate("message")?;
        }
        self.with_embedding(
            sdk,
            message,
            MemoryTargets::default(),
            embedding,
            cancel,
            |chat, sdk, embedding| {
                let saved = chat.save_utterance(sdk, message, now, dedupe_key, cancel)?;
                let (context, output) = chat.context(sdk, message, embedding, cancel, select)?;
                Ok((Turn { context, saved }, output))
            },
        )
    }

    /// Starts a turn without saving the message. A hook can record it at turn end.
    ///
    /// Write pauses apply only to this Conversation handle. For hooks in separate
    /// processes, the host must share forgetting state and which messages to skip.
    pub fn prepare_context(
        &mut self,
        message: &str,
        embedding: Option<&Embedding<'_>>,
        cancel: &Cancel,
    ) -> Result<TurnContext> {
        self.prepare_context_with_selection(message, embedding, cancel, EarlierSelection::all)
            .map(|(context, ())| context)
    }

    /// Starts a turn without saving, selecting earlier messages as in
    /// [`Psynive::prepare_turn_context_with_selection`] and returning the selector's output.
    ///
    /// `select` runs at most once per call while the persona database is open.
    /// Keep it fast and avoid external I/O or reopening the same persona.
    /// If an earlier step fails, `select` is skipped. Avoid side effects because
    /// retrying the call may run `select` again.
    pub fn prepare_context_with_selection<T>(
        &mut self,
        message: &str,
        embedding: Option<&Embedding<'_>>,
        cancel: &Cancel,
        select: impl FnOnce(&[Message]) -> EarlierSelection<T>,
    ) -> Result<(TurnContext, T)> {
        let sdk = self.start_turn(message, cancel)?;
        self.with_embedding(
            sdk,
            message,
            MemoryTargets::default(),
            embedding,
            cancel,
            |chat, sdk, embedding| chat.context(sdk, message, embedding, cancel, select),
        )
    }

    fn start_turn(&mut self, message: &str, cancel: &Cancel) -> Result<Psynive> {
        required(message, "message")?;
        let sdk = self.database(false, cancel)?;
        if self.mode == Mode::Ending {
            self.mode = Mode::Normal;
        }
        Ok(sdk)
    }

    fn context<T>(
        &self,
        sdk: &Psynive,
        message: &str,
        embedding: Option<&Embedding<'_>>,
        cancel: &Cancel,
        select: impl FnOnce(&[Message]) -> EarlierSelection<T>,
    ) -> Result<(TurnContext, T)> {
        let input = TurnContextInput {
            partner_id: self.partner.clone(),
            session_id: self.session.clone(),
            query: message.into(),
            belief_budget: self.belief_budget,
            min_similarity: None,
        };
        sdk.prepare_turn_context_with_selection(&input, embedding, cancel, select)
    }

    // Retry only the open. Repeating the callback could duplicate an unkeyed turn.
    fn reopen_after_embedding(&mut self, cancel: &Cancel) -> Result<Psynive> {
        let deadline = Instant::now() + Duration::from_millis(500);
        loop {
            cancel.check()?;
            match self.database(false, cancel) {
                Err(error) if error.is_in_use() && Instant::now() < deadline => {
                    thread::sleep(Duration::from_millis(25));
                }
                result => return result,
            }
        }
    }

    fn with_embedding<T>(
        &mut self,
        sdk: Psynive,
        query: &str,
        targets: MemoryTargets,
        embedding: Option<&Embedding<'_>>,
        cancel: &Cancel,
        search: impl FnOnce(&Self, &Psynive, Option<&Embedding<'_>>) -> Result<T>,
    ) -> Result<T> {
        let Some(embedding) = embedding else {
            return search(self, &sdk, None);
        };
        let scopes = sdk.read_scopes(
            &self.partner,
            MemoryTargets {
                notes: false,
                ..targets
            },
            cancel,
        )?;
        if !scopes.supports(embedding) {
            return search(self, &sdk, None);
        }
        validate_search(query, embedding.min_similarity, None)?;
        drop(sdk);
        cancel.check()?;
        let precomputed = PrecomputedEmbedder {
            target: embedding.embedder.target(),
            result: embedding.embedder.embed(&[query], cancel),
        };
        // Recheck the seed and resolve current scopes after the external call.
        let sdk = self.reopen_after_embedding(cancel)?;
        search(
            self,
            &sdk,
            Some(&Embedding {
                embedder: &precomputed,
                ..*embedding
            }),
        )
    }

    /// Records both sides with one database open, unless writes are paused.
    ///
    /// Each store commits the pair together. Use distinct, stable keys and
    /// timestamps to recover from interruption between the two stores.
    /// A saved key with different content returns a memory conflict.
    ///
    /// Write pauses apply only to this Conversation handle. For hooks in separate
    /// processes, the host must share forgetting state and which messages to skip.
    pub fn commit_turn(
        &mut self,
        utterance: TurnMessage<'_>,
        reply: TurnMessage<'_>,
        cancel: &Cancel,
    ) -> Result<bool> {
        utterance.validate_pair(reply)?;
        let sdk = self.database(false, cancel)?;
        if self.mode != Mode::Normal {
            return Ok(false);
        }
        sdk.save_pair(&self.partner, &self.session, utterance, reply, cancel)?;
        Ok(true)
    }

    /// Records the partner's message without starting a new turn or resuming paused writes.
    ///
    /// Messages and replies share the partner's Scope. Use distinct `dedupe_key` values
    /// (e.g. include the role). Changing the text or timestamp for the same key returns
    /// `Error::Memory(memnive_core::Error::Conflict)`.
    ///
    /// Write pauses apply only to this Conversation handle. For hooks in separate
    /// processes, the host must share forgetting state and which messages to skip.
    pub fn record_utterance(
        &mut self,
        message: &str,
        now: i64,
        dedupe_key: Option<&str>,
        cancel: &Cancel,
    ) -> Result<bool> {
        required(message, "message")?;
        let sdk = self.database(false, cancel)?;
        self.save_utterance(&sdk, message, now, dedupe_key, cancel)
    }

    fn save_utterance(
        &self,
        sdk: &Psynive,
        message: &str,
        now: i64,
        dedupe_key: Option<&str>,
        cancel: &Cancel,
    ) -> Result<bool> {
        if self.mode != Mode::Normal {
            return Ok(false);
        }
        sdk.record_utterance(
            &UtteranceInput {
                partner_id: self.partner.clone(),
                session_id: self.session.clone(),
                text: message.into(),
                occurred_at: now,
                dedupe_key: dedupe_key.map(str::to_owned),
            },
            cancel,
        )?;
        Ok(true)
    }

    /// Records the reply unless writes are paused for forgetting.
    pub fn reply(&mut self, text: &str, now: i64, cancel: &Cancel) -> Result<bool> {
        self.reply_with_dedupe_key(text, now, None, cancel)
    }

    /// Records a reply with an optional retry key unless writes are paused for forgetting.
    ///
    /// Messages and replies share the partner's Scope. Use distinct `dedupe_key` values
    /// (e.g. include the role). Changing the text or timestamp for the same key returns
    /// `Error::Memory(memnive_core::Error::Conflict)`.
    ///
    /// Write pauses apply only to this Conversation handle. For hooks in separate
    /// processes, the host must share forgetting state and which messages to skip.
    pub fn reply_with_dedupe_key(
        &mut self,
        text: &str,
        now: i64,
        dedupe_key: Option<&str>,
        cancel: &Cancel,
    ) -> Result<bool> {
        required(text, "text")?;
        let sdk = self.database(false, cancel)?;
        if self.mode != Mode::Normal {
            return Ok(false);
        }
        sdk.record_turn(
            &TurnInput {
                partner_id: self.partner.clone(),
                session_id: self.session.clone(),
                text: text.into(),
                occurred_at: now,
                dedupe_key: dedupe_key.map(str::to_owned),
            },
            cancel,
        )?;
        Ok(true)
    }

    /// Searches originals without adding them to the candidates for forgetting.
    pub fn search_memories(
        &mut self,
        query: &MemorySearch<'_>,
        embedding: Option<&Embedding<'_>>,
        cancel: &Cancel,
    ) -> Result<SearchMemoriesOutput> {
        validate_search(query.query, query.min_similarity, query.limit)?;
        let sdk = self.database(false, cancel)?;
        let input = SearchMemoriesInput {
            partner_id: self.partner.clone(),
            query: query.query.into(),
            targets: query.targets,
            limit: query.limit,
            min_similarity: query.min_similarity,
        };
        let embedding = embedding.copied().map(|e| Embedding {
            min_similarity: query.min_similarity.or(e.min_similarity),
            ..e
        });
        self.with_embedding(
            sdk,
            query.query,
            query.targets,
            embedding.as_ref(),
            cancel,
            |_, sdk, embedding| sdk.search_memories(&input, embedding, cancel),
        )
    }

    /// Reads matching originals newest first, with a cursor local to this handle.
    pub fn find_memories(&mut self, query: &MemoryFind<'_>, cancel: &Cancel) -> Result<MemoryPage> {
        validate_filters(query.words, query.from, query.to)?;
        self.memory_page(
            FindMemoriesInput {
                partner_id: self.partner.clone(),
                targets: query.targets,
                words: query.words.map(str::to_owned),
                from: query.from,
                to: query.to,
                cursor: None,
            },
            cancel,
        )
    }

    /// Retries the same page with its original filters. A reset or a change in the
    /// set of targeted Scopes (e.g. the first `remember`) can invalidate the cursor.
    /// Successful forgetting also invalidates all cursors on this handle.
    pub fn find_memories_more(&mut self, cursor: &str, cancel: &Cancel) -> Result<MemoryPage> {
        let input = self
            .memory_pages
            .get(cursor)
            .ok_or(Error::Invalid("cursor"))?
            .clone();
        self.memory_page(input, cancel).map_err(|err| match err {
            Error::Memory(memnive_core::Error::CursorExpired) => Error::Invalid("cursor"),
            other => other,
        })
    }

    fn memory_page(&mut self, mut input: FindMemoriesInput, cancel: &Cancel) -> Result<MemoryPage> {
        let mut page = self
            .database(false, cancel)?
            .find_memories(&input, cancel)?;
        // Keep the SDK cursor, which includes the partner ID, inside this handle.
        if let Some(cursor) = page.next_cursor.take() {
            input.cursor = Some(cursor);
            if let Some((token, _)) = self.memory_pages.iter().find(|(_, saved)| **saved == input) {
                page.next_cursor = Some(token.clone());
            } else {
                let token = Uuid::new_v4().simple().to_string();
                self.memory_pages.insert(token.clone(), input);
                page.next_cursor = Some(token);
            }
        }
        Ok(page)
    }

    /// Reads a conversation message and its neighbors for this partner.
    pub fn memory_context(
        &mut self,
        input_id: InputId,
        before: u32,
        after: u32,
        cancel: &Cancel,
    ) -> Result<Vec<MemoryItem>> {
        if before > 50 || after > 50 {
            return Err(Error::Invalid("window"));
        }
        self.database(false, cancel)?
            .memory_context(&self.partner, input_id, before, after, cancel)
    }

    /// Searches claims from background visible to this partner.
    pub fn search_knowledge(
        &mut self,
        query: &KnowledgeSearch<'_>,
        embedding: Option<&Embedding<'_>>,
        cancel: &Cancel,
    ) -> Result<Vec<KnowledgeItem>> {
        validate_search(query.query, query.min_similarity, query.limit)?;
        let sdk = self.database(false, cancel)?;
        let input = SearchKnowledgeInput {
            partner_id: self.partner.clone(),
            query: query.query.into(),
            limit: query.limit,
            min_similarity: query.min_similarity,
        };
        let embedding = embedding.copied().map(|e| Embedding {
            min_similarity: query.min_similarity.or(e.min_similarity),
            ..e
        });
        self.with_embedding(
            sdk,
            query.query,
            MemoryTargets::BACKGROUND,
            embedding.as_ref(),
            cancel,
            |_, sdk, embedding| sdk.search_knowledge(&input, embedding, cancel),
        )
    }

    /// Saves a note unless it repeats this partner's latest note.
    pub fn remember(&mut self, content: &str, now: i64, cancel: &Cancel) -> Result<bool> {
        required(content, "content")?;
        let sdk = self.database(false, cancel)?;
        match self.mode {
            Mode::Normal => {}
            Mode::Forgetting => return Err(Error::ForgetActive),
            Mode::Ending => return Err(Error::ForgetEnding),
        }
        if sdk
            .list_notes(&self.partner, cancel)?
            .last()
            .is_some_and(|n| n.text == content)
        {
            return Ok(false);
        }
        sdk.record_note(&self.partner, content, now, None, cancel)?;
        Ok(true)
    }

    /// Completes an interrupted deletion, as every forget operation does first.
    /// Adapters call it when they cannot decode a forget request.
    pub fn finish_forgetting(&mut self, cancel: &Cancel) -> Result<()> {
        self.database(true, cancel).map(drop)
    }

    /// Pause writes before decoding search arguments, even if decoding fails.
    pub fn begin_search(&mut self) {
        self.mode = Mode::Forgetting;
    }

    /// Pause writes and revoke any earlier token before decoding preview arguments.
    pub fn begin_preview(&mut self) {
        self.begin_search();
        self.ticket = None;
    }

    /// Searches originals in an optional half-open interval of Unix milliseconds.
    pub fn forget_search(
        &mut self,
        words: Option<&str>,
        from: Option<i64>,
        to: Option<i64>,
        cancel: &Cancel,
    ) -> Result<ForgetCandidates> {
        self.begin_search();
        validate_filters(words, from, to)?;
        self.search(
            ForgetCandidateInput {
                partner_id: self.partner.clone(),
                words: words.map(str::to_owned),
                from,
                to,
                cursor: None,
            },
            cancel,
        )
    }

    /// Reuses the filters associated with a cursor issued in this conversation.
    pub fn forget_search_more(
        &mut self,
        cursor: &str,
        cancel: &Cancel,
    ) -> Result<ForgetCandidates> {
        self.begin_search();
        let input = self
            .pages
            .get(cursor)
            .ok_or(Error::Invalid("cursor"))?
            .clone();
        self.search(input, cancel)
    }

    fn search(
        &mut self,
        mut input: ForgetCandidateInput,
        cancel: &Cancel,
    ) -> Result<ForgetCandidates> {
        let sdk = self.database(true, cancel)?;
        let page = sdk.find_forget_candidates(&input, cancel)?;
        self.shown
            .extend(page.items.iter().map(|item| (item.input_id, item.clone())));
        if let Some(cursor) = &page.next_cursor {
            input.cursor = Some(cursor.clone());
            self.pages.insert(cursor.clone(), input);
        }
        Ok(page)
    }

    fn selection(&self, input_ids: &[InputId]) -> Result<Vec<InputId>> {
        if input_ids.is_empty() || input_ids.iter().any(|id| !self.shown.contains_key(id)) {
            return Err(Error::Invalid("input_ids"));
        }
        let mut ids = input_ids.to_vec();
        ids.sort_unstable();
        ids.dedup();
        Ok(ids)
    }

    /// Replaces the outstanding confirmation with a plan for previously shown originals.
    pub fn forget_preview(
        &mut self,
        input_ids: &[InputId],
        now: i64,
        cancel: &Cancel,
    ) -> Result<Confirmation> {
        self.begin_preview();
        let sdk = self.database(true, cancel)?;
        let ids = self.selection(input_ids)?;
        let mut forgotten = false;
        for &id in &ids {
            if sdk.is_forgotten(id)? {
                self.shown.remove(&id);
                forgotten = true;
            }
        }
        if forgotten {
            return Err(Error::Forgotten);
        }
        let preview = sdk.forget_preview(&self.partner, &ids, cancel)?;
        let candidates = ids.iter().map(|id| self.shown[id].clone()).collect();
        let token = Uuid::new_v4().simple().to_string();
        self.ticket = Some(Ticket {
            token: token.clone(),
            ids,
            check: preview.check.clone(),
            issued: now,
        });
        Ok(Confirmation {
            preview,
            candidates,
            token,
        })
    }

    /// Executes a confirmed plan less than one hour after preview. Times are Unix milliseconds.
    pub fn forget_execute(
        &mut self,
        input_ids: &[InputId],
        token: &str,
        now: i64,
        cancel: &Cancel,
    ) -> Result<ForgetReport> {
        let sdk = self.database(true, cancel)?;
        let ids = self.selection(input_ids)?;
        let ticket = self
            .ticket
            .take_if(|t| {
                t.token == token
                    && t.ids == ids
                    && (0..3_600_000).contains(&now.saturating_sub(t.issued))
            })
            .ok_or(Error::InvalidConfirmation)?;
        let result = sdk.forget_execute_checked(&self.partner, &ids, &ticket.check, cancel);
        if matches!(result, Err(Error::ForgetChanged)) {
            return result;
        }
        // Other failures may have already removed some of the selected records.
        for id in ids {
            self.shown.remove(&id);
        }
        match result {
            Ok(report) => {
                self.memory_pages.clear();
                self.mode = Mode::Ending;
                Ok(report)
            }
            Err(e) => {
                let _ = sdk.finish_forgetting(&self.partner, cancel);
                Err(Error::ForgetFailed(Box::new(e)))
            }
        }
    }

    /// Revokes confirmation after cleanup and resumes recording on the next turn.
    pub fn forget_cancel(&mut self, cancel: &Cancel) -> Result<bool> {
        let _sdk = self.database(true, cancel)?;
        self.ticket = None;
        if self.mode != Mode::Forgetting {
            return Ok(false);
        }
        self.mode = Mode::Ending;
        Ok(true)
    }
}

fn validate_search(query: &str, min_similarity: Option<f64>, limit: Option<u32>) -> Result<()> {
    required(query, "query")?;
    if query.contains('\0') {
        return Err(Error::Invalid("query"));
    }
    if limit.is_some_and(|n| !(1..=100).contains(&n)) {
        return Err(Error::Invalid("limit"));
    }
    if min_similarity.is_some_and(|v| !(0.0..=1.0).contains(&v)) {
        return Err(Error::Invalid("min_similarity"));
    }
    Ok(())
}

fn validate_filters(words: Option<&str>, from: Option<i64>, to: Option<i64>) -> Result<()> {
    if let Some(words) = words {
        required(words, "words")?;
    }
    if matches!((from, to), (Some(a), Some(b)) if a >= b) {
        return Err(Error::Invalid("time range"));
    }
    Ok(())
}

fn required(text: &str, field: &'static str) -> Result<()> {
    if text.trim().is_empty() {
        return Err(Error::Invalid(field));
    }
    Ok(())
}

/// A backtick fence longer than any backtick run in `text`, so `text` cannot close it.
pub fn fence(text: &str) -> String {
    let longest = text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    "`".repeat(3.max(longest + 1))
}
