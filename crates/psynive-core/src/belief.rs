use crate::{Policy, Psynive, Result, TraceId, validate_id};
use rusqlite::OptionalExtension;
use std::collections::{HashMap, HashSet};

pub(crate) fn contains_line_break(text: &str) -> bool {
    text.contains('\r') || text.contains('\n')
}

pub(crate) fn is_valid_statement(text: &str) -> bool {
    let statement = text.trim();
    (1..=500).contains(&statement.chars().count()) && !contains_line_break(statement)
}

/// A belief identifier local to one persona database.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct BeliefId(pub i64);

/// Determines which partners can receive a belief or background.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BeliefScope {
    /// Eligible for every partner.
    Global,
    /// Restricted to the named partner.
    Partner(String),
}

/// Direction of an evidence link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stance {
    /// The trace reinforces the belief or value.
    Support,
    /// The trace weighs against the belief or value.
    Counter,
}

impl Stance {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Support => "support",
            Self::Counter => "counter",
        }
    }
}

/// Current standing of a belief based on closure and surviving evidence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BeliefStatus {
    /// Support has yet to meet the activation criteria.
    Hypothesis,
    /// Established without sufficient qualifying opposition.
    Active,
    /// Established but challenged by substantial counterevidence.
    Contested,
    /// Closed to further evidence.
    Archived,
}

/// One direct contribution to a belief's evidence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BeliefTrace {
    /// Trace supplying the evidence.
    pub trace_id: TraceId,
    /// Whether the contribution reinforces the statement.
    pub stance: Stance,
    /// True when this link was part of the creation proposal.
    pub origin: bool,
}

/// A belief with evidence and status computed at read time.
#[derive(Debug, Clone, PartialEq)]
pub struct Belief {
    /// Stable identifier for evidence and relation lookups.
    pub id: BeliefId,
    /// The original target, even while this belief is not active, unless forgotten.
    pub replaces: Option<BeliefId>,
    /// Wording recorded when the belief was created.
    pub statement: String,
    /// True for both fixed and revisable seed beliefs.
    pub is_seed: bool,
    /// True only for beliefs imported from [`crate::Seed::revisable_beliefs`].
    pub revisable: bool,
    /// Audience eligible to receive the statement.
    pub scope: BeliefScope,
    /// Creation time in Unix milliseconds.
    pub created_at: i64,
    /// Standing computed for this read.
    pub status: BeliefStatus,
    /// Contributions grouped by direction.
    pub evidence: BeliefEvidence,
}

/// Evidence totals used to assess a belief.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct BeliefEvidence {
    /// Contributions in favor of the statement.
    pub support: EvidenceTotals,
    /// Contributions against the statement.
    pub counter: EvidenceTotals,
}

/// Strength and diversity of evidence for one stance.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EvidenceTotals {
    /// Number of contributing traces.
    pub traces: u32,
    /// Number of distinct contributing sessions.
    pub sessions: u32,
    /// Hours between the earliest and latest contributions.
    pub span_hours: f64,
    /// Sum of contributing trace weights.
    pub weight: f64,
}

impl BeliefEvidence {
    pub(crate) fn read_group(&mut self, group: &rusqlite::Row<'_>) -> rusqlite::Result<Stance> {
        let values = EvidenceTotals {
            traces: group.get(1)?,
            sessions: group.get(2)?,
            span_hours: group.get(3)?,
            weight: group.get(4)?,
        };
        if group.get::<_, String>(0)? == "support" {
            self.support = values;
            Ok(Stance::Support)
        } else {
            self.counter = values;
            Ok(Stance::Counter)
        }
    }
}

impl Policy {
    pub(crate) fn backing_units(&self, totals: &EvidenceTotals) -> u32 {
        (1..=2)
            .rev()
            .find(|&n| {
                totals.traces > 0
                    && totals.sessions >= self.min_distinct_sessions * n
                    && totals.span_hours >= self.min_span_hours * f64::from(n)
                    && totals.weight >= self.min_weighted_evidence * f64::from(n)
            })
            .unwrap_or(0)
    }

    pub(crate) fn opposed(&self, evidence: &BeliefEvidence) -> bool {
        self.backing_units(&evidence.counter) > 0
            && evidence.counter.weight >= self.contested_ratio * evidence.support.weight
    }

    pub(crate) fn status(&self, is_seed: bool, evidence: &BeliefEvidence) -> BeliefStatus {
        if !is_seed && self.backing_units(&evidence.support) == 0 {
            BeliefStatus::Hypothesis
        } else if self.opposed(evidence) {
            BeliefStatus::Contested
        } else {
            BeliefStatus::Active
        }
    }
}

#[derive(Default)]
pub(crate) struct BeliefView {
    pub beliefs: Vec<Belief>,
    pub unconfirmed: HashSet<BeliefId>,
    pub last_support: HashMap<BeliefId, i64>,
    pub counter_after_support: HashSet<BeliefId>,
    pub replaced: HashSet<BeliefId>,
    pub hidden_by_replacement: HashSet<BeliefId>,
    pub withheld: HashSet<BeliefId>,
    /// Contested only by recent counters. Consolidation and global status read them as active.
    pub recently_contested: HashSet<BeliefId>,
    pub sources: HashMap<BeliefId, BeliefId>,
    pub active_exception_of: HashMap<BeliefId, BeliefId>,
    /// Unadjusted evidence for consolidation, before active exceptions explain counters.
    pub rule_evidence: HashMap<BeliefId, HashMap<String, BeliefEvidence>>,
}

#[derive(Default)]
struct Summary {
    evidence: BeliefEvidence,
    last_support: Option<i64>,
    last_origin: Option<i64>,
    last_counter: Option<i64>,
    unconfirmed: bool,
}

#[derive(Default)]
struct Ledger {
    support: Vec<TraceId>,
    counter: Vec<TraceId>,
    recalled_origin: bool,
    fresh_support: bool,
}

impl Ledger {
    fn confirmed_support(&self) -> &[TraceId] {
        if self.recalled_origin && !self.fresh_support {
            &[]
        } else {
            &self.support
        }
    }
}

struct Observation {
    partner: String,
    session: String,
    at: i64,
    weight: f64,
}

#[derive(Default)]
struct Ledgers {
    links: HashMap<BeliefId, Ledger>,
    traces: HashMap<TraceId, Observation>,
}

impl Ledgers {
    // Each trace contributes once per stance. Confirmed support for an active
    // exception explains only counters on its immediate parent.
    fn combined_evidence(
        &self,
        ids: &[BeliefId],
        exceptions: &[BeliefId],
    ) -> HashMap<String, BeliefEvidence> {
        let explained: HashSet<_> = exceptions
            .iter()
            .filter_map(|id| self.links.get(id))
            .flat_map(Ledger::confirmed_support)
            .copied()
            .collect();
        let mut partners = HashMap::<String, BeliefEvidence>::new();
        for stance in [Stance::Support, Stance::Counter] {
            let mut seen = HashSet::new();
            let mut groups = HashMap::<&str, Vec<&Observation>>::new();
            for ledger in ids.iter().filter_map(|id| self.links.get(id)) {
                let links = match stance {
                    Stance::Support => ledger.confirmed_support(),
                    Stance::Counter => &ledger.counter,
                };
                for id in links {
                    if (stance == Stance::Counter && explained.contains(id)) || !seen.insert(*id) {
                        continue;
                    }
                    let trace = &self.traces[id];
                    groups.entry(&trace.partner).or_default().push(trace);
                }
            }
            for (owner, group) in groups {
                let mut sessions = HashSet::new();
                let mut first = i64::MAX;
                let mut last = i64::MIN;
                let mut weight = 0.0;
                for trace in &group {
                    sessions.insert(&trace.session);
                    first = first.min(trace.at);
                    last = last.max(trace.at);
                    weight += trace.weight;
                }
                let totals = EvidenceTotals {
                    traces: group.len() as u32,
                    sessions: sessions.len() as u32,
                    span_hours: last.abs_diff(first) as f64 / 3_600_000.0,
                    weight,
                };
                let evidence = partners.entry(owner.to_owned()).or_default();
                match stance {
                    Stance::Support => evidence.support = totals,
                    Stance::Counter => evidence.counter = totals,
                }
            }
        }
        partners
    }
}

impl Psynive {
    fn load_ledgers(&self, ids: &[BeliefId]) -> Result<Ledgers> {
        let mut ledgers = Ledgers::default();
        if ids.is_empty() {
            return Ok(ledgers);
        }
        let mut stmt = self.db.prepare_cached(
            "SELECT b.belief_id, l.trace_id, l.stance = 'support',
                    l.origin AND l.recalled AND NOT b.is_seed, NOT (l.origin OR l.recalled),
                    t.partner_id, t.session_id, t.occurred_at, t.weight
             FROM json_each(?) j
             CROSS JOIN belief b ON b.belief_id = j.value
             CROSS JOIN belief_trace l ON l.belief_id = b.belief_id
             CROSS JOIN experience_trace t ON t.trace_id = l.trace_id",
        )?;
        let mut rows = stmt.query([serde_json::to_string(ids)?])?;
        while let Some(row) = rows.next()? {
            let ledger = ledgers.links.entry(BeliefId(row.get(0)?)).or_default();
            let id = TraceId(row.get(1)?);
            if row.get(2)? {
                ledger.recalled_origin |= row.get::<_, bool>(3)?;
                ledger.fresh_support |= row.get::<_, bool>(4)?;
                ledger.support.push(id);
            } else {
                ledger.counter.push(id);
            }
            if let std::collections::hash_map::Entry::Vacant(entry) = ledgers.traces.entry(id) {
                entry.insert(Observation {
                    partner: row.get(5)?,
                    session: row.get(6)?,
                    at: row.get(7)?,
                    weight: row.get(8)?,
                });
            }
        }
        Ok(ledgers)
    }

    pub(crate) fn global_evidence(
        &self,
        ledgers: &[BeliefId],
    ) -> Result<HashMap<String, BeliefEvidence>> {
        Ok(self.load_ledgers(ledgers)?.combined_evidence(ledgers, &[]))
    }

    pub(crate) fn global_status(
        &self,
        partners: &HashMap<String, BeliefEvidence>,
        initial_support: u32,
        replaced: &HashSet<String>,
        partner_id: Option<&str>,
    ) -> (BeliefStatus, bool) {
        let (mut support, mut opposition) = (initial_support, 0);
        let mut withheld = false;
        for owner in replaced {
            if !partners.contains_key(owner) {
                opposition += 1;
                withheld |= partner_id == Some(owner.as_str());
            }
        }
        for (owner, evidence) in partners {
            if replaced.contains(owner.as_str()) || self.policy.opposed(evidence) {
                opposition += self.policy.backing_units(&evidence.counter).max(1);
                withheld |= partner_id == Some(owner.as_str());
            } else {
                support += self.policy.backing_units(&evidence.support);
            }
        }
        let status = if support < self.policy.min_backing_units {
            BeliefStatus::Hypothesis
        } else if f64::from(opposition) >= self.policy.contested_ratio * f64::from(support) {
            BeliefStatus::Contested
        } else {
            BeliefStatus::Active
        };
        withheld |= support >= self.policy.min_backing_units && opposition >= support;
        (status, withheld)
    }

    fn resolve_globals(
        &self,
        view: &mut BeliefView,
        exception_of: &HashMap<BeliefId, BeliefId>,
        partner_id: Option<&str>,
        open_only: bool,
    ) -> Result<()> {
        let mut sources = HashMap::<_, Vec<_>>::new();
        let mut replaced = HashMap::<_, HashSet<_>>::new();
        for b in &view.beliefs {
            let (Some(&merged), BeliefScope::Partner(owner)) = (view.sources.get(&b.id), &b.scope)
            else {
                continue;
            };
            if b.status == BeliefStatus::Archived {
                continue;
            }
            sources.entry(merged).or_default().push(b.id);
            if view.replaced.contains(&b.id) {
                replaced.entry(merged).or_default().insert(owner.clone());
            } else if (b.status == BeliefStatus::Active || view.recently_contested.contains(&b.id))
                && let Some(&at) = view.last_support.get(&b.id)
            {
                view.last_support
                    .entry(merged)
                    .and_modify(|last| *last = (*last).max(at))
                    .or_insert(at);
            }
        }
        let globals: Vec<_> = view
            .beliefs
            .iter()
            .filter(|b| {
                b.scope == BeliefScope::Global
                    && (!b.is_seed || b.revisable)
                    && b.status != BeliefStatus::Archived
            })
            .flat_map(|b| {
                std::iter::once(b.id).chain(sources.get(&b.id).into_iter().flatten().copied())
            })
            .collect();
        let ledgers = self.load_ledgers(&globals)?;
        // read_beliefs orders seeds first, then by ID. Exceptions are non-seeds
        // with a larger ID than their rule, so descendants are resolved first.
        let mut active_exception_ledgers = HashMap::<_, Vec<BeliefId>>::new();
        for b in view.beliefs.iter_mut().rev() {
            if b.scope != BeliefScope::Global
                || (b.is_seed && !b.revisable)
                || b.status == BeliefStatus::Archived
            {
                continue;
            }
            let mut ids = sources.remove(&b.id).unwrap_or_default();
            ids.push(b.id);
            let exceptions = active_exception_ledgers.remove(&b.id).unwrap_or_default();
            let evidence = ledgers.combined_evidence(&ids, &exceptions);
            let (status, withheld) = self.global_status(
                &evidence,
                if b.revisable {
                    self.policy.seed_backing_units
                } else {
                    0
                },
                &replaced.remove(&b.id).unwrap_or_default(),
                partner_id,
            );
            if partner_id.is_none() {
                // Both exception discovery and recognition need the original counters.
                let raw = if exceptions.is_empty() {
                    evidence
                } else {
                    ledgers.combined_evidence(&ids, &[])
                };
                view.rule_evidence.insert(b.id, raw);
            }
            b.status = status;
            if status == BeliefStatus::Active
                && let Some(&rule) = exception_of.get(&b.id)
            {
                view.active_exception_of.insert(b.id, rule);
                active_exception_ledgers
                    .entry(rule)
                    .or_default()
                    .extend(ids);
            }
            if withheld {
                view.withheld.insert(b.id);
            }
        }
        view.beliefs.retain(|b| {
            if b.status == BeliefStatus::Archived && open_only {
                return false;
            }
            if let BeliefScope::Partner(owner) = &b.scope {
                return partner_id.is_none_or(|p| p == owner);
            }
            true
        });
        Ok(())
    }

    /// Returns the original sources in ID order, empty for other or unknown beliefs.
    ///
    /// # Errors
    /// Fails if source relations cannot be read.
    pub fn belief_sources(&self, belief_id: BeliefId) -> Result<Vec<BeliefId>> {
        Ok(self
            .db
            .prepare("SELECT source_id FROM belief_source WHERE belief_id = ? ORDER BY source_id")?
            .query_map([belief_id.0], |row| Ok(BeliefId(row.get(0)?)))?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// Returns the rule this belief is an exception to, regardless of either belief's status.
    ///
    /// # Errors
    /// Fails if the exception relation cannot be read.
    pub fn belief_exception_of(&self, belief_id: BeliefId) -> Result<Option<BeliefId>> {
        Ok(self
            .db
            .query_row(
                "SELECT rule_id FROM belief_exception WHERE belief_id = ?",
                [belief_id.0],
                |row| Ok(BeliefId(row.get(0)?)),
            )
            .optional()?)
    }

    /// Lists global and partner beliefs in creation order, with seed beliefs first.
    ///
    /// # Errors
    /// Fails for an invalid partner ID or a database error reading beliefs or evidence.
    pub fn list_beliefs(&self, partner_id: &str) -> Result<Vec<Belief>> {
        Ok(self.read_beliefs(Some(partner_id), false)?.beliefs)
    }

    pub(crate) fn open_beliefs(&self, partner_id: &str) -> Result<BeliefView> {
        self.read_beliefs(Some(partner_id), true)
    }

    pub(crate) fn read_beliefs(
        &self,
        partner_id: Option<&str>,
        open_only: bool,
    ) -> Result<BeliefView> {
        if let Some(partner) = partner_id {
            validate_id("partner_id", partner)?;
        }
        // Include other partners' sources and their replacements until global status is known.
        let mut beliefs = self.db.prepare(
            "SELECT b.belief_id, statement, is_seed, partner_id, created_at, closed IS NOT NULL,
                    replaces_id, s.belief_id, revisable, e.rule_id
             FROM belief b LEFT JOIN belief_replacement USING (belief_id)
             LEFT JOIN belief_source s ON s.source_id = b.belief_id
             LEFT JOIN belief_exception e ON e.belief_id = b.belief_id
             WHERE s.source_id IS NOT NULL OR ((NOT ?2 OR closed IS NULL) AND
                (?1 IS NULL OR partner_id IS NULL OR partner_id = ?1
                 OR replaces_id IN (SELECT source_id FROM belief_source)))
             ORDER BY is_seed DESC, b.belief_id",
        )?;
        let mut rows = beliefs.query(rusqlite::params![partner_id, open_only])?;
        let mut view = BeliefView::default();
        let mut exception_of = HashMap::new();
        while let Some(row) = rows.next()? {
            let id = BeliefId(row.get(0)?);
            if let Some(rule) = row.get::<_, Option<i64>>(9)? {
                exception_of.insert(id, BeliefId(rule));
            }
            if let Some(target) = row.get::<_, Option<i64>>(7)? {
                view.sources.insert(id, BeliefId(target));
            }
            view.beliefs.push(Belief {
                id,
                replaces: row.get::<_, Option<i64>>(6)?.map(BeliefId),
                statement: row.get(1)?,
                is_seed: row.get(2)?,
                revisable: row.get(8)?,
                scope: row
                    .get::<_, Option<String>>(3)?
                    .map_or(BeliefScope::Global, BeliefScope::Partner),
                created_at: row.get(4)?,
                status: if row.get(5)? {
                    BeliefStatus::Archived
                } else {
                    BeliefStatus::Hypothesis
                },
                evidence: BeliefEvidence::default(),
            });
        }

        // A replacement can still refer to a closed target outside the view.
        let ids: Vec<_> = view
            .beliefs
            .iter()
            .flat_map(|b| std::iter::once(b.id).chain(b.replaces))
            .collect();
        let mut summaries = self.evidence(&ids)?;
        let mut recent = Vec::new();
        for b in &mut view.beliefs {
            let summary = summaries.entry(b.id).or_default();
            b.evidence = std::mem::take(&mut summary.evidence);
            if let Some(at) = summary.last_support {
                view.last_support.insert(b.id, at);
                if summary.last_counter.is_some_and(|counter| counter > at) {
                    view.counter_after_support.insert(b.id);
                }
            }
            if b.status == BeliefStatus::Archived
                || (b.scope == BeliefScope::Global && (!b.is_seed || b.revisable))
            {
                continue;
            }
            if !b.is_seed && summary.unconfirmed {
                view.unconfirmed.insert(b.id);
                continue;
            }
            let standing = self.policy.status(b.is_seed, &b.evidence);
            b.status = standing;
            if standing == BeliefStatus::Active
                && matches!(b.scope, BeliefScope::Partner(_))
                && view.counter_after_support.contains(&b.id)
            {
                recent.push((b.id, view.last_support[&b.id]));
            }
            if matches!(standing, BeliefStatus::Active | BeliefStatus::Contested)
                && let Some(target) = b.replaces
            {
                let origin = summary.last_origin;
                let restored = summaries
                    .get(&target)
                    .and_then(|s| s.last_support)
                    .zip(origin)
                    .is_some_and(|(support, origin)| support > origin);
                // Later support restores context only under an active successor.
                if !restored || standing == BeliefStatus::Active {
                    view.replaced.insert(target);
                }
                if !restored {
                    view.hidden_by_replacement.insert(target);
                }
            }
        }
        if !recent.is_empty() {
            view.recently_contested = self.recently_contested(&recent)?;
            for b in &mut view.beliefs {
                if view.recently_contested.contains(&b.id) {
                    b.status = BeliefStatus::Contested;
                }
            }
        }
        self.resolve_globals(&mut view, &exception_of, partner_id, open_only)?;
        Ok(view)
    }

    fn recently_contested(&self, candidates: &[(BeliefId, i64)]) -> Result<HashSet<BeliefId>> {
        let mut stmt = self.db.prepare_cached(
            "SELECT belief_id, count(*), count(DISTINCT session_id),
                    (max(occurred_at) - min(occurred_at)) / 3600000.0, sum(weight)
             FROM json_each(?) j
             CROSS JOIN belief_trace b ON b.belief_id = j.value ->> 0
             CROSS JOIN experience_trace t ON t.trace_id = b.trace_id
             WHERE stance = 'counter' AND occurred_at > (j.value ->> 1)
             GROUP BY belief_id",
        )?;
        let mut rows = stmt.query([serde_json::to_string(candidates)?])?;
        let mut ids = HashSet::new();
        while let Some(row) = rows.next()? {
            let counters = EvidenceTotals {
                traces: row.get(1)?,
                sessions: row.get(2)?,
                span_hours: row.get(3)?,
                weight: row.get(4)?,
            };
            if self.policy.backing_units(&counters) > 0 {
                ids.insert(BeliefId(row.get(0)?));
            }
        }
        Ok(ids)
    }

    // The caller has checked that this is an open, non-seed partner belief.
    pub(super) fn partner_belief_established(&self, id: BeliefId) -> Result<bool> {
        let summary = self.evidence(&[id])?.remove(&id).unwrap_or_default();
        // Recent counters can only move Active to Contested. Both prevent archival.
        Ok(!summary.unconfirmed
            && self.policy.status(false, &summary.evidence) != BeliefStatus::Hypothesis)
    }

    fn evidence(&self, ids: &[BeliefId]) -> Result<HashMap<BeliefId, Summary>> {
        let mut summaries = HashMap::<BeliefId, Summary>::new();
        if ids.is_empty() {
            return Ok(summaries);
        }
        let mut totals = self.db.prepare_cached(
            "WITH sessions AS (
                SELECT belief_id, stance, count(*) AS traces, min(occurred_at) AS first_at,
                       max(occurred_at) AS last_at, sum(weight) AS weight,
                       min(origin OR recalled) AS fresh, max(origin AND recalled) AS recalled,
                       max(occurred_at) FILTER (WHERE origin = 1) AS last_origin
                FROM belief_trace JOIN experience_trace USING (trace_id)
                WHERE belief_id IN (SELECT value FROM json_each(?))
                GROUP BY belief_id, stance, partner_id, session_id
             )
             SELECT stance, sum(traces), count(*),
                    (max(last_at) - min(first_at)) / 3600000.0, sum(weight), max(last_at),
                    min(fresh) = 1 AND max(recalled) = 1, belief_id, max(last_origin)
             FROM sessions GROUP BY belief_id, stance",
        )?;
        let mut groups = totals.query([serde_json::to_string(ids)?])?;
        while let Some(group) = groups.next()? {
            let summary = summaries.entry(BeliefId(group.get(7)?)).or_default();
            match summary.evidence.read_group(group)? {
                Stance::Support => {
                    summary.last_support = Some(group.get(5)?);
                    summary.unconfirmed = group.get(6)?;
                    summary.last_origin = group.get(8)?;
                }
                Stance::Counter => summary.last_counter = Some(group.get(5)?),
            }
        }
        Ok(summaries)
    }

    /// Lists links across partners in trace time order, or `None` for an unknown belief.
    ///
    /// # Errors
    /// Fails if the belief or its trace links cannot be read.
    pub fn list_belief_traces(&self, belief_id: BeliefId) -> Result<Option<Vec<BeliefTrace>>> {
        if !self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM belief WHERE belief_id = ?)",
            [belief_id.0],
            |row| row.get::<_, bool>(0),
        )? {
            return Ok(None);
        }
        let mut stmt = self.db.prepare(
            "SELECT trace_id, stance, origin FROM belief_trace JOIN experience_trace USING (trace_id)
             WHERE belief_id = ? ORDER BY occurred_at, trace_id",
        )?;
        let links = stmt
            .query_map([belief_id.0], |row| {
                Ok(BeliefTrace {
                    trace_id: TraceId(row.get(0)?),
                    stance: if row.get::<_, String>(1)? == "support" {
                        Stance::Support
                    } else {
                        Stance::Counter
                    },
                    origin: row.get(2)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(Some(links))
    }
}

#[cfg(test)]
#[path = "../tests/belief.rs"]
mod tests;
