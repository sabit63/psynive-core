mod admin;
mod manage;
mod operations;

use psynive_core::{
    ApiError, Cancel, Persona, Psynive, ReflectionGenerator, ReflectionReply, ReflectionRequest,
    ReflectionRun, TokenUsage, UtteranceInput,
};
use std::path::{Path, PathBuf};

pub const SEED: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../psynive-verify/scripts/seed.json"
);

pub fn create(root: &Path) -> PathBuf {
    let home = psynive_core::Home::resolve(Some(root)).unwrap();
    let seed = crate::create::read_seed(SEED).unwrap();
    let persona = Persona::create(&home, "aoi", &seed, &[], None, &Cancel::new()).unwrap();
    persona.dir().to_owned()
}

pub fn home_of(dir: &Path) -> &str {
    dir.parent().unwrap().parent().unwrap().to_str().unwrap()
}

pub fn record(dir: &Path, partner: &str) {
    Psynive::open(dir)
        .unwrap()
        .record_utterance(
            &UtteranceInput {
                partner_id: partner.into(),
                session_id: "session".into(),
                text: "Hello".into(),
                occurred_at: 1,
                dedupe_key: None,
            },
            &Cancel::new(),
        )
        .unwrap();
}

struct Unparsable {
    input_limit_bytes: u32,
}

impl ReflectionGenerator for Unparsable {
    fn model_id(&self) -> &str {
        "test"
    }

    fn input_limit_bytes(&self) -> u32 {
        self.input_limit_bytes
    }

    fn generate(
        &self,
        _request: &ReflectionRequest,
        _cancel: &Cancel,
    ) -> Result<ReflectionReply, ApiError> {
        Ok(ReflectionReply {
            text: "{".into(),
            usage: TokenUsage::default(),
            stop_reason: None,
        })
    }
}

pub fn reflect(dir: &Path, input_limit_bytes: u32) -> ReflectionRun {
    Psynive::open(dir)
        .unwrap()
        .run_reflection_step(&Unparsable { input_limit_bytes }, &Cancel::new())
        .unwrap()
        .unwrap()
}

#[test]
fn list_is_sorted_and_keeps_one_line_per_candidate() {
    use std::fs;
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("home");
    let list = || {
        crate::ls(
            ["--home", path.to_str().unwrap()]
                .into_iter()
                .map(String::from),
        )
        .unwrap()
    };
    assert_eq!(list(), format!("No personas in {}.", path.display()));
    assert_eq!(
        execute(
            [
                "list".to_owned(),
                "--home".to_owned(),
                path.to_str().unwrap().to_owned()
            ]
            .into_iter()
        )
        .unwrap_err()
        .to_string(),
        crate::USAGE
    );
    assert!(!path.exists());
    let home = psynive_core::Home::resolve(Some(&path)).unwrap();
    let mut seed = crate::create::read_seed(SEED).unwrap();
    seed.name = "Aoi\tBlue\u{1b}".into();
    Persona::create(&home, "z", &seed, &[], None, &Cancel::new()).unwrap();
    let damaged = create(&path);
    fs::remove_file(damaged.join("memory.db")).unwrap();
    fs::create_dir(home.persona_dir("empty").unwrap()).unwrap();
    drop(Psynive::open(&home.persona_dir("unseeded").unwrap()).unwrap());
    assert_eq!(
        list(),
        "aoi  (missing or empty memory.db)\nempty  (missing persona.db)\nunseeded  (missing Seed)\nz  Aoi\\tBlue\\u{1b}"
    );
}

#[cfg(unix)]
pub(crate) fn shell_words(command: &str) -> Vec<String> {
    let output = std::process::Command::new("sh")
        .arg("-c")
        .arg(format!(r"printf '%s\0' {command}"))
        .output()
        .unwrap();
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    let mut words = text.split_terminator('\0');
    assert_eq!(words.next(), Some("psynive-ops"));
    words.map(String::from).collect()
}

pub(crate) fn execute(args: impl Iterator<Item = String>) -> crate::Result<()> {
    crate::execute(args, &mut std::io::sink(), &mut std::io::sink(), None)
}

#[test]
fn injected_learning_ignores_settings_and_unlocks_before_observation() {
    use std::ops::ControlFlow;
    let root = tempfile::tempdir().unwrap();
    let dir = create(root.path());
    record(&dir, "alice");
    std::fs::write(dir.join("models.json"), "{").unwrap();
    let mut out = Vec::new();
    let mut err = Vec::new();
    let mut count = 0;
    let generator = Unparsable {
        input_limit_bytes: u32::MAX,
    };
    crate::execute(
        [
            "learn",
            "reflection",
            "--persona",
            "aoi",
            "--home",
            home_of(&dir),
            "--max-steps",
            "10",
        ]
        .into_iter()
        .map(str::to_owned),
        &mut out,
        &mut err,
        Some(crate::Hooks::Reflection(&generator, &mut |run| {
            count += 1;
            assert!(matches!(
                run.result,
                psynive_core::ReflectionResult::Invalid(_)
            ));
            assert_eq!(Psynive::open(&dir)?.list_model_calls()?.len(), count);
            Ok(if count == 2 {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            })
        })),
    )
    .unwrap();
    assert_eq!(count, 2);
    assert!(out.is_empty() && err.is_empty());
}

#[test]
fn injected_learning_rejects_execution_limits() {
    let root = tempfile::tempdir().unwrap();
    let generator = Unparsable {
        input_limit_bytes: u32::MAX,
    };
    for option in ["--wait-in-use", "--retry-api", "--max-calls-24h"] {
        let error = crate::execute(
            [
                "learn",
                "reflection",
                "--persona",
                "aoi",
                "--home",
                root.path().to_str().unwrap(),
                option,
                "1",
            ]
            .into_iter()
            .map(str::to_owned),
            &mut std::io::sink(),
            &mut std::io::sink(),
            Some(crate::Hooks::Reflection(
                &generator,
                &mut |_| unreachable!(),
            )),
        )
        .unwrap_err();
        assert_eq!(error.to_string(), crate::USAGE, "{option}");
    }
}
