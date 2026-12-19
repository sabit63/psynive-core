use super::{Condition, Key, KeyInput, KeyRun, State, question};
use crate::{Result, report::cell, script::JudgeOption};
use std::{
    collections::{BTreeMap, HashMap},
    fmt::Write,
};

fn parse(text: &str, id: &str, options: &[JudgeOption], count: usize) -> Result<Vec<usize>> {
    let eof = text.lines().count() + 1;
    let mut lines = text
        .lines()
        .enumerate()
        .filter(|(_, line)| !line.trim().is_empty());
    let Some((i, header)) = lines.next() else {
        return Err(format!("Line {eof} (end of file): missing identifier.").into());
    };
    if header != format!("id: {id}") {
        return Err(format!("Line {}: identifier does not match the key.", i + 1).into());
    }
    let mut choices = vec![None; count];
    for (i, line) in lines {
        let row = i + 1;
        if line != line.trim() {
            return Err(format!("Line {row}: extra leading or trailing whitespace.").into());
        }
        let mut fields = line.split_whitespace();
        let (Some(raw), Some(mark), None) = (fields.next(), fields.next(), fields.next()) else {
            return Err(format!("Line {row}: provide only the response number and mark.").into());
        };
        if !raw.bytes().all(|b| b.is_ascii_digit()) {
            return Err(format!("Line {row}: response number is not numeric.").into());
        }
        let Some(slot) = raw
            .parse::<usize>()
            .ok()
            .and_then(|n| n.checked_sub(1))
            .and_then(|i| choices.get_mut(i))
        else {
            return Err(format!("Line {row}: number {raw} is missing from the key.").into());
        };
        if slot.is_some() {
            return Err(format!("Line {row}: duplicate number {raw}.").into());
        }
        let Some(choice) = options.iter().position(|o| o.mark == mark) else {
            return Err(format!("Line {row}: mark {mark} is not among the options.").into());
        };
        *slot = Some(choice);
    }
    choices
        .into_iter()
        .enumerate()
        .map(|(i, choice)| {
            choice.ok_or_else(|| {
                format!(
                    "Line {eof} (end of file): missing judgment for number {}.",
                    i + 1
                )
                .into()
            })
        })
        .collect()
}

#[derive(Clone)]
struct Counts {
    chars: u128,
    marks: Vec<usize>,
}

impl Counts {
    fn columns(&self) -> String {
        let n: usize = self.marks.iter().sum();
        let mut row = if n == 0 {
            "-".to_owned()
        } else {
            format!("{:.1}", self.chars as f64 / n as f64)
        };
        for count in &self.marks {
            write!(row, " | {count}").unwrap();
        }
        row
    }
}

struct Total {
    runs: usize,
    shared: usize,
    counts: Counts,
}

impl Total {
    fn add(&mut self, input: &KeyInput, counts: &Counts) {
        self.runs += 1;
        self.shared += usize::from(input.conditions.len() > 1);
        self.counts.chars += counts.chars;
        for (sum, count) in self.counts.marks.iter_mut().zip(&counts.marks) {
            *sum += count;
        }
    }
}

fn input_label(input: &KeyInput) -> String {
    let mut label = input
        .conditions
        .iter()
        .map(|c| c.label())
        .collect::<Vec<_>>()
        .join(" = ");
    if input.conditions.len() > 1 {
        label.push_str(" (same input)");
    }
    label
}

fn changed(run: &KeyRun, search: bool) -> bool {
    // Even a single missing response sets stopped. Input differences can still be checked for that run.
    if run.inputs.iter().all(|input| input.success == 0) {
        return false;
    }
    let position = |state| {
        run.inputs
            .iter()
            .position(|input| input.conditions.contains(&Condition { state, search }))
    };
    matches!((position(State::Sdk), position(State::None)), (Some(a), Some(b)) if a != b)
}

pub(super) fn render(key: &Key, text: &str) -> Result<String> {
    let options = &key.judge.options;
    let choices = parse(text, &key.id, options, key.numbers.len())?;
    let empty = Counts {
        chars: 0,
        marks: vec![0; options.len()],
    };
    let mut by_input = HashMap::new();
    for (number, choice) in key.numbers.iter().zip(choices) {
        let counts = by_input
            .entry((&number.run_id, number.input))
            .or_insert_with(|| empty.clone());
        counts.chars += number.chars as u128;
        counts.marks[choice] += 1;
    }

    let mut out = format!(
        "# {} / {}\n\n{}",
        key.script,
        key.judge.id,
        question(&key.judge)
    );
    let mut marks = String::new();
    for option in options {
        write!(marks, " {} |", cell(&option.mark))?;
    }
    let rule = "---:|".repeat(options.len());
    writeln!(
        out,
        "\n## By run\n\n| Label | Run | Condition | Planned | Successful | Mean character count |{marks}\n|---|---|---|---:|---:|---:|{rule}"
    )?;
    let mut totals = BTreeMap::new();
    let mut changes = String::from(
        "\n## Runs where state changed the input\n\n| Label | Without search | With search |\n|---|---:|---:|\n",
    );
    for group in key.runs.chunk_by(|a, b| a.label == b.label) {
        let label = cell(&group[0].label);
        let n = group.len();
        let [without, with] =
            [false, true].map(|search| group.iter().filter(|run| changed(run, search)).count());
        writeln!(changes, "| {label} | {without} / {n} | {with} / {n} |")?;
        for (i, run) in group.iter().enumerate() {
            let prefix = format!("| {label} | {} ({}) |", i + 1, &run.run_id[..6]);
            if run.inputs.is_empty()
                && let Some(reason) = &run.stopped
            {
                writeln!(
                    out,
                    "{prefix} Stopped ({}) | 0 | 0 | {} |",
                    cell(reason),
                    empty.columns()
                )?;
            }
            for (j, input) in run.inputs.iter().enumerate() {
                let counts = by_input.get(&(&run.run_id, j + 1)).unwrap_or(&empty);
                writeln!(
                    out,
                    "{prefix} {} | {} | {} | {} |",
                    input_label(input),
                    input.planned,
                    input.success,
                    counts.columns()
                )?;
                for condition in &input.conditions {
                    totals
                        .entry((&run.label, *condition))
                        .or_insert_with(|| Total {
                            runs: 0,
                            shared: 0,
                            counts: empty.clone(),
                        })
                        .add(input, counts);
                }
            }
        }
    }
    writeln!(
        out,
        "\n## Totals by condition\n\n| Label | Condition | Runs | Responses | Mean character count |{marks} Runs sharing input with another condition |\n|---|---|---:|---:|---:|{rule}---:|"
    )?;
    let mut sum = 0;
    for ((label, condition), total) in totals {
        let n: usize = total.counts.marks.iter().sum();
        sum += n;
        writeln!(
            out,
            "| {} | {} | {} | {n} | {} | {} |",
            cell(label),
            condition.label(),
            total.runs,
            total.counts.columns(),
            total.shared
        )?;
    }
    out.push_str(&changes);
    writeln!(
        out,
        "\nResponses actually generated: {}.",
        key.numbers.len()
    )?;
    if sum > key.numbers.len() {
        out.push_str("Some conditions share inputs, so the sum of response counts across conditions exceeds the number actually generated.\n");
    }
    Ok(out)
}

#[cfg(test)]
#[path = "../../tests/tally.rs"]
mod tests;
