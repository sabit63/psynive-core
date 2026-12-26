use crate::{
    Cancel, Embedding, Error, InputId, MemorySource, Psynive, Result, TokenUsage, validate_id,
};
use memnive_core::{
    ApiError, ApiErrorKind, CallId, CompleteLlmOutcome, FailLlmOutcome, Generator, GeneratorId,
    LeaseLlmRequests, LeasedLlmRequest, LlmCallResult, LlmMarkReason, LlmPolicy, LlmRequest,
    LlmStep, LlmStepOutcome, LlmUsageRecord, LlmWorkQuery, RecordKind, Reply, ScopeId, SearchInput,
    SearchRecord, SearchScope, Stage,
};
use std::{
    sync::Mutex,
    time::{Instant, SystemTime},
};

/// Work and model usage for one background knowledge step.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct KnowledgeReport {
    /// `None` when there was no runnable work.
    pub outcome: Option<LlmStepOutcome>,
    /// Generator calls including retries and checks.
    pub calls: u32,
    /// Number of invalid results recorded during the step.
    pub invalid: usize,
    /// One entry per call, including retries and provider checks.
    pub usage: Vec<TokenUsage>,
}

/// Published claim with readable supporting originals.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnowledgeItem {
    /// Claim returned by the knowledge search.
    pub text: String,
    /// Background scope supplying the claim.
    pub source: MemorySource,
    /// Original input IDs supporting the claim.
    pub evidence: Vec<InputId>,
}

/// Ranked claim search across global and partner backgrounds.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SearchKnowledgeInput {
    /// Partner whose background may contribute.
    pub partner_id: String,
    /// Text used to retrieve matching claims.
    pub query: String,
    /// Optional result cap from 1 through 100.
    pub limit: Option<u32>,
    /// Similarity floor overriding the embedding default.
    pub min_similarity: Option<f64>,
}

// A step can retry internally. Capture its calls without reading unrelated usage.
struct Meter<'a> {
    inner: &'a dyn Generator,
    usage: Mutex<Vec<TokenUsage>>,
}

impl Generator for Meter<'_> {
    fn provider_id(&self) -> &str {
        self.inner.provider_id()
    }
    fn model_id(&self) -> &str {
        self.inner.model_id()
    }
    fn input_limit_bytes(&self, stage: Stage) -> u32 {
        self.inner.input_limit_bytes(stage)
    }
    fn generator_id(&self, stage: Stage) -> GeneratorId {
        self.inner.generator_id(stage)
    }
    fn generate(&self, r: &LlmRequest, cancel: &Cancel) -> std::result::Result<Reply, ApiError> {
        let reply = self.inner.generate(r, cancel);
        let usage = match &reply {
            Ok(r) => r.usage,
            Err(e) => e.usage,
        };
        self.usage
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(usage);
        reply
    }
}

impl Psynive {
    /// Advance at most one unit of background knowledge, publishing drafts first.
    ///
    /// # Errors
    /// Fails for an invalid partner, cancellation or a failure preparing, executing or
    /// committing the knowledge job.
    pub fn run_knowledge_step(
        &self,
        partner_id: &str,
        generator: &dyn Generator,
        embedding: Option<&Embedding<'_>>,
        cancel: &Cancel,
    ) -> Result<KnowledgeReport> {
        let Some((query, scopes)) = self.knowledge_work(partner_id, embedding, cancel)? else {
            return Ok(KnowledgeReport::default());
        };
        let meter = Meter {
            inner: generator,
            usage: Mutex::default(),
        };
        let step = self.memory.run_llm_step(
            query,
            &scopes,
            &meter,
            &|_| true,
            &LlmPolicy::default(),
            cancel,
        )?;
        let LlmStep::Ran(report) = step else {
            return Ok(KnowledgeReport::default());
        };
        Ok(KnowledgeReport {
            outcome: Some(report.outcome),
            calls: report.calls,
            invalid: report.rejections.len(),
            usage: meter
                .usage
                .into_inner()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        })
    }

    fn knowledge_work(
        &self,
        partner_id: &str,
        embedding: Option<&Embedding<'_>>,
        cancel: &Cancel,
    ) -> Result<Option<(LlmWorkQuery, Vec<ScopeId>)>> {
        validate_id("partner_id", partner_id)?;
        let scopes: Vec<_> = self
            .background_scopes(partner_id, cancel)?
            .into_keys()
            .collect();
        if scopes.is_empty() {
            return Ok(None);
        }
        let entity = embedding
            .filter(|e| e.materials.background)
            .map(|e| LlmWorkQuery::Entity(e.embedder.target()));
        for query in [LlmWorkQuery::Contents, LlmWorkQuery::Plan]
            .into_iter()
            .chain(entity)
        {
            if self
                .memory
                .llm_work_status(query, &scopes, 1, cancel)?
                .pending_unleased
                == 0
            {
                continue;
            }
            return Ok(Some((query, scopes)));
        }
        Ok(None)
    }

    pub(super) fn lease_knowledge(
        &self,
        partner: &str,
        generator: &dyn Generator,
        embedding: Option<&Embedding<'_>>,
        cancel: &Cancel,
    ) -> Result<Option<LeasedLlmRequest>> {
        let Some((query, scopes)) = self.knowledge_work(partner, embedding, cancel)? else {
            return Ok(None);
        };
        let stage = query.stage();
        let leased = self.memory.lease_llm_requests(
            &LeaseLlmRequests {
                query,
                scope_ids: &scopes,
                batch: false,
                input_limit_bytes: generator.input_limit_bytes(stage),
                generator_id: generator.generator_id(stage),
                limit: 1,
                // Match the sequential memnive-core lease, including time to reopen for commit.
                ttl_ms: 1_800_000,
                plan_ready_before: None,
                contents_kind: Default::default(),
            },
            cancel,
        )?;
        Ok(leased.requests.into_iter().next())
    }

    /// Return only published claims whose entire evidence is still readable.
    ///
    /// # Errors
    /// Fails for invalid search parameters, cancellation or an error reading claims or their
    /// evidence.
    pub fn search_knowledge(
        &self,
        input: &SearchKnowledgeInput,
        embedding: Option<&Embedding<'_>>,
        cancel: &Cancel,
    ) -> Result<Vec<KnowledgeItem>> {
        validate_id("partner_id", &input.partner_id)?;
        if input.limit.is_some_and(|n| !(1..=100).contains(&n)) {
            return Err(Error::Invalid("limit"));
        }
        let scopes = self.background_scopes(&input.partner_id, cancel)?;
        if scopes.is_empty() {
            return Ok(Vec::new());
        }
        let embedding = embedding.filter(|e| e.materials.background);
        let query = SearchInput {
            scope_ids: scopes.keys().copied().collect(),
            query: input.query.clone(),
            limit: input.limit,
            min_similarity: input
                .min_similarity
                .or_else(|| embedding.and_then(|e| e.min_similarity)),
            query_vector_cache: true,
            scope: SearchScope {
                kinds: vec![RecordKind::Claim],
                include_represented: false,
            },
            ..Default::default()
        };
        let embedder = embedding.map(|e| e.embedder);
        let mut items = Vec::new();
        'hits: for hit in self.memory.search(&query, embedder, cancel)?.hits {
            let SearchRecord::Claim { claim, .. } = hit.record else {
                continue;
            };
            let Some(scope) = scopes.get(&hit.scope_id) else {
                continue;
            };
            let mut evidence = Vec::new();
            for span in claim.evidence {
                if evidence.contains(&span.input_id) {
                    continue;
                }
                if self
                    .memory
                    .get(hit.scope_id, span.input_id, cancel)?
                    .is_none()
                {
                    continue 'hits;
                }
                evidence.push(span.input_id);
            }
            if !evidence.is_empty() {
                items.push(KnowledgeItem {
                    text: claim.text,
                    source: MemorySource::Background(scope.clone()),
                    evidence,
                });
            }
        }
        Ok(items)
    }
}

// Preserve both call IDs and measurements across commit retries.
pub(super) struct KnowledgeAttempt {
    primary: KnowledgeCall,
    probe: Option<KnowledgeCall>,
}

impl KnowledgeAttempt {
    pub(super) fn generate(
        work: &LeasedLlmRequest,
        generator: &dyn Generator,
        cancel: &Cancel,
    ) -> Option<Self> {
        let request = work.request.as_ref()?;
        let primary = KnowledgeCall::generate(work, request, work.call_id, generator, cancel)?;
        let probe = if matches!(
            primary.reply,
            Err(ApiError {
                kind: ApiErrorKind::HttpStatus(400 | 413 | 422),
                ..
            })
        ) && !cancel.is_cancelled()
        {
            // Match the sequential probe in memnive-core. Change only the input.
            let mut probe = request.clone();
            probe.input = "memnive".into();
            let id = CallId::from_bytes(*uuid::Uuid::new_v4().as_bytes());
            KnowledgeCall::generate(work, &probe, id, generator, cancel)
        } else {
            None
        };
        Some(Self { primary, probe })
    }

    fn calls(&self) -> impl Iterator<Item = &KnowledgeCall> {
        std::iter::once(&self.primary).chain(&self.probe)
    }

    pub(super) fn usage(&self) -> impl Iterator<Item = TokenUsage> {
        self.calls().map(|call| match &call.reply {
            Ok(reply) => reply.usage,
            Err(error) => error.usage,
        })
    }
}

struct KnowledgeCall {
    reply: std::result::Result<Reply, ApiError>,
    record: LlmUsageRecord,
}

impl KnowledgeCall {
    fn generate(
        work: &LeasedLlmRequest,
        request: &LlmRequest,
        call_id: CallId,
        generator: &dyn Generator,
        cancel: &Cancel,
    ) -> Option<Self> {
        if cancel.is_cancelled() {
            return None;
        }
        let started_at = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let start = Instant::now();
        let reply = generator.generate(request, cancel);
        let duration_ms = start.elapsed().as_millis();
        let (usage, result) = match &reply {
            Ok(r) => (r.usage, LlmCallResult::Completed),
            Err(e) => {
                if e.kind == ApiErrorKind::Cancelled && e.usage == TokenUsage::default() {
                    return None;
                }
                (
                    e.usage,
                    LlmCallResult::Failed {
                        reason: crate::usage::failure_reason(e.kind).into(),
                    },
                )
            }
        };
        let record = LlmUsageRecord {
            batch: false,
            call_id,
            stage: work.stage,
            scope_id: work.scope_id,
            target_key: work.target_key,
            provider_id: generator.provider_id().into(),
            model_id: generator.model_id().into(),
            started_at: i64::try_from(started_at).unwrap_or(i64::MAX),
            duration_ms: u64::try_from(duration_ms).unwrap_or(u64::MAX),
            result,
            input_tokens: usage.input_tokens,
            output_tokens: usage.output_tokens,
            cached_input_tokens: usage.cached_input_tokens,
            reasoning_output_tokens: usage.reasoning_output_tokens,
        };
        let reply = reply.and_then(|r| {
            if r.generator_id == generator.generator_id(work.stage) {
                Ok(r)
            } else {
                Err(ApiError {
                    kind: ApiErrorKind::InvalidResponse,
                    usage,
                })
            }
        });
        Some(Self { reply, record })
    }
}

impl Psynive {
    // None requests a retry of the same rejected input. Never retry a paid call
    // because reopening or recording usage failed.
    pub(super) fn commit_knowledge(
        &self,
        work: &LeasedLlmRequest,
        attempt: Option<&KnowledgeAttempt>,
        cancel: &Cancel,
    ) -> Result<Option<LlmStepOutcome>> {
        let finish = Cancel::new();
        let id = work.request_id;
        let Some(attempt) = attempt else {
            if work.request.is_some() || cancel.is_cancelled() {
                self.memory.cancel_llm_request(id, &finish)?;
                return Err(memnive_core::Error::Cancelled.into());
            }
            return Ok(Some(
                match self.memory.fail_llm_request(id, Some(1), &finish)? {
                    FailLlmOutcome::MarkedFailed => {
                        LlmStepOutcome::Marked(LlmMarkReason::InputTooLarge)
                    }
                    _ => LlmStepOutcome::Stale,
                },
            ));
        };
        // Try to persist every call and consume the lease even on accounting errors.
        let mut recorded = Ok(());
        for call in attempt.calls() {
            recorded = recorded.and(self.memory.record_llm_usage(&call.record, &finish));
        }
        if matches!(recorded, Err(memnive_core::Error::UnknownScope)) {
            self.memory.fail_llm_request(id, None, &finish)?;
            return Ok(Some(LlmStepOutcome::Stale));
        }
        let outcome = match &attempt.primary.reply {
            Ok(reply) => match self.memory.complete_llm_request(
                id,
                &reply.text,
                Some(LlmPolicy::default().max_invalid),
                &finish,
            )? {
                CompleteLlmOutcome::Saved => LlmStepOutcome::Saved,
                CompleteLlmOutcome::Published => LlmStepOutcome::Published,
                CompleteLlmOutcome::Stale | CompleteLlmOutcome::AlreadyProcessed => {
                    LlmStepOutcome::Stale
                }
                CompleteLlmOutcome::Invalid(_) => {
                    recorded?;
                    return Ok(None);
                }
                CompleteLlmOutcome::MarkedFailed(_) => {
                    LlmStepOutcome::Marked(LlmMarkReason::InvalidResponse)
                }
            },
            Err(ApiError {
                kind: ApiErrorKind::HttpStatus(status),
                ..
            }) if attempt
                .probe
                .as_ref()
                .is_some_and(|probe| probe.reply.is_ok()) =>
            {
                // The public API stores INVALID_RESPONSE until memnive-core exposes
                // INPUT_REJECTED. Report the original HTTP status to the caller.
                match self.memory.fail_llm_request(id, Some(1), &finish)? {
                    FailLlmOutcome::MarkedFailed => {
                        LlmStepOutcome::Marked(LlmMarkReason::InputRejected(*status))
                    }
                    _ => LlmStepOutcome::Stale,
                }
            }
            Err(error) => {
                self.memory.fail_llm_request(id, None, &finish)?;
                LlmStepOutcome::ApiFailed(*error)
            }
        };
        recorded?;
        Ok(Some(outcome))
    }
}
