//! Configuration schema, rich default categories, validation, and OS-standard paths.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::str::FromStr;
use std::time::Duration;

use directories::{BaseDirs, ProjectDirs};
use serde::{Deserialize, Serialize};

use crate::duration;
use crate::error::CoreError;
use crate::rules::RuleSet;

/// Default sweep interval (`7m`, within the calm 5–10 minute product invariant).
pub const DEFAULT_INTERVAL_SECS: u64 = 7 * 60;
/// Default quiet period (`3m`) before any newly modified file may be moved.
pub const DEFAULT_MIN_AGE_SECS: u64 = 3 * 60;
/// Default fallback folder for uncategorized files.
pub const DEFAULT_FALLBACK_DIR: &str = "Miscellaneous";
/// Default interval between background update checks (`24h`).
pub const DEFAULT_UPDATE_CHECK_INTERVAL_SECS: u64 = 24 * 60 * 60;
/// Default GitHub repository (`owner/repo`) queried for release updates.
pub const DEFAULT_UPDATE_REPO: &str = "Keval144/FileSortify";

/// Watchdog scheduling strategy.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WatchMode {
    /// Non-recursive OS watcher feeding an O(1) dirty set, flushed only on the coarse interval tick.
    #[default]
    Hybrid,
    /// Zero watch descriptors: sleeps until tick and performs one top-level directory scan.
    Timer,
}

/// Deterministic strategy used when a destination path already exists.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ConflictStrategy {
    /// Append a deterministic counter before the extension (`photo (1).jpg`).
    #[default]
    Rename,
    /// Leave the source file in place and record a skip reason.
    Skip,
}

/// Built-in category layout presets for quick setup and customization.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RulePreset {
    /// Rich 2-level categories (e.g. `Images/Photos`, `Documents/PDF`, `Archives/TAR`).
    #[default]
    Balanced,
    /// Flat top-level categories (e.g. `Images`, `Documents`, `Archives`, `Videos`).
    Simple,
    /// Essential 6-folder layout covering only the most common file types.
    Minimal,
}

impl RulePreset {
    /// All built-in presets in recommended order.
    pub const ALL: [Self; 3] = [Self::Balanced, Self::Simple, Self::Minimal];

    /// Canonical lowercase identifier.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Balanced => "balanced",
            Self::Simple => "simple",
            Self::Minimal => "minimal",
        }
    }

    /// Plain-English description shown in setup wizards and CLI menus.
    pub const fn description(self) -> &'static str {
        match self {
            Self::Balanced => {
                "2-level folders (Images/Photos, Documents/PDF, Archives/TAR) — recommended"
            }
            Self::Simple => "Flat top-level folders (Images, Documents, Archives, Videos)",
            Self::Minimal => {
                "Compact 6 folders (Images, Documents, Videos, Audio, Archives, Installers)"
            }
        }
    }

    /// Generate the extension-to-folder rule map for this preset.
    pub fn rules(self) -> BTreeMap<String, String> {
        match self {
            Self::Balanced => default_rules(),
            Self::Simple => simple_rules(),
            Self::Minimal => minimal_rules(),
        }
    }
}

impl FromStr for RulePreset {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "balanced" | "default" | "detailed" => Ok(Self::Balanced),
            "simple" | "flat" => Ok(Self::Simple),
            "minimal" | "compact" | "basic" => Ok(Self::Minimal),
            other => Err(CoreError::InvalidConfig(format!(
                "unknown preset {other:?} (expected: balanced, simple, or minimal)"
            ))),
        }
    }
}

/// Supported scalar configuration keys with plain-English descriptions.
pub const CONFIG_KEYS: &[(&str, &str)] = &[
    ("mode", "Watchdog mode: hybrid or timer"),
    ("interval", "Sweep interval (e.g. 5m, 7m, 10m, 30m, 1h)"),
    ("min_age", "Quiet period before sorting (e.g. 3m, 30s, 0s)"),
    (
        "stability_check",
        "Require unchanged size/mtime across ticks (true/false)",
    ),
    (
        "fallback_dir",
        "Folder for unknown files (e.g. Miscellaneous, or \"none\" to leave unsorted)",
    ),
    (
        "conflict_strategy",
        "When destination exists: rename or skip",
    ),
    (
        "dry_run",
        "Preview moves without touching disk (true/false)",
    ),
    (
        "journal_enabled",
        "Record moves for undo rollback (true/false)",
    ),
    (
        "case_insensitive_collisions",
        "Case-insensitive collision checks (true/false)",
    ),
    (
        "check_locks",
        "Skip files locked/in-use by another app (true/false)",
    ),
    (
        "dirty_set_cap",
        "Max hybrid dirty queue size before full rescan",
    ),
    (
        "ignore.dotfiles",
        "Skip dotfiles like .env and .gitignore (true/false)",
    ),
    (
        "ignore.symlinks",
        "Skip symlinks and reparse points (true/false)",
    ),
    (
        "update.enabled",
        "Check GitHub Releases for updates (true/false)",
    ),
    (
        "update.auto_install",
        "Auto-install verified updates (true/false)",
    ),
    (
        "update.check_interval",
        "Update check cadence (e.g. 24h, 7d)",
    ),
    ("update.repo", "GitHub release repo (owner/repo)"),
];

/// Top-level `config.toml` schema.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// General daemon and safety settings.
    pub general: GeneralConfig,
    /// Ignore rules for active downloads, hidden files, and temporary artifacts.
    pub ignore: IgnoreConfig,
    /// Optional background update checks and self-update behavior.
    pub update: UpdateConfig,
    /// Directories to watch and sort.
    pub watch: Vec<WatchConfig>,
    /// Extension and compound-extension category mappings (`ext -> relative/folder`).
    pub rules: BTreeMap<String, String>,
}

/// Settings controlling automatic update checks and binary self-updates.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UpdateConfig {
    /// Check GitHub Releases periodically while the daemon runs.
    pub enabled: bool,
    /// Automatically download, SHA-256 verify, and install updates when found.
    /// When `false`, the daemon only logs that a newer release is available.
    pub auto_install: bool,
    /// Minimum time between GitHub Release checks (default `24h`).
    #[serde(with = "duration::serde_positive")]
    pub check_interval: Duration,
    /// GitHub repository in `owner/repo` format.
    pub repo: String,
}

/// General scheduling, safety, and execution settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
#[allow(clippy::struct_excessive_bools)]
pub struct GeneralConfig {
    /// Watchdog mode (`hybrid` or `timer`).
    pub mode: WatchMode,
    /// Coarse sweep interval (default `7m`).
    #[serde(with = "duration::serde_positive")]
    pub interval: Duration,
    /// Minimum untouched duration before a file becomes eligible (default `3m`).
    #[serde(with = "duration::serde_non_negative")]
    pub min_age: Duration,
    /// Require unchanged `(size, mtime)` across consecutive ticks before moving.
    pub stability_check: bool,
    /// Fallback category folder relative to the watched root (`""` leaves unknown files unsorted).
    pub fallback_dir: String,
    /// Collision handling strategy (`rename` or `skip`).
    pub conflict_strategy: ConflictStrategy,
    /// When `true`, plan and report moves without modifying the filesystem.
    pub dry_run: bool,
    /// Record executed moves in an append-only JSONL undo journal.
    pub journal_enabled: bool,
    /// Compare destination filenames case-insensitively (auto-enabled on Windows).
    pub case_insensitive_collisions: bool,
    /// Check whether a file is currently locked/in-use before moving.
    pub check_locks: bool,
    /// Maximum unique entries held in the hybrid dirty set before triggering a full top-level rescan.
    pub dirty_set_cap: usize,
}

/// Ignore rules protecting active downloads, dotfiles, symlinks, and temporary files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct IgnoreConfig {
    /// Skip dotfiles such as `.gitignore` and `.env`.
    pub dotfiles: bool,
    /// Skip symlinks and reparse points.
    pub symlinks: bool,
    /// Active download and temporary extensions (case-insensitive, without leading dot).
    pub extensions: Vec<String>,
    /// Glob patterns matched against the filename (case-insensitive).
    pub globs: Vec<String>,
}

/// A single watched directory entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchConfig {
    /// Directory path to organize (`~` expands to the user's home directory).
    pub path: String,
    /// Recursion is disabled by default to prevent infinite sort loops.
    #[serde(default)]
    pub recursive: bool,
}

impl Default for GeneralConfig {
    fn default() -> Self {
        Self {
            mode: WatchMode::Hybrid,
            interval: Duration::from_secs(DEFAULT_INTERVAL_SECS),
            min_age: Duration::from_secs(DEFAULT_MIN_AGE_SECS),
            stability_check: true,
            fallback_dir: DEFAULT_FALLBACK_DIR.to_string(),
            conflict_strategy: ConflictStrategy::Rename,
            dry_run: false,
            journal_enabled: true,
            case_insensitive_collisions: cfg!(windows),
            check_locks: true,
            dirty_set_cap: 10_000,
        }
    }
}

impl Default for IgnoreConfig {
    fn default() -> Self {
        Self {
            dotfiles: true,
            symlinks: true,
            extensions: default_ignore_extensions(),
            globs: default_ignore_globs(),
        }
    }
}

impl Default for UpdateConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            auto_install: true,
            check_interval: Duration::from_secs(DEFAULT_UPDATE_CHECK_INTERVAL_SECS),
            repo: DEFAULT_UPDATE_REPO.to_string(),
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            general: GeneralConfig::default(),
            ignore: IgnoreConfig::default(),
            update: UpdateConfig::default(),
            watch: vec![WatchConfig {
                path: "~/Downloads".to_string(),
                recursive: false,
            }],
            rules: default_rules(),
        }
    }
}

impl Config {
    /// Load configuration from `path`, returning `CoreError` on I/O, parse, or validation failures.
    pub fn load_from_path(path: &Path) -> Result<Self, CoreError> {
        let raw = fs::read_to_string(path).map_err(|source| CoreError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        let config: Self = toml::from_str(&raw).map_err(|source| CoreError::ConfigParse {
            path: path.to_path_buf(),
            source,
        })?;
        config.validate()?;
        Ok(config)
    }

    /// Load configuration from `path` if it exists, otherwise return validated defaults.
    pub fn load_or_default(path: &Path) -> Result<Self, CoreError> {
        if path.exists() {
            Self::load_from_path(path)
        } else {
            Ok(Self::default())
        }
    }

    /// Validate and persist this configuration to `path`, creating parent directories as needed.
    pub fn save_to_path(&self, path: &Path) -> Result<(), CoreError> {
        self.validate()?;
        let rendered = starter_toml(self)?;
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent).map_err(|source| CoreError::Io {
                    path: parent.to_path_buf(),
                    source,
                })?;
            }
        }
        fs::write(path, rendered).map_err(|source| CoreError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        Ok(())
    }

    /// Read a single scalar setting by canonical key (e.g. `interval`, `ignore.dotfiles`).
    pub fn get_value(&self, key: &str) -> Result<String, CoreError> {
        let value = match key.trim().to_ascii_lowercase().as_str() {
            "mode" => match self.general.mode {
                WatchMode::Hybrid => "hybrid".to_string(),
                WatchMode::Timer => "timer".to_string(),
            },
            "interval" => duration::format_duration(self.general.interval),
            "min_age" => duration::format_duration(self.general.min_age),
            "stability_check" => self.general.stability_check.to_string(),
            "fallback_dir" => self.general.fallback_dir.clone(),
            "conflict_strategy" => match self.general.conflict_strategy {
                ConflictStrategy::Rename => "rename".to_string(),
                ConflictStrategy::Skip => "skip".to_string(),
            },
            "dry_run" => self.general.dry_run.to_string(),
            "journal_enabled" => self.general.journal_enabled.to_string(),
            "case_insensitive_collisions" => self.general.case_insensitive_collisions.to_string(),
            "check_locks" => self.general.check_locks.to_string(),
            "dirty_set_cap" => self.general.dirty_set_cap.to_string(),
            "ignore.dotfiles" => self.ignore.dotfiles.to_string(),
            "ignore.symlinks" => self.ignore.symlinks.to_string(),
            "update.enabled" => self.update.enabled.to_string(),
            "update.auto_install" => self.update.auto_install.to_string(),
            "update.check_interval" => duration::format_duration(self.update.check_interval),
            "update.repo" => self.update.repo.clone(),
            other => {
                return Err(CoreError::InvalidConfig(format!(
                    "unknown config key {other:?}; run `filesortify config show` or `filesortify config set --help` to see valid keys"
                )));
            }
        };
        Ok(value)
    }

    /// Update and validate a single scalar setting by canonical key.
    pub fn set_value(&mut self, key: &str, value: &str) -> Result<(), CoreError> {
        let mut candidate = self.clone();
        let trimmed = value.trim();
        match key.trim().to_ascii_lowercase().as_str() {
            "mode" => {
                candidate.general.mode = match trimmed.to_ascii_lowercase().as_str() {
                    "hybrid" => WatchMode::Hybrid,
                    "timer" => WatchMode::Timer,
                    other => {
                        return Err(CoreError::InvalidConfig(format!(
                            "invalid mode {other:?} (expected: hybrid or timer)"
                        )));
                    }
                };
            }
            "interval" => candidate.general.interval = duration::parse_duration(trimmed)?,
            "min_age" => candidate.general.min_age = duration::parse_duration_allow_zero(trimmed)?,
            "stability_check" => candidate.general.stability_check = parse_bool_arg(key, trimmed)?,
            "fallback_dir" => {
                if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("none") {
                    candidate.general.fallback_dir.clear();
                } else {
                    candidate.general.fallback_dir = trimmed.to_string();
                }
            }
            "conflict_strategy" => {
                candidate.general.conflict_strategy = match trimmed.to_ascii_lowercase().as_str() {
                    "rename" => ConflictStrategy::Rename,
                    "skip" => ConflictStrategy::Skip,
                    other => {
                        return Err(CoreError::InvalidConfig(format!(
                            "invalid conflict_strategy {other:?} (expected: rename or skip)"
                        )));
                    }
                };
            }
            "dry_run" => candidate.general.dry_run = parse_bool_arg(key, trimmed)?,
            "journal_enabled" => candidate.general.journal_enabled = parse_bool_arg(key, trimmed)?,
            "case_insensitive_collisions" => {
                candidate.general.case_insensitive_collisions = parse_bool_arg(key, trimmed)?;
            }
            "check_locks" => candidate.general.check_locks = parse_bool_arg(key, trimmed)?,
            "dirty_set_cap" => {
                candidate.general.dirty_set_cap = trimmed.parse::<usize>().map_err(|_| {
                    CoreError::InvalidConfig(format!(
                        "dirty_set_cap must be a positive integer, got {trimmed:?}"
                    ))
                })?;
            }
            "ignore.dotfiles" => candidate.ignore.dotfiles = parse_bool_arg(key, trimmed)?,
            "ignore.symlinks" => candidate.ignore.symlinks = parse_bool_arg(key, trimmed)?,
            "update.enabled" => candidate.update.enabled = parse_bool_arg(key, trimmed)?,
            "update.auto_install" => {
                candidate.update.auto_install = parse_bool_arg(key, trimmed)?;
            }
            "update.check_interval" => {
                candidate.update.check_interval = duration::parse_duration(trimmed)?;
            }
            "update.repo" => candidate.update.repo = trimmed.to_string(),
            other => {
                return Err(CoreError::InvalidConfig(format!(
                    "unknown config key {other:?}; valid keys: {}",
                    CONFIG_KEYS
                        .iter()
                        .map(|(k, _)| *k)
                        .collect::<Vec<_>>()
                        .join(", ")
                )));
            }
        }
        candidate.validate()?;
        *self = candidate;
        Ok(())
    }

    /// Add or update an extension rule after normalizing and validating both sides.
    ///
    /// Returns the normalized `(extension, category)`.
    pub fn set_rule(&mut self, ext: &str, category: &str) -> Result<(String, String), CoreError> {
        let norm_ext = ext.trim().trim_start_matches('.').to_ascii_lowercase();
        let norm_cat = category.trim().to_string();
        if norm_ext.is_empty() {
            return Err(CoreError::InvalidConfig(
                "extension cannot be empty (e.g. \"webp\" or \"tar.gz\")".to_string(),
            ));
        }
        validate_relative_category_path(&norm_cat, &format!("rules.{norm_ext}"))?;
        let mut candidate = self.clone();
        candidate.rules.insert(norm_ext.clone(), norm_cat.clone());
        candidate.validate()?;
        *self = candidate;
        Ok((norm_ext, norm_cat))
    }

    /// Remove an extension rule (normalizing leading dots and case).
    pub fn remove_rule(&mut self, ext: &str) -> Option<String> {
        let norm_ext = ext.trim().trim_start_matches('.').to_ascii_lowercase();
        self.rules.remove(&norm_ext)
    }

    /// Replace the rule map with a built-in [`RulePreset`].
    pub fn apply_preset(&mut self, preset: RulePreset) {
        self.rules = preset.rules();
    }

    /// Add a watched directory (or update its `recursive` flag if already listed).
    ///
    /// Returns `true` if a new entry was inserted, `false` if an existing entry matched.
    pub fn add_watch_dir(&mut self, path: &str, recursive: bool) -> Result<bool, CoreError> {
        let trimmed = path.trim();
        if trimmed.is_empty() {
            return Err(CoreError::InvalidConfig(
                "watched directory path cannot be empty".to_string(),
            ));
        }
        let target_expanded = expand_tilde(trimmed);
        if let Some(existing) = self
            .watch
            .iter_mut()
            .find(|w| w.path == trimmed || expand_tilde(&w.path) == target_expanded)
        {
            existing.recursive = recursive;
            return Ok(false);
        }
        self.watch.push(WatchConfig {
            path: trimmed.to_string(),
            recursive,
        });
        Ok(true)
    }

    /// Remove a watched directory matching either the raw string or tilde-expanded path.
    pub fn remove_watch_dir(&mut self, path: &str) -> bool {
        let trimmed = path.trim();
        let target_expanded = expand_tilde(trimmed);
        let before = self.watch.len();
        self.watch
            .retain(|w| w.path != trimmed && expand_tilde(&w.path) != target_expanded);
        self.watch.len() != before
    }

    /// Add an ignored extension (case-insensitive, leading dot stripped).
    ///
    /// Returns `true` if newly added, `false` if already present.
    pub fn add_ignore_extension(&mut self, ext: &str) -> Result<bool, CoreError> {
        let norm = ext.trim().trim_start_matches('.').to_ascii_lowercase();
        if norm.is_empty() {
            return Err(CoreError::InvalidConfig(
                "ignored extension cannot be empty".to_string(),
            ));
        }
        if self
            .ignore
            .extensions
            .iter()
            .any(|e| e.trim().trim_start_matches('.').eq_ignore_ascii_case(&norm))
        {
            return Ok(false);
        }
        self.ignore.extensions.push(norm);
        Ok(true)
    }

    /// Remove an ignored extension. Returns `true` if removed.
    pub fn remove_ignore_extension(&mut self, ext: &str) -> bool {
        let norm = ext.trim().trim_start_matches('.').to_ascii_lowercase();
        let before = self.ignore.extensions.len();
        self.ignore
            .extensions
            .retain(|e| !e.trim().trim_start_matches('.').eq_ignore_ascii_case(&norm));
        self.ignore.extensions.len() != before
    }

    /// Add an ignored filename glob pattern (e.g. `*.bak`).
    ///
    /// Returns `true` if newly added, `false` if already present.
    pub fn add_ignore_glob(&mut self, pattern: &str) -> Result<bool, CoreError> {
        let norm = pattern.trim().to_string();
        if norm.is_empty() {
            return Err(CoreError::InvalidConfig(
                "ignore glob pattern cannot be empty".to_string(),
            ));
        }
        if self
            .ignore
            .globs
            .iter()
            .any(|g| g.eq_ignore_ascii_case(&norm))
        {
            return Ok(false);
        }
        self.ignore.globs.push(norm);
        Ok(true)
    }

    /// Remove an ignored filename glob pattern. Returns `true` if removed.
    pub fn remove_ignore_glob(&mut self, pattern: &str) -> bool {
        let norm = pattern.trim();
        let before = self.ignore.globs.len();
        self.ignore.globs.retain(|g| !g.eq_ignore_ascii_case(norm));
        self.ignore.globs.len() != before
    }

    /// Validate durations, watch targets, glob patterns, and safe relative category paths.
    pub fn validate(&self) -> Result<(), CoreError> {
        if self.general.interval.is_zero() {
            return Err(CoreError::InvalidConfig(
                "general.interval must be greater than zero".to_string(),
            ));
        }
        if self.general.dirty_set_cap == 0 {
            return Err(CoreError::InvalidConfig(
                "general.dirty_set_cap must be greater than zero".to_string(),
            ));
        }
        if !self.general.fallback_dir.is_empty() {
            validate_relative_category_path(&self.general.fallback_dir, "general.fallback_dir")?;
        }
        for (ext, folder) in &self.rules {
            let trimmed_ext = ext.trim().trim_start_matches('.');
            if trimmed_ext.is_empty() {
                return Err(CoreError::InvalidConfig(
                    "rule extension key cannot be empty".to_string(),
                ));
            }
            validate_relative_category_path(folder, &format!("rules.{ext}"))?;
        }
        for (idx, watch) in self.watch.iter().enumerate() {
            if watch.path.trim().is_empty() {
                return Err(CoreError::InvalidConfig(format!(
                    "watch[{idx}].path cannot be empty"
                )));
            }
        }
        if self.update.check_interval.is_zero() {
            return Err(CoreError::InvalidConfig(
                "update.check_interval must be greater than zero".to_string(),
            ));
        }
        validate_github_repo(&self.update.repo)?;
        let _ = RuleSet::compile(&self.rules, &self.ignore)?;
        Ok(())
    }

    /// Collect all unique top-level category directory names referenced by rules and `fallback_dir`.
    ///
    /// Used by watchers to ignore events inside FileSortify-managed category folders and avoid sort loops.
    pub fn top_level_category_names(&self) -> Vec<String> {
        let mut names = std::collections::BTreeSet::new();
        for folder in self.rules.values() {
            if let Some(first) = first_segment(folder) {
                names.insert(first.to_ascii_lowercase());
            }
        }
        if !self.general.fallback_dir.is_empty() {
            if let Some(first) = first_segment(&self.general.fallback_dir) {
                names.insert(first.to_ascii_lowercase());
            }
        }
        names.into_iter().collect()
    }
}

fn parse_bool_arg(key: &str, value: &str) -> Result<bool, CoreError> {
    match value.trim().to_ascii_lowercase().as_str() {
        "true" | "yes" | "on" | "1" => Ok(true),
        "false" | "no" | "off" | "0" => Ok(false),
        other => Err(CoreError::InvalidConfig(format!(
            "invalid boolean value {other:?} for {key} (expected: true/false, yes/no, or on/off)"
        ))),
    }
}

fn first_segment(rel: &str) -> Option<&str> {
    rel.split(['/', '\\'])
        .map(str::trim)
        .find(|seg| !seg.is_empty())
}

fn validate_github_repo(repo: &str) -> Result<(), CoreError> {
    let mut parts = repo.split('/');
    let (Some(owner), Some(name), None) = (parts.next(), parts.next(), parts.next()) else {
        return Err(CoreError::InvalidConfig(format!(
            "update.repo must be in \"owner/repo\" format, got {repo:?}"
        )));
    };
    let valid_part = |s: &str| {
        !s.is_empty()
            && s != "."
            && s != ".."
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    };
    if !valid_part(owner) || !valid_part(name) {
        return Err(CoreError::InvalidConfig(format!(
            "update.repo contains invalid characters, got {repo:?}"
        )));
    }
    Ok(())
}

fn validate_relative_category_path(value: &str, field: &str) -> Result<(), CoreError> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(CoreError::InvalidConfig(format!(
            "{field} cannot be empty or whitespace"
        )));
    }
    let path = Path::new(trimmed);
    if path.is_absolute() {
        return Err(CoreError::InvalidConfig(format!(
            "{field} must be a relative path, got {value:?}"
        )));
    }
    for component in path.components() {
        match component {
            Component::Normal(_) => {}
            Component::CurDir
            | Component::ParentDir
            | Component::RootDir
            | Component::Prefix(_) => {
                return Err(CoreError::InvalidConfig(format!(
                    "{field} cannot contain traversal or root segments: {value:?}"
                )));
            }
        }
    }
    if trimmed.contains('\\') {
        for segment in trimmed.split('\\') {
            if segment == ".." || segment == "." || segment.is_empty() {
                return Err(CoreError::InvalidConfig(format!(
                    "{field} contains unsafe path segment: {value:?}"
                )));
            }
        }
    }
    Ok(())
}

/// Active download and temporary extensions ignored by default.
pub fn default_ignore_extensions() -> Vec<String> {
    [
        "crdownload",
        "part",
        "partial",
        "tmp",
        "temp",
        "download",
        "downloading",
        "opdownload",
        "aria2",
        "filepart",
        "!qb",
        "unfinished",
    ]
    .into_iter()
    .map(str::to_string)
    .collect()
}

/// Temporary, lock, and OS metadata filename globs ignored by default.
pub fn default_ignore_globs() -> Vec<String> {
    [
        "*.swp",
        "*.swo",
        "*.lock",
        "~$*",
        "~*",
        "desktop.ini",
        "Thumbs.db",
        ".DS_Store",
    ]
    .into_iter()
    .map(str::to_string)
    .collect()
}

/// Rich, balanced 2-level default category rules.
///
/// Designed so folders are specific enough to locate files quickly later
/// without exploding into single-file clutter. Compound extensions (such as
/// `pkg.tar.zst`, `tar.gz`, and `user.js`) are matched longest-first.
pub fn default_rules() -> BTreeMap<String, String> {
    let entries: &[(&str, &str)] = &[
        // --- Archives (compound extensions matched longest-first) ---
        ("tar.gz", "Archives/TAR"),
        ("tgz", "Archives/TAR"),
        ("tar.bz2", "Archives/TAR"),
        ("tbz2", "Archives/TAR"),
        ("tar.xz", "Archives/TAR"),
        ("txz", "Archives/TAR"),
        ("tar.zst", "Archives/TAR"),
        ("tzst", "Archives/TAR"),
        ("tar", "Archives/TAR"),
        ("gz", "Archives/TAR"),
        ("bz2", "Archives/TAR"),
        ("xz", "Archives/TAR"),
        ("zst", "Archives/TAR"),
        ("lz4", "Archives/TAR"),
        ("zip", "Archives/ZIP"),
        ("zipx", "Archives/ZIP"),
        ("7z", "Archives/7z"),
        ("rar", "Archives/RAR"),
        // --- Disk & VM Images ---
        ("iso", "Disk Images"),
        ("img", "Disk Images"),
        ("vhd", "Disk Images"),
        ("vhdx", "Disk Images"),
        ("qcow2", "Disk Images"),
        ("vmdk", "Disk Images"),
        ("ova", "Disk Images"),
        ("ovf", "Disk Images"),
        // --- Images & Photography ---
        ("jpg", "Images/Photos"),
        ("jpeg", "Images/Photos"),
        ("jpe", "Images/Photos"),
        ("jfif", "Images/Photos"),
        ("heic", "Images/Photos"),
        ("heif", "Images/Photos"),
        ("avif", "Images/Photos"),
        ("jxl", "Images/Photos"),
        ("tiff", "Images/Photos"),
        ("tif", "Images/Photos"),
        ("bmp", "Images/Photos"),
        ("webp", "Images/Photos"),
        ("png", "Images/PNG"),
        ("gif", "Images/GIF"),
        ("apng", "Images/GIF"),
        ("svg", "Images/Vector"),
        ("svgz", "Images/Vector"),
        ("eps", "Images/Vector"),
        ("ai", "Images/Vector"),
        ("cdr", "Images/Vector"),
        ("raw", "Images/RAW"),
        ("cr2", "Images/RAW"),
        ("cr3", "Images/RAW"),
        ("nef", "Images/RAW"),
        ("arw", "Images/RAW"),
        ("dng", "Images/RAW"),
        ("orf", "Images/RAW"),
        ("rw2", "Images/RAW"),
        ("pef", "Images/RAW"),
        ("ico", "Images/Design"),
        ("icns", "Images/Design"),
        ("psd", "Images/Design"),
        ("psb", "Images/Design"),
        ("xcf", "Images/Design"),
        ("kra", "Images/Design"),
        ("ora", "Images/Design"),
        // --- Videos & Subtitles ---
        ("mp4", "Videos"),
        ("m4v", "Videos"),
        ("mov", "Videos"),
        ("avi", "Videos"),
        ("wmv", "Videos"),
        ("flv", "Videos"),
        ("mpg", "Videos"),
        ("mpeg", "Videos"),
        ("3gp", "Videos"),
        ("mkv", "Videos"),
        ("webm", "Videos"),
        ("prproj", "Videos"),
        ("aep", "Videos"),
        ("drp", "Videos"),
        ("kdenlive", "Videos"),
        ("mlt", "Videos"),
        ("srt", "Videos/Subtitles"),
        ("vtt", "Videos/Subtitles"),
        ("ass", "Videos/Subtitles"),
        ("ssa", "Videos/Subtitles"),
        ("sub", "Videos/Subtitles"),
        ("idx", "Videos/Subtitles"),
        // --- Audio & Music ---
        ("mp3", "Audio"),
        ("aac", "Audio"),
        ("m4a", "Audio"),
        ("ogg", "Audio"),
        ("opus", "Audio"),
        ("wma", "Audio"),
        ("flac", "Audio"),
        ("wav", "Audio"),
        ("aiff", "Audio"),
        ("aif", "Audio"),
        ("alac", "Audio"),
        ("ape", "Audio"),
        ("wv", "Audio"),
        ("mid", "Audio"),
        ("midi", "Audio"),
        ("m3u", "Audio"),
        ("m3u8", "Audio"),
        ("pls", "Audio"),
        ("als", "Audio"),
        ("flp", "Audio"),
        ("aup3", "Audio"),
        // --- Documents & Publishing ---
        ("pdf", "Documents/PDF"),
        ("doc", "Documents/Word"),
        ("docx", "Documents/Word"),
        ("odt", "Documents/Word"),
        ("rtf", "Documents/Word"),
        ("pages", "Documents/Word"),
        ("xls", "Documents/Spreadsheets"),
        ("xlsx", "Documents/Spreadsheets"),
        ("ods", "Documents/Spreadsheets"),
        ("numbers", "Documents/Spreadsheets"),
        ("ppt", "Documents/Presentations"),
        ("pptx", "Documents/Presentations"),
        ("odp", "Documents/Presentations"),
        ("key", "Documents/Presentations"),
        ("txt", "Documents/Text"),
        ("log", "Documents/Text"),
        ("nfo", "Documents/Text"),
        ("md", "Documents/Text"),
        ("mdx", "Documents/Text"),
        ("rst", "Documents/Text"),
        ("org", "Documents/Text"),
        ("adoc", "Documents/Text"),
        ("tex", "Documents/Text"),
        ("bib", "Documents/Text"),
        ("sty", "Documents/Text"),
        ("cls", "Documents/Text"),
        ("epub", "Documents/eBooks"),
        ("mobi", "Documents/eBooks"),
        ("azw", "Documents/eBooks"),
        ("azw3", "Documents/eBooks"),
        ("djvu", "Documents/eBooks"),
        ("cbz", "Documents/eBooks"),
        ("cbr", "Documents/eBooks"),
        ("fb2", "Documents/eBooks"),
        // --- Data & Structured Config ---
        ("csv", "Data"),
        ("tsv", "Data"),
        ("parquet", "Data"),
        ("feather", "Data"),
        ("arrow", "Data"),
        ("json", "Data"),
        ("jsonl", "Data"),
        ("ndjson", "Data"),
        ("geojson", "Data"),
        ("yaml", "Data"),
        ("yml", "Data"),
        ("toml", "Data"),
        ("ini", "Data"),
        ("cfg", "Data"),
        ("conf", "Data"),
        ("xml", "Data"),
        ("sql", "Data"),
        ("sqlite", "Data"),
        ("sqlite3", "Data"),
        ("db", "Data"),
        ("duckdb", "Data"),
        ("mdb", "Data"),
        ("accdb", "Data"),
        // --- Installers & Packages ---
        ("pkg.tar.zst", "Installers"),
        ("deb", "Installers"),
        ("rpm", "Installers"),
        ("appimage", "Installers"),
        ("flatpak", "Installers"),
        ("flatpakref", "Installers"),
        ("snap", "Installers"),
        ("run", "Installers"),
        ("sh", "Installers"),
        ("exe", "Installers"),
        ("msi", "Installers"),
        ("msix", "Installers"),
        ("appx", "Installers"),
        ("bat", "Installers"),
        ("cmd", "Installers"),
        ("ps1", "Installers"),
        ("apk", "Installers"),
        ("apks", "Installers"),
        ("xapk", "Installers"),
        ("aab", "Installers"),
        ("dmg", "Installers"),
        ("pkg", "Installers"),
        // --- Code & Development ---
        ("py", "Code"),
        ("pyi", "Code"),
        ("ipynb", "Code"),
        ("js", "Code"),
        ("mjs", "Code"),
        ("cjs", "Code"),
        ("jsx", "Code"),
        ("ts", "Code"),
        ("mts", "Code"),
        ("cts", "Code"),
        ("tsx", "Code"),
        ("rs", "Code"),
        ("go", "Code"),
        ("c", "Code"),
        ("h", "Code"),
        ("cpp", "Code"),
        ("hpp", "Code"),
        ("cc", "Code"),
        ("cxx", "Code"),
        ("hh", "Code"),
        ("cs", "Code"),
        ("csx", "Code"),
        ("csproj", "Code"),
        ("sln", "Code"),
        ("java", "Code"),
        ("kt", "Code"),
        ("kts", "Code"),
        ("scala", "Code"),
        ("gradle", "Code"),
        ("jar", "Code"),
        ("bash", "Code"),
        ("zsh", "Code"),
        ("fish", "Code"),
        ("nu", "Code"),
        ("awk", "Code"),
        ("php", "Code"),
        ("rb", "Code"),
        ("erb", "Code"),
        ("dart", "Code"),
        ("swift", "Code"),
        ("r", "Code"),
        ("rmd", "Code"),
        ("jl", "Code"),
        ("patch", "Code"),
        ("diff", "Code"),
        ("wasm", "Code"),
        // --- Web Files & Saved Pages ---
        ("html", "Web"),
        ("htm", "Web"),
        ("css", "Web"),
        ("scss", "Web"),
        ("sass", "Web"),
        ("less", "Web"),
        ("vue", "Web"),
        ("svelte", "Web"),
        ("astro", "Web"),
        ("user.js", "Web"),
        ("user.css", "Web"),
        ("mhtml", "Web"),
        ("mht", "Web"),
        ("har", "Web"),
        ("webarchive", "Web"),
        // --- Design, Diagrams, 3D & CAD ---
        ("drawio", "Design"),
        ("excalidraw", "Design"),
        ("vsdx", "Design"),
        ("mmd", "Design"),
        ("puml", "Design"),
        ("fig", "Design"),
        ("xd", "Design"),
        ("sketch", "Design"),
        ("afdesign", "Design"),
        ("afphoto", "Design"),
        ("blend", "Design"),
        ("fbx", "Design"),
        ("obj", "Design"),
        ("stl", "Design"),
        ("3mf", "Design"),
        ("gltf", "Design"),
        ("glb", "Design"),
        ("step", "Design"),
        ("stp", "Design"),
        ("iges", "Design"),
        ("igs", "Design"),
        ("dae", "Design"),
        ("dwg", "Design"),
        ("dxf", "Design"),
        // --- Fonts ---
        ("woff", "Fonts"),
        ("woff2", "Fonts"),
        ("ttf", "Fonts"),
        ("otf", "Fonts"),
        ("ttc", "Fonts"),
        ("fon", "Fonts"),
        // --- Security, Certificates & Keys ---
        ("pem", "Security"),
        ("crt", "Security"),
        ("cer", "Security"),
        ("der", "Security"),
        ("pfx", "Security"),
        ("p12", "Security"),
        ("csr", "Security"),
        ("pub", "Security"),
        ("asc", "Security"),
        ("gpg", "Security"),
        ("sig", "Security"),
        ("kdbx", "Security"),
        ("age", "Security"),
        // --- Personal (Calendar, Contacts, Mail) ---
        ("ics", "Personal"),
        ("vcf", "Personal"),
        ("eml", "Personal"),
        ("msg", "Personal"),
        ("mbox", "Personal"),
        // --- Games & Mod Packages ---
        ("pak", "Games"),
        ("wad", "Games"),
        ("vpk", "Games"),
        ("mcworld", "Games"),
        ("mcpack", "Games"),
        ("mcaddon", "Games"),
        // --- Torrents ---
        ("torrent", "Torrents"),
        ("magnet", "Torrents"),
    ];

    entries
        .iter()
        .map(|(ext, dest)| ((*ext).to_string(), (*dest).to_string()))
        .collect()
}

/// Flat single-level rule map derived from [`default_rules`].
pub fn simple_rules() -> BTreeMap<String, String> {
    default_rules()
        .into_iter()
        .map(|(ext, dest)| {
            let top = first_segment(&dest).unwrap_or(dest.as_str()).to_string();
            (ext, top)
        })
        .collect()
}

/// Compact 6-category rule map covering the most common file types.
pub fn minimal_rules() -> BTreeMap<String, String> {
    let entries: &[(&str, &str)] = &[
        // Images
        ("jpg", "Images"),
        ("jpeg", "Images"),
        ("png", "Images"),
        ("gif", "Images"),
        ("webp", "Images"),
        ("heic", "Images"),
        ("svg", "Images"),
        ("bmp", "Images"),
        ("tiff", "Images"),
        ("ico", "Images"),
        // Documents
        ("pdf", "Documents"),
        ("doc", "Documents"),
        ("docx", "Documents"),
        ("odt", "Documents"),
        ("rtf", "Documents"),
        ("txt", "Documents"),
        ("md", "Documents"),
        ("xls", "Documents"),
        ("xlsx", "Documents"),
        ("csv", "Documents"),
        ("ppt", "Documents"),
        ("pptx", "Documents"),
        ("epub", "Documents"),
        // Videos
        ("mp4", "Videos"),
        ("mkv", "Videos"),
        ("mov", "Videos"),
        ("avi", "Videos"),
        ("webm", "Videos"),
        ("wmv", "Videos"),
        ("m4v", "Videos"),
        // Audio
        ("mp3", "Audio"),
        ("wav", "Audio"),
        ("flac", "Audio"),
        ("m4a", "Audio"),
        ("aac", "Audio"),
        ("ogg", "Audio"),
        ("opus", "Audio"),
        // Archives
        ("zip", "Archives"),
        ("rar", "Archives"),
        ("7z", "Archives"),
        ("tar", "Archives"),
        ("tar.gz", "Archives"),
        ("tgz", "Archives"),
        ("tar.xz", "Archives"),
        ("tar.zst", "Archives"),
        ("gz", "Archives"),
        // Installers
        ("exe", "Installers"),
        ("msi", "Installers"),
        ("deb", "Installers"),
        ("rpm", "Installers"),
        ("appimage", "Installers"),
        ("pkg.tar.zst", "Installers"),
        ("dmg", "Installers"),
        ("apk", "Installers"),
    ];
    entries
        .iter()
        .map(|(ext, dest)| ((*ext).to_string(), (*dest).to_string()))
        .collect()
}

/// Render a well-commented starter `config.toml` with the validated default configuration.
pub fn starter_toml(config: &Config) -> Result<String, CoreError> {
    let body = toml::to_string_pretty(config)
        .map_err(|err| CoreError::InvalidConfig(format!("failed to serialize config: {err}")))?;
    Ok(format!(
        "# FileSortify configuration\n\
         # Default interval is 7m (calm 5-10m range) with a 3m quiet period so active downloads are never interrupted.\n\
         # Custom intervals are supported, e.g. \"90s\", \"5m\", \"10m\", \"30m\", \"1h\".\n\n\
         {body}"
    ))
}

/// Resolve the OS-appropriate config file path (`$XDG_CONFIG_HOME/filesortify/config.toml` or `%APPDATA%`).
pub fn config_path() -> PathBuf {
    if let Some(dirs) = ProjectDirs::from("", "", "filesortify") {
        dirs.config_dir().join("config.toml")
    } else {
        PathBuf::from("config.toml")
    }
}

/// Resolve the OS-appropriate state directory for the undo journal and logs.
pub fn state_dir() -> PathBuf {
    if let Some(dirs) = ProjectDirs::from("", "", "filesortify") {
        dirs.state_dir()
            .unwrap_or_else(|| dirs.data_local_dir())
            .to_path_buf()
    } else {
        PathBuf::from(".")
    }
}

/// Resolve the OS-appropriate runtime directory for single-instance lockfiles.
pub fn runtime_dir() -> PathBuf {
    if let Some(dirs) = ProjectDirs::from("", "", "filesortify") {
        dirs.runtime_dir()
            .unwrap_or_else(|| dirs.data_local_dir())
            .to_path_buf()
    } else {
        std::env::temp_dir()
    }
}

/// Expand a leading `~` or `~/` to the user's home directory.
pub fn expand_tilde(path: &str) -> PathBuf {
    if path == "~" {
        if let Some(base) = BaseDirs::new() {
            return base.home_dir().to_path_buf();
        }
    }
    if let Some(rest) = path.strip_prefix("~/").or_else(|| path.strip_prefix("~\\")) {
        if let Some(base) = BaseDirs::new() {
            return base.home_dir().join(rest);
        }
    }
    PathBuf::from(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_is_valid_and_uses_seven_minute_interval() {
        let cfg = Config::default();
        assert_eq!(cfg.general.interval, Duration::from_secs(420));
        assert_eq!(cfg.general.min_age, Duration::from_secs(180));
        assert_eq!(cfg.general.fallback_dir, "Miscellaneous");
        assert!(cfg.validate().is_ok());
    }

    #[test]
    fn default_rules_cover_all_legacy_extensions() {
        let rules = default_rules();
        for ext in [
            "wav", "mp4", "jpg", "jpeg", "svg", "pdf", "ppt", "pptx", "zip", "rar", "mp3", "exe",
            "txt", "csv", "xlsx", "png", "gif", "html", "json", "cdr", "sql", "drawio", "cs",
            "torrent", "py",
        ] {
            assert!(rules.contains_key(ext), "missing legacy extension: {ext}");
        }
    }

    #[test]
    fn starter_toml_round_trips() {
        let cfg = Config::default();
        let text = starter_toml(&cfg).unwrap();
        let parsed: Config = toml::from_str(&text).unwrap();
        assert_eq!(parsed, cfg);
    }

    #[test]
    fn rejects_path_traversal_in_rules_and_fallback() {
        let mut cfg = Config::default();
        cfg.general.fallback_dir = "../escape".to_string();
        assert!(cfg.validate().is_err());

        let mut cfg = Config::default();
        cfg.rules.insert("pdf".to_string(), "/abs/path".to_string());
        assert!(cfg.validate().is_err());

        let mut cfg = Config::default();
        cfg.rules.insert("pdf".to_string(), "a/../b".to_string());
        assert!(cfg.validate().is_err());
    }

    #[test]
    fn update_config_defaults_and_backward_compat() {
        let cfg = Config::default();
        assert!(cfg.update.enabled);
        assert!(cfg.update.auto_install);
        assert_eq!(cfg.update.check_interval, Duration::from_secs(86_400));
        assert_eq!(cfg.update.repo, "Keval144/FileSortify");

        // Legacy configs without [update] still deserialize cleanly with defaults.
        let minimal = r#"
[general]
interval = "7m"
"#;
        let parsed: Config = toml::from_str(minimal).unwrap();
        assert_eq!(parsed.update, UpdateConfig::default());
        assert!(parsed.validate().is_ok());
    }

    #[test]
    fn rejects_invalid_update_repo_and_interval() {
        for bad_repo in [
            "",
            "just-owner",
            "a/b/c",
            "https://github.com/a/b",
            "../repo",
            "owner/..",
            "owner/bad repo",
        ] {
            let mut cfg = Config::default();
            cfg.update.repo = bad_repo.to_string();
            assert!(cfg.validate().is_err(), "expected error for {bad_repo:?}");
        }

        let mut cfg = Config::default();
        cfg.update.check_interval = Duration::ZERO;
        assert!(cfg.validate().is_err());
    }

    #[test]
    fn config_customization_helpers_and_presets_work() {
        let mut cfg = Config::default();
        cfg.set_value("interval", "10m").unwrap();
        assert_eq!(cfg.get_value("interval").unwrap(), "10m");
        cfg.set_value("min_age", "0s").unwrap();
        assert_eq!(cfg.get_value("min_age").unwrap(), "0s");
        cfg.set_value("mode", "timer").unwrap();
        assert_eq!(cfg.general.mode, WatchMode::Timer);
        cfg.set_value("fallback_dir", "none").unwrap();
        assert_eq!(cfg.general.fallback_dir, "");
        cfg.set_value("conflict_strategy", "skip").unwrap();
        assert_eq!(cfg.general.conflict_strategy, ConflictStrategy::Skip);
        cfg.set_value("ignore.dotfiles", "no").unwrap();
        assert!(!cfg.ignore.dotfiles);
        assert!(cfg.set_value("unknown_key", "1").is_err());
        assert!(cfg.set_value("interval", "0s").is_err());

        // Rule CRUD
        let (ext, cat) = cfg.set_rule(".WEBP", "Custom/WebP").unwrap();
        assert_eq!(ext, "webp");
        assert_eq!(cat, "Custom/WebP");
        assert!(cfg.set_rule("bad", "../escape").is_err());
        assert_eq!(cfg.remove_rule(".webp").as_deref(), Some("Custom/WebP"));

        // Presets
        cfg.apply_preset(RulePreset::Simple);
        assert_eq!(cfg.rules.get("pdf").map(String::as_str), Some("Documents"));
        cfg.apply_preset(RulePreset::Minimal);
        assert!(cfg.rules.len() < default_rules().len());
        cfg.apply_preset(RulePreset::Balanced);
        assert_eq!(
            cfg.rules.get("pdf").map(String::as_str),
            Some("Documents/PDF")
        );

        // Watch folders
        assert!(cfg.add_watch_dir("~/Desktop", false).unwrap());
        assert!(!cfg.add_watch_dir("~/Desktop", true).unwrap());
        assert!(cfg.remove_watch_dir("~/Desktop"));
        assert!(!cfg.remove_watch_dir("~/Desktop"));

        // Ignore lists
        assert!(cfg.add_ignore_extension(".bak").unwrap());
        assert!(!cfg.add_ignore_extension("BAK").unwrap());
        assert!(cfg.remove_ignore_extension("bak"));
        assert!(cfg.add_ignore_glob("*.tmp2").unwrap());
        assert!(!cfg.add_ignore_glob("*.TMP2").unwrap());
        assert!(cfg.remove_ignore_glob("*.tmp2"));
    }
}
