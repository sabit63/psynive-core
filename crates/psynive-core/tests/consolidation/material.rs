use super::*;
use crate::tests::consolidation::{pair, reply, source, step, traces};

const EMPTY: &str = r#"{"create":[]}"#;
use crate::tests::reflection::Fake;

#[test]
fn prepared_request_matches_the_model_request() {
    let (_dir, sdk) = setup();
    pair(&sdk);
    let material = sdk.prepare_consolidation(&Cancel::new()).unwrap().unwrap();
    let fake = Fake::new(&[EMPTY]);
    step(&sdk, &fake);
    assert_eq!(material.request(), &fake.requests.borrow()[0]);
}

#[test]
fn preparing_is_read_only_and_does_not_answer_the_set() {
    let (_dir, sdk) = setup();
    pair(&sdk);
    let before = sdk.state_version().unwrap();
    assert!(sdk.prepare_consolidation(&Cancel::new()).unwrap().is_some());
    assert_eq!(sdk.state_version().unwrap(), before);
    assert!(sdk.list_model_calls().unwrap().is_empty());
    let fake = Fake::new(&[EMPTY]);
    assert!(step(&sdk, &fake).is_some());
    assert_eq!(fake.requests.borrow().len(), 1);
}

#[test]
fn none_for_underbacking_and_answered_set() {
    let (_dir, sdk) = setup();
    assert!(sdk.prepare_consolidation(&Cancel::new()).unwrap().is_none());
    pair(&sdk);
    let material = sdk.prepare_consolidation(&Cancel::new()).unwrap().unwrap();
    assert_eq!(
        sdk.apply_consolidation_reply(&material, EMPTY).unwrap(),
        ConsolidationResult::NoProposal
    );
    assert!(sdk.prepare_consolidation(&Cancel::new()).unwrap().is_none());
    assert_eq!(step(&sdk, &Fake::new(&[])), None);
}

#[test]
fn host_reply_matches_model_path_and_records_no_call() {
    let (_dir, host) = setup();
    let (_other_dir, modeled) = setup();
    let ids = pair(&host);
    assert_eq!(pair(&modeled), ids);
    let material = host.prepare_consolidation(&Cancel::new()).unwrap().unwrap();
    let answer = reply(&host, &ids);
    let host_result = host.apply_consolidation_reply(&material, &answer).unwrap();
    let fake = Fake::new(&[&answer]);
    let model_result = step(&modeled, &fake).unwrap();
    assert_eq!(host_result, model_result);
    let global_state = |sdk: &Psynive| {
        sdk.list_beliefs("visitor")
            .unwrap()
            .into_iter()
            .map(|belief| (belief.id, belief.statement, belief.status))
            .collect::<Vec<_>>()
    };
    assert_eq!(global_state(&host), global_state(&modeled));
    assert_eq!(
        host.list_consolidation_events()
            .unwrap()
            .iter()
            .map(|e| &e.changes)
            .collect::<Vec<_>>(),
        modeled
            .list_consolidation_events()
            .unwrap()
            .iter()
            .map(|e| &e.changes)
            .collect::<Vec<_>>()
    );
    assert!(host.list_model_calls().unwrap().is_empty());
}

#[test]
fn host_merge_is_removed_when_a_source_is_forgotten() {
    let (_dir, sdk) = setup();
    let ids = pair(&sdk);
    let material = sdk.prepare_consolidation(&Cancel::new()).unwrap().unwrap();
    let result = sdk
        .apply_consolidation_reply(&material, &reply(&sdk, &ids))
        .unwrap();
    let ConsolidationResult::Applied { created } = result else {
        panic!("expected merge")
    };
    assert!(
        sdk.list_beliefs("visitor")
            .unwrap()
            .iter()
            .any(|belief| belief.id == created[0])
    );
    let input = sdk.list_traces("alice").unwrap()[0].input_id;
    sdk.forget_execute("alice", &[input], &Cancel::new())
        .unwrap();
    assert!(
        !sdk.list_beliefs("visitor")
            .unwrap()
            .iter()
            .any(|belief| belief.id == created[0])
    );
}

#[test]
fn invalid_and_underbacked_replies_are_remembered() {
    let (_dir, sdk) = setup();
    pair(&sdk);
    let material = sdk.prepare_consolidation(&Cancel::new()).unwrap().unwrap();
    let before = sdk.state_version().unwrap();
    assert!(matches!(
        sdk.apply_consolidation_reply(&material, "{}"),
        Ok(ConsolidationResult::Invalid(_))
    ));
    assert_eq!(sdk.state_version().unwrap(), before);
    assert!(sdk.prepare_consolidation(&Cancel::new()).unwrap().is_none());

    let (_dir, sdk) = setup();
    let ids = overlapping_sources(&sdk);
    source(&sdk, "bob");
    let material = sdk.prepare_consolidation(&Cancel::new()).unwrap().unwrap();
    assert_eq!(
        sdk.apply_consolidation_reply(&material, &reply(&sdk, &ids))
            .unwrap(),
        ConsolidationResult::Rejected(Rejection::InsufficientBacking)
    );
    assert!(sdk.prepare_consolidation(&Cancel::new()).unwrap().is_none());
}

#[test]
fn stale_material_is_rejected_and_not_remembered() {
    let (_dir, sdk) = setup();
    pair(&sdk);
    let material = sdk.prepare_consolidation(&Cancel::new()).unwrap().unwrap();
    let t = traces(&sdk, "carol");
    apply(&sdk, &t, vec![]);
    assert!(matches!(
        sdk.apply_consolidation_reply(&material, EMPTY),
        Ok(ConsolidationResult::Rejected(
            Rejection::StaleVersion { .. }
        ))
    ));
    assert!(sdk.list_consolidation_events().unwrap().is_empty());
    assert!(sdk.prepare_consolidation(&Cancel::new()).unwrap().is_some());
}

#[test]
fn an_answered_set_cannot_be_answered_again() {
    for first in [EMPTY, "{}"] {
        let (_dir, sdk) = setup();
        pair(&sdk);
        let material = sdk.prepare_consolidation(&Cancel::new()).unwrap().unwrap();
        let copy = sdk.prepare_consolidation(&Cancel::new()).unwrap().unwrap();
        assert!(!matches!(
            sdk.apply_consolidation_reply(&material, first).unwrap(),
            ConsolidationResult::Applied { .. }
        ));
        for again in [&material, &copy] {
            assert_eq!(
                sdk.apply_consolidation_reply(
                    again,
                    r#"{"create":[{"statement":"x","sources":["b1","b2"]}]}"#
                )
                .unwrap(),
                ConsolidationResult::Rejected(Rejection::StaleMaterial)
            );
        }
        assert!(sdk.list_consolidation_events().unwrap().is_empty());
    }
}

#[test]
fn material_from_another_persona_is_rejected() {
    let (_dir, origin) = setup();
    let ids = pair(&origin);
    let (_other_dir, other) = setup();
    assert_eq!([source(&other, "alice"), source(&other, "alice")], ids);
    assert_eq!(
        other.state_version().unwrap(),
        origin.state_version().unwrap()
    );
    let material = origin
        .prepare_consolidation(&Cancel::new())
        .unwrap()
        .unwrap();
    assert_eq!(
        other
            .apply_consolidation_reply(&material, &reply(&origin, &ids))
            .unwrap(),
        ConsolidationResult::Rejected(Rejection::StaleMaterial)
    );
    assert!(other.list_consolidation_events().unwrap().is_empty());
}
