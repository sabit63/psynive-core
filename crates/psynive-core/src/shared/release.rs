use crate::{
    BeliefId, Cancel, Error, InputId, Psynive, Result, SharedPersona, forget::delete_beliefs,
};
use rusqlite::{Transaction, TransactionBehavior};
use std::collections::BTreeMap;

const HYPOTHESIS_LIFETIME_MS: i64 = 90 * 24 * 60 * 60 * 1000;

// Count complete successors, not rows. A remaining reply ages out of the
// recent window even when its forgotten utterance no longer has a trace.
// A surviving utterance can also be pending, reviewed or linked as evidence.
const MARK: &str = "
    UPDATE shared_turn SET text_state = 'releasing'
    WHERE turn_id IN (
        SELECT turn_id FROM (
            SELECT s.turn_id, t.trace_id, t.reviewed_at,
                   count(*) FILTER (WHERE u.input_id IS NULL AND r.input_id IS NULL)
                       OVER newer AS complete,
                   count(*) FILTER (WHERE u.input_id IS NULL AND r.input_id IS NULL
                                      AND t.reviewed_at IS NOT NULL)
                       OVER newer AS reviewed
            FROM shared_turn s
            LEFT JOIN experience_trace t ON t.input_id = s.utterance_id
            LEFT JOIN forgotten_input u ON u.input_id = s.utterance_id
            LEFT JOIN forgotten_input r ON r.input_id = s.reply_id
            WHERE s.partner_id = ?1 AND s.text_state = 'present'
              AND (u.input_id IS NULL OR r.input_id IS NULL)
            WINDOW newer AS (ORDER BY s.turn_id DESC
                             ROWS BETWEEN UNBOUNDED PRECEDING AND 1 PRECEDING)
        ) AS older
        WHERE complete >= 20
          AND (NOT ?2 OR trace_id IS NULL OR (reviewed_at IS NOT NULL AND reviewed >= 20))
          AND NOT EXISTS (SELECT 1 FROM belief_trace WHERE trace_id = older.trace_id)
          AND NOT EXISTS (SELECT 1 FROM value_trace WHERE trace_id = older.trace_id)
    )
    RETURNING utterance_id, reply_id";

impl SharedPersona {
    /// Releases surviving originals of older turns, retaining their provenance for forgetting.
    ///
    /// First drops unestablished partner beliefs after 90 days of reviewed
    /// conversation without support, except sources and beliefs read by rules.
    /// Keeps the partner's latest 20 complete pairs across sessions and all belief and value
    /// evidence. With learning enabled, also keeps all pending pairs and the latest
    /// 20 reviewed pairs. Both limits use save order because device clocks can differ.
    /// Returns the number newly selected and released by this call.
    ///
    /// # Errors
    /// Returns [`Error::Leased`] while learning holds the lease, [`Error::UtteranceMissing`]
    /// for a missing original, or an error on invalid partner, cancellation or store
    /// failure. Opening the persona or reading originals resumes a committed
    /// release. Reads that skip recovery include [`Self::consolidation_status`],
    /// [`Self::llm_usage`], [`Self::llm_usage_by_interval`] and all `inspect_*`
    /// methods ([`Self::inspect_access`], [`Self::inspect_seed`], [`Self::inspect_scope_bindings`],
    /// [`Self::inspect_llm_usage`] and [`Self::inspect_llm_usage_by_interval`]).
    pub fn release_turn_text(
        &self,
        partner: &str,
        learning_enabled: bool,
        cancel: &Cancel,
    ) -> Result<usize> {
        Psynive::validate_partner_id(partner)?;
        let sdk = self.ready(cancel)?;
        sdk.finish_all_forgetting(cancel)?;
        let tx = Transaction::new_unchecked(&sdk.db, TransactionBehavior::Immediate)?;
        cancel.check()?;
        sdk.ensure_unleased()?;
        let expired = sdk.expired_hypotheses(partner, cancel)?;
        if !expired.is_empty() {
            // Expiry also invalidates truncation keys, but never reopens merged sources.
            delete_beliefs(&tx, &expired, "[]")?;
            sdk.advance_version()?;
        }
        let scope = sdk.scope(partner)?;
        let mut released = 0;
        {
            let mut mark = tx.prepare_cached(MARK)?;
            let mut rows = mark.query((partner, learning_enabled))?;
            while let Some(row) = rows.next()? {
                let scope = scope.ok_or(Error::UnknownPartner)?;
                // Check one body at a time before the intent commits. Only
                // recorded forgetting can explain an already absent original.
                for id in [row.get(0)?, row.get(1)?] {
                    if sdk.memory.get(scope, id, cancel)?.is_none() && !sdk.is_forgotten(id)? {
                        return Err(Error::UtteranceMissing);
                    }
                }
                released += 1;
            }
        }
        cancel.check()?;
        tx.commit()?;
        if !expired.is_empty() {
            sdk.truncate_wal_after_delete();
        }
        if released > 0 {
            sdk.finish_releases(cancel)?;
        }
        Ok(released)
    }
}

impl Psynive {
    fn expired_hypotheses(&self, partner: &str, cancel: &Cancel) -> Result<Vec<BeliefId>> {
        // Released traces still count. Neither wall time nor pending turns age a belief.
        let latest: Option<i64> = self.db.query_row(
            "SELECT max(occurred_at) FROM experience_trace
             WHERE partner_id = ? AND reviewed_at IS NOT NULL",
            [partner],
            |row| row.get(0),
        )?;
        let Some(cutoff) = latest.and_then(|at| at.checked_sub(HYPOTHESIS_LIFETIME_MS)) else {
            return Ok(Vec::new());
        };
        // Keep the path from each original through a read belief to its rule
        // so a later forget can still reach the rule.
        let mut stmt = self.db.prepare_cached(
            "SELECT b.belief_id, b.closed IS NOT NULL FROM belief b
             WHERE b.partner_id = ?1 AND b.is_seed = 0
               AND NOT EXISTS (SELECT 1 FROM belief_source WHERE source_id = b.belief_id)
               AND NOT EXISTS (SELECT 1 FROM belief_read WHERE read_id = b.belief_id)
               AND (SELECT max(t.occurred_at) FROM belief_trace l
                    JOIN experience_trace t USING (trace_id)
                    WHERE l.belief_id = b.belief_id AND l.stance = 'support') <= ?2",
        )?;
        let mut rows = stmt.query((partner, cutoff))?;
        let mut expired = Vec::new();
        while let Some(row) = rows.next()? {
            cancel.check()?;
            let id = BeliefId(row.get(0)?);
            if row.get::<_, bool>(1)? || !self.partner_belief_established(id)? {
                expired.push(id);
            }
        }
        Ok(expired)
    }

    // Text readers use this relation. Provenance, history and forgetting
    // always use the full trace table, including released turns.
    pub(crate) fn text_traces(&self) -> &'static str {
        if self.shared {
            "shared_text_trace"
        } else {
            "experience_trace"
        }
    }

    pub(crate) fn finish_releases(&self, cancel: &Cancel) -> Result<()> {
        if !self.shared {
            return Ok(());
        }
        cancel.check()?;
        let mut pending = BTreeMap::<String, Vec<InputId>>::new();
        {
            let mut stmt = self.db.prepare_cached(
                "SELECT partner_id, utterance_id, reply_id FROM shared_turn
                 WHERE text_state = 'releasing'",
            )?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                cancel.check()?;
                let ids = pending.entry(row.get(0)?).or_default();
                ids.push(row.get(1)?);
                ids.push(row.get(2)?);
            }
        }
        if pending.is_empty() {
            return Ok(());
        }
        self.finish_all_forgetting(cancel)?;
        cancel.check()?;
        self.ensure_unleased()?;
        // The host serializes operations per persona. Core::forget skips
        // absent IDs, including a whole batch deleted before a crash.
        for (partner, ids) in pending {
            let scope = self.scope(&partner)?.ok_or(Error::UnknownPartner)?;
            self.memory.forget(scope, &ids, cancel)?;
        }
        cancel.check()?;
        let tx = Transaction::new_unchecked(&self.db, TransactionBehavior::Immediate)?;
        tx.execute(
            "DELETE FROM shared_turn_directory WHERE utterance_id IN
             (SELECT utterance_id FROM shared_turn WHERE text_state = 'releasing')",
            [],
        )?;
        tx.execute(
            "UPDATE shared_turn SET text_state = 'released' WHERE text_state = 'releasing'",
            [],
        )?;
        tx.commit()?;
        Ok(())
    }
}
