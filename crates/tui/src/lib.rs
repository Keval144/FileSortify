//! Lightweight terminal UI (`ratatui`) sitting cleanly on top of `filesortify-core`.
//!
//! Keeps the headless `filesortify` CLI/daemon completely free of terminal UI dependencies.

pub mod app;
pub mod ui;

pub use app::{App, InputMode, Tab};
