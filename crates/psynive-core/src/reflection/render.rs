use super::{Handles, Piece, ReflectionView, ReflectionWindow};
use crate::{Belief, BeliefId, BeliefScope, BeliefStatus, TraceId, markdown};
use std::collections::HashMap;
use std::fmt::Write;

const CONTEXT_BYTES: usize = 4096;
pub(super) const MIN_PIECE_BYTES: usize = 4096;
const OMISSION: &str = "\n[omitted]\n";

fn continuation(before: bool, after: bool) -> String {
    format!("- continuesBefore: {before}\n- continuesAfter: {after}\n")
}

// The fixed part includes the entire request except the target's fenced text.
// A short final piece still needs the same budget, not padding in the input.
pub(super) fn fit_piece(
    trace: TraceId,
    text: &str,
    start: usize,
    fixed: usize,
    limit: usize,
) -> std::result::Result<Option<Piece>, usize> {
    let remaining = &text[start..];
    let flags = continuation(start != 0, true).len();
    let prefix = &remaining[..remaining.floor_char_boundary(MIN_PIECE_BYTES.min(remaining.len()))];
    let minimum = fixed
        + flags
        + usize::from(prefix.len() == remaining.len())
        + markdown::text_bytes(prefix)
        + MIN_PIECE_BYTES
        - prefix.len();
    // A short unsplit message may need less space than the minimum piece.
    // Never scan a large original to measure a request that cannot fit.
    if start == 0 && fixed + remaining.len() <= minimum.max(limit) {
        let whole = fixed + markdown::text_bytes(remaining);
        if whole <= limit {
            return Ok(None);
        }
        if limit < minimum {
            return Err(whole.min(minimum));
        }
    }
    if limit < minimum {
        return Err(minimum);
    }
    let budget = limit - fixed - flags;
    let part = memnive_core::first_piece(remaining, |candidate| {
        // "false" on the last piece costs one more byte than "true".
        candidate.len() <= budget
            && markdown::text_bytes(candidate) + usize::from(candidate.len() == remaining.len())
                <= budget
    })
    .ok_or(minimum)?;
    let end = start + part.len();
    Ok(Some(Piece {
        trace,
        start,
        end,
        more: end < text.len(),
    }))
}

impl ReflectionWindow {
    fn earlier_bodies(&mut self) -> impl Iterator<Item = &mut String> {
        self.earlier
            .iter_mut()
            .flat_map(|item| {
                item.preceding
                    .iter_mut()
                    .chain([&mut item.utterance])
                    .chain(&mut item.following)
            })
            .map(|m| &mut m.text)
    }

    pub(super) fn excerpt_context(&mut self) {
        self.earlier_bodies().for_each(excerpt);
        for message in &mut self.conversation {
            if !message.trace.is_some_and(|id| self.targets.contains(&id)) {
                excerpt(&mut message.text);
            }
        }
    }

    pub(super) fn body_bytes(&mut self) -> usize {
        self.earlier_bodies().map(|s| s.len()).sum::<usize>()
            + self
                .conversation
                .iter()
                .map(|m| m.text.len())
                .sum::<usize>()
    }

    pub(super) fn shrink(&mut self) -> bool {
        if !self.earlier.is_empty() {
            self.earlier.remove(0);
        } else if self.targets.len() > 1 {
            self.targets.pop();
            // Equal timestamps can order targets differently in the conversation.
            if let Some(last) = self
                .conversation
                .iter()
                .rposition(|message| message.trace.is_some_and(|id| self.targets.contains(&id)))
            {
                self.conversation.truncate(last + 2);
                self.read_inputs.truncate(self.conversation.len());
            }
        } else if self.targets.len() == 1
            && self
                .conversation
                .first()
                .is_some_and(|message| message.trace != Some(self.targets[0]))
        {
            self.conversation.remove(0);
            self.read_inputs.remove(0);
        } else {
            return false;
        }
        true
    }
}

fn excerpt(text: &mut String) {
    if text.len() > CONTEXT_BYTES {
        let remaining = CONTEXT_BYTES - OMISSION.len();
        let head = text.floor_char_boundary(remaining / 2);
        let tail = text.ceil_char_boundary(text.len() - remaining.div_ceil(2));
        *text = format!("{}{OMISSION}{}", &text[..head], &text[tail..]);
    }
}

impl ReflectionView<'_> {
    pub(super) fn render(&self) -> (String, Handles) {
        self.render_with_piece(None)
    }

    pub(super) fn render_with_piece(&self, piece: Option<Piece>) -> (String, Handles) {
        let mut out = String::from(markdown::TITLE);
        let mut handles = Handles::default();
        out.push('\n');
        markdown::fields(&mut out, &[("persona", Some(&self.seed.name))]);
        if self.conversation.iter().any(|item| item.speaker == "host")
            || self.earlier.iter().any(|item| {
                item.preceding
                    .iter()
                    .chain(&item.following)
                    .any(|reply| reply.speaker == "host")
            })
        {
            out.push('\n');
            out.push_str(include_str!("../../prompts/shared_reflection.md"));
        }
        out.push_str("\n## values\n");
        for value in self
            .seed
            .values
            .iter()
            .filter(|v| v.rigidity != crate::Rigidity::HardBoundary)
        {
            let handle = format!("v{}", handles.values.len() + 1);
            writeln!(out, "\n### {handle}\n").unwrap();
            handles.values.insert(handle, value.id.clone());
            markdown::text(&mut out, &value.statement);
        }
        out.push_str("\n## beliefs\n");
        let names: HashMap<_, _> = self
            .beliefs
            .iter()
            .enumerate()
            .map(|(i, b)| (b.id, format!("b{}", i + 1)))
            .collect();
        for belief in self.beliefs {
            let handle = &names[&belief.id];
            handles.beliefs.insert(handle.clone(), belief.id);
            writeln!(out, "\n### {handle}\n").unwrap();
            let kind = if belief.is_seed {
                "seed"
            } else if belief.scope == BeliefScope::Global {
                "rule"
            } else if belief.status == BeliefStatus::Hypothesis {
                "hypothesis"
            } else {
                "partner"
            };
            markdown::fields(&mut out, &[("kind", Some(kind))]);
            if kind == "hypothesis" {
                writeln!(out, "- support: {}", belief.evidence.support.traces).unwrap();
            }
            if let Some(name) = belief.replaces.and_then(|id| names.get(&id)) {
                markdown::fields(&mut out, &[("replaces", Some(name))]);
            }
            out.push('\n');
            markdown::text(&mut out, &belief.statement);
        }
        let mut message = |out: &mut String, trace: Option<TraceId>, speaker: &str, text: &str| {
            if let Some(id) = trace {
                let handle = format!("m{}", handles.messages.len() + 1);
                writeln!(out, "\n### {handle}\n").unwrap();
                handles.messages.insert(handle, id);
            } else {
                out.push_str("\n### context\n\n");
            }
            markdown::fields(out, &[("speaker", Some(speaker))]);
            let visible = if let Some(part) = piece.filter(|part| trace == Some(part.trace)) {
                out.push_str(&continuation(part.start != 0, part.more));
                &text[part.start..part.end]
            } else {
                text
            };
            out.push('\n');
            markdown::text(out, visible);
        };
        out.push_str("\n## earlier\n");
        for item in self.earlier {
            if let Some(reply) = &item.preceding {
                message(&mut out, None, &reply.speaker, &reply.text);
            }
            message(
                &mut out,
                Some(item.trace_id),
                "partner",
                &item.utterance.text,
            );
            if let Some(reply) = &item.following {
                message(&mut out, None, &reply.speaker, &reply.text);
            }
        }
        out.push_str("\n## conversation\n");
        for item in self.conversation {
            message(
                &mut out,
                item.trace.filter(|id| self.targets.contains(id)),
                item.speaker,
                &item.text,
            );
        }
        (out, handles)
    }
}

pub(crate) fn seed_reflection_input(seed: &crate::Seed) -> String {
    let mut beliefs = Vec::new();
    for (index, (statement, revisable)) in seed
        .beliefs
        .iter()
        .map(|s| (s, false))
        .chain(seed.revisable_beliefs.iter().map(|s| (s, true)))
        .enumerate()
    {
        beliefs.push(Belief {
            id: BeliefId((index + 1) as i64),
            replaces: None,
            statement: statement.clone(),
            is_seed: true,
            revisable,
            scope: BeliefScope::Global,
            created_at: 0,
            status: BeliefStatus::Active,
            evidence: Default::default(),
        });
    }
    ReflectionView {
        seed,
        beliefs: &beliefs,
        earlier: &[],
        conversation: &[],
        targets: &[],
    }
    .render()
    .0
}
