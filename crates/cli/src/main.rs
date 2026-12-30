//! Headless CLI and calm deferred watchdog daemon for `FileSortify`.

mod service;

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};

use anyhow::{bail, Context, Result};
use clap::{CommandFactory, Parser, Subcommand, ValueEnum};
use clap_complete::{generate, Shell};
use filesortify_core::config::{
    config_path, expand_tilde, runtime_dir, starter_toml, Config, WatchMode,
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
    after_help = "\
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
    /// Write a starter config.toml with safe 7m interval and rich default categories
    #[command(after_help = "\
Examples:
  filesortify init
  filesortify init --force
  filesortify --config /path/to/config.toml init")]
    Init {
        /// Overwrite existing config.toml
        #[arg(long)]
        force: bool,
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
    /// Inspect category rules or test how a filename would be classified
    #[command(after_help = "\
Examples:
  filesortify rules list
  filesortify rules list --json
  filesortify rules check backup.tar.gz
  filesortify rules check movie.mp4.crdownload --json")]
    Rules {
        #[command(subcommand)]
        action: RulesAction,
    },
    /// Validate configuration file and print effective settings
    #[command(after_help = "\
Examples:
  filesortify config check
  filesortify config check --json
  filesortify --config ~/custom/config.toml config check")]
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

#[derive(Debug, Subcommand)]
enum RulesAction {
    /// List configured extension rules grouped by category
    #[command(after_help = "\
Examples:
  filesortify rules list
  filesortify rules list --json")]
    List {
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
    watch_dirs: Vec<StatusDir>,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let cfg_path = cli.config.clone().unwrap_or_else(config_path);
    let jnl_path = cli.journal.clone().unwrap_or_else(journal_path);
    let dirs = cli.dirs;

    let Some(command) = cli.command else {
        if dirs.is_empty() {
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
        Commands::Init { force } => cmd_init(&cfg_path, force),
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
        } => cmd_watch(
            &cfg_path,
            &jnl_path,
            interval.as_deref(),
            mode,
            dirs,
            dry_run,
            json,
            max_ticks,
        ),
        Commands::Tui => cmd_tui(&cfg_path, &jnl_path, &dirs),
        Commands::Status { json } => cmd_status(&cfg_path, &jnl_path, &dirs, json),
        Commands::Undo {
            batch,
            dry_run,
            json,
        } => cmd_undo(&jnl_path, batch, dry_run, json),
        Commands::Rules { action } => cmd_rules(&cfg_path, action),
        Commands::Config { action } => cmd_config(&cfg_path, &action),
        Commands::Service { action } => cmd_service(&cfg_path, action),
        Commands::Completions { shell } => {
            let mut cmd = Cli::command();
            generate(shell, &mut cmd, "filesortify", &mut io::stdout());
            Ok(())
        }
    }
}

fn cmd_init(cfg_path: &Path, force: bool) -> Result<()> {
    if cfg_path.exists() && !force {
        bail!(
            "config already exists at {} (use --force to overwrite)",
            cfg_path.display()
        );
    }
    if let Some(parent) = cfg_path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create {}", parent.display()))?;
    }
    let cfg = Config::default();
    let content = starter_toml(&cfg)?;
    fs::write(cfg_path, content)
        .with_context(|| format!("failed to write {}", cfg_path.display()))?;
    println!("Wrote starter config to {}", cfg_path.display());
    println!(
        "Defaults: mode=hybrid, interval={}, min_age={}, rules={}, categories={}",
        format_duration(cfg.general.interval),
        format_duration(cfg.general.min_age),
        cfg.rules.len(),
        unique_categories(&cfg).len()
    );
    Ok(())
}

fn cmd_run(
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
) -> Result<()> {
    let cfg = Config::load_or_default(cfg_path)?;
    let interval_override = interval.map(parse_duration).transpose()?;
    let mode_override = mode.map(WatchMode::from);

    let lock_path = runtime_dir().join("filesortify.lock");
    let _instance_lock = InstanceLock::acquire(&lock_path)?;

    let shutdown = Arc::new(AtomicBool::new(false));
    let wake = Arc::new((Mutex::new(false), Condvar::new()));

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
    if !json {
        println!(
            "FileSortify watch started (mode={effective_mode:?}, interval={}, min_age={}, dry_run={dry_run})",
            format_duration(effective_interval),
            format_duration(cfg.general.min_age)
        );
    }

    let options = WatchOptions {
        watch_dirs: dirs,
        interval_override,
        mode_override,
        dry_run: dry_run || cfg.general.dry_run,
        config_file: Some(cfg_path.to_path_buf()),
        journal_file: Some(jnl_path.to_path_buf()),
        max_ticks,
        wake: Some(wake),
        shutdown,
    };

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
    })?;

    Ok(())
}

fn cmd_tui(cfg_path: &Path, jnl_path: &Path, dirs: &[PathBuf]) -> Result<()> {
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

fn cmd_undo(jnl_path: &Path, batch: Option<String>, dry_run: bool, json: bool) -> Result<()> {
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

fn cmd_rules(cfg_path: &Path, action: RulesAction) -> Result<()> {
    let cfg = Config::load_or_default(cfg_path)?;
    match action {
        RulesAction::List { json } => {
            let mut grouped: BTreeMap<String, Vec<String>> = BTreeMap::new();
            for (ext, cat) in &cfg.rules {
                grouped.entry(cat.clone()).or_default().push(ext.clone());
            }
            for exts in grouped.values_mut() {
                exts.sort();
            }
            if json {
                println!("{}", serde_json::to_string_pretty(&grouped)?);
            } else {
                println!(
                    "{} extensions across {} categories (fallback: {:?})",
                    cfg.rules.len(),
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
    }
    Ok(())
}

fn cmd_config(cfg_path: &Path, action: &ConfigAction) -> Result<()> {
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

fn unique_categories(cfg: &Config) -> std::collections::BTreeSet<String> {
    let mut set: std::collections::BTreeSet<String> = cfg.rules.values().cloned().collect();
    if !cfg.general.fallback_dir.is_empty() {
        set.insert(cfg.general.fallback_dir.clone());
    }
    set
}
