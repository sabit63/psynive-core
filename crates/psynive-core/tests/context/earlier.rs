use super::*;

fn reply(sdk: &Psynive, session: &str, at: i64) -> InputId {
    sdk.record_turn(
        &TurnInput {
            session_id: session.into(),
            occurred_at: at,
            ..turn()
        },
        &Cancel::new(),
    )
    .unwrap()
}

#[test]
fn unreviewed_conversations_include_adjacent_replies_in_time_order() {
    let (_dir, sdk) = setup();
    let first = record(&sdk, "alice", "a", "相談", 1);
    reply(&sdk, "a", 2);
    let preceding = reply(&sdk, "a", 3);
    let second = record(&sdk, "alice", "a", "失敗", 4);
    let other = record(&sdk, "alice", "b", "成功", 5);
    let end = reply(&sdk, "a", 6);
    reply(&sdk, "a", 7);
    let other_end = reply(&sdk, "b", 8);
    record(&sdk, "alice", "now", "続き", 10);
    let tied = record(&sdk, "alice", "c", "直前", 9);
    record(&sdk, "alice", "now", "開始", 9);
    record(&sdk, "alice", "d", "開始後", 9);
    let mut request = input("alice", "");
    request.belief_budget = Some(0);
    let ctx = sdk
        .prepare_turn_context(&request, None, &Cancel::new())
        .unwrap();
    assert_eq!(
        ctx.earlier.iter().map(|m| m.input_id).collect::<Vec<_>>(),
        [
            first.input_id,
            preceding,
            second.input_id,
            other.input_id,
            end,
            other_end,
            tied.input_id
        ]
    );
    assert_eq!(ctx.recent.len(), 2);
}

#[test]
fn earlier_keeps_older_utterances_from_overlapping_sessions() {
    let (_dir, sdk) = setup();
    for (session, at) in [("a", 60), ("d", 70), ("c", 80), ("b", 90), ("a", 100)] {
        record(&sdk, "alice", session, "話", at);
    }
    let ctx = context(&sdk, "alice", "");
    assert_eq!(
        ctx.earlier
            .iter()
            .map(|m| m.occurred_at)
            .collect::<Vec<_>>(),
        [60, 80, 90, 100]
    );
}

#[test]
fn new_session_keeps_only_the_latest_three_sessions_and_twenty_utterances() {
    let (_dir, sdk) = setup();
    for at in 1..=4 {
        record(&sdk, "alice", &format!("s{at}"), "話", at);
    }
    let ctx = context(&sdk, "alice", "");
    assert!(ctx.recent.is_empty());
    assert_eq!(
        ctx.earlier
            .iter()
            .map(|m| m.occurred_at)
            .collect::<Vec<_>>(),
        [2, 3, 4]
    );
    for at in 5..=22 {
        record(&sdk, "alice", "s4", "続き", at);
    }
    let end = reply(&sdk, "s4", 23);
    let ctx = context(&sdk, "alice", "");
    assert_eq!(
        ctx.earlier
            .iter()
            .map(|m| m.occurred_at)
            .collect::<Vec<_>>(),
        (3..=23).collect::<Vec<_>>()
    );
    assert_eq!(ctx.earlier.last().unwrap().input_id, end);
}

#[test]
fn forgotten_and_other_partners_messages_are_excluded() {
    let (_dir, sdk) = setup();
    let kept = record(&sdk, "alice", "old", "残す", 1);
    let lost = record(&sdk, "alice", "old", "消す", 2);
    record(&sdk, "bob", "old", "別の相手", 3);
    sdk.forget_execute("alice", &[lost.input_id], &Cancel::new())
        .unwrap();
    assert_eq!(
        context(&sdk, "alice", "")
            .earlier
            .iter()
            .map(|m| m.input_id)
            .collect::<Vec<_>>(),
        [kept.input_id]
    );
}

#[test]
fn search_and_belief_evidence_skip_both_conversation_windows() {
    let (_dir, sdk) = setup();
    let id = shared_belief(&sdk);
    let earlier = record(&sdk, "alice", "previous", "darjeeling", 90_000_000);
    let recent = record(&sdk, "alice", "now", "darjeeling", 91_000_000);
    let ids = [earlier.trace_id, recent.trace_id];
    apply(&sdk, &ids, vec![link(id, &ids, Stance::Support)]);
    let ctx = context(&sdk, "alice", "darjeeling");
    assert_eq!(ctx.earlier.last().unwrap().input_id, earlier.input_id);
    assert_eq!(ctx.recent[0].input_id, recent.input_id);
    assert!(ctx.memories.is_empty());
    let said = &ctx.beliefs[1].said;
    assert_eq!(said.len(), 1);
    assert_eq!(said[0].occurred_at, 0);
}
