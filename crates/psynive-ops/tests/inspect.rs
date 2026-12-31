use super::{command, render_calls, render_history};
use crate::tests::{create, record, reflect};
use psynive_core::{
    AdminChange, AdminEvent, AdminImpact, AdminOutcome, ApplyOutcome, BeliefId, Cancel, Change,
    ConsolidationChange, ConsolidationEvent, EventKind, EvolutionEvent, Link, ModelCall,
    ModelCallKind, Operation, Proposal, ProposalId, ProposedScope, Psynive, Stance, TraceId,
    UtteranceInput,
};
use std::path::Path;
use tempfile::tempdir;

fn run(dir: &Path, action: &str) -> crate::Result<String> {
    command(
        [
            action,
            "--persona",
            "aoi",
            "--home",
            crate::tests::home_of(dir),
        ]
        .into_iter()
        .map(str::to_owned),
    )
}

#[test]
fn renders_calls_and_totals() {
    let calls = [
        ModelCall {
            probe: None,
            call_id: 1,
            kind: ModelCallKind::Reflection,
            partner_id: Some("alice".into()),
            model_id: "model-a".into(),
            called_at: 0,
            outcome: "ok".into(),
            input_tokens: Some(10),
            output_tokens: Some(20),
            cached_input_tokens: None,
            reasoning_output_tokens: Some(2),
        },
        ModelCall {
            probe: None,
            call_id: 2,
            kind: ModelCallKind::Reflection,
            partner_id: Some("alice".into()),
            model_id: "model-a".into(),
            called_at: 86_400_000,
            outcome: "ok".into(),
            input_tokens: Some(3),
            output_tokens: Some(4),
            cached_input_tokens: Some(1),
            reasoning_output_tokens: None,
        },
        ModelCall {
            probe: None,
            call_id: 3,
            kind: ModelCallKind::Consolidation,
            partner_id: None,
            model_id: "model-b".into(),
            called_at: 0,
            outcome: "invalid".into(),
            input_tokens: None,
            output_tokens: None,
            cached_input_tokens: None,
            reasoning_output_tokens: None,
        },
    ];
    assert_eq!(
        render_calls(&calls),
        "Model calls (reflection and consolidation)\n  1 1970-01-01T00:00:00Z reflection partner=alice model=model-a outcome=ok input=10 output=20 cached_input=? reasoning_output=2\n  2 1970-01-02T00:00:00Z reflection partner=alice model=model-a outcome=ok input=3 output=4 cached_input=1 reasoning_output=?\n  3 1970-01-01T00:00:00Z consolidation partner=- model=model-b outcome=invalid input=? output=? cached_input=? reasoning_output=?\nTotals\n  consolidation model=model-b calls=1 input=? output=? cached_input=? reasoning_output=?\n  reflection model=model-a calls=2 input=13 output=24 cached_input=1+? reasoning_output=2+?"
    );
}

#[test]
fn renders_history_in_stable_version_order() {
    let links = vec![
        Link {
            trace_id: TraceId(11),
            stance: Stance::Support,
        },
        Link {
            trace_id: TraceId(12),
            stance: Stance::Counter,
        },
    ];
    let evolution = vec![
        EvolutionEvent {
            state_version: 2,
            partner_id: "alice".into(),
            created_at: 0,
            kind: EventKind::Proposal {
                proposal_id: ProposalId::new(),
                reviewed_trace_ids: vec![TraceId(11), TraceId(12)],
                changes: vec![
                    Change::BeliefCreated {
                        belief_id: BeliefId(21),
                        scope: ProposedScope::Partner,
                        replaces: Some(BeliefId(20)),
                        links: links.clone(),
                    },
                    Change::BeliefLinked {
                        belief_id: BeliefId(22),
                        links: links.clone(),
                    },
                    Change::ValueLinked {
                        value_id: "care".into(),
                        links: links.clone(),
                    },
                    Change::BeliefArchived {
                        belief_id: BeliefId(23),
                    },
                ],
            },
        },
        EvolutionEvent {
            state_version: 5,
            partner_id: "bob".into(),
            created_at: 86_400_000,
            kind: EventKind::Forget {
                inputs: 1,
                traces: 2,
                beliefs: 3,
                links: 4,
            },
        },
    ];
    let consolidation = vec![ConsolidationEvent {
        state_version: 2,
        created_at: 0,
        changes: vec![
            ConsolidationChange {
                belief_id: BeliefId(31),
                sources: vec![BeliefId(1), BeliefId(2)],
                recognized: false,
                exception_of: Some(BeliefId(9)),
            },
            ConsolidationChange {
                belief_id: BeliefId(32),
                sources: vec![],
                recognized: false,
                exception_of: None,
            },
            ConsolidationChange {
                belief_id: BeliefId(33),
                sources: vec![],
                recognized: true,
                exception_of: Some(BeliefId(9)),
            },
        ],
    }];
    let admin = vec![
        AdminEvent {
            state_version: 2,
            created_at: 0,
            change: AdminChange::DeleteBelief {
                belief_id: BeliefId(41),
            },
            impact: AdminImpact {
                beliefs: vec![BeliefId(41), BeliefId(42)],
                links: 5,
                replacements: 6,
                exceptions: 3,
            },
        },
        AdminEvent {
            state_version: 4,
            created_at: 0,
            change: AdminChange::RemoveSupport {
                belief_id: BeliefId(43),
                trace_id: TraceId(44),
            },
            impact: AdminImpact {
                beliefs: vec![],
                links: 0,
                replacements: 0,
                exceptions: 0,
            },
        },
        AdminEvent {
            state_version: 6,
            created_at: 0,
            change: AdminChange::RemoveReplacement {
                belief_id: BeliefId(45),
            },
            impact: AdminImpact {
                beliefs: vec![],
                links: 1,
                replacements: 2,
                exceptions: 0,
            },
        },
        AdminEvent {
            state_version: 7,
            created_at: 0,
            change: AdminChange::ResetValue {
                value_id: "care".into(),
            },
            impact: AdminImpact {
                beliefs: vec![BeliefId(46)],
                links: 3,
                replacements: 4,
                exceptions: 0,
            },
        },
        AdminEvent {
            state_version: 8,
            created_at: 0,
            change: AdminChange::RemoveException {
                belief_id: BeliefId(47),
            },
            impact: AdminImpact {
                beliefs: vec![],
                links: 0,
                replacements: 0,
                exceptions: 1,
            },
        },
    ];
    assert_eq!(
        render_history(&evolution, &consolidation, &admin, &[]),
        "Version 2 1970-01-01T00:00:00Z proposal partner=alice reviewed_traces=11,12\n  created belief 21 scope=partner replaces=20 links=11:support,12:counter\n  linked belief 22 links=11:support,12:counter\n  linked value care links=11:support,12:counter\n  archived belief 23\nVersion 2 1970-01-01T00:00:00Z consolidation\n  created belief 31 sources=1,2 exception_of=9\n  created belief 32 sources=none exception_of=none\n  recognized belief 33 exception_of=9\nVersion 2 1970-01-01T00:00:00Z admin delete-belief 41 deleted_beliefs=41,42 links=5 replacements=6 exceptions=3\nVersion 4 1970-01-01T00:00:00Z admin remove-support 43 44 deleted_beliefs=none links=0 replacements=0 exceptions=0\nVersion 5 1970-01-02T00:00:00Z forget partner=bob inputs=1 traces=2 beliefs=3 links=4\nVersion 6 1970-01-01T00:00:00Z admin remove-replacement 45 deleted_beliefs=none links=1 replacements=2 exceptions=0\nVersion 7 1970-01-01T00:00:00Z admin reset-value care deleted_beliefs=46 links=3 replacements=4 exceptions=0\nVersion 8 1970-01-01T00:00:00Z admin remove-exception 47 deleted_beliefs=none links=0 replacements=0 exceptions=1"
    );
}

#[test]
fn empty_renderings_are_exact() {
    assert_eq!(
        render_calls(&[]),
        "Model calls (reflection and consolidation)\n  none\nTotals\n  none"
    );
    assert_eq!(render_history(&[], &[], &[], &[]), "No changes recorded.");
}

#[test]
fn commands_read_empty_and_recorded_persona_data() {
    let root = tempdir().unwrap();
    let dir = create(root.path());
    assert_eq!(run(&dir, "calls").unwrap(), render_calls(&[]));
    assert_eq!(run(&dir, "history").unwrap(), "No changes recorded.");
    record(&dir, "alice");
    reflect(&dir, u32::MAX);
    let calls = run(&dir, "calls").unwrap();
    assert_eq!(
        calls
            .lines()
            .filter(|line| line.contains(" reflection partner="))
            .count(),
        1
    );
    assert!(calls.contains("reflection partner=alice model=test outcome=invalid input=? output=?"));
}

#[test]
fn argument_errors_do_not_create_the_folder() {
    let root = tempdir().unwrap();
    let missing = root.path().join("personas/missing");
    let data = missing.to_str().unwrap();
    for args in [
        vec!["context", "--persona", "aoi", "--home", data],
        vec!["calls", "--persona", "aoi", "--home", data, "--query", "x"],
        vec![
            "context",
            "--persona",
            "aoi",
            "--home",
            data,
            "--partner",
            "x",
            "--query",
            "a",
            "--query",
            "b",
        ],
        vec![
            "context",
            "--persona",
            "aoi",
            "--home",
            data,
            "--partner",
            "x",
            "--partner",
            "x",
        ],
        vec![
            "context",
            "--persona",
            "aoi",
            "--home",
            data,
            "--partner",
            "x",
            "--persona",
            "aoi",
            "--home",
            data,
        ],
        vec!["unknown", "--persona", "aoi", "--home", data],
        vec![
            "calls",
            "--persona",
            "aoi",
            "--home",
            data,
            "--partner",
            "x",
        ],
        vec![
            "history",
            "--persona",
            "aoi",
            "--home",
            data,
            "--partner",
            "x",
        ],
        vec!["traces", "--persona", "aoi", "--home", data],
        vec![
            "traces",
            "--persona",
            "aoi",
            "--home",
            data,
            "--partner",
            "x",
            "--partner",
            "x",
        ],
        vec![
            "traces",
            "--persona",
            "aoi",
            "--home",
            data,
            "--partner",
            "x",
            "--persona",
            "aoi",
            "--home",
            data,
        ],
        vec!["calls"],
    ] {
        assert_eq!(
            command(args.into_iter().map(str::to_owned))
                .unwrap_err()
                .to_string(),
            crate::USAGE
        );
    }
    assert!(!missing.exists());
}

#[test]
fn state_and_history_read_applied_proposals_and_admin_changes() {
    let root = tempdir().unwrap();
    let dir = create(root.path());
    record(&dir, "alice");
    let sdk = Psynive::open(&dir).unwrap();
    let trace = sdk.list_traces("alice").unwrap()[0].trace_id;
    let proposal = Proposal {
        id: ProposalId::new(),
        base_version: sdk.state_version().unwrap(),
        reviewed_trace_ids: vec![trace],
        read_inputs: vec![],
        operations: vec![Operation::CreateBelief {
            scope: ProposedScope::Partner,
            statement: "alice prefers to choose.".into(),
            replaces: None,
            links: vec![Link {
                trace_id: trace,
                stance: Stance::Support,
            }],
        }],
    };
    let outcome = sdk.apply_proposal(&proposal).unwrap();
    let ApplyOutcome::Applied { created } = outcome else {
        panic!("{outcome:?}")
    };
    let belief = created[0].0;
    let version = sdk.state_version().unwrap();
    drop(sdk);
    assert!(run(&dir, "state").is_err());
    let state = |partner| {
        let text = command(
            [
                "state",
                "--persona",
                "aoi",
                "--home",
                crate::tests::home_of(&dir),
                "--partner",
                partner,
            ]
            .into_iter()
            .map(str::to_owned),
        )
        .unwrap();
        serde_json::from_str::<serde_json::Value>(&text).unwrap()
    };
    let alice = state("alice");
    assert_eq!(alice["state_version"], version);
    assert_eq!(alice["event_count"], 1);
    assert_eq!(
        alice["beliefs"][2],
        serde_json::json!({
            "id":belief,"replaces":null,"statement":"alice prefers to choose.",
            "scope":{"partner_id":"alice"},"is_seed":false,"status":"hypothesis",
            "support":{"traces":1,"sessions":1},"counter":{"traces":0,"sessions":0},
            "links":[{"trace_id":trace,"stance":"support"}]
        })
    );
    assert_eq!(state("bob")["beliefs"].as_array().unwrap().len(), 2);
    let sdk = Psynive::open(&dir).unwrap();
    assert_eq!(sdk.state_version().unwrap(), version);
    let change = AdminChange::DeleteBelief {
        belief_id: created[0],
    };
    let outcome = sdk
        .apply_admin_change(&change, sdk.state_version().unwrap())
        .unwrap();
    assert!(matches!(outcome, AdminOutcome::Accepted { .. }));
    drop(sdk);
    let history = run(&dir, "history").unwrap();
    let lines: Vec<_> = history.lines().collect();
    assert_eq!(lines.len(), 3, "{history}");
    assert!(lines[0].ends_with(&format!(
        " proposal partner=alice reviewed_traces={}",
        trace.0
    )));
    assert_eq!(
        lines[1],
        format!(
            "  created belief {belief} scope=partner replaces=none links={}:support",
            trace.0
        )
    );
    assert!(lines[2].contains(&format!(
        " admin delete-belief {belief} deleted_beliefs={belief} links="
    )));
}

#[test]
fn history_formats_remove_counter_and_remove_value_evidence() {
    let root = tempdir().unwrap();
    let dir = create(root.path());
    record(&dir, "alice");
    let sdk = Psynive::open(&dir).unwrap();
    let support = sdk.list_traces("alice").unwrap()[0].trace_id;
    let counter_input = sdk
        .record_utterance(
            &UtteranceInput {
                partner_id: "alice".into(),
                session_id: "s2".into(),
                text: "counter".into(),
                occurred_at: 2_000,
                dedupe_key: None,
            },
            &Cancel::new(),
        )
        .unwrap()
        .trace_id;
    let ApplyOutcome::Applied { created } = sdk
        .apply_proposal(&Proposal {
            id: ProposalId::new(),
            base_version: sdk.state_version().unwrap(),
            reviewed_trace_ids: vec![support],
            read_inputs: vec![],
            operations: vec![Operation::CreateBelief {
                scope: ProposedScope::Partner,
                statement: "alice prefers to choose.".into(),
                replaces: None,
                links: vec![Link {
                    trace_id: support,
                    stance: Stance::Support,
                }],
            }],
        })
        .unwrap()
    else {
        panic!("expected applied");
    };
    let belief_id = created[0];
    assert_eq!(
        sdk.apply_proposal(&Proposal {
            id: ProposalId::new(),
            base_version: sdk.state_version().unwrap(),
            reviewed_trace_ids: vec![counter_input],
            read_inputs: vec![],
            operations: vec![
                Operation::LinkBelief {
                    belief_id,
                    links: vec![Link {
                        trace_id: counter_input,
                        stance: Stance::Counter,
                    }],
                },
                Operation::LinkValue {
                    value_id: "respect_autonomy".into(),
                    links: vec![Link {
                        trace_id: counter_input,
                        stance: Stance::Counter,
                    }],
                },
            ],
        })
        .unwrap(),
        ApplyOutcome::Applied { created: vec![] }
    );
    assert!(matches!(
        sdk.apply_admin_change(
            &AdminChange::RemoveCounter {
                belief_id,
                trace_id: counter_input,
            },
            sdk.state_version().unwrap()
        )
        .unwrap(),
        AdminOutcome::Accepted { .. }
    ));
    assert!(matches!(
        sdk.apply_admin_change(
            &AdminChange::RemoveValueEvidence {
                value_id: "respect_autonomy".into(),
                trace_id: counter_input,
            },
            sdk.state_version().unwrap()
        )
        .unwrap(),
        AdminOutcome::Accepted { .. }
    ));
    drop(sdk);
    let history = run(&dir, "history").unwrap();
    assert!(
        history.contains(&format!(
            " admin remove-counter {} {} deleted_beliefs=none links=1 replacements=0 exceptions=0",
            belief_id.0, counter_input.0
        )),
        "{history}"
    );
    assert!(
        history.contains(&format!(
            " admin remove-value-evidence respect_autonomy {} deleted_beliefs=none links=1 replacements=0 exceptions=0",
            counter_input.0
        )),
        "{history}"
    );
}

const HEADER: &str = "Traces for partner alice. Belief links only; value links are not shown.";

fn traces(dir: &Path) -> String {
    command(
        [
            "traces",
            "--persona",
            "aoi",
            "--home",
            crate::tests::home_of(dir),
            "--partner",
            "alice",
        ]
        .into_iter()
        .map(String::from),
    )
    .unwrap()
}

#[test]
fn traces_show_unreviewed_inputs_in_time_then_id_order() {
    let root = tempdir().unwrap();
    let dir = create(root.path());
    assert_eq!(traces(&dir), format!("{HEADER}\n  none"));
    let sdk = Psynive::open(&dir).unwrap();
    let mut ids = Vec::new();
    for (occurred_at, text) in [
        (2000, "Later".into()),
        (1000, "First\nline".into()),
        (1000, "é".repeat(81)),
    ] {
        let trace = sdk
            .record_utterance(
                &UtteranceInput {
                    partner_id: "alice".into(),
                    session_id: "s1".into(),
                    text,
                    occurred_at,
                    dedupe_key: None,
                },
                &Cancel::new(),
            )
            .unwrap();
        ids.push(trace.trace_id.0);
    }
    let version = sdk.state_version().unwrap();
    drop(sdk);
    let expected = format!(
        "{HEADER}\n  {} 1970-01-01T00:00:01Z conversation=s1 reviewed=no beliefs=none First\\nline\n  {} 1970-01-01T00:00:01Z conversation=s1 reviewed=no beliefs=none {}…\n  {} 1970-01-01T00:00:02Z conversation=s1 reviewed=no beliefs=none Later",
        ids[1],
        ids[2],
        "é".repeat(80),
        ids[0]
    );
    assert_eq!(traces(&dir), expected);
    assert_eq!(traces(&dir), expected);
    assert_eq!(
        Psynive::open(&dir).unwrap().state_version().unwrap(),
        version
    );
}

#[test]
fn traces_follow_partner_links_through_removal_and_forgetting() {
    let root = tempdir().unwrap();
    let dir = create(root.path());
    record(&dir, "bob");
    let sdk = Psynive::open(&dir).unwrap();
    let origin = sdk.list_traces("bob").unwrap()[0].trace_id;
    let propose = |reviewed_trace_ids, operations| {
        let outcome = sdk
            .apply_proposal(&Proposal {
                id: ProposalId::new(),
                base_version: sdk.state_version().unwrap(),
                reviewed_trace_ids,
                read_inputs: vec![],
                operations,
            })
            .unwrap();
        let ApplyOutcome::Applied { created } = outcome else {
            panic!("{outcome:?}")
        };
        created
    };
    let seed = sdk.list_beliefs("alice").unwrap()[0].id;
    let global = propose(
        vec![origin],
        vec![Operation::CreateBelief {
            scope: ProposedScope::Global,
            statement: "Offer choices.".into(),
            replaces: None,
            links: vec![Link {
                trace_id: origin,
                stance: Stance::Support,
            }],
        }],
    )[0];
    let add = |session: &str, text: &str| {
        sdk.record_utterance(
            &UtteranceInput {
                partner_id: "alice".into(),
                session_id: session.into(),
                text: text.into(),
                occurred_at: 0,
                dedupe_key: None,
            },
            &Cancel::new(),
        )
        .unwrap()
    };
    let support = add("s1", "Let me choose.");
    let counter = add("s2", "Choose for me.");
    propose(
        vec![support.trace_id, counter.trace_id],
        vec![
            Operation::LinkBelief {
                belief_id: global,
                links: vec![
                    Link {
                        trace_id: support.trace_id,
                        stance: Stance::Support,
                    },
                    Link {
                        trace_id: counter.trace_id,
                        stance: Stance::Counter,
                    },
                ],
            },
            Operation::LinkBelief {
                belief_id: seed,
                links: vec![Link {
                    trace_id: support.trace_id,
                    stance: Stance::Counter,
                }],
            },
        ],
    );
    let reviewed = sdk.list_traces("alice").unwrap();
    let version = sdk
        .preview_admin_change_checked(&AdminChange::RemoveSupport {
            belief_id: global,
            trace_id: support.trace_id,
        })
        .unwrap()
        .1;
    drop(sdk);
    let first = format!(
        "  {} 1970-01-01T00:00:00Z conversation=s1 reviewed={} beliefs={}:counter",
        support.trace_id.0,
        super::time(reviewed[0].reviewed_at.unwrap()),
        seed.0
    );
    let second = format!(
        "  {} 1970-01-01T00:00:00Z conversation=s2 reviewed={} beliefs={}:counter Choose for me.",
        counter.trace_id.0,
        super::time(reviewed[1].reviewed_at.unwrap()),
        global.0
    );
    assert_eq!(
        traces(&dir),
        format!(
            "{HEADER}\n{first},{}:support Let me choose.\n{second}",
            global.0
        )
    );
    crate::admin::command(
        [
            "apply",
            "--persona",
            "aoi",
            "--home",
            crate::tests::home_of(&dir),
            "--version",
            &version.to_string(),
            "remove-support",
            &global.0.to_string(),
            &support.trace_id.0.to_string(),
        ]
        .into_iter()
        .map(String::from),
    )
    .unwrap();
    assert_eq!(
        traces(&dir),
        format!("{HEADER}\n{first} Let me choose.\n{second}")
    );
    Psynive::open(&dir)
        .unwrap()
        .forget_execute("alice", &[support.input_id], &Cancel::new())
        .unwrap();
    assert_eq!(traces(&dir), format!("{HEADER}\n{second}"));
}

#[test]
fn inspect_calls_reports_missing_memory_without_recreating_it() {
    let root = tempdir().unwrap();
    let dir = create(root.path());
    let memory = dir.join("memory.db");
    std::fs::remove_file(&memory).unwrap();
    let error = run(&dir, "calls").unwrap_err().to_string();
    assert!(error.contains("memory.db is missing or empty"), "{error}");
    assert!(error.contains("incomplete"), "{error}");
    assert!(!memory.try_exists().unwrap());
}

fn preview(dir: &Path, partner: &str, query: Option<&str>) -> String {
    let mut args = vec![
        "context",
        "--persona",
        "aoi",
        "--home",
        crate::tests::home_of(dir),
        "--partner",
        partner,
    ];
    if let Some(q) = query {
        args.extend(["--query", q]);
    }
    command(args.into_iter().map(String::from)).unwrap()
}

#[test]
fn context_previews_imported_materials_without_changing_either_store() {
    use std::fs;
    let root = tempdir().unwrap();
    let dir = root.path().join("personas/aoi");
    let seed = root.path().join("seed.json");
    let docs = root.path().join("backgrounds.json");
    fs::write(
        &seed,
        r#"{
        "name":"Aoi","profile":"Hello\nBeliefs\t!","beliefs":["Listen"],"revisable_beliefs":["Ask"],
        "traits":[{"id":"calm","label":"Calm","baseline":0.7,"description":"Stay steady"}],
        "values":[{"id":"care","statement":"Care","rigidity":"core_value","priority":0.7}],
        "voice":{"first_person":"I"}
    }"#,
    )
    .unwrap();
    fs::write(&docs,r#"[
        {"text":"ORBIT782 shared"},
        {"text":"ORBIT782 private\nEarlier","partner_id":"alice","occurred_at":"1970-01-01T00:00:00Z"},
        {"text":"ORBIT782 secret","partner_id":"carol"}
    ]"#).unwrap();
    let data = crate::tests::home_of(&dir);
    let summary = crate::create::command(
        [
            "--persona",
            "aoi",
            "--home",
            data,
            "--seed",
            seed.to_str().unwrap(),
            "--backgrounds",
            docs.to_str().unwrap(),
        ]
        .into_iter()
        .map(String::from),
    )
    .unwrap();
    assert_eq!(
        summary.lines().next(),
        Some(
            "Imported: 1 fixed beliefs, 1 revisable beliefs, 1 traits, 1 values, 1 global backgrounds, 2 partner backgrounds."
        )
    );
    let admin = crate::admin::command(
        [
            "ls",
            "--persona",
            "aoi",
            "--home",
            data,
            "--partner",
            "alice",
        ]
        .into_iter()
        .map(String::from),
    )
    .unwrap();
    assert!(admin.contains("ID 1 (global, fixed Seed, established"));
    assert!(admin.contains("ID 2 (global, revisable Seed, established"));
    let snapshot = || {
        let version = Psynive::open(&dir).unwrap().state_version().unwrap();
        (
            version,
            traces(&dir),
            fs::read(dir.join("persona.db")).unwrap(),
            fs::read(dir.join("memory.db")).unwrap(),
        )
    };
    let before = snapshot();
    let alice = preview(&dir, "alice", Some("ORBIT782"));
    assert!(alice.starts_with("Profile\n  Hello\n    Beliefs !\nVoice\n  {\"first_person\":\"I\"}\nTraits\n  Calm (high) Stay steady\nValues\n  Care (core value, high)\nBeliefs\n  ID 1 (global, fixed Seed) Listen\n  ID 2 (global, revisable Seed) Ask\nWithheld\n  none\nReplaced\n  none\nOmitted\n  none\nNotes\n  none\nEarlier\n  none\nMatching messages\n  none\nBackground\n"),"{alice}");
    assert!(alice.contains("  global input ID ") && alice.contains("no time\n    ORBIT782 shared"));
    assert!(
        alice.contains("  partner alice input ID ")
            && alice.contains("1970-01-01T00:00:00Z\n    ORBIT782 private\n    Earlier")
    );
    assert!(!alice.contains("secret"));
    let bob = preview(&dir, "bob", Some("ORBIT782"));
    assert!(bob.contains("ORBIT782 shared"));
    assert!(!bob.contains("private") && !bob.contains("secret"));
    assert!(preview(&dir, "alice", None).ends_with("Background\n  not searched (no --query)"));
    assert!(preview(&dir, "alice", Some("unrelated")).ends_with("Background\n  none"));
    let after = snapshot();
    assert_eq!(before.0, after.0);
    assert_eq!(before.1, after.1);
    assert!(before.2 == after.2, "persona database changed");
    assert!(before.3 == after.3, "memory database changed");
}

#[test]
fn context_shows_the_previous_conversation_as_earlier() {
    let root = tempdir().unwrap();
    let dir = create(root.path());
    record(&dir, "alice");
    let before = traces(&dir);
    let output = preview(&dir, "alice", None);
    assert!(
        output.contains("Earlier\n  1970-01-01T00:00:00Z alice Hello\nMatching messages"),
        "{output}"
    );
    assert_eq!(before, traces(&dir));
}

#[test]
fn context_rejects_the_persona_name_as_partner_like_a_conversation() {
    use std::fs;
    let root = tempdir().unwrap();
    let dir = root.path().join("personas/aoi");
    let seed = root.path().join("seed.json");
    fs::write(&seed, r#"{"name":"alice","profile":"Hello","beliefs":[]}"#).unwrap();
    crate::create::command(
        [
            "--persona",
            "aoi",
            "--home",
            crate::tests::home_of(&dir),
            "--seed",
            seed.to_str().unwrap(),
        ]
        .into_iter()
        .map(String::from),
    )
    .unwrap();
    let before = (
        fs::read(dir.join("persona.db")).unwrap(),
        fs::read(dir.join("memory.db")).unwrap(),
    );
    let error = command(
        [
            "context",
            "--persona",
            "aoi",
            "--home",
            crate::tests::home_of(&dir),
            "--partner",
            "alice",
        ]
        .into_iter()
        .map(String::from),
    )
    .unwrap_err()
    .to_string();
    assert_eq!(error, "invalid partner_id");
    let sdk = Psynive::open(&dir).unwrap();
    let conversation = sdk.record_utterance(
        &UtteranceInput {
            partner_id: "alice".into(),
            session_id: "s".into(),
            text: "Hi".into(),
            occurred_at: 0,
            dedupe_key: None,
        },
        &Cancel::new(),
    );
    assert_eq!(conversation.unwrap_err().to_string(), error);
    drop(sdk);
    assert!(before.0 == fs::read(dir.join("persona.db")).unwrap());
    assert!(before.1 == fs::read(dir.join("memory.db")).unwrap());
}

fn reflection_call(call_id: i64, model_id: &str) -> ModelCall {
    ModelCall {
        probe: None,
        call_id,
        kind: ModelCallKind::Reflection,
        partner_id: Some("alice".into()),
        model_id: model_id.into(),
        called_at: 0,
        outcome: "ok".into(),
        input_tokens: Some(i64::MAX as u64),
        output_tokens: None,
        cached_input_tokens: None,
        reasoning_output_tokens: None,
    }
}

#[test]
fn call_totals_can_exceed_u64() {
    let calls = [1, 2, 3].map(|id| reflection_call(id, "large"));
    let output = render_calls(&calls);
    assert!(
        output.contains("model=large calls=3 input=27670116110564327421 "),
        "{output}"
    );
}

#[test]
fn call_rows_and_totals_escape_model_ids_without_merging_groups() {
    let escaped = r"model\u{1b}\n\u{2028}\u{2029}";
    let output = render_calls(&[
        reflection_call(1, "model\x1b\n\u{2028}\u{2029}"),
        reflection_call(2, escaped),
    ]);
    assert_eq!(
        output.matches(&format!("model={escaped} outcome=")).count(),
        2
    );
    assert_eq!(
        output.matches(&format!("model={escaped} calls=1")).count(),
        2
    );
}

#[test]
fn context_accepts_flag_like_values_and_rejects_missing_or_duplicate_values() {
    let root = tempdir().unwrap();
    create(root.path());
    let context = |extra: &[&str]| {
        command(
            [
                "context",
                "--persona",
                "aoi",
                "--home",
                root.path().to_str().unwrap(),
            ]
            .into_iter()
            .chain(extra.iter().copied())
            .map(String::from),
        )
    };
    let text = context(&["--partner=--alice", "--query=--force"]).unwrap();
    assert!(text.ends_with("Background\n  none"), "{text}");
    for args in [
        &["--partner", "--home"][..],
        &["--partner=--alice", "--query="],
        &["--partner=--alice", "--partner", "alice"],
        &["--partner=--alice", "--query=x", "--query", "y"],
    ] {
        assert_eq!(context(args).unwrap_err().to_string(), crate::USAGE);
    }
}
