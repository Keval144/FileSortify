//! Pure rules engine, deferred planner, safe executor, and undo journal for `FileSortify`.

pub mod config;
pub mod duration;
pub mod error;
pub mod executor;
pub mod fs_real;
pub mod journal;
pub mod planner;
pub mod rules;
#[cfg(any(test, feature = "test-util"))]
pub mod testing;
pub mod traits;

pub use config::{
    config_path, default_ignore_extensions, default_ignore_globs, default_rules, expand_tilde,
    minimal_rules, runtime_dir, simple_rules, starter_toml, state_dir, Config, ConflictStrategy,
    GeneralConfig, IgnoreConfig, RulePreset, UpdateConfig, WatchConfig, WatchMode, CONFIG_KEYS,
    DEFAULT_UPDATE_CHECK_INTERVAL_SECS, DEFAULT_UPDATE_REPO,
};
pub use duration::{format_duration, parse_duration};
pub use error::CoreError;
pub use executor::{execute_plan, ExecutionReport, MoveFailure, MoveOutcome};
pub use fs_real::{RealClock, StdFsAdapter};
pub use journal::{
    journal_path, read_batches, undo_batch, undo_latest, JournalBatch, JournalEntry, UndoReport,
    DEFAULT_MAX_BATCHES, DEFAULT_MAX_BYTES,
};
pub use planner::{
    plan_sort, DestIndex, FileFingerprint, PlannedMove, SkipReason, SkippedEntry, SortPlan,
    StabilityTracker,
};
pub use rules::{is_windows_reserved_name, RuleSet};
pub use traits::{Clock, DirEntryMeta, FsAdapter};
