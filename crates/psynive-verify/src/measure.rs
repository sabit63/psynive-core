mod blind;
mod tally;

use crate::{
    Credentials, Options, Provider, Result, USAGE,
    prompt::Variant,
    runner::Run,
    script::{Judge, Script, validate_judges},
};
use psynive_core::ConsolidationResult;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    fmt::Write,
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

const VERSION: u32 = 1;
const RUN_KIND: &str = "psynive-run";
const KEY_KIND: &str = "psynive-key";

fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, &byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

pub fn fingerprint(bytes: &[u8]) -> String {
    format!("{:016x}", fnv1a(bytes))
}

pub fn run_id(name: &str) -> Result<String> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let time = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let pid = std::process::id();
    let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
    Ok(fingerprint(
        format!("{time}/{pid}/{sequence}/{name}").as_bytes(),
    ))
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum State {
    Sdk,
    None,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
struct Condition {
    state: State,
    search: bool,
}

impl From<Variant> for Condition {
    fn from(v: Variant) -> Self {
        Self {
            state: if v.state { State::Sdk } else { State::None },
            search: v.memories,
        }
    }
}

impl Condition {
    fn label(self) -> &'static str {
        Variant {
            state: match self.state {
                State::Sdk => true,
                State::None => false,
            },
            memories: self.search,
        }
        .label()
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    #[serde(default)]
    provider: Provider,
    #[serde(alias = "codex_version", skip_serializing_if = "Option::is_none")]
    cli_version: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    consolidate: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    no_merge_direction: Option<bool>,
    script_hash: String,
    seed_hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    base_run_id: Option<String>,
    answer_model: String,
    answer_effort: String,
    reflection_model: String,
    reflection_effort: String,
    answers: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    judge_first: Option<bool>,
    no_fallbacks: bool,
}

#[derive(Serialize, Deserialize)]
struct Record {
    kind: String,
    version: u32,
    run_id: String,
    script: String,
    label: String,
    settings: Settings,
    judge: Vec<Judge>,
    stopped: Option<String>,
    inputs: Vec<RecordedInput>,
    #[serde(skip_serializing_if = "Option::is_none")]
    consolidations: Option<Vec<Value>>,
}

#[derive(Serialize, Deserialize)]
struct RecordedInput {
    conditions: Vec<Condition>,
    planned: usize,
    answers: Vec<Answer>,
}

#[derive(Serialize, Deserialize)]
struct Answer {
    index: usize,
    model: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    model_unverified: bool,
    text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    judgment: Option<String>,
}

pub fn write_record(
    options: &Options,
    script: &Script,
    script_hash: String,
    seed_hash: &str,
    run: &Run,
    credentials: &Credentials,
) -> Result<()> {
    let redact = |text: &str| credentials.redact(text);
    let settings = Settings {
        provider: options.provider,
        cli_version: options.provider.uses_cli().then(|| json!(run.cli_version)),
        consolidate: options.consolidate.then_some(true),
        no_merge_direction: options.no_merge_direction.then_some(true),
        script_hash,
        seed_hash: seed_hash.to_owned(),
        base_run_id: run
            .extra
            .as_ref()
            .and_then(crate::extra::Extra::base_run_id)
            .map(redact),
        answer_model: redact(&options.answer.id),
        answer_effort: redact(&options.answer.effort),
        reflection_model: redact(&options.reflection.id),
        reflection_effort: redact(&options.reflection.effort),
        answers: options.answers,
        judge_first: options.judge_first.then_some(true),
        no_fallbacks: options.no_fallbacks,
    };
    let mut judge = script.judge.clone();
    for item in &mut judge {
        item.id = redact(&item.id);
        item.question = redact(&item.question);
        for option in &mut item.options {
            option.mark = redact(&option.mark);
            option.text = redact(&option.text);
        }
    }
    let inputs = run
        .inputs
        .iter()
        .map(|input| RecordedInput {
            conditions: input
                .variants
                .iter()
                .copied()
                .map(Condition::from)
                .collect(),
            planned: options.answers,
            answers: input
                .attempts
                .iter()
                .enumerate()
                .filter_map(|(i, attempt)| {
                    let call = &attempt.call;
                    let reply = call.result.as_ref().ok()?;
                    Some(Answer {
                        index: i + 1,
                        model: redact(call.model.as_deref().unwrap_or(&options.answer.id)),
                        model_unverified: call.model.is_none(),
                        text: redact(&reply.text),
                        judgment: attempt.judgment.as_ref().map(|j| redact(&j.text)),
                    })
                })
                .collect(),
        })
        .collect();
    let mut consolidations = Vec::new();
    for step in &run.consolidations {
        let (result, created): (_, &[psynive_core::BeliefId]) = match &step.run.result {
            ConsolidationResult::Applied { created } => ("applied", created.as_slice()),
            ConsolidationResult::Recognized { .. } => ("recognized", &[]),
            ConsolidationResult::NoProposal => ("no_proposal", &[]),
            ConsolidationResult::Failed(_) => ("failed", &[]),
            ConsolidationResult::Invalid(_) => ("invalid", &[]),
            ConsolidationResult::Rejected(_) => ("rejected", &[]),
            ConsolidationResult::NotPermitted => ("not_permitted", &[]),
            _ => ("unknown", &[]),
        };
        let usage = step.run.usage;
        let mut row = json!({
            "input": step.input,
            "reply": step.reply,
            "model": step.model,
            "result": result,
            "error": step.failure(),
            "created": created,
            "usage": {
                "input_tokens": usage.input_tokens,
                "output_tokens": usage.output_tokens,
                "cached_input_tokens": usage.cached_input_tokens,
                "reasoning_output_tokens": usage.reasoning_output_tokens
            }
        });
        if let ConsolidationResult::Recognized { exception, rule } = &step.run.result {
            row["exception"] = json!(exception);
            row["rule"] = json!(rule);
        }
        crate::extra::redact(&mut row, credentials);
        consolidations.push(row);
    }
    let record = Record {
        consolidations: options.consolidate.then_some(consolidations),
        kind: RUN_KIND.into(),
        version: VERSION,
        run_id: run.id.clone(),
        script: redact(&script.name),
        label: redact(&options.label),
        settings,
        judge,
        stopped: run.stopped.as_deref().map(redact),
        inputs,
    };
    let path = options.out.join(format!("{}.json", script.name));
    crate::write_report(&path, serde_json::to_vec_pretty(&record)?)
}

#[derive(Serialize, Deserialize)]
struct Key {
    kind: String,
    version: u32,
    id: String,
    script: String,
    judge: Judge,
    runs: Vec<KeyRun>,
    numbers: Vec<Number>,
}

#[derive(Serialize, Deserialize)]
struct KeyRun {
    actual_model: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    model_unverified: bool,
    run_id: String,
    label: String,
    settings: Settings,
    stopped: Option<String>,
    inputs: Vec<KeyInput>,
}

#[derive(Serialize, Deserialize)]
struct KeyInput {
    conditions: Vec<Condition>,
    planned: usize,
    success: usize,
}

#[derive(Serialize, Deserialize)]
struct Number {
    number: usize,
    run_id: String,
    input: usize,
    index: usize,
    chars: usize,
}

fn question(judge: &Judge) -> String {
    let mut out = format!("{}\n\n", judge.question);
    for option in &judge.options {
        writeln!(out, "- {} {}", option.mark, option.text).unwrap();
    }
    out
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T> {
    let bytes = fs::read(path).map_err(|err| format!("{}: {err}", path.display()))?;
    Ok(serde_json::from_slice(&bytes).map_err(|err| format!("{}: {err}", path.display()))?)
}

fn valid_run_id(id: &str) -> bool {
    id.len() == 16 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

fn validate_inputs<'a>(
    stopped: Option<&str>,
    inputs: impl Iterator<Item = &'a [Condition]>,
) -> Result<()> {
    let mut conditions = HashSet::new();
    for input in inputs {
        if input.is_empty() || !input.iter().all(|c| conditions.insert(c)) {
            return Err("Missing or duplicate input conditions.".into());
        }
    }
    if conditions.is_empty() && stopped.is_none() {
        return Err("Neither inputs nor a stop reason provided.".into());
    }
    Ok(())
}

pub(super) fn validate_model(
    provider: Provider,
    requested: &str,
    actual: Option<&str>,
) -> Result<()> {
    if requested.is_empty()
        || requested == "unknown"
        || actual.map_or(!provider.uses_cli(), |model| model != requested)
    {
        return Err(
            "Missing or mismatched response model. Check the requested model and provider output."
                .into(),
        );
    }
    Ok(())
}

fn validate_key(key: &Key) -> Result<()> {
    if key.kind != KEY_KIND || key.version != VERSION {
        return Err("Incorrect key kind or version.".into());
    }
    validate_judges(std::slice::from_ref(&key.judge))?;
    let mut ids = HashSet::new();
    let mut inputs = HashMap::new();
    for run in &key.runs {
        if run.inputs.iter().any(|input| input.success > 0) {
            if run.actual_model.is_none() && !run.model_unverified {
                return Err("Missing response model in old key. Regenerate only the blind key from the existing run records.".into());
            }
            if run.model_unverified && run.actual_model.is_some() {
                return Err("Conflicting response model information in key.".into());
            }
            validate_model(
                run.settings.provider,
                &run.settings.answer_model,
                run.actual_model.as_deref(),
            )?;
        }
        if !valid_run_id(&run.run_id) || !ids.insert(&run.run_id) {
            return Err("Invalid or duplicate run_id in key.".into());
        }
        validate_inputs(
            run.stopped.as_deref(),
            run.inputs.iter().map(|input| input.conditions.as_slice()),
        )?;
        for (i, input) in run.inputs.iter().enumerate() {
            inputs.insert((&run.run_id, i + 1), (input, HashSet::new()));
        }
    }
    if key.numbers.is_empty()
        || key.id != blind::group_id(&key.script, &key.judge, ids.into_iter())?
    {
        return Err("Invalid identifier or response count in key.".into());
    }
    for (i, n) in key.numbers.iter().enumerate() {
        let (input, seen) = inputs
            .get_mut(&(&n.run_id, n.input))
            .ok_or("No matching input for key.")?;
        if n.number != i + 1 || !(1..=input.planned).contains(&n.index) || !seen.insert(n.index) {
            return Err("Invalid response number or position in key.".into());
        }
    }
    if inputs
        .values()
        .any(|(input, seen)| input.success != seen.len())
    {
        return Err("Success count in key does not match the number of responses.".into());
    }
    Ok(())
}

fn tally(key_path: &Path, judgments: &Path) -> Result<String> {
    let mut key: Key = read_json(key_path)?;
    validate_key(&key).map_err(|err| format!("{}: {err}", key_path.display()))?;
    key.runs
        .sort_by(|a, b| (&a.label, &a.run_id).cmp(&(&b.label, &b.run_id)));
    let text =
        fs::read_to_string(judgments).map_err(|err| format!("{}: {err}", judgments.display()))?;
    tally::render(&key, &text).map_err(|err| format!("{}: {err}", judgments.display()).into())
}

pub fn command(mut args: impl Iterator<Item = String>) -> Result<String> {
    let command = args.next().ok_or(USAGE)?;
    let mut out = None;
    let mut keys = None;
    let mut key = None;
    let mut paths = Vec::new();
    while let Some(arg) = args.next() {
        let mut path = || {
            args.next()
                .filter(|s| !s.is_empty() && !s.starts_with("--"))
                .map(PathBuf::from)
                .ok_or(USAGE)
        };
        match arg.as_str() {
            "--out" if out.is_none() => out = Some(path()?),
            "--keys" if keys.is_none() => keys = Some(path()?),
            "--key" if key.is_none() => key = Some(path()?),
            s if s.is_empty() || s.starts_with('-') => return Err(USAGE.into()),
            _ => paths.push(PathBuf::from(arg)),
        }
    }
    match (command.as_str(), out, keys, key, paths.as_slice()) {
        ("blind", Some(out), Some(keys), None, [_, ..]) => blind::write(&out, &keys, &paths),
        ("tally", None, None, Some(key), [judgments]) => tally(&key, judgments),
        _ => Err(USAGE.into()),
    }
}
