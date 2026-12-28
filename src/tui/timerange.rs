// src/tui/timerange.rs
// The time range shared by the timeline dashboards: a preset ("last 24 hours") that moves
// with the clock, or a fixed window picked by date and time of day.

use anyhow::{Result, bail, ensure};
use chrono::{DateTime, Duration as Span, Local, NaiveDate, NaiveDateTime, NaiveTime, TimeZone};
use crossterm::event::KeyCode;
use ratatui::{
    Frame,
    style::{Color, Modifier, Style},
    text::{Line, Span as Text},
    widgets::{Block, Clear, Paragraph, Wrap},
};

use super::common::centered;
use crate::api::assurance::TimeWindow;

const HOUR_MS: u64 = 3_600_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Range {
    /// The last N hours, ending now.
    Last(u32),
    /// A fixed window, epoch milliseconds.
    Between { start: u64, end: u64 },
}

impl Range {
    pub fn window(self) -> TimeWindow {
        match self {
            Self::Last(hours) => TimeWindow::last_hours(hours),
            Self::Between { start, end } => TimeWindow {
                start_time: start,
                end_time: end,
            },
        }
    }

    /// Whether the window moves with the clock, so refreshing can show new data.
    pub fn is_live(self) -> bool {
        matches!(self, Self::Last(_))
    }

    pub fn hours(self) -> f64 {
        let w = self.window();
        w.end_time.saturating_sub(w.start_time) as f64 / HOUR_MS as f64
    }

    /// Short label: `3h`, `7d`, or the dates of a fixed window.
    pub fn label(self) -> String {
        match self {
            Self::Last(h) if h % 24 == 0 => format!("{}d", h / 24),
            Self::Last(h) => format!("{h}h"),
            Self::Between { start, end } => {
                let (start, end) = (local(start), local(end));
                if start.date_naive() == end.date_naive() {
                    format!("{}–{}", start.format("%b %-d %H:%M"), end.format("%H:%M"))
                } else {
                    format!(
                        "{} – {}",
                        start.format("%b %-d %H:%M"),
                        end.format("%b %-d %H:%M")
                    )
                }
            }
        }
    }

    /// Longer label for headings: `last 24 hours` or the window's dates.
    pub fn describe(self) -> String {
        match self {
            Self::Last(h) if h % 24 == 0 && h > 24 => format!("last {} days", h / 24),
            Self::Last(h) => format!("last {h} hours"),
            Self::Between { .. } => self.label(),
        }
    }
}

fn local(ms: u64) -> DateTime<Local> {
    Local
        .timestamp_millis_opt(ms as i64)
        .single()
        .unwrap_or_else(Local::now)
}

fn at(date: NaiveDate, time: NaiveTime) -> Result<DateTime<Local>> {
    match Local.from_local_datetime(&NaiveDateTime::new(date, time)) {
        chrono::LocalResult::Single(t) => Ok(t),
        chrono::LocalResult::Ambiguous(t, _) => Ok(t),
        chrono::LocalResult::None => bail!("{date} {time} does not exist in local time"),
    }
}

/// Parse a time typed in the picker. A bare date means the start of that day, or for the
/// end of a range (`end`), the end of that day.
fn parse_time(text: &str, now: DateTime<Local>, end: bool) -> Result<DateTime<Local>> {
    let text = text.trim().to_ascii_lowercase();
    let day = |date: NaiveDate| {
        if end {
            at(date + Span::days(1), NaiveTime::MIN)
        } else {
            at(date, NaiveTime::MIN)
        }
    };
    let today = now.date_naive();
    if text.is_empty() || text == "now" {
        return Ok(now);
    }
    match text.as_str() {
        "today" => return day(today),
        "yesterday" => return day(today - Span::days(1)),
        _ => {}
    }
    if let Some(ago) = text.strip_prefix('-') {
        let (n, unit) = ago.split_at(ago.len().saturating_sub(1));
        let n: i64 = n
            .parse()
            .map_err(|_| anyhow::anyhow!("\"{text}\": use a number then m, h or d, e.g. -6h"))?;
        let span = match unit {
            "m" => Span::minutes(n),
            "h" => Span::hours(n),
            "d" => Span::days(n),
            _ => bail!("\"{text}\": use m, h or d, e.g. -6h"),
        };
        return Ok(now - span);
    }
    if let Ok(time) = NaiveTime::parse_from_str(&text, "%H:%M") {
        return at(today, time);
    }
    if let Ok(date) = NaiveDate::parse_from_str(&text, "%Y-%m-%d") {
        return day(date);
    }
    for format in ["%Y-%m-%d %H:%M", "%Y-%m-%dt%H:%M", "%Y-%m-%d %H:%M:%S"] {
        if let Ok(t) = NaiveDateTime::parse_from_str(&text, format) {
            return at(t.date(), t.time());
        }
    }
    bail!("\"{text}\" is not a time; try 2026-12-27 08:00, 2026-12-27, 08:00 or -6h")
}

/// Check and build a fixed window from the picker's From and To fields.
fn custom_range(from: &str, to: &str, max_hours: u32, now: DateTime<Local>) -> Result<Range> {
    let start = parse_time(from, now, false)?;
    let end = parse_time(to, now, true)?.min(now);
    ensure!(start < end, "From must be before To (and before now).");
    ensure!(
        end - start <= Span::hours(max_hours as i64),
        "The range can be at most {}.",
        Range::Last(max_hours)
            .describe()
            .trim_start_matches("last ")
    );
    Ok(Range::Between {
        start: start.timestamp_millis() as u64,
        end: end.timestamp_millis() as u64,
    })
}

pub enum PickerAction {
    /// Still choosing.
    Open,
    Cancel,
    Apply(Range),
}

/// Popup for choosing a preset or typing a custom From/To window.
pub struct RangePicker {
    presets: Vec<u32>,
    max_hours: u32,
    /// Presets first, then the From and To fields.
    focus: usize,
    from: String,
    to: String,
    error: Option<String>,
}

impl RangePicker {
    pub fn new(current: Range, presets: &[u32], max_hours: u32) -> Self {
        let (focus, from, to) = match current {
            Range::Last(h) => (
                presets.iter().position(|p| *p == h).unwrap_or(0),
                String::new(),
                String::new(),
            ),
            Range::Between { start, end } => {
                let fmt = |ms| local(ms).format("%Y-%m-%d %H:%M").to_string();
                (presets.len(), fmt(start), fmt(end))
            }
        };
        Self {
            presets: presets.to_vec(),
            max_hours,
            focus,
            from,
            to,
            error: None,
        }
    }

    /// The custom field being edited, if focus is on one.
    fn field(&mut self) -> Option<&mut String> {
        match self.focus.checked_sub(self.presets.len()) {
            None => None,
            Some(0) => Some(&mut self.from),
            Some(_) => Some(&mut self.to),
        }
    }

    pub fn handle_key(&mut self, code: KeyCode) -> PickerAction {
        let last = self.presets.len() + 1;
        self.error = None;
        match code {
            KeyCode::Esc => return PickerAction::Cancel,
            KeyCode::Up | KeyCode::BackTab => self.focus = self.focus.saturating_sub(1),
            KeyCode::Down | KeyCode::Tab => self.focus = (self.focus + 1).min(last),
            KeyCode::Enter => {
                if let Some(h) = self.presets.get(self.focus) {
                    return PickerAction::Apply(Range::Last(*h));
                }
                match custom_range(&self.from, &self.to, self.max_hours, Local::now()) {
                    Ok(range) => return PickerAction::Apply(range),
                    Err(e) => self.error = Some(format!("{e:#}")),
                }
            }
            KeyCode::Backspace => {
                if let Some(f) = self.field() {
                    f.pop();
                }
            }
            KeyCode::Char(c) if !c.is_control() => match self.field() {
                Some(f) => f.push(c),
                // Typing on a preset jumps to the From field.
                None => {
                    self.focus = self.presets.len();
                    self.from = c.to_string();
                }
            },
            _ => {}
        }
        PickerAction::Open
    }

    pub fn render(&self, frame: &mut Frame) {
        let area = centered(frame.area(), 60, 50);
        let selected = Style::default()
            .fg(Color::Yellow)
            .add_modifier(Modifier::BOLD);
        let dim = Style::default().fg(Color::DarkGray);
        let mut lines = Vec::new();
        for (i, h) in self.presets.iter().enumerate() {
            let focused = i == self.focus;
            lines.push(Line::styled(
                format!(
                    "{} Last {}",
                    if focused { "▶" } else { " " },
                    Range::Last(*h).describe().trim_start_matches("last ")
                ),
                if focused { selected } else { Style::default() },
            ));
        }
        lines.push(Line::raw(""));
        lines.push(Line::styled(
            "  Custom range",
            Style::default().add_modifier(Modifier::BOLD),
        ));
        for (offset, (label, value)) in [("From", &self.from), ("To", &self.to)]
            .into_iter()
            .enumerate()
        {
            let focused = self.focus == self.presets.len() + offset;
            lines.push(Line::from(vec![
                Text::styled(
                    format!("{} {label:<5}", if focused { "▶" } else { " " }),
                    if focused { selected } else { Style::default() },
                ),
                Text::raw(format!("{value}{}", if focused { "▏" } else { "" })),
                Text::styled(
                    if value.is_empty() && !focused {
                        if offset == 0 {
                            "  e.g. 2026-12-27 08:00"
                        } else {
                            "  blank = now"
                        }
                    } else {
                        ""
                    },
                    dim,
                ),
            ]));
        }
        lines.push(Line::raw(""));
        lines.push(Line::styled(
            format!(
                "Times: YYYY-MM-DD HH:MM, YYYY-MM-DD (whole day), HH:MM (today), today, yesterday, -6h, -2d. Up to {}.",
                Range::Last(self.max_hours).describe().trim_start_matches("last ")
            ),
            dim,
        ));
        if let Some(e) = &self.error {
            lines.push(Line::styled(e.clone(), Style::default().fg(Color::Red)));
        }
        lines.push(Line::styled(
            "↑↓/Tab: choose · type to edit · Enter: apply · Esc: cancel",
            dim,
        ));
        frame.render_widget(Clear, area);
        frame.render_widget(
            Paragraph::new(lines)
                .wrap(Wrap { trim: false })
                .block(Block::bordered().title(" Time range ")),
            area,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> DateTime<Local> {
        at(
            NaiveDate::from_ymd_opt(2026, 12, 28).unwrap(),
            NaiveTime::from_hms_opt(12, 30, 0).unwrap(),
        )
        .unwrap()
    }

    fn hm(range: Range) -> (String, String) {
        let Range::Between { start, end } = range else {
            panic!("expected a fixed range")
        };
        let f = |ms| local(ms).format("%Y-%m-%d %H:%M").to_string();
        (f(start), f(end))
    }

    #[test]
    fn parses_dates_times_and_relative_offsets() {
        let range = custom_range("2026-12-27 08:00", "2026-12-27 17:15", 168, now()).unwrap();
        assert_eq!(
            hm(range),
            ("2026-12-27 08:00".into(), "2026-12-27 17:15".into())
        );
        // A bare date covers the whole day.
        let range = custom_range("2026-12-27", "2026-12-27", 168, now()).unwrap();
        assert_eq!(
            hm(range),
            ("2026-12-27 00:00".into(), "2026-12-28 00:00".into())
        );
        let range = custom_range("yesterday", "", 168, now()).unwrap();
        assert_eq!(
            hm(range),
            ("2026-12-27 00:00".into(), "2026-12-28 12:30".into())
        );
        let range = custom_range("-6h", "now", 168, now()).unwrap();
        assert_eq!(
            hm(range),
            ("2026-12-28 06:30".into(), "2026-12-28 12:30".into())
        );
        // A time alone is today; To is capped at now.
        let range = custom_range("08:00", "today", 168, now()).unwrap();
        assert_eq!(
            hm(range),
            ("2026-12-28 08:00".into(), "2026-12-28 12:30".into())
        );
    }

    #[test]
    fn rejects_backwards_too_long_or_unreadable_ranges() {
        for (from, to, expected) in [
            ("2026-12-27 17:00", "2026-12-27 08:00", "before To"),
            ("2026-12-01", "2026-12-20", "at most 7 days"),
            ("noon", "", "not a time"),
            ("-6x", "", "use m, h or d"),
        ] {
            let error = custom_range(from, to, 168, now()).unwrap_err().to_string();
            assert!(error.contains(expected), "{from} {to}: {error}");
        }
    }

    #[test]
    fn picker_applies_presets_or_a_typed_window() {
        let mut picker = RangePicker::new(Range::Last(24), &[3, 24, 168], 168);
        picker.handle_key(KeyCode::Down);
        assert!(matches!(
            picker.handle_key(KeyCode::Enter),
            PickerAction::Apply(Range::Last(168))
        ));
        // Typing on a preset starts the From field.
        for c in "-2h".chars() {
            picker.handle_key(KeyCode::Char(c));
        }
        assert!(matches!(
            picker.handle_key(KeyCode::Enter),
            PickerAction::Apply(Range::Between { .. })
        ));
        assert_eq!(Range::Last(168).label(), "7d");
        assert_eq!(Range::Last(3).describe(), "last 3 hours");
    }
}
