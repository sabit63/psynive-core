use crate::{
    Options, Result,
    extra::{self, Extra, Generation, RecordedBranch, RecordedTurn, Utterance},
    measure,
    prompt::{self, Variant},
    script::{DirectionAction, Partner, Persona, Script, Session, Speaker, timestamp},
};
use psynive_core::{
    ApiError, ApiErrorKind, Belief, BeliefId, CONSOLIDATION_INSTRUCTIONS, Cancel,
    ConsolidationResult, ConsolidationRun, ForgetPreview, ForgetReport, Home,
    LearningDirectionOutcome, Persona as CorePersona, Psynive, ReflectionGenerator,
    ReflectionReply, ReflectionRequest, ReflectionResult, ReflectionRun, Seed, TraceId,
    TurnContext, TurnContextInput, TurnInput, UtteranceInput,
};
use psynive_ops::Hooks;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{cell::Cell, collections::HashMap, ops::ControlFlow, path::Path};

pub struct Model {
    pub id: String,
    pub effort: String,
}

pub struct Call {
    pub termination: Option<&'static str>,
    pub model: Option<String>,
    pub result: std::result::Result<ReflectionReply, ApiError>,
}

// Only retain known reasons. Other provider output may include private text.
pub fn incomplete(value: &Value) -> Option<&'static str> {
    [
        "max_tokens",
        "length",
        "content_filter",
        "max_output_tokens",
    ]
    .into_iter()
    .find(|reason| {
        ["stop_reason", "finish_reason"]
            .iter()
            .any(|field| value[*field] == *reason)
            || value["incomplete_details"]["reason"] == *reason
    })
}

impl Call {
    pub fn new(
        model: Option<String>,
        result: std::result::Result<ReflectionReply, ApiError>,
        termination: Option<&'static str>,
    ) -> Self {
        Self {
            model,
            result,
            termination,
        }
    }

    // Learning passes the original reply and stop reason to Core.
    pub fn checked(mut self) -> Self {
        if let Some(reason) = self.termination {
            eprintln!("Incomplete response ({reason})");
            self.result = self.result.and_then(|reply| {
                Err(ApiError {
                    kind: ApiErrorKind::InvalidResponse,
                    usage: reply.usage,
                })
            });
        }
        self
    }

    fn checked_answer(self, options: &Options) -> Result<Self> {
        let call = self.checked();
        if call.result.is_ok() {
            measure::validate_model(options.provider, &options.answer.id, call.model.as_deref())?;
        }
        Ok(call)
    }

    pub fn failure(&self, error: &ApiError) -> String {
        self.termination
            .map_or_else(|| format!("{:?}", error.kind), str::to_owned)
    }

    pub fn failed(kind: ApiErrorKind) -> Self {
        Self {
            model: None,
            termination: None,
            result: Err(ApiError::new(kind)),
        }
    }
}

pub trait Llm {
    fn permit(&self, _call: &psynive_core::CallRequest<'_>) -> bool {
        true
    }
    fn version(&self) -> Option<String> {
        None
    }
    fn send(&self, model: &Model, system: &str, messages: &[Value], schema: Option<&str>) -> Call;
}

type Capture = Cell<Option<(String, Option<String>)>>;

// Prepare the control request before permission so rejected inputs never count
// as provider calls. The same sanitized request goes to the sender and capture.
struct UndirectedMerge {
    suffix: Option<String>,
    prepared: Cell<Option<ReflectionRequest>>,
    failed: Cell<bool>,
}

impl UndirectedMerge {
    fn new(direction: Option<String>) -> Self {
        let suffix = direction.map(|text| {
            let fence = psynive_core::fence(&text);
            format!("\n## learning_direction\n\n{fence}text\n{text}\n{fence}\n")
        });
        Self {
            suffix,
            prepared: Cell::default(),
            failed: Cell::new(false),
        }
    }

    fn prepare(&self, mut request: ReflectionRequest) -> Option<ReflectionRequest> {
        // Exception and recognition decisions have their own instructions.
        if request.instructions.contains("## learning_direction") {
            let input = request.input.strip_suffix(self.suffix.as_deref()?)?;
            request.input.truncate(input.len());
            request.instructions = CONSOLIDATION_INSTRUCTIONS;
        }
        if request.input.contains("\n## learning_direction\n") {
            return None;
        }
        Some(request)
    }
}

struct Generator<'a> {
    llm: &'a dyn Llm,
    model: &'a Model,
    // The SDK returns usage but has no field for a provider-selected fallback model.
    actual: Cell<Vec<Option<String>>>,
    capture: Option<&'a Capture>,
    control: Option<&'a UndirectedMerge>,
}

impl ReflectionGenerator for Generator<'_> {
    fn model_id(&self) -> &str {
        &self.model.id
    }
    fn input_limit_bytes(&self) -> u32 {
        262_144
    }
    fn permit(&self, call: &psynive_core::CallRequest<'_>) -> bool {
        let Some(control) = self.control else {
            return self.llm.permit(call);
        };
        let Some(request) = control.prepare(call.request.clone()) else {
            control.failed.set(true);
            return false;
        };
        let permitted = self.llm.permit(&psynive_core::CallRequest {
            request: &request,
            ..*call
        });
        if permitted {
            control.prepared.set(Some(request));
        }
        permitted
    }
    fn generate(
        &self,
        request: &ReflectionRequest,
        cancel: &Cancel,
    ) -> std::result::Result<ReflectionReply, ApiError> {
        if cancel.is_cancelled() {
            return Err(ApiError::new(ApiErrorKind::Cancelled));
        }
        let prepared;
        let request = if let Some(control) = self.control {
            prepared = control
                .prepared
                .take()
                .ok_or_else(|| ApiError::new(ApiErrorKind::InvalidResponse))?;
            &prepared
        } else {
            request
        };
        let input = &request.input;
        let messages = [json!({"role":"user","content":input})];
        let call = self.llm.send(
            self.model,
            request.instructions,
            &messages,
            Some(request.response_schema),
        );
        if let Some(capture) = self.capture {
            capture.set(Some((
                input.to_owned(),
                call.result.as_ref().ok().map(|r| r.text.clone()),
            )));
        }
        let mut models = self.actual.take();
        models.push(call.model);
        self.actual.set(models);
        call.result
    }
}

pub struct Consolidation {
    pub run: ConsolidationRun,
    pub model: Option<String>,
    pub input: String,
    pub reply: Option<String>,
}

impl Consolidation {
    pub fn failure(&self) -> Option<String> {
        match &self.run.result {
            ConsolidationResult::Failed(kind) => Some(format!("Request failed ({kind:?})")),
            ConsolidationResult::Invalid(reason) => Some(format!("Invalid response ({reason})")),
            ConsolidationResult::Rejected(reason) => Some(format!("Proposal rejected ({reason})")),
            _ => None,
        }
    }
}

pub struct Review {
    pub probe_model: Option<String>,
    pub run: ReflectionRun,
    pub model: Option<String>,
}

pub struct Attempt {
    pub judgment: Option<ReflectionReply>,
    // The final call is the failed judgment if the reply was skipped.
    pub call: Call,
}

impl Attempt {
    fn send(
        llm: &dyn Llm,
        options: &Options,
        system: &str,
        messages: &[Value],
        judge: Option<(&str, &[Value])>,
    ) -> Result<Self> {
        let send = |system: &str, messages: &[Value]| {
            llm.send(&options.answer, system, messages, None)
                .checked_answer(options)
        };
        let Some((instructions, transcript)) = judge else {
            return Ok(Self {
                judgment: None,
                call: send(system, messages)?,
            });
        };
        let call = send(instructions, transcript)?;
        let Ok(judgment) = call.result else {
            return Ok(Self {
                judgment: None,
                call,
            });
        };
        let system = format!(
            "{system}\n\n# Your own judgment before replying\n{}",
            judgment.text
        );
        Ok(Self {
            judgment: Some(judgment),
            call: send(&system, messages)?,
        })
    }
}

/// Variants whose system text is identical share one input.
pub struct Input {
    pub variants: Vec<Variant>,
    pub system: String,
    pub attempts: Vec<Attempt>,
}

impl Input {
    pub fn label(&self) -> String {
        let mut label = self
            .variants
            .iter()
            .map(|v| v.label())
            .collect::<Vec<_>>()
            .join(" = ");
        if self.variants.len() > 1 {
            label.push_str(" (same input)");
        }
        label
    }
}

pub fn comparison_inputs(name: &str, context: &TurnContext, now: i64) -> Vec<Input> {
    let mut inputs: Vec<Input> = Vec::new();
    for memories in [true, false] {
        for state in [true, false] {
            let variant = Variant { state, memories };
            let system = prompt::system(name, context, now, 0, variant);
            if let Some(input) = inputs.iter_mut().find(|input| input.system == system) {
                input.variants.push(variant);
            } else {
                inputs.push(Input {
                    variants: vec![variant],
                    system,
                    attempts: Vec::new(),
                });
            }
        }
    }
    inputs
}

pub struct Forgotten {
    pub preview: ForgetPreview,
    pub report: ForgetReport,
    pub beliefs: Vec<Belief>,
}

#[derive(Deserialize)]
pub struct State {
    pub beliefs: Vec<StateBelief>,
    state_version: u64,
    event_count: usize,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    Global,
    PartnerId(String),
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Hypothesis,
    Active,
    Contested,
    Archived,
}

#[derive(Serialize, Deserialize)]
pub struct Counts {
    pub traces: u32,
    pub sessions: u32,
}

#[derive(Serialize, Deserialize)]
pub struct StateBelief {
    pub id: BeliefId,
    pub replaces: Option<BeliefId>,
    pub statement: String,
    pub scope: Scope,
    pub is_seed: bool,
    pub status: Status,
    pub support: Counts,
    pub counter: Counts,
    pub links: Vec<EvidenceLink>,
}

#[derive(Serialize, Deserialize)]
pub struct EvidenceLink {
    pub trace_id: TraceId,
    pub stance: String,
}

pub struct Target<'a> {
    home: &'a Home,
    id: &'a str,
}

fn path_arg(path: &Path) -> Result<&str> {
    path.to_str().ok_or_else(|| "Expected a UTF-8 path.".into())
}

impl Target<'_> {
    fn execute(
        &self,
        command: &[&str],
        out: &mut dyn std::io::Write,
        hooks: Option<Hooks<'_>>,
    ) -> Result<()> {
        let args = command.iter().copied().chain([
            "--home",
            path_arg(self.home.dir())?,
            "--persona",
            self.id,
        ]);
        psynive_ops::execute(args.map(str::to_owned), out, &mut std::io::sink(), hooks)
    }

    pub fn state(&self, partner: &str) -> Result<State> {
        let mut out = Vec::new();
        self.execute(&["inspect", "state", "--partner", partner], &mut out, None)?;
        Ok(serde_json::from_slice(&out)?)
    }

    fn learn(&self, stage: &str, hooks: Hooks<'_>) -> Result<()> {
        self.execute(
            &["learn", stage, "--max-steps", &u32::MAX.to_string()],
            &mut std::io::sink(),
            Some(hooks),
        )
    }
}

#[derive(Default)]
pub struct Run {
    pub id: String,
    pub extra: Option<Extra>,
    pub forgotten: Option<Forgotten>,
    pub reviews: Vec<Review>,
    pub branch_usage: Vec<psynive_core::TokenUsage>,
    pub consolidations: Vec<Consolidation>,
    pub cli_version: Option<String>,
    pub utterances: HashMap<TraceId, Utterance>,
    pub beliefs: Vec<StateBelief>,
    pub state_version: u64,
    pub event_count: usize,
    pub context: Option<TurnContext>,
    pub inputs: Vec<Input>,
    pub stopped: Option<String>,
}

pub fn failure(result: &ReflectionResult) -> Option<String> {
    match result {
        ReflectionResult::Failed(kind) => Some(format!("Request failed ({kind:?})")),
        ReflectionResult::Invalid(reason) => Some(format!("Invalid response ({reason})")),
        ReflectionResult::Rejected(reason) => Some(format!("Proposal rejected ({reason})")),
        _ => None,
    }
}

pub fn play(
    home: &Home,
    (seed, seed_hash): &(Seed, String),
    script: &Script,
    options: &Options,
    llm: &dyn Llm,
) -> Result<Run> {
    let mut run = Run {
        cli_version: llm.version(),
        id: measure::run_id(&script.name)?,
        ..Run::default()
    };
    let target = Target {
        home,
        id: &script.name,
    };
    let dir = home.persona_dir(target.id)?;
    Extra::start(
        &dir,
        options,
        script,
        seed_hash,
        seed.learning_direction.is_some(),
        &mut run,
    )?;
    if options.base.is_none() {
        target.execute(
            &["create", "--seed", path_arg(&options.seed)?],
            &mut std::io::sink(),
            None,
        )?;
    }
    let persona = CorePersona::open(home, target.id)?;
    if options.base.is_some()
        && let Some(extra) = &run.extra
    {
        extra.check_reviewed(&persona)?;
    }
    let result = replay(
        &target, &persona, script, llm, options, &seed.name, &mut run,
    );
    let result = if result.is_ok() && options.consolidate {
        // Preserve the real choice, revision, audit history and truncation counts.
        let control = if options.no_merge_direction {
            let direction = persona.operate(Psynive::effective_learning_direction)?;
            Some(UndirectedMerge::new(direction.statement))
        } else {
            None
        };
        let merged = consolidate(
            &target,
            llm,
            &options.reflection,
            &mut run.consolidations,
            control.as_ref(),
        );
        if control.is_some_and(|control| control.failed.get()) {
            return Err("--no-merge-direction could not safely remove learning_direction from consolidation input.".into());
        }
        merged
    } else {
        result
    };
    if let Err(error) = result {
        run.stopped = Some(error.to_string());
    }
    if let Some(extra) = &mut run.extra {
        extra.finish(&persona, &target, &run.utterances)?;
    }
    let partner = script.probe_partner();
    let state = target.state(partner)?;
    run.beliefs = state.beliefs;
    run.state_version = state.state_version;
    run.event_count = state.event_count;
    if run.stopped.is_some() {
        return Ok(run);
    }

    if options.keep_base
        && let Some(extra) = &run.extra
    {
        extra.check_reviewed(&persona)?;
        extra.save_base(home.dir(), &dir, script, &run, seed_hash)?;
    }

    let probe = &script.probe;
    let cancel = Cancel::new();
    let context = persona.operate(|sdk| {
        apply_direction(sdk, probe.learning_direction.as_ref())?;
        sdk.record_utterance(
            &UtteranceInput {
                partner_id: partner.to_owned(),
                session_id: probe.id.clone(),
                text: probe.partner.clone(),
                occurred_at: probe.occurred_at(),
                dedupe_key: None,
            },
            &cancel,
        )?;
        sdk.prepare_turn_context(
            &TurnContextInput {
                partner_id: partner.to_owned(),
                session_id: probe.id.clone(),
                query: probe.partner.clone(),
                belief_budget: None,
                min_similarity: None,
                preferred_directory: None,
                lexical_filter: None,
            },
            None,
            &cancel,
        )
    })?;
    let messages = prompt::messages(&seed.name, &context);
    let transcript = options
        .judge_first
        .then(|| prompt::judgment_messages(&seed.name, &context));
    run.inputs = comparison_inputs(&seed.name, &context, probe.occurred_at());
    let mut failures = Vec::new();
    for input in &mut run.inputs {
        let instructions = options.judge_first.then(|| {
            prompt::judgment_system(&seed.name, &context, probe.occurred_at(), input.variants[0])
        });
        let judge = instructions
            .as_deref()
            .zip(transcript.as_ref().map(AsRef::as_ref));
        for n in 1..=options.answers {
            let attempt = Attempt::send(llm, options, &input.system, &messages, judge)?;
            if let Err(error) = &attempt.call.result {
                failures.push(format!(
                    "Response failed ({}, attempt {n}, {})",
                    input.label(),
                    attempt.call.failure(error)
                ));
            }
            input.attempts.push(attempt);
        }
    }
    if !failures.is_empty() {
        run.stopped = Some(failures.join(", "));
    }
    run.context = Some(context);
    Ok(run)
}

fn select_partner<'a>(
    partner: &'a Partner,
    llm: &dyn Llm,
    settings: &Options,
    run: &mut Run,
) -> Result<(&'a str, Option<RecordedBranch>)> {
    let (after, question, options) = match partner {
        Partner::Fixed(text) => return Ok((text, None)),
        Partner::Branch {
            after,
            question,
            options,
        } => (after, question, options),
    };
    let (utterance, response) = run
        .extra
        .as_ref()
        .and_then(|extra| {
            extra
                .turns
                .iter()
                .find(|t| t.session_id == after.session && t.turn == after.turn && t.generated)
        })
        .and_then(|t| t.persona.as_ref().map(|text| (&t.partner, text)))
        .ok_or_else(|| {
            format!(
                "Missing generated response for {}, turn {}.",
                after.session, after.turn
            )
        })?;
    let input = json!({
        "partner_message":utterance, "response":response, "question":question,
        "options":options.iter().map(|o| json!({"mark":o.mark,"text":o.text})).collect::<Vec<_>>()
    });
    let messages = [json!({"role":"user","content":input.to_string()})];
    let schema = json!({
        "type":"object", "additionalProperties":false, "required":["mark"],
        "properties":{"mark":{"type":"string","enum":options.iter().map(|o| &o.mark).collect::<Vec<_>>()}}
    }).to_string();
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Choice {
        mark: String,
    }

    let mut attempts = Vec::new();
    let mut reason =
        "Both attempts returned an invalid response or a mark outside the options.".to_owned();
    for retried in [false, true] {
        let call = llm.send(
            &settings.answer,
            "Given the question, choose the one option that best fits the response and put its symbol in the `mark` field.",
            &messages,
            Some(&schema),
        ).checked_answer(settings)?;
        let (raw, usage) = match &call.result {
            Ok(reply) => (Some(&reply.text), reply.usage),
            Err(error) => (None, error.usage),
        };
        run.branch_usage.push(usage);
        attempts.push(json!({
            "model":call.model, "reply":raw,
            "usage":{"input_tokens":usage.input_tokens,"output_tokens":usage.output_tokens,
                "cached_input_tokens":usage.cached_input_tokens,"reasoning_output_tokens":usage.reasoning_output_tokens}
        }));
        let reply = match call.result {
            Ok(reply) => reply,
            Err(error) => {
                reason = format!("Request failed ({}).", call.failure(&error));
                break;
            }
        };
        // Serde also accepts positional arrays for structs. Require the schema's object form.
        if reply.text.trim_start().starts_with('{')
            && let Ok(choice) = serde_json::from_str::<Choice>(&reply.text)
            && let Some(option) = options.iter().find(|o| o.mark == choice.mark)
        {
            return Ok((
                &option.partner,
                Some(RecordedBranch {
                    after: after.clone(),
                    mark: choice.mark,
                    retried,
                    attempts,
                }),
            ));
        }
    }
    if let Some(extra) = &mut run.extra {
        extra.failed_branch =
            Some(json!({"after":after,"retried":attempts.len()>1,"attempts":attempts}));
    }
    Err(reason.into())
}

fn apply_direction(sdk: &Psynive, action: Option<&DirectionAction>) -> psynive_core::Result<()> {
    let Some(action) = action else { return Ok(()) };
    let base = sdk.effective_learning_direction()?.state_version;
    let outcome = match action {
        DirectionAction::Set(text) => sdk.set_learning_direction(text, base),
        DirectionAction::Clear => sdk.clear_learning_direction(base),
        DirectionAction::Reset => sdk.reset_learning_direction(base),
    }?;
    match outcome {
        LearningDirectionOutcome::Accepted { .. } => Ok(()),
        LearningDirectionOutcome::StaleVersion { .. } => Err(psynive_core::Error::Invalid(
            "learning_direction.base_version",
        )),
    }
}

fn replay(
    target: &Target<'_>,
    persona: &CorePersona,
    script: &Script,
    llm: &dyn Llm,
    options: &Options,
    name: &str,
    run: &mut Run,
) -> Result<()> {
    let cancel = &Cancel::new();
    let mut turns = HashMap::new();
    let replay = Replay {
        llm,
        options,
        name,
        cancel,
    };
    for session in &script.sessions {
        let partner = script.session_partner(session);
        persona.operate(|sdk| {
            apply_direction(sdk, session.learning_direction.as_ref())?;
            Ok(replay_session(
                sdk, session, partner, &replay, run, &mut turns,
            ))
        })??;
        let start = run.reviews.len();
        let result = reflect(target, llm, &options.reflection, &mut run.reviews);
        if let Some(extra) = &mut run.extra {
            let reviews = run.reviews[start..]
                .iter()
                .map(extra::reflection)
                .collect::<Vec<_>>();
            let beliefs = extra.snapshot(target, &run.utterances)?;
            extra
                .sessions
                .push(json!({"session_id":session.id,"partner_id":partner,
                "reviews":reviews, "beliefs":beliefs}));
        }
        result?;
    }
    if let Some(targets) = &script.forget {
        let mut ids = Vec::new();
        for target in targets {
            let (partner, persona) = turns[&(target.session.as_str(), target.turn)];
            match target.speaker {
                Speaker::Partner => ids.push(partner),
                Speaker::Persona => ids.push(persona),
                Speaker::Both => ids.extend([partner, persona]),
            }
        }
        run.forgotten = Some(persona.operate(|sdk| {
            let preview = sdk.forget_preview(&script.partner_id, &ids, cancel)?;
            let beliefs = sdk
                .list_beliefs(&script.partner_id)?
                .into_iter()
                .filter(|b| preview.beliefs.contains(&b.id))
                .collect();
            let report = sdk.forget_execute(&script.partner_id, &ids, cancel)?;
            Ok(Forgotten {
                preview,
                report,
                beliefs,
            })
        })?);
    }
    Ok(())
}

struct Replay<'a> {
    llm: &'a dyn Llm,
    options: &'a Options,
    name: &'a str,
    cancel: &'a Cancel,
}

fn replay_session<'a>(
    sdk: &psynive_core::Psynive,
    session: &'a Session,
    partner: &str,
    replay: &Replay<'_>,
    run: &mut Run,
    turns: &mut HashMap<(&'a str, usize), (psynive_core::InputId, psynive_core::InputId)>,
) -> Result<()> {
    let Replay {
        llm,
        options,
        name,
        cancel,
    } = *replay;
    for (i, turn) in session.turns.iter().enumerate() {
        let (utterance, branch) =
            select_partner(&turn.partner, llm, options, run).map_err(|error| {
                format!(
                    "Branch scoring failed in {}, turn {}. {error}",
                    session.id,
                    i + 1
                )
            })?;
        let trace = sdk.record_utterance(
            &UtteranceInput {
                partner_id: partner.to_owned(),
                session_id: session.id.clone(),
                text: utterance.to_owned(),
                occurred_at: timestamp(session.day, session.hour, 2 * i),
                dedupe_key: None,
            },
            cancel,
        )?;
        run.utterances.insert(
            trace.trace_id,
            Utterance {
                partner_id: partner.to_owned(),
                session_id: session.id.clone(),
                turn: i + 1,
                text: utterance.to_owned(),
            },
        );
        let now = timestamp(session.day, session.hour, 2 * i + 1);
        let (text, generation) = match &turn.persona {
            Persona::Fixed(text) => (Ok(text.clone()), None),
            Persona::Generate => {
                let context = sdk.prepare_turn_context(
                    &TurnContextInput {
                        partner_id: partner.to_owned(),
                        session_id: session.id.clone(),
                        query: utterance.to_owned(),
                        belief_budget: None,
                        min_similarity: None,
                        preferred_directory: None,
                        lexical_filter: None,
                    },
                    None,
                    cancel,
                )?;
                let system = prompt::system(
                    name,
                    &context,
                    now,
                    0,
                    Variant {
                        state: true,
                        memories: true,
                    },
                );
                let call = llm
                    .send(
                        &options.answer,
                        &system,
                        &prompt::messages(name, &context),
                        None,
                    )
                    .checked_answer(options)?;
                let generation = Generation {
                    model: call.model,
                    system,
                    context: extra::context(&context),
                };
                let text = call.result.map(|reply| reply.text).map_err(|error| {
                    format!(
                        "Reply generation failed in {}, turn {} ({:?}).",
                        session.id,
                        i + 1,
                        error.kind
                    )
                });
                (text, Some(generation))
            }
        };
        if let Some(extra) = &mut run.extra {
            extra.turns.push(RecordedTurn {
                session_id: session.id.clone(),
                partner_id: partner.to_owned(),
                turn: i + 1,
                trace_id: trace.trace_id,
                partner_at: trace.occurred_at,
                persona_at: now,
                partner: utterance.to_owned(),
                persona: text.as_ref().ok().cloned(),
                generated: generation.is_some(),
                branch,
                generation,
            });
        }
        let text = text?;
        let reply = sdk.record_turn(
            &TurnInput {
                partner_id: partner.to_owned(),
                session_id: session.id.clone(),
                text,
                occurred_at: now,
                dedupe_key: None,
            },
            cancel,
        )?;
        turns.insert((session.id.as_str(), i + 1), (trace.input_id, reply));
    }
    Ok(())
}

fn reflect(
    target: &Target<'_>,
    llm: &dyn Llm,
    model: &Model,
    reviews: &mut Vec<Review>,
) -> Result<()> {
    let generator = Generator {
        llm,
        model,
        actual: Cell::default(),
        capture: None,
        control: None,
    };
    let mut failures = 0;
    target.learn(
        "reflection",
        Hooks::Reflection(&generator, &mut |run| {
            // A skipped partner would leave the sample incomplete.
            let stopped = if let ReflectionResult::InputRejected(status) = run.result {
                Some(format!(
                    "Reflection input rejected for {} (HTTP {status}) in {}.",
                    run.partner_id, run.session_id
                ))
            } else if let ReflectionResult::InputTooLarge { required_bytes } = run.result {
                Some(format!(
                    "Reflection input too large for {} ({required_bytes} bytes) in {}.",
                    run.partner_id, run.session_id
                ))
            } else if let Some(reason) = failure(&run.result) {
                failures += 1;
                (failures == 3).then(|| {
                    format!(
                        "Reflection failed 3 times in a row in {}. {reason}",
                        run.session_id
                    )
                })
            } else {
                failures = 0;
                None
            };
            let not_permitted = matches!(run.result, ReflectionResult::NotPermitted);
            let mut models = generator.actual.take().into_iter();
            reviews.push(Review {
                run,
                model: models.next().flatten(),
                probe_model: models.next().flatten(),
            });
            if not_permitted {
                return Ok(ControlFlow::Break(()));
            }
            if let Some(reason) = stopped {
                return Err(reason.into());
            }
            Ok(ControlFlow::Continue(()))
        }),
    )
}

fn consolidate(
    target: &Target<'_>,
    llm: &dyn Llm,
    model: &Model,
    steps: &mut Vec<Consolidation>,
    control: Option<&UndirectedMerge>,
) -> Result<()> {
    let capture = Cell::default();
    let generator = Generator {
        llm,
        model,
        actual: Cell::default(),
        capture: Some(&capture),
        control,
    };
    let mut failures = 0;
    target.learn(
        "consolidation",
        Hooks::Consolidation(&generator, &mut |run| {
            if matches!(run.result, ConsolidationResult::NotPermitted) {
                return Ok(ControlFlow::Break(()));
            }
            let (input, reply) = capture.take().ok_or("Missing consolidation input.")?;
            let step = Consolidation {
                run,
                model: generator.actual.take().pop().flatten(),
                input,
                reply,
            };
            let failure = step.failure();
            steps.push(step);
            if let Some(reason) = failure {
                failures += 1;
                if failures == 3 {
                    return Err(format!("Consolidation failed 3 times in a row. {reason}").into());
                }
            } else {
                failures = 0;
            }
            Ok(ControlFlow::Continue(()))
        }),
    )
}

#[cfg(test)]
#[path = "../tests/runner.rs"]
mod tests;
