//! Headless CLI and calm deferred watchdog daemon for `FileSortify`.

mod interactive;
mod service;
mod update;

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};

use anyhow::{bail, Context, Result};
use clap::{CommandFactory, Parser, Subcommand, ValueEnum};
use clap_complete::{generate, Shell};
use filesortify_core::config::{
    config_path, expand_tilde, runtime_dir, Config, RulePreset, WatchMode, CONFIG_KEYS,
};
use filesortify_core::duration::{format_duration, parse_duration, parse_duration_allow_zero};
use filesortify_core::executor::{execute_plan, ExecutionReport};
use filesortify_core::fs_real::{RealClock, StdFsAdapter};
use filesortify_core::journal::{journal_path, read_batches, undo_batch, undo_latest};
use filesortify_core::planner::{plan_sort, probe_existing_destinations, SkipReason};
use filesortify_core::rules::{MatchOutcome, RuleSet};
use filesortify_core::traits::{Clock, FsAdapter};
use filesortify_watch::{run_watchdog, InstanceLock, WatchOptions};
use serde::Serialize;

#[derive(Debug, Parser)]
#[command(
    name = "filesortify",
    version,
    about = "Calm, ultra-lightweight automatic file organizer for Linux and Windows",
    long_about = "\
Calm, ultra-lightweight automatic file organizer for Linux and Windows.

Run `filesortify` with no arguments in a terminal to open the friendly
interactive menu (preview, sort, setup wizard, customize rules & settings,
undo, background service, and filename tester).",
    after_help = "\
Quick Start:
  filesortify                              Open the friendly interactive menu
  filesortify setup                        Guided step-by-step setup wizard
  filesortify run --dry-run                Preview what would be sorted
  filesortify folders add ~/Desktop        Add another folder to organize
  filesortify rules add webp Images/WebP   Customize an extension rule
  filesortify config set interval 10m      Change any setting without editing TOML
  filesortify service install              Enable automatic background sorting

Examples:
  filesortify init
  filesortify run --dry-run
  filesortify --dir ~/Downloads
  filesortify watch --mode hybrid --interval 7m
  filesortify rules check backup.tar.gz
  filesortify service install --mode timer --interval 7m"
)]
struct Cli {
    /// Override path to config.toml
    #[arg(long, global = true)]
    config: Option<PathBuf>,

    /// Override path to journal.jsonl
    #[arg(long, global = true)]
    journal: Option<PathBuf>,

    /// Override watched directories (repeatable)
    #[arg(long = "dir", global = true)]
    dirs: Vec<PathBuf>,

    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Open the interactive home menu (same as running `filesortify` in a terminal)
    #[command(after_help = "\
Examples:
  filesortify menu
  filesortify menu --dir ~/Downloads")]
    Menu,
    /// Guided step-by-step setup wizard (folders, folder style, timing, safety, service)
    #[command(after_help = "\
Examples:
  filesortify setup
  filesortify setup --force
  filesortify --config ~/custom/config.toml setup")]
    Setup {
        /// Skip confirmation if config.toml already exists
        #[arg(long)]
        force: bool,
    },
    /// Write a starter config.toml with safe 7m interval and rich default categories
    #[command(after_help = "\
Examples:
  filesortify init
  filesortify init --defaults
  filesortify init --force
  filesortify --config /path/to/config.toml init")]
    Init {
        /// Overwrite existing config.toml
        #[arg(long)]
        force: bool,
        /// Write default config directly without launching the interactive wizard
        #[arg(long, short = 'y', visible_alias = "defaults")]
        yes: bool,
    },
    /// Execute a single deferred sweep (safe one-shot; ideal for systemd timers / Task Scheduler)
    #[command(after_help = "\
Examples:
  filesortify run --dry-run
  filesortify run --dir ~/Downloads
  filesortify run --dir ~/Downloads --min-age 0s
  filesortify run --dry-run --json")]
    Run {
        /// Preview planned moves without modifying files
        #[arg(long)]
        dry_run: bool,
        /// Output machine-readable JSON
        #[arg(long)]
        json: bool,
        /// Override minimum quiet period (e.g. 3m, 30s, 0s)
        #[arg(long)]
        min_age: Option<String>,
    },
    /// Run the headless deferred watchdog daemon
    #[command(after_help = "\
Examples:
  filesortify watch
  filesortify watch --mode hybrid --interval 10m
  filesortify watch --mode timer --interval 5m --dry-run
  filesortify watch --dir ~/Downloads --max-ticks 1 --json")]
    Watch {
        /// Override sweep interval (e.g. 7m, 5m, 10m, 90s, 1h)
        #[arg(long)]
        interval: Option<String>,
        /// Override watchdog mode
        #[arg(long, value_enum)]
        mode: Option<ModeArg>,
        /// Preview planned moves without modifying files
        #[arg(long)]
        dry_run: bool,
        /// Emit per-tick JSON lines
        #[arg(long)]
        json: bool,
        /// Stop after N sweep ticks
        #[arg(long)]
        max_ticks: Option<usize>,
        /// Disable background GitHub Release auto-update checks for this run
        #[arg(long)]
        no_auto_update: bool,
    },
    /// Check GitHub Releases for updates and install verified binaries
    #[command(after_help = "\
Examples:
  filesortify update --check
  filesortify update
  filesortify update --check --json
  filesortify update --force")]
    Update {
        /// Check for a newer release without downloading or installing
        #[arg(long)]
        check: bool,
        /// Reinstall latest release and bypass package-manager/dev-build guards
        #[arg(long)]
        force: bool,
        /// Output machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Launch the optional interactive terminal UI (filesortify-tui)
    #[command(after_help = "\
Examples:
  filesortify tui
  filesortify tui --dir ~/Downloads
  filesortify tui --config ~/custom/config.toml")]
    Tui,
    /// Show current configuration, watched folder summary, and last undo batch
    #[command(after_help = "\
Examples:
  filesortify status
  filesortify status --dir ~/Downloads
  filesortify status --json")]
    Status {
        /// Output machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Roll back the most recent move batch (or a specific batch ID)
    #[command(after_help = "\
Examples:
  filesortify undo --dry-run
  filesortify undo
  filesortify undo --batch batch-1700000000-001
  filesortify undo --dry-run --json")]
    Undo {
        /// Roll back a specific batch ID instead of the latest
        #[arg(long)]
        batch: Option<String>,
        /// Preview rollback without moving files
        #[arg(long)]
        dry_run: bool,
        /// Output machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Add, remove, list, preset, or test file classification rules
    #[command(after_help = "\
Examples:
  filesortify rules list
  filesortify rules list --filter pdf
  filesortify rules add webp Images/WebP
  filesortify rules remove webp
  filesortify rules preset simple
  filesortify rules check backup.tar.gz")]
    Rules {
        #[command(subcommand)]
        action: RulesAction,
    },
    /// Add, remove, or list watched folders
    #[command(after_help = "\
Examples:
  filesortify folders list
  filesortify folders add ~/Desktop
  filesortify folders remove ~/Desktop")]
    Folders {
        #[command(subcommand)]
        action: FoldersAction,
    },
    /// Manage ignored extensions, globs, and safety skips
    #[command(after_help = "\
Examples:
  filesortify ignore list
  filesortify ignore add bak
  filesortify ignore add '*.tmp2'
  filesortify ignore remove bak")]
    Ignore {
        #[command(subcommand)]
        action: IgnoreAction,
    },
    /// View, edit, validate, or update settings without hand-editing TOML
    #[command(after_help = "\
Examples:
  filesortify config show
  filesortify config set interval 10m
  filesortify config set fallback_dir none
  filesortify config edit
  filesortify config check")]
    Config {
        #[command(subcommand)]
        action: ConfigAction,
    },
    /// Manage OS background scheduling (systemd --user on Linux, Task Scheduler on Windows)
    #[command(after_help = "\
Examples:
  filesortify service install --mode timer --interval 7m
  filesortify service status
  filesortify service uninstall")]
    Service {
        #[command(subcommand)]
        action: ServiceAction,
    },
    /// Generate shell completion scripts
    #[command(after_help = "\
Examples:
  filesortify completions bash > ~/.local/share/bash-completion/completions/filesortify
  filesortify completions zsh > ~/.zfunc/_filesortify
  filesortify completions fish > ~/.config/fish/completions/filesortify.fish
  filesortify completions powershell > filesortify.ps1")]
    Completions {
        /// Target shell
        shell: Shell,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum ModeArg {
    Hybrid,
    Timer,
}

impl From<ModeArg> for WatchMode {
    fn from(value: ModeArg) -> Self {
        match value {
            ModeArg::Hybrid => Self::Hybrid,
            ModeArg::Timer => Self::Timer,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum PresetArg {
    Balanced,
    Simple,
    Minimal,
}

impl From<PresetArg> for RulePreset {
    fn from(value: PresetArg) -> Self {
        match value {
            PresetArg::Balanced => Self::Balanced,
            PresetArg::Simple => Self::Simple,
            PresetArg::Minimal => Self::Minimal,
        }
    }
}

#[derive(Debug, Subcommand)]
pub(crate) enum RulesAction {
    /// List configured extension rules grouped by category
    #[command(after_help = "\
Examples:
  filesortify rules list
  filesortify rules list --filter img
  filesortify rules list --category Documents
  filesortify rules list --json")]
    List {
        /// Filter by extension or category substring
        #[arg(long)]
        filter: Option<String>,
        /// Show only rules inside this category prefix
        #[arg(long)]
        category: Option<String>,
        /// Output machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Test how a single filename would be classified without touching disk
    #[command(after_help = "\
Examples:
  filesortify rules check report.pdf
  filesortify rules check backup.tar.gz
  filesortify rules check movie.mp4.crdownload --json")]
    Check {
        /// Filename to test (e.g. "report.pdf", "backup.tar.gz", "file.crdownload")
        filename: String,
        /// Output machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Add or update a rule mapping an extension to a category folder
    #[command(after_help = "\
Examples:
  filesortify rules add webp Images/WebP
  filesortify rules add tar.zst Archives/ZST
  filesortify rules add .iso Disks")]
    Add {
        /// Extension (with or without leading dot, e.g. webp or tar.gz)
        extension: String,
        /// Relative destination folder (e.g. Images/WebP or Documents)
        category: String,
    },
    /// Remove an extension rule (files with this extension fall back to `fallback_dir`)
    #[command(
        visible_alias = "rm",
        after_help = "\
Examples:
  filesortify rules remove webp
  filesortify rules rm .log"
    )]
    Remove {
        /// Extension to remove
        extension: String,
    },
    /// Switch all rules to a built-in layout preset (balanced, simple, minimal)
    #[command(after_help = "\
Examples:
  filesortify rules preset balanced
  filesortify rules preset simple
  filesortify rules preset minimal")]
    Preset {
        /// Layout preset name
        #[arg(value_enum)]
        preset: PresetArg,
    },
    /// Reset all extension rules back to built-in balanced defaults
    #[command(after_help = "\
Examples:
  filesortify rules reset")]
    Reset,
}

#[derive(Debug, Subcommand)]
enum FoldersAction {
    /// List currently watched folders
    #[command(after_help = "\
Examples:
  filesortify folders list
  filesortify folders list --json")]
    List {
        /// Output machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Add a folder to be organized automatically
    #[command(after_help = "\
Examples:
  filesortify folders add ~/Desktop
  filesortify folders add ~/Documents/Inbox")]
    Add {
        /// Folder path (supports ~/)
        path: String,
        /// Enable recursive sorting (off by default to prevent sort loops)
        #[arg(long)]
        recursive: bool,
    },
    /// Stop watching a folder
    #[command(
        visible_alias = "rm",
        after_help = "\
Examples:
  filesortify folders remove ~/Desktop
  filesortify folders rm ~/Desktop"
    )]
    Remove {
        /// Folder path to remove
        path: String,
    },
}

#[derive(Debug, Subcommand)]
enum IgnoreAction {
    /// List ignored extensions, globs, and dotfile/symlink flags
    #[command(after_help = "\
Examples:
  filesortify ignore list
  filesortify ignore list --json")]
    List {
        /// Output machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Add an extension (e.g. bak) or glob pattern (e.g. *.tmp2) to the ignore list
    #[command(after_help = "\
Examples:
  filesortify ignore add bak
  filesortify ignore add '*.tmp2'
  filesortify ignore add 'secret*' --glob")]
    Add {
        /// Extension or glob pattern to ignore
        pattern: String,
        /// Force treating pattern as a filename glob
        #[arg(long)]
        glob: bool,
    },
    /// Remove an extension or glob pattern from the ignore list
    #[command(
        visible_alias = "rm",
        after_help = "\
Examples:
  filesortify ignore remove bak
  filesortify ignore remove '*.tmp2'"
    )]
    Remove {
        /// Extension or glob pattern to remove
        pattern: String,
        /// Force treating pattern as a filename glob
        #[arg(long)]
        glob: bool,
    },
}

#[derive(Debug, Subcommand)]
enum ConfigAction {
    /// Parse and validate config.toml
    #[command(after_help = "\
Examples:
  filesortify config check
  filesortify config check --json
  filesortify --config ~/custom/config.toml config check")]
    Check {
        /// Output machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Print all effective settings grouped cleanly
    #[command(after_help = "\
Examples:
  filesortify config show
  filesortify config show --json")]
    Show {
        /// Output machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Print paths to config.toml and journal.jsonl
    #[command(after_help = "\
Examples:
  filesortify config path
  filesortify config path --json")]
    Path {
        /// Output machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Print the effective value of a single config key
    #[command(after_help = "\
Examples:
  filesortify config get interval
  filesortify config get fallback_dir
  filesortify config get ignore.dotfiles")]
    Get {
        /// Config key (e.g. interval, `min_age`, mode, `fallback_dir`)
        key: String,
    },
    /// Update a single setting in config.toml with validation
    #[command(after_help = "\
Valid keys:
  mode, interval, min_age, stability_check, fallback_dir, conflict_strategy,
  dry_run, journal_enabled, case_insensitive_collisions, check_locks,
  dirty_set_cap, ignore.dotfiles, ignore.symlinks, update.enabled,
  update.auto_install, update.check_interval, update.repo

Examples:
  filesortify config set interval 10m
  filesortify config set min_age 5m
  filesortify config set fallback_dir none
  filesortify config set conflict_strategy skip
  filesortify config set ignore.dotfiles false")]
    Set {
        /// Config key to update
        key: String,
        /// New value
        value: String,
    },
    /// Open config.toml in $VISUAL, $EDITOR, or the OS default editor
    #[command(after_help = "\
Examples:
  filesortify config edit")]
    Edit,
}

#[derive(Debug, Subcommand)]
enum ServiceAction {
    /// Install and enable the background timer or daemon
    #[command(after_help = "\
Examples:
  filesortify service install
  filesortify service install --mode timer --interval 7m
  filesortify service install --mode hybrid --interval 10m")]
    Install {
        /// Override interval (defaults to config interval, 7m)
        #[arg(long)]
        interval: Option<String>,
        /// Mode: timer (0 MB idle RAM one-shot) or hybrid (persistent daemon)
        #[arg(long, value_enum, default_value = "timer")]
        mode: ModeArg,
    },
    /// Disable and remove the background timer/service
    #[command(after_help = "\
Examples:
  filesortify service uninstall")]
    Uninstall,
    /// Check background service status
    #[command(after_help = "\
Examples:
  filesortify service status
  filesortify service status --json")]
    Status {
        /// Output machine-readable JSON
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Serialize)]
struct RunOutput {
    root: PathBuf,
    report: ExecutionReport,
}

#[derive(Debug, Serialize)]
struct RuleCheckOutput {
    filename: String,
    decision: String,
    matched_extension: Option<String>,
    destination: Option<String>,
}

#[derive(Debug, Serialize)]
struct StatusDir {
    path: PathBuf,
    exists: bool,
    eligible: usize,
    skipped: usize,
}

#[derive(Debug, Serialize)]
struct StatusOutput {
    config_path: PathBuf,
    config_exists: bool,
    journal_path: PathBuf,
    mode: WatchMode,
    interval: String,
    min_age: String,
    fallback_dir: String,
    rule_count: usize,
    category_count: usize,
    last_batch_id: Option<String>,
    total_batches: usize,
    auto_update: bool,
    update_check_interval: String,
    cached_latest_version: Option<String>,
    watch_dirs: Vec<StatusDir>,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    if let Ok(exe) = std::env::current_exe() {
        update::cleanup_stale_backup(&exe);
    }
    let cfg_path = cli.config.clone().unwrap_or_else(config_path);
    let jnl_path = cli.journal.clone().unwrap_or_else(journal_path);
    let dirs = cli.dirs;

    let Some(command) = cli.command else {
        if dirs.is_empty() {
            if interactive::is_interactive_tty() {
                return interactive::run_home_menu(&cfg_path, &jnl_path, &dirs, &|| {
                    let mut cmd = Cli::command();
                    cmd.print_help()?;
                    println!();
                    Ok(())
                });
            }
            let mut cmd = Cli::command();
            cmd.print_help()?;
            println!();
            return Ok(());
        }
        cmd_status(&cfg_path, &jnl_path, &dirs, false)?;
        println!(
            "\nTip: run `filesortify run --dir <DIR> --dry-run` to preview, `filesortify run --dir <DIR>` to sort, or `filesortify tui --dir <DIR>` for the TUI."
        );
        return Ok(());
    };

    match command {
        Commands::Menu => interactive::run_home_menu(&cfg_path, &jnl_path, &dirs, &|| {
            let mut cmd = Cli::command();
            cmd.print_help()?;
            println!();
            Ok(())
        }),
        Commands::Setup { force } => {
            interactive::run_setup_wizard(&cfg_path, &jnl_path, &dirs, force)
        }
        Commands::Init { force, yes } => cmd_init(&cfg_path, &jnl_path, &dirs, force, yes),
        Commands::Run {
            dry_run,
            json,
            min_age,
        } => cmd_run(&cfg_path, &jnl_path, dirs, dry_run, json, min_age),
        Commands::Watch {
            interval,
            mode,
            dry_run,
            json,
            max_ticks,
            no_auto_update,
        } => cmd_watch(
            &cfg_path,
            &jnl_path,
            interval.as_deref(),
            mode,
            dirs,
            dry_run,
            json,
            max_ticks,
            no_auto_update,
        ),
        Commands::Update { check, force, json } => cmd_update(&cfg_path, check, force, json),
        Commands::Tui => cmd_tui(&cfg_path, &jnl_path, &dirs),
        Commands::Status { json } => cmd_status(&cfg_path, &jnl_path, &dirs, json),
        Commands::Undo {
            batch,
            dry_run,
            json,
        } => cmd_undo(&jnl_path, batch, dry_run, json),
        Commands::Rules { action } => cmd_rules(&cfg_path, action),
        Commands::Folders { action } => cmd_folders(&cfg_path, action),
        Commands::Ignore { action } => cmd_ignore(&cfg_path, action),
        Commands::Config { action } => cmd_config(&cfg_path, &jnl_path, &action),
        Commands::Service { action } => cmd_service(&cfg_path, action),
        Commands::Completions { shell } => {
            let mut cmd = Cli::command();
            generate(shell, &mut cmd, "filesortify", &mut io::stdout());
            Ok(())
        }
    }
}

fn cmd_init(
    cfg_path: &Path,
    jnl_path: &Path,
    dirs: &[PathBuf],
    force: bool,
    yes: bool,
) -> Result<()> {
    if !yes && interactive::is_interactive_tty() {
        return interactive::run_setup_wizard(cfg_path, jnl_path, dirs, force);
    }
    if cfg_path.exists() && !force {
        bail!(
            "config already exists at {} (use --force to overwrite or `filesortify setup` to customize)",
            cfg_path.display()
        );
    }
    let cfg = Config::default();
    cfg.save_to_path(cfg_path)?;
    println!("Wrote starter config to {}", cfg_path.display());
    println!(
        "Defaults: mode=hybrid, interval={}, min_age={}, rules={}, categories={}",
        format_duration(cfg.general.interval),
        format_duration(cfg.general.min_age),
        cfg.rules.len(),
        unique_categories(&cfg).len()
    );
    println!("Tip: run `filesortify setup` for the guided wizard, or `filesortify` for the interactive menu.");
    Ok(())
}

pub(crate) fn cmd_run(
    cfg_path: &Path,
    jnl_path: &Path,
    dirs: Vec<PathBuf>,
    dry_run: bool,
    json: bool,
    min_age: Option<String>,
) -> Result<()> {
    let mut cfg = Config::load_or_default(cfg_path)?;
    if let Some(age_str) = min_age {
        cfg.general.min_age = parse_duration_allow_zero(&age_str)?;
    }
    // One-shot `run` has no prior daemon tick, so rely on `min_age`, ignore list, and lock checks.
    cfg.general.stability_check = false;
    cfg.validate()?;

    let rules = RuleSet::compile(&cfg.rules, &cfg.ignore)?;
    let fs_adapter = StdFsAdapter;
    let clock = RealClock;
    let now = clock.now();
    let roots = if dirs.is_empty() {
        cfg.watch.iter().map(|w| expand_tilde(&w.path)).collect()
    } else {
        dirs
    };
    let effective_dry = dry_run || cfg.general.dry_run;
    let active_journal = if cfg.general.journal_enabled && !effective_dry {
        Some(jnl_path)
    } else {
        None
    };

    let mut outputs = Vec::with_capacity(roots.len());
    for root in roots {
        if !root.exists() {
            if !json {
                eprintln!("Skipping missing directory: {}", root.display());
            }
            continue;
        }
        let entries = fs_adapter
            .list_dir(&root)
            .with_context(|| format!("failed to list {}", root.display()))?;
        let dests =
            probe_existing_destinations(&root, &entries, &rules, &cfg, |p| fs_adapter.exists(p));
        let plan = plan_sort(
            &root,
            &entries,
            &dests,
            &rules,
            &cfg,
            now,
            |p| fs_adapter.is_locked(p),
            |_| true,
        );
        let report = execute_plan(&plan, &fs_adapter, &clock, effective_dry, active_journal)?;
        outputs.push(RunOutput { root, report });
    }

    if json {
        println!("{}", serde_json::to_string_pretty(&outputs)?);
    } else {
        for out in &outputs {
            let verb = if out.report.dry_run {
                "Would move"
            } else {
                "Moved"
            };
            println!(
                "[{}] {verb} {} file(s), skipped {}, failed {}",
                out.root.display(),
                out.report.moved.len(),
                out.report.skipped_count,
                out.report.failed.len()
            );
            for mv in &out.report.moved {
                println!(
                    "  {} -> {}",
                    mv.src.file_name().unwrap_or_default().to_string_lossy(),
                    mv.dst.strip_prefix(&out.root).unwrap_or(&mv.dst).display()
                );
            }
            for fail in &out.report.failed {
                eprintln!("  ERROR {}: {}", fail.src.display(), fail.error);
            }
            if let Some(batch) = &out.report.batch_id {
                println!("  Batch ID: {batch} (undo with `filesortify undo --batch {batch}`)");
            }
        }
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn cmd_watch(
    cfg_path: &Path,
    jnl_path: &Path,
    interval: Option<&str>,
    mode: Option<ModeArg>,
    dirs: Vec<PathBuf>,
    dry_run: bool,
    json: bool,
    max_ticks: Option<usize>,
    no_auto_update: bool,
) -> Result<()> {
    let cfg = Config::load_or_default(cfg_path)?;
    let interval_override = interval.map(parse_duration).transpose()?;
    let mode_override = mode.map(WatchMode::from);

    let lock_path = runtime_dir().join("filesortify.lock");
    let instance_lock = InstanceLock::acquire(&lock_path)?;

    let shutdown = Arc::new(AtomicBool::new(false));
    let wake = Arc::new((Mutex::new(false), Condvar::new()));
    let restart_after_update = Arc::new(AtomicBool::new(false));

    {
        let shutdown_sig = Arc::clone(&shutdown);
        let wake_sig = Arc::clone(&wake);
        let _ = ctrlc::set_handler(move || {
            shutdown_sig.store(true, Ordering::Relaxed);
            let (lock, cvar) = &*wake_sig;
            let mut flag = lock.lock().expect("wake mutex poisoned");
            *flag = true;
            cvar.notify_all();
        });
    }

    let effective_interval = interval_override.unwrap_or(cfg.general.interval);
    let effective_mode = mode_override.unwrap_or(cfg.general.mode);
    let effective_dry = dry_run || cfg.general.dry_run;
    let auto_update_active =
        cfg.update.enabled && !no_auto_update && !effective_dry && max_ticks.is_none();
    if !json {
        println!(
            "FileSortify watch started (mode={effective_mode:?}, interval={}, min_age={}, dry_run={effective_dry}, auto_update={auto_update_active})",
            format_duration(effective_interval),
            format_duration(cfg.general.min_age)
        );
    }

    let options = WatchOptions {
        watch_dirs: dirs,
        interval_override,
        mode_override,
        dry_run: effective_dry,
        config_file: Some(cfg_path.to_path_buf()),
        journal_file: Some(jnl_path.to_path_buf()),
        max_ticks,
        wake: Some(Arc::clone(&wake)),
        shutdown: Arc::clone(&shutdown),
    };

    let update_cfg = cfg.update.clone();
    let update_state_file = update::update_state_path();
    let mut update_state = update::load_state(&update_state_file);
    let update_shutdown = Arc::clone(&shutdown);
    let update_wake = Arc::clone(&wake);
    let update_restart = Arc::clone(&restart_after_update);

    let fs_adapter = StdFsAdapter;
    let clock = RealClock;
    run_watchdog(cfg, &options, &fs_adapter, &clock, |summaries| {
        if json {
            let line: Vec<RunOutput> = summaries
                .iter()
                .map(|s| RunOutput {
                    root: s.root.clone(),
                    report: s.report.clone(),
                })
                .collect();
            if let Ok(encoded) = serde_json::to_string(&line) {
                println!("{encoded}");
            }
        } else {
            for s in summaries {
                if !s.report.moved.is_empty() || !s.report.failed.is_empty() {
                    let scan = if s.used_full_scan { "full" } else { "dirty" };
                    println!(
                        "[{}] tick ({scan}, inspected {}): moved {}, skipped {}, failed {}",
                        s.root.display(),
                        s.inspected,
                        s.report.moved.len(),
                        s.report.skipped_count,
                        s.report.failed.len()
                    );
                }
            }
        }

        if auto_update_active {
            let now_unix = update::now_unix_secs();
            if update::should_check(&update_state, now_unix, update_cfg.check_interval) {
                update_state.last_checked_unix = now_unix;
                if let (Some(target), Ok(exe_path)) =
                    (update::current_target(), std::env::current_exe())
                {
                    let client = update::UreqReleaseClient::new(std::time::Duration::from_secs(60));
                    match update::check_and_apply(
                        &client,
                        &update_cfg,
                        update::CURRENT_VERSION,
                        target,
                        &exe_path,
                        &update_state_file,
                        now_unix,
                        update_cfg.auto_install,
                        false,
                    ) {
                        Ok(outcome) => {
                            if outcome.installed {
                                if json {
                                    if let Ok(encoded) = serde_json::to_string(&outcome) {
                                        println!("{encoded}");
                                    }
                                } else {
                                    println!(
                                        "filesortify: updated {} -> {}; restarting daemon",
                                        outcome.current_version, outcome.latest_version
                                    );
                                }
                                update_restart.store(true, Ordering::Release);
                                update_shutdown.store(true, Ordering::Relaxed);
                                let (lock, cvar) = &*update_wake;
                                let mut flag = lock.lock().expect("wake mutex poisoned");
                                *flag = true;
                                cvar.notify_all();
                            } else if outcome.status == "update_available"
                                || outcome.status == "managed_install"
                            {
                                let already_notified =
                                    update_state.last_notified_version.as_deref()
                                        == Some(outcome.latest_version.as_str());
                                if !already_notified {
                                    update_state.last_notified_version =
                                        Some(outcome.latest_version.clone());
                                    let _ = update::save_state(&update_state_file, &update_state);
                                    if json {
                                        if let Ok(encoded) = serde_json::to_string(&outcome) {
                                            println!("{encoded}");
                                        }
                                    } else {
                                        let detail = outcome
                                            .message
                                            .as_deref()
                                            .unwrap_or("run `filesortify update`");
                                        println!(
                                            "filesortify: update available {} -> {} ({detail})",
                                            outcome.current_version, outcome.latest_version
                                        );
                                    }
                                }
                            }
                        }
                        Err(err) => {
                            eprintln!("filesortify: update check failed ({err})");
                        }
                    }
                }
            }
        }
    })?;

    // Release the single-instance lock before replacing/relaunching the daemon process.
    drop(instance_lock);
    if restart_after_update.load(Ordering::Acquire) {
        update::restart_self()?;
    }

    Ok(())
}

fn cmd_update(cfg_path: &Path, check_only: bool, force: bool, json: bool) -> Result<()> {
    let cfg = Config::load_or_default(cfg_path)?;
    let target = update::current_target().context(
        "no prebuilt release binary is published for this OS/architecture; update via Cargo or source",
    )?;
    let exe_path =
        std::env::current_exe().context("failed to resolve current filesortify executable path")?;
    let state_path = update::update_state_path();
    let now_unix = update::now_unix_secs();
    let timeout = if check_only { 15 } else { 60 };
    let client = update::UreqReleaseClient::new(std::time::Duration::from_secs(timeout));

    let outcome = update::check_and_apply(
        &client,
        &cfg.update,
        update::CURRENT_VERSION,
        target,
        &exe_path,
        &state_path,
        now_unix,
        !check_only,
        force,
    )?;

    if json {
        println!("{}", serde_json::to_string_pretty(&outcome)?);
    } else {
        match outcome.status {
            "up_to_date" => {
                println!("FileSortify is up to date (v{}).", outcome.current_version);
                if let Some(msg) = &outcome.message {
                    println!("  {msg}");
                }
            }
            "update_available" | "managed_install" => {
                println!(
                    "Update available: v{} -> v{}",
                    outcome.current_version, outcome.latest_version
                );
                println!("  Release: {}", outcome.release_url);
                if let Some(msg) = &outcome.message {
                    println!("  {msg}");
                }
            }
            "updated" => {
                println!(
                    "Updated FileSortify: v{} -> v{}",
                    outcome.current_version, outcome.latest_version
                );
                if outcome.tui_updated {
                    println!("  Also updated sibling filesortify-tui.");
                }
                println!("  If a daemon is currently running, restart it to use the new version.");
            }
            _ => {}
        }
    }

    Ok(())
}

pub(crate) fn cmd_tui(cfg_path: &Path, jnl_path: &Path, dirs: &[PathBuf]) -> Result<()> {
    let bin_name = if cfg!(windows) {
        "filesortify-tui.exe"
    } else {
        "filesortify-tui"
    };
    let sibling = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join(bin_name)))
        .filter(|p| p.exists());
    let target = sibling.unwrap_or_else(|| PathBuf::from(bin_name));

    let mut cmd = std::process::Command::new(&target);
    cmd.arg("--config").arg(cfg_path);
    cmd.arg("--journal").arg(jnl_path);
    for dir in dirs {
        cmd.arg("--dir").arg(dir);
    }

    let status = cmd.status().with_context(|| {
        format!(
            "failed to launch {bin_name} (looked at {}). Install filesortify >= 0.2.1 or build with `cargo build --release -p filesortify-tui`",
            target.display()
        )
    })?;
    if !status.success() {
        std::process::exit(status.code().unwrap_or(1));
    }
    Ok(())
}

fn cmd_status(cfg_path: &Path, jnl_path: &Path, dirs: &[PathBuf], json: bool) -> Result<()> {
    let cfg = Config::load_or_default(cfg_path)?;
    let rules = RuleSet::compile(&cfg.rules, &cfg.ignore)?;
    let batches = read_batches(jnl_path).unwrap_or_default();
    let fs_adapter = StdFsAdapter;
    let now = RealClock.now();

    let roots: Vec<PathBuf> = if dirs.is_empty() {
        cfg.watch.iter().map(|w| expand_tilde(&w.path)).collect()
    } else {
        dirs.to_vec()
    };

    let mut watch_dirs = Vec::new();
    for root in roots {
        if !root.exists() {
            watch_dirs.push(StatusDir {
                path: root,
                exists: false,
                eligible: 0,
                skipped: 0,
            });
            continue;
        }
        let entries = fs_adapter.list_dir(&root).unwrap_or_default();
        let dests =
            probe_existing_destinations(&root, &entries, &rules, &cfg, |p| fs_adapter.exists(p));
        let mut preview_cfg = cfg.clone();
        preview_cfg.general.stability_check = false;
        let plan = plan_sort(
            &root,
            &entries,
            &dests,
            &rules,
            &preview_cfg,
            now,
            |p| fs_adapter.is_locked(p),
            |_| true,
        );
        let non_dir_skipped = plan
            .skipped
            .iter()
            .filter(|s| s.reason != SkipReason::Directory)
            .count();
        watch_dirs.push(StatusDir {
            path: root,
            exists: true,
            eligible: plan.moves.len(),
            skipped: non_dir_skipped,
        });
    }

    let update_state = update::load_state(&update::update_state_path());
    let cached_latest_version = update_state.latest_version.filter(|ver| {
        match (
            update::Version::parse(ver),
            update::Version::parse(update::CURRENT_VERSION),
        ) {
            (Ok(latest), Ok(cur)) => latest > cur,
            _ => false,
        }
    });

    let status = StatusOutput {
        config_path: cfg_path.to_path_buf(),
        config_exists: cfg_path.exists(),
        journal_path: jnl_path.to_path_buf(),
        mode: cfg.general.mode,
        interval: format_duration(cfg.general.interval),
        min_age: format_duration(cfg.general.min_age),
        fallback_dir: cfg.general.fallback_dir.clone(),
        rule_count: cfg.rules.len(),
        category_count: unique_categories(&cfg).len(),
        last_batch_id: batches.last().map(|b| b.batch_id.clone()),
        total_batches: batches.len(),
        auto_update: cfg.update.enabled && cfg.update.auto_install,
        update_check_interval: format_duration(cfg.update.check_interval),
        cached_latest_version,
        watch_dirs,
    };

    if json {
        println!("{}", serde_json::to_string_pretty(&status)?);
    } else {
        println!(
            "Config: {} ({})",
            status.config_path.display(),
            if status.config_exists {
                "found"
            } else {
                "using defaults"
            }
        );
        println!(
            "Mode: {:?} | Interval: {} | Min age: {} | Fallback: {}",
            status.mode, status.interval, status.min_age, status.fallback_dir
        );
        println!(
            "Auto-update: {} (check every {}{})",
            if status.auto_update {
                "enabled"
            } else {
                "disabled"
            },
            status.update_check_interval,
            status
                .cached_latest_version
                .as_deref()
                .map_or_else(String::new, |v| format!(", latest available: v{v}"))
        );
        println!(
            "Rules: {} extensions across {} categories",
            status.rule_count, status.category_count
        );
        println!(
            "Journal: {} ({} batches, latest: {})",
            status.journal_path.display(),
            status.total_batches,
            status.last_batch_id.as_deref().unwrap_or("none")
        );
        for d in &status.watch_dirs {
            if d.exists {
                println!(
                    "  {} — {} eligible, {} deferred/ignored",
                    d.path.display(),
                    d.eligible,
                    d.skipped
                );
            } else {
                println!("  {} — missing", d.path.display());
            }
        }
    }

    Ok(())
}

pub(crate) fn cmd_undo(
    jnl_path: &Path,
    batch: Option<String>,
    dry_run: bool,
    json: bool,
) -> Result<()> {
    let fs_adapter = StdFsAdapter;
    let report = match batch {
        Some(id) => undo_batch(jnl_path, &id, &fs_adapter, dry_run)?,
        None => undo_latest(jnl_path, &fs_adapter, dry_run)?,
    };

    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        let verb = if dry_run { "Would restore" } else { "Restored" };
        println!(
            "{verb} {} file(s) from batch {} (skipped {}, failed {})",
            report.restored,
            report.batch_id,
            report.skipped.len(),
            report.failed.len()
        );
        for s in &report.skipped {
            println!("  SKIP: {s}");
        }
        for f in &report.failed {
            eprintln!("  ERROR: {f}");
        }
    }

    Ok(())
}

pub(crate) fn cmd_rules(cfg_path: &Path, action: RulesAction) -> Result<()> {
    let mut cfg = Config::load_or_default(cfg_path)?;
    match action {
        RulesAction::List {
            filter,
            category,
            json,
        } => {
            let filter_lc = filter.map(|s| s.to_ascii_lowercase());
            let cat_lc = category.map(|s| s.to_ascii_lowercase());
            let mut grouped: BTreeMap<String, Vec<String>> = BTreeMap::new();
            let mut matched = 0usize;
            for (ext, cat) in &cfg.rules {
                if let Some(ref prefix) = cat_lc {
                    if !cat.to_ascii_lowercase().starts_with(prefix) {
                        continue;
                    }
                }
                if let Some(ref needle) = filter_lc {
                    if !ext.to_ascii_lowercase().contains(needle)
                        && !cat.to_ascii_lowercase().contains(needle)
                    {
                        continue;
                    }
                }
                grouped.entry(cat.clone()).or_default().push(ext.clone());
                matched += 1;
            }
            for exts in grouped.values_mut() {
                exts.sort();
            }
            if json {
                println!("{}", serde_json::to_string_pretty(&grouped)?);
            } else {
                println!(
                    "{matched} extensions across {} categories (fallback: {:?})",
                    grouped.len(),
                    cfg.general.fallback_dir
                );
                for (cat, exts) in &grouped {
                    println!("  {cat}: {}", exts.join(", "));
                }
            }
        }
        RulesAction::Check { filename, json } => {
            let rules = RuleSet::compile(&cfg.rules, &cfg.ignore)?;
            let out = if rules.ignore_dotfiles() && RuleSet::is_dotfile(&filename) {
                RuleCheckOutput {
                    filename,
                    decision: "ignored_dotfile".to_string(),
                    matched_extension: None,
                    destination: None,
                }
            } else if rules.is_ignored_extension(&filename) {
                RuleCheckOutput {
                    filename,
                    decision: "ignored_extension".to_string(),
                    matched_extension: None,
                    destination: None,
                }
            } else if rules.is_ignored_glob(&filename) {
                RuleCheckOutput {
                    filename,
                    decision: "ignored_glob".to_string(),
                    matched_extension: None,
                    destination: None,
                }
            } else {
                match rules.match_filename(&filename) {
                    MatchOutcome::Rule {
                        extension,
                        destination,
                    } => RuleCheckOutput {
                        filename,
                        decision: "matched_rule".to_string(),
                        matched_extension: Some(extension),
                        destination: Some(destination.to_string()),
                    },
                    MatchOutcome::NoMatch if !cfg.general.fallback_dir.is_empty() => {
                        RuleCheckOutput {
                            filename,
                            decision: "fallback".to_string(),
                            matched_extension: None,
                            destination: Some(cfg.general.fallback_dir.clone()),
                        }
                    }
                    MatchOutcome::NoMatch => RuleCheckOutput {
                        filename,
                        decision: "no_match".to_string(),
                        matched_extension: None,
                        destination: None,
                    },
                }
            };

            if json {
                println!("{}", serde_json::to_string_pretty(&out)?);
            } else if let Some(dest) = &out.destination {
                println!("{} -> {} ({})", out.filename, dest, out.decision);
            } else {
                println!("{} -> [skip: {}]", out.filename, out.decision);
            }
        }
        RulesAction::Add {
            extension,
            category,
        } => {
            let (ext, cat) = cfg.set_rule(&extension, &category)?;
            cfg.save_to_path(cfg_path)?;
            println!("Saved rule: .{ext} -> {cat} ({})", cfg_path.display());
        }
        RulesAction::Remove { extension } => {
            let Some(prev) = cfg.remove_rule(&extension) else {
                bail!("no rule found for extension {extension:?}");
            };
            cfg.save_to_path(cfg_path)?;
            println!(
                "Removed rule: .{} (was {prev})",
                extension
                    .trim()
                    .trim_start_matches('.')
                    .to_ascii_lowercase()
            );
        }
        RulesAction::Preset { preset } => {
            let p = RulePreset::from(preset);
            cfg.apply_preset(p);
            cfg.save_to_path(cfg_path)?;
            println!(
                "Applied {:?} preset ({} extensions across {} categories) -> {}",
                p,
                cfg.rules.len(),
                unique_categories(&cfg).len(),
                cfg_path.display()
            );
        }
        RulesAction::Reset => {
            cfg.apply_preset(RulePreset::Balanced);
            cfg.save_to_path(cfg_path)?;
            println!(
                "Reset rules to default balanced layout ({} extensions across {} categories)",
                cfg.rules.len(),
                unique_categories(&cfg).len()
            );
        }
    }
    Ok(())
}

fn cmd_folders(cfg_path: &Path, action: FoldersAction) -> Result<()> {
    let mut cfg = Config::load_or_default(cfg_path)?;
    match action {
        FoldersAction::List { json } => {
            if json {
                println!("{}", serde_json::to_string_pretty(&cfg.watch)?);
            } else if cfg.watch.is_empty() {
                println!("No watched folders configured. Add one with `filesortify folders add ~/Downloads`.");
            } else {
                for w in &cfg.watch {
                    let exists = if expand_tilde(&w.path).exists() {
                        "ok"
                    } else {
                        "missing"
                    };
                    let rec = if w.recursive { ", recursive" } else { "" };
                    println!("  {} ({exists}{rec})", w.path);
                }
            }
        }
        FoldersAction::Add { path, recursive } => {
            let added = cfg.add_watch_dir(&path, recursive)?;
            cfg.save_to_path(cfg_path)?;
            if added {
                println!("Added watched folder: {path}");
            } else {
                println!("Updated watched folder: {path} (recursive={recursive})");
            }
        }
        FoldersAction::Remove { path } => {
            if !cfg.remove_watch_dir(&path) {
                bail!("watched folder {path:?} not found");
            }
            cfg.save_to_path(cfg_path)?;
            println!("Removed watched folder: {path}");
        }
    }
    Ok(())
}

fn cmd_ignore(cfg_path: &Path, action: IgnoreAction) -> Result<()> {
    let mut cfg = Config::load_or_default(cfg_path)?;
    match action {
        IgnoreAction::List { json } => {
            if json {
                println!("{}", serde_json::to_string_pretty(&cfg.ignore)?);
            } else {
                println!(
                    "dotfiles: {} | symlinks: {}",
                    cfg.ignore.dotfiles, cfg.ignore.symlinks
                );
                println!("extensions: {}", cfg.ignore.extensions.join(", "));
                println!("globs     : {}", cfg.ignore.globs.join(", "));
            }
        }
        IgnoreAction::Add { pattern, glob } => {
            let is_glob = glob || pattern.contains('*') || pattern.contains('?');
            let added = if is_glob {
                cfg.add_ignore_glob(&pattern)?
            } else {
                cfg.add_ignore_extension(&pattern)?
            };
            cfg.save_to_path(cfg_path)?;
            if added {
                println!(
                    "Added ignore {}: {pattern}",
                    if is_glob { "glob" } else { "extension" }
                );
            } else {
                println!("Already ignored: {pattern}");
            }
        }
        IgnoreAction::Remove { pattern, glob } => {
            let is_glob = glob || pattern.contains('*') || pattern.contains('?');
            let removed = if is_glob {
                cfg.remove_ignore_glob(&pattern)
            } else {
                cfg.remove_ignore_extension(&pattern)
            };
            if !removed {
                bail!("ignore entry {pattern:?} not found");
            }
            cfg.save_to_path(cfg_path)?;
            println!("Removed ignore entry: {pattern}");
        }
    }
    Ok(())
}

fn cmd_config(cfg_path: &Path, jnl_path: &Path, action: &ConfigAction) -> Result<()> {
    match action {
        ConfigAction::Check { json } => {
            let cfg = Config::load_or_default(cfg_path)?;
            cfg.validate()?;
            if *json {
                println!("{}", serde_json::to_string_pretty(&cfg)?);
            } else {
                println!(
                    "Config OK ({})",
                    if cfg_path.exists() {
                        cfg_path.display().to_string()
                    } else {
                        "built-in defaults".to_string()
                    }
                );
                println!(
                    "  mode={:?}, interval={}, min_age={}, stability_check={}, fallback={:?}",
                    cfg.general.mode,
                    format_duration(cfg.general.interval),
                    format_duration(cfg.general.min_age),
                    cfg.general.stability_check,
                    cfg.general.fallback_dir
                );
                println!(
                    "  rules={}, categories={}, watch_dirs={}",
                    cfg.rules.len(),
                    unique_categories(&cfg).len(),
                    cfg.watch.len()
                );
            }
        }
        ConfigAction::Show { json } => {
            let cfg = Config::load_or_default(cfg_path)?;
            if *json {
                println!("{}", serde_json::to_string_pretty(&cfg)?);
            } else {
                println!(
                    "Config: {} ({})",
                    cfg_path.display(),
                    if cfg_path.exists() {
                        "found"
                    } else {
                        "built-in defaults"
                    }
                );
                println!("Journal: {}", jnl_path.display());
                println!("\nSettings (change any with `filesortify config set <key> <value>`):");
                for (key, desc) in CONFIG_KEYS {
                    let val = cfg.get_value(key).unwrap_or_default();
                    let display_val = if val.is_empty() { "none" } else { &val };
                    println!("  {key:<28} = {display_val:<18}  # {desc}");
                }
                println!("\nWatched folders (`filesortify folders add/remove`):");
                for w in &cfg.watch {
                    println!("  {}", w.path);
                }
                println!(
                    "\nRules: {} extensions across {} categories (`filesortify rules list/add/remove/preset`)",
                    cfg.rules.len(),
                    unique_categories(&cfg).len()
                );
            }
        }
        ConfigAction::Path { json } => {
            if *json {
                let info = serde_json::json!({
                    "config_path": cfg_path,
                    "config_exists": cfg_path.exists(),
                    "journal_path": jnl_path,
                });
                println!("{}", serde_json::to_string_pretty(&info)?);
            } else {
                println!("config : {}", cfg_path.display());
                println!("journal: {}", jnl_path.display());
            }
        }
        ConfigAction::Get { key } => {
            let cfg = Config::load_or_default(cfg_path)?;
            println!("{}", cfg.get_value(key)?);
        }
        ConfigAction::Set { key, value } => {
            let mut cfg = Config::load_or_default(cfg_path)?;
            cfg.set_value(key, value)?;
            cfg.save_to_path(cfg_path)?;
            let updated = cfg.get_value(key)?;
            println!(
                "Updated {key} = {} ({})",
                if updated.is_empty() { "none" } else { &updated },
                cfg_path.display()
            );
        }
        ConfigAction::Edit => {
            interactive::open_config_in_editor(cfg_path)?;
        }
    }
    Ok(())
}

fn cmd_service(cfg_path: &Path, action: ServiceAction) -> Result<()> {
    match action {
        ServiceAction::Install { interval, mode } => {
            let cfg = Config::load_or_default(cfg_path)?;
            let eff_interval = match interval {
                Some(s) => parse_duration(&s)?,
                None => cfg.general.interval,
            };
            let msg = service::install(eff_interval, mode.into())?;
            println!("{msg}");
        }
        ServiceAction::Uninstall => {
            println!("{}", service::uninstall()?);
        }
        ServiceAction::Status { json } => {
            let st = service::status()?;
            if json {
                println!("{}", serde_json::to_string_pretty(&st)?);
            } else {
                println!(
                    "Backend: {} | Installed: {} | {}",
                    st.backend, st.installed, st.detail
                );
            }
        }
    }
    Ok(())
}

pub(crate) fn unique_categories(cfg: &Config) -> std::collections::BTreeSet<String> {
    let mut set: std::collections::BTreeSet<String> = cfg.rules.values().cloned().collect();
    if !cfg.general.fallback_dir.is_empty() {
        set.insert(cfg.general.fallback_dir.clone());
    }
    set
}
