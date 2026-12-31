//! Persona-local accounting for reflection (including probes) and consolidation.
use crate::{
    ApiError, ApiErrorKind, Cancel, Error, MAX_USAGE_INTERVALS, Period, Psynive, Result, TokenUsage,
};
use rusqlite::{Connection, params};
use std::{collections::BTreeMap, time::SystemTime};
use uuid::Uuid;

/// The learning step that sent a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
pub enum LlmUsageStage {
    /// Includes primary reviews and short provider checks.
    Reflection,
    /// Includes merges and exception decisions.
    Consolidation,
}

impl LlmUsageStage {
    /// Returns the stage label stored with each usage record.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Reflection => "reflection",
            Self::Consolidation => "consolidation",
        }
    }
}

/// Totals for one stage, model, API result and delivery mode.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LlmUsageSummary {
    /// Whether the requests used batch delivery.
    pub batch: bool,
    /// Learning stage shared by all calls in this group.
    pub stage: LlmUsageStage,
    /// Model identifier used to group the calls.
    pub model_id: String,
    /// Whether the API returned a reply, independent of persona changes.
    pub completed: bool,
    /// Requests recorded in the group.
    pub calls: u64,
    /// Sum of request durations in milliseconds.
    pub duration_ms: u64,
    /// Total reported input tokens.
    pub input_tokens: u64,
    /// Total reported output tokens.
    pub output_tokens: u64,
    /// Total reported input tokens served from cache.
    pub cached_input_tokens: u64,
    /// Total reported output tokens used for reasoning.
    pub reasoning_output_tokens: u64,
}

/// One nonempty group in a half-open interval.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LlmUsageInterval {
    /// Zero-based index of the starting bound.
    pub interval: usize,
    /// Group totals restricted to this interval.
    pub summary: LlmUsageSummary,
}

pub(crate) fn failure_reason(kind: ApiErrorKind) -> &'static str {
    match kind {
        ApiErrorKind::Authentication => "AUTHENTICATION_FAILED",
        ApiErrorKind::Connection => "CONNECTION_FAILED",
        ApiErrorKind::Timeout => "TIMEOUT",
        ApiErrorKind::InvalidResponse => "INVALID_RESPONSE",
        ApiErrorKind::HttpStatus(404) => "MODEL_UNAVAILABLE",
        ApiErrorKind::HttpStatus(_) => "HTTP_ERROR",
        _ => "UNKNOWN",
    }
}

// SQLite length(TEXT) counts Unicode scalars up to the first NUL.
pub(crate) fn valid_usage_id(id: &str) -> bool {
    !id.is_empty() && id.chars().nth(256).is_none() && !id.contains('\0')
}

#[derive(Debug)]
pub(crate) struct CallMeasurement {
    id: Uuid,
    provider_id: String,
    pub(crate) model_id: String,
    started_at: i64,
    pub(crate) duration_ms: i64,
}

impl CallMeasurement {
    pub(crate) fn start(provider: &str, model: &str) -> Self {
        Self::with_id(provider, model, Uuid::new_v4())
    }

    pub(crate) fn manual(model: &str, id: Uuid) -> Self {
        Self::with_id("unknown", model, id)
    }

    fn with_id(provider: &str, model: &str, id: Uuid) -> Self {
        Self {
            id,
            provider_id: provider.into(),
            model_id: model.into(),
            started_at: i64::try_from(
                SystemTime::now()
                    .duration_since(SystemTime::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis(),
            )
            .unwrap_or(i64::MAX),
            duration_ms: 0,
        }
    }

    pub(crate) fn record(
        &self,
        db: &Connection,
        stage: LlmUsageStage,
        partner: Option<&str>,
        response: std::result::Result<TokenUsage, ApiError>,
        outcome: &str,
    ) -> Result<Option<i64>> {
        let (usage, result, reason) = match response {
            Ok(usage) => (usage, "completed", None),
            Err(error) => (error.usage, "failed", Some(failure_reason(error.kind))),
        };
        let tokens = |n: Option<u64>| n.and_then(|v| i64::try_from(v).ok());
        let inserted = db.execute(
            "INSERT INTO llm_usage(call_id, stage, partner_id, provider_id, model_id,
                 started_at, duration_ms, result, failure_reason, outcome, input_tokens,
                 output_tokens, cached_input_tokens, reasoning_output_tokens)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT(call_id) DO NOTHING",
            params![
                self.id.as_bytes(),
                stage.as_str(),
                partner,
                self.provider_id,
                self.model_id,
                self.started_at,
                self.duration_ms,
                result,
                reason,
                outcome,
                tokens(usage.input_tokens),
                tokens(usage.output_tokens),
                tokens(usage.cached_input_tokens),
                tokens(usage.reasoning_output_tokens)
            ],
        )?;
        // Retrying a committed attempt must not attach a probe to another row.
        Ok((inserted == 1).then(|| db.last_insert_rowid()))
    }
}

impl Psynive {
    /// Sums calls started in the UTC millisecond period, ordered by stage, model,
    /// completion and batch flag. Missing token counts contribute zero. Totals saturate.
    ///
    /// # Errors
    /// Returns an error for an empty or reversed period, cancellation or a read failure.
    pub fn llm_usage(&self, period: Period, cancel: &Cancel) -> Result<Vec<LlmUsageSummary>> {
        summaries(Some(&self.db), period, cancel)
    }

    /// Groups calls by consecutive UTC millisecond intervals `[bounds[i], bounds[i+1])`.
    /// Omits empty intervals and uses [`Self::llm_usage`] order within each interval.
    ///
    /// # Errors
    /// Requires strictly increasing bounds for 1 to [`MAX_USAGE_INTERVALS`] intervals.
    /// Returns an error on cancellation or read failure.
    pub fn llm_usage_by_interval(
        &self,
        bounds: &[i64],
        cancel: &Cancel,
    ) -> Result<Vec<LlmUsageInterval>> {
        intervals(Some(&self.db), bounds, cancel)
    }
}

// An empty, unversioned shared database has no tables to scan.
pub(crate) fn summaries(
    db: Option<&Connection>,
    period: Period,
    cancel: &Cancel,
) -> Result<Vec<LlmUsageSummary>> {
    if period
        .from
        .zip(period.to)
        .is_some_and(|(from, to)| from >= to)
    {
        return Err(Error::Invalid("period"));
    }
    Ok(groups(db, period, &[], cancel)?
        .map(|item| item.summary)
        .collect())
}

pub(crate) fn intervals(
    db: Option<&Connection>,
    bounds: &[i64],
    cancel: &Cancel,
) -> Result<Vec<LlmUsageInterval>> {
    if !(2..=MAX_USAGE_INTERVALS + 1).contains(&bounds.len())
        || bounds.windows(2).any(|pair| pair[0] >= pair[1])
    {
        return Err(Error::Invalid("bounds"));
    }
    let last = bounds.len() - 1;
    let period = Period {
        from: Some(bounds[0]),
        to: Some(bounds[last]),
    };
    Ok(groups(db, period, &bounds[1..last], cancel)?.collect())
}

fn groups(
    db: Option<&Connection>,
    period: Period,
    interior: &[i64],
    cancel: &Cancel,
) -> Result<impl Iterator<Item = LlmUsageInterval>> {
    cancel.check()?;
    let mut totals = BTreeMap::new();
    if let Some(db) = db {
        let mut stmt = db.prepare(
            "SELECT started_at, stage, model_id, result = 'completed', batch, duration_ms,
                    input_tokens, output_tokens, cached_input_tokens, reasoning_output_tokens
             FROM llm_usage WHERE started_at BETWEEN ? AND ?",
        )?;
        // An open end includes i64::MAX. Even a saturated i64::MIN excludes all stored times.
        let last = period.to.map_or(i64::MAX, |end| end.saturating_sub(1));
        let mut rows = stmt.query([period.from.unwrap_or(0), last])?;
        while let Some(row) = rows.next()? {
            cancel.check()?;
            let started_at: i64 = row.get(0)?;
            let interval = interior.partition_point(|&bound| bound <= started_at);
            let stage = match row.get::<_, String>(1)?.as_str() {
                "reflection" => LlmUsageStage::Reflection,
                "consolidation" => LlmUsageStage::Consolidation,
                _ => return Err(Error::Invalid("stage")),
            };
            let key = (
                interval,
                stage,
                row.get::<_, String>(2)?,
                row.get::<_, bool>(3)?,
                row.get::<_, bool>(4)?,
            );
            let summary =
                totals
                    .entry(key)
                    .or_insert_with_key(|(_, stage, model_id, completed, batch)| LlmUsageSummary {
                        stage: *stage,
                        model_id: model_id.clone(),
                        completed: *completed,
                        batch: *batch,
                        calls: 0,
                        duration_ms: 0,
                        input_tokens: 0,
                        output_tokens: 0,
                        cached_input_tokens: 0,
                        reasoning_output_tokens: 0,
                    });
            summary.calls = summary.calls.saturating_add(1);
            let counts = [
                &mut summary.duration_ms,
                &mut summary.input_tokens,
                &mut summary.output_tokens,
                &mut summary.cached_input_tokens,
                &mut summary.reasoning_output_tokens,
            ];
            for (column, count) in (5..).zip(counts) {
                let value = row.get::<_, Option<i64>>(column)?.unwrap_or(0);
                let value = u64::try_from(value).map_err(|_| Error::Invalid("llm_usage"))?;
                *count = count.saturating_add(value);
            }
        }
    }
    cancel.check()?;
    Ok(totals
        .into_iter()
        .map(|((interval, ..), summary)| LlmUsageInterval { interval, summary }))
}
