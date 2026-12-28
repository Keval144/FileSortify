//! Side-effect abstraction traits for deterministic, sleep-free testing.

use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Metadata for a single directory entry returned by [`FsAdapter`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirEntryMeta {
    /// Full path to the entry.
    pub path: PathBuf,
    /// File name component (non-UTF-8 entries are represented lossily for diagnostics).
    pub file_name: String,
    /// Whether the entry is a regular file.
    pub is_file: bool,
    /// Whether the entry is a directory.
    pub is_dir: bool,
    /// Whether the entry is a symlink or reparse point.
    pub is_symlink: bool,
    /// Entry size in bytes.
    pub size: u64,
    /// Last modification timestamp.
    pub mtime: SystemTime,
}

/// Abstract wall clock injected into planner, executor, and watchdog.
pub trait Clock: Send + Sync {
    /// Return the current time.
    fn now(&self) -> SystemTime;
}

/// Abstract filesystem adapter injected into executor and watchdog.
pub trait FsAdapter: Send + Sync {
    /// List direct children of `dir` without recursing.
    fn list_dir(&self, dir: &Path) -> io::Result<Vec<DirEntryMeta>>;
    /// Retrieve non-following metadata (`symlink_metadata`) for `path`.
    fn stat(&self, path: &Path) -> io::Result<DirEntryMeta>;
    /// Return `true` if `path` appears to be locked or actively held open for writing.
    fn is_locked(&self, path: &Path) -> bool;
    /// Create `dir` and any missing parent directories.
    fn create_dir_all(&self, dir: &Path) -> io::Result<()>;
    /// Attempt an atomic rename from `src` to `dst`.
    fn rename(&self, src: &Path, dst: &Path) -> io::Result<()>;
    /// Cross-device move fallback: copy to `dst`, flush, and remove `src`.
    fn copy_and_remove(&self, src: &Path, dst: &Path) -> io::Result<()>;
    /// Return `true` if `path` currently exists.
    fn exists(&self, path: &Path) -> bool;
}
