//! Application state and actions for `filesortify-tui`.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use filesortify_core::config::{expand_tilde, starter_toml, Config};
use filesortify_core::duration::format_duration;
use filesortify_core::executor::execute_plan;
use filesortify_core::journal::{read_batches, undo_batch, JournalBatch};
use filesortify_core::planner::{plan_sort, probe_existing_destinations, SkipReason, SortPlan};
use filesortify_core::rules::RuleSet;
use filesortify_core::traits::{Clock, FsAdapter};

/// Active screen tab inside the TUI.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Tab {
    /// Live dry-run preview of eligible moves and skipped entries.
    #[default]
    Preview,
    /// Searchable rules browser and live editor (`ext -> Category/Subcategory`).
    Rules,
    /// Recorded undo journal batches with one-key rollback.
    Undo,
    /// Config summary, watched folders, and safety invariants.
    Status,
}

impl Tab {
    /// All tabs in visual order.
    pub const ALL: [Self; 4] = [Self::Preview, Self::Rules, Self::Undo, Self::Status];

    /// Display label for the tab bar.
    pub fn label(self) -> &'static str {
        match self {
            Self::Preview => "1 Preview",
            Self::Rules => "2 Rules",
            Self::Undo => "3 Undo",
            Self::Status => "4 Status",
        }
    }

    /// Next tab cycling around.
    #[must_use]
    pub fn next(self) -> Self {
        match self {
            Self::Preview => Self::Rules,
            Self::Rules => Self::Undo,
            Self::Undo => Self::Status,
            Self::Status => Self::Preview,
        }
    }

    /// Previous tab cycling around.
    #[must_use]
    pub fn prev(self) -> Self {
        match self {
            Self::Preview => Self::Status,
            Self::Rules => Self::Preview,
            Self::Undo => Self::Rules,
            Self::Status => Self::Undo,
        }
    }
}

/// Text input mode for filtering or adding/editing rules.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum InputMode {
    /// Normal keyboard navigation.
    #[default]
    Normal,
    /// Typing into the rules search filter.
    FilterRules,
    /// Typing a new/updated rule in `ext=Category/Subcategory` format.
    EditRule,
}

/// Single flattened row shown in the Preview tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewRow {
    /// Filename only (for compact table display).
    pub file_name: String,
    /// Target category or skip reason label.
    pub detail: String,
    /// Whether this entry would move (`true`) or be skipped/deferred (`false`).
    pub is_move: bool,
    /// Whether the move required collision renaming.
    pub collision_renamed: bool,
}

/// Default calm auto-refresh cadence for the live TUI preview and undo journal.
pub const AUTO_REFRESH_INTERVAL: Duration = Duration::from_secs(2);

/// Complete state of the TUI session.
pub struct App {
    /// Active tab.
    pub tab: Tab,
    /// Active input mode.
    pub input_mode: InputMode,
    /// Path to `config.toml`.
    pub config_path: PathBuf,
    /// Path to `journal.jsonl`.
    pub journal_path: PathBuf,
    /// Optional watched-directory overrides passed via CLI `--dir`.
    pub dir_overrides: Vec<PathBuf>,
    /// Loaded (possibly edited) configuration.
    pub config: Config,
    /// True when rules have unsaved changes.
    pub config_dirty: bool,
    /// Current preview rows for all watched roots.
    pub preview_rows: Vec<PreviewRow>,
    /// Total eligible moves in the current preview.
    pub preview_moves: usize,
    /// Total non-directory skipped/deferred items in the current preview.
    pub preview_skipped: usize,
    /// Selected index inside `preview_rows`.
    pub preview_selected: usize,
    /// Cached filtered `(extension, category)` list for the Rules tab.
    pub filtered_rules: Vec<(String, String)>,
    /// Current rules search query.
    pub rule_filter: String,
    /// Selected index inside `filtered_rules`.
    pub rule_selected: usize,
    /// Scratch buffer for `InputMode::EditRule`.
    pub rule_input: String,
    /// Undo journal batches (newest first for convenient rollback).
    pub batches: Vec<JournalBatch>,
    /// Selected index inside `batches`.
    pub batch_selected: usize,
    /// Status banner message displayed in the footer.
    pub status_message: String,
    /// Cached compiled rules so periodic auto-refresh avoids recompiling regex/globs.
    cached_rules: Option<RuleSet>,
    /// Last seen `(byte_len, mtime)` of `journal.jsonl` to skip redundant JSONL parses.
    last_journal_meta: Option<(u64, SystemTime)>,
    /// Quit flag terminating the event loop.
    pub should_quit: bool,
}

impl App {
    /// Create a new TUI state loaded from `config_path` and `journal_path`.
    pub fn new(
        config: Config,
        config_path: PathBuf,
        journal_path: PathBuf,
        dir_overrides: Vec<PathBuf>,
    ) -> Self {
        let mut app = Self {
            tab: Tab::Preview,
            input_mode: InputMode::Normal,
            config_path,
            journal_path,
            dir_overrides,
            config,
            config_dirty: false,
            preview_rows: Vec::new(),
            preview_moves: 0,
            preview_skipped: 0,
            preview_selected: 0,
            filtered_rules: Vec::new(),
            rule_filter: String::new(),
            rule_selected: 0,
            rule_input: String::new(),
            batches: Vec::new(),
            batch_selected: 0,
            status_message: "Ready — press r to refresh, s to sort now, q to quit.".to_string(),
            cached_rules: None,
            last_journal_meta: None,
            should_quit: false,
        };
        app.rebuild_filtered_rules();
        app
    }

    /// Active watched roots (CLI `--dir` overrides take precedence over `config.watch`).
    pub fn watch_roots(&self) -> Vec<PathBuf> {
        if self.dir_overrides.is_empty() {
            self.config
                .watch
                .iter()
                .map(|w| expand_tilde(&w.path))
                .collect()
        } else {
            self.dir_overrides.clone()
        }
    }

    /// Number of unique category folders referenced by current rules (including `fallback_dir`).
    pub fn category_count(&self) -> usize {
        let mut set: BTreeSet<&str> = self.config.rules.values().map(String::as_str).collect();
        if !self.config.general.fallback_dir.is_empty() {
            set.insert(self.config.general.fallback_dir.as_str());
        }
        set.len()
    }

    /// Recompute the filtered rules list from `self.config.rules` and `self.rule_filter`.
    pub fn rebuild_filtered_rules(&mut self) {
        let needle = self.rule_filter.trim().to_ascii_lowercase();
        self.filtered_rules = self
            .config
            .rules
            .iter()
            .filter(|(ext, cat)| {
                needle.is_empty()
                    || ext.to_ascii_lowercase().contains(&needle)
                    || cat.to_ascii_lowercase().contains(&needle)
            })
            .map(|(ext, cat)| (ext.clone(), cat.clone()))
            .collect();
        if self.rule_selected >= self.filtered_rules.len() {
            self.rule_selected = self.filtered_rules.len().saturating_sub(1);
        }
    }

    /// Return whether the TUI should perform a silent background refresh.
    pub fn should_auto_refresh(&self, elapsed: Duration) -> bool {
        self.input_mode == InputMode::Normal && elapsed >= AUTO_REFRESH_INTERVAL
    }

    /// Re-run a non-mutating preview plan across all watched directories and reload journal batches
    /// only when `journal.jsonl` metadata changed. Returns `true` if displayed data changed.
    pub fn refresh(&mut self, fs: &dyn FsAdapter, clock: &dyn Clock) -> bool {
        if self.cached_rules.is_none() {
            match RuleSet::compile(&self.config.rules, &self.config.ignore) {
                Ok(r) => self.cached_rules = Some(r),
                Err(err) => {
                    self.status_message = format!("Rule compile error: {err}");
                    return true;
                }
            }
        }
        let Some(rules) = self.cached_rules.as_ref() else {
            return false;
        };

        let mut preview_cfg = self.config.clone();
        preview_cfg.general.stability_check = false;
        let now = clock.now();

        let mut rows = Vec::new();
        let mut move_count = 0usize;
        let mut skip_count = 0usize;

        for root in self.watch_roots() {
            let Ok(entries) = fs.list_dir(&root) else {
                rows.push(PreviewRow {
                    file_name: root.display().to_string(),
                    detail: "directory missing or unreadable".to_string(),
                    is_move: false,
                    collision_renamed: false,
                });
                continue;
            };
            let dests =
                probe_existing_destinations(&root, &entries, rules, &preview_cfg, |p| fs.exists(p));
            let plan: SortPlan = plan_sort(
                &root,
                &entries,
                &dests,
                rules,
                &preview_cfg,
                now,
                |p| fs.is_locked(p),
                |_| true,
            );
            for mv in plan.moves {
                move_count += 1;
                rows.push(PreviewRow {
                    file_name: mv
                        .src
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                    detail: mv.category,
                    is_move: true,
                    collision_renamed: mv.renamed_for_collision,
                });
            }
            for skipped in plan.skipped {
                if skipped.reason == SkipReason::Directory {
                    continue;
                }
                skip_count += 1;
                rows.push(PreviewRow {
                    file_name: skipped
                        .path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                    detail: format_skip_reason(skipped.reason).to_string(),
                    is_move: false,
                    collision_renamed: false,
                });
            }
        }

        let mut changed = rows != self.preview_rows
            || move_count != self.preview_moves
            || skip_count != self.preview_skipped;

        self.preview_rows = rows;
        self.preview_moves = move_count;
        self.preview_skipped = skip_count;
        if self.preview_selected >= self.preview_rows.len() {
            self.preview_selected = self.preview_rows.len().saturating_sub(1);
        }

        let current_jnl_meta = fs::metadata(&self.journal_path)
            .ok()
            .and_then(|m| m.modified().ok().map(|t| (m.len(), t)));

        if current_jnl_meta != self.last_journal_meta || current_jnl_meta.is_none() {
            match read_batches(&self.journal_path) {
                Ok(mut list) => {
                    list.reverse();
                    if list != self.batches {
                        changed = true;
                    }
                    self.batches = list;
                    self.last_journal_meta = current_jnl_meta;
                    if self.batch_selected >= self.batches.len() {
                        self.batch_selected = self.batches.len().saturating_sub(1);
                    }
                }
                Err(err) => {
                    self.status_message = format!("Journal read error: {err}");
                    changed = true;
                }
            }
        }

        changed
    }

    /// Execute eligible moves right now (respecting `min_age`, ignore list, locks, and journal).
    pub fn sort_now(&mut self, fs: &dyn FsAdapter, clock: &dyn Clock) {
        let rules = match RuleSet::compile(&self.config.rules, &self.config.ignore) {
            Ok(r) => r,
            Err(err) => {
                self.status_message = format!("Rule compile error: {err}");
                return;
            }
        };
        let mut run_cfg = self.config.clone();
        run_cfg.general.stability_check = false;
        let now = clock.now();
        let journal = if run_cfg.general.journal_enabled {
            Some(self.journal_path.as_path())
        } else {
            None
        };

        let mut total_moved = 0usize;
        let mut total_failed = 0usize;

        for root in self.watch_roots() {
            let Ok(entries) = fs.list_dir(&root) else {
                continue;
            };
            let dests =
                probe_existing_destinations(&root, &entries, &rules, &run_cfg, |p| fs.exists(p));
            let plan = plan_sort(
                &root,
                &entries,
                &dests,
                &rules,
                &run_cfg,
                now,
                |p| fs.is_locked(p),
                |_| true,
            );
            match execute_plan(&plan, fs, clock, false, journal) {
                Ok(rep) => {
                    total_moved += rep.moved.len();
                    total_failed += rep.failed.len();
                }
                Err(err) => {
                    self.status_message = format!("Sort failed: {err}");
                    return;
                }
            }
        }

        self.refresh(fs, clock);
        self.status_message = format!("Sorted {total_moved} file(s), {total_failed} failed.");
    }

    /// Undo the currently selected journal batch.
    pub fn undo_selected_batch(&mut self, fs: &dyn FsAdapter, clock: &dyn Clock) {
        let Some(batch) = self.batches.get(self.batch_selected) else {
            self.status_message = "No journal batch selected.".to_string();
            return;
        };
        let id = batch.batch_id.clone();
        match undo_batch(&self.journal_path, &id, fs, false) {
            Ok(report) => {
                self.refresh(fs, clock);
                self.status_message = format!(
                    "Undid {id}: restored {}, skipped {}, failed {}",
                    report.restored,
                    report.skipped.len(),
                    report.failed.len()
                );
            }
            Err(err) => {
                self.status_message = format!("Undo failed: {err}");
            }
        }
    }

    /// Parse and apply an `ext=Category/Subcategory` rule string.
    pub fn apply_rule_input(&mut self) {
        let raw = self.rule_input.trim().to_string();
        let Some((ext_raw, cat_raw)) = raw.split_once('=') else {
            self.status_message =
                "Use format: ext=Category/Subcategory (e.g. zst=Archives/TAR)".to_string();
            return;
        };
        let ext = ext_raw.trim().trim_start_matches('.').to_ascii_lowercase();
        let cat = cat_raw.trim().to_string();
        if ext.is_empty() || cat.is_empty() {
            self.status_message = "Extension and category cannot be empty.".to_string();
            return;
        }
        let mut candidate = self.config.clone();
        candidate.rules.insert(ext.clone(), cat.clone());
        if let Err(err) = candidate.validate() {
            self.status_message = format!("Invalid rule: {err}");
            return;
        }
        self.config = candidate;
        self.config_dirty = true;
        self.cached_rules = None;
        self.rule_input.clear();
        self.input_mode = InputMode::Normal;
        self.rebuild_filtered_rules();
        self.status_message = format!("Set {ext} -> {cat} (press w to save config.toml)");
    }

    /// Delete the currently selected rule row.
    pub fn delete_selected_rule(&mut self) {
        let Some((ext, _)) = self.filtered_rules.get(self.rule_selected).cloned() else {
            return;
        };
        self.config.rules.remove(&ext);
        self.config_dirty = true;
        self.cached_rules = None;
        self.rebuild_filtered_rules();
        self.status_message = format!("Removed rule for .{ext} (press w to save config.toml)");
    }

    /// Persist the current config to `self.config_path`.
    pub fn save_config(&mut self) {
        if let Err(err) = self.config.validate() {
            self.status_message = format!("Validation failed: {err}");
            return;
        }
        let rendered = match starter_toml(&self.config) {
            Ok(s) => s,
            Err(err) => {
                self.status_message = format!("Serialize failed: {err}");
                return;
            }
        };
        if let Some(parent) = self.config_path.parent() {
            if let Err(err) = fs::create_dir_all(parent) {
                self.status_message = format!("Failed to create {}: {err}", parent.display());
                return;
            }
        }
        if let Err(err) = fs::write(&self.config_path, rendered) {
            self.status_message = format!("Failed to save config: {err}");
            return;
        }
        self.config_dirty = false;
        self.status_message = format!("Saved {}", self.config_path.display());
    }

    /// Move the active list selection down by one.
    pub fn move_down(&mut self) {
        match self.tab {
            Tab::Preview => {
                if self.preview_selected + 1 < self.preview_rows.len() {
                    self.preview_selected += 1;
                }
            }
            Tab::Rules => {
                if self.rule_selected + 1 < self.filtered_rules.len() {
                    self.rule_selected += 1;
                }
            }
            Tab::Undo => {
                if self.batch_selected + 1 < self.batches.len() {
                    self.batch_selected += 1;
                }
            }
            Tab::Status => {}
        }
    }

    /// Move the active list selection up by one.
    pub fn move_up(&mut self) {
        match self.tab {
            Tab::Preview => self.preview_selected = self.preview_selected.saturating_sub(1),
            Tab::Rules => self.rule_selected = self.rule_selected.saturating_sub(1),
            Tab::Undo => self.batch_selected = self.batch_selected.saturating_sub(1),
            Tab::Status => {}
        }
    }

    /// Formatted summary string of timing defaults.
    pub fn timing_summary(&self) -> String {
        format!(
            "mode={:?}  interval={}  min_age={}  fallback={}",
            self.config.general.mode,
            format_duration(self.config.general.interval),
            format_duration(self.config.general.min_age),
            if self.config.general.fallback_dir.is_empty() {
                "(none)"
            } else {
                &self.config.general.fallback_dir
            }
        )
    }

    /// Resolve display path for the config file.
    pub fn config_display(&self) -> &Path {
        &self.config_path
    }
}

fn format_skip_reason(reason: SkipReason) -> &'static str {
    match reason {
        SkipReason::Directory => "skip: directory",
        SkipReason::Symlink => "skip: symlink",
        SkipReason::Dotfile => "skip: dotfile",
        SkipReason::IgnoredExtension => "skip: active download/temp",
        SkipReason::IgnoredGlob => "skip: ignore glob",
        SkipReason::ReservedName => "skip: reserved Windows name",
        SkipReason::NoMatchingRule => "skip: no rule",
        SkipReason::TooRecent => "defer: within min_age quiet period",
        SkipReason::Unstable => "defer: awaiting stability check",
        SkipReason::Locked => "defer: file locked/in use",
        SkipReason::CollisionSkipped => "skip: destination exists",
        SkipReason::AlreadyAtDestination => "skip: already sorted",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, SystemTime};

    use filesortify_core::testing::{FakeClock, InMemoryFs};

    #[test]
    fn tui_app_previews_edits_rules_sorts_and_undoes() {
        let tmp = tempfile::TempDir::new().unwrap();
        let cfg_path = tmp.path().join("config.toml");
        let jnl_path = tmp.path().join("journal.jsonl");
        let root = PathBuf::from("/dl");
        let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(10_000);
        let clock = FakeClock::new(t0 + Duration::from_secs(600));
        let fs = InMemoryFs::new();
        fs.add_file(root.join("report.pdf"), 100, t0);
        fs.add_file(root.join("video.mp4.crdownload"), 200, t0);

        let mut app = App::new(
            Config::default(),
            cfg_path.clone(),
            jnl_path,
            vec![root.clone()],
        );
        app.refresh(&fs, &clock);
        assert_eq!(app.preview_moves, 1);
        assert_eq!(app.preview_skipped, 1);

        // Add custom rule and save config
        app.rule_input = "myext=Custom/Bucket".to_string();
        app.apply_rule_input();
        assert_eq!(
            app.config.rules.get("myext").map(String::as_str),
            Some("Custom/Bucket")
        );
        assert!(app.config_dirty);
        app.save_config();
        assert!(!app.config_dirty);
        assert!(cfg_path.exists());

        // Sort now & undo round-trip
        app.sort_now(&fs, &clock);
        assert!(fs.exists(&root.join("Documents/PDF/report.pdf")));
        assert!(fs.exists(&root.join("video.mp4.crdownload")));
        assert_eq!(app.batches.len(), 1);

        app.undo_selected_batch(&fs, &clock);
        assert!(fs.exists(&root.join("report.pdf")));
        assert_eq!(app.batches, [] as [JournalBatch; 0]);

        // Auto-refresh triggers only in Normal mode once the interval elapses.
        assert!(!app.should_auto_refresh(Duration::from_millis(500)));
        assert!(app.should_auto_refresh(AUTO_REFRESH_INTERVAL));
        app.input_mode = InputMode::EditRule;
        assert!(!app.should_auto_refresh(AUTO_REFRESH_INTERVAL));
    }
}
