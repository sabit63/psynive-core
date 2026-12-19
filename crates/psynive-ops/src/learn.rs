use crate::{Result, USAGE};
use psynive_core::{
    ApiErrorKind, Cancel, ConsolidationResult, ConsolidationRun, Error as CoreError, LearnStep,
    Learning, Persona, ProbeOutcome, ReflectionGenerator, ReflectionResult, ReflectionRun,
    Rejection,
};
use std::{
    env,
    io::Write,
    num::{NonZeroU32, NonZeroU64},
    ops::ControlFlow,
    time::{Duration, Instant},
};

/// The observer runs after the persona lock is released. Break stops before the next step.
pub enum Hooks<'a> {
    Reflection(
        &'a dyn ReflectionGenerator,
        &'a mut dyn FnMut(ReflectionRun) -> Result<ControlFlow<()>>,
    ),
    Consolidation(
        &'a dyn ReflectionGenerator,
        &'a mut dyn FnMut(ConsolidationRun) -> Result<ControlFlow<()>>,
    ),
}

#[derive(Default, PartialEq)]
struct Limits {
    wait_in_use: Option<NonZeroU64>,
    retry_api: Option<NonZeroU32>,
    max_calls_24h: Option<NonZeroU32>,
}

pub fn command(
    mut args: impl Iterator<Item = String>,
    out: &mut dyn Write,
    err: &mut dyn Write,
    hooks: Option<Hooks<'_>>,
    cancel: &Cancel,
) -> Result<()> {
    let mut stage = None;
    let mut home = None;
    let mut id = None;
    let mut partner = None;
    let mut max_steps = None;
    let mut limits = Limits::default();
    while let Some(arg) = args.next() {
        if stage.is_none()
            && matches!(
                arg.as_str(),
                "reflection" | "consolidation" | "knowledge" | "vector"
            )
        {
            stage = Some(arg);
            continue;
        }
        let (name, value) = crate::option(&arg, &mut args)?;
        match name {
            "--home" if home.is_none() => home = Some(value),
            "--persona" if id.is_none() => id = Some(value),
            "--partner" if partner.is_none() => partner = Some(value),
            "--max-steps" if max_steps.is_none() => {
                max_steps = Some(value.parse::<NonZeroU32>().map_err(|_| USAGE)?.get());
            }
            "--wait-in-use" if limits.wait_in_use.is_none() => {
                limits.wait_in_use = Some(value.parse().map_err(|_| USAGE)?);
            }
            "--retry-api" if limits.retry_api.is_none() => {
                limits.retry_api = Some(value.parse().map_err(|_| USAGE)?);
            }
            "--max-calls-24h" if limits.max_calls_24h.is_none() => {
                limits.max_calls_24h = Some(value.parse().map_err(|_| USAGE)?);
            }
            _ => return Err(USAGE.into()),
        }
    }
    let stage = stage.as_deref().ok_or(USAGE)?;
    let job = match (stage, partner.as_deref()) {
        ("reflection", None) => Learning::Reflection,
        ("consolidation", None) => Learning::Consolidation,
        ("vector", Some(partner_id)) => Learning::Vector { partner_id },
        ("knowledge", Some(partner_id)) => Learning::Knowledge { partner_id },
        _ => return Err(USAGE.into()),
    };
    if (hooks.is_some() && limits != Limits::default())
        || (partner.is_some() && (limits.retry_api.is_some() || limits.max_calls_24h.is_some()))
    {
        return Err(USAGE.into());
    }
    cancel.check()?;
    let target = crate::Target::resolve(home, id)?;
    let persona = target.open()?;
    let max_steps = max_steps.unwrap_or(1);
    if let Some(mut hooks) = hooks {
        for _ in 0..max_steps {
            cancel.check()?;
            let decision = match (&job, &mut hooks) {
                (Learning::Reflection, Hooks::Reflection(generator, observe)) => {
                    let Some(run) =
                        persona.operate(|sdk| sdk.run_reflection_step(*generator, cancel))?
                    else {
                        break;
                    };
                    observe(run)?
                }
                (Learning::Consolidation, Hooks::Consolidation(generator, observe)) => {
                    let Some(run) =
                        persona.operate(|sdk| sdk.run_consolidation_step(*generator, cancel))?
                    else {
                        break;
                    };
                    observe(run)?
                }
                _ => return Err(USAGE.into()),
            };
            cancel.check()?;
            if decision.is_break() {
                break;
            }
        }
        return Ok(());
    }
    let Some(learner) = persona.learner(job, &|name| env::var(name).ok())? else {
        writeln!(out, "{stage} is not configured or is disabled.")?;
        return Ok(());
    };
    if let Some(e) = learner.warning() {
        writeln!(err, "Skipping entity identity resolution. {e}")?;
    }
    LearningRun {
        stage,
        cancel,
        persona: &persona,
        target: &target,
        limits,
        max_steps,
    }
    .run(
        out,
        |budget| learner.step_with_call_budget(cancel, budget),
        |duration| sleep_until_cancelled(duration, cancel),
        || chrono::Utc::now().timestamp_millis(),
    )
}

fn sleep_until_cancelled(duration: Duration, cancel: &Cancel) {
    let start = Instant::now();
    while !cancel.is_cancelled() {
        let remaining = duration.saturating_sub(start.elapsed());
        if remaining.is_zero() {
            break;
        }
        std::thread::sleep(remaining.min(Duration::from_millis(50)));
    }
}

struct LearningRun<'a> {
    cancel: &'a Cancel,
    stage: &'a str,
    persona: &'a Persona,
    target: &'a crate::Target,
    limits: Limits,
    max_steps: u32,
}

impl LearningRun<'_> {
    fn call_budget(
        &self,
        now_ms: &mut impl FnMut() -> i64,
    ) -> psynive_core::Result<ControlFlow<String, NonZeroU32>> {
        let Some(limit) = self.limits.max_calls_24h else {
            return Ok(ControlFlow::Continue(NonZeroU32::MAX));
        };
        // A clock rollback must not make recorded calls disappear from the count.
        let cutoff = now_ms().saturating_sub(86_400_000);
        let count = self
            .persona
            .operate(|sdk| sdk.count_model_calls_since(cutoff))?;
        let used = u32::try_from(count).unwrap_or(u32::MAX);
        let Some(remaining) = NonZeroU32::new(limit.get().saturating_sub(used)) else {
            return Ok(ControlFlow::Break(format!(
                "Model calls in the last 24 hours: {count} (limit {limit})."
            )));
        };
        Ok(ControlFlow::Continue(remaining))
    }

    fn stop_at_call_limit(
        &self,
        out: &mut dyn Write,
        note: &str,
        last_failure: Option<&Failure>,
    ) -> Result<()> {
        writeln!(out, "{note}")?;
        if let Some(failure) = last_failure {
            return Err(failure.stopped(self.stage, "24-hour call limit reached after API failure"));
        }
        Ok(())
    }

    fn attempt(
        &self,
        step: &mut impl FnMut(NonZeroU32) -> psynive_core::Result<LearnStep>,
        now_ms: &mut impl FnMut() -> i64,
    ) -> psynive_core::Result<ControlFlow<String, LearnStep>> {
        match self.call_budget(now_ms)? {
            ControlFlow::Break(note) => Ok(ControlFlow::Break(note)),
            ControlFlow::Continue(budget) => step(budget).map(ControlFlow::Continue),
        }
    }

    fn run(
        &self,
        out: &mut dyn Write,
        mut step: impl FnMut(NonZeroU32) -> psynive_core::Result<LearnStep>,
        mut sleep: impl FnMut(Duration),
        mut now_ms: impl FnMut() -> i64,
    ) -> Result<()> {
        let mut remaining = self.limits.wait_in_use.map_or(0, NonZeroU64::get);
        let mut last_failure = None;
        for index in 1..=self.max_steps {
            let mut retries = 0;
            let mut delay = 30;
            loop {
                // Recheck the limit even if the store was taken between the read and step.
                let step = match with_wait(self.cancel, &mut remaining, out, &mut sleep, || {
                    self.attempt(&mut step, &mut now_ms)
                })? {
                    ControlFlow::Break(note) => {
                        return self.stop_at_call_limit(out, &note, last_failure.as_ref());
                    }
                    ControlFlow::Continue(step) => step,
                };
                let outcome = report(step, self.stage, self.target, out)?;
                self.cancel.check()?;
                let failure = match outcome {
                    Outcome::Leased => {
                        if self.limits != Limits::default()
                            && let Some(failure) = last_failure
                        {
                            return Err(failure.stopped(self.stage, "leased after API failure"));
                        }
                        return Ok(());
                    }
                    Outcome::Idle => {
                        if self.stage == "reflection" {
                            let pending =
                                with_wait(self.cancel, &mut remaining, out, &mut sleep, || {
                                    pending_traces(self.persona)
                                })?;
                            if let Some(note) = idle_note(pending, self.target) {
                                writeln!(out, "{note}")?;
                            }
                        }
                        if self.limits != Limits::default()
                            && let Some(failure) = last_failure
                        {
                            return Err(failure.stopped(self.stage, "idle after API failure"));
                        }
                        return Ok(());
                    }
                    Outcome::Done => {
                        last_failure = None;
                        break;
                    }
                    Outcome::Failed(failure) => last_failure.insert(failure),
                };
                if failure.probe_budget_exhausted
                    && let Some(limit) = self.limits.max_calls_24h
                {
                    return self.stop_at_call_limit(
                        out,
                        &format!(
                            "24-hour call limit leaves no call for the probe (limit {limit})."
                        ),
                        Some(failure),
                    );
                }
                let kind = failure.kind;
                let reason = match self.limits.retry_api {
                    Some(_) if !transient(kind) => "permanent API failure",
                    Some(limit) if retries < limit.get() => {
                        if let ControlFlow::Break(note) =
                            with_wait(self.cancel, &mut remaining, out, &mut sleep, || {
                                self.call_budget(&mut now_ms)
                            })?
                        {
                            return self.stop_at_call_limit(out, &note, Some(failure));
                        }
                        writeln!(
                            out,
                            "Waiting {delay}s after transient API failure {kind:?}."
                        )?;
                        sleep(Duration::from_secs(delay));
                        retries += 1;
                        delay = (delay * 2).min(300);
                        continue;
                    }
                    Some(_) => "API retries exhausted",
                    None if self.limits != Limits::default() && index == self.max_steps => {
                        "API failure on the last step"
                    }
                    None => break,
                };
                return Err(failure.stopped(self.stage, reason));
            }
        }
        Ok(())
    }
}

fn transient(kind: ApiErrorKind) -> bool {
    matches!(
        kind,
        ApiErrorKind::Connection
            | ApiErrorKind::Timeout
            | ApiErrorKind::HttpStatus(408 | 429 | 500..=599)
    )
}

fn with_wait<T>(
    cancel: &Cancel,
    remaining: &mut u64,
    out: &mut dyn Write,
    sleep: &mut impl FnMut(Duration),
    mut operation: impl FnMut() -> psynive_core::Result<T>,
) -> Result<T> {
    let mut delay = 1;
    loop {
        cancel.check()?;
        match operation() {
            Err(error) if error.is_in_use() && *remaining > 0 => {
                cancel.check()?;
                let seconds = delay.min(*remaining);
                writeln!(out, "Folder in use. Waiting {seconds}s.")?;
                sleep(Duration::from_secs(seconds));
                *remaining -= seconds;
                delay = (delay * 2).min(30);
            }
            Err(error) => return Err(step_error(error)),
            Ok(value) => return Ok(value),
        }
    }
}

enum Outcome {
    Leased,
    Idle,
    Done,
    Failed(Failure),
}

struct Failure {
    probe_budget_exhausted: bool,
    kind: ApiErrorKind,
    partner_id: String,
    session_id: String,
}

impl Failure {
    fn stopped(&self, stage: &str, reason: &str) -> Box<dyn std::error::Error> {
        format!(
            "{stage} stopped: {reason} ({:?}), partner_id={}, session_id={}.",
            self.kind, self.partner_id, self.session_id
        )
        .into()
    }
}

pub(super) fn utc_timestamp(millis: i64) -> String {
    chrono::DateTime::from_timestamp_millis(millis).map_or_else(
        || millis.to_string(),
        |time| time.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
    )
}

fn report(
    step: LearnStep,
    stage: &str,
    target: &crate::Target,
    out: &mut dyn Write,
) -> Result<Outcome> {
    let mut outcome = Outcome::Done;
    let result = match step {
        LearnStep::Leased { kind, expires_at } => {
            outcome = Outcome::Leased;
            format!(
                "leased by {} until {}",
                kind.as_str(),
                utc_timestamp(expires_at)
            )
        }
        LearnStep::Idle => {
            outcome = Outcome::Idle;
            "idle".into()
        }
        LearnStep::Vector(report) => {
            writeln!(out, "{report:?}")?;
            return Ok(Outcome::Done);
        }
        LearnStep::Knowledge(report) => {
            writeln!(
                out,
                "{:?} calls={} invalid={}",
                report.outcome, report.calls, report.invalid
            )?;
            return Ok(Outcome::Done);
        }
        LearnStep::Reflection(run) => match run.result {
            ReflectionResult::Applied { .. } => "applied".to_owned(),
            ReflectionResult::NoProposal => "no proposal".into(),
            ReflectionResult::InputRejected(status) => {
                let partner = &run.partner_id;
                writeln!(
                    out,
                    "reflection input rejected (HTTP {status}), partner_id={partner}, session_id={}, calls=2. Skipping this partner.",
                    run.session_id
                )?;
                if let Ok(args) = target.args() {
                    let separator = if partner.starts_with("--") { "=" } else { " " };
                    writeln!(
                        out,
                        "To retry, run psynive-ops reflection clear {args} --partner{separator}{}.",
                        crate::shell_arg(partner)
                    )?;
                }
                return Ok(Outcome::Done);
            }
            ReflectionResult::Failed(kind) => {
                outcome = Outcome::Failed(Failure {
                    kind,
                    probe_budget_exhausted: matches!(
                        run.probe.as_deref(),
                        Some(ProbeOutcome::BudgetExhausted)
                    ),
                    partner_id: run.partner_id,
                    session_id: run.session_id,
                });
                match run.probe.as_deref() {
                    Some(ProbeOutcome::BudgetExhausted) => {
                        format!("failed {kind:?} (probe skipped, call limit reached)")
                    }
                    Some(ProbeOutcome::NotPermitted) => {
                        format!("failed {kind:?} (probe not permitted)")
                    }
                    Some(ProbeOutcome::Failed(error)) => {
                        format!("failed {kind:?} (probe failed {:?}, calls=2)", error.kind)
                    }
                    _ => format!("failed {kind:?}"),
                }
            }
            ReflectionResult::InputTooLarge { required_bytes } => {
                for line in reflection_input_too_large_note(target, &run.partner_id, required_bytes)
                {
                    writeln!(out, "{line}")?;
                }
                return Ok(Outcome::Done);
            }
            ReflectionResult::Invalid(_) => "invalid".into(),
            ReflectionResult::Rejected(reason) => {
                let conflict = |change: &str| {
                    format!(
                        "rejected ({change} during probe), partner_id={}, session_id={}, calls=2",
                        run.partner_id, run.session_id
                    )
                };
                match (reason, run.probe.as_deref()) {
                    (Rejection::StaleVersion { .. }, Some(ProbeOutcome::Responded(_))) => {
                        conflict("version changed")
                    }
                    (Rejection::StaleMaterial, Some(ProbeOutcome::Responded(_))) => {
                        conflict("input changed")
                    }
                    (Rejection::LeaseLost, Some(ProbeOutcome::Responded(_))) => {
                        conflict("lease lost")
                    }
                    (Rejection::LeaseLost, _) => "rejected (lease lost)".into(),
                    _ => "rejected".into(),
                }
            }
            ReflectionResult::NotPermitted => "not permitted".into(),
        },
        LearnStep::Consolidation(run) => match run.result {
            ConsolidationResult::Applied { .. } => "applied".to_owned(),
            ConsolidationResult::Recognized { exception, rule } => format!(
                "recognized belief {} as exception of {}",
                exception.0, rule.0
            ),
            ConsolidationResult::NoProposal => "no proposal".into(),
            ConsolidationResult::Failed(kind) => {
                // Consolidation spans partners and has no individual session.
                outcome = Outcome::Failed(Failure {
                    kind,
                    probe_budget_exhausted: false,
                    partner_id: "n/a".into(),
                    session_id: "n/a".into(),
                });
                format!("failed {kind:?}")
            }
            ConsolidationResult::Invalid(_) => "invalid".into(),
            ConsolidationResult::Rejected(Rejection::LeaseLost) => "rejected (lease lost)".into(),
            ConsolidationResult::Rejected(_) => "rejected".into(),
            ConsolidationResult::NotPermitted => "not permitted".into(),
        },
    };
    writeln!(out, "{stage} {result}")?;

    Ok(outcome)
}

/// Names the models.json field to raise, since consolidation does not shrink its input.
fn step_error(error: CoreError) -> Box<dyn std::error::Error> {
    match error {
        CoreError::ConsolidationInputTooLarge {
            required_bytes,
            limit_bytes,
        } => format!(
            "Consolidation input needs {required_bytes} bytes, above consolidation.input_limit_bytes {limit_bytes} in models.json. No model was called. Consolidation fails the same way until the limit is raised."
        )
        .into(),
        error => error.into(),
    }
}

fn reflection_input_too_large_note(
    target: &crate::Target,
    partner: &str,
    required_bytes: usize,
) -> Vec<String> {
    let separator = if partner.starts_with("--") { "=" } else { " " };
    let partner = crate::shell_arg(partner);
    let mut lines = vec![format!(
        "reflection input too large for partner {partner}: needs {required_bytes} bytes"
    )];
    if let Ok(args) = target.args() {
        lines.push(format!(
            "Reflection skips {partner} while reflection.input_limit_bytes in models.json is below {required_bytes}. If you reduce the input instead, run psynive-ops reflection clear {args} --partner{separator}{partner} to resume."
        ));
    }
    lines
}

fn pending_traces(persona: &Persona) -> psynive_core::Result<usize> {
    persona.operate(|sdk| Ok(sdk.reflection_status()?.pending_traces))
}

fn idle_note(pending: usize, target: &crate::Target) -> Option<String> {
    if pending == 0 {
        return None;
    }
    let mut note = format!("Unreviewed traces: {pending}.");
    if let Ok(args) = target.args() {
        note.push_str(&format!(
            " Run psynive-ops reflection status {args} to see skipped partners."
        ));
    }
    Some(note)
}

#[cfg(test)]
#[path = "../tests/learn.rs"]
mod tests;

#[cfg(test)]
#[path = "../tests/learn_limits.rs"]
mod limits_tests;
