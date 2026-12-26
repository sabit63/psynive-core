use super::{Budget, LearningRun, Limits, StageError, with_wait};
use crate::Result;
use psynive_core::Error as CoreError;
use psynive_core::{Cancel, Learning, ModelsJson, Persona};
use std::io::Write;
use std::ops::ControlFlow;

pub(super) struct Cycle<'a> {
    pub(super) cancel: &'a Cancel,
    pub(super) target: &'a crate::Target,
    pub(super) persona: &'a Persona,
    pub(super) max_steps: u32,
    pub(super) limits: Limits,
    pub(super) budget: Budget<'a>,
    pub(super) out: &'a mut dyn Write,
    pub(super) err: &'a mut dyn Write,
    pub(super) failures: Vec<String>,
}

impl Cycle<'_> {
    pub(super) fn run(mut self, partner: Option<String>) -> Result<()> {
        self.stages(partner)?;
        self.cancel.check()?;
        if self.budget.time_left().is_zero() {
            writeln!(self.out, "Learning deadline reached.")?;
        }
        if !self.failures.is_empty() {
            return Err(format!("Learning failed for {}.", self.failures.join(", ")).into());
        }
        Ok(())
    }

    fn can_start(&self) -> Result<bool> {
        self.cancel.check()?;
        Ok(!self.budget.time_left().is_zero())
    }

    fn stages(&mut self, partner: Option<String>) -> Result<()> {
        if !self.can_start()? {
            return Ok(());
        }
        let models = ModelsJson::read(self.persona.dir()).map_err(crate::models::safe_error)?;
        let enabled = |job| models.as_ref().is_some_and(|m| m.is_enabled(job));
        for (stage, job) in [
            ("reflection", Learning::Reflection),
            ("consolidation", Learning::Consolidation),
        ] {
            if !self.can_start()? {
                return Ok(());
            }
            let _ = self.stage(stage, job)?;
        }

        if !self.can_start()? {
            return Ok(());
        }
        let knowledge = enabled(Learning::Knowledge { partner_id: "" });
        let vector = enabled(Learning::Vector { partner_id: "" });
        let partners = if !knowledge && !vector {
            Vec::new()
        } else if let Some(id) = partner {
            vec![id]
        } else {
            let listed = with_wait(self.cancel, &mut self.budget, self.out, |_| {
                self.persona
                    .operate(|sdk| sdk.list_partners(self.cancel))
                    .map(Some)
            });
            self.cancel.check()?;
            match listed {
                Ok(Some(ids)) if ids.is_empty() => {
                    writeln!(self.out, "No known partners. Skipping partner stages.")?;
                    return Ok(());
                }
                Ok(Some(ids)) => ids,
                Ok(None) => return Ok(()),
                Err(error) => return self.failed("partner discovery".into(), error),
            }
        };
        for (stage, enabled) in [("knowledge", knowledge), ("vector", vector)] {
            if !self.can_start()? {
                return Ok(());
            }
            if !enabled {
                writeln!(self.out, "{stage} is not configured or is disabled.")?;
                continue;
            }
            for partner_id in &partners {
                if !self.can_start()? {
                    return Ok(());
                }
                let job = if stage == "knowledge" {
                    Learning::Knowledge { partner_id }
                } else {
                    Learning::Vector { partner_id }
                };
                if self.stage(stage, job)?.is_break() {
                    break;
                }
            }
        }
        Ok(())
    }

    fn stage(&mut self, stage: &str, job: Learning<'_>) -> Result<ControlFlow<()>> {
        let mut limits = self.limits;
        let label =
            if let Learning::Knowledge { partner_id } | Learning::Vector { partner_id } = job {
                limits.retry_api = None;
                limits.max_calls_24h = None;
                let label = format!("{stage} partner_id={}", crate::single_line(partner_id));
                writeln!(self.out, "{label}")?;
                label
            } else {
                stage.to_owned()
            };
        let result = LearningRun {
            cycle: true,
            cancel: self.cancel,
            stage,
            persona: self.persona,
            target: self.target,
            limits,
            max_steps: self.max_steps,
        }
        .configured(job, self.out, self.err, &mut self.budget);
        self.cancel.check()?;
        if let Err(error) = result {
            let stop_stage = stops_partner_stage(error.as_ref());
            self.failed(label, error)?;
            if stop_stage {
                return Ok(ControlFlow::Break(()));
            }
        }
        Ok(ControlFlow::Continue(()))
    }

    fn failed(&mut self, label: String, error: Box<dyn std::error::Error>) -> Result<()> {
        writeln!(self.err, "{label} failed: {error}")?;
        self.failures.push(label);
        Ok(())
    }
}

pub(super) fn stops_partner_stage(error: &(dyn std::error::Error + 'static)) -> bool {
    // The lock and databases belong to the persona, even if discovery succeeded.
    error.is::<StageError>()
        || error.downcast_ref::<CoreError>().is_some_and(|error| {
            error.is_in_use()
                || matches!(
                    error,
                    CoreError::CommitInUse
                        | CoreError::PersonaMissing
                        | CoreError::PersonaSymlink
                        | CoreError::SeedMissing
                        | CoreError::MemoryMissing
                        | CoreError::UnsupportedSchema { .. }
                )
        })
}
