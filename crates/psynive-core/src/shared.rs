use crate::{
    BeliefScope, Cancel, EarlierSelection, Error, FindMemoriesInput, ForgetCheck, ForgetPreview,
    ForgetReport, InputId, MemoryItem, MemoryPage, Message, Psynive, Result, SearchMemoriesInput,
    SearchMemoriesOutput, Seed, Trace, TurnContext, TurnContextInput, TurnMessage, validate_ids,
};
use memnive_core::{Core, ScopeId};
use std::{path::Path, sync::Arc};
use uuid::Uuid;

/// Hosts should reserve this prefix, including names without a known binding.
pub const SHARED_SCOPE_PREFIX: &str = "psynive-";

/// The partner and use of a scope in the host's database.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScopePurpose {
    Conversation(String),
    Notes(String),
    Background(BeliefScope),
}

impl Psynive {
    // Physical names never grant access. An interruption before the local insert
    // may leave an empty reserved scope, which no persona will adopt.
    pub(super) fn create_shared_scope(&self, cancel: &Cancel) -> Result<ScopeId> {
        self.require_shared_scopes(cancel)?;
        let name = format!("{SHARED_SCOPE_PREFIX}{}", Uuid::new_v4().simple());
        Ok(self.memory.create_scope(&name, &[], &[], cancel)?)
    }

    // Use the standalone logical names internally in both modes. On a shared
    // store only persona.db supplies IDs, including for interrupted forgetting.
    pub(super) fn local_scopes(&self, cancel: &Cancel) -> Result<Vec<(String, ScopeId)>> {
        if !self.shared {
            return Ok(self
                .memory
                .list_scopes(cancel)?
                .into_iter()
                .map(|s| (s.name, s.id))
                .collect());
        }
        cancel.check()?;
        let mut stmt = self.db.prepare(
            "SELECT name, scope_id FROM shared_material
             UNION ALL SELECT 'partner-' || partner_id, scope_id FROM partner ORDER BY 1",
        )?;
        let mut rows = stmt.query([])?;
        let mut scopes = Vec::new();
        while let Some(row) = rows.next()? {
            cancel.check()?;
            scopes.push((row.get(0)?, row.get(1)?));
        }
        Ok(scopes)
    }
}

/// One persona using a host-owned memory store, without learning or embeddings.
///
/// Keep a separate directory per persona and restore it together with the store.
/// Serialize operations for each persona and route all writes to its scopes through
/// this handle. The host manages confirmation and pauses writes during forgetting.
pub struct SharedPersona(pub(crate) Psynive);

impl SharedPersona {
    /// Opens or creates persona.db only. Call [Self::import_seed] for a new persona.
    /// Returns a memory UnknownScope error if any registered scope is missing.
    /// Dropping the handle releases its reference to the host's store.
    pub fn open(dir: &Path, memory: Arc<Core>) -> Result<Self> {
        Psynive::open_store(dir, Some(memory)).map(Self)
    }

    /// Imports the seed once, rejecting a different seed on retry.
    pub fn import_seed(&self, seed: &Seed) -> Result<()> {
        self.0.import_seed(seed)
    }

    pub fn seed(&self) -> Result<Seed> {
        self.0.seed()
    }

    /// Lists the bindings to persist in the host configuration after writes.
    pub fn scope_bindings(&self, cancel: &Cancel) -> Result<Vec<(ScopeId, ScopePurpose)>> {
        self.0
            .local_scopes(cancel)?
            .into_iter()
            .map(|(name, id)| {
                let purpose = match name.split_once('-') {
                    Some(("partner", p)) => ScopePurpose::Conversation(p.into()),
                    Some(("notes", p)) => ScopePurpose::Notes(p.into()),
                    Some(("background", p)) => {
                        ScopePurpose::Background(BeliefScope::Partner(p.into()))
                    }
                    None if name == "background" => ScopePurpose::Background(BeliefScope::Global),
                    _ => return Err(Error::Invalid("scope binding")),
                };
                Ok((id, purpose))
            })
            .collect()
    }

    pub fn list_partners(&self, cancel: &Cancel) -> Result<Vec<String>> {
        self.0.list_partners(cancel)
    }

    pub fn list_traces(&self, partner: &str) -> Result<Vec<Trace>> {
        self.0.list_traces(partner)
    }

    pub fn prepare_turn_context(
        &self,
        input: &TurnContextInput,
        cancel: &Cancel,
    ) -> Result<TurnContext> {
        self.0.prepare_turn_context(input, None, cancel)
    }

    pub fn prepare_turn_context_with_selection<T>(
        &self,
        input: &TurnContextInput,
        cancel: &Cancel,
        select: impl FnOnce(&[Message]) -> EarlierSelection<T>,
    ) -> Result<(TurnContext, T)> {
        self.0
            .prepare_turn_context_with_selection(input, None, cancel, select)
    }

    /// Both messages require distinct, nonempty dedupe keys. Retry with the same
    /// keys and original timestamps if interrupted between stores.
    pub fn commit_turn(
        &self,
        partner: &str,
        session: &str,
        utterance: TurnMessage<'_>,
        reply: TurnMessage<'_>,
        cancel: &Cancel,
    ) -> Result<(InputId, InputId)> {
        validate_ids(partner, session)?;
        if [utterance, reply]
            .iter()
            .any(|m| m.dedupe_key.is_none_or(str::is_empty))
        {
            return Err(Error::Invalid("dedupe_key"));
        }
        utterance.validate_pair(reply)?;
        self.0.save_pair(partner, session, utterance, reply, cancel)
    }

    pub fn record_note(
        &self,
        partner: &str,
        text: &str,
        occurred_at: i64,
        dedupe_key: Option<&str>,
        cancel: &Cancel,
    ) -> Result<InputId> {
        self.0
            .record_note(partner, text, occurred_at, dedupe_key, cancel)
    }

    pub fn record_background(
        &self,
        scope: &BeliefScope,
        text: &str,
        occurred_at: Option<i64>,
        dedupe_key: Option<&str>,
        cancel: &Cancel,
    ) -> Result<InputId> {
        self.0
            .record_background(scope, text, occurred_at, dedupe_key, cancel)
    }

    pub fn search_memories(
        &self,
        input: &SearchMemoriesInput,
        cancel: &Cancel,
    ) -> Result<SearchMemoriesOutput> {
        self.0.search_memories(input, None, cancel)
    }

    pub fn find_memories(&self, input: &FindMemoriesInput, cancel: &Cancel) -> Result<MemoryPage> {
        self.0.find_memories(input, cancel)
    }

    pub fn memory_context(
        &self,
        partner: &str,
        input_id: InputId,
        before: u32,
        after: u32,
        cancel: &Cancel,
    ) -> Result<Vec<MemoryItem>> {
        self.0
            .memory_context(partner, input_id, before, after, cancel)
    }

    pub fn forget_preview(
        &self,
        partner: &str,
        ids: &[InputId],
        cancel: &Cancel,
    ) -> Result<ForgetPreview> {
        self.0.forget_preview(partner, ids, cancel)
    }

    pub fn forget_execute_checked(
        &self,
        partner: &str,
        ids: &[InputId],
        expected: &ForgetCheck,
        cancel: &Cancel,
    ) -> Result<ForgetReport> {
        self.0
            .forget_execute_checked(partner, ids, expected, cancel)
    }

    pub fn finish_forgetting(&self, partner: &str, cancel: &Cancel) -> Result<usize> {
        self.0.finish_forgetting(partner, cancel)
    }

    pub fn finish_all_forgetting(&self, cancel: &Cancel) -> Result<usize> {
        self.0.finish_all_forgetting(cancel)
    }
}
