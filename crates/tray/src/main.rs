//! Binary entrypoint for `filesortify-tray`.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use clap::Parser;
use filesortify_core::config::{config_path, runtime_dir, Config};
use filesortify_core::duration::parse_duration;
use filesortify_core::fs_real::{RealClock, StdFsAdapter};
use filesortify_core::journal::journal_path;
use filesortify_tray::{decode_icon_rgba, open_path_with_default_app, TrayState, ICON_PNG_BYTES};
use filesortify_watch::{InstanceLock, SweepEngine};
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIconBuilder};

#[derive(Debug, Parser)]
#[command(
    name = "filesortify-tray",
    version,
    about = "Optional lightweight system tray icon for FileSortify",
    after_help = "\
Examples:
  filesortify-tray
  filesortify-tray --interval 10m
  filesortify-tray --dir ~/Downloads --dry-run"
)]
struct Cli {
    /// Override path to config.toml
    #[arg(long)]
    config: Option<PathBuf>,

    /// Override path to journal.jsonl
    #[arg(long)]
    journal: Option<PathBuf>,

    /// Override watched directories (repeatable)
    #[arg(long = "dir")]
    dirs: Vec<PathBuf>,

    /// Override sweep interval (e.g. 7m, 5m, 10m, 90s, 1h)
    #[arg(long)]
    interval: Option<String>,

    /// Preview planned moves without modifying files
    #[arg(long)]
    dry_run: bool,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let cfg_path = cli.config.unwrap_or_else(config_path);
    let jnl_path = cli.journal.unwrap_or_else(journal_path);
    let mut config = Config::load_or_default(&cfg_path)?;
    if let Some(interval_str) = &cli.interval {
        config.general.interval = parse_duration(interval_str)?;
    }
    config.validate()?;

    let lock_path = runtime_dir().join("filesortify-tray.lock");
    let _instance_lock = InstanceLock::acquire(&lock_path)?;

    #[cfg(target_os = "linux")]
    gtk::init().context("failed to initialize GTK for system tray")?;

    let state = Arc::new(Mutex::new(TrayState::new(
        config.clone(),
        cfg_path,
        jnl_path.clone(),
        cli.dirs.clone(),
        cli.dry_run || config.general.dry_run,
    )));

    let paused = Arc::new(AtomicBool::new(false));
    let shutdown = Arc::new(AtomicBool::new(false));
    let wake = Arc::new((Mutex::new(false), Condvar::new()));

    let worker = spawn_scheduler_thread(
        config,
        jnl_path,
        cli.dirs,
        cli.dry_run,
        Arc::clone(&state),
        Arc::clone(&paused),
        Arc::clone(&shutdown),
        Arc::clone(&wake),
    );

    let (rgba, width, height) = decode_icon_rgba(ICON_PNG_BYTES)?;
    let icon = Icon::from_rgba(rgba, width, height).context("failed to build tray icon")?;

    let initial_status = state.lock().expect("tray state poisoned").status_text();
    let status_item = MenuItem::new(&initial_status, false, None);
    let sort_item = MenuItem::new("Sort Now", true, None);
    let pause_item = MenuItem::new("Pause", true, None);
    let config_item = MenuItem::new("Open Config", true, None);
    let quit_item = MenuItem::new("Quit", true, None);

    let menu = Menu::new();
    menu.append(&status_item)?;
    menu.append(&PredefinedMenuItem::separator())?;
    menu.append(&sort_item)?;
    menu.append(&pause_item)?;
    menu.append(&config_item)?;
    menu.append(&PredefinedMenuItem::separator())?;
    menu.append(&quit_item)?;

    let _tray_icon = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_tooltip("FileSortify")
        .with_icon(icon)
        .build()
        .context("failed to create system tray icon")?;

    let sort_id = sort_item.id().clone();
    let pause_id = pause_item.id().clone();
    let config_id = config_item.id().clone();
    let quit_id = quit_item.id().clone();

    let handle_event = {
        let state = Arc::clone(&state);
        let paused = Arc::clone(&paused);
        let shutdown = Arc::clone(&shutdown);
        let wake = Arc::clone(&wake);
        let status_item = status_item.clone();
        let pause_item = pause_item.clone();
        move |event: MenuEvent| -> bool {
            let mut st = state.lock().expect("tray state poisoned");
            if event.id == sort_id {
                let fs_adapter = StdFsAdapter;
                let clock = RealClock;
                match st.sort_now(&fs_adapter, &clock) {
                    Ok(_) => status_item.set_text(st.status_text()),
                    Err(err) => {
                        st.last_summary = Some(format!("error: {err}"));
                        status_item.set_text(st.status_text());
                    }
                }
            } else if event.id == pause_id {
                let is_paused = st.toggle_pause();
                paused.store(is_paused, Ordering::Relaxed);
                pause_item.set_text(st.pause_label());
                status_item.set_text(st.status_text());
                notify_wake(&wake);
            } else if event.id == config_id {
                if let Err(err) = st
                    .ensure_config_file()
                    .and_then(|()| open_path_with_default_app(&st.config_path))
                {
                    st.last_summary = Some(format!("config error: {err}"));
                    status_item.set_text(st.status_text());
                }
            } else if event.id == quit_id {
                shutdown.store(true, Ordering::Relaxed);
                notify_wake(&wake);
                return true;
            }
            false
        }
    };

    #[cfg(target_os = "linux")]
    {
        let status_refresh = status_item.clone();
        let state_refresh = Arc::clone(&state);
        gtk::glib::timeout_add_local(Duration::from_millis(150), move || {
            while let Ok(event) = MenuEvent::receiver().try_recv() {
                if handle_event(event) {
                    gtk::main_quit();
                    return gtk::glib::ControlFlow::Break;
                }
            }
            if let Ok(st) = state_refresh.try_lock() {
                status_refresh.set_text(st.status_text());
            }
            gtk::glib::ControlFlow::Continue
        });
        gtk::main();
    }

    #[cfg(not(target_os = "linux"))]
    {
        loop {
            if let Ok(event) = MenuEvent::receiver().recv_timeout(Duration::from_millis(200)) {
                if handle_event(event) {
                    break;
                }
            }
            if let Ok(st) = state.try_lock() {
                status_item.set_text(st.status_text());
            }
            if shutdown.load(Ordering::Relaxed) {
                break;
            }
        }
    }

    shutdown.store(true, Ordering::Relaxed);
    notify_wake(&wake);
    let _ = worker.join();
    Ok(())
}

fn notify_wake(wake: &(Mutex<bool>, Condvar)) {
    let (lock, cvar) = wake;
    let mut flag = lock.lock().expect("wake mutex poisoned");
    *flag = true;
    cvar.notify_all();
}

#[allow(clippy::too_many_arguments)]
fn spawn_scheduler_thread(
    config: Config,
    journal_path: PathBuf,
    dir_overrides: Vec<PathBuf>,
    dry_run: bool,
    state: Arc<Mutex<TrayState>>,
    paused: Arc<AtomicBool>,
    shutdown: Arc<AtomicBool>,
    wake: Arc<(Mutex<bool>, Condvar)>,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let Ok(mut engine) = SweepEngine::new(config.clone()) else {
            return;
        };
        let fs_adapter = StdFsAdapter;
        let clock = RealClock;
        let interval = config.general.interval;
        let active_journal = if config.general.journal_enabled && !dry_run {
            Some(journal_path)
        } else {
            None
        };

        while !shutdown.load(Ordering::Relaxed) {
            let deadline = Instant::now() + interval;
            let (lock, cvar) = &*wake;
            let mut guard = lock.lock().expect("sleep mutex poisoned");
            while !shutdown.load(Ordering::Relaxed) {
                let now = Instant::now();
                if now >= deadline {
                    break;
                }
                let (next_guard, timeout) = cvar
                    .wait_timeout(guard, deadline.saturating_duration_since(now))
                    .expect("condvar wait poisoned");
                guard = next_guard;
                *guard = false;
                if timeout.timed_out() {
                    break;
                }
            }
            drop(guard);

            if shutdown.load(Ordering::Relaxed) {
                break;
            }
            if paused.load(Ordering::Relaxed) {
                continue;
            }

            let roots = if dir_overrides.is_empty() {
                state.lock().expect("tray state poisoned").watch_roots()
            } else {
                dir_overrides.clone()
            };

            if let Ok(summaries) = engine.sweep_once(
                &roots,
                &fs_adapter,
                &clock,
                dry_run,
                active_journal.as_deref(),
                true,
            ) {
                let moved: usize = summaries.iter().map(|s| s.report.moved.len()).sum();
                let skipped: usize = summaries.iter().map(|s| s.report.skipped_count).sum();
                if let Ok(mut st) = state.lock() {
                    st.last_summary = Some(format!("moved {moved}, skipped {skipped}"));
                }
            }
        }
    })
}
