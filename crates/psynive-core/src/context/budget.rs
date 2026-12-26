use super::{ContextBelief, TurnContext};
use crate::BeliefId;
use std::cmp::Reverse;
use std::collections::HashMap;

pub(super) fn belief_chars(belief: &ContextBelief) -> usize {
    belief.statement.chars().count()
        + belief
            .said
            .iter()
            .map(|m| m.text.chars().count())
            .sum::<usize>()
}

impl TurnContext {
    pub(super) fn apply_belief_budget(
        &mut self,
        mut remaining: usize,
        fixed_count: usize,
        last_support: &HashMap<BeliefId, i64>,
        mut measure: impl FnMut(&ContextBelief) -> usize,
    ) {
        let beliefs = &self.beliefs[fixed_count..];
        let mut candidates: Vec<_> = beliefs.iter().map(|b| (b.id, measure(b))).collect();
        if candidates
            .iter()
            .try_fold(remaining, |left, (_, size)| left.checked_sub(*size))
            .is_some()
        {
            return;
        }
        candidates.sort_unstable_by_key(|(id, _)| (Reverse(last_support.get(id)), id.0));
        let mut pending: HashMap<_, _> = candidates.iter().copied().collect();
        let mut exceptions = HashMap::<_, Vec<_>>::new();
        for belief in beliefs {
            if let Some(rule) = belief.exception_of {
                exceptions.entry(rule).or_default().push(belief.id);
            }
        }
        // Each exception has one earlier rule, so a group visits each ID at most once.
        let mut group = Vec::new();
        'candidate: for (id, _) in candidates {
            if !pending.contains_key(&id) {
                continue;
            }
            group.clear();
            group.push(id);
            let mut left = remaining;
            let mut index = 0;
            while let Some(&member) = group.get(index) {
                let Some(next) = left.checked_sub(pending[&member]) else {
                    continue 'candidate;
                };
                left = next;
                if let Some(children) = exceptions.get(&member) {
                    group.extend(children.iter().filter(|id| pending.contains_key(id)));
                }
                index += 1;
            }
            remaining = left;
            for member in &group {
                pending.remove(member);
            }
        }
        // The view lists budget candidates in ID order.
        self.beliefs.retain_mut(|b| {
            if pending.contains_key(&b.id) {
                self.omitted.push(b.id);
                return false;
            }
            b.exception_of = b.exception_of.filter(|rule| !pending.contains_key(rule));
            true
        });
    }
}
