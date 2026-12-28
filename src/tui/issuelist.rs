// src/tui/issuelist.rs
// Issue lists in the drill-down views: rows that fill in page by page while a large site
// loads, a short-lived cache so revisiting a site is instant, and the set of open views
// so loads for closed views stop instead of using up the controller's rate limit.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ratatui::{
    Frame,
    layout::{Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    text::Line,
    widgets::{Cell, Paragraph, Row, Table, TableState},
};

use super::drilldown::{Loaded, Reply, highlight, priority_color, short_site};
use super::issuedetail::IssueSort;
use crate::api::assurance::{TimeWindow, format_opt_ms, issues::AssuranceIssue};
use crate::helpers::utils::current_timestamp;

/// How long a loaded issue list is reused before it is fetched again.
pub const CACHE_TTL: Duration = Duration::from_secs(5 * 60);

/// Ids of the views currently on screen; a load stops once its view is gone.
#[derive(Clone, Default)]
pub struct LiveViews(Arc<Mutex<HashSet<u64>>>);

impl LiveViews {
    pub fn set(&self, ids: impl IntoIterator<Item = u64>) {
        let mut live = self.0.lock().unwrap_or_else(|e| e.into_inner());
        live.clear();
        live.extend(ids);
    }

    pub fn contains(&self, id: u64) -> bool {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&id)
    }
}

/// Recently loaded issue lists, keyed by scope and time range.
#[derive(Clone, Default)]
pub struct IssueCache(Arc<Mutex<HashMap<String, CachedList>>>);

/// When a list was loaded, and its issues.
type CachedList = (Instant, Vec<AssuranceIssue>);

impl IssueCache {
    pub fn get(&self, key: &str) -> Option<CachedList> {
        let cache = self.0.lock().unwrap_or_else(|e| e.into_inner());
        cache
            .get(key)
            .filter(|(at, _)| at.elapsed() < CACHE_TTL)
            .cloned()
    }

    pub fn put(&self, key: String, issues: Vec<AssuranceIssue>) {
        let mut cache = self.0.lock().unwrap_or_else(|e| e.into_inner());
        cache.retain(|_, (at, _)| at.elapsed() < CACHE_TTL);
        cache.insert(key, (Instant::now(), issues));
    }

    /// Cache key for a list scope (`site:<id>`, `device:<id>`, `all`) over `window`.
    /// Windows ending now are keyed by length, so "last 24 hours" is reused as time
    /// passes; fixed windows are keyed by their start and end.
    pub fn key(scope: &str, window: TimeWindow) -> String {
        let minute = 60_000;
        if current_timestamp().abs_diff(window.end_time) <= 2 * minute {
            let hours =
                (window.end_time.saturating_sub(window.start_time) + 30 * minute) / (60 * minute);
            format!("{scope}|last {hours}h")
        } else {
            format!(
                "{scope}|{}-{}",
                window.start_time / minute,
                window.end_time / minute
            )
        }
    }
}

/// Everything a background request needs besides the API client.
#[derive(Clone)]
pub struct Fetcher {
    pub live: LiveViews,
    pub cache: IssueCache,
    /// Delivers partial results (pages of issues) while a request is still running.
    pub notify: Arc<dyn Fn(u64, Reply) + Send + Sync>,
}

/// One issue list: its rows, selection, and how far loading has got.
#[derive(Default)]
pub struct IssueSlot {
    data: Option<Loaded<Vec<AssuranceIssue>>>,
    pub rows: TableState,
    /// While pages are still arriving: the total Catalyst Center reported, if any.
    loading: Option<Option<usize>>,
    /// Loading stopped early; the rows shown are what arrived before the error.
    error: Option<String>,
    /// When the shown list was loaded, if it came from the cache.
    cached_at: Option<Instant>,
}

impl IssueSlot {
    /// Clear the list and wait for new data.
    pub fn start(&mut self) {
        *self = Self {
            loading: Some(None),
            ..Self::default()
        };
    }

    /// The list cannot be loaded at all (for example the view has no id).
    pub fn fail(&mut self, error: impl Into<String>) {
        *self = Self {
            data: Some(Err(error.into())),
            ..Self::default()
        };
    }

    pub fn items(&self) -> &[AssuranceIssue] {
        match &self.data {
            Some(Ok(items)) => items,
            _ => &[],
        }
    }

    pub fn len(&self) -> usize {
        self.items().len()
    }

    pub fn selected(&self) -> Option<&AssuranceIssue> {
        self.items().get(self.rows.selected()?)
    }

    /// Sort the rows, keeping the same issue selected.
    pub fn sort(&mut self, sort: IssueSort) {
        let Some(Ok(list)) = &mut self.data else {
            return;
        };
        let current = self
            .rows
            .selected()
            .and_then(|i| list.get(i))
            .and_then(|i| i.issue_id.clone());
        sort.apply(list);
        let index = current
            .and_then(|id| list.iter().position(|i| i.issue_id.as_deref() == Some(&id)))
            .unwrap_or(0);
        self.rows.select((!list.is_empty()).then_some(index));
    }

    /// Add a page that arrived while loading continues.
    pub fn page(&mut self, sort: IssueSort, issues: Vec<AssuranceIssue>, total: Option<usize>) {
        match &mut self.data {
            Some(Ok(list)) => list.extend(issues),
            _ => self.data = Some(Ok(issues)),
        }
        self.loading = Some(total);
        self.sort(sort);
    }

    /// Loading ended. On error, any rows that already arrived stay visible.
    pub fn finish(
        &mut self,
        sort: IssueSort,
        result: Loaded<Vec<AssuranceIssue>>,
        cached_at: Option<Instant>,
    ) {
        self.loading = None;
        self.cached_at = cached_at;
        match result {
            Ok(list) => {
                self.error = None;
                self.data = Some(Ok(list));
            }
            Err(e) if self.len() > 0 => self.error = Some(e),
            Err(e) => self.data = Some(Err(e)),
        }
        self.sort(sort);
    }

    /// Tab or heading text, e.g. `Issues (150 of 2,000…)`.
    pub fn label(&self, name: &str) -> String {
        let n = self.len();
        let count = match (&self.data, self.loading, &self.error) {
            (_, Some(Some(total)), _) => format!("{n} of {total}…"),
            (_, Some(None), _) if n > 0 => format!("{n}…"),
            (_, Some(None), _) | (None, _, _) => "…".into(),
            (Some(Err(_)), _, _) => "!".into(),
            (_, _, Some(_)) => format!("{n}, incomplete"),
            _ => n.to_string(),
        };
        format!(" {name} ({count}) ")
    }

    /// One-line explanation shown above the rows, if there is anything to say.
    fn notice(&self) -> Option<Line<'static>> {
        let dim = Style::default().fg(Color::DarkGray);
        if let Some(total) = self.loading {
            let mut text = match (total, self.len()) {
                (Some(total), n) => format!("Loading issues: {n} of {total}"),
                (None, 0) => "Loading issues…".to_string(),
                (None, n) => format!("Loading issues: {n} so far"),
            };
            if let Some(wait) = crate::api::assurance::issues::ISSUE_API.blocked_for() {
                text.push_str(&format!(
                    " · Catalyst Center rate limit reached, resuming in {}s",
                    wait.as_secs() + 1
                ));
            }
            return Some(Line::styled(text, dim));
        }
        if let Some(e) = &self.error {
            return Some(Line::styled(
                format!("Stopped after {} issues: {e} · r: reload", self.len()),
                Style::default().fg(Color::Red),
            ));
        }
        self.cached_at.map(|at| {
            Line::styled(
                format!("Loaded {} min ago · r: reload", at.elapsed().as_secs() / 60),
                dim,
            )
        })
    }

    /// Draw the list, or why it is empty, below an optional `scope` line.
    pub fn render(&mut self, frame: &mut Frame, area: Rect, scope: Option<&str>, empty: &str) {
        let mut header: Vec<Line> = scope
            .map(|s| Line::styled(s.to_string(), Style::default().fg(Color::DarkGray)))
            .into_iter()
            .collect();
        header.extend(self.notice());
        let status = match &self.data {
            Some(Err(e)) => Some(Line::styled(
                format!("Could not load: {e}"),
                Style::default().fg(Color::Red),
            )),
            Some(Ok(items)) if items.is_empty() && self.loading.is_none() => Some(Line::styled(
                empty.to_string(),
                Style::default().fg(Color::DarkGray),
            )),
            None if self.loading.is_none() => Some(Line::styled(
                "Loading…",
                Style::default().fg(Color::DarkGray),
            )),
            _ => None,
        };
        if status.is_some() || self.len() == 0 {
            header.extend(status);
            frame.render_widget(Paragraph::new(header), area);
            return;
        }
        let parts = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(header.len() as u16), Constraint::Min(1)])
            .split(area);
        frame.render_widget(Paragraph::new(header), parts[0]);
        let items = match &self.data {
            Some(Ok(items)) => items.as_slice(),
            _ => &[],
        };
        render_table(frame, parts[1], items, &mut self.rows);
    }
}

fn render_table(frame: &mut Frame, area: Rect, issues: &[AssuranceIssue], state: &mut TableState) {
    let rows = issues.iter().map(|i| {
        let pri = i.priority.as_deref();
        Row::new(vec![
            Cell::from(pri.unwrap_or("—").to_string())
                .style(Style::default().fg(priority_color(pri))),
            Cell::from(i.title().to_string()),
            Cell::from(i.category.clone().unwrap_or_default()),
            Cell::from(short_site(i.site_hierarchy.as_deref(), 2)),
            Cell::from(format_opt_ms(i.most_recent_occurred_time)),
        ])
    });
    let table = Table::new(
        rows,
        [
            Constraint::Length(4),
            Constraint::Min(30),
            Constraint::Length(14),
            Constraint::Length(24),
            Constraint::Length(19),
        ],
    )
    .header(
        Row::new(["Pri", "Issue", "Category", "Site", "Last seen"])
            .style(Style::default().add_modifier(Modifier::BOLD)),
    )
    .row_highlight_style(highlight())
    .highlight_symbol("▶ ");
    frame.render_stateful_widget(table, area, state);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn issue(id: &str, priority: &str) -> AssuranceIssue {
        serde_json::from_value(serde_json::json!({"issueId": id, "priority": priority})).unwrap()
    }

    #[test]
    fn fills_in_page_by_page_and_keeps_partial_rows_on_error() {
        let mut slot = IssueSlot::default();
        slot.start();
        assert_eq!(slot.label("Issues"), " Issues (…) ");
        slot.page(IssueSort::Priority, vec![issue("a", "P3")], Some(3));
        slot.rows.select(Some(0));
        slot.page(IssueSort::Priority, vec![issue("b", "P1")], Some(3));
        assert_eq!(slot.label("Issues"), " Issues (2 of 3…) ");
        // Sorting new pages in keeps the selected issue selected.
        assert_eq!(slot.selected().unwrap().issue_id.as_deref(), Some("a"));
        assert_eq!(slot.items()[0].issue_id.as_deref(), Some("b"));

        slot.finish(IssueSort::Priority, Err("429".into()), None);
        assert_eq!(slot.len(), 2);
        assert_eq!(slot.label("Issues"), " Issues (2, incomplete) ");

        slot.start();
        slot.finish(IssueSort::Priority, Err("down".into()), None);
        assert_eq!(slot.label("Issues"), " Issues (!) ");
    }

    #[test]
    fn caches_relative_windows_by_length() {
        let now = current_timestamp();
        let day = TimeWindow {
            start_time: now - 24 * 3_600_000,
            end_time: now,
        };
        let later = TimeWindow {
            start_time: day.start_time + 60_000,
            end_time: now + 60_000,
        };
        assert_eq!(IssueCache::key("site:1", day), "site:1|last 24h");
        assert_eq!(
            IssueCache::key("site:1", day),
            IssueCache::key("site:1", later)
        );
        let fixed = TimeWindow {
            start_time: 0,
            end_time: 3_600_000,
        };
        assert_eq!(IssueCache::key("all", fixed), "all|0-60");

        let cache = IssueCache::default();
        cache.put("k".into(), vec![issue("a", "P1")]);
        assert_eq!(cache.get("k").unwrap().1.len(), 1);
        assert!(cache.get("other").is_none());
    }
}
