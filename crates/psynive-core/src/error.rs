use std::{fmt, io};

/// A result from the persona store or its underlying memory store.
pub type Result<T> = std::result::Result<T, Error>;

/// Failures opening or using a persona.
#[derive(Debug)]
pub enum Error {
    Memory(memnive_core::Error),
    Sqlite(rusqlite::Error),
    Json(serde_json::Error),
    Io(io::Error),
    Invalid(&'static str),
    UnsupportedSchema {
        found: i32,
        expected: i32,
    },
    UnknownPartner,
    UnknownInput,
    Forgotten,
    /// The current deletion plan differs from the preview.
    ForgetChanged,
    /// Notes cannot be saved during forgetting.
    ForgetActive,
    /// The next partner message resumes normal recording.
    ForgetEnding,
    InvalidConfirmation,
    /// Execution failed and may have partially deleted records.
    ForgetFailed(Box<Error>),
    SeedMismatch,
    PersonaMissing,
    PersonaSymlink,
    SeedMissing,
    MemoryMissing,
    UtteranceMissing,
    ConsolidationInputTooLarge {
        required_bytes: usize,
        limit_bytes: u32,
    },
    ReflectionInputTooLarge,
    Leased,
    /// A model may already have run. Retrying the entire step is unsafe.
    CommitInUse,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Memory(e) => write!(f, "memory store error: {e}"),
            Self::Sqlite(e) => write!(f, "persona database error: {e}"),
            Self::Json(e) => write!(f, "JSON error: {e}"),
            Self::Io(e) => write!(f, "persona directory error: {e}"),
            Self::Invalid(field) => write!(f, "invalid {field}"),
            Self::UnsupportedSchema { found, expected } => write!(
                f,
                "unsupported persona schema version {found}, expected {expected}"
            ),
            Self::UnknownPartner => f.write_str("unknown partner"),
            Self::UnknownInput => f.write_str("unknown input for partner"),
            Self::ForgetChanged => f.write_str("forget plan changed since preview"),
            Self::ForgetActive => f.write_str("forgetting is in progress"),
            Self::ForgetEnding => f.write_str("forgetting ended on this turn"),
            Self::InvalidConfirmation => f.write_str("invalid or expired forget confirmation"),
            Self::ForgetFailed(e) => write!(f, "forgetting may have partially completed: {e}"),
            Self::Forgotten => f.write_str("input has been forgotten"),
            Self::SeedMismatch => f.write_str("a different seed is already registered"),
            Self::PersonaMissing => f.write_str("no persona exists for this ID"),
            Self::PersonaSymlink => f.write_str(
                "cannot reset a symlinked persona. Remove the link or reset the target directly",
            ),
            Self::SeedMissing => f.write_str("no seed has been imported"),
            Self::MemoryMissing => {
                f.write_str("memory.db is missing or empty, so the persona directory is incomplete")
            }
            Self::Leased => f.write_str("another worker holds the learning lease"),
            Self::CommitInUse => {
                f.write_str("memory store still in use while committing learning result")
            }
            Self::ReflectionInputTooLarge => {
                f.write_str("reflection input exceeds the generator byte limit")
            }
            Self::ConsolidationInputTooLarge {
                required_bytes,
                limit_bytes,
            } => write!(
                f,
                "consolidation input needs {required_bytes} bytes, above the generator limit of {limit_bytes} bytes; no model was called"
            ),
            Self::UtteranceMissing => f.write_str("utterance not found in partner scope"),
        }
    }
}

impl Error {
    /// Another process has the memory store of this persona open.
    pub fn is_in_use(&self) -> bool {
        matches!(self, Self::Memory(memnive_core::Error::InUse))
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::ForgetFailed(e) => Some(e),
            Self::Memory(e) => Some(e),
            Self::Sqlite(e) => Some(e),
            Self::Json(e) => Some(e),
            Self::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<memnive_core::Error> for Error {
    fn from(error: memnive_core::Error) -> Self {
        Self::Memory(error)
    }
}

impl From<rusqlite::Error> for Error {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sqlite(error)
    }
}

impl From<serde_json::Error> for Error {
    fn from(error: serde_json::Error) -> Self {
        Self::Json(error)
    }
}
