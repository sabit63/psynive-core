use crate::{
    AdminEvent, Belief, BeliefId, BeliefTrace, Cancel, ConsolidationEvent, Error, EvolutionEvent,
    InputId, MemoryItem, MemorySource, Psynive, Result, SharedPersona, Stance, TraceId, ValueState,
};
use memnive_core::ScopeId;
use rusqlite::params;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

const PAGE_SIZE: usize = 20;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HistoryEvent {
    Evolution(EvolutionEvent),
    Consolidation(ConsolidationEvent),
    Admin(AdminEvent),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HistoryPage {
    pub events: Vec<HistoryEvent>,
    /// Pass back as the exclusive upper bound for the next page.
    pub next_before_version: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BeliefEvidenceItem {
    /// Each link names the belief it belongs to (the requested belief or an open source).
    pub links: Vec<(BeliefId, BeliefTrace)>,
    pub session_id: String,
    pub utterance: MemoryItem,
    pub reply: Option<MemoryItem>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConversationTurn {
    pub utterance: MemoryItem,
    pub reply: MemoryItem,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConversationSession {
    pub session_id: String,
    pub turns: Vec<ConversationTurn>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConversationPage {
    pub sessions: Vec<ConversationSession>,
    /// Opaque continuation for the same persona and partner.
    pub next_cursor: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct ConversationCursor {
    scope: String,
    max_turn_id: i64,
    completed_at: i64,
    turn_id: i64,
}

impl SharedPersona {
    /// See [Psynive::list_beliefs]. Includes global, seed and archived beliefs.
    pub fn list_beliefs(&self, partner: &str) -> Result<Vec<Belief>> {
        self.ready(&Cancel::new())?.list_beliefs(partner)
    }

    /// See [Psynive::list_values]. Includes both seed and current levels.
    pub fn list_values(&self) -> Result<Vec<ValueState>> {
        self.ready(&Cancel::new())?.list_values()
    }

    /// The partner's proposals and forgetting, plus persona-wide consolidation
    /// and admin events. Returns at most 20 events in descending state version.
    pub fn list_history(&self, partner: &str, before_version: Option<u64>) -> Result<HistoryPage> {
        Psynive::validate_partner_id(partner)?;
        let sdk = self.ready(&Cancel::new())?;
        let upper = before_version.map_or(i64::MAX, |v| {
            i64::try_from(v.saturating_sub(1)).unwrap_or(i64::MAX)
        });
        let mut stmt = sdk.db.prepare_cached(
            "SELECT state_version, created_at, 'evolution' AS source, proposal_id, partner_id,
                    reviewed_json, changes_json, forget_json, NULL AS change_json
             FROM evolution_event WHERE state_version <= ?1 AND partner_id = ?2
             UNION ALL
             SELECT state_version, created_at, 'consolidation', NULL, NULL, NULL, changes_json, NULL, NULL
             FROM consolidation_event WHERE state_version <= ?1
             UNION ALL
             SELECT state_version, created_at, 'admin', NULL, NULL, NULL, NULL, NULL, change_json
             FROM admin_event WHERE state_version <= ?1
             ORDER BY state_version DESC LIMIT ?3",
        )?;
        let mut rows = stmt.query(params![upper, partner, PAGE_SIZE as i64 + 1])?;
        let mut page = HistoryPage::default();
        while let Some(row) = rows.next()? {
            let event = match row.get::<_, String>("source")?.as_str() {
                "evolution" => HistoryEvent::Evolution(EvolutionEvent::from_row(row)?),
                "consolidation" => HistoryEvent::Consolidation(ConsolidationEvent::from_row(row)?),
                "admin" => HistoryEvent::Admin(AdminEvent::from_row(row)?),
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

    /// Evidence in utterance time order, including open sources of consolidated rules.
    /// Returns each readable utterance once, only for this partner, with its reply if available.
    pub fn list_belief_evidence(
        &self,
        partner: &str,
        belief_id: BeliefId,
        cancel: &Cancel,
    ) -> Result<Vec<BeliefEvidenceItem>> {
        Psynive::validate_partner_id(partner)?;
        let sdk = self.ready(cancel)?;
        let Some(scope) = sdk.scope(partner)? else {
            return Ok(Vec::new());
        };
        // Start from the ledgers, as in ContextBelief::said, not the partner's full history.
        let mut stmt = sdk.db.prepare_cached(
            "WITH ledgers AS (
                 SELECT belief_id FROM belief
                 WHERE belief_id = ?1 AND (partner_id IS NULL OR partner_id = ?2)
                 UNION ALL
                 SELECT src.belief_id FROM belief_source bs
                 JOIN belief src ON src.belief_id = bs.source_id
                 WHERE bs.belief_id = ?1 AND src.partner_id = ?2 AND src.closed IS NULL
             )
             SELECT t.session_id, s.utterance_id, s.reply_id, l.belief_id,
                    l.trace_id, l.stance = 'support', l.origin
             FROM ledgers b CROSS JOIN belief_trace l USING (belief_id)
             CROSS JOIN experience_trace t USING (trace_id)
             CROSS JOIN shared_turn s ON s.utterance_id = t.input_id
             WHERE t.partner_id = ?2 AND s.partner_id = ?2 AND s.text_state = 'present'
             ORDER BY t.occurred_at, t.trace_id, l.belief_id",
        )?;
        let links = stmt
            .query_map((belief_id.0, partner), |row| {
                let link = BeliefTrace {
                    trace_id: TraceId(row.get(4)?),
                    stance: if row.get(5)? {
                        Stance::Support
                    } else {
                        Stance::Counter
                    },
                    origin: row.get(6)?,
                };
                Ok((TurnIds::read(row)?, (BeliefId(row.get(3)?), link)))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let groups = || links.chunk_by(|a, b| a.0.utterance == b.0.utterance);
        let mut texts =
            sdk.turn_texts(partner, scope, groups().map(|group| &group[0].0), cancel)?;
        Ok(groups()
            .filter_map(|group| {
                let turn = &group[0].0;
                Some(BeliefEvidenceItem {
                    links: group.iter().map(|(_, link)| *link).collect(),
                    session_id: turn.session_id.clone(),
                    utterance: texts.remove(&turn.utterance)?,
                    reply: texts.remove(&turn.reply),
                })
            })
            .collect())
    }

    /// Up to 20 complete pairs, newest reply time first, then newest save.
    /// Sessions are grouped within the page in order of their first appearance.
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
            let position: ConversationCursor =
                serde_json::from_str(cursor).map_err(|_| Error::Invalid("cursor"))?;
            if position.scope != scope.to_string() {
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
            "SELECT t.session_id, s.utterance_id, s.reply_id, s.completed_at, s.turn_id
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
            |row| Ok((TurnIds::read(row)?, row.get(3)?, row.get(4)?)),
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
                let pair = ConversationTurn { utterance, reply };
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

struct TurnIds {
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
