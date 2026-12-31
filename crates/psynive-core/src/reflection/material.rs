use super::render::{MIN_PIECE_BYTES, fit_piece};
use super::{
    ConversationMessage, EarlierUtterance, Handles, Piece, PreparedReflection,
    REFLECTION_FAILURE_LIMIT, ReflectionMaterial, ReflectionRequest, ReflectionView,
    ReflectionWindow, SHARED_REFLECTION_INSTRUCTIONS,
};
use crate::{
    Belief, BeliefId, BeliefScope, BeliefStatus, Cancel, Error, InputId, Psynive, Result, Stance,
    Trace, TraceId, markdown, read_trace,
};
use memnive_core::ConversationContextInput;
use rusqlite::OptionalExtension;
use std::collections::HashSet;

impl Psynive {
    /// Builds reflection input for the partner's oldest pending session without calling a model.
    /// Ignores and never writes failure counts, input size or rejection marks and call records.
    /// Returns `None` when the partner has no pending trace.
    ///
    /// # Errors
    /// Fails for an invalid partner, missing seed or original, cancellation or a store error.
    pub fn prepare_reflection(
        &self,
        partner_id: &str,
        input_limit_bytes: u32,
        cancel: &Cancel,
    ) -> Result<Option<PreparedReflection>> {
        crate::validate_id("partner_id", partner_id)?;
        self.finish_releases(cancel)?;
        let base_version = self.state_version()?;
        let Some(first) = self.pending_partner_first(partner_id)? else {
            return Ok(None);
        };
        let seed = self.seed()?;
        let batch = self.pending_partner_batch(&first)?;
        self.build_reflection_material(
            &first,
            &batch,
            input_limit_bytes,
            base_version,
            seed,
            cancel,
        )
        .map(Some)
    }

    pub(super) fn pending_partner_first(&self, partner_id: &str) -> Result<Option<Trace>> {
        Ok(self.db.query_row(
            &format!("SELECT trace_id, partner_id, session_id, input_id, occurred_at, weight, reviewed_at
             FROM {traces} WHERE partner_id = ? AND reviewed_at IS NULL
             ORDER BY occurred_at, trace_id LIMIT 1", traces = self.text_traces()),
            [partner_id],
            read_trace,
        ).optional()?)
    }

    fn pending_partner_batch(&self, first: &Trace) -> Result<Vec<Trace>> {
        let mut stmt = self.db.prepare(&format!(
            "SELECT trace_id, partner_id, session_id, input_id, occurred_at, weight, reviewed_at
             FROM {traces} WHERE partner_id = ? AND session_id = ? AND reviewed_at IS NULL
             ORDER BY occurred_at, trace_id LIMIT 20",
            traces = self.text_traces()
        ))?;
        Ok(stmt
            .query_map(
                rusqlite::params![first.partner_id, first.session_id],
                read_trace,
            )?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub(super) fn build_reflection_material(
        &self,
        first: &Trace,
        batch: &[Trace],
        input_limit_bytes: u32,
        base_version: u64,
        seed: crate::Seed,
        cancel: &Cancel,
    ) -> Result<PreparedReflection> {
        let mut window = self.reflection_window(first, batch, cancel)?;
        let open = self.open_beliefs(&first.partner_id)?;
        let mut beliefs: Vec<_> = open
            .beliefs
            .into_iter()
            .filter(|b| {
                b.status != BeliefStatus::Hypothesis || b.is_seed || b.scope != BeliefScope::Global
            })
            .collect();
        let render = |window: &ReflectionWindow, beliefs: &[Belief], piece| {
            ReflectionView {
                seed: &seed,
                beliefs,
                earlier: &window.earlier,
                conversation: &window.conversation,
                targets: &window.targets,
            }
            .render_with_piece(piece)
        };
        let open_beliefs = u32::try_from(beliefs.len()).unwrap_or(u32::MAX);
        let mut request = ReflectionRequest::reflection(String::new(), 0, open_beliefs);
        if self.shared {
            request.instructions = &SHARED_REFLECTION_INSTRUCTIONS;
        }
        let limit = input_limit_bytes as usize;
        let message_budget = limit.saturating_sub(request.size());
        let mut capped = false;
        let mut handles = Handles::default();
        // A raised limit may fit the entire suffix and the unabridged reply.
        let mut piece = if window.read_bytes > 0 {
            let target = window.conversation.first().ok_or(Error::UtteranceMissing)?;
            if target.trace != Some(first.trace_id)
                || window.read_bytes >= target.text.len()
                || !target.text.is_char_boundary(window.read_bytes)
            {
                return Err(Error::Invalid("reflection read position"));
            }
            Some(Piece {
                trace: first.trace_id,
                start: window.read_bytes,
                end: target.text.len(),
                more: false,
            })
        } else {
            None
        };
        let reserve = piece.map_or(0, |part| {
            MIN_PIECE_BYTES.saturating_sub(part.end - part.start)
        });
        let fits = loop {
            // Skip the full render if the raw bodies already exceed the limit.
            if !self.shared || window.body_bytes() - window.read_bytes <= message_budget {
                (request.input, handles) = render(&window, &beliefs, piece);
                if request.size() + reserve <= limit {
                    break true;
                }
            }
            cancel.check()?;
            if self.shared && !capped {
                window.excerpt_context();
                capped = true;
            } else if !window.shrink() {
                break false;
            } else if self.shared {
                // A removed target can still be present as context.
                window.excerpt_context();
            }
        };
        request.target_utterances = window.targets.len() as u32;
        if !fits {
            // Measure the fixed part once per belief set. Only the chosen
            // prefix is written to the final request.
            let mut target = if self.shared {
                let message = window
                    .conversation
                    .first_mut()
                    .ok_or(Error::UtteranceMissing)?;
                if message.trace != Some(first.trace_id) {
                    return Err(Error::UtteranceMissing);
                }
                Some(std::mem::take(&mut message.text))
            } else {
                None
            };
            let replaced: HashSet<_> = beliefs.iter().filter_map(|b| b.replaces).collect();
            let mut candidates: Vec<_> = beliefs
                .iter()
                .filter(|b| {
                    matches!(b.scope, BeliefScope::Partner(_))
                        && !b.is_seed
                        && b.status == BeliefStatus::Hypothesis
                })
                .map(|b| {
                    let related = b.replaces.is_some()
                        || replaced.contains(&b.id)
                        || open.sources.contains_key(&b.id);
                    (related, open.last_support.get(&b.id), b.id.0)
                })
                .collect();
            candidates.sort_unstable();
            let mut candidates = candidates.into_iter();
            loop {
                cancel.check()?;
                (request.input, handles) = render(&window, &beliefs, None);
                let required_bytes = if let Some(text) = &mut target {
                    let fixed = request.size() - markdown::text_bytes("");
                    match fit_piece(first.trace_id, text, window.read_bytes, fixed, limit) {
                        Ok(selected) => {
                            piece = selected;
                            window.conversation[0].text = std::mem::take(text);
                            (request.input, handles) = render(&window, &beliefs, piece);
                            debug_assert!(request.size() <= limit);
                            break;
                        }
                        Err(required) => required,
                    }
                } else if request.size() <= limit {
                    break;
                } else {
                    request.size()
                };
                let Some((_, _, id)) = candidates.next() else {
                    return Ok(PreparedReflection::InputTooLarge {
                        partner_id: first.partner_id.clone(),
                        session_id: first.session_id.clone(),
                        targets: window.targets,
                        required_bytes,
                    });
                };
                beliefs.retain(|b| b.id.0 != id);
                request.open_beliefs = u32::try_from(beliefs.len()).unwrap_or(u32::MAX);
            }
        }
        let ReflectionWindow {
            targets,
            earlier,
            mut read_inputs,
            ..
        } = window;
        for item in &earlier {
            if let Some(reply) = &item.preceding {
                read_inputs.push(reply.input_id);
            }
            read_inputs.push(item.utterance.input_id);
            if let Some(reply) = &item.following {
                read_inputs.push(reply.input_id);
            }
        }
        let linked = self.existing_reflection_links(&targets, &earlier)?;
        let linked_values = self.existing_reflection_value_links(&targets)?;
        Ok(PreparedReflection::Ready(ReflectionMaterial {
            partner_id: first.partner_id.clone(),
            session_id: first.session_id.clone(),
            targets,
            base_version,
            input_limit_bytes,
            request,
            read_inputs,
            linked,
            linked_values,
            handles: Box::new(handles),
            piece,
        }))
    }

    fn existing_reflection_links(
        &self,
        targets: &[TraceId],
        earlier: &[EarlierUtterance],
    ) -> Result<Vec<(BeliefId, TraceId, Option<Stance>)>> {
        let traces = targets
            .iter()
            .copied()
            .chain(earlier.iter().map(|item| item.trace_id));
        let mut stmt = self.db.prepare(
            "SELECT belief_id, stance FROM belief_trace WHERE trace_id = ?1
                UNION ALL SELECT belief_id, NULL FROM removed_piece_belief WHERE trace_id = ?1",
        )?;
        let mut linked = Vec::new();
        for trace_id in traces {
            linked.extend(
                stmt.query_map([trace_id.0], |row| {
                    Ok((
                        BeliefId(row.get(0)?),
                        row.get::<_, Option<String>>(1)?.map(|stance| {
                            if stance == "support" {
                                Stance::Support
                            } else {
                                Stance::Counter
                            }
                        }),
                    ))
                })?
                .map(|row| row.map(|(belief_id, stance)| (belief_id, trace_id, stance)))
                .collect::<rusqlite::Result<Vec<_>>>()?,
            );
        }
        Ok(linked)
    }

    fn existing_reflection_value_links(
        &self,
        targets: &[TraceId],
    ) -> Result<Vec<(String, TraceId)>> {
        let mut stmt = self.db.prepare(
            "SELECT value_id FROM value_trace WHERE trace_id = ?1
                UNION ALL SELECT value_id FROM removed_piece_value WHERE trace_id = ?1",
        )?;
        let mut linked = Vec::new();
        for trace_id in targets {
            linked.extend(
                stmt.query_map([trace_id.0], |row| row.get(0))?
                    .map(|row| row.map(|value_id| (value_id, *trace_id)))
                    .collect::<rusqlite::Result<Vec<_>>>()?,
            );
        }
        Ok(linked)
    }

    pub(super) fn pending_batch(
        &self,
        input_limit_bytes: u32,
        excluded_partners: &[&str],
    ) -> Result<Vec<Trace>> {
        let mut stmt = self.db.prepare(&format!(
            "SELECT trace_id, partner_id, session_id, input_id, occurred_at, weight, reviewed_at
             FROM {traces}
             WHERE reviewed_at IS NULL AND (partner_id, session_id) = (
                SELECT partner_id, session_id FROM {traces}
                WHERE reviewed_at IS NULL AND partner_id NOT IN (
                    SELECT partner_id FROM reflection_input_rejected
                ) AND partner_id NOT IN (
                    SELECT partner_id FROM reflection_failure WHERE failures >= ?
                ) AND partner_id NOT IN (
                    SELECT partner_id FROM reflection_too_large WHERE required_bytes > ?
                ) AND partner_id NOT IN (SELECT value FROM json_each(?))
                ORDER BY occurred_at, trace_id LIMIT 1
             )
             ORDER BY occurred_at, trace_id LIMIT 20",
            traces = self.text_traces()
        ))?;
        Ok(stmt
            .query_map(
                rusqlite::params![
                    REFLECTION_FAILURE_LIMIT,
                    input_limit_bytes,
                    serde_json::to_string(excluded_partners)?
                ],
                read_trace,
            )?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub(super) fn reflection_window(
        &self,
        first: &Trace,
        batch: &[Trace],
        cancel: &Cancel,
    ) -> Result<ReflectionWindow> {
        // A late save may sort ahead of a partially read turn. Never include
        // that turn as a fresh target in another batch.
        let mut read_bytes = 0;
        let mut batch = batch;
        if self.shared {
            let mut progress = self
                .db
                .prepare_cached("SELECT read_bytes FROM shared_turn WHERE utterance_id = ?")?;
            for (index, trace) in batch.iter().enumerate() {
                let offset: i64 = progress.query_row([trace.input_id], |row| row.get(0))?;
                if offset != 0 {
                    if index == 0 {
                        read_bytes = usize::try_from(offset)
                            .map_err(|_| Error::Invalid("reflection read position"))?;
                    }
                    batch = &batch[..index.max(1)];
                    break;
                }
            }
        }
        let scope_id = self
            .scope(&first.partner_id)?
            .ok_or(Error::UtteranceMissing)?;
        let context = self
            .memory
            .conversation_context(
                &ConversationContextInput {
                    scope_id,
                    input_id: first.input_id,
                    before: if read_bytes == 0 { 10 } else { 0 },
                    after: if read_bytes == 0 { 50 } else { 1 },
                    known_at: None,
                },
                cancel,
            )?
            .ok_or(Error::UtteranceMissing)?;
        // Equal timestamps can be ordered differently by the two stores.
        let mut last = context.anchor;
        let mut targets = Vec::new();
        let mut markers = vec![None; context.memories.len()];
        for trace in batch {
            if let Some(index) = context
                .memories
                .iter()
                .position(|m| m.attributes.input_id == trace.input_id)
            {
                markers[index] = Some(trace.trace_id);
                targets.push(trace.trace_id);
                last = last.max(index);
            }
        }
        let mut conversation = Vec::new();
        let mut read_inputs = Vec::new();
        for (memory, marker) in context.memories.into_iter().zip(markers).take(last + 2) {
            if !self.can_read_conversation_input(&first.partner_id, memory.attributes.input_id)? {
                continue;
            }
            conversation.push(ConversationMessage {
                trace: marker,
                speaker: if memory.attributes.speaker.as_deref() == Some(&first.partner_id) {
                    "partner"
                } else {
                    self.reflection_reply_speaker(memory.attributes.input_id)?
                },
                text: memory.body,
            });
            read_inputs.push(memory.attributes.input_id);
        }
        let mut earlier = if read_bytes == 0 {
            self.earlier_utterances(
                scope_id,
                &first.partner_id,
                &first.session_id,
                true,
                cancel,
                |_| {},
            )?
        } else {
            Vec::new()
        };
        for item in &mut earlier {
            for reply in item.preceding.iter_mut().chain(&mut item.following) {
                reply.speaker = self.reflection_reply_speaker(reply.input_id)?.into();
            }
        }
        Ok(ReflectionWindow {
            read_bytes,
            targets,
            conversation,
            earlier,
            read_inputs,
        })
    }

    fn reflection_reply_speaker(&self, id: InputId) -> Result<&'static str> {
        if self.shared && matches!(self.shared_reply(id)?, Some((_, true))) {
            return Ok("host");
        }
        Ok("persona")
    }
}
