//! Persistent persona seeds, conversations and experience traces.
//!
//! # Quick Start
//!
//! Store one exchange in a temporary home. Passing `None` for embeddings
//! keeps retrieval local. The host supplies the reply without a model.
//!
//! ```
//! use psynive_core::{Cancel, Home, Persona, Seed, TurnContextInput, TurnInput, UtteranceInput};
//!
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let temp = tempfile::tempdir()?;
//! let home = Home::resolve(Some(temp.path()))?;
//! let cancel = Cancel::new();
//! let seed: Seed = serde_json::from_str(r#"{
//!     "name": "Mira", "profile": "A garden guide", "beliefs": []
//! }"#)?;
//! let persona = Persona::create(&home, "mira", &seed, &[], None, &cancel)?;
//!
//! persona.operate(|sdk| {
//!     let message = UtteranceInput {
//!         partner_id: "alex".into(),
//!         session_id: "garden".into(),
//!         text: "I planted basil.".into(),
//!         occurred_at: 1_700_000_000_000,
//!         dedupe_key: Some("message-1".into()),
//!     };
//!     let trace = sdk.record_utterance(&message, &cancel)?;
//!     let context = sdk.prepare_turn_context(&TurnContextInput {
//!         partner_id: message.partner_id.clone(),
//!         session_id: message.session_id.clone(),
//!         query: message.text,
//!         belief_budget: None,
//!         min_similarity: None,
//!         preferred_directory: None,
//!         lexical_filter: None,
//!     }, None, &cancel)?;
//!     assert!(context.recent.iter().any(|m| m.input_id == trace.input_id));
//!     sdk.record_turn(&TurnInput {
//!         partner_id: message.partner_id,
//!         session_id: message.session_id,
//!         text: "How much sun does it get?".into(),
//!         occurred_at: message.occurred_at + 1_000,
//!         dedupe_key: Some("reply-1".into()),
//!     }, &cancel)?;
//!     Ok(())
//! })?;
//! # Ok(())
//! # }
//! ```

mod admin;
mod backgrounds;
mod belief;
mod candidates;
mod consolidation;
mod context;
mod error;
mod folder;
mod forget;
mod history;
mod home;
mod http;
mod json;
mod knowledge;
mod learning;
mod learning_direction;
mod lease;
mod markdown;
mod material;
mod memories;
mod models;
mod persona;
mod proposal;
mod reflection;
mod shared;
#[cfg(test)]
#[path = "../tests/mod.rs"]
mod tests;
mod usage;
mod value;

pub use admin::{AdminChange, AdminEvent, AdminImpact, AdminOutcome, AdminRejection, AdminVersion};
pub use backgrounds::BackgroundsJson;
pub use belief::{
    Belief, BeliefEvidence, BeliefId, BeliefScope, BeliefStatus, BeliefTrace, EvidenceTotals,
    Stance,
};
pub use candidates::{CandidateKind, ForgetCandidate, ForgetCandidateInput, ForgetCandidates};
pub use consolidation::{
    CONSOLIDATION_INSTRUCTIONS, CONSOLIDATION_TRUNCATION_LIMIT, ConsolidationChange,
    ConsolidationEvent, ConsolidationMaterial, ConsolidationResult, ConsolidationRun,
};
pub use context::{
    Background, ContextBelief, EarlierSelection, Message, SearchBackgroundsInput,
    SearchBackgroundsOutput, TurnContext, TurnContextInput, VectorReport,
};
pub use error::{Error, Result};
pub use folder::{
    DeleteReport, NewBackground, Persona, PersonaTargetInfo, ResetOptions, ResetReport,
    SeedTemplate,
};
pub use forget::{ForgetCheck, ForgetPreview, ForgetReport};
pub use history::{Change, EventKind, EvolutionEvent};
pub use home::{Home, PersonaEntry};
pub use http::HttpReflectionGenerator;
pub use knowledge::{KnowledgeItem, KnowledgeReport, SearchKnowledgeInput};
pub use learning::{LearnStep, Learner, Learning, ModelsJson};
pub use learning_direction::{
    EffectiveLearningDirection, LearningDirectionAction, LearningDirectionEvent,
    LearningDirectionOutcome, LearningDirectionSource,
};
pub use lease::{
    AcquireConsolidation, AcquireReflection, ConsolidationAttempt, ConsolidationLease,
    ConsolidationStatus, GeneratedCall, LearningLeaseInfo, LearningLeaseToken, LeaseOutcome,
    ReflectionLease,
};
pub use markdown::fence;
pub use material::{ExportedBackground, ExportedNote, NewNote};
pub use memnive_core::{
    ApiError, ApiErrorKind, Cancel, Embedder, Generator, HttpGenerator, InputId, LexicalFilter,
    LlmMarkReason, LlmStepOutcome, MAX_USAGE_INTERVALS, Period, ScopeId, SemanticSearch, TargetId,
    TokenUsage, VectorTarget,
};
pub use memories::{
    FindMemoriesInput, MemoryItem, MemoryPage, MemorySource, MemoryTargets, SearchMemoriesInput,
    SearchMemoriesOutput,
};
pub use models::{
    Embedding, GeneratorProvider, GeneratorSettings, HttpEmbedding, KnowledgeSettings,
    ModelSettings, VectorMaterials, VectorSettings,
};
pub use persona::{ContextTrait, ContextValue, LevelLabel, Rigidity, Seed, SeedTrait, SeedValue};
pub use proposal::{ApplyOutcome, Link, Operation, Proposal, ProposalId, ProposedScope, Rejection};
pub use reflection::SeedFit;
pub use reflection::{
    CallRequest, ModelCall, ModelCallKind, PreparedReflection, ProbeOutcome,
    REFLECTION_FAILURE_LIMIT, ReflectionAttempt, ReflectionFailure, ReflectionGenerator,
    ReflectionInputRejected, ReflectionMaterial, ReflectionProbe, ReflectionReply,
    ReflectionRequest, ReflectionResult, ReflectionRun, ReflectionStatus, ReflectionTooLarge,
};
pub use shared::{
    BeliefEvidenceItem, BeliefEvidencePage, ContextDelivery, ConversationPage, ConversationSession,
    ConversationTurn, HistoryEvent, HistoryPage, ScopePurpose, SharedAccessSnapshot, SharedPersona,
    SharedTurnSelection, TurnMessage, is_shared_scope_name,
};
pub use usage::{LlmUsageInterval, LlmUsageStage, LlmUsageSummary};
pub use value::{ValueState, ValueTrace};

use memnive_core::{ConversationId, Core, EnvironmentId, EnvironmentInfo, SaveInput};
use rusqlite::{Connection, OpenFlags, OptionalExtension, Row, config::DbConfig, params};
use std::cell::OnceCell;
use std::collections::{BTreeSet, HashMap, hash_map::Entry};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use uuid::Uuid;

fn read_usize(row: &Row<'_>, index: usize) -> rusqlite::Result<usize> {
    let value = row.get::<_, i64>(index)?;
    usize::try_from(value).map_err(|_| rusqlite::Error::IntegralValueOutOfRange(index, value))
}

/// Environment ID used for SDK writes in both storage modes.
pub const ENVIRONMENT: EnvironmentId =
    EnvironmentId::from_bytes(uuid::uuid!("593e21e9-4397-427f-84d6-d2eeafe8e3f3").into_bytes());

/// A partner's message. Timestamps are UTC Unix milliseconds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UtteranceInput {
    /// Conversation owner, distinct from the seed's speaker name.
    pub partner_id: String,
    /// Session identifier within this partner's conversations.
    pub session_id: String,
    /// Original utterance to store as evidence.
    pub text: String,
    /// Time of the message in Unix milliseconds.
    pub occurred_at: i64,
    /// Stable key for retries of this message. Omit to save each submission separately.
    pub dedupe_key: Option<String>,
}

/// A persona's reply. Timestamps are UTC Unix milliseconds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnInput {
    /// Conversation owner, distinct from the seed's speaker name.
    pub partner_id: String,
    /// Session identifier within this partner's conversations.
    pub session_id: String,
    /// Reply text to save under the seed's name.
    pub text: String,
    /// Time of the message in Unix milliseconds.
    pub occurred_at: i64,
    /// Stable key for retries of this message. Omit to save each submission separately.
    pub dedupe_key: Option<String>,
}

/// A trace identifier local to one persona database.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct TraceId(pub i64);

/// A reference to a partner's utterance in the memory store.
#[derive(Debug, Clone, PartialEq)]
pub struct Trace {
    /// Local identifier used when linking evidence.
    pub trace_id: TraceId,
    /// Partner who supplied the original.
    pub partner_id: String,
    /// Session in which the partner spoke.
    pub session_id: String,
    /// Identifier of the original in the memory store.
    pub input_id: InputId,
    /// Utterance time in Unix milliseconds.
    pub occurred_at: i64,
    /// Contribution of this trace to weighted evidence.
    pub weight: f64,
    /// Review time in Unix milliseconds, or `None` while pending.
    pub reviewed_at: Option<i64>,
}

struct Policy {
    min_backing_units: u32,
    seed_backing_units: u32,
    trace_weight: f64,
    min_distinct_sessions: u32,
    min_span_hours: f64,
    min_weighted_evidence: f64,
    contested_ratio: f64,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            min_backing_units: 2,
            seed_backing_units: 2,
            trace_weight: 0.5,
            min_distinct_sessions: 3,
            min_span_hours: 24.0,
            min_weighted_evidence: 1.5,
            contested_ratio: 0.5,
        }
    }
}

// Standalone stores already use version 2. Version 1 is incompatible.
const SCHEMA_VERSION: i32 = 2;
const SHARED_VERSION: i32 = 0x5053_0005;

fn check_schema(db: &Connection, version: i32, allow_empty: bool) -> Result<i32> {
    let found: i32 = db.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if found == version {
        return Ok(found);
    }
    if found == 0 {
        if allow_empty
            && !db.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema
                 WHERE type = 'table' AND name NOT GLOB 'sqlite_*')",
                [],
                |row| row.get::<_, bool>(0),
            )?
        {
            return Ok(found);
        }
        // Never attach a standalone memory.db to an unversioned shared store.
        if version == SCHEMA_VERSION
            && db.query_row(
                "SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = 'persona')
                    AND NOT EXISTS (SELECT 1 FROM sqlite_schema WHERE name GLOB 'shared_*')
                    AND (SELECT count(*) FROM pragma_table_info('persona')
                         WHERE name IN ('id', 'seed_json', 'state_version')) = 3",
                [],
                |row| row.get::<_, bool>(0),
            )?
        {
            return Ok(found);
        }
    }
    Err(Error::UnsupportedSchema {
        found,
        expected: version,
    })
}

// Version 2 and the shared format shipped with different sets of additive changes.
// Check the repairable objects and the single persona row in one read on normal opens.
fn schema_ready(db: &Connection, shared: bool) -> Result<bool> {
    let statement = db.prepare(
        "WITH required(kind, name) AS (VALUES
             ('table', 'removed_piece_value'), ('table', 'removed_piece_belief'),
             ('table', 'reflection_input_rejected'), ('table', 'learning_direction_override'),
             ('table', 'learning_direction_event'), ('table', 'reflection_probe'),
             ('table', 'vector_lease'), ('table', 'persona_icon'),
             ('index', 'forgotten_input_uncleaned'), ('index', 'trace_by_partner'),
             ('index', 'trace_by_session'), ('index', 'trace_unreviewed'),
             ('index', 'trace_unreviewed_by_partner'), ('index', 'belief_replacement_by_replaces'),
             ('index', 'belief_trace_by_trace'), ('index', 'belief_trace_read_input_by_input'),
             ('index', 'value_trace_by_trace'), ('index', 'value_read_input_by_input'),
             ('index', 'belief_source_by_belief'), ('index', 'belief_exception_by_rule'),
             ('index', 'belief_read_by_read'), ('index', 'belief_read_input_by_input'),
             ('index', 'consolidation_recognition_by_belief'), ('index', 'llm_usage_by_started_at')
             UNION ALL SELECT 'table', 'shared_turn_directory' WHERE ?1
         )
         SELECT NOT EXISTS (SELECT 1 FROM persona WHERE generation_id = '')
            AND NOT EXISTS (
                SELECT kind, name FROM required EXCEPT SELECT type, name FROM sqlite_schema
            )",
    );
    match statement {
        Ok(mut stmt) => Ok(stmt.query_row([shared], |row| row.get(0))?),
        // Older stores cannot prepare the query until the column exists.
        Err(_) if !has_generation_column(db)? => Ok(false),
        Err(error) => Err(error.into()),
    }
}

fn ensure_schema(db: &mut Connection, version: i32, found: i32) -> Result<()> {
    let shared = version == SHARED_VERSION;
    if found == version && schema_ready(db, shared)? {
        return Ok(());
    }
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    // A concurrent opener may have migrated the store while we waited for the lock.
    let found = check_schema(&tx, version, true)?;
    tx.execute_batch(include_str!("schema.sql"))?;
    migrate_generation(&tx)?;
    if shared {
        tx.execute_batch(include_str!("shared.sql"))?;
    }
    if found != version {
        tx.pragma_update(None, "user_version", version)?;
    }
    tx.commit()?;
    Ok(())
}

fn has_generation_column(db: &Connection) -> Result<bool> {
    Ok(db
        .prepare("SELECT 1 FROM pragma_table_info('persona') WHERE name = 'generation_id'")?
        .exists([])?)
}

// Upgrade existing standalone and shared stores under the same immediate transaction.
fn migrate_generation(db: &Connection) -> Result<()> {
    if !has_generation_column(db)? {
        db.execute_batch("ALTER TABLE persona ADD COLUMN generation_id TEXT NOT NULL DEFAULT ''")?;
    }
    db.execute(
        "UPDATE persona SET generation_id = ? WHERE generation_id = ''",
        [Uuid::new_v4().to_string()],
    )?;
    Ok(())
}

fn generation(db: &Connection) -> Result<Uuid> {
    let id: String = db
        .query_row(
            "SELECT generation_id FROM persona WHERE id = 1",
            [],
            |row| row.get(0),
        )
        .optional()?
        .ok_or(Error::SeedMissing)?;
    Uuid::parse_str(&id).map_err(|_| Error::Invalid("generation_id"))
}

fn check_generation(db: &Connection, expected: Uuid) -> Result<()> {
    if generation(db)? != expected {
        return Err(Error::Invalid("generation_id"));
    }
    Ok(())
}

/// One persona and its partners' memories.
pub struct Psynive {
    memory: Arc<Core>,
    shared: bool,
    db: Connection,
    seed: OnceCell<Seed>,
    policy: Policy,
}

impl Psynive {
    /// Measures the reflection and consolidation input sizes with the seed alone, no conversation,
    /// no earlier context and no consolidation candidates. Runtime direction changes are excluded.
    ///
    /// # Errors
    /// Fails if the seed violates the import constraints.
    pub fn seed_fit(seed: &Seed) -> Result<SeedFit> {
        seed.validate()?;
        let reflection =
            ReflectionRequest::reflection(reflection::seed_reflection_input(seed), 0, 0);
        let consolidation = consolidation::seed_consolidation_request(seed);
        Ok(SeedFit {
            reflection_bytes: reflection.size(),
            consolidation_bytes: consolidation.size(),
        })
    }

    /// Opens or creates both databases in the given directory.
    ///
    /// # Errors
    /// Fails on directory, lock or database errors, including an incompatible schema.
    pub fn open(dir: &Path) -> Result<Self> {
        Self::open_store(dir, None)
    }

    fn open_store(dir: &Path, memory: Option<Arc<Core>>) -> Result<Self> {
        std::fs::create_dir_all(dir).map_err(Error::Io)?;
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let db = Connection::open_with_flags(dir.join("persona.db"), flags)?;
        Self::from_connection(dir, db, memory)
    }

    fn from_connection(dir: &Path, mut db: Connection, memory: Option<Arc<Core>>) -> Result<Self> {
        // A standalone SDK (including older versions) must never attach memory.db
        // to a persona whose input IDs belong to a host database.
        let shared = memory.is_some();
        let version = if shared {
            SHARED_VERSION
        } else {
            SCHEMA_VERSION
        };

        db.busy_timeout(Duration::from_secs(5))?;
        // Keep STAT4 from re-preparing range queries for each bound value.
        db.set_db_config(DbConfig::SQLITE_DBCONFIG_ENABLE_QPSG, true)?;
        let found = check_schema(&db, version, true)?;
        let memory = match memory {
            Some(core) => core,
            None => Arc::new(Core::open(dir.join("memory.db"))?),
        };
        db.pragma_update(None, "foreign_keys", true)?;
        db.pragma_update(None, "secure_delete", true)?;
        db.pragma_update(None, "synchronous", "FULL")?;
        let mode: String = db.pragma_query_value(None, "journal_mode", |row| row.get(0))?;
        if !mode.eq_ignore_ascii_case("wal") {
            let mode: String =
                db.pragma_update_and_check(None, "journal_mode", "WAL", |row| row.get(0))?;
            if !mode.eq_ignore_ascii_case("wal") {
                return Err(Error::Invalid("persona.db journal_mode"));
            }
        }
        ensure_schema(&mut db, version, found)?;

        let sdk = Self {
            memory,
            shared,
            db,
            seed: OnceCell::new(),
            policy: Policy::default(),
        };
        let cancel = Cancel::new();
        sdk.require_shared_scopes(&cancel)?;
        sdk.memory.register_environment(
            ENVIRONMENT,
            &EnvironmentInfo {
                name: "psynive-core".into(),
                os: std::env::consts::OS.into(),
                os_version: "unknown".into(),
            },
            &cancel,
        )?;
        Ok(sdk)
    }

    pub(crate) fn require_shared_scopes(&self, cancel: &Cancel) -> Result<()> {
        if !self.shared {
            return Ok(());
        }
        // An empty get_many checks each registered ID without reading originals.
        for (_, id) in self.local_scopes(cancel)? {
            self.memory.get_many(id, &[], cancel)?;
        }
        Ok(())
    }

    fn truncate_wal_after_delete(&self) {
        // A busy reader or checkpoint error cannot undo the committed deletion.
        let _ = self.db.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)");
    }

    /// Imports the seed once. A different seed returns [`Error::SeedMismatch`].
    ///
    /// # Errors
    /// Fails on invalid input, a different stored seed or a database or serialization error.
    pub fn import_seed(&self, seed: &Seed) -> Result<()> {
        seed.validate()?;
        let tx = self.db.unchecked_transaction()?;
        let inserted = tx.execute(
            "INSERT INTO persona(id, seed_json, generation_id) VALUES (1, ?, ?) ON CONFLICT(id) DO NOTHING",
            [serde_json::to_string(seed)?, Uuid::new_v4().to_string()],
        )?;
        if inserted == 0 {
            if self.seed()? != *seed {
                return Err(Error::SeedMismatch);
            }
        } else {
            let mut insert =
                tx.prepare("INSERT INTO belief(statement, is_seed, revisable) VALUES (?, 1, ?)")?;
            for statement in &seed.beliefs {
                insert.execute((statement, false))?;
            }
            for statement in &seed.revisable_beliefs {
                insert.execute((statement, true))?;
            }
        }
        tx.commit()?;
        if inserted != 0 {
            self.seed.get_or_init(|| seed.clone());
        }
        Ok(())
    }

    /// Reads the stored PNG, if any.
    ///
    /// # Errors
    /// Fails if the database cannot be read.
    pub fn icon(&self) -> Result<Option<Vec<u8>>> {
        Self::read_icon(&self.db)
    }

    fn read_icon(db: &Connection) -> Result<Option<Vec<u8>>> {
        Ok(db
            .query_row("SELECT png FROM persona_icon WHERE id = 1", [], |row| {
                row.get(0)
            })
            .optional()?)
    }

    /// Stores a caller-validated PNG of at most 96 KiB after seed import.
    ///
    /// # Errors
    /// Fails on empty or oversized data, a missing persona or a database error.
    pub fn set_icon(&self, png: &[u8]) -> Result<()> {
        self.db.execute(
            "INSERT INTO persona_icon(id, png) VALUES (1, ?)
             ON CONFLICT(id) DO UPDATE SET png = excluded.png",
            [png],
        )?;
        Ok(())
    }

    /// Clears the icon, if present.
    ///
    /// # Errors
    /// Fails if the database cannot be updated.
    pub fn clear_icon(&self) -> Result<()> {
        self.db
            .execute("DELETE FROM persona_icon WHERE id = 1", [])?;
        Ok(())
    }

    /// Returns [`Error::SeedMissing`] until the first import.
    ///
    /// # Errors
    /// Fails if no seed has been imported or the stored seed cannot be read or decoded.
    pub fn seed(&self) -> Result<Seed> {
        self.seed_ref().cloned()
    }

    fn seed_ref(&self) -> Result<&Seed> {
        if let Some(seed) = self.seed.get() {
            return Ok(seed);
        }
        let seed = Self::read_seed(&self.db)?;
        Ok(self.seed.get_or_init(|| seed))
    }

    fn read_seed(db: &Connection) -> Result<Seed> {
        let json: String = db
            .query_row("SELECT seed_json FROM persona WHERE id = 1", [], |row| {
                row.get(0)
            })
            .optional()?
            .ok_or(Error::SeedMissing)?;
        Ok(serde_json::from_str(&json)?)
    }

    /// Saves a partner's message and returns its experience trace.
    ///
    /// A retry reuses the trace only while the original still exists and the
    /// same `dedupe_key` is supplied with identical content, including the
    /// partner, session, text and timestamp. Without a key, each save is distinct.
    ///
    /// # Errors
    /// Fails for a missing seed, invalid identifiers, cancellation or a store error. The
    /// original may already be saved if recording the trace fails.
    pub fn record_utterance(&self, input: &UtteranceInput, cancel: &Cancel) -> Result<Trace> {
        let name = self.seed()?.name;
        validate_ids(&input.partner_id, &input.session_id)?;
        validate_distinct_partner(&input.partner_id, &name)?;
        let (scope_id, conversation_id) =
            self.session(&input.partner_id, &input.session_id, cancel)?;
        let message = TurnMessage {
            text: &input.text,
            occurred_at: input.occurred_at,
            dedupe_key: input.dedupe_key.as_deref(),
        };
        let input_id = self.memory.save(
            &message.save_input(
                scope_id,
                conversation_id,
                input.partner_id.clone(),
                "utterance",
            ),
            cancel,
        )?;
        let tx = self.record_input(input_id, &input.partner_id, "partner")?;
        self.insert_trace(
            &tx,
            &input.partner_id,
            &input.session_id,
            input_id,
            input.occurred_at,
        )?;
        let trace = tx.query_row(
            "SELECT trace_id, partner_id, session_id, input_id, occurred_at, weight, reviewed_at
             FROM experience_trace WHERE input_id = ?",
            [input_id],
            read_trace,
        )?;
        tx.commit()?;
        Ok(trace)
    }

    /// Saves a reply under the seed's name without creating a trace.
    ///
    /// # Errors
    /// Fails on invalid identifiers, a missing seed, cancellation or failure to save the reply
    /// or register its ownership.
    pub fn record_turn(&self, input: &TurnInput, cancel: &Cancel) -> Result<InputId> {
        let name = self.seed()?.name;
        validate_ids(&input.partner_id, &input.session_id)?;
        validate_distinct_partner(&input.partner_id, &name)?;
        let (scope_id, conversation_id) =
            self.session(&input.partner_id, &input.session_id, cancel)?;
        let message = TurnMessage {
            text: &input.text,
            occurred_at: input.occurred_at,
            dedupe_key: input.dedupe_key.as_deref(),
        };
        let input_id = self.memory.save(
            &message.save_input(scope_id, conversation_id, name, "turn"),
            cancel,
        )?;
        self.record_input(input_id, &input.partner_id, "persona")?
            .commit()?;
        Ok(input_id)
    }

    /// Saves a free-form note for one partner and returns its input ID.
    ///
    /// # Errors
    /// Fails for an invalid partner, cancellation or an error opening the scope or saving the
    /// note.
    pub fn record_note(
        &self,
        partner_id: &str,
        text: &str,
        occurred_at: i64,
        dedupe_key: Option<&str>,
        cancel: &Cancel,
    ) -> Result<InputId> {
        validate_id("partner_id", partner_id)?;
        let scope_id = self
            .notes_scope(partner_id, true, cancel)?
            .ok_or(memnive_core::Error::ScopeConflict)?;
        self.save_note(scope_id, text, occurred_at, dedupe_key, cancel)
    }

    fn save_note(
        &self,
        scope_id: ScopeId,
        text: &str,
        occurred_at: i64,
        dedupe_key: Option<&str>,
        cancel: &Cancel,
    ) -> Result<InputId> {
        let dedupe_key = dedupe_key.map(|key| {
            if self.shared {
                shared::shared_dedupe_key(scope_id, key.as_bytes())
            } else {
                key.as_bytes().to_vec()
            }
        });
        let input_id = self.save_material(scope_id, text, Some(occurred_at), dedupe_key, cancel)?;
        if self.is_forgotten(input_id)? {
            return Err(Error::Forgotten);
        }
        Ok(input_id)
    }

    /// Saves reference material without changing the persona or creating a trace.
    ///
    /// # Errors
    /// Fails for an invalid scope, cancellation or a memory or database error.
    pub fn record_background(
        &self,
        scope: &BeliefScope,
        text: &str,
        occurred_at: Option<i64>,
        dedupe_key: Option<&str>,
        cancel: &Cancel,
    ) -> Result<InputId> {
        let name = background_name(scope)?;
        let scope_id = self
            .named_scope(&name, true, cancel)?
            .ok_or(memnive_core::Error::ScopeConflict)?;
        self.save_material(
            scope_id,
            text,
            occurred_at,
            dedupe_key.map(|key| key.as_bytes().to_vec()),
            cancel,
        )
    }

    /// Saves backgrounds in order, returning existing IDs for duplicate items.
    ///
    /// # Errors
    /// Fails on invalid scopes, cancellation or storage errors. Earlier saves can survive a
    /// later failure.
    pub fn record_backgrounds(
        &self,
        backgrounds: &[NewBackground],
        cancel: &Cancel,
    ) -> Result<Vec<InputId>> {
        let names = backgrounds
            .iter()
            .map(|background| background_name(&background.scope))
            .collect::<Result<Vec<_>>>()?;
        if names.is_empty() {
            return Ok(Vec::new());
        }
        let mut scopes: HashMap<_, _> = self.local_scopes(cancel)?.into_iter().collect();
        backgrounds
            .iter()
            .zip(names)
            .map(|(background, name)| {
                let scope_id = match scopes.entry(name) {
                    Entry::Occupied(entry) => *entry.get(),
                    Entry::Vacant(entry) => {
                        let id = self.create_named_scope(entry.key(), cancel)?;
                        entry.insert(id);
                        id
                    }
                };
                let dedupe_key = background_dedupe_key(&background.text, background.occurred_at);
                self.save_material(
                    scope_id,
                    &background.text,
                    background.occurred_at,
                    Some(dedupe_key.into_bytes()),
                    cancel,
                )
            })
            .collect()
    }

    /// Removes only the requested background items in this scope and returns their IDs.
    ///
    /// # Errors
    /// Fails for an invalid scope, cancellation or a store error.
    pub fn forget_background(
        &self,
        scope: &BeliefScope,
        input_ids: &[InputId],
        cancel: &Cancel,
    ) -> Result<Vec<InputId>> {
        let name = background_name(scope)?;
        let Some(scope_id) = self.named_scope(&name, false, cancel)? else {
            return Ok(Vec::new());
        };
        Ok(self.memory.forget(scope_id, input_ids, cancel)?)
    }

    fn save_material(
        &self,
        scope_id: ScopeId,
        text: &str,
        occurred_at: Option<i64>,
        dedupe_key: Option<Vec<u8>>,
        cancel: &Cancel,
    ) -> Result<InputId> {
        Ok(self.memory.save(
            &SaveInput {
                scope_id,
                environment_id: ENVIRONMENT,
                time_zone: None,
                speaker: None,
                body: text.to_owned(),
                occurred_at,
                source_tag: None,
                conversation_id: None,
                dedupe_key,
            },
            cancel,
        )?)
    }

    pub(crate) fn notes_scope(
        &self,
        partner: &str,
        create: bool,
        cancel: &Cancel,
    ) -> Result<Option<ScopeId>> {
        // Partner IDs may contain `-`, so the name must not start with `partner-`.
        self.named_scope(&format!("notes-{partner}"), create, cancel)
    }

    fn named_scope(&self, name: &str, create: bool, cancel: &Cancel) -> Result<Option<ScopeId>> {
        if let Some((_, id)) = self
            .local_scopes(cancel)?
            .into_iter()
            .find(|(n, _)| n == name)
        {
            return Ok(Some(id));
        }
        if !create {
            return Ok(None);
        }
        self.create_named_scope(name, cancel).map(Some)
    }

    fn create_named_scope(&self, name: &str, cancel: &Cancel) -> Result<ScopeId> {
        if self.shared {
            let id = self.create_shared_scope(cancel)?;
            self.db.execute(
                "INSERT INTO shared_material(name, scope_id) VALUES (?, ?)",
                (name, id),
            )?;
            return Ok(id);
        }
        self.create_standalone_scope(name, cancel)
    }

    fn create_standalone_scope(&self, name: &str, cancel: &Cancel) -> Result<ScopeId> {
        match self.memory.create_scope(name, &[], &[], cancel) {
            Ok(id) => Ok(id),
            Err(memnive_core::Error::ScopeConflict) => Ok(self
                .memory
                .list_scopes(cancel)?
                .into_iter()
                .find(|s| s.name == name)
                .ok_or(memnive_core::Error::ScopeConflict)?
                .id),
            Err(error) => Err(error.into()),
        }
    }

    fn insert_trace(
        &self,
        tx: &rusqlite::Transaction<'_>,
        partner: &str,
        session: &str,
        input_id: InputId,
        occurred_at: i64,
    ) -> Result<()> {
        tx.execute(
            "INSERT INTO experience_trace(partner_id, session_id, input_id, occurred_at, weight)
             VALUES (?, ?, ?, ?, ?) ON CONFLICT(input_id) DO NOTHING",
            params![
                partner,
                session,
                input_id,
                occurred_at,
                self.policy.trace_weight
            ],
        )?;
        Ok(())
    }

    fn record_input(
        &self,
        id: InputId,
        partner: &str,
        owner: &str,
    ) -> Result<rusqlite::Transaction<'_>> {
        let tx = rusqlite::Transaction::new_unchecked(
            &self.db,
            rusqlite::TransactionBehavior::Immediate,
        )?;
        self.insert_owner(&tx, id, partner, owner)?;
        Ok(tx)
    }

    fn insert_owner(
        &self,
        tx: &rusqlite::Transaction<'_>,
        id: InputId,
        partner: &str,
        owner: &str,
    ) -> Result<()> {
        if self.is_forgotten(id)? {
            return Err(Error::Forgotten);
        }
        tx.execute(
            "INSERT INTO recorded_input(input_id, partner_id, owner) VALUES (?, ?, ?)
                    ON CONFLICT(input_id) DO NOTHING",
            params![id, partner, owner],
        )?;
        Ok(())
    }

    fn can_read_conversation_input(&self, partner: &str, id: InputId) -> Result<bool> {
        Ok(self.conversation_source(partner, id)?.is_some())
    }

    /// Lists one partner's traces in chronological order, breaking ties by trace ID.
    ///
    /// # Errors
    /// Fails if the partner ID is invalid or the trace rows cannot be read.
    pub fn list_traces(&self, partner_id: &str) -> Result<Vec<Trace>> {
        validate_id("partner_id", partner_id)?;
        let mut stmt = self.db.prepare(
            "SELECT trace_id, partner_id, session_id, input_id, occurred_at, weight, reviewed_at
             FROM experience_trace WHERE partner_id = ? ORDER BY occurred_at, trace_id",
        )?;
        Ok(stmt
            .query_map([partner_id], read_trace)?
            .collect::<rusqlite::Result<_>>()?)
    }

    fn scope(&self, partner: &str) -> Result<Option<ScopeId>> {
        Ok(self
            .db
            .query_row(
                "SELECT scope_id FROM partner WHERE partner_id = ?",
                [partner],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// Checks a partner ID without opening a persona or registering the partner.
    ///
    /// # Errors
    /// Returns an error unless the ID contains 1 to 40 lowercase ASCII letters,
    /// digits, underscores or hyphens.
    pub fn validate_partner_id(id: &str) -> Result<()> {
        validate_id("partner_id", id)
    }

    /// Lists known partners in ID order without creating scopes or sessions.
    ///
    /// Partner backgrounds and notes can exist before the first conversation.
    /// A conversation scope can also survive an interrupted registration.
    ///
    /// # Errors
    /// Returns an error on cancellation or if either store cannot be read.
    pub fn list_partners(&self, cancel: &Cancel) -> Result<Vec<String>> {
        cancel.check()?;
        let mut partners = BTreeSet::new();
        let mut statement = self.db.prepare("SELECT partner_id FROM partner")?;
        for id in statement.query_map([], |row| row.get::<_, String>(0))? {
            cancel.check()?;
            partners.insert(id?);
        }
        for (name, _) in self.local_scopes(cancel)? {
            cancel.check()?;
            if let Some((kind, id)) = name.split_once('-')
                && matches!(kind, "partner" | "background" | "notes")
                && Self::validate_partner_id(id).is_ok()
            {
                partners.insert(id.to_owned());
            }
        }
        Ok(partners.into_iter().collect())
    }

    /// Checks for a stored conversation without registering a partner or session.
    ///
    /// # Errors
    /// Fails for malformed identifiers or a database read error.
    pub fn session_exists(&self, partner: &str, session: &str) -> Result<bool> {
        validate_ids(partner, session)?;
        Ok(self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM session WHERE partner_id = ? AND session_id = ?)",
            [partner, session],
            |row| row.get(0),
        )?)
    }

    fn stored_conversation(&self, partner: &str, session: &str) -> Result<Option<ConversationId>> {
        Ok(self
            .db
            .query_row(
                "SELECT conversation_id FROM session WHERE partner_id = ? AND session_id = ?",
                [partner, session],
                |row| row.get(0),
            )
            .optional()?)
    }

    fn session(
        &self,
        partner: &str,
        session: &str,
        cancel: &Cancel,
    ) -> Result<(ScopeId, ConversationId)> {
        cancel.check()?;
        let scope = if let Some(id) = self.scope(partner)? {
            id
        } else {
            let id = if self.shared {
                self.create_shared_scope(cancel)?
            } else {
                self.create_standalone_scope(&format!("partner-{partner}"), cancel)?
            };
            self.db.execute(
                "INSERT INTO partner(partner_id, scope_id) VALUES (?, ?)",
                params![partner, id],
            )?;
            id
        };
        // Persist the conversation before save because it participates in deduplication.
        if let Some(id) = self.stored_conversation(partner, session)? {
            return Ok((scope, id));
        }
        let id = ConversationId::from_bytes(*Uuid::new_v4().as_bytes());
        self.db.execute(
            "INSERT INTO session(partner_id, session_id, conversation_id) VALUES (?, ?, ?)",
            params![partner, session, id],
        )?;
        Ok((scope, id))
    }
}

fn background_name(scope: &BeliefScope) -> Result<String> {
    match scope {
        BeliefScope::Global => Ok("background".into()),
        BeliefScope::Partner(partner) => {
            validate_id("partner_id", partner)?;
            Ok(format!("background-{partner}"))
        }
    }
}

fn background_dedupe_key(text: &str, occurred_at: Option<i64>) -> String {
    format!(
        "background\0{}\0{}",
        occurred_at.map_or_else(String::new, |time| time.to_string()),
        text
    )
}

fn validate_ids(partner: &str, session: &str) -> Result<()> {
    validate_id("partner_id", partner)?;
    validate_id("session_id", session)
}

fn validate_distinct_partner(partner: &str, persona_name: &str) -> Result<()> {
    if partner == persona_name {
        return Err(Error::Invalid("partner_id"));
    }
    Ok(())
}

pub(crate) fn validate_id(field: &'static str, id: &str) -> Result<()> {
    if !(1..=40).contains(&id.len())
        || !id
            .bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-'))
    {
        return Err(Error::Invalid(field));
    }
    Ok(())
}

fn read_trace(row: &Row<'_>) -> rusqlite::Result<Trace> {
    Ok(Trace {
        trace_id: TraceId(row.get(0)?),
        partner_id: row.get(1)?,
        session_id: row.get(2)?,
        input_id: row.get(3)?,
        occurred_at: row.get(4)?,
        weight: row.get(5)?,
        reviewed_at: row.get(6)?,
    })
}
