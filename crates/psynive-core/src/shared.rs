mod read;
mod release;

#[cfg(test)]
pub(crate) use read::BELIEF_EVIDENCE;

pub use read::{
    BeliefEvidenceItem, BeliefEvidencePage, ConversationPage, ConversationSession,
    ConversationTurn, HistoryEvent, HistoryPage,
};

use crate::{
    AcquireConsolidation, AcquireReflection, BeliefScope, Cancel, ConsolidationLease,
    ConsolidationRun, ConsolidationStatus, ContextBelief, EarlierSelection, Embedding, Error,
    FindMemoriesInput, ForgetCheck, ForgetPreview, ForgetReport, InputId, LearningLeaseToken,
    LeaseOutcome, LlmUsageInterval, LlmUsageSummary, MemoryItem, MemoryPage, NewBackground, Period,
    Psynive, ReflectionAttempt, ReflectionRun, ReflectionStatus, Result, SearchBackgroundsInput,
    SearchBackgroundsOutput, SearchMemoriesInput, SearchMemoriesOutput, Seed, SeedTemplate, Trace,
    TurnContext, TurnContextInput, validate_ids,
};
use memnive_core::{ConversationId, Core, SaveInput, SaveManyOutcome, ScopeId};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use std::{path::Path, sync::Arc, time::Duration};
use uuid::Uuid;

// Shared persona scopes use this prefix followed by a UUID.
const SHARED_SCOPE_PREFIX: &str = "psynive-";

/// Whether a name has the format used for scopes created by shared personas.
pub fn is_shared_scope_name(name: &str) -> bool {
    let Some(suffix) = name.strip_prefix(SHARED_SCOPE_PREFIX) else {
        return false;
    };
    suffix.len() == 32
        && suffix
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// Whether the host supplied persona context for the reply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextDelivery {
    Supplied,
    /// Includes turns for which the host cannot confirm delivery.
    NotSupplied,
}

/// Host choices for [SharedPersona::prepare_turn_context_with_selection].
#[derive(Debug, Clone)]
pub struct SharedTurnSelection<T, F> {
    /// Earlier messages to keep and the output to return with the context.
    pub earlier: EarlierSelection<T>,
    /// Space left for revisable and learned beliefs after counting fixed material.
    pub belief_budget: usize,
    /// Measures one candidate including its evidence, in the same units as the budget.
    pub belief_len: F,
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
        // save_many skips invalid entries, so check both bodies before saving either.
        if self.text.trim().is_empty()
            || self.text.contains('\0')
            || self.text.chars().count() > 1_048_576
        {
            return Err(Error::Invalid(field));
        }
        if self.occurred_at < 0 {
            return Err(Error::Invalid("occurred_at"));
        }
        Ok(())
    }

    fn validate_pair(self, reply: TurnMessage<'_>) -> Result<()> {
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

struct TurnMatch {
    inputs: (InputId, InputId),
    exact: bool,
    present: bool,
}

/// The partner and use of a scope in the host's database.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScopePurpose {
    Conversation(String),
    Notes(String),
    Background(BeliefScope),
}

// dedupe_scopes looks across the store. Keep host keys private to their scope.
fn shared_turn_key(scope: ScopeId, key: &[u8]) -> Vec<u8> {
    [b"psynive\0".as_slice(), scope.as_bytes(), key].concat()
}

impl Psynive {
    // Leave provenance uncommitted so a shared persona can record the turn atomically.
    fn record_pair(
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
        let shared_retry = if let Some(scope) = self.scope(partner)? {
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
            let key = input
                .dedupe_key
                .as_mut()
                .ok_or(Error::Invalid("dedupe_key"))?;
            *key = shared_turn_key(scope, key);
            if shared_retry {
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

    // Released turns still have traces. The utterance approximates preparation,
    // which can precede the turn's commit by minutes.
    pub(super) fn last_supplied_turn(
        &self,
        partner: &str,
        session: &str,
    ) -> Result<Option<(i64, i64)>> {
        Ok(self
            .db
            .prepare_cached(
                "SELECT s.turn_id, t.occurred_at FROM experience_trace t
                 JOIN shared_turn s ON s.utterance_id = t.input_id
                 WHERE t.partner_id = ? AND t.session_id = ? AND s.context_supplied = 1
                 ORDER BY s.turn_id DESC LIMIT 1",
            )?
            .query_row([partner, session], |row| Ok((row.get(0)?, row.get(1)?)))
            .optional()?)
    }

    pub(super) fn turn_precedes(&self, id: InputId, turn: i64, start: i64) -> Result<bool> {
        Ok(self
            .db
            .prepare_cached(
                "SELECT EXISTS (SELECT 1 FROM shared_turn
                 WHERE (utterance_id = ?1 OR reply_id = ?1) AND turn_id < ?2 AND completed_at < ?3)",
            )?
            .query_row(params![id, turn, start], |row| row.get(0))?)
    }

    /// The paired utterance and whether the reply belongs to the host.
    pub(super) fn shared_reply(&self, id: InputId) -> Result<Option<(InputId, bool)>> {
        Ok(self
            .db
            .prepare_cached(
                "SELECT utterance_id, context_supplied = 0 FROM shared_turn WHERE reply_id = ?",
            )?
            .query_row([id], |row| Ok((row.get(0)?, row.get(1)?)))
            .optional()?)
    }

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
        shared_scopes(&self.db, cancel)
    }
}

fn shared_scopes(db: &Connection, cancel: &Cancel) -> Result<Vec<(String, ScopeId)>> {
    cancel.check()?;
    let mut stmt = db.prepare(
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

fn parse_bindings(scopes: Vec<(String, ScopeId)>) -> Result<Vec<(ScopeId, ScopePurpose)>> {
    let mut seen = std::collections::HashSet::new();
    scopes
        .into_iter()
        .map(|(name, id)| {
            if !seen.insert(id) {
                return Err(Error::Invalid("scope binding"));
            }
            let purpose = match name.split_once('-') {
                Some(("partner", p)) if !p.is_empty() => ScopePurpose::Conversation(p.into()),
                Some(("notes", p)) if !p.is_empty() => ScopePurpose::Notes(p.into()),
                Some(("background", p)) if !p.is_empty() => {
                    ScopePurpose::Background(BeliefScope::Partner(p.into()))
                }
                None if name == "background" => ScopePurpose::Background(BeliefScope::Global),
                _ => return Err(Error::Invalid("scope binding")),
            };
            Ok((id, purpose))
        })
        .collect()
}

fn with_shared_db<T>(
    dir: &Path,
    flags: OpenFlags,
    operation: impl FnOnce(&Connection, i32) -> Result<T>,
) -> Result<T> {
    let run = || -> Result<T> {
        // NOFOLLOW also rejects system aliases such as /var on macOS.
        // Resolve only ancestors, keeping the persona directory and file protected.
        let dir = match (dir.parent(), dir.file_name()) {
            (Some(parent), Some(name)) if !parent.as_os_str().is_empty() => {
                parent.canonicalize().map_err(Error::Io)?.join(name)
            }
            _ => dir.to_path_buf(),
        };
        let mut db = Connection::open_with_flags(
            dir.join("persona.db"),
            flags | OpenFlags::SQLITE_OPEN_NOFOLLOW | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        db.busy_timeout(Duration::from_secs(5))?;
        let read_only = flags.contains(OpenFlags::SQLITE_OPEN_READ_ONLY);
        let behavior = if read_only {
            TransactionBehavior::Deferred
        } else {
            db.pragma_update(None, "secure_delete", true)?;
            db.pragma_update(None, "synchronous", "FULL")?;
            TransactionBehavior::Immediate
        };
        let tx = db.transaction_with_behavior(behavior)?;
        let version = crate::check_schema(&tx, crate::SHARED_VERSION, read_only)?;
        let result = operation(&tx, version)?;
        tx.commit()?;
        Ok(result)
    };
    // SQLite diagnostics can include schema text or trigger messages.
    run().map_err(|error| match error {
        Error::Sqlite(e) => match e.sqlite_error() {
            Some(code) => Error::Sqlite(rusqlite::Error::SqliteFailure(*code, None)),
            None => Error::Invalid("persona.db"),
        },
        other => other,
    })
}

/// One persona using a host-owned memory store.
///
/// Keep a separate directory per persona and restore it together with the store.
/// Serialize operations for each persona and save originals through this handle.
/// The host can build vectors for [ScopePurpose::Background] scopes returned by
/// [Self::scope_bindings]. It manages confirmation and pauses writes during forgetting.
pub struct SharedPersona(pub(crate) Psynive);

impl SharedPersona {
    /// Opens or creates persona.db only. Call [Self::import_seed] for a new persona.
    /// Returns a memory UnknownScope error if any registered scope is missing.
    /// Dropping the handle releases its reference to the host's store.
    pub fn open(dir: &Path, memory: Arc<Core>) -> Result<Self> {
        let sdk = Self(Psynive::open_store(dir, Some(memory))?);
        sdk.ready(&Cancel::new())?;
        Ok(sdk)
    }

    fn ready(&self, cancel: &Cancel) -> Result<&Psynive> {
        self.0.finish_releases(cancel)?;
        Ok(&self.0)
    }

    /// Imports the seed once, rejecting a different seed on retry.
    pub fn import_seed(&self, seed: &Seed) -> Result<()> {
        self.ready(&Cancel::new())?.import_seed(seed)
    }

    pub fn seed(&self) -> Result<Seed> {
        self.ready(&Cancel::new())?.seed()
    }

    /// Reads this persona's seed without opening the host store or resuming releases.
    ///
    /// # Errors
    /// Returns [`Error::SeedMissing`] when the database has no imported seed.
    pub fn inspect_seed(dir: &Path) -> Result<Seed> {
        with_shared_db(dir, OpenFlags::SQLITE_OPEN_READ_ONLY, |db, version| {
            if version == 0 {
                return Err(Error::SeedMissing);
            }
            let json: String = db
                .query_row("SELECT seed_json FROM persona WHERE id = 1", [], |row| {
                    row.get(0)
                })
                .optional()?
                .ok_or(Error::SeedMissing)?;
            Ok(serde_json::from_str(&json)?)
        })
    }

    /// Extracts this persona's original seed and global backgrounds in [Psynive::seed_template] order.
    ///
    /// Background pages do not share a single snapshot. The caller must prevent
    /// concurrent writes while this method runs.
    ///
    /// # Errors
    /// Returns an error if cancelled, pending releases fail or the template cannot be read.
    pub fn seed_template(&self, cancel: &Cancel) -> Result<SeedTemplate> {
        self.ready(cancel)?.seed_template(cancel)
    }

    /// Lists the bindings to persist in the host configuration after writes.
    pub fn scope_bindings(&self, cancel: &Cancel) -> Result<Vec<(ScopeId, ScopePurpose)>> {
        parse_bindings(self.ready(cancel)?.local_scopes(cancel)?)
    }

    /// Reads registered bindings without opening the host store or migrating persona.db.
    /// An empty, unversioned database has no bindings.
    ///
    /// # Errors
    /// Fails for an inaccessible database, unsupported schema, invalid name or repeated scope ID.
    pub fn inspect_scope_bindings(dir: &Path) -> Result<Vec<(ScopeId, ScopePurpose)>> {
        with_shared_db(dir, OpenFlags::SQLITE_OPEN_READ_ONLY, |db, version| {
            if version == 0 {
                return Ok(Vec::new());
            }
            parse_bindings(shared_scopes(db, &Cancel::new())?)
        })
    }

    /// Reads this persona's calls without resuming releases. See [Psynive::llm_usage].
    pub fn llm_usage(&self, period: Period, cancel: &Cancel) -> Result<Vec<LlmUsageSummary>> {
        self.0.llm_usage(period, cancel)
    }

    /// Reads interval totals without resuming releases. See [Psynive::llm_usage_by_interval].
    pub fn llm_usage_by_interval(
        &self,
        bounds: &[i64],
        cancel: &Cancel,
    ) -> Result<Vec<LlmUsageInterval>> {
        self.0.llm_usage_by_interval(bounds, cancel)
    }

    /// Reads [Self::llm_usage] from persona.db alone, without writing or resuming releases.
    /// An empty, unversioned database has no calls.
    pub fn inspect_llm_usage(
        dir: &Path,
        period: Period,
        cancel: &Cancel,
    ) -> Result<Vec<LlmUsageSummary>> {
        cancel.check()?;
        with_shared_db(dir, OpenFlags::SQLITE_OPEN_READ_ONLY, |db, version| {
            crate::usage::summaries((version != 0).then_some(db), period, cancel)
        })
    }

    /// Reads [Self::llm_usage_by_interval] with the same safeguards as [Self::inspect_llm_usage].
    pub fn inspect_llm_usage_by_interval(
        dir: &Path,
        bounds: &[i64],
        cancel: &Cancel,
    ) -> Result<Vec<LlmUsageInterval>> {
        cancel.check()?;
        with_shared_db(dir, OpenFlags::SQLITE_OPEN_READ_ONLY, |db, version| {
            crate::usage::intervals((version != 0).then_some(db), bounds, cancel)
        })
    }

    /// Releases only the matching lease without opening the host store or resuming releases.
    /// Returns false if the lease has already ended or been replaced.
    ///
    /// # Errors
    /// Fails if persona.db cannot be updated or its schema is unsupported.
    pub fn abort_learning_lease(dir: &Path, token: &LearningLeaseToken) -> Result<bool> {
        with_shared_db(dir, OpenFlags::SQLITE_OPEN_READ_WRITE, |db, _| {
            token.abort(db)
        })
    }

    pub fn list_partners(&self, cancel: &Cancel) -> Result<Vec<String>> {
        self.ready(cancel)?.list_partners(cancel)
    }

    pub fn list_traces(&self, partner: &str) -> Result<Vec<Trace>> {
        self.ready(&Cancel::new())?.list_traces(partner)
    }

    /// Reserve reflection input. The persona may be closed during generation.
    pub fn acquire_reflection_lease(
        &self,
        input_limit_bytes: u32,
        ttl: Duration,
        cancel: &Cancel,
    ) -> Result<AcquireReflection> {
        self.ready(cancel)?
            .acquire_reflection_lease(input_limit_bytes, ttl, cancel)
    }

    /// Commit once. Retrying the same attempt does not duplicate usage.
    pub fn commit_reflection_attempt(&self, attempt: &ReflectionAttempt) -> Result<ReflectionRun> {
        self.ready(&Cancel::new())?
            .commit_reflection_attempt(attempt)
    }

    /// Checks readiness without writing to either store or resuming text releases.
    /// See [Psynive::consolidation_status] for snapshot and error semantics.
    pub fn consolidation_status(
        &self,
        input_limit_bytes: u32,
        cancel: &Cancel,
    ) -> Result<ConsolidationStatus> {
        self.0.consolidation_status(input_limit_bytes, cancel)
    }

    /// Reserve consolidation input under the same lease as reflection.
    pub fn acquire_consolidation_lease(
        &self,
        input_limit_bytes: u32,
        ttl: Duration,
        cancel: &Cancel,
    ) -> Result<AcquireConsolidation> {
        self.ready(cancel)?
            .acquire_consolidation_lease(input_limit_bytes, ttl, cancel)
    }

    /// Commit once. Retrying a generated outcome does not duplicate usage.
    pub fn commit_consolidation_lease(
        &self,
        lease: &ConsolidationLease,
        outcome: &LeaseOutcome,
        model_id: &str,
    ) -> Result<ConsolidationRun> {
        self.ready(&Cancel::new())?
            .commit_consolidation_ref(lease, outcome, model_id)
    }

    pub fn reflection_status(&self) -> Result<ReflectionStatus> {
        self.0.reflection_status()
    }

    pub fn clear_reflection_failures(&self, partner_id: &str) -> Result<bool> {
        self.ready(&Cancel::new())?
            .clear_reflection_failures(partner_id)
    }

    /// Prepares reply material without originals from the host's current session.
    pub fn prepare_turn_context(
        &self,
        input: &TurnContextInput,
        cancel: &Cancel,
    ) -> Result<TurnContext> {
        self.ready(cancel)?
            .prepare_turn_context(input, None, cancel)
    }

    /// Selects earlier messages and budgets beliefs without repeating the current session.
    ///
    /// `select` sees the persona, only the fixed seed beliefs, notes, background and
    /// chronological `earlier` candidates. It runs once even when there are no candidates.
    /// The SDK then attaches evidence excluding the selected messages and calls
    /// `belief_len` once per remaining candidate belief, including active exception
    /// links. A link is cleared in the result if its rule does not fit.
    /// Both callbacks run with the persona open. Avoid I/O and side effects.
    ///
    /// # Errors
    /// Returns `Error::Invalid("belief_budget")` if the input specifies a budget.
    pub fn prepare_turn_context_with_selection<T, F>(
        &self,
        input: &TurnContextInput,
        cancel: &Cancel,
        select: impl FnOnce(&TurnContext) -> SharedTurnSelection<T, F>,
    ) -> Result<(TurnContext, T)>
    where
        F: FnMut(&ContextBelief) -> usize,
    {
        if input.belief_budget.is_some() {
            return Err(Error::Invalid("belief_budget"));
        }
        self.ready(cancel)?
            .prepare_context(input, None, cancel, |context| {
                let choice = select(context);
                (
                    choice.earlier,
                    Some((choice.belief_budget, choice.belief_len)),
                )
            })
    }

    /// Commits both messages and the first delivery report for this turn.
    /// Retry with the same keys and original timestamps if interrupted between stores.
    /// Keys must be opaque and free of message content because they remain in
    /// persona.db after the originals are forgotten.
    ///
    /// # Errors
    /// Missing or empty keys are invalid. Reusing either key outside its original
    /// pair for this partner returns a memory conflict. Retrying a pair with
    /// either input forgotten returns [Error::Forgotten].
    pub fn commit_turn(
        &self,
        partner: &str,
        session: &str,
        utterance: TurnMessage<'_>,
        reply: TurnMessage<'_>,
        delivery: ContextDelivery,
        cancel: &Cancel,
    ) -> Result<(InputId, InputId)> {
        fn key(value: Option<&str>) -> Result<&str> {
            value
                .filter(|s| !s.is_empty())
                .ok_or(Error::Invalid("dedupe_key"))
        }
        validate_ids(partner, session)?;
        let utterance_key = key(utterance.dedupe_key)?;
        let reply_key = key(reply.dedupe_key)?;
        utterance.validate_pair(reply)?;
        self.ready(cancel)?;

        // Check before registering a session or saving either original.
        let existing = self.match_turn(partner, utterance_key, reply_key)?;
        if let Some(turn) = &existing {
            if !turn.exact {
                return Err(memnive_core::Error::Conflict.into());
            }
            if self.0.is_forgotten(turn.inputs.0)? || self.0.is_forgotten(turn.inputs.1)? {
                return Err(Error::Forgotten);
            }
            if !turn.present {
                return Ok(turn.inputs);
            }
        }

        // Present retries still go through the memory store's full content check.
        let (tx, utterance_id, reply_id) = self
            .0
            .record_pair(partner, session, utterance, reply, cancel)?;
        if let Some(turn) = existing {
            if turn.inputs != (utterance_id, reply_id) {
                return Err(memnive_core::Error::Conflict.into());
            }
        } else {
            tx.execute(
                "INSERT INTO shared_turn(partner_id, utterance_id, reply_id, utterance_key,
                                         reply_key, completed_at, context_supplied)
                 VALUES (?, ?, ?, ?, ?, ?, ?)",
                params![
                    partner,
                    utterance_id,
                    reply_id,
                    utterance_key,
                    reply_key,
                    reply.occurred_at,
                    delivery == ContextDelivery::Supplied
                ],
            )?;
        }
        tx.commit()?;
        Ok((utterance_id, reply_id))
    }

    fn match_turn(&self, partner: &str, utterance: &str, reply: &str) -> Result<Option<TurnMatch>> {
        // Both roles share one namespace. Probe each unique index separately to
        // avoid scanning every turn for this partner. Any non-exact hit conflicts.
        let mut stmt = self.0.db.prepare_cached(
            "SELECT utterance_id, reply_id, utterance_key = ?2 AND reply_key = ?3,
                    text_state = 'present'
             FROM shared_turn WHERE turn_id IN (
                 SELECT turn_id FROM shared_turn WHERE partner_id = ?1 AND utterance_key IN (?2, ?3)
                 UNION ALL
                 SELECT turn_id FROM shared_turn WHERE partner_id = ?1 AND reply_key IN (?2, ?3)
             )",
        )?;
        Ok(stmt
            .query_row((partner, utterance, reply), |row| {
                Ok(TurnMatch {
                    inputs: (row.get(0)?, row.get(1)?),
                    exact: row.get(2)?,
                    present: row.get(3)?,
                })
            })
            .optional()?)
    }

    /// Looks up a committed pair even after text removal or forgetting.
    ///
    /// # Errors
    /// Returns an error for an invalid partner ID or a database read failure.
    pub fn turn_inputs(
        &self,
        partner: &str,
        utterance_key: &str,
    ) -> Result<Option<(InputId, InputId)>> {
        Psynive::validate_partner_id(partner)?;
        Ok(self
            .ready(&Cancel::new())?
            .db
            .query_row(
                "SELECT utterance_id, reply_id FROM shared_turn
                 WHERE partner_id = ? AND utterance_key = ?",
                (partner, utterance_key),
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?)
    }

    /// Looks up the committed pair holding an original, even after text removal
    /// or forgetting.
    ///
    /// # Errors
    /// Returns an error for an invalid partner ID or a database read failure.
    pub fn turn_of_input(
        &self,
        partner: &str,
        input: InputId,
    ) -> Result<Option<(InputId, InputId)>> {
        Psynive::validate_partner_id(partner)?;
        Ok(self
            .ready(&Cancel::new())?
            .db
            .query_row(
                "SELECT utterance_id, reply_id FROM shared_turn
                 WHERE partner_id = ? AND (utterance_id = ? OR reply_id = ?)",
                (partner, input, input),
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?)
    }

    /// Makes the partner's notes scope available through [Self::scope_bindings].
    ///
    /// # Errors
    /// Returns an error for an invalid partner ID, cancellation or store failure.
    pub fn ensure_notes_scope(&self, partner: &str, cancel: &Cancel) -> Result<ScopeId> {
        Psynive::validate_partner_id(partner)?;
        self.ready(cancel)?
            .notes_scope(partner, true, cancel)?
            .ok_or_else(|| memnive_core::Error::ScopeConflict.into())
    }

    /// Saves a note unless its text matches the last surviving note in save order.
    /// In that case the original ID and timestamp are retained.
    pub fn record_note(
        &self,
        partner: &str,
        text: &str,
        occurred_at: i64,
        cancel: &Cancel,
    ) -> Result<InputId> {
        let scope = self.ensure_notes_scope(partner, cancel)?;
        let mut latest = None;
        self.0.for_each_note(scope, cancel, |note| {
            latest = (note.text == text).then_some(note.input_id);
        })?;
        if let Some(id) = latest {
            return Ok(id);
        }
        self.0
            .save_material(scope, text, Some(occurred_at), None, cancel)
    }

    pub fn record_background(
        &self,
        scope: &BeliefScope,
        text: &str,
        occurred_at: Option<i64>,
        dedupe_key: Option<&str>,
        cancel: &Cancel,
    ) -> Result<InputId> {
        self.ready(cancel)?
            .record_background(scope, text, occurred_at, dedupe_key, cancel)
    }

    /// Saves backgrounds in order using the same keys as [Psynive::record_backgrounds].
    /// Retrying after a partial save returns the existing IDs for matching text and
    /// timestamps within each scope.
    ///
    /// # Errors
    /// Invalid scopes are rejected before saving. Cancellation or a storage error
    /// can leave earlier items saved.
    pub fn record_backgrounds(
        &self,
        backgrounds: &[NewBackground],
        cancel: &Cancel,
    ) -> Result<Vec<InputId>> {
        self.ready(cancel)?.record_backgrounds(backgrounds, cancel)
    }

    /// Searches global and partner background without preparing a turn or registering a session.
    ///
    /// Only an embedding with `materials.background` enabled adds semantic matches.
    /// Query embedding failures, including timeouts, retain lexical matches and
    /// appear in [SearchBackgroundsOutput::semantic]. Blank queries return no hits.
    ///
    /// # Errors
    /// Cancellation stops the whole search. Invalid input and store errors propagate.
    pub fn search_backgrounds(
        &self,
        input: &SearchBackgroundsInput<'_>,
        embedding: Option<&Embedding<'_>>,
        cancel: &Cancel,
    ) -> Result<SearchBackgroundsOutput> {
        let sdk = self.ready(cancel)?;
        let scopes = sdk.background_scopes(input.partner_id, cancel)?;
        sdk.matching_background(&scopes, input, embedding, cancel)
    }

    pub fn search_memories(
        &self,
        input: &SearchMemoriesInput,
        cancel: &Cancel,
    ) -> Result<SearchMemoriesOutput> {
        self.ready(cancel)?.search_memories(input, None, cancel)
    }

    pub fn find_memories(&self, input: &FindMemoriesInput, cancel: &Cancel) -> Result<MemoryPage> {
        self.ready(cancel)?.find_memories(input, cancel)
    }

    pub fn memory_context(
        &self,
        partner: &str,
        input_id: InputId,
        before: u32,
        after: u32,
        cancel: &Cancel,
    ) -> Result<Vec<MemoryItem>> {
        self.ready(cancel)?
            .memory_context(partner, input_id, before, after, cancel)
    }

    pub fn forget_preview(
        &self,
        partner: &str,
        ids: &[InputId],
        cancel: &Cancel,
    ) -> Result<ForgetPreview> {
        self.ready(cancel)?.forget_preview(partner, ids, cancel)
    }

    pub fn forget_execute_checked(
        &self,
        partner: &str,
        ids: &[InputId],
        expected: &ForgetCheck,
        cancel: &Cancel,
    ) -> Result<ForgetReport> {
        self.ready(cancel)?
            .forget_execute_checked(partner, ids, expected, cancel)
    }

    pub fn finish_forgetting(&self, partner: &str, cancel: &Cancel) -> Result<usize> {
        self.ready(cancel)?.finish_forgetting(partner, cancel)
    }

    pub fn finish_all_forgetting(&self, cancel: &Cancel) -> Result<usize> {
        self.ready(cancel)?.finish_all_forgetting(cancel)
    }
}
