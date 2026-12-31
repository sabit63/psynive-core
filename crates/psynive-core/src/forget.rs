use crate::{BeliefId, Cancel, Error, InputId, Psynive, Result, TraceId, history::ForgetCounts};
use memnive_core::ScopeId;
use rusqlite::{OptionalExtension, Transaction, TransactionBehavior, params};
use sha2::{Digest, Sha256};
use std::collections::HashSet;

/// Snapshot of the records affected by forgetting selected originals.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForgetPreview {
    /// The deletion plan for checked execution.
    pub check: ForgetCheck,
    /// Number of originals covered by the plan.
    pub inputs: usize,
    /// Experience traces to remove.
    pub traces: Vec<TraceId>,
    /// Beliefs to delete, including dependent statements.
    pub beliefs: Vec<BeliefId>,
    /// Number of affected evidence links across beliefs and values.
    pub links: usize,
}

/// Removal counts for a completed forgetting operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForgetReport {
    /// Experience traces deleted from the persona.
    pub traces: usize,
    /// Beliefs deleted directly or through dependencies.
    pub beliefs: usize,
    /// Evidence links removed.
    pub links: usize,
    /// Originals removed from the memory store.
    pub memories: usize,
}

struct Plan {
    scope: Option<ScopeId>,
    note_scope: Option<ScopeId>,
    traces: Vec<TraceId>,
    check: ForgetCheck,
}

/// The exact set of originals, traces, beliefs and evidence links selected for deletion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForgetCheck {
    inputs: Vec<InputId>,
    traces: Vec<TraceId>,
    beliefs: Vec<BeliefId>,
    belief_links: HashSet<(BeliefId, TraceId)>,
    note_inputs: Vec<InputId>,
    read_links: HashSet<(BeliefId, TraceId)>,
    value_links: HashSet<(String, i64)>,
}

impl ForgetCheck {
    /// Stable SHA-256 digest of the deletion plan, independent of selection and set order.
    ///
    /// Bind this digest and the persona and partner identities into the host's confirmation
    /// MAC. Recompute the preview, verify the MAC, then pass that preview's check to
    /// [`Psynive::forget_execute_checked`] to detect changes during confirmation.
    #[must_use]
    pub fn digest(&self) -> [u8; 32] {
        // A new plan field must also be considered for the confirmation digest.
        let Self {
            inputs,
            note_inputs,
            traces,
            beliefs,
            belief_links,
            read_links,
            value_links,
        } = self;
        let mut hash = Sha256::new();
        hash.update(b"psynive/forget-check/v1\0");
        // forget_plan sorts the four ID lists. Encode each field in a fixed order
        // with u64 counts, raw UUIDs and big-endian integers, independent of usize.
        for ids in [inputs, note_inputs] {
            hash.update((ids.len() as u64).to_be_bytes());
            for id in ids {
                hash.update(id.as_bytes());
            }
        }
        hash.update((traces.len() as u64).to_be_bytes());
        for id in traces {
            hash.update(id.0.to_be_bytes());
        }
        hash.update((beliefs.len() as u64).to_be_bytes());
        for id in beliefs {
            hash.update(id.0.to_be_bytes());
        }
        for links in [belief_links, read_links] {
            let mut pairs: Vec<_> = links.iter().map(|(b, t)| (b.0, t.0)).collect();
            pairs.sort_unstable();
            hash.update((pairs.len() as u64).to_be_bytes());
            for (belief, trace) in pairs {
                hash.update(belief.to_be_bytes());
                hash.update(trace.to_be_bytes());
            }
        }
        let mut values: Vec<_> = value_links.iter().collect();
        values.sort_unstable();
        hash.update((values.len() as u64).to_be_bytes());
        for (value, trace) in values {
            hash.update((value.len() as u64).to_be_bytes());
            hash.update(value.as_bytes());
            hash.update(trace.to_be_bytes());
        }
        hash.finalize().into()
    }
}

pub(crate) const UNCLEANED_INPUTS: &str =
    "SELECT input_id FROM forgotten_input WHERE memory_cleaned = 0";

const LINKS: &str = "trace_id IN (SELECT value FROM json_each(?1))
                     OR belief_id IN (SELECT value FROM json_each(?2))";

pub(crate) struct Removed {
    pub beliefs: usize,
    pub links: usize,
    pub sources: HashSet<BeliefId>,
}

const REPLACEMENTS: &str = "belief_id IN (SELECT value FROM json_each(?1))
                        OR replaces_id IN (SELECT value FROM json_each(?1))";

const EXCEPTIONS: &str = "belief_id IN (SELECT value FROM json_each(?1))
                      OR rule_id IN (SELECT value FROM json_each(?1))";

// All three deletion paths (forgetting, administrative deletion and expiry)
// invalidate only keys referencing removed beliefs. Backing counts, value
// units and partner IDs are not belief IDs, even if they look like one.
fn invalidate_truncations(tx: &Transaction<'_>, beliefs: &str) -> Result<()> {
    tx.execute(
        "WITH removed(id) AS (SELECT value FROM json_each(?1))
        DELETE FROM consolidation_truncation WHERE CASE kind
          WHEN 'merge' THEN
            EXISTS (SELECT 1 FROM json_each(material_key, '$[0]') WHERE json_extract(value, '$[0]') IN removed)
            OR EXISTS (SELECT 1 FROM json_each(material_key, '$[1]') WHERE value IN removed)
          WHEN 'exception' THEN
            json_extract(material_key, '$[0]') IN removed
            OR EXISTS (SELECT 1 FROM json_each(material_key, '$[2]') WHERE value IN removed)
          WHEN 'recognition' THEN
            CAST(substr(material_key, 1, instr(material_key, ':') - 1) AS INTEGER) IN removed
            OR CAST(substr(material_key, instr(material_key, ':') + 1) AS INTEGER) IN removed
        END",
        [beliefs],
    )?;
    Ok(())
}

pub(crate) fn delete_beliefs(
    tx: &Transaction<'_>,
    ids: &[BeliefId],
    traces: &str,
) -> Result<Removed> {
    let beliefs = serde_json::to_string(ids)?;
    let links = tx.execute(
        &format!("DELETE FROM belief_trace WHERE {LINKS}"),
        params![traces, beliefs],
    )?;
    tx.execute(
        &format!("DELETE FROM belief_replacement WHERE {REPLACEMENTS}"),
        [&beliefs],
    )?;
    let sources = tx
        .prepare(
            "DELETE FROM belief_source
             WHERE belief_id IN (SELECT value FROM json_each(?1))
                OR source_id IN (SELECT value FROM json_each(?1))
             RETURNING source_id",
        )?
        .query_map([&beliefs], |row| Ok(BeliefId(row.get(0)?)))?
        .collect::<rusqlite::Result<HashSet<_>>>()?;
    tx.execute(
        &format!("DELETE FROM belief_exception WHERE {EXCEPTIONS}"),
        [&beliefs],
    )?;
    tx.execute(
        "DELETE FROM belief_read
         WHERE belief_id IN (SELECT value FROM json_each(?1))
            OR read_id IN (SELECT value FROM json_each(?1))",
        [&beliefs],
    )?;
    tx.execute(
        "DELETE FROM belief_read_input WHERE belief_id IN (SELECT value FROM json_each(?))",
        [&beliefs],
    )?;
    if !ids.is_empty() {
        invalidate_truncations(tx, &beliefs)?;
    }
    let beliefs = tx.execute(
        "DELETE FROM belief WHERE belief_id IN (SELECT value FROM json_each(?))",
        [beliefs],
    )?;
    Ok(Removed {
        beliefs,
        links,
        sources,
    })
}

impl Psynive {
    pub(crate) fn deletion_counts(&self, ids: &[BeliefId]) -> Result<(usize, usize, usize)> {
        Ok(self.db.query_row(
            &format!("SELECT (SELECT count(*) FROM belief_trace WHERE belief_id IN (SELECT value FROM json_each(?1))),
                             (SELECT count(*) FROM belief_replacement WHERE {REPLACEMENTS}),
                             (SELECT count(*) FROM belief_exception WHERE {EXCEPTIONS})"),
            [serde_json::to_string(ids)?],
            |r| Ok((crate::read_usize(r,0)?, crate::read_usize(r,1)?, crate::read_usize(r,2)?)),
        )?)
    }

    pub(crate) fn beliefs_to_delete(
        &self,
        trace_ids: &str,
        roots: &[BeliefId],
    ) -> Result<Vec<BeliefId>> {
        Ok(self
            .db
            .prepare(
                "WITH RECURSIVE removed(id) AS (
                     SELECT value FROM json_each(?2) UNION
                     SELECT belief_id FROM belief_trace JOIN belief USING (belief_id)
                     WHERE origin = 1 AND is_seed = 0 AND trace_id IN (SELECT value FROM json_each(?1))
                     UNION
                     SELECT belief_id FROM belief_read JOIN removed ON read_id = removed.id
                 ) SELECT id FROM removed ORDER BY id",
            )?
            .query_map(params![trace_ids, serde_json::to_string(roots)?], |r| Ok(BeliefId(r.get(0)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub(crate) fn is_forgotten(&self, id: InputId) -> Result<bool> {
        Ok(self
            .db
            .prepare_cached("SELECT EXISTS(SELECT 1 FROM forgotten_input WHERE input_id = ?)")?
            .query_row([id], |r| r.get(0))?)
    }

    /// Previews the current impact without reserving the selected records.
    ///
    /// # Errors
    /// Fails for invalid selections, cancellation or an error reading originals or
    /// dependencies.
    pub fn forget_preview(
        &self,
        partner_id: &str,
        input_ids: &[InputId],
        cancel: &Cancel,
    ) -> Result<ForgetPreview> {
        let tx = self.db.unchecked_transaction()?;
        let plan = self.forget_plan(partner_id, input_ids, cancel)?;
        tx.commit()?;
        let check = plan.check;
        Ok(ForgetPreview {
            inputs: check.inputs.len(),
            traces: plan.traces,
            beliefs: check.beliefs.clone(),
            links: check.belief_links.len() + check.read_links.len() + check.value_links.len(),
            check,
        })
    }

    /// On failure retry with the same partner and IDs. The persona may already be committed.
    ///
    /// # Errors
    /// Fails for invalid selections, cancellation or a store error during deletion or cleanup.
    pub fn forget_execute(
        &self,
        partner_id: &str,
        input_ids: &[InputId],
        cancel: &Cancel,
    ) -> Result<ForgetReport> {
        self.execute_plan(partner_id, input_ids, None, cancel)
    }

    /// Forgets only when the current plan equals the previewed one.
    /// If memory cleanup fails after the persona commit, resume with
    /// [`Self::finish_forgetting`]. The original check may no longer match.
    ///
    /// # Errors
    /// Returns [`Error::ForgetChanged`] if the plan differs. Invalid inputs, cancellation and
    /// store failures also return errors. Cleanup can fail after the persona commit.
    pub fn forget_execute_checked(
        &self,
        partner_id: &str,
        input_ids: &[InputId],
        expected: &ForgetCheck,
        cancel: &Cancel,
    ) -> Result<ForgetReport> {
        self.execute_plan(partner_id, input_ids, Some(expected), cancel)
    }

    fn execute_plan(
        &self,
        partner_id: &str,
        input_ids: &[InputId],
        expected: Option<&ForgetCheck>,
        cancel: &Cancel,
    ) -> Result<ForgetReport> {
        let tx = Transaction::new_unchecked(&self.db, TransactionBehavior::Immediate)?;
        let Plan {
            scope,
            note_scope,
            check,
            ..
        } = self.forget_plan(partner_id, input_ids, cancel)?;
        if expected.is_some_and(|expected| expected != &check) {
            return Err(Error::ForgetChanged);
        }
        let ForgetCheck {
            inputs,
            note_inputs,
            traces,
            beliefs,
            read_links,
            value_links,
            ..
        } = check;
        if inputs.is_empty() {
            return Ok(ForgetReport {
                traces: 0,
                beliefs: 0,
                links: 0,
                memories: 0,
            });
        }
        let traces = serde_json::to_string(&traces)?;
        let mut links = 0;
        {
            let mut delete =
                tx.prepare("DELETE FROM value_trace WHERE value_id = ? AND trace_id = ?")?;
            for (value, trace) in value_links {
                links += delete.execute(params![value, trace])?;
            }
        }
        {
            let mut delete =
                tx.prepare("DELETE FROM belief_trace WHERE belief_id = ? AND trace_id = ?")?;
            for (belief, trace) in read_links {
                links += delete.execute(params![belief.0, trace.0])?;
            }
        }
        let removed = delete_beliefs(&tx, &beliefs, &traces)?;
        links += removed.links;
        let beliefs = removed.beliefs;
        let traces = tx.execute(
            "DELETE FROM experience_trace WHERE trace_id IN (SELECT value FROM json_each(?))",
            [traces],
        )?;
        if traces > 0 {
            self.clear_reflection_records(partner_id)?;
        }
        let mut added = 0;
        let mut forgot_conversation = false;
        for id in &inputs {
            if self.shared {
                tx.prepare_cached(
                    "DELETE FROM shared_turn_directory WHERE utterance_id = ?1
                     OR utterance_id = (SELECT utterance_id FROM shared_turn WHERE reply_id = ?1)",
                )?
                .execute([id])?;
            }
            tx.execute("DELETE FROM recorded_input WHERE input_id = ?", [id])?;
            let inserted = tx.execute(
                "INSERT INTO forgotten_input(input_id) VALUES (?) ON CONFLICT DO NOTHING",
                [id],
            )?;
            forgot_conversation |= inserted > 0 && note_inputs.binary_search(id).is_err();
            added += inserted;
        }
        // Persona replies can be in the rejected input without owning a trace.
        if traces == 0 && forgot_conversation {
            self.clear_input_rejection(partner_id)?;
        }
        if added + traces + beliefs + links > 0 {
            let version = self.advance_version()?;
            let counts = ForgetCounts {
                inputs: added as u64,
                traces: traces as u64,
                beliefs: beliefs as u64,
                links: links as u64,
            };
            tx.execute("INSERT INTO evolution_event(kind, state_version, partner_id, created_at, forget_json)
                        VALUES ('forget', ?, ?, CAST(round(unixepoch('subsec') * 1000) AS INTEGER), ?)",
                       params![version, partner_id, serde_json::to_string(&counts)?])?;
        }
        cancel.check()?;
        tx.commit()?;
        self.truncate_wal_after_delete();
        let mut cleaned = Vec::new();
        if let Some(scope) = scope {
            let utterances: Vec<_> = inputs
                .iter()
                .copied()
                .filter(|id| note_inputs.binary_search(id).is_err())
                .collect();
            if !utterances.is_empty() {
                cleaned.extend(self.memory.forget(scope, &utterances, cancel)?);
            }
        }
        if let Some(scope) = note_scope
            && !note_inputs.is_empty()
        {
            cleaned.extend(self.memory.forget(scope, &note_inputs, cancel)?);
        }
        let memories = cleaned.len();
        // Best-effort bookkeeping: both stores have already deleted the originals,
        // and any failure here is recovered on the next finish_forgetting call.
        let _ = self.mark_memory_cleaned(&cleaned);
        Ok(ForgetReport {
            traces,
            beliefs,
            links,
            memories,
        })
    }

    fn forget_plan(&self, partner: &str, ids: &[InputId], cancel: &Cancel) -> Result<Plan> {
        let scope = self.scope(partner)?;
        let note_scope = self.notes_scope(partner, false, cancel)?;
        if scope.is_none() && note_scope.is_none() {
            return Err(Error::UnknownPartner);
        }
        let mut seen = HashSet::new();
        let mut inputs: Vec<_> = ids.iter().copied().filter(|id| seen.insert(*id)).collect();
        let mut owner = self
            .db
            .prepare("SELECT partner_id FROM recorded_input WHERE input_id = ?")?;
        let mut trace = self
            .db
            .prepare("SELECT trace_id FROM experience_trace WHERE input_id = ?")?;
        let mut readers = self
            .db
            .prepare("SELECT belief_id FROM belief_read_input WHERE input_id = ?")?;
        let mut link_readers = self.db.prepare(
            "SELECT belief_id, trace_id FROM belief_trace_read_input WHERE input_id = ?",
        )?;
        let mut read_links = HashSet::new();
        let mut value_readers = self
            .db
            .prepare("SELECT value_id, trace_id FROM value_read_input WHERE input_id = ?")?;
        let mut value_links = HashSet::new();
        let mut roots = Vec::new();
        let mut traces = Vec::new();
        let mut note_inputs = Vec::new();
        for (i, &id) in inputs.iter().enumerate() {
            cancel.check()?;
            let recorded = owner
                .query_row([id], |r| r.get::<_, String>(0))
                .optional()?;
            if recorded.as_deref().is_some_and(|p| p != partner) {
                return Err(Error::UnknownInput);
            }
            let is_note = match note_scope {
                Some(scope) => self.memory.get(scope, id, cancel)?.is_some(),
                None => false,
            };
            if is_note {
                note_inputs.push(id);
            }
            let needs_original = recorded.is_none() && !is_note && !self.is_forgotten(id)?;
            // get also validates the scope, even when every ID has local provenance.
            let original = match scope {
                Some(scope) if i == 0 || needs_original => self.memory.get(scope, id, cancel)?,
                _ => None,
            };
            if needs_original && original.is_none() {
                return Err(Error::UnknownInput);
            }
            if let Some(id) = trace.query_row([id], |r| r.get(0)).optional()? {
                traces.push(TraceId(id));
            }
            for row in readers.query_map([id], |r| Ok(BeliefId(r.get(0)?)))? {
                roots.push(row?);
            }
            for row in
                link_readers.query_map([id], |r| Ok((BeliefId(r.get(0)?), TraceId(r.get(1)?))))?
            {
                read_links.insert(row?);
            }
            for row in value_readers.query_map([id], |r| Ok((r.get(0)?, r.get(1)?)))? {
                value_links.insert(row?);
            }
        }
        let trace_ids = serde_json::to_string(&traces)?;
        let beliefs = self.beliefs_to_delete(&trace_ids, &roots)?;
        // delete_beliefs already counts and removes links incident to either endpoint.
        if !read_links.is_empty() {
            let removed_beliefs: HashSet<_> = beliefs.iter().copied().collect();
            let removed_traces: HashSet<_> = traces.iter().copied().collect();
            read_links.retain(|(belief, trace)| {
                !removed_beliefs.contains(belief) && !removed_traces.contains(trace)
            });
        }
        let mut direct = self.db.prepare(
            "SELECT value_id, trace_id FROM value_trace WHERE trace_id IN (SELECT value FROM json_each(?))",
        )?;
        for row in direct.query_map([&trace_ids], |r| Ok((r.get(0)?, r.get(1)?)))? {
            value_links.insert(row?);
        }
        let belief_links = self
            .db
            .prepare(&format!(
                "SELECT belief_id, trace_id FROM belief_trace WHERE {LINKS}"
            ))?
            .query_map(params![trace_ids, serde_json::to_string(&beliefs)?], |r| {
                Ok((BeliefId(r.get(0)?), TraceId(r.get(1)?)))
            })?
            .collect::<rusqlite::Result<HashSet<_>>>()?;
        inputs.sort_unstable();
        note_inputs.sort_unstable();
        let mut sorted_traces = traces.clone();
        sorted_traces.sort_unstable_by_key(|id| id.0);
        Ok(Plan {
            scope,
            note_scope,
            traces,
            check: ForgetCheck {
                inputs,
                note_inputs,
                traces: sorted_traces,
                beliefs,
                belief_links,
                read_links,
                value_links,
            },
        })
    }

    /// Removes leftover forgotten originals from both partner scopes and returns the number removed.
    ///
    /// # Errors
    /// Fails for an invalid partner, cancellation or failure to remove or verify forgotten
    /// originals.
    pub fn finish_forgetting(&self, partner_id: &str, cancel: &Cancel) -> Result<usize> {
        crate::validate_id("partner_id", partner_id)?;
        let pending = self.uncleaned_inputs(cancel)?;
        if pending.is_empty() {
            return Ok(0);
        }
        let partner_scopes: Vec<_> = [
            self.scope(partner_id)?,
            self.notes_scope(partner_id, false, cancel)?,
        ]
        .into_iter()
        .flatten()
        .collect();
        let mut removed = Vec::new();
        for &scope in &partner_scopes {
            removed.extend(self.remove_forgotten(scope, &pending, cancel)?);
        }
        let removed_set: HashSet<_> = removed.iter().copied().collect();
        let mut cleaned = removed.clone();
        // Retire already-absent tombstones once verified absent
        // from all other scopes, while keeping other partners' uncleaned originals pending.
        let mut remaining: Vec<_> = pending
            .into_iter()
            .filter(|id| !removed_set.contains(id))
            .collect();
        if !remaining.is_empty() {
            for (_, scope) in self.local_scopes(cancel)? {
                if partner_scopes.contains(&scope) {
                    continue;
                }
                let mut still_absent = Vec::with_capacity(remaining.len());
                for id in remaining {
                    if self.memory.get(scope, id, cancel)?.is_none() {
                        still_absent.push(id);
                    }
                }
                remaining = still_absent;
                if remaining.is_empty() {
                    break;
                }
            }
            cleaned.extend(remaining);
        }
        self.mark_memory_cleaned(&cleaned)?;
        Ok(removed.len())
    }

    /// Removes leftover forgotten originals from every persona scope and returns the number removed.
    /// Input IDs are unique across scopes, so this also reaches partners known only by their notes.
    ///
    /// # Errors
    /// Fails on cancellation or failure to enumerate scopes, remove originals or record
    /// cleanup.
    pub fn finish_all_forgetting(&self, cancel: &Cancel) -> Result<usize> {
        let pending = self.uncleaned_inputs(cancel)?;
        if pending.is_empty() {
            return Ok(0);
        }
        let mut removed = 0;
        for (_, scope) in self.local_scopes(cancel)? {
            removed += self.remove_forgotten(scope, &pending, cancel)?.len();
        }
        // Include already absent originals, but leave any newer tombstones pending.
        self.mark_memory_cleaned(&pending)?;
        Ok(removed)
    }

    fn uncleaned_inputs(&self, cancel: &Cancel) -> Result<Vec<InputId>> {
        cancel.check()?;
        Ok(self
            .db
            .prepare_cached(UNCLEANED_INPUTS)?
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }

    fn remove_forgotten(
        &self,
        scope: ScopeId,
        pending: &[InputId],
        cancel: &Cancel,
    ) -> Result<Vec<InputId>> {
        let mut left = Vec::new();
        for &id in pending {
            if self.memory.get(scope, id, cancel)?.is_some() {
                left.push(id);
            }
        }
        if left.is_empty() {
            return Ok(left);
        }
        Ok(self.memory.forget(scope, &left, cancel)?)
    }

    fn mark_memory_cleaned(&self, inputs: &[InputId]) -> Result<()> {
        if inputs.is_empty() {
            return Ok(());
        }
        let tx = self.db.unchecked_transaction()?;
        {
            let mut update =
                tx.prepare("UPDATE forgotten_input SET memory_cleaned = 1 WHERE input_id = ?")?;
            for id in inputs {
                update.execute([id])?;
            }
        }
        tx.commit()?;
        Ok(())
    }
}

#[test]
fn forget_digest_v1_covers_all_fields_in_canonical_order() {
    let a = InputId::from_bytes([1; 16]);
    let b = InputId::from_bytes([2; 16]);
    let check = ForgetCheck {
        inputs: vec![a, b],
        note_inputs: vec![b],
        traces: vec![TraceId(3)],
        beliefs: vec![BeliefId(4)],
        belief_links: HashSet::from([(BeliefId(4), TraceId(5)), (BeliefId(4), TraceId(3))]),
        read_links: HashSet::from([(BeliefId(8), TraceId(9)), (BeliefId(6), TraceId(7))]),
        value_links: HashSet::from([("心".into(), 7), ("a".into(), 3)]),
    };
    assert_eq!(
        check.digest(),
        [
            0x60, 0x2c, 0x35, 0x11, 0xc2, 0xb1, 0xfe, 0xd3, 0x7f, 0x95, 0x9b, 0x74, 0x8a, 0xeb,
            0xbe, 0x42, 0x3f, 0xfd, 0xce, 0x86, 0x1d, 0x54, 0x7e, 0x15, 0xf8, 0xcb, 0x07, 0x1e,
            0x2f, 0x70, 0xc2, 0xab
        ]
    );
}
