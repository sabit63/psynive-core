use super::{
    ConsolidationChange, ConsolidationResult, Pool, Recognition, SharedSupport, statements,
};
use crate::json::{Object, proposal_json};
use crate::{BeliefId, Psynive, Result, markdown};
use rusqlite::Transaction;
use serde::Deserialize;
use std::collections::HashSet;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RecognitionReply {
    narrower_conditions: bool,
    different_outcome: bool,
}

impl Recognition {
    pub(super) fn markdown(&self) -> String {
        let mut out = String::from(markdown::TITLE);
        statements(&mut out, "## rule", [self.rule.statement.as_str()]);
        statements(&mut out, "## existing", [self.existing.statement.as_str()]);
        out
    }
}

impl Psynive {
    pub(super) fn unanswered_recognition(
        &self,
        pool: &Pool,
        shared: &SharedSupport,
    ) -> Result<Option<Recognition>> {
        let Some(newest) = pool.recognition_ledgers.values().map(|id| id.0).max() else {
            return Ok(None);
        };
        let older: Vec<_> = shared.keys().filter(|id| id.0 < newest).collect();
        if older.is_empty() {
            return Ok(None);
        }
        let answered = self
            .db
            .prepare_cached(
                "SELECT rule_id, belief_id FROM consolidation_recognition
                 WHERE rule_id IN (SELECT value FROM json_each(?))",
            )?
            .query_map([serde_json::to_string(&older)?], |row| {
                Ok((BeliefId(row.get(0)?), BeliefId(row.get(1)?)))
            })?
            .collect::<rusqlite::Result<HashSet<_>>>()?;
        let rules = pool.rules_by_id();
        for rule in rules.iter().take_while(|r| r.id.0 < newest) {
            let Some(support) = shared.get(&rule.id) else {
                continue;
            };
            let mut matches = HashSet::new();
            for id in support.values().flatten() {
                if let Some(&existing) = pool.recognition_ledgers.get(id)
                    && existing.0 > rule.id.0
                    && !answered.contains(&(rule.id, existing))
                {
                    matches.insert(existing);
                }
            }
            if matches.is_empty() {
                continue;
            }
            if let Some(existing) = rules.iter().find(|r| matches.contains(&r.id)) {
                return Ok(Some(Recognition {
                    rule: rule.related(),
                    existing: existing.related(),
                }));
            }
        }
        Ok(None)
    }

    pub(super) fn recognize_exception(
        &self,
        tx: &Transaction<'_>,
        input: &Recognition,
        reply: &str,
    ) -> Result<ConsolidationResult> {
        let rule = input.rule.id;
        let exception = input.existing.id;
        match serde_json::from_str::<Object<RecognitionReply>>(proposal_json(reply)) {
            Err(error) => return Ok(ConsolidationResult::Invalid(error.to_string())),
            Ok(Object(answer)) if answer.narrower_conditions && answer.different_outcome => {}
            Ok(_) => return Ok(ConsolidationResult::NoProposal),
        }
        tx.execute(
            "INSERT INTO belief_exception(belief_id, rule_id) VALUES (?, ?)",
            [exception.0, rule.0],
        )?;
        self.record_consolidation(
            tx,
            &[ConsolidationChange {
                belief_id: exception,
                sources: Vec::new(),
                exception_of: Some(rule),
                recognized: true,
            }],
        )?;
        Ok(ConsolidationResult::Recognized { exception, rule })
    }
}
