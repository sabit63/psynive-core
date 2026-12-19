use crate::{
    Cancel, Embedding, Error, InputId, MemorySource, Psynive, Result, TokenUsage, validate_id,
};
use memnive_core::{
    ApiError, Generator, GeneratorId, LlmPolicy, LlmRequest, LlmStep, LlmStepOutcome, LlmWorkQuery,
    RecordKind, Reply, SearchInput, SearchRecord, SearchScope, Stage,
};
use std::sync::Mutex;

#[derive(Debug, Default, PartialEq, Eq)]
pub struct KnowledgeReport {
    /// None when there was no runnable work.
    pub outcome: Option<LlmStepOutcome>,
    pub calls: u32,
    pub invalid: usize,
    /// One entry per call, including retries and provider checks.
    pub usage: Vec<TokenUsage>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnowledgeItem {
    pub text: String,
    pub source: MemorySource,
    pub evidence: Vec<InputId>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct SearchKnowledgeInput {
    pub partner_id: String,
    pub query: String,
    pub limit: Option<u32>,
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
        self.usage.lock().unwrap().push(usage);
        reply
    }
}

impl Psynive {
    /// Advance at most one unit of background knowledge, publishing drafts first.
    pub fn run_knowledge_step(
        &self,
        partner_id: &str,
        generator: &dyn Generator,
        embedding: Option<&Embedding<'_>>,
        cancel: &Cancel,
    ) -> Result<KnowledgeReport> {
        validate_id("partner_id", partner_id)?;
        let scopes: Vec<_> = self
            .background_scopes(partner_id, cancel)?
            .into_keys()
            .collect();
        if scopes.is_empty() {
            return Ok(KnowledgeReport::default());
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
            let LlmStep::Ran(report) = step else { break };
            return Ok(KnowledgeReport {
                outcome: Some(report.outcome),
                calls: report.calls,
                invalid: report.rejections.len(),
                usage: meter.usage.into_inner().unwrap(),
            });
        }
        Ok(KnowledgeReport::default())
    }

    /// Return only published claims whose entire evidence is still readable.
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
