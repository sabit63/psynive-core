use serde::{Deserialize, Serialize};
use std::collections::HashSet;

#[derive(Deserialize)]
#[serde(remote = "Self")]
#[serde(deny_unknown_fields)]
pub struct Script {
    pub name: String,
    pub about: String,
    pub partner_id: String,
    pub sessions: Vec<Session>,
    pub probe: Probe,
    pub forget: Option<Vec<Forget>>,
    #[serde(default)]
    pub judge: Vec<Judge>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Judge {
    pub id: String,
    pub question: String,
    pub options: Vec<JudgeOption>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JudgeOption {
    pub mark: String,
    pub text: String,
}

pub fn validate_judges(judges: &[Judge]) -> Result<(), String> {
    let mut ids = HashSet::new();
    for judge in judges {
        let id = &judge.id;
        if id.is_empty()
            || !id
                .bytes()
                .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'-'))
        {
            return Err(format!(
                "Invalid judge id ({id}). Use lowercase ASCII letters, digits, and hyphens."
            ));
        }
        if !ids.insert(id) {
            return Err(format!("Duplicate judge id ({id})."));
        }
        validate_choices(
            id,
            &judge.question,
            judge
                .options
                .iter()
                .map(|o| (o.mark.as_str(), o.text.as_str())),
        )?;
    }
    Ok(())
}

fn validate_choices<'a>(
    id: &str,
    question: &str,
    options: impl ExactSizeIterator<Item = (&'a str, &'a str)>,
) -> Result<(), String> {
    if question.trim().is_empty() {
        return Err(format!("Empty judge question ({id})."));
    }
    if options.len() < 2 {
        return Err(format!("At least 2 judge options are required ({id})."));
    }
    let mut marks = HashSet::new();
    for (mark, text) in options {
        if mark.is_empty() || mark.contains(char::is_whitespace) {
            return Err(format!(
                "Option mark is empty or contains whitespace ({id})."
            ));
        }
        if !marks.insert(mark) {
            return Err(format!("Duplicate option mark ({id}, {mark})."));
        }
        if text.trim().is_empty() {
            return Err(format!("Empty option description ({id}, {mark})."));
        }
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Forget {
    pub session: String,
    pub turn: usize,
    pub speaker: Speaker,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Speaker {
    Partner,
    Persona,
    Both,
}

impl<'de> Deserialize<'de> for Script {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let script = Self::deserialize(deserializer)?;
        if script.forget.is_some() && script.sessions.iter().any(|s| s.partner_id.is_some()) {
            return Err(serde::de::Error::custom(
                "Cannot combine forget with per-session partner_id.",
            ));
        }
        for target in script.forget.iter().flatten() {
            let mut sessions = script.sessions.iter().filter(|s| s.id == target.session);
            if !sessions
                .next()
                .is_some_and(|s| (1..=s.turns.len()).contains(&target.turn))
                || sessions.next().is_some()
            {
                return Err(serde::de::Error::custom(format!(
                    "Invalid forget target in script ({}, turn {}).",
                    target.session, target.turn
                )));
            }
        }
        validate_judges(&script.judge).map_err(serde::de::Error::custom)?;
        script
            .validate_branches()
            .map_err(serde::de::Error::custom)?;
        Ok(script)
    }
}

#[derive(Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DirectionAction {
    Clear,
    Reset,
    Set(#[serde(deserialize_with = "direction_text")] String),
}

fn direction_text<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    let text = String::deserialize(deserializer)?;
    psynive_core::Psynive::validate_learning_direction(&text).map_err(serde::de::Error::custom)?;
    Ok(text)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Session {
    #[serde(default)]
    pub learning_direction: Option<DirectionAction>,
    pub partner_id: Option<String>,
    pub id: String,
    pub day: u32,
    pub hour: u32,
    pub turns: Vec<Turn>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Turn {
    pub partner: Partner,
    pub persona: Persona,
}

#[derive(Deserialize)]
#[serde(
    untagged,
    deny_unknown_fields,
    expecting = "partner must be a string or a branch with after, question, and options. after requires session and a positive integer turn. Each option requires mark, text, and partner."
)]
pub enum Partner {
    Fixed(String),
    Branch {
        after: After,
        question: String,
        options: Vec<BranchOption>,
    },
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct After {
    pub session: String,
    pub turn: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BranchOption {
    pub mark: String,
    pub text: String,
    pub partner: String,
}

pub enum Persona {
    Fixed(String),
    Generate,
}

impl<'de> Deserialize<'de> for Persona {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        match serde_json::Value::deserialize(d)? {
            serde_json::Value::String(text) => Ok(Self::Fixed(text)),
            value if value == serde_json::json!({"generate":true}) => Ok(Self::Generate),
            _ => Err(serde::de::Error::custom(
                r#"persona must be a string or {"generate": true}."#,
            )),
        }
    }
}

impl Script {
    fn validate_branches(&self) -> Result<(), String> {
        for (index, session) in self.sessions.iter().enumerate() {
            for (i, turn) in session.turns.iter().enumerate() {
                let Partner::Branch {
                    after,
                    question,
                    options,
                } = &turn.partner
                else {
                    continue;
                };
                let id = format!("Branch in {}, turn {}", session.id, i + 1);
                let target = format!("{}, turn {}", after.session, after.turn);
                let mut matches = self
                    .sessions
                    .iter()
                    .enumerate()
                    .filter(|(_, s)| s.id == after.session);
                let Some((pos, source)) = matches.next() else {
                    return Err(format!("{id}: target not found ({target})."));
                };
                if matches.next().is_some() {
                    return Err(format!(
                        "{id}: duplicate target conversation name ({target})."
                    ));
                }
                if pos >= index {
                    return Err(format!("{id}: specify a previous conversation ({target})."));
                }
                let Some(source) = after.turn.checked_sub(1).and_then(|n| source.turns.get(n))
                else {
                    return Err(format!("{id}: target not found ({target})."));
                };
                if !matches!(source.persona, Persona::Generate) {
                    return Err(format!(
                        "{id}: target must be a response produced by generate ({target})."
                    ));
                }
                validate_choices(
                    &id,
                    question,
                    options.iter().map(|o| (o.mark.as_str(), o.text.as_str())),
                )?;
                for option in options {
                    if option.partner.trim().is_empty() {
                        return Err(format!("{id}: empty partner message ({}).", option.mark));
                    }
                }
            }
        }
        Ok(())
    }

    pub fn probe_partner(&self) -> &str {
        self.probe.partner_id.as_deref().unwrap_or(&self.partner_id)
    }

    pub fn session_partner<'a>(&'a self, session: &'a Session) -> &'a str {
        session.partner_id.as_deref().unwrap_or(&self.partner_id)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Probe {
    #[serde(default)]
    pub learning_direction: Option<DirectionAction>,
    pub partner_id: Option<String>,
    pub id: String,
    pub day: u32,
    pub hour: u32,
    pub partner: String,
}

// 2026-01-01 00:00 UTC.
const EPOCH: i64 = 1_767_225_600_000;

pub fn timestamp(day: u32, hour: u32, minute: usize) -> i64 {
    EPOCH + (i64::from(day) * 24 + i64::from(hour)) * 3_600_000 + minute as i64 * 60_000
}

impl Probe {
    pub fn occurred_at(&self) -> i64 {
        timestamp(self.day, self.hour, 0)
    }
}

#[cfg(test)]
#[path = "../tests/script.rs"]
mod tests;
