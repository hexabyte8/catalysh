// src/tui/common.rs
// Terminal setup shared by the dashboards, plus a small time-series chart.

use std::io::{self, IsTerminal, Stdout, stdout};

use anyhow::{Result, ensure};
use crossterm::{
    cursor::Show,
    event::KeyCode,
    execute,
    terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode},
};
use ratatui::{
    Frame, Terminal,
    backend::CrosstermBackend,
    layout::{Constraint, Direction, Layout, Rect},
    style::{Color, Style},
    symbols,
    text::Span,
    widgets::{Axis, Block, Chart, Dataset, GraphType, Paragraph, Wrap},
};

use crate::api::assurance::TimeWindow;
use crate::api::authentication::auth;

/// The newest valid token: a refresh may run long after the dashboard started.
pub fn latest_token(initial: &auth::Token) -> auth::Token {
    auth::cached_token().unwrap_or_else(|| initial.clone())
}

pub fn scroll_key(scroll: &mut u16, code: KeyCode) -> bool {
    *scroll = match code {
        KeyCode::Up | KeyCode::Char('k') => scroll.saturating_sub(1),
        KeyCode::Down | KeyCode::Char('j') => scroll.saturating_add(1),
        KeyCode::PageUp => scroll.saturating_sub(10),
        KeyCode::PageDown => scroll.saturating_add(10),
        KeyCode::Home => 0,
        _ => return false,
    };
    true
}

/// Puts the terminal into raw/alternate-screen mode and always restores it on
/// drop, including on early returns and errors.
pub struct TerminalSession {
    pub terminal: Terminal<CrosstermBackend<Stdout>>,
}

impl TerminalSession {
    pub fn start(name: &str) -> Result<Self> {
        ensure!(
            io::stdin().is_terminal() && io::stdout().is_terminal(),
            "The {name} dashboard requires an interactive terminal"
        );
        enable_raw_mode()?;
        auth::set_interactive(false);
        let setup = execute!(stdout(), EnterAlternateScreen)
            .and_then(|_| Terminal::new(CrosstermBackend::new(stdout())));
        match setup {
            Ok(terminal) => Ok(Self { terminal }),
            Err(e) => {
                restore();
                Err(e.into())
            }
        }
    }
}

fn restore() {
    auth::set_interactive(true);
    let _ = disable_raw_mode();
    let _ = execute!(stdout(), LeaveAlternateScreen, Show);
}

impl Drop for TerminalSession {
    fn drop(&mut self) {
        restore();
    }
}

pub struct Series {
    pub name: &'static str,
    pub color: Color,
    /// (epoch milliseconds, value)
    pub points: Vec<(f64, f64)>,
}

fn time_label(ms: f64, window: TimeWindow) -> String {
    let format = if window.hours() > 24.0 {
        "%m-%d %H:%M"
    } else {
        "%H:%M"
    };
    chrono::DateTime::from_timestamp_millis(ms as i64)
        .map(|t| t.with_timezone(&chrono::Local).format(format).to_string())
        .unwrap_or_default()
}

/// Render line series over `window`, or `message` when there is nothing to plot.
pub fn render_chart(
    frame: &mut Frame,
    area: Rect,
    title: &str,
    window: TimeWindow,
    series: &[Series],
    message: Option<&str>,
) {
    let block = Block::bordered().title(title.to_string());
    let has_data = series.iter().any(|s| !s.points.is_empty());
    if !has_data || message.is_some() {
        let text = message.unwrap_or("No data for this time range.");
        frame.render_widget(
            Paragraph::new(text.to_string())
                .wrap(Wrap { trim: true })
                .style(Style::default().fg(Color::DarkGray))
                .block(block),
            area,
        );
        return;
    }

    let values = series.iter().flat_map(|s| s.points.iter().map(|p| p.1));
    let (mut low, mut high) =
        values.fold((f64::MAX, f64::MIN), |(lo, hi), v| (lo.min(v), hi.max(v)));
    // Keep non-negative metrics (counts, scores) from dipping below zero on the axis.
    let floor = if low >= 0.0 { 0.0 } else { f64::MIN };
    if (high - low).abs() < f64::EPSILON {
        low -= 1.0;
        high += 1.0;
    }
    let pad = (high - low) * 0.1;
    let (low, high) = ((low - pad).max(floor), high + pad);

    let datasets = series
        .iter()
        .filter(|s| !s.points.is_empty())
        .map(|s| {
            Dataset::default()
                .name(s.name)
                .marker(symbols::Marker::Braille)
                .graph_type(GraphType::Line)
                .style(Style::default().fg(s.color))
                .data(&s.points)
        })
        .collect::<Vec<_>>();
    let (start, end) = (window.start_time as f64, window.end_time as f64);
    let chart = Chart::new(datasets)
        .block(block)
        .x_axis(
            Axis::default()
                .bounds([start, end])
                .style(Style::default().fg(Color::DarkGray))
                .labels([
                    Span::raw(time_label(start, window)),
                    Span::raw(time_label(end, window)),
                ]),
        )
        .y_axis(
            Axis::default()
                .bounds([low, high])
                .style(Style::default().fg(Color::DarkGray))
                .labels([
                    Span::raw(format!("{low:.0}")),
                    Span::raw(format!("{high:.0}")),
                ]),
        );
    frame.render_widget(chart, area);
}

/// A rectangle of the given percentage size centred in `area`, for popups.
pub fn centered(area: Rect, width_pct: u16, height_pct: u16) -> Rect {
    let vertical = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - height_pct) / 2),
            Constraint::Percentage(height_pct),
            Constraint::Min(0),
        ])
        .split(area);
    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - width_pct) / 2),
            Constraint::Percentage(width_pct),
            Constraint::Min(0),
        ])
        .split(vertical[1])[1]
}

const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

/// A request in flight: a spinner, how long it has run, and the task's latest status.
pub struct Waiting {
    pub started: std::time::Instant,
    pub task_id: Option<String>,
    pub progress: Option<String>,
}

impl Waiting {
    pub fn new() -> Self {
        Self {
            started: std::time::Instant::now(),
            task_id: None,
            progress: None,
        }
    }

    /// Record the latest status reported for the task.
    pub fn update(&mut self, task_id: String, progress: Option<String>) {
        self.task_id = Some(task_id);
        if progress.as_deref().is_some_and(|p| !p.trim().is_empty()) {
            self.progress = progress;
        }
    }

    pub fn lines(&self, what: &str) -> Vec<ratatui::text::Line<'static>> {
        use ratatui::{
            style::{Color, Style},
            text::{Line, Span},
        };
        let elapsed = self.started.elapsed();
        let frame = SPINNER[(elapsed.as_millis() / 100) as usize % SPINNER.len()];
        let dim = Style::default().fg(Color::DarkGray);
        let mut lines = vec![Line::from(vec![
            Span::styled(format!("{frame} "), Style::default().fg(Color::Cyan)),
            Span::raw(what.to_string()),
            Span::styled(format!("  {}s", elapsed.as_secs()), dim),
        ])];
        lines.push(Line::styled(
            match &self.task_id {
                Some(id) => format!("  Task {id}"),
                None => "  Waiting for Catalyst Center to accept the request…".into(),
            },
            dim,
        ));
        if let Some(progress) = &self.progress {
            lines.push(Line::styled(format!("  Progress: {progress}"), dim));
        }
        lines
    }
}
