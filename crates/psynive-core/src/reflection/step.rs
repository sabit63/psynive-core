use super::{
    CallRequest, ModelCallKind, PreparedReflection, ProbeOutcome, ReflectionAttempt,
    ReflectionFailure, ReflectionGenerator, ReflectionInputRejected, ReflectionMaterial,
    ReflectionProbe, ReflectionRequest, ReflectionResult, ReflectionRun, ReflectionStatus,
    ReflectionTooLarge,
};
use crate::{
    ApiError, ApiErrorKind, ApplyOutcome, Cancel, Error, LeaseOutcome, Psynive, Rejection, Result,
    TokenUsage,
};

// Discard the probe text immediately, retaining only its accounting data.
pub(crate) enum ProbeAttempt {
    InvalidId(&'static str),
    Skipped(ProbeOutcome),
    Sent {
        measurement: crate::usage::CallMeasurement,
        response: std::result::Result<TokenUsage, ApiError>,
    },
}

impl ProbeAttempt {
    fn outcome(&self) -> Result<ProbeOutcome> {
        Ok(match self {
            Self::InvalidId(field) => return Err(Error::Invalid(field)),
            Self::Skipped(reason) => reason.clone(),
            Self::Sent { response, .. } => {
                response.map_or_else(ProbeOutcome::Failed, ProbeOutcome::Responded)
            }
        })
    }
}

impl ReflectionAttempt {
    pub(crate) fn into_not_permitted(self) -> ReflectionRun {
        ReflectionRun {
            partner_id: self.material.partner_id,
            session_id: self.material.session_id,
            targets: self.material.targets,
            usage: TokenUsage::default(),
            probe: None,
            result: ReflectionResult::NotPermitted,
        }
    }

    pub(crate) fn generate(
        material: ReflectionMaterial,
        token: Option<crate::LearningLeaseToken>,
        generator: &dyn ReflectionGenerator,
        allow_probe: bool,
        cancel: &Cancel,
    ) -> Self {
        let send = |request: &ReflectionRequest| {
            LeaseOutcome::generate(
                generator,
                CallRequest {
                    kind: ModelCallKind::Reflection,
                    partner_id: Some(material.partner_id()),
                    request,
                },
                cancel,
            )
        };
        let primary = send(material.request());
        let probe = if matches!(
            primary.response(),
            Some(Err(ApiError {
                kind: ApiErrorKind::HttpStatus(400 | 413 | 422),
                ..
            }))
        ) {
            Some(if cancel.is_cancelled() {
                ProbeAttempt::Skipped(ProbeOutcome::Aborted)
            } else if !allow_probe {
                ProbeAttempt::Skipped(ProbeOutcome::BudgetExhausted)
            } else {
                let request = ReflectionRequest {
                    input: "psynive".into(),
                    ..material.request
                };
                match send(&request) {
                    LeaseOutcome::Generated(call) => ProbeAttempt::Sent {
                        measurement: call.measurement,
                        response: call.response.map(|reply| reply.usage),
                    },
                    LeaseOutcome::InvalidId(field) => ProbeAttempt::InvalidId(field),
                    LeaseOutcome::NotPermitted => ProbeAttempt::Skipped(ProbeOutcome::NotPermitted),
                    LeaseOutcome::Aborted => ProbeAttempt::Skipped(ProbeOutcome::Aborted),
                    LeaseOutcome::Reply(_) | LeaseOutcome::Failed(_) => {
                        unreachable!("generated calls carry measurements")
                    }
                }
            })
        } else {
            None
        };
        Self {
            material,
            token,
            primary,
            probe,
        }
    }
}

impl Psynive {
    /// Returns all pending work, failure counts, input sizes and provider rejections.
    ///
    /// # Errors
    /// Fails if pending releases cannot finish or the review and lease records cannot be read.
    pub fn reflection_status(&self) -> Result<ReflectionStatus> {
        self.finish_releases(&Cancel::new())?;
        let tx = self.db.unchecked_transaction()?;
        let pending_traces = tx.query_row(
            &format!(
                "SELECT count(*) FROM {} WHERE reviewed_at IS NULL",
                self.text_traces()
            ),
            [],
            |row| crate::read_usize(row, 0),
        )?;
        let failures = tx
            .prepare("SELECT partner_id, failures FROM reflection_failure ORDER BY partner_id")?
            .query_map([], |row| {
                Ok(ReflectionFailure {
                    partner_id: row.get(0)?,
                    failures: row.get(1)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        let too_large = tx
            .prepare(
                "SELECT partner_id, required_bytes FROM reflection_too_large ORDER BY partner_id",
            )?
            .query_map([], |row| {
                Ok(ReflectionTooLarge {
                    partner_id: row.get(0)?,
                    required_bytes: crate::read_usize(row, 1)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        let input_rejected = tx
            .prepare(
                "SELECT partner_id, session_id, http_status, model_id, input_limit_bytes, marked_at
                 FROM reflection_input_rejected ORDER BY partner_id",
            )?
            .query_map([], |row| {
                Ok(ReflectionInputRejected {
                    partner_id: row.get(0)?,
                    session_id: row.get(1)?,
                    http_status: row.get(2)?,
                    model_id: row.get(3)?,
                    input_limit_bytes: row.get(4)?,
                    marked_at: row.get(5)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        let lease = self.active_lease()?;
        tx.commit()?;
        Ok(ReflectionStatus {
            lease,
            pending_traces,
            failures,
            too_large,
            input_rejected,
        })
    }

    /// Returns whether any failure count, input size or input rejection was removed for this partner.
    ///
    /// # Errors
    /// Fails for an invalid partner ID or a database update error.
    pub fn clear_reflection_failures(&self, partner_id: &str) -> Result<bool> {
        crate::validate_id("partner_id", partner_id)?;
        let tx = self.db.unchecked_transaction()?;
        let removed = self.clear_reflection_records(partner_id)?;
        tx.commit()?;
        Ok(removed)
    }

    /// Callers hold the transaction.
    pub(crate) fn clear_reflection_records(&self, partner_id: &str) -> Result<bool> {
        let failures = self.db.execute(
            "DELETE FROM reflection_failure WHERE partner_id = ?",
            [partner_id],
        )?;
        let too_large = self.db.execute(
            "DELETE FROM reflection_too_large WHERE partner_id = ?",
            [partner_id],
        )?;
        let rejected = self.clear_input_rejection(partner_id)?;
        Ok(failures > 0 || too_large > 0 || rejected)
    }

    pub(crate) fn clear_input_rejection(&self, partner_id: &str) -> Result<bool> {
        Ok(self.db.execute(
            "DELETE FROM reflection_input_rejected WHERE partner_id = ?",
            [partner_id],
        )? > 0)
    }

    fn record_reflection_too_large(
        &self,
        partner_id: &str,
        required_bytes: usize,
        base_version: u64,
    ) -> Result<()> {
        self.db.execute(
            "INSERT INTO reflection_too_large(partner_id, required_bytes)
             SELECT ?, ? FROM persona WHERE id = 1 AND state_version = ?
             ON CONFLICT(partner_id) DO UPDATE SET required_bytes = excluded.required_bytes",
            rusqlite::params![partner_id, required_bytes as i64, base_version as i64],
        )?;
        Ok(())
    }

    fn record_reflection_failure(&self, partner_id: &str, base_version: u64) -> Result<()> {
        self.db.execute(
            "INSERT INTO reflection_failure(partner_id, failures)
             SELECT ?, 1 FROM persona WHERE id = 1 AND state_version = ?
             ON CONFLICT(partner_id) DO UPDATE SET failures = failures + 1",
            rusqlite::params![partner_id, base_version as i64],
        )?;
        Ok(())
    }

    /// Reviews the oldest pending session, skipping partners blocked by failures, size or input rejection.
    /// Returns `None` when no eligible traces remain.
    /// Concurrent forgetting can cause a missing original or a stale proposal.
    /// Neither failure applies any changes from this step.
    /// Returns [`Error::Leased`] if this persona has an active learning lease.
    ///
    /// # Errors
    /// Fails on an active lease, cancellation, invalid generator identifiers or failure to read
    /// or commit review state.
    pub fn run_reflection_step(
        &self,
        generator: &dyn ReflectionGenerator,
        cancel: &Cancel,
    ) -> Result<Option<ReflectionRun>> {
        cancel.check()?;
        self.ensure_unleased()?;
        let Some(prepared) =
            self.prepare_reflection_step(|| generator.input_limit_bytes(), cancel, &[])?
        else {
            return Ok(None);
        };
        let material = match prepared {
            PreparedReflection::InputTooLarge {
                partner_id,
                session_id,
                targets,
                required_bytes,
            } => {
                return Ok(Some(ReflectionRun {
                    partner_id,
                    session_id,
                    targets,
                    usage: TokenUsage::default(),
                    probe: None,
                    result: ReflectionResult::InputTooLarge { required_bytes },
                }));
            }
            PreparedReflection::Ready(material) => material,
        };
        let attempt = ReflectionAttempt::generate(material, None, generator, true, cancel);
        self.commit_reflection_attempt(&attempt).map(Some)
    }

    /// Retry the same attempt after a storage error without repeating the call.
    /// On cancellation before a call, first release the lease
    /// and persist any original call that already completed.
    ///
    /// # Errors
    /// Fails on cancellation, invalid call metadata or a store error during commit.
    pub fn commit_reflection_attempt(&self, attempt: &ReflectionAttempt) -> Result<ReflectionRun> {
        let run = self.finish_reflection(
            &attempt.material,
            attempt.token.as_ref(),
            &attempt.primary,
            None,
            attempt.probe.as_ref(),
        )?;
        if matches!(attempt.primary, LeaseOutcome::Aborted)
            || matches!(run.probe.as_deref(), Some(ProbeOutcome::Aborted))
        {
            return Err(memnive_core::Error::Cancelled.into());
        }
        Ok(run)
    }

    pub(crate) fn prepare_reflection_step(
        &self,
        input_limit_bytes: impl FnOnce() -> u32,
        cancel: &Cancel,
        excluded_partners: &[&str],
    ) -> Result<Option<PreparedReflection>> {
        self.finish_releases(cancel)?;
        let base_version = self.state_version()?;
        let seed = self.seed()?;
        cancel.check()?;
        let input_limit_bytes = input_limit_bytes();
        let batch = self.pending_batch(input_limit_bytes, excluded_partners)?;
        let Some(first) = batch.first() else {
            return Ok(None);
        };
        let prepared = self.build_reflection_material(
            first,
            &batch,
            input_limit_bytes,
            base_version,
            seed,
            cancel,
        )?;
        match &prepared {
            PreparedReflection::InputTooLarge { required_bytes, .. } => {
                self.record_reflection_too_large(&first.partner_id, *required_bytes, base_version)?;
            }
            PreparedReflection::Ready(_) => {
                self.db.execute(
                    "DELETE FROM reflection_too_large WHERE partner_id = ?
                     AND EXISTS(SELECT 1 FROM persona WHERE id = 1 AND state_version = ?)",
                    rusqlite::params![first.partner_id, base_version as i64],
                )?;
                cancel.check()?;
            }
        }
        Ok(Some(prepared))
    }

    // Called inside the same transaction as the original failed call.
    fn finish_probe(
        &self,
        material: &ReflectionMaterial,
        owned: bool,
        link: ReflectionProbe,
        probe: &ProbeAttempt,
    ) -> Result<ReflectionResult> {
        let original = ReflectionResult::Failed(ApiErrorKind::HttpStatus(link.original_status));
        let ProbeAttempt::Sent {
            measurement,
            response,
        } = probe
        else {
            return Ok(original);
        };
        let (label, result) = match response {
            Ok(_) => {
                let result = if owned {
                    self.mark_input_rejected(material, &measurement.model_id, link.original_status)?
                } else {
                    ReflectionResult::Rejected(Rejection::LeaseLost)
                };
                ("rejected", result)
            }
            Err(error) => {
                let result = if error.kind == ApiErrorKind::Cancelled {
                    ReflectionResult::Failed(ApiErrorKind::Cancelled)
                } else {
                    original
                };
                ("failed", result)
            }
        };
        let Some(call_id) = measurement.record(
            &self.db,
            crate::LlmUsageStage::Reflection,
            Some(material.partner_id()),
            *response,
            label,
        )?
        else {
            return Ok(result);
        };
        self.db.execute(
            "INSERT INTO reflection_probe(call_id, original_call_id, original_status) VALUES (?, ?, ?)",
            rusqlite::params![call_id, link.original_call_id, link.original_status],
        )?;
        Ok(result)
    }

    fn mark_input_rejected(
        &self,
        material: &ReflectionMaterial,
        model: &str,
        status: u16,
    ) -> Result<ReflectionResult> {
        let actual = self.state_version()?;
        if actual != material.base_version {
            return Ok(ReflectionResult::Rejected(Rejection::StaleVersion {
                expected: material.base_version,
                actual,
            }));
        }
        // Saving a turn does not advance the version. Rebuild without changing
        // selection records, even if cancellation raced a completed response.
        match self.prepare_reflection(
            material.partner_id(),
            material.input_limit_bytes,
            &Cancel::new(),
        ) {
            Ok(Some(PreparedReflection::Ready(ref fresh))) if fresh == material => {}
            Ok(_) | Err(Error::UtteranceMissing) => {
                return Ok(ReflectionResult::Rejected(Rejection::StaleMaterial));
            }
            Err(error) => return Err(error),
        }
        self.db.execute(
            "INSERT INTO reflection_input_rejected(partner_id, session_id, http_status, model_id, input_limit_bytes, marked_at)
             VALUES (?, ?, ?, ?, ?, CAST(round(unixepoch('subsec') * 1000) AS INTEGER))",
            rusqlite::params![material.partner_id, material.session_id, status, model, material.input_limit_bytes],
        )?;
        Ok(ReflectionResult::InputRejected(status))
    }

    pub(crate) fn finish_reflection(
        &self,
        material: &ReflectionMaterial,
        token: Option<&crate::LearningLeaseToken>,
        outcome: &LeaseOutcome,
        manual_model: Option<&str>,
        probe: Option<&ProbeAttempt>,
    ) -> Result<ReflectionRun> {
        let (mut tx, owned) = self.begin_learning_commit(token, outcome, manual_model)?;
        let (usage, mut result) = match outcome.response() {
            None => (TokenUsage::default(), ReflectionResult::NotPermitted),
            Some(Err(error)) => (error.usage, ReflectionResult::Failed(error.kind)),
            Some(Ok(reply)) if !owned => (
                reply.usage,
                ReflectionResult::Rejected(Rejection::LeaseLost),
            ),
            Some(Ok(reply)) => {
                let result = match material.proposal(&reply.text) {
                    Err(reason) => ReflectionResult::Invalid(reason),
                    Ok(proposal) => {
                        // An operation can fail after earlier writes. Keep only the rejection record.
                        let savepoint = tx.savepoint()?;
                        match self.apply_in_transaction(&savepoint, &proposal, material.piece)? {
                            ApplyOutcome::Rejected(reason) => {
                                savepoint.finish()?;
                                ReflectionResult::Rejected(reason)
                            }
                            ApplyOutcome::Applied { created } => {
                                savepoint.commit()?;
                                if proposal.operations.is_empty() {
                                    ReflectionResult::NoProposal
                                } else {
                                    ReflectionResult::Applied { proposal, created }
                                }
                            }
                        }
                    }
                };
                (reply.usage, result)
            }
        };
        // Account for each send independently of whether its result can be applied.
        let label = match &result {
            ReflectionResult::Applied { .. } => Some("applied"),
            ReflectionResult::NoProposal => Some("no_proposal"),
            ReflectionResult::Rejected(_) => Some("rejected"),
            ReflectionResult::Invalid(_) => Some("invalid"),
            ReflectionResult::Failed(_) => Some("failed"),
            ReflectionResult::NotPermitted => None,
            ReflectionResult::InputTooLarge { .. } | ReflectionResult::InputRejected(_) => {
                unreachable!()
            }
        };
        if let Some(label) = label {
            let original_call_id = outcome.record(
                &self.db,
                crate::LlmUsageStage::Reflection,
                Some(material.partner_id()),
                manual_model.zip(token),
                label,
            )?;
            if let (
                ReflectionResult::Failed(ApiErrorKind::HttpStatus(status)),
                Some(probe),
                Some(original_call_id),
            ) = (&result, probe, original_call_id)
            {
                let link = ReflectionProbe {
                    original_call_id,
                    original_status: *status,
                };
                result = self.finish_probe(material, owned, link, probe)?;
            }
        }
        let count_failure = match &result {
            ReflectionResult::Rejected(
                Rejection::StaleVersion { .. } | Rejection::StaleMaterial | Rejection::LeaseLost,
            ) => false,
            ReflectionResult::Invalid(_) | ReflectionResult::Rejected(_) => true,
            // An empty answer can still consume the entire output budget.
            ReflectionResult::Failed(ApiErrorKind::InvalidResponse) => {
                owned && usage.output_tokens.is_some()
            }
            _ => false,
        };
        if count_failure {
            self.record_reflection_failure(material.partner_id(), material.base_version)?;
        }
        tx.commit()?;
        Ok(ReflectionRun {
            partner_id: material.partner_id.clone(),
            session_id: material.session_id.clone(),
            targets: material.targets.clone(),
            usage,
            // A bad probe ID must not roll back a primary request already sent.
            probe: probe.map(ProbeAttempt::outcome).transpose()?.map(Box::new),
            result,
        })
    }
}
