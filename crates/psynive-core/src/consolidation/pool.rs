use super::{Candidate, Merged, Pool, SHARED_SUPPORT, SharedSupport};
use crate::{BeliefId, BeliefScope, BeliefStatus, Psynive, Result};
use std::collections::{BTreeSet, HashMap};

impl Psynive {
    pub(super) fn consolidation_pool(&self) -> Result<Pool> {
        let view = self.read_beliefs(None, true)?;
        let mut candidates = Vec::new();
        let mut partners = BTreeSet::new();
        let mut references = HashMap::new();
        let mut merged = Vec::new();
        let mut seeds = Vec::new();
        let mut open_sources = HashMap::<_, Vec<_>>::new();
        let mut recognition_ledgers = HashMap::new();
        for b in view.beliefs {
            if let Some(&rule) = view.sources.get(&b.id) {
                open_sources.entry(rule).or_default().push(b.id);
            }
            if b.is_seed && !b.revisable {
                seeds.push(b.statement);
            } else if b.scope == BeliefScope::Global {
                if !b.is_seed
                    && b.status == BeliefStatus::Active
                    && !view.active_exception_of.contains_key(&b.id)
                {
                    recognition_ledgers.insert(b.id, b.id);
                }
                merged.push(Merged {
                    id: b.id,
                    statement: b.statement,
                });
            } else if let BeliefScope::Partner(partner) = b.scope
                && !view.replaced.contains(&b.id)
            {
                let eligible = b.status == BeliefStatus::Active
                    || (b.status == BeliefStatus::Hypothesis
                        && b.evidence.support.traces > 0
                        && !view.unconfirmed.contains(&b.id)
                        && !self.policy.opposed(&b.evidence));
                if eligible
                    && !view.counter_after_support.contains(&b.id)
                    && !view.sources.contains_key(&b.id)
                {
                    if b.status == BeliefStatus::Active {
                        partners.insert(partner.clone());
                    }
                    candidates.push(Candidate {
                        id: b.id,
                        partner,
                        backing: self.policy.backing_units(&b.evidence.support),
                        statement: b.statement,
                        related: Vec::new(),
                    });
                } else if matches!(b.status, BeliefStatus::Active | BeliefStatus::Contested) {
                    references.insert(b.id, (partner, b.statement));
                }
            }
        }
        for (&rule, sources) in &open_sources {
            if recognition_ledgers.contains_key(&rule) {
                for &source in sources {
                    if !view.unconfirmed.contains(&source) {
                        recognition_ledgers.insert(source, rule);
                    }
                }
            }
        }
        candidates.retain(|c| partners.contains(&c.partner));
        Ok(Pool {
            candidates,
            partners,
            references,
            merged,
            seeds,
            open_sources,
            rule_evidence: view.rule_evidence,
            recognition_ledgers,
        })
    }

    pub(super) fn shared_support(&self, pool: &Pool) -> Result<SharedSupport> {
        let mut shared = SharedSupport::new();
        if pool.candidates.is_empty() && pool.recognition_ledgers.is_empty() {
            return Ok(shared);
        }
        // Each JSON key is a rule ID. Both checks share its counter ledgers.
        let mut ledgers = HashMap::new();
        for (&rule, partners) in &pool.rule_evidence {
            for (partner, evidence) in partners {
                if self.policy.backing_units(&evidence.counter) > 0 {
                    shared
                        .entry(rule)
                        .or_default()
                        .entry(partner.clone())
                        .or_default();
                    ledgers.entry(rule).or_insert_with(|| pool.ledgers(rule));
                }
            }
        }
        if ledgers.is_empty() {
            return Ok(shared);
        }
        let mut stmt = self.db.prepare_cached(SHARED_SUPPORT)?;
        let mut rows = stmt.query([serde_json::to_string(&ledgers)?])?;
        while let Some(row) = rows.next()? {
            let rule = BeliefId(row.get(0)?);
            let partner: String = row.get(1)?;
            if let Some(ids) = shared
                .get_mut(&rule)
                .and_then(|partners| partners.get_mut(&partner))
            {
                ids.insert(BeliefId(row.get(2)?));
            }
        }
        Ok(shared)
    }
}
