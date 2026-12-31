use crate::{BeliefScope, Cancel, Error, InputId, Psynive, Result, ScopeId};
use memnive_core::ExportedMemory;
use std::collections::HashMap;

/// A note to import with a stable retry key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewNote {
    /// Original text, containing 1 to 1,048,576 Unicode scalars without NUL.
    pub text: String,
    /// Nonnegative Unix time in milliseconds.
    pub occurred_at: i64,
    /// Nonempty key unique to this note within the partner's notes scope.
    pub dedupe_key: String,
}

/// A surviving note with its identity and timestamps in the source persona.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportedNote {
    /// Original input ID.
    pub input_id: InputId,
    /// Full text as saved.
    pub text: String,
    /// Source time in Unix milliseconds, if known.
    pub occurred_at: Option<i64>,
    /// Time saved in the source store, in Unix milliseconds.
    pub saved_at: i64,
}

/// A surviving background with its visibility and provenance in the source persona.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportedBackground {
    /// Original input ID.
    pub input_id: InputId,
    /// Partners allowed to see this document.
    pub scope: BeliefScope,
    /// Full text as saved.
    pub text: String,
    /// Source time in Unix milliseconds, if known.
    pub occurred_at: Option<i64>,
    /// Time saved in the source store, in Unix milliseconds.
    pub saved_at: i64,
}

pub(super) fn valid_material_text(text: &str) -> bool {
    !text.is_empty() && !text.contains('\0') && text.chars().count() <= 1_048_576
}

impl Psynive {
    /// Saves notes in input order, returning one ID per item.
    ///
    /// Retrying with the same keys, text and timestamps reuses surviving IDs.
    /// Distinct keys preserve repeated text. An empty batch creates no scope.
    ///
    /// Once [`Self::finish_all_forgetting`] removes a forgotten note, reusing
    /// its key creates a new note at the end of the scope. For crash recovery,
    /// keep the destination persona unpublished until import completes and
    /// prevent concurrent writes and forgetting for this partner during retries.
    ///
    /// # Errors
    /// Invalid partners, fields and conflicting keys within the batch are rejected
    /// before saving. Cancellation, storage errors, conflicts with existing notes or
    /// a retry during forgetting ([`Error::Forgotten`]) can leave earlier notes saved.
    pub fn record_notes(
        &self,
        partner_id: &str,
        notes: &[NewNote],
        cancel: &Cancel,
    ) -> Result<Vec<InputId>> {
        Self::validate_partner_id(partner_id)?;
        if notes.is_empty() {
            return Ok(Vec::new());
        }
        let mut keys = HashMap::new();
        for note in notes {
            cancel.check()?;
            if note.dedupe_key.is_empty() {
                return Err(Error::Invalid("dedupe_key"));
            }
            if !valid_material_text(&note.text) {
                return Err(Error::Invalid("text"));
            }
            if note.occurred_at < 0 {
                return Err(Error::Invalid("occurred_at"));
            }
            if let Some(previous) = keys.insert(&note.dedupe_key, note)
                && previous != note
            {
                return Err(memnive_core::Error::Conflict.into());
            }
        }
        let scope = self
            .notes_scope(partner_id, true, cancel)?
            .ok_or(memnive_core::Error::ScopeConflict)?;
        notes
            .iter()
            .map(|note| {
                self.save_note(
                    scope,
                    &note.text,
                    note.occurred_at,
                    Some(&note.dedupe_key),
                    cancel,
                )
            })
            .collect()
    }

    /// Returns all surviving notes in save order, regardless of their source timestamps.
    ///
    /// Pages do not share a single snapshot. Prevent concurrent writes and
    /// forgetting throughout the export.
    ///
    /// # Errors
    /// Fails for an invalid partner, cancellation or an error reading the notes.
    pub fn export_notes(&self, partner_id: &str, cancel: &Cancel) -> Result<Vec<ExportedNote>> {
        Self::validate_partner_id(partner_id)?;
        let mut notes = Vec::new();
        if let Some(scope) = self.notes_scope(partner_id, false, cancel)? {
            self.for_each_material(scope, cancel, |item| {
                notes.push(ExportedNote {
                    input_id: item.attributes.input_id,
                    text: item.body,
                    occurred_at: item.attributes.occurred_at,
                    saved_at: item.attributes.saved_at,
                });
                Ok(())
            })?;
        }
        Ok(notes)
    }

    /// Returns surviving global backgrounds followed by this partner's backgrounds.
    /// Each scope retains save order, including duplicates and undated documents.
    ///
    /// Pages do not share a single snapshot. Prevent concurrent writes and
    /// forgetting throughout the export.
    ///
    /// # Errors
    /// Fails for an invalid partner, cancellation or an error reading the backgrounds.
    pub fn export_backgrounds(
        &self,
        partner_id: &str,
        cancel: &Cancel,
    ) -> Result<Vec<ExportedBackground>> {
        let mut scopes: Vec<_> = self
            .background_scopes(partner_id, cancel)?
            .into_iter()
            .collect();
        scopes.sort_by_key(|(_, scope)| matches!(scope, BeliefScope::Partner(_)));
        let mut backgrounds = Vec::new();
        for (id, scope) in scopes {
            self.for_each_material(id, cancel, |item| {
                backgrounds.push(ExportedBackground {
                    input_id: item.attributes.input_id,
                    scope: scope.clone(),
                    text: item.body,
                    occurred_at: item.attributes.occurred_at,
                    saved_at: item.attributes.saved_at,
                });
                Ok(())
            })?;
        }
        Ok(backgrounds)
    }

    // Shared by note and background exports and seed templates.
    pub(super) fn for_each_material(
        &self,
        scope_id: ScopeId,
        cancel: &Cancel,
        mut visit: impl FnMut(ExportedMemory) -> Result<()>,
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
                    visit(memory)?;
                }
            }
            position = page.next;
            if position.is_none() {
                return Ok(());
            }
        }
    }
}
