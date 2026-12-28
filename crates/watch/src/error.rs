//! Error types for `filesortify-watch`.

use std::io;
use std::path::PathBuf;

use thiserror::Error;

/// Errors produced by the watchdog daemon and single-instance lock.
#[derive(Debug, Error)]
pub enum WatchError {
    /// Core planning, config, or execution error.
    #[error(transparent)]
    Core(#[from] filesortify_core::CoreError),

    /// Another `FileSortify` daemon instance already holds the runtime lock.
    #[error("another FileSortify watch instance is already running (lock: {0})")]
    AlreadyRunning(PathBuf),

    /// Failed to acquire or create the single-instance lockfile.
    #[error("lockfile error at {path}: {source}")]
    LockIo {
        /// Lockfile path.
        path: PathBuf,
        /// Underlying OS error.
        #[source]
        source: io::Error,
    },

    /// OS file-watcher initialization failure (caller may fall back to `timer` mode).
    #[error("OS watcher error: {0}")]
    Notify(#[from] notify::Error),
}
