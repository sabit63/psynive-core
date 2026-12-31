use super::*;
use serde_json::json;
use std::fs;

fn assert_persona_entries(home: &Home, expected: &[&str]) {
    let mut names: Vec<_> = home
        .dir()
        .join("personas")
        .read_dir()
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort_unstable();
    assert_eq!(names, expected);
}

#[test]
fn creation_publishes_seed_and_background_together_and_releases_lock() {
    let root = tempdir().unwrap();
    let home = Home::resolve(Some(root.path())).unwrap();
    let dir = home.persona_dir("aoi").unwrap();
    let c = Cancel::new();
    let doc = NewBackground {
        scope: BeliefScope::Partner("alice".into()),
        text: "ORBIT782".into(),
        occurred_at: Some(42),
    };
    let persona = Persona::create(&home, "aoi", &seed(), &[doc], None, &c).unwrap();
    assert_eq!(persona.dir(), dir);
    assert_eq!(persona.operate(Psynive::seed).unwrap(), seed());
    drop(Psynive::open(&dir).unwrap());
    let docs = persona
        .operate(|sdk| {
            sdk.record_utterance(
                &UtteranceInput {
                    text: "ORBIT782".into(),
                    occurred_at: 44,
                    ..utterance("alice")
                },
                &c,
            )?;
            Ok(context::context(sdk, "alice", "ORBIT782").background)
        })
        .unwrap();
    assert_eq!(docs.len(), 1);
    assert_eq!(docs[0].scope, BeliefScope::Partner("alice".into()));
    assert_eq!(docs[0].text, "ORBIT782");
    assert_eq!(docs[0].occurred_at, Some(42));
    assert!(Persona::create(&home, "aoi", &seed(), &[], None, &c).is_err());
    assert_persona_entries(&home, &[".aoi.lock", "aoi"]);
    let traces = persona.operate(|sdk| sdk.list_traces("alice")).unwrap();
    assert_eq!(traces.len(), 1);
    assert_eq!(traces[0].occurred_at, 44);
}

#[test]
fn creation_refuses_empty_directory_and_cleans_up_partial_import() {
    let root = tempdir().unwrap();
    let home = Home::resolve(Some(root.path())).unwrap();
    let dir = home.persona_dir("aoi").unwrap();
    let c = Cancel::new();
    fs::create_dir_all(&dir).unwrap();
    assert!(Persona::create(&home, "aoi", &seed(), &[], None, &c).is_err());
    fs::remove_dir(&dir).unwrap();
    let doc = |scope| NewBackground {
        scope,
        text: "material".into(),
        occurred_at: None,
    };
    let docs = [
        doc(BeliefScope::Global),
        doc(BeliefScope::Partner("bad id".into())),
    ];
    assert!(matches!(
        Persona::create(&home, "aoi", &seed(), &docs, None, &c),
        Err(Error::Invalid(_))
    ));
    assert_eq!(home.dir().join("personas").read_dir().unwrap().count(), 0);
    c.cancel();
    assert!(Persona::create(&home, "aoi", &seed(), &[], None, &c).is_err());
    assert_eq!(home.dir().join("personas").read_dir().unwrap().count(), 0);
}

#[test]
fn creation_publishes_models_and_rejects_non_objects() {
    let root = tempdir().unwrap();
    let home = Home::resolve(Some(root.path())).unwrap();
    let dir = home.persona_dir("aoi").unwrap();
    let bytes = br#"{"reflection":{"enabled":false}}"#;
    Persona::create(&home, "aoi", &seed(), &[], Some(bytes), &Cancel::new()).unwrap();
    assert_eq!(fs::read(dir.join("models.json")).unwrap(), bytes);
    assert!(
        Persona::open(&home, "aoi")
            .unwrap()
            .learner(Learning::Reflection, &|_| panic!())
            .unwrap()
            .is_none()
    );

    for (index, invalid) in [b"[]".as_slice(), b"not json"].into_iter().enumerate() {
        let id = format!("invalid-{index}");
        let invalid_dir = home.persona_dir(&id).unwrap();
        assert!(Persona::create(&home, &id, &seed(), &[], Some(invalid), &Cancel::new()).is_err());
        assert!(!invalid_dir.exists());
    }
}

#[test]
fn opening_recovers_a_hot_rollback_journal() {
    let (_root, home, sdk) = setup_persona();
    drop(sdk);
    let dir = home.persona_dir("aoi").unwrap();
    let path = dir.join("persona.db");
    let journal = dir.join("persona.db-journal");

    // Capture both files after SQLite spills uncommitted changes to disk.
    let db = Connection::open(&path).unwrap();
    db.execute_batch("PRAGMA journal_mode = DELETE; BEGIN IMMEDIATE; DELETE FROM persona;")
        .unwrap();
    db.cache_flush().unwrap();
    let dirty = fs::read(&path).unwrap();
    let undo = fs::read(&journal).unwrap();
    drop(db);
    fs::write(&path, dirty).unwrap();
    fs::write(&journal, undo).unwrap();

    let persona = Persona::open(&home, "aoi").unwrap();
    assert!(!journal.exists());
    assert_eq!(persona.operate(Psynive::seed).unwrap(), seed());
}

fn leave_hot_rollback_journal(dir: &std::path::Path) {
    let path = dir.join("persona.db");
    let journal = dir.join("persona.db-journal");
    let db = Connection::open(&path).unwrap();
    db.execute_batch("PRAGMA journal_mode = DELETE; BEGIN IMMEDIATE; DELETE FROM persona;")
        .unwrap();
    db.cache_flush().unwrap();
    let dirty = fs::read(&path).unwrap();
    let undo = fs::read(&journal).unwrap();
    drop(db);
    fs::write(&path, dirty).unwrap();
    fs::write(&journal, undo).unwrap();
}

#[test]
fn force_delete_recovers_hot_journal_and_rejects_shared_personas() {
    let (_root, home, sdk) = setup_persona();
    drop(sdk);
    let dir = home.persona_dir("aoi").unwrap();
    leave_hot_rollback_journal(&dir);
    Persona::delete(&home, "aoi", true).unwrap();
    assert!(!dir.exists());

    let root = tempdir().unwrap();
    let home = Home::resolve(Some(root.path())).unwrap();
    let dir = home.persona_dir("shared").unwrap();
    let core = std::sync::Arc::new(Core::open(root.path().join("host.db")).unwrap());
    let shared = SharedPersona::open(&dir, core).unwrap();
    shared.import_seed(&seed()).unwrap();
    drop(shared);
    leave_hot_rollback_journal(&dir);

    assert!(matches!(
        Persona::delete(&home, "shared", true),
        Err(Error::UnsupportedSchema { .. })
    ));
    assert!(dir.is_dir());
}

#[test]
fn opening_accepts_a_clean_read_only_persona_database() {
    let (_root, home, sdk) = setup_persona();
    drop(sdk);
    let path = home.persona_dir("aoi").unwrap().join("persona.db");
    let original = fs::metadata(&path).unwrap().permissions();
    let mut permissions = original.clone();
    permissions.set_readonly(true);
    fs::set_permissions(&path, permissions).unwrap();
    let result = Persona::open(&home, "aoi");
    fs::set_permissions(&path, original).unwrap();
    result.unwrap();
}

#[test]
fn persona_database_uses_secure_delete() {
    let (_dir, sdk) = setup();
    let mode: i64 = sdk
        .db
        .pragma_query_value(None, "secure_delete", |r| r.get(0))
        .unwrap();
    assert_eq!(mode, 1);
}

#[test]
fn opening_only_reads_the_seed_and_operations_require_an_existing_database() {
    let root = tempdir().unwrap();
    let home = Home::resolve(Some(root.path())).unwrap();
    let dir = home.persona_dir("aoi").unwrap();
    let missing = || {
        assert!(matches!(
            Persona::open(&home, "aoi"),
            Err(Error::SeedMissing)
        ));
    };
    assert!(matches!(
        Persona::open(&home, "aoi"),
        Err(Error::PersonaMissing)
    ));
    assert!(!dir.exists());
    fs::create_dir_all(&dir).unwrap();
    missing();
    assert_eq!(dir.read_dir().unwrap().count(), 0);
    let sdk = Psynive::open(&dir).unwrap();
    missing();
    sdk.import_seed(&seed()).unwrap();
    let persona = Persona::open(&home, "aoi").unwrap();
    assert!(persona.operate(Psynive::seed).unwrap_err().is_in_use());
    drop(sdk);
    fs::remove_file(dir.join("persona.db")).unwrap();
    assert!(matches!(
        persona.operate(Psynive::seed),
        Err(Error::SeedMissing)
    ));
    assert!(!dir.join("persona.db").exists());
}

#[test]
fn learner_only_reads_settings_until_a_step() {
    let (_root, home, sdk) = setup_persona();
    let persona = Persona::open(&home, "aoi").unwrap();
    drop(sdk);
    fs::remove_file(persona.dir().join("persona.db")).unwrap();
    let path = persona.dir().join("models.json");
    let disabled = || {
        assert!(
            persona
                .learner(Learning::Reflection, &|_| panic!())
                .unwrap()
                .is_none()
        )
    };
    disabled();
    for config in [
        json!({"vector":42}),
        json!({"reflection":null}),
        json!({"reflection":{"enabled":false}}),
    ] {
        fs::write(&path, config.to_string()).unwrap();
        disabled();
    }
    assert!(!persona.dir().join("persona.db").exists());
}

#[test]
fn reflection_is_idle_and_bad_vector_only_warns_for_knowledge() {
    let (_root, home, sdk) = setup_persona();
    let persona = Persona::open(&home, "aoi").unwrap();
    let config = json!({
        "reflection":{"enabled":true,"provider":"anthropic","model":"one","api_key_env":"REFLECT","input_limit_bytes":64000,"timeout_secs":90},
        "knowledge":{"enabled":true,"model":"gpt-6-luna"},
        "vector":{"enabled":true}
    });
    fs::write(persona.dir().join("models.json"), config.to_string()).unwrap();
    let learner = persona
        .learner(Learning::Reflection, &|name| {
            (name == "REFLECT").then(|| "fake".into())
        })
        .unwrap()
        .unwrap();
    assert!(learner.warning().is_none());
    let knowledge = persona
        .learner(
            Learning::Knowledge {
                partner_id: "alice",
            },
            &|_| Some("fake".into()),
        )
        .unwrap()
        .unwrap();
    assert!(matches!(knowledge.warning(), Some(Error::Json(_))));
    drop(sdk);
    for _ in 0..2 {
        assert!(matches!(
            learner.step(&Cancel::new()).unwrap(),
            LearnStep::Idle
        ));
        drop(Psynive::open(persona.dir()).unwrap());
    }
}

#[test]
fn missing_or_empty_memory_blocks_new_and_existing_handles_without_recreation() {
    let root = tempdir().unwrap();
    let home = Home::resolve(Some(root.path())).unwrap();
    let dir = home.persona_dir("aoi").unwrap();
    let cancel = Cancel::new();
    Persona::create(&home, "aoi", &seed(), &[], None, &cancel).unwrap();
    let persona = Persona::open(&home, "aoi").unwrap();
    let memory = dir.join("memory.db");
    let lock = dir.join("memory.db.lock");
    fs::remove_file(&lock).unwrap();
    fs::write(&memory, []).unwrap();
    for expected in [Some(0), None] {
        if expected.is_none() {
            fs::remove_file(&memory).unwrap();
        }
        let unchanged = || {
            assert_eq!(memory.try_exists().unwrap(), expected.is_some());
            if let Some(len) = expected {
                assert_eq!(memory.metadata().unwrap().len(), len);
            }
            assert!(!lock.try_exists().unwrap());
        };
        assert!(matches!(
            Persona::open(&home, "aoi"),
            Err(Error::MemoryMissing)
        ));
        unchanged();
        assert!(matches!(
            persona.operate(Psynive::seed),
            Err(Error::MemoryMissing)
        ));
        unchanged();
    }
}

#[test]
fn memory_db_must_be_a_nonempty_file() {
    let root = tempdir().unwrap();
    let home = Home::resolve(Some(root.path())).unwrap();
    let dir = home.persona_dir("aoi").unwrap();
    Persona::create(&home, "aoi", &seed(), &[], None, &Cancel::new()).unwrap();
    let memory = dir.join("memory.db");
    fs::remove_file(&memory).unwrap();
    fs::create_dir(&memory).unwrap();
    assert!(matches!(
        Persona::open(&home, "aoi"),
        Err(Error::MemoryMissing)
    ));
    fs::remove_dir(&memory).unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(dir.join("absent.db"), &memory).unwrap();
        assert!(matches!(
            Persona::open(&home, "aoi"),
            Err(Error::MemoryMissing)
        ));
        assert!(!dir.join("absent.db").try_exists().unwrap());
    }
}

#[test]
fn unknown_seed_fields_fail_before_import_fit_or_publication() {
    let root = tempdir().unwrap();
    let home = Home::resolve(Some(root.path())).unwrap();
    let dir = home.persona_dir("aoi").unwrap();
    let source = json!({
        "name":"Aoi", "profile":"Hello", "beliefs":[],
        "traits":[{"id":"calm","label":"Calm","baseline":0.6}],
        "values":[{"id":"care","statement":"Care","rigidity":"preference","priority":0.5}]
    });
    let publish = |json| -> Result<Seed> {
        let seed: Seed = serde_json::from_value(json)?;
        Psynive::seed_fit(&seed)?;
        Persona::create(&home, "aoi", &seed, &[], None, &Cancel::new())?;
        Ok(seed)
    };
    for (path, key) in [
        ("", "revisable_belief"),
        ("/traits/0", "descripton"),
        ("/values/0", "prioritiy"),
    ] {
        let mut invalid = source.clone();
        invalid.pointer_mut(path).unwrap()[key] = json!("typo");
        let error = publish(invalid).unwrap_err();
        assert!(
            error
                .to_string()
                .contains(&format!("unknown field `{key}`"))
        );
        assert!(!dir.exists());
    }
    let seed = publish(source).unwrap();
    assert!(seed.traits[0].description.is_empty());
    assert!(seed.revisable_beliefs.is_empty());
    assert!(seed.voice.is_null());
    assert_eq!(seed.value_shift_steps, 1);
    let reopened = Persona::open(&home, "aoi").unwrap();
    assert_eq!(reopened.operate(Psynive::seed).unwrap(), seed);
}

#[test]
fn homes_and_ids_isolate_the_same_partner_and_session() {
    let root = tempdir().unwrap();
    let first = Home::resolve(Some(&root.path().join("first"))).unwrap();
    let second = Home::resolve(Some(&root.path().join("second"))).unwrap();
    let cancel = Cancel::new();
    let targets = [(&first, "aoi"), (&first, "aoi-2"), (&second, "aoi")];
    for (n, (home, id)) in targets.into_iter().enumerate() {
        let persona = Persona::create(home, id, &seed(), &[], None, &cancel).unwrap();
        persona
            .operate(|sdk| {
                sdk.record_utterance(
                    &UtteranceInput {
                        session_id: "same".into(),
                        occurred_at: n as i64,
                        ..utterance("rei")
                    },
                    &cancel,
                )
            })
            .unwrap();
    }
    for (n, (home, id)) in targets.into_iter().enumerate() {
        let traces = Persona::open(home, id)
            .unwrap()
            .operate(|sdk| sdk.list_traces("rei"))
            .unwrap();
        assert_eq!(traces.len(), 1);
        assert_eq!(traces[0].occurred_at, n as i64);
    }
}

#[test]
fn invalid_ids_and_missing_personas_leave_home_absent() {
    let root = tempdir().unwrap();
    let home = Home::resolve(Some(&root.path().join("home"))).unwrap();
    for id in [
        "",
        "_a",
        "-a",
        "--",
        "../a",
        "a/b",
        "A",
        "あ",
        &"a".repeat(41),
    ] {
        assert!(matches!(
            Persona::create(&home, id, &seed(), &[], None, &Cancel::new()),
            Err(Error::Invalid("persona_id"))
        ));
        assert!(matches!(
            Persona::open(&home, id),
            Err(Error::Invalid("persona_id"))
        ));
    }
    assert!(home.persona_dir(&"0".repeat(40)).is_ok());
    assert!(matches!(
        Persona::open(&home, "aoi"),
        Err(Error::PersonaMissing)
    ));
    assert!(home.list().unwrap().is_empty());
    assert!(!home.dir().exists());
}

#[test]
fn listing_ignores_staging_and_does_not_lock_memory() {
    let (root, home, sdk) = setup_persona();
    assert_eq!(home.list().unwrap()[0].name.as_ref().unwrap(), &seed().name);
    drop(sdk);
    fs::rename(
        home.persona_dir("aoi").unwrap(),
        root.path().join("personas/.tmp123"),
    )
    .unwrap();
    assert!(home.list().unwrap().is_empty());
    assert!(matches!(
        Persona::open(&home, ".tmp123"),
        Err(Error::Invalid("persona_id"))
    ));
}

#[test]
fn racing_creations_publish_once_and_leave_no_staging_directory() {
    let root = tempdir().unwrap();
    let home = Home::resolve(Some(root.path())).unwrap();
    let barrier = std::sync::Barrier::new(2);
    let create = || {
        barrier.wait();
        Persona::create(&home, "aoi", &seed(), &[], None, &Cancel::new()).is_ok()
    };
    std::thread::scope(|scope| {
        let other = scope.spawn(create);
        assert_ne!(create(), other.join().unwrap());
    });
    assert_persona_entries(&home, &[".aoi.lock", "aoi"]);
    assert_eq!(
        Persona::open(&home, "aoi")
            .unwrap()
            .operate(Psynive::seed)
            .unwrap(),
        seed()
    );
}

#[cfg(unix)]
#[test]
fn private_directories_preserve_existing_permissions() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempdir().unwrap();
    let home = Home::resolve(Some(&root.path().join("home"))).unwrap();
    let persona = Persona::create(&home, "aoi", &seed(), &[], None, &Cancel::new()).unwrap();
    let parent = home.dir().join("personas");
    for dir in [home.dir(), &parent, persona.dir()] {
        assert_eq!(dir.metadata().unwrap().permissions().mode() & 0o777, 0o700);
    }
    fs::set_permissions(home.dir(), fs::Permissions::from_mode(0o750)).unwrap();
    Persona::create(&home, "other", &seed(), &[], None, &Cancel::new()).unwrap();
    assert_eq!(
        home.dir().metadata().unwrap().permissions().mode() & 0o777,
        0o750
    );
}

#[test]
fn delete_frees_the_id_and_preview_leaves_files_untouched() {
    let (_root, home, sdk) = setup_persona();
    drop(sdk);
    let dir = home.persona_dir("aoi").unwrap();
    fs::remove_file(dir.join("memory.db.lock")).unwrap();
    let snapshot = || {
        dir.read_dir()
            .unwrap()
            .map(|entry| {
                let entry = entry.unwrap();
                (entry.file_name(), fs::read(entry.path()).unwrap())
            })
            .collect::<std::collections::BTreeMap<_, _>>()
    };
    let before = snapshot();
    let preview = Persona::preview(&home, "aoi").unwrap();
    assert_eq!(preview.id, "aoi");
    assert_eq!(preview.dir, dir);
    assert_eq!(preview.seed_name.unwrap(), seed().name);
    assert!(!preview.is_symlink && !preview.has_models_json);
    assert_eq!(snapshot(), before);
    assert!(
        !Persona::delete(&home, "aoi", false)
            .unwrap()
            .removed_symlink
    );
    assert!(!dir.exists());
    assert_persona_entries(&home, &[".aoi.lock"]);
    assert!(home.list().unwrap().is_empty());
    let c = Cancel::new();
    for id in ["aoi", "../bad"] {
        for err in [
            Persona::preview(&home, id).unwrap_err(),
            Persona::delete(&home, id, true).unwrap_err(),
            Persona::reset(&home, id, ResetOptions::default(), &c).unwrap_err(),
        ] {
            if id == "aoi" {
                assert!(matches!(err, Error::PersonaMissing));
            } else {
                assert!(matches!(err, Error::Invalid("persona_id")));
            }
        }
    }
    Persona::create(&home, "aoi", &seed(), &[], None, &c).unwrap();
}

#[test]
fn delete_accepts_damaged_folders_and_stray_files() {
    for file in ["memory.db", "persona.db", "both", "empty", "file"] {
        let (_root, home, sdk) = setup_persona();
        drop(sdk);
        let dir = home.persona_dir("aoi").unwrap();
        match file {
            "empty" | "file" => {
                fs::remove_dir_all(&dir).unwrap();
                if file == "empty" {
                    fs::create_dir(&dir).unwrap();
                } else {
                    fs::write(&dir, "stray").unwrap();
                }
            }
            "both" => {
                fs::write(dir.join("memory.db"), "bad").unwrap();
                fs::write(dir.join("persona.db"), "bad").unwrap();
            }
            name => fs::remove_file(dir.join(name)).unwrap(),
        }
        let reason = Persona::preview(&home, "aoi")
            .unwrap()
            .seed_name
            .unwrap_err();
        assert_eq!(home.list().unwrap()[0].name, Err(reason));
        Persona::delete(&home, "aoi", false).unwrap();
        assert!(!dir.exists());
    }
}

fn acquire(sdk: &Psynive) {
    let c = Cancel::new();
    sdk.record_utterance(&utterance("alice"), &c).unwrap();
    assert!(matches!(
        sdk.acquire_reflection_lease(u32::MAX, Duration::from_secs(300), &c)
            .unwrap(),
        AcquireReflection::Acquired(_)
    ));
}

#[cfg(unix)]
#[test]
fn links_respect_locks_and_leases_but_only_the_link_is_removed() {
    use std::os::unix::fs::symlink;
    let (_root, home, sdk) = setup_persona();
    let link = home.persona_dir("alias").unwrap();
    let dir = home.persona_dir("aoi").unwrap();
    symlink(&dir, &link).unwrap();
    assert!(Persona::preview(&home, "alias").unwrap().is_symlink);
    assert!(
        Persona::delete(&home, "alias", false)
            .unwrap_err()
            .is_in_use()
    );
    assert!(matches!(
        Persona::reset(
            &home,
            "alias",
            ResetOptions {
                force: true,
                drop_backgrounds: true
            },
            &Cancel::new()
        ),
        Err(Error::PersonaSymlink)
    ));
    acquire(&sdk);
    drop(sdk);
    assert!(matches!(
        Persona::delete(&home, "alias", false),
        Err(Error::Leased)
    ));
    assert!(
        Persona::delete(&home, "alias", true)
            .unwrap()
            .removed_symlink
    );
    assert!(!link.is_symlink());
    assert_eq!(
        Persona::open(&home, "aoi")
            .unwrap()
            .operate(Psynive::seed)
            .unwrap(),
        seed()
    );
    symlink(dir.join("missing"), &link).unwrap();
    assert!(
        Persona::delete(&home, "alias", false)
            .unwrap()
            .removed_symlink
    );
    assert!(!link.is_symlink());
}

#[test]
fn leases_survive_preview_and_block_both_operations_until_forced() {
    let (_root, home, sdk) = setup_persona();
    acquire(&sdk);
    let lease = sdk.active_lease().unwrap().unwrap();
    assert_eq!(
        Persona::preview(&home, "aoi").unwrap().active_lease,
        Some(lease.clone())
    );
    drop(sdk);
    assert!(matches!(
        Persona::delete(&home, "aoi", false),
        Err(Error::Leased)
    ));
    let c = Cancel::new();
    assert!(matches!(
        Persona::reset(&home, "aoi", ResetOptions::default(), &c),
        Err(Error::Leased)
    ));
    assert_eq!(
        Persona::preview(&home, "aoi").unwrap().active_lease,
        Some(lease)
    );
    Persona::reset(
        &home,
        "aoi",
        ResetOptions {
            force: true,
            ..Default::default()
        },
        &c,
    )
    .unwrap();
    let sdk = Psynive::open(&home.persona_dir("aoi").unwrap()).unwrap();
    assert!(sdk.active_lease().unwrap().is_none());
    acquire(&sdk);
    drop(sdk);
    Persona::delete(&home, "aoi", true).unwrap();
}

#[cfg(unix)]
#[test]
fn force_cannot_read_locked_backgrounds() {
    let (_root, home, sdk) = setup_persona();
    let c = Cancel::new();
    assert!(
        Persona::delete(&home, "aoi", false)
            .unwrap_err()
            .is_in_use()
    );
    for (drop_backgrounds, force) in [(false, false), (false, true), (true, false)] {
        assert!(
            Persona::reset(
                &home,
                "aoi",
                ResetOptions {
                    drop_backgrounds,
                    force
                },
                &c
            )
            .unwrap_err()
            .is_in_use()
        );
    }
    Persona::reset(
        &home,
        "aoi",
        ResetOptions {
            drop_backgrounds: true,
            force: true,
        },
        &c,
    )
    .unwrap();
    drop(sdk);
    let _held = Psynive::open(&home.persona_dir("aoi").unwrap()).unwrap();
    Persona::delete(&home, "aoi", true).unwrap();
    assert!(home.list().unwrap().is_empty());
}

#[test]
fn reset_requires_seed_and_only_repairs_missing_memory_when_dropping_backgrounds() {
    let (_root, home, sdk) = setup_persona();
    drop(sdk);
    let dir = home.persona_dir("aoi").unwrap();
    let c = Cancel::new();
    let reset = |drop_backgrounds| {
        Persona::reset(
            &home,
            "aoi",
            ResetOptions {
                drop_backgrounds,
                force: false,
            },
            &c,
        )
    };
    fs::write(dir.join("memory.db"), []).unwrap();
    assert!(matches!(reset(false), Err(Error::MemoryMissing)));
    fs::remove_file(dir.join("memory.db")).unwrap();
    assert!(matches!(reset(false), Err(Error::MemoryMissing)));
    assert!(!reset(true).unwrap().kept_models_json);
    Persona::open(&home, "aoi").unwrap();
    fs::remove_file(dir.join("persona.db")).unwrap();
    assert!(matches!(reset(true), Err(Error::SeedMissing)));
    drop(Psynive::open(&dir).unwrap());
    assert!(matches!(reset(false), Err(Error::SeedMissing)));
}

#[test]
fn reset_reimports_only_seed_models_and_all_pages_of_backgrounds() {
    let root = tempdir().unwrap();
    let home = Home::resolve(Some(root.path())).unwrap();
    let seed = values::setup().1.seed().unwrap();
    let c = Cancel::new();
    let models = b"{  }\n";
    let persona = Persona::create(&home, "aoi", &seed, &[], Some(models), &c).unwrap();
    let sdk = Psynive::open(persona.dir()).unwrap();
    let initial = sdk.list_values().unwrap();
    consolidation::source(&sdk, "alice");
    values::evidence(&sdk, "bob", 0..3, Stance::Support);
    sdk.record_utterance(&utterance("alice"), &c).unwrap();
    sdk.record_turn(&turn(), &c).unwrap();
    sdk.record_note("alice", "note", 42, None, &c).unwrap();
    reflection::Fake::new(&[reflection::EMPTY]).run(&sdk);
    assert!(sdk.state_version().unwrap() > 0);
    assert!(!sdk.list_model_calls().unwrap().is_empty());
    assert!(!sdk.list_evolution_events().unwrap().is_empty());
    assert!(sdk.list_beliefs("alice").unwrap().len() > 1);
    assert_ne!(sdk.list_values().unwrap(), initial);
    let mut docs: Vec<_> = (0..101)
        .map(|n| NewBackground {
            scope: BeliefScope::Global,
            text: format!("document {n}"),
            occurred_at: Some(n),
        })
        .collect();
    let long = "undated original ".repeat(80);
    docs.push(NewBackground {
        scope: BeliefScope::Partner("a-b".into()),
        text: long.clone(),
        occurred_at: None,
    });
    sdk.record_backgrounds(&docs, &c).unwrap();
    drop(sdk);
    let cancelled = Cancel::new();
    cancelled.cancel();
    assert!(Persona::reset(&home, "aoi", ResetOptions::default(), &cancelled).is_err());
    assert!(persona.operate(Psynive::state_version).unwrap() > 0);
    assert!(Persona::preview(&home, "aoi").unwrap().has_models_json);
    let report = Persona::reset(&home, "aoi", ResetOptions::default(), &c).unwrap();
    assert_eq!(report.seed_name, seed.name);
    assert!(report.kept_models_json);
    assert_eq!(
        (report.global_backgrounds, report.partner_backgrounds),
        (101, 1)
    );
    assert_eq!(fs::read(persona.dir().join("models.json")).unwrap(), models);
    let sdk = Psynive::open(persona.dir()).unwrap();
    assert_eq!(sdk.seed().unwrap(), seed);
    assert_eq!(sdk.state_version().unwrap(), 0);
    assert_eq!(sdk.list_values().unwrap(), initial);
    assert_eq!(sdk.list_beliefs("alice").unwrap().len(), 1);
    assert!(sdk.list_traces("alice").unwrap().is_empty());
    assert!(sdk.list_evolution_events().unwrap().is_empty());
    assert!(sdk.list_model_calls().unwrap().is_empty());
    assert_eq!(sdk.memory.list_scopes(&c).unwrap().len(), 2);
    let mut query = FindMemoriesInput {
        partner_id: "a-b".into(),
        ..Default::default()
    };
    let mut items = vec![];
    loop {
        let page = sdk.find_memories(&query, &c).unwrap();
        items.extend(page.items);
        query.cursor = page.next_cursor;
        if query.cursor.is_none() {
            break;
        }
    }
    assert_eq!(items.len(), docs.len());
    for doc in docs {
        assert!(items.iter().any(|item| item.text == doc.text
            && item.occurred_at == doc.occurred_at
            && item.source == MemorySource::Background(doc.scope.clone())));
    }
    drop(sdk);
    let report = Persona::reset(
        &home,
        "aoi",
        ResetOptions {
            drop_backgrounds: true,
            force: false,
        },
        &c,
    )
    .unwrap();
    assert_eq!(
        (report.global_backgrounds, report.partner_backgrounds),
        (0, 0)
    );
    assert!(
        Psynive::open(persona.dir())
            .unwrap()
            .memory
            .list_scopes(&c)
            .unwrap()
            .is_empty()
    );
    assert_persona_entries(&home, &[".aoi.lock", "aoi"]);
}

#[test]
fn reset_keeps_identical_backgrounds_saved_without_deduplication() {
    let (_root, home, sdk) = setup_persona();
    let c = Cancel::new();
    for _ in 0..2 {
        sdk.record_background(&BeliefScope::Global, "same", None, None, &c)
            .unwrap();
    }
    drop(sdk);
    let report = Persona::reset(&home, "aoi", ResetOptions::default(), &c).unwrap();
    assert_eq!(report.global_backgrounds, 2);
    let sdk = Psynive::open(&home.persona_dir("aoi").unwrap()).unwrap();
    let query = FindMemoriesInput {
        partner_id: "alice".into(),
        ..Default::default()
    };
    assert_eq!(sdk.find_memories(&query, &c).unwrap().items.len(), 2);
}

#[test]
fn preview_reads_uncheckpointed_lease_without_creating_shared_memory() {
    let (_root, home, sdk) = setup_persona();
    acquire(&sdk);
    let lease = sdk.active_lease().unwrap().unwrap();
    let dir = home.persona_dir("aoi").unwrap();
    let copy = home.persona_dir("recovered").unwrap();
    fs::create_dir(&copy).unwrap();
    for file in ["persona.db", "persona.db-wal", "memory.db"] {
        fs::copy(dir.join(file), copy.join(file)).unwrap();
    }
    let preview = Persona::preview(&home, "recovered").unwrap();
    assert_eq!(preview.seed_name.unwrap(), seed().name);
    assert_eq!(preview.active_lease, Some(lease));
    assert!(!copy.join("persona.db-shm").exists());
}

#[test]
fn existing_handles_never_recreate_deleted_personas_or_missing_databases() {
    let (_root, home, sdk) = setup_persona();
    drop(sdk);
    let persona = Persona::open(&home, "aoi").unwrap();
    Persona::delete(&home, "aoi", false).unwrap();
    assert!(matches!(
        persona.operate(Psynive::seed),
        Err(Error::PersonaMissing)
    ));
    assert!(!persona.dir().exists());
    let missing = home.persona_dir("absent").unwrap();
    assert!(matches!(
        crate::folder::open_existing(&missing),
        Err(Error::PersonaMissing)
    ));
    assert_persona_entries(&home, &[".aoi.lock"]);
    fs::create_dir(persona.dir()).unwrap();
    fs::write(persona.dir().join("memory.db"), b"untouched").unwrap();
    assert!(matches!(
        persona.operate(Psynive::seed),
        Err(Error::SeedMissing)
    ));
    assert!(!persona.dir().join("persona.db").exists());
    assert!(!persona.dir().join("memory.db.lock").exists());
}

#[test]
fn opening_waits_for_the_swap_and_rechecks_the_directory() {
    use std::sync::mpsc;
    let (_root, home, sdk) = setup_persona();
    drop(sdk);
    let persona = Persona::open(&home, "aoi").unwrap();
    let guard = fs::File::open(home.dir().join("personas/.aoi.lock")).unwrap();
    guard.lock().unwrap();
    let (tx, rx) = mpsc::channel();
    std::thread::scope(|scope| {
        let (ready, started) = mpsc::channel();
        let handle = &persona;
        scope.spawn(move || {
            ready.send(()).unwrap();
            tx.send(handle.operate(Psynive::seed)).unwrap();
        });
        started.recv().unwrap();
        assert!(matches!(
            rx.recv_timeout(Duration::from_millis(100)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ));
        fs::remove_dir_all(persona.dir()).unwrap();
        drop(guard);
        assert!(matches!(rx.recv().unwrap(), Err(Error::PersonaMissing)));
    });
    assert!(!persona.dir().exists());
}

#[test]
fn forced_mutations_wait_for_openers_and_reuse_the_same_lock() {
    use std::sync::mpsc;
    let (_root, home, sdk) = setup_persona();
    drop(sdk);
    let guard = fs::File::open(home.dir().join("personas/.aoi.lock")).unwrap();
    for reset in [true, false] {
        guard.lock_shared().unwrap();
        let (tx, rx) = mpsc::channel();
        let (ready, started) = mpsc::channel();
        std::thread::scope(|scope| {
            let home = &home;
            scope.spawn(move || {
                ready.send(()).unwrap();
                if reset {
                    Persona::reset(
                        home,
                        "aoi",
                        ResetOptions {
                            drop_backgrounds: true,
                            force: true,
                        },
                        &Cancel::new(),
                    )
                    .unwrap();
                } else {
                    Persona::delete(home, "aoi", true).unwrap();
                }
                tx.send(()).unwrap();
            });
            started.recv().unwrap();
            assert!(matches!(
                rx.recv_timeout(Duration::from_millis(100)),
                Err(mpsc::RecvTimeoutError::Timeout)
            ));
            guard.unlock().unwrap();
            rx.recv().unwrap();
        });
    }
    assert_persona_entries(&home, &[".aoi.lock"]);
    Persona::create(&home, "aoi", &seed(), &[], None, &Cancel::new()).unwrap();
    guard.lock().unwrap();
    let reopened = fs::File::open(home.dir().join("personas/.aoi.lock")).unwrap();
    assert!(matches!(
        reopened.try_lock_shared(),
        Err(std::fs::TryLockError::WouldBlock)
    ));
}

#[test]
fn operational_memory_lock_errors_require_force_for_removal() {
    let (_root, home, sdk) = setup_persona();
    drop(sdk);
    let dir = home.persona_dir("aoi").unwrap();
    let lock = dir.join("memory.db.lock");
    fs::remove_file(&lock).unwrap();
    fs::create_dir(&lock).unwrap();
    assert!(matches!(
        Persona::delete(&home, "aoi", false),
        Err(Error::Memory(memnive_core::Error::Io(_)))
    ));
    let options = ResetOptions {
        drop_backgrounds: true,
        force: false,
    };
    assert!(matches!(
        Persona::reset(&home, "aoi", options, &Cancel::new()),
        Err(Error::Memory(memnive_core::Error::Io(_)))
    ));
    assert!(lock.is_dir());
    Persona::reset(
        &home,
        "aoi",
        ResetOptions {
            force: true,
            ..options
        },
        &Cancel::new(),
    )
    .unwrap();
    assert_eq!(
        Persona::open(&home, "aoi")
            .unwrap()
            .operate(Psynive::seed)
            .unwrap(),
        seed()
    );
}

#[test]
fn lease_inspection_io_and_sqlite_open_errors_block_delete() {
    let root = tempdir().unwrap();
    let home = Home::resolve(Some(root.path())).unwrap();
    let dir = home.persona_dir("aoi").unwrap();
    fs::create_dir_all(dir.join("persona.db")).unwrap();
    assert!(matches!(
        Persona::delete(&home, "aoi", false),
        Err(Error::Sqlite(_))
    ));
    // A WAL without an index needs a private copy. Copying a directory fails.
    fs::write(dir.join("persona.db-wal"), b"wal").unwrap();
    assert!(matches!(
        Persona::delete(&home, "aoi", false),
        Err(Error::Io(_))
    ));
    assert!(dir.join("persona.db").is_dir());
    Persona::delete(&home, "aoi", true).unwrap();
    assert!(!dir.exists());
}

#[cfg(unix)]
#[test]
fn failed_cleanup_reports_the_leftover_path_after_delete_and_reset() {
    use std::os::unix::fs::PermissionsExt;
    for reset in [false, true] {
        let (_root, home, sdk) = setup_persona();
        drop(sdk);
        let dir = home.persona_dir("aoi").unwrap();
        let protected = dir.join("protected");
        fs::create_dir(&protected).unwrap();
        fs::write(protected.join("leftover"), "data").unwrap();
        fs::set_permissions(&protected, fs::Permissions::from_mode(0o500)).unwrap();
        // Privileged test runners can still unlink files from a read-only directory.
        if fs::write(protected.join("probe"), []).is_ok() {
            fs::set_permissions(&protected, fs::Permissions::from_mode(0o700)).unwrap();
            return;
        }
        let (prefix, error) = if reset {
            (
                ".resetting-aoi-",
                Persona::reset(&home, "aoi", ResetOptions::default(), &Cancel::new()).unwrap_err(),
            )
        } else {
            (
                ".deleting-",
                Persona::delete(&home, "aoi", false).unwrap_err(),
            )
        };
        let leftover = home
            .dir()
            .join("personas")
            .read_dir()
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|p| p.file_name().unwrap().to_str().unwrap().starts_with(prefix))
            .unwrap();
        fs::set_permissions(
            leftover.join("protected"),
            fs::Permissions::from_mode(0o700),
        )
        .unwrap();
        assert!(
            error.to_string().contains(&leftover.display().to_string()),
            "{error}"
        );
        assert_eq!(dir.exists(), reset);
    }
}

#[test]
fn active_knowledge_lease_blocks_delete_and_both_reset_modes() {
    for owner in [BeliefScope::Global, BeliefScope::Partner("alice".into())] {
        let (_root, home, sdk) = setup_persona();
        let c = Cancel::new();
        sdk.record_background(&owner, "Beacon shared", None, None, &c)
            .unwrap();
        let work = sdk
            .lease_knowledge("alice", &knowledge::Fake::default(), None, &c)
            .unwrap()
            .unwrap();
        drop(sdk);
        assert!(matches!(
            Persona::delete(&home, "aoi", false),
            Err(Error::Leased)
        ));
        for drop_backgrounds in [false, true] {
            let options = ResetOptions {
                drop_backgrounds,
                force: false,
            };
            assert!(matches!(
                Persona::reset(&home, "aoi", options, &c),
                Err(Error::Leased)
            ));
        }
        let persona = Persona::open(&home, "aoi").unwrap();
        persona
            .operate(|sdk| Ok(sdk.memory.fail_llm_request(work.request_id, None, &c)?))
            .unwrap();
        Persona::reset(&home, "aoi", ResetOptions::default(), &c).unwrap();
        Persona::delete(&home, "aoi", false).unwrap();
    }
}

#[test]
fn seed_template_round_trips_the_original_seed_without_experience() {
    let dir = tempdir().unwrap();
    let c = &Cancel::new();
    let mut original = Seed {
        revisable_beliefs: vec!["Ask first.".into()],
        value_shift_steps: 2,
        voice: json!({"first_person": "私", "style": ["簡潔に。", "丁寧に。"]}),
        ..detailed_seed()
    };
    original.traits[0].baseline = 0.8_f64.next_down();
    original.values[1].priority = 0.2_f64.next_up();
    let sdk = Psynive::open(dir.path()).unwrap();
    assert!(matches!(sdk.seed_template(c), Err(Error::SeedMissing)));
    sdk.import_seed(&original).unwrap();
    let t = sdk
        .record_utterance(&utterance("alice"), c)
        .unwrap()
        .trace_id;
    apply(
        &sdk,
        &[t],
        vec![create(ProposedScope::Global, "Learned", &[t])],
    );
    sdk.record_note("alice", "note", 123, None, c).unwrap();
    sdk.record_background(
        &BeliefScope::Partner("alice".into()),
        "private",
        None,
        None,
        c,
    )
    .unwrap();
    drop(sdk);

    let sdk = Psynive::open(dir.path()).unwrap();
    let before = sdk.local_scopes(c).unwrap();
    let template = sdk.seed_template(c).unwrap();
    assert!(template.backgrounds.is_empty());
    assert_eq!(sdk.local_scopes(c).unwrap(), before);
    assert_eq!(template.seed, original);
    let json = serde_json::to_vec(&template.seed).unwrap();
    let reparsed: Seed = serde_json::from_slice(&json).unwrap();
    assert_eq!(reparsed, original);
    let copy_dir = tempdir().unwrap();
    Psynive::open(copy_dir.path())
        .unwrap()
        .import_seed(&reparsed)
        .unwrap();
    let copy = Psynive::open(copy_dir.path()).unwrap();
    assert_eq!(copy.seed().unwrap(), original);
    assert!(
        copy.list_beliefs("alice")
            .unwrap()
            .iter()
            .all(|b| b.is_seed)
    );
    assert!(
        sdk.list_beliefs("alice")
            .unwrap()
            .iter()
            .any(|b| !b.is_seed && b.statement == "Learned")
    );
}

#[test]
fn seed_template_sorts_all_global_pages_stably_and_keeps_duplicates() {
    use BeliefScope::{Global, Partner};
    let (dir, sdk) = setup();
    let c = &Cancel::new();
    let host = Arc::new(Core::open(dir.path().join("host.db")).unwrap());
    let shared = SharedPersona::open(&dir.path().join("shared"), host.clone()).unwrap();
    shared.import_seed(&seed()).unwrap();
    let other = SharedPersona::open(&dir.path().join("other"), host).unwrap();
    other.import_seed(&seed()).unwrap();
    other
        .record_background(&Global, "other persona", None, None, c)
        .unwrap();
    assert!(shared.seed_template(c).unwrap().backgrounds.is_empty());
    assert!(shared.scope_bindings(c).unwrap().is_empty());

    let deleted = sdk
        .record_background(&Global, "deleted", None, None, c)
        .unwrap();
    sdk.forget_background(&Global, &[deleted], c).unwrap();
    let save = |scope: BeliefScope, text: &str, time| {
        sdk.record_background(&scope, text, time, None, c).unwrap();
        shared
            .record_background(&scope, text, time, None, c)
            .unwrap();
        NewBackground {
            scope,
            text: text.into(),
            occurred_at: time,
        }
    };
    save(Partner("alice".into()), "private", None);
    let future = save(Global, "future", Some(4_102_444_800_000));
    let undated = save(Global, "undated", None);
    // Equal timestamps straddle the page boundary. The oldest entries come last.
    let ties = (0..100)
        .map(|i| save(Global, &format!("same time {i}"), Some(1_234)))
        .collect::<Vec<_>>();
    let millis = save(Global, "duplicate", Some(1_233));
    let epoch = save(Global, "epoch", Some(0));
    let duplicate = save(Global, "duplicate", Some(1_233));
    let mut backgrounds = vec![epoch, millis, duplicate];
    backgrounds.extend(ties);
    backgrounds.extend([undated, future]);
    let expected = SeedTemplate {
        seed: seed(),
        backgrounds,
    };
    assert_eq!(sdk.seed_template(c).unwrap(), expected);
    assert_eq!(shared.seed_template(c).unwrap(), expected);
}

#[test]
fn interrupted_reset_blocks_id_reuse_and_preserves_original() {
    let (_root, home, sdk) = setup_persona();
    drop(sdk);
    let dir = home.persona_dir("aoi").unwrap();
    let backup = dir.with_file_name(format!(".resetting-aoi-{}", uuid::Uuid::new_v4()));
    fs::rename(&dir, &backup).unwrap();
    let c = &Cancel::new();
    let error = Persona::create(&home, "aoi", &seed(), &[], None, c).unwrap_err();
    assert!(error.to_string().contains("Incomplete reset"));
    assert!(
        Persona::preview(&home, "aoi")
            .unwrap_err()
            .to_string()
            .contains(".resetting-aoi-")
    );
    assert!(!dir.exists());
    assert!(backup.join("persona.db").is_file());
    Persona::create(&home, "ao", &seed(), &[], None, c).unwrap();
}

#[test]
fn standalone_schema_migrates_unversioned_personas_atomically() {
    let (dir, sdk) = setup();
    let belief_id = super::consolidation::source(&sdk, "alice");
    let state = sdk.state_version().unwrap();
    assert_eq!(user_version(&sdk.db), SCHEMA_VERSION);
    sdk.db
        .execute_batch(
            "PRAGMA user_version = 0;
             DROP TABLE removed_piece_belief;
             DROP TABLE removed_piece_value;
             ALTER TABLE persona DROP COLUMN generation_id;
             CREATE TRIGGER fail BEFORE UPDATE ON persona BEGIN SELECT RAISE(ABORT, 'fail'); END;",
        )
        .unwrap();
    drop(sdk);

    assert!(matches!(Psynive::open(dir.path()), Err(Error::Sqlite(_))));
    let db = Connection::open(dir.path().join("persona.db")).unwrap();
    assert_eq!(user_version(&db), 0);
    assert!(!has_generation_column(&db).unwrap());
    for table in ["removed_piece_belief", "removed_piece_value"] {
        assert!(!db.table_exists(None, table).unwrap());
    }
    db.execute_batch("DROP TRIGGER fail").unwrap();
    drop(db);

    let sdk = Psynive::open(dir.path()).unwrap();
    assert_eq!(user_version(&sdk.db), SCHEMA_VERSION);
    assert_eq!(sdk.seed().unwrap(), seed());
    assert_eq!(sdk.state_version().unwrap(), state);
    assert_eq!(sdk.list_traces("alice").unwrap().len(), 3);
    let id = generation(&sdk.db).unwrap();
    assert_eq!(id.get_version_num(), 4);
    for table in ["removed_piece_belief", "removed_piece_value"] {
        assert!(sdk.db.table_exists(None, table).unwrap());
    }
    super::admin::commit(&sdk, AdminChange::DeleteBelief { belief_id });
    drop(sdk);
    let reopened = Psynive::open(dir.path()).unwrap();
    assert_eq!(generation(&reopened.db).unwrap(), id);
    assert_eq!(reopened.state_version().unwrap(), state + 1);
}

fn user_version(db: &Connection) -> i32 {
    db.pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap()
}

#[test]
fn learner_migrates_partial_schema_without_opening_memory() {
    let (_root, home, sdk) = setup_persona();
    sdk.db
        .execute_batch(
            "PRAGMA user_version = 0;
             UPDATE persona SET generation_id = '';
             DROP TABLE removed_piece_belief;",
        )
        .unwrap();
    let persona = Persona::open(&home, "aoi").unwrap();
    assert_eq!(user_version(&sdk.db), 0);
    fs::write(
        persona.dir().join("models.json"),
        r#"{"reflection":{"enabled":true,"provider":"anthropic","model":"one","api_key_env":"REFLECT","input_limit_bytes":64000,"timeout_secs":90}}"#,
    )
    .unwrap();
    let learner = persona
        .learner(Learning::Reflection, &|_| Some("fake".into()))
        .unwrap()
        .unwrap();
    let db = Connection::open(persona.dir().join("persona.db")).unwrap();
    assert_eq!(user_version(&db), SCHEMA_VERSION);
    assert!(db.table_exists(None, "removed_piece_belief").unwrap());
    assert_eq!(generation(&db).unwrap().get_version_num(), 4);
    drop(sdk);
    assert!(matches!(
        learner.step(&Cancel::new()).unwrap(),
        LearnStep::Idle
    ));
}

#[test]
fn unversioned_shared_schema_is_not_a_standalone_persona() {
    let dir = tempdir().unwrap();
    let host = Arc::new(Core::open(dir.path().join("host.db")).unwrap());
    let shared = SharedPersona::open(dir.path(), host).unwrap();
    shared.import_seed(&seed()).unwrap();
    shared.0.db.pragma_update(None, "user_version", 0).unwrap();
    drop(shared);
    assert!(matches!(
        Psynive::open(dir.path()),
        Err(Error::UnsupportedSchema { found: 0, .. })
    ));
    assert!(!dir.path().join("memory.db").exists());
}

#[test]
fn newer_schema_leaves_existing_persona_and_memory_untouched() {
    let (_root, home, sdk) = setup_persona();
    let persona = Persona::open(&home, "aoi").unwrap();
    let path = persona.dir().join("persona.db");
    let memory = persona.dir().join("memory.db");
    sdk.db
        .pragma_update(None, "user_version", SCHEMA_VERSION + 1)
        .unwrap();
    drop(sdk);
    let before = fs::read(&path).unwrap();
    let original = fs::read(&memory).unwrap();
    for error in [
        Psynive::open(persona.dir()).err().unwrap(),
        Persona::open(&home, "aoi").unwrap_err(),
        persona.operate(Psynive::seed).unwrap_err(),
        persona.with_lease_db(generation).unwrap_err(),
        Persona::delete(&home, "aoi", true).unwrap_err(),
    ] {
        assert!(matches!(
            error,
            Error::UnsupportedSchema { found, expected: SCHEMA_VERSION } if found == SCHEMA_VERSION + 1
        ));
    }
    assert_eq!(fs::read(path).unwrap(), before);
    assert_eq!(fs::read(memory).unwrap(), original);
}

#[test]
fn existing_persona_receives_a_stable_generation_on_upgrade() {
    let (dir, sdk) = setup();
    sdk.db
        .execute_batch(
            "DROP TABLE removed_piece_value; ALTER TABLE persona DROP COLUMN generation_id;",
        )
        .unwrap();
    drop(sdk);
    let sdk = Psynive::open(dir.path()).unwrap();
    let id = generation(&sdk.db).unwrap();
    assert_eq!(id.get_version_num(), 4);
    assert_eq!(sdk.seed().unwrap(), seed());
    assert_eq!(sdk.state_version().unwrap(), 0);
    drop(sdk);
    assert_eq!(
        generation(&Psynive::open(dir.path()).unwrap().db).unwrap(),
        id
    );
}

#[test]
fn reset_in_progress_is_retryable_and_a_published_persona_survives_cleanup_failure() {
    let (_root, home, sdk) = setup_persona();
    drop(sdk);
    let dir = home.persona_dir("aoi").unwrap();
    let backup = dir.with_file_name(format!(".resetting-aoi-{}", uuid::Uuid::new_v4()));
    let guard = fs::File::open(dir.with_file_name(".aoi.lock")).unwrap();
    guard.lock().unwrap();
    fs::rename(&dir, &backup).unwrap();
    for error in [
        Persona::open(&home, "aoi").unwrap_err(),
        Persona::preview(&home, "aoi").unwrap_err(),
        Persona::delete(&home, "aoi", true).unwrap_err(),
        Persona::create(&home, "aoi", &seed(), &[], None, &Cancel::new()).unwrap_err(),
    ] {
        assert!(matches!(error, Error::Io(ref e) if e.kind() == std::io::ErrorKind::WouldBlock));
        assert!(error.to_string().contains("Retry"));
    }
    fs::rename(&backup, &dir).unwrap();
    fs::create_dir(&backup).unwrap();
    drop(guard);
    Persona::open(&home, "aoi").unwrap();
    Persona::preview(&home, "aoi").unwrap();
    Persona::reset(&home, "aoi", ResetOptions::default(), &Cancel::new()).unwrap();
    assert!(backup.exists());
}

#[test]
fn opening_repairs_an_empty_generation_even_with_current_schema() {
    let (dir, sdk) = setup();
    sdk.db
        .execute("UPDATE persona SET generation_id = ''", [])
        .unwrap();
    drop(sdk);
    let sdk = Psynive::open(dir.path()).unwrap();
    assert_eq!(generation(&sdk.db).unwrap().get_version_num(), 4);
}
