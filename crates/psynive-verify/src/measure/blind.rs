use super::{
    KEY_KIND, Key, KeyInput, KeyRun, Number, RUN_KIND, Record, VERSION, fnv1a, question, read_json,
    valid_run_id, validate_inputs,
};
use crate::{
    Result, report,
    script::{Judge, validate_judges},
};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fmt::Write as _,
    fs,
    io::Write as _,
    path::{Path, PathBuf},
};

fn validate(record: &Record) -> Result<()> {
    if record.kind != RUN_KIND || record.version != VERSION {
        return Err("Incorrect run record kind or version.".into());
    }
    if !valid_run_id(&record.run_id) {
        return Err("Specify run_id as 16 hexadecimal digits.".into());
    }
    validate_judges(&record.judge)?;
    validate_inputs(
        record.stopped.as_deref(),
        record
            .inputs
            .iter()
            .map(|input| input.conditions.as_slice()),
    )?;
    for input in &record.inputs {
        let mut seen = HashSet::new();
        for answer in &input.answers {
            let settings = &record.settings;
            if answer.model_unverified && !settings.provider.uses_cli() {
                return Err("Unverified response model requires a CLI provider.".into());
            }
            // Older CLI records used "unknown" when the command omitted the model.
            super::validate_model(
                settings.provider,
                &settings.answer_model,
                (answer.model != "unknown").then_some(answer.model.as_str()),
            )?;
            if !(1..=input.planned).contains(&answer.index) || !seen.insert(answer.index) {
                return Err("Response index out of range or duplicated.".into());
            }
        }
    }
    Ok(())
}

fn read_records(dirs: &[PathBuf]) -> Result<Vec<Record>> {
    let mut paths = Vec::new();
    for dir in dirs {
        for entry in fs::read_dir(dir).map_err(|err| format!("{}: {err}", dir.display()))? {
            let path = entry?.path();
            if path.extension().is_some_and(|ext| ext == "json") && !path.is_dir() {
                paths.push(path);
            }
        }
    }
    paths.sort();
    let mut records = Vec::new();
    let mut ids = HashSet::new();
    for path in paths {
        let record: Record = read_json(&path)?;
        validate(&record).map_err(|err| format!("{}: {err}", path.display()))?;
        if !ids.insert(record.run_id.clone()) {
            return Err(format!("{}: duplicate run_id {}", path.display(), record.run_id).into());
        }
        if record.judge.is_empty() {
            eprintln!("Skipping {} because judge is empty.", path.display());
        }
        records.push(record);
    }
    records.sort_by(|a, b| (&a.label, &a.run_id).cmp(&(&b.label, &b.run_id)));
    Ok(records)
}

struct Group<'a> {
    judge: &'a Judge,
    records: Vec<&'a Record>,
}

fn groups(records: &[Record]) -> Result<Vec<Group<'_>>> {
    let mut groups = BTreeMap::new();
    let mut settings = HashMap::new();
    for record in records {
        let script = &record.script;
        let label = &record.label;
        let first = settings.entry((script, label)).or_insert(&record.settings);
        if first.base_run_id != record.settings.base_run_id {
            return Err(format!("Different settings for the same script and label ({script}, {label}). The starting states differ.").into());
        }
        if *first != &record.settings {
            return Err(format!(
                "Different settings for the same script and label ({script}, {label})."
            )
            .into());
        }
        for judge in &record.judge {
            let group = groups.entry((script, &judge.id)).or_insert_with(|| Group {
                judge,
                records: Vec::new(),
            });
            if group.judge != judge {
                return Err(
                    format!("Different judge definitions ({script}, {}).", judge.id).into(),
                );
            }
            group.records.push(record);
        }
    }
    Ok(groups.into_values().collect())
}

pub(super) fn group_id<'a>(
    script: &str,
    judge: &Judge,
    ids: impl Iterator<Item = &'a String>,
) -> Result<String> {
    let mut ids: Vec<_> = ids.collect();
    ids.sort_unstable();
    let bytes = serde_json::to_vec(&(script, judge, ids))?;
    Ok(format!("{:012x}", fnv1a(&bytes) >> 16))
}

impl From<&Record> for KeyRun {
    fn from(record: &Record) -> Self {
        let mut answers = record.inputs.iter().flat_map(|input| &input.answers);
        let model_unverified = answers
            .clone()
            .any(|a| a.model_unverified || a.model == "unknown");
        Self {
            actual_model: answers
                .next()
                .filter(|_| !model_unverified)
                .map(|a| a.model.clone()),
            model_unverified,
            run_id: record.run_id.clone(),
            label: record.label.clone(),
            settings: record.settings.clone(),
            stopped: record.stopped.clone(),
            inputs: record
                .inputs
                .iter()
                .map(|input| KeyInput {
                    conditions: input.conditions.clone(),
                    planned: input.planned,
                    success: input.answers.len(),
                })
                .collect(),
        }
    }
}

fn prepare(group: Group<'_>) -> Result<(Key, String)> {
    let script = &group.records[0].script;
    let judge = group.judge;
    let id = group_id(script, judge, group.records.iter().map(|r| &r.run_id))?;
    let mut answers = Vec::new();
    for record in &group.records {
        for (i, input) in record.inputs.iter().enumerate() {
            for answer in &input.answers {
                answers.push((&record.run_id, i + 1, answer));
            }
        }
    }
    if answers.is_empty() {
        return Err(format!("No responses at all ({script}, {}).", judge.id).into());
    }
    // Put the identifier last because changing only the final digit barely affects the high bits of FNV.
    answers.sort_by_cached_key(|(run, input, answer)| {
        fnv1a(format!("{run}/{input}/{}/{id}", answer.index).as_bytes())
    });
    let mut markdown = format!(
        "# {id}\n\n{}\nWrite `id: {id}` on the first line. Starting on the second line, write the response number, a space, and the mark, one entry per line. Do not include explanations or totals.\n",
        question(judge)
    );
    let mut numbers = Vec::with_capacity(answers.len());
    for (i, (run_id, input, answer)) in answers.into_iter().enumerate() {
        let number = i + 1;
        writeln!(markdown, "\n## {number}\n")?;
        markdown.push_str(&report::block(&answer.text));
        numbers.push(Number {
            number,
            run_id: run_id.clone(),
            input,
            index: answer.index,
            chars: answer.text.chars().count(),
        });
    }
    let key = Key {
        kind: KEY_KIND.into(),
        version: VERSION,
        id,
        script: script.clone(),
        judge: judge.clone(),
        runs: group.records.into_iter().map(KeyRun::from).collect(),
        numbers,
    };
    Ok((key, markdown))
}

fn write_new(path: &Path, bytes: &[u8]) -> Result<()> {
    fs::File::create_new(path)
        .and_then(|mut file| file.write_all(bytes))
        .map_err(|err| format!("{}: {err}", path.display()).into())
}

pub(super) fn write(out: &Path, keys: &Path, dirs: &[PathBuf]) -> Result<String> {
    let records = read_records(dirs)?;
    let groups = groups(&records)?;
    fs::create_dir_all(out)?;
    fs::create_dir_all(keys)?;
    let out = out.canonicalize()?;
    let keys = keys.canonicalize()?;
    if out.starts_with(&keys) || keys.starts_with(&out) {
        return Err("The judging and key directories cannot be the same or nested.".into());
    }
    let mut files = Vec::new();
    let mut summary = String::new();
    let mut ids = HashSet::new();
    for group in groups {
        let (key, markdown) = prepare(group)?;
        if !ids.insert(key.id.clone()) {
            return Err(format!("Duplicate identifier {}.", key.id).into());
        }
        writeln!(
            summary,
            "{}\t{}\t{}\truns: {}\tresponses: {}",
            key.id,
            key.script.replace(['\n', '\r', '\t'], " "),
            key.judge.id,
            key.runs.len(),
            key.numbers.len()
        )?;
        files.push((
            keys.join(format!("{}.json", key.id)),
            serde_json::to_vec_pretty(&key)?,
        ));
        files.push((out.join(format!("{}.md", key.id)), markdown.into_bytes()));
    }
    for (path, _) in &files {
        if path.is_symlink() || path.try_exists()? {
            return Err(format!("{} already exists.", path.display()).into());
        }
    }
    for (path, bytes) in files {
        write_new(&path, &bytes)?;
    }
    Ok(summary)
}
