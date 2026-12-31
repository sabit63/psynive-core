use crate::{
    Credentials, DEFAULT_ANSWERS, DEFAULT_EFFORT, Llm, Model, Provider, Result, USAGE,
    parse_answers, run_llm,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::HashSet, fs, io::Write, path::PathBuf};

#[derive(Deserialize, Serialize)]
struct Case {
    id: String,
    system: String,
    messages: Vec<Message>,
    #[serde(skip_deserializing)]
    answers: Vec<Value>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Message {
    role: String,
    content: String,
}

pub(super) struct Options {
    provider: Provider,
    cases: Vec<Case>,
    out: PathBuf,
    model: Model,
    answers: usize,
    no_fallbacks: bool,
}

impl Options {
    pub(super) fn parse(mut args: impl Iterator<Item = String>) -> Result<Self> {
        let mut cases = None;
        let mut out = None;
        let mut provider = Provider::default();
        let mut id = None;
        let mut effort = DEFAULT_EFFORT.to_owned();
        let mut answers = DEFAULT_ANSWERS;
        let mut no_fallbacks = false;
        while let Some(arg) = args.next() {
            let mut value = || {
                args.next()
                    .filter(|s| !s.is_empty() && !s.starts_with("--"))
                    .ok_or(USAGE)
            };
            match arg.as_str() {
                "--cases" => cases = Some(value()?),
                "--out" => out = Some(value()?.into()),
                "--provider" => provider = Provider::parse(&value()?)?,
                "--model" => id = Some(value()?),
                "--effort" => effort = value()?,
                "--answers" => answers = parse_answers(&value()?)?,
                "--no-fallbacks" => no_fallbacks = true,
                _ => return Err(USAGE.into()),
            }
        }
        let model = Model {
            id: provider.model(id, no_fallbacks)?,
            effort,
        };
        let out = out.ok_or(USAGE)?;
        let cases: Vec<Case> = serde_json::from_slice(&fs::read(cases.ok_or(USAGE)?)?)?;
        if cases.is_empty() {
            return Err("No cases specified.".into());
        }
        let mut ids = HashSet::new();
        for case in &cases {
            if !ids.insert(&case.id) {
                return Err("Duplicate case id.".into());
            }
            if case.system.trim().is_empty() || case.messages.is_empty() {
                return Err("system and messages cannot be empty.".into());
            }
        }
        Ok(Self {
            provider,
            cases,
            out,
            model,
            answers,
            no_fallbacks,
        })
    }

    pub(super) fn generate(self, llm: &dyn Llm, credentials: &Credentials) -> Result<()> {
        let mut file = fs::File::create_new(self.out)?;
        let redact = |s: &str| credentials.redact(s);
        let mut stopped = None;
        let mut completed = Vec::new();
        for mut case in self.cases {
            let messages = case
                .messages
                .iter()
                .map(|message| json!(message))
                .collect::<Vec<_>>();
            for index in 1..=self.answers {
                let call = llm
                    .send(&self.model, &case.system, &messages, None)
                    .checked();
                match call.result {
                    Ok(reply) => {
                        let mut answer = json!({
                            "index": index,
                            "model": redact(call.model.as_deref().unwrap_or("unknown")),
                            "text": redact(&reply.text)
                        });
                        if self.provider.uses_cli() {
                            if let Err(error) = crate::measure::validate_model(
                                self.provider,
                                &self.model.id,
                                call.model.as_deref(),
                            ) {
                                stopped = Some(error.to_string());
                                break;
                            }
                            if call.model.is_none() {
                                answer["model"] = json!(redact(&self.model.id));
                                answer["model_unverified"] = json!(true);
                            }
                        }
                        case.answers.push(answer);
                    }
                    Err(error) => {
                        stopped = Some(redact(&format!(
                            "Response failed ({}, attempt {index}, {})",
                            case.id,
                            call.failure(&error)
                        )));
                        break;
                    }
                }
            }
            case.id = redact(&case.id);
            case.system = redact(&case.system);
            for message in &mut case.messages {
                message.role = redact(&message.role);
                message.content = redact(&message.content);
            }
            completed.push(case);
            if stopped.is_some() {
                break;
            }
        }
        let mut record = json!({
            "kind": "psynive-generate", "version": 1,
            "settings": {
                "provider": self.provider,
                "answer_model": redact(&self.model.id), "answer_effort": redact(&self.model.effort),
                "answers": self.answers, "no_fallbacks": self.no_fallbacks
            },
            "stopped": stopped, "cases": completed
        });
        if self.provider.uses_cli() {
            record["settings"]["cli_version"] = json!(llm.version());
        }
        file.write_all(&serde_json::to_vec_pretty(&record)?)?;
        match stopped {
            Some(reason) => Err(reason.into()),
            None => Ok(()),
        }
    }
}

pub(super) fn command(args: impl Iterator<Item = String>, credentials: &Credentials) -> Result<()> {
    let options = Options::parse(args)?;
    let llm = run_llm(options.provider, credentials, options.no_fallbacks)?;
    options.generate(llm.as_ref(), credentials)
}
