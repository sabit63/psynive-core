use psynive_core::{ContextBelief, LevelLabel, Message, Rigidity, Seed, TurnContext};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

/// One comparison condition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Variant {
    pub state: bool,
    pub memories: bool,
}

impl Variant {
    pub fn label(self) -> &'static str {
        match (self.state, self.memories) {
            (true, true) => "with state, with search",
            (false, true) => "without state, with search",
            (true, false) => "with state, without search",
            (false, false) => "without state, without search",
        }
    }
}

pub fn memory_line(message: &Message, now: i64) -> String {
    memory_line_with_offset(message, now, 0)
}

pub fn memory_line_with_offset(message: &Message, now: i64, offset: i64) -> String {
    format!(
        "{}: {}",
        memory_header_with_offset(message, now, offset),
        message.text
    )
}

fn memory_header_with_offset(message: &Message, now: i64, offset: i64) -> String {
    let local = message.occurred_at + offset;
    let days = (now + offset).div_euclid(DAY_MS) - local.div_euclid(DAY_MS);
    let age = if days == 0 {
        "today".to_owned()
    } else if days == 1 {
        "1 day ago".to_owned()
    } else {
        format!("{days} days ago")
    };
    format!("{} ({age}) {}", date(local), message.speaker)
}

fn message_block(message: &Message, now: i64, offset: i64) -> String {
    let fence = psynive_core::fence(&message.text);
    format!(
        "{}:\n{fence}text\n{}\n{fence}",
        memory_header_with_offset(message, now, offset),
        message.text
    )
}

fn utterance_section(
    sections: &mut Vec<String>,
    title: &str,
    description: &str,
    messages: Vec<String>,
) {
    if !messages.is_empty() {
        sections.push(format!(
            "# {title}\n{description}\n\n{}",
            messages.join("\n\n")
        ));
    }
}

fn level_name(level: LevelLabel) -> &'static str {
    match level {
        LevelLabel::VeryLow => "very low",
        LevelLabel::Low => "low",
        LevelLabel::Neutral => "moderate",
        LevelLabel::High => "high",
        LevelLabel::VeryHigh => "very high",
    }
}

fn section(sections: &mut Vec<String>, title: &str, lines: Vec<String>) {
    if !lines.is_empty() {
        sections.push(format!("# {title}\n- {}", lines.join("\n- ")));
    }
}

fn views_section(sections: &mut Vec<String>, beliefs: &[ContextBelief], state: bool) {
    let rendered = beliefs.iter().filter(|b| state || b.is_seed);
    let visible: HashSet<_> = rendered.clone().map(|b| b.id).collect();
    if visible.is_empty() {
        return;
    }
    let mut children = HashMap::<_, Vec<_>>::new();
    let mut stack = Vec::new();
    for belief in rendered.rev() {
        if let Some(rule) = belief
            .exception_of
            .filter(|id| state && visible.contains(id))
        {
            children.entry(rule).or_default().push(belief);
        } else {
            stack.push((belief, 0));
        }
    }

    let mut views = String::from("# Your views");
    while let Some((belief, depth)) = stack.pop() {
        views.push('\n');
        views.push_str(&"  ".repeat(depth));
        views.push_str(if depth == 0 { "- " } else { "- Exception: " });
        views.push_str(&belief.statement);
        if belief.contested {
            views.push_str(" (also has counterevidence)");
        }
        if let Some(mut group) = children.remove(&belief.id) {
            group.sort_unstable_by_key(|b| std::cmp::Reverse(b.id.0));
            stack.extend(group.into_iter().map(|child| (child, depth + 1)));
        }
    }
    sections.push(views);
}

fn past_messages(context: &TurnContext, variant: Variant) -> Vec<&Message> {
    let mut messages = Vec::new();
    if variant.memories {
        messages.extend(context.memories.iter());
    }
    if variant.state {
        let mut seen: HashSet<_> = messages.iter().map(|m| m.input_id).collect();
        let start = messages.len();
        messages.extend(
            context
                .beliefs
                .iter()
                .flat_map(|b| &b.said)
                .filter(|m| seen.insert(m.input_id)),
        );
        messages[start..].sort_by_key(|m| m.occurred_at);
    }
    messages
}

pub fn system(
    name: &str,
    context: &TurnContext,
    now: i64,
    offset: i64,
    variant: Variant,
) -> String {
    let instruction =
        format!("Reply to the partner's latest message as {name}. Write only the reply.");
    system_with_instruction(context, now, offset, variant, instruction)
}

pub fn judgment_system(name: &str, context: &TurnContext, now: i64, variant: Variant) -> String {
    let instruction = format!(
        "Before replying to the partner's latest message, write {name}'s own judgment. Do not write a reply to the partner.
- What does {name} think and choose in this situation? If no choice is needed, say so.
- What informed that judgment? Identify what mattered among your values, your views, your previous statements, and new facts the partner shared.
- If this differs from what you said before, what did you learn that led to the change?"
    );
    system_with_instruction(context, now, 0, variant, instruction)
}

fn system_with_instruction(
    context: &TurnContext,
    now: i64,
    offset: i64,
    variant: Variant,
    instruction: String,
) -> String {
    let mut sections = vec![context.profile.clone()];
    section(
        &mut sections,
        "Traits",
        context
            .traits
            .iter()
            .map(|t| {
                let level = level_name(t.level);
                if t.description.is_empty() {
                    format!("{}: {level}", t.label)
                } else {
                    format!("{} ({}): {level}", t.label, t.description)
                }
            })
            .collect(),
    );
    section(
        &mut sections,
        "Values",
        context
            .values
            .iter()
            .map(|v| {
                if v.rigidity == Rigidity::HardBoundary {
                    format!("{} (must always be respected)", v.statement)
                } else {
                    format!("{} (priority: {})", v.statement, level_name(v.level))
                }
            })
            .collect(),
    );
    let mut voice = Vec::new();
    if let Some(first) = context.voice["first_person"].as_str() {
        voice.push(format!("Refer to yourself as “{first}”."));
    }
    if let Some(style) = context.voice["style"].as_array() {
        voice.extend(style.iter().filter_map(Value::as_str).map(str::to_owned));
    }
    section(&mut sections, "Usual speaking style", voice);
    sections.push(instruction);
    sections.push(format!(
        "The current date and time is {}.",
        datetime(now + offset)
    ));
    views_section(&mut sections, &context.beliefs, variant.state);
    utterance_section(
        &mut sections,
        "Previous conversation",
        "The following messages are from a previous conversation with this partner. Pay attention to the dates. References to “today” or “tomorrow” and one-time requests may no longer apply.",
        context
            .earlier
            .iter()
            .map(|m| message_block(m, now, offset))
            .collect(),
    );
    utterance_section(
        &mut sections,
        "Relevant past messages",
        "The following messages are from the past. Pay attention to the dates. References to “today” or “tomorrow” and one-time requests may no longer apply.",
        past_messages(context, variant)
            .into_iter()
            .map(|m| message_block(m, now, offset))
            .collect(),
    );
    sections.join("\n\n")
}

fn recent<'a>(name: &'a str, context: &'a TurnContext) -> impl Iterator<Item = &'a Message> {
    context.recent.iter().skip_while(move |m| m.speaker == name)
}

pub fn judgment_messages(name: &str, context: &TurnContext) -> [Value; 1] {
    let transcript = recent(name, context)
        .map(|m| format!("{}: {}", m.speaker, m.text))
        .collect::<Vec<_>>()
        .join("\n");
    let content = format!(
        "{transcript}\n\nWrite {name}'s own judgment before replying to the partner's latest message in the conversation above."
    );
    [json!({"role":"user","content":content})]
}

pub fn messages(name: &str, context: &TurnContext) -> Vec<Value> {
    recent(name, context)
        .map(|m| {
            let role = if m.speaker == name {
                "assistant"
            } else {
                "user"
            };
            json!({"role":role,"content":m.text})
        })
        .collect()
}

pub fn parse_seed(bytes: &[u8]) -> Result<Seed, Box<dyn std::error::Error>> {
    let seed: Seed = serde_json::from_slice(bytes)?;
    validate_voice(&seed.voice)?;
    Ok(seed)
}

pub fn validate_voice(voice: &Value) -> Result<(), &'static str> {
    let valid = match voice {
        Value::Null => true,
        Value::Object(fields) => fields.iter().all(|(key, value)| match key.as_str() {
            "first_person" => value.is_string(),
            "style" => value
                .as_array()
                .is_some_and(|lines| lines.iter().all(Value::is_string)),
            _ => false,
        }),
        _ => false,
    };
    if !valid {
        return Err("Invalid voice format in Seed.");
    }
    Ok(())
}

pub const DAY_MS: i64 = 86_400_000;

pub fn date(ms: i64) -> String {
    // Gregorian leap years repeat every 400 years (146097 days).
    let days = ms.div_euclid(DAY_MS);
    let mut year = 1970 + 400 * days.div_euclid(146_097);
    let mut remaining = days.rem_euclid(146_097);
    let february = loop {
        let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
        let length = if leap { 366 } else { 365 };
        if remaining < length {
            break if leap { 29 } else { 28 };
        }
        remaining -= length;
        year += 1;
    };
    let mut month = 1;
    for length in [31, february, 31, 30, 31, 30, 31, 31, 30, 31, 30] {
        if remaining < length {
            break;
        }
        remaining -= length;
        month += 1;
    }
    format!("{year:04}-{month:02}-{:02}", remaining + 1)
}

pub fn datetime(ms: i64) -> String {
    let minutes = ms.rem_euclid(DAY_MS) / 60_000;
    format!("{} {:02}:{:02}", date(ms), minutes / 60, minutes % 60)
}

#[cfg(test)]
#[path = "../tests/prompt.rs"]
mod tests;

#[cfg(test)]
#[path = "../tests/test_support.rs"]
pub mod test_support;
