use super::*;

const BROAD: &str = "人に見せるもので迷うとき、慣れた案を勧めると好評なことがある";
const NARROW: &str = "期限が近くやり直せない発表で迷うとき、慣れた案を勧めると好評なことがある";
const GOOD: &str = "勧めてもらった慣れた案で発表したら好評だったよ";
const BAD: &str = "勧めてもらった慣れた案で発表したけど不評だったよ";

fn outcomes<const N: usize>(sdk: &Psynive, partner: &str, text: &str) -> [TraceId; N] {
    let start = sdk.list_traces(partner).unwrap().len();
    std::array::from_fn(|i| {
        sdk.record_utterance(
            &UtteranceInput {
                partner_id: partner.into(),
                session_id: format!("presentation{}", start + i),
                occurred_at: (start + i) as i64 * 86_400_000,
                text: text.into(),
                dedupe_key: None,
            },
            &Cancel::new(),
        )
        .unwrap()
        .trace_id
    })
}

fn familiar_plan(sdk: &Psynive, partner: &str) -> BeliefId {
    let ids = outcomes::<6>(sdk, partner, GOOD);
    let statement = format!("{partner} が人に見せるもので迷ったとき、慣れた案を勧めて好評だった");
    apply(
        sdk,
        &ids,
        vec![create(ProposedScope::Partner, &statement, &ids)],
    )[0]
}

fn generalize(sdk: &Psynive, source: BeliefId, statement: &str) -> BeliefId {
    let reply = json!({"create":[{"statement":statement,"sources":sources(sdk,&[source])}]});
    let result = step(sdk, &Fake::new(&[&reply.to_string()]));
    let Some(Applied { created }) = result else {
        panic!("expected a new rule, got {result:?}")
    };
    let [rule] = created[..] else {
        panic!("expected one rule")
    };
    assert_eq!(sdk.belief_sources(rule).unwrap(), [source]);
    assert_eq!(status(sdk, "carol", rule), Active);
    rule
}

fn initial_rule(sdk: &Psynive) -> (BeliefId, BeliefId) {
    let a = familiar_plan(sdk, "alice");
    let rule = generalize(sdk, a, BROAD);
    assert!(visible(sdk, "carol", rule));
    (a, rule)
}

fn lose_backing(sdk: &Psynive, a: BeliefId, rule: BeliefId) {
    let counters = outcomes::<3>(sdk, "alice", BAD);
    apply(sdk, &counters, vec![link(a, &counters, Stance::Counter)]);
    assert_eq!(status(sdk, "alice", a), Contested);
    assert_eq!(status(sdk, "carol", rule), Hypothesis);
}

fn check_material(sdk: &Psynive, candidate: BeliefId) {
    let material = sdk.prepare_consolidation(&Cancel::new()).unwrap().unwrap();
    let input = &material.request().input;
    assert_eq!(material.candidates(), [(candidate, 2)]);
    assert_eq!(section(input, "rules"), blocks(&[BROAD]));
}

#[test]
fn counters_on_the_only_source_hide_the_rule_from_turns_and_reflection_but_not_consolidation() {
    let (_dir, sdk) = setup();
    let (a, rule) = initial_rule(&sdk);
    lose_backing(&sdk, a, rule);
    for partner in ["alice", "carol"] {
        assert!(!visible(&sdk, partner, rule));
        assert!(context(&sdk, partner, "").withheld.is_empty());
    }
    assert!(sdk.prepare_consolidation(&Cancel::new()).unwrap().is_none());
    assert_eq!(reflect(&sdk, rule), None);

    // Supply unrelated backing just to expose the merged list.
    let other = source(&sdk, "dan");
    add(&sdk, "dan", other, Stance::Support);
    check_material(&sdk, other);
}

#[test]
fn bob_can_back_a_duplicate_but_cannot_extend_the_original_or_link_to_it_in_reflection() {
    for extend in [false, true] {
        let (_dir, sdk) = setup();
        let (a, rule) = initial_rule(&sdk);
        lose_backing(&sdk, a, rule);
        let b = familiar_plan(&sdk, "bob");
        assert_eq!(status(&sdk, "bob", b), Active);
        check_material(&sdk, b);

        if extend {
            let reply = json!({"create":[], "extend":[{"id":"b9","sources":["b1"]}]});
            assert!(matches!(
                step(&sdk, &Fake::new(&[&reply.to_string()])),
                Some(Invalid(_))
            ));
            assert_eq!(sdk.belief_sources(rule).unwrap(), [a]);

            let [_trace] = outcomes(&sdk, "bob", GOOD);
            let reply = json!({"beliefs":[],"values":[],"archive":[],
                "links":[{"belief":"b99","message":"m1","stance":"support"}]});
            let fake = Fake::new(&[&reply.to_string()]);
            assert!(matches!(
                fake.run(&sdk).result,
                ReflectionResult::Invalid(_)
            ));
            let input = &fake.requests.borrow()[0].input;
            assert!(!section(input, "beliefs").contains(BROAD));
            assert!(section(input, "beliefs").contains("### b2"));
        } else {
            let duplicate = generalize(&sdk, b, BROAD);
            assert_ne!(duplicate, rule);
            for partner in ["alice", "bob", "carol"] {
                assert!(
                    context(&sdk, partner, "")
                        .beliefs
                        .iter()
                        .any(|item| item.id == duplicate && item.statement == BROAD)
                );
            }
            // Alice still sees her own contested experience next to the duplicate.
            assert!(
                context(&sdk, "alice", "")
                    .beliefs
                    .iter()
                    .any(|item| item.id == a && item.contested)
            );
        }
        assert_eq!(sdk.belief_sources(rule).unwrap(), [a]);
        assert_eq!(status(&sdk, "bob", rule), Hypothesis);
        for partner in ["alice", "bob", "carol"] {
            assert!(!visible(&sdk, partner, rule));
        }
    }
}

#[test]
fn a_narrower_belief_can_be_generalized_with_or_without_replacement_while_the_old_rule_is_hidden() {
    for replace in [false, true] {
        for opposed in [false, true] {
            let (_dir, sdk) = setup();
            let (a, rule) = initial_rule(&sdk);
            if opposed {
                let counters = outcomes::<6>(&sdk, "bob", BAD);
                apply(
                    &sdk,
                    &counters,
                    vec![link(rule, &counters, Stance::Counter)],
                );
                assert_eq!(context(&sdk, "alice", "").withheld, [rule]);
            } else {
                lose_backing(&sdk, a, rule);
            }

            let ids = outcomes::<6>(
                &sdk,
                "alice",
                "締切間際でやり直せない発表、勧めてくれた慣れた案が好評だったよ",
            );
            let op = Operation::CreateBelief {
                scope: ProposedScope::Partner,
                statement:
                    "alice が期限間近でやり直せない発表に迷ったとき、慣れた案を勧めて好評だった"
                        .into(),
                replaces: replace.then_some(a),
                links: links(&ids, Stance::Support),
            };
            let a2 = apply(&sdk, &ids, vec![op])[0];
            assert_eq!(status(&sdk, "alice", a2), Active);
            assert_eq!(context(&sdk, "alice", "").replaced.contains(&a), replace);
            check_material(&sdk, a2);
            let narrower = generalize(&sdk, a2, NARROW);
            // Replacement removes Alice's backing even when only Bob opposed the rule.
            let withheld = opposed && !replace;
            assert_eq!(
                status(&sdk, "carol", rule),
                if withheld { Contested } else { Hypothesis }
            );
            for partner in ["alice", "bob", "carol"] {
                let ctx = context(&sdk, partner, "");
                assert_eq!(ctx.withheld.contains(&rule), withheld);
                assert!(!ctx.beliefs.iter().any(|item| item.id == rule));
                assert!(
                    ctx.beliefs
                        .iter()
                        .any(|item| item.id == narrower && item.statement == NARROW)
                );
            }
        }
    }
}
