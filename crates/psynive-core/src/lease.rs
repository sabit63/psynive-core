use crate::usage::{CallMeasurement, valid_usage_id};
use crate::{
    ApiError, CallRequest, Cancel, ConsolidationMaterial, ConsolidationRun, Error, ModelCallKind,
    Persona, PreparedReflection, Psynive, ReflectionAttempt, ReflectionGenerator,
    ReflectionMaterial, ReflectionReply, ReflectionRun, Result, TraceId,
};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use std::time::{Duration, Instant};

const CLOCK_SKEW_TOLERANCE_MS: i64 = 5_000;

fn lease_expiry(now: i64, ttl: Duration) -> i64 {
    now.saturating_add(i64::try_from(ttl.as_millis()).unwrap_or(i64::MAX))
}

fn lease_bounds(now: i64) -> [i64; 2] {
    [now, now.saturating_add(CLOCK_SKEW_TOLERANCE_MS)]
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LearningLeaseInfo {
    pub kind: ModelCallKind,
    pub partner_id: Option<String>,
    pub session_id: Option<String>,
    /// Unix milliseconds.
    pub acquired_at: i64,
    /// Exclusive upper bound, in Unix milliseconds.
    pub expires_at: i64,
}

/// Identifies one acquisition even after its persona has been closed.
#[derive(Clone, PartialEq, Eq)]
pub struct LearningLeaseToken(String);

impl std::fmt::Debug for LearningLeaseToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LearningLeaseToken").finish_non_exhaustive()
    }
}

impl LearningLeaseToken {
    pub(crate) fn abort(&self, db: &Connection) -> Result<bool> {
        delete_learning_lease(db, &self.0)
    }
}

fn delete_learning_lease(db: &Connection, token: &str) -> Result<bool> {
    Ok(db.execute("DELETE FROM learning_lease WHERE token = ?", [token])? == 1)
}

/// Owned input and proof of acquisition, independent of the database handle.
#[derive(Debug)]
pub struct LearningLease<M> {
    token: String,
    material: Box<M>,
    expires_at: i64,
}

impl<M> LearningLease<M> {
    /// Keep this token to abort the lease with [crate::SharedPersona::abort_learning_lease].
    pub fn token(&self) -> LearningLeaseToken {
        LearningLeaseToken(self.token.clone())
    }

    pub fn material(&self) -> &M {
        &self.material
    }

    pub fn expires_at(&self) -> i64 {
        self.expires_at
    }
}

pub(crate) struct VectorLease {
    token: String,
    ttl: Duration,
}

impl VectorLease {
    pub(crate) fn renew(&self, persona: &Persona) -> Result<()> {
        persona.with_lease_db(|db| {
            let expires_at = lease_expiry(Psynive::lease_time(db)?, self.ttl);
            if db.execute(
                "UPDATE vector_lease SET expires_at = ? WHERE token = ?",
                params![expires_at, self.token],
            )? == 0
            {
                return Err(Error::Leased);
            }
            Ok(())
        })
    }

    pub(crate) fn commit(
        &self,
        sdk: &Psynive,
        completed: &memnive_core::CompletedVectorStep,
    ) -> Result<memnive_core::VectorStepReport> {
        // The memory lock prevents a takeover between this check and persistence.
        if !sdk
            .db
            .prepare("SELECT 1 FROM vector_lease WHERE token = ?")?
            .exists([&self.token])?
        {
            return Err(Error::Leased);
        }
        sdk.commit_vector_step(completed)
    }

    pub(crate) fn release(self, persona: &Persona) -> Result<()> {
        persona.with_lease_db(|db| {
            db.execute("DELETE FROM vector_lease WHERE token = ?", [&self.token])?;
            Ok(())
        })
    }
}

pub(crate) enum AcquireVector<'a> {
    Acquired {
        lease: VectorLease,
        work: crate::context::VectorWork<'a>,
    },
    Leased(LearningLeaseInfo),
    Idle,
}

pub type ReflectionLease = LearningLease<ReflectionMaterial>;
pub type ConsolidationLease = LearningLease<ConsolidationMaterial>;

#[derive(Debug)]
pub enum AcquireReflection {
    Acquired(ReflectionLease),
    Leased {
        kind: ModelCallKind,
        expires_at: i64,
    },
    Idle,
    InputTooLarge {
        partner_id: String,
        session_id: String,
        targets: Vec<TraceId>,
        required_bytes: usize,
    },
}

#[derive(Debug)]
pub enum AcquireConsolidation {
    Acquired(ConsolidationLease),
    Leased {
        kind: ModelCallKind,
        expires_at: i64,
    },
    Idle,
}

/// Snapshot of the next consolidation step. No work is reserved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConsolidationStatus {
    /// No unanswered input is ready.
    Idle,
    /// The next input fits the supplied limit.
    Pending,
    /// The next input exceeds the supplied limit.
    InputTooLarge {
        required_bytes: usize,
        limit_bytes: u32,
    },
    /// Reflection or consolidation holds the lease until this Unix millisecond.
    Leased {
        kind: ModelCallKind,
        expires_at: i64,
    },
}

/// A sent request with its API result and timing, retained across commit retries.
#[derive(Debug)]
pub struct GeneratedCall {
    pub(crate) response: std::result::Result<ReflectionReply, ApiError>,
    pub(crate) measurement: CallMeasurement,
}

#[derive(Debug)]
pub enum LeaseOutcome {
    /// Returned by `ConsolidationLease::generate` for every sent request.
    /// Use [Self::response] to inspect the reply or error before committing.
    Generated(Box<GeneratedCall>),
    /// No request was sent. Commit releases the lease and returns [Error::Invalid].
    InvalidId(&'static str),
    /// Manually supplied replies use the commit time, zero duration and provider `unknown`.
    Reply(ReflectionReply),
    /// Manually supplied errors use the same defaults as [Self::Reply].
    Failed(ApiError),
    NotPermitted,
    /// Release without recording a call. The run reports NotPermitted.
    Aborted,
}

impl ReflectionLease {
    /// Generate outside the database lock. Allow two calls in the lease TTL
    /// when the budget permits a short check. Commit with `commit_reflection_attempt`.
    pub fn generate(
        self,
        generator: &dyn ReflectionGenerator,
        budget: std::num::NonZeroU32,
        cancel: &Cancel,
    ) -> ReflectionAttempt {
        ReflectionAttempt::generate(
            *self.material,
            Some(self.token),
            generator,
            budget.get() >= 2,
            cancel,
        )
    }
}

impl ConsolidationLease {
    /// Generate outside the database lock. Keep the lease for `commit_consolidation_lease`.
    pub fn generate(&self, generator: &dyn ReflectionGenerator, cancel: &Cancel) -> LeaseOutcome {
        LeaseOutcome::generate(
            generator,
            CallRequest {
                kind: ModelCallKind::Consolidation,
                partner_id: None,
                request: self.material().request(),
            },
            cancel,
        )
    }
}

impl LeaseOutcome {
    pub(crate) fn generate(
        generator: &dyn ReflectionGenerator,
        call: CallRequest<'_>,
        cancel: &Cancel,
    ) -> Self {
        if cancel.is_cancelled() {
            return Self::Aborted;
        }
        let provider = generator.provider_id();
        let model = generator.model_id();
        if !valid_usage_id(provider) {
            return Self::InvalidId("provider_id");
        }
        if !valid_usage_id(model) {
            return Self::InvalidId("model_id");
        }
        let permitted = generator.permit(&call);
        if call.kind == ModelCallKind::Reflection && cancel.is_cancelled() {
            return Self::Aborted;
        }
        if !permitted {
            return Self::NotPermitted;
        }
        let mut measurement = CallMeasurement::start(provider, model);
        let start = Instant::now();
        let response = generator.generate(call.request, cancel);
        measurement.duration_ms = i64::try_from(start.elapsed().as_millis()).unwrap_or(i64::MAX);
        Self::Generated(Box::new(GeneratedCall {
            response,
            measurement,
        }))
    }

    /// The API response, or `None` if no request was sent.
    pub fn response(&self) -> Option<std::result::Result<&ReflectionReply, &ApiError>> {
        match self {
            Self::Generated(call) => Some(call.response.as_ref()),
            Self::Reply(reply) => Some(Ok(reply)),
            Self::Failed(error) => Some(Err(error)),
            Self::InvalidId(_) | Self::NotPermitted | Self::Aborted => None,
        }
    }

    pub(crate) fn record(
        &self,
        db: &Connection,
        stage: crate::LlmUsageStage,
        partner: Option<&str>,
        manual_model: Option<&str>,
        outcome: &str,
    ) -> Result<Option<i64>> {
        let Some(response) = self.response() else {
            return Ok(None);
        };
        let response = response.map(|reply| reply.usage).map_err(|error| *error);
        let manual;
        let measurement = match self {
            Self::Generated(call) => &call.measurement,
            _ => {
                manual = CallMeasurement::start(
                    "unknown",
                    manual_model.ok_or(Error::Invalid("model_id"))?,
                );
                &manual
            }
        };
        measurement.record(db, stage, partner, response, outcome)
    }
}

impl Psynive {
    fn lease_time(db: &Connection) -> Result<i64> {
        Ok(db.query_row(
            "SELECT CAST(round(unixepoch('subsec') * 1000) AS INTEGER)",
            [],
            |r| r.get(0),
        )?)
    }

    pub(crate) fn active_lease(&self) -> Result<Option<LearningLeaseInfo>> {
        Self::read_active_lease(&self.db)
    }

    pub(super) fn read_active_lease(db: &Connection) -> Result<Option<LearningLeaseInfo>> {
        Self::active_lease_at(db, Self::lease_time(db)?)
    }

    fn active_lease_at(db: &Connection, now: i64) -> Result<Option<LearningLeaseInfo>> {
        Ok(db
            .query_row(
                "SELECT kind, partner_id, session_id, acquired_at, expires_at FROM learning_lease
                 WHERE acquired_at <= ?2 AND ?1 < expires_at",
                lease_bounds(now),
                |r| {
                    Ok(LearningLeaseInfo {
                        kind: match r.get_ref(0)?.as_str()? {
                            "reflection" => ModelCallKind::Reflection,
                            _ => ModelCallKind::Consolidation,
                        },
                        partner_id: r.get(1)?,
                        session_id: r.get(2)?,
                        acquired_at: r.get(3)?,
                        expires_at: r.get(4)?,
                    })
                },
            )
            .optional()?)
    }

    // Psynive holds the exclusive memory.db lock throughout preparation and insertion.
    // Reclaim before preparation so even idle and failed attempts retire stale tokens.
    fn reclaim_lease(&self) -> Result<Option<LearningLeaseInfo>> {
        self.reclaim_lease_at(Self::lease_time(&self.db)?)
    }

    pub(crate) fn reclaim_lease_at(&self, now: i64) -> Result<Option<LearningLeaseInfo>> {
        self.db.execute(
            "DELETE FROM learning_lease WHERE acquired_at > ?2 OR expires_at <= ?1",
            lease_bounds(now),
        )?;
        Self::active_lease_at(&self.db, now)
    }

    pub(crate) fn ensure_unleased(&self) -> Result<()> {
        if self.reclaim_lease()?.is_some() {
            return Err(Error::Leased);
        }
        Ok(())
    }

    pub(crate) fn active_vector_lease(db: &Connection) -> Result<Option<LearningLeaseInfo>> {
        Self::active_vector_lease_at(db, Self::lease_time(db)?)
    }

    fn active_vector_lease_at(db: &Connection, now: i64) -> Result<Option<LearningLeaseInfo>> {
        Ok(db
            .query_row(
                "SELECT partner_id, acquired_at, expires_at FROM vector_lease
                 WHERE acquired_at <= ?2 AND ?1 < expires_at",
                lease_bounds(now),
                |row| {
                    Ok(LearningLeaseInfo {
                        kind: ModelCallKind::Vector,
                        partner_id: row.get(0)?,
                        session_id: None,
                        acquired_at: row.get(1)?,
                        expires_at: row.get(2)?,
                    })
                },
            )
            .optional()?)
    }

    // All partners can select the same global background. Serialize selection
    // and reservation under the memory lock, independently of generation.
    pub(crate) fn acquire_vector_lease<'a>(
        &self,
        partner: &str,
        embedding: &crate::Embedding<'a>,
        ttl: Duration,
        cancel: &Cancel,
    ) -> Result<AcquireVector<'a>> {
        // Retire an expired token before selection, even when the queue is idle.
        let now = Self::lease_time(&self.db)?;
        self.db.execute(
            "DELETE FROM vector_lease WHERE acquired_at > ?2 OR expires_at <= ?1",
            lease_bounds(now),
        )?;
        if let Some(info) = Self::active_vector_lease_at(&self.db, now)? {
            return Ok(AcquireVector::Leased(info));
        }
        let Some(work) = self.prepare_vector_step(partner, embedding, cancel)? else {
            return Ok(AcquireVector::Idle);
        };
        let token = uuid::Uuid::new_v4().to_string();
        let now = Self::lease_time(&self.db)?;
        let expires_at = lease_expiry(now, ttl);
        self.db.execute(
            "INSERT INTO vector_lease(id, token, partner_id, acquired_at, expires_at)
             VALUES (1, ?, ?, ?, ?)",
            params![token, partner, now, expires_at],
        )?;
        Ok(AcquireVector::Acquired {
            lease: VectorLease { token, ttl },
            work,
        })
    }

    fn insert_lease(
        &self,
        kind: ModelCallKind,
        partner: Option<&str>,
        session: Option<&str>,
        ttl: Duration,
    ) -> Result<(String, i64)> {
        let token = uuid::Uuid::new_v4().to_string();
        let now = Self::lease_time(&self.db)?;
        let expires_at = lease_expiry(now, ttl);
        self.db.execute(
            "INSERT INTO learning_lease(id, kind, token, partner_id, session_id, acquired_at, expires_at)
             VALUES (1, ?, ?, ?, ?, ?, ?)",
            params![kind.as_str(), token, partner, session, now, expires_at],
        )?;
        Ok((token, expires_at))
    }

    /// Reserves a prepared reflection until another worker reclaims its token.
    pub fn acquire_reflection_lease(
        &self,
        input_limit_bytes: u32,
        ttl: Duration,
        cancel: &Cancel,
    ) -> Result<AcquireReflection> {
        self.acquire_reflection_excluding(input_limit_bytes, ttl, cancel, &[])
    }

    pub(crate) fn acquire_reflection_excluding(
        &self,
        input_limit_bytes: u32,
        ttl: Duration,
        cancel: &Cancel,
        excluded_partners: &[&str],
    ) -> Result<AcquireReflection> {
        if let Some(info) = self.reclaim_lease()? {
            return Ok(AcquireReflection::Leased {
                kind: info.kind,
                expires_at: info.expires_at,
            });
        }
        match self.prepare_reflection_step(|| input_limit_bytes, cancel, excluded_partners)? {
            None => Ok(AcquireReflection::Idle),
            Some(PreparedReflection::InputTooLarge {
                partner_id,
                session_id,
                targets,
                required_bytes,
            }) => Ok(AcquireReflection::InputTooLarge {
                partner_id,
                session_id,
                targets,
                required_bytes,
            }),
            Some(PreparedReflection::Ready(material)) => {
                let (token, expires_at) = self.insert_lease(
                    ModelCallKind::Reflection,
                    Some(material.partner_id()),
                    Some(material.session_id()),
                    ttl,
                )?;
                Ok(AcquireReflection::Acquired(ReflectionLease {
                    token,
                    material: Box::new(material),
                    expires_at,
                }))
            }
        }
    }

    /// Checks readiness without writing, reclaiming expired leases or calling a model.
    /// Acquisition rechecks the state, which may change after this call.
    ///
    /// # Errors
    /// Returns an error on cancellation or if the persona or its input cannot be read.
    pub fn consolidation_status(
        &self,
        input_limit_bytes: u32,
        cancel: &Cancel,
    ) -> Result<ConsolidationStatus> {
        cancel.check()?;
        if let Some(info) = self.active_lease()? {
            return Ok(ConsolidationStatus::Leased {
                kind: info.kind,
                expires_at: info.expires_at,
            });
        }
        match Self::check_consolidation_step(
            self.read_consolidation()?,
            || input_limit_bytes,
            cancel,
        ) {
            Ok(None) => Ok(ConsolidationStatus::Idle),
            Ok(Some(_)) => Ok(ConsolidationStatus::Pending),
            Err(Error::ConsolidationInputTooLarge {
                required_bytes,
                limit_bytes,
            }) => Ok(ConsolidationStatus::InputTooLarge {
                required_bytes,
                limit_bytes,
            }),
            Err(error) => Err(error),
        }
    }

    /// Shares the persona's single lease with reflection.
    pub fn acquire_consolidation_lease(
        &self,
        input_limit_bytes: u32,
        ttl: Duration,
        cancel: &Cancel,
    ) -> Result<AcquireConsolidation> {
        if let Some(info) = self.reclaim_lease()? {
            return Ok(AcquireConsolidation::Leased {
                kind: info.kind,
                expires_at: info.expires_at,
            });
        }
        let Some(material) = Self::check_consolidation_step(
            self.prepare_consolidation(cancel)?,
            || input_limit_bytes,
            cancel,
        )?
        else {
            return Ok(AcquireConsolidation::Idle);
        };
        let (token, expires_at) =
            self.insert_lease(ModelCallKind::Consolidation, None, None, ttl)?;
        Ok(AcquireConsolidation::Acquired(ConsolidationLease {
            token,
            material: Box::new(material),
            expires_at,
        }))
    }

    /// Commit once per generated outcome. Expiry alone does not invalidate the reply.
    pub fn commit_reflection_lease(
        &self,
        lease: &ReflectionLease,
        outcome: LeaseOutcome,
        model_id: &str,
    ) -> Result<ReflectionRun> {
        self.commit_reflection_ref(lease, &outcome, model_id)
    }

    pub(crate) fn commit_reflection_ref(
        &self,
        lease: &ReflectionLease,
        outcome: &LeaseOutcome,
        model_id: &str,
    ) -> Result<ReflectionRun> {
        self.finish_reflection(
            lease.material(),
            Some(&lease.token),
            outcome,
            Some(model_id),
            None,
        )
    }

    /// Commit once per generated outcome. Expiry alone does not invalidate the reply.
    /// Generated calls carry their own model ID. `model_id` is for manually supplied outcomes.
    pub fn commit_consolidation_lease(
        &self,
        lease: &ConsolidationLease,
        outcome: LeaseOutcome,
        model_id: &str,
    ) -> Result<ConsolidationRun> {
        self.commit_consolidation_ref(lease, &outcome, model_id)
    }

    pub(crate) fn commit_consolidation_ref(
        &self,
        lease: &ConsolidationLease,
        outcome: &LeaseOutcome,
        model_id: &str,
    ) -> Result<ConsolidationRun> {
        self.finish_consolidation(lease.material(), Some(&lease.token), outcome, model_id)
    }

    // A matching delete proves ownership and rolls back with the result on any error.
    // Synchronous run_*_step callers hold memory.db continuously and need no token.
    pub(crate) fn begin_learning_commit(
        &self,
        token: Option<&str>,
        outcome: &LeaseOutcome,
        manual_model: Option<&str>,
    ) -> Result<(Transaction<'_>, bool)> {
        match outcome {
            // Generation was skipped. Release only this worker's reservation.
            LeaseOutcome::InvalidId(field) => {
                if let Some(token) = token {
                    delete_learning_lease(&self.db, token)?;
                }
                return Err(Error::Invalid(field));
            }
            // Keep the lease so the caller can correct its model ID and retry.
            LeaseOutcome::Reply(_) | LeaseOutcome::Failed(_)
                if !manual_model.is_some_and(valid_usage_id) =>
            {
                return Err(Error::Invalid("model_id"));
            }
            _ => {}
        }
        let tx = Transaction::new_unchecked(&self.db, TransactionBehavior::Immediate)?;
        let owned = match token {
            Some(token) => delete_learning_lease(&tx, token)?,
            None => true,
        };
        Ok((tx, owned))
    }
}
