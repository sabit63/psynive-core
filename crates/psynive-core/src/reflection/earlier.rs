use super::EarlierUtterance;
use crate::{Cancel, Error, Message, Psynive, Result, Trace, TurnContextInput, read_trace};
use memnive_core::{ConversationContext, ConversationContextInput, Memory, ScopeId};
use rusqlite::OptionalExtension;
use std::collections::{HashMap, HashSet};

const EARLIER_SESSION_LIMIT: usize = 3;
const EARLIER_UTTERANCE_LIMIT: usize = 20;

pub(crate) fn earlier_sql_from(
    traces: &str,
    bounded: bool,
    reviewed_only: bool,
    session_count: usize,
) -> String {
    let mut select = format!(
        "SELECT trace_id, partner_id, session_id, input_id, occurred_at, weight, reviewed_at
         FROM {traces} t WHERE partner_id = ?1
           AND EXISTS (SELECT 1 FROM recorded_input r
                       WHERE r.input_id = t.input_id AND r.partner_id = ?1)
           AND NOT EXISTS (SELECT 1 FROM forgotten_input f WHERE f.input_id = t.input_id)",
    );
    if bounded {
        select.push_str(" AND (occurred_at, trace_id) < (?2, ?3)");
    } else {
        select.push_str(" AND session_id <> ?2");
    }
    if reviewed_only {
        select.push_str(" AND reviewed_at IS NOT NULL");
    }
    if session_count > 0 {
        // Merge ordered index scans only for the selected sessions.
        let first = if bounded { 4 } else { 3 };
        select = (0..session_count)
            .map(|i| format!("{select} AND session_id = ?{}", i + first))
            .collect::<Vec<_>>()
            .join(" UNION ALL ");
    }
    select.push_str(" ORDER BY occurred_at DESC, trace_id DESC");
    select
}

impl Psynive {
    fn earlier_reply(&self, partner: &str, memory: Option<Memory>) -> Result<Option<Message>> {
        let Some(memory) = memory else {
            return Ok(None);
        };
        if memory
            .attributes
            .speaker
            .as_deref()
            .is_some_and(|s| s != partner)
            && self.can_read_conversation_input(partner, memory.attributes.input_id)?
        {
            return crate::context::message(memory).map(Some);
        }
        Ok(None)
    }

    pub(crate) fn earlier_messages(
        &self,
        scope_id: ScopeId,
        input: &TurnContextInput,
        cancel: &Cancel,
        observe: impl FnMut(&memnive_core::MemoryAttributes),
    ) -> Result<Vec<Message>> {
        let partner = &input.partner_id;
        let session = &input.session_id;
        let earlier = if self.shared
            && let Some(key) = input.preferred_directory
            && let Some(traces) = self.directory_traces(partner, session, key, cancel)?
        {
            self.read_earlier(
                scope_id,
                partner,
                traces.into_iter().map(Ok),
                true,
                cancel,
                observe,
            )?
        } else {
            self.earlier_utterances(scope_id, partner, session, false, cancel, observe)?
        };
        let mut seen = HashSet::new();
        let mut messages: Vec<_> = earlier
            .into_iter()
            .flat_map(|item| [item.preceding, Some(item.utterance), item.following])
            .flatten()
            .filter(|m| seen.insert(m.input_id))
            .collect();
        messages.sort_by_key(|m| m.occurred_at);
        Ok(messages)
    }

    fn directory_traces(
        &self,
        partner: &str,
        session: &str,
        key: [u8; 32],
        cancel: &Cancel,
    ) -> Result<Option<Vec<Trace>>> {
        // Start from the directory index so a rare key needn't scan the partner's history.
        let preferred = "(SELECT t.* FROM shared_turn_directory d
                          CROSS JOIN shared_text_trace t ON t.input_id = d.utterance_id
                          WHERE d.directory_key = ?3)";
        let mut sessions = HashSet::new();
        let mut traces = Vec::new();
        let mut stmt = self
            .db
            .prepare_cached(&earlier_sql_from(preferred, false, false, 0))?;
        let mut rows = stmt.query((partner, session, key))?;
        while traces.len() < EARLIER_UTTERANCE_LIMIT
            && let Some(row) = rows.next()?
        {
            cancel.check()?;
            let trace = read_trace(row)?;
            if sessions.len() < EARLIER_SESSION_LIMIT || sessions.contains(&trace.session_id) {
                sessions.insert(trace.session_id.clone());
                traces.push(trace);
            }
        }
        // Use the ordinary contiguous window when there are no local turns.
        if traces.is_empty() {
            return Ok(None);
        }
        // Fill spare session slots by recency, then restrict any remaining
        // search to those sessions so we can skip unrelated history.
        let mut selected: HashSet<_> = traces.iter().map(|t| t.trace_id).collect();
        if sessions.len() < EARLIER_SESSION_LIMIT && traces.len() < EARLIER_UTTERANCE_LIMIT {
            let mut stmt =
                self.db
                    .prepare_cached(&earlier_sql_from(self.text_traces(), false, false, 0))?;
            let mut rows = stmt.query([partner, session])?;
            while sessions.len() < EARLIER_SESSION_LIMIT
                && traces.len() < EARLIER_UTTERANCE_LIMIT
                && let Some(row) = rows.next()?
            {
                cancel.check()?;
                let trace = read_trace(row)?;
                if selected.insert(trace.trace_id) {
                    sessions.insert(trace.session_id.clone());
                    traces.push(trace);
                }
            }
        }
        if sessions.len() == EARLIER_SESSION_LIMIT && traces.len() < EARLIER_UTTERANCE_LIMIT {
            let mut stmt = self.db.prepare_cached(&earlier_sql_from(
                self.text_traces(),
                false,
                false,
                sessions.len(),
            ))?;
            let params = rusqlite::params![partner, session];
            let ids = sessions.iter().map(|id| id as &dyn rusqlite::ToSql);
            let mut rows = stmt.query(rusqlite::params_from_iter(
                params.iter().copied().chain(ids),
            ))?;
            while traces.len() < EARLIER_UTTERANCE_LIMIT
                && let Some(row) = rows.next()?
            {
                cancel.check()?;
                let trace = read_trace(row)?;
                if !selected.contains(&trace.trace_id) {
                    traces.push(trace);
                }
            }
        }
        traces.sort_by_key(|t| std::cmp::Reverse((t.occurred_at, t.trace_id.0)));
        Ok(Some(traces))
    }

    fn earlier_contexts(
        &self,
        scope_id: ScopeId,
        partner: &str,
        batch: &[Trace],
        sessions: &HashMap<String, usize>,
        sparse: bool,
        cancel: &Cancel,
    ) -> Result<Vec<Option<ConversationContext>>> {
        let mut pending = HashSet::new();
        let requests: Vec<_> = batch
            .iter()
            .map(|trace| {
                let first = !sessions.contains_key(&trace.session_id)
                    && pending.insert(trace.session_id.as_str());
                ConversationContextInput {
                    scope_id,
                    input_id: trace.input_id,
                    before: 1,
                    // With gaps, the next anchor may not bring this reply.
                    after: u32::from(sparse || first),
                    known_at: None,
                }
            })
            .collect();
        let mut contexts = self.memory.conversation_contexts(&requests, cancel)?;

        // If the first candidate was unusable, the first usable one still
        // needs its following reply. Recover those windows together.
        let mut retry = Vec::new();
        let mut positions = Vec::new();
        for (index, (trace, context)) in batch.iter().zip(&contexts).enumerate() {
            let Some(context) = context else { continue };
            let anchor = context
                .memories
                .get(context.anchor)
                .ok_or(Error::UtteranceMissing)?;
            if anchor.attributes.speaker.as_deref() == Some(partner)
                && pending.remove(trace.session_id.as_str())
                && requests[index].after == 0
                && context.more_after
            {
                positions.push(index);
                retry.push(ConversationContextInput {
                    after: 1,
                    ..requests[index].clone()
                });
            }
        }
        if !retry.is_empty() {
            let replacements = self.memory.conversation_contexts(&retry, cancel)?;
            for (index, context) in positions.into_iter().zip(replacements) {
                contexts[index] = context;
            }
        }
        Ok(contexts)
    }

    pub(super) fn earlier_utterances(
        &self,
        scope_id: ScopeId,
        partner: &str,
        session: &str,
        reviewed_only: bool,
        cancel: &Cancel,
        observe: impl FnMut(&memnive_core::MemoryAttributes),
    ) -> Result<Vec<EarlierUtterance>> {
        // Reflection reads only what preceded this session. A shared reply also
        // quotes turns that other sessions had after it began.
        let start: Option<(i64, i64)> = if self.shared && !reviewed_only {
            None
        } else {
            self.db
                .query_row(
                    "SELECT occurred_at, trace_id FROM experience_trace
                     WHERE partner_id = ? AND session_id = ?
                     ORDER BY occurred_at, trace_id LIMIT 1",
                    [partner, session],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?
        };
        let mut sessions = HashSet::new();
        let mut prefix = Vec::new();
        {
            let mut stmt = self.db.prepare_cached(&earlier_sql_from(
                self.text_traces(),
                start.is_some(),
                reviewed_only,
                0,
            ))?;
            let mut rows = match start {
                Some((at, id)) => stmt.query((partner, at, id))?,
                None => stmt.query([partner, session])?,
            };
            while let Some(row) = rows.next()? {
                cancel.check()?;
                let trace = read_trace(row)?;
                sessions.insert(trace.session_id.clone());
                prefix.push(trace);
                if sessions.len() == EARLIER_SESSION_LIMIT
                    || prefix.len() == EARLIER_UTTERANCE_LIMIT
                {
                    break;
                }
            }
        }
        let Some(last) = prefix.last() else {
            return Ok(Vec::new());
        };

        // Resume strictly before the prefix so no trace is validated twice.
        // Keep reading if a selected trace has no usable memory.
        let mut stmt = self.db.prepare_cached(&earlier_sql_from(
            self.text_traces(),
            true,
            reviewed_only,
            sessions.len(),
        ))?;
        let params = rusqlite::params![partner, last.occurred_at, last.trace_id.0];
        let ids = sessions.iter().map(|id| id as &dyn rusqlite::ToSql);
        let remaining = stmt.query_map(
            rusqlite::params_from_iter(params.iter().copied().chain(ids)),
            read_trace,
        )?;
        let traces = prefix.into_iter().map(Ok).chain(remaining);
        self.read_earlier(scope_id, partner, traces, false, cancel, observe)
    }

    fn read_earlier(
        &self,
        scope_id: ScopeId,
        partner: &str,
        mut traces: impl Iterator<Item = rusqlite::Result<Trace>>,
        sparse: bool,
        cancel: &Cancel,
        mut observe: impl FnMut(&memnive_core::MemoryAttributes),
    ) -> Result<Vec<EarlierUtterance>> {
        let mut sessions = HashMap::new();
        let mut earlier: Vec<EarlierUtterance> = Vec::new();
        while earlier.len() < EARLIER_UTTERANCE_LIMIT {
            let needed = EARLIER_UTTERANCE_LIMIT - earlier.len();
            let mut batch = Vec::with_capacity(needed);
            for trace in traces.by_ref().take(needed) {
                cancel.check()?;
                batch.push(trace?);
            }
            if batch.is_empty() {
                break;
            }
            let contexts =
                self.earlier_contexts(scope_id, partner, &batch, &sessions, sparse, cancel)?;
            for (trace, context) in batch.into_iter().zip(contexts) {
                let Some(context) = context else {
                    if self.shared {
                        return Err(Error::UtteranceMissing);
                    }
                    continue;
                };
                for memory in &context.memories {
                    observe(&memory.attributes);
                }
                let mut memories = context.memories.into_iter();
                let previous = if context.anchor == 1 {
                    memories.next()
                } else {
                    None
                };
                let memory = memories.next().ok_or(Error::UtteranceMissing)?;
                if memory.attributes.speaker.as_deref() != Some(partner) {
                    continue;
                }
                let preceding = self.earlier_reply(partner, previous)?;
                let following = self.earlier_reply(partner, memories.next())?;
                // Equal timestamps can reverse trace order relative to memory order.
                // Keep a shared reply in its usual position before the utterance.
                if let (Some(&index), Some(reply)) = (sessions.get(&trace.session_id), &preceding)
                    && earlier[index]
                        .following
                        .as_ref()
                        .is_some_and(|m| m.input_id == reply.input_id)
                {
                    earlier[index].following = None;
                }
                sessions.entry(trace.session_id).or_insert(earlier.len());
                earlier.push(EarlierUtterance {
                    trace_id: trace.trace_id,
                    utterance: crate::context::message(memory)?,
                    preceding,
                    following,
                });
            }
        }
        earlier.reverse();
        Ok(earlier)
    }
}
