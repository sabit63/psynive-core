use crate::{Cancel, Error, InputId, Psynive, Result, SharedPersona};
use rusqlite::{Transaction, TransactionBehavior};
use std::collections::BTreeMap;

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
            WINDOW newer AS (ORDER BY s.completed_at DESC, s.turn_id DESC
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
    /// Keeps the partner's latest 20 complete pairs across sessions and all belief and value
    /// evidence. With learning enabled, also keeps all pending pairs and the latest
    /// 20 reviewed pairs. Returns the number newly selected and released by this call.
    ///
    /// # Errors
    /// Returns [Error::Leased] while learning holds the lease, [Error::UtteranceMissing]
    /// for a missing original, or an error on invalid partner, cancellation or store
    /// failure. A committed release resumes on the next operation or open.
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
        sdk.ensure_unleased()?;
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
        if released > 0 {
            sdk.finish_releases(cancel)?;
        }
        Ok(released)
    }
}

impl Psynive {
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
        self.ensure_unleased()?;
        // The host serializes operations per persona. Core::forget skips
        // absent IDs, including a whole batch deleted before a crash.
        for (partner, ids) in pending {
            let scope = self.scope(&partner)?.ok_or(Error::UnknownPartner)?;
            self.memory.forget(scope, &ids, cancel)?;
        }
        cancel.check()?;
        self.db.execute(
            "UPDATE shared_turn SET text_state = 'released' WHERE text_state = 'releasing'",
            [],
        )?;
        Ok(())
    }
}
