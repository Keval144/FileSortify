//! Pure, deterministic sort planner (`plan_sort`) with zero filesystem or clock I/O.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::Serialize;

use crate::config::{Config, ConflictStrategy};
use crate::rules::{is_windows_reserved_name, split_stem_and_ext, MatchOutcome, RuleSet};
use crate::traits::DirEntryMeta;

/// Lightweight fingerprint used to detect files still being written across ticks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileFingerprint {
    /// File size in bytes when last observed.
    pub size: u64,
    /// Modification timestamp when last observed.
    pub mtime: SystemTime,
}

/// Tracks `(size, mtime)` between sweeps so slow or paused downloads remain untouched until stable.
#[derive(Debug, Default, Clone)]
pub struct StabilityTracker {
    snapshots: HashMap<PathBuf, FileFingerprint>,
}

impl StabilityTracker {
    /// Create an empty tracker.
    pub fn new() -> Self {
        Self::default()
    }

    /// Return `true` if `entry` was already observed with the exact same `(size, mtime)`.
    pub fn is_stable(&self, entry: &DirEntryMeta) -> bool {
        let current = FileFingerprint {
            size: entry.size,
            mtime: entry.mtime,
        };
        self.snapshots.get(&entry.path) == Some(&current)
    }

    /// Record the current `(size, mtime)` snapshot for `entry`.
    pub fn record(&mut self, entry: &DirEntryMeta) {
        self.snapshots.insert(
            entry.path.clone(),
            FileFingerprint {
                size: entry.size,
                mtime: entry.mtime,
            },
        );
    }

    /// Remove a path from tracking (e.g. after a successful move or deletion).
    pub fn remove(&mut self, path: &Path) {
        self.snapshots.remove(path);
    }

    /// Retain only paths still present in the provided predicate.
    pub fn retain_paths(&mut self, mut keep: impl FnMut(&Path) -> bool) {
        self.snapshots.retain(|p, _| keep(p));
    }

    /// Number of tracked pending files.
    pub fn len(&self) -> usize {
        self.snapshots.len()
    }

    /// Whether the tracker holds no pending files.
    pub fn is_empty(&self) -> bool {
        self.snapshots.is_empty()
    }
}

/// Case-aware index of destination paths already occupied on disk or claimed within the current plan.
#[derive(Debug, Clone)]
pub struct DestIndex {
    case_insensitive: bool,
    occupied: HashSet<String>,
}

impl DestIndex {
    /// Create an empty destination index.
    pub fn new(case_insensitive: bool) -> Self {
        Self {
            case_insensitive,
            occupied: HashSet::new(),
        }
    }

    /// Seed the index with existing destination paths.
    pub fn from_paths(case_insensitive: bool, paths: impl IntoIterator<Item = PathBuf>) -> Self {
        let mut idx = Self::new(case_insensitive);
        for p in paths {
            idx.insert(&p);
        }
        idx
    }

    fn key(&self, path: &Path) -> String {
        let raw = path.to_string_lossy().replace('\\', "/");
        if self.case_insensitive {
            raw.to_ascii_lowercase()
        } else {
            raw
        }
    }

    /// Return `true` if `path` is already occupied.
    pub fn contains(&self, path: &Path) -> bool {
        self.occupied.contains(&self.key(path))
    }

    /// Mark `path` as occupied.
    pub fn insert(&mut self, path: &Path) {
        self.occupied.insert(self.key(path));
    }
}

/// Reason a directory entry was left untouched during planning.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SkipReason {
    /// Entry is a directory.
    Directory,
    /// Entry is a symlink or reparse point.
    Symlink,
    /// Entry is a dotfile and `ignore.dotfiles` is enabled.
    Dotfile,
    /// Entry matched an active download or temporary extension.
    IgnoredExtension,
    /// Entry matched a configured ignore glob.
    IgnoredGlob,
    /// Entry uses a reserved Windows device name (`CON`, `PRN`, `AUX`, `NUL`, `COM1-9`, `LPT1-9`).
    ReservedName,
    /// Entry matched no rule and `fallback_dir` is empty.
    NoMatchingRule,
    /// Entry was modified more recently than `min_age`.
    TooRecent,
    /// Entry changed `(size, mtime)` since the previous check or has not yet been seen twice.
    Unstable,
    /// Entry is currently locked or open for exclusive access.
    Locked,
    /// Destination path already exists and `conflict_strategy` is `skip`.
    CollisionSkipped,
    /// Destination already equals the source path.
    AlreadyAtDestination,
}

/// A planned file move emitted by [`plan_sort`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PlannedMove {
    /// Original file path.
    pub src: PathBuf,
    /// Resolved collision-free destination path.
    pub dst: PathBuf,
    /// Relative destination category directory (e.g. `Documents/PDF`).
    pub category: String,
    /// Matched rule extension, or `None` when routed to `fallback_dir`.
    pub matched_extension: Option<String>,
    /// File size in bytes at planning time.
    pub size: u64,
    /// `true` if the destination filename was renamed to avoid a collision.
    pub renamed_for_collision: bool,
}

/// A directory entry skipped by [`plan_sort`] along with the reason.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SkippedEntry {
    /// Path of the skipped entry.
    pub path: PathBuf,
    /// Why the entry was skipped.
    pub reason: SkipReason,
}

/// Complete, immutable plan produced by [`plan_sort`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct SortPlan {
    /// Moves eligible for execution.
    pub moves: Vec<PlannedMove>,
    /// Entries intentionally left untouched.
    pub skipped: Vec<SkippedEntry>,
}

/// Purely plan which entries in `root` should move and which should be deferred or skipped.
///
/// Performs **zero** filesystem or wall-clock calls. All time checks use `now`,
/// all collision checks use `existing_dests`, and lock/stability decisions are
/// supplied by the caller.
#[allow(clippy::too_many_arguments)]
pub fn plan_sort(
    root: &Path,
    entries: &[DirEntryMeta],
    existing_dests: &DestIndex,
    rules: &RuleSet,
    config: &Config,
    now: SystemTime,
    is_locked: impl Fn(&Path) -> bool,
    is_stable: impl Fn(&DirEntryMeta) -> bool,
) -> SortPlan {
    let mut plan = SortPlan::default();
    let mut claimed = existing_dests.clone();
    let mut sorted_entries: Vec<&DirEntryMeta> = entries.iter().collect();
    // Deterministic ordering guarantees reproducible plans and collision numbering.
    sorted_entries.sort_by(|a, b| a.file_name.cmp(&b.file_name));

    for entry in sorted_entries {
        if entry.is_symlink && rules.ignore_symlinks() {
            plan.skipped.push(SkippedEntry {
                path: entry.path.clone(),
                reason: SkipReason::Symlink,
            });
            continue;
        }
        if entry.is_dir || !entry.is_file {
            plan.skipped.push(SkippedEntry {
                path: entry.path.clone(),
                reason: SkipReason::Directory,
            });
            continue;
        }
        if rules.ignore_dotfiles() && RuleSet::is_dotfile(&entry.file_name) {
            plan.skipped.push(SkippedEntry {
                path: entry.path.clone(),
                reason: SkipReason::Dotfile,
            });
            continue;
        }
        if rules.is_ignored_extension(&entry.file_name) {
            plan.skipped.push(SkippedEntry {
                path: entry.path.clone(),
                reason: SkipReason::IgnoredExtension,
            });
            continue;
        }
        if rules.is_ignored_glob(&entry.file_name) {
            plan.skipped.push(SkippedEntry {
                path: entry.path.clone(),
                reason: SkipReason::IgnoredGlob,
            });
            continue;
        }
        if is_windows_reserved_name(&entry.file_name) {
            plan.skipped.push(SkippedEntry {
                path: entry.path.clone(),
                reason: SkipReason::ReservedName,
            });
            continue;
        }

        // Gate 3: quiet period (`min_age`).
        let age = now.duration_since(entry.mtime).unwrap_or_default();
        if age < config.general.min_age {
            plan.skipped.push(SkippedEntry {
                path: entry.path.clone(),
                reason: SkipReason::TooRecent,
            });
            continue;
        }

        // Gate 3b: stability check across ticks when enabled.
        if config.general.stability_check && !is_stable(entry) {
            plan.skipped.push(SkippedEntry {
                path: entry.path.clone(),
                reason: SkipReason::Unstable,
            });
            continue;
        }

        // Match rule (or fall back to `fallback_dir`).
        let (category, matched_ext) = match rules.match_filename(&entry.file_name) {
            MatchOutcome::Rule {
                extension,
                destination,
            } => (destination.to_string(), Some(extension)),
            MatchOutcome::NoMatch => {
                if config.general.fallback_dir.is_empty() {
                    plan.skipped.push(SkippedEntry {
                        path: entry.path.clone(),
                        reason: SkipReason::NoMatchingRule,
                    });
                    continue;
                }
                (config.general.fallback_dir.clone(), None)
            }
        };

        // Gate 4: in-use / lock check (deferred until after classification so we only probe eligible files).
        if config.general.check_locks && is_locked(&entry.path) {
            plan.skipped.push(SkippedEntry {
                path: entry.path.clone(),
                reason: SkipReason::Locked,
            });
            continue;
        }

        let target_dir = join_category(root, &category);
        let initial_dst = target_dir.join(&entry.file_name);

        if initial_dst == entry.path {
            plan.skipped.push(SkippedEntry {
                path: entry.path.clone(),
                reason: SkipReason::AlreadyAtDestination,
            });
            continue;
        }

        let (resolved_dst, renamed_for_collision) = if claimed.contains(&initial_dst) {
            match config.general.conflict_strategy {
                ConflictStrategy::Skip => {
                    plan.skipped.push(SkippedEntry {
                        path: entry.path.clone(),
                        reason: SkipReason::CollisionSkipped,
                    });
                    continue;
                }
                ConflictStrategy::Rename => {
                    let unique = find_unique_destination(
                        &target_dir,
                        &entry.file_name,
                        matched_ext.as_deref(),
                        &claimed,
                    );
                    (unique, true)
                }
            }
        } else {
            (initial_dst, false)
        };

        claimed.insert(&resolved_dst);
        plan.moves.push(PlannedMove {
            src: entry.path.clone(),
            dst: resolved_dst,
            category,
            matched_extension: matched_ext,
            size: entry.size,
            renamed_for_collision,
        });
    }

    plan
}

fn join_category(root: &Path, category: &str) -> PathBuf {
    let mut path = root.to_path_buf();
    for segment in category.split(['/', '\\']) {
        if !segment.is_empty() {
            path.push(segment);
        }
    }
    path
}

fn find_unique_destination(
    target_dir: &Path,
    filename: &str,
    known_ext: Option<&str>,
    claimed: &DestIndex,
) -> PathBuf {
    let (stem, ext) = split_stem_and_ext(filename, known_ext);
    let mut counter: u64 = 1;
    loop {
        let candidate_name = format!("{stem} ({counter}){ext}");
        let candidate = target_dir.join(candidate_name);
        if !claimed.contains(&candidate) {
            return candidate;
        }
        counter = counter.saturating_add(1);
    }
}

/// Build a [`DestIndex`] covering candidate destination paths for the given entries.
///
/// Only checks destination paths that the given entries could actually map to, keeping
/// filesystem probes `O(candidates)` rather than scanning category subdirectories.
pub fn probe_existing_destinations(
    root: &Path,
    entries: &[DirEntryMeta],
    rules: &RuleSet,
    config: &Config,
    exists: impl Fn(&Path) -> bool,
) -> DestIndex {
    let mut index = DestIndex::new(config.general.case_insensitive_collisions);
    for entry in entries {
        if !entry.is_file || entry.is_symlink {
            continue;
        }
        let (category, matched_ext) = match rules.match_filename(&entry.file_name) {
            MatchOutcome::Rule {
                extension,
                destination,
            } => (destination, Some(extension)),
            MatchOutcome::NoMatch => {
                if config.general.fallback_dir.is_empty() {
                    continue;
                }
                (config.general.fallback_dir.as_str(), None)
            }
        };
        let target_dir = join_category(root, category);
        let candidate = target_dir.join(&entry.file_name);
        if exists(&candidate) {
            index.insert(&candidate);
            // Also probe numbered variants already present on disk so planning stays collision-free.
            let (stem, ext) = split_stem_and_ext(&entry.file_name, matched_ext.as_deref());
            let mut n: u64 = 1;
            loop {
                let numbered = target_dir.join(format!("{stem} ({n}){ext}"));
                if exists(&numbered) {
                    index.insert(&numbered);
                    n = n.saturating_add(1);
                } else {
                    break;
                }
            }
        }
    }
    index
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn entry(root: &Path, name: &str, size: u64, mtime: SystemTime) -> DirEntryMeta {
        DirEntryMeta {
            path: root.join(name),
            file_name: name.to_string(),
            is_file: true,
            is_dir: false,
            is_symlink: false,
            size,
            mtime,
        }
    }

    #[test]
    fn enforces_quiet_period_and_stability() {
        let root = Path::new("/downloads");
        let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(10_000);
        let config = Config::default(); // 7m interval, 3m min_age
        let rules = RuleSet::compile(&config.rules, &config.ignore).unwrap();
        let dests = DestIndex::new(false);

        let files = vec![
            entry(root, "fresh.pdf", 1024, t0 + Duration::from_secs(60)),
            entry(root, "aged.pdf", 2048, t0),
            entry(root, "partial.zip.crdownload", 512, t0),
            entry(root, ".env", 64, t0),
        ];

        // First observation at t0 + 420s: `fresh.pdf` is 6m old (>= 3m), unstable until seen twice.
        let plan_unstable = plan_sort(
            root,
            &files,
            &dests,
            &rules,
            &config,
            t0 + Duration::from_secs(120),
            |_| false,
            |e| e.file_name == "aged.pdf",
        );
        assert_eq!(plan_unstable.moves, [] as [PlannedMove; 0]);
        assert!(plan_unstable
            .skipped
            .iter()
            .any(|s| s.path.ends_with("fresh.pdf") && s.reason == SkipReason::TooRecent));
        assert!(plan_unstable
            .skipped
            .iter()
            .any(|s| s.path.ends_with("aged.pdf") && s.reason == SkipReason::TooRecent));

        let plan = plan_sort(
            root,
            &files,
            &dests,
            &rules,
            &config,
            t0 + Duration::from_secs(420),
            |_| false,
            |e| e.file_name == "aged.pdf",
        );
        assert_eq!(plan.moves.len(), 1);
        assert_eq!(plan.moves[0].src, root.join("aged.pdf"));
        assert_eq!(plan.moves[0].dst, root.join("Documents/PDF/aged.pdf"));
        assert!(plan
            .skipped
            .iter()
            .any(|s| s.path.ends_with("fresh.pdf") && s.reason == SkipReason::Unstable));
        assert!(plan
            .skipped
            .iter()
            .any(|s| s.path.ends_with("partial.zip.crdownload")
                && s.reason == SkipReason::IgnoredExtension));
        assert!(plan
            .skipped
            .iter()
            .any(|s| s.path.ends_with(".env") && s.reason == SkipReason::Dotfile));
    }

    #[test]
    fn resolves_case_insensitive_collisions_with_rename_and_skip() {
        let root = Path::new("/downloads");
        let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000);
        let now = t0 + Duration::from_secs(600);
        let mut config = Config::default();
        config.general.stability_check = false;
        config.general.case_insensitive_collisions = true;
        let rules = RuleSet::compile(&config.rules, &config.ignore).unwrap();
        let dests = DestIndex::from_paths(true, [root.join("Images/Photos/photo.JPG")]);
        let files = vec![entry(root, "photo.jpg", 100, t0)];

        let renamed = plan_sort(
            root,
            &files,
            &dests,
            &rules,
            &config,
            now,
            |_| false,
            |_| true,
        );
        assert_eq!(renamed.moves.len(), 1);
        assert!(renamed.moves[0].renamed_for_collision);
        assert_eq!(
            renamed.moves[0].dst,
            root.join("Images/Photos/photo (1).jpg")
        );

        config.general.conflict_strategy = ConflictStrategy::Skip;
        let skipped = plan_sort(
            root,
            &files,
            &dests,
            &rules,
            &config,
            now,
            |_| false,
            |_| true,
        );
        assert_eq!(skipped.moves, [] as [PlannedMove; 0]);
        assert_eq!(skipped.skipped[0].reason, SkipReason::CollisionSkipped);
    }

    #[test]
    fn routes_unknown_extensions_to_miscellaneous_and_respects_locks() {
        let root = Path::new("/downloads");
        let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000);
        let now = t0 + Duration::from_secs(600);
        let mut config = Config::default();
        config.general.stability_check = false;
        let rules = RuleSet::compile(&config.rules, &config.ignore).unwrap();
        let dests = DestIndex::new(false);
        let files = vec![
            entry(root, "mystery.customext", 42, t0),
            entry(root, "locked.pdf", 42, t0),
        ];

        let plan = plan_sort(
            root,
            &files,
            &dests,
            &rules,
            &config,
            now,
            |p| p.ends_with("locked.pdf"),
            |_| true,
        );
        assert_eq!(plan.moves.len(), 1);
        assert_eq!(
            plan.moves[0].dst,
            root.join("Miscellaneous/mystery.customext")
        );
        assert_eq!(plan.skipped[0].reason, SkipReason::Locked);
    }
}
