//! Core state, icon decoding, and helpers for the optional `FileSortify` system tray.

use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{bail, Context, Result};
use filesortify_core::config::{expand_tilde, starter_toml, Config};
use filesortify_core::duration::format_duration;
use filesortify_core::executor::execute_plan;
use filesortify_core::planner::{plan_sort, probe_existing_destinations};
use filesortify_core::rules::RuleSet;
use filesortify_core::traits::{Clock, FsAdapter};

/// Embedded 96x96 PNG tray icon bytes.
pub const ICON_PNG_BYTES: &[u8] = include_bytes!("../../../assets/icon-96.png");

/// Actions emitted by the system tray menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayAction {
    /// Run a safe sweep immediately (still respecting `min_age`, ignore list, and locks).
    SortNow,
    /// Toggle paused state for the background timer/watchdog.
    TogglePause,
    /// Open `config.toml` in the user's default editor (creating a starter file if missing).
    OpenConfig,
    /// Exit the tray application cleanly.
    Quit,
}

/// Pure, testable state controller for the tray menu.
#[derive(Debug, Clone)]
pub struct TrayState {
    /// Effective configuration.
    pub config: Config,
    /// Path to `config.toml`.
    pub config_path: PathBuf,
    /// Path to `journal.jsonl`.
    pub journal_path: PathBuf,
    /// Optional watched directory overrides.
    pub dir_overrides: Vec<PathBuf>,
    /// Whether scheduled background sweeps are currently paused.
    pub paused: bool,
    /// Preview-only mode flag.
    pub dry_run: bool,
    /// Last short summary shown in the disabled status menu entry.
    pub last_summary: Option<String>,
}

impl TrayState {
    /// Create a new [`TrayState`].
    pub fn new(
        config: Config,
        config_path: PathBuf,
        journal_path: PathBuf,
        dir_overrides: Vec<PathBuf>,
        dry_run: bool,
    ) -> Self {
        Self {
            config,
            config_path,
            journal_path,
            dir_overrides,
            paused: false,
            dry_run,
            last_summary: None,
        }
    }

    /// Return the effective list of watched root directories.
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

    /// Format the status label shown at the top of the tray menu.
    pub fn status_text(&self) -> String {
        let interval = format_duration(self.config.general.interval);
        let prefix = if self.paused {
            "FileSortify — Paused".to_string()
        } else if self.dry_run {
            format!("FileSortify — Dry-run ({interval})")
        } else {
            format!("FileSortify — Active ({interval})")
        };
        match &self.last_summary {
            Some(summary) => format!("{prefix} · {summary}"),
            None => prefix,
        }
    }

    /// Label for the pause/resume toggle item.
    pub fn pause_label(&self) -> &'static str {
        if self.paused {
            "Resume"
        } else {
            "Pause"
        }
    }

    /// Flip the paused flag and return the new value.
    pub fn toggle_pause(&mut self) -> bool {
        self.paused = !self.paused;
        self.paused
    }

    /// Execute one safe sweep across watched roots using injected `fs` and `clock`.
    pub fn sort_now(&mut self, fs: &dyn FsAdapter, clock: &dyn Clock) -> Result<String> {
        let mut sweep_cfg = self.config.clone();
        // On-demand tray sweep has no prior tick state; rely on `min_age`, ignore list, and locks.
        sweep_cfg.general.stability_check = false;
        sweep_cfg.validate()?;

        let rules = RuleSet::compile(&sweep_cfg.rules, &sweep_cfg.ignore)?;
        let now = clock.now();
        let active_journal = if sweep_cfg.general.journal_enabled && !self.dry_run {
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
            let entries = fs
                .list_dir(&root)
                .with_context(|| format!("failed to list {}", root.display()))?;
            let dests =
                probe_existing_destinations(&root, &entries, &rules, &sweep_cfg, |p| fs.exists(p));
            let plan = plan_sort(
                &root,
                &entries,
                &dests,
                &rules,
                &sweep_cfg,
                now,
                |p| fs.is_locked(p),
                |_| true,
            );
            let report = execute_plan(&plan, fs, clock, self.dry_run, active_journal)?;
            moved += report.moved.len();
            skipped += report.skipped_count;
            failed += report.failed.len();
        }

        let summary = if self.dry_run {
            format!("would move {moved}, skipped {skipped}")
        } else if failed > 0 {
            format!("moved {moved}, skipped {skipped}, failed {failed}")
        } else {
            format!("moved {moved}, skipped {skipped}")
        };
        self.last_summary = Some(summary.clone());
        Ok(summary)
    }

    /// Ensure `config.toml` exists on disk, writing a starter template if missing.
    pub fn ensure_config_file(&self) -> Result<()> {
        if self.config_path.exists() {
            return Ok(());
        }
        if let Some(parent) = self.config_path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("failed to create {}", parent.display()))?;
        }
        let content = starter_toml(&self.config)?;
        fs::write(&self.config_path, content)
            .with_context(|| format!("failed to write {}", self.config_path.display()))?;
        Ok(())
    }
}

/// Decode a PNG image (RGBA or RGB) into tightly packed RGBA8 bytes plus `(width, height)`.
pub fn decode_icon_rgba(bytes: &[u8]) -> Result<(Vec<u8>, u32, u32)> {
    let decoder = png::Decoder::new(Cursor::new(bytes));
    let mut reader = decoder.read_info().context("failed to read PNG header")?;
    let buf_size = reader
        .output_buffer_size()
        .context("failed to determine PNG buffer size")?;
    let mut buf = vec![0; buf_size];
    let info = reader
        .next_frame(&mut buf)
        .context("failed to decode PNG frame")?;
    let raw = &buf[..info.buffer_size()];

    let rgba = match info.color_type {
        png::ColorType::Rgba => raw.to_vec(),
        png::ColorType::Rgb => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for chunk in raw.as_chunks::<3>().0 {
                out.extend_from_slice(&[chunk[0], chunk[1], chunk[2], 255]);
            }
            out
        }
        png::ColorType::GrayscaleAlpha => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for chunk in raw.as_chunks::<2>().0 {
                out.extend_from_slice(&[chunk[0], chunk[0], chunk[0], chunk[1]]);
            }
            out
        }
        png::ColorType::Grayscale => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for &g in raw {
                out.extend_from_slice(&[g, g, g, 255]);
            }
            out
        }
        png::ColorType::Indexed => bail!("unsupported PNG color type for icon: Indexed"),
    };

    Ok((rgba, info.width, info.height))
}

/// Open a file path with the operating system's default application.
pub fn open_path_with_default_app(path: &Path) -> Result<()> {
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
        .with_context(|| format!("failed to open {}", path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, SystemTime};

    use filesortify_core::testing::{FakeClock, InMemoryFs};

    use super::*;

    #[test]
    fn embedded_icon_decodes_to_rgba() {
        let (rgba, width, height) = decode_icon_rgba(ICON_PNG_BYTES).expect("valid PNG icon");
        assert!(width > 0 && height > 0);
        assert_eq!(rgba.len(), (width * height * 4) as usize);
    }

    #[test]
    fn toggle_pause_updates_status_and_label() {
        let state_cfg = Config::default();
        let mut state = TrayState::new(
            state_cfg,
            PathBuf::from("/tmp/config.toml"),
            PathBuf::from("/tmp/journal.jsonl"),
            vec![],
            false,
        );
        assert_eq!(state.pause_label(), "Pause");
        assert!(state.status_text().contains("Active"));
        assert!(state.toggle_pause());
        assert_eq!(state.pause_label(), "Resume");
        assert!(state.status_text().contains("Paused"));
        assert!(!state.toggle_pause());
        assert_eq!(state.pause_label(), "Pause");
    }

    #[test]
    fn sort_now_respects_min_age_and_moves_aged_files() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let dir = PathBuf::from("/downloads");
        let fs = InMemoryFs::new();
        let clock = FakeClock::new(SystemTime::UNIX_EPOCH + Duration::from_secs(1_000));

        fs.add_file(dir.join("aged.pdf"), 3, clock.now());
        clock.advance(Duration::from_secs(600));
        fs.add_file(dir.join("fresh.pdf"), 3, clock.now());

        let mut state = TrayState::new(
            Config::default(),
            tmp.path().join("config.toml"),
            tmp.path().join("journal.jsonl"),
            vec![dir.clone()],
            false,
        );

        let summary = state.sort_now(&fs, &clock).expect("sort succeeds");
        assert!(summary.contains("moved 1"), "unexpected summary: {summary}");
        assert!(fs.exists(&dir.join("Documents/PDF/aged.pdf")));
        assert!(fs.exists(&dir.join("fresh.pdf")));
        assert!(state.status_text().contains("moved 1, skipped 1"));
    }

    #[test]
    fn ensure_config_file_writes_starter_toml_once() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let cfg_path = tmp.path().join("nested").join("config.toml");
        let state = TrayState::new(
            Config::default(),
            cfg_path.clone(),
            tmp.path().join("journal.jsonl"),
            vec![],
            false,
        );

        state.ensure_config_file().expect("creates starter config");
        assert!(cfg_path.exists());
        let loaded = Config::load_from_path(&cfg_path).expect("valid generated config");
        assert_eq!(loaded.general.interval, Config::default().general.interval);
    }
}
