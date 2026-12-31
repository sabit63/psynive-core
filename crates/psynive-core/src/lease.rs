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

/// Snapshot of an active learning reservation without its private token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LearningLeaseInfo {
    /// Stage holding the reservation.
    pub kind: ModelCallKind,
    /// Selected partner when the work is partner-specific.
    pub partner_id: Option<String>,
    /// Session selected for reflection, if applicable.
    pub session_id: Option<String>,
    /// Unix milliseconds.
    pub acquired_at: i64,
    /// Exclusive upper bound, in Unix milliseconds.
    pub expires_at: i64,
}

/// Identifies one acquisition even after its persona has been closed.
#[derive(Clone, PartialEq, Eq)]
pub struct LearningLeaseToken {
    token: String,
    generation: uuid::Uuid,
    manual_call_id: uuid::Uuid,
}

impl std::fmt::Debug for LearningLeaseToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LearningLeaseToken").finish_non_exhaustive()
    }
}

impl LearningLeaseToken {
    pub(crate) fn check(&self, db: &Connection) -> Result<()> {
        crate::check_generation(db, self.generation)
    }

    pub(crate) fn abort(&self, db: &Connection) -> Result<bool> {
        self.check(db)?;
        delete_learning_lease(db, &self.token)
    }
}

fn delete_learning_lease(db: &Connection, token: &str) -> Result<bool> {
    Ok(db.execute("DELETE FROM learning_lease WHERE token = ?", [token])? == 1)
}

/// Owned input and proof of acquisition, independent of the database handle.
pub struct LearningLease<M> {
    token: LearningLeaseToken,
    material: Box<M>,
    expires_at: i64,
}

impl<M> std::fmt::Debug for LearningLease<M> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LearningLease")
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

impl<M> LearningLease<M> {
    /// Keep this token to abort the lease with [`crate::SharedPersona::abort_learning_lease`].
    pub fn token(&self) -> LearningLeaseToken {
        self.token.clone()
    }

    /// Borrows the prepared input without consuming the lease.
    pub fn material(&self) -> &M {
        &self.material
    }

    /// Returns the exclusive expiry time in Unix milliseconds.
    pub fn expires_at(&self) -> i64 {
        self.expires_at
    }
}

pub(crate) struct VectorLease {
    generation: uuid::Uuid,
    token: String,
    ttl: Duration,
}

impl VectorLease {
    pub(crate) fn renew(&self, persona: &Persona) -> Result<()> {
        persona.with_lease_db(|db| {
            crate::check_generation(db, self.generation)?;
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

    pub(crate) fn release(&self, persona: &Persona) -> Result<()> {
        persona.try_with_lease_db(|db| {
            crate::check_generation(db, self.generation)?;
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

/// Reserved review input that can be generated after closing the persona.
pub type ReflectionLease = LearningLease<ReflectionMaterial>;
/// Reserved consolidation input that can be generated after closing the persona.
pub type ConsolidationLease = LearningLease<ConsolidationMaterial>;

/// Result of attempting to reserve a pending review.
#[derive(Debug)]
#[non_exhaustive]
pub enum AcquireReflection {
    /// The caller owns the prepared review until the lease is released or reclaimed.
    Acquired(ReflectionLease),
    /// Another reservation prevents acquisition.
    Leased {
        /// Stage holding the current reservation.
        kind: ModelCallKind,
        /// Exclusive expiry in Unix milliseconds.
        expires_at: i64,
    },
    /// No eligible pending review was found.
    Idle,
    /// The selected review cannot fit the request budget.
    InputTooLarge {
        /// Partner whose request exceeded the limit.
        partner_id: String,
        /// Session containing the oversized input.
        session_id: String,
        /// Traces selected before the size check failed.
        targets: Vec<TraceId>,
        /// Byte count required by the prepared request.
        required_bytes: usize,
    },
}

/// Result of attempting to reserve the next consolidation decision.
#[derive(Debug)]
#[non_exhaustive]
pub enum AcquireConsolidation {
    /// The caller owns the prepared decision until release or reclamation.
    Acquired(ConsolidationLease),
    /// Another reservation prevents acquisition.
    Leased {
        /// Stage holding the current reservation.
        kind: ModelCallKind,
        /// Exclusive expiry in Unix milliseconds.
        expires_at: i64,
    },
    /// No unanswered consolidation input is ready.
    Idle,
}

/// Snapshot of the next consolidation step. No work is reserved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ConsolidationStatus {
    /// No unanswered input is ready.
    Idle,
    /// The next input fits the supplied limit.
    Pending,
    /// The next input exceeds the supplied limit.
    InputTooLarge {
        /// Byte count required by the prepared request.
        required_bytes: usize,
        /// Supplied maximum request size in bytes.
        limit_bytes: u32,
    },
    /// Reflection or consolidation holds the lease until this Unix millisecond.
    Leased {
        /// Stage holding the current reservation.
        kind: ModelCallKind,
        /// Exclusive expiry in Unix milliseconds.
        expires_at: i64,
    },
}

/// A sent request with its API result and timing, retained across commit retries.
#[derive(Debug)]
pub struct GeneratedCall {
    pub(crate) response: std::result::Result<ReflectionReply, ApiError>,
    pub(crate) measurement: CallMeasurement,
}

/// Result to commit against a reserved request, including reasons for skipping generation.
#[derive(Debug)]
#[non_exhaustive]
pub enum LeaseOutcome {
    /// A sent request with its measurement. Use the corresponding `commit_*_attempt` method.
    /// Passing this to `commit_*_lease` returns `Error::Invalid("outcome")` and keeps the lease.
    /// [`Self::InvalidId`] releases the lease.
    /// Use [`Self::response`] to inspect the reply or error before committing.
    Generated(Box<GeneratedCall>),
    /// No request was sent. Commit releases the lease and returns [`Error::Invalid`].
    InvalidId(&'static str),
    /// One manual send per lease. Retry commits with the same lease, and
    /// acquire a new lease before sending another request.
    /// Manually supplied replies use the commit time, zero duration and provider `unknown`.
    Reply(ReflectionReply),
    /// Manually supplied errors use the same defaults as [`Self::Reply`].
    Failed(ApiError),
    /// The generator declined permission before sending.
    NotPermitted,
    /// Release without recording a call. The run reports `NotPermitted`.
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

/// A generated outcome bound to the material and token of one acquisition.
pub struct ConsolidationAttempt {
    pub(crate) lease: ConsolidationLease,
    outcome: LeaseOutcome,
}

impl ConsolidationAttempt {
    /// Borrows the reserved input used to produce this attempt.
    pub fn material(&self) -> &ConsolidationMaterial {
        self.lease.material()
    }

    /// Returns the response or reason generation was skipped, without committing it.
    pub fn outcome(&self) -> &LeaseOutcome {
        &self.outcome
    }

    /// `Some` for every sent call, including failed calls with unknown counts.
    pub fn usage(&self) -> Option<crate::TokenUsage> {
        self.outcome
            .response()
            .map(|result| result.map_or_else(|error| error.usage, |reply| reply.usage))
    }
}

impl ConsolidationLease {
    /// Generate outside the database lock. Commit with [`Psynive::commit_consolidation_attempt`].
    pub fn generate(
        self,
        generator: &dyn ReflectionGenerator,
        cancel: &Cancel,
    ) -> ConsolidationAttempt {
        let outcome = LeaseOutcome::generate(
            generator,
            CallRequest {
                kind: ModelCallKind::Consolidation,
                partner_id: None,
                request: self.material().request(),
            },
            cancel,
        );
        ConsolidationAttempt {
            lease: self,
            outcome,
        }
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
        if cancel.is_cancelled() {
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
        manual_call: Option<(&str, &LearningLeaseToken)>,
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
                let (model, token) = manual_call.ok_or(Error::Invalid("model_id"))?;
                manual = CallMeasurement::manual(model, token.manual_call_id);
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

    /// Checks for an active reflection or consolidation lease without reclaiming expired leases.
    ///
    /// `false` only means no unexpired lease is active at this instant. The holder
    /// of an expired token can still commit until the lease is reclaimed.
    /// For stable state, serialize access or compare
    /// [`Self::state_version`]
    /// before and after the operation to detect version changes.
    ///
    /// # Errors
    /// Fails if the lease cannot be read.
    pub fn has_active_learning_lease(&self) -> Result<bool> {
        Ok(self.active_lease()?.is_some())
    }

    pub(crate) fn active_lease(&self) -> Result<Option<LearningLeaseInfo>> {
        Self::read_active_lease(&self.db)
    }

    pub(super) fn read_active_lease(db: &Connection) -> Result<Option<LearningLeaseInfo>> {
        Self::active_lease_at(db, Self::lease_time(db)?)
    }

    fn active_lease_at(db: &Connection, now: i64) -> Result<Option<LearningLeaseInfo>> {
        let mut stmt = db.prepare(
            "SELECT kind, partner_id, session_id, acquired_at, expires_at FROM learning_lease
             WHERE acquired_at <= ?2 AND ?1 < expires_at",
        )?;
        let mut rows = stmt.query(lease_bounds(now))?;
        let Some(r) = rows.next()? else {
            return Ok(None);
        };
        Ok(Some(LearningLeaseInfo {
            kind: match r.get::<_, String>(0)?.as_str() {
                "reflection" => ModelCallKind::Reflection,
                "consolidation" => ModelCallKind::Consolidation,
                _ => return Err(Error::Invalid("kind")),
            },
            partner_id: r.get(1)?,
            session_id: r.get(2)?,
            acquired_at: r.get(3)?,
            expires_at: r.get(4)?,
        }))
    }

    // Psynive holds the exclusive memory.db lock throughout preparation and insertion.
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

    pub(crate) fn reclaim_vector_lease(&self) -> Result<Option<LearningLeaseInfo>> {
        // Retire an expired token before selection, even when the queue is idle.
        let now = Self::lease_time(&self.db)?;
        self.db.execute(
            "DELETE FROM vector_lease WHERE acquired_at > ?2 OR expires_at <= ?1",
            lease_bounds(now),
        )?;
        Self::active_vector_lease_at(&self.db, now)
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
        cancel.check()?;
        if let Some(info) = self.reclaim_vector_lease()? {
            return Ok(AcquireVector::Leased(info));
        }
        let Some(work) = self.prepare_vector_step(partner, embedding, cancel)? else {
            return Ok(AcquireVector::Idle);
        };
        let token = uuid::Uuid::new_v4().to_string();
        let now = Self::lease_time(&self.db)?;
        let expires_at = lease_expiry(now, ttl);
        let generation = crate::generation(&self.db)?;
        cancel.check()?;
        self.db.execute(
            "INSERT INTO vector_lease(id, token, partner_id, acquired_at, expires_at)
             VALUES (1, ?, ?, ?, ?)",
            params![token, partner, now, expires_at],
        )?;
        Ok(AcquireVector::Acquired {
            lease: VectorLease {
                generation,
                token,
                ttl,
            },
            work,
        })
    }

    fn insert_lease(
        &self,
        kind: ModelCallKind,
        partner: Option<&str>,
        session: Option<&str>,
        ttl: Duration,
        cancel: &Cancel,
    ) -> Result<(LearningLeaseToken, i64)> {
        let token = uuid::Uuid::new_v4().to_string();
        let now = Self::lease_time(&self.db)?;
        let expires_at = lease_expiry(now, ttl);
        let generation = crate::generation(&self.db)?;
        cancel.check()?;
        self.db.execute(
            "INSERT INTO learning_lease(id, kind, token, partner_id, session_id, acquired_at, expires_at)
             VALUES (1, ?, ?, ?, ?, ?, ?)",
            params![kind.as_str(), token, partner, session, now, expires_at],
        )?;
        Ok((
            LearningLeaseToken {
                token,
                generation,
                manual_call_id: uuid::Uuid::new_v4(),
            },
            expires_at,
        ))
    }

    /// Reserves a prepared reflection until another worker reclaims its token.
    ///
    /// # Errors
    /// Fails on cancellation, missing review material or a store error preparing or reserving
    /// the input.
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
        cancel.check()?;
        if let Some(info) = self.active_lease()? {
            return Ok(AcquireReflection::Leased {
                kind: info.kind,
                expires_at: info.expires_at,
            });
        }
        // Preparation can run recovery transactions. Retire the old token only
        // after preparation, in the same transaction as the new reservation.
        let prepared =
            self.prepare_reflection_step(|| input_limit_bytes, cancel, excluded_partners)?;
        let tx = Transaction::new_unchecked(&self.db, TransactionBehavior::Immediate)?;
        if let Some(info) = self.reclaim_lease()? {
            return Ok(AcquireReflection::Leased {
                kind: info.kind,
                expires_at: info.expires_at,
            });
        }
        let outcome = match prepared {
            None => AcquireReflection::Idle,
            Some(PreparedReflection::InputTooLarge {
                partner_id,
                session_id,
                targets,
                required_bytes,
            }) => AcquireReflection::InputTooLarge {
                partner_id,
                session_id,
                targets,
                required_bytes,
            },
            Some(PreparedReflection::Ready(material)) => {
                let (token, expires_at) = self.insert_lease(
                    ModelCallKind::Reflection,
                    Some(material.partner_id()),
                    Some(material.session_id()),
                    ttl,
                    cancel,
                )?;
                AcquireReflection::Acquired(ReflectionLease {
                    token,
                    material: Box::new(material),
                    expires_at,
                })
            }
        };
        cancel.check()?;
        tx.commit()?;
        Ok(outcome)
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
    ///
    /// # Errors
    /// Fails on cancellation, an oversized request or a store error preparing or reserving the
    /// decision.
    pub fn acquire_consolidation_lease(
        &self,
        input_limit_bytes: u32,
        ttl: Duration,
        cancel: &Cancel,
    ) -> Result<AcquireConsolidation> {
        cancel.check()?;
        if let Some(info) = self.active_lease()? {
            return Ok(AcquireConsolidation::Leased {
                kind: info.kind,
                expires_at: info.expires_at,
            });
        }
        let prepared = Self::check_consolidation_step(
            self.prepare_consolidation(cancel)?,
            || input_limit_bytes,
            cancel,
        )?;
        let tx = Transaction::new_unchecked(&self.db, TransactionBehavior::Immediate)?;
        if let Some(info) = self.reclaim_lease()? {
            return Ok(AcquireConsolidation::Leased {
                kind: info.kind,
                expires_at: info.expires_at,
            });
        }
        let Some(material) = prepared else {
            cancel.check()?;
            tx.commit()?;
            return Ok(AcquireConsolidation::Idle);
        };
        let (token, expires_at) =
            self.insert_lease(ModelCallKind::Consolidation, None, None, ttl, cancel)?;
        cancel.check()?;
        tx.commit()?;
        Ok(AcquireConsolidation::Acquired(ConsolidationLease {
            token,
            material: Box::new(material),
            expires_at,
        }))
    }

    /// Commit a manually supplied outcome. Expiry alone does not invalidate the reply.
    ///
    /// # Errors
    /// Fails for invalid call metadata or errors checking the reservation or persisting the
    /// result. [`LeaseOutcome::Generated`] returns `Error::Invalid("outcome")` and keeps
    /// the lease. Use [`Self::commit_reflection_attempt`] for generated calls.
    /// [`LeaseOutcome::InvalidId`] releases the lease and returns [`Error::Invalid`].
    pub fn commit_reflection_lease(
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

    /// Commit a manually supplied outcome. Expiry alone does not invalidate the reply.
    ///
    /// # Errors
    /// Fails for invalid call metadata or errors checking the reservation or persisting the
    /// result. [`LeaseOutcome::Generated`] returns `Error::Invalid("outcome")` and keeps
    /// the lease. Use [`Self::commit_consolidation_attempt`] for generated calls.
    /// [`LeaseOutcome::InvalidId`] releases the lease and returns [`Error::Invalid`].
    pub fn commit_consolidation_lease(
        &self,
        lease: &ConsolidationLease,
        outcome: &LeaseOutcome,
        model_id: &str,
    ) -> Result<ConsolidationRun> {
        self.finish_consolidation(
            lease.material(),
            Some(&lease.token),
            outcome,
            Some(model_id),
        )
    }

    /// Retry the same attempt after a storage error without repeating the call.
    /// A second commit after success reports lease loss for a reply and never duplicates usage.
    /// If cancelled before sending, release the lease and return the cancellation error.
    ///
    /// # Errors
    /// Fails on cancellation, invalid call metadata or failure to commit the decision and
    /// usage.
    pub fn commit_consolidation_attempt(
        &self,
        attempt: &ConsolidationAttempt,
    ) -> Result<ConsolidationRun> {
        let run = self.finish_consolidation(
            attempt.material(),
            Some(&attempt.lease.token),
            attempt.outcome(),
            None,
        )?;
        if matches!(attempt.outcome(), LeaseOutcome::Aborted) {
            return Err(memnive_core::Error::Cancelled.into());
        }
        Ok(run)
    }

    // A matching delete proves ownership and rolls back with the result on any error.
    // Synchronous run_*_step callers hold memory.db continuously and need no token.
    pub(crate) fn begin_learning_commit(
        &self,
        token: Option<&LearningLeaseToken>,
        outcome: &LeaseOutcome,
        manual_model: Option<&str>,
    ) -> Result<(Transaction<'_>, bool)> {
        let tx = Transaction::new_unchecked(&self.db, TransactionBehavior::Immediate)?;
        if let Some(token) = token {
            token.check(&tx)?;
        }
        match outcome {
            // Generated calls can only be committed with their original attempt.
            LeaseOutcome::Generated(_) if manual_model.is_some() => {
                return Err(Error::Invalid("outcome"));
            }
            // Generation was skipped. Release only this worker's reservation.
            LeaseOutcome::InvalidId(field) => {
                if let Some(token) = token {
                    delete_learning_lease(&tx, &token.token)?;
                    tx.commit()?;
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
        let owned = match token {
            Some(token) => delete_learning_lease(&tx, &token.token)?,
            None => true,
        };
        Ok((tx, owned))
    }
}
