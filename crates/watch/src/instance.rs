//! Single-instance runtime lockfile guard preventing duplicate daemons.

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::error::WatchError;

/// Guard holding an exclusive non-blocking OS lock on the runtime lockfile.
#[derive(Debug)]
pub struct InstanceLock {
    path: PathBuf,
    file: File,
}

impl InstanceLock {
    /// Attempt to acquire an exclusive lock at `path`.
    ///
    /// Returns [`WatchError::AlreadyRunning`] if another process holds the lock.
    pub fn acquire(path: &Path) -> Result<Self, WatchError> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|source| WatchError::LockIo {
                path: parent.to_path_buf(),
                source,
            })?;
        }
        let mut file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(path)
            .map_err(|source| WatchError::LockIo {
                path: path.to_path_buf(),
                source,
            })?;

        match file.try_lock() {
            Ok(()) => {
                let _ = file.set_len(0);
                let _ = writeln!(file, "{}", std::process::id());
                let _ = file.flush();
                Ok(Self {
                    path: path.to_path_buf(),
                    file,
                })
            }
            Err(TryLockError::WouldBlock) => Err(WatchError::AlreadyRunning(path.to_path_buf())),
            Err(TryLockError::Error(source)) => Err(WatchError::LockIo {
                path: path.to_path_buf(),
                source,
            }),
        }
    }

    /// Return the path of the held lockfile.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for InstanceLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}
