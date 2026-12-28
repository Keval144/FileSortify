//! `ratatui` rendering views for `filesortify-tui`.

use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, Borders, Cell, List, ListItem, Paragraph, Row, Table, TableState, Tabs, Wrap,
};
use ratatui::Frame;

use crate::app::{App, InputMode, Tab};

/// Render the full TUI frame.
pub fn render(frame: &mut Frame<'_>, app: &App) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3), // header tabs
            Constraint::Min(8),    // active body
            Constraint::Length(3), // status/input bar
        ])
        .split(frame.area());

    render_tabs(frame, app, chunks[0]);
    match app.tab {
        Tab::Preview => render_preview(frame, app, chunks[1]),
        Tab::Rules => render_rules(frame, app, chunks[1]),
        Tab::Undo => render_undo(frame, app, chunks[1]),
        Tab::Status => render_status(frame, app, chunks[1]),
    }
    render_footer(frame, app, chunks[2]);
}

fn render_tabs(frame: &mut Frame<'_>, app: &App, area: Rect) {
    let titles: Vec<Line<'_>> = Tab::ALL
        .iter()
        .map(|t| Line::from(Span::raw(t.label())))
        .collect();
    let selected = Tab::ALL.iter().position(|t| *t == app.tab).unwrap_or(0);
    let dirty_badge = if app.config_dirty { " [unsaved]" } else { "" };
    let title = format!(
        " FileSortify TUI v{}{dirty_badge} ",
        env!("CARGO_PKG_VERSION")
    );
    let tabs = Tabs::new(titles)
        .block(Block::default().borders(Borders::ALL).title(title))
        .select(selected)
        .highlight_style(
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        );
    frame.render_widget(tabs, area);
}

fn render_preview(frame: &mut Frame<'_>, app: &App, area: Rect) {
    let header = Row::new(vec!["Action", "Filename", "Category / Reason"]).style(
        Style::default()
            .fg(Color::Yellow)
            .add_modifier(Modifier::BOLD),
    );

    let rows: Vec<Row<'_>> = app
        .preview_rows
        .iter()
        .map(|item| {
            let (badge, color) = if item.is_move {
                if item.collision_renamed {
                    ("RENAME", Color::Cyan)
                } else {
                    ("MOVE", Color::Green)
                }
            } else {
                ("HOLD", Color::DarkGray)
            };
            Row::new(vec![
                Cell::from(badge).style(Style::default().fg(color)),
                Cell::from(item.file_name.clone()),
                Cell::from(item.detail.clone()),
            ])
        })
        .collect();

    let title = format!(
        " Dry-Run Preview — {} eligible, {} deferred/ignored (r refresh · s sort now) ",
        app.preview_moves, app.preview_skipped
    );

    let table = Table::new(
        rows,
        [
            Constraint::Length(8),
            Constraint::Percentage(44),
            Constraint::Percentage(48),
        ],
    )
    .header(header)
    .block(Block::default().borders(Borders::ALL).title(title))
    .row_highlight_style(
        Style::default()
            .bg(Color::DarkGray)
            .add_modifier(Modifier::BOLD),
    );

    let mut state = TableState::default();
    if !app.preview_rows.is_empty() {
        state.select(Some(app.preview_selected));
    }
    frame.render_stateful_widget(table, area, &mut state);
}

fn render_rules(frame: &mut Frame<'_>, app: &App, area: Rect) {
    let header = Row::new(vec!["Extension", "Category Folder"]).style(
        Style::default()
            .fg(Color::Yellow)
            .add_modifier(Modifier::BOLD),
    );

    let rows: Vec<Row<'_>> = app
        .filtered_rules
        .iter()
        .map(|(ext, cat)| Row::new(vec![format!(".{ext}"), cat.clone()]))
        .collect();

    let filter_label = if app.rule_filter.is_empty() {
        String::new()
    } else {
        format!(" [filter: {}]", app.rule_filter)
    };
    let title = format!(
        " Rules ({}/{}) across {} categories{filter_label} (/ filter · a add · d del · w save) ",
        app.filtered_rules.len(),
        app.config.rules.len(),
        app.category_count()
    );

    let table = Table::new(rows, [Constraint::Length(18), Constraint::Min(24)])
        .header(header)
        .block(Block::default().borders(Borders::ALL).title(title))
        .row_highlight_style(
            Style::default()
                .bg(Color::DarkGray)
                .add_modifier(Modifier::BOLD),
        );

    let mut state = TableState::default();
    if !app.filtered_rules.is_empty() {
        state.select(Some(app.rule_selected));
    }
    frame.render_stateful_widget(table, area, &mut state);
}

fn render_undo(frame: &mut Frame<'_>, app: &App, area: Rect) {
    let items: Vec<ListItem<'_>> = if app.batches.is_empty() {
        vec![ListItem::new("No recorded move batches yet.")]
    } else {
        app.batches
            .iter()
            .enumerate()
            .map(|(idx, batch)| {
                let style = if idx == app.batch_selected {
                    Style::default()
                        .fg(Color::Cyan)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default()
                };
                ListItem::new(format!(
                    "{} — {} file(s) (ts {})",
                    batch.batch_id,
                    batch.entries.len(),
                    batch.ts
                ))
                .style(style)
            })
            .collect()
    };

    let list = List::new(items).block(
        Block::default()
            .borders(Borders::ALL)
            .title(" Undo Journal Batches (u undo selected · r refresh) "),
    );
    frame.render_widget(list, area);
}

fn render_status(frame: &mut Frame<'_>, app: &App, area: Rect) {
    let mut lines = vec![
        Line::from(vec![
            Span::styled("Config: ", Style::default().fg(Color::Yellow)),
            Span::raw(app.config_display().display().to_string()),
        ]),
        Line::from(vec![
            Span::styled("Journal: ", Style::default().fg(Color::Yellow)),
            Span::raw(app.journal_path.display().to_string()),
        ]),
        Line::from(vec![
            Span::styled("Schedule: ", Style::default().fg(Color::Yellow)),
            Span::raw(app.timing_summary()),
        ]),
        Line::from(vec![
            Span::styled("Rules: ", Style::default().fg(Color::Yellow)),
            Span::raw(format!(
                "{} extensions across {} categories",
                app.config.rules.len(),
                app.category_count()
            )),
        ]),
        Line::from(""),
        Line::from(Span::styled(
            "Watched Directories:",
            Style::default().fg(Color::Yellow),
        )),
    ];

    for root in app.watch_roots() {
        lines.push(Line::from(format!("  • {}", root.display())));
    }

    lines.push(Line::from(""));
    lines.push(Line::from(
        "Keys: Tab/1-4 switch tabs · j/k move · r refresh · s sort now · / filter · a add · d del · w save · u undo · q quit",
    ));

    let para = Paragraph::new(lines).wrap(Wrap { trim: false }).block(
        Block::default()
            .borders(Borders::ALL)
            .title(" Status & Keys "),
    );
    frame.render_widget(para, area);
}

fn render_footer(frame: &mut Frame<'_>, app: &App, area: Rect) {
    let (title, text, color) = match app.input_mode {
        InputMode::Normal => (" Status ", app.status_message.as_str(), Color::White),
        InputMode::FilterRules => (
            " Filter Rules (Enter apply · Esc cancel) ",
            app.rule_filter.as_str(),
            Color::Cyan,
        ),
        InputMode::EditRule => (
            " Add/Edit Rule: ext=Category/Subcategory (Enter apply · Esc cancel) ",
            app.rule_input.as_str(),
            Color::Green,
        ),
    };
    let footer = Paragraph::new(text)
        .style(Style::default().fg(color))
        .block(Block::default().borders(Borders::ALL).title(title));
    frame.render_widget(footer, area);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::{Duration, SystemTime};

    use filesortify_core::config::Config;
    use filesortify_core::testing::{FakeClock, InMemoryFs};
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    #[test]
    fn renders_all_tabs_without_panicking() {
        let backend = TestBackend::new(100, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut app = App::new(
            Config::default(),
            PathBuf::from("/tmp/config.toml"),
            PathBuf::from("/tmp/journal.jsonl"),
            vec![PathBuf::from("/dl")],
        );
        let fs = InMemoryFs::new();
        let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000);
        fs.add_file("/dl/notes.md", 128, t0);
        app.refresh(&fs, &FakeClock::new(t0 + Duration::from_secs(600)));

        for tab in Tab::ALL {
            app.tab = tab;
            terminal.draw(|f| render(f, &app)).unwrap();
        }
    }
}
