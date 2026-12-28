//! Blocking, near-zero-CPU watchdog loop supporting `hybrid` and `timer` modes.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use filesortify_core::config::{config_path, expand_tilde, Config, WatchMode};
use filesortify_core::journal::journal_path;
use filesortify_core::traits::{Clock, FsAdapter};
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};

use crate::dirty::DirtyQueue;
use crate::engine::{SweepEngine, SweepSummary};
use crate::error::WatchError;

/// Options controlling the foreground watchdog loop.
#[derive(Debug, Clone)]
pub struct WatchOptions {
    /// Override watched directories instead of reading `config.watch`.
    pub watch_dirs: Vec<PathBuf>,
    /// Override sweep interval instead of `config.general.interval`.
    pub interval_override: Option<Duration>,
    /// Override watchdog mode instead of `config.general.mode`.
    pub mode_override: Option<WatchMode>,
    /// Run without mutating files.
    pub dry_run: bool,
    /// Path to `config.toml` for reload on `SIGHUP` (Unix).
    pub config_file: Option<PathBuf>,
    /// Optional explicit journal path (defaults to OS state dir when journal is enabled).
    pub journal_file: Option<PathBuf>,
    /// Optional upper bound on sweep ticks (useful for tests or scheduled batch runs).
    pub max_ticks: Option<usize>,
    /// Optional shared wake notifier (send `()` to interrupt sleep immediately on shutdown/reload).
    pub wake: Option<Arc<(Mutex<bool>, Condvar)>>,
    /// Shared shutdown flag (flipped by Ctrl-C / `SIGINT` / `SIGTERM`).
    pub shutdown: Arc<AtomicBool>,
}

impl Default for WatchOptions {
    fn default() -> Self {
        Self {
            watch_dirs: Vec::new(),
            interval_override: None,
            mode_override: None,
            dry_run: false,
            config_file: None,
            journal_file: None,
            max_ticks: None,
            wake: None,
            shutdown: Arc::new(AtomicBool::new(false)),
        }
    }
}

/// Run the calm deferred watchdog loop until `options.shutdown` is set or `max_ticks` elapses.
///
/// The OS event callback performs only O(1) dirty-set insertion and **never** sorts inline.
/// Between ticks the thread sleeps unconditionally on a kernel [`Condvar`], consuming ~0% CPU.
pub fn run_watchdog(
    mut config: Config,
    options: &WatchOptions,
    fs: &dyn FsAdapter,
    clock: &dyn Clock,
    mut on_tick: impl FnMut(&[SweepSummary]),
) -> Result<(), WatchError> {
    if let Some(interval) = options.interval_override {
        config.general.interval = interval;
    }
    if let Some(mode) = options.mode_override {
        config.general.mode = mode;
    }

    let roots = if options.watch_dirs.is_empty() {
        config
            .watch
            .iter()
            .map(|w| expand_tilde(&w.path))
            .collect::<Vec<_>>()
    } else {
        options.watch_dirs.clone()
    };

    let journal = if config.general.journal_enabled && !options.dry_run {
        Some(options.journal_file.clone().unwrap_or_else(journal_path))
    } else {
        None
    };

    let mut engine = SweepEngine::new(config)?;
    let shared_dirty = Arc::new(Mutex::new(DirtyQueue::new(
        engine.config().general.dirty_set_cap,
    )));
    let reload_flag = Arc::new(AtomicBool::new(false));
    let wake_pair = options
        .wake
        .clone()
        .unwrap_or_else(|| Arc::new((Mutex::new(false), Condvar::new())));

    #[cfg(unix)]
    {
        let _ = signal_hook::flag::register(signal_hook::consts::SIGHUP, Arc::clone(&reload_flag));
    }

    // Keep watcher alive for the duration of the loop in hybrid mode.
    let watcher = if engine.config().general.mode == WatchMode::Hybrid {
        let dirty_ref = Arc::clone(&shared_dirty);
        let category_dirs = engine.category_dirs_lower().clone();

        match attach_hybrid_watcher(&roots, category_dirs, dirty_ref) {
            Ok(w) => Some(w),
            Err(err) => {
                eprintln!(
                    "filesortify: hybrid watcher unavailable ({err}); falling back to timer mode"
                );
                None
            }
        }
    } else {
        None
    };

    let mut ticks_done = 0usize;
    let mut first_tick = true;

    loop {
        if options.shutdown.load(Ordering::Relaxed) {
            break;
        }

        if reload_flag.swap(false, Ordering::AcqRel) {
            let cfg_file = options.config_file.clone().unwrap_or_else(config_path);
            match Config::load_from_path(&cfg_file) {
                Ok(mut reloaded) => {
                    if let Some(interval) = options.interval_override {
                        reloaded.general.interval = interval;
                    }
                    if let Some(mode) = options.mode_override {
                        reloaded.general.mode = mode;
                    }
                    if engine.reload_config(reloaded).is_ok() {
                        shared_dirty
                            .lock()
                            .expect("dirty queue poisoned")
                            .mark_full_rescan();
                    }
                }
                Err(err) => {
                    eprintln!("filesortify: config reload ignored ({err})");
                }
            }
        }

        let interval = engine.config().general.interval;
        if !first_tick {
            sleep_interruptible(&wake_pair, interval, &options.shutdown, &reload_flag);
            if options.shutdown.load(Ordering::Relaxed) {
                break;
            }
        }
        first_tick = false;

        // Transfer dirty notifications accumulated during sleep into the engine.
        let force_full = if watcher.is_some() && engine.config().general.mode == WatchMode::Hybrid {
            let batch = shared_dirty.lock().expect("dirty queue poisoned").drain();
            for path in batch.paths {
                engine.record_dirty(path);
            }
            if batch.needs_full_rescan {
                engine.request_full_rescan();
            }
            false
        } else {
            true
        };

        let summaries = engine.sweep_once(
            &roots,
            fs,
            clock,
            options.dry_run,
            journal.as_deref(),
            force_full,
        )?;
        on_tick(&summaries);

        ticks_done += 1;
        if let Some(limit) = options.max_ticks {
            if ticks_done >= limit {
                break;
            }
        }
    }

    Ok(())
}

fn attach_hybrid_watcher(
    roots: &[PathBuf],
    category_dirs_lower: std::collections::HashSet<String>,
    dirty: Arc<Mutex<DirtyQueue>>,
) -> Result<RecommendedWatcher, notify::Error> {
    let roots_for_cb = roots.to_owned();
    let mut watcher = notify::recommended_watcher(move |res: Result<Event, notify::Error>| {
        let Ok(mut queue) = dirty.lock() else {
            return;
        };
        let Ok(event) = res else {
            queue.mark_full_rescan();
            return;
        };
        if event.need_rescan() {
            queue.mark_full_rescan();
            return;
        }
        if !matches!(
            event.kind,
            EventKind::Create(_) | EventKind::Modify(_) | EventKind::Any
        ) {
            return;
        }
        for path in event.paths {
            if let Some(root) = roots_for_cb
                .iter()
                .find(|r| path.parent() == Some(r.as_path()))
            {
                if DirtyQueue::is_direct_candidate(&path, root, &category_dirs_lower) {
                    queue.insert(path);
                }
            }
        }
    })?;

    for root in roots {
        if root.exists() {
            watcher.watch(root, RecursiveMode::NonRecursive)?;
        }
    }

    Ok(watcher)
}

fn sleep_interruptible(
    wake_pair: &(Mutex<bool>, Condvar),
    duration: Duration,
    shutdown: &AtomicBool,
    reload: &AtomicBool,
) {
    let deadline = Instant::now() + duration;
    let (lock, cvar) = wake_pair;
    let mut guard = lock.lock().expect("sleep mutex poisoned");

    while !shutdown.load(Ordering::Relaxed) && !reload.load(Ordering::Relaxed) {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        let remaining = deadline.saturating_duration_since(now);
        let (next_guard, timeout) = cvar
            .wait_timeout(guard, remaining)
            .expect("condvar wait poisoned");
        guard = next_guard;
        *guard = false;
        if timeout.timed_out() {
            break;
        }
    }
}
