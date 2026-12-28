//! Deterministic fake clock and in-memory filesystem for instant, sleep-free tests.

use std::collections::{BTreeMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use crate::traits::{Clock, DirEntryMeta, FsAdapter};

/// Manually advanceable clock for deterministic tests.
#[derive(Debug, Clone)]
pub struct FakeClock {
    now: Arc<Mutex<SystemTime>>,
}

impl FakeClock {
    /// Create a clock fixed at `start`.
    pub fn new(start: SystemTime) -> Self {
        Self {
            now: Arc::new(Mutex::new(start)),
        }
    }

    /// Advance the clock by `delta`.
    pub fn advance(&self, delta: Duration) {
        let mut guard = self.now.lock().expect("fake clock poisoned");
        *guard += delta;
    }

    /// Set the clock to an exact timestamp.
    pub fn set(&self, time: SystemTime) {
        let mut guard = self.now.lock().expect("fake clock poisoned");
        *guard = time;
    }
}

impl Clock for FakeClock {
    fn now(&self) -> SystemTime {
        *self.now.lock().expect("fake clock poisoned")
    }
}

#[derive(Debug, Default)]
struct MemState {
    files: BTreeMap<PathBuf, DirEntryMeta>,
    dirs: HashSet<PathBuf>,
    locked: HashSet<PathBuf>,
    cross_device_paths: HashSet<PathBuf>,
    created_dirs: Vec<PathBuf>,
    copy_fallbacks: usize,
}

/// Thread-safe in-memory [`FsAdapter`] supporting simulated locks and `EXDEV` cross-device errors.
#[derive(Debug, Clone, Default)]
pub struct InMemoryFs {
    state: Arc<Mutex<MemState>>,
}

impl InMemoryFs {
    /// Create an empty in-memory filesystem.
    pub fn new() -> Self {
        Self::default()
    }

    /// Insert or overwrite a regular file entry.
    pub fn add_file(&self, path: impl Into<PathBuf>, size: u64, mtime: SystemTime) {
        let path = path.into();
        let file_name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let mut state = self.state.lock().expect("memfs poisoned");
        if let Some(parent) = path.parent() {
            state.dirs.insert(parent.to_path_buf());
        }
        state.files.insert(
            path.clone(),
            DirEntryMeta {
                path,
                file_name,
                is_file: true,
                is_dir: false,
                is_symlink: false,
                size,
                mtime,
            },
        );
    }

    /// Insert a symlink entry.
    pub fn add_symlink(&self, path: impl Into<PathBuf>, mtime: SystemTime) {
        let path = path.into();
        let file_name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let mut state = self.state.lock().expect("memfs poisoned");
        if let Some(parent) = path.parent() {
            state.dirs.insert(parent.to_path_buf());
        }
        state.files.insert(
            path.clone(),
            DirEntryMeta {
                path,
                file_name,
                is_file: false,
                is_dir: false,
                is_symlink: true,
                size: 0,
                mtime,
            },
        );
    }

    /// Mark or unmark a file as locked.
    pub fn set_locked(&self, path: impl Into<PathBuf>, locked: bool) {
        let mut state = self.state.lock().expect("memfs poisoned");
        let path = path.into();
        if locked {
            state.locked.insert(path);
        } else {
            state.locked.remove(&path);
        }
    }

    /// Force `rename` on `src` to fail with `EXDEV` (18) to exercise copy-and-remove fallback.
    pub fn set_cross_device(&self, src: impl Into<PathBuf>) {
        self.state
            .lock()
            .expect("memfs poisoned")
            .cross_device_paths
            .insert(src.into());
    }

    /// Return how many times `copy_and_remove` was invoked.
    pub fn copy_fallback_count(&self) -> usize {
        self.state.lock().expect("memfs poisoned").copy_fallbacks
    }

    /// Return all directories created via `create_dir_all`.
    pub fn created_dirs(&self) -> Vec<PathBuf> {
        self.state
            .lock()
            .expect("memfs poisoned")
            .created_dirs
            .clone()
    }
}

impl FsAdapter for InMemoryFs {
    fn list_dir(&self, dir: &Path) -> io::Result<Vec<DirEntryMeta>> {
        let state = self.state.lock().expect("memfs poisoned");
        let mut out = Vec::new();
        for (path, meta) in &state.files {
            if path.parent() == Some(dir) {
                out.push(meta.clone());
            }
        }
        for d in &state.dirs {
            if d != dir && d.parent() == Some(dir) {
                out.push(DirEntryMeta {
                    path: d.clone(),
                    file_name: d
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                    is_file: false,
                    is_dir: true,
                    is_symlink: false,
                    size: 0,
                    mtime: SystemTime::UNIX_EPOCH,
                });
            }
        }
        Ok(out)
    }

    fn stat(&self, path: &Path) -> io::Result<DirEntryMeta> {
        let state = self.state.lock().expect("memfs poisoned");
        state
            .files
            .get(path)
            .cloned()
            .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
    }

    fn is_locked(&self, path: &Path) -> bool {
        self.state
            .lock()
            .expect("memfs poisoned")
            .locked
            .contains(path)
    }

    fn create_dir_all(&self, dir: &Path) -> io::Result<()> {
        let mut state = self.state.lock().expect("memfs poisoned");
        state.dirs.insert(dir.to_path_buf());
        state.created_dirs.push(dir.to_path_buf());
        Ok(())
    }

    fn rename(&self, src: &Path, dst: &Path) -> io::Result<()> {
        let mut state = self.state.lock().expect("memfs poisoned");
        if state.cross_device_paths.contains(src) {
            return Err(io::Error::from_raw_os_error(18));
        }
        let mut entry = state
            .files
            .remove(src)
            .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
        entry.path = dst.to_path_buf();
        entry.file_name = dst
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if let Some(parent) = dst.parent() {
            state.dirs.insert(parent.to_path_buf());
        }
        state.files.insert(dst.to_path_buf(), entry);
        Ok(())
    }

    fn copy_and_remove(&self, src: &Path, dst: &Path) -> io::Result<()> {
        let mut state = self.state.lock().expect("memfs poisoned");
        state.copy_fallbacks += 1;
        let mut entry = state
            .files
            .remove(src)
            .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
        entry.path = dst.to_path_buf();
        entry.file_name = dst
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if let Some(parent) = dst.parent() {
            state.dirs.insert(parent.to_path_buf());
        }
        state.files.insert(dst.to_path_buf(), entry);
        Ok(())
    }

    fn exists(&self, path: &Path) -> bool {
        let state = self.state.lock().expect("memfs poisoned");
        state.files.contains_key(path) || state.dirs.contains(path)
    }
}
