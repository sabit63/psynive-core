use crate::{
    AdminEvent, Belief, BeliefId, BeliefTrace, Cancel, ConsolidationEvent, ContextDelivery, Error,
    EvolutionEvent, InputId, LearningDirectionEvent, MemoryItem, MemorySource, MemoryTargets,
    Psynive, Result, SharedPersona, Stance, TraceId, ValueState,
};
use memnive_core::ScopeId;
use rusqlite::params;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

const PAGE_SIZE: usize = 20;

// Start with the requested ledgers even when a partner has a long history.
// Limit distinct utterances before expanding all their links.
pub(crate) const BELIEF_EVIDENCE: &str = "
    WITH ledgers AS (
        SELECT belief_id FROM belief
        WHERE belief_id = ?1 AND (partner_id IS NULL OR partner_id = ?2)
        UNION ALL
        SELECT src.belief_id FROM belief_source bs
        CROSS JOIN belief src ON src.belief_id = bs.source_id
        WHERE bs.belief_id = ?1 AND src.partner_id = ?2 AND src.closed IS NULL
    ), turns AS (
        SELECT DISTINCT t.session_id, s.utterance_id, s.reply_id, s.context_supplied,
                        t.occurred_at, t.trace_id
        FROM ledgers b
        CROSS JOIN belief_trace l ON l.belief_id = b.belief_id
        CROSS JOIN experience_trace t ON t.trace_id = l.trace_id
        CROSS JOIN shared_turn s ON s.utterance_id = t.input_id
        WHERE t.partner_id = ?2 AND s.partner_id = ?2 AND s.text_state = 'present'
          AND (t.occurred_at, t.trace_id) > (?3, ?4)
          AND NOT EXISTS (SELECT 1 FROM forgotten_input WHERE input_id = t.input_id)
        ORDER BY t.occurred_at, t.trace_id LIMIT ?5
    )
    SELECT t.session_id, t.utterance_id, t.reply_id, t.context_supplied,
           t.occurred_at, t.trace_id, l.belief_id, l.stance = 'support', l.origin
    FROM turns t CROSS JOIN ledgers b
    CROSS JOIN belief_trace l ON l.belief_id = b.belief_id AND l.trace_id = t.trace_id
    ORDER BY t.occurred_at, t.trace_id, l.belief_id";

/// One entry in a partner's combined history.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum HistoryEvent {
    /// Review or forgetting affecting this partner.
    Evolution(EvolutionEvent),
    /// Persona-wide merge or exception decision.
    Consolidation(ConsolidationEvent),
    /// Persona-wide host correction.
    Admin(AdminEvent),
    /// Persona-wide direction change without the statement.
    LearningDirection(LearningDirectionEvent),
}

/// Up to twenty changes before a version boundary.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HistoryPage {
    /// Events ordered by descending state version.
    pub events: Vec<HistoryEvent>,
    /// Pass back as the exclusive upper bound for the next page.
    pub next_before_version: Option<u64>,
}

/// One readable supporting or opposing utterance with its links.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BeliefEvidenceItem {
    /// Each link names the belief it belongs to (the requested belief or an open source).
    pub links: Vec<(BeliefId, BeliefTrace)>,
    /// Session containing the utterance.
    pub session_id: String,
    /// Whether the host supplied persona context for this turn.
    pub context_delivery: ContextDelivery,
    /// Original partner message linked as evidence.
    pub utterance: MemoryItem,
    /// Paired reply if still readable.
    pub reply: Option<MemoryItem>,
}

/// A saved pair whose two originals are still readable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConversationTurn {
    /// Whether the host supplied persona context for this reply.
    pub context_delivery: ContextDelivery,
    /// Original partner message.
    pub utterance: MemoryItem,
    /// Response saved with that message.
    pub reply: MemoryItem,
}

/// Turns from one session within the current page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConversationSession {
    /// Session identifier within this partner's conversations.
    pub session_id: String,
    /// Complete pairs included on this page.
    pub turns: Vec<ConversationTurn>,
}

/// Up to twenty complete turns grouped by session.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConversationPage {
    /// Sessions in order of first appearance on the page.
    pub sessions: Vec<ConversationSession>,
    /// Opaque continuation for the same persona and partner.
    pub next_cursor: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ConversationCursor {
    scope: String,
    max_turn_id: i64,
    completed_at: i64,
    turn_id: i64,
}

/// One page of readable evidence for a partner and belief.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BeliefEvidencePage {
    /// Distinct utterances with their associated evidence links.
    pub items: Vec<BeliefEvidenceItem>,
    /// Opaque continuation for the same persona, partner and belief.
    pub next_cursor: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct EvidenceCursor {
    scope: String,
    belief_id: i64,
    occurred_at: i64,
    trace_id: i64,
}

fn decode_cursor<T: serde::de::DeserializeOwned>(cursor: &str) -> Result<T> {
    if cursor.len() > crate::memories::MAX_CURSOR_BYTES {
        return Err(Error::Invalid("cursor"));
    }
    serde_json::from_str::<crate::json::Object<T>>(cursor)
        .map(|object| object.0)
        .map_err(|_| Error::Invalid("cursor"))
}

impl SharedPersona {
    /// See [`Psynive::list_beliefs`]. Includes global, seed and archived beliefs.
    ///
    /// # Errors
    /// Fails for an invalid partner ID or an error recovering releases or reading evidence.
    pub fn list_beliefs(&self, partner: &str) -> Result<Vec<Belief>> {
        self.ready(&Cancel::new())?.list_beliefs(partner)
    }

    /// See [`Psynive::list_values`]. Includes both seed and current levels.
    ///
    /// # Errors
    /// Fails if recovery fails or the seed or evidence cannot be read.
    pub fn list_values(&self) -> Result<Vec<ValueState>> {
        self.ready(&Cancel::new())?.list_values()
    }

    /// The partner's proposals and forgetting, plus persona-wide consolidation,
    /// admin and direction events. Returns at most 20 events in descending state version.
    ///
    /// # Errors
    /// Fails for an invalid partner ID or an error recovering releases or decoding stored
    /// events.
    pub fn list_history(&self, partner: &str, before_version: Option<u64>) -> Result<HistoryPage> {
        Psynive::validate_partner_id(partner)?;
        let sdk = self.ready(&Cancel::new())?;
        let upper = before_version.map_or(i64::MAX, |v| {
            i64::try_from(v.saturating_sub(1)).unwrap_or(i64::MAX)
        });
        let mut stmt = sdk.db.prepare_cached(
            "SELECT state_version, created_at, 'evolution' AS source, proposal_id, partner_id,
                    reviewed_json, changes_json, forget_json, NULL AS change_json,
                    NULL AS action, NULL AS revision
             FROM evolution_event WHERE state_version <= ?1 AND partner_id = ?2
             UNION ALL
             SELECT state_version, created_at, 'consolidation', NULL, NULL, NULL, changes_json, NULL, NULL, NULL, NULL
             FROM consolidation_event WHERE state_version <= ?1
             UNION ALL
             SELECT state_version, created_at, 'admin', NULL, NULL, NULL, NULL, NULL, change_json, NULL, NULL
             FROM admin_event WHERE state_version <= ?1
             UNION ALL
             SELECT state_version, created_at, 'direction', NULL, NULL, NULL, NULL, NULL, NULL, action, revision
             FROM learning_direction_event WHERE state_version <= ?1
             ORDER BY state_version DESC LIMIT ?3",
        )?;
        let mut rows = stmt.query(params![upper, partner, PAGE_SIZE as i64 + 1])?;
        let mut page = HistoryPage::default();
        while let Some(row) = rows.next()? {
            let event = match row.get::<_, String>("source")?.as_str() {
                "evolution" => HistoryEvent::Evolution(EvolutionEvent::from_row(row)?),
                "consolidation" => HistoryEvent::Consolidation(ConsolidationEvent::from_row(row)?),
                "admin" => HistoryEvent::Admin(AdminEvent::from_row(row)?),
                "direction" => {
                    HistoryEvent::LearningDirection(LearningDirectionEvent::from_row(row)?)
                }
                _ => return Err(Error::Invalid("source")),
            };
            page.events.push(event);
            if page.events.len() == PAGE_SIZE {
                let last = crate::history::version(row.get("state_version")?)?;
                if rows.next()?.is_some() {
                    page.next_before_version = Some(last);
                }
                break;
            }
        }
        Ok(page)
    }

    /// Reads one visible conversation message, note or background by its original ID.
    ///
    /// # Errors
    /// Fails for an invalid partner, cancellation or a store error. An invisible or absent
    /// original yields `None`.
    pub fn get_memory(
        &self,
        partner: &str,
        input_id: InputId,
        cancel: &Cancel,
    ) -> Result<Option<MemoryItem>> {
        let sdk = self.ready(cancel)?;
        let scopes = sdk.read_scopes(partner, MemoryTargets::default(), cancel)?;
        for scope in scopes.ids() {
            if let Some(item) = sdk.read_item(partner, &scopes, scope, input_id, cancel)? {
                return Ok(Some(item));
            }
        }
        Ok(None)
    }

    /// Up to 20 utterances in time and trace order, including open sources of consolidated rules.
    /// Returns each readable utterance once, only for this partner, with its reply if available.
    ///
    /// # Errors
    /// Fails for an invalid partner or cursor, cancellation or a store error during recovery or
    /// retrieval.
    pub fn list_belief_evidence(
        &self,
        partner: &str,
        belief_id: BeliefId,
        cursor: Option<&str>,
        cancel: &Cancel,
    ) -> Result<BeliefEvidencePage> {
        Psynive::validate_partner_id(partner)?;
        let sdk = self.ready(cancel)?;
        let Some(scope) = sdk.scope(partner)? else {
            return if cursor.is_some() {
                Err(Error::Invalid("cursor"))
            } else {
                Ok(BeliefEvidencePage::default())
            };
        };
        let mut position = if let Some(cursor) = cursor {
            let position: EvidenceCursor = decode_cursor(cursor)?;
            if position.scope != scope.to_string()
                || position.belief_id != belief_id.0
                || position.belief_id <= 0
                || position.trace_id <= 0
            {
                return Err(Error::Invalid("cursor"));
            }
            position
        } else {
            EvidenceCursor {
                scope: scope.to_string(),
                belief_id: belief_id.0,
                occurred_at: i64::MIN,
                trace_id: 0,
            }
        };
        let mut stmt = sdk.db.prepare_cached(BELIEF_EVIDENCE)?;
        let mut page = BeliefEvidencePage::default();
        loop {
            let mut rows = stmt.query(params![
                belief_id.0,
                partner,
                position.occurred_at,
                position.trace_id,
                PAGE_SIZE as i64 + 1
            ])?;
            let mut batch = Vec::<EvidenceTurn>::new();
            let mut more = false;
            while let Some(row) = rows.next()? {
                let trace_id = row.get(5)?;
                if batch.last().is_none_or(|last| last.trace_id != trace_id) {
                    if batch.len() == PAGE_SIZE {
                        more = true;
                        break;
                    }
                    batch.push(EvidenceTurn {
                        occurred_at: row.get(4)?,
                        trace_id,
                        turn: TurnIds::read(row)?,
                        links: Vec::new(),
                    });
                }
                let link = BeliefTrace {
                    trace_id: TraceId(trace_id),
                    stance: if row.get(7)? {
                        Stance::Support
                    } else {
                        Stance::Counter
                    },
                    origin: row.get(8)?,
                };
                batch
                    .last_mut()
                    .ok_or(Error::Invalid("evidence"))?
                    .links
                    .push((BeliefId(row.get(6)?), link));
            }
            let mut texts =
                sdk.turn_texts(partner, scope, batch.iter().map(|item| &item.turn), cancel)?;
            // A refill may contain more visible turns than fit. Advance only as consumed.
            for item in batch {
                if page.items.len() == PAGE_SIZE {
                    more = true;
                    break;
                }
                position.occurred_at = item.occurred_at;
                position.trace_id = item.trace_id;
                let turn = item.turn;
                if let Some(utterance) = texts.remove(&turn.utterance) {
                    page.items.push(BeliefEvidenceItem {
                        links: item.links,
                        session_id: turn.session_id,
                        context_delivery: turn.context_delivery,
                        utterance,
                        reply: texts.remove(&turn.reply),
                    });
                }
            }
            if !more {
                return Ok(page);
            }
            if page.items.len() == PAGE_SIZE {
                page.next_cursor = Some(serde_json::to_string(&position)?);
                return Ok(page);
            }
        }
    }

    /// Up to 20 complete pairs, newest reply time first, then newest save.
    /// Sessions are grouped within the page in order of their first appearance.
    ///
    /// # Errors
    /// Fails for an invalid partner or cursor, cancellation or a store error during recovery or
    /// retrieval.
    pub fn list_conversations(
        &self,
        partner: &str,
        cursor: Option<&str>,
        cancel: &Cancel,
    ) -> Result<ConversationPage> {
        Psynive::validate_partner_id(partner)?;
        let sdk = self.ready(cancel)?;
        let Some(scope) = sdk.scope(partner)? else {
            return if cursor.is_some() {
                Err(Error::Invalid("cursor"))
            } else {
                Ok(ConversationPage::default())
            };
        };
        let position = if let Some(cursor) = cursor {
            let position: ConversationCursor = decode_cursor(cursor)?;
            if position.scope != scope.to_string()
                || position.turn_id <= 0
                || position.turn_id > position.max_turn_id
            {
                return Err(Error::Invalid("cursor"));
            }
            position
        } else {
            // A later save with an earlier device timestamp must not enter this traversal.
            ConversationCursor {
                scope: scope.to_string(),
                max_turn_id: sdk.db.query_row(
                    "SELECT coalesce(max(turn_id), 0) FROM shared_turn WHERE partner_id = ? AND text_state = 'present'",
                    [partner], |row| row.get(0),
                )?,
                completed_at: i64::MAX,
                turn_id: i64::MAX,
            }
        };
        let mut stmt = sdk.db.prepare_cached(
            "SELECT t.session_id, s.utterance_id, s.reply_id, s.context_supplied, s.completed_at, s.turn_id
             FROM shared_turn s JOIN experience_trace t ON t.input_id = s.utterance_id
             WHERE s.partner_id = ?1 AND t.partner_id = ?1 AND s.text_state = 'present'
               AND s.turn_id <= ?2 AND (s.completed_at, s.turn_id) <= (?3, ?4)
             ORDER BY s.completed_at DESC, s.turn_id DESC",
        )?;
        let mut rows = stmt.query_map(
            params![
                partner,
                position.max_turn_id,
                position.completed_at,
                position.turn_id
            ],
            |row| Ok((TurnIds::read(row)?, row.get(4)?, row.get(5)?)),
        )?;
        let mut page = ConversationPage::default();
        let mut count = 0;
        // Read ahead to the next *visible* pair. Skipped rows do not consume a page slot.
        loop {
            let batch = rows
                .by_ref()
                .take(PAGE_SIZE + 1)
                .collect::<rusqlite::Result<Vec<_>>>()?;
            if batch.is_empty() {
                return Ok(page);
            }
            let mut texts =
                sdk.turn_texts(partner, scope, batch.iter().map(|(t, ..)| t), cancel)?;
            for (turn, completed_at, turn_id) in batch {
                let (Some(utterance), Some(reply)) =
                    (texts.remove(&turn.utterance), texts.remove(&turn.reply))
                else {
                    continue;
                };
                if count == PAGE_SIZE {
                    page.next_cursor = Some(serde_json::to_string(&ConversationCursor {
                        completed_at,
                        turn_id,
                        ..position
                    })?);
                    return Ok(page);
                }
                let pair = ConversationTurn {
                    utterance,
                    reply,
                    context_delivery: turn.context_delivery,
                };
                if let Some(session) = page
                    .sessions
                    .iter_mut()
                    .find(|s| s.session_id == turn.session_id)
                {
                    session.turns.push(pair);
                } else {
                    page.sessions.push(ConversationSession {
                        session_id: turn.session_id,
                        turns: vec![pair],
                    });
                }
                count += 1;
            }
        }
    }
}

struct EvidenceTurn {
    occurred_at: i64,
    trace_id: i64,
    turn: TurnIds,
    links: Vec<(BeliefId, BeliefTrace)>,
}

struct TurnIds {
    context_delivery: ContextDelivery,
    session_id: String,
    utterance: InputId,
    reply: InputId,
}

impl TurnIds {
    fn read(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            session_id: row.get(0)?,
            utterance: row.get(1)?,
            reply: row.get(2)?,
            context_delivery: if row.get(3)? {
                ContextDelivery::Supplied
            } else {
                ContextDelivery::NotSupplied
            },
        })
    }
}

impl Psynive {
    fn turn_texts<'a>(
        &self,
        partner: &str,
        scope: ScopeId,
        turns: impl Iterator<Item = &'a TurnIds>,
        cancel: &Cancel,
    ) -> Result<HashMap<InputId, MemoryItem>> {
        let pairs: Vec<_> = turns.map(|t| [t.utterance, t.reply]).collect();
        let mut sources = self.conversation_sources(partner, pairs.as_flattened())?;
        let mut hits = Vec::new();
        for [utterance, reply] in pairs {
            cancel.check()?;
            if sources.get(utterance)? == Some(MemorySource::Utterance) {
                hits.push((scope, utterance, MemorySource::Utterance));
                if sources.get(reply)? == Some(MemorySource::Reply) {
                    hits.push((scope, reply, MemorySource::Reply));
                }
            }
        }
        Ok(self
            .read_hits(hits, cancel)?
            .into_iter()
            .map(|(memory, source)| (memory.attributes.input_id, MemoryItem::new(memory, source)))
            .collect())
    }
}
