mod inspect;
mod read;
mod release;
mod turn;

#[cfg(test)]
pub(crate) use read::BELIEF_EVIDENCE;

pub use inspect::SharedAccessSnapshot;
pub use read::{
    BeliefEvidenceItem, BeliefEvidencePage, ConversationPage, ConversationSession,
    ConversationTurn, HistoryEvent, HistoryPage,
};
pub use turn::{ContextDelivery, SharedTurnSelection, TurnMessage};

use crate::{
    AcquireConsolidation, AcquireReflection, AdminChange, AdminOutcome, AdminVersion, BeliefScope,
    Cancel, ConsolidationAttempt, ConsolidationLease, ConsolidationRun, ConsolidationStatus,
    EffectiveLearningDirection, Embedding, Error, ExportedBackground, ExportedNote,
    FindMemoriesInput, ForgetCheck, ForgetPreview, ForgetReport, InputId, LearningDirectionOutcome,
    LeaseOutcome, MemoryItem, MemoryPage, NewBackground, NewNote, Psynive, ReflectionAttempt,
    ReflectionRun, ReflectionStatus, Result, SearchBackgroundsInput, SearchBackgroundsOutput,
    SearchMemoriesInput, SearchMemoriesOutput, Seed, SeedTemplate, Trace,
};
use memnive_core::{Core, ScopeId};
use rusqlite::Connection;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use uuid::Uuid;

// Shared persona scopes use this prefix followed by a UUID.
const SHARED_SCOPE_PREFIX: &str = "psynive-";

// dedupe_scopes looks across the store. Keep host keys private to their scope.
pub(super) fn shared_dedupe_key(scope: ScopeId, key: &[u8]) -> Vec<u8> {
    [b"psynive\0".as_slice(), scope.as_bytes(), key].concat()
}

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

/// The partner and use of a scope in the host's database.
/// Treat unknown variants as private.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ScopePurpose {
    /// Conversation originals for the named partner.
    Conversation(String),
    /// Host notes about the named partner.
    Notes(String),
    /// Documents visible to the indicated audience.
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

/// One persona using a host-owned memory store.
///
/// Keep a separate directory per persona and restore it together with the store.
/// Serialize operations for each persona and save originals through this handle.
/// The host can build vectors for [`ScopePurpose::Background`] scopes returned by
/// [`Self::scope_bindings`]. It manages confirmation and pauses writes during forgetting.
pub struct SharedPersona(pub(crate) Psynive);

impl SharedPersona {
    /// Opens or creates `persona.db` only. Call [`Self::import_seed`] for a new persona.
    /// Returns a memory `UnknownScope` error if any registered scope is missing.
    /// Dropping the handle releases its reference to the host's store.
    ///
    /// # Errors
    /// Fails for an incompatible schema, missing registered scope or failure to open the
    /// database or finish pending releases.
    pub fn open(dir: &Path, memory: Arc<Core>) -> Result<Self> {
        let sdk = Self(Psynive::open_store(dir, Some(memory))?);
        sdk.ready(&Cancel::new())?;
        Ok(sdk)
    }

    fn ready(&self, cancel: &Cancel) -> Result<&Psynive> {
        self.0.finish_releases(cancel)?;
        Ok(&self.0)
    }

    fn ready_for_admin(&self, cancel: &Cancel) -> Result<&Psynive> {
        let sdk = self.ready(cancel)?;
        sdk.finish_all_forgetting(cancel)?;
        cancel.check()?;
        Ok(sdk)
    }

    /// Reads guidance and the version for a host update in one snapshot.
    ///
    /// # Errors
    /// Fails on release recovery, a missing seed or a store error.
    pub fn effective_learning_direction(&self) -> Result<EffectiveLearningDirection> {
        self.ready(&Cancel::new())?.effective_learning_direction()
    }

    /// Applies [`Psynive::set_learning_direction`] for an authorized host.
    ///
    /// # Errors
    /// Fails for invalid text, cancellation, recovery errors, an active learning lease or a store error.
    pub fn set_learning_direction(
        &self,
        statement: &str,
        base_version: u64,
        cancel: &Cancel,
    ) -> Result<LearningDirectionOutcome> {
        Psynive::validate_learning_direction(statement)?;
        self.ready_for_admin(cancel)?
            .set_learning_direction(statement, base_version)
    }

    /// Applies [`Psynive::clear_learning_direction`] for an authorized host.
    ///
    /// # Errors
    /// Fails on cancellation, recovery, an active learning lease or a store error.
    pub fn clear_learning_direction(
        &self,
        base_version: u64,
        cancel: &Cancel,
    ) -> Result<LearningDirectionOutcome> {
        self.ready_for_admin(cancel)?
            .clear_learning_direction(base_version)
    }

    /// Applies [`Psynive::reset_learning_direction`] for an authorized host.
    ///
    /// # Errors
    /// Fails on cancellation, recovery, an active learning lease or a store error.
    pub fn reset_learning_direction(
        &self,
        base_version: u64,
        cancel: &Cancel,
    ) -> Result<LearningDirectionOutcome> {
        self.ready_for_admin(cancel)?
            .reset_learning_direction(base_version)
    }

    /// Imports the seed once, rejecting a different seed on retry.
    ///
    /// # Errors
    /// Fails for invalid or conflicting seeds, release recovery errors or a database error.
    pub fn import_seed(&self, seed: &Seed) -> Result<()> {
        self.ready(&Cancel::new())?.import_seed(seed)
    }

    /// Returns the imported seed after completing pending text releases.
    ///
    /// # Errors
    /// Fails if recovery fails or the seed is missing or unreadable.
    pub fn seed(&self) -> Result<Seed> {
        self.ready(&Cancel::new())?.seed()
    }

    /// Reads the stored PNG, if any.
    ///
    /// # Errors
    /// Fails on release recovery or database errors.
    pub fn icon(&self) -> Result<Option<Vec<u8>>> {
        self.ready(&Cancel::new())?.icon()
    }

    /// Stores a caller-validated PNG as in [`Psynive::set_icon`].
    ///
    /// # Errors
    /// Fails on recovery or storage errors, a missing persona or invalid size.
    pub fn set_icon(&self, png: &[u8]) -> Result<()> {
        self.ready(&Cancel::new())?.set_icon(png)
    }

    /// Clears the icon, if present.
    ///
    /// # Errors
    /// Fails on release recovery or database errors.
    pub fn clear_icon(&self) -> Result<()> {
        self.ready(&Cancel::new())?.clear_icon()
    }

    /// Extracts this persona's original seed and global backgrounds in [`Psynive::seed_template`] order.
    ///
    /// Background pages do not share a single snapshot. The caller must prevent
    /// concurrent writes while this method runs.
    ///
    /// # Errors
    /// Returns an error if cancelled, pending releases fail or the template cannot be read.
    pub fn seed_template(&self, cancel: &Cancel) -> Result<SeedTemplate> {
        self.ready(cancel)?.seed_template(cancel)
    }

    /// Returns the partner's surviving notes in save order with their original timestamps.
    ///
    /// Pages do not share a single snapshot. Prevent concurrent writes and
    /// forgetting throughout the export.
    ///
    /// # Errors
    /// Fails for an invalid partner, cancellation, recovery failure or a store error.
    /// Recovery can return [`Error::Leased`] if learning blocks a pending release.
    pub fn export_notes(&self, partner: &str, cancel: &Cancel) -> Result<Vec<ExportedNote>> {
        self.ready(cancel)?.export_notes(partner, cancel)
    }

    /// Returns global backgrounds followed by this partner's backgrounds in save order per scope.
    ///
    /// Pages do not share a single snapshot. Prevent concurrent writes and
    /// forgetting throughout the export.
    ///
    /// # Errors
    /// Fails for an invalid partner, cancellation, recovery failure or a store error.
    /// Recovery can return [`Error::Leased`] if learning blocks a pending release.
    pub fn export_backgrounds(
        &self,
        partner: &str,
        cancel: &Cancel,
    ) -> Result<Vec<ExportedBackground>> {
        self.ready(cancel)?.export_backgrounds(partner, cancel)
    }

    /// Lists the bindings to persist in the host configuration after writes.
    ///
    /// # Errors
    /// Fails on cancellation, invalid or duplicate bindings, or an error recovering or reading
    /// the stores.
    pub fn scope_bindings(&self, cancel: &Cancel) -> Result<Vec<(ScopeId, ScopePurpose)>> {
        parse_bindings(self.ready(cancel)?.local_scopes(cancel)?)
    }

    /// Lists partner IDs in order, including partners with only notes or backgrounds.
    ///
    /// # Errors
    /// Fails on cancellation or an error recovering releases or reading partner scopes.
    pub fn list_partners(&self, cancel: &Cancel) -> Result<Vec<String>> {
        self.ready(cancel)?.list_partners(cancel)
    }

    /// Lists the partner's traces in time order, including traces of released turns.
    ///
    /// # Errors
    /// Fails for an invalid partner ID or a failure to recover releases or read traces.
    pub fn list_traces(&self, partner: &str) -> Result<Vec<Trace>> {
        self.ready(&Cancel::new())?.list_traces(partner)
    }

    /// Reserve reflection input. The persona may be closed during generation.
    ///
    /// # Errors
    /// Fails on cancellation, inaccessible originals or errors recovering releases or reserving
    /// the review.
    pub fn acquire_reflection_lease(
        &self,
        input_limit_bytes: u32,
        ttl: Duration,
        cancel: &Cancel,
    ) -> Result<AcquireReflection> {
        self.ready(cancel)?
            .acquire_reflection_lease(input_limit_bytes, ttl, cancel)
    }

    /// Retry the same attempt after a storage error without repeating the call.
    /// Retrying the same attempt does not duplicate usage.
    ///
    /// # Errors
    /// Fails on cancellation, invalid call metadata or a store error during recovery or commit.
    pub fn commit_reflection_attempt(&self, attempt: &ReflectionAttempt) -> Result<ReflectionRun> {
        if let Some(token) = &attempt.token {
            token.check(&self.0.db)?;
        }
        self.ready(&Cancel::new())?
            .commit_reflection_attempt(attempt)
    }

    /// Checks readiness without writing to either store or resuming text releases.
    /// See [`Psynive::consolidation_status`] for snapshot and error semantics.
    ///
    /// # Errors
    /// Fails on cancellation or an error reading the lease, seed or candidate beliefs.
    pub fn consolidation_status(
        &self,
        input_limit_bytes: u32,
        cancel: &Cancel,
    ) -> Result<ConsolidationStatus> {
        self.0.consolidation_status(input_limit_bytes, cancel)
    }

    /// Reserve consolidation input under the same lease as reflection.
    ///
    /// # Errors
    /// Fails on cancellation, oversized input or a store error during recovery or reservation.
    pub fn acquire_consolidation_lease(
        &self,
        input_limit_bytes: u32,
        ttl: Duration,
        cancel: &Cancel,
    ) -> Result<AcquireConsolidation> {
        self.ready(cancel)?
            .acquire_consolidation_lease(input_limit_bytes, ttl, cancel)
    }

    /// Retrying the same attempt does not duplicate usage.
    ///
    /// # Errors
    /// Fails on cancellation, invalid call metadata or a store error during recovery or commit.
    pub fn commit_consolidation_attempt(
        &self,
        attempt: &ConsolidationAttempt,
    ) -> Result<ConsolidationRun> {
        attempt.lease.token().check(&self.0.db)?;
        self.ready(&Cancel::new())?
            .commit_consolidation_attempt(attempt)
    }

    /// Commit a manually supplied outcome. Use [`Self::commit_consolidation_attempt`] for generated calls.
    ///
    /// # Errors
    /// Fails for invalid call metadata or a store error during recovery or commit.
    pub fn commit_consolidation_lease(
        &self,
        lease: &ConsolidationLease,
        outcome: &LeaseOutcome,
        model_id: &str,
    ) -> Result<ConsolidationRun> {
        lease.token().check(&self.0.db)?;
        self.ready(&Cancel::new())?
            .commit_consolidation_lease(lease, outcome, model_id)
    }

    /// Resumes pending releases and reads review counts, blocking conditions and the current
    /// lease.
    ///
    /// # Errors
    /// Fails if recovery or reading the review snapshot fails.
    pub fn reflection_status(&self) -> Result<ReflectionStatus> {
        self.0.reflection_status()
    }

    /// Checks for an active reflection or consolidation lease without resuming releases.
    ///
    /// `false` only means no unexpired lease is active at this instant. The holder
    /// of an expired token can still commit until the lease is reclaimed.
    /// For stable state, serialize access or compare
    /// the `state_version` from [`Self::effective_learning_direction`]
    /// before and after the operation to detect version changes.
    ///
    /// # Errors
    /// Fails if the lease cannot be read.
    pub fn has_active_learning_lease(&self) -> Result<bool> {
        self.0.has_active_learning_lease()
    }

    /// Clears this partner's review blocks and reports whether any records were removed.
    ///
    /// # Errors
    /// Fails for an invalid partner ID or errors recovering releases or updating the database.
    pub fn clear_reflection_failures(&self, partner_id: &str) -> Result<bool> {
        self.ready(&Cancel::new())?
            .clear_reflection_failures(partner_id)
    }

    /// Makes the partner's notes scope available through [`Self::scope_bindings`].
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
    ///
    /// # Errors
    /// Fails for an invalid partner or note, cancellation or failure to recover, read or save
    /// notes.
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

    /// Saves notes in order using each note's retry key as in [`Psynive::record_notes`].
    /// Keys are scoped to the partner's notes in the host store. Distinct keys
    /// preserve consecutive notes with identical text.
    ///
    /// Once [`Self::finish_all_forgetting`] removes a forgotten note, reusing
    /// its key creates a new note at the end of the scope. For crash recovery,
    /// keep the destination persona unpublished until import completes and
    /// prevent concurrent writes and forgetting for this partner during retries.
    ///
    /// # Errors
    /// Invalid input or failed release recovery stops the batch before saving.
    /// Recovery can return [`Error::Leased`] if learning blocks a pending release.
    /// A key matching an existing note with different content returns
    /// [`memnive_core::Error::Conflict`] inside [`Error::Memory`]. Such a conflict,
    /// cancellation, forgotten inputs or storage errors may leave earlier items saved.
    pub fn record_notes(
        &self,
        partner: &str,
        notes: &[NewNote],
        cancel: &Cancel,
    ) -> Result<Vec<InputId>> {
        self.ready(cancel)?.record_notes(partner, notes, cancel)
    }

    /// Saves a document in the selected background scope and returns its original ID.
    ///
    /// # Errors
    /// Fails for an invalid scope or document, cancellation or a store error during recovery or
    /// saving.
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

    /// Saves backgrounds in order using the same keys as [`Psynive::record_backgrounds`].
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

    /// Deletes only the requested originals in this background scope.
    ///
    /// # Errors
    /// Fails on cancellation, an invalid scope or a storage or recovery error.
    /// Recovery can return [`Error::Leased`] if learning blocks a pending release.
    pub fn forget_background(
        &self,
        scope: &BeliefScope,
        input_ids: &[InputId],
        cancel: &Cancel,
    ) -> Result<Vec<InputId>> {
        self.ready(cancel)?
            .forget_background(scope, input_ids, cancel)
    }

    /// Searches global and partner background without preparing a turn or registering a session.
    ///
    /// Only an embedding with `materials.background` enabled adds semantic matches.
    /// Query embedding failures, including timeouts, retain lexical matches and
    /// appear in [`SearchBackgroundsOutput::semantic`]. Blank queries return no hits.
    ///
    /// # Errors
    /// Cancellation stops the whole search. Invalid input and store errors propagate.
    pub fn search_backgrounds(
        &self,
        input: &SearchBackgroundsInput<'_>,
        embedding: Option<&Embedding<'_>>,
        cancel: &Cancel,
    ) -> Result<SearchBackgroundsOutput> {
        crate::context::validate_lexical_filter(input.lexical_filter)?;
        let sdk = self.ready(cancel)?;
        let scopes = sdk.background_scopes(input.partner_id, cancel)?;
        sdk.matching_background(&scopes, input, embedding, cancel)
    }

    /// Searches readable originals in match order without an embedding client.
    ///
    /// # Errors
    /// Fails for invalid search parameters, cancellation or a store error during recovery or
    /// retrieval.
    pub fn search_memories(
        &self,
        input: &SearchMemoriesInput,
        cancel: &Cancel,
    ) -> Result<SearchMemoriesOutput> {
        self.ready(cancel)?.search_memories(input, None, cancel)
    }

    /// Returns up to twenty matching originals, newest first, with a continuation if available.
    ///
    /// # Errors
    /// Fails for invalid filters or cursor, cancellation or store errors during recovery or
    /// retrieval.
    pub fn find_memories(&self, input: &FindMemoriesInput, cancel: &Cancel) -> Result<MemoryPage> {
        self.ready(cancel)?.find_memories(input, cancel)
    }

    /// Returns a conversation window around a readable original, up to fifty messages per side.
    ///
    /// # Errors
    /// Fails for invalid bounds or partner, a missing anchor, cancellation or store errors.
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

    /// Finishes pending releases and forgetting, then previews a correction
    /// without reserving the affected records. Hosts must verify administrator
    /// authorization because the preview covers the entire persona.
    ///
    /// # Errors
    /// Fails on cancellation or errors recovering pending work or reading the plan.
    pub fn preview_admin_change(
        &self,
        change: &AdminChange,
        cancel: &Cancel,
    ) -> Result<AdminOutcome> {
        self.ready_for_admin(cancel)?.preview_admin_change(change)
    }

    /// Finishes pending releases and forgetting, then applies a correction at
    /// the version returned by [`Self::preview_admin_change`]. Hosts must verify
    /// administrator authorization because changes can affect the entire persona.
    /// Version conflicts are returned as rejections.
    ///
    /// # Errors
    /// Returns [`Error::Leased`] if the transaction finds an active learning lease.
    /// Also fails on cancellation or a store error during recovery or application.
    pub fn apply_admin_change(
        &self,
        change: &AdminChange,
        base_version: u64,
        cancel: &Cancel,
    ) -> Result<AdminOutcome> {
        self.ready_for_admin(cancel)?
            .apply_admin_change(change, base_version)
    }

    /// Previews a correction with confirmation valid across opens of this generation.
    ///
    /// # Errors
    /// Fails on cancellation or a recovery or preview error.
    pub fn preview_admin_change_checked(
        &self,
        change: &AdminChange,
        cancel: &Cancel,
    ) -> Result<(AdminOutcome, AdminVersion)> {
        self.ready_for_admin(cancel)?
            .preview_admin_change_checked(change)
    }

    /// Checks the preview generation before recovery and again in the correction transaction.
    ///
    /// # Errors
    /// Fails on generation mismatch, cancellation, active lease or storage error.
    pub fn apply_admin_change_checked(
        &self,
        change: &AdminChange,
        confirmation: AdminVersion,
        cancel: &Cancel,
    ) -> Result<AdminOutcome> {
        confirmation.check(&self.0.db)?;
        self.ready_for_admin(cancel)?
            .apply_admin_change_checked(change, confirmation)
    }

    /// Computes the deletion plan for the selected partner originals without reserving them.
    ///
    /// # Errors
    /// Fails on invalid selections, cancellation or an error reading originals or dependencies.
    pub fn forget_preview(
        &self,
        partner: &str,
        ids: &[InputId],
        cancel: &Cancel,
    ) -> Result<ForgetPreview> {
        self.ready(cancel)?.forget_preview(partner, ids, cancel)
    }

    /// Deletes originals and dependent state only if the confirmed plan still matches.
    /// If memory cleanup fails after the persona commit, resume with
    /// [`Self::finish_forgetting`]. The original check may no longer match.
    ///
    /// # Errors
    /// Fails if the plan changed, the inputs are invalid, cancellation occurs or either store
    /// fails. Memory cleanup can remain pending after commit.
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

    /// Removes pending forgotten originals for one partner and returns the number removed.
    ///
    /// # Errors
    /// Fails for an invalid partner, cancellation or a store error during recovery or cleanup.
    pub fn finish_forgetting(&self, partner: &str, cancel: &Cancel) -> Result<usize> {
        self.ready(cancel)?.finish_forgetting(partner, cancel)
    }

    /// Finishes pending deletion across all persona scopes and returns the number removed.
    ///
    /// # Errors
    /// Fails on cancellation or a store error during recovery or cleanup.
    pub fn finish_all_forgetting(&self, cancel: &Cancel) -> Result<usize> {
        self.ready(cancel)?.finish_all_forgetting(cancel)
    }
}
