use super::*;
use LearningDirectionAction::{Clear, Reset, Set};
use LearningDirectionOutcome::{Accepted, StaleVersion};
use LearningDirectionSource::{Cleared, Override, Seed as FromSeed};
use std::time::Duration;

#[test]
fn validation_precedes_storage_and_seed_fit_only_grows_for_merge() {
    let dir = tempdir().unwrap();
    let sdk = Psynive::open(dir.path()).unwrap();
    let mut initial = seed();
    assert_eq!(initial.learning_direction, None);
    let plain = Psynive::seed_fit(&initial).unwrap();
    for bad in ["", " \n　", "a\0b", &"学".repeat(2001)] {
        initial.learning_direction = Some(bad.into());
        assert!(matches!(
            sdk.import_seed(&initial),
            Err(Error::Invalid("learning_direction"))
        ));
        assert!(matches!(
            Psynive::seed_fit(&initial),
            Err(Error::Invalid("learning_direction"))
        ));
        assert!(matches!(
            sdk.set_learning_direction(bad, 0),
            Err(Error::Invalid("learning_direction"))
        ));
    }
    let text = format!("{}\n🦀", "学".repeat(1998));
    initial.learning_direction = Some(text.clone());
    let directed = Psynive::seed_fit(&initial).unwrap();
    assert_eq!(directed.reflection_bytes, plain.reflection_bytes);
    let section = format!("\n## learning_direction\n\n```text\n{text}\n```\n");
    assert_eq!(
        directed.consolidation_bytes,
        plain.consolidation_bytes
            + section.len()
            + 1
            + include_str!("../prompts/consolidation_direction.md").len()
    );
    sdk.import_seed(&initial).unwrap();
    assert!(matches!(sdk.import_seed(&seed()), Err(Error::SeedMismatch)));
    assert_eq!(
        sdk.effective_learning_direction().unwrap(),
        EffectiveLearningDirection {
            statement: Some(text.clone()),
            source: FromSeed,
            revision: 0,
            updated_at: None,
            state_version: 0,
        }
    );
    // An explicit override identical to the seed is still a change.
    assert_eq!(
        sdk.set_learning_direction(&text, 0).unwrap(),
        Accepted {
            state_version: 1,
            revision: 1,
            changed: true,
        }
    );
    assert_eq!(sdk.effective_learning_direction().unwrap().source, Override);
    assert_eq!(sdk.seed().unwrap(), initial);
}

#[test]
fn stored_choice_controls_idempotency_and_text_free_history() {
    let (dir, sdk) = setup();
    let accepted = |version, changed| Accepted {
        state_version: version,
        revision: version,
        changed,
    };
    assert_eq!(sdk.reset_learning_direction(0).unwrap(), accepted(0, false));
    assert_eq!(sdk.clear_learning_direction(0).unwrap(), accepted(1, true));
    assert_eq!(sdk.clear_learning_direction(1).unwrap(), accepted(1, false));
    assert_eq!(sdk.effective_learning_direction().unwrap().source, Cleared);
    assert_eq!(
        sdk.set_learning_direction("Private", 1).unwrap(),
        accepted(2, true)
    );
    let before = sdk.effective_learning_direction().unwrap();
    assert_eq!(
        sdk.set_learning_direction("Private", 1).unwrap(),
        StaleVersion {
            expected: 1,
            actual: 2
        }
    );
    assert_eq!(
        sdk.set_learning_direction("Private", 2).unwrap(),
        accepted(2, false)
    );
    assert_eq!(sdk.effective_learning_direction().unwrap(), before);
    assert_eq!(
        context::context(&sdk, "alice", "")
            .learning_direction
            .as_deref(),
        Some("Private")
    );
    assert_eq!(sdk.reset_learning_direction(2).unwrap(), accepted(3, true));
    drop(sdk);
    let sdk = Psynive::open(dir.path()).unwrap();
    let reset = sdk.effective_learning_direction().unwrap();
    assert_eq!(
        (reset.source, reset.revision, reset.statement),
        (FromSeed, 3, None)
    );
    assert_eq!(
        sdk.set_learning_direction("New", 3).unwrap(),
        accepted(4, true)
    );
    let events = sdk.list_learning_direction_events().unwrap();
    assert_eq!(events.len(), 4);
    for (index, action) in [Clear, Set, Reset, Set].into_iter().enumerate() {
        let event = events[index];
        assert_eq!(event.action, action);
        assert_eq!(event.state_version, index as u64 + 1);
        assert_eq!(event.revision, event.state_version);
    }
    assert_eq!(reset.updated_at, Some(events[2].created_at));
    assert_eq!(
        sdk.effective_learning_direction().unwrap().updated_at,
        Some(events[3].created_at)
    );
    assert_eq!(
        sdk.db
            .prepare("SELECT * FROM learning_direction_event")
            .unwrap()
            .column_names()
            .collect::<Vec<_>>(),
        ["state_version", "created_at", "action", "revision"]
    );
    assert!(sdk.list_admin_events().unwrap().is_empty());
    assert_eq!(sdk.evolution_event_count().unwrap(), 0);
}

#[test]
fn audit_failure_rolls_back_the_choice_version_and_merge_attempts() {
    let (_dir, sdk) = setup();
    sdk.db
        .execute_batch(
            "INSERT INTO consolidation_truncation VALUES
         ('merge','m',1), ('exception','e',1), ('recognition','r',1);
         CREATE TRIGGER fail BEFORE INSERT ON learning_direction_event
         BEGIN SELECT RAISE(ABORT, 'fail'); END;",
        )
        .unwrap();
    let kinds = || {
        sdk.db
            .query_row(
                "SELECT group_concat(kind ORDER BY kind) FROM consolidation_truncation",
                [],
                |row| row.get::<_, String>(0),
            )
            .unwrap()
    };
    let before = sdk.effective_learning_direction().unwrap();
    assert!(matches!(
        sdk.set_learning_direction("New", 0),
        Err(Error::Sqlite(_))
    ));
    assert_eq!(sdk.effective_learning_direction().unwrap(), before);
    assert!(sdk.list_learning_direction_events().unwrap().is_empty());
    sdk.db.execute_batch("DROP TRIGGER fail").unwrap();
    assert!(matches!(
        sdk.reset_learning_direction(0).unwrap(),
        Accepted { changed: false, .. }
    ));
    assert_eq!(kinds(), "exception,merge,recognition");
    assert!(matches!(
        sdk.set_learning_direction("New", 0).unwrap(),
        Accepted { changed: true, .. }
    ));
    assert_eq!(kinds(), "exception,recognition");
}

#[test]
fn merge_checks_live_material_but_never_reopens_considered_candidates() {
    let (_dir, sdk) = setup();
    consolidation::pair(&sdk);
    let c = &Cancel::new();
    let prepare = || sdk.prepare_consolidation(c).unwrap().unwrap();
    let original = prepare();
    let version = original.base_version();
    assert!(matches!(
        sdk.set_learning_direction("Practice", version).unwrap(),
        Accepted { revision: 1, .. }
    ));
    let none = r#"{"create":[]}"#;
    assert!(matches!(
        sdk.apply_consolidation_reply(&original, none).unwrap(),
        ConsolidationResult::Rejected(Rejection::StaleVersion { .. })
    ));
    let m = prepare();
    assert!(
        m.request()
            .input
            .contains("## learning_direction\n\n```text\nPractice\n```")
    );
    // Isolate the material check from the version guard.
    sdk.db
        .execute(
            "UPDATE learning_direction_override SET statement = 'Changed'",
            [],
        )
        .unwrap();
    assert_eq!(
        sdk.apply_consolidation_reply(&m, none).unwrap(),
        ConsolidationResult::Rejected(Rejection::StaleMaterial)
    );
    let current = prepare();
    let AcquireConsolidation::Acquired(lease) = sdk
        .acquire_consolidation_lease(u32::MAX, Duration::from_secs(90), c)
        .unwrap()
    else {
        panic!("expected a merge lease")
    };
    assert_eq!(lease.material(), &current);
    let change = AdminChange::DeleteBelief {
        belief_id: BeliefId(1),
    };
    let (_, confirmation) = sdk.preview_admin_change_checked(&change).unwrap();
    assert!(matches!(
        sdk.apply_admin_change_checked(&change, confirmation),
        Err(Error::Leased)
    ));
    assert!(matches!(
        sdk.clear_learning_direction(version + 1),
        Err(Error::Leased)
    ));
    sdk.commit_consolidation_lease(&lease, &LeaseOutcome::Aborted, "test")
        .unwrap();
    assert_eq!(
        sdk.apply_consolidation_reply(&current, none).unwrap(),
        ConsolidationResult::NoProposal
    );
    let cache = || {
        sdk.db
            .query_row("SELECT considered_json FROM consolidation_state", [], |r| {
                r.get::<_, String>(0)
            })
            .unwrap()
    };
    let considered = cache();
    assert!(!considered.contains("Changed"));
    let beliefs = sdk.list_beliefs("alice").unwrap();
    assert!(matches!(
        sdk.clear_learning_direction(version + 1).unwrap(),
        Accepted { revision: 2, .. }
    ));
    assert_eq!(cache(), considered);
    assert!(sdk.prepare_consolidation(c).unwrap().is_none());
    assert_eq!(sdk.list_beliefs("alice").unwrap(), beliefs);
}

#[test]
fn seed_template_and_persona_reset_keep_only_the_initial_direction() {
    let dir = tempdir().unwrap();
    let home = Home::resolve(Some(dir.path())).unwrap();
    let cancel = &Cancel::new();
    let initial = Seed {
        learning_direction: Some("Seed".into()),
        ..seed()
    };
    let persona = Persona::create(&home, "aoi", &initial, &[], None, cancel).unwrap();
    persona
        .operate(|sdk| {
            assert!(matches!(
                sdk.set_learning_direction("Private", 0)?,
                Accepted { .. }
            ));
            assert_eq!(sdk.seed_template(cancel)?.seed, initial);
            Ok(())
        })
        .unwrap();
    Persona::reset(&home, "aoi", ResetOptions::default(), cancel).unwrap();
    persona
        .operate(|sdk| {
            assert_eq!(
                sdk.effective_learning_direction()?,
                EffectiveLearningDirection {
                    state_version: 0,
                    statement: initial.learning_direction,
                    source: FromSeed,
                    revision: 0,
                    updated_at: None,
                }
            );
            assert!(sdk.list_learning_direction_events()?.is_empty());
            Ok(())
        })
        .unwrap();
}

#[test]
fn overwriting_clearing_and_resetting_scrub_replaced_text_from_the_wal() {
    let (dir, sdk) = setup();
    let wal = dir.path().join("persona.db-wal");
    let contains = |text: &str| {
        std::fs::read(&wal)
            .unwrap()
            .windows(text.len())
            .any(|bytes| bytes == text.as_bytes())
    };
    for (index, secret) in ["overwritten-private", "cleared-private", "reset-private"]
        .into_iter()
        .enumerate()
    {
        let base = sdk.state_version().unwrap();
        assert!(matches!(
            sdk.set_learning_direction(secret, base).unwrap(),
            Accepted { changed: true, .. }
        ));
        // Force the current statement into a WAL frame before replacing it.
        sdk.db
            .execute(
                "UPDATE learning_direction_override SET updated_at = updated_at + 1",
                [],
            )
            .unwrap();
        assert!(contains(secret));
        let outcome = match index {
            0 => sdk.set_learning_direction("replacement", base + 1),
            1 => sdk.clear_learning_direction(base + 1),
            _ => sdk.reset_learning_direction(base + 1),
        }
        .unwrap();
        assert!(matches!(outcome, Accepted { changed: true, .. }));
        assert!(!contains(secret));
    }
}
