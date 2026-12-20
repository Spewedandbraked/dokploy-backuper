use chrono::{DateTime, Local, Utc};
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{
    Block, Borders, Cell, Clear, Paragraph, Row, Table, TableState, Tabs, Wrap,
};
use ratatui::Frame;

use crate::model::*;
use crate::tui::app::{
    App, DetailTab, Modal, OverrideField, Screen, SettingField,
};

const ACCENT: Color = Color::Cyan;
const DIM: Color = Color::DarkGray;

fn highlight_style() -> Style {
    Style::default()
        .fg(Color::Black)
        .bg(ACCENT)
        .add_modifier(Modifier::BOLD)
}

fn outer_block(title: Line<'static>) -> Block<'static> {
    Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(DIM))
        .title(title)
}

pub fn draw(app: &mut App, frame: &mut Frame) {
    let area = frame.area();
    let chunks = Layout::vertical([
        Constraint::Length(4),
        Constraint::Min(5),
        Constraint::Length(2),
    ])
    .split(area);

    draw_header(app, frame, chunks[0]);
    match app.screen {
        Screen::Dashboard => draw_dashboard(app, frame, chunks[1]),
        Screen::Detail => draw_detail(app, frame, chunks[1]),
        Screen::Override => draw_override(app, frame, chunks[1]),
        Screen::Settings => draw_settings(app, frame, chunks[1]),
        Screen::Logs => draw_logs(app, frame, chunks[1]),
    }
    draw_footer(app, frame, chunks[2]);
    draw_modal(app, frame, area);
}

// ---------------------------------------------------------------- helpers

fn fmt_dt(dt: DateTime<Utc>) -> String {
    dt.with_timezone(&Local)
        .format("%Y-%m-%d %H:%M")
        .to_string()
}

fn fmt_dt_opt(dt: Option<DateTime<Utc>>) -> String {
    dt.map(fmt_dt).unwrap_or_else(|| "—".to_string())
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn screen_title(s: Screen) -> &'static str {
    match s {
        Screen::Dashboard => "Dashboard",
        Screen::Detail => "Backups",
        Screen::Override => "Schedule & retention override",
        Screen::Settings => "Settings",
        Screen::Logs => "Logs",
    }
}

// ---------------------------------------------------------------- header

fn draw_header(app: &App, frame: &mut Frame, area: Rect) {
    let shared = app.shared.lock().unwrap();

    let mut line1: Vec<Span<'static>> = Vec::new();
    line1.push(Span::styled(" API ", Style::default().fg(DIM)));
    if shared.configured {
        line1.push(Span::raw(app.config.server.base_url.clone()));
    } else {
        line1.push(Span::styled(
            "not configured",
            Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD),
        ));
    }
    line1.push(Span::styled(
        format!("   Sources: {}", shared.sources.len()),
        Style::default().fg(Color::White),
    ));
    line1.push(Span::styled(
        format!("   Destinations: {}", shared.destinations_count),
        Style::default().fg(DIM),
    ));
    line1.push(Span::styled("   Storage: ", Style::default().fg(DIM)));
    let storage = app.config.storage.root.trim();
    if storage.is_empty() {
        line1.push(Span::styled(
            "not set",
            Style::default().fg(Color::Yellow),
        ));
    } else {
        line1.push(Span::raw(storage.to_string()));
    }

    let mut line2: Vec<Span<'static>> = Vec::new();
    if shared.discovery_in_progress {
        line2.push(Span::styled(
            " Discovering backup sources in Dokploy...",
            Style::default().fg(Color::Yellow),
        ));
    } else if let Some(err) = &shared.discovery_error {
        line2.push(Span::styled(
            format!(" Discovery error: {}", truncate(err, 150)),
            Style::default().fg(Color::Red),
        ));
    } else if let Some(at) = shared.discovered_at {
        line2.push(Span::styled(
            format!(
                " Last discovery: {} ({} sources, {} destinations)",
                fmt_dt(at),
                shared.sources.len(),
                shared.destinations_count
            ),
            Style::default().fg(DIM),
        ));
    } else if shared.configured {
        line2.push(Span::styled(
            " Not discovered yet — press 'r' on the dashboard to scan Dokploy.",
            Style::default().fg(Color::Yellow),
        ));
    } else {
        line2.push(Span::styled(
            " Open Settings (c) to set Dokploy URL, API key and local storage root.",
            Style::default().fg(Color::Yellow),
        ));
    }

    let title = Line::from(vec![
        Span::styled(
            " dokploy-backuper ",
            Style::default()
                .fg(Color::Black)
                .bg(ACCENT)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(" "),
        Span::styled(
            screen_title(app.screen),
            Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
        ),
    ]);
    let block = outer_block(title);
    let para = Paragraph::new(Text::from(vec![
        Line::from(line1),
        Line::from(line2),
    ]))
    .block(block);
    frame.render_widget(para, area);
}

// ---------------------------------------------------------------- footer

fn footer_text(app: &App) -> &'static str {
    if let Some(modal) = &app.modal {
        return match modal {
            Modal::Input(_) => " Enter save · Esc cancel · Backspace delete",
            Modal::Confirm(_) => " y / Enter confirm · n / Esc cancel",
        };
    }
    match app.screen {
        Screen::Dashboard => {
            " j/k select · Enter backups · s sync · A sync all · e override · r rediscover · c settings · l logs · q quit"
        }
        Screen::Detail => match app.detail_tab {
            DetailTab::Local => {
                " Tab switch tab · j/k select · s sync · p pin/unpin · d delete · e override · r rescan · Esc back"
            }
            DetailTab::Remote => {
                " Tab switch tab · j/k select · r refresh list · Enter/D download · s sync · Esc back"
            }
        },
        Screen::Override => " j/k select · Enter edit / toggle / reset · Esc back",
        Screen::Settings => " j/k select · Enter edit / toggle · r rediscover · Esc back",
        Screen::Logs => " j/k scroll · PgUp/PgDn · g top · G bottom · Esc back",
    }
}

fn draw_footer(app: &App, frame: &mut Frame, area: Rect) {
    let block = Block::default()
        .borders(Borders::TOP)
        .border_style(Style::default().fg(DIM));
    let para = Paragraph::new(Line::from(Span::styled(
        footer_text(app),
        Style::default().fg(DIM),
    )))
    .block(block);
    frame.render_widget(para, area);
}

// ---------------------------------------------------------------- dashboard

fn draw_dashboard(app: &mut App, frame: &mut Frame, area: Rect) {
    let (sources, configured, discovering, discovery_error, discovered_at) = {
        let s = app.shared.lock().unwrap();
        (
            s.sources.clone(),
            s.configured,
            s.discovery_in_progress,
            s.discovery_error.clone(),
            s.discovered_at,
        )
    };

    if sources.is_empty() {
        let mut lines: Vec<Line> = Vec::new();
        if !configured {
            lines.push(Line::from(Span::styled(
                "Dokploy is not configured yet.",
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            )));
            lines.push(Line::from(""));
            lines.push(Line::from("1. Press 'c' to open Settings."));
            lines.push(Line::from(
                "2. Set Dokploy URL, API key and the local storage root.",
            ));
            lines.push(Line::from(
                "3. Return here and press 'r' to discover backup sources.",
            ));
        } else if discovering {
            lines.push(Line::from(Span::styled(
                "Discovering backup sources in Dokploy...",
                Style::default().fg(Color::Yellow),
            )));
        } else if let Some(err) = &discovery_error {
            lines.push(Line::from(Span::styled(
                "Discovery failed:",
                Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
            )));
            lines.push(Line::from(err.clone()));
            lines.push(Line::from(""));
            lines.push(Line::from(
                "Check URL / API key in Settings (c), then press 'r' to retry.",
            ));
        } else if discovered_at.is_some() {
            lines.push(Line::from(Span::styled(
                "No backup-producing services were found in Dokploy.",
                Style::default().fg(Color::Yellow),
            )));
            lines.push(Line::from(""));
            lines.push(Line::from(
                "Make sure your databases / compose services have backups configured with an S3 destination.",
            ));
        } else {
            lines.push(Line::from(Span::styled(
                "No backup sources discovered yet.",
                Style::default().fg(Color::Yellow),
            )));
            lines.push(Line::from(""));
            lines.push(Line::from(
                "Press 'r' to scan Dokploy for database, compose and volume backups.",
            ));
        }
        let block = outer_block(Line::from(" Backup sources "));
        let para = Paragraph::new(Text::from(lines))
            .block(block)
            .wrap(Wrap { trim: true });
        frame.render_widget(para, area);
        return;
    }

    let header = Row::new(vec![
        "",
        "KIND",
        "SOURCE",
        "ON",
        "SCHEDULE",
        "LOCAL",
        "SIZE",
        "LAST SYNC",
        "NEXT DUE",
        "STATUS",
    ])
    .style(
        Style::default()
            .fg(ACCENT)
            .add_modifier(Modifier::BOLD),
    );

    let rows: Vec<Row> = sources.iter().map(dashboard_row).collect();
    let widths = [
        Constraint::Length(1),
        Constraint::Length(4),
        Constraint::Min(26),
        Constraint::Length(3),
        Constraint::Length(13),
        Constraint::Length(5),
        Constraint::Length(9),
        Constraint::Length(16),
        Constraint::Length(16),
        Constraint::Min(16),
    ];
    let mut state = TableState::default();
    state.select(Some(app.dash_sel.min(sources.len() - 1)));

    let table = Table::new(rows, widths)
        .header(header)
        .block(outer_block(Line::from(format!(
            " Backup sources ({}) — j/k select, Enter open ",
            sources.len()
        ))))
        .row_highlight_style(highlight_style())
        .highlight_symbol("> ")
        .column_spacing(1);
    frame.render_stateful_widget(table, area, &mut state);
}

fn dashboard_row(s: &SourceView) -> Row<'static> {
    let (glyph, glyph_style) = if s.syncing {
        ("*", Style::default().fg(Color::Yellow))
    } else if s.error.is_some() {
        ("!", Style::default().fg(Color::Red))
    } else if !s.enabled {
        ("-", Style::default().fg(DIM))
    } else {
        ("o", Style::default().fg(Color::Green))
    };

    let kind_color = match s.def.kind {
        SourceKind::Database => Color::Blue,
        SourceKind::Volume => Color::Magenta,
    };
    let label = format!(
        "{}{}",
        s.def.label,
        if s.has_override { " *" } else { "" }
    );
    let on_cell = Cell::from(if s.enabled { "yes" } else { "no" }).style(if s.enabled {
        Style::default().fg(Color::Green)
    } else {
        Style::default().fg(DIM)
    });
    let schedule = if s.schedule.trim().is_empty() {
        "—".to_string()
    } else {
        s.schedule.clone()
    };

    let status_cell = if s.syncing {
        if let Some(p) = &s.progress {
            Cell::from(format!(
                "{} {}/{} {}%",
                truncate(&p.file, 20),
                p.files_done,
                p.files_total,
                p.percent()
            ))
            .style(Style::default().fg(Color::Yellow))
        } else {
            Cell::from("syncing...").style(Style::default().fg(Color::Yellow))
        }
    } else if let Some(err) = &s.error {
        Cell::from(format!("error: {}", truncate(err, 60)))
            .style(Style::default().fg(Color::Red))
    } else if let Some(res) = &s.last_result {
        Cell::from(res.clone()).style(Style::default().fg(DIM))
    } else if !s.enabled {
        Cell::from("disabled").style(Style::default().fg(DIM))
    } else {
        Cell::from("")
    };

    Row::new(vec![
        Cell::from(glyph).style(glyph_style),
        Cell::from(s.def.kind.tag()).style(Style::default().fg(kind_color)),
        Cell::from(label),
        on_cell,
        Cell::from(schedule),
        Cell::from(format!("{}", s.local_files.len())),
        Cell::from(format_size(s.local_bytes())),
        Cell::from(fmt_dt_opt(s.last_sync)),
        Cell::from(fmt_dt_opt(s.next_due)),
        status_cell,
    ])
}

// ---------------------------------------------------------------- detail

fn draw_detail(app: &mut App, frame: &mut Frame, area: Rect) {
    let Some(src) = app.detail_source() else {
        let para = Paragraph::new(Line::from(Span::styled(
            "This source is no longer available. Press Esc to go back.",
            Style::default().fg(Color::Yellow),
        )))
        .centered();
        frame.render_widget(para, area);
        return;
    };

    let chunks = Layout::vertical([
        Constraint::Length(6),
        Constraint::Length(3),
        Constraint::Min(3),
    ])
    .split(area);

    // --- info block
    let dest = &src.def.dest;
    let line1 = Line::from(vec![
        Span::styled(
            format!(" {} ", src.def.kind.tag()),
            Style::default()
                .fg(Color::Black)
                .bg(ACCENT)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(" "),
        Span::styled(
            src.def.label.clone(),
            Style::default().add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("  [{}]{}", src.def.service_type, if src.has_override { " *override" } else { "" }),
            Style::default().fg(DIM),
        ),
        Span::raw("   "),
        if src.enabled {
            Span::styled("enabled", Style::default().fg(Color::Green))
        } else {
            Span::styled("disabled", Style::default().fg(Color::Red))
        },
        Span::styled("   schedule: ", Style::default().fg(DIM)),
        Span::raw(src.schedule.clone()),
    ]);
    let line2 = Line::from(vec![
        Span::styled(" S3: ", Style::default().fg(DIM)),
        Span::raw(format!("s3://{}/{}", dest.bucket, src.def.folder)),
        Span::styled("   destination: ", Style::default().fg(DIM)),
        Span::raw(format!("{} ({})", dest.name, dest.provider)),
    ]);
    let line3 = Line::from(vec![
        Span::styled(" Local: ", Style::default().fg(DIM)),
        Span::raw(src.local_dir.display().to_string()),
        Span::styled("   last sync: ", Style::default().fg(DIM)),
        Span::raw(fmt_dt_opt(src.last_sync)),
    ]);
    let r = &src.retention;
    let mut line4 = vec![
        Span::styled(" Retention: ", Style::default().fg(DIM)),
        Span::raw(format!(
            "latest {} · daily {} · weekly {} · monthly {} · min {}",
            r.keep_latest, r.keep_daily, r.keep_weekly, r.keep_monthly, r.min_keep
        )),
    ];
    if src.syncing {
        line4.push(Span::styled(
            "   SYNCING...",
            Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD),
        ));
    } else if let Some(err) = &src.error {
        line4.push(Span::styled(
            format!("   error: {}", truncate(err, 80)),
            Style::default().fg(Color::Red),
        ));
    } else if let Some(res) = &src.last_result {
        line4.push(Span::styled(
            format!("   {}", truncate(res, 80)),
            Style::default().fg(DIM),
        ));
    }

    let info = Paragraph::new(Text::from(vec![
        line1,
        line2,
        line3,
        Line::from(line4),
    ]))
    .block(outer_block(Line::from(" Source ")));
    frame.render_widget(info, chunks[0]);

    // --- tabs
    let browser = app.remote_browser().filter(|b| b.key == src.def.key);
    let remote_count = browser
        .as_ref()
        .map(|b| b.files.len())
        .unwrap_or(src.remote_files.len());
    let tab_idx = match app.detail_tab {
        DetailTab::Local => 0,
        DetailTab::Remote => 1,
    };
    let tabs = Tabs::new(vec![
        format!(" Local ({}) ", src.local_files.len()),
        format!(" Remote ({}) ", remote_count),
    ])
    .select(tab_idx)
    .highlight_style(highlight_style())
    .block(outer_block(Line::from("")));
    frame.render_widget(tabs, chunks[1]);

    match app.detail_tab {
        DetailTab::Local => draw_local_tab(app, &src, frame, chunks[2]),
        DetailTab::Remote => draw_remote_tab(app, &src, browser.as_ref(), frame, chunks[2]),
    }
}

fn draw_local_tab(app: &mut App, src: &SourceView, frame: &mut Frame, area: Rect) {
    if src.local_files.is_empty() {
        let msg = if src.syncing {
            "Syncing... backups will appear here when the download finishes."
        } else {
            "No local backups yet. Press 's' to sync this source now."
        };
        let para = Paragraph::new(Line::from(Span::styled(
            msg,
            Style::default().fg(DIM),
        )))
        .block(outer_block(Line::from(format!(
            " Local backups — {} ",
            src.def.label
        ))))
        .centered();
        frame.render_widget(para, area);
        return;
    }

    let header = Row::new(vec!["PIN", "FILE", "SIZE", "DATE"]).style(
        Style::default()
            .fg(ACCENT)
            .add_modifier(Modifier::BOLD),
    );
    let rows: Vec<Row> = src
        .local_files
        .iter()
        .map(|f| {
            let pin = if f.pinned {
                Cell::from("PIN").style(
                    Style::default()
                        .fg(Color::Yellow)
                        .add_modifier(Modifier::BOLD),
                )
            } else {
                Cell::from("")
            };
            Row::new(vec![
                pin,
                Cell::from(f.name.clone()),
                Cell::from(format_size(f.size)),
                Cell::from(fmt_dt(f.ts)),
            ])
        })
        .collect();
    let widths = [
        Constraint::Length(4),
        Constraint::Min(36),
        Constraint::Length(10),
        Constraint::Length(17),
    ];
    let mut state = TableState::default();
    state.select(Some(app.local_sel.min(src.local_files.len() - 1)));
    let table = Table::new(rows, widths)
        .header(header)
        .block(outer_block(Line::from(format!(
            " Local backups — {} ({}, {}) ",
            src.def.label,
            src.local_files.len(),
            format_size(src.local_bytes())
        ))))
        .row_highlight_style(highlight_style())
        .highlight_symbol("> ")
        .column_spacing(1);
    frame.render_stateful_widget(table, area, &mut state);
}

fn draw_remote_tab(
    app: &mut App,
    src: &SourceView,
    browser: Option<&RemoteBrowserState>,
    frame: &mut Frame,
    area: Rect,
) {
    let title = match browser {
        Some(b) if b.loading => " Remote files — loading... ".to_string(),
        Some(b) => match b.fetched_at {
            Some(t) => format!(" Remote files — fetched {} ", fmt_dt(t)),
            None => " Remote files ".to_string(),
        },
        None => " Remote files (cached — press r to refresh from S3) ".to_string(),
    };
    let block = outer_block(Line::from(title));

    if let Some(b) = browser {
        if let Some(err) = &b.error {
            let para = Paragraph::new(Text::from(vec![
                Line::from(Span::styled(
                    "Failed to list remote backups:",
                    Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
                )),
                Line::from(err.clone()),
            ]))
            .block(block)
            .wrap(Wrap { trim: true });
            frame.render_widget(para, area);
            return;
        }
        if b.loading && b.files.is_empty() {
            let para = Paragraph::new(Line::from(Span::styled(
                "Listing files in the S3 bucket...",
                Style::default().fg(Color::Yellow),
            )))
            .block(block)
            .centered();
            frame.render_widget(para, area);
            return;
        }
    }

    let files: &[RemoteFileInfo] = browser
        .map(|b| b.files.as_slice())
        .unwrap_or(src.remote_files.as_slice());

    if files.is_empty() {
        let para = Paragraph::new(Line::from(Span::styled(
            "No remote backup files found. Press 'r' to refresh.",
            Style::default().fg(DIM),
        )))
        .block(block)
        .centered();
        frame.render_widget(para, area);
        return;
    }

    let header = Row::new(vec!["FILE", "SIZE", "DATE", "MODIFIED"]).style(
        Style::default()
            .fg(ACCENT)
            .add_modifier(Modifier::BOLD),
    );
    let rows: Vec<Row> = files
        .iter()
        .map(|f| {
            let size = if f.size > 0 {
                format_size(f.size)
            } else {
                "—".to_string()
            };
            Row::new(vec![
                Cell::from(f.name.clone()),
                Cell::from(size),
                Cell::from(fmt_dt(f.ts)),
                Cell::from(fmt_dt_opt(f.modified)),
            ])
        })
        .collect();
    let widths = [
        Constraint::Min(36),
        Constraint::Length(10),
        Constraint::Length(17),
        Constraint::Length(17),
    ];
    let mut state = TableState::default();
    state.select(Some(app.remote_sel.min(files.len() - 1)));
    let table = Table::new(rows, widths)
        .header(header)
        .block(block)
        .row_highlight_style(highlight_style())
        .highlight_symbol("> ")
        .column_spacing(1);
    frame.render_stateful_widget(table, area, &mut state);
}

// ---------------------------------------------------------------- override

fn draw_override(app: &mut App, frame: &mut Frame, area: Rect) {
    let Some(src) = app.detail_source() else {
        frame.render_widget(
            Paragraph::new("This source is no longer available. Press Esc.")
                .centered(),
            area,
        );
        return;
    };
    let chunks = Layout::vertical([Constraint::Length(4), Constraint::Min(5)]).split(area);

    let ov = app.config.effective_override(&src.def.key);
    let defaults = app.config.defaults.retention.clone();
    let info = Paragraph::new(Text::from(vec![
        Line::from(vec![
            Span::styled(" Source: ", Style::default().fg(DIM)),
            Span::raw(src.def.label.clone()),
            Span::styled("   key: ", Style::default().fg(DIM)),
            Span::raw(src.def.key.clone()),
        ]),
        Line::from(Span::styled(
            " * = overridden for this source. Enter edits an item; empty value clears the override.",
            Style::default().fg(DIM),
        )),
    ]))
    .block(outer_block(Line::from(format!(
        " Overrides — {} ",
        src.def.label
    ))))
    .wrap(Wrap { trim: true });
    frame.render_widget(info, chunks[0]);

    let keep = &src.retention;
    let rows_data: Vec<(String, String, bool, String)> = OverrideField::ALL
        .iter()
        .map(|field| {
            let f = *field;
            let (val, overridden, note) = match f {
                OverrideField::Enabled => (
                    if src.enabled { "enabled" } else { "disabled" }.to_string(),
                    ov.enabled.is_some(),
                    format!(
                        "Dokploy: {}",
                        if src.def.default_enabled { "enabled" } else { "disabled" }
                    ),
                ),
                OverrideField::Schedule => (
                    if src.schedule.trim().is_empty() {
                        "—".to_string()
                    } else {
                        src.schedule.clone()
                    },
                    ov.schedule.is_some(),
                    format!("default: {}", app.config.defaults.schedule.cron),
                ),
                OverrideField::KeepLatest => (
                    keep.keep_latest.to_string(),
                    ov.retention.keep_latest.is_some(),
                    format!("default: {}", defaults.keep_latest),
                ),
                OverrideField::KeepDaily => (
                    keep.keep_daily.to_string(),
                    ov.retention.keep_daily.is_some(),
                    format!("default: {}", defaults.keep_daily),
                ),
                OverrideField::KeepWeekly => (
                    keep.keep_weekly.to_string(),
                    ov.retention.keep_weekly.is_some(),
                    format!("default: {}", defaults.keep_weekly),
                ),
                OverrideField::KeepMonthly => (
                    keep.keep_monthly.to_string(),
                    ov.retention.keep_monthly.is_some(),
                    format!("default: {}", defaults.keep_monthly),
                ),
                OverrideField::MinKeep => (
                    keep.min_keep.to_string(),
                    ov.retention.min_keep.is_some(),
                    format!("default: {}", defaults.min_keep),
                ),
                OverrideField::Reset => (
                    "clear all overrides".to_string(),
                    false,
                    if app.config.apps.contains_key(&src.def.key) {
                        "Enter removes all overrides for this source".to_string()
                    } else {
                        "no overrides set".to_string()
                    },
                ),
            };
            (f.label().to_string(), val, overridden, note)
        })
        .collect();

    let header = Row::new(vec!["SETTING", "VALUE", "STATE", "DEFAULT / INFO"]).style(
        Style::default()
            .fg(ACCENT)
            .add_modifier(Modifier::BOLD),
    );
    let rows: Vec<Row> = rows_data
        .into_iter()
        .map(|(label, val, overridden, note)| {
            Row::new(vec![
                Cell::from(label),
                Cell::from(val).style(Style::default().add_modifier(Modifier::BOLD)),
                Cell::from(if overridden { "override" } else { "default" }).style(if overridden {
                    Style::default()
                        .fg(Color::Yellow)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(DIM)
                }),
                Cell::from(note).style(Style::default().fg(DIM)),
            ])
        })
        .collect();
    let widths = [
        Constraint::Length(22),
        Constraint::Min(16),
        Constraint::Length(9),
        Constraint::Min(20),
    ];
    let mut state = TableState::default();
    state.select(Some(app.override_sel.min(OverrideField::ALL.len() - 1)));
    let table = Table::new(rows, widths)
        .header(header)
        .block(outer_block(Line::from(
            " Schedule & retention override ",
        )))
        .row_highlight_style(highlight_style())
        .highlight_symbol("> ")
        .column_spacing(1);
    frame.render_stateful_widget(table, chunks[1], &mut state);
}

// ---------------------------------------------------------------- settings

fn setting_value(app: &App, field: SettingField) -> String {
    let r = &app.config.defaults.retention;
    match field {
        SettingField::BaseUrl => {
            if app.config.server.base_url.trim().is_empty() {
                "(not set)".to_string()
            } else {
                app.config.server.base_url.clone()
            }
        }
        SettingField::ApiKey => {
            if app.config.server.api_key.trim().is_empty() {
                "(not set)".to_string()
            } else {
                "********".to_string()
            }
        }
        SettingField::InsecureTls => if app.config.server.insecure_tls { "yes" } else { "no" }.to_string(),
        SettingField::StorageRoot => {
            if app.config.storage.root.trim().is_empty() {
                "(not set)".to_string()
            } else {
                app.config.storage.root.clone()
            }
        }
        SettingField::DefaultSchedule => app.config.defaults.schedule.cron.clone(),
        SettingField::KeepLatest => r.keep_latest.to_string(),
        SettingField::KeepDaily => r.keep_daily.to_string(),
        SettingField::KeepWeekly => r.keep_weekly.to_string(),
        SettingField::KeepMonthly => r.keep_monthly.to_string(),
        SettingField::MinKeep => r.min_keep.to_string(),
        SettingField::TickSeconds => app.config.scheduler.tick_seconds.to_string(),
        SettingField::RediscoverMinutes => app.config.scheduler.rediscover_minutes.to_string(),
    }
}

fn setting_hint(field: SettingField) -> &'static str {
    match field {
        SettingField::BaseUrl => "https://dokploy.example.com",
        SettingField::ApiKey => "x-api-key from Dokploy",
        SettingField::InsecureTls => "skip TLS verification",
        SettingField::StorageRoot => "directory for local backups",
        SettingField::DefaultSchedule => "cron, e.g. 0 3 * * *",
        SettingField::KeepLatest => "always keep N newest",
        SettingField::KeepDaily => "one per day, N days",
        SettingField::KeepWeekly => "one per ISO week, N weeks",
        SettingField::KeepMonthly => "one per month, N months",
        SettingField::MinKeep => "safety floor (>= 1 kept)",
        SettingField::TickSeconds => "scheduler poll interval",
        SettingField::RediscoverMinutes => "re-scan Dokploy every N min",
    }
}

fn draw_settings(app: &mut App, frame: &mut Frame, area: Rect) {
    let header = Row::new(vec!["SETTING", "VALUE", "INFO"]).style(
        Style::default()
            .fg(ACCENT)
            .add_modifier(Modifier::BOLD),
    );
    let eo = app.config.env_overrides;
    let rows: Vec<Row> = SettingField::ALL
        .iter()
        .map(|field| {
            let f = *field;
            let value = setting_value(app, f);
            let is_set = !value.starts_with("(not set)");
            let from_env = match f {
                SettingField::BaseUrl => eo.base_url,
                SettingField::ApiKey => eo.api_key,
                SettingField::InsecureTls => eo.insecure_tls,
                SettingField::StorageRoot => eo.storage_root,
                _ => false,
            };
            let info = if from_env {
                Cell::from(format!("{} (env override)", setting_hint(f)))
                    .style(Style::default().fg(Color::Yellow))
            } else {
                Cell::from(setting_hint(f)).style(Style::default().fg(DIM))
            };
            Row::new(vec![
                Cell::from(f.label()),
                Cell::from(value).style(if is_set {
                    Style::default().add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(Color::Yellow)
                }),
                info,
            ])
        })
        .collect();
    let widths = [
        Constraint::Length(30),
        Constraint::Min(24),
        Constraint::Min(24),
    ];
    let mut state = TableState::default();
    state.select(Some(app.settings_sel.min(SettingField::ALL.len() - 1)));
    let table = Table::new(rows, widths)
        .header(header)
        .block(outer_block(Line::from(format!(
            " Settings — {} ",
            app.config_path.display()
        ))))
        .row_highlight_style(highlight_style())
        .highlight_symbol("> ")
        .column_spacing(1);
    frame.render_stateful_widget(table, area, &mut state);
}

// ---------------------------------------------------------------- logs

fn draw_logs(app: &mut App, frame: &mut Frame, area: Rect) {
    let logs = app.shared.lock().unwrap().logs.clone();
    let block = outer_block(Line::from(format!(" Logs ({}) ", logs.len())));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if logs.is_empty() {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                "No log entries yet.",
                Style::default().fg(DIM),
            )))
            .centered(),
            inner,
        );
        return;
    }

    let height = inner.height as usize;
    let total = logs.len();
    let scroll = app.log_scroll.min(total.saturating_sub(1));
    let end = total.saturating_sub(scroll);
    let start = end.saturating_sub(height);
    let lines: Vec<Line> = logs[start..end]
        .iter()
        .map(|e| {
            let color = match e.level {
                LogLevel::Info => Color::Gray,
                LogLevel::Success => Color::Green,
                LogLevel::Warn => Color::Yellow,
                LogLevel::Error => Color::Red,
            };
            Line::from(vec![
                Span::styled(
                    e.at.with_timezone(&Local)
                        .format("%m-%d %H:%M:%S ")
                        .to_string(),
                    Style::default().fg(DIM),
                ),
                Span::styled(
                    format!("{:<4} ", e.level.tag()),
                    Style::default().fg(color).add_modifier(Modifier::BOLD),
                ),
                Span::raw(e.msg.clone()),
            ])
        })
        .collect();
    frame.render_widget(Paragraph::new(Text::from(lines)), inner);
}

// ---------------------------------------------------------------- modal

fn centered_rect(width: u16, height: u16, area: Rect) -> Rect {
    let w = width.min(area.width);
    let h = height.min(area.height);
    let x = area.x + (area.width - w) / 2;
    let y = area.y + (area.height - h) / 2;
    Rect {
        x,
        y,
        width: w,
        height: h,
    }
}

fn draw_modal(app: &App, frame: &mut Frame, area: Rect) {
    let Some(modal) = &app.modal else {
        return;
    };
    match modal {
        Modal::Input(m) => {
            let w = area.width.saturating_sub(8).clamp(36, 78);
            let h = area.height.saturating_sub(2).min(10);
            let rect = centered_rect(w, h, area);
            frame.render_widget(Clear, rect);
            let block = Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(Color::Yellow))
                .title(Span::styled(
                    format!(" {} ", m.title),
                    Style::default()
                        .fg(Color::Yellow)
                        .add_modifier(Modifier::BOLD),
                ));
            let shown = if m.action.is_secret() {
                "*".repeat(m.value.chars().count())
            } else {
                m.value.clone()
            };
            let lines = vec![
                Line::from(Span::styled(m.hint.clone(), Style::default().fg(DIM))),
                Line::from(""),
                Line::from(vec![
                    Span::styled("> ", Style::default().fg(ACCENT)),
                    Span::raw(shown),
                    Span::styled("█", Style::default().fg(ACCENT)),
                ]),
                Line::from(""),
                Line::from(Span::styled(
                    "Enter save · Esc cancel",
                    Style::default().fg(DIM),
                )),
            ];
            let para = Paragraph::new(Text::from(lines))
                .block(block)
                .wrap(Wrap { trim: false });
            frame.render_widget(para, rect);
        }
        Modal::Confirm(c) => {
            let w = area.width.saturating_sub(8).clamp(36, 74);
            let h = area.height.saturating_sub(2).min(9);
            let rect = centered_rect(w, h, area);
            frame.render_widget(Clear, rect);
            let block = Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(Color::Red))
                .title(Span::styled(
                    format!(" {} ", c.title),
                    Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
                ));
            let lines = vec![
                Line::from(""),
                Line::from(c.message.clone()),
                Line::from(""),
                Line::from(Span::styled(
                    "[y] confirm    [n / Esc] cancel",
                    Style::default().fg(DIM),
                )),
            ];
            let para = Paragraph::new(Text::from(lines))
                .block(block)
                .alignment(Alignment::Left)
                .wrap(Wrap { trim: false });
            frame.render_widget(para, rect);
        }
    }
}
