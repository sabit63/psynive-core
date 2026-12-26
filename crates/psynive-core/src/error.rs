use std::{fmt, io};

/// A result from the persona store or its underlying memory store.
pub type Result<T> = std::result::Result<T, Error>;

/// Failures opening or using a persona.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// The underlying memory store rejected or could not complete the operation.
    Memory(memnive_core::Error),
    /// The persona database could not execute a statement or decode a row.
    Sqlite(rusqlite::Error),
    /// Structured input or persisted data could not be encoded or decoded.
    Json(serde_json::Error),
    /// Filesystem access to the persona failed.
    Io(io::Error),
    /// The named input or setting violates a constraint.
    Invalid(&'static str),
    /// The database version does not match the requested storage mode.
    UnsupportedSchema {
        /// Version read from the database.
        found: i32,
        /// Version required by the caller's storage mode.
        expected: i32,
    },
    /// No registered partner scope exists for the operation.
    UnknownPartner,
    /// The input is unknown or does not belong to the requested partner.
    UnknownInput,
    /// The requested original was marked for forgetting.
    Forgotten,
    /// The current deletion plan differs from the preview.
    ForgetChanged,
    /// A different immutable seed has already been imported.
    SeedMismatch,
    /// The requested persona ID has no directory entry.
    PersonaMissing,
    /// Reset was requested through a symbolic link.
    PersonaSymlink,
    /// The persona has no imported seed.
    SeedMissing,
    /// The required `memory.db` is absent or empty.
    MemoryMissing,
    /// A referenced utterance could not be recovered from its scope.
    UtteranceMissing,
    /// The prepared request exceeds the generator budget before any call.
    ConsolidationInputTooLarge {
        /// Size of the prepared request in bytes.
        required_bytes: usize,
        /// Maximum input size accepted by the generator.
        limit_bytes: u32,
    },
    /// Another worker holds the learning reservation.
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
    /// Returns whether the memory operation stopped due to cancellation.
    pub fn is_cancelled(&self) -> bool {
        matches!(self, Self::Memory(memnive_core::Error::Cancelled))
    }

    /// Another process has the memory store of this persona open.
    pub fn is_in_use(&self) -> bool {
        matches!(self, Self::Memory(memnive_core::Error::InUse))
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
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
