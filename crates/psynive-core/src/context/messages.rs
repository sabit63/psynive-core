use super::{ContextBelief, Message, SAID_MESSAGES, TurnContextInput, message, originals_search};
use crate::{Cancel, Embedding, Error, InputId, Psynive, Result, SemanticSearch, validate_id};
use memnive_core::{ConversationContextInput, ScopeId, SearchRecord};
use rusqlite::OptionalExtension;
use std::collections::{HashMap, HashSet};

impl Psynive {
    /// Lists every remaining note for this partner in save order.
    ///
    /// # Errors
    /// Fails for an invalid partner, cancellation or an error reading the note scope.
    pub fn list_notes(&self, partner_id: &str, cancel: &Cancel) -> Result<Vec<Message>> {
        validate_id("partner_id", partner_id)?;
        match self.notes_scope(partner_id, false, cancel)? {
            Some(scope) => self.note_messages(scope, cancel),
            None => Ok(Vec::new()),
        }
    }

    pub(super) fn note_messages(&self, scope_id: ScopeId, cancel: &Cancel) -> Result<Vec<Message>> {
        let mut notes = Vec::new();
        self.for_each_note(scope_id, cancel, |note| notes.push(note))?;
        Ok(notes)
    }

    pub(crate) fn for_each_note(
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

    pub(super) fn recent_messages(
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

    pub(super) fn said_messages(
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

    pub(super) fn matching_messages(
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
