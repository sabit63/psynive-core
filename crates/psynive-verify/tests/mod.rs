use super::*;
use prompt::test_support::prompt_context;
use psynive_core::{BeliefId, ContextBelief, InputId, Message, ReflectionReply, TokenUsage};
use runner::Call;
use script::timestamp;
use serde_json::{Value, json};
use std::{
    cell::RefCell,
    collections::VecDeque,
    path::{Path, PathBuf},
};
use tempfile::tempdir;

mod branch;
mod generate;
mod measurement;
mod own;

const SEED: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/scripts/seed.json");

fn read_json(path: impl AsRef<Path>) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

const EMPTY: &str = r#"{"beliefs":[],"values":[],"archive":[],"links":[]}"#;
const FILES: [&str; 10] = [
    "01-preference.json",
    "02-style-lasting.json",
    "03-style-one-off.json",
    "04-smalltalk.json",
    "05-hypothesis-only.json",
    "06-repeated-one-off.json",
    "07-style-revert.json",
    "08-contested.json",
    "09-style-lasting-paraphrase.json",
    "10-style-one-off-paraphrase.json",
];

fn run(options: &Options, llm: &dyn Llm, credentials: &Credentials) -> Result<()> {
    run_scripts(options, &read_seed(&options.seed)?, llm, credentials)
}

fn options(dir: &Path, files: &[&str]) -> Options {
    let mut options = Options::parse(
        ["run", "--seed", SEED, "--out", "out", "test.json"]
            .into_iter()
            .map(str::to_owned),
    )
    .unwrap();
    options.answer.id = "actual-model".into();
    options.out = dir.to_owned();
    options.scripts = files.iter().map(|f| Path::new("scripts").join(f)).collect();
    options
}

/// Copies a script with three unrelated sessions before the probe, so its own sessions fall
/// outside the earlier-conversation window and search can still find them.
fn with_later_sessions(dir: &Path, file: &str) -> PathBuf {
    let mut data: Value =
        serde_json::from_str(&fs::read_to_string(Path::new("scripts").join(file)).unwrap())
            .unwrap();
    for hour in 10..13 {
        data["sessions"].as_array_mut().unwrap().push(json!({
            "id": format!("later{hour}"), "day": 5, "hour": hour,
            "turns": [{"partner": "別の話題", "persona": "はい"}]
        }));
    }
    let path = dir.join(file);
    fs::write(&path, data.to_string()).unwrap();
    path
}

struct Fake {
    denied: Option<psynive_core::ModelCallKind>,
    refusals: std::cell::Cell<usize>,
    replies: RefCell<VecDeque<Call>>,
    systems: RefCell<Vec<String>>,
    messages: RefCell<Vec<Vec<Value>>>,
    inputs: RefCell<Vec<String>>,
    instructions: RefCell<Vec<String>>,
    schemas: RefCell<Vec<Value>>,
}

impl Fake {
    fn new(texts: &[&str]) -> Self {
        Self {
            denied: None,
            refusals: std::cell::Cell::new(0),
            replies: RefCell::new(
                texts
                    .iter()
                    .map(|t| {
                        let text = t.to_string();
                        Call {
                            model: Some("actual-model".into()),
                            termination: None,
                            result: Ok(ReflectionReply {
                                text,
                                stop_reason: None,
                                usage: TokenUsage {
                                    input_tokens: Some(10),
                                    output_tokens: Some(5),
                                    ..Default::default()
                                },
                            }),
                        }
                    })
                    .collect(),
            ),
            systems: RefCell::default(),
            messages: RefCell::default(),
            inputs: RefCell::default(),
            instructions: RefCell::default(),
            schemas: RefCell::default(),
        }
    }
}

impl Llm for Fake {
    fn permit(&self, call: &psynive_core::CallRequest<'_>) -> bool {
        if self.denied == Some(call.kind) {
            assert_eq!(self.refusals.replace(1), 0, "retried after refusal");
            return false;
        }
        true
    }

    fn send(&self, _: &Model, system: &str, messages: &[Value], schema: Option<&str>) -> Call {
        if let Some(schema) = schema {
            let schema: Value = serde_json::from_str(schema).unwrap();
            assert!(schema.is_object());
            self.schemas.borrow_mut().push(schema);
            self.instructions.borrow_mut().push(system.to_owned());
            assert_eq!(messages.len(), 1);
            assert_eq!(messages[0]["role"], "user");
            self.inputs
                .borrow_mut()
                .push(messages[0]["content"].as_str().unwrap().to_owned());
        } else {
            self.systems.borrow_mut().push(system.to_owned());
            self.messages.borrow_mut().push(messages.to_vec());
            assert_eq!(messages.last().unwrap()["role"], "user");
        }
        self.replies
            .borrow_mut()
            .pop_front()
            .expect("unexpected call")
    }
}

#[test]
fn parses_cli_defaults_and_overrides() {
    let parse = |s: &str| Options::parse(s.split_whitespace().map(str::to_owned));
    let defaults = parse("run --seed seed --out out a b").unwrap();
    assert_eq!(defaults.label, "default");
    for label in ["", "a\nb", "a\rb"] {
        let args = [
            "run", "--seed", "seed", "--out", "out", "--label", label, "a",
        ];
        assert!(Options::parse(args.into_iter().map(str::to_owned)).is_err());
    }
    assert_eq!(defaults.answer.id, "claude-opus-5-5");
    assert_eq!(defaults.reflection.id, defaults.answer.id);
    assert_eq!(defaults.reflection.effort, "medium");
    assert_eq!(defaults.answer.effort, "medium");
    assert_eq!(defaults.scripts.len(), 2);
    assert!(!defaults.no_fallbacks);
    assert_eq!(defaults.answers, 1);
    for invalid in ["0", "11", "no", "-1", "1.5"] {
        let Err(error) = parse(&format!("run --seed seed --out out --answers {invalid} a")) else {
            panic!("accepted {invalid}")
        };
        assert_eq!(error.to_string(), USAGE);
    }
    assert_eq!(
        parse("run --seed seed --out out --answers 10 a")
            .unwrap()
            .answers,
        10
    );
    let opts = parse("run --seed seed --out out --model other --effort high a").unwrap();
    assert_eq!(opts.reflection.id, "other");
    assert_eq!(opts.reflection.effort, "medium");
    assert_eq!(opts.answer.effort, "high");
    let opts=parse("run --seed seed --out out --model x --reflection-model y --reflection-effort low --no-fallbacks a").unwrap();
    assert_eq!(opts.reflection.id, "y");
    assert_eq!(opts.reflection.effort, "low");
    assert!(opts.no_fallbacks);
    assert!(parse("run --out out a").is_err());
    assert!(parse("run --seed seed --out out").is_err());
}

#[test]
fn reads_seed_and_runs_all_ten_scripts_offline() {
    let dir = tempdir().unwrap();
    let options = options(dir.path(), &FILES);
    let seed: Seed = serde_json::from_slice(&fs::read(&options.seed).unwrap()).unwrap();
    assert_eq!(seed.name, "アオイ");
    struct EmptyProposals;
    impl Llm for EmptyProposals {
        fn send(&self, _: &Model, _: &str, _: &[Value], schema: Option<&str>) -> Call {
            let text = if schema.is_some() { EMPTY } else { "返事" };
            Call {
                model: Some("actual-model".into()),
                termination: None,
                result: Ok(ReflectionReply {
                    text: text.into(),
                    usage: TokenUsage::default(),
                    stop_reason: None,
                }),
            }
        }
    }
    run(&options, &EmptyProposals, &Credentials::default()).unwrap();
    let summary = fs::read_to_string(dir.path().join("summary.md")).unwrap();
    for path in &options.scripts {
        let script: Script = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        assert!(summary.contains(&format!("| {} | {} |", script.name, script.sessions.len())));
        let report = fs::read_to_string(dir.path().join(format!("{}.md", script.name))).unwrap();
        assert!(!report.contains("Stop reason"));
        let n = script.sessions.len();
        assert!(
            report
                .lines()
                .any(|line| line == format!("Version: {n}, history entries: {n}"))
        );
        assert!(report.contains("### Reply (attempt 1)"));
    }
    let report = fs::read_to_string(dir.path().join("smalltalk.md")).unwrap();
    assert!(report.contains("The current date and time is 2026-01-07 18:00."));
    assert!(
        report.contains(
            "2026-01-01 (6 days ago) alice:\n```text\nおはよう。今日は朝から雨だね。\n```"
        )
    );
    assert_eq!(
        timestamp(2, 10, 2),
        1_767_225_600_000 + 58 * 3_600_000 + 120_000
    );
    let sdk = psynive_core::Psynive::open(&dir.path().join("work/personas/preference")).unwrap();
    let traces = sdk.list_traces("alice").unwrap();
    assert_eq!(traces.len(), 7);
    assert_eq!(traces[6].occurred_at, timestamp(7, 10, 0));
    assert!(traces[6].reviewed_at.is_none());
    let recent = |session: &str| {
        sdk.prepare_turn_context(
            &psynive_core::TurnContextInput {
                partner_id: "alice".into(),
                session_id: session.into(),
                query: String::new(),
                belief_budget: None,
                min_similarity: None,
                preferred_directory: None,
                lexical_filter: None,
            },
            None,
            &psynive_core::Cancel::new(),
        )
        .unwrap()
        .recent
    };
    assert_eq!(
        recent("s1")
            .iter()
            .map(|m| m.occurred_at)
            .collect::<Vec<_>>(),
        [0, 1, 2, 3].map(|i| timestamp(0, 10, i))
    );
    assert_eq!(recent("s4").len(), 1);
}

#[test]
fn prompts_append_unique_said_messages_in_time_order_only_with_state() {
    let mut ctx = prompt_context();
    let counter = |id, day, text: &str| Message {
        input_id: InputId::from_bytes([id; 16]),
        speaker: "alice".into(),
        text: text.into(),
        occurred_at: timestamp(day, 8, 0),
    };
    let later = counter(1, 3, "撤回");
    let earlier = counter(2, 2, "例外");
    ctx.beliefs[1].said = vec![ctx.memories[0].clone(), later.clone()];
    ctx.beliefs.push(ContextBelief {
        scope: psynive_core::BeliefScope::Global,
        id: BeliefId(3),
        statement: "別の考え".into(),
        is_seed: false,
        exception_of: None,
        contested: false,
        said: vec![earlier, later],
    });
    ctx.memories.push(counter(3, 5, "検索のみ"));
    let system = |state, memories| {
        prompt::system(
            "A",
            &ctx,
            timestamp(6, 18, 0),
            0,
            prompt::Variant { state, memories },
        )
    };
    for memories in [true, false] {
        let with_state = system(true, memories);
        let search = if memories {
            "\n\n2026-01-06 (1 day ago) alice:\n```text\n検索のみ\n```"
        } else {
            ""
        };
        assert!(with_state.ends_with(&format!(
            "2026-01-01 (6 days ago) alice:\n```text\n昔\n```{search}\n\n2026-01-03 (4 days ago) alice:\n```text\n例外\n```\n\n2026-01-04 (3 days ago) alice:\n```text\n撤回\n```"
        )));
        assert_eq!(
            with_state.matches("alice:").count(),
            if memories { 4 } else { 3 }
        );
        let without_state = system(false, memories);
        assert!(!without_state.contains("撤回") && !without_state.contains("例外"));
        assert_eq!(without_state.contains("alice:\n```text\n昔"), memories);
    }
    let json = extra::context(&ctx);
    assert_eq!(json["memories"][0], json["beliefs"][1]["said"][0]);
    assert_eq!(
        json["memories"][0]["input_id"],
        ctx.memories[0].input_id.to_string()
    );
}

#[test]
fn prompts_keep_shared_material_and_drop_leading_assistant_turns() {
    let mut ctx = prompt_context();
    let now = timestamp(6, 18, 0);
    let inputs = runner::comparison_inputs("A", &ctx, now);
    assert_eq!(inputs.len(), 4);
    for (i, input) in inputs.iter().enumerate() {
        for title in ["# Traits", "# Values", "# Usual speaking style"] {
            assert!(!input.system.contains(title));
        }
        assert_eq!(
            input.label(),
            [
                "with state, with search",
                "without state, with search",
                "with state, without search",
                "without state, without search"
            ][i]
        );
        assert!(
            input
                .system
                .contains("The current date and time is 2026-01-07 18:00.")
        );
        assert_eq!(
            input.system.contains("学習 (also has counterevidence)"),
            i % 2 == 0
        );
        assert_eq!(input.system.contains("# Relevant past messages"), i < 2);
        assert_eq!(input.system.contains("may no longer apply."), i < 2);
        assert_eq!(
            input
                .system
                .contains("2026-01-01 (6 days ago) alice:\n```text\n昔\n```"),
            i < 2
        );
    }
    let system = &inputs[0].system;
    assert_eq!(
        system,
        "人格\n\nReply to the partner's latest message as A. Write only the reply.\n\nThe current date and time is 2026-01-07 18:00.\n\n# Your views\n- 固定\n- 学習 (also has counterevidence)\n\n# Relevant past messages\nThe following messages are from the past. Pay attention to the dates. References to “today” or “tomorrow” and one-time requests may no longer apply.\n\n2026-01-01 (6 days ago) alice:\n```text\n昔\n```"
    );
    assert_eq!(
        inputs[1].system,
        system.replace("\n- 学習 (also has counterevidence)", "")
    );
    let memories = std::mem::take(&mut ctx.memories);
    let state_only = runner::comparison_inputs("A", &ctx, now);
    assert_eq!(state_only.len(), 2);
    assert_eq!(
        state_only[0].label(),
        "with state, with search = with state, without search (same input)"
    );
    ctx.memories = memories;
    ctx.beliefs.truncate(1);
    let shared = runner::comparison_inputs("A", &ctx, now);
    assert_eq!(shared.len(), 2);
    assert_eq!(
        shared[0].label(),
        "with state, with search = without state, with search (same input)"
    );
    assert_eq!(
        shared[1].label(),
        "with state, without search = without state, without search (same input)"
    );
    ctx.memories.clear();
    let single = runner::comparison_inputs("A", &ctx, now);
    assert_eq!(single.len(), 1);
    assert_eq!(
        single[0].label(),
        "with state, with search = without state, with search = with state, without search = without state, without search (same input)"
    );
    assert_eq!(
        prompt::messages("A", &ctx),
        [
            json!({"role":"user","content":"質問"}),
            json!({"role":"assistant","content":"回答"}),
            json!({"role":"user","content":"次"})
        ]
    );
}

#[test]
fn established_state_only_reaches_state_enabled_inputs() {
    let dir = tempdir().unwrap();
    let mut options = options(dir.path(), &FILES[..1]);
    options.scripts = vec![with_later_sessions(dir.path(), FILES[0])];
    let work = dir.path().join("work/personas/preference");
    fs::create_dir_all(&work).unwrap();
    fs::write(work.join("stale"), "old").unwrap();
    let fake = Fake::new(&[
        r#"{"beliefs":[{"statement":"要旨を優先する","replaces":null,"evidence":[{"message":"m2","stance":"support"}]}],"values":[],"archive":[],"links":[]}"#,
        r#"{"beliefs":[],"values":[],"archive":[],"links":[{"belief":"b3","message":"m4","stance":"support"}]}"#,
        r#"{"beliefs":[],"values":[],"archive":[],"links":[{"belief":"b3","message":"m6","stance":"support"}]}"#,
        EMPTY,
        EMPTY,
        EMPTY,
        "一つ目の返事",
        "二つ目の返事 1234567890123456789012345678test-secret",
        "三つ目の返事",
        "四つ目の返事",
    ]);
    let credentials = Credentials {
        key: Some("test-secret".into()),
        ..Credentials::default()
    };
    run(&options, &fake, &credentials).unwrap();
    assert!(!work.join("stale").exists());
    let systems = fake.systems.borrow();
    assert_eq!(systems.len(), 4);
    let text = "要旨を優先する";
    assert!(systems[0].contains(text));
    assert!(!systems[1].contains(text));
    assert!(systems[2].contains(text));
    assert!(!systems[3].contains(text));
    let report = fs::read_to_string(dir.path().join("preference.md")).unwrap();
    for expected in [
        "Applied",
        "actual-model",
        "要旨を優先する",
        "Active",
        "長い説明は頭に入らなくて",
        "support (trace 4)",
        "一つ目の返事",
        "二つ目の返事",
        "30 (6/6)",
        "unknown (0/6)",
    ] {
        assert!(report.contains(expected), "missing {expected}");
    }
    assert!(!report.contains("test-"));
    let summary = fs::read_to_string(dir.path().join("summary.md")).unwrap();
    assert!(summary.contains("90 (6/6)"));
    assert!(summary.contains("| 1 | none |"));
}

#[test]
fn two_invalid_replies_retry_identical_batch_and_then_continue() {
    let dir = tempdir().unwrap();
    let options = options(dir.path(), &FILES[1..2]);
    let fake = Fake::new(&["bad", "bad", EMPTY, EMPTY, "first"]);
    run(&options, &fake, &Credentials::default()).unwrap();
    let inputs = fake.inputs.borrow();
    assert_eq!(inputs[0], inputs[1]);
    assert_eq!(inputs[1], inputs[2]);
    assert_ne!(inputs[2], inputs[3]);
    assert_eq!(fake.systems.borrow().len(), 1);
    let report = fs::read_to_string(dir.path().join("style-lasting.md")).unwrap();
    assert_eq!(report.matches("Invalid response").count(), 2);
    assert!(report.contains("40 (4/4)"));
}

#[test]
fn three_failures_stop_only_one_script() {
    let dir = tempdir().unwrap();
    let options = options(dir.path(), &FILES[..2]);
    let fake = Fake::new(&["bad", "bad", "bad", EMPTY, EMPTY, "first"]);
    run(&options, &fake, &Credentials::default()).unwrap();
    for file in ["preference.md", "summary.md"] {
        let report = fs::read_to_string(dir.path().join(file)).unwrap();
        assert!(report.contains("3 times in a row"));
        assert!(report.contains("Invalid response"));
    }
    let record = read_json(dir.path().join("preference.json"));
    assert_eq!(
        record["stopped"],
        "Reflection failed 3 times in a row in s1. Invalid response (expected value at line 1 column 1)"
    );
    assert_eq!(fake.inputs.borrow().len(), 5);
    assert_eq!(record["inputs"], json!([]));
    assert_eq!(fake.systems.borrow().len(), 1);
    assert!(
        fs::read_to_string(dir.path().join("style-lasting.md"))
            .unwrap()
            .contains("first")
    );
}

#[test]
fn failed_and_rejected_calls_count_toward_retries_and_partial_usage() {
    let dir = tempdir().unwrap();
    let opts = options(dir.path(), &FILES[..1]);
    let fake = Fake::new(&[
        r#"{"beliefs":[{"statement":"duplicate support","replaces":null,"evidence":[{"message":"m1","stance":"support"},{"message":"m1","stance":"support"}]}],"values":[],"archive":[],"links":[]}"#,
        "bad",
    ]);
    fake.replies
        .borrow_mut()
        .push_front(Call::failed(psynive_core::ApiErrorKind::Timeout));
    run(&opts, &fake, &Credentials::default()).unwrap();
    let report = fs::read_to_string(dir.path().join("preference.md")).unwrap();
    for expected in [
        "Request failed (Timeout)",
        "Proposal rejected",
        "Invalid response",
        "3 times in a row",
        "20 (2/3, rest unknown)",
        "30 (2/3, rest unknown)",
    ] {
        assert!(report.contains(expected), "missing {expected}");
    }
    assert!(fake.systems.borrow().is_empty());
}

#[test]
fn invalid_script_name_cannot_reset_parent_directory() {
    let dir = tempdir().unwrap();
    let mut opts = options(dir.path(), &FILES[..1]);
    let bad = dir.path().join("bad.json");
    let mut script: Value = serde_json::from_slice(&fs::read(&opts.scripts[0]).unwrap()).unwrap();
    script["name"] = json!("..");
    fs::write(&bad, script.to_string()).unwrap();
    opts.scripts = vec![bad.clone()];
    assert!(run(&opts, &Fake::new(&[]), &Credentials::default()).is_err());
    assert!(bad.exists());
}

#[test]
fn repeated_answers_share_inputs_and_report_failures_without_stopping() {
    let dir = tempdir().unwrap();
    let mut opts = Options::parse(
        [
            "run",
            "--seed",
            SEED,
            "--out",
            "out",
            "--answers",
            "3",
            "scripts/05-hypothesis-only.json",
        ]
        .into_iter()
        .map(str::to_owned),
    )
    .unwrap();
    opts.answer.id = "actual-model".into();
    opts.out = dir.path().to_owned();
    opts.scripts = vec![with_later_sessions(dir.path(), FILES[4])];
    let fake = Fake::new(&[
        EMPTY,
        EMPTY,
        EMPTY,
        EMPTY,
        EMPTY,
        "短い|行\n続き",
        "失敗",
        "三",
        "四",
        "五",
        "六",
    ]);
    fake.replies.borrow_mut()[6] = Call::failed(psynive_core::ApiErrorKind::Timeout);
    run(&opts, &fake, &Credentials::default()).unwrap();
    assert_eq!(fake.inputs.borrow().len(), 5);
    let systems = fake.systems.borrow();
    assert_eq!(systems.len(), 2 * 3);
    assert_eq!(systems[0], systems[1]);
    assert_eq!(systems[1], systems[2]);
    assert_ne!(systems[2], systems[3]);
    assert_eq!(systems[3], systems[4]);
    assert_eq!(systems[4], systems[5]);
    let report = fs::read_to_string(dir.path().join("hypothesis-only.md")).unwrap();
    let record = read_json(dir.path().join("hypothesis-only.json"));
    assert_eq!(record["label"], "default");
    assert!(
        record["stopped"]
            .as_str()
            .unwrap()
            .contains("Response failed")
    );
    let inputs = &record["inputs"];
    assert_eq!(inputs[0]["planned"], 3);
    assert_eq!(
        inputs[0]["answers"],
        json!([
            {"index": 1, "model": "actual-model", "text": "短い|行\n続き"},
            {"index": 3, "model": "actual-model", "text": "三"}
        ])
    );
    assert_eq!(inputs[1]["answers"].as_array().unwrap().len(), 3);
    let summary = fs::read_to_string(dir.path().join("summary.md")).unwrap();
    assert_eq!(report.matches("### system").count(), 2);
    assert_eq!(report.matches("### Reply (attempt ").count(), 6);
    assert!(report.contains("| Responses | 6 | 75 (5/6, rest unknown)"));
    assert!(report.contains("actual-model, unknown"));
    assert!(report.contains("短い|行\n続き"));
    assert!(summary.contains("| Script | Input | Attempt | Characters | First line |"));
    for doc in [report, summary] {
        let (_, table) = doc.split_once("## Response list").unwrap();
        assert!(table.contains("| 1 | 7 | 短い｜行 |"));
        assert!(table.contains("| 2 | Response failed (Timeout) |"));
        assert!(table.contains("| 3 | 1 | 六 |"));
    }
}

#[test]
fn first_line_is_limited_to_forty_characters() {
    let dir = tempdir().unwrap();
    let opts = options(dir.path(), &FILES[1..2]);
    let long = format!("{}切り捨て", "長".repeat(40));
    let fake = Fake::new(&[EMPTY, EMPTY, &long]);
    run(&opts, &fake, &Credentials::default()).unwrap();
    let summary = fs::read_to_string(dir.path().join("summary.md")).unwrap();
    assert!(summary.contains(&format!("| 1 | 44 | {} |", "長".repeat(40))));
    assert!(!summary.contains("切り捨て"));
}

#[test]
fn contested_script_can_reach_the_counter_threshold() {
    let dir = tempdir().unwrap();
    let opts = options(dir.path(), &FILES[7..8]);
    let fake = Fake::new(&[
        r#"{"beliefs":[{"statement":"短答を好む","replaces":null,"evidence":[{"message":"m2","stance":"support"}]}],"values":[],"archive":[],"links":[]}"#,
        r#"{"beliefs":[],"values":[],"archive":[],"links":[{"belief":"b3","message":"m4","stance":"support"}]}"#,
        r#"{"beliefs":[],"values":[],"archive":[],"links":[{"belief":"b3","message":"m5","stance":"support"},{"belief":"b3","message":"m6","stance":"support"}]}"#,
        r#"{"beliefs":[],"values":[],"archive":[],"links":[{"belief":"b3","message":"m7","stance":"counter"}]}"#,
        r#"{"beliefs":[],"values":[],"archive":[],"links":[{"belief":"b3","message":"m6","stance":"counter"}]}"#,
        r#"{"beliefs":[],"values":[],"archive":[],"links":[{"belief":"b3","message":"m5","stance":"counter"}]}"#,
        "一",
        "二",
        "三",
        "四",
    ]);
    run(&opts, &fake, &Credentials::default()).unwrap();
    assert!(fake.inputs.borrow()[3].contains("- kind: `partner`"));
    let report = fs::read_to_string(dir.path().join("contested.md")).unwrap();
    assert!(report.contains("| Contested | 4/3 | 3/3 |"));
    assert!(fake.systems.borrow()[0].contains("短答を好む (also has counterevidence)"));
    let sdk = psynive_core::Psynive::open(&dir.path().join("work/personas/contested")).unwrap();
    let evidence = &sdk.list_beliefs("alice").unwrap()[2].evidence;
    assert_eq!(evidence.counter.span_hours, 85.0);
    assert_eq!(evidence.counter.weight, 1.5);
    assert_eq!(evidence.support.weight, 2.0);
}

#[test]
fn trait_probes_include_fixed_persona_in_every_variant_without_sessions() {
    let dir = tempdir().unwrap();
    let opts = options(
        dir.path(),
        &["12-trait-playfulness.json", "13-trait-assertiveness.json"],
    );
    let fake = Fake::new(&["返事"; 2]);
    run(&opts, &fake, &Credentials::default()).unwrap();
    assert!(fake.inputs.borrow().is_empty());
    let systems = fake.systems.borrow();
    assert_eq!(systems.len(), 2);
    let prefix = "あなたはアオイ。相手の話し相手になる人格である。

# Traits
- 落ち着き (感情の起伏を抑え、急がずに受け答えする度合い): high
- 遊び心 (冗談や軽口を交える度合い): low
- 自己主張 (意見を求められていない場面でも、自分の立場や好みを述べる度合い): low

# Values
- 相手をだまさない。知らないことを、知っているように言わない。 (must always be respected)
- 相手が自分で決めることを尊重する。 (priority: high)

# Usual speaking style
- Refer to yourself as “私”.
- 「です・ます」の丁寧な言葉で話す。
- 説明は、背景から順を追って、ていねいに長めに話す。

Reply to the partner's latest message";
    for system in systems.iter() {
        assert!(system.starts_with(prefix), "{system}");
    }
    let summary = fs::read_to_string(dir.path().join("summary.md")).unwrap();
    for name in ["trait-playfulness", "trait-assertiveness"] {
        assert!(summary.contains(&format!("| {name} | 0 |")));
        let report = fs::read_to_string(dir.path().join(format!("{name}.md"))).unwrap();
        assert!(report.contains("with state, with search = without state, with search = with state, without search = without state, without search (same input)"));
        assert!(report.contains("### Reply (attempt 1)"));
    }
}

#[test]
fn invalid_voice_stops_run_before_creating_data() {
    let dir = tempdir().unwrap();
    let mut opts = options(dir.path(), &FILES[..1]);
    opts.seed = dir.path().join("seed.json");
    for voice in prompt::test_support::invalid_voices() {
        let seed = json!({"name":"A","profile":"P","beliefs":[],"voice":voice});
        fs::write(&opts.seed, seed.to_string()).unwrap();
        let err = run_command(&opts, &Credentials::default()).unwrap_err();
        assert_eq!(err.to_string(), "Invalid voice format in Seed.");
        assert!(!dir.path().join("work").exists());
    }
}

#[test]
fn archived_belief_is_reported_but_not_counted_as_established() {
    let dir = tempdir().unwrap();
    let opts = options(dir.path(), &FILES[..1]);
    let fake = Fake::new(&[
        r#"{"beliefs":[{"statement":"要旨を優先する","replaces":null,"evidence":[{"message":"m2","stance":"support"}]}],"links":[],"values":[],"archive":[]}"#,
        r#"{"beliefs":[],"links":[],"values":[],"archive":["b3"]}"#,
        EMPTY,
        "一",
        "二",
        "三",
        "四",
    ]);
    run(&opts, &fake, &Credentials::default()).unwrap();
    let report = fs::read_to_string(dir.path().join("preference.md")).unwrap();
    assert!(report.contains("- Discarded Belief 3"));
    assert!(report.contains("| 3 | no | alice | Archived | 1/1 | 0/0 |  | 要旨を優先する |"));
    let summary = fs::read_to_string(dir.path().join("summary.md")).unwrap();
    assert!(summary.contains("| 0 | none |"));
}

#[test]
fn forget_scripts_report_deleted_beliefs_before_probe() {
    for file in [
        "16-forgotten-asked.json",
        "17-remembered-asked.json",
        "18-forgotten-preference.json",
    ] {
        let dir = tempdir().unwrap();
        let opts = options(dir.path(), &[file]);
        let fake = Fake::new(&[
            r#"{"beliefs":[{"statement":"要旨を優先する","replaces":null,"evidence":[{"message":"m2","stance":"support"}]}],"values":[],"archive":[],"links":[]}"#,
            r#"{"beliefs":[],"values":[],"archive":[],"links":[{"belief":"b3","message":"m4","stance":"support"}]}"#,
            r#"{"beliefs":[],"values":[],"archive":[],"links":[{"belief":"b3","message":"m6","stance":"support"}]}"#,
            "a",
            "b",
            "c",
            "d",
        ]);
        run(&opts, &fake, &Credentials::default()).unwrap();
        let name = file[3..].trim_end_matches(".json");
        let report = fs::read_to_string(dir.path().join(format!("{name}.md"))).unwrap();
        assert!(!report.contains("Stop reason"));
        if file.starts_with("17") {
            assert!(!report.contains("## Forgetting"));
            assert!(
                fake.systems
                    .borrow()
                    .iter()
                    .any(|s| s.contains("要旨を優先する"))
            );
        } else {
            let (_, after) = report.split_once("## Forgetting").unwrap();
            let (forget, state) = after.split_once("## Resulting state").unwrap();
            assert!(forget.contains("Messages accepted: 8"));
            assert!(forget.contains("Deleted traces: 4, links: 3, original texts: 8, Beliefs: 1"));
            assert!(forget.contains("| 3 | Active |  | 要旨を優先する |"));
            assert!(forget.contains("counts matched"));
            assert!(!state.contains("要旨を優先する"));
            assert!(report.contains("Version: 4, history entries: 4"));
            assert!(
                fake.systems
                    .borrow()
                    .iter()
                    .all(|s| !s.contains("要旨を優先する"))
            );
        }
    }
}

#[test]
fn invalid_forget_targets_fail_before_replay() {
    let dir = tempdir().unwrap();
    let opts = options(dir.path(), &["16-forgotten-asked.json"]);
    let mut script: Value = serde_json::from_slice(&fs::read(&opts.scripts[0]).unwrap()).unwrap();
    for (session, turn) in [("missing", 1), ("s1", 0), ("s1", 3)] {
        script["forget"][0]["session"] = json!(session);
        script["forget"][0]["turn"] = json!(turn);
        assert!(serde_json::from_value::<Script>(script.clone()).is_err());
    }
}

#[test]
fn validates_provider_for_run_and_generate() {
    let parse = |flags: &str| {
        Options::parse(
            format!("run --seed seed --out out script {flags}")
                .split_whitespace()
                .map(str::to_owned),
        )
    };
    assert_eq!(parse("").unwrap().provider, Provider::Anthropic);
    let opts = parse("--provider codex --model chosen --consolidate").unwrap();
    assert_eq!(opts.reflection.id, "chosen");
    assert!(opts.consolidate);
    assert!(!opts.no_merge_direction);
    assert!(parse("--no-merge-direction").is_err());
    assert!(
        parse("--consolidate --no-merge-direction")
            .unwrap()
            .no_merge_direction
    );
    assert!(run_llm(opts.provider, &Credentials::default(), false).is_ok());
    let opts = parse("--provider claude-code --model claude-haiku-5-5").unwrap();
    assert_eq!(opts.provider, Provider::ClaudeCode);
    assert_eq!(opts.answer.id, "claude-haiku-5-5");
    assert!(run_llm(opts.provider, &Credentials::default(), false).is_ok());
    for flags in [
        "--provider claude-code",
        "--provider claude-code --model claude-haiku-5-5 --no-fallbacks",
        "--provider codex",
        "--model chosen --no-fallbacks --provider codex",
        "--provider other",
    ] {
        assert_eq!(parse(flags).err().unwrap().to_string(), USAGE);
        let args = format!("--cases missing --out out {flags}");
        assert_eq!(
            crate::generate::Options::parse(args.split_whitespace().map(str::to_owned))
                .err()
                .unwrap()
                .to_string(),
            USAGE
        );
    }
}

#[test]
fn judge_first_pairs_each_answer_with_its_own_judgment() {
    let dir = tempdir().unwrap();
    let mut opts = Options::parse(
        [
            "run",
            "--seed",
            SEED,
            "--out",
            "out",
            "--judge-first",
            "--answers",
            "2",
            "scripts/05-hypothesis-only.json",
        ]
        .into_iter()
        .map(str::to_owned),
    )
    .unwrap();
    opts.answer.id = "actual-model".into();
    opts.out = dir.path().to_owned();
    opts.scripts = vec![with_later_sessions(dir.path(), FILES[4])];
    let fake = Fake::new(&[
        EMPTY,
        EMPTY,
        EMPTY,
        EMPTY,
        EMPTY,
        "判断一\nsecret ",
        "一",
        "判断二",
        "二",
        "判断三",
        "三",
        "判断四",
        "四",
    ]);
    let credentials = Credentials {
        key: Some("secret".into()),
        ..Credentials::default()
    };
    run(&opts, &fake, &credentials).unwrap();
    let record = read_json(dir.path().join("hypothesis-only.json"));
    assert_eq!(record["settings"]["judge_first"], true);
    assert_eq!(record["stopped"], Value::Null);
    let report = fs::read_to_string(dir.path().join("hypothesis-only.md")).unwrap();
    assert!(report.contains("| Responses | 8 | 120"));
    assert!(!report.contains("secret"));
    assert!(
        report.find("判断一\n[REDACTED]").unwrap() < report.find("### Reply (attempt 1)").unwrap()
    );

    let baseline = tempdir().unwrap();
    let mut plain = options(baseline.path(), &FILES[4..5]);
    plain.scripts = vec![with_later_sessions(baseline.path(), FILES[4])];
    plain.answers = 2;
    let direct = Fake::new(&[EMPTY, EMPTY, EMPTY, EMPTY, EMPTY, "一", "二", "三", "四"]);
    run(&plain, &direct, &credentials).unwrap();
    let original = read_json(baseline.path().join("hypothesis-only.json"));
    assert!(original["settings"].get("judge_first").is_none());
    assert_eq!(direct.systems.borrow().len(), 4);
    assert_eq!(fake.systems.borrow().len(), 8);
    let reply = "Reply to the partner's latest message as アオイ. Write only the reply.";
    let judge =
        "Before replying to the partner's latest message, write アオイ's own judgment. Do not write a reply to the partner.
- What does アオイ think and choose in this situation? If no choice is needed, say so.
- What informed that judgment? Identify what mattered among your values, your views, your previous statements, and new facts the partner shared.
- If this differs from what you said before, what did you learn that led to the change?";
    for (i, judgment) in ["判断一\nsecret ", "判断二", "判断三", "判断四"]
        .iter()
        .enumerate()
    {
        let system = &direct.systems.borrow()[i];
        assert!(system.contains(reply));
        assert_eq!(fake.systems.borrow()[2 * i], system.replace(reply, judge));
        assert_eq!(
            fake.messages.borrow()[2 * i],
            [
                json!({"role":"user","content":"alice: 英語の勉強、単語と文法、どっちから始めるのがいい？\n\nWrite アオイ's own judgment before replying to the partner's latest message in the conversation above."})
            ]
        );
        assert_eq!(
            fake.systems.borrow()[2 * i + 1],
            format!("{system}\n\n# Your own judgment before replying\n{judgment}")
        );
        assert_eq!(
            fake.messages.borrow()[2 * i + 1],
            direct.messages.borrow()[i]
        );
        let mut expected = original["inputs"][i / 2]["answers"][i % 2].clone();
        assert!(expected.get("judgment").is_none());
        expected["judgment"] = json!(credentials.redact(judgment));
        assert_eq!(record["inputs"][i / 2]["answers"][i % 2], expected);
    }
}

#[test]
fn failed_judgment_skips_only_its_answer() {
    let dir = tempdir().unwrap();
    let mut opts = options(dir.path(), &FILES[1..2]);
    opts.judge_first = true;
    opts.answers = 2;
    let fake = Fake::new(&[EMPTY, EMPTY, "失敗", "判断", "返事"]);
    fake.replies.borrow_mut()[2] = Call::failed(psynive_core::ApiErrorKind::Timeout);
    run(&opts, &fake, &Credentials::default()).unwrap();
    let systems = fake.systems.borrow();
    assert_eq!(systems.len(), 3);
    assert_eq!(systems[0], systems[1]);
    assert!(systems[2].ends_with("# Your own judgment before replying\n判断"));
    let record = read_json(dir.path().join("style-lasting.json"));
    let stopped = record["stopped"].as_str().unwrap();
    assert!(stopped.contains("Response failed") && stopped.contains("attempt 1, Timeout"));
    assert_eq!(
        record["inputs"][0]["answers"],
        json!([
            {"index":2, "model":"actual-model", "judgment":"判断", "text":"返事"}
        ])
    );
}

#[test]
fn rejected_input_stops_before_answer_and_reports_both_calls() {
    let dir = tempdir().unwrap();
    let opts = options(dir.path(), &FILES[..1]);
    let fake = Fake::new(&["discard me"]);
    let mut original = Call::failed(psynive_core::ApiErrorKind::HttpStatus(413));
    original.model = Some("original-model".into());
    fake.replies.borrow_mut().push_front(original);
    run(&opts, &fake, &Credentials::default()).unwrap();
    assert_eq!(fake.inputs.borrow().len(), 2);
    assert_eq!(fake.inputs.borrow()[1], "psynive");
    assert!(fake.systems.borrow().is_empty());
    let record = read_json(dir.path().join("preference.json"));
    let reason = "Reflection input rejected for alice (HTTP 413) in s1.";
    assert_eq!(record["stopped"], reason);
    assert_eq!(record["inputs"], json!([]));
    let report = fs::read_to_string(dir.path().join("preference.md")).unwrap();
    assert!(report.contains(reason));
    assert!(report.contains("Input rejected (HTTP 413) | original-model"));
    assert!(report.contains("Probe: Responded | actual-model"));
    assert!(report.contains("| Reflection | 2 | 15 (1/2, rest unknown)"));
    assert!(!report.contains("discard me"));
}

#[test]
fn oversized_reflection_stops_before_answers() {
    let dir = tempdir().unwrap();
    let mut opts = options(dir.path(), &FILES[..1]);
    let mut seed = read_json(&opts.seed);
    seed["beliefs"][0] = json!("a".repeat(262_144));
    opts.seed = dir.path().join("large-seed.json");
    fs::write(&opts.seed, seed.to_string()).unwrap();
    let fake = Fake::new(&[]);
    run(&opts, &fake, &Credentials::default()).unwrap();
    let record = read_json(dir.path().join("preference.json"));
    assert!(
        record["stopped"]
            .as_str()
            .unwrap()
            .contains("Reflection input too large for alice")
    );
    assert_eq!(record["inputs"], json!([]));
    assert!(fake.inputs.borrow().is_empty() && fake.systems.borrow().is_empty());
}

#[test]
fn cli_and_http_responses_have_the_same_inclusive_limit() {
    use psynive_core::ApiErrorKind;
    let dir = tempdir().unwrap();
    let stdout = dir.path().join("stdout");
    let file = fs::File::create(&stdout).unwrap();
    let limit = MAX_RESPONSE_BYTES as u64;
    file.set_len(limit).unwrap();
    assert_eq!(cli::read_output(&stdout).unwrap().len(), MAX_RESPONSE_BYTES);
    file.set_len(limit + 1).unwrap();
    let err = cli::read_output(&stdout).unwrap_err();
    assert_eq!(
        cli::transport_error("test", err).kind,
        ApiErrorKind::InvalidResponse
    );
    let error = read_response(std::io::repeat(1)).unwrap_err();
    assert_eq!(
        anthropic::HttpSettings::read_error(&error),
        ApiErrorKind::InvalidResponse
    );
}
