use crate::{Cancel, Error, InputId, Psynive, Result, validate_id};
use memnive_core::{FindHit, FindInput, FindRecord, Period};

/// Filters for one partner's forget candidates.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ForgetCandidateInput {
    /// The partner whose originals to search.
    pub partner_id: String,
    /// All words must match. `None` lists every record.
    pub words: Option<String>,
    /// Inclusive start in UTC Unix milliseconds.
    pub from: Option<i64>,
    /// Exclusive end in UTC Unix milliseconds.
    pub to: Option<i64>,
    /// The previous page's cursor for the same partner and filters.
    pub cursor: Option<String>,
}

/// The source of a forget candidate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CandidateKind {
    /// A partner's message.
    Utterance,
    /// The persona's reply.
    Reply,
    /// A saved note.
    Note,
}

/// An original available for forgetting, including conversations without provenance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForgetCandidate {
    /// The original's ID for preview and execution.
    pub input_id: InputId,
    /// The source of this original.
    pub kind: CandidateKind,
    /// The ordering time in UTC Unix milliseconds.
    pub at: i64,
    /// The text window returned by `memnive-core`.
    pub excerpt: String,
    /// False for a conversation original missing its provenance record.
    pub recorded: bool,
}

/// A page of forget candidates in newest-first order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ForgetCandidates {
    /// The matching originals that have not been forgotten.
    pub items: Vec<ForgetCandidate>,
    /// The continuation cursor, if there are more pages to check.
    pub next_cursor: Option<String>,
}

impl Psynive {
    /// Finds originals for forgetting, including those ineligible for response context.
    ///
    /// # Errors
    /// Fails for an invalid partner, cursor or filter, cancellation or a store read error.
    pub fn find_forget_candidates(
        &self,
        input: &ForgetCandidateInput,
        cancel: &Cancel,
    ) -> Result<ForgetCandidates> {
        let partner = &input.partner_id;
        validate_id("partner_id", partner)?;
        let conversation = self.scope(partner)?;
        let notes = self.notes_scope(partner, false, cancel)?;
        if conversation.is_none() && notes.is_none() {
            if input.cursor.is_some() {
                return Err(Error::Invalid("cursor"));
            }
            return Ok(ForgetCandidates::default());
        }
        let query = FindInput {
            scope_ids: conversation.into_iter().chain(notes).collect(),
            words: input.words.clone(),
            period: Some(Period {
                from: input.from,
                to: input.to,
            }),
            cursor: input.cursor.clone(),
            ..FindInput::default()
        };
        let (items, next_cursor) = self.find_page(query, cancel, |hit| {
            let FindRecord::Memory(memory) = hit.record else {
                return Err(Error::Invalid("record"));
            };
            let input_id = memory.input_id;
            if self.is_forgotten(input_id)? {
                return Ok(None);
            }
            let kind = if Some(hit.scope_id) == notes {
                CandidateKind::Note
            } else {
                match memory.source_tag.as_deref() {
                    Some("utterance") => CandidateKind::Utterance,
                    Some("turn") => CandidateKind::Reply,
                    _ => return Err(Error::Invalid("source_tag")),
                }
            };
            Ok(Some(ForgetCandidate {
                input_id,
                kind,
                at: hit.at,
                excerpt: hit.excerpt.text,
                recorded: kind == CandidateKind::Note
                    || self.can_read_conversation_input(partner, input_id)?,
            }))
        })?;
        Ok(ForgetCandidates { items, next_cursor })
    }

    pub(super) fn find_page<T>(
        &self,
        mut query: FindInput,
        cancel: &Cancel,
        mut read: impl FnMut(FindHit) -> Result<Option<T>>,
    ) -> Result<(Vec<T>, Option<String>)> {
        loop {
            let page = self.memory.find(&query, cancel).map_err(|e| match e {
                memnive_core::Error::InvalidCursor => Error::Invalid("cursor"),
                other => Error::Memory(other),
            })?;
            let mut items = Vec::new();
            for hit in page.hits {
                if let Some(item) = read(hit)? {
                    items.push(item);
                }
            }
            if !items.is_empty() || page.next_cursor.is_none() {
                return Ok((items, page.next_cursor));
            }
            query.cursor = page.next_cursor;
        }
    }
}
