use super::*;

#[test]
fn steps_change_levels_but_preserve_links_and_units() {
    for (steps, up, down) in [
        (0, Neutral, Neutral),
        (1, High, Low),
        (2, VeryHigh, VeryLow),
    ] {
        for (stance, units, level) in [(Support, (2, 0), up), (Counter, (0, 2), down)] {
            let (_dir, sdk) = with_shift_steps(0.5, 0.3, Rigidity::Preference, steps);
            evidence(&sdk, "a", 0..6, stance);
            assert_eq!(count(&sdk), 6);
            check(&sdk, units.0, units.1, level);
        }
    }
}

#[test]
fn two_steps_clamp_and_require_one_qualifying_direction() {
    for (priority, initial, up, down) in [
        (0.1, VeryLow, Neutral, VeryLow),
        (0.3, Low, High, VeryLow),
        (0.5, Neutral, VeryHigh, VeryLow),
        (0.7, High, VeryHigh, Low),
        (0.9, VeryHigh, VeryHigh, Neutral),
    ] {
        for (stance, expected) in [(Support, up), (Counter, down)] {
            let (_dir, sdk) = with_shift_steps(priority, 0.3, Rigidity::Preference, 2);
            let level = || sdk.list_values().unwrap()[0].level;
            evidence(&sdk, "a", 0..3, Support);
            evidence(&sdk, "b", 0..3, Counter);
            assert_eq!(level(), initial);
            evidence(&sdk, "c", 0..3, stance);
            assert_eq!(level(), expected);
            let opposite = if stance == Support { Counter } else { Support };
            evidence(&sdk, "d", 0..3, opposite);
            assert_eq!(level(), initial);
        }
    }
}

#[test]
fn forgetting_counterevidence_restores_the_two_step_shift() {
    let (_dir, sdk) = with_shift_steps(0.5, 0.3, Rigidity::Preference, 2);
    check(&sdk, 0, 0, Neutral);
    evidence(&sdk, "a", 0..3, Support);
    evidence(&sdk, "b", 0..3, Support);
    evidence(&sdk, "c", 0..3, Counter);
    check(&sdk, 2, 1, VeryHigh);
    let counters = evidence(&sdk, "b", 3..10, Counter);
    check(&sdk, 1, 3, VeryLow);
    let inputs: Vec<_> = sdk
        .list_traces("b")
        .unwrap()
        .iter()
        .filter(|t| counters.reviewed_trace_ids.contains(&t.trace_id))
        .map(|t| t.input_id)
        .collect();
    sdk.forget_execute("b", &inputs, &Cancel::new()).unwrap();
    check(&sdk, 2, 1, VeryHigh);
}

#[test]
fn context_shows_the_level_and_reflection_omits_it_and_the_steps() {
    let (_dir, sdk) = with_shift_steps(0.5, 0.3, Rigidity::Preference, 2);
    evidence(&sdk, "a", 0..6, Support);
    check(&sdk, 2, 0, VeryHigh);
    let turn = context(&sdk, "c", "");
    assert_eq!(turn.values[0].level, VeryHigh);
    let persona = sdk
        .seed()
        .unwrap()
        .into_persona(&sdk, |v| ContextValue {
            statement: v.statement,
            rigidity: v.rigidity,
            level: v.level,
        })
        .unwrap();
    assert_eq!(persona.values, turn.values);
    assert!(
        !serde_json::to_string(&persona)
            .unwrap()
            .contains("value_shift_steps")
    );

    record(&sdk, "c", 0);
    let PreparedReflection::Ready(material) = sdk
        .prepare_reflection("c", u32::MAX, &Cancel::new())
        .unwrap()
        .unwrap()
    else {
        panic!("expected reflection material")
    };
    let input = &material.request().input;
    assert!(!input.contains("value_shift_steps"));
    assert!(!input.contains("- level:"));
    assert!(input.contains(QUALITY));
}

#[test]
fn legacy_seed_matches_explicit_one_only() {
    let dir = tempdir().unwrap();
    let sdk = Psynive::open(dir.path()).unwrap();
    let legacy = r#"{"name":"Aoi","profile":"I listen.","beliefs":["Be kind."]}"#;
    let omitted: Seed = serde_json::from_str(legacy).unwrap();
    assert_eq!(omitted.value_shift_steps, 1);
    sdk.import_seed(&omitted).unwrap();
    sdk.db
        .execute("UPDATE persona SET seed_json = ?", [legacy])
        .unwrap();
    drop(sdk);
    let sdk = Psynive::open(dir.path()).unwrap();
    assert_eq!(sdk.seed().unwrap().value_shift_steps, 1);
    sdk.import_seed(&Seed {
        value_shift_steps: 1,
        ..omitted.clone()
    })
    .unwrap();
    assert!(matches!(
        sdk.import_seed(&Seed {
            value_shift_steps: 2,
            ..omitted
        }),
        Err(Error::SeedMismatch)
    ));
}

#[test]
fn invalid_steps_save_nothing_and_valid_steps_survive_reopening() {
    let dir = tempdir().unwrap();
    let sdk = Psynive::open(dir.path()).unwrap();
    let mut seed = seed();
    seed.value_shift_steps = 3;
    assert!(matches!(
        sdk.import_seed(&seed),
        Err(Error::Invalid("value_shift_steps"))
    ));
    assert!(matches!(sdk.seed(), Err(Error::SeedMissing)));
    assert!(sdk.list_beliefs("a").unwrap().is_empty());
    seed.value_shift_steps = 2;
    sdk.import_seed(&seed).unwrap();
    drop(sdk);
    assert_eq!(Psynive::open(dir.path()).unwrap().seed().unwrap(), seed);
}
