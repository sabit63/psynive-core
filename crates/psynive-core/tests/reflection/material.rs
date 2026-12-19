use super::*;
use crate::tests::{message, response};

fn state() -> (tempfile::TempDir, Psynive, Trace) {
    let (dir, sdk) = setup();
    let trace = message(&sdk, 1);
    (dir, sdk, trace)
}

#[test]
fn preparation_matches_run_request_with_and_without_shrinking() {
    for shrink in [false, true] {
        let (_dir, sdk, _) = state();
        let limit = if shrink {
            let (_cal_dir, calibration, _) = state();
            message(&calibration, 2);
            message(&calibration, 3);
            let fake = Fake::new(&[EMPTY]);
            fake.run(&calibration);
            (fake.requests.borrow()[0].size() - 1) as u32
        } else {
            u32::MAX
        };
        message(&sdk, 2);
        message(&sdk, 3);
        let material = sdk
            .prepare_reflection("alice", limit, &Cancel::new())
            .unwrap()
            .unwrap();
        let PreparedReflection::Ready(material) = material else {
            panic!("expected material")
        };
        let mut fake = Fake::new(&[EMPTY]);
        fake.limit = limit;
        let run = fake.run(&sdk);
        assert_eq!(material.request(), &fake.requests.borrow()[0]);
        assert_eq!(material.partner_id(), run.partner_id);
        assert_eq!(material.session_id(), run.session_id);
        assert_eq!(material.targets(), run.targets);
        assert_eq!(shrink, material.targets().len() < 3);
    }
}

#[test]
fn proposal_application_matches_reflection_and_tracks_read_inputs() {
    let (_dir_a, sdk_a, trace_a) = state();
    let reply_input_a = response(&sdk_a, 2);
    let (_dir_b, sdk_b, trace_b) = state();
    let reply_input_b = response(&sdk_b, 2);
    assert_eq!(trace_a.trace_id, trace_b.trace_id);

    let PreparedReflection::Ready(material) = sdk_a
        .prepare_reflection("alice", u32::MAX, &Cancel::new())
        .unwrap()
        .unwrap()
    else {
        panic!("expected material")
    };
    assert!(material.read_inputs().contains(&reply_input_a));
    let prepared_proposal = material.proposal(&proposal("m1")).unwrap();
    let applied = sdk_a.apply_proposal(&prepared_proposal).unwrap();
    let fake = Fake::new(&[&proposal("m1")]);
    let run = fake.run(&sdk_b);
    assert_eq!(
        applied,
        match &run.result {
            ReflectionResult::Applied { created, .. } => ApplyOutcome::Applied {
                created: created.clone()
            },
            other => panic!("unexpected result: {other:?}"),
        }
    );
    let ReflectionResult::Applied {
        proposal: run_proposal,
        ..
    } = &run.result
    else {
        unreachable!()
    };
    assert_eq!(
        run_proposal.reviewed_trace_ids,
        prepared_proposal.reviewed_trace_ids
    );
    assert_eq!(
        run_proposal.read_inputs.len(),
        prepared_proposal.read_inputs.len()
    );
    assert!(run_proposal.read_inputs.contains(&reply_input_b));
    assert!(prepared_proposal.read_inputs.contains(&reply_input_a));

    let id_a = match &applied {
        ApplyOutcome::Applied { created } => created[0],
        _ => unreachable!(),
    };
    let id_b = match &run.result {
        ReflectionResult::Applied { created, .. } => created[0],
        _ => unreachable!(),
    };
    assert_eq!(
        sdk_a
            .forget_execute("alice", &[reply_input_a], &Cancel::new())
            .unwrap()
            .beliefs,
        1
    );
    assert_eq!(
        sdk_b
            .forget_execute("alice", &[reply_input_b], &Cancel::new())
            .unwrap()
            .beliefs,
        1
    );
    assert!(
        !sdk_a
            .list_beliefs("alice")
            .unwrap()
            .iter()
            .any(|b| b.id == id_a)
    );
    assert!(
        !sdk_b
            .list_beliefs("alice")
            .unwrap()
            .iter()
            .any(|b| b.id == id_b)
    );
}

#[test]
fn preparation_is_read_only_and_includes_skipped_partners() {
    let (_dir, sdk, _) = state();
    let before_version = sdk.state_version().unwrap();
    let before_status = sdk.reflection_status().unwrap();
    let prepared = sdk
        .prepare_reflection("alice", u32::MAX, &Cancel::new())
        .unwrap();
    assert!(matches!(prepared, Some(PreparedReflection::Ready(_))));
    assert_eq!(sdk.list_model_calls().unwrap(), []);
    assert_eq!(sdk.state_version().unwrap(), before_version);
    assert_eq!(sdk.reflection_status().unwrap(), before_status);

    let failed = Fake::new(&["invalid", "invalid", "invalid"]);
    for _ in 0..3 {
        failed.run(&sdk);
    }
    assert!(matches!(
        sdk.run_reflection_step(&Fake::new(&[]), &Cancel::new()),
        Ok(None)
    ));
    assert!(matches!(
        sdk.prepare_reflection("alice", u32::MAX, &Cancel::new())
            .unwrap(),
        Some(PreparedReflection::Ready(_))
    ));

    let (_large_dir, large, _) = state();
    let mut too_small = Fake::new(&[]);
    too_small.limit = 1;
    assert!(matches!(
        large
            .run_reflection_step(&too_small, &Cancel::new())
            .unwrap()
            .unwrap()
            .result,
        ReflectionResult::InputTooLarge { .. }
    ));
    let before = large.reflection_status().unwrap();
    assert!(matches!(
        large
            .prepare_reflection("alice", 1, &Cancel::new())
            .unwrap(),
        Some(PreparedReflection::InputTooLarge { .. })
    ));
    assert_eq!(large.reflection_status().unwrap(), before);

    let (_fresh_dir, fresh, _) = state();
    let before = fresh.reflection_status().unwrap();
    assert!(matches!(
        fresh
            .prepare_reflection("alice", 1, &Cancel::new())
            .unwrap(),
        Some(PreparedReflection::InputTooLarge { .. })
    ));
    assert_eq!(fresh.reflection_status().unwrap(), before);
}

#[test]
fn preparation_selects_only_partner_and_reports_unrecorded_too_large() {
    let (_dir, sdk, trace) = state();
    sdk.record_utterance(
        &UtteranceInput {
            partner_id: "bob".into(),
            session_id: "s".into(),
            occurred_at: 0,
            dedupe_key: None,
            text: "hello".into(),
        },
        &Cancel::new(),
    )
    .unwrap();
    let material = sdk
        .prepare_reflection("alice", u32::MAX, &Cancel::new())
        .unwrap()
        .unwrap();
    let PreparedReflection::Ready(material) = material else {
        panic!("expected material")
    };
    assert_eq!(material.targets(), [trace.trace_id]);
    assert_eq!(
        sdk.prepare_reflection("nobody", 1, &Cancel::new()).unwrap(),
        None
    );
    let empty_dir = tempfile::tempdir().unwrap();
    let empty = Psynive::open(empty_dir.path()).unwrap();
    assert!(matches!(
        empty.prepare_reflection("alice", 1, &Cancel::new()),
        Err(Error::SeedMissing)
    ));
    assert!(matches!(
        empty.prepare_reflection("invalid id", 1, &Cancel::new()),
        Err(Error::Invalid("partner_id"))
    ));

    let expected = match sdk
        .prepare_reflection("alice", 1, &Cancel::new())
        .unwrap()
        .unwrap()
    {
        PreparedReflection::InputTooLarge { required_bytes, .. } => required_bytes,
        PreparedReflection::Ready(_) => panic!("expected too large"),
    };
    assert!(sdk.reflection_status().unwrap().too_large.is_empty());
    let (_run_dir, run_sdk, _) = state();
    let mut fake = Fake::new(&[]);
    fake.limit = 1;
    let reported = run_sdk
        .run_reflection_step(&fake, &Cancel::new())
        .unwrap()
        .unwrap();
    assert_eq!(
        reported.result,
        ReflectionResult::InputTooLarge {
            required_bytes: expected
        }
    );
    assert!(
        run_sdk
            .reflection_status()
            .unwrap()
            .too_large
            .iter()
            .any(|r| r.required_bytes == expected)
    );
}

#[test]
fn invalid_reply_is_pure_and_stale_material_is_rejected() {
    let (_dir, sdk, _) = state();
    let PreparedReflection::Ready(material) = sdk
        .prepare_reflection("alice", u32::MAX, &Cancel::new())
        .unwrap()
        .unwrap()
    else {
        panic!("expected material")
    };
    let before = sdk.state_version().unwrap();
    assert!(material.proposal("not json").is_err());
    assert_eq!(sdk.state_version().unwrap(), before);
    assert!(sdk.list_model_calls().unwrap().is_empty());
    sdk.forget_execute("alice", &[material.read_inputs()[0]], &Cancel::new())
        .unwrap();
    let proposal = material.proposal(&proposal("m1")).unwrap();
    assert!(matches!(
        sdk.apply_proposal(&proposal).unwrap(),
        ApplyOutcome::Rejected(Rejection::StaleVersion { .. })
    ));
}

#[test]
fn unknown_handles_are_invalid_in_prepared_and_run_replies() {
    let dir = tempdir().unwrap();
    let sdk = Psynive::open(dir.path()).unwrap();
    sdk.import_seed(&detailed_seed()).unwrap();
    message(&sdk, 1);
    let Some(PreparedReflection::Ready(material)) = sdk
        .prepare_reflection("alice", u32::MAX, &Cancel::new())
        .unwrap()
    else {
        panic!()
    };
    for (link, expected) in [
        (
            json!({"belief":"b1","message":"m2","stance":"support"}),
            "unknown message handle m2",
        ),
        (
            json!({"belief":"b2","message":"m1","stance":"support"}),
            "unknown belief handle b2",
        ),
        (
            json!({"value":"v2","message":"m1","stance":"support"}),
            "unknown value handle v2",
        ),
    ] {
        let mut reply: Value = serde_json::from_str(EMPTY).unwrap();
        let key = if link.get("value").is_some() {
            "values"
        } else {
            "links"
        };
        reply[key] = json!([link]);
        let text = reply.to_string();
        assert_eq!(material.proposal(&text).unwrap_err(), expected);
        assert_eq!(
            Fake::new(&[&text]).run(&sdk).result,
            ReflectionResult::Invalid(expected.into())
        );
    }
}
