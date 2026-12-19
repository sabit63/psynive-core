use crate::{
    Cancel, Error, ForgetCandidate, ForgetCandidateInput, ForgetCandidates, ForgetCheck,
    ForgetPreview, ForgetReport, Home, InputId, Psynive, Result, Seed, TurnContext,
    TurnContextInput, TurnInput, UtteranceInput, folder, validate_ids,
};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};
use uuid::Uuid;

/// A single partner and session. Confirmation state lasts only for this handle.
pub struct Conversation {
    dir: PathBuf,
    partner: String,
    session: String,
    seed: Seed,
    cleaned: bool,
    mode: Mode,
    shown: HashMap<InputId, ForgetCandidate>,
    pages: HashMap<String, ForgetCandidateInput>,
    ticket: Option<Ticket>,
}

#[derive(PartialEq, Eq)]
enum Mode {
    Normal,
    Forgetting,
    Ending,
}

struct Ticket {
    token: String,
    ids: Vec<InputId>,
    check: ForgetCheck,
    issued: i64,
}

/// Reply context and whether the partner's message was recorded.
#[derive(Debug)]
pub struct Turn {
    pub context: TurnContext,
    pub saved: bool,
}

/// A deletion plan, the shown candidates it covers, and the single-use token for confirming it.
#[derive(Debug)]
pub struct Confirmation {
    pub preview: ForgetPreview,
    pub candidates: Vec<ForgetCandidate>,
    pub token: String,
}

impl Conversation {
    /// Reads the immutable seed without locking the memory store.
    pub fn open(home: &Home, persona_id: &str, partner_id: &str, session_id: &str) -> Result<Self> {
        let dir = home.persona_dir(persona_id)?;
        validate_ids(partner_id, session_id)?;
        Ok(Self {
            seed: folder::read_seed(&dir)?,
            dir,
            partner: partner_id.into(),
            session: session_id.into(),
            cleaned: false,
            mode: Mode::Normal,
            shown: HashMap::new(),
            pages: HashMap::new(),
            ticket: None,
        })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn seed(&self) -> &Seed {
        &self.seed
    }

    fn database(&mut self, forgetting: bool, cancel: &Cancel) -> Result<Psynive> {
        let sdk = folder::open_existing(&self.dir)?;
        // The folder may have been replaced since open.
        if sdk.seed()? != self.seed {
            return Err(Error::SeedMismatch);
        }
        if !self.cleaned || forgetting {
            sdk.finish_forgetting(&self.partner, cancel)?;
            self.cleaned = true;
        }
        Ok(sdk)
    }

    /// Starts a turn at the given Unix millisecond, resuming writes after forgetting ends.
    pub fn turn(&mut self, message: &str, now: i64, cancel: &Cancel) -> Result<Turn> {
        self.turn_with_dedupe_key(message, now, None, cancel)
    }

    /// Starts a turn with an optional key for retrying the same utterance.
    /// If context preparation fails after saving, retry with the same
    /// `dedupe_key`, `message`, and `now`. Changing either the message or the
    /// timestamp for a saved key returns `Error::Memory(memnive_core::Error::Conflict)`.
    pub fn turn_with_dedupe_key(
        &mut self,
        message: &str,
        now: i64,
        dedupe_key: Option<&str>,
        cancel: &Cancel,
    ) -> Result<Turn> {
        required(message, "message")?;
        let sdk = self.database(false, cancel)?;
        if self.mode == Mode::Ending {
            self.mode = Mode::Normal;
        }
        let saved = self.mode == Mode::Normal;
        if saved {
            sdk.record_utterance(
                &UtteranceInput {
                    partner_id: self.partner.clone(),
                    session_id: self.session.clone(),
                    text: message.into(),
                    occurred_at: now,
                    dedupe_key: dedupe_key.map(str::to_owned),
                },
                cancel,
            )?;
        }
        let context = sdk.prepare_turn_context(
            &TurnContextInput {
                partner_id: self.partner.clone(),
                session_id: self.session.clone(),
                query: message.into(),
                belief_budget: None,
                min_similarity: None,
            },
            None,
            cancel,
        )?;
        Ok(Turn { context, saved })
    }

    /// Records the reply unless writes are paused for forgetting.
    pub fn reply(&mut self, text: &str, now: i64, cancel: &Cancel) -> Result<bool> {
        required(text, "text")?;
        let sdk = self.database(false, cancel)?;
        if self.mode != Mode::Normal {
            return Ok(false);
        }
        sdk.record_turn(
            &TurnInput {
                partner_id: self.partner.clone(),
                session_id: self.session.clone(),
                text: text.into(),
                occurred_at: now,
                dedupe_key: None,
            },
            cancel,
        )?;
        Ok(true)
    }

    /// Saves a note unless it repeats this partner's latest note.
    pub fn remember(&mut self, content: &str, now: i64, cancel: &Cancel) -> Result<bool> {
        required(content, "content")?;
        let sdk = self.database(false, cancel)?;
        match self.mode {
            Mode::Normal => {}
            Mode::Forgetting => return Err(Error::ForgetActive),
            Mode::Ending => return Err(Error::ForgetEnding),
        }
        if sdk
            .list_notes(&self.partner, cancel)?
            .last()
            .is_some_and(|n| n.text == content)
        {
            return Ok(false);
        }
        sdk.record_note(&self.partner, content, now, None, cancel)?;
        Ok(true)
    }

    /// Completes an interrupted deletion, as every forget operation does first.
    /// Adapters call it when they cannot decode a forget request.
    pub fn finish_forgetting(&mut self, cancel: &Cancel) -> Result<()> {
        self.database(true, cancel).map(drop)
    }

    /// Pause writes before decoding search arguments, even if decoding fails.
    pub fn begin_search(&mut self) {
        self.mode = Mode::Forgetting;
    }

    /// Pause writes and revoke any earlier token before decoding preview arguments.
    pub fn begin_preview(&mut self) {
        self.begin_search();
        self.ticket = None;
    }

    /// Searches originals in an optional half-open interval of Unix milliseconds.
    pub fn forget_search(
        &mut self,
        words: Option<&str>,
        from: Option<i64>,
        to: Option<i64>,
        cancel: &Cancel,
    ) -> Result<ForgetCandidates> {
        self.begin_search();
        if let Some(words) = words {
            required(words, "words")?;
        }
        if matches!((from, to), (Some(a), Some(b)) if a >= b) {
            return Err(Error::Invalid("time range"));
        }
        self.search(
            ForgetCandidateInput {
                partner_id: self.partner.clone(),
                words: words.map(str::to_owned),
                from,
                to,
                cursor: None,
            },
            cancel,
        )
    }

    /// Reuses the filters associated with a cursor issued in this conversation.
    pub fn forget_search_more(
        &mut self,
        cursor: &str,
        cancel: &Cancel,
    ) -> Result<ForgetCandidates> {
        self.begin_search();
        let input = self
            .pages
            .get(cursor)
            .ok_or(Error::Invalid("cursor"))?
            .clone();
        self.search(input, cancel)
    }

    fn search(
        &mut self,
        mut input: ForgetCandidateInput,
        cancel: &Cancel,
    ) -> Result<ForgetCandidates> {
        let sdk = self.database(true, cancel)?;
        let page = sdk.find_forget_candidates(&input, cancel)?;
        self.shown
            .extend(page.items.iter().map(|item| (item.input_id, item.clone())));
        if let Some(cursor) = &page.next_cursor {
            input.cursor = Some(cursor.clone());
            self.pages.insert(cursor.clone(), input);
        }
        Ok(page)
    }

    fn selection(&self, input_ids: &[InputId]) -> Result<Vec<InputId>> {
        if input_ids.is_empty() || input_ids.iter().any(|id| !self.shown.contains_key(id)) {
            return Err(Error::Invalid("input_ids"));
        }
        let mut ids = input_ids.to_vec();
        ids.sort_unstable();
        ids.dedup();
        Ok(ids)
    }

    /// Replaces the outstanding confirmation with a plan for previously shown originals.
    pub fn forget_preview(
        &mut self,
        input_ids: &[InputId],
        now: i64,
        cancel: &Cancel,
    ) -> Result<Confirmation> {
        self.begin_preview();
        let sdk = self.database(true, cancel)?;
        let ids = self.selection(input_ids)?;
        let mut forgotten = false;
        for &id in &ids {
            if sdk.is_forgotten(id)? {
                self.shown.remove(&id);
                forgotten = true;
            }
        }
        if forgotten {
            return Err(Error::Forgotten);
        }
        let preview = sdk.forget_preview(&self.partner, &ids, cancel)?;
        let candidates = ids.iter().map(|id| self.shown[id].clone()).collect();
        let token = Uuid::new_v4().simple().to_string();
        self.ticket = Some(Ticket {
            token: token.clone(),
            ids,
            check: preview.check.clone(),
            issued: now,
        });
        Ok(Confirmation {
            preview,
            candidates,
            token,
        })
    }

    /// Executes a confirmed plan less than one hour after preview. Times are Unix milliseconds.
    pub fn forget_execute(
        &mut self,
        input_ids: &[InputId],
        token: &str,
        now: i64,
        cancel: &Cancel,
    ) -> Result<ForgetReport> {
        let sdk = self.database(true, cancel)?;
        let ids = self.selection(input_ids)?;
        let ticket = self
            .ticket
            .take_if(|t| {
                t.token == token
                    && t.ids == ids
                    && (0..3_600_000).contains(&now.saturating_sub(t.issued))
            })
            .ok_or(Error::InvalidConfirmation)?;
        let result = sdk.forget_execute_checked(&self.partner, &ids, &ticket.check, cancel);
        if matches!(result, Err(Error::ForgetChanged)) {
            return result;
        }
        // Other failures may have already removed some of the selected records.
        for id in ids {
            self.shown.remove(&id);
        }
        match result {
            Ok(report) => {
                self.mode = Mode::Ending;
                Ok(report)
            }
            Err(e) => {
                let _ = sdk.finish_forgetting(&self.partner, cancel);
                Err(Error::ForgetFailed(Box::new(e)))
            }
        }
    }

    /// Revokes confirmation after cleanup and resumes recording on the next turn.
    pub fn forget_cancel(&mut self, cancel: &Cancel) -> Result<bool> {
        let _sdk = self.database(true, cancel)?;
        self.ticket = None;
        if self.mode != Mode::Forgetting {
            return Ok(false);
        }
        self.mode = Mode::Ending;
        Ok(true)
    }
}

fn required(text: &str, field: &'static str) -> Result<()> {
    if text.trim().is_empty() {
        return Err(Error::Invalid(field));
    }
    Ok(())
}

/// A backtick fence longer than any backtick run in `text`, so `text` cannot close it.
pub fn fence(text: &str) -> String {
    let longest = text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    "`".repeat(3.max(longest + 1))
}
