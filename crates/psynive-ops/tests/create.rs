use super::*;
use psynive_core::TurnContextInput;
use serde_json::{Value, json};
use std::path::Path;

fn create(dir: &Path, docs: Value) -> Result<()> {
    let path = Path::new(crate::tests::home_of(dir)).join("backgrounds.json");
    fs::write(&path, docs.to_string())?;
    crate::tests::execute(
        [
            "create",
            "--seed",
            crate::tests::SEED,
            "--persona",
            "aoi",
            "--home",
            crate::tests::home_of(dir),
            "--backgrounds",
            path.to_str().unwrap(),
        ]
        .into_iter()
        .map(String::from),
    )
}

fn generator(enabled: bool, limit: u32) -> Value {
    json!({
        "enabled": enabled,
        "provider": "openai",
        "model": "test",
        "api_key_env": "TEST_API_KEY",
        "timeout_secs": 30,
        "input_limit_bytes": limit
    })
}

fn command_with_models(dir: &Path, models: Option<&Path>) -> Result<String> {
    let mut args = vec![
        "--seed".to_owned(),
        crate::tests::SEED.to_owned(),
        "--home".to_owned(),
        crate::tests::home_of(dir).to_owned(),
        "--persona".to_owned(),
        dir.file_name().unwrap().to_str().unwrap().to_owned(),
    ];
    if let Some(models) = models {
        args.push("--models".to_owned());
        args.push(models.to_str().unwrap().to_owned());
    }
    command(args.into_iter())
}

#[test]
fn installs_models_and_reports_seed_fit() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("personas/aoi");
    let path = root.path().join("models.json");
    let source = serde_json::to_vec(&json!({
        "reflection": generator(true, 1_000_000),
        "consolidation": generator(true, 1_000_000),
    }))
    .unwrap();
    fs::write(&path, &source).unwrap();
    let fit = Psynive::seed_fit(&read_seed(crate::tests::SEED).unwrap()).unwrap();
    let text = command_with_models(&dir, Some(&path)).unwrap();
    assert!(dir.is_dir());
    assert_eq!(fs::read(dir.join("models.json")).unwrap(), source);
    assert_eq!(
        text,
        format!(
            "Imported: 2 fixed beliefs, 0 revisable beliefs, 3 traits, 2 values, 0 global backgrounds, 0 partner backgrounds.\nReflection input before any experience: {} bytes (limit 1000000).\nConsolidation input before any experience: {} bytes (limit 1000000).",
            fit.reflection_bytes, fit.consolidation_bytes
        )
    );
}

#[test]
fn oversized_seed_lists_every_section_and_does_not_create_directory() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("personas/aoi");
    let path = root.path().join("models.json");
    fs::write(
        &path,
        json!({ "reflection": generator(true, 1), "consolidation": generator(true, 1) })
            .to_string(),
    )
    .unwrap();
    let error = command_with_models(&dir, Some(&path))
        .unwrap_err()
        .to_string();
    assert!(
        error.contains(crate::tests::SEED) && error.contains(path.to_str().unwrap()),
        "{error}"
    );
    let lines: Vec<_> = error.lines().collect();
    assert_eq!(lines.len(), 2, "{error}");
    assert!(lines[0].contains("of reflection input") && lines[0].contains("input_limit_bytes 1"));
    assert!(lines[1].contains("of consolidation input"));
    assert!(!dir.exists());
}

#[test]
fn disabled_sections_are_not_checked_even_without_settings() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("models.json");
    for (case, models) in [
        json!({ "reflection": generator(false, 0) }),
        json!({ "reflection": { "enabled": false }, "consolidation": null }),
    ]
    .into_iter()
    .enumerate()
    {
        let dir = root.path().join(format!("personas/persona-{case}"));
        fs::write(&path, models.to_string()).unwrap();
        let text = command_with_models(&dir, Some(&path)).unwrap();
        assert!(!text.contains("(limit"));
        assert_eq!(
            fs::read_to_string(dir.join("models.json")).unwrap(),
            models.to_string()
        );
    }
}

#[test]
fn malformed_models_do_not_create_directory() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("personas/aoi");
    let path = root.path().join("models.json");
    fs::write(&path, r#"{"reflection":{"enabled":true}}"#).unwrap();
    assert!(command_with_models(&dir, Some(&path)).is_err());
    assert!(!dir.exists());
}

#[test]
fn create_without_models_reports_seed_fit_without_limits() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("personas/aoi");
    let fit = Psynive::seed_fit(&read_seed(crate::tests::SEED).unwrap()).unwrap();
    let text = command_with_models(&dir, None).unwrap();
    assert!(dir.is_dir());
    assert!(!dir.join("models.json").exists());
    assert_eq!(
        text,
        format!(
            "Imported: 2 fixed beliefs, 0 revisable beliefs, 3 traits, 2 values, 0 global backgrounds, 0 partner backgrounds.\nReflection input before any experience: {} bytes.\nConsolidation input before any experience: {} bytes.",
            fit.reflection_bytes, fit.consolidation_bytes
        )
    );
}

#[test]
fn existing_persona_reports_id_and_home_without_replacing_seed() {
    let root = tempfile::tempdir().unwrap();
    let home_path = root.path().join("home");
    let seed_path = root.path().join("seed.json");
    let mut replacement: Value =
        serde_json::from_slice(&fs::read(crate::tests::SEED).unwrap()).unwrap();
    replacement["name"] = json!("Replacement");
    fs::write(&seed_path, replacement.to_string()).unwrap();

    let args = |seed: &str| {
        vec![
            "create".to_owned(),
            "--seed".to_owned(),
            seed.to_owned(),
            "--persona".to_owned(),
            "aoi".to_owned(),
            "--home".to_owned(),
            home_path.to_str().unwrap().to_owned(),
        ]
        .into_iter()
    };
    crate::tests::execute(args(crate::tests::SEED)).unwrap();
    let error = crate::tests::execute(args(seed_path.to_str().unwrap()))
        .unwrap_err()
        .to_string();
    assert!(error.contains("already exists"), "{error}");
    assert!(error.contains("aoi"), "{error}");
    assert!(error.contains(home_path.to_str().unwrap()), "{error}");

    let home = psynive_core::Home::resolve(Some(&home_path)).unwrap();
    let persona = Persona::open(&home, "aoi").unwrap();
    let seed_name = persona.operate(|sdk| Ok(sdk.seed()?.name)).unwrap();
    let original: Value = serde_json::from_slice(&fs::read(crate::tests::SEED).unwrap()).unwrap();
    assert_eq!(seed_name, original["name"].as_str().unwrap());
}

#[test]
fn imports_seed_and_backgrounds_with_scope_and_time() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("personas/aoi");
    create(&dir,json!([
            {"text":"ORBIT782 global"},
            {"text":"ORBIT782 private","partner_id":"alice","occurred_at":"1970-01-01T09:00:00.042+09:00"}
        ])).unwrap();
    assert!(create(&dir, json!([])).is_err());
    let home = psynive_core::Home::resolve(Some(root.path())).unwrap();
    let persona = Persona::open(&home, "aoi").unwrap();
    assert_eq!(
        persona.operate(Psynive::seed).unwrap(),
        read_seed(crate::tests::SEED).unwrap()
    );
    let docs = |partner: &str| {
        persona
            .operate(|sdk| {
                sdk.prepare_turn_context(
                    &TurnContextInput {
                        partner_id: partner.into(),
                        session_id: "session".into(),
                        query: "ORBIT782".into(),
                        belief_budget: None,
                        min_similarity: None,
                        preferred_directory: None,
                        lexical_filter: None,
                    },
                    None,
                    &Cancel::new(),
                )
            })
            .unwrap()
            .background
    };
    let alice = docs("alice");
    assert_eq!(alice.len(), 2);
    assert!(
        alice
            .iter()
            .any(|doc| doc.scope == BeliefScope::Partner("alice".into())
                && doc.text == "ORBIT782 private"
                && doc.occurred_at == Some(42))
    );
    let bob = docs("bob");
    assert_eq!(bob.len(), 1);
    assert_eq!(bob[0].scope, BeliefScope::Global);
    assert_eq!(bob[0].text, "ORBIT782 global");
    assert_eq!(bob[0].occurred_at, None);
}

#[test]
fn invalid_background_leaves_no_directory() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("personas/aoi");
    for bad in [
        json!(["a", "alice", "1970-01-01T00:00:00Z"]),
        json!({"text":"a","extra":"unknown"}),
        json!({"text":"a","partner_id":null}),
        json!({"text":"a","occurred_at":"yesterday"}),
        json!({"text":"a","partner_id":"bad id"}),
        json!({"text":"a","occurred_at":"1969-12-31T23:59:59Z"}),
        json!({"text":""}),
    ] {
        let error = create(&dir, json!([{"text":"valid"},bad]))
            .unwrap_err()
            .to_string();
        let path = root.path().join("backgrounds.json");
        assert!(
            error.contains(&format!("{}: background[1]:", path.display())),
            "{error}"
        );
        assert!(!dir.exists());
    }
}

#[test]
fn invalid_voice_stops_create_before_creating_data() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("seed.json");
    let data = dir.path().join("data");
    for voice in [
        json!([]),
        json!("私"),
        json!({"unknown":true}),
        json!({"first_person":null}),
        json!({"style":"文"}),
        json!({"style":["文",1]}),
    ] {
        let seed = json!({"name":"A","profile":"P","beliefs":[],"voice":voice});
        fs::write(&path, seed.to_string()).unwrap();
        let args = [
            "--seed",
            path.to_str().unwrap(),
            "--persona",
            "aoi",
            "--home",
            data.to_str().unwrap(),
        ];
        let err = command(args.into_iter().map(str::to_owned)).unwrap_err();
        assert_eq!(
            err.to_string(),
            format!("{}: Invalid voice format in Seed.", path.display())
        );
        assert!(!data.exists());
    }
}

#[test]
fn unknown_generator_field_prevents_directory_creation() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("models.json");
    let mut settings = generator(true, 1_000_000);
    settings["baseUrl"] = json!("http://localhost:8080");
    for section in ["reflection", "consolidation"] {
        let dir = root.path().join("personas").join(section);
        fs::write(&path, json!({(section): settings}).to_string()).unwrap();
        let error = command_with_models(&dir, Some(&path)).unwrap_err();
        assert!(
            error.to_string().contains("models.json") && !error.to_string().contains("baseUrl"),
            "{error}"
        );
        assert!(!dir.try_exists().unwrap());
    }
}

#[test]
fn misspelled_seed_field_prevents_publication() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("personas/aoi");
    let path = root.path().join("seed.json");
    fs::write(
        &path,
        r#"{"name":"Aoi","profile":"Hello","beliefs":[],"revisable_belief":["lost"]}"#,
    )
    .unwrap();
    let error = command(
        [
            "--persona",
            "aoi",
            "--home",
            crate::tests::home_of(&dir),
            "--seed",
            path.to_str().unwrap(),
        ]
        .into_iter()
        .map(String::from),
    )
    .unwrap_err();
    assert!(error.to_string().contains("revisable_belief"));
    assert!(!dir.exists());
}

#[test]
fn seed_and_backgrounds_require_objects_with_unique_fields() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("input.json");
    let path = file.to_str().unwrap();
    for source in [
        r#"["Alice","Profile",[]]"#,
        r#"{"name":"Alice","name":"Bob","profile":"Profile","beliefs":[]}"#,
    ] {
        fs::write(path, source).unwrap();
        assert!(read_seed(path).is_err(), "{source}");
    }
    for source in [
        r#"[["a","alice","1970-01-01T00:00:00Z"]]"#,
        r#"[{"text":"a","text":"b"}]"#,
        r#"[{"text":"a","partner_id":"alice","partner_id":"bob"}]"#,
        r#"[{"text":"a","occurred_at":null}]"#,
    ] {
        fs::write(path, source).unwrap();
        assert!(backgrounds(path).is_err(), "{source}");
    }
}

#[test]
fn model_sections_reject_positional_settings_and_primitives() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("personas/aoi");
    let path = root.path().join("models.json");
    for section in [
        json!([true, "openai", "model", "KEY", null, null, 30, 1_000_000]),
        json!(false),
    ] {
        let data = json!({"reflection":section}).to_string();
        fs::write(&path, &data).unwrap();
        assert!(command_with_models(&dir, Some(&path)).is_err(), "{data}");
        assert!(!dir.exists());
        let models = ModelsJson::parse(data.as_bytes()).unwrap();
        assert!(models.section::<Value>(Learning::Reflection).is_err());
    }
}

#[test]
fn reports_input_paths_for_read_parse_and_validation_errors() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("personas/aoi");
    let file = root.path().join("input.json");
    let path = file.to_str().unwrap();
    for source in [None, Some("{")] {
        if let Some(source) = source {
            fs::write(path, source).unwrap();
        }
        for error in [
            read_seed(path).unwrap_err(),
            backgrounds(path).unwrap_err(),
            command_with_models(&dir, Some(&file)).unwrap_err(),
        ] {
            assert!(error.to_string().starts_with(path), "{error}");
        }
    }
    fs::write(path, r#"{"name":"","profile":"P","beliefs":[]}"#).unwrap();
    let error = command(
        [
            "--seed",
            path,
            "--home",
            crate::tests::home_of(&dir),
            "--persona",
            "aoi",
        ]
        .into_iter()
        .map(String::from),
    )
    .unwrap_err()
    .to_string();
    assert!(
        error.contains(path) && error.contains("invalid name"),
        "{error}"
    );

    for source in [
        r#"[{"text":"a"},{"text":"a"},{"text":"b","text":"c"}]"#,
        r#"[{"text":"a"},{"text":"a"},{"text":}]"#,
    ] {
        fs::write(path, source).unwrap();
        let error = backgrounds(path).unwrap_err().to_string();
        assert!(
            error.starts_with(&format!("{path}: background[2]:")),
            "{error}"
        );
    }
}

#[test]
fn rejects_positional_and_duplicate_nested_fields() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("personas/aoi");
    let file = root.path().join("input.json");
    let path = file.to_str().unwrap();
    for field in [
        r#""traits":[["calm","Calm","",0.5]]"#,
        r#""values":[["care","Care","preference",0.5]]"#,
        r#""traits":[{"id":"a","id":"b","label":"Calm","baseline":0.5}]"#,
        r#""values":[{"id":"a","statement":"Care","rigidity":"preference","priority":0.5,"priority":0.6}]"#,
        r#""voice":{"first_person":"I","first_person":"we"}"#,
        r#""voice":{"style":[],"st\u0079le":["short"]}"#,
    ] {
        fs::write(
            path,
            format!(r#"{{"name":"A","profile":"P","beliefs":[],{field}}}"#),
        )
        .unwrap();
        let error = read_seed(path).unwrap_err();
        assert!(error.to_string().contains(path), "{field}: {error}");
    }
    for source in [
        r#"{"reflection":{"enabled":true}}"#,
        r#"{"vector":{"enabled":true,"materials":[true,false]}}"#,
        r#"{"vector":{"enabled":true,"materials":{"background":true,"background":false}}}"#,
    ] {
        fs::write(path, source).unwrap();
        let error = command_with_models(&dir, Some(&file)).unwrap_err();
        assert!(error.to_string().contains(path), "{source}: {error}");
        assert!(!dir.exists());
    }
}

#[test]
fn create_counts_distinct_backgrounds_by_scope_text_and_instant() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("docs.json");
    fs::write(
        &file,
        json!([
            {"text":"shared"}, {"text":"shared"},
            {"text":"shared","partner_id":"alice"}, {"text":"shared","partner_id":"alice"},
            {"text":"shared","partner_id":"bob"},
            {"text":"shared","occurred_at":"1970-01-01T09:00:00+09:00"},
            {"text":"shared","occurred_at":"1970-01-01T00:00:00Z"}
        ])
        .to_string(),
    )
    .unwrap();
    let output = command(
        [
            "--seed",
            crate::tests::SEED,
            "--home",
            root.path().to_str().unwrap(),
            "--persona",
            "aoi",
            "--backgrounds",
            file.to_str().unwrap(),
        ]
        .into_iter()
        .map(String::from),
    )
    .unwrap();
    assert!(
        output.contains("2 global backgrounds, 2 partner backgrounds."),
        "{output}"
    );
}

fn create_from(home: &Path, id: &str, from: &str, extra: &[&str]) -> Result<String> {
    command(
        [
            "--home",
            home.to_str().unwrap(),
            "--persona",
            id,
            "--from",
            from,
        ]
        .into_iter()
        .chain(extra.iter().copied())
        .map(String::from),
    )
}

#[test]
fn create_from_imports_only_distinct_global_backgrounds_and_preserves_source() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path();
    let dir = crate::tests::create(home);
    let c = &Cancel::new();
    let settings = r#"{"reflection":{"enabled":false}}"#;
    fs::write(dir.join("models.json"), settings).unwrap();
    crate::tests::record(&dir, "alice");
    let source = Psynive::open(&dir).unwrap();
    for time in [None, Some(0), Some(42), None, Some(42)] {
        source
            .record_background(&BeliefScope::Global, "shared", time, None, c)
            .unwrap();
    }
    source
        .record_background(
            &BeliefScope::Partner("bob".into()),
            "private",
            None,
            None,
            c,
        )
        .unwrap();
    let before = source.seed_template(c).unwrap();
    let traces = source.list_traces("alice").unwrap();
    assert_eq!(before.backgrounds.len(), 5);
    drop(source);

    let output = create_from(home, "copy", "aoi", &[]).unwrap();
    let fit = Psynive::seed_fit(&before.seed).unwrap();
    assert_eq!(
        output,
        format!(
            "Imported: 2 fixed beliefs, 0 revisable beliefs, 3 traits, 2 values, 3 global backgrounds, 0 partner backgrounds.\nReflection input before any experience: {} bytes.\nConsolidation input before any experience: {} bytes.\nPartner backgrounds and model settings were not copied from the source persona.\nThe learning direction override is not carried over.",
            fit.reflection_bytes, fit.consolidation_bytes
        )
    );
    let copy_dir = home.join("personas/copy");
    assert!(!copy_dir.join("models.json").exists());
    let copy = Psynive::open(&copy_dir).unwrap();
    assert!(copy.list_partners(c).unwrap().is_empty());
    let template = copy.seed_template(c).unwrap();
    assert_eq!(template.seed, before.seed);
    assert_eq!(
        template.backgrounds,
        [Some(0), Some(42), None].map(|occurred_at| NewBackground {
            scope: BeliefScope::Global,
            text: "shared".into(),
            occurred_at
        })
    );

    let source = Psynive::open(&dir).unwrap();
    assert_eq!(source.seed_template(c).unwrap(), before);
    assert_eq!(source.list_traces("alice").unwrap(), traces);
    assert_eq!(source.list_partners(c).unwrap(), ["alice", "bob"]);
    assert_eq!(
        fs::read_to_string(dir.join("models.json")).unwrap(),
        settings
    );
}

#[test]
fn create_from_checks_models_and_seed_fit_before_installing_settings() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path();
    crate::tests::create(home);
    let models = home.join("settings.json");
    let copy = home.join("personas/copy");
    let run = || create_from(home, "copy", "aoi", &["--models", models.to_str().unwrap()]);
    let busy = Psynive::open(&home.join("personas/aoi")).unwrap();
    fs::write(
        &models,
        json!({"vector":{"enabled":true,"materials":[]}}).to_string(),
    )
    .unwrap();
    assert!(run().unwrap_err().to_string().contains("vector.materials"));
    assert!(!copy.exists());
    drop(busy);
    fs::write(
        &models,
        json!({"reflection":generator(true, 1)}).to_string(),
    )
    .unwrap();
    let error = run().unwrap_err().to_string();
    assert!(
        error.contains("input_limit_bytes 1") && error.contains("--from"),
        "{error}"
    );
    assert!(!copy.exists());
    let settings = json!({"reflection":generator(true, 1_000_000)}).to_string();
    fs::write(&models, &settings).unwrap();
    assert!(run().unwrap().contains("(limit 1000000)"));
    assert_eq!(
        fs::read_to_string(copy.join("models.json")).unwrap(),
        settings
    );
}

#[test]
fn create_from_rejects_missing_busy_and_invalid_sources_and_existing_target() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path();
    let copy = home.join("personas/copy");
    let run = |from| {
        create_from(home, "copy", from, &[])
            .unwrap_err()
            .to_string()
    };
    assert_eq!(
        run("missing"),
        "Source persona 'missing': no persona exists for this ID"
    );
    assert!(!home.join("personas/missing").exists());
    let dir = crate::tests::create(home);
    let busy = Psynive::open(&dir).unwrap();
    let same = create_from(home, "aoi", "aoi", &[])
        .unwrap_err()
        .to_string();
    assert_eq!(same, "--from and --persona must specify different IDs.");
    let error = run("aoi");
    assert!(
        error.contains("in use") && error.contains("try again"),
        "{error}"
    );
    drop(busy);
    let invalid = Psynive::open(&home.join("personas/invalid")).unwrap();
    let mut seed = read_seed(crate::tests::SEED).unwrap();
    seed.voice = json!({"style":"invalid"});
    invalid.import_seed(&seed).unwrap();
    drop(invalid);
    assert!(run("invalid").contains("Invalid voice"));
    assert!(!copy.exists());
    let _busy = Psynive::open(&dir).unwrap();
    fs::create_dir(&copy).unwrap();
    let error = run("aoi");
    assert!(error.contains("'copy' already exists"), "{error}");
    assert_eq!(fs::read_dir(&copy).unwrap().count(), 0);
}
