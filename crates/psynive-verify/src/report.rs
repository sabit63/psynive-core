use crate::{
    Options, prompt,
    runner::{Run, Scope, Status, failure},
    script::Script,
};
use psynive_core::{
    ConsolidationResult, Link, Operation, ProbeOutcome, ProposedScope, ReflectionResult, Stance,
    TokenUsage,
};
use std::fmt::Write;

pub fn cell(text: &str) -> String {
    text.replace('|', "\\|").replace(['\n', '\r'], "<br>")
}

pub fn block(text: &str) -> String {
    let fence = psynive_core::fence(text);
    format!("{fence}\n{text}\n{fence}\n")
}

fn counts(u: TokenUsage) -> [Option<u64>; 4] {
    [
        u.input_tokens,
        u.output_tokens,
        u.reasoning_output_tokens,
        u.cached_input_tokens,
    ]
}

fn values(u: TokenUsage) -> String {
    counts(u)
        .map(|n| n.map_or_else(|| "unknown".into(), |n| n.to_string()))
        .join(" | ")
}

fn total(rows: &[TokenUsage], field: impl Fn(TokenUsage) -> Option<u64>) -> String {
    let mut known = 0;
    let mut sum = 0_u128;
    for number in rows.iter().copied().filter_map(field) {
        known += 1;
        sum += u128::from(number);
    }
    let n = rows.len();
    if known == 0 {
        return format!("unknown (0/{n})");
    }
    if known == n {
        format!("{sum} ({known}/{n})")
    } else {
        format!("{sum} ({known}/{n}, rest unknown)")
    }
}

fn totals(rows: &[TokenUsage]) -> String {
    [0, 1, 2, 3]
        .map(|i| total(rows, |u| counts(u)[i]))
        .join(" | ")
}

fn evidence(out: &mut String, run: &Run, links: &[Link]) {
    for link in links {
        let direction = match link.stance {
            Stance::Support => "support",
            Stance::Counter => "counterevidence",
        };
        let text = run
            .utterances
            .get(&link.trace_id)
            .map_or("unknown", |u| u.text.as_str());
        writeln!(
            out,
            "  - {direction} (trace {}) {}",
            link.trace_id.0,
            text.replace('\n', "\n    ")
        )
        .unwrap();
    }
}

fn reflections(out: &mut String, run: &Run) {
    out.push_str("\n## Reflection\n\n| Round | Session | Messages to process | Result | Actual model | Input | Output | Reasoning | Cache |\n|---:|---|---:|---|---|---:|---:|---:|---:|\n");
    for (i, review) in run.reviews.iter().enumerate() {
        let r = &review.run;
        let result = match &r.result {
            ReflectionResult::Applied { .. } => "Applied".to_owned(),
            ReflectionResult::InputRejected(status) => format!("Input rejected (HTTP {status})"),
            ReflectionResult::NoProposal => "No proposal".to_owned(),
            ReflectionResult::NotPermitted => "Not permitted".to_owned(),
            ReflectionResult::InputTooLarge { required_bytes } => {
                format!("Input exceeds limit ({required_bytes} bytes required)")
            }
            other => failure(other).unwrap_or_default(),
        };
        writeln!(
            out,
            "| {} | {} | {} | {} | {} | {} |",
            i + 1,
            cell(&r.session_id),
            r.targets.len(),
            cell(&result),
            cell(review.model.as_deref().unwrap_or("unknown")),
            values(r.usage)
        )
        .unwrap();
        if let Some(probe) = r.probe.as_deref() {
            let result = match probe {
                ProbeOutcome::Responded(_) => "Responded".to_owned(),
                ProbeOutcome::Failed(error) => format!("Failed ({:?})", error.kind),
                ProbeOutcome::NotPermitted => "Not permitted".to_owned(),
                ProbeOutcome::BudgetExhausted => "Budget exhausted".to_owned(),
                ProbeOutcome::Aborted => "Cancelled".to_owned(),
            };
            writeln!(
                out,
                "| {} | {} | — | Probe: {} | {} | {} |",
                i + 1,
                cell(&r.session_id),
                result,
                cell(review.probe_model.as_deref().unwrap_or("unknown")),
                values(probe.usage().unwrap_or_default())
            )
            .unwrap();
        }
    }
    for (i, review) in run.reviews.iter().enumerate() {
        let ReflectionResult::Applied { proposal, created } = &review.run.result else {
            continue;
        };
        writeln!(out, "\n### Actions in round {}\n", i + 1).unwrap();
        let mut ids = created.iter();
        for op in &proposal.operations {
            match op {
                Operation::CreateBelief {
                    scope,
                    statement,
                    replaces,
                    links,
                } => {
                    let scope = match scope {
                        ProposedScope::Global => "global",
                        ProposedScope::Partner => "partner-specific",
                    };
                    let id = ids.next().expect("each created belief has an ID");
                    writeln!(out, "- Created Belief {} ({scope}) {statement}", id.0).unwrap();
                    if let Some(target) = replaces {
                        writeln!(out, "  - Replaces Belief {}", target.0).unwrap();
                    }
                    evidence(out, run, links);
                }
                Operation::LinkBelief { belief_id, links } => {
                    writeln!(out, "- Messages linked to Belief {}", belief_id.0).unwrap();
                    evidence(out, run, links);
                }
                Operation::LinkValue { .. } => {}
                Operation::ArchiveBelief { belief_id } => {
                    writeln!(out, "- Discarded Belief {}", belief_id.0).unwrap();
                }
            }
        }
    }
}

fn forgetting(out: &mut String, run: &Run) {
    out.push_str("\n## Forgetting\n\n");
    let Some(f) = &run.forgotten else {
        out.push_str("Forgetting is incomplete.\n");
        return;
    };
    let p = &f.preview;
    let r = &f.report;
    let matched = (p.inputs, p.traces.len(), p.beliefs.len(), p.links)
        == (r.memories, r.traces, r.beliefs, r.links);
    writeln!(
        out,
        "Messages accepted: {}. Deleted traces: {}, links: {}, original texts: {}, Beliefs: {}.",
        p.inputs, r.traces, r.links, r.memories, r.beliefs
    )
    .unwrap();
    writeln!(
        out,
        "Preview and execution counts {}.",
        if matched { "matched" } else { "did not match" }
    )
    .unwrap();
    if !f.beliefs.is_empty() {
        out.push_str("\n| Deleted Belief ID | Status before forgetting | ID of Belief it replaces | Statement |\n|---:|---|---:|---|\n");
        for b in &f.beliefs {
            writeln!(
                out,
                "| {} | {:?} | {} | {} |",
                b.id.0,
                b.status,
                b.replaces.map_or_default(|id| id.0.to_string()),
                cell(&b.statement)
            )
            .unwrap();
        }
    }
}

fn state(out: &mut String, run: &Run) {
    out.push_str("\n## Resulting state\n\n| ID | Seed | Scope | Status | Support (messages/sessions) | Counterevidence (messages/sessions) | ID of Belief it replaces | Statement |\n|---:|---|---|---|---:|---:|---:|---|\n");
    for b in &run.beliefs {
        let scope = match &b.scope {
            Scope::Global => "global",
            Scope::PartnerId(p) => p,
        };
        let support = &b.support;
        let counter = &b.counter;
        writeln!(
            out,
            "| {} | {} | {} | {:?} | {}/{} | {}/{} | {} | {} |",
            b.id.0,
            if b.is_seed { "yes" } else { "no" },
            cell(scope),
            b.status,
            support.traces,
            support.sessions,
            counter.traces,
            counter.sessions,
            b.replaces.map_or_default(|id| id.0.to_string()),
            cell(&b.statement)
        )
        .unwrap();
    }
    writeln!(
        out,
        "Version: {}, history entries: {}",
        run.state_version, run.event_count
    )
    .unwrap();
}

pub fn answer_header(include_script: bool) -> String {
    let prefix = if include_script { " Script |" } else { "" };
    let rule = if include_script { "---|" } else { "" };
    format!(
        "\n## Response list\n\n|{prefix} Input | Attempt | Characters | First line |\n|{rule}---|---:|---:|---|\n"
    )
}

pub fn answer_rows(
    out: &mut String,
    script: Option<&str>,
    run: &Run,
    redact: impl Fn(&str) -> String,
) {
    let prefix = script.map_or_default(|name| format!(" {} |", cell(name)));
    for input in &run.inputs {
        let label = input.label();
        for (i, attempt) in input.attempts.iter().enumerate() {
            let call = &attempt.call;
            let (length, first) = match &call.result {
                Ok(reply) => {
                    // Redact before truncation so a secret cannot straddle the cutoff.
                    let first: String = redact(&reply.text)
                        .lines()
                        .next()
                        .unwrap_or_default()
                        .chars()
                        .take(40)
                        .collect();
                    (
                        reply.text.chars().count().to_string(),
                        first.replace('|', "｜").replace('\r', " "),
                    )
                }
                Err(error) => (
                    format!("Response failed ({})", call.failure(error)),
                    String::new(),
                ),
            };
            writeln!(out, "|{prefix} {label} | {} | {length} | {first} |", i + 1).unwrap();
        }
    }
}

fn models<'a>(ids: impl Iterator<Item = Option<&'a str>>) -> String {
    let mut models = Vec::new();
    for id in ids {
        let id = id.unwrap_or("unknown");
        if !models.contains(&id) {
            models.push(id);
        }
    }
    cell(&models.join(", "))
}

pub fn render(
    script: &Script,
    options: &Options,
    run: &Run,
    redact: impl Fn(&str) -> String,
) -> String {
    let mut out = format!(
        "# {}\n\n{}\n\n| Purpose | Requested model | effort | Actual model |\n|---|---|---|---|\n",
        script.name, script.about
    );
    writeln!(
        out,
        "| Reflection | {} | {} | {} |",
        cell(&options.reflection.id),
        cell(&options.reflection.effort),
        models(run.reviews.iter().flat_map(|r| {
            std::iter::once(r.model.as_deref())
                .chain((r.run.calls() == 2).then_some(r.probe_model.as_deref()))
        }))
    )
    .unwrap();
    for input in &run.inputs {
        writeln!(
            out,
            "| {} | {} | {} | {} |",
            input.label(),
            cell(&options.answer.id),
            cell(&options.answer.effort),
            models(input.attempts.iter().map(|a| a.call.model.as_deref()))
        )
        .unwrap();
    }
    if let Some(reason) = &run.stopped {
        writeln!(out, "\n**Stop reason** {reason}").unwrap();
    }
    if let Some(extra) = &run.extra {
        for turn in &extra.turns {
            if let Some(branch) = &turn.branch {
                write!(
                    out,
                    "\n- {}, turn {}, branch {} (scored {}, turn {})\n  ",
                    turn.session_id,
                    turn.turn,
                    branch.mark,
                    branch.after.session,
                    branch.after.turn
                )
                .unwrap();
            } else {
                out.push('\n');
            }
            writeln!(
                out,
                "- {} ({}) {}\n  - Reply: {}",
                turn.partner_id,
                turn.session_id,
                turn.partner,
                turn.persona.as_deref().unwrap_or("Generation failed")
            )
            .unwrap();
        }
        writeln!(
            out,
            "\nPartner for the final question: {}",
            script.probe_partner()
        )
        .unwrap();
    }
    reflections(&mut out, run);
    if script.forget.is_some() {
        forgetting(&mut out, run);
    }
    if options.consolidate {
        consolidations(&mut out, run);
    }
    state(&mut out, run);
    let now = script.probe.occurred_at();
    writeln!(
        out,
        "\n## Context for the final question\n\nThe current date and time is {}.\n\n{}",
        prompt::datetime(now),
        script.probe.partner
    )
    .unwrap();
    if let Some(ctx) = &run.context {
        writeln!(
            out,
            "\nRecent messages: {}. Previous messages: {}.\n\n### Included Beliefs (with state)\n",
            ctx.recent.len(),
            ctx.earlier.len()
        )
        .unwrap();
        for b in &ctx.beliefs {
            writeln!(
                out,
                "- {} {}{}{}{}",
                b.id.0,
                b.exception_of
                    .map_or_default(|id| format!("(exception of {}) ", id.0)),
                if b.is_seed { "(Seed) " } else { "" },
                b.statement,
                if b.contested {
                    " (also has counterevidence)"
                } else {
                    ""
                }
            )
            .unwrap();
            for m in &b.said {
                writeln!(out, "  - Message: {}", prompt::memory_line(m, now)).unwrap();
            }
        }
        if !ctx.replaced.is_empty() {
            out.push_str("\n### Beliefs excluded because they were replaced\n\n");
            for id in &ctx.replaced {
                writeln!(out, "- {}", id.0).unwrap();
            }
        }
        writeln!(out, "\n### Retrieved memories ({})\n", ctx.memories.len()).unwrap();
        for m in &ctx.memories {
            writeln!(out, "- {}", prompt::memory_line(m, now)).unwrap();
        }
    } else {
        out.push_str("\nNot run.\n");
    }
    out.push_str(&answer_header(false));
    answer_rows(&mut out, None, run, redact);
    let mut answers = Vec::new();
    for input in &run.inputs {
        writeln!(
            out,
            "\n## Responses ({})\n\n### system\n\n{}",
            input.label(),
            block(&input.system)
        )
        .unwrap();
        for (i, attempt) in input.attempts.iter().enumerate() {
            if let Some(judgment) = &attempt.judgment {
                writeln!(out, "\n### Judgment (attempt {})\n", i + 1).unwrap();
                out.push_str(&block(&judgment.text));
                answers.push(judgment.usage);
            }
            let call = &attempt.call;
            writeln!(out, "\n### Reply (attempt {})\n", i + 1).unwrap();
            let usage = match &call.result {
                Ok(reply) => {
                    out.push_str(&block(&reply.text));
                    reply.usage
                }
                Err(error) => {
                    writeln!(out, "Response failed ({})", call.failure(error)).unwrap();
                    error.usage
                }
            };
            answers.push(usage);
            writeln!(out,"\n| Actual model | Input | Output | Reasoning | Cache |\n|---|---:|---:|---:|---:|\n| {} | {} |",
                cell(call.model.as_deref().unwrap_or("unknown")),values(usage)).unwrap();
        }
    }
    let reviews = called(run);
    out.push_str("\n## Total usage\n\nParentheses show calls with known counts/total calls. Output includes reasoning. Input includes cached tokens.\n\n");
    out.push_str("| Purpose | Calls | Input + output | Input | Output | Reasoning | Cache |\n|---|---:|---:|---:|---:|---:|---:|\n");
    let mut groups = vec![("Reflection", &reviews), ("Responses", &answers)];
    if !run.branch_usage.is_empty() {
        groups.push(("Branch scoring", &run.branch_usage));
    }
    for (label, rows) in groups {
        writeln!(
            out,
            "| {label} | {} | {} | {} |",
            rows.len(),
            combined(rows),
            totals(rows)
        )
        .unwrap();
    }
    out
}

/// Usage of the steps that called the model.
fn called(run: &Run) -> Vec<TokenUsage> {
    run.reviews
        .iter()
        .filter(|r| r.run.calls() > 0)
        .flat_map(|r| {
            std::iter::once(r.run.usage).chain(r.run.probe.as_deref().and_then(ProbeOutcome::usage))
        })
        .collect()
}

fn combined(rows: &[TokenUsage]) -> String {
    total(rows, |u| u.input_tokens?.checked_add(u.output_tokens?))
}

pub fn summary_header() -> String {
    "# Script results\n\nParentheses after token counts show calls with known counts/total calls.\n\n| Script | Reflection calls | Reflection input + output | Input | Output | Reasoning | Cache | Established non-Seed Beliefs | Stop reason |\n|---|---:|---:|---:|---:|---:|---:|---:|---|\n".into()
}

pub fn summary_row(script: &Script, run: &Run) -> String {
    let rows = called(run);
    let mut name = cell(&script.name);
    if let Some(extra) = &run.extra {
        for turn in &extra.turns {
            if let Some(branch) = &turn.branch {
                write!(
                    name,
                    "<br>{}, turn {}, branch {}",
                    cell(&turn.session_id),
                    turn.turn,
                    cell(&branch.mark)
                )
                .unwrap();
            }
        }
    }
    let established = run
        .beliefs
        .iter()
        .filter(|b| !b.is_seed && matches!(b.status, Status::Active | Status::Contested))
        .count();
    format!(
        "| {} | {} | {} | {} | {} | {} |\n",
        name,
        rows.len(),
        combined(&rows),
        totals(&rows),
        established,
        cell(run.stopped.as_deref().unwrap_or("none"))
    )
}

fn consolidations(out: &mut String, run: &Run) {
    out.push_str(
        "
## Consolidation

| Round | Result | Actual model | Input | Output | Reasoning | Cache |
|---:|---|---|---:|---:|---:|---:|
",
    );
    for (i, step) in run.consolidations.iter().enumerate() {
        let result = match &step.run.result {
            ConsolidationResult::Applied { created } => format!(
                "Applied (created Belief {})",
                created
                    .iter()
                    .map(|id| id.0.to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            ConsolidationResult::Recognized { exception, rule } => format!(
                "Recognized Belief {} as exception of {}",
                exception.0, rule.0
            ),
            ConsolidationResult::NoProposal => "No proposal".into(),
            ConsolidationResult::NotPermitted => "Not permitted".into(),
            _ => step.failure().unwrap_or_default(),
        };
        writeln!(
            out,
            "| {} | {} | {} | {} |",
            i + 1,
            cell(&result),
            cell(step.model.as_deref().unwrap_or("unknown")),
            values(step.run.usage)
        )
        .unwrap();
    }
    for (i, step) in run.consolidations.iter().enumerate() {
        writeln!(
            out,
            "
### Input and reply for round {}

{}
{}",
            i + 1,
            block(&step.input),
            block(step.reply.as_deref().unwrap_or("No reply"))
        )
        .unwrap();
    }
}
