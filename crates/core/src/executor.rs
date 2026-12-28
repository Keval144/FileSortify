//! Safe executor for [`SortPlan`] using [`FsAdapter`] and [`Clock`].

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::UNIX_EPOCH;

use serde::Serialize;

use crate::error::CoreError;
use crate::journal::{
    append_entries, make_batch_id, JournalEntry, DEFAULT_MAX_BATCHES, DEFAULT_MAX_BYTES,
};
use crate::planner::SortPlan;
use crate::traits::{Clock, FsAdapter};

static BATCH_SEQ: AtomicU64 = AtomicU64::new(1);

/// Result of attempting a single planned move.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MoveOutcome {
    /// Source path.
    pub src: PathBuf,
    /// Destination path.
    pub dst: PathBuf,
    /// Matched category folder.
    pub category: String,
    /// Whether this move used the cross-device copy-and-remove fallback.
    pub used_cross_device_fallback: bool,
}

/// Failure details for a move that could not be completed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MoveFailure {
    /// Source path.
    pub src: PathBuf,
    /// Intended destination path.
    pub dst: PathBuf,
    /// Human-readable error message.
    pub error: String,
}

/// Summary of executing a [`SortPlan`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ExecutionReport {
    /// Batch ID recorded in the journal (present when at least one real move succeeded).
    pub batch_id: Option<String>,
    /// Whether execution ran in dry-run mode.
    pub dry_run: bool,
    /// Moves that succeeded (or would succeed under `--dry-run`).
    pub moved: Vec<MoveOutcome>,
    /// Moves that failed without aborting the entire batch.
    pub failed: Vec<MoveFailure>,
    /// Entries skipped during planning.
    pub skipped_count: usize,
}

/// Execute a [`SortPlan`] using the injected [`FsAdapter`] and [`Clock`].
///
/// Destination directories are created lazily only when a real move targets them.
/// When `journal_path` is `Some` and `dry_run` is `false`, all succeeded moves are
/// appended atomically to the undo journal.
pub fn execute_plan(
    plan: &SortPlan,
    fs: &dyn FsAdapter,
    clock: &dyn Clock,
    dry_run: bool,
    journal_path: Option<&Path>,
) -> Result<ExecutionReport, CoreError> {
    let mut report = ExecutionReport {
        dry_run,
        skipped_count: plan.skipped.len(),
        ..ExecutionReport::default()
    };

    if plan.moves.is_empty() {
        return Ok(report);
    }

    let now = clock.now();
    let ts = now.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    let batch_id = make_batch_id(now, BATCH_SEQ.fetch_add(1, Ordering::Relaxed));

    let mut created_dirs: HashSet<PathBuf> = HashSet::new();
    let mut journal_entries: Vec<JournalEntry> = Vec::new();

    for mv in &plan.moves {
        if dry_run {
            report.moved.push(MoveOutcome {
                src: mv.src.clone(),
                dst: mv.dst.clone(),
                category: mv.category.clone(),
                used_cross_device_fallback: false,
            });
            continue;
        }

        // Guard against a race where the destination appeared after planning.
        if fs.exists(&mv.dst) {
            report.failed.push(MoveFailure {
                src: mv.src.clone(),
                dst: mv.dst.clone(),
                error: "destination appeared before move".to_string(),
            });
            continue;
        }

        if let Some(parent) = mv.dst.parent() {
            if !created_dirs.contains(parent) {
                if let Err(err) = fs.create_dir_all(parent) {
                    report.failed.push(MoveFailure {
                        src: mv.src.clone(),
                        dst: mv.dst.clone(),
                        error: format!("failed to create directory {}: {err}", parent.display()),
                    });
                    continue;
                }
                created_dirs.insert(parent.to_path_buf());
            }
        }

        let used_fallback = match fs.rename(&mv.src, &mv.dst) {
            Ok(()) => false,
            Err(rename_err) => {
                if is_cross_device_error(&rename_err) {
                    match fs.copy_and_remove(&mv.src, &mv.dst) {
                        Ok(()) => true,
                        Err(copy_err) => {
                            report.failed.push(MoveFailure {
                                src: mv.src.clone(),
                                dst: mv.dst.clone(),
                                error: format!(
                                    "cross-device fallback failed after rename error ({rename_err}): {copy_err}"
                                ),
                            });
                            continue;
                        }
                    }
                } else {
                    report.failed.push(MoveFailure {
                        src: mv.src.clone(),
                        dst: mv.dst.clone(),
                        error: rename_err.to_string(),
                    });
                    continue;
                }
            }
        };

        report.moved.push(MoveOutcome {
            src: mv.src.clone(),
            dst: mv.dst.clone(),
            category: mv.category.clone(),
            used_cross_device_fallback: used_fallback,
        });

        journal_entries.push(JournalEntry {
            batch_id: batch_id.clone(),
            ts,
            src: mv.src.clone(),
            dst: mv.dst.clone(),
            size: mv.size,
        });
    }

    if !dry_run && !journal_entries.is_empty() {
        report.batch_id = Some(batch_id);
        if let Some(path) = journal_path {
            append_entries(
                path,
                &journal_entries,
                DEFAULT_MAX_BATCHES,
                DEFAULT_MAX_BYTES,
            )?;
        }
    }

    Ok(report)
}

/// Detect cross-device link / rename errors on Unix (`EXDEV = 18`) and Windows (`ERROR_NOT_SAME_DEVICE = 17`).
pub fn is_cross_device_error(err: &std::io::Error) -> bool {
    matches!(err.raw_os_error(), Some(17 | 18))
}
