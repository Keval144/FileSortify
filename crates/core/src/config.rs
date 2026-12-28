//! Configuration schema, rich default categories, validation, and OS-standard paths.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};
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

/// Top-level `config.toml` schema.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// General daemon and safety settings.
    pub general: GeneralConfig,
    /// Ignore rules for active downloads, hidden files, and temporary artifacts.
    pub ignore: IgnoreConfig,
    /// Directories to watch and sort.
    pub watch: Vec<WatchConfig>,
    /// Extension and compound-extension category mappings (`ext -> relative/folder`).
    pub rules: BTreeMap<String, String>,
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

impl Default for Config {
    fn default() -> Self {
        Self {
            general: GeneralConfig::default(),
            ignore: IgnoreConfig::default(),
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

fn first_segment(rel: &str) -> Option<&str> {
    rel.split(['/', '\\'])
        .map(str::trim)
        .find(|seg| !seg.is_empty())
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
}
