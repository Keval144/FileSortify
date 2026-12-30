//! Binary entrypoint for `filesortify-tui`.

use std::io;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::Result;
use clap::Parser;
use crossterm::event::{self, Event, KeyCode, KeyEventKind};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use filesortify_core::config::{config_path, Config};
use filesortify_core::fs_real::{RealClock, StdFsAdapter};
use filesortify_core::journal::journal_path;
use filesortify_tui::app::{App, InputMode, Tab, AUTO_REFRESH_INTERVAL};
use filesortify_tui::ui;
use ratatui::backend::CrosstermBackend;
use ratatui::Terminal;

#[derive(Debug, Parser)]
#[command(
    name = "filesortify-tui",
    version,
    about = "Optional lightweight terminal UI for FileSortify",
    after_help = "\
Examples:
  filesortify-tui
  filesortify-tui --dir ~/Downloads
  filesortify-tui --config ~/custom/config.toml --journal ~/custom/journal.jsonl"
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

    let mut app = App::new(config, cfg_path, jnl_path, cli.dirs);
    let fs_adapter = StdFsAdapter;
    let clock = RealClock;
    app.refresh(&fs_adapter, &clock);

    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let run_res = run_loop(&mut terminal, &mut app, fs_adapter, clock);

    let _ = disable_raw_mode();
    let _ = execute!(terminal.backend_mut(), LeaveAlternateScreen);
    let _ = terminal.show_cursor();

    run_res
}

fn run_loop(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    app: &mut App,
    fs: StdFsAdapter,
    clock: RealClock,
) -> Result<()> {
    let mut last_refresh = Instant::now();
    let mut needs_redraw = true;
    loop {
        if app.should_auto_refresh(last_refresh.elapsed()) {
            if app.refresh(&fs, &clock) {
                needs_redraw = true;
            }
            last_refresh = Instant::now();
        }

        if needs_redraw {
            terminal.draw(|frame| ui::render(frame, app))?;
            needs_redraw = false;
        }

        let poll_timeout = if app.input_mode == InputMode::Normal {
            AUTO_REFRESH_INTERVAL
                .saturating_sub(last_refresh.elapsed())
                .max(Duration::from_millis(50))
        } else {
            Duration::from_secs(5)
        };

        if !event::poll(poll_timeout)? {
            continue;
        }
        let key = match event::read()? {
            Event::Key(key) => key,
            Event::Resize(_, _) => {
                needs_redraw = true;
                continue;
            }
            _ => continue,
        };
        if key.kind != KeyEventKind::Press {
            continue;
        }
        needs_redraw = true;

        match app.input_mode {
            InputMode::Normal => {
                if app.show_help && matches!(key.code, KeyCode::Esc | KeyCode::Char('?')) {
                    app.show_help = false;
                    continue;
                }
                match key.code {
                    KeyCode::Char('q') => app.request_quit(),
                    KeyCode::Char('?') => app.show_help = !app.show_help,
                    KeyCode::Esc => app.show_help = false,
                    KeyCode::Tab => app.tab = app.tab.next(),
                    KeyCode::BackTab => app.tab = app.tab.prev(),
                    KeyCode::Char('1') => app.tab = Tab::Preview,
                    KeyCode::Char('2') => app.tab = Tab::Rules,
                    KeyCode::Char('3') => app.tab = Tab::Undo,
                    KeyCode::Char('4') => app.tab = Tab::Status,
                    KeyCode::Char('5') => app.tab = Tab::Settings,
                    KeyCode::Down | KeyCode::Char('j') => app.move_down(),
                    KeyCode::Up | KeyCode::Char('k') => app.move_up(),
                    KeyCode::Char('r') => {
                        app.refresh(&fs, &clock);
                        last_refresh = Instant::now();
                        app.status_message = "Refreshed preview and journal.".to_string();
                    }
                    KeyCode::Char('s') => {
                        app.sort_now(&fs, &clock);
                        last_refresh = Instant::now();
                    }
                    KeyCode::Char('u') if app.tab == Tab::Undo => {
                        app.undo_selected_batch(&fs, &clock);
                        last_refresh = Instant::now();
                    }
                    KeyCode::Char('/') if app.tab == Tab::Rules => {
                        app.input_mode = InputMode::FilterRules;
                    }
                    KeyCode::Char('a') if app.tab == Tab::Rules => {
                        app.rule_input.clear();
                        app.input_mode = InputMode::EditRule;
                    }
                    KeyCode::Char('e') if app.tab == Tab::Rules => {
                        if let Some((ext, cat)) = app.filtered_rules.get(app.rule_selected) {
                            app.rule_input = format!("{ext}={cat}");
                            app.input_mode = InputMode::EditRule;
                        }
                    }
                    KeyCode::Char('d') if app.tab == Tab::Rules => app.delete_selected_rule(),
                    KeyCode::Enter | KeyCode::Char(' ') if app.tab == Tab::Settings => {
                        app.activate_selected_setting();
                    }
                    KeyCode::Char('a') if app.tab == Tab::Settings => {
                        app.rule_input.clear();
                        app.input_mode = InputMode::AddFolder;
                    }
                    KeyCode::Char('i') if app.tab == Tab::Settings => {
                        app.rule_input.clear();
                        app.input_mode = InputMode::AddIgnore;
                    }
                    KeyCode::Char('d') if app.tab == Tab::Settings => {
                        app.delete_selected_setting_item();
                    }
                    KeyCode::Char('w') => app.save_config(),
                    _ => {}
                }
            }
            InputMode::FilterRules => match key.code {
                KeyCode::Esc | KeyCode::Enter => app.input_mode = InputMode::Normal,
                KeyCode::Backspace => {
                    app.rule_filter.pop();
                    app.rebuild_filtered_rules();
                }
                KeyCode::Char(c) => {
                    app.rule_filter.push(c);
                    app.rebuild_filtered_rules();
                }
                _ => {}
            },
            InputMode::EditRule
            | InputMode::EditSetting
            | InputMode::AddFolder
            | InputMode::AddIgnore => match key.code {
                KeyCode::Esc => {
                    app.rule_input.clear();
                    app.editing_setting_key = None;
                    app.input_mode = InputMode::Normal;
                }
                KeyCode::Enter => match app.input_mode {
                    InputMode::EditRule => app.apply_rule_input(),
                    InputMode::EditSetting => app.apply_setting_input(),
                    InputMode::AddFolder => app.apply_add_folder(),
                    InputMode::AddIgnore => app.apply_add_ignore(),
                    _ => {}
                },
                KeyCode::Backspace => {
                    app.rule_input.pop();
                }
                KeyCode::Char(c) => app.rule_input.push(c),
                _ => {}
            },
        }

        if app.should_quit {
            break;
        }
    }
    Ok(())
}
