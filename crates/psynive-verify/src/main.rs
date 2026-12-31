//! Runs persona verification scenarios and reports measurements.

mod anthropic;
mod claude_code;
mod cli;
mod codex;
mod extra;
mod generate;
mod measure;
mod openai;
mod prompt;
mod report;
mod runner;
mod script;
#[cfg(test)]
#[path = "../tests/mod.rs"]
mod tests;

use anthropic::{Anthropic, Credentials};
use psynive_core::Seed;
use runner::{Llm, Model};
use script::Script;
use std::{
    collections::HashSet,
    env, fs,
    io::Write,
    path::{Path, PathBuf},
    process::ExitCode,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const USAGE: &str = "Usage
  psynive-verify run --seed <seed.json> --out <dir> [--label <name>] [--provider <anthropic|openai|codex|claude-code>] [--model <id>] [--reflection-model <id>] [--effort <level>] [--reflection-effort <level>] [--answers <N>] [--judge-first] [--no-fallbacks] [--consolidate [--no-merge-direction]] [--keep-base | --base <base-dir>] <script.json>...
  psynive-verify generate --cases <cases.json> --out <out.json> [--provider <anthropic|openai|codex|claude-code>] [--model <id>] [--effort <level>] [--answers <N>] [--no-fallbacks]
  psynive-verify blind --out <judging-dir> --keys <key-dir> <run-dir>...
  psynive-verify tally --key <key.json> <judgments-file>

The default provider is anthropic. openai, codex and claude-code require --model and do not support --no-fallbacks.
--consolidate consolidates global Beliefs before the final question.
--no-merge-direction requires --consolidate and suppresses guidance only for merges.";

const DEFAULT_MODEL: &str = "claude-opus-5-5";
const DEFAULT_EFFORT: &str = "medium";
const DEFAULT_ANSWERS: usize = 1;

const MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;

fn read_response(reader: impl std::io::Read) -> std::io::Result<Vec<u8>> {
    use std::io::{self, Read};
    let mut bytes = Vec::new();
    reader
        .take(MAX_RESPONSE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_RESPONSE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Response exceeds 16 MiB.",
        ));
    }
    Ok(bytes)
}

fn parse_answers(value: &str) -> Result<usize> {
    value
        .parse::<usize>()
        .ok()
        .filter(|n| (1..=10).contains(n))
        .ok_or_else(|| USAGE.into())
}

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Provider {
    #[default]
    Anthropic,
    OpenAi,
    Codex,
    ClaudeCode,
}

impl Provider {
    fn parse(name: &str) -> Result<Self> {
        match name {
            "anthropic" => Ok(Self::Anthropic),
            "openai" => Ok(Self::OpenAi),
            "codex" => Ok(Self::Codex),
            "claude-code" => Ok(Self::ClaudeCode),
            _ => Err(USAGE.into()),
        }
    }

    fn uses_cli(self) -> bool {
        matches!(self, Self::Codex | Self::ClaudeCode)
    }

    fn model(self, id: Option<String>, no_fallbacks: bool) -> Result<String> {
        match self {
            Self::Anthropic => Ok(id.unwrap_or_else(|| DEFAULT_MODEL.into())),
            Self::OpenAi | Self::Codex | Self::ClaudeCode if !no_fallbacks => {
                id.ok_or_else(|| USAGE.into())
            }
            Self::OpenAi | Self::Codex | Self::ClaudeCode => Err(USAGE.into()),
        }
    }
}

struct Options {
    provider: Provider,
    consolidate: bool,
    no_merge_direction: bool,
    seed: PathBuf,
    out: PathBuf,
    label: String,
    scripts: Vec<PathBuf>,
    answer: Model,
    reflection: Model,
    answers: usize,
    judge_first: bool,
    no_fallbacks: bool,
    keep_base: bool,
    base: Option<PathBuf>,
}

impl Options {
    fn parse(mut args: impl Iterator<Item = String>) -> Result<Self> {
        if args.next().as_deref() != Some("run") {
            return Err(USAGE.into());
        }
        let mut seed = None;
        let mut out = None;
        let mut label = "default".to_owned();
        let mut scripts = Vec::new();
        let mut model = None;
        let mut provider = Provider::default();
        let mut consolidate = false;
        let mut no_merge_direction = false;
        let mut effort = DEFAULT_EFFORT.to_owned();
        let mut reflection_model = None;
        let mut reflection_effort = "medium".to_owned();
        let mut answers = DEFAULT_ANSWERS;
        let mut judge_first = false;
        let mut keep_base = false;
        let mut base = None;
        let mut no_fallbacks = false;
        while let Some(arg) = args.next() {
            let mut value = || {
                args.next()
                    .filter(|s| !s.is_empty() && !s.starts_with("--"))
                    .ok_or(USAGE)
            };
            match arg.as_str() {
                "--seed" => seed = Some(value()?.into()),
                "--out" => out = Some(Path::new(&value()?).components().collect::<PathBuf>()),
                "--label" => {
                    label = value()?;
                    if label.contains(['\n', '\r']) {
                        return Err("Labels cannot contain line breaks.".into());
                    }
                }
                "--model" => model = Some(value()?),
                "--provider" => provider = Provider::parse(&value()?)?,
                "--consolidate" => consolidate = true,
                "--no-merge-direction" => no_merge_direction = true,
                "--effort" => effort = value()?,
                "--reflection-model" => reflection_model = Some(value()?),
                "--reflection-effort" => reflection_effort = value()?,
                "--judge-first" => judge_first = true,
                "--answers" => answers = parse_answers(&value()?)?,
                "--keep-base" if base.is_none() && !keep_base => keep_base = true,
                "--base" if !keep_base && base.is_none() => {
                    base = Some(Path::new(&value()?).components().collect::<PathBuf>())
                }
                "--no-fallbacks" => no_fallbacks = true,
                s if s.starts_with('-') => return Err(USAGE.into()),
                _ => scripts.push(arg.into()),
            }
        }
        if no_merge_direction && !consolidate {
            return Err("--no-merge-direction requires --consolidate.".into());
        }
        if scripts.is_empty() {
            return Err(USAGE.into());
        }
        let model = provider.model(model, no_fallbacks)?;
        Ok(Self {
            provider,
            consolidate,
            no_merge_direction,
            seed: seed.ok_or(USAGE)?,
            out: out.ok_or(USAGE)?,
            label,
            scripts,
            reflection: Model {
                id: reflection_model.unwrap_or_else(|| model.clone()),
                effort: reflection_effort,
            },
            answer: Model { id: model, effort },
            answers,
            judge_first,
            no_fallbacks,
            keep_base,
            base,
        })
    }
}

fn read_seed(path: impl AsRef<std::path::Path>) -> Result<(Seed, String)> {
    let bytes = fs::read(path)?;
    let seed = prompt::parse_seed(&bytes)?;
    Ok((seed, measure::fingerprint(&bytes)))
}

fn run_llm(
    provider: Provider,
    credentials: &Credentials,
    no_fallbacks: bool,
) -> Result<Box<dyn Llm + '_>> {
    match provider {
        Provider::Anthropic => Ok(Box::new(Anthropic::new(
            credentials,
            no_fallbacks,
            anthropic::HttpSettings::RUN,
        )?)),
        Provider::OpenAi => Ok(Box::new(openai::OpenAi::new(
            credentials,
            anthropic::HttpSettings::RUN,
        )?)),
        Provider::ClaudeCode => Ok(Box::new(claude_code::ClaudeCode {
            executable: "claude".into(),
            credentials,
        })),
        Provider::Codex => Ok(Box::new(codex::Codex {
            executable: "codex".into(),
            credentials,
        })),
    }
}

fn run_command(options: &Options, credentials: &Credentials) -> Result<()> {
    let seed = read_seed(&options.seed)?;
    let llm = run_llm(options.provider, credentials, options.no_fallbacks)?;
    run_scripts(options, &seed, llm.as_ref(), credentials)
}

#[cfg(unix)]
fn file_identity(path: &Path) -> std::io::Result<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let metadata = path.metadata()?;
    Ok((metadata.dev(), metadata.ino()))
}

#[cfg(not(unix))]
fn file_identity(path: &Path) -> std::io::Result<PathBuf> {
    path.canonicalize()
}

fn reject_output_link(path: &Path) -> Result<()> {
    if path.is_symlink() {
        return Err(format!("Output cannot be a symbolic link ({}).", path.display()).into());
    }
    Ok(())
}

// Recheck links after generation, which may take a long time.
fn write_report(path: &Path, bytes: impl AsRef<[u8]>) -> Result<()> {
    if let Some(dir) = path.parent() {
        reject_output_link(dir)?;
    }
    reject_output_link(path)?;
    let temp = path.with_file_name(format!(".{}.tmp", measure::run_id("report")?));
    let mut file = fs::File::create_new(&temp)?;
    let written = file.write_all(bytes.as_ref());
    drop(file);
    if let Err(error) = written.and_then(|()| fs::rename(&temp, path)) {
        let _ = fs::remove_file(temp);
        return Err(error.into());
    }
    Ok(())
}

fn check_outputs(
    options: &Options,
    scripts: &[(Script, String)],
    sources: &HashSet<PathBuf>,
) -> Result<()> {
    let extra = options.out.join("extra");
    for folder in [&options.out, &extra] {
        reject_output_link(folder)?;
    }
    let mut files = HashSet::new();
    for path in sources {
        files.insert(file_identity(path)?);
    }
    if let Some(base) = &options.base {
        for name in extra::BASE_FILES {
            let path = base.join(name);
            if path.try_exists()? {
                files.insert(file_identity(&path)?);
            }
        }
    }
    let reports = scripts.iter().flat_map(|(script, _)| {
        let name = &script.name;
        [
            options.out.join(format!("{name}.md")),
            options.out.join(format!("{name}.json")),
            extra.join(format!("{name}.json")),
        ]
    });
    for path in reports.chain([options.out.join("summary.md")]) {
        reject_output_link(&path)?;
        if path.try_exists()? && (!path.is_file() || !files.insert(file_identity(&path)?)) {
            return Err(format!(
                "Run output overlaps with an input or another output ({}).",
                path.display()
            )
            .into());
        }
    }
    Ok(())
}

fn run_scripts(
    options: &Options,
    seed: &(Seed, String),
    llm: &dyn Llm,
    credentials: &Credentials,
) -> Result<()> {
    let seed_hash = &seed.1;
    let mut names = HashSet::new();
    let mut scripts = Vec::new();
    let mut sources = HashSet::from([options.seed.canonicalize()?]);
    for path in &options.scripts {
        sources.insert(path.canonicalize()?);
        let bytes = fs::read(path)?;
        let script: Script = serde_json::from_slice(&bytes)?;
        let name = &script.name;
        if Path::new(name).file_name() != Some(name.as_ref())
            || name.contains(['/', '\\', '\0'])
            || name.eq_ignore_ascii_case("summary")
            || !names.insert(name.to_lowercase())
        {
            return Err("Invalid, reserved, or duplicate script name.".into());
        }
        scripts.push((script, measure::fingerprint(&bytes)));
    }
    check_outputs(options, &scripts, &sources)?;
    let work = options.out.join("work");
    let home = psynive_core::Home::resolve(Some(&work))?;
    let personas = work.join("personas");
    if work.is_symlink() || personas.is_symlink() {
        return Err("work and personas cannot be symbolic links.".into());
    }
    for (script, _) in &scripts {
        let dest = home.persona_dir(&script.name)?;
        if dest.is_symlink() {
            return Err("The working directory cannot be a symbolic link.".into());
        }
        if dest.try_exists()? {
            let dest = dest.canonicalize()?;
            if sources.iter().any(|path| path.starts_with(&dest)) {
                return Err("Working directory overlaps with a script or Seed.".into());
            }
        }
    }
    if let Some(base) = &options.base {
        let source = base.canonicalize()?;
        let ancestor = options
            .out
            .ancestors()
            .find(|p| p.exists())
            .unwrap_or(Path::new("."));
        if ancestor.canonicalize()?.starts_with(&source)
            || (personas.exists() && personas.canonicalize()? == source)
            || (work.exists() && work.canonicalize()? == source)
            || (options.out.join("extra").exists()
                && options.out.join("extra").canonicalize()? == source)
        {
            return Err("Cannot write output inside a state copy.".into());
        }
        for (script, _) in &scripts {
            let dest = home.persona_dir(&script.name)?;
            if dest.exists() && source.starts_with(dest.canonicalize()?) {
                return Err("Working directory overlaps with the copy source.".into());
            }
        }
    }
    if options.keep_base {
        for (script, _) in &scripts {
            let name = format!("{}.base", script.name);
            if work.join(&name).try_exists()? || work.join(&name).is_symlink() {
                return Err(format!("Duplicate destination for state copy ({name}).").into());
            }
        }
    }
    fs::create_dir_all(&personas)?;
    let mut summary = report::summary_header();
    let mut answers = report::answer_header(true);
    for (script, script_hash) in scripts {
        let name = credentials.redact(&script.name).replace(['\n', '\r'], " ");
        eprintln!("Starting {name}");
        let run = runner::play(&home, seed, &script, options, llm)?;
        let redact = |s: &str| credentials.redact(s);
        let markdown = report::render(&script, options, &run, redact);
        write_report(
            &options.out.join(format!("{}.md", script.name)),
            credentials.redact(&markdown),
        )?;
        measure::write_record(options, &script, script_hash, seed_hash, &run, credentials)?;
        if let Some(extra) = &run.extra {
            extra.write(options, &script, &run, credentials)?;
        }
        summary.push_str(&report::summary_row(&script, &run));
        report::answer_rows(&mut answers, Some(&script.name), &run, redact);
        eprintln!("Finished {name}");
    }
    summary.push_str(&answers);
    write_report(
        &options.out.join("summary.md"),
        credentials.redact(&summary),
    )
}

fn execute(args: impl Iterator<Item = String>) -> Result<()> {
    let mut args = args.peekable();
    if matches!(args.peek().map(String::as_str), Some("blind" | "tally")) {
        print!("{}", measure::command(args)?);
        return Ok(());
    }
    let credentials = Credentials::from_env();
    let result = if args.peek().is_some_and(|s| s == "generate") {
        generate::command(args.skip(1), &credentials)
    } else {
        run_command(&Options::parse(args)?, &credentials)
    };
    result.map_err(|error| credentials.redact(&error.to_string()).into())
}

fn execute_os(args: impl Iterator<Item = std::ffi::OsString>) -> Result<()> {
    let args = args
        .map(|arg| {
            arg.into_string()
                .map_err(|_| "Command arguments must be valid UTF-8.")
        })
        .collect::<std::result::Result<Vec<_>, _>>()?;
    execute(args.into_iter())
}

fn main() -> ExitCode {
    match execute_os(env::args_os().skip(1)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}
