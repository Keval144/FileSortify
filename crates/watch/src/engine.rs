//! Deferred sweep engine shared by `hybrid` and `timer` modes and unit tests.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use filesortify_core::config::{expand_tilde, Config, WatchMode};
use filesortify_core::error::CoreError;
use filesortify_core::executor::{execute_plan, ExecutionReport};
use filesortify_core::planner::{
    plan_sort, probe_existing_destinations, SkipReason, StabilityTracker,
};
use filesortify_core::rules::RuleSet;
use filesortify_core::traits::{Clock, DirEntryMeta, FsAdapter};

use crate::dirty::DirtyQueue;

/// Summary produced for each watched root during a sweep tick.
#[derive(Debug, Clone)]
pub struct SweepSummary {
    /// Watched root directory that was swept.
    pub root: PathBuf,
    /// Execution results for this root.
    pub report: ExecutionReport,
    /// Count of candidate entries inspected in this tick.
    pub inspected: usize,
    /// Whether this tick performed a full top-level `readdir` scan.
    pub used_full_scan: bool,
}

/// Stateful deferred sweep coordinator that enforces `min_age`, stability, and dirty-set tracking.
#[derive(Debug)]
pub struct SweepEngine {
    config: Config,
    rules: RuleSet,
    stability: StabilityTracker,
    pending_paths: HashMap<PathBuf, HashSet<PathBuf>>,
    dirty: DirtyQueue,
    category_dirs_lower: HashSet<String>,
}

impl SweepEngine {
    /// Create a new sweep engine from a validated [`Config`].
    pub fn new(config: Config) -> Result<Self, CoreError> {
        config.validate()?;
        let rules = RuleSet::compile(&config.rules, &config.ignore)?;
        let category_dirs_lower = config.top_level_category_names().into_iter().collect();
        let dirty = DirtyQueue::new(config.general.dirty_set_cap);
        Ok(Self {
            config,
            rules,
            stability: StabilityTracker::new(),
            pending_paths: HashMap::new(),
            dirty,
            category_dirs_lower,
        })
    }

    /// Replace the engine configuration and recompile rules while preserving stability snapshots.
    pub fn reload_config(&mut self, config: Config) -> Result<(), CoreError> {
        config.validate()?;
        let rules = RuleSet::compile(&config.rules, &config.ignore)?;
        let category_dirs_lower = config.top_level_category_names().into_iter().collect();
        self.rules = rules;
        self.category_dirs_lower = category_dirs_lower;
        self.config = config;
        self.dirty.mark_full_rescan();
        Ok(())
    }

    /// Access the current config.
    pub fn config(&self) -> &Config {
        &self.config
    }

    /// Access the compiled rule set.
    pub fn rules(&self) -> &RuleSet {
        &self.rules
    }

    /// Lowercased top-level category directory names managed by `FileSortify`.
    pub fn category_dirs_lower(&self) -> &HashSet<String> {
        &self.category_dirs_lower
    }

    /// Record a dirty event path in O(1) time (never triggers sorting inline).
    pub fn record_dirty(&mut self, path: PathBuf) {
        self.dirty.insert(path);
    }

    /// Force the next tick to run a full top-level rescan.
    pub fn request_full_rescan(&mut self) {
        self.dirty.mark_full_rescan();
    }

    /// Resolve configured watch root paths with `~` expansion.
    pub fn watch_roots(&self) -> Vec<PathBuf> {
        self.config
            .watch
            .iter()
            .map(|w| expand_tilde(&w.path))
            .collect()
    }

    /// Execute one scheduled sweep tick across all watched roots.
    pub fn sweep_once(
        &mut self,
        roots: &[PathBuf],
        fs: &dyn FsAdapter,
        clock: &dyn Clock,
        dry_run: bool,
        journal_path: Option<&Path>,
        force_full_scan: bool,
    ) -> Result<Vec<SweepSummary>, CoreError> {
        let now = clock.now();
        let dirty_batch = self.dirty.drain();
        let mut summaries = Vec::with_capacity(roots.len());

        for root in roots {
            let full_scan = force_full_scan
                || self.config.general.mode == WatchMode::Timer
                || dirty_batch.needs_full_rescan;

            let entries = if full_scan {
                match fs.list_dir(root) {
                    Ok(list) => list,
                    Err(_) => continue,
                }
            } else {
                let mut candidates: HashSet<PathBuf> =
                    self.pending_paths.remove(root).unwrap_or_default();
                for path in &dirty_batch.paths {
                    if path.parent() == Some(root.as_path()) {
                        candidates.insert(path.clone());
                    }
                }
                if candidates.is_empty() {
                    summaries.push(SweepSummary {
                        root: root.clone(),
                        report: ExecutionReport {
                            dry_run,
                            ..ExecutionReport::default()
                        },
                        inspected: 0,
                        used_full_scan: false,
                    });
                    continue;
                }
                let mut list = Vec::with_capacity(candidates.len());
                for candidate in candidates {
                    if let Ok(meta) = fs.stat(&candidate) {
                        list.push(meta);
                    } else {
                        self.stability.remove(&candidate);
                    }
                }
                list
            };

            let existing_dests =
                probe_existing_destinations(root, &entries, &self.rules, &self.config, |p| {
                    fs.exists(p)
                });

            let plan = plan_sort(
                root,
                &entries,
                &existing_dests,
                &self.rules,
                &self.config,
                now,
                |p| fs.is_locked(p),
                |e| self.stability.is_stable(e),
            );

            let report = execute_plan(&plan, fs, clock, dry_run, journal_path)?;

            // Update stability snapshots and pending set for deferred entries only.
            let mut next_pending = HashSet::new();
            let by_path: HashMap<&Path, &DirEntryMeta> =
                entries.iter().map(|e| (e.path.as_path(), e)).collect();

            for skipped in &plan.skipped {
                if matches!(
                    skipped.reason,
                    SkipReason::TooRecent | SkipReason::Unstable | SkipReason::Locked
                ) {
                    if let Some(meta) = by_path.get(skipped.path.as_path()) {
                        self.stability.record(meta);
                    }
                    next_pending.insert(skipped.path.clone());
                }
            }

            if !dry_run {
                for moved in &report.moved {
                    self.stability.remove(&moved.src);
                }
            }

            if next_pending.is_empty() {
                self.pending_paths.remove(root);
            } else {
                self.pending_paths.insert(root.clone(), next_pending);
            }

            summaries.push(SweepSummary {
                root: root.clone(),
                report,
                inspected: entries.len(),
                used_full_scan: full_scan,
            });
        }

        Ok(summaries)
    }
}
