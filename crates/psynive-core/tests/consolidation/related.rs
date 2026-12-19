use super::*;

const A: &str = "混ぜて勧めるとうまく仕上がる";
const B: &str = "混ぜて勧めるといつもと同じで反応が薄い";

fn material(sdk: &Psynive) -> ConsolidationMaterial {
    sdk.prepare_consolidation(&Cancel::new()).unwrap().unwrap()
}

fn input(sdk: &Psynive) -> String {
    material(sdk).request().input.clone()
}

fn later_counter(sdk: &Psynive, id: BeliefId) {
    let counter = [traces(sdk, "alice")[0]];
    apply(sdk, &counter, vec![link(id, &counter, Stance::Counter)]);
    assert_eq!(status(sdk, "alice", id), Active);
}

fn shared(sdk: &Psynive, statements: &[&str]) -> Vec<BeliefId> {
    let t = traces(sdk, "alice");
    let ops = statements
        .iter()
        .map(|s| create(ProposedScope::Partner, s, &t))
        .collect();
    let ids = apply(sdk, &t, ops);
    add(sdk, "alice", ids[0], Stance::Support);
    ids
}

fn scenario(sdk: &Psynive) -> [BeliefId; 2] {
    let ids = shared(sdk, &[A, B]);
    later_counter(sdk, ids[1]);
    [ids[0], ids[1]]
}

#[test]
fn later_counter_leaves_only_the_statement_as_context() {
    let (_dir, sdk) = setup();
    scenario(&sdk);
    assert_eq!(
        input(&sdk),
        format!(
            "# Input data\n\n## candidates\n\n### b1\n\n- partner: `p1`\n- backing: 2\n\n```text\n{A}\n```\n\n#### related\n\n```text\n{B}\n```\n\n## rules\n\n## seeds\n\n```text\nBe kind.\n```\n"
        )
    );
}

#[test]
fn only_established_unreplaced_non_candidates_are_related_in_id_order() {
    let (_dir, sdk) = setup();
    let ids = shared(&sdk, &[A, "係争中", "交代済み", B, "別の候補"]);
    add(&sdk, "alice", ids[1], Stance::Counter);
    assert_eq!(status(&sdk, "alice", ids[1]), Contested);
    replace(&sdk, ids[2]);
    assert!(
        sdk.read_beliefs(None, true)
            .unwrap()
            .replaced
            .contains(&ids[2])
    );
    later_counter(&sdk, ids[3]);
    let unrelated = source(&sdk, "alice");
    later_counter(&sdk, unrelated);
    let t = [traces(&sdk, "alice")[0]];
    let hypothesis = apply(
        &sdk,
        &t,
        vec![
            link(ids[0], &t, Stance::Support),
            create(ProposedScope::Partner, "仮説", &t),
        ],
    )[0];
    assert_eq!(status(&sdk, "alice", hypothesis), Hypothesis);
    let text = input(&sdk);
    assert_eq!(
        text.matches(&format!("#### related\n{}", blocks(&["係争中", B])))
            .count(),
        2
    );
    assert!(text.contains("別の候補"));
}

#[test]
fn shared_trace_is_required_for_each_candidate() {
    let (_dir, sdk) = setup();
    scenario(&sdk);
    source(&sdk, "alice");
    let text = input(&sdk);
    let (a, b) = text.split_once("### b2").unwrap();
    assert!(a.contains(&format!("#### related\n{}", blocks(&[B]))));
    assert!(!b.contains("#### related"));
}

#[test]
fn related_id_is_an_unknown_source() {
    let (_dir, sdk) = setup();
    let [a, b] = scenario(&sdk);
    assert_eq!(
        sdk.apply_consolidation_reply(&material(&sdk), &reply(&sdk, &[a, b]))
            .unwrap(),
        Invalid("unknown or duplicate source: b2".into())
    );
    assert!(sdk.list_consolidation_events().unwrap().is_empty());
    assert!(
        sdk.list_beliefs("visitor")
            .unwrap()
            .iter()
            .all(|b| b.is_seed)
    );
}

#[test]
fn deleting_a_shared_reference_removes_the_rule() {
    let (_dir, sdk) = setup();
    let ids = shared(&sdk, &[A, B, "別の候補"]);
    later_counter(&sdk, ids[1]);
    let Applied { created } = sdk
        .apply_consolidation_reply(&material(&sdk), &reply(&sdk, &ids[..1]))
        .unwrap()
    else {
        panic!("expected a rule")
    };
    let rule = created[0];
    let reads = sdk
        .db
        .prepare("SELECT read_id FROM belief_read WHERE belief_id = ? ORDER BY read_id")
        .unwrap()
        .query_map([rule.0], |row| Ok(BeliefId(row.get(0)?)))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(reads, ids);
    admin::commit(&sdk, AdminChange::DeleteBelief { belief_id: ids[1] });
    assert!(sdk.list_belief_traces(rule).unwrap().is_none());
    assert!(sdk.list_belief_traces(ids[0]).unwrap().is_some());
}

#[test]
fn no_related_field_without_references() {
    let (_dir, sdk) = setup();
    shared(&sdk, &[A]);
    let text = input(&sdk);
    assert!(!text.contains("#### related"));
    assert!(text.contains(A));
}

#[test]
fn adding_only_a_reference_does_not_reopen_an_answered_set() {
    let (_dir, sdk) = setup();
    let a = shared(&sdk, &[A])[0];
    let b = source(&sdk, "alice");
    later_counter(&sdk, b);
    assert_eq!(
        sdk.apply_consolidation_reply(&material(&sdk), NONE)
            .unwrap(),
        NoProposal
    );
    let t = [traces(&sdk, "alice")[0]];
    apply(
        &sdk,
        &t,
        vec![link(a, &t, Stance::Support), link(b, &t, Stance::Counter)],
    );
    assert_eq!(status(&sdk, "alice", b), Active);
    assert!(sdk.prepare_consolidation(&Cancel::new()).unwrap().is_none());
}

#[test]
fn equal_requests_with_different_reference_ids_are_stale() {
    let (_dir, sdk) = setup();
    let (_other_dir, other) = setup();
    for (db, statements, index) in [
        (&sdk, [A, B, "別の考え"], 1),
        (&other, [A, "別の考え", B], 2),
    ] {
        let ids = shared(db, &statements);
        later_counter(db, ids[index]);
        admin::commit(
            db,
            AdminChange::DeleteBelief {
                belief_id: ids[3 - index],
            },
        );
    }
    let original = material(&sdk);
    let current = material(&other);
    assert_eq!(original.base_version(), current.base_version());
    assert_eq!(original.request(), current.request());
    assert_eq!(
        other.apply_consolidation_reply(&original, NONE).unwrap(),
        Rejected(Rejection::StaleMaterial)
    );
}

#[test]
fn a_previous_source_can_be_related_to_a_remaining_candidate() {
    let (_dir, sdk) = setup();
    let ids = shared(&sdk, &[A, B]);
    add(&sdk, "alice", ids[1], Stance::Support);
    assert!(matches!(
        sdk.apply_consolidation_reply(&material(&sdk), &reply(&sdk, &ids[..1]))
            .unwrap(),
        Applied { .. }
    ));
    assert_eq!(
        input(&sdk),
        format!(
            "# Input data\n\n## candidates\n\n### b1\n\n- partner: `p1`\n- backing: 2\n{}\n#### related\n{}\n## rules\n{}\n## seeds\n{}",
            blocks(&[B]),
            blocks(&[A]),
            blocks(&[RULE]),
            blocks(&["Be kind."])
        )
    );
}
