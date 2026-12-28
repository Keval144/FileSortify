//! Low-overhead deferred watchdog (`hybrid` and `timer` modes) for `FileSortify`.

pub mod dirty;
pub mod engine;
pub mod error;
pub mod instance;
pub mod watchdog;

pub use dirty::{DirtyBatch, DirtyQueue};
pub use engine::{SweepEngine, SweepSummary};
pub use error::WatchError;
pub use instance::InstanceLock;
pub use watchdog::{run_watchdog, WatchOptions};
