use super::*;
use serde_json::json;

fn settings() -> ModelSettings {
    serde_json::from_value(json!({
        "vector":{"enabled":true,"url":"http://127.0.0.1:5455/v1","model":"text-embedding-bge-m3","dimensions":1024,"max_chars":1500,"min_similarity":0.45,"materials":{"background":true,"conversation":false}},
        "reflection":{"enabled":true,"provider":"anthropic","model":"one","api_key_env":"REFLECT","input_limit_bytes":64000,"timeout_secs":90},
        "consolidation":{"enabled":false,"provider":"openai","model":"two","api_key_env":"OTHER","base_url":"http://localhost/v1","effort":"low","input_limit_bytes":40000,"timeout_secs":30},
        "knowledge":{"enabled":true,"model":"gpt-6-luna"}
    })).unwrap()
}

#[test]
fn independent_builders_and_json_round_trip() {
    let s = settings();
    assert_eq!(
        serde_json::from_str::<ModelSettings>(&serde_json::to_string(&s).unwrap()).unwrap(),
        s
    );
    let key = |name: &str| (name == "REFLECT").then(|| "fake".into());
    let mut knowledge = s.knowledge.unwrap();
    assert!(knowledge.build(&key).is_err());
    assert!(
        knowledge
            .build(&|name| {
                assert_eq!(name, "OPENAI_API_KEY");
                Some("fake".into())
            })
            .unwrap()
            .is_some()
    );
    knowledge.model = "unknown".into();
    assert!(knowledge.build(&|_| panic!()).is_err());
    knowledge.enabled = false;
    assert!(knowledge.build(&|_| panic!()).unwrap().is_none());
    let mut vector = s.vector.unwrap();
    assert_eq!(vector.min_similarity, Some(0.45));
    assert_eq!((vector.timeout_secs, vector.texts_per_call), (30, 8));
    assert!(vector.build(&|_| panic!()).unwrap().is_some());
    for min_similarity in [Some(1.5), Some(-0.1), Some(f64::NAN), Some(f64::INFINITY)] {
        vector.min_similarity = min_similarity;
        assert!(matches!(
            vector.build(&|_| panic!()),
            Err(Error::Invalid("min_similarity"))
        ));
    }
    vector.min_similarity = Some(0.45);
    for count in [0, 65] {
        vector.texts_per_call = count;
        assert!(vector.build(&key).is_err());
    }
    vector.api_key_env = Some("VECTOR".into());
    vector.enabled = false;
    assert!(vector.build(&|_| panic!()).unwrap().is_none());
    let generator = s.reflection.unwrap().build(&key).unwrap().unwrap();
    assert_eq!(generator.model_id(), "one");
    assert!(
        s.consolidation
            .unwrap()
            .build(&|_| panic!())
            .unwrap()
            .is_none()
    );
}

#[test]
#[ignore = "requires the local BGE-M3 server on port 5455"]
fn local_bge_m3_embedding() {
    let built = settings()
        .vector
        .unwrap()
        .build(&|_| None)
        .unwrap()
        .unwrap();
    let embedding = built.as_embedding();
    assert_eq!(embedding.min_similarity, Some(0.45));
    let (_dir, sdk) = setup();
    let cancel = Cancel::new();
    let mine = sdk
        .record_background(
            &BeliefScope::Partner("alice".into()),
            "アリスは来月、海の近くの町へ引っ越す予定だ。",
            None,
            None,
            &cancel,
        )
        .unwrap();
    sdk.record_background(
        &BeliefScope::Partner("bob".into()),
        "ボブも来月、海の近くの町へ引っ越す予定だ。",
        None,
        None,
        &cancel,
    )
    .unwrap();
    sdk.record_background(
        &BeliefScope::Global,
        "好きな果物はりんごと梨である。",
        None,
        None,
        &cancel,
    )
    .unwrap();
    let said = sdk
        .record_utterance(
            &UtteranceInput {
                partner_id: "alice".into(),
                session_id: "s".into(),
                text: "最近、住む場所を変えようかと考えている".into(),
                occurred_at: 1,
                dedupe_key: None,
            },
            &cancel,
        )
        .unwrap();
    let vectorize = |partner: &str| {
        let mut saved = 0;
        for _ in 0..20 {
            let report = sdk.run_vector_step(partner, &embedding, &cancel).unwrap();
            assert_eq!((report.api_error, report.failed), (None, 0));
            saved += report.saved;
            if report.idle {
                return saved;
            }
        }
        panic!("vector steps did not become idle");
    };
    // Alice's background and the shared one; not her conversation, not Bob's background.
    assert_eq!(vectorize("alice"), 2);
    assert_eq!(vectorize("bob"), 1);
    // This model needs a lower configured search threshold for paraphrases.
    let search = |query: &str| {
        sdk.search_memories(
            &SearchMemoriesInput {
                partner_id: "alice".into(),
                query: query.into(),
                ..Default::default()
            },
            Some(&embedding),
            &cancel,
        )
        .unwrap()
    };
    let found = search("住まいの移転について");
    assert_eq!(found.semantic, SemanticSearch::Used);
    assert_eq!(found.items[0].input_id, mine);
    assert!(found.items.iter().all(|i| i.input_id != said.input_id));
    assert!(found.items.iter().all(|i| !i.text.contains("ボブ")));
    let shared = search("フルーツの好み");
    assert_eq!(
        shared.items[0].source,
        MemorySource::Background(BeliefScope::Global)
    );
}

#[test]
fn unknown_fields_fail_before_key_lookup_only_in_enabled_sections() {
    fn check<T: serde::de::DeserializeOwned>(section: &str, nested: bool, job: Learning<'_>) {
        let mut config = serde_json::to_value(settings()).unwrap();
        let target = if nested {
            &mut config[section]["materials"]
        } else {
            &mut config[section]
        };
        target["baseUrl"] = json!("http://localhost:8080");
        let bytes = serde_json::to_vec(&config).unwrap();
        let models = ModelsJson::parse(&bytes).unwrap();
        assert!(
            matches!(models.section::<T>(job), Err(Error::Json(e)) if e.to_string().contains("baseUrl")),
            "{job:?}"
        );
        let root = tempdir().unwrap();
        let home = Home::resolve(Some(root.path())).unwrap();
        let dir = home.persona_dir("aoi").unwrap();
        let persona =
            Persona::create(&home, "aoi", &seed(), &[], Some(&bytes), &Cancel::new()).unwrap();
        let key = |_: &str| panic!("unexpected key lookup for {job:?}");
        assert!(matches!(persona.learner(job, &key), Err(Error::Json(_))));

        config[section]["enabled"] = json!(false);
        let bytes = serde_json::to_vec(&config).unwrap();
        let models = ModelsJson::parse(&bytes).unwrap();
        assert!(models.section::<T>(job).unwrap().is_none());
        std::fs::write(dir.join("models.json"), bytes).unwrap();
        assert!(persona.learner(job, &key).unwrap().is_none());
    }

    check::<GeneratorSettings>("reflection", false, Learning::Reflection);
    let vector = Learning::Vector {
        partner_id: "alice",
    };
    check::<VectorSettings>("vector", false, vector);
    check::<VectorSettings>("vector", true, vector);
    check::<KnowledgeSettings>(
        "knowledge",
        false,
        Learning::Knowledge {
            partner_id: "alice",
        },
    );
}

#[test]
fn whole_settings_reject_unknown_fields_even_in_disabled_sections() {
    let mut config = serde_json::to_value(settings()).unwrap();
    config["consolidation"]["baseUrl"] = json!("http://localhost:8080");
    assert!(serde_json::from_value::<ModelSettings>(config.clone()).is_err());
    let models = ModelsJson::parse(&serde_json::to_vec(&config).unwrap()).unwrap();
    assert!(
        models
            .section::<GeneratorSettings>(Learning::Consolidation)
            .unwrap()
            .is_none()
    );
}
