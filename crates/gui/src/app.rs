//! Pure, headless state and actions for `filesortify-gui`.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result};
use filesortify_core::config::{expand_tilde, starter_toml, Config};
use filesortify_core::duration::{format_duration, parse_duration_allow_zero};
use filesortify_core::executor::execute_plan;
use filesortify_core::journal::{read_batches, undo_batch, JournalBatch};
use filesortify_core::planner::{plan_sort, probe_existing_destinations, SkipReason};
use filesortify_core::rules::RuleSet;
use filesortify_core::traits::{Clock, FsAdapter};

/// Active top-level tab in the GUI window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    /// Live dry-run preview and Sort Now action.
    Preview,
    /// Searchable extension-to-category rule editor.
    Rules,
    /// Append-only journal batch viewer and rollback.
    Undo,
    /// Effective configuration and watched folders summary.
    Status,
}

/// One row in the Preview table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewRow {
    /// Source filename.
    pub name: String,
    /// Relative destination or skip reason.
    pub detail: String,
    /// Whether this entry will be moved on sort.
    pub will_move: bool,
}

/// Pure application state decoupled from `eframe` rendering so tests run headlessly.
#[derive(Debug, Clone)]
pub struct GuiState {
    /// Active tab.
    pub tab: Tab,
    /// Loaded configuration.
    pub config: Config,
    /// Path to `config.toml`.
    pub config_path: PathBuf,
    /// Path to `journal.jsonl`.
    pub journal_path: PathBuf,
    /// Optional watched directory overrides.
    pub dir_overrides: Vec<PathBuf>,
    /// Whether "Sort Now" runs in dry-run preview mode.
    pub dry_run: bool,
    /// Optional `min_age` text override in the Preview bar.
    pub min_age_input: String,
    /// Preview rows from the latest refresh.
    pub preview_rows: Vec<PreviewRow>,
    /// Count of files eligible to move.
    pub eligible_count: usize,
    /// Count of deferred/ignored files (excluding directories).
    pub skipped_count: usize,
    /// Filter query for the Rules tab.
    pub rule_filter: String,
    /// New/edited extension input (e.g. `webp`).
    pub rule_ext_input: String,
    /// New/edited category destination (e.g. `Images/Photos`).
    pub rule_cat_input: String,
    /// Filtered sorted rules `(extension, category)`.
    pub filtered_rules: Vec<(String, String)>,
    /// Whether unsaved rule edits exist.
    pub rules_dirty: bool,
    /// Undo batches read from `journal.jsonl` (newest first).
    pub batches: Vec<JournalBatch>,
    /// Index of the selected batch in `batches`.
    pub selected_batch: Option<usize>,
    /// Status bar message shown at the bottom of the window.
    pub status_message: String,
}

impl GuiState {
    /// Create a new [`GuiState`].
    pub fn new(
        config: Config,
        config_path: PathBuf,
        journal_path: PathBuf,
        dir_overrides: Vec<PathBuf>,
    ) -> Self {
        let dry_run = config.general.dry_run;
        let min_age_input = format_duration(config.general.min_age);
        let mut state = Self {
            tab: Tab::Preview,
            config,
            config_path,
            journal_path,
            dir_overrides,
            dry_run,
            min_age_input,
            preview_rows: Vec::new(),
            eligible_count: 0,
            skipped_count: 0,
            rule_filter: String::new(),
            rule_ext_input: String::new(),
            rule_cat_input: String::new(),
            filtered_rules: Vec::new(),
            rules_dirty: false,
            batches: Vec::new(),
            selected_batch: None,
            status_message: "Ready.".to_string(),
        };
        state.rebuild_filtered_rules();
        state
    }

    /// Effective list of watched directories.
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

    /// Count unique category folders configured across all rules.
    pub fn category_count(&self) -> usize {
        self.config
            .rules
            .values()
            .cloned()
            .collect::<BTreeSet<_>>()
            .len()
    }

    /// Build an effective config incorporating the current `min_age_input` override.
    fn effective_config(&self) -> Result<Config> {
        let mut cfg = self.config.clone();
        cfg.general.stability_check = false;
        let trimmed = self.min_age_input.trim();
        if !trimmed.is_empty() {
            cfg.general.min_age = parse_duration_allow_zero(trimmed)?;
        }
        cfg.validate()?;
        Ok(cfg)
    }

    /// Recompute the preview table and reload undo batches from disk.
    pub fn refresh(&mut self, fs: &dyn FsAdapter, clock: &dyn Clock) {
        let cfg = match self.effective_config() {
            Ok(c) => c,
            Err(err) => {
                self.status_message = format!("Config error: {err}");
                return;
            }
        };
        let rules = match RuleSet::compile(&cfg.rules, &cfg.ignore) {
            Ok(r) => r,
            Err(err) => {
                self.status_message = format!("Rule error: {err}");
                return;
            }
        };

        let now = clock.now();
        let mut rows = Vec::new();
        let mut eligible = 0usize;
        let mut skipped = 0usize;

        for root in self.watch_roots() {
            if !fs.exists(&root) {
                continue;
            }
            let Ok(entries) = fs.list_dir(&root) else {
                continue;
            };
            let dests =
                probe_existing_destinations(&root, &entries, &rules, &cfg, |p| fs.exists(p));
            let plan = plan_sort(
                &root,
                &entries,
                &dests,
                &rules,
                &cfg,
                now,
                |p| fs.is_locked(p),
                |_| true,
            );
            for mv in &plan.moves {
                let name = mv
                    .src
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_string();
                let detail = mv
                    .dst
                    .strip_prefix(&root)
                    .unwrap_or(&mv.dst)
                    .display()
                    .to_string();
                rows.push(PreviewRow {
                    name,
                    detail,
                    will_move: true,
                });
                eligible += 1;
            }
            for sk in &plan.skipped {
                if sk.reason == SkipReason::Directory {
                    continue;
                }
                let name = sk
                    .path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_string();
                rows.push(PreviewRow {
                    name,
                    detail: format!("skip: {:?}", sk.reason),
                    will_move: false,
                });
                skipped += 1;
            }
        }

        self.preview_rows = rows;
        self.eligible_count = eligible;
        self.skipped_count = skipped;

        let mut batches = read_batches(&self.journal_path).unwrap_or_default();
        batches.reverse();
        self.selected_batch = if batches.is_empty() { None } else { Some(0) };
        self.batches = batches;
        self.status_message = format!("Refreshed: {eligible} eligible, {skipped} skipped.");
    }

    /// Execute one safe sweep (or dry-run preview) across all watched directories.
    pub fn sort_now(&mut self, fs: &dyn FsAdapter, clock: &dyn Clock) {
        let cfg = match self.effective_config() {
            Ok(c) => c,
            Err(err) => {
                self.status_message = format!("Config error: {err}");
                return;
            }
        };
        let rules = match RuleSet::compile(&cfg.rules, &cfg.ignore) {
            Ok(r) => r,
            Err(err) => {
                self.status_message = format!("Rule error: {err}");
                return;
            }
        };

        let now = clock.now();
        let active_journal = if cfg.general.journal_enabled && !self.dry_run {
            Some(self.journal_path.as_path())
        } else {
            None
        };

        let mut moved = 0usize;
        let mut skipped = 0usize;
        let mut failed = 0usize;

        for root in self.watch_roots() {
            if !fs.exists(&root) {
                continue;
            }
            let Ok(entries) = fs.list_dir(&root) else {
                failed += 1;
                continue;
            };
            let dests =
                probe_existing_destinations(&root, &entries, &rules, &cfg, |p| fs.exists(p));
            let plan = plan_sort(
                &root,
                &entries,
                &dests,
                &rules,
                &cfg,
                now,
                |p| fs.is_locked(p),
                |_| true,
            );
            match execute_plan(&plan, fs, clock, self.dry_run, active_journal) {
                Ok(report) => {
                    moved += report.moved.len();
                    skipped += report.skipped_count;
                    failed += report.failed.len();
                }
                Err(err) => {
                    self.status_message = format!("Sort failed: {err}");
                    return;
                }
            }
        }

        self.refresh(fs, clock);
        self.status_message = if self.dry_run {
            format!("Dry-run: would move {moved} file(s), skipped {skipped}.")
        } else if failed > 0 {
            format!("Moved {moved} file(s), skipped {skipped}, failed {failed}.")
        } else {
            format!("Moved {moved} file(s), skipped {skipped}.")
        };
    }

    /// Rebuild `filtered_rules` from `self.config.rules` and `self.rule_filter`.
    pub fn rebuild_filtered_rules(&mut self) {
        let needle = self.rule_filter.trim().to_ascii_lowercase();
        let mut list: Vec<(String, String)> = self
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
        list.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
        self.filtered_rules = list;
    }

    /// Add or update a rule from `rule_ext_input` and `rule_cat_input`.
    pub fn upsert_rule(&mut self) {
        let ext = self
            .rule_ext_input
            .trim()
            .trim_start_matches('.')
            .to_ascii_lowercase();
        let cat = self.rule_cat_input.trim().to_string();
        if ext.is_empty() || cat.is_empty() {
            self.status_message = "Enter both an extension and a category folder.".to_string();
            return;
        }
        self.config.rules.insert(ext.clone(), cat.clone());
        self.rules_dirty = true;
        self.rule_ext_input.clear();
        self.rule_cat_input.clear();
        self.rebuild_filtered_rules();
        self.status_message = format!("Updated rule: .{ext} -> {cat} (unsaved).");
    }

    /// Delete a rule by extension key.
    pub fn delete_rule(&mut self, ext: &str) {
        if self.config.rules.remove(ext).is_some() {
            self.rules_dirty = true;
            self.rebuild_filtered_rules();
            self.status_message = format!("Deleted rule: .{ext} (unsaved).");
        }
    }

    /// Persist the current configuration to `config_path`.
    pub fn save_config(&mut self) {
        if let Err(err) = self.config.validate() {
            self.status_message = format!("Invalid config: {err}");
            return;
        }
        if let Some(parent) = self.config_path.parent() {
            if let Err(err) = fs::create_dir_all(parent) {
                self.status_message = format!("Failed to create config dir: {err}");
                return;
            }
        }
        match starter_toml(&self.config)
            .map_err(anyhow::Error::from)
            .and_then(|body| {
                fs::write(&self.config_path, body)
                    .with_context(|| format!("failed to write {}", self.config_path.display()))
            }) {
            Ok(()) => {
                self.rules_dirty = false;
                self.status_message = format!("Saved config to {}", self.config_path.display());
            }
            Err(err) => {
                self.status_message = format!("Save failed: {err}");
            }
        }
    }

    /// Roll back the currently selected undo batch.
    pub fn undo_selected(&mut self, fs: &dyn FsAdapter, clock: &dyn Clock) {
        let Some(idx) = self.selected_batch else {
            self.status_message = "No batch selected.".to_string();
            return;
        };
        let Some(batch) = self.batches.get(idx) else {
            self.status_message = "Selected batch no longer available.".to_string();
            return;
        };
        let batch_id = batch.batch_id.clone();
        match undo_batch(&self.journal_path, &batch_id, fs, self.dry_run) {
            Ok(report) => {
                self.refresh(fs, clock);
                let verb = if self.dry_run {
                    "Would restore"
                } else {
                    "Restored"
                };
                self.status_message = format!(
                    "{verb} {} file(s) from {batch_id} (skipped {}, failed {}).",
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

    /// Open `config.toml` with the OS default application, creating it first if missing.
    pub fn open_config(&mut self) {
        if !self.config_path.exists() {
            self.save_config();
        }
        if let Err(err) = open_path(&self.config_path) {
            self.status_message = format!("Failed to open config: {err}");
        } else {
            self.status_message = format!("Opened {}", self.config_path.display());
        }
    }
}

fn open_path(path: &Path) -> Result<()> {
    #[cfg(target_os = "windows")]
    let mut cmd = {
        let mut c = Command::new("cmd");
        c.args(["/C", "start", ""]).arg(path);
        c
    };

    #[cfg(target_os = "macos")]
    let mut cmd = {
        let mut c = Command::new("open");
        c.arg(path);
        c
    };

    #[cfg(all(unix, not(target_os = "macos")))]
    let mut cmd = {
        let mut c = Command::new("xdg-open");
        c.arg(path);
        c
    };

    cmd.spawn()
        .with_context(|| format!("failed to launch opener for {}", path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, SystemTime};

    use filesortify_core::testing::{FakeClock, InMemoryFs};

    use super::*;

    #[test]
    fn preview_and_sort_respect_min_age() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let dir = PathBuf::from("/downloads");
        let fs = InMemoryFs::new();
        let clock = FakeClock::new(SystemTime::UNIX_EPOCH + Duration::from_secs(1_000));

        fs.add_file(dir.join("old.pdf"), 3, clock.now());
        clock.advance(Duration::from_secs(600));
        fs.add_file(dir.join("new.pdf"), 3, clock.now());

        let mut state = GuiState::new(
            Config::default(),
            tmp.path().join("config.toml"),
            tmp.path().join("journal.jsonl"),
            vec![dir.clone()],
        );
        state.refresh(&fs, &clock);
        assert_eq!(state.eligible_count, 1);
        assert_eq!(state.skipped_count, 1);

        state.dry_run = false;
        state.sort_now(&fs, &clock);
        assert!(fs.exists(&dir.join("Documents/PDF/old.pdf")));
        assert!(fs.exists(&dir.join("new.pdf")));
        assert!(state.status_message.contains("Moved 1"));
    }

    #[test]
    fn rule_filter_upsert_delete_and_save() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let cfg_path = tmp.path().join("config.toml");
        let mut state = GuiState::new(
            Config::default(),
            cfg_path.clone(),
            tmp.path().join("journal.jsonl"),
            vec![],
        );

        state.rule_ext_input = ".myext".to_string();
        state.rule_cat_input = "Custom/Files".to_string();
        state.upsert_rule();
        assert!(state.rules_dirty);
        assert_eq!(
            state.config.rules.get("myext").map(String::as_str),
            Some("Custom/Files")
        );

        state.rule_filter = "myext".to_string();
        state.rebuild_filtered_rules();
        assert_eq!(state.filtered_rules.len(), 1);

        state.save_config();
        assert!(!state.rules_dirty);
        assert!(cfg_path.exists());

        state.delete_rule("myext");
        assert!(state.rules_dirty);
        assert!(!state.config.rules.contains_key("myext"));
    }
}
