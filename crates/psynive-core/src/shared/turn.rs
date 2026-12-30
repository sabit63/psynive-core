use super::SharedPersona;
use crate::{
    Cancel, ContextBelief, EarlierSelection, Error, InputId, Psynive, Result, TurnContext,
    TurnContextInput, validate_ids,
};
use memnive_core::{ConversationId, SaveInput, SaveManyOutcome, ScopeId};
use rusqlite::{OptionalExtension, params};

/// Whether the host supplied persona context for the reply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextDelivery {
    /// The host confirms persona context was supplied when composing the reply.
    Supplied,
    /// Includes turns for which the host cannot confirm delivery.
    NotSupplied,
}

/// Host choices for [`SharedPersona::prepare_turn_context_with_selection`].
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
    /// Original body to save for this side of the exchange.
    pub text: &'a str,
    /// Nonnegative Unix time in milliseconds.
    pub occurred_at: i64,
    /// Optional retry key, distinct from the other side's key.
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

    pub(crate) fn save_input(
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
    pub(crate) fn last_supplied_turn(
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

    pub(crate) fn turn_precedes(&self, id: InputId, turn: i64, start: i64) -> Result<bool> {
        Ok(self
            .db
            .prepare_cached(
                "SELECT EXISTS (SELECT 1 FROM shared_turn
                 WHERE (utterance_id = ?1 OR reply_id = ?1) AND turn_id < ?2 AND completed_at < ?3)",
            )?
            .query_row(params![id, turn, start], |row| row.get(0))?)
    }

    /// The paired utterance and whether the reply belongs to the host.
    pub(crate) fn shared_reply(&self, id: InputId) -> Result<Option<(InputId, bool)>> {
        Ok(self
            .db
            .prepare_cached(
                "SELECT utterance_id, context_supplied = 0 FROM shared_turn WHERE reply_id = ?",
            )?
            .query_row([id], |row| Ok((row.get(0)?, row.get(1)?)))
            .optional()?)
    }
}
impl SharedPersona {
    /// Prepares reply material without originals from the host's current session.
    ///
    /// # Errors
    /// Fails for invalid identifiers, a missing seed, cancellation or a store error during
    /// recovery or retrieval.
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
    /// [`TurnContext::has_belief_candidates`] indicates whether to reserve space
    /// for revisable or learned beliefs.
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
    /// `persona.db` after the originals are forgotten.
    ///
    /// # Errors
    /// Missing or empty keys are invalid. Reusing either key outside its original
    /// pair for this partner returns a memory conflict. Retrying a pair with
    /// either input forgotten returns [`Error::Forgotten`].
    pub fn commit_turn(
        &self,
        partner: &str,
        session: &str,
        utterance: TurnMessage<'_>,
        reply: TurnMessage<'_>,
        delivery: ContextDelivery,
        cancel: &Cancel,
    ) -> Result<(InputId, InputId)> {
        self.commit_turn_with_directory(partner, session, utterance, reply, delivery, None, cancel)
    }

    /// Commits a turn with an optional opaque directory key for reply retrieval.
    ///
    /// The first commit fixes the key, including its absence. Forgetting either
    /// message or releasing the turn's text removes the key.
    ///
    /// # Errors
    /// The same validation, retry and storage errors as [`Self::commit_turn`] apply.
    #[expect(
        clippy::too_many_arguments,
        reason = "extend commit_turn with one optional key"
    )]
    pub fn commit_turn_with_directory(
        &self,
        partner: &str,
        session: &str,
        utterance: TurnMessage<'_>,
        reply: TurnMessage<'_>,
        delivery: ContextDelivery,
        directory_key: Option<[u8; 32]>,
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
            if let Some(key) = directory_key {
                tx.execute(
                    "INSERT INTO shared_turn_directory(utterance_id, directory_key) VALUES (?, ?)",
                    (utterance_id, key),
                )?;
            }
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
}
