//! Binary entrypoint for `filesortify-gui`.

use std::path::PathBuf;

use anyhow::Result;
use clap::Parser;
use eframe::egui;
use filesortify_core::config::{config_path, Config};
use filesortify_core::journal::journal_path;
use filesortify_gui::app::GuiState;
use filesortify_gui::icon::window_icon;
use filesortify_gui::ui::FileSortifyGuiApp;

#[derive(Debug, Parser)]
#[command(
    name = "filesortify-gui",
    version,
    about = "Optional lightweight native GUI (egui) for FileSortify",
    after_help = "\
Examples:
  filesortify-gui
  filesortify-gui --dir ~/Downloads
  filesortify-gui --config ~/custom/config.toml --journal ~/custom/journal.jsonl"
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
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let cfg_path = cli.config.unwrap_or_else(config_path);
    let jnl_path = cli.journal.unwrap_or_else(journal_path);
    let config = Config::load_or_default(&cfg_path)?;
    let state = GuiState::new(config, cfg_path, jnl_path, cli.dirs);

    let mut viewport = egui::ViewportBuilder::default()
        .with_title("FileSortify")
        .with_inner_size([860.0, 560.0])
        .with_min_inner_size([620.0, 400.0]);
    if let Some(icon) = window_icon() {
        viewport = viewport.with_icon(icon);
    }

    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    eframe::run_native(
        "FileSortify",
        options,
        Box::new(move |cc| Ok(Box::new(FileSortifyGuiApp::new(cc, state)))),
    )
    .map_err(|err| anyhow::anyhow!("failed to start GUI: {err}"))?;

    Ok(())
}
