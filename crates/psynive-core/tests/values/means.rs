use super::*;
use crate::tests::consolidation::step;
use BeliefStatus::{Active, Contested};

fn outcome(sdk: &Psynive, day: i64, text: &str) -> TraceId {
    sdk.record_utterance(
        &UtteranceInput {
            session_id: format!("day{day}"),
            occurred_at: day * 86_400_000,
            text: text.into(),
            dedupe_key: None,
            ..utterance("alice")
        },
        &Cancel::new(),
    )
    .unwrap()
    .trace_id
}

fn reflect(sdk: &Psynive, reply: Value) -> Vec<BeliefId> {
    let result = Fake::new(&[&reply.to_string()]).run(sdk).result;
    let ReflectionResult::Applied { created, .. } = result else {
        panic!("expected applied reflection, got {result:?}")
    };
    created
}

fn check_beliefs(sdk: &Psynive, belief: BeliefId, rule: BeliefId, status: BeliefStatus) {
    let beliefs = sdk.list_beliefs("alice").unwrap();
    let local = beliefs.iter().find(|b| b.id == belief).unwrap();
    assert_eq!(local.status, status);
    let ctx = context(sdk, "alice", "");
    let item = ctx.beliefs.iter().find(|b| b.id == belief).unwrap();
    assert_eq!(item.contested, status == Contested);
    assert_eq!(ctx.beliefs.iter().any(|b| b.id == rule), status == Active);
}

fn shared_support(sdk: &Psynive) -> (BeliefId, BeliefId) {
    let good = "勧めてくれた音読で誤植を見つけて直したら、丁寧な仕上がりだと喜ばれたよ";
    let day = 0;
    outcome(sdk, day, good);
    let statement = "この人が原稿を渡す前に音読を勧めると、誤植を見つけやすい";
    let created = reflect(
        sdk,
        json!({
            "beliefs":[{"statement":statement,"replaces":null,
                "evidence":[{"message":format!("m{}",day.min(3)+1),"stance":"support"}]}],
            "links":[],"archive":[],
            "values":[{"value":"v1","message":format!("m{}",day.min(3)+1),"stance":"support"}]
        }),
    );
    let [belief] = created[..] else {
        panic!("expected one belief")
    };
    for day in 1..6 {
        outcome(sdk, day, good);
        reflect(
            sdk,
            json!({
                "beliefs":[],"archive":[],
                "links":[{"belief":"b2","message":format!("m{}",day.min(3)+1),"stance":"support"}],
                "values":[{"value":"v1","message":format!("m{}",day.min(3)+1),"stance":"support"}]
            }),
        );
    }
    let reply = json!({"create":[{"statement":"原稿を渡す前に音読を勧めると、誤植を見つけやすい","sources":["b1"]}]});
    let Some(ConsolidationResult::Applied { created }) =
        step(sdk, &Fake::new(&[&reply.to_string()]))
    else {
        panic!("expected consolidation")
    };
    let [rule] = created[..] else {
        panic!("expected one rule")
    };
    check(sdk, 2, 0, High);
    check_beliefs(sdk, belief, rule, Active);
    (belief, rule)
}

#[test]
fn belief_only_counters_contest_the_source_and_hide_the_rule_without_lowering_the_value() {
    let (_dir, sdk) = setup();
    let (belief, rule) = shared_support(&sdk);
    for day in 6..9 {
        outcome(
            &sdk,
            day,
            "勧めてくれた音読では誤植に気づけず、指摘されたよ",
        );
        reflect(
            &sdk,
            json!({
                "beliefs":[],"archive":[],"values":[],
                "links":[{"belief":"b2","message":format!("m{}",day.min(3)+1),"stance":"counter"}]
            }),
        );
    }
    check_beliefs(&sdk, belief, rule, Contested);
    check(&sdk, 2, 0, High);
}

#[test]
fn value_only_counters_restore_the_seed_level_without_contesting_the_belief_or_hiding_the_rule() {
    let (_dir, sdk) = setup();
    let (belief, rule) = shared_support(&sdk);
    for day in 6..9 {
        outcome(
            &sdk,
            day,
            "原稿の仕上がりを優先して細部まで直したら、締切に間に合わなかったよ",
        );
        reflect(
            &sdk,
            json!({
                "beliefs":[],"archive":[],"links":[],
                "values":[{"value":"v1","message":format!("m{}",day.min(3)+1),"stance":"counter"}]
            }),
        );
    }
    check(&sdk, 0, 0, Neutral);
    check_beliefs(&sdk, belief, rule, Active);
}
