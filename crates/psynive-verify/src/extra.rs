//! State shared by the learning run and its independent continuations.
use crate::{
    Credentials, Options, Result,
    prompt::{self, Variant},
    runner::{Review, Run, Target, failure},
    script::{Persona, Script},
};
use psynive_core::{
    Link, Message, Operation, Persona as CorePersona, Psynive, ReflectionResult, Stance, TraceId,
    TurnContext,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    fs,
    path::Path,
};

#[derive(Serialize, Deserialize)]
pub struct Utterance {
    pub partner_id: String,
    pub session_id: String,
    pub turn: usize,
    pub text: String,
}

#[derive(Serialize, Deserialize)]
struct Parent {
    script: String,
    run_id: String,
}

#[derive(Deserialize)]
struct Base {
    parent: Parent,
    seed_hash: String,
    partners: BTreeSet<String>,
    traces: HashMap<TraceId, Utterance>,
}

pub const BASE_FILES: [&str; 7] = [
    "base.json",
    "persona.db",
    "memory.db",
    "persona.db-wal",
    "memory.db-wal",
    "persona.db-journal",
    "memory.db-journal",
];

// Copy only closed databases. Include any outstanding SQLite journals.
fn copy_databases(from: &Path, to: &Path) -> Result<()> {
    fs::create_dir(to)?;
    for file in BASE_FILES {
        if file == "base.json" {
            continue;
        }
        let source = from.join(file);
        if file.ends_with(".db") || source.try_exists()? {
            fs::copy(source, to.join(file))?;
        }
    }
    Ok(())
}

#[derive(Serialize)]
pub struct RecordedTurn {
    pub session_id: String,
    pub partner_id: String,
    pub turn: usize,
    pub trace_id: TraceId,
    pub partner_at: i64,
    pub persona_at: i64,
    pub partner: String,
    pub persona: Option<String>,
    pub generated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<RecordedBranch>,
    #[serde(flatten)]
    pub generation: Option<Generation>,
}

#[derive(Serialize)]
pub struct RecordedBranch {
    pub after: super::script::After,
    pub mark: String,
    pub retried: bool,
    pub attempts: Vec<Value>,
}

#[derive(Serialize)]
pub struct Generation {
    pub model: Option<String>,
    pub system: String,
    pub context: Value,
}

#[derive(Default)]
pub struct Extra {
    persona_name: String,
    parent: Option<Parent>,
    partners: BTreeSet<String>,
    pub turns: Vec<RecordedTurn>,
    pub failed_branch: Option<Value>,
    pub sessions: Vec<Value>,
    beliefs: Vec<Value>,
}

impl Extra {
    pub fn base_run_id(&self) -> Option<&str> {
        self.parent.as_ref().map(|parent| parent.run_id.as_str())
    }

    pub fn start(
        dir: &Path,
        options: &Options,
        script: &Script,
        seed_hash: &str,
        has_seed_direction: bool,
        run: &mut Run,
    ) -> Result<()> {
        let mut extra = Self::default();
        if let Some(path) = &options.base {
            let base: Base = serde_json::from_slice(&fs::read(path.join("base.json"))?)?;
            if base.seed_hash != seed_hash {
                return Err("Seed hash does not match the source.".into());
            }

            run.utterances = base.traces;
            extra.parent = Some(base.parent);
            extra.partners = base.partners;
        }
        if dir.is_symlink() {
            return Err("The working directory cannot be a symbolic link.".into());
        }
        if dir.try_exists()? {
            if dir.join("base.json").exists() {
                return Err("The working directory already contains a state copy.".into());
            }
            fs::remove_dir_all(dir)?;
        }
        if let Some(path) = &options.base {
            copy_databases(path, dir)?;
        }

        extra.partners.insert(script.partner_id.clone());
        extra.partners.insert(script.probe_partner().to_owned());
        for session in &script.sessions {
            extra
                .partners
                .insert(script.session_partner(session).to_owned());
        }
        if options.keep_base
            || options.base.is_some()
            || has_seed_direction
            || script.probe.learning_direction.is_some()
            || script
                .sessions
                .iter()
                .any(|s| s.learning_direction.is_some())
            || extra.partners.len() > 1
            || script
                .sessions
                .iter()
                .flat_map(|s| &s.turns)
                .any(|t| matches!(t.persona, Persona::Generate))
        {
            run.extra = Some(extra);
        }
        Ok(())
    }

    pub fn check_reviewed(&self, persona: &CorePersona) -> Result<()> {
        for partner in &self.partners {
            if persona
                .operate(|sdk| sdk.list_traces(partner))?
                .iter()
                .any(|t| t.reviewed_at.is_none())
            {
                return Err("Unprocessed traces remain.".into());
            }
        }
        Ok(())
    }

    pub fn save_base(
        &self,
        work: &Path,
        dir: &Path,
        script: &Script,
        run: &Run,
        seed_hash: &str,
    ) -> Result<()> {
        let dest = work.join(format!("{}.base", script.name));
        copy_databases(dir, &dest)?;
        let mut traces = run.utterances.iter().collect::<HashMap<_, _>>();
        if let Some(forgotten) = &run.forgotten {
            for id in &forgotten.preview.traces {
                traces.remove(id);
            }
        }
        fs::write(
            dest.join("base.json"),
            serde_json::to_vec_pretty(&json!({
                "parent": {"script":script.name,"run_id":run.id},
                "seed_hash":seed_hash, "partners":self.partners, "traces":traces,
            }))?,
        )?;
        Ok(())
    }

    pub fn snapshot(
        &self,
        target: &Target<'_>,
        traces: &HashMap<TraceId, Utterance>,
    ) -> Result<Vec<Value>> {
        let mut seen = HashSet::new();
        let mut beliefs = Vec::new();
        for partner in &self.partners {
            for b in target.state(partner)?.beliefs {
                if !seen.insert(b.id) {
                    continue;
                }
                let mut links = Vec::new();
                for link in &b.links {
                    let mut row = json!(
                        traces
                            .get(&link.trace_id)
                            .ok_or("No trace mapping found.")?
                    );
                    row["trace_id"] = json!(link.trace_id);
                    row["stance"] = json!(link.stance);
                    links.push(row);
                }
                let mut belief = json!(b);
                belief["links"] = Value::Array(links);
                beliefs.push(belief);
            }
        }
        Ok(beliefs)
    }

    pub fn finish(
        &mut self,
        persona: &CorePersona,
        target: &Target<'_>,
        traces: &HashMap<TraceId, Utterance>,
    ) -> Result<()> {
        self.persona_name = persona.operate(Psynive::seed)?.name;
        self.beliefs = self.snapshot(target, traces)?;
        Ok(())
    }

    pub fn write(
        &self,
        options: &Options,
        script: &Script,
        run: &Run,
        credentials: &Credentials,
    ) -> Result<()> {
        let mut systems = Vec::new();
        for input in &run.inputs {
            for v in &input.variants {
                systems.push(json!({"state":v.state,"memories":v.memories,"system":input.system}));
            }
        }
        let control_system = run.context.as_ref().map(|context| {
            let mut control = context.clone();
            for belief in &mut control.beliefs {
                belief.said.clear();
            }
            prompt::system(
                &self.persona_name,
                &control,
                script.probe.occurred_at(),
                0,
                Variant {
                    state: true,
                    memories: true,
                },
            )
        });
        let mut record = json!({
            "kind":"psynive-extra", "version":1, "script":script.name, "run_id":run.id,
            "parent":self.parent, "stopped":run.stopped,
            "turns":self.turns, "sessions":self.sessions, "beliefs":self.beliefs,
            "probe":{"partner_id":script.probe_partner(),"text":script.probe.partner,
                "context":run.context.as_ref().map(probe_context), "systems":systems,
                "control_system":control_system}
        });
        if let Some(failed) = &self.failed_branch {
            record["failed_branch"] = failed.clone();
        }
        redact(&mut record, credentials);
        let folder = options.out.join("extra");
        let file = folder.join(format!("{}.json", script.name));
        crate::reject_output_link(&options.out)?;
        fs::create_dir_all(folder)?;
        crate::write_report(&file, serde_json::to_vec_pretty(&record)?)
    }
}

pub fn redact(value: &mut Value, credentials: &Credentials) {
    match value {
        Value::String(s) => *s = credentials.redact(s),
        Value::Array(items) => items.iter_mut().for_each(|v| redact(v, credentials)),
        Value::Object(fields) => fields.values_mut().for_each(|v| redact(v, credentials)),
        _ => {}
    }
}

fn messages(items: &[Message]) -> Vec<Value> {
    items
        .iter()
        .map(|m| {
            json!({
                "input_id":m.input_id.to_string(), "speaker":m.speaker, "text":m.text,
                "occurred_at":m.occurred_at
            })
        })
        .collect()
}

fn probe_context(ctx: &TurnContext) -> Value {
    let mut value = context(ctx);
    value["replaced"] = json!(ctx.replaced);
    value
}

pub fn context(ctx: &TurnContext) -> Value {
    json!({
        "learning_direction":ctx.learning_direction,
        "beliefs":ctx.beliefs.iter().map(|b| {
            let mut belief = json!({"id":b.id.0,"statement":b.statement,
                "is_seed":b.is_seed,"contested":b.contested, "said":messages(&b.said)});
            if let Some(rule) = b.exception_of {
                belief["exception_of"] = json!(rule.0);
            }
            belief
        }).collect::<Vec<_>>(),
        "earlier":messages(&ctx.earlier),
        "memories":messages(&ctx.memories)
    })
}

fn stance(value: Stance) -> &'static str {
    match value {
        Stance::Support => "support",
        Stance::Counter => "counter",
    }
}

fn evidence(links: &[Link]) -> Vec<Value> {
    links
        .iter()
        .map(|link| {
            json!({
                "trace_id": link.trace_id, "stance": stance(link.stance)
            })
        })
        .collect()
}

pub fn reflection(review: &Review) -> Value {
    let r = &review.run;
    let mut operations = Vec::new();
    let result = match &r.result {
        ReflectionResult::Applied { proposal, created } => {
            let mut ids = created.iter();
            for op in &proposal.operations {
                operations.push(match op {
                    Operation::CreateBelief {
                        links, replaces, ..
                    } => json!({
                        "op": "create", "replaces": replaces,
                        "id": ids.next().map(|id| id.0), "links": evidence(links)
                    }),
                    Operation::LinkBelief { belief_id, links } => json!({
                        "op": "link", "id": belief_id.0, "links": evidence(links)
                    }),
                    Operation::LinkValue { value_id, links } => json!({
                        "op": "link_value", "id": value_id, "links": evidence(links)
                    }),
                    Operation::ArchiveBelief { belief_id } => {
                        json!({"op":"archive","id":belief_id.0})
                    }
                });
            }
            "applied"
        }
        ReflectionResult::NoProposal => "no_proposal",
        ReflectionResult::NotPermitted => "not_permitted",
        ReflectionResult::InputRejected(_) => "input_rejected",
        ReflectionResult::InputTooLarge { .. } => "input_too_large",
        _ => "failed",
    };
    let mut record = json!({"model":review.model, "targets":r.targets, "result":result, "error":failure(&r.result), "operations":operations});
    if let ReflectionResult::InputRejected(status) = r.result {
        record["http_status"] = json!(status);
    }
    if let Some(probe) = r.probe.as_deref() {
        use psynive_core::ProbeOutcome;
        record["calls"] = json!(r.calls());
        let outcome = match probe {
            ProbeOutcome::Responded(_) => "responded",
            ProbeOutcome::Failed(_) => "failed",
            ProbeOutcome::NotPermitted => "not_permitted",
            ProbeOutcome::BudgetExhausted => "budget_exhausted",
            ProbeOutcome::Aborted => "aborted",
        };
        record["probe"] = json!({"model": review.probe_model, "result": outcome});
        if let ProbeOutcome::Failed(error) = probe {
            record["probe"]["error"] = json!(format!("{:?}", error.kind));
        }
    }
    record
}
