use crate::{
    BeliefEvidence, BeliefStatus, LevelLabel, Psynive, Result, Rigidity, SeedValue, Stance, TraceId,
};
use std::collections::HashMap;

/// A seed value and its priority computed from the remaining evidence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValueState {
    /// Stable seed identifier for evidence lookup.
    pub id: String,
    /// Original wording of the principle.
    pub statement: String,
    /// Commitment governing eligibility for adjustment.
    pub rigidity: Rigidity,
    /// Priority band before any experience.
    pub seed_level: LevelLabel,
    /// Priority after bounded adjustments in either direction.
    pub level: LevelLabel,
    /// Backing units from partners with established supporting evidence.
    pub up_units: u32,
    /// Backing units from partners with established opposing evidence.
    pub down_units: u32,
}

/// A value's direct link to one experience trace.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ValueTrace {
    /// Utterance trace contributing to priority.
    pub trace_id: TraceId,
    /// Whether the trace supports raising or lowering priority.
    pub stance: Stance,
}

impl LevelLabel {
    fn shifted(self, up: bool, down: bool, steps: u8) -> Self {
        use LevelLabel::{High, Low, Neutral, VeryHigh, VeryLow};
        let step: fn(Self) -> Self = match (up, down) {
            (true, false) => |level| match level {
                VeryLow => Low,
                Low => Neutral,
                Neutral => High,
                High | VeryHigh => VeryHigh,
            },
            (false, true) => |level| match level {
                VeryHigh => High,
                High => Neutral,
                Neutral => Low,
                Low | VeryLow => VeryLow,
            },
            _ => return self,
        };
        (0..steps).fold(self, |level, _| step(level))
    }
}

impl Psynive {
    /// Lists current values in seed order.
    ///
    /// # Errors
    /// Fails if the seed or evidence cannot be read.
    pub fn list_values(&self) -> Result<Vec<ValueState>> {
        let seed = self.seed()?;
        self.value_states(seed.values, seed.value_shift_steps)
    }

    /// Lists links across partners in trace time order, or `None` for an unknown value.
    ///
    /// # Errors
    /// Fails if the seed or stored links cannot be read.
    pub fn list_value_traces(&self, value_id: &str) -> Result<Option<Vec<ValueTrace>>> {
        let seed = self.seed()?;
        if !seed.values.iter().any(|value| value.id == value_id) {
            return Ok(None);
        }
        let mut stmt = self.db.prepare(
            "SELECT trace_id, stance FROM value_trace JOIN experience_trace USING (trace_id)
             WHERE value_id = ? ORDER BY occurred_at, trace_id",
        )?;
        let links = stmt
            .query_map([value_id], |row| {
                Ok(ValueTrace {
                    trace_id: TraceId(row.get(0)?),
                    stance: if row.get::<_, String>(1)? == "support" {
                        Stance::Support
                    } else {
                        Stance::Counter
                    },
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(Some(links))
    }

    pub(crate) fn value_states(
        &self,
        values: Vec<SeedValue>,
        value_shift_steps: u8,
    ) -> Result<Vec<ValueState>> {
        let ids: Vec<_> = values
            .iter()
            .filter(|v| v.rigidity != Rigidity::HardBoundary)
            .map(|v| &v.id)
            .collect();
        let mut evidence = HashMap::<String, HashMap<String, BeliefEvidence>>::new();
        if !ids.is_empty() {
            let mut totals = self.db.prepare_cached(
                "SELECT stance, count(*), count(DISTINCT session_id),
                        (max(occurred_at) - min(occurred_at)) / 3600000.0, sum(weight), partner_id, value_id
                 FROM value_trace JOIN experience_trace USING (trace_id)
                 WHERE value_id IN (SELECT value FROM json_each(?))
                 GROUP BY value_id, partner_id, stance",
            )?;
            let mut rows = totals.query([serde_json::to_string(&ids)?])?;
            while let Some(row) = rows.next()? {
                evidence
                    .entry(row.get(6)?)
                    .or_default()
                    .entry(row.get(5)?)
                    .or_default()
                    .read_group(row)?;
            }
        }
        let mut states = Vec::with_capacity(values.len());
        for value in values {
            let partners = evidence.remove(&value.id).unwrap_or_default();
            let mut up_units = 0;
            let mut down_units = 0;
            for mut evidence in partners.into_values() {
                if self.policy.status(false, &evidence) == BeliefStatus::Active {
                    up_units += self.policy.backing_units(&evidence.support);
                }
                std::mem::swap(&mut evidence.support, &mut evidence.counter);
                if self.policy.status(false, &evidence) == BeliefStatus::Active {
                    down_units += self.policy.backing_units(&evidence.support);
                }
            }
            let seed_level = LevelLabel::from_score(value.priority);
            let min = self.policy.min_backing_units;
            states.push(ValueState {
                id: value.id,
                statement: value.statement,
                rigidity: value.rigidity,
                seed_level,
                level: seed_level.shifted(up_units >= min, down_units >= min, value_shift_steps),
                up_units,
                down_units,
            });
        }
        Ok(states)
    }
}
