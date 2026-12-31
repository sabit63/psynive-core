use crate::{Result, USAGE};
use chrono::{DateTime, SecondsFormat, Utc};
use psynive_core::{
    AdminChange, AdminEvent, BeliefScope, BeliefStatus, Cancel, Change, ConsolidationEvent,
    EventKind, EvolutionEvent, LearningDirectionEvent, Link, Message, ModelCall, ProposedScope,
    Psynive, Rigidity, Stance, TurnContextInput,
};
use std::collections::BTreeMap;

#[cfg(test)]
pub(super) fn command(args: impl Iterator<Item = String>) -> Result<String> {
    run(&crate::test_args("inspect", args)?)
}

pub(super) fn run(matches: &clap::ArgMatches) -> Result<String> {
    let (action, args) = matches.subcommand().ok_or(USAGE)?;
    let target = crate::Target::from_args(args)?;
    let partner = || crate::cli::required(args, "partner");
    match action {
        "state" => {
            let partner = partner()?;
            Ok(target.open()?.operate(|sdk| state(sdk, partner))?)
        }
        "calls" => Ok(render_calls(
            &target.open()?.operate(Psynive::list_model_calls)?,
        )),
        "context" => {
            let partner = partner()?.to_owned();
            let query = args.get_one::<String>("query").cloned().unwrap_or_default();
            Ok(target.open()?.operate(|sdk| context(sdk, partner, query))?)
        }
        "traces" => {
            let partner = partner()?;
            Ok(target.open()?.operate(|sdk| traces(sdk, partner))?)
        }
        "history" => {
            let (evolution, consolidation, admin, directions) = target.open()?.operate(|sdk| {
                Ok((
                    sdk.list_evolution_events()?,
                    sdk.list_consolidation_events()?,
                    sdk.list_admin_events()?,
                    sdk.list_learning_direction_events()?,
                ))
            })?;
            Ok(render_history(
                &evolution,
                &consolidation,
                &admin,
                &directions,
            ))
        }
        _ => Err(USAGE.into()),
    }
}

fn state(sdk: &Psynive, partner: &str) -> psynive_core::Result<String> {
    use serde_json::json;
    let mut beliefs = Vec::new();
    for b in sdk.list_beliefs(partner)? {
        let links = sdk
            .list_belief_traces(b.id)?
            .ok_or(psynive_core::Error::Invalid("belief_id"))?
            .into_iter()
            .map(|link| json!({"trace_id":link.trace_id, "stance":stance_name(link.stance)}))
            .collect::<Vec<_>>();
        let scope = match b.scope {
            BeliefScope::Global => json!("global"),
            BeliefScope::Partner(id) => json!({"partner_id":id}),
        };
        let status = match b.status {
            BeliefStatus::Hypothesis => "hypothesis",
            BeliefStatus::Active => "active",
            BeliefStatus::Contested => "contested",
            BeliefStatus::Archived => "archived",
        };
        let support = b.evidence.support;
        let counter = b.evidence.counter;
        beliefs.push(json!({
            "id":b.id, "replaces":b.replaces,
            "statement":b.statement, "scope":scope, "is_seed":b.is_seed,
            "status":status,
            "support":{"traces":support.traces, "sessions":support.sessions},
            "counter":{"traces":counter.traces, "sessions":counter.sessions},
            "links":links,
        }));
    }
    let mut state = direction_state(sdk)?;
    state["beliefs"] = json!(beliefs);
    state["event_count"] = json!(sdk.evolution_event_count()?);
    Ok(state.to_string())
}

pub(super) fn direction_state(sdk: &Psynive) -> psynive_core::Result<serde_json::Value> {
    let direction = sdk.effective_learning_direction()?;
    Ok(serde_json::json!({
        "state_version": direction.state_version,
        "learning_direction": {
            "statement": direction.statement,
            "source": direction.source.as_str(),
            "revision": direction.revision,
            "updated_at": direction.updated_at,
        },
    }))
}

fn context(sdk: &Psynive, partner_id: String, query: String) -> psynive_core::Result<String> {
    use crate::admin::{belief_origin, level};
    if sdk.seed()?.name == partner_id {
        return Err(psynive_core::Error::Invalid("partner_id"));
    }
    let mut millis = Utc::now().timestamp_millis();
    let session_id = loop {
        let candidate = format!("inspect-{millis}");
        if !sdk.session_exists(&partner_id, &candidate)? {
            break candidate;
        }
        millis += 1;
    };
    let input = TurnContextInput {
        partner_id,
        session_id,
        query,
        belief_budget: None,
        min_similarity: None,
        preferred_directory: None,
        lexical_filter: None,
    };
    let view = sdk.prepare_turn_context(&input, None, &Cancel::new())?;
    let origins: std::collections::HashMap<_, _> = sdk
        .list_beliefs(&input.partner_id)?
        .iter()
        .map(|b| (b.id, belief_origin(b)))
        .collect();

    let mut lines = Vec::new();
    section(&mut lines, "Profile", view.profile.is_empty());
    if !view.profile.is_empty() {
        lines.push(format!("  {}", full(&view.profile)));
    }
    if let Some(direction) = view.learning_direction {
        lines.push("Learning direction".into());
        lines.push(format!("  {}", full(&direction)));
    }
    section(&mut lines, "Voice", view.voice.is_null());
    if !view.voice.is_null() {
        lines.push(format!("  {}", full(&view.voice.to_string())));
    }
    section(&mut lines, "Traits", view.traits.is_empty());
    for t in view.traits {
        let mut item = format!("  {} ({})", full(&t.label), level(t.level));
        if !t.description.is_empty() {
            item.push(' ');
            item.push_str(&full(&t.description));
        }
        lines.push(item);
    }
    section(&mut lines, "Values", view.values.is_empty());
    for v in view.values {
        let rigidity = match v.rigidity {
            Rigidity::HardBoundary => "hard boundary",
            Rigidity::CoreValue => "core value",
            Rigidity::Preference => "preference",
        };
        lines.push(format!(
            "  {} ({rigidity}, {})",
            full(&v.statement),
            level(v.level)
        ));
    }
    section(&mut lines, "Beliefs", view.beliefs.is_empty());
    for b in view.beliefs {
        let scope = match b.scope {
            BeliefScope::Global => "global",
            BeliefScope::Partner(_) => "partner",
        };
        let contested = if b.contested { ", contested" } else { "" };
        let exception = b
            .exception_of
            .map_or_default(|id| format!(", exception of {}", id.0));
        lines.push(format!(
            "  ID {} ({scope}, {}{contested}{exception}) {}",
            b.id.0,
            origins.get(&b.id).copied().unwrap_or("unknown"),
            full(&b.statement)
        ));
        for said in b.said {
            lines.push(format!("  {}", message(&said)));
        }
    }
    for (title, ids) in [
        ("Withheld", view.withheld),
        ("Replaced", view.replaced),
        ("Omitted", view.omitted),
    ] {
        lines.push(title.into());
        lines.push(format!("  {}", list(ids.iter().map(|id| id.0))));
    }
    for (title, messages) in [
        ("Notes", view.notes),
        ("Earlier", view.earlier),
        ("Matching messages", view.memories),
    ] {
        section(&mut lines, title, messages.is_empty());
        lines.extend(messages.iter().map(message));
    }
    let searched = !input.query.trim().is_empty();
    section(
        &mut lines,
        "Background",
        searched && view.background.is_empty(),
    );
    if !searched {
        lines.push("  not searched (no --query)".into());
    }
    for doc in view.background {
        let scope = match doc.scope {
            BeliefScope::Global => "global".into(),
            BeliefScope::Partner(id) => format!("partner {id}"),
        };
        let when = doc.occurred_at.map_or_else(|| "no time".into(), time);
        lines.push(format!(
            "  {scope} input ID {} {when}\n    {}",
            doc.input_id,
            full(&doc.text)
        ));
    }
    Ok(lines.join("\n"))
}

fn section(lines: &mut Vec<String>, title: &str, empty: bool) {
    lines.push(title.into());
    if empty {
        lines.push("  none".into());
    }
}

fn full(text: &str) -> String {
    text.replace(
        |c: char| (c.is_control() && c != '\n') || matches!(c, '\u{2028}' | '\u{2029}'),
        " ",
    )
    .replace('\n', "\n    ")
}

fn message(m: &Message) -> String {
    format!(
        "  {} {} {}",
        time(m.occurred_at),
        full(&m.speaker),
        full(&m.text)
    )
}

fn traces(sdk: &Psynive, partner: &str) -> psynive_core::Result<String> {
    let traces = sdk.list_traces(partner)?;
    let mut lines = vec![format!(
        "Traces for partner {partner}. Belief links only; value links are not shown."
    )];
    if traces.is_empty() {
        lines.push("  none".into());
        return Ok(lines.join("\n"));
    }

    let mut links: BTreeMap<_, _> = traces.iter().map(|t| (t.trace_id.0, Vec::new())).collect();
    let mut beliefs = sdk.list_beliefs(partner)?;
    beliefs.sort_unstable_by_key(|b| b.id.0);
    for belief in beliefs {
        for link in sdk.list_belief_traces(belief.id)?.unwrap_or_default() {
            if let Some(entries) = links.get_mut(&link.trace_id.0) {
                entries.push(format_link(belief.id.0, link.stance));
            }
        }
    }

    let cancel = Cancel::new();
    for trace in traces {
        let id = trace.trace_id.0;
        let reviewed = trace.reviewed_at.map_or_else(|| "no".into(), time);
        let beliefs = list(links[&id].iter());
        let excerpt = crate::admin::trace_excerpt(sdk, partner, trace.input_id, &cancel)?;
        lines.push(format!(
            "  {id} {} conversation={} reviewed={reviewed} beliefs={beliefs} {excerpt}",
            time(trace.occurred_at),
            trace.session_id
        ));
    }
    Ok(lines.join("\n"))
}

#[derive(Default)]
struct Total {
    sum: u128,
    known: usize,
}

impl Total {
    fn add(&mut self, value: Option<u64>) {
        if let Some(value) = value {
            self.sum += u128::from(value);
            self.known += 1;
        }
    }

    fn text(&self, calls: usize) -> String {
        match self.known {
            0 => "?".into(),
            n if n == calls => self.sum.to_string(),
            _ => format!("{}+?", self.sum),
        }
    }
}

fn render_calls(calls: &[ModelCall]) -> String {
    let mut lines = vec!["Model calls (reflection and consolidation)".to_owned()];
    let mut totals = BTreeMap::<_, (usize, [Total; 4])>::new();
    for call in calls {
        let probe = call.probe.map_or_else(String::new, |p| {
            format!(
                " probe_of={} original_status={}",
                p.original_call_id, p.original_status
            )
        });
        let tokens = [
            call.input_tokens,
            call.output_tokens,
            call.cached_input_tokens,
            call.reasoning_output_tokens,
        ];
        lines.push(format!(
            "  {} {} {} partner={} model={} outcome={}{probe} input={} output={} cached_input={} reasoning_output={}",
            call.call_id,
            time(call.called_at),
            call.kind.as_str(),
            call.partner_id.as_deref().unwrap_or("-"),
            crate::single_line(&call.model_id),
            call.outcome,
            token(tokens[0]),
            token(tokens[1]),
            token(tokens[2]),
            token(tokens[3]),
        ));
        let (count, sums) = totals
            .entry((call.kind.as_str(), call.model_id.as_str()))
            .or_default();
        *count += 1;
        for (sum, value) in sums.iter_mut().zip(tokens) {
            sum.add(value);
        }
    }
    if calls.is_empty() {
        lines.push("  none".into());
    }
    lines.push("Totals".into());
    for ((kind, model), (count, [input, output, cached, reasoning])) in &totals {
        lines.push(format!(
            "  {kind} model={} calls={count} input={} output={} cached_input={} reasoning_output={}",
            crate::single_line(model),
            input.text(*count),
            output.text(*count),
            cached.text(*count),
            reasoning.text(*count),
        ));
    }
    if totals.is_empty() {
        lines.push("  none".into());
    }
    lines.join("\n")
}

fn token(value: Option<u64>) -> String {
    value.map_or_else(|| "?".into(), |value| value.to_string())
}

enum Event<'a> {
    Evolution(&'a EvolutionEvent),
    Consolidation(&'a ConsolidationEvent),
    Admin(&'a AdminEvent),
    Direction(&'a LearningDirectionEvent),
}

fn render_history(
    evolution: &[EvolutionEvent],
    consolidation: &[ConsolidationEvent],
    admin: &[AdminEvent],
    directions: &[LearningDirectionEvent],
) -> String {
    let mut events: Vec<_> = evolution
        .iter()
        .map(|e| (e.state_version, Event::Evolution(e)))
        .chain(
            consolidation
                .iter()
                .map(|e| (e.state_version, Event::Consolidation(e))),
        )
        .chain(admin.iter().map(|e| (e.state_version, Event::Admin(e))))
        .chain(
            directions
                .iter()
                .map(|e| (e.state_version, Event::Direction(e))),
        )
        .collect();
    events.sort_by_key(|(version, _)| *version);
    if events.is_empty() {
        return "No changes recorded.".into();
    }
    let mut lines = Vec::new();
    for (version, event) in events {
        match event {
            Event::Evolution(event) => evolution_lines(&mut lines, version, event),
            Event::Consolidation(event) => {
                lines.push(format!(
                    "Version {version} {} consolidation",
                    time(event.created_at)
                ));
                for change in &event.changes {
                    if change.recognized {
                        lines.push(format!(
                            "  recognized belief {} exception_of={}",
                            change.belief_id.0,
                            optional(change.exception_of.map(|id| id.0))
                        ));
                        continue;
                    }
                    lines.push(format!(
                        "  created belief {} sources={} exception_of={}",
                        change.belief_id.0,
                        list(change.sources.iter().map(|id| id.0)),
                        optional(change.exception_of.map(|id| id.0)),
                    ));
                }
            }
            Event::Direction(event) => lines.push(format!(
                "Version {version} {} direction {} revision={}",
                time(event.created_at), event.action.as_str(), event.revision,
            )),
            Event::Admin(event) => lines.push(format!(
                "Version {version} {} admin {} deleted_beliefs={} links={} replacements={} exceptions={}",
                time(event.created_at),
                operation(&event.change),
                list(event.impact.beliefs.iter().map(|id| id.0)),
                event.impact.links,
                event.impact.replacements,
                event.impact.exceptions,
            )),
        }
    }
    lines.join("\n")
}

fn evolution_lines(lines: &mut Vec<String>, version: u64, event: &EvolutionEvent) {
    let head = format!("Version {version} {}", time(event.created_at));
    let partner = &event.partner_id;
    match &event.kind {
        EventKind::Forget {
            inputs,
            traces,
            beliefs,
            links,
        } => lines.push(format!(
            "{head} forget partner={partner} inputs={inputs} traces={traces} beliefs={beliefs} links={links}"
        )),
        EventKind::Proposal {
            reviewed_trace_ids,
            changes,
            ..
        } => {
            lines.push(format!(
                "{head} proposal partner={partner} reviewed_traces={}",
                list(reviewed_trace_ids.iter().map(|id| id.0))
            ));
            lines.extend(changes.iter().map(change));
        }
        _ => lines.push(format!("{head} unknown event partner={partner}")),
    }
}

fn change(change: &Change) -> String {
    match change {
        Change::BeliefCreated {
            belief_id,
            scope,
            replaces,
            links,
        } => format!(
            "  created belief {} scope={} replaces={} links={}",
            belief_id.0,
            match scope {
                ProposedScope::Global => "global",
                ProposedScope::Partner => "partner",
            },
            optional(replaces.map(|id| id.0)),
            link_list(links),
        ),
        Change::BeliefLinked { belief_id, links } => {
            format!("  linked belief {} links={}", belief_id.0, link_list(links))
        }
        Change::ValueLinked { value_id, links } => {
            format!("  linked value {value_id} links={}", link_list(links))
        }
        Change::BeliefArchived { belief_id } => format!("  archived belief {}", belief_id.0),
        _ => "  unknown change".into(),
    }
}

fn operation(change: &AdminChange) -> String {
    match change {
        AdminChange::DeleteBelief { belief_id } => format!("delete-belief {}", belief_id.0),
        AdminChange::RemoveSupport {
            belief_id,
            trace_id,
        } => format!("remove-support {} {}", belief_id.0, trace_id.0),
        AdminChange::RemoveCounter {
            belief_id,
            trace_id,
        } => format!("remove-counter {} {}", belief_id.0, trace_id.0),
        AdminChange::RemoveReplacement { belief_id } => {
            format!("remove-replacement {}", belief_id.0)
        }
        AdminChange::RemoveException { belief_id } => {
            format!("remove-exception {}", belief_id.0)
        }
        AdminChange::RemoveValueEvidence { value_id, trace_id } => {
            format!("remove-value-evidence {value_id} {}", trace_id.0)
        }
        AdminChange::ResetValue { value_id } => format!("reset-value {value_id}"),
    }
}

fn link_list(links: &[Link]) -> String {
    list(
        links
            .iter()
            .map(|link| format_link(link.trace_id.0, link.stance)),
    )
}

fn stance_name(stance: Stance) -> &'static str {
    match stance {
        Stance::Support => "support",
        Stance::Counter => "counter",
    }
}

fn format_link(id: i64, stance: Stance) -> String {
    format!("{id}:{}", stance_name(stance))
}

fn list<T: ToString>(items: impl Iterator<Item = T>) -> String {
    let items: Vec<_> = items.map(|item| item.to_string()).collect();
    if items.is_empty() {
        "none".into()
    } else {
        items.join(",")
    }
}

fn optional(id: Option<i64>) -> String {
    id.map_or_else(|| "none".into(), |id| id.to_string())
}

fn time(ms: i64) -> String {
    DateTime::<Utc>::from_timestamp_millis(ms).map_or_else(
        || ms.to_string(),
        |value| value.to_rfc3339_opts(SecondsFormat::Secs, true),
    )
}

#[cfg(test)]
#[path = "../tests/inspect.rs"]
mod tests;
