use super::*;
use crate::tests::context::context;
use std::collections::HashMap;

#[derive(Debug, PartialEq)]
struct Counts {
    removable: usize,
    retained: usize,
    hypotheses: usize,
    established: usize,
    value_links: usize,
    reply_beliefs: usize,
}

#[derive(Clone, Copy)]
enum Observation {
    New(&'static str),
    Support,
    ValueEvidence,
}

use Observation::*;

const TEA: &str = "I like tea.";

impl Observation {
    fn text(self) -> &'static str {
        match self {
            New(text) => text,
            Support => TEA,
            ValueEvidence => "Please check the quality before sharing.",
        }
    }

    fn proposal(self, message: &str) -> String {
        let mut output: Value = serde_json::from_str(EMPTY).unwrap();
        match self {
            New(statement) => {
                let mut belief = create(message);
                belief["statement"] = json!(statement);
                output["beliefs"] = json!([belief]);
            }
            Support => {
                output["links"] = json!([{"belief":"b1","message":message,"stance":"support"}])
            }
            ValueEvidence => {
                output["values"] = json!([{"value":"v1","message":message,"stance":"support"}])
            }
        }
        output.to_string()
    }
}

fn measure(schedule: &[(i64, Observation)]) -> Counts {
    let dir = tempdir().unwrap();
    let sdk = Psynive::open(dir.path()).unwrap();
    // No seed beliefs, so the reply count includes only learned beliefs.
    sdk.import_seed(&Seed {
        beliefs: vec![],
        values: vec![SeedValue {
            id: "quality".into(),
            statement: "Check quality before sharing.".into(),
            priority: 0.5,
            rigidity: Rigidity::CoreValue,
        }],
        ..seed()
    })
    .unwrap();
    let cancel = Cancel::new();
    let mut replies = HashMap::new();
    for day in 1..=10 {
        let session = format!("session-{day}");
        let observation = schedule.iter().find(|(d, _)| *d == day).map(|&(_, o)| o);
        for turn in 1..=20 {
            let at = day * 86_500_000 + turn * 1000;
            let text = observation
                .filter(|_| turn == 10)
                .map_or("Run the tests.", Observation::text);
            let input = sdk
                .record_utterance(
                    &UtteranceInput {
                        partner_id: "alice".into(),
                        session_id: session.clone(),
                        text: text.into(),
                        occurred_at: at,
                        dedupe_key: None,
                    },
                    &cancel,
                )
                .unwrap()
                .input_id;
            let reply = sdk
                .record_turn(
                    &TurnInput {
                        partner_id: "alice".into(),
                        session_id: session.clone(),
                        text: "OK.".into(),
                        occurred_at: at + 1,
                        dedupe_key: None,
                    },
                    &cancel,
                )
                .unwrap();
            replies.insert(input, reply);
        }
        // Earlier messages get handles first. Only turn ten is cited.
        let message = if day == 1 { "m10" } else { "m30" };
        let output = observation.map_or_else(|| EMPTY.to_owned(), |o| o.proposal(message));
        let run = Fake::new(&[&output]).run(&sdk);
        assert_eq!(run.targets.len(), 20);
        match (observation, run.result) {
            (None, ReflectionResult::NoProposal) | (Some(_), ReflectionResult::Applied { .. }) => {}
            (_, result) => panic!("unexpected reflection in session {day}: {result:?}"),
        }
    }

    let traces = sdk.list_traces("alice").unwrap();
    assert_eq!(traces.len(), 200);
    let mut removable = 0;
    for trace in &traces {
        assert!(trace.reviewed_at.is_some());
        let pair = [trace.input_id, replies[&trace.input_id]];
        let preview = sdk.forget_preview("alice", &pair, &cancel).unwrap();
        assert_eq!(preview.traces, [trace.trace_id]);
        if preview.beliefs.is_empty() && preview.links == 0 {
            removable += 1;
        }
    }
    let beliefs = sdk.list_beliefs("alice").unwrap();
    let count = |status| beliefs.iter().filter(|b| b.status == status).count();
    Counts {
        removable,
        retained: traces.len() - removable,
        hypotheses: count(BeliefStatus::Hypothesis),
        established: count(BeliefStatus::Active),
        value_links: sdk.list_value_traces("quality").unwrap().unwrap().len(),
        reply_beliefs: context(&sdk, "alice", TEA).beliefs.len(),
    }
}

#[test]
fn empty_reflections() {
    assert_eq!(
        measure(&[]),
        Counts {
            removable: 200,
            retained: 0,
            hypotheses: 0,
            established: 0,
            value_links: 0,
            reply_beliefs: 0
        }
    );
}

#[test]
fn one_observation_among_routine_instructions() {
    assert_eq!(
        measure(&[(10, New(TEA))]),
        Counts {
            removable: 160,
            retained: 40,
            hypotheses: 1,
            established: 0,
            value_links: 0,
            reply_beliefs: 0
        }
    );
}

#[test]
fn unrelated_hypotheses_every_other_session() {
    let schedule = [
        (2, New(TEA)),
        (4, New("I play piano.")),
        (6, New("I keep cats.")),
        (8, New("I cycle to work.")),
        (10, New("I speak French.")),
    ];
    assert_eq!(
        measure(&schedule),
        Counts {
            removable: 0,
            retained: 200,
            hypotheses: 5,
            established: 0,
            value_links: 0,
            reply_beliefs: 0
        }
    );
}

#[test]
fn minimum_support_in_consecutive_sessions() {
    assert_eq!(
        measure(&[(1, New(TEA)), (2, Support), (3, Support)]),
        Counts {
            removable: 140,
            retained: 60,
            hypotheses: 0,
            established: 1,
            value_links: 0,
            reply_beliefs: 1
        }
    );
}

#[test]
fn minimum_support_in_separated_sessions() {
    assert_eq!(
        measure(&[(2, New(TEA)), (6, Support), (10, Support)]),
        Counts {
            removable: 80,
            retained: 120,
            hypotheses: 0,
            established: 1,
            value_links: 0,
            reply_beliefs: 1
        }
    );
}

#[test]
fn one_value_link() {
    assert_eq!(
        measure(&[(10, ValueEvidence)]),
        Counts {
            removable: 160,
            retained: 40,
            hypotheses: 0,
            established: 0,
            value_links: 1,
            reply_beliefs: 0
        }
    );
}
