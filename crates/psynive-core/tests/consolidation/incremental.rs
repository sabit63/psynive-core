use super::*;
use std::collections::HashMap;

#[derive(Clone, Copy)]
enum Schedule {
    I,
    E,
}
use Schedule::*;

#[derive(Clone, Copy)]
enum Conversation {
    Support(&'static str),
    Failure(&'static str),
    CounterOnly,
}
use self::Conversation::*;

const FIVE: &str = "候補を先に見たい";
const A: &str = "急ぎの旅行";
const B: &str = "急ぎの買い物";
const C: &str = "急ぎの修理";
const CONDITIONAL: &str = "急ぐときは先に条件を聞く。";
const AB: &[&str] = &[A, B];
const BUNDLE: [Conversation; 6] = [
    Failure(A),
    Failure(B),
    Failure(A),
    Support(B),
    Support(A),
    Support(B),
];

#[derive(Clone, Copy, Debug, PartialEq)]
enum Answer {
    Merge,
    Exception,
    Recognize,
    DeclineRecognition,
    DeclineMerge,
    DeclineException,
}
use Answer::*;

type Observation = Option<(BeliefStatus, bool, bool)>;
type Row = [Observation; 4]; // R, X, R2, second exception
const ON: Observation = Some((Active, true, true));
const OFF: Observation = Some((Hypothesis, false, false));
const EMPTY: Row = [None; 4];
const R: Row = [ON, None, None, None];
const DOWN: Row = [OFF, None, None, None];
const RX: Row = [ON, ON, None, None];
const X: Row = [OFF, ON, None, None];
const BOTH: Row = [ON, None, ON, None];
const R2: Row = [OFF, None, ON, None];
const TWO_EXCEPTIONS: Row = [ON, ON, None, ON];

fn respond(
    sdk: &Psynive,
    material: ConsolidationMaterial,
    answer: Answer,
    cases: &[&str],
    ids: &HashMap<&str, BeliefId>,
    rules: &mut [Option<BeliefId>; 4],
) {
    let input = &material.request().input;
    let exception = input.contains("## cases");

    assert_eq!(exception, matches!(answer, Exception | DeclineException));
    let sources: Vec<_> = cases.iter().map(|case| ids[case]).collect();
    if exception {
        assert_eq!(section(input, "rule"), blocks(&[RULE]));
        assert_eq!(section(input, "cases"), blocks(cases));
        assert_eq!(input.contains("## rules"), rules[1].is_some());
        if rules[1].is_some() {
            assert_eq!(section(input, "rules"), blocks(&[CONDITIONAL]));
        }
        assert_eq!(section(input, "seeds"), blocks(&["Be kind."]));
    } else if matches!(answer, Recognize | DeclineRecognition) {
        assert_eq!(
            input,
            &format!(
                "# Input data\n\n## rule\n\n```text\n{RULE}\n```\n\n## existing\n\n```text\n{CONDITIONAL}\n```\n"
            )
        );
    } else {
        assert_eq!(
            material
                .candidates()
                .iter()
                .map(|c| c.0)
                .collect::<Vec<_>>(),
            sources
        );
    }

    let (slot, reply) = match answer {
        Merge if cases == [FIVE] => (0, reply(sdk, &sources)),
        Merge => (
            2,
            json!({"create":[{"statement":CONDITIONAL,"sources":super::sources(sdk,&sources)}]})
                .to_string(),
        ),
        Exception if cases == [C] => (
            3,
            json!({"statement":"急ぎの修理では先に条件を聞く。"}).to_string(),
        ),
        Exception => (1, json!({"statement":CONDITIONAL}).to_string()),
        Recognize | DeclineRecognition => {
            let yes = answer == Recognize;
            let reply = json!({"narrower_conditions": yes,"different_outcome": yes}).to_string();
            let expected = if yes {
                ConsolidationResult::Recognized {
                    rule: rules[0].unwrap(),
                    exception: rules[2].unwrap(),
                }
            } else {
                NoProposal
            };
            assert_eq!(step(sdk, &Fake::new(&[&reply])), Some(expected));
            return;
        }
        DeclineMerge | DeclineException => {
            assert_eq!(
                step(
                    sdk,
                    &Fake::new(&[if exception { exception::DECLINE } else { NONE }])
                ),
                Some(NoProposal)
            );
            return;
        }
    };
    let result = step(sdk, &Fake::new(&[&reply])).unwrap();
    let Applied { created } = result else {
        panic!("{result:?}")
    };
    let [id] = created[..] else {
        panic!("expected one rule")
    };
    let events = sdk.list_consolidation_events().unwrap();
    let change = &events.last().unwrap().changes[0];
    assert_eq!(change.sources, sources);
    assert_eq!(change.exception_of, if exception { rules[0] } else { None });
    assert!(rules[slot].replace(id).is_none());
}

#[track_caller]
fn replay(
    schedule: Schedule,
    conversations: &[Conversation],
    script: &[(usize, Answer, &[&str])],
    expected: &[Row],
) {
    let (_dir, sdk) = setup();
    let mut ids = HashMap::new();
    let mut rules = [None; 4];
    if !matches!(conversations[0], Support(FIVE)) {
        let (original, rule) = exception::broad(&sdk);
        ids.insert(FIVE, original);
        rules[0] = Some(rule);
        assert!(visible(&sdk, "visitor", rule));
    }
    let mut answers = script.iter();
    let mut rows = Vec::new();
    for (i, &conversation) in conversations.iter().enumerate() {
        let n = i + 1;
        let text = match conversation {
            Support(case) => case.to_owned(),
            Failure(case) => format!("{case}では候補を先に出されて困った"),
            CounterOnly => "候補を先に出されて困った".into(),
        };
        let trace = sdk
            .record_utterance(
                &UtteranceInput {
                    session_id: format!("replay-{n}"),
                    occurred_at: (n as i64 + 6) * 86_400_000,
                    text,
                    dedupe_key: None,
                    ..utterance("alice")
                },
                &Cancel::new(),
            )
            .unwrap()
            .trace_id;
        let mut ops = Vec::new();
        if !matches!(conversation, Support(_)) {
            ops.push(link(ids[FIVE], &[trace], Stance::Counter));
        }
        if let Support(case) | Failure(case) = conversation {
            ops.push(match ids.get(case) {
                Some(&id) => link(id, &[trace], Stance::Support),
                None => create(ProposedScope::Partner, case, &[trace]),
            });
            if let [id] = apply(&sdk, &[trace], ops)[..] {
                ids.insert(case, id);
            }
        } else {
            apply(&sdk, &[trace], ops);
        }

        if matches!(schedule, I) || n == conversations.len() {
            while let Some(material) = sdk.prepare_consolidation(&Cancel::new()).unwrap() {
                let &(at, answer, cases) = answers.next().expect("unexpected material");
                assert_eq!(at, n);
                respond(&sdk, material, answer, cases, &ids, &mut rules);
            }
        }
        rows.push(rules.map(|rule| {
            rule.map(|id| {
                (
                    status(&sdk, "alice", id),
                    visible(&sdk, "alice", id),
                    visible(&sdk, "visitor", id),
                )
            })
        }));
    }
    assert_eq!(answers.next(), None);
    assert_eq!(rows, expected);
}

#[test]
fn early_merge_explains_the_counters_only_after_recognition() {
    let history = [
        [Support(A), Support(B)].repeat(3),
        vec![Failure(A), Failure(B), Failure(A)],
    ]
    .concat();
    let restored = [R, R, R, R, R, R, R, R, RX];
    replay(
        I,
        &history,
        &[(6, Merge, AB), (9, Recognize, &[])],
        &[R, R, R, R, R, BOTH, BOTH, BOTH, BOTH],
    );
    replay(
        I,
        &history,
        &[(6, Merge, AB), (9, DeclineRecognition, &[])],
        &[R, R, R, R, R, BOTH, BOTH, BOTH, R2],
    );
    replay(E, &history, &[(9, Exception, AB)], &restored);
    replay(
        I,
        &history,
        &[(6, DeclineMerge, AB), (9, Exception, AB)],
        &restored,
    );
    replay(
        E,
        &history[..8],
        &[(8, Merge, AB)],
        &[R, R, R, R, R, R, R, BOTH],
    );
}

#[test]
fn declining_an_exception_leaves_a_merge_but_more_evidence_does_not_reopen_the_cases() {
    let history = [BUNDLE.to_vec(), [Failure(A), Failure(B)].repeat(3)].concat();
    for (schedule, at) in [(I, 6), (E, 12)] {
        let mut script = vec![(at, DeclineException, AB), (at, DeclineMerge, AB)];
        if matches!(schedule, I) {
            script.extend([(11, DeclineMerge, AB), (12, DeclineMerge, AB)]);
        }
        let mut rows = [DOWN; 12];
        rows[..2].fill(R);
        replay(schedule, &history, &script, &rows);
        for (answer, row) in [(Recognize, BOTH), (DeclineRecognition, R2)] {
            rows[at - 1..].fill(row);
            replay(
                schedule,
                &history,
                &[
                    (at, DeclineException, AB),
                    (at, Merge, AB),
                    (at, answer, &[]),
                ],
                &rows,
            );
        }
    }
}

#[test]
fn continued_failures_supporting_the_exception_leave_the_rule_active() {
    let history = [&BUNDLE[..], &[Failure(A); 3]].concat();
    replay(
        I,
        &history,
        &[(6, Exception, AB)],
        &[R, R, DOWN, DOWN, DOWN, RX, RX, RX, RX],
    );
    replay(
        E,
        &history,
        &[(9, Exception, AB)],
        &[R, R, DOWN, DOWN, DOWN, DOWN, DOWN, DOWN, RX],
    );
}

#[test]
fn unexplained_failures_demote_the_rule_even_with_an_active_exception() {
    let history = [&BUNDLE[..], &[CounterOnly; 3]].concat();
    replay(
        I,
        &history,
        &[(6, Exception, AB)],
        &[R, R, DOWN, DOWN, DOWN, RX, RX, RX, X],
    );
    replay(
        E,
        &history,
        &[(9, Exception, AB)],
        &[R, R, DOWN, DOWN, DOWN, DOWN, DOWN, DOWN, X],
    );
}

#[test]
fn a_one_unit_case_needs_the_original_bundle_to_be_explained() {
    let history = [&BUNDLE[..], &[Failure(C); 6]].concat();
    let early = [(6, Exception, AB), (12, Exception, &[C][..])];
    let rows = [R, R, DOWN, DOWN, DOWN, RX, RX, RX, X, X, X, TWO_EXCEPTIONS];
    replay(I, &history[..9], &early[..1], &rows[..9]);
    replay(I, &history, &early, &rows);
    for end in [9, 12] {
        let mut late = [DOWN; 12];
        late[..2].fill(R);
        late[end - 1] = RX;
        replay(
            E,
            &history[..end],
            &[(end, Exception, &[A, B, C])],
            &late[..end],
        );
    }
}

#[test]
fn returning_support_revives_the_early_rule_or_allows_a_late_merge() {
    let history = [&[Support(FIVE); 6][..], &[CounterOnly; 3], &[Support(FIVE)]].concat();
    let early = [(6, Merge, &[FIVE][..])];
    let rows = [EMPTY, EMPTY, EMPTY, EMPTY, EMPTY, R, R, R, DOWN, R];
    replay(I, &history[..9], &early, &rows[..9]);
    replay(E, &history[..9], &[], &[EMPTY; 9]);
    replay(I, &history, &early, &rows);
    let mut late = [EMPTY; 10];
    late[9] = R;
    replay(E, &history, &[(10, Merge, &[FIVE])], &late);
}
