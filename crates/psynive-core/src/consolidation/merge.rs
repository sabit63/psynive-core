use super::{
    Candidate, ConsolidationResult, Create, Input, Merged, Pool, Related, statements,
    validate_statement,
};
use crate::json::{Object, proposal_json};
use crate::{BeliefId, Psynive, Rejection, Result, markdown};
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::fmt::Write;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Proposal {
    create: Vec<Object<Create<String>>>,
}

impl Input {
    // The material's ordered candidates are the handle map for this call.
    fn handles(&self) -> impl Iterator<Item = (String, &Candidate)> {
        self.candidates
            .iter()
            .enumerate()
            .map(|(i, c)| (format!("b{}", i + 1), c))
    }

    pub(super) fn markdown(&self) -> String {
        let mut out = String::from(markdown::TITLE);
        out.push_str("\n## candidates\n");
        for (handle, c) in self.handles() {
            writeln!(out, "\n### {handle}\n").unwrap();
            markdown::fields(&mut out, &[("partner", Some(&c.partner))]);
            writeln!(out, "- backing: {}\n", c.backing).unwrap();
            markdown::text(&mut out, &c.statement);
            if !c.related.is_empty() {
                statements(
                    &mut out,
                    "#### related",
                    c.related.iter().map(|r| r.statement.as_str()),
                );
            }
        }
        statements(
            &mut out,
            "## rules",
            self.merged.iter().map(|c| c.statement.as_str()),
        );
        statements(&mut out, "## seeds", self.seeds.iter().map(String::as_str));
        if let Some(direction) = &self.learning_direction {
            out.push_str("\n## learning_direction\n\n");
            markdown::text(&mut out, direction);
        }
        out
    }

    pub(super) fn considered_json(&self) -> Result<String> {
        let candidates: Vec<_> = self.candidates.iter().map(|c| (c.id, c.backing)).collect();
        let merged: Vec<_> = self.merged.iter().map(|m| m.id).collect();
        // Changes in guidance alone must never reopen previously considered candidates.
        Ok(serde_json::to_string(&(candidates, merged, &self.units))?)
    }

    pub(super) fn read_ids_json(&self) -> Result<String> {
        let mut ids = HashSet::new();
        for candidate in &self.candidates {
            ids.insert(candidate.id);
            ids.extend(candidate.related.iter().map(|r| r.id));
        }
        Ok(serde_json::to_string(&ids)?)
    }

    pub(super) fn validate(
        &self,
        text: &str,
    ) -> std::result::Result<Vec<Create>, ConsolidationResult> {
        use ConsolidationResult::{Invalid, Rejected};
        let Object(proposal): Object<Proposal> =
            serde_json::from_str(proposal_json(text)).map_err(|e| Invalid(e.to_string()))?;
        let candidates: HashMap<_, _> = self.handles().collect();
        let mut seen = HashSet::new();
        for Object(item) in &proposal.create {
            if item.sources.is_empty() {
                return Err(Invalid("empty sources".into()));
            }
            for id in &item.sources {
                if !candidates.contains_key(id) || !seen.insert(id) {
                    return Err(Invalid(format!("unknown or duplicate source: {id}")));
                }
            }
        }
        for Object(item) in &proposal.create {
            validate_statement(&item.statement)?;
        }
        for Object(item) in &proposal.create {
            if item.sources.iter().all(|id| candidates[id].backing == 0) {
                return Err(Rejected(Rejection::InsufficientBacking));
            }
        }
        Ok(proposal
            .create
            .into_iter()
            .map(|Object(item)| Create {
                statement: item.statement,
                sources: item
                    .sources
                    .iter()
                    .map(|name| candidates[name].id)
                    .collect(),
            })
            .collect())
    }
}

/// Revisable seed beliefs are imported after the fixed ones and are sent as merged rules.
pub(crate) fn seed_consolidation_request(seed: &crate::Seed) -> crate::ReflectionRequest {
    Input {
        learning_direction: seed.learning_direction.clone(),
        candidates: Vec::new(),
        merged: seed
            .revisable_beliefs
            .iter()
            .enumerate()
            .map(|(i, statement)| Merged {
                id: BeliefId((seed.beliefs.len() + i + 1) as i64),
                statement: statement.clone(),
            })
            .collect(),
        seeds: seed.beliefs.clone(),
        units: Vec::new(),
    }
    .request(0)
}

impl Psynive {
    pub(super) fn consolidation_input(&self, pool: Pool) -> Result<Option<Input>> {
        let Pool {
            mut candidates,
            partners,
            references,
            merged,
            seeds,
            ..
        } = pool;
        // Count all distinct support here. Opposition depends on the proposed subset.
        let ids: Vec<_> = candidates.iter().map(|c| c.id).collect();
        let evidence = self.global_evidence(&ids)?;
        let units: Vec<u32> = partners
            .iter()
            .map(|p| {
                evidence
                    .get(p)
                    .map_or(0, |e| self.policy.backing_units(&e.support))
            })
            .collect();
        if units.iter().sum::<u32>() < self.policy.min_backing_units {
            return Ok(None);
        }
        if !references.is_empty() {
            let mut shared = self.db.prepare_cached(
                "SELECT DISTINCT candidate.belief_id, other.belief_id
                 FROM belief_trace candidate JOIN belief_trace other USING (trace_id)
                 WHERE candidate.belief_id IN (SELECT value FROM json_each(?))
                 ORDER BY candidate.belief_id, other.belief_id",
            )?;
            let mut by_id: HashMap<_, _> = candidates.iter_mut().map(|c| (c.id, c)).collect();
            let mut rows = shared.query([serde_json::to_string(&ids)?])?;
            while let Some(row) = rows.next()? {
                let candidate_id = BeliefId(row.get(0)?);
                let id = BeliefId(row.get(1)?);
                if let Some((partner, statement)) = references.get(&id)
                    && let Some(candidate) = by_id.get_mut(&candidate_id)
                    && partner == &candidate.partner
                {
                    candidate.related.push(Related {
                        id,
                        statement: statement.clone(),
                    });
                }
            }
        }
        let labels: HashMap<_, _> = partners
            .into_iter()
            .enumerate()
            .map(|(i, p)| (p, format!("p{}", i + 1)))
            .collect();
        for c in &mut candidates {
            c.partner = labels[&c.partner].clone();
        }
        Ok(Some(Input {
            learning_direction: self.effective_learning_direction()?.statement,
            candidates,
            merged,
            seeds,
            units,
        }))
    }
}
