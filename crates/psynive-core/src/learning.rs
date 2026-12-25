use crate::{
    AcquireConsolidation, AcquireReflection, CallRequest, Cancel, ConsolidationRun, Embedding,
    Error, Generator, GeneratorSettings, HttpEmbedding, HttpReflectionGenerator, KnowledgeReport,
    KnowledgeSettings, LeaseOutcome, LlmMarkReason, LlmStepOutcome, ModelCallKind, Persona,
    Psynive, ReflectionGenerator, ReflectionResult, ReflectionRun, Result, VectorReport,
    VectorSettings, knowledge::KnowledgeAttempt, lease::AcquireVector,
};
use serde::de::{
    self, DeserializeOwned, DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor,
};
use serde_json::{Map, Value};
use std::{
    fs, io,
    num::NonZeroU32,
    path::Path,
    thread,
    time::{Duration, Instant},
};

/// models.json as read by `Persona::learner`.
pub struct ModelsJson(Map<String, Value>);

impl ModelsJson {
    /// Reads models.json from a persona directory, returning None for a missing file.
    ///
    /// # Errors
    /// Returns file access or JSON parsing errors.
    pub fn read(dir: &Path) -> Result<Option<Self>> {
        match fs::read(dir.join("models.json")) {
            Ok(bytes) => Self::parse(&bytes).map(Some),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(Error::Io(e)),
        }
    }

    fn embedding(
        &self,
        partner_id: &str,
        key: &dyn Fn(&str) -> Option<String>,
    ) -> Result<Option<HttpEmbedding>> {
        let Some(settings) = self.section::<VectorSettings>(Learning::Vector { partner_id })?
        else {
            return Ok(None);
        };
        settings.build(key)
    }

    /// Requires one JSON object with unique keys in every object.
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let mut deserializer = serde_json::Deserializer::from_slice(bytes);
        let Value::Object(sections) = unique_json(&mut deserializer)? else {
            return Err(Error::Json(de::Error::custom("expected a JSON object")));
        };
        deserializer.end()?;
        Ok(Self(sections))
    }

    /// Checks whether a section should be processed, without validating its settings.
    pub fn is_enabled(&self, job: Learning<'_>) -> bool {
        self.enabled_section(job).is_some()
    }

    /// Parses the section for `job`, or returns `None` when the section is absent, null or has
    /// `enabled: false`.
    pub fn section<T: DeserializeOwned>(&self, job: Learning<'_>) -> Result<Option<T>> {
        self.enabled_section(job)
            .cloned()
            .map(deserialize_section)
            .transpose()
    }

    fn enabled_section(&self, job: Learning<'_>) -> Option<&Value> {
        self.0
            .get(job.name())
            .filter(|section| !section.is_null() && section["enabled"] != false)
    }
}

// Check keys before inserting into Value, which would overwrite duplicates.
pub(crate) fn unique_json<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Value, D::Error> {
    UniqueKeys.deserialize(deserializer)
}

struct UniqueKeys;

impl<'de> DeserializeSeed<'de> for UniqueKeys {
    type Value = Value;

    fn deserialize<D: Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> std::result::Result<Value, D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for UniqueKeys {
    type Value = Value;

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a JSON value with unique object keys")
    }

    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> std::result::Result<Value, M::Error> {
        let mut object = Map::new();
        while let Some(key) = map.next_key::<String>()? {
            if object.contains_key(&key) {
                return Err(de::Error::custom(format!("duplicate key {key:?}")));
            }
            object.insert(key, map.next_value_seed(UniqueKeys)?);
        }
        Ok(Value::Object(object))
    }

    fn visit_seq<S: SeqAccess<'de>>(self, mut seq: S) -> std::result::Result<Value, S::Error> {
        let mut array = Vec::new();
        while let Some(value) = seq.next_element_seed(UniqueKeys)? {
            array.push(value);
        }
        Ok(Value::Array(array))
    }

    fn visit_unit<E>(self) -> std::result::Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_bool<E>(self, value: bool) -> std::result::Result<Value, E> {
        Ok(value.into())
    }

    fn visit_str<E>(self, value: &str) -> std::result::Result<Value, E> {
        Ok(value.into())
    }

    fn visit_u64<E>(self, value: u64) -> std::result::Result<Value, E> {
        Ok(value.into())
    }

    fn visit_i64<E>(self, value: i64) -> std::result::Result<Value, E> {
        Ok(value.into())
    }

    fn visit_f64<E>(self, value: f64) -> std::result::Result<Value, E> {
        Ok(value.into())
    }
}

/// The models.json section to configure and, where required, its partner.
#[derive(Debug, Clone, Copy)]
pub enum Learning<'a> {
    Reflection,
    Consolidation,
    Vector { partner_id: &'a str },
    Knowledge { partner_id: &'a str },
}

impl Learning<'_> {
    fn name(self) -> &'static str {
        match self {
            Self::Reflection => "reflection",
            Self::Consolidation => "consolidation",
            Self::Vector { .. } => "vector",
            Self::Knowledge { .. } => "knowledge",
        }
    }
}

/// The work done in one step, or Idle when nothing was ready.
#[derive(Debug)]
pub enum LearnStep {
    Leased {
        kind: ModelCallKind,
        expires_at: i64,
    },
    Idle,
    Reflection(ReflectionRun),
    Consolidation(ConsolidationRun),
    Vector(VectorReport),
    Knowledge(KnowledgeReport),
}

/// Configured callers that can be reused across independent database opens.
pub struct Learner {
    persona: Persona,
    job: Job,
    warning: Option<Error>,
    #[cfg(test)]
    test_generator: Option<Box<dyn ReflectionGenerator + Send + Sync>>,
    #[cfg(test)]
    test_embedder: Option<Box<dyn crate::Embedder>>,
}

enum Job {
    Reflection(HttpReflectionGenerator),
    Consolidation(HttpReflectionGenerator),
    Vector(String, HttpEmbedding),
    Knowledge(String, Box<dyn Generator>, Option<HttpEmbedding>),
}

impl Persona {
    /// Builds only the requested callers, without opening either database.
    pub fn learner(
        &self,
        job: Learning<'_>,
        key: &dyn Fn(&str) -> Option<String>,
    ) -> Result<Option<Learner>> {
        let Some(settings) = ModelsJson::read(self.dir())? else {
            return Ok(None);
        };
        let mut warning = None;
        let job = match job {
            Learning::Reflection => settings
                .section::<GeneratorSettings>(job)?
                .map(|settings| settings.build(key))
                .transpose()?
                .flatten()
                .map(Job::Reflection),
            Learning::Consolidation => settings
                .section::<GeneratorSettings>(job)?
                .map(|settings| settings.build(key))
                .transpose()?
                .flatten()
                .map(Job::Consolidation),
            Learning::Vector { partner_id } => settings
                .embedding(partner_id, key)?
                .map(|v| Job::Vector(partner_id.into(), v)),
            Learning::Knowledge { partner_id } => {
                let generator = settings
                    .section::<KnowledgeSettings>(job)?
                    .map(|settings| settings.build(key))
                    .transpose()?
                    .flatten();
                generator.map(|generator| {
                    let vector = background_embedding(
                        settings
                            .enabled_section(Learning::Vector { partner_id })
                            .cloned(),
                        key,
                    )
                    .unwrap_or_else(|e| {
                        warning = Some(e);
                        None
                    });
                    Job::Knowledge(partner_id.into(), Box::new(generator), vector)
                })
            }
        };
        Ok(job.map(|job| Learner {
            persona: self.clone(),
            job,
            warning,
            #[cfg(test)]
            test_generator: None,
            #[cfg(test)]
            test_embedder: None,
        }))
    }
}

impl Learner {
    /// Why knowledge runs without a background embedding, which skips Entity identity checks.
    pub fn warning(&self) -> Option<&Error> {
        self.warning.as_ref()
    }

    /// Runs one learning step, closing both databases during model calls.
    pub fn step(&self, cancel: &Cancel) -> Result<LearnStep> {
        self.step_with_call_budget(cancel, NonZeroU32::MAX)
    }

    /// Limit persona model calls in this step. A budget of one suppresses
    /// the optional reflection check. Vector and knowledge use separate accounting.
    pub fn step_with_call_budget(&self, cancel: &Cancel, budget: NonZeroU32) -> Result<LearnStep> {
        self.step_excluding_partners(cancel, budget, &[])
    }

    /// Runs a budgeted step, skipping these partners during reflection selection.
    /// Exclusions apply only to this step and leave failure marks unchanged.
    /// Other learning stages ignore the list.
    ///
    /// # Errors
    /// Returns the same storage, configuration and cancellation errors as [`Self::step`].
    pub fn step_excluding_partners(
        &self,
        cancel: &Cancel,
        budget: NonZeroU32,
        excluded_partners: &[&str],
    ) -> Result<LearnStep> {
        match &self.job {
            Job::Reflection(g) => {
                let ttl = lease_ttl(2 * g.timeout_secs());
                let lease = match self.persona.operate(|sdk| {
                    sdk.acquire_reflection_excluding(
                        g.input_limit_bytes(),
                        ttl,
                        cancel,
                        excluded_partners,
                    )
                })? {
                    AcquireReflection::Leased { kind, expires_at } => {
                        return Ok(LearnStep::Leased { kind, expires_at });
                    }
                    AcquireReflection::Idle => return Ok(LearnStep::Idle),
                    AcquireReflection::InputTooLarge {
                        partner_id,
                        session_id,
                        targets,
                        required_bytes,
                    } => {
                        return Ok(LearnStep::Reflection(ReflectionRun {
                            partner_id,
                            session_id,
                            targets,
                            usage: Default::default(),
                            probe: None,
                            result: ReflectionResult::InputTooLarge { required_bytes },
                        }));
                    }
                    AcquireReflection::Acquired(lease) => lease,
                };
                let attempt = lease.generate(self.generator(g), budget, cancel);
                retry_commit(commit_timeout(&attempt.primary), || {
                    self.persona
                        .operate(|sdk| sdk.commit_reflection_attempt(&attempt))
                })
                .map(LearnStep::Reflection)
            }
            Job::Consolidation(g) => {
                let ttl = lease_ttl(g.timeout_secs());
                let lease = match self.persona.operate(|sdk| {
                    sdk.acquire_consolidation_lease(g.input_limit_bytes(), ttl, cancel)
                })? {
                    AcquireConsolidation::Leased { kind, expires_at } => {
                        return Ok(LearnStep::Leased { kind, expires_at });
                    }
                    AcquireConsolidation::Idle => return Ok(LearnStep::Idle),
                    AcquireConsolidation::Acquired(lease) => lease,
                };
                let call = CallRequest {
                    kind: ModelCallKind::Consolidation,
                    partner_id: None,
                    request: lease.material().request(),
                };
                self.generate_and_commit(g, call, cancel, |sdk, outcome| {
                    sdk.commit_consolidation_ref(&lease, outcome, g.model_id())
                        .map(LearnStep::Consolidation)
                })
            }
            Job::Vector(partner, v) => {
                let embedding = v.as_embedding();
                #[cfg(test)]
                let embedding = Embedding {
                    embedder: self.test_embedder.as_deref().unwrap_or(embedding.embedder),
                    ..embedding
                };
                let ttl = lease_ttl(v.timeout_secs);
                let (lease, work) = match self
                    .persona
                    .operate(|sdk| sdk.acquire_vector_lease(partner, &embedding, ttl, cancel))?
                {
                    AcquireVector::Leased(info) => {
                        return Ok(LearnStep::Leased {
                            kind: info.kind,
                            expires_at: info.expires_at,
                        });
                    }
                    AcquireVector::Idle => return Ok(LearnStep::Idle),
                    AcquireVector::Acquired { lease, work } => (lease, work),
                };
                let result = work
                    .embed_with_renewal(cancel, || lease.renew(&self.persona))
                    .and_then(|completed| {
                        if let Some(report) = completed.finished_report() {
                            return Ok(report);
                        }
                        retry_commit(Duration::from_secs(COMMIT_WAIT_SECS), || {
                            self.persona.operate(|sdk| lease.commit(sdk, &completed))
                        })
                    });
                let _ = lease.release(&self.persona);
                let report = result?;
                Ok(LearnStep::Vector(VectorReport::from_report(report)))
            }
            Job::Knowledge(partner, g, v) => {
                let embedding = v.as_ref().map(HttpEmbedding::as_embedding);
                self.knowledge_step(partner, g.as_ref(), embedding.as_ref(), cancel)
            }
        }
    }

    fn knowledge_step(
        &self,
        partner: &str,
        generator: &dyn Generator,
        embedding: Option<&Embedding<'_>>,
        cancel: &Cancel,
    ) -> Result<LearnStep> {
        let lease = |sdk: &Psynive| sdk.lease_knowledge(partner, generator, embedding, cancel);
        let Some(mut work) = self.persona.operate(lease)? else {
            return Ok(LearnStep::Idle);
        };
        let mut report = KnowledgeReport::default();
        loop {
            let attempt = KnowledgeAttempt::generate(&work, generator, cancel);
            if let Some(attempt) = &attempt {
                for usage in attempt.usage() {
                    report.calls += 1;
                    report.usage.push(usage);
                }
            }
            let outcome = retry_commit(knowledge_commit_timeout(attempt.as_ref()), || {
                self.persona
                    .operate(|sdk| sdk.commit_knowledge(&work, attempt.as_ref()))
            })?;
            if let Some(outcome) = outcome {
                if outcome == LlmStepOutcome::Marked(LlmMarkReason::InvalidResponse) {
                    report.invalid += 1;
                }
                report.outcome = Some(outcome);
                break;
            }
            report.invalid += 1;
            // A concurrent edit or higher-priority item ends this unit.
            let next = retry_knowledge_lease(cancel, || {
                self.persona.operate(|sdk| {
                    let next = lease(sdk)?;
                    if let Some(other) = &next
                        && other.work_hash != work.work_hash
                    {
                        sdk.memory
                            .cancel_llm_request(other.request_id, &Cancel::new())?;
                        return Ok(None);
                    }
                    Ok(next)
                })
            })?;
            let Some(next) = next else {
                report.outcome = Some(LlmStepOutcome::Stale);
                break;
            };
            work = next;
        }
        Ok(LearnStep::Knowledge(report))
    }

    fn generator<'a>(
        &'a self,
        configured: &'a dyn ReflectionGenerator,
    ) -> &'a dyn ReflectionGenerator {
        #[cfg(test)]
        if let Some(generator) = self.test_generator.as_deref() {
            return generator;
        }
        configured
    }

    fn generate_and_commit(
        &self,
        generator: &dyn ReflectionGenerator,
        call: CallRequest<'_>,
        cancel: &Cancel,
        commit: impl Fn(&Psynive, &LeaseOutcome) -> Result<LearnStep>,
    ) -> Result<LearnStep> {
        let outcome = LeaseOutcome::generate(self.generator(generator), call, cancel);
        let step = retry_commit(commit_timeout(&outcome), || {
            self.persona.operate(|sdk| commit(sdk, &outcome))
        })?;
        if matches!(outcome, LeaseOutcome::Aborted) {
            cancel.check()?;
        }
        Ok(step)
    }
}

// Bound the wait for another operation to release the memory store.
const COMMIT_WAIT_SECS: u64 = 660;

fn lease_ttl(timeout_secs: u32) -> Duration {
    Duration::from_secs(u64::from(timeout_secs) + COMMIT_WAIT_SECS + 60)
}

fn commit_timeout(outcome: &LeaseOutcome) -> Duration {
    match outcome {
        LeaseOutcome::Generated(_) | LeaseOutcome::Reply(_) | LeaseOutcome::Failed(_) => {
            Duration::from_secs(COMMIT_WAIT_SECS)
        }
        LeaseOutcome::Aborted | LeaseOutcome::NotPermitted | LeaseOutcome::InvalidId(_) => {
            Duration::from_secs(5)
        }
    }
}

fn knowledge_commit_timeout(attempt: Option<&KnowledgeAttempt>) -> Duration {
    if attempt.is_none() {
        commit_timeout(&LeaseOutcome::Aborted)
    } else {
        Duration::from_secs(COMMIT_WAIT_SECS)
    }
}

// The previous rejection is already durable. There is no lease to release
// while waiting to acquire the next one.
fn retry_knowledge_lease<T>(cancel: &Cancel, acquire: impl FnMut() -> Result<T>) -> Result<T> {
    retry_in_use(Duration::from_secs(COMMIT_WAIT_SECS), Some(cancel), acquire)
}

// Even after cancellation, persist billable calls or release an unused lease.
// Never let a post-generation lock conflict trigger a retry of the whole step.
fn retry_commit<T>(timeout: Duration, commit: impl FnMut() -> Result<T>) -> Result<T> {
    retry_in_use(timeout, None, commit)
}

fn retry_in_use<T>(
    timeout: Duration,
    cancel: Option<&Cancel>,
    mut operation: impl FnMut() -> Result<T>,
) -> Result<T> {
    let start = Instant::now();
    let mut delay = Duration::from_millis(50);
    loop {
        if let Some(cancel) = cancel {
            cancel.check()?;
        }
        match operation() {
            Err(error) if error.is_in_use() => {
                let remaining = timeout.saturating_sub(start.elapsed());
                if remaining.is_zero() {
                    return Err(Error::CommitInUse);
                }
                let wait = delay.min(remaining);
                if let Some(cancel) = cancel {
                    let until = Instant::now() + wait;
                    while Instant::now() < until {
                        cancel.check()?;
                        thread::sleep(
                            until
                                .saturating_duration_since(Instant::now())
                                .min(Duration::from_millis(50)),
                        );
                    }
                } else {
                    thread::sleep(wait);
                }
                delay = (delay * 2).min(Duration::from_secs(1));
            }
            result => return result,
        }
    }
}

fn deserialize_section<T: DeserializeOwned>(section: Value) -> Result<T> {
    if !section.is_object() {
        return Err(Error::Json(serde::de::Error::custom(
            "expected a JSON object for a models.json section",
        )));
    }
    Ok(serde_json::from_value(section)?)
}

fn background_embedding(
    section: Option<Value>,
    key: &dyn Fn(&str) -> Option<String>,
) -> Result<Option<HttpEmbedding>> {
    let Some(section) = section else {
        return Ok(None);
    };
    if section["materials"]["background"] == false {
        return Ok(None);
    }
    deserialize_section::<VectorSettings>(section)?.build(key)
}

#[cfg(test)]
#[path = "../tests/learning.rs"]
mod tests;
