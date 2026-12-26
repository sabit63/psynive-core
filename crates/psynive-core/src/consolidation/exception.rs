use super::{
    ConsolidationResult, Create, Exception, Merged, Pool, Related, SharedSupport, statements,
    validate_statement,
};
use crate::json::{Object, proposal_json};
use crate::{BeliefId, Psynive, Result, markdown};
use serde::Deserialize;
use std::collections::{HashMap, HashSet};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExceptionProposal {
    #[serde(deserialize_with = "Deserialize::deserialize")]
    statement: Option<String>,
}

impl Exception {
    pub(super) fn ids(&self) -> Vec<BeliefId> {
        self.cases.iter().map(|c| c.id).collect()
    }

    pub(super) fn validate(
        &self,
        text: &str,
    ) -> std::result::Result<Vec<Create>, ConsolidationResult> {
        use ConsolidationResult::Invalid;
        let Object(proposal): Object<ExceptionProposal> =
            serde_json::from_str(proposal_json(text)).map_err(|e| Invalid(e.to_string()))?;
        let Some(statement) = proposal.statement else {
            return Ok(Vec::new());
        };
        validate_statement(&statement)?;
        Ok(vec![Create {
            statement,
            sources: self.ids(),
        }])
    }
}

impl Exception {
    pub(super) fn markdown(&self) -> String {
        let mut out = String::from(markdown::TITLE);
        statements(&mut out, "## rule", [self.rule.statement.as_str()]);
        statements(
            &mut out,
            "## cases",
            self.cases.iter().map(|c| c.statement.as_str()),
        );
        if !self.merged.is_empty() {
            statements(
                &mut out,
                "## rules",
                self.merged.iter().map(|c| c.statement.as_str()),
            );
        }
        statements(&mut out, "## seeds", self.seeds.iter().map(String::as_str));
        out
    }
}

impl Psynive {
    pub(super) fn unanswered_exception(
        &self,
        pool: &Pool,
        shared: &SharedSupport,
    ) -> Result<Option<Exception>> {
        if pool.candidates.is_empty() || shared.is_empty() {
            return Ok(None);
        }
        let mut previous = HashMap::<BeliefId, HashMap<String, String>>::new();
        let mut stmt = self.db.prepare_cached(
            "SELECT rule_id, partner_id, considered_json FROM consolidation_exception
             WHERE rule_id IN (SELECT value FROM json_each(?))",
        )?;
        let rules: Vec<_> = shared.keys().collect();
        let mut rows = stmt.query([serde_json::to_string(&rules)?])?;
        while let Some(row) = rows.next()? {
            previous
                .entry(BeliefId(row.get(0)?))
                .or_default()
                .insert(row.get(1)?, row.get(2)?);
        }
        for rule in pool.rules_by_id() {
            let Some(support) = shared.get(&rule.id) else {
                continue;
            };
            for partner in &pool.partners {
                let Some(matched) = support.get(partner) else {
                    continue;
                };
                let mut cases: Vec<_> = pool
                    .candidates
                    .iter()
                    .filter(|c| &c.partner == partner && matched.contains(&c.id))
                    .collect();
                if !cases.iter().any(|c| c.backing > 0) {
                    continue;
                }
                cases.sort_by_key(|c| c.id.0);
                let ids: Vec<_> = cases.iter().map(|c| c.id).collect();
                if let Some(record) = previous.get(&rule.id).and_then(|p| p.get(partner)) {
                    let answered: HashSet<BeliefId> = serde_json::from_str(record)?;
                    if ids.iter().all(|id| answered.contains(id)) {
                        continue;
                    }
                }
                if !self.established(&ids)? {
                    continue;
                }
                return Ok(Some(Exception {
                    partner: partner.clone(),
                    rule: rule.related(),
                    cases: cases
                        .into_iter()
                        .map(|c| Related {
                            id: c.id,
                            statement: c.statement.clone(),
                        })
                        .collect(),
                    merged: pool
                        .merged
                        .iter()
                        .filter(|r| r.id != rule.id)
                        .map(Merged::related)
                        .collect(),
                    seeds: pool.seeds.clone(),
                }));
            }
        }
        Ok(None)
    }
}
