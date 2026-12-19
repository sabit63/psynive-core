use super::consolidation::{exception, merge, pair, replace, reply, source, step, traces};
use super::context::{check_visible, preference};
use super::reflection::{EMPTY, Fake};
use super::*;
use AdminChange::*;
use AdminOutcome::{Accepted, Rejected};
use AdminRejection::*;

fn delete(belief_id: BeliefId) -> AdminChange {
    DeleteBelief { belief_id }
}

pub(super) fn commit(sdk: &Psynive, change: AdminChange) -> AdminImpact {
    let Accepted {
        state_version,
        impact,
    } = sdk.preview_admin_change(&change).unwrap()
    else {
        panic!("unexpected rejection for {change:?}")
    };
    assert_eq!(state_version, sdk.state_version().unwrap());
    assert_eq!(
        sdk.apply_admin_change(&change, state_version).unwrap(),
        Accepted {
            state_version: state_version + 1,
            impact: impact.clone()
        }
    );
    assert_eq!(sdk.state_version().unwrap(), state_version + 1);
    let events = sdk.list_admin_events().unwrap();
    assert!(
        events
            .windows(2)
            .all(|w| w[0].state_version < w[1].state_version)
    );
    let event = events.last().unwrap();
    assert_eq!(event.state_version, state_version + 1);
    assert!(event.created_at > 0);
    assert_eq!(event.change, change);
    assert_eq!(event.impact, impact);
    impact
}

#[test]
fn delete_active_partner_belief() {
    let (_dir, sdk) = setup();
    let id = source(&sdk, "alice");
    check_visible(&sdk, &[id], &[]);
    let before = sdk.list_traces("alice").unwrap();
    assert!(before.iter().all(|t| t.reviewed_at.is_some()));
    assert_eq!(
        commit(&sdk, delete(id)),
        AdminImpact {
            beliefs: vec![id],
            links: 3,
            replacements: 0,
            exceptions: 0,
        }
    );
    assert_eq!(sdk.list_beliefs("alice").unwrap().len(), 1);
    check_visible(&sdk, &[], &[]);
    assert_eq!(sdk.list_traces("alice").unwrap(), before);
    for t in before {
        assert_eq!(
            sdk.memory_context(&t.partner_id, t.input_id, 0, 0, &Cancel::new())
                .unwrap()
                .remove(0)
                .text,
            utterance("alice").text
        );
    }
    let fake = Fake::new(&[EMPTY]);
    assert!(
        sdk.run_reflection_step(&fake, &Cancel::new())
            .unwrap()
            .is_none()
    );
    traces(&sdk, "alice");
    fake.run(&sdk);
    let input = &fake.requests.borrow()[0].input;
    assert_eq!(section(input, "beliefs").matches("### b").count(), 1);
}

#[test]
fn delete_merge_waits_for_changed_input() {
    let (_dir, sdk) = setup();
    let ids = pair(&sdk);
    source(&sdk, "carol");
    let m = merge(&sdk, &ids);
    assert_eq!(commit(&sdk, delete(m)).beliefs, [m]);
    for (p, id) in ["alice", "bob"].into_iter().zip(ids) {
        assert!(sdk.list_beliefs(p).unwrap().iter().any(|b| b.id == id));
    }
    assert_eq!(step(&sdk, &Fake::new(&[])), None);
    let more = traces(&sdk, "alice");
    apply(&sdk, &more, vec![link(ids[0], &more, Stance::Support)]);
    assert_eq!(
        step(&sdk, &Fake::new(&[r#"{"create":[]}"#])),
        Some(ConsolidationResult::NoProposal)
    );
    source(&sdk, "dan");
    merge(&sdk, &ids);
}

#[test]
fn delete_source_matches_preview() {
    let (_dir, sdk) = setup();
    let ids = pair(&sdk);
    let m = merge(&sdk, &ids);
    assert_eq!(commit(&sdk, delete(ids[0])).beliefs, [ids[0], m]);
    check_visible(&sdk, &[], &[]);
    assert!(sdk.belief_sources(m).unwrap().is_empty());
    assert_eq!(
        sdk.db
            .query_row("SELECT count(*) FROM consolidation_state", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
}

#[test]
fn delete_either_replacement_endpoint() {
    for newer in [true, false] {
        let (_dir, sdk) = setup();
        let old = preference(&sdk, 0, "old", None);
        let new = preference(&sdk, 3, "new", Some(old));
        check_visible(&sdk, &[new], &[old]);
        let (gone, kept) = if newer { (new, old) } else { (old, new) };
        assert_eq!(commit(&sdk, delete(gone)).replacements, 1);
        check_visible(&sdk, &[kept], &[]);
        assert!(
            sdk.list_beliefs("alice")
                .unwrap()
                .iter()
                .all(|b| b.replaces.is_none())
        );
    }
}

#[test]
fn six_rejections_leave_state_unchanged() {
    let (_dir, sdk) = values::setup();
    let id = source(&sdk, "alice");
    let v = sdk.state_version().unwrap();
    let writes = sdk.db.total_changes();
    for (change, base, reason) in [
        (
            delete(id),
            v - 1,
            StaleVersion {
                expected: v - 1,
                actual: v,
            },
        ),
        (delete(BeliefId(999)), v, UnknownBelief),
        (delete(BeliefId(1)), v, SeedBelief),
        (RemoveReplacement { belief_id: id }, v, NoReplacement),
        (
            ResetValue {
                value_id: "missing".into(),
            },
            v,
            UnknownValue,
        ),
        (
            ResetValue {
                value_id: "quality".into(),
            },
            v,
            NoEvidence,
        ),
    ] {
        if base == v {
            assert_eq!(
                sdk.preview_admin_change(&change).unwrap(),
                Rejected(reason.clone())
            );
        }
        assert_eq!(
            sdk.apply_admin_change(&change, base).unwrap(),
            Rejected(reason)
        );
        assert_eq!(sdk.state_version().unwrap(), v);
        assert_eq!(sdk.db.total_changes(), writes);
    }
}

#[test]
fn remove_last_effective_replacement() {
    let (_dir, sdk) = setup();
    let old = preference(&sdk, 0, "old", None);
    let first = preference(&sdk, 3, "first", Some(old));
    let second = preference(&sdk, 6, "second", Some(old));
    assert_eq!(
        commit(&sdk, RemoveReplacement { belief_id: first }),
        AdminImpact {
            beliefs: vec![],
            links: 0,
            replacements: 1,
            exceptions: 0,
        }
    );
    check_visible(&sdk, &[first, second], &[old]);
    commit(&sdk, RemoveReplacement { belief_id: second });
    check_visible(&sdk, &[old, first, second], &[]);
}

#[test]
fn reset_value_restores_seed() {
    let (_dir, sdk) = values::setup();
    let before = sdk.list_values().unwrap();
    for p in ["alice", "bob"] {
        values::evidence(&sdk, p, 0..3, Stance::Support);
    }
    assert_ne!(sdk.list_values().unwrap()[0].level, before[0].level);
    assert_eq!(
        commit(
            &sdk,
            ResetValue {
                value_id: "quality".into()
            }
        )
        .links,
        6
    );
    assert_eq!(sdk.list_values().unwrap(), before);
}

#[test]
fn preview_never_writes() {
    let (_dir, sdk) = values::setup();
    values::evidence(&sdk, "bob", 0..3, Stance::Support);
    let old = preference(&sdk, 0, "old", None);
    let new = preference(&sdk, 3, "new", Some(old));
    let writes = sdk.db.total_changes();
    for change in [
        delete(old),
        RemoveReplacement { belief_id: new },
        ResetValue {
            value_id: "quality".into(),
        },
    ] {
        assert!(matches!(
            sdk.preview_admin_change(&change).unwrap(),
            Accepted { .. }
        ));
        assert_eq!(sdk.db.total_changes(), writes);
    }
}

#[test]
fn replay_preserves_success_and_pending_is_stale() {
    let (_dir, sdk) = setup();
    let ids = traces(&sdk, "alice");
    let original = Proposal {
        id: ProposalId::new(),
        base_version: 0,
        reviewed_trace_ids: ids.to_vec(),
        read_inputs: Vec::new(),
        operations: vec![create(ProposedScope::Global, "original", &ids)],
    };
    let success = sdk.apply_proposal(&original).unwrap();
    let ApplyOutcome::Applied { ref created } = success else {
        panic!()
    };
    let pending = Proposal {
        id: ProposalId::new(),
        base_version: 1,
        reviewed_trace_ids: traces(&sdk, "bob").to_vec(),
        read_inputs: Vec::new(),
        operations: vec![],
    };
    commit(&sdk, delete(created[0]));
    assert_eq!(sdk.apply_proposal(&original).unwrap(), success);
    assert_eq!(
        sdk.apply_proposal(&pending).unwrap(),
        ApplyOutcome::Rejected(Rejection::StaleVersion {
            expected: 1,
            actual: 2
        })
    );
    assert_eq!(version(&sdk), 2);
    assert_eq!(sdk.list_beliefs("alice").unwrap().len(), 1);
}

#[test]
fn admin_change_after_reopening() {
    let (dir, sdk) = setup();
    let id = source(&sdk, "alice");
    drop(sdk);
    let sdk = Psynive::open(dir.path()).unwrap();
    assert!(sdk.list_admin_events().unwrap().is_empty());
    commit(&sdk, delete(id));
}

#[test]
fn intervening_writes_invalidate_preview() {
    let (_dir, sdk) = setup();
    let ids = pair(&sdk);
    let change = delete(ids[0]);
    for i in 0..3 {
        let Accepted { state_version, .. } = sdk.preview_admin_change(&change).unwrap() else {
            panic!()
        };
        match i {
            0 => {
                source(&sdk, "carol");
            }
            1 => {
                merge(&sdk, &ids);
            }
            _ => {
                let input = sdk.list_traces("alice").unwrap()[0].input_id;
                sdk.forget_execute("alice", &[input], &Cancel::new())
                    .unwrap();
            }
        }
        assert_eq!(
            sdk.apply_admin_change(&change, state_version).unwrap(),
            Rejected(StaleVersion {
                expected: state_version,
                actual: state_version + 1
            })
        );
    }
    assert!(sdk.list_admin_events().unwrap().is_empty());
}

#[test]
fn candidate_deletion_and_forgetting_are_independent_in_both_orders() {
    for forget_first in [true, false] {
        let (_dir, sdk) = setup();
        let a = source(&sdk, "alice");
        let b = source(&sdk, "bob");
        let c = source(&sdk, "carol");
        let m = merge(&sdk, &[b, c]);
        replace(&sdk, a);
        let d = source(&sdk, "dan");
        let e = source(&sdk, "erin");
        let n = merge(&sdk, &[d, e]);
        let reads = |id: BeliefId| {
            sdk.db
                .prepare("SELECT read_id FROM belief_read WHERE belief_id = ?")
                .unwrap()
                .query_map([id.0], |r| Ok(BeliefId(r.get(0)?)))
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap()
        };
        assert!(reads(m).contains(&a));
        assert!(!reads(n).contains(&a));
        assert!(!reads(n).contains(&m));
        let input = sdk.list_traces("dan").unwrap()[0].input_id;
        let forget = || sdk.forget_execute("dan", &[input], &Cancel::new()).unwrap();
        if forget_first {
            assert_eq!(forget().beliefs, 2);
            assert_eq!(commit(&sdk, delete(a)).beliefs, [a, m]);
        } else {
            assert_eq!(commit(&sdk, delete(a)).beliefs, [a, m]);
            assert_eq!(step(&sdk, &Fake::new(&[])), None);
            assert_eq!(forget().beliefs, 2);
        }
        assert!(reads(m).is_empty() && reads(n).is_empty());
        assert!(
            sdk.db
                .prepare("PRAGMA foreign_key_check")
                .unwrap()
                .query([])
                .unwrap()
                .next()
                .unwrap()
                .is_none()
        );
        if forget_first {
            assert_eq!(step(&sdk, &Fake::new(&[])), None);
        } else {
            merge(&sdk, &[b, c]);
        }
    }
}

#[test]
fn delete_invalidates_inflight_consolidation() {
    let (_dir, sdk) = setup();
    let sdk = std::rc::Rc::new(sdk);
    let ids = pair(&sdk);
    let other = sdk.clone();
    let mut fake = Fake::new(&[&reply(&sdk, &ids)]);
    fake.during_generate = Some(Box::new(move || {
        commit(&other, delete(ids[0]));
    }));
    assert_eq!(
        step(&sdk, &fake),
        Some(ConsolidationResult::Rejected(Rejection::StaleVersion {
            expected: 2,
            actual: 3
        }))
    );
    assert!(sdk.list_consolidation_events().unwrap().is_empty());
}

#[test]
fn history_failure_rolls_back_deletion() {
    let (_dir, sdk) = setup();
    let ids = pair(&sdk);
    let m = merge(&sdk, &ids);
    sdk.db.execute_batch("CREATE TRIGGER fail BEFORE INSERT ON admin_event BEGIN SELECT RAISE(ABORT, 'fail'); END;").unwrap();
    assert!(sdk.apply_admin_change(&delete(ids[0]), 3).is_err());
    assert_eq!(version(&sdk), 3);
    assert_eq!(sdk.belief_sources(m).unwrap(), ids);
    assert_eq!(
        sdk.forget_preview(
            "alice",
            &[sdk.list_traces("alice").unwrap()[0].input_id],
            &Cancel::new()
        )
        .unwrap()
        .beliefs,
        [ids[0], m]
    );
}

#[test]
fn delete_archived_global_without_retaining_text() {
    let (_dir, sdk) = setup();
    let [origin, counter, _] = traces(&sdk, "alice");
    let statement = "private detail";
    let id = apply(
        &sdk,
        &[origin],
        vec![create(ProposedScope::Global, statement, &[origin])],
    )[0];
    apply(
        &sdk,
        &[counter],
        vec![link(id, &[counter], Stance::Counter)],
    );
    // Older databases can contain archived globals.
    sdk.db
        .execute(
            "UPDATE belief SET closed = 'archived' WHERE belief_id = ?",
            [id.0],
        )
        .unwrap();
    assert_eq!(commit(&sdk, delete(id)).links, 2);
    assert_eq!(sdk.list_belief_traces(id).unwrap(), None);
    let json: String = sdk
        .db
        .query_row("SELECT change_json FROM admin_event", [], |r| r.get(0))
        .unwrap();
    assert!(!json.contains(statement));
    assert!(!json.contains("こんにちは"));
}

#[test]
fn delete_merge_preserves_unseen_candidates() {
    let (_dir, sdk) = setup();
    let ids = pair(&sdk);
    let m = merge(&sdk, &ids);
    source(&sdk, "carol");
    commit(&sdk, delete(m));
    let fake = Fake::new(&[r#"{"create":[]}"#]);
    assert_eq!(step(&sdk, &fake), Some(ConsolidationResult::NoProposal));
    let input = &fake.requests.borrow()[0].input;
    let offered = section(input, "candidates");
    assert_eq!(offered.matches("### b").count(), 3);
    for name in ["alice", "bob", "carol"] {
        assert!(offered.contains(name));
    }
}

#[test]
fn delete_merge_with_missing_record() {
    for extra in [true, false] {
        let (_dir, sdk) = setup();
        let ids = pair(&sdk);
        if extra {
            source(&sdk, "carol");
        }
        let m = merge(&sdk, &ids);
        sdk.db
            .execute("DELETE FROM consolidation_state", [])
            .unwrap();
        commit(&sdk, delete(m));
        if extra {
            assert_eq!(
                step(&sdk, &Fake::new(&[r#"{"create":[]}"#])),
                Some(ConsolidationResult::NoProposal)
            );
        } else {
            assert_eq!(step(&sdk, &Fake::new(&[])), None);
        }
    }
}

#[test]
fn remove_support_recomputes_status_and_cascades_link_reads() {
    let (_dir, sdk) = setup();
    let ids = traces(&sdk, "alice");
    let belief_id = apply(
        &sdk,
        &ids[..2],
        vec![create(ProposedScope::Partner, "好み", &ids[..2])],
    )[0];
    let trace_id = ids[2];
    let input = sdk.list_traces("alice").unwrap()[2].input_id;
    let proposal = Proposal {
        id: ProposalId::new(),
        base_version: sdk.state_version().unwrap(),
        reviewed_trace_ids: vec![trace_id],
        read_inputs: vec![input],
        operations: vec![link(belief_id, &[trace_id], Stance::Support)],
    };
    assert!(matches!(
        sdk.apply_proposal(&proposal).unwrap(),
        ApplyOutcome::Applied { .. }
    ));
    let status = || {
        sdk.list_beliefs("alice")
            .unwrap()
            .into_iter()
            .find(|b| b.id == belief_id)
            .unwrap()
            .status
    };
    let sql = "SELECT count(*) FROM belief_trace_read_input WHERE belief_id = ? AND trace_id = ?";
    let reads = || {
        sdk.db
            .query_row(sql, [belief_id.0, trace_id.0], |row| row.get::<_, i64>(0))
            .unwrap()
    };
    assert_eq!(status(), BeliefStatus::Active);
    assert_eq!(reads(), 1);
    let change = RemoveSupport {
        belief_id,
        trace_id,
    };
    let writes = sdk.db.total_changes();
    assert!(matches!(
        sdk.preview_admin_change(&change).unwrap(),
        Accepted { .. }
    ));
    assert_eq!(sdk.db.total_changes(), writes);
    assert_eq!(
        commit(&sdk, change),
        AdminImpact {
            beliefs: vec![],
            links: 1,
            replacements: 0,
            exceptions: 0,
        }
    );
    assert_eq!(reads(), 0);
    assert_eq!(status(), BeliefStatus::Hypothesis);
    let report = sdk
        .forget_execute("alice", &[input], &Cancel::new())
        .unwrap();
    assert_eq!((report.traces, report.beliefs, report.links), (1, 0, 0));
    assert_eq!(status(), BeliefStatus::Hypothesis);
}

#[test]
fn remove_support_rejections_leave_state_unchanged() {
    let (_dir, sdk) = setup();
    let [origin, counter, other] = traces(&sdk, "alice");
    let id = apply(
        &sdk,
        &[origin],
        vec![create(ProposedScope::Partner, "好み", &[origin])],
    )[0];
    apply(
        &sdk,
        &[counter],
        vec![link(id, &[counter], Stance::Counter)],
    );
    let v = sdk.state_version().unwrap();
    let writes = sdk.db.total_changes();
    for (belief_id, trace_id, reason) in [
        (id, origin, OriginSupport),
        (id, counter, NoSupport),
        (id, other, NoSupport),
        (BeliefId(1), other, NoSupport),
        (BeliefId(999), other, UnknownBelief),
    ] {
        let change = RemoveSupport {
            belief_id,
            trace_id,
        };
        assert_eq!(
            sdk.preview_admin_change(&change).unwrap(),
            Rejected(reason.clone())
        );
        assert_eq!(
            sdk.apply_admin_change(&change, v).unwrap(),
            Rejected(reason)
        );
        assert_eq!(sdk.state_version().unwrap(), v);
        assert_eq!(sdk.db.total_changes(), writes);
    }
}

#[test]
fn remove_last_direct_support_from_merge() {
    let (_dir, sdk) = setup();
    let sources = pair(&sdk);
    let belief_id = merge(&sdk, &sources);
    let trace_id = traces(&sdk, "alice")[0];
    apply(
        &sdk,
        &[trace_id],
        vec![link(belief_id, &[trace_id], Stance::Support)],
    );
    let considered = || {
        sdk.db
            .query_row("SELECT considered_json FROM consolidation_state", [], |r| {
                r.get::<_, String>(0)
            })
            .unwrap()
    };
    let before = considered();
    assert_eq!(
        commit(
            &sdk,
            RemoveSupport {
                belief_id,
                trace_id
            }
        )
        .links,
        1
    );
    assert_eq!(sdk.list_belief_traces(belief_id).unwrap(), Some(vec![]));
    assert_eq!(sdk.belief_sources(belief_id).unwrap(), sources);
    assert_eq!(considered(), before);
}

fn counter_exception(sdk: &Psynive) -> (BeliefId, BeliefId) {
    let (original, rule) = exception::broad(sdk);
    exception::bundle(sdk, original);
    let answer = r#"{"statement":"Ask first when time is short."}"#;
    let Some(ConsolidationResult::Applied { created }) = step(sdk, &Fake::new(&[answer])) else {
        panic!("expected exception")
    };
    (rule, created[0])
}

#[test]
fn remove_recognized_exception_restores_opposition() {
    let (_dir, sdk) = setup();
    let (original, rule) = exception::broad(&sdk);
    let (source, exception) = exception::broad(&sdk);
    let ids = traces(&sdk, "alice");
    apply(
        &sdk,
        &ids,
        vec![
            link(original, &ids, Stance::Counter),
            link(source, &ids, Stance::Support),
        ],
    );
    assert_eq!(
        step(
            &sdk,
            &Fake::new(&[r#"{"narrower_conditions":true,"different_outcome":true}"#])
        ),
        Some(ConsolidationResult::Recognized { rule, exception })
    );
    let belief = |id| {
        sdk.list_beliefs("visitor")
            .unwrap()
            .into_iter()
            .find(|b| b.id == id)
            .unwrap()
    };
    let before = belief(exception);
    assert_eq!(belief(rule).status, BeliefStatus::Active);
    assert_eq!(sdk.belief_exception_of(exception).unwrap(), Some(rule));
    assert_eq!(
        commit(
            &sdk,
            RemoveException {
                belief_id: exception
            }
        ),
        AdminImpact {
            beliefs: vec![],
            links: 0,
            replacements: 0,
            exceptions: 1,
        }
    );
    assert_eq!(belief(rule).status, BeliefStatus::Hypothesis);
    assert_eq!(belief(exception), before);
    assert_eq!(sdk.belief_exception_of(exception).unwrap(), None);
    assert!(sdk.prepare_consolidation(&Cancel::new()).unwrap().is_none());
}

#[test]
fn removed_counter_exception_is_not_proposed_for_recognition() {
    let (_dir, sdk) = setup();
    let (rule, belief_id) = counter_exception(&sdk);
    assert_eq!(sdk.belief_exception_of(belief_id).unwrap(), Some(rule));
    commit(&sdk, RemoveException { belief_id });
    assert_eq!(sdk.belief_exception_of(belief_id).unwrap(), None);
    let ctx = super::context::context(&sdk, "visitor", "");
    let former = ctx.beliefs.iter().find(|b| b.id == belief_id).unwrap();
    assert_eq!(former.exception_of, None);
    assert!(sdk.prepare_consolidation(&Cancel::new()).unwrap().is_none());
}

#[test]
fn remove_exception_rejections() {
    let (_dir, sdk) = setup();
    let (rule, belief_id) = counter_exception(&sdk);
    let v = sdk.state_version().unwrap();
    for (id, reason) in [
        (rule, NoException),
        (BeliefId(999), UnknownBelief),
        (BeliefId(1), SeedBelief),
    ] {
        let change = RemoveException { belief_id: id };
        assert_eq!(
            sdk.preview_admin_change(&change).unwrap(),
            Rejected(reason.clone())
        );
        assert_eq!(
            sdk.apply_admin_change(&change, v).unwrap(),
            Rejected(reason)
        );
    }
    assert_eq!(
        sdk.apply_admin_change(&RemoveException { belief_id }, v - 1)
            .unwrap(),
        Rejected(StaleVersion {
            expected: v - 1,
            actual: v
        })
    );
    assert_eq!(sdk.state_version().unwrap(), v);
    assert_eq!(sdk.belief_exception_of(belief_id).unwrap(), Some(rule));
    assert!(sdk.list_admin_events().unwrap().is_empty());
}

#[test]
fn delete_either_exception_endpoint_counts_the_link() {
    for delete_rule in [true, false] {
        let (_dir, sdk) = setup();
        let (rule, exception) = counter_exception(&sdk);
        let gone = if delete_rule { rule } else { exception };
        assert_eq!(commit(&sdk, delete(gone)).exceptions, 1);
        assert_eq!(sdk.belief_exception_of(exception).unwrap(), None);
    }
}

#[test]
fn legacy_admin_event_defaults_to_zero_exceptions() {
    let (_dir, sdk) = setup();
    sdk.db
        .execute(
            "INSERT INTO admin_event(state_version, created_at, change_json) VALUES (1, 0, ?)",
            [r#"[{"DeleteBelief":{"belief_id":2}},{"beliefs":[2],"links":3,"replacements":1}]"#],
        )
        .unwrap();
    let events = sdk.list_admin_events().unwrap();
    assert_eq!(events[0].change, delete(BeliefId(2)));
    assert_eq!(
        events[0].impact,
        AdminImpact {
            beliefs: vec![BeliefId(2)],
            links: 3,
            replacements: 1,
            exceptions: 0
        }
    );
}

#[test]
fn remove_counter_recomputes_status_and_cascades_link_reads() {
    let (_dir, sdk) = setup();
    let belief_id = source(&sdk, "alice");
    let counters = traces(&sdk, "alice");
    apply(
        &sdk,
        &counters[..2],
        vec![link(belief_id, &counters[..2], Stance::Counter)],
    );
    let trace_id = counters[2];
    let input = sdk
        .list_traces("alice")
        .unwrap()
        .into_iter()
        .find(|t| t.trace_id == trace_id)
        .unwrap()
        .input_id;
    let proposal = Proposal {
        id: ProposalId::new(),
        base_version: sdk.state_version().unwrap(),
        reviewed_trace_ids: vec![trace_id],
        read_inputs: vec![input],
        operations: vec![link(belief_id, &[trace_id], Stance::Counter)],
    };
    assert!(matches!(
        sdk.apply_proposal(&proposal).unwrap(),
        ApplyOutcome::Applied { .. }
    ));
    let status = || {
        sdk.list_beliefs("alice")
            .unwrap()
            .into_iter()
            .find(|b| b.id == belief_id)
            .unwrap()
            .status
    };
    let sql = "SELECT count(*) FROM belief_trace_read_input WHERE belief_id = ? AND trace_id = ?";
    let reads = || {
        sdk.db
            .query_row(sql, [belief_id.0, trace_id.0], |row| row.get::<_, i64>(0))
            .unwrap()
    };
    assert_eq!(status(), BeliefStatus::Contested);
    assert_eq!(reads(), 1);
    let change = RemoveCounter {
        belief_id,
        trace_id,
    };
    let writes = sdk.db.total_changes();
    assert!(matches!(
        sdk.preview_admin_change(&change).unwrap(),
        Accepted { .. }
    ));
    assert_eq!(sdk.db.total_changes(), writes);
    assert_eq!(
        commit(&sdk, change),
        AdminImpact {
            beliefs: vec![],
            links: 1,
            replacements: 0,
            exceptions: 0,
        }
    );
    assert_eq!(reads(), 0);
    assert_eq!(status(), BeliefStatus::Active);
    let report = sdk
        .forget_execute("alice", &[input], &Cancel::new())
        .unwrap();
    assert_eq!((report.traces, report.beliefs, report.links), (1, 0, 0));
    assert_eq!(status(), BeliefStatus::Active);
}

#[test]
fn remove_counter_rejections_leave_state_unchanged() {
    let (_dir, sdk) = setup();
    let [origin_support, origin_counter, other] = traces(&sdk, "alice");
    let proposal = Proposal {
        id: ProposalId::new(),
        base_version: sdk.state_version().unwrap(),
        reviewed_trace_ids: vec![origin_support, origin_counter],
        read_inputs: vec![],
        operations: vec![Operation::CreateBelief {
            scope: ProposedScope::Partner,
            statement: "好み".into(),
            replaces: None,
            links: vec![
                Link {
                    trace_id: origin_support,
                    stance: Stance::Support,
                },
                Link {
                    trace_id: origin_counter,
                    stance: Stance::Counter,
                },
            ],
        }],
    };
    let ApplyOutcome::Applied { created } = sdk.apply_proposal(&proposal).unwrap() else {
        panic!("expected applied")
    };
    let id = created[0];
    let v = sdk.state_version().unwrap();
    let writes = sdk.db.total_changes();
    for (belief_id, trace_id, base, reason) in [
        (id, origin_counter, v, OriginCounter),
        (id, origin_support, v, NoCounter),
        (id, other, v, NoCounter),
        (BeliefId(1), other, v, NoCounter),
        (BeliefId(999), other, v, UnknownBelief),
        (
            id,
            origin_counter,
            v - 1,
            StaleVersion {
                expected: v - 1,
                actual: v,
            },
        ),
    ] {
        let change = RemoveCounter {
            belief_id,
            trace_id,
        };
        if base == v {
            assert_eq!(
                sdk.preview_admin_change(&change).unwrap(),
                Rejected(reason.clone())
            );
        }
        assert_eq!(
            sdk.apply_admin_change(&change, base).unwrap(),
            Rejected(reason)
        );
        assert_eq!(sdk.state_version().unwrap(), v);
        assert_eq!(sdk.db.total_changes(), writes);
    }
}

#[test]
fn remove_support_and_counter_allowed_on_fixed_and_revisable_seed() {
    let dir = tempdir().unwrap();
    let sdk = Psynive::open(dir.path()).unwrap();
    sdk.import_seed(&Seed {
        revisable_beliefs: vec!["先に候補を見せる".into()],
        ..seed()
    })
    .unwrap();
    let beliefs = sdk.list_beliefs("alice").unwrap();
    let fixed = beliefs[0].id;
    let revisable = beliefs[1].id;
    assert!(!beliefs[0].revisable && beliefs[1].revisable);

    let fixed_sup = traces(&sdk, "alice")[0];
    let fixed_ctr = traces(&sdk, "alice")[0];
    let rev_sup = traces(&sdk, "alice")[0];
    let rev_ctr = traces(&sdk, "alice");
    apply(
        &sdk,
        &[fixed_sup, fixed_ctr, rev_sup],
        vec![
            link(fixed, &[fixed_sup], Stance::Support),
            link(fixed, &[fixed_ctr], Stance::Counter),
            link(revisable, &[rev_sup], Stance::Support),
        ],
    );
    apply(
        &sdk,
        &rev_ctr,
        vec![link(revisable, &rev_ctr, Stance::Counter)],
    );

    let ctx_before = super::context::context(&sdk, "alice", "");
    assert!(ctx_before.withheld.contains(&revisable));
    assert!(!ctx_before.beliefs.iter().any(|b| b.id == revisable));

    // DeleteBelief on both seeds remains rejected.
    for id in [fixed, revisable] {
        assert_eq!(
            sdk.preview_admin_change(&delete(id)).unwrap(),
            Rejected(SeedBelief)
        );
    }

    assert_eq!(
        commit(
            &sdk,
            RemoveSupport {
                belief_id: fixed,
                trace_id: fixed_sup
            }
        )
        .links,
        1
    );
    assert_eq!(
        commit(
            &sdk,
            RemoveCounter {
                belief_id: fixed,
                trace_id: fixed_ctr
            }
        )
        .links,
        1
    );
    assert_eq!(
        commit(
            &sdk,
            RemoveSupport {
                belief_id: revisable,
                trace_id: rev_sup
            }
        )
        .links,
        1
    );
    assert_eq!(
        commit(
            &sdk,
            RemoveCounter {
                belief_id: revisable,
                trace_id: rev_ctr[0]
            }
        )
        .links,
        1
    );
    let ctx_after = super::context::context(&sdk, "alice", "");
    assert!(!ctx_after.withheld.contains(&revisable));
    assert!(ctx_after.beliefs.iter().any(|b| b.id == revisable));
    assert!(sdk.list_belief_traces(fixed).unwrap().unwrap().is_empty());
}

#[test]
fn remove_value_evidence_recomputes_level_and_cascades_reads() {
    let (_dir, sdk) = values::setup();
    let seed_level = sdk.list_values().unwrap()[0].level;
    // Alice and bob push quality up 2 units; carol and dan push quality down 2 units (tie -> Seed level).
    let up_a = values::evidence(&sdk, "alice", 0..3, Stance::Support);
    values::evidence(&sdk, "bob", 0..3, Stance::Support);
    let down_c = values::evidence(&sdk, "carol", 0..3, Stance::Counter);
    values::evidence(&sdk, "dan", 0..3, Stance::Counter);
    let quality = || {
        sdk.list_values()
            .unwrap()
            .into_iter()
            .find(|v| v.id == "quality")
            .unwrap()
    };
    assert_eq!(quality().level, seed_level);
    assert_eq!((quality().up_units, quality().down_units), (2, 2));

    // Add a tracked counter link with read_inputs, plus links to another value and a belief on the same trace.
    let frank_traces = traces(&sdk, "frank");
    let unreviewed = frank_traces[0];
    let belief_id = apply(
        &sdk,
        &[frank_traces[1]],
        vec![create(ProposedScope::Partner, "別件", &[frank_traces[1]])],
    )[0];
    let frank_input = sdk
        .list_traces("frank")
        .unwrap()
        .into_iter()
        .find(|t| t.trace_id == unreviewed)
        .unwrap()
        .input_id;
    let frank_other_input = sdk
        .list_traces("frank")
        .unwrap()
        .into_iter()
        .find(|t| t.trace_id == frank_traces[1])
        .unwrap()
        .input_id;
    let proposal = Proposal {
        id: ProposalId::new(),
        base_version: sdk.state_version().unwrap(),
        reviewed_trace_ids: vec![unreviewed],
        read_inputs: vec![frank_input, frank_other_input],
        operations: vec![
            Operation::LinkBelief {
                belief_id,
                links: vec![Link {
                    trace_id: unreviewed,
                    stance: Stance::Support,
                }],
            },
            Operation::LinkValue {
                value_id: "quality".into(),
                links: vec![Link {
                    trace_id: unreviewed,
                    stance: Stance::Counter,
                }],
            },
            Operation::LinkValue {
                value_id: "challenge".into(),
                links: vec![Link {
                    trace_id: unreviewed,
                    stance: Stance::Support,
                }],
            },
        ],
    };
    assert!(matches!(
        sdk.apply_proposal(&proposal).unwrap(),
        ApplyOutcome::Applied { .. }
    ));
    let read_count = |value_id: &str, trace_id: TraceId| {
        sdk.db
            .query_row(
                "SELECT count(*) FROM value_read_input WHERE value_id = ? AND trace_id = ?",
                rusqlite::params![value_id, trace_id.0],
                |row| row.get::<_, i64>(0),
            )
            .unwrap()
    };
    let belief_read_count = || {
        sdk.db
            .query_row(
                "SELECT count(*) FROM belief_trace_read_input WHERE belief_id = ? AND trace_id = ?",
                [belief_id.0, unreviewed.0],
                |row| row.get::<_, i64>(0),
            )
            .unwrap()
    };
    assert_eq!(read_count("quality", unreviewed), 2);
    assert_eq!(read_count("challenge", unreviewed), 2);
    assert_eq!(belief_read_count(), 2);

    // Removing the tracked counter link cascades only quality's read_inputs.
    let change = RemoveValueEvidence {
        value_id: "quality".into(),
        trace_id: unreviewed,
    };
    let writes = sdk.db.total_changes();
    assert!(matches!(
        sdk.preview_admin_change(&change).unwrap(),
        Accepted { .. }
    ));
    assert_eq!(sdk.db.total_changes(), writes);
    assert_eq!(
        commit(&sdk, change),
        AdminImpact {
            beliefs: vec![],
            links: 1,
            replacements: 0,
            exceptions: 0,
        }
    );
    assert_eq!(read_count("quality", unreviewed), 0);
    assert_eq!(read_count("challenge", unreviewed), 2);
    assert_eq!(belief_read_count(), 2);
    assert!(
        sdk.list_belief_traces(belief_id)
            .unwrap()
            .unwrap()
            .iter()
            .any(|t| t.trace_id == unreviewed && t.stance == Stance::Support)
    );
    assert!(
        sdk.list_traces("frank")
            .unwrap()
            .into_iter()
            .find(|t| t.trace_id == unreviewed)
            .unwrap()
            .reviewed_at
            .is_some()
    );
    // Re-linking the reviewed trace to quality via a new proposal is rejected.
    assert_eq!(
        sdk.apply_proposal(&Proposal {
            id: ProposalId::new(),
            base_version: sdk.state_version().unwrap(),
            reviewed_trace_ids: vec![unreviewed],
            read_inputs: vec![],
            operations: vec![Operation::LinkValue {
                value_id: "quality".into(),
                links: vec![Link {
                    trace_id: unreviewed,
                    stance: Stance::Counter,
                }],
            }],
        })
        .unwrap(),
        ApplyOutcome::Rejected(Rejection::AlreadyReviewed)
    );

    // Removing one counter link from carol breaks the tie -> quality moves up.
    commit(
        &sdk,
        RemoveValueEvidence {
            value_id: "quality".into(),
            trace_id: down_c.reviewed_trace_ids[0],
        },
    );
    assert_eq!((quality().up_units, quality().down_units), (2, 1));
    assert_ne!(quality().level, seed_level);
    assert_eq!(quality().level, LevelLabel::High);

    // Removing one support link from alice keeps bob and other partners intact.
    commit(
        &sdk,
        RemoveValueEvidence {
            value_id: "quality".into(),
            trace_id: up_a.reviewed_trace_ids[0],
        },
    );
    assert_eq!((quality().up_units, quality().down_units), (1, 1));
    assert_eq!(quality().level, seed_level);
}

#[test]
fn remove_value_evidence_rejections_leave_state_unchanged() {
    let (_dir, sdk) = values::setup();
    let other = traces(&sdk, "alice")[0];
    let linked = values::evidence(&sdk, "bob", 0..1, Stance::Support).reviewed_trace_ids[0];
    let v = sdk.state_version().unwrap();
    let writes = sdk.db.total_changes();
    for (value_id, trace_id, base, reason) in [
        ("missing", linked, v, UnknownValue),
        ("challenge", other, v, NoValueLink),
        ("quality", other, v, NoValueLink),
        (
            "quality",
            linked,
            v - 1,
            StaleVersion {
                expected: v - 1,
                actual: v,
            },
        ),
    ] {
        let change = RemoveValueEvidence {
            value_id: value_id.into(),
            trace_id,
        };
        if base == v {
            assert_eq!(
                sdk.preview_admin_change(&change).unwrap(),
                Rejected(reason.clone())
            );
        }
        assert_eq!(
            sdk.apply_admin_change(&change, base).unwrap(),
            Rejected(reason)
        );
        assert_eq!(sdk.state_version().unwrap(), v);
        assert_eq!(sdk.db.total_changes(), writes);
    }
}

#[test]
fn remove_counter_with_rule_sources_and_exceptions() {
    let (_dir, sdk) = setup();
    let (original, rule) = exception::broad(&sdk);
    let _sources = exception::bundle(&sdk, original);
    // Link the same counter traces directly to the rule as well.
    let shared_counters: Vec<_> = sdk
        .list_belief_traces(original)
        .unwrap()
        .unwrap()
        .into_iter()
        .filter(|t| t.stance == Stance::Counter)
        .map(|t| t.trace_id)
        .collect();
    let alice_reviewed = traces(&sdk, "alice")[0];
    apply(
        &sdk,
        &[alice_reviewed],
        vec![link(rule, &shared_counters, Stance::Counter)],
    );
    let answer = r#"{"statement":"Ask first when time is short."}"#;
    let Some(ConsolidationResult::Applied { created }) = step(&sdk, &Fake::new(&[answer])) else {
        panic!("expected exception")
    };
    let exc = created[0];
    assert_eq!(sdk.belief_exception_of(exc).unwrap(), Some(rule));

    // Removing a counter from the rule leaves the same counter on its source belief.
    commit(
        &sdk,
        RemoveCounter {
            belief_id: rule,
            trace_id: shared_counters[0],
        },
    );
    assert!(
        sdk.list_belief_traces(original)
            .unwrap()
            .unwrap()
            .iter()
            .any(|t| t.trace_id == shared_counters[0] && t.stance == Stance::Counter)
    );
    // The existing exception link remains intact.
    assert_eq!(sdk.belief_exception_of(exc).unwrap(), Some(rule));

    // Contest the exception itself, then remove a counter so it returns to Active and shields the rule.
    let exc_counters = traces(&sdk, "bob");
    apply(
        &sdk,
        &exc_counters,
        vec![link(exc, &exc_counters, Stance::Counter)],
    );
    let belief_status = |id| {
        sdk.list_beliefs("visitor")
            .unwrap()
            .into_iter()
            .find(|b| b.id == id)
            .unwrap()
            .status
    };
    assert_eq!(belief_status(exc), BeliefStatus::Contested);
    assert_eq!(belief_status(rule), BeliefStatus::Hypothesis);
    commit(
        &sdk,
        RemoveCounter {
            belief_id: exc,
            trace_id: exc_counters[0],
        },
    );
    assert_eq!(belief_status(exc), BeliefStatus::Active);
    assert_eq!(belief_status(rule), BeliefStatus::Active);
    assert_eq!(sdk.belief_exception_of(exc).unwrap(), Some(rule));
}

#[test]
fn remove_counter_and_value_evidence_invalidate_inflight_and_read_mixed_history() {
    let (_dir, sdk) = values::setup();
    let belief_id = source(&sdk, "alice");
    let c_trace = traces(&sdk, "alice")[0];
    apply(
        &sdk,
        &[c_trace],
        vec![link(belief_id, &[c_trace], Stance::Counter)],
    );
    let v_trace = values::evidence(&sdk, "bob", 0..1, Stance::Support).reviewed_trace_ids[0];
    let _pair = source(&sdk, "carol");

    // In-flight reflection invalidated by RemoveCounter.
    let pending_trace = traces(&sdk, "dan")[0];
    let PreparedReflection::Ready(material) = sdk
        .prepare_reflection("dan", 1_000_000, &Cancel::new())
        .unwrap()
        .unwrap()
    else {
        panic!("expected ready reflection material")
    };
    commit(
        &sdk,
        RemoveCounter {
            belief_id,
            trace_id: c_trace,
        },
    );
    let proposal = material.proposal(EMPTY).unwrap();
    assert!(matches!(
        sdk.apply_proposal(&proposal).unwrap(),
        ApplyOutcome::Rejected(Rejection::StaleVersion { .. })
    ));
    assert!(
        sdk.list_traces("dan")
            .unwrap()
            .into_iter()
            .find(|t| t.trace_id == pending_trace)
            .unwrap()
            .reviewed_at
            .is_none()
    );

    // In-flight consolidation invalidated by RemoveValueEvidence.
    let cons_material = sdk.prepare_consolidation(&Cancel::new()).unwrap().unwrap();
    commit(
        &sdk,
        RemoveValueEvidence {
            value_id: "quality".into(),
            trace_id: v_trace,
        },
    );
    assert!(matches!(
        sdk.apply_consolidation_reply(&cons_material, r#"{"create":[]}"#)
            .unwrap(),
        ConsolidationResult::Rejected(Rejection::StaleVersion { .. })
    ));

    // Legacy and new admin events coexist and all deserialize cleanly.
    sdk.db
        .execute(
            "INSERT INTO admin_event(state_version, created_at, change_json) VALUES (0, 0, ?)",
            [r#"[{"DeleteBelief":{"belief_id":99}},{"beliefs":[99],"links":1,"replacements":0}]"#],
        )
        .unwrap();
    let events = sdk.list_admin_events().unwrap();
    assert_eq!(events.len(), 3);
    assert_eq!(events[0].change, delete(BeliefId(99)));
    assert_eq!(events[0].impact.exceptions, 0);
    assert_eq!(
        events[1].change,
        RemoveCounter {
            belief_id,
            trace_id: c_trace,
        }
    );
    assert_eq!(
        events[2].change,
        RemoveValueEvidence {
            value_id: "quality".into(),
            trace_id: v_trace,
        }
    );
}
