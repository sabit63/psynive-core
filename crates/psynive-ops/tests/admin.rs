use crate::{Result, USAGE, admin::command, create::read_seed};
use psynive_core::{
    ApplyOutcome, BeliefId, Cancel, Link, Operation, Proposal, ProposalId, ProposedScope, Psynive,
    Stance, TurnContextInput, UtteranceInput,
};
use tempfile::{TempDir, tempdir};

fn open(dir: &TempDir) -> Psynive {
    Psynive::open(&dir.path().join("personas/aoi")).unwrap()
}

fn setup() -> TempDir {
    let dir = tempfile::Builder::new()
        .prefix("admin test ")
        .tempdir()
        .unwrap();
    let sdk = open(&dir);
    sdk.import_seed(&read_seed(crate::tests::SEED).unwrap())
        .unwrap();
    dir
}

fn learn(dir: &TempDir, statement: &str, replaces: Option<BeliefId>) -> BeliefId {
    let sdk = open(dir);
    let start = sdk.list_traces("alice").unwrap().len() as i64;
    let ids: Vec<_> = (start..start + 3)
        .map(|day| {
            sdk.record_utterance(
                &UtteranceInput {
                    partner_id: "alice".into(),
                    session_id: format!("day{day}"),
                    text: "自分で選びたい。".into(),
                    occurred_at: day * 86_400_000,
                    dedupe_key: None,
                },
                &Cancel::new(),
            )
            .unwrap()
            .trace_id
        })
        .collect();
    let links = || {
        ids.iter()
            .map(|&trace_id| Link {
                trace_id,
                stance: Stance::Support,
            })
            .collect()
    };
    let proposal = Proposal {
        id: ProposalId::new(),
        base_version: sdk.state_version().unwrap(),
        read_inputs: vec![],
        operations: vec![
            Operation::CreateBelief {
                scope: ProposedScope::Partner,
                statement: statement.into(),
                replaces,
                links: links(),
            },
            Operation::LinkValue {
                value_id: "respect_autonomy".into(),
                links: links(),
            },
        ],
        reviewed_trace_ids: ids,
    };
    let outcome = sdk.apply_proposal(&proposal).unwrap();
    let ApplyOutcome::Applied { created } = outcome else {
        panic!("{outcome:?}")
    };
    created[0]
}

fn run(dir: &TempDir, action: &str, args: &str) -> Result<String> {
    command(
        [
            action,
            "--persona",
            "aoi",
            "--home",
            dir.path().to_str().unwrap(),
        ]
        .into_iter()
        .chain(args.split_whitespace())
        .map(str::to_owned),
    )
}

fn list(dir: &TempDir) -> String {
    run(dir, "ls", "--partner alice").unwrap()
}

fn link_value(
    sdk: &Psynive,
    partner: &str,
    session_id: &str,
    text: &str,
    occurred_at: i64,
    stance: Stance,
) -> psynive_core::TraceId {
    let trace = sdk
        .record_utterance(
            &UtteranceInput {
                partner_id: partner.into(),
                session_id: session_id.into(),
                text: text.into(),
                occurred_at,
                dedupe_key: None,
            },
            &Cancel::new(),
        )
        .unwrap();
    let proposal = Proposal {
        id: ProposalId::new(),
        base_version: sdk.state_version().unwrap(),
        read_inputs: vec![],
        operations: vec![Operation::LinkValue {
            value_id: "respect_autonomy".into(),
            links: vec![Link {
                trace_id: trace.trace_id,
                stance,
            }],
        }],
        reviewed_trace_ids: vec![trace.trace_id],
    };
    assert_eq!(
        sdk.apply_proposal(&proposal).unwrap(),
        ApplyOutcome::Applied { created: vec![] }
    );
    trace.trace_id
}

fn apply(
    dir: &TempDir,
    op: &str,
    deleted: &str,
    links: usize,
    replacements: usize,
    exceptions: usize,
) {
    let version = open(dir).state_version().unwrap();
    let preview = run(dir, "preview", op).unwrap();
    let impact = format!(
        "Belief IDs to delete: {deleted}. Evidence links: {links}. Replacement links: {replacements}. Exception links: {exceptions}."
    );
    let token = preview
        .split_once("--version ")
        .unwrap()
        .1
        .split_whitespace()
        .next()
        .unwrap();
    assert!(token.starts_with(&format!("{version}@")));
    let args = format!("--version {token} {op}");
    assert_eq!(
        preview,
        format!(
            "Current version: {version}.\n{impact}\npsynive-ops admin apply --home '{}' --persona aoi {args}",
            dir.path().to_str().unwrap().replace('\'', "'\\''")
        )
    );
    #[cfg(unix)]
    let result = {
        let words = crate::tests::shell_words(preview.lines().last().unwrap());
        assert_eq!(words[0], "admin");
        command(words.into_iter().skip(1)).unwrap()
    };
    #[cfg(not(unix))]
    let result = run(dir, "apply", &args).unwrap();
    assert_eq!(
        result,
        format!("Version after applying: {}.\n{impact}", version + 1)
    );
    assert_eq!(open(dir).state_version().unwrap(), version + 1);
}

#[test]
fn lists_zero_value_shift_steps() {
    let dir = tempfile::tempdir().unwrap();
    let mut seed = read_seed(crate::tests::SEED).unwrap();
    seed.value_shift_steps = 0;
    open(&dir).import_seed(&seed).unwrap();
    assert_eq!(list(&dir).lines().next(), Some("Values (range: 0 steps)"));
}

#[test]
fn lists_values_and_beliefs_with_ids() {
    let dir = setup();
    let id = learn(&dir, "選択を任せる", None);
    let output = list(&dir);
    assert!(output.contains("ID respect_autonomy (current: high, Seed: high, units up: 1, units down: 0) 相手が自分で決めることを尊重する。"));
    assert!(output.contains("ID 1 (global, fixed Seed, established"));
    assert!(output.contains(&format!(
        "ID {} (partner alice, non-Seed, established, replaces none, exception of none) 選択を任せる",
        id.0
    )));
}

#[test]
fn lists_value_links_for_selected_partner_and_counts_other_partners() {
    let dir = setup();
    let sdk = open(&dir);
    let alice_support = link_value(
        &sdk,
        "alice",
        "alice-support",
        "Alice support evidence excerpt.",
        1_000,
        Stance::Support,
    );
    let alice_counter = link_value(
        &sdk,
        "alice",
        "alice-counter",
        "Alice counter evidence excerpt.",
        2_000,
        Stance::Counter,
    );
    link_value(
        &sdk,
        "bob",
        "bob-support",
        "Bob evidence that should stay private.",
        0,
        Stance::Support,
    );
    drop(sdk);

    let output = list(&dir);
    let support_line = format!(
        "  Trace ID {} (support, conversation ID alice-support) Alice support evidence excerpt.",
        alice_support.0
    );
    let counter_line = format!(
        "  Trace ID {} (counterevidence, conversation ID alice-counter) Alice counter evidence excerpt.",
        alice_counter.0
    );
    let support_position = output.find(&support_line).unwrap();
    let counter_position = output.find(&counter_line).unwrap();
    assert!(support_position < counter_position);
    assert!(output.contains("  Links for other partners: 1."));
    assert!(!output.contains("Bob evidence that should stay private."));
}

#[test]
fn delete_keeps_originals_and_removes_belief_from_next_context() {
    let dir = setup();
    let statement = "候補を二つに絞る";
    let id = learn(&dir, statement, None).0.to_string();
    let visible = || {
        open(&dir)
            .prepare_turn_context(
                &TurnContextInput {
                    partner_id: "alice".into(),
                    session_id: "next".into(),
                    query: "選びたい".into(),
                    belief_budget: None,
                    min_similarity: None,
                    preferred_directory: None,
                    lexical_filter: None,
                },
                None,
                &Cancel::new(),
            )
            .unwrap()
            .beliefs
            .iter()
            .any(|b| b.statement == statement)
    };
    assert!(visible());
    let traces = open(&dir).list_traces("alice").unwrap();
    apply(&dir, &format!("delete-belief {id}"), &id, 3, 0, 0);
    assert!(!list(&dir).contains(statement));
    assert!(!visible());
    let sdk = open(&dir);
    assert_eq!(sdk.list_traces("alice").unwrap(), traces);
    for t in traces {
        assert_eq!(
            sdk.memory_context("alice", t.input_id, 0, 0, &Cancel::new())
                .unwrap()[0]
                .text,
            "自分で選びたい。"
        );
    }
}

#[test]
fn removes_replacement_from_newer_belief() {
    let dir = setup();
    let old = learn(&dir, "候補を二つに絞る", None);
    let new = learn(&dir, "候補をすべて示す", Some(old));
    assert!(list(&dir).contains(&format!(
        "replaces ID {}, exception of none) 候補をすべて示す",
        old.0
    )));
    apply(
        &dir,
        &format!("remove-replacement {}", new.0),
        "none",
        0,
        1,
        0,
    );
    assert!(list(&dir).contains("replaces none, exception of none) 候補をすべて示す"));
}

#[test]
fn resets_value_to_seed_level() {
    let dir = setup();
    learn(&dir, "候補を示す", None);
    learn(&dir, "本人の判断を待つ", None);
    assert!(list(&dir).contains("ID respect_autonomy (current: very high, Seed: high"));
    apply(&dir, "reset-value respect_autonomy", "none", 6, 0, 0);
    assert!(list(&dir).contains("ID respect_autonomy (current: high, Seed: high, units up: 0"));
}

#[test]
fn rejects_stale_apply_without_changes() {
    let dir = setup();
    let op = format!("delete-belief {}", learn(&dir, "候補を示す", None).0);
    let preview = run(&dir, "preview", &op).unwrap();
    let (_, args) = preview.split_once("--version ").unwrap();
    learn(&dir, "本人の判断を待つ", None);
    let before = (list(&dir), open(&dir).state_version().unwrap());
    assert!(
        run(&dir, "apply", &format!("--version {args}"))
            .unwrap_err()
            .to_string()
            .contains("Version mismatch")
    );
    assert_eq!((list(&dir), open(&dir).state_version().unwrap()), before);
}

#[test]
fn reports_rejections_without_changes() {
    let dir = setup();
    let id = learn(&dir, "候補を示す", None);
    let before = list(&dir);
    let version = open(&dir).state_version().unwrap();
    let token = open(&dir)
        .preview_admin_change_checked(&psynive_core::AdminChange::DeleteBelief { belief_id: id })
        .unwrap()
        .1;
    for (op, reason) in [
        ("delete-belief 1", "Seed belief"),
        ("delete-belief 999", "Belief not found"),
        (
            &format!("remove-replacement {}", id.0),
            "No replacement link",
        ),
        (
            &format!("remove-exception {}", id.0),
            "No exception link to remove.",
        ),
        ("reset-value missing", "Value not found"),
        ("reset-value honesty", "No evidence"),
    ] {
        for result in [
            run(&dir, "preview", op),
            run(&dir, "apply", &format!("--version {token} {op}")),
        ] {
            assert!(result.unwrap_err().to_string().contains(reason));
        }
    }
    assert_eq!(list(&dir), before);
    assert_eq!(open(&dir).state_version().unwrap(), version);
}

#[test]
fn folder_without_persona_is_reported_without_creating_one() {
    let root = tempdir().unwrap();
    let missing = root.path().join("personas/typo");
    let empty = root.path().join("personas/empty");
    std::fs::create_dir_all(&empty).unwrap();
    for dir in [&missing, &empty] {
        let path = root.path().to_str().unwrap();
        let id = dir.file_name().unwrap().to_str().unwrap();
        for args in [
            ["ls", "--home", path, "--persona", id, "--partner", "alice"],
            [
                "preview",
                "--home",
                path,
                "--persona",
                id,
                "delete-belief",
                "1",
            ],
        ] {
            let err = command(args.into_iter().map(str::to_owned))
                .unwrap_err()
                .to_string();
            assert!(
                err.contains(if dir == &empty {
                    "no seed"
                } else {
                    "psynive-ops ls"
                }),
                "{err}"
            );
        }
    }
    assert!(!missing.exists());
    assert_eq!(std::fs::read_dir(&empty).unwrap().count(), 0);
}

#[test]
fn invalid_arguments_return_usage() {
    let dir = setup();
    assert_eq!(
        run(&dir, "ls", "--partner A").unwrap_err().to_string(),
        USAGE
    );
    assert_eq!(
        run(&dir, "list", "--partner alice")
            .unwrap_err()
            .to_string(),
        USAGE
    );
    for args in [
        "",
        "ls --partner alice",
        "ls --persona x",
        "ls --persona --partner alice",
        "preview --persona x delete-belief bad",
        "preview --persona x remove-replacement 0",
        "preview --persona x remove-support 1",
        "preview --persona x remove-support 1 0",
        "preview --persona x remove-support bad 2",
        "preview --persona x remove-counter 1",
        "preview --persona x remove-counter 1 0",
        "preview --persona x remove-counter bad 2",
        "preview --persona x remove-value-evidence respect_autonomy",
        "preview --persona x remove-value-evidence respect_autonomy 0",
        "preview --persona x remove-value-evidence respect_autonomy bad",
        "preview --persona x reset-value",
        "preview --persona x --version 1 delete-belief 1",
        "apply --persona x delete-belief 1",
        "apply --persona x --version 1@00000000-0000-0000-0000-000000000000 unknown 1",
        "preview --persona x delete-belief 1 extra",
        "history --persona x",
    ] {
        assert_eq!(
            command(args.split_whitespace().map(str::to_owned))
                .unwrap_err()
                .to_string(),
            USAGE,
            "{args}"
        );
    }
}

#[test]
fn list_scopes_trace_details_and_remove_support_uses_both_ids() {
    let dir = setup();
    let sdk = open(&dir);
    let record = |partner: &str, session: &str, text: &str, occurred_at| {
        sdk.record_utterance(
            &UtteranceInput {
                partner_id: partner.into(),
                session_id: session.into(),
                text: text.into(),
                occurred_at,
                dedupe_key: None,
            },
            &Cancel::new(),
        )
        .unwrap()
        .trace_id
    };
    let origin = record("bob", "private", "別の相手の発言", 0);
    let support = record("alice", "later", "選べてよかった。", 2);
    let counter = record("alice", "earlier", "迷った。", 1);
    let propose = |reviewed_trace_ids, operation| {
        let outcome = sdk
            .apply_proposal(&Proposal {
                id: ProposalId::new(),
                base_version: sdk.state_version().unwrap(),
                reviewed_trace_ids,
                read_inputs: vec![],
                operations: vec![operation],
            })
            .unwrap();
        let ApplyOutcome::Applied { created } = outcome else {
            panic!("{outcome:?}")
        };
        created
    };
    let belief_id = propose(
        vec![origin],
        Operation::CreateBelief {
            scope: ProposedScope::Global,
            statement: "選択を任せる".into(),
            replaces: None,
            links: vec![Link {
                trace_id: origin,
                stance: Stance::Support,
            }],
        },
    )[0];
    propose(
        vec![counter, support],
        Operation::LinkBelief {
            belief_id,
            links: vec![
                Link {
                    trace_id: support,
                    stance: Stance::Support,
                },
                Link {
                    trace_id: counter,
                    stance: Stance::Counter,
                },
            ],
        },
    );
    drop(sdk);
    let output = list(&dir);
    let first = format!(
        "Trace ID {} (counterevidence, non-original, conversation ID earlier) 迷った。",
        counter.0
    );
    let second = format!(
        "Trace ID {} (support, non-original, conversation ID later) 選べてよかった。",
        support.0
    );
    assert!(output.find(&first).unwrap() < output.find(&second).unwrap());
    assert!(output.contains("Links for other partners: 1."));
    assert!(!output.contains("private"));
    assert!(!output.contains("別の相手の発言"));
    assert!(!output.contains(&format!("Trace ID {} (", origin.0)));
    assert!(
        run(&dir, "ls", "--partner bob")
            .unwrap()
            .contains("support, original, conversation ID private")
    );
    apply(
        &dir,
        &format!("remove-support {} {}", belief_id.0, support.0),
        "none",
        1,
        0,
        0,
    );
    let after = list(&dir);
    assert!(after.contains(&first));
    assert!(!after.contains(&second));
}

#[test]
fn lists_and_removes_exception() {
    let dir = setup();
    let sdk = open(&dir);
    let create = |start: i64, statement: &str, counter: Option<BeliefId>| {
        let ids: Vec<_> = (start..start + 6)
            .map(|day| {
                sdk.record_utterance(
                    &UtteranceInput {
                        partner_id: "alice".into(),
                        session_id: format!("day{day}"),
                        text: statement.into(),
                        occurred_at: day * 86_400_000,
                        dedupe_key: None,
                    },
                    &Cancel::new(),
                )
                .unwrap()
                .trace_id
            })
            .collect();
        let links = |stance| {
            ids.iter()
                .map(|&trace_id| Link { trace_id, stance })
                .collect()
        };
        let mut operations = vec![Operation::CreateBelief {
            scope: ProposedScope::Global,
            statement: statement.into(),
            replaces: None,
            links: links(Stance::Support),
        }];
        if let Some(belief_id) = counter {
            operations.push(Operation::LinkBelief {
                belief_id,
                links: links(Stance::Counter),
            });
        }
        let outcome = sdk
            .apply_proposal(&Proposal {
                id: ProposalId::new(),
                base_version: sdk.state_version().unwrap(),
                read_inputs: vec![],
                operations,
                reviewed_trace_ids: ids,
            })
            .unwrap();
        let ApplyOutcome::Applied { created } = outcome else {
            panic!("{outcome:?}")
        };
        created[0]
    };
    let rule = create(0, "Offer choices first.", None);
    let exception = create(6, "Ask first when rushed.", Some(rule));
    let material = sdk.prepare_consolidation(&Cancel::new()).unwrap().unwrap();
    assert_eq!(
        sdk.apply_consolidation_reply(
            &material,
            r#"{"narrower_conditions":true,"different_outcome":true}"#
        )
        .unwrap(),
        psynive_core::ConsolidationResult::Recognized { rule, exception }
    );
    drop(sdk);
    assert!(list(&dir).contains(&format!(
        "exception of ID {}) Ask first when rushed.",
        rule.0
    )));
    apply(
        &dir,
        &format!("remove-exception {}", exception.0),
        "none",
        0,
        0,
        1,
    );
    assert!(list(&dir).contains("exception of none) Ask first when rushed."));
}

#[test]
fn removes_counter_and_value_evidence_and_reports_rejections() {
    let dir = setup();
    let sdk = open(&dir);
    let support = sdk
        .record_utterance(
            &UtteranceInput {
                partner_id: "alice".into(),
                session_id: "s1".into(),
                text: "良い".into(),
                occurred_at: 1_000,
                dedupe_key: None,
            },
            &Cancel::new(),
        )
        .unwrap()
        .trace_id;
    let origin_counter = sdk
        .record_utterance(
            &UtteranceInput {
                partner_id: "alice".into(),
                session_id: "s2".into(),
                text: "元の反証".into(),
                occurred_at: 2_000,
                dedupe_key: None,
            },
            &Cancel::new(),
        )
        .unwrap()
        .trace_id;
    let later_counter = sdk
        .record_utterance(
            &UtteranceInput {
                partner_id: "alice".into(),
                session_id: "s3".into(),
                text: "後の反証".into(),
                occurred_at: 3_000,
                dedupe_key: None,
            },
            &Cancel::new(),
        )
        .unwrap()
        .trace_id;
    let value_trace = link_value(&sdk, "alice", "s4", "価値観の証拠", 4_000, Stance::Counter);
    let ApplyOutcome::Applied { created } = sdk
        .apply_proposal(&Proposal {
            id: ProposalId::new(),
            base_version: sdk.state_version().unwrap(),
            reviewed_trace_ids: vec![support, origin_counter],
            read_inputs: vec![],
            operations: vec![Operation::CreateBelief {
                scope: ProposedScope::Partner,
                statement: "試す".into(),
                replaces: None,
                links: vec![
                    Link {
                        trace_id: support,
                        stance: Stance::Support,
                    },
                    Link {
                        trace_id: origin_counter,
                        stance: Stance::Counter,
                    },
                ],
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
            reviewed_trace_ids: vec![later_counter],
            read_inputs: vec![],
            operations: vec![Operation::LinkBelief {
                belief_id,
                links: vec![Link {
                    trace_id: later_counter,
                    stance: Stance::Counter,
                }],
            }],
        })
        .unwrap(),
        ApplyOutcome::Applied { created: vec![] }
    );
    drop(sdk);

    let counter_line = format!(
        "Trace ID {} (counterevidence, non-original, conversation ID s3) 後の反証",
        later_counter.0
    );
    let value_line = format!(
        "Trace ID {} (counterevidence, conversation ID s4) 価値観の証拠",
        value_trace.0
    );
    let before = list(&dir);
    assert!(before.contains(&counter_line));
    assert!(before.contains(&value_line));

    for (op, expected) in [
        (
            format!("remove-counter {} {}", belief_id.0, support.0),
            "No counterevidence link between the specified belief and trace.",
        ),
        (
            format!("remove-counter {} {}", belief_id.0, origin_counter.0),
            "Cannot remove the original counterevidence.",
        ),
        (
            format!("remove-value-evidence missing {}", value_trace.0),
            "Value not found.",
        ),
        (
            format!("remove-value-evidence respect_autonomy {}", support.0),
            "No evidence link between the specified value and trace.",
        ),
    ] {
        assert_eq!(run(&dir, "preview", &op).unwrap_err().to_string(), expected);
    }

    apply(
        &dir,
        &format!("remove-counter {} {}", belief_id.0, later_counter.0),
        "none",
        1,
        0,
        0,
    );
    apply(
        &dir,
        &format!("remove-value-evidence respect_autonomy {}", value_trace.0),
        "none",
        1,
        0,
        0,
    );
    let after = list(&dir);
    assert!(!after.contains(&counter_line));
    assert!(!after.contains(&value_line));
}

#[test]
fn handles_value_id_starting_with_double_dash() {
    let dir = tempfile::Builder::new()
        .prefix("admin test ")
        .tempdir()
        .unwrap();
    let mut seed = read_seed(crate::tests::SEED).unwrap();
    seed.values
        .iter_mut()
        .find(|v| v.id == "respect_autonomy")
        .unwrap()
        .id = "--quality".into();
    let sdk = open(&dir);
    sdk.import_seed(&seed).unwrap();
    let record = |session_id: &str, occurred_at| {
        sdk.record_utterance(
            &UtteranceInput {
                partner_id: "alice".into(),
                session_id: session_id.into(),
                text: "良い".into(),
                occurred_at,
                dedupe_key: None,
            },
            &Cancel::new(),
        )
        .unwrap()
        .trace_id
    };
    let first = record("s1", 1_000);
    let second = record("s2", 2_000);
    assert_eq!(
        sdk.apply_proposal(&Proposal {
            id: ProposalId::new(),
            base_version: sdk.state_version().unwrap(),
            reviewed_trace_ids: vec![first, second],
            read_inputs: vec![],
            operations: vec![Operation::LinkValue {
                value_id: "--quality".into(),
                links: vec![
                    Link {
                        trace_id: first,
                        stance: Stance::Support,
                    },
                    Link {
                        trace_id: second,
                        stance: Stance::Counter,
                    },
                ],
            }],
        })
        .unwrap(),
        ApplyOutcome::Applied { created: vec![] }
    );
    drop(sdk);
    apply(
        &dir,
        &format!("remove-value-evidence --quality {}", first.0),
        "none",
        1,
        0,
        0,
    );
    apply(&dir, "reset-value --quality", "none", 1, 0, 0);
}

#[test]
fn list_escapes_statements_and_evidence_on_one_line() {
    let dir = tempdir().unwrap();
    let mut seed = read_seed(crate::tests::SEED).unwrap();
    let controls = "\x1b\n\u{2028}\u{2029}";
    seed.values[0].statement = format!("value{controls}end");
    // Core rejects CR/LF in beliefs, but allows the other separators.
    seed.beliefs[0] = "belief\x1b\u{2028}\u{2029}end".into();
    let sdk = open(&dir);
    sdk.import_seed(&seed).unwrap();
    link_value(
        &sdk,
        "--alice",
        "s",
        &format!("trace{controls}end"),
        1,
        Stance::Support,
    );
    drop(sdk);
    let output = run(&dir, "ls", "--partner=--alice").unwrap();
    assert!(
        output.contains(r"belief\u{1b}\u{2028}\u{2029}end"),
        "{output}"
    );
    for label in ["value", "trace"] {
        assert!(
            output.contains(&format!(r"{label}\u{{1b}}\n\u{{2028}}\u{{2029}}end")),
            "{output}"
        );
    }
}

#[test]
fn belief_line_escapes_newlines_even_in_preexisting_data() {
    let dir = setup();
    let mut belief = open(&dir).list_beliefs("alice").unwrap().remove(0);
    belief.statement = "belief\x1b\n\u{2028}\u{2029}end".into();
    let line = crate::admin::belief_line(&belief, None);
    assert!(
        line.ends_with(r"belief\u{1b}\n\u{2028}\u{2029}end"),
        "{line}"
    );
}
