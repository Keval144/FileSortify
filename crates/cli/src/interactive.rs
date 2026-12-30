//! Friendly interactive home menu, guided setup wizard, and customization submenus.
//!
//! Built purely on `std::io` with zero extra crate dependencies so the headless
//! `filesortify` binary stays ultra-lightweight across Linux and Windows.

use std::collections::BTreeMap;
use std::io::{self, BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result};
use filesortify_core::config::{expand_tilde, Config, ConflictStrategy, RulePreset, WatchMode};
use filesortify_core::duration::{format_duration, parse_duration, parse_duration_allow_zero};
use filesortify_core::fs_real::{RealClock, StdFsAdapter};
use filesortify_core::journal::read_batches;
use filesortify_core::planner::{plan_sort, probe_existing_destinations, SkipReason};
use filesortify_core::rules::RuleSet;
use filesortify_core::traits::{Clock, FsAdapter};

use crate::{cmd_rules, cmd_run, cmd_tui, cmd_undo, service, unique_categories, RulesAction};

/// Tiny ANSI palette enabled only on interactive terminals without `NO_COLOR`.
#[derive(Debug, Clone, Copy)]
struct Palette {
    enabled: bool,
}

impl Palette {
    fn detect() -> Self {
        let enabled = io::stdout().is_terminal()
            && std::env::var_os("NO_COLOR").is_none()
            && std::env::var("TERM").map_or(true, |t| t != "dumb");
        Self { enabled }
    }

    fn paint(self, code: &str, text: &str) -> String {
        if self.enabled {
            format!("\x1b[{code}m{text}\x1b[0m")
        } else {
            text.to_string()
        }
    }

    fn bold(self, text: &str) -> String {
        self.paint("1", text)
    }

    fn cyan(self, text: &str) -> String {
        self.paint("36", text)
    }

    fn green(self, text: &str) -> String {
        self.paint("32", text)
    }

    fn yellow(self, text: &str) -> String {
        self.paint("33", text)
    }

    fn dim(self, text: &str) -> String {
        self.paint("2", text)
    }
}

/// Interactive line/menu reader over stdin/stdout (or buffered test streams).
pub struct Prompter<R, W> {
    reader: R,
    writer: W,
    palette: Palette,
}

impl Prompter<io::BufReader<io::Stdin>, io::Stdout> {
    /// Create a prompter bound to standard terminal streams.
    pub fn stdio() -> Self {
        Self {
            reader: io::BufReader::new(io::stdin()),
            writer: io::stdout(),
            palette: Palette::detect(),
        }
    }
}

impl<R: BufRead, W: Write> Prompter<R, W> {
    /// Create a prompter using custom streams (ideal for unit tests).
    #[cfg(test)]
    fn new(reader: R, writer: W) -> Self {
        Self {
            reader,
            writer,
            palette: Palette { enabled: false },
        }
    }

    fn line(&mut self, text: &str) -> Result<()> {
        writeln!(self.writer, "{text}")?;
        Ok(())
    }

    fn prompt(&mut self, label: &str) -> Result<Option<String>> {
        write!(self.writer, "{label}")?;
        self.writer.flush()?;
        let mut buf = String::new();
        let bytes = self.reader.read_line(&mut buf)?;
        if bytes == 0 {
            return Ok(None);
        }
        Ok(Some(buf.trim().to_string()))
    }

    fn prompt_default(&mut self, label: &str, default: &str) -> Result<Option<String>> {
        let prompt = if default.is_empty() {
            format!("{label}: ")
        } else {
            format!("{label} [{}]: ", self.palette.dim(default))
        };
        let Some(input) = self.prompt(&prompt)? else {
            return Ok(None);
        };
        if input.is_empty() {
            Ok(Some(default.to_string()))
        } else {
            Ok(Some(input))
        }
    }

    fn confirm(&mut self, question: &str, default_yes: bool) -> Result<bool> {
        let hint = if default_yes { "Y/n" } else { "y/N" };
        loop {
            let Some(ans) = self.prompt(&format!("{question} [{hint}]: "))? else {
                return Ok(false);
            };
            match ans.to_ascii_lowercase().as_str() {
                "" => return Ok(default_yes),
                "y" | "yes" => return Ok(true),
                "n" | "no" => return Ok(false),
                _ => self.line("  Please enter y or n.")?,
            }
        }
    }

    fn pause(&mut self) -> Result<()> {
        let _ = self.prompt(&self.palette.dim("\nPress Enter to continue..."))?;
        Ok(())
    }
}

/// Returns `true` when both stdin and stdout are attached to a real terminal.
pub fn is_interactive_tty() -> bool {
    io::stdin().is_terminal() && io::stdout().is_terminal()
}

/// Open a config file in `$VISUAL`, `$EDITOR`, or the OS default opener.
pub fn open_config_in_editor(cfg_path: &Path) -> Result<()> {
    if !cfg_path.exists() {
        Config::default().save_to_path(cfg_path)?;
    }

    let editor = std::env::var("VISUAL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            std::env::var("EDITOR")
                .ok()
                .filter(|s| !s.trim().is_empty())
        });

    if let Some(cmd_str) = editor {
        let mut parts = cmd_str.split_whitespace();
        if let Some(program) = parts.next() {
            let status = Command::new(program)
                .args(parts)
                .arg(cfg_path)
                .status()
                .with_context(|| format!("failed to launch editor {program:?}"))?;
            if !status.success() {
                println!(
                    "Editor exited with {status}. Config path: {}",
                    cfg_path.display()
                );
            }
            return Ok(());
        }
    }

    #[cfg(target_os = "windows")]
    let mut cmd = {
        let mut c = Command::new("notepad");
        c.arg(cfg_path);
        c
    };

    #[cfg(target_os = "macos")]
    let mut cmd = {
        let mut c = Command::new("open");
        c.arg(cfg_path);
        c
    };

    #[cfg(all(unix, not(target_os = "macos")))]
    let mut cmd = {
        let mut c = Command::new("xdg-open");
        c.arg(cfg_path);
        c
    };

    if cmd.status().is_err() {
        println!("No editor found. You can edit: {}", cfg_path.display());
    }
    Ok(())
}

/// Launch the interactive home menu when `filesortify` is invoked with no subcommand in a TTY.
pub fn run_home_menu(
    cfg_path: &Path,
    jnl_path: &Path,
    dir_overrides: &[PathBuf],
    print_help: &dyn Fn() -> Result<()>,
) -> Result<()> {
    let mut ui = Prompter::stdio();
    loop {
        let cfg = Config::load_or_default(cfg_path)?;
        let snapshot = gather_snapshot(cfg_path, jnl_path, dir_overrides, &cfg);
        ui.line("")?;
        print_home_header(&mut ui, &cfg, &snapshot)?;

        if !snapshot.config_exists {
            ui.line(&format!(
                "  {} First time here! Choose {} to customize in ~30 seconds, or {} to preview safely.",
                ui.palette.yellow("Tip:"),
                ui.palette.bold("3"),
                ui.palette.bold("1")
            ))?;
            ui.line("")?;
        }

        ui.line(&format!(
            "  {}  Preview what would be sorted       {}",
            ui.palette.cyan("1)"),
            ui.palette.dim("(safe dry-run, moves nothing)")
        ))?;
        ui.line(&format!(
            "  {}  Sort files now                     {}",
            ui.palette.cyan("2)"),
            ui.palette.dim("(moves eligible files, undoable)")
        ))?;
        ui.line(&format!(
            "  {}  Guided setup wizard                {}",
            ui.palette.cyan("3)"),
            ui.palette.dim("(folders, timing, style, service)")
        ))?;
        ui.line(&format!(
            "  {}  Customize settings & rules         {}",
            ui.palette.cyan("4)"),
            ui.palette.dim("(no TOML editing needed)")
        ))?;
        ui.line(&format!(
            "  {}  Undo a previous sort               {}",
            ui.palette.cyan("5)"),
            ui.palette.dim("(restore files from journal)")
        ))?;
        ui.line(&format!(
            "  {}  Background service                 {}",
            ui.palette.cyan("6)"),
            ui.palette.dim("(auto-run on Linux / Windows)")
        ))?;
        ui.line(&format!(
            "  {}  Test a filename                    {}",
            ui.palette.cyan("7)"),
            ui.palette.dim("(see where a file would go)")
        ))?;
        ui.line(&format!(
            "  {}  Open interactive TUI               {}",
            ui.palette.cyan("8)"),
            ui.palette.dim("(live dashboard if installed)")
        ))?;
        ui.line(&format!(
            "  {}  Show full CLI commands             {}",
            ui.palette.cyan("9)"),
            ui.palette.dim("(flags, scripting & JSON help)")
        ))?;
        ui.line(&format!("  {}  Exit", ui.palette.dim("0)")))?;
        ui.line("")?;

        let Some(choice) = ui.prompt("Choose an option [0-9]: ")? else {
            break;
        };

        match choice.to_ascii_lowercase().as_str() {
            "1" | "preview" => {
                ui.line("")?;
                cmd_run(
                    cfg_path,
                    jnl_path,
                    dir_overrides.to_vec(),
                    true,
                    false,
                    None,
                )?;
                ui.pause()?;
            }
            "2" | "sort" | "run" => {
                ui.line("")?;
                cmd_run(
                    cfg_path,
                    jnl_path,
                    dir_overrides.to_vec(),
                    true,
                    false,
                    None,
                )?;
                if snapshot.eligible_total == 0 {
                    ui.line("\nNothing is ready to move right now (recent downloads stay untouched during the quiet period).")?;
                    if ui.confirm("Sort files regardless of age (--min-age 0s)?", false)? {
                        cmd_run(
                            cfg_path,
                            jnl_path,
                            dir_overrides.to_vec(),
                            false,
                            false,
                            Some("0s".to_string()),
                        )?;
                    }
                } else if ui.confirm("Move these files now? (You can undo anytime.)", false)? {
                    cmd_run(
                        cfg_path,
                        jnl_path,
                        dir_overrides.to_vec(),
                        false,
                        false,
                        None,
                    )?;
                } else {
                    ui.line("Cancelled — no files moved.")?;
                }
                ui.pause()?;
            }
            "3" | "setup" | "init" => {
                run_setup_wizard_with(&mut ui, cfg_path, jnl_path, dir_overrides, false)?;
                ui.pause()?;
            }
            "4" | "customize" | "settings" | "config" => {
                run_customize_menu(&mut ui, cfg_path)?;
            }
            "5" | "undo" => {
                run_undo_menu(&mut ui, jnl_path)?;
                ui.pause()?;
            }
            "6" | "service" => {
                run_service_menu(&mut ui, &cfg)?;
            }
            "7" | "test" | "check" => {
                ui.line("")?;
                if let Some(name) = ui.prompt("Enter a filename (e.g. report.pdf, movie.part): ")? {
                    if !name.is_empty() {
                        cmd_rules(
                            cfg_path,
                            RulesAction::Check {
                                filename: name,
                                json: false,
                            },
                        )?;
                    }
                }
                ui.pause()?;
            }
            "8" | "tui" => {
                if let Err(err) = cmd_tui(cfg_path, jnl_path, dir_overrides) {
                    ui.line(&format!("Could not launch TUI: {err}"))?;
                    ui.pause()?;
                }
            }
            "9" | "h" | "help" => {
                ui.line("")?;
                print_help()?;
                ui.pause()?;
            }
            "0" | "q" | "quit" | "exit" | "" => {
                break;
            }
            _ => {
                ui.line(&format!(
                    "  {} Please enter a number from 0 to 9.",
                    ui.palette.yellow("Unknown option.")
                ))?;
            }
        }
    }
    Ok(())
}

/// Run the guided setup wizard on stdio (`filesortify setup` or interactive `filesortify init`).
pub fn run_setup_wizard(
    cfg_path: &Path,
    jnl_path: &Path,
    dir_overrides: &[PathBuf],
    force: bool,
) -> Result<()> {
    let mut ui = Prompter::stdio();
    run_setup_wizard_with(&mut ui, cfg_path, jnl_path, dir_overrides, force)
}

fn run_setup_wizard_with<R: BufRead, W: Write>(
    ui: &mut Prompter<R, W>,
    cfg_path: &Path,
    jnl_path: &Path,
    dir_overrides: &[PathBuf],
    force: bool,
) -> Result<()> {
    let existing = cfg_path.exists();
    if existing && !force {
        ui.line(&format!(
            "\nAn existing config was found at {}",
            cfg_path.display()
        ))?;
        if !ui.confirm("Customize it using the guided wizard?", true)? {
            ui.line("Keeping existing config unchanged.")?;
            return Ok(());
        }
    }

    let mut cfg = Config::load_or_default(cfg_path)?;

    ui.line("")?;
    ui.line(&ui.palette.bold("FileSortify Guided Setup"))?;
    ui.line(
        &ui.palette
            .dim("Press Enter at any step to accept the highlighted default.\n"),
    )?;

    // 1. Folders to watch
    ui.line(&ui.palette.cyan("Step 1/6 — Folders to organize"))?;
    let current_dirs: Vec<String> = cfg.watch.iter().map(|w| w.path.clone()).collect();
    ui.line(&format!("  Currently: {}", current_dirs.join(", ")))?;
    if let Some(ans) = ui.prompt_default(
        "  Enter folders (comma-separated, e.g. ~/Downloads, ~/Desktop)",
        &current_dirs.join(", "),
    )? {
        let parsed: Vec<String> = ans
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
        if !parsed.is_empty() {
            cfg.watch.clear();
            for p in parsed {
                let _ = cfg.add_watch_dir(&p, false);
            }
        }
    }

    // 2. Category layout preset
    ui.line("")?;
    ui.line(&ui.palette.cyan("Step 2/6 — Folder organization style"))?;
    for (i, preset) in RulePreset::ALL.iter().enumerate() {
        ui.line(&format!(
            "  {}) {:<9} {}",
            i + 1,
            preset.as_str(),
            ui.palette.dim(preset.description())
        ))?;
    }
    if let Some(choice) = ui.prompt_default("  Pick style [1-3, or keep current]", "1")? {
        let selected = match choice.to_ascii_lowercase().as_str() {
            "1" | "balanced" => Some(RulePreset::Balanced),
            "2" | "simple" => Some(RulePreset::Simple),
            "3" | "minimal" => Some(RulePreset::Minimal),
            _ => None,
        };
        if let Some(preset) = selected {
            cfg.apply_preset(preset);
        }
    }

    // 3. Sweep interval
    ui.line("")?;
    ui.line(&ui.palette.cyan("Step 3/6 — How often to check folders"))?;
    ui.line(&ui.palette.dim(
        "  Recommended: 5m–10m so sorting stays calm and never interrupts active downloads.",
    ))?;
    let cur_interval = format_duration(cfg.general.interval);
    loop {
        let Some(ans) =
            ui.prompt_default("  Interval (e.g. 5m, 7m, 10m, 30m, 1h)", &cur_interval)?
        else {
            return Ok(());
        };
        match parse_duration(&ans) {
            Ok(d) => {
                cfg.general.interval = d;
                break;
            }
            Err(err) => ui.line(&format!("  {} {err}", ui.palette.yellow("Invalid:")))?,
        }
    }

    // 4. Quiet period (min_age)
    ui.line("")?;
    ui.line(
        &ui.palette
            .cyan("Step 4/6 — Quiet period before moving a file"),
    )?;
    ui.line(&ui.palette.dim(
        "  Wait until a file hasn't been modified for this long (protects in-progress downloads).",
    ))?;
    let cur_min_age = format_duration(cfg.general.min_age);
    loop {
        let Some(ans) = ui.prompt_default("  Quiet period (e.g. 3m, 1m, 5m, 0s)", &cur_min_age)?
        else {
            return Ok(());
        };
        match parse_duration_allow_zero(&ans) {
            Ok(d) => {
                cfg.general.min_age = d;
                break;
            }
            Err(err) => ui.line(&format!("  {} {err}", ui.palette.yellow("Invalid:")))?,
        }
    }

    // 5. Fallback folder & duplicate handling
    ui.line("")?;
    ui.line(&ui.palette.cyan("Step 5/6 — Unknown files & duplicates"))?;
    let cur_fallback = if cfg.general.fallback_dir.is_empty() {
        "none".to_string()
    } else {
        cfg.general.fallback_dir.clone()
    };
    if let Some(ans) = ui.prompt_default(
        "  Folder for unknown extensions (type \"none\" to leave unsorted)",
        &cur_fallback,
    )? {
        if ans.eq_ignore_ascii_case("none") || ans.is_empty() {
            cfg.general.fallback_dir.clear();
        } else if let Err(err) = cfg.set_value("fallback_dir", &ans) {
            ui.line(&format!(
                "  {} {err} (keeping {cur_fallback:?})",
                ui.palette.yellow("Skipped:")
            ))?;
        }
    }
    let cur_conflict = match cfg.general.conflict_strategy {
        ConflictStrategy::Rename => "rename",
        ConflictStrategy::Skip => "skip",
    };
    if let Some(ans) = ui.prompt_default(
        "  If destination already exists (rename = \"file (1).pdf\", skip = leave in place)",
        cur_conflict,
    )? {
        let _ = cfg.set_value("conflict_strategy", &ans);
    }

    // 6. Watch mode
    ui.line("")?;
    ui.line(&ui.palette.cyan("Step 6/6 — Background mode"))?;
    ui.line(&format!(
        "  1) timer   {}",
        ui.palette
            .dim("Runs periodically and exits (0 MB idle RAM — recommended for service)")
    ))?;
    ui.line(&format!(
        "  2) hybrid  {}",
        ui.palette
            .dim("Watches for changes, sorts only on interval tick (recommended for daemon)")
    ))?;
    let default_mode_idx = match cfg.general.mode {
        WatchMode::Timer => "1",
        WatchMode::Hybrid => "2",
    };
    if let Some(ans) = ui.prompt_default("  Default mode [1-2]", default_mode_idx)? {
        match ans.to_ascii_lowercase().as_str() {
            "1" | "timer" => cfg.general.mode = WatchMode::Timer,
            "2" | "hybrid" => cfg.general.mode = WatchMode::Hybrid,
            _ => {}
        }
    }

    // Review & save
    ui.line("")?;
    ui.line(&ui.palette.bold("Summary:"))?;
    ui.line(&format!("  Config file : {}", cfg_path.display()))?;
    ui.line(&format!(
        "  Folders     : {}",
        cfg.watch
            .iter()
            .map(|w| w.path.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    ))?;
    ui.line(&format!(
        "  Schedule    : mode={:?}, interval={}, min_age={}",
        cfg.general.mode,
        format_duration(cfg.general.interval),
        format_duration(cfg.general.min_age)
    ))?;
    ui.line(&format!(
        "  Unknowns    : {}",
        if cfg.general.fallback_dir.is_empty() {
            "leave unsorted"
        } else {
            &cfg.general.fallback_dir
        }
    ))?;
    ui.line(&format!(
        "  Conflicts   : {:?} | Rules: {} extensions across {} categories",
        cfg.general.conflict_strategy,
        cfg.rules.len(),
        unique_categories(&cfg).len()
    ))?;
    ui.line("")?;

    if !ui.confirm("Save this configuration?", true)? {
        ui.line("Setup cancelled — nothing written.")?;
        return Ok(());
    }

    cfg.save_to_path(cfg_path)?;
    ui.line(&format!(
        "{} Saved {}",
        ui.palette.green("Done!"),
        cfg_path.display()
    ))?;

    if ui.confirm("Enable automatic background sorting now?", false)? {
        match service::install(cfg.general.interval, cfg.general.mode) {
            Ok(msg) => ui.line(&format!("  {}", ui.palette.green(&msg)))?,
            Err(err) => ui.line(&format!("  {} {err}", ui.palette.yellow("Service error:")))?,
        }
    }

    if ui.confirm("Run a safe dry-run preview right now?", true)? {
        ui.line("")?;
        let preview_dirs = if dir_overrides.is_empty() {
            Vec::new()
        } else {
            dir_overrides.to_vec()
        };
        cmd_run(cfg_path, jnl_path, preview_dirs, true, false, None)?;
    }

    ui.line(
        "\nYou can customize anything later with `filesortify`, `filesortify rules add`, `filesortify config set`, or `filesortify tui`.",
    )?;
    Ok(())
}

fn run_customize_menu<R: BufRead, W: Write>(
    ui: &mut Prompter<R, W>,
    cfg_path: &Path,
) -> Result<()> {
    loop {
        let mut cfg = Config::load_or_default(cfg_path)?;
        ui.line("")?;
        ui.line(&ui.palette.bold("Customize Settings & Rules"))?;
        ui.line(&format!(
            "  {}  Watched folders        {}",
            ui.palette.cyan("1)"),
            ui.palette.dim(&format!("{} configured", cfg.watch.len()))
        ))?;
        ui.line(&format!(
            "  {}  Timing & mode          {}",
            ui.palette.cyan("2)"),
            ui.palette.dim(&format!(
                "{:?}, every {}, quiet {}",
                cfg.general.mode,
                format_duration(cfg.general.interval),
                format_duration(cfg.general.min_age)
            ))
        ))?;
        ui.line(&format!(
            "  {}  Unknowns & conflicts   {}",
            ui.palette.cyan("3)"),
            ui.palette.dim(&format!(
                "fallback={}, conflict={:?}, dry_run={}",
                if cfg.general.fallback_dir.is_empty() {
                    "none"
                } else {
                    &cfg.general.fallback_dir
                },
                cfg.general.conflict_strategy,
                cfg.general.dry_run
            ))
        ))?;
        ui.line(&format!(
            "  {}  Extension rules        {}",
            ui.palette.cyan("4)"),
            ui.palette.dim(&format!(
                "{} extensions across {} categories",
                cfg.rules.len(),
                unique_categories(&cfg).len()
            ))
        ))?;
        ui.line(&format!(
            "  {}  Ignore list            {}",
            ui.palette.cyan("5)"),
            ui.palette.dim(&format!(
                "{} extensions, {} globs, dotfiles={}, symlinks={}",
                cfg.ignore.extensions.len(),
                cfg.ignore.globs.len(),
                cfg.ignore.dotfiles,
                cfg.ignore.symlinks
            ))
        ))?;
        ui.line(&format!(
            "  {}  Auto-update            {}",
            ui.palette.cyan("6)"),
            ui.palette.dim(&format!(
                "enabled={}, auto_install={}, every {}",
                cfg.update.enabled,
                cfg.update.auto_install,
                format_duration(cfg.update.check_interval)
            ))
        ))?;
        ui.line(&format!(
            "  {}  Open config.toml in editor",
            ui.palette.cyan("7)")
        ))?;
        ui.line(&format!("  {}  Back", ui.palette.dim("0)")))?;
        ui.line("")?;

        let Some(choice) = ui.prompt("Choose [0-7]: ")? else {
            return Ok(());
        };
        match choice.as_str() {
            "1" => customize_folders(ui, &mut cfg, cfg_path)?,
            "2" => customize_timing(ui, &mut cfg, cfg_path)?,
            "3" => customize_behavior(ui, &mut cfg, cfg_path)?,
            "4" => customize_rules(ui, &mut cfg, cfg_path)?,
            "5" => customize_ignore(ui, &mut cfg, cfg_path)?,
            "6" => customize_updates(ui, &mut cfg, cfg_path)?,
            "7" => {
                open_config_in_editor(cfg_path)?;
            }
            "0" | "q" | "" => return Ok(()),
            _ => ui.line("  Please enter a number from 0 to 7.")?,
        }
    }
}

fn customize_folders<R: BufRead, W: Write>(
    ui: &mut Prompter<R, W>,
    cfg: &mut Config,
    cfg_path: &Path,
) -> Result<()> {
    loop {
        ui.line("")?;
        ui.line(&ui.palette.bold("Watched Folders"))?;
        if cfg.watch.is_empty() {
            ui.line("  (none)")?;
        } else {
            for (idx, w) in cfg.watch.iter().enumerate() {
                let rec = if w.recursive { " (recursive)" } else { "" };
                let exists = if expand_tilde(&w.path).exists() {
                    ""
                } else {
                    " [missing]"
                };
                ui.line(&format!("  [{}] {}{rec}{exists}", idx + 1, w.path))?;
            }
        }
        ui.line("")?;
        ui.line("  1) Add folder   2) Remove folder   0) Back")?;
        let Some(ans) = ui.prompt("Choose [0-2]: ")? else {
            return Ok(());
        };
        match ans.as_str() {
            "1" => {
                if let Some(path) = ui.prompt("Folder path (e.g. ~/Desktop): ")? {
                    if !path.is_empty() {
                        match cfg.add_watch_dir(&path, false) {
                            Ok(added) => {
                                cfg.save_to_path(cfg_path)?;
                                ui.line(if added {
                                    "  Added and saved."
                                } else {
                                    "  Updated existing entry."
                                })?;
                            }
                            Err(err) => ui.line(&format!("  Error: {err}"))?,
                        }
                    }
                }
            }
            "2" => {
                if let Some(raw) = ui.prompt("Folder number or path to remove: ")? {
                    let removed = if let Ok(num) = raw.parse::<usize>() {
                        if num >= 1 && num <= cfg.watch.len() {
                            let target = cfg.watch[num - 1].path.clone();
                            cfg.remove_watch_dir(&target)
                        } else {
                            false
                        }
                    } else {
                        cfg.remove_watch_dir(&raw)
                    };
                    if removed {
                        cfg.save_to_path(cfg_path)?;
                        ui.line("  Removed and saved.")?;
                    } else {
                        ui.line("  Folder not found.")?;
                    }
                }
            }
            "0" | "q" | "" => return Ok(()),
            _ => ui.line("  Enter 0, 1, or 2.")?,
        }
    }
}

fn customize_timing<R: BufRead, W: Write>(
    ui: &mut Prompter<R, W>,
    cfg: &mut Config,
    cfg_path: &Path,
) -> Result<()> {
    ui.line("")?;
    ui.line(&ui.palette.bold("Timing & Mode"))?;
    let cur_mode = match cfg.general.mode {
        WatchMode::Hybrid => "hybrid",
        WatchMode::Timer => "timer",
    };
    if let Some(v) = ui.prompt_default("  Mode (hybrid/timer)", cur_mode)? {
        if let Err(err) = cfg.set_value("mode", &v) {
            ui.line(&format!("  Skipped: {err}"))?;
        }
    }
    let cur_int = format_duration(cfg.general.interval);
    if let Some(v) = ui.prompt_default("  Sweep interval (e.g. 5m, 7m, 10m, 1h)", &cur_int)? {
        if let Err(err) = cfg.set_value("interval", &v) {
            ui.line(&format!("  Skipped: {err}"))?;
        }
    }
    let cur_age = format_duration(cfg.general.min_age);
    if let Some(v) = ui.prompt_default("  Quiet period min_age (e.g. 3m, 30s, 0s)", &cur_age)? {
        if let Err(err) = cfg.set_value("min_age", &v) {
            ui.line(&format!("  Skipped: {err}"))?;
        }
    }
    cfg.general.stability_check = ui.confirm(
        "  Require unchanged file size/time across consecutive ticks?",
        cfg.general.stability_check,
    )?;
    cfg.save_to_path(cfg_path)?;
    ui.line(&ui.palette.green("  Saved timing settings."))?;
    Ok(())
}

fn customize_behavior<R: BufRead, W: Write>(
    ui: &mut Prompter<R, W>,
    cfg: &mut Config,
    cfg_path: &Path,
) -> Result<()> {
    ui.line("")?;
    ui.line(&ui.palette.bold("Unknown Files, Duplicates & Safety"))?;
    let cur_fb = if cfg.general.fallback_dir.is_empty() {
        "none"
    } else {
        &cfg.general.fallback_dir
    };
    if let Some(v) = ui.prompt_default("  Fallback folder (or \"none\")", cur_fb)? {
        if let Err(err) = cfg.set_value("fallback_dir", &v) {
            ui.line(&format!("  Skipped: {err}"))?;
        }
    }
    let cur_cf = match cfg.general.conflict_strategy {
        ConflictStrategy::Rename => "rename",
        ConflictStrategy::Skip => "skip",
    };
    if let Some(v) = ui.prompt_default("  Conflict strategy (rename/skip)", cur_cf)? {
        if let Err(err) = cfg.set_value("conflict_strategy", &v) {
            ui.line(&format!("  Skipped: {err}"))?;
        }
    }
    cfg.general.dry_run = ui.confirm(
        "  Default to dry-run (never move files)?",
        cfg.general.dry_run,
    )?;
    cfg.general.journal_enabled = ui.confirm(
        "  Record moves in undo journal?",
        cfg.general.journal_enabled,
    )?;
    cfg.general.check_locks = ui.confirm(
        "  Skip files locked by another app?",
        cfg.general.check_locks,
    )?;
    cfg.save_to_path(cfg_path)?;
    ui.line(&ui.palette.green("  Saved behavior settings."))?;
    Ok(())
}

fn customize_rules<R: BufRead, W: Write>(
    ui: &mut Prompter<R, W>,
    cfg: &mut Config,
    cfg_path: &Path,
) -> Result<()> {
    loop {
        ui.line("")?;
        ui.line(&ui.palette.bold("Extension Rules"))?;
        ui.line(&format!(
            "  {} extensions across {} categories",
            cfg.rules.len(),
            unique_categories(cfg).len()
        ))?;
        ui.line("  1) List / search rules   2) Add or update rule   3) Remove rule   4) Switch preset   0) Back")?;
        let Some(ans) = ui.prompt("Choose [0-4]: ")? else {
            return Ok(());
        };
        match ans.as_str() {
            "1" => {
                let query = ui
                    .prompt("Filter text (Enter for all): ")?
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                let mut grouped: BTreeMap<String, Vec<String>> = BTreeMap::new();
                for (ext, cat) in &cfg.rules {
                    if query.is_empty()
                        || ext.to_ascii_lowercase().contains(&query)
                        || cat.to_ascii_lowercase().contains(&query)
                    {
                        grouped.entry(cat.clone()).or_default().push(ext.clone());
                    }
                }
                if grouped.is_empty() {
                    ui.line("  No matching rules.")?;
                } else {
                    for (cat, mut exts) in grouped {
                        exts.sort();
                        ui.line(&format!("  {cat}: {}", exts.join(", ")))?;
                    }
                }
            }
            "2" => {
                let Some(ext) = ui.prompt("Extension (e.g. webp, tar.gz): ")? else {
                    return Ok(());
                };
                let Some(cat) = ui.prompt("Destination folder (e.g. Images/WebP): ")? else {
                    return Ok(());
                };
                match cfg.set_rule(&ext, &cat) {
                    Ok((e, c)) => {
                        cfg.save_to_path(cfg_path)?;
                        ui.line(&format!("  Saved: .{e} -> {c}"))?;
                    }
                    Err(err) => ui.line(&format!("  Error: {err}"))?,
                }
            }
            "3" => {
                if let Some(ext) = ui.prompt("Extension to remove: ")? {
                    if let Some(prev) = cfg.remove_rule(&ext) {
                        cfg.save_to_path(cfg_path)?;
                        ui.line(&format!("  Removed .{ext} (was {prev})."))?;
                    } else {
                        ui.line("  Rule not found.")?;
                    }
                }
            }
            "4" => {
                for (i, preset) in RulePreset::ALL.iter().enumerate() {
                    ui.line(&format!(
                        "  {}) {:<9} {}",
                        i + 1,
                        preset.as_str(),
                        ui.palette.dim(preset.description())
                    ))?;
                }
                if let Some(pick) = ui.prompt("Preset [1-3]: ")? {
                    let chosen = match pick.as_str() {
                        "1" | "balanced" => Some(RulePreset::Balanced),
                        "2" | "simple" => Some(RulePreset::Simple),
                        "3" | "minimal" => Some(RulePreset::Minimal),
                        _ => None,
                    };
                    if let Some(preset) = chosen {
                        if ui.confirm(
                            &format!("Replace current rules with {preset:?} preset?"),
                            false,
                        )? {
                            cfg.apply_preset(preset);
                            cfg.save_to_path(cfg_path)?;
                            ui.line(&format!(
                                "  Applied {} preset ({} rules).",
                                preset.as_str(),
                                cfg.rules.len()
                            ))?;
                        }
                    }
                }
            }
            "0" | "q" | "" => return Ok(()),
            _ => ui.line("  Enter a number from 0 to 4.")?,
        }
    }
}

fn customize_ignore<R: BufRead, W: Write>(
    ui: &mut Prompter<R, W>,
    cfg: &mut Config,
    cfg_path: &Path,
) -> Result<()> {
    loop {
        ui.line("")?;
        ui.line(&ui.palette.bold("Ignore Rules (files never touched)"))?;
        ui.line(&format!(
            "  Dotfiles: {} | Symlinks: {}",
            cfg.ignore.dotfiles, cfg.ignore.symlinks
        ))?;
        ui.line(&format!(
            "  Extensions: {}",
            cfg.ignore.extensions.join(", ")
        ))?;
        ui.line(&format!("  Globs     : {}", cfg.ignore.globs.join(", ")))?;
        ui.line("  1) Add extension/glob   2) Remove extension/glob   3) Toggle dotfiles   4) Toggle symlinks   0) Back")?;
        let Some(ans) = ui.prompt("Choose [0-4]: ")? else {
            return Ok(());
        };
        match ans.as_str() {
            "1" => {
                if let Some(item) = ui.prompt("Extension (e.g. bak) or glob (e.g. *.tmp2): ")? {
                    let res = if item.contains('*') || item.contains('?') {
                        cfg.add_ignore_glob(&item)
                    } else {
                        cfg.add_ignore_extension(&item)
                    };
                    match res {
                        Ok(true) => {
                            cfg.save_to_path(cfg_path)?;
                            ui.line("  Added and saved.")?;
                        }
                        Ok(false) => ui.line("  Already ignored.")?,
                        Err(err) => ui.line(&format!("  Error: {err}"))?,
                    }
                }
            }
            "2" => {
                if let Some(item) = ui.prompt("Extension or glob to remove: ")? {
                    let removed = if item.contains('*') || item.contains('?') {
                        cfg.remove_ignore_glob(&item)
                    } else {
                        cfg.remove_ignore_extension(&item)
                    };
                    if removed {
                        cfg.save_to_path(cfg_path)?;
                        ui.line("  Removed and saved.")?;
                    } else {
                        ui.line("  Entry not found.")?;
                    }
                }
            }
            "3" => {
                cfg.ignore.dotfiles = !cfg.ignore.dotfiles;
                cfg.save_to_path(cfg_path)?;
                ui.line(&format!("  ignore.dotfiles = {}", cfg.ignore.dotfiles))?;
            }
            "4" => {
                cfg.ignore.symlinks = !cfg.ignore.symlinks;
                cfg.save_to_path(cfg_path)?;
                ui.line(&format!("  ignore.symlinks = {}", cfg.ignore.symlinks))?;
            }
            "0" | "q" | "" => return Ok(()),
            _ => ui.line("  Enter a number from 0 to 4.")?,
        }
    }
}

fn customize_updates<R: BufRead, W: Write>(
    ui: &mut Prompter<R, W>,
    cfg: &mut Config,
    cfg_path: &Path,
) -> Result<()> {
    ui.line("")?;
    ui.line(&ui.palette.bold("Auto-Update Settings"))?;
    cfg.update.enabled = ui.confirm("  Check for updates automatically?", cfg.update.enabled)?;
    cfg.update.auto_install = ui.confirm(
        "  Download & install verified updates automatically?",
        cfg.update.auto_install,
    )?;
    let cur = format_duration(cfg.update.check_interval);
    if let Some(v) = ui.prompt_default("  Check interval (e.g. 24h, 7d)", &cur)? {
        if let Err(err) = cfg.set_value("update.check_interval", &v) {
            ui.line(&format!("  Skipped: {err}"))?;
        }
    }
    cfg.save_to_path(cfg_path)?;
    ui.line(&ui.palette.green("  Saved update settings."))?;
    Ok(())
}

fn run_undo_menu<R: BufRead, W: Write>(ui: &mut Prompter<R, W>, jnl_path: &Path) -> Result<()> {
    let mut batches = read_batches(jnl_path).unwrap_or_default();
    if batches.is_empty() {
        ui.line("\nNo recorded sort batches to undo yet.")?;
        return Ok(());
    }
    batches.reverse();
    ui.line("")?;
    ui.line(&ui.palette.bold("Recent Sort Batches"))?;
    for (idx, b) in batches.iter().take(10).enumerate() {
        ui.line(&format!(
            "  [{}] {} — {} file(s)",
            idx + 1,
            b.batch_id,
            b.entries.len()
        ))?;
    }
    let Some(choice) = ui.prompt_default("Batch number to undo (0 to cancel)", "1")? else {
        return Ok(());
    };
    if choice == "0" {
        return Ok(());
    }
    let Ok(idx) = choice.parse::<usize>() else {
        ui.line("Invalid selection.")?;
        return Ok(());
    };
    let Some(batch) = idx.checked_sub(1).and_then(|i| batches.get(i)) else {
        ui.line("Batch number out of range.")?;
        return Ok(());
    };
    let id = batch.batch_id.clone();
    cmd_undo(jnl_path, Some(id.clone()), true, false)?;
    if ui.confirm("Restore these files now?", false)? {
        cmd_undo(jnl_path, Some(id), false, false)?;
    } else {
        ui.line("Undo cancelled.")?;
    }
    Ok(())
}

fn run_service_menu<R: BufRead, W: Write>(ui: &mut Prompter<R, W>, cfg: &Config) -> Result<()> {
    loop {
        let st = service::status()?;
        ui.line("")?;
        ui.line(&ui.palette.bold("Background Service"))?;
        ui.line(&format!(
            "  Status: {} ({}, {})",
            if st.installed {
                ui.palette.green("installed")
            } else {
                ui.palette.dim("not installed")
            },
            st.backend,
            st.detail
        ))?;
        ui.line(&format!(
            "  1) Install timer mode   {}",
            ui.palette.dim("0 MB idle RAM between sweeps (recommended)")
        ))?;
        ui.line(&format!(
            "  2) Install hybrid mode  {}",
            ui.palette.dim("Persistent low-CPU watcher daemon")
        ))?;
        ui.line("  3) Uninstall service")?;
        ui.line(&format!("  {}  Back", ui.palette.dim("0)")))?;
        let Some(choice) = ui.prompt("Choose [0-3]: ")? else {
            return Ok(());
        };
        match choice.as_str() {
            "1" => {
                let msg = service::install(cfg.general.interval, WatchMode::Timer)?;
                ui.line(&format!("  {}", ui.palette.green(&msg)))?;
            }
            "2" => {
                let msg = service::install(cfg.general.interval, WatchMode::Hybrid)?;
                ui.line(&format!("  {}", ui.palette.green(&msg)))?;
            }
            "3" => {
                let msg = service::uninstall()?;
                ui.line(&format!("  {msg}"))?;
            }
            "0" | "q" | "" => return Ok(()),
            _ => ui.line("  Enter a number from 0 to 3.")?,
        }
    }
}

struct HomeSnapshot {
    config_exists: bool,
    watch_dirs: Vec<String>,
    eligible_total: usize,
    skipped_total: usize,
    service_detail: String,
    last_batch_id: Option<String>,
}

fn gather_snapshot(
    cfg_path: &Path,
    jnl_path: &Path,
    dir_overrides: &[PathBuf],
    cfg: &Config,
) -> HomeSnapshot {
    let rules = RuleSet::compile(&cfg.rules, &cfg.ignore).ok();
    let fs_adapter = StdFsAdapter;
    let now = RealClock.now();
    let roots: Vec<PathBuf> = if dir_overrides.is_empty() {
        cfg.watch.iter().map(|w| expand_tilde(&w.path)).collect()
    } else {
        dir_overrides.to_vec()
    };

    let mut eligible_total = 0usize;
    let mut skipped_total = 0usize;
    let mut preview_cfg = cfg.clone();
    preview_cfg.general.stability_check = false;

    let mut watch_dirs = Vec::with_capacity(roots.len());
    for root in &roots {
        watch_dirs.push(root.display().to_string());
        if let Some(rules) = &rules {
            if root.exists() {
                let entries = fs_adapter.list_dir(root).unwrap_or_default();
                let dests = probe_existing_destinations(root, &entries, rules, &preview_cfg, |p| {
                    fs_adapter.exists(p)
                });
                let plan = plan_sort(
                    root,
                    &entries,
                    &dests,
                    rules,
                    &preview_cfg,
                    now,
                    |p| fs_adapter.is_locked(p),
                    |_| true,
                );
                eligible_total += plan.moves.len();
                skipped_total += plan
                    .skipped
                    .iter()
                    .filter(|s| s.reason != SkipReason::Directory)
                    .count();
            }
        }
    }

    let service_detail = service::status().map_or_else(
        |_| "unknown".to_string(),
        |s| {
            if s.installed {
                s.detail
            } else {
                "not installed".to_string()
            }
        },
    );
    let last_batch_id = read_batches(jnl_path)
        .ok()
        .and_then(|b| b.last().map(|x| x.batch_id.clone()));

    HomeSnapshot {
        config_exists: cfg_path.exists(),
        watch_dirs,
        eligible_total,
        skipped_total,
        service_detail,
        last_batch_id,
    }
}

fn print_home_header<R: BufRead, W: Write>(
    ui: &mut Prompter<R, W>,
    cfg: &Config,
    snap: &HomeSnapshot,
) -> Result<()> {
    ui.line(&format!(
        "{} {}",
        ui.palette.bold("FileSortify"),
        ui.palette.dim(&format!(
            "v{} — calm, customizable file organizer",
            env!("CARGO_PKG_VERSION")
        ))
    ))?;
    ui.line(
        &ui.palette
            .dim("────────────────────────────────────────────────────────────"),
    )?;
    let ready_summary = if snap.eligible_total == 0 {
        ui.palette.dim(&format!(
            "0 ready to sort, {} waiting/ignored",
            snap.skipped_total
        ))
    } else {
        ui.palette.green(&format!(
            "{} ready to sort, {} waiting/ignored",
            snap.eligible_total, snap.skipped_total
        ))
    };
    ui.line(&format!("  Folders  : {}", snap.watch_dirs.join(", ")))?;
    ui.line(&format!("  Status   : {ready_summary}"))?;
    ui.line(&format!(
        "  Schedule : {:?}, every {}, quiet period {}",
        cfg.general.mode,
        format_duration(cfg.general.interval),
        format_duration(cfg.general.min_age)
    ))?;
    ui.line(&format!(
        "  Rules    : {} extensions in {} categories | Service: {}",
        cfg.rules.len(),
        unique_categories(cfg).len(),
        snap.service_detail
    ))?;
    if let Some(id) = &snap.last_batch_id {
        ui.line(&format!("  Last undo: {id}"))?;
    }
    ui.line(
        &ui.palette
            .dim("────────────────────────────────────────────────────────────"),
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn setup_wizard_writes_customized_config() {
        let tmp = tempfile::TempDir::new().unwrap();
        let cfg_path = tmp.path().join("config.toml");
        let jnl_path = tmp.path().join("journal.jsonl");

        // Inputs:
        // folders -> "~/Downloads, ~/Desktop"
        // style -> "2" (simple)
        // interval -> "10m"
        // min_age -> "5m"
        // fallback -> "Other"
        // conflict -> "skip"
        // mode -> "1" (timer)
        // save -> "y"
        // service -> "n"
        // dry-run preview -> "n"
        let answers = "~/Downloads, ~/Desktop\n2\n10m\n5m\nOther\nskip\n1\ny\nn\nn\n";
        let mut out = Vec::new();
        let mut ui = Prompter::new(Cursor::new(answers), &mut out);

        run_setup_wizard_with(&mut ui, &cfg_path, &jnl_path, &[], true).unwrap();

        let saved = Config::load_from_path(&cfg_path).unwrap();
        assert_eq!(saved.watch.len(), 2);
        assert_eq!(saved.watch[1].path, "~/Desktop");
        assert_eq!(
            saved.rules.get("pdf").map(String::as_str),
            Some("Documents")
        );
        assert_eq!(saved.general.interval, std::time::Duration::from_secs(600));
        assert_eq!(saved.general.min_age, std::time::Duration::from_secs(300));
        assert_eq!(saved.general.fallback_dir, "Other");
        assert_eq!(saved.general.conflict_strategy, ConflictStrategy::Skip);
        assert_eq!(saved.general.mode, WatchMode::Timer);
    }

    #[test]
    fn customize_rules_add_and_remove_persist() {
        let tmp = tempfile::TempDir::new().unwrap();
        let cfg_path = tmp.path().join("config.toml");
        let mut cfg = Config::default();

        // Add rule -> ext="webp", cat="Images/Custom", then remove "webp", then exit.
        let answers = "2\n.webp\nImages/Custom\n3\nwebp\n0\n";
        let mut out = Vec::new();
        let mut ui = Prompter::new(Cursor::new(answers), &mut out);

        customize_rules(&mut ui, &mut cfg, &cfg_path).unwrap();
        assert!(!cfg.rules.contains_key("webp"));
        assert!(cfg_path.exists());
    }
}
