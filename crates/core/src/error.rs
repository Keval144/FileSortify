//! Error types returned by `filesortify-core`.

use std::io;
use std::path::PathBuf;

use thiserror::Error;

/// Errors produced while loading configuration, compiling rules, executing moves, or reading the undo journal.
#[derive(Debug, Error)]
pub enum CoreError {
    /// Failed to read or write a file on disk.
    #[error("I/O error at {path}: {source}")]
    Io {
        /// Path associated with the I/O failure.
        path: PathBuf,
        /// Underlying OS error.
        #[source]
        source: io::Error,
    },

    /// Failed to parse TOML configuration.
    #[error("failed to parse config {path}: {source}")]
    ConfigParse {
        /// Path of the TOML config file.
        path: PathBuf,
        /// Underlying TOML parser error.
        #[source]
        source: toml::de::Error,
    },

    /// Configuration failed semantic validation.
    #[error("invalid configuration: {0}")]
    InvalidConfig(String),

    /// Duration string could not be parsed or violated constraints.
    #[error("invalid duration {input:?}: {reason}")]
    InvalidDuration {
        /// Raw duration input string.
        input: String,
        /// Human-readable reason it was rejected.
        reason: &'static str,
    },

    /// Ignore glob pattern failed validation.
    #[error("invalid glob pattern {pattern:?}: pattern cannot be empty")]
    InvalidGlob {
        /// Raw glob pattern string.
        pattern: String,
    },

    /// Journal JSON line could not be serialized or parsed.
    #[error("journal serialization error: {0}")]
    JournalJson(#[from] serde_json::Error),

    /// Requested undo batch ID was not found in the journal.
    #[error("undo batch not found: {0}")]
    BatchNotFound(String),
}
