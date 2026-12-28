//! Append-only JSONL undo journal with batch rollback and automatic rotation.

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::config::state_dir;
use crate::error::CoreError;
use crate::traits::FsAdapter;

/// Default maximum number of batches retained in the undo journal.
pub const DEFAULT_MAX_BATCHES: usize = 100;
/// Default maximum journal size in bytes (5 MiB) before oldest batches are pruned.
pub const DEFAULT_MAX_BYTES: u64 = 5 * 1024 * 1024;

/// A single recorded move in `journal.jsonl`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JournalEntry {
    /// Batch identifier shared by all moves executed in the same sweep.
    pub batch_id: String,
    /// Unix timestamp in seconds when the move executed.
    pub ts: u64,
    /// Original file path before moving.
    pub src: PathBuf,
    /// Destination path after moving.
    pub dst: PathBuf,
    /// Size of the moved file in bytes.
    pub size: u64,
}

/// Group of journal entries belonging to the same sweep batch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct JournalBatch {
    /// Batch identifier.
    pub batch_id: String,
    /// Unix timestamp in seconds of the batch.
    pub ts: u64,
    /// Moves recorded in execution order.
    pub entries: Vec<JournalEntry>,
}

/// Outcome of rolling back a batch via [`undo_batch`] or [`undo_latest`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct UndoReport {
    /// Batch identifier that was undone.
    pub batch_id: String,
    /// Number of files restored to their original paths.
    pub restored: usize,
    /// Files skipped because the destination was missing or the original path was occupied.
    pub skipped: Vec<String>,
    /// Files that failed to restore due to I/O errors.
    pub failed: Vec<String>,
}

/// Default OS-appropriate path to `journal.jsonl`.
pub fn journal_path() -> PathBuf {
    state_dir().join("journal.jsonl")
}

/// Generate a monotonic-friendly UTC-style batch ID from `now` (e.g. `batch-1798438500-001`).
pub fn make_batch_id(now: SystemTime, seq: u64) -> String {
    let ts = now.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    format!("batch-{ts}-{seq:03}")
}

/// Append executed move entries to `path` and rotate if size/batch limits are exceeded.
pub fn append_entries(
    path: &Path,
    entries: &[JournalEntry],
    max_batches: usize,
    max_bytes: u64,
) -> Result<(), CoreError> {
    if entries.is_empty() {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|source| CoreError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }

    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|source| CoreError::Io {
            path: path.to_path_buf(),
            source,
        })?;

    for entry in entries {
        let line = serde_json::to_string(entry)?;
        writeln!(file, "{line}").map_err(|source| CoreError::Io {
            path: path.to_path_buf(),
            source,
        })?;
    }
    file.flush().map_err(|source| CoreError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    drop(file);

    rotate_if_needed(path, max_batches, max_bytes)?;
    Ok(())
}

/// Read all recorded journal batches in chronological order (oldest first).
pub fn read_batches(path: &Path) -> Result<Vec<JournalBatch>, CoreError> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    let file = fs::File::open(path).map_err(|source| CoreError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let reader = BufReader::new(file);

    let mut order: Vec<String> = Vec::new();
    let mut map: BTreeMap<String, JournalBatch> = BTreeMap::new();

    for line in reader.lines() {
        let line = line.map_err(|source| CoreError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let entry: JournalEntry = serde_json::from_str(trimmed)?;
        if let Some(batch) = map.get_mut(&entry.batch_id) {
            batch.entries.push(entry);
        } else {
            let id = entry.batch_id.clone();
            order.push(id.clone());
            map.insert(
                id.clone(),
                JournalBatch {
                    batch_id: id,
                    ts: entry.ts,
                    entries: vec![entry],
                },
            );
        }
    }

    Ok(order.into_iter().filter_map(|id| map.remove(&id)).collect())
}

/// Undo the most recent batch in `journal_path` using `fs`, removing it from the journal afterward.
pub fn undo_latest(
    journal_path: &Path,
    fs: &dyn FsAdapter,
    dry_run: bool,
) -> Result<UndoReport, CoreError> {
    let batches = read_batches(journal_path)?;
    let latest = batches
        .last()
        .ok_or_else(|| CoreError::BatchNotFound("journal is empty".to_string()))?;
    let target_id = latest.batch_id.clone();
    undo_batch(journal_path, &target_id, fs, dry_run)
}

/// Undo a specific batch ID in reverse order, refusing to overwrite existing files at `src`.
pub fn undo_batch(
    journal_path: &Path,
    batch_id: &str,
    fs: &dyn FsAdapter,
    dry_run: bool,
) -> Result<UndoReport, CoreError> {
    let batches = read_batches(journal_path)?;
    let target = batches
        .iter()
        .find(|b| b.batch_id == batch_id)
        .ok_or_else(|| CoreError::BatchNotFound(batch_id.to_string()))?;

    let mut report = UndoReport {
        batch_id: batch_id.to_string(),
        ..UndoReport::default()
    };

    for entry in target.entries.iter().rev() {
        if !fs.exists(&entry.dst) {
            report
                .skipped
                .push(format!("missing moved file: {}", entry.dst.display()));
            continue;
        }
        if fs.exists(&entry.src) {
            report.skipped.push(format!(
                "source path already occupied: {}",
                entry.src.display()
            ));
            continue;
        }
        if dry_run {
            report.restored += 1;
            continue;
        }
        if let Some(parent) = entry.src.parent() {
            if let Err(err) = fs.create_dir_all(parent) {
                report
                    .failed
                    .push(format!("failed to create {}: {err}", parent.display()));
                continue;
            }
        }
        let move_res = fs
            .rename(&entry.dst, &entry.src)
            .or_else(|_| fs.copy_and_remove(&entry.dst, &entry.src));
        match move_res {
            Ok(()) => report.restored += 1,
            Err(err) => report.failed.push(format!(
                "failed to restore {} -> {}: {err}",
                entry.dst.display(),
                entry.src.display()
            )),
        }
    }

    if !dry_run && report.failed.is_empty() {
        let remaining: Vec<&JournalBatch> =
            batches.iter().filter(|b| b.batch_id != batch_id).collect();
        rewrite_batches(journal_path, &remaining)?;
    }

    Ok(report)
}

fn rotate_if_needed(path: &Path, max_batches: usize, max_bytes: u64) -> Result<(), CoreError> {
    let size = fs::metadata(path)
        .map_err(|source| CoreError::Io {
            path: path.to_path_buf(),
            source,
        })?
        .len();
    let batches = read_batches(path)?;
    if batches.len() <= max_batches && size <= max_bytes {
        return Ok(());
    }

    let keep_from = batches.len().saturating_sub(max_batches);
    let mut kept: Vec<&JournalBatch> = batches[keep_from..].iter().collect();

    // Trim oldest batches further if still over the byte limit (always keep at least the latest batch).
    while kept.len() > 1 {
        let estimated: usize = kept
            .iter()
            .flat_map(|b| &b.entries)
            .map(|e| serde_json::to_string(e).map(|s| s.len() + 1).unwrap_or(0))
            .sum();
        if estimated as u64 <= max_bytes {
            break;
        }
        kept.remove(0);
    }

    rewrite_batches(path, &kept)
}

fn rewrite_batches(path: &Path, batches: &[&JournalBatch]) -> Result<(), CoreError> {
    let tmp = path.with_extension("jsonl.tmp");
    let mut file = fs::File::create(&tmp).map_err(|source| CoreError::Io {
        path: tmp.clone(),
        source,
    })?;
    for batch in batches {
        for entry in &batch.entries {
            let line = serde_json::to_string(entry)?;
            writeln!(file, "{line}").map_err(|source| CoreError::Io {
                path: tmp.clone(),
                source,
            })?;
        }
    }
    file.sync_all().map_err(|source| CoreError::Io {
        path: tmp.clone(),
        source,
    })?;
    drop(file);
    fs::rename(&tmp, path).map_err(|source| CoreError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    Ok(())
}
