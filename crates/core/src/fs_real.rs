//! Real OS implementations of [`Clock`] and [`FsAdapter`] for Linux and Windows.

use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::Path;
use std::time::SystemTime;

use crate::traits::{Clock, DirEntryMeta, FsAdapter};

/// System wall-clock implementation of [`Clock`].
#[derive(Debug, Default, Clone, Copy)]
pub struct RealClock;

impl Clock for RealClock {
    fn now(&self) -> SystemTime {
        SystemTime::now()
    }
}

/// Standard-library OS filesystem implementation of [`FsAdapter`].
///
/// Uses `symlink_metadata` so symlinks/reparse points are never silently followed,
/// probes non-blocking exclusive locks on Windows/Unix without spawning subprocesses,
/// and performs `copy + sync_all + atomic rename + remove` on cross-device moves.
#[derive(Debug, Default, Clone, Copy)]
pub struct StdFsAdapter;

impl FsAdapter for StdFsAdapter {
    fn list_dir(&self, dir: &Path) -> io::Result<Vec<DirEntryMeta>> {
        let mut entries = Vec::new();
        for item in fs::read_dir(dir)? {
            let item = item?;
            let path = item.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            entries.push(meta_from_std(path, &meta));
        }
        Ok(entries)
    }

    fn stat(&self, path: &Path) -> io::Result<DirEntryMeta> {
        let meta = fs::symlink_metadata(path)?;
        Ok(meta_from_std(path.to_path_buf(), &meta))
    }

    fn is_locked(&self, path: &Path) -> bool {
        check_file_locked(path)
    }

    fn create_dir_all(&self, dir: &Path) -> io::Result<()> {
        fs::create_dir_all(dir)
    }

    fn rename(&self, src: &Path, dst: &Path) -> io::Result<()> {
        fs::rename(src, dst)
    }

    fn copy_and_remove(&self, src: &Path, dst: &Path) -> io::Result<()> {
        let tmp_name = format!(
            ".{}.filesortify.tmp",
            dst.file_name()
                .map_or_else(|| "part".to_string(), |n| n.to_string_lossy().into_owned(),)
        );
        let tmp_dst = dst.with_file_name(tmp_name);

        let mut src_file = File::open(src)?;
        let mut dst_file = File::create(&tmp_dst)?;
        if let Err(err) = io::copy(&mut src_file, &mut dst_file) {
            let _ = fs::remove_file(&tmp_dst);
            return Err(err);
        }
        if let Err(err) = dst_file.sync_all() {
            let _ = fs::remove_file(&tmp_dst);
            return Err(err);
        }
        drop(dst_file);
        drop(src_file);

        if let Err(err) = fs::rename(&tmp_dst, dst) {
            let _ = fs::remove_file(&tmp_dst);
            return Err(err);
        }
        fs::remove_file(src)
    }

    fn exists(&self, path: &Path) -> bool {
        fs::symlink_metadata(path).is_ok()
    }
}

fn meta_from_std(path: std::path::PathBuf, meta: &fs::Metadata) -> DirEntryMeta {
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let ft = meta.file_type();
    DirEntryMeta {
        path,
        file_name,
        is_file: ft.is_file(),
        is_dir: ft.is_dir(),
        is_symlink: ft.is_symlink(),
        size: meta.len(),
        mtime: meta.modified().unwrap_or(SystemTime::UNIX_EPOCH),
    }
}

#[cfg(windows)]
fn check_file_locked(path: &Path) -> bool {
    use std::os::windows::fs::OpenOptionsExt;
    match OpenOptions::new().read(true).share_mode(0).open(path) {
        Ok(_) => false,
        Err(err) => matches!(err.raw_os_error(), Some(32 | 33)), // ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION
    }
}

#[cfg(unix)]
fn check_file_locked(path: &Path) -> bool {
    use std::fs::TryLockError;
    let Ok(file) = OpenOptions::new().read(true).open(path) else {
        return matches!(
            OpenOptions::new()
                .read(true)
                .open(path)
                .err()
                .and_then(|e| e.raw_os_error()),
            Some(16 | 26) // EBUSY | ETXTBSY
        );
    };
    match file.try_lock() {
        Ok(()) => {
            let _ = file.unlock();
            false
        }
        Err(TryLockError::WouldBlock) => true,
        Err(TryLockError::Error(_)) => false,
    }
}

#[cfg(not(any(unix, windows)))]
fn check_file_locked(_path: &Path) -> bool {
    false
}
