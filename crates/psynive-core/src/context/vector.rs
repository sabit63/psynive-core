use crate::{ApiError, Cancel, Embedding, Error, Psynive, Result, validate_id};
use memnive_core::{
    CompletedVectorStep, PreparedVectorStep, ScopeId, VectorPolicy, VectorStepOutcome,
    VectorStepReport, VectorSubject,
};
use std::cell::Cell;

/// Work performed by one embedding step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VectorReport {
    /// True if no embedding batch was prepared.
    pub idle: bool,
    /// Embedding calls made for the batch.
    pub calls: u32,
    /// Vectors successfully persisted.
    pub saved: u32,
    /// Records marked failed, excluding failures of the whole batch.
    pub failed: usize,
    /// Provider failure for the batch, if any.
    pub api_error: Option<ApiError>,
}

impl VectorReport {
    fn idle() -> Self {
        Self {
            idle: true,
            calls: 0,
            saved: 0,
            failed: 0,
            api_error: None,
        }
    }

    pub(crate) fn from_report(batch: VectorStepReport) -> Self {
        let mut report = Self {
            idle: false,
            calls: batch.calls,
            ..Self::idle()
        };
        match batch.outcome {
            VectorStepOutcome::Saved { saved, marked } => {
                report.saved = saved;
                report.failed = marked.len();
            }
            VectorStepOutcome::ApiFailed(error) => report.api_error = Some(error),
            VectorStepOutcome::Stale | VectorStepOutcome::NotAdmitted => {}
        }
        report
    }
}

pub(crate) struct VectorWork<'a> {
    prepared: PreparedVectorStep,
    embedder: &'a dyn crate::Embedder,
    conversation: Option<ScopeId>,
}

impl VectorWork<'_> {
    pub(crate) fn embed(self, cancel: &Cancel) -> Result<CompletedVectorStep> {
        self.embed_with_renewal(cancel, || Ok(()))
    }

    pub(crate) fn embed_with_renewal(
        self,
        cancel: &Cancel,
        renew: impl Fn() -> Result<()>,
    ) -> Result<CompletedVectorStep> {
        let first = Cell::new(true);
        let failure = Cell::new(None);
        let admit = |scope, subject| {
            // Only background scopes may supply claims and entities.
            if subject != VectorSubject::Memory && Some(scope) == self.conversation {
                return false;
            }
            // A split batch or provider check has its own HTTP timeout.
            if !first.replace(false)
                && let Err(error) = renew()
            {
                failure.set(Some(error));
                return false;
            }
            true
        };
        let completed = self.prepared.embed(self.embedder, &admit, cancel)?;
        match failure.into_inner() {
            Some(error) => Err(error),
            None => Ok(completed),
        }
    }
}

impl Psynive {
    /// Embeds missing vectors in the partner and background scopes, one step at a time.
    /// First deletes originals an interrupted forget left behind, so they are never embedded.
    /// Returns [`Error::Leased`] while a learner holds the persona's vector lease.
    ///
    /// # Errors
    /// Fails on a conflicting lease, invalid partner or batch settings, cancellation or store
    /// failure. Provider failures can be reported in the batch result.
    pub fn run_vector_step(
        &self,
        partner_id: &str,
        embedding: &Embedding<'_>,
        cancel: &Cancel,
    ) -> Result<VectorReport> {
        cancel.check()?;
        if self.reclaim_vector_lease()?.is_some() {
            return Err(Error::Leased);
        }
        let Some(work) = self.prepare_vector_step(partner_id, embedding, cancel)? else {
            return Ok(VectorReport::idle());
        };
        let completed = work.embed(cancel)?;
        self.commit_vector_step(&completed)
            .map(VectorReport::from_report)
    }

    pub(crate) fn prepare_vector_step<'a>(
        &self,
        partner_id: &str,
        embedding: &Embedding<'a>,
        cancel: &Cancel,
    ) -> Result<Option<VectorWork<'a>>> {
        validate_id("partner_id", partner_id)?;
        self.finish_forgetting(partner_id, cancel)?;
        let conversation = if embedding.materials.conversation {
            self.scope(partner_id)?
        } else {
            None
        };
        let mut scopes = Vec::from_iter(conversation);
        if embedding.materials.background {
            scopes.extend(self.background_scopes(partner_id, cancel)?.into_keys());
        }
        if scopes.is_empty() {
            return Ok(None);
        }
        let prepared = self.memory.prepare_vector_step(
            &scopes,
            &embedding.embedder.target(),
            &VectorPolicy {
                texts_per_call: embedding.texts_per_call,
                ..Default::default()
            },
            cancel,
        )?;
        Ok(prepared.map(|prepared| VectorWork {
            prepared,
            embedder: embedding.embedder,
            conversation,
        }))
    }

    pub(crate) fn commit_vector_step(
        &self,
        completed: &CompletedVectorStep,
    ) -> Result<VectorStepReport> {
        Ok(self.memory.commit_vector_step(completed)?)
    }
}
