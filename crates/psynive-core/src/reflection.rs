mod earlier;
mod material;
mod parse;
mod render;
mod step;

#[cfg(test)]
pub(crate) use earlier::earlier_sql_from;
use parse::parse_proposal;
pub(crate) use render::seed_reflection_input;
use step::ProbeAttempt;

use crate::{
    ApiError, ApiErrorKind, Belief, BeliefId, Cancel, Error, InputId, LeaseOutcome, Message,
    Proposal, Psynive, Rejection, Result, Stance, TokenUsage, TraceId,
};
#[cfg(test)]
use crate::{BeliefScope, BeliefStatus};
use std::collections::HashMap;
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
    // Detached pairs have no stance and cannot authorize a recalled link.
    linked: Vec<(BeliefId, TraceId, Option<Stance>)>,
    // Includes evidence detached by an administrator between pieces.
    linked_values: Vec<(String, TraceId)>,
    handles: Box<Handles>,
    piece: Option<Piece>,
}

impl ReflectionMaterial {
    /// Partner whose pending traces were selected.
    pub fn partner_id(&self) -> &str {
        &self.partner_id
    }

    /// Session containing the target utterances.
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
    ///
    /// # Errors
    /// Returns a diagnostic for malformed replies, invalid handles or inconsistent evidence.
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

/// Outcome of fitting one pending batch to the input limit.
#[derive(Debug, Clone, PartialEq)]
pub enum PreparedReflection {
    /// A request that fits the supplied budget.
    Ready(ReflectionMaterial),
    /// Even the reduced request exceeds the budget.
    InputTooLarge {
        /// Partner whose review is affected.
        partner_id: String,
        /// Session containing the blocked target.
        session_id: String,
        /// Traces selected for the oversized request.
        targets: Vec<TraceId>,
        /// Bytes required by the reduced request.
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

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Piece {
    pub trace: TraceId,
    pub start: usize,
    pub end: usize,
    pub more: bool,
}

/// Reflection skips a partner whose failure count reaches this.
pub const REFLECTION_FAILURE_LIMIT: u32 = 3;

/// Recorded failures that can suspend automatic review for one partner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReflectionFailure {
    /// Partner whose review is affected.
    pub partner_id: String,
    /// Count compared with [`REFLECTION_FAILURE_LIMIT`].
    pub failures: u32,
}

/// Snapshot of outstanding reviews and conditions that can block progress.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReflectionStatus {
    /// Includes unreviewed traces of skipped partners.
    pub pending_traces: usize,
    /// All nonzero counts, ordered by partner ID.
    pub failures: Vec<ReflectionFailure>,
    /// Partners whose requests exceeded the configured limit.
    pub too_large: Vec<ReflectionTooLarge>,
    /// Provider rejections confirmed by a short check.
    pub input_rejected: Vec<ReflectionInputRejected>,
    /// Active reservation, if one is held.
    pub lease: Option<crate::LearningLeaseInfo>,
}

/// Size recorded for a blocked partner's request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReflectionTooLarge {
    /// Partner whose review is affected.
    pub partner_id: String,
    /// Bytes required by the reduced request.
    pub required_bytes: usize,
}

/// A rejected request whose short check succeeded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReflectionInputRejected {
    /// Partner skipped until the rejection is cleared.
    pub partner_id: String,
    /// Session that triggered the rejection.
    pub session_id: String,
    /// HTTP status of the original response.
    pub http_status: u16,
    /// Model used for the rejected request.
    pub model_id: String,
    /// Byte budget in effect during preparation.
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
    /// Stable model identifier for accounting, subject to the same constraints as the provider
    /// ID.
    fn model_id(&self) -> &str;
    /// Combined UTF-8 byte limit for instructions, input and response schema.
    /// Read once per reflection step.
    fn input_limit_bytes(&self) -> u32;
    /// Asked right before each model call. `false` skips the call without counting a failure.
    fn permit(&self, _call: &CallRequest<'_>) -> bool {
        true
    }
    /// Sends one prepared request and returns the provider's reply and usage.
    ///
    /// # Errors
    /// Report authentication, transport, cancellation or response failures with any available
    /// usage.
    fn generate(
        &self,
        request: &ReflectionRequest,
        cancel: &Cancel,
    ) -> std::result::Result<ReflectionReply, ApiError>;
}

/// Stage requesting a model call or holding a reservation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ModelCallKind {
    /// Review one partner's pending experience.
    Reflection,
    /// Reconcile evidence across beliefs.
    Consolidation,
    /// Vector leases only. Embeddings are accounted for in `VectorReport`.
    Vector,
}

impl ModelCallKind {
    /// Returns the lowercase stage name used in storage.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Reflection => "reflection",
            Self::Consolidation => "consolidation",
            Self::Vector => "vector",
        }
    }
}

/// Metadata available to the generator before it permits a call.
pub struct CallRequest<'a> {
    /// Stage proposing the request.
    pub kind: ModelCallKind,
    /// Partner under review, absent for consolidation.
    pub partner_id: Option<&'a str>,
    /// Prepared content to be sent if permitted.
    pub request: &'a ReflectionRequest,
}

/// One recorded generation request, including failed sends and short checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelCall {
    /// Local row number, also used to link probes to their original calls.
    pub call_id: i64,
    /// Link to the rejected request if this call was a short check.
    pub probe: Option<ReflectionProbe>,
    /// Learning stage that issued the call.
    pub kind: ModelCallKind,
    /// Partner under review, absent for consolidation.
    pub partner_id: Option<String>,
    /// Model identifier recorded at generation or manual commit.
    pub model_id: String,
    /// Start time in UTC Unix milliseconds.
    pub called_at: i64,
    /// Recorded outcome label for this request.
    pub outcome: String,
    /// Prompt tokens reported by the provider, if known.
    pub input_tokens: Option<u64>,
    /// Generated tokens reported by the provider, if known.
    pub output_tokens: Option<u64>,
    /// Input tokens served from cache, if reported.
    pub cached_input_tokens: Option<u64>,
    /// Output tokens used for reasoning, if reported.
    pub reasoning_output_tokens: Option<u64>,
}

/// Provenance of a short request testing a provider rejection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReflectionProbe {
    /// Local call ID of the rejected request.
    pub original_call_id: i64,
    /// HTTP status that prompted the check.
    pub original_status: u16,
}

impl Psynive {
    /// Counts calls from the given Unix millisecond onward, including future timestamps
    /// if the clock has moved backward.
    ///
    /// # Errors
    /// Fails if the count cannot be read or represented as a platform size.
    pub fn count_model_calls_since(&self, since_ms: i64) -> Result<usize> {
        let count: i64 = self.db.query_row(
            "SELECT count(*) FROM llm_usage WHERE started_at >= ?",
            [since_ms],
            |row| row.get(0),
        )?;
        usize::try_from(count).map_err(|_| Error::Invalid("model_call_count"))
    }

    /// Lists calls in insertion order with any links to original requests.
    ///
    /// # Errors
    /// Fails if usage rows or probe metadata cannot be read or decoded.
    pub fn list_model_calls(&self) -> Result<Vec<ModelCall>> {
        let mut stmt = self.db.prepare(
            "SELECT row_id, stage, partner_id, model_id, started_at, outcome, input_tokens,
                    output_tokens, cached_input_tokens, reasoning_output_tokens,
                    original_call_id, original_status
             FROM llm_usage LEFT JOIN reflection_probe ON reflection_probe.call_id = row_id ORDER BY row_id",
        )?;
        let mut rows = stmt.query([])?;
        let mut calls = Vec::new();
        while let Some(r) = rows.next()? {
            calls.push(ModelCall {
                call_id: r.get(0)?,
                probe: match r.get(10)? {
                    Some(original_call_id) => Some(ReflectionProbe {
                        original_call_id,
                        original_status: r.get(11)?,
                    }),
                    None => None,
                },
                kind: match r.get::<_, String>(1)?.as_str() {
                    "reflection" => ModelCallKind::Reflection,
                    "consolidation" => ModelCallKind::Consolidation,
                    _ => return Err(Error::Invalid("stage")),
                },
                partner_id: r.get(2)?,
                model_id: r.get(3)?,
                called_at: r.get(4)?,
                outcome: r.get(5)?,
                input_tokens: r.get::<_, Option<i64>>(6)?.map(|v| v as u64),
                output_tokens: r.get::<_, Option<i64>>(7)?.map(|v| v as u64),
                cached_input_tokens: r.get::<_, Option<i64>>(8)?.map(|v| v as u64),
                reasoning_output_tokens: r.get::<_, Option<i64>>(9)?.map(|v| v as u64),
            });
        }
        Ok(calls)
    }
}

/// Structured input shared by reflection and consolidation generators.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReflectionRequest {
    /// Task instructions for the selected stage.
    pub instructions: &'static str,
    /// Rendered material to review.
    pub input: String,
    /// JSON schema expected of the reply.
    pub response_schema: &'static str,
    /// Number of utterances selected for review.
    pub target_utterances: u32,
    /// Number of open beliefs reported to the generator.
    pub open_beliefs: u32,
}

/// Provider response before proposal validation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReflectionReply {
    /// Raw generated text to parse against the requested schema.
    pub text: String,
    /// Token counts reported for this call.
    pub usage: TokenUsage,
    /// Optional provider termination reason, used to detect truncation.
    pub stop_reason: Option<String>,
}

/// Result of reviewing one batch, including any short provider check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReflectionRun {
    /// Partner selected for the review.
    pub partner_id: String,
    /// Session containing the selected traces.
    pub session_id: String,
    /// Traces targeted even if review could not finish.
    pub targets: Vec<TraceId>,
    /// Usage of the original request only.
    pub usage: TokenUsage,
    /// Separate accounting for a short check, if attempted or skipped.
    pub probe: Option<Box<ProbeOutcome>>,
    /// Disposition of the review.
    pub result: ReflectionResult,
}

/// Outcome of testing a rejection with shorter input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProbeOutcome {
    /// The provider returned a reply. Only its usage is retained.
    Responded(TokenUsage),
    /// The check failed with the supplied provider error.
    Failed(ApiError),
    /// The generator declined the check.
    NotPermitted,
    /// No call remained in the step budget.
    BudgetExhausted,
    /// Cancellation prevented sending the check.
    Aborted,
}

impl ProbeOutcome {
    /// `Some` even when every token count of a sent request was unknown.
    pub fn usage(&self) -> Option<TokenUsage> {
        match self {
            Self::Responded(usage) => Some(*usage),
            Self::Failed(error) => Some(error.usage),
            _ => None,
        }
    }
}

impl ReflectionRun {
    /// Counts sent requests, including a short check even if it failed.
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

/// How a reflection step affected the pending review.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ReflectionResult {
    /// Short input accepted. This partner stays pending until cleared.
    InputRejected(u16),
    /// The generator declined the original call.
    NotPermitted,
    /// The smallest prepared input exceeded the limit before sending.
    InputTooLarge {
        /// Bytes required by the reduced request.
        required_bytes: usize,
    },
    /// The proposal was accepted.
    Applied {
        /// Operations and review targets submitted for application.
        proposal: Proposal,
        /// Identifiers assigned to new statements.
        created: Vec<BeliefId>,
    },
    /// The review produced no proposed operations.
    NoProposal,
    /// Validation or a concurrent change prevented application.
    Rejected(Rejection),
    /// The reply could not be parsed as a valid proposal.
    Invalid(String),
    /// The original request failed at the provider or transport layer.
    Failed(ApiErrorKind),
}

/// Opaque result of generating an original request and, when needed, its
/// short check. Bound to the material and lease used for generation.
pub struct ReflectionAttempt {
    material: ReflectionMaterial,
    pub(crate) token: Option<crate::LearningLeaseToken>,
    pub(crate) primary: LeaseOutcome,
    probe: Option<ProbeAttempt>,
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

    /// Combined UTF-8 bytes of instructions, rendered input and response schema.
    pub fn size(&self) -> usize {
        self.instructions.len() + self.input.len() + self.response_schema.len()
    }
}

/// Baseline request sizes before adding experience.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SeedFit {
    /// Bytes needed to review with the seed alone.
    pub reflection_bytes: usize,
    /// Bytes needed to consolidate with the seed alone.
    pub consolidation_bytes: usize,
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
