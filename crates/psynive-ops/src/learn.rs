use crate::{Result, USAGE};
use psynive_core::{
    ApiErrorKind, Cancel, ConsolidationResult, ConsolidationRun, Error as CoreError, LearnStep,
    Learning, LlmStepOutcome, ModelsJson, Persona, ProbeOutcome, ReflectionGenerator,
    ReflectionResult, ReflectionRun, Rejection,
};
use std::{
    env, fmt,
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

#[derive(Clone, Copy, Default, PartialEq)]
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
    let start = Instant::now();
    let mut deadline_secs = None;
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
                "run" | "reflection" | "consolidation" | "knowledge" | "vector"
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
            "--deadline-secs" if deadline_secs.is_none() => {
                deadline_secs = Some(value.parse::<NonZeroU64>().map_err(|_| USAGE)?);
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
    let max_steps = max_steps.unwrap_or(1);
    let mut sleep = |duration| sleep_until_cancelled(duration, cancel);
    let time_left = || {
        deadline_secs.map_or(Duration::MAX, |secs| {
            Duration::from_secs(secs.get()).saturating_sub(start.elapsed())
        })
    };
    let mut budget = Budget::new(limits, &time_left, &mut sleep);
    if stage == "run" {
        if hooks.is_some() {
            return Err(USAGE.into());
        }
        cancel.check()?;
        if let Some(id) = &partner {
            psynive_core::Psynive::validate_partner_id(id)?;
        }
        let target = crate::Target::resolve(home, id)?;
        let persona = target.open()?;
        return Cycle {
            cancel,
            target: &target,
            persona: &persona,
            max_steps,
            limits,
            budget,
            out,
            err,
            failures: Vec::new(),
        }
        .run(partner);
    }
    if deadline_secs.is_some() {
        return Err(USAGE.into());
    }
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
    LearningRun {
        cycle: false,
        stage,
        cancel,
        persona: &persona,
        target: &target,
        limits,
        max_steps,
    }
    .configured(job, out, err, &mut budget)
}

struct Budget<'a> {
    remaining_wait: u64,
    time_left: &'a dyn Fn() -> Duration,
    sleep: &'a mut dyn FnMut(Duration),
}

impl<'a> Budget<'a> {
    fn new(
        limits: Limits,
        time_left: &'a dyn Fn() -> Duration,
        sleep: &'a mut dyn FnMut(Duration),
    ) -> Self {
        Self {
            remaining_wait: limits.wait_in_use.map_or(0, NonZeroU64::get),
            time_left,
            sleep,
        }
    }

    fn time_left(&self) -> Duration {
        (self.time_left)()
    }

    fn wait(&mut self, duration: Duration, cancel: &Cancel) -> Result<()> {
        cancel.check()?;
        // Status output may itself have consumed part of the remaining time.
        let duration = duration.min(self.time_left());
        if !duration.is_zero() {
            (self.sleep)(duration);
        }
        Ok(())
    }
}

fn wait_seconds(duration: Duration) -> String {
    if duration.subsec_nanos() == 0 {
        duration.as_secs().to_string()
    } else {
        format!("{:.1}", duration.as_secs_f64())
    }
}

struct Cycle<'a> {
    cancel: &'a Cancel,
    target: &'a crate::Target,
    persona: &'a Persona,
    max_steps: u32,
    limits: Limits,
    budget: Budget<'a>,
    out: &'a mut dyn Write,
    err: &'a mut dyn Write,
    failures: Vec<String>,
}

impl Cycle<'_> {
    fn run(mut self, partner: Option<String>) -> Result<()> {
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
        let models = ModelsJson::read(self.persona.dir())?;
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

// Configuration is shared by every partner. An unresolved API failure
// can also leave the same shared background item pending for the next one.
#[derive(Debug)]
enum StageError {
    Configuration(CoreError),
    Api(&'static str, ApiErrorKind),
}

impl fmt::Display for StageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Configuration(error) => error.fmt(f),
            Self::Api(stage, kind) => write!(f, "{stage} API failure ({kind:?})"),
        }
    }
}

impl std::error::Error for StageError {}

fn stops_partner_stage(error: &(dyn std::error::Error + 'static)) -> bool {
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

struct LearningRun<'a> {
    cycle: bool,
    cancel: &'a Cancel,
    stage: &'a str,
    persona: &'a Persona,
    target: &'a crate::Target,
    limits: Limits,
    max_steps: u32,
}

impl LearningRun<'_> {
    fn configured(
        &self,
        job: Learning<'_>,
        out: &mut dyn Write,
        err: &mut dyn Write,
        budget: &mut Budget,
    ) -> Result<()> {
        let learner = match self.persona.learner(job, &|name| env::var(name).ok()) {
            Ok(Some(learner)) => learner,
            Ok(None) => {
                writeln!(out, "{} is not configured or is disabled.", self.stage)?;
                return Ok(());
            }
            Err(error) if self.cycle => return Err(StageError::Configuration(error).into()),
            Err(error) => return Err(error.into()),
        };
        if let Some(e) = learner.warning() {
            writeln!(err, "Skipping entity identity resolution. {e}")?;
        }
        self.run_steps(
            budget,
            out,
            |calls| learner.step_with_call_budget(self.cancel, calls),
            || chrono::Utc::now().timestamp_millis(),
        )
    }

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

    fn stop_at_deadline(&self, last_failure: Option<&Failure>) -> Result<()> {
        if let Some(failure) = last_failure {
            return Err(failure.stopped(self.stage, "deadline reached after API failure"));
        }
        Ok(())
    }

    fn attempt(
        &self,
        budget: &Budget,
        step: &mut impl FnMut(NonZeroU32) -> psynive_core::Result<LearnStep>,
        now_ms: &mut impl FnMut() -> i64,
    ) -> psynive_core::Result<Option<ControlFlow<String, LearnStep>>> {
        match self.call_budget(now_ms)? {
            ControlFlow::Break(note) => Ok(Some(ControlFlow::Break(note))),
            ControlFlow::Continue(calls) => {
                // Reading the call ledger may have used the last of the available time.
                self.cancel.check()?;
                if budget.time_left().is_zero() {
                    return Ok(None);
                }
                step(calls).map(ControlFlow::Continue).map(Some)
            }
        }
    }

    fn run_steps(
        &self,
        budget: &mut Budget,
        out: &mut dyn Write,
        mut step: impl FnMut(NonZeroU32) -> psynive_core::Result<LearnStep>,
        mut now_ms: impl FnMut() -> i64,
    ) -> Result<()> {
        let managed = self.cycle || self.limits != Limits::default();
        let mut last_failure = None;
        for index in 1..=self.max_steps {
            let mut retries = 0;
            let mut delay = 30;
            loop {
                // Recheck the limit even if the store was taken between the read and step.
                let step = match with_wait(self.cancel, budget, out, |budget| {
                    self.attempt(budget, &mut step, &mut now_ms)
                })? {
                    None => return self.stop_at_deadline(last_failure.as_ref()),
                    Some(ControlFlow::Break(note)) => {
                        return self.stop_at_call_limit(out, &note, last_failure.as_ref());
                    }
                    Some(ControlFlow::Continue(step)) => step,
                };
                let outcome = report(step, self.stage, self.target, out, self.cycle)?;
                self.cancel.check()?;
                let failure = match outcome {
                    Outcome::Leased => {
                        if managed && let Some(failure) = last_failure {
                            return Err(failure.stopped(self.stage, "leased after API failure"));
                        }
                        return Ok(());
                    }
                    Outcome::Idle => {
                        if self.stage == "reflection" {
                            let Some(pending) = with_wait(self.cancel, budget, out, |_| {
                                pending_traces(self.persona).map(Some)
                            })?
                            else {
                                return self.stop_at_deadline(last_failure.as_ref());
                            };
                            if let Some(note) = idle_note(pending, self.target) {
                                writeln!(out, "{note}")?;
                            }
                        }
                        if managed && let Some(failure) = last_failure {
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
                        match with_wait(self.cancel, budget, out, |_| {
                            self.call_budget(&mut now_ms).map(Some)
                        })? {
                            None => return self.stop_at_deadline(Some(failure)),
                            Some(ControlFlow::Break(note)) => {
                                return self.stop_at_call_limit(out, &note, Some(failure));
                            }
                            Some(ControlFlow::Continue(_)) => {}
                        }
                        let wait = Duration::from_secs(delay).min(budget.time_left());
                        if wait.is_zero() {
                            return self.stop_at_deadline(Some(failure));
                        }
                        writeln!(
                            out,
                            "Waiting {}s after transient API failure {kind:?}.",
                            wait_seconds(wait)
                        )?;
                        budget.wait(wait, self.cancel)?;
                        retries += 1;
                        delay = (delay * 2).min(300);
                        continue;
                    }
                    Some(_) => "API retries exhausted",
                    None if managed && index == self.max_steps => "API failure on the last step",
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

// None means the deadline stopped the operation before it could run.
fn with_wait<T>(
    cancel: &Cancel,
    budget: &mut Budget,
    out: &mut dyn Write,
    mut operation: impl FnMut(&Budget) -> psynive_core::Result<Option<T>>,
) -> Result<Option<T>> {
    let mut delay = 1;
    loop {
        cancel.check()?;
        if budget.time_left().is_zero() {
            return Ok(None);
        }
        match operation(budget) {
            Err(error) if error.is_in_use() && budget.remaining_wait > 0 => {
                cancel.check()?;
                let seconds = delay.min(budget.remaining_wait);
                let wait = Duration::from_secs(seconds).min(budget.time_left());
                if wait.is_zero() {
                    return Ok(None);
                }
                writeln!(out, "Folder in use. Waiting {}s.", wait_seconds(wait))?;
                budget.wait(wait, cancel)?;
                budget.remaining_wait -= seconds;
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
    cycle: bool,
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
            if cycle && let Some(error) = report.api_error {
                return Err(StageError::Api("vector", error.kind).into());
            }
            return Ok(Outcome::Done);
        }
        LearnStep::Knowledge(report) => {
            writeln!(
                out,
                "{:?} calls={} invalid={}",
                report.outcome, report.calls, report.invalid
            )?;
            if cycle && let Some(LlmStepOutcome::ApiFailed(error)) = report.outcome {
                return Err(StageError::Api("knowledge", error.kind).into());
            }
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

#[cfg(test)]
#[path = "../tests/learn_run.rs"]
mod run_tests;
