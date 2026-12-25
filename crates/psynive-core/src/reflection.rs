use crate::markdown;
use crate::{
    ApiError, ApiErrorKind, ApplyOutcome, Belief, BeliefId, BeliefScope, BeliefStatus, Cancel,
    Error, InputId, LeaseOutcome, Link, Message, Operation, Proposal, ProposalId, ProposedScope,
    Psynive, Rejection, Result, Stance, TokenUsage, Trace, TraceId, read_trace,
};
use memnive_core::{ConversationContext, ConversationContextInput, Memory, ScopeId};
use rusqlite::OptionalExtension;
use serde::{Deserialize, Deserializer};
use std::collections::{HashMap, HashSet};
use std::fmt::Write;
use std::sync::LazyLock;

struct ReflectionWindow {
    read_bytes: usize,
    targets: Vec<TraceId>,
    conversation: Vec<ConversationMessage>,
    earlier: Vec<EarlierUtterance>,
    read_inputs: Vec<InputId>,
}

#[derive(Debug, Clone, PartialEq)]
struct EarlierUtterance {
    trace_id: TraceId,
    utterance: Message,
    preceding: Option<Message>,
    following: Option<Message>,
}

/// Model-free reflection input for one partner's oldest pending session.
/// It includes hypotheses, replaced beliefs and beliefs withheld from this partner.
/// Keep it out of model calls that generate a reply.
#[derive(Debug, Clone, PartialEq)]
pub struct ReflectionMaterial {
    partner_id: String,
    session_id: String,
    targets: Vec<TraceId>,
    base_version: u64,
    input_limit_bytes: u32,
    request: ReflectionRequest,
    read_inputs: Vec<InputId>,
    linked: Vec<(BeliefId, TraceId, Stance)>,
    linked_values: Vec<(String, TraceId)>,
    handles: Box<Handles>,
    piece: Option<Piece>,
}

impl ReflectionMaterial {
    pub fn partner_id(&self) -> &str {
        &self.partner_id
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// Traces this material reviews, after shrinking.
    pub fn targets(&self) -> &[TraceId] {
        &self.targets
    }

    /// State version the input was built from.
    pub fn base_version(&self) -> u64 {
        self.base_version
    }

    /// The same request `run_reflection_step` would send.
    pub fn request(&self) -> &ReflectionRequest {
        &self.request
    }

    /// Inputs shown in `conversation` and `earlier`, including contextual replies.
    pub fn read_inputs(&self) -> &[InputId] {
        &self.read_inputs
    }

    /// Reads a reply in the request's response schema, under the same rules as reflection,
    /// into a proposal with these targets, read inputs and base version.
    pub fn proposal(&self, reply: &str) -> std::result::Result<Proposal, String> {
        let linked_values = if self.piece.is_some() {
            &self.linked_values[..]
        } else {
            &[]
        };
        let mut proposal = parse_proposal(
            reply,
            &self.targets,
            &self.linked,
            linked_values,
            &self.handles,
            self.base_version,
        )?;
        if self.piece.is_some_and(|piece| piece.more) {
            proposal.reviewed_trace_ids.clear();
        }
        proposal.read_inputs.clone_from(&self.read_inputs);
        Ok(proposal)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum PreparedReflection {
    Ready(ReflectionMaterial),
    InputTooLarge {
        partner_id: String,
        session_id: String,
        targets: Vec<TraceId>,
        required_bytes: usize,
    },
}

struct ConversationMessage {
    trace: Option<TraceId>,
    speaker: &'static str,
    text: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
struct Handles {
    messages: HashMap<String, TraceId>,
    beliefs: HashMap<String, BeliefId>,
    values: HashMap<String, String>,
}

struct ReflectionView<'a> {
    seed: &'a crate::Seed,
    beliefs: &'a [Belief],
    earlier: &'a [EarlierUtterance],
    conversation: &'a [ConversationMessage],
    targets: &'a [TraceId],
}

const CONTEXT_BYTES: usize = 4096;
const MIN_PIECE_BYTES: usize = 4096;
const OMISSION: &str = "\n[omitted]\n";

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Piece {
    pub trace: TraceId,
    pub start: usize,
    pub end: usize,
    pub more: bool,
}

fn continuation(before: bool, after: bool) -> String {
    format!("- continuesBefore: {before}\n- continuesAfter: {after}\n")
}

// The fixed part includes the entire request except the target's fenced text.
// A short final piece still needs the same budget, not padding in the input.
fn fit_piece(
    trace: TraceId,
    text: &str,
    start: usize,
    fixed: usize,
    limit: usize,
) -> std::result::Result<Option<Piece>, usize> {
    let remaining = &text[start..];
    let flags = continuation(start != 0, true).len();
    let prefix = &remaining[..remaining.floor_char_boundary(MIN_PIECE_BYTES.min(remaining.len()))];
    let minimum = fixed
        + flags
        + usize::from(prefix.len() == remaining.len())
        + markdown::text_bytes(prefix)
        + MIN_PIECE_BYTES
        - prefix.len();
    // A short unsplit message may need less space than the minimum piece.
    // Never scan a large original to measure a request that cannot fit.
    if start == 0 && fixed + remaining.len() <= minimum.max(limit) {
        let whole = fixed + markdown::text_bytes(remaining);
        if whole <= limit {
            return Ok(None);
        }
        if limit < minimum {
            return Err(whole.min(minimum));
        }
    }
    if limit < minimum {
        return Err(minimum);
    }
    let budget = limit - fixed - flags;
    let part = memnive_core::first_piece(remaining, |candidate| {
        // "false" on the last piece costs one more byte than "true".
        candidate.len() <= budget
            && markdown::text_bytes(candidate) + usize::from(candidate.len() == remaining.len())
                <= budget
    })
    .ok_or(minimum)?;
    let end = start + part.len();
    Ok(Some(Piece {
        trace,
        start,
        end,
        more: end < text.len(),
    }))
}

impl ReflectionWindow {
    fn earlier_bodies(&mut self) -> impl Iterator<Item = &mut String> {
        self.earlier
            .iter_mut()
            .flat_map(|item| {
                item.preceding
                    .iter_mut()
                    .chain([&mut item.utterance])
                    .chain(&mut item.following)
            })
            .map(|m| &mut m.text)
    }

    fn excerpt_context(&mut self) {
        self.earlier_bodies().for_each(excerpt);
        for message in &mut self.conversation {
            if !message.trace.is_some_and(|id| self.targets.contains(&id)) {
                excerpt(&mut message.text);
            }
        }
    }

    fn body_bytes(&mut self) -> usize {
        self.earlier_bodies().map(|s| s.len()).sum::<usize>()
            + self
                .conversation
                .iter()
                .map(|m| m.text.len())
                .sum::<usize>()
    }

    fn shrink(&mut self) -> bool {
        if !self.earlier.is_empty() {
            self.earlier.remove(0);
        } else if self.targets.len() > 1 {
            self.targets.pop();
            // Equal timestamps can order targets differently in the conversation.
            if let Some(last) = self
                .conversation
                .iter()
                .rposition(|message| message.trace.is_some_and(|id| self.targets.contains(&id)))
            {
                self.conversation.truncate(last + 2);
                self.read_inputs.truncate(self.conversation.len());
            }
        } else if self.targets.len() == 1
            && self
                .conversation
                .first()
                .is_some_and(|message| message.trace != Some(self.targets[0]))
        {
            self.conversation.remove(0);
            self.read_inputs.remove(0);
        } else {
            return false;
        }
        true
    }
}

fn excerpt(text: &mut String) {
    if text.len() > CONTEXT_BYTES {
        let remaining = CONTEXT_BYTES - OMISSION.len();
        let head = text.floor_char_boundary(remaining / 2);
        let tail = text.ceil_char_boundary(text.len() - remaining.div_ceil(2));
        *text = format!("{}{OMISSION}{}", &text[..head], &text[tail..]);
    }
}

impl ReflectionView<'_> {
    fn render(&self) -> (String, Handles) {
        self.render_with_piece(None)
    }

    fn render_with_piece(&self, piece: Option<Piece>) -> (String, Handles) {
        let mut out = String::from(markdown::TITLE);
        let mut handles = Handles::default();
        out.push('\n');
        markdown::fields(&mut out, &[("persona", Some(&self.seed.name))]);
        if self.conversation.iter().any(|item| item.speaker == "host")
            || self.earlier.iter().any(|item| {
                item.preceding
                    .iter()
                    .chain(&item.following)
                    .any(|reply| reply.speaker == "host")
            })
        {
            out.push('\n');
            out.push_str(include_str!("../prompts/shared_reflection.md"));
        }
        out.push_str("\n## values\n");
        for value in self
            .seed
            .values
            .iter()
            .filter(|v| v.rigidity != crate::Rigidity::HardBoundary)
        {
            let handle = format!("v{}", handles.values.len() + 1);
            writeln!(out, "\n### {handle}\n").unwrap();
            handles.values.insert(handle, value.id.clone());
            markdown::text(&mut out, &value.statement);
        }
        out.push_str("\n## beliefs\n");
        let names: HashMap<_, _> = self
            .beliefs
            .iter()
            .enumerate()
            .map(|(i, b)| (b.id, format!("b{}", i + 1)))
            .collect();
        for belief in self.beliefs {
            let handle = &names[&belief.id];
            handles.beliefs.insert(handle.clone(), belief.id);
            writeln!(out, "\n### {handle}\n").unwrap();
            let kind = if belief.is_seed {
                "seed"
            } else if belief.scope == BeliefScope::Global {
                "rule"
            } else if belief.status == BeliefStatus::Hypothesis {
                "hypothesis"
            } else {
                "partner"
            };
            markdown::fields(&mut out, &[("kind", Some(kind))]);
            if kind == "hypothesis" {
                writeln!(out, "- support: {}", belief.evidence.support.traces).unwrap();
            }
            if let Some(name) = belief.replaces.and_then(|id| names.get(&id)) {
                markdown::fields(&mut out, &[("replaces", Some(name))]);
            }
            out.push('\n');
            markdown::text(&mut out, &belief.statement);
        }
        let mut message = |out: &mut String, trace: Option<TraceId>, speaker: &str, text: &str| {
            if let Some(id) = trace {
                let handle = format!("m{}", handles.messages.len() + 1);
                writeln!(out, "\n### {handle}\n").unwrap();
                handles.messages.insert(handle, id);
            } else {
                out.push_str("\n### context\n\n");
            }
            markdown::fields(out, &[("speaker", Some(speaker))]);
            let visible = if let Some(part) = piece.filter(|part| trace == Some(part.trace)) {
                out.push_str(&continuation(part.start != 0, part.more));
                &text[part.start..part.end]
            } else {
                text
            };
            out.push('\n');
            markdown::text(out, visible);
        };
        out.push_str("\n## earlier\n");
        for item in self.earlier {
            if let Some(reply) = &item.preceding {
                message(&mut out, None, &reply.speaker, &reply.text);
            }
            message(
                &mut out,
                Some(item.trace_id),
                "partner",
                &item.utterance.text,
            );
            if let Some(reply) = &item.following {
                message(&mut out, None, &reply.speaker, &reply.text);
            }
        }
        out.push_str("\n## conversation\n");
        for item in self.conversation {
            message(
                &mut out,
                item.trace.filter(|id| self.targets.contains(id)),
                item.speaker,
                &item.text,
            );
        }
        (out, handles)
    }
}

const EARLIER_SESSION_LIMIT: usize = 3;
const EARLIER_UTTERANCE_LIMIT: usize = 20;

pub(super) fn earlier_sql_from(
    traces: &str,
    bounded: bool,
    reviewed_only: bool,
    session_count: usize,
) -> String {
    let mut select = format!(
        "SELECT trace_id, partner_id, session_id, input_id, occurred_at, weight, reviewed_at
         FROM {traces} t WHERE partner_id = ?1
           AND EXISTS (SELECT 1 FROM recorded_input r
                       WHERE r.input_id = t.input_id AND r.partner_id = ?1)
           AND NOT EXISTS (SELECT 1 FROM forgotten_input f WHERE f.input_id = t.input_id)",
    );
    if bounded {
        select.push_str(" AND (occurred_at, trace_id) < (?2, ?3)");
    } else {
        select.push_str(" AND session_id <> ?2");
    }
    if reviewed_only {
        select.push_str(" AND reviewed_at IS NOT NULL");
    }
    if session_count > 0 {
        // Merge ordered index scans only for the selected sessions.
        select = (0..session_count)
            .map(|i| format!("{select} AND session_id = ?{}", i + 4))
            .collect::<Vec<_>>()
            .join(" UNION ALL ");
    }
    select.push_str(" ORDER BY occurred_at DESC, trace_id DESC");
    select
}

/// Reflection skips a partner whose failure count reaches this.
pub const REFLECTION_FAILURE_LIMIT: u32 = 3;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReflectionFailure {
    pub partner_id: String,
    pub failures: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReflectionStatus {
    /// Includes unreviewed traces of skipped partners.
    pub pending_traces: usize,
    /// All nonzero counts, ordered by partner ID.
    pub failures: Vec<ReflectionFailure>,
    pub too_large: Vec<ReflectionTooLarge>,
    pub input_rejected: Vec<ReflectionInputRejected>,
    pub lease: Option<crate::LearningLeaseInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReflectionTooLarge {
    pub partner_id: String,
    pub required_bytes: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReflectionInputRejected {
    pub partner_id: String,
    pub session_id: String,
    pub http_status: u16,
    pub model_id: String,
    pub input_limit_bytes: u32,
    /// Unix milliseconds.
    pub marked_at: i64,
}

/// A synchronous sender. Keep the model and settings fixed across both
/// calls when reflection checks a rejection with a short input.
pub trait ReflectionGenerator {
    /// Provider recorded for each request. Both IDs must contain 1–256 Unicode scalars and no NUL.
    fn provider_id(&self) -> &str {
        "unknown"
    }
    fn model_id(&self) -> &str;
    /// Combined UTF-8 byte limit for instructions, input and response schema.
    /// Read once per reflection step.
    fn input_limit_bytes(&self) -> u32;
    /// Asked right before each model call. `false` skips the call without counting a failure.
    fn permit(&self, _call: &CallRequest<'_>) -> bool {
        true
    }
    fn generate(
        &self,
        request: &ReflectionRequest,
        cancel: &Cancel,
    ) -> std::result::Result<ReflectionReply, ApiError>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelCallKind {
    Reflection,
    Consolidation,
    /// Vector leases only. Embeddings are accounted for in VectorReport.
    Vector,
}

impl ModelCallKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Reflection => "reflection",
            Self::Consolidation => "consolidation",
            Self::Vector => "vector",
        }
    }
}

pub struct CallRequest<'a> {
    pub kind: ModelCallKind,
    pub partner_id: Option<&'a str>,
    pub request: &'a ReflectionRequest,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelCall {
    /// Local row number, also used to link probes to their original calls.
    pub call_id: i64,
    pub probe: Option<ReflectionProbe>,
    pub kind: ModelCallKind,
    pub partner_id: Option<String>,
    pub model_id: String,
    /// Start time in UTC Unix milliseconds.
    pub called_at: i64,
    pub outcome: String,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub cached_input_tokens: Option<u64>,
    pub reasoning_output_tokens: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReflectionProbe {
    pub original_call_id: i64,
    pub original_status: u16,
}

impl Psynive {
    /// Counts calls from the given Unix millisecond onward, including future timestamps
    /// if the clock has moved backward.
    pub fn count_model_calls_since(&self, since_ms: i64) -> Result<usize> {
        let count: i64 = self.db.query_row(
            "SELECT count(*) FROM llm_usage WHERE started_at >= ?",
            [since_ms],
            |row| row.get(0),
        )?;
        usize::try_from(count).map_err(|_| Error::Invalid("model_call_count"))
    }

    pub fn list_model_calls(&self) -> Result<Vec<ModelCall>> {
        let mut stmt = self.db.prepare(
            "SELECT row_id, stage, partner_id, model_id, started_at, outcome, input_tokens,
                    output_tokens, cached_input_tokens, reasoning_output_tokens,
                    original_call_id, original_status
             FROM llm_usage LEFT JOIN reflection_probe ON reflection_probe.call_id = row_id ORDER BY row_id",
        )?;
        Ok(stmt
            .query_map([], |r| {
                Ok(ModelCall {
                    call_id: r.get(0)?,
                    probe: match r.get(10)? {
                        Some(original_call_id) => Some(ReflectionProbe {
                            original_call_id,
                            original_status: r.get(11)?,
                        }),
                        None => None,
                    },
                    kind: match r.get_ref(1)?.as_str()? {
                        "reflection" => ModelCallKind::Reflection,
                        _ => ModelCallKind::Consolidation,
                    },
                    partner_id: r.get(2)?,
                    model_id: r.get(3)?,
                    called_at: r.get(4)?,
                    outcome: r.get(5)?,
                    input_tokens: r.get::<_, Option<i64>>(6)?.map(|v| v as u64),
                    output_tokens: r.get::<_, Option<i64>>(7)?.map(|v| v as u64),
                    cached_input_tokens: r.get::<_, Option<i64>>(8)?.map(|v| v as u64),
                    reasoning_output_tokens: r.get::<_, Option<i64>>(9)?.map(|v| v as u64),
                })
            })?
            .collect::<rusqlite::Result<_>>()?)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReflectionRequest {
    pub instructions: &'static str,
    pub input: String,
    pub response_schema: &'static str,
    pub target_utterances: u32,
    pub open_beliefs: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReflectionReply {
    pub text: String,
    pub usage: TokenUsage,
    pub stop_reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReflectionRun {
    pub partner_id: String,
    pub session_id: String,
    pub targets: Vec<TraceId>,
    /// Usage of the original request only.
    pub usage: TokenUsage,
    pub probe: Option<Box<ProbeOutcome>>,
    pub result: ReflectionResult,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProbeOutcome {
    Responded(TokenUsage),
    Failed(ApiError),
    NotPermitted,
    BudgetExhausted,
    Aborted,
}

impl ProbeOutcome {
    /// Some even when every token count of a sent request was unknown.
    pub fn usage(&self) -> Option<TokenUsage> {
        match self {
            Self::Responded(usage) => Some(*usage),
            Self::Failed(error) => Some(error.usage),
            _ => None,
        }
    }
}

impl ReflectionRun {
    pub fn calls(&self) -> u32 {
        match self.result {
            ReflectionResult::NotPermitted | ReflectionResult::InputTooLarge { .. } => 0,
            _ => {
                1 + u32::from(
                    self.probe
                        .as_deref()
                        .and_then(ProbeOutcome::usage)
                        .is_some(),
                )
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReflectionResult {
    /// Short input accepted. This partner stays pending until cleared.
    InputRejected(u16),
    NotPermitted,
    InputTooLarge {
        required_bytes: usize,
    },
    Applied {
        proposal: Proposal,
        created: Vec<BeliefId>,
    },
    NoProposal,
    Rejected(Rejection),
    Invalid(String),
    Failed(ApiErrorKind),
}

/// Opaque result of generating an original request and, when needed, its
/// short check. Bound to the material and lease used for generation.
pub struct ReflectionAttempt {
    material: ReflectionMaterial,
    token: Option<String>,
    pub(crate) primary: LeaseOutcome,
    probe: Option<ProbeAttempt>,
}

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
    pub(crate) fn generate(
        material: ReflectionMaterial,
        token: Option<String>,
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

const REFLECTION_INSTRUCTIONS: &str = include_str!("../prompts/reflection_instructions.md");

// Replace the conversation descriptions and speaker rules together. Keep
// the rest of the instructions identical and reuse the result across calls.
static SHARED_REFLECTION_INSTRUCTIONS: LazyLock<String> = LazyLock::new(|| {
    let mut instructions = REFLECTION_INSTRUCTIONS.to_owned();
    let start = instructions
        .find("- `## earlier`")
        .expect("reflection earlier section");
    let end = instructions
        .find("\nRules for `m` handles")
        .expect("reflection handle rules");
    instructions.replace_range(
        start..end,
        include_str!("../prompts/shared_reflection_speakers.md"),
    );
    instructions
});

impl ReflectionRequest {
    pub(crate) fn reflection(input: String, target_utterances: u32, open_beliefs: u32) -> Self {
        Self {
            instructions: REFLECTION_INSTRUCTIONS,
            input,
            response_schema: include_str!("../prompts/reflection_schema.json"),
            target_utterances,
            open_beliefs,
        }
    }

    pub fn size(&self) -> usize {
        self.instructions.len() + self.input.len() + self.response_schema.len()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SeedFit {
    pub reflection_bytes: usize,
    pub consolidation_bytes: usize,
}

impl Psynive {
    /// Returns all pending work, failure counts, input sizes and provider rejections.
    pub fn reflection_status(&self) -> Result<ReflectionStatus> {
        self.finish_releases(&Cancel::new())?;
        let tx = self.db.unchecked_transaction()?;
        let pending_traces = tx.query_row(
            &format!(
                "SELECT count(*) FROM {} WHERE reviewed_at IS NULL",
                self.text_traces()
            ),
            [],
            |row| row.get::<_, i64>(0),
        )? as usize;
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
                    required_bytes: row.get::<_, i64>(1)? as usize,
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

    /// Builds reflection input for the partner's oldest pending session without calling a model.
    /// Ignores and never writes failure counts, input size or rejection marks and call records.
    /// Returns `None` when the partner has no pending trace.
    pub fn prepare_reflection(
        &self,
        partner_id: &str,
        input_limit_bytes: u32,
        cancel: &Cancel,
    ) -> Result<Option<PreparedReflection>> {
        crate::validate_id("partner_id", partner_id)?;
        self.finish_releases(cancel)?;
        let base_version = self.state_version()?;
        let Some(first) = self.pending_partner_first(partner_id)? else {
            return Ok(None);
        };
        let seed = self.seed()?;
        let batch = self.pending_partner_batch(&first)?;
        self.build_reflection_material(
            &first,
            &batch,
            input_limit_bytes,
            base_version,
            seed,
            cancel,
        )
        .map(Some)
    }

    /// Reviews the oldest pending session, skipping partners blocked by failures, size or input rejection.
    /// Returns `None` when no eligible traces remain.
    /// Concurrent forgetting can cause a missing original or a stale proposal.
    /// Neither failure applies any changes from this step.
    /// Returns [`Error::Leased`] if this persona has an active learning lease.
    pub fn run_reflection_step(
        &self,
        generator: &dyn ReflectionGenerator,
        cancel: &Cancel,
    ) -> Result<Option<ReflectionRun>> {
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

    /// Commit once. On cancellation before a call, first release the lease
    /// and persist any original call that already completed.
    pub fn commit_reflection_attempt(&self, attempt: &ReflectionAttempt) -> Result<ReflectionRun> {
        let run = self.finish_reflection(
            &attempt.material,
            attempt.token.as_deref(),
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
        let count_failure =
            |partner_id: &str| self.record_reflection_failure(partner_id, base_version);
        let seed = self.seed()?;
        cancel.check()?;
        let input_limit_bytes = input_limit_bytes();
        let batch = self.pending_batch(input_limit_bytes, excluded_partners)?;
        let Some(first) = batch.first() else {
            return Ok(None);
        };
        let prepared = match self.build_reflection_material(
            first,
            &batch,
            input_limit_bytes,
            base_version,
            seed,
            cancel,
        ) {
            Ok(prepared) => prepared,
            Err(Error::ReflectionInputTooLarge) => {
                count_failure(&first.partner_id)?;
                return Err(Error::ReflectionInputTooLarge);
            }
            Err(error) => return Err(error),
        };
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
        token: Option<&str>,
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
                manual_model,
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

    fn pending_partner_first(&self, partner_id: &str) -> Result<Option<Trace>> {
        Ok(self.db.query_row(
            &format!("SELECT trace_id, partner_id, session_id, input_id, occurred_at, weight, reviewed_at
             FROM {traces} WHERE partner_id = ? AND reviewed_at IS NULL
             ORDER BY occurred_at, trace_id LIMIT 1", traces = self.text_traces()),
            [partner_id],
            read_trace,
        ).optional()?)
    }

    fn pending_partner_batch(&self, first: &Trace) -> Result<Vec<Trace>> {
        let mut stmt = self.db.prepare(&format!(
            "SELECT trace_id, partner_id, session_id, input_id, occurred_at, weight, reviewed_at
             FROM {traces} WHERE partner_id = ? AND session_id = ? AND reviewed_at IS NULL
             ORDER BY occurred_at, trace_id LIMIT 20",
            traces = self.text_traces()
        ))?;
        Ok(stmt
            .query_map(
                rusqlite::params![first.partner_id, first.session_id],
                read_trace,
            )?
            .collect::<rusqlite::Result<_>>()?)
    }

    fn build_reflection_material(
        &self,
        first: &Trace,
        batch: &[Trace],
        input_limit_bytes: u32,
        base_version: u64,
        seed: crate::Seed,
        cancel: &Cancel,
    ) -> Result<PreparedReflection> {
        let mut window = self.reflection_window(first, batch, cancel)?;
        let open = self.open_beliefs(&first.partner_id)?;
        let mut beliefs: Vec<_> = open
            .beliefs
            .into_iter()
            .filter(|b| {
                b.status != BeliefStatus::Hypothesis || b.is_seed || b.scope != BeliefScope::Global
            })
            .collect();
        let render = |window: &ReflectionWindow, beliefs: &[Belief], piece| {
            ReflectionView {
                seed: &seed,
                beliefs,
                earlier: &window.earlier,
                conversation: &window.conversation,
                targets: &window.targets,
            }
            .render_with_piece(piece)
        };
        let Ok(open_beliefs) = beliefs.len().try_into() else {
            return Err(Error::ReflectionInputTooLarge);
        };
        let mut request = ReflectionRequest::reflection(String::new(), 0, open_beliefs);
        if self.shared {
            request.instructions = &SHARED_REFLECTION_INSTRUCTIONS;
        }
        let limit = input_limit_bytes as usize;
        let message_budget = limit.saturating_sub(request.size());
        let mut capped = false;
        let mut handles = Handles::default();
        // A raised limit may fit the entire suffix and the unabridged reply.
        let mut piece = if window.read_bytes > 0 {
            let target = window.conversation.first().ok_or(Error::UtteranceMissing)?;
            if target.trace != Some(first.trace_id)
                || window.read_bytes >= target.text.len()
                || !target.text.is_char_boundary(window.read_bytes)
            {
                return Err(Error::Invalid("reflection read position"));
            }
            Some(Piece {
                trace: first.trace_id,
                start: window.read_bytes,
                end: target.text.len(),
                more: false,
            })
        } else {
            None
        };
        let reserve = piece.map_or(0, |part| {
            MIN_PIECE_BYTES.saturating_sub(part.end - part.start)
        });
        let fits = loop {
            // Skip the full render if the raw bodies already exceed the limit.
            if !self.shared || window.body_bytes() - window.read_bytes <= message_budget {
                (request.input, handles) = render(&window, &beliefs, piece);
                if request.size() + reserve <= limit {
                    break true;
                }
            }
            cancel.check()?;
            if self.shared && !capped {
                window.excerpt_context();
                capped = true;
            } else if !window.shrink() {
                break false;
            } else if self.shared {
                // A removed target can still be present as context.
                window.excerpt_context();
            }
        };
        request.target_utterances = window.targets.len() as u32;
        if !fits {
            // Measure the fixed part once per belief set. Only the chosen
            // prefix is written to the final request.
            let mut target = if self.shared {
                let message = window
                    .conversation
                    .first_mut()
                    .ok_or(Error::UtteranceMissing)?;
                if message.trace != Some(first.trace_id) {
                    return Err(Error::UtteranceMissing);
                }
                Some(std::mem::take(&mut message.text))
            } else {
                None
            };
            let replaced: HashSet<_> = beliefs.iter().filter_map(|b| b.replaces).collect();
            let mut candidates: Vec<_> = beliefs
                .iter()
                .filter(|b| {
                    matches!(b.scope, BeliefScope::Partner(_))
                        && !b.is_seed
                        && b.status == BeliefStatus::Hypothesis
                })
                .map(|b| {
                    let related = b.replaces.is_some()
                        || replaced.contains(&b.id)
                        || open.sources.contains_key(&b.id);
                    (related, open.last_support.get(&b.id), b.id.0)
                })
                .collect();
            candidates.sort_unstable();
            let mut candidates = candidates.into_iter();
            loop {
                cancel.check()?;
                (request.input, handles) = render(&window, &beliefs, None);
                let required_bytes = if let Some(text) = &mut target {
                    let fixed = request.size() - markdown::text_bytes("");
                    match fit_piece(first.trace_id, text, window.read_bytes, fixed, limit) {
                        Ok(selected) => {
                            piece = selected;
                            window.conversation[0].text = std::mem::take(text);
                            (request.input, handles) = render(&window, &beliefs, piece);
                            debug_assert!(request.size() <= limit);
                            break;
                        }
                        Err(required) => required,
                    }
                } else if request.size() <= limit {
                    break;
                } else {
                    request.size()
                };
                let Some((_, _, id)) = candidates.next() else {
                    return Ok(PreparedReflection::InputTooLarge {
                        partner_id: first.partner_id.clone(),
                        session_id: first.session_id.clone(),
                        targets: window.targets,
                        required_bytes,
                    });
                };
                beliefs.retain(|b| b.id.0 != id);
                request.open_beliefs -= 1;
            }
        }
        let ReflectionWindow {
            targets,
            earlier,
            mut read_inputs,
            ..
        } = window;
        for item in &earlier {
            if let Some(reply) = &item.preceding {
                read_inputs.push(reply.input_id);
            }
            read_inputs.push(item.utterance.input_id);
            if let Some(reply) = &item.following {
                read_inputs.push(reply.input_id);
            }
        }
        let linked = self.existing_reflection_links(&targets, &earlier)?;
        let linked_values = self.existing_reflection_value_links(&targets)?;
        Ok(PreparedReflection::Ready(ReflectionMaterial {
            partner_id: first.partner_id.clone(),
            session_id: first.session_id.clone(),
            targets,
            base_version,
            input_limit_bytes,
            request,
            read_inputs,
            linked,
            linked_values,
            handles: Box::new(handles),
            piece,
        }))
    }

    fn existing_reflection_links(
        &self,
        targets: &[TraceId],
        earlier: &[EarlierUtterance],
    ) -> Result<Vec<(BeliefId, TraceId, Stance)>> {
        let traces = targets
            .iter()
            .copied()
            .chain(earlier.iter().map(|item| item.trace_id));
        let mut stmt = self
            .db
            .prepare("SELECT belief_id, stance FROM belief_trace WHERE trace_id = ?")?;
        let mut linked = Vec::new();
        for trace_id in traces {
            linked.extend(
                stmt.query_map([trace_id.0], |row| {
                    Ok((
                        BeliefId(row.get(0)?),
                        if row.get::<_, String>(1)? == "support" {
                            Stance::Support
                        } else {
                            Stance::Counter
                        },
                    ))
                })?
                .map(|row| row.map(|(belief_id, stance)| (belief_id, trace_id, stance)))
                .collect::<rusqlite::Result<Vec<_>>>()?,
            );
        }
        Ok(linked)
    }

    fn existing_reflection_value_links(
        &self,
        targets: &[TraceId],
    ) -> Result<Vec<(String, TraceId)>> {
        let mut stmt = self
            .db
            .prepare("SELECT value_id FROM value_trace WHERE trace_id = ?")?;
        let mut linked = Vec::new();
        for trace_id in targets {
            linked.extend(
                stmt.query_map([trace_id.0], |row| row.get(0))?
                    .map(|row| row.map(|value_id| (value_id, *trace_id)))
                    .collect::<rusqlite::Result<Vec<_>>>()?,
            );
        }
        Ok(linked)
    }

    fn pending_batch(
        &self,
        input_limit_bytes: u32,
        excluded_partners: &[&str],
    ) -> Result<Vec<Trace>> {
        let mut stmt = self.db.prepare(&format!(
            "SELECT trace_id, partner_id, session_id, input_id, occurred_at, weight, reviewed_at
             FROM {traces}
             WHERE reviewed_at IS NULL AND (partner_id, session_id) = (
                SELECT partner_id, session_id FROM {traces}
                WHERE reviewed_at IS NULL AND partner_id NOT IN (
                    SELECT partner_id FROM reflection_input_rejected
                ) AND partner_id NOT IN (
                    SELECT partner_id FROM reflection_failure WHERE failures >= ?
                ) AND partner_id NOT IN (
                    SELECT partner_id FROM reflection_too_large WHERE required_bytes > ?
                ) AND partner_id NOT IN (SELECT value FROM json_each(?))
                ORDER BY occurred_at, trace_id LIMIT 1
             )
             ORDER BY occurred_at, trace_id LIMIT 20",
            traces = self.text_traces()
        ))?;
        Ok(stmt
            .query_map(
                rusqlite::params![
                    REFLECTION_FAILURE_LIMIT,
                    input_limit_bytes,
                    serde_json::to_string(excluded_partners)?
                ],
                read_trace,
            )?
            .collect::<rusqlite::Result<_>>()?)
    }

    fn reflection_window(
        &self,
        first: &Trace,
        batch: &[Trace],
        cancel: &Cancel,
    ) -> Result<ReflectionWindow> {
        // A late save may sort ahead of a partially read turn. Never include
        // that turn as a fresh target in another batch.
        let mut read_bytes = 0;
        let mut batch = batch;
        if self.shared {
            let mut progress = self
                .db
                .prepare_cached("SELECT read_bytes FROM shared_turn WHERE utterance_id = ?")?;
            for (index, trace) in batch.iter().enumerate() {
                let offset: i64 = progress.query_row([trace.input_id], |row| row.get(0))?;
                if offset != 0 {
                    if index == 0 {
                        read_bytes = usize::try_from(offset)
                            .map_err(|_| Error::Invalid("reflection read position"))?;
                    }
                    batch = &batch[..index.max(1)];
                    break;
                }
            }
        }
        let scope_id = self
            .scope(&first.partner_id)?
            .ok_or(Error::UtteranceMissing)?;
        let context = self
            .memory
            .conversation_context(
                &ConversationContextInput {
                    scope_id,
                    input_id: first.input_id,
                    before: if read_bytes == 0 { 10 } else { 0 },
                    after: if read_bytes == 0 { 50 } else { 1 },
                    known_at: None,
                },
                cancel,
            )?
            .ok_or(Error::UtteranceMissing)?;
        // Equal timestamps can be ordered differently by the two stores.
        let mut last = context.anchor;
        let mut targets = Vec::new();
        let mut markers = vec![None; context.memories.len()];
        for trace in batch {
            if let Some(index) = context
                .memories
                .iter()
                .position(|m| m.attributes.input_id == trace.input_id)
            {
                markers[index] = Some(trace.trace_id);
                targets.push(trace.trace_id);
                last = last.max(index);
            }
        }
        let mut conversation = Vec::new();
        let mut read_inputs = Vec::new();
        for (memory, marker) in context.memories.into_iter().zip(markers).take(last + 2) {
            if !self.can_read_conversation_input(&first.partner_id, memory.attributes.input_id)? {
                continue;
            }
            conversation.push(ConversationMessage {
                trace: marker,
                speaker: if memory.attributes.speaker.as_deref() == Some(&first.partner_id) {
                    "partner"
                } else {
                    self.reflection_reply_speaker(memory.attributes.input_id)?
                },
                text: memory.body,
            });
            read_inputs.push(memory.attributes.input_id);
        }
        let mut earlier = if read_bytes == 0 {
            self.earlier_utterances(
                scope_id,
                &first.partner_id,
                &first.session_id,
                true,
                cancel,
                |_| {},
            )?
        } else {
            Vec::new()
        };
        for item in &mut earlier {
            for reply in item.preceding.iter_mut().chain(&mut item.following) {
                reply.speaker = self.reflection_reply_speaker(reply.input_id)?.into();
            }
        }
        Ok(ReflectionWindow {
            read_bytes,
            targets,
            conversation,
            earlier,
            read_inputs,
        })
    }

    fn reflection_reply_speaker(&self, id: InputId) -> Result<&'static str> {
        if self.shared && matches!(self.shared_reply(id)?, Some((_, true))) {
            return Ok("host");
        }
        Ok("persona")
    }

    fn earlier_reply(&self, partner: &str, memory: Option<Memory>) -> Result<Option<Message>> {
        let Some(memory) = memory else {
            return Ok(None);
        };
        if memory
            .attributes
            .speaker
            .as_deref()
            .is_some_and(|s| s != partner)
            && self.can_read_conversation_input(partner, memory.attributes.input_id)?
        {
            return crate::context::message(memory).map(Some);
        }
        Ok(None)
    }

    pub(super) fn earlier_messages(
        &self,
        scope_id: ScopeId,
        partner: &str,
        session: &str,
        cancel: &Cancel,
        observe: impl FnMut(&memnive_core::MemoryAttributes),
    ) -> Result<Vec<Message>> {
        let earlier =
            self.earlier_utterances(scope_id, partner, session, false, cancel, observe)?;
        let mut seen = HashSet::new();
        let mut messages: Vec<_> = earlier
            .into_iter()
            .flat_map(|item| [item.preceding, Some(item.utterance), item.following])
            .flatten()
            .filter(|m| seen.insert(m.input_id))
            .collect();
        messages.sort_by_key(|m| m.occurred_at);
        Ok(messages)
    }

    fn earlier_contexts(
        &self,
        scope_id: ScopeId,
        partner: &str,
        batch: &[Trace],
        sessions: &HashMap<String, Option<usize>>,
        cancel: &Cancel,
    ) -> Result<Vec<Option<ConversationContext>>> {
        let mut pending = HashSet::new();
        let requests: Vec<_> = batch
            .iter()
            .map(|trace| {
                let first = sessions[&trace.session_id].is_none()
                    && pending.insert(trace.session_id.as_str());
                ConversationContextInput {
                    scope_id,
                    input_id: trace.input_id,
                    before: 1,
                    after: u32::from(first),
                    known_at: None,
                }
            })
            .collect();
        let mut contexts = self.memory.conversation_contexts(&requests, cancel)?;

        // If the first candidate was unusable, the first usable one still
        // needs its following reply. Recover those windows together.
        let mut retry = Vec::new();
        let mut positions = Vec::new();
        for (index, (trace, context)) in batch.iter().zip(&contexts).enumerate() {
            let Some(context) = context else { continue };
            let anchor = context
                .memories
                .get(context.anchor)
                .ok_or(Error::UtteranceMissing)?;
            if anchor.attributes.speaker.as_deref() == Some(partner)
                && pending.remove(trace.session_id.as_str())
                && requests[index].after == 0
                && context.more_after
            {
                positions.push(index);
                retry.push(ConversationContextInput {
                    after: 1,
                    ..requests[index].clone()
                });
            }
        }
        if !retry.is_empty() {
            let replacements = self.memory.conversation_contexts(&retry, cancel)?;
            for (index, context) in positions.into_iter().zip(replacements) {
                contexts[index] = context;
            }
        }
        Ok(contexts)
    }

    fn earlier_utterances(
        &self,
        scope_id: ScopeId,
        partner: &str,
        session: &str,
        reviewed_only: bool,
        cancel: &Cancel,
        mut observe: impl FnMut(&memnive_core::MemoryAttributes),
    ) -> Result<Vec<EarlierUtterance>> {
        // Reflection reads only what preceded this session. A shared reply also
        // quotes turns that other sessions had after it began.
        let start: Option<(i64, i64)> = if self.shared && !reviewed_only {
            None
        } else {
            self.db
                .query_row(
                    "SELECT occurred_at, trace_id FROM experience_trace
                     WHERE partner_id = ? AND session_id = ?
                     ORDER BY occurred_at, trace_id LIMIT 1",
                    [partner, session],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?
        };
        let mut sessions: HashMap<String, Option<usize>> = HashMap::new();
        let mut prefix = Vec::new();
        {
            let mut stmt = self.db.prepare_cached(&earlier_sql_from(
                self.text_traces(),
                start.is_some(),
                reviewed_only,
                0,
            ))?;
            let mut rows = match start {
                Some((at, id)) => stmt.query((partner, at, id))?,
                None => stmt.query([partner, session])?,
            };
            while let Some(row) = rows.next()? {
                cancel.check()?;
                let trace = read_trace(row)?;
                sessions.entry(trace.session_id.clone()).or_default();
                prefix.push(trace);
                if sessions.len() == EARLIER_SESSION_LIMIT
                    || prefix.len() == EARLIER_UTTERANCE_LIMIT
                {
                    break;
                }
            }
        }
        let Some(last) = prefix.last() else {
            return Ok(Vec::new());
        };

        // Resume strictly before the prefix so no trace is validated twice.
        // Keep reading if a selected trace has no usable memory.
        let mut stmt = self.db.prepare_cached(&earlier_sql_from(
            self.text_traces(),
            true,
            reviewed_only,
            sessions.len(),
        ))?;
        let params = rusqlite::params![partner, last.occurred_at, last.trace_id.0];
        let ids = sessions.keys().map(|id| id as &dyn rusqlite::ToSql);
        let remaining = stmt.query_map(
            rusqlite::params_from_iter(params.iter().copied().chain(ids)),
            read_trace,
        )?;
        let mut traces = prefix.into_iter().map(Ok).chain(remaining);
        let mut earlier: Vec<EarlierUtterance> = Vec::new();
        while earlier.len() < EARLIER_UTTERANCE_LIMIT {
            let needed = EARLIER_UTTERANCE_LIMIT - earlier.len();
            let mut batch = Vec::with_capacity(needed);
            for trace in traces.by_ref().take(needed) {
                cancel.check()?;
                batch.push(trace?);
            }
            if batch.is_empty() {
                break;
            }
            let contexts = self.earlier_contexts(scope_id, partner, &batch, &sessions, cancel)?;
            for (trace, context) in batch.into_iter().zip(contexts) {
                let Some(context) = context else {
                    if self.shared {
                        return Err(Error::UtteranceMissing);
                    }
                    continue;
                };
                for memory in &context.memories {
                    observe(&memory.attributes);
                }
                let newest = sessions.entry(trace.session_id).or_default();
                let mut memories = context.memories.into_iter();
                let previous = if context.anchor == 1 {
                    memories.next()
                } else {
                    None
                };
                let memory = memories.next().ok_or(Error::UtteranceMissing)?;
                if memory.attributes.speaker.as_deref() != Some(partner) {
                    continue;
                }
                let preceding = self.earlier_reply(partner, previous)?;
                let following = self.earlier_reply(partner, memories.next())?;
                // Equal timestamps can reverse trace order relative to memory order.
                // Keep a shared reply in its usual position before the utterance.
                if let (Some(index), Some(reply)) = (*newest, &preceding)
                    && earlier[index]
                        .following
                        .as_ref()
                        .is_some_and(|m| m.input_id == reply.input_id)
                {
                    earlier[index].following = None;
                }
                newest.get_or_insert(earlier.len());
                earlier.push(EarlierUtterance {
                    trace_id: trace.trace_id,
                    utterance: crate::context::message(memory)?,
                    preceding,
                    following,
                });
            }
        }
        earlier.reverse();
        Ok(earlier)
    }
}

pub(crate) fn seed_reflection_input(seed: &crate::Seed) -> String {
    let mut beliefs = Vec::new();
    for (index, (statement, revisable)) in seed
        .beliefs
        .iter()
        .map(|s| (s, false))
        .chain(seed.revisable_beliefs.iter().map(|s| (s, true)))
        .enumerate()
    {
        beliefs.push(Belief {
            id: BeliefId((index + 1) as i64),
            replaces: None,
            statement: statement.clone(),
            is_seed: true,
            revisable,
            scope: BeliefScope::Global,
            created_at: 0,
            status: BeliefStatus::Active,
            evidence: Default::default(),
        });
    }
    ReflectionView {
        seed,
        beliefs: &beliefs,
        earlier: &[],
        conversation: &[],
        targets: &[],
    }
    .render()
    .0
}

// Derived structs also accept positional arrays. The reply schema requires objects.
pub(crate) struct Object<T>(pub(crate) T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Object<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct Visitor<T>(std::marker::PhantomData<T>);
        impl<'de, T: Deserialize<'de>> serde::de::Visitor<'de> for Visitor<T> {
            type Value = Object<T>;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a JSON object")
            }

            fn visit_map<M: serde::de::MapAccess<'de>>(
                self,
                map: M,
            ) -> std::result::Result<Self::Value, M::Error> {
                T::deserialize(serde::de::value::MapAccessDeserializer::new(map)).map(Object)
            }
        }
        deserializer.deserialize_map(Visitor(std::marker::PhantomData))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Response {
    beliefs: Vec<Object<NewBelief>>,
    links: Vec<Object<ExistingLink>>,
    archive: Vec<String>,
    values: Vec<Object<ValueLink>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewBelief {
    statement: String,
    evidence: Vec<Object<Evidence>>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    replaces: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Evidence {
    message: String,
    stance: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ValueLink {
    value: String,
    message: String,
    stance: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExistingLink {
    belief: String,
    message: String,
    stance: String,
}

/// An earlier utterance is linked only with a current one of the same stance on the same belief,
/// so a correction alone cannot establish a belief from earlier support.
fn recalled_alongside(links: &[Link], targets: &[TraceId]) -> std::result::Result<(), String> {
    for stance in [Stance::Support, Stance::Counter] {
        let (current, earlier): (Vec<&Link>, Vec<&Link>) = links
            .iter()
            .filter(|link| link.stance == stance)
            .partition(|link| targets.contains(&link.trace_id));
        if current.is_empty() && !earlier.is_empty() {
            return Err(format!(
                "earlier {stance:?} needs one from this conversation"
            ));
        }
    }
    Ok(())
}

pub(crate) fn proposal_json(text: &str) -> &str {
    let text = text.trim();
    text.strip_prefix("```json")
        .and_then(|s| s.strip_suffix("```"))
        .unwrap_or(text)
        .trim()
}

fn parse_proposal(
    text: &str,
    targets: &[TraceId],
    linked: &[(BeliefId, TraceId, Stance)],
    linked_values: &[(String, TraceId)],
    handles: &Handles,
    base_version: u64,
) -> std::result::Result<Proposal, String> {
    let json = proposal_json(text);
    let Object(response) =
        serde_json::from_str::<Object<Response>>(json).map_err(|e| e.to_string())?;
    let belief = |name: &str| {
        handles
            .beliefs
            .get(name)
            .copied()
            .ok_or_else(|| format!("unknown belief handle {name}"))
    };
    let link = |message: &str, stance: &str| {
        let trace_id = *handles
            .messages
            .get(message)
            .ok_or_else(|| format!("unknown message handle {message}"))?;
        let stance = match stance {
            "support" => Stance::Support,
            "counter" => Stance::Counter,
            _ => return Err(format!("unknown stance {stance}")),
        };
        Ok(Link { trace_id, stance })
    };
    let mut operations = Vec::new();
    for Object(item) in response.beliefs {
        let replaces = item.replaces.as_deref().map(belief).transpose()?;
        let evidence: Vec<Link> = item
            .evidence
            .into_iter()
            .map(|Object(e)| link(&e.message, &e.stance))
            .collect::<std::result::Result<_, _>>()?;
        if !evidence
            .iter()
            .any(|item: &Link| targets.contains(&item.trace_id) && item.stance == Stance::Support)
        {
            return Err("new belief needs support from this conversation".into());
        }
        recalled_alongside(&evidence, targets)?;
        operations.push(Operation::CreateBelief {
            scope: ProposedScope::Partner,
            statement: item.statement,
            replaces,
            links: evidence,
        });
    }

    let mut groups: Vec<(BeliefId, Vec<Link>, Vec<Link>)> = Vec::new();
    let mut positions = HashMap::new();
    for Object(item) in response.links {
        let id = belief(&item.belief)?;
        let link = link(&item.message, &item.stance)?;
        // A trace already counted for this belief is not counted again.
        if let Some((_, _, saved_stance)) = linked
            .iter()
            .find(|(belief_id, trace_id, _)| *belief_id == id && *trace_id == link.trace_id)
        {
            if targets.contains(&link.trace_id) && *saved_stance == link.stance {
                let index = *positions.entry(id).or_insert_with(|| {
                    groups.push((id, Vec::new(), Vec::new()));
                    groups.len() - 1
                });
                groups[index].2.push(link);
            }
            continue;
        }
        let index = *positions.entry(id).or_insert_with(|| {
            groups.push((id, Vec::new(), Vec::new()));
            groups.len() - 1
        });
        groups[index].1.push(link);
    }
    for (_, links, dropped_targets) in &groups {
        let recalled_links: Vec<_> = links.iter().chain(dropped_targets).copied().collect();
        recalled_alongside(&recalled_links, targets)?;
    }
    operations.extend(
        groups
            .into_iter()
            .filter(|(_, links, _)| !links.is_empty())
            .map(|(belief_id, links, _)| Operation::LinkBelief { belief_id, links }),
    );
    let mut archived = HashSet::new();
    for id in response.archive {
        let belief_id = belief(&id)?;
        if !archived.insert(belief_id) {
            return Err(format!("belief {id} is repeated in archive"));
        }
        operations.push(Operation::ArchiveBelief { belief_id });
    }
    let mut value_groups: Vec<(String, Vec<Link>)> = Vec::new();
    let mut submitted_values = HashSet::new();
    for Object(item) in response.values {
        let value = handles
            .values
            .get(&item.value)
            .ok_or_else(|| format!("unknown value handle {}", item.value))?;
        let evidence = link(&item.message, &item.stance)?;
        if !targets.contains(&evidence.trace_id) {
            return Err(format!("message {} is not a target", item.message));
        }
        let pair = (value.clone(), evidence.trace_id);
        let duplicate = !submitted_values.insert(pair.clone());
        if !duplicate && linked_values.contains(&pair) {
            continue;
        }
        if let Some((_, links)) = value_groups.iter_mut().find(|(id, _)| id == value) {
            links.push(evidence);
        } else {
            value_groups.push((value.clone(), vec![evidence]));
        }
    }
    operations.extend(
        value_groups
            .into_iter()
            .map(|(value_id, links)| Operation::LinkValue { value_id, links }),
    );
    Ok(Proposal {
        id: ProposalId::new(),
        base_version,
        reviewed_trace_ids: targets.to_vec(),
        read_inputs: Vec::new(),
        operations,
    })
}

#[cfg(test)]
#[path = "../tests/reflection/examples.rs"]
mod examples;

#[test]
fn earlier_refills_skipped_anchors_and_keeps_the_newest_valid_reply() {
    let (_root, _home, sdk) = crate::tests::setup_persona();
    let cancel = Cancel::new();
    let mut input = crate::tests::utterance("alice");
    input.dedupe_key = None;
    for at in 1..=21 {
        input.occurred_at = at;
        sdk.record_utterance(&input, &cancel).unwrap();
    }
    let reply = sdk
        .record_turn(
            &crate::TurnInput {
                partner_id: input.partner_id.clone(),
                session_id: input.session_id.clone(),
                text: "reply".into(),
                occurred_at: 22,
                dedupe_key: None,
            },
            &cancel,
        )
        .unwrap();
    // The two newest traces point to a missing input and a persona reply.
    sdk.db
        .execute(
            "INSERT INTO experience_trace(partner_id, session_id, input_id, occurred_at, weight)
         VALUES ('alice', ?, ?, 22, 1)",
            (&input.session_id, reply),
        )
        .unwrap();
    input.occurred_at = 23;
    let missing = sdk.record_utterance(&input, &cancel).unwrap();
    let scope = sdk.scope("alice").unwrap().unwrap();
    sdk.memory
        .forget(scope, &[missing.input_id], &cancel)
        .unwrap();

    let earlier = sdk
        .earlier_utterances(scope, "alice", "now", false, &cancel, |_| {})
        .unwrap();
    assert_eq!(
        earlier
            .iter()
            .map(|item| item.utterance.occurred_at)
            .collect::<Vec<_>>(),
        (2..=21).collect::<Vec<_>>()
    );
    assert_eq!(
        earlier.last().unwrap().following.as_ref().unwrap().input_id,
        reply
    );
}
