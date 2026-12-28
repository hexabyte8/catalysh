// src/tui/health.rs
// Health dashboard: client health, the full site hierarchy (areas, buildings and floors)
// with per-site health loaded on demand, and device/issue trend charts.
//
// Everything loads in the background so the dashboard stays responsive; each result is
// tagged with a refresh generation so late answers from an older refresh are ignored.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

use anyhow::{Context, Result};
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::{
    Frame,
    layout::{Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Cell, Gauge, Paragraph, Row, Table, TableState, Tabs},
};
use reqwest::Client;
use serde::Deserialize;
use tokio::runtime::Runtime;

use super::common::{Series, TerminalSession, latest_token, render_chart};
use super::drilldown::{DrillDown, Outcome, Reply, Request};
use super::search::Search;
use super::sitetree::SiteTree;
use super::sitetree::VisibleRow;
use super::timerange::{PickerAction, Range, RangePicker};
use crate::api::assurance::{
    MAX_WINDOW_HOURS, TimeWindow, TrendPoint, format_bytes, null_default, trends, value_as_f64,
};
use crate::api::authentication::auth::Token;
use crate::api::sites::hierarchy::{self, SUMMARY_PAGE, SiteHealthSummary, SiteNode};
use crate::app::config::Config;
use crate::helpers::{command_utils::CommandContext, http};

/// Tab cycles these; `w` opens a picker for other ranges.
const PRESETS: [u32; 4] = [3, 24, 168, 720];
const MAX_HOURS: u32 = 720;

type Loaded<T> = std::result::Result<T, String>;

enum Msg {
    Clients(u64, Loaded<ClientHealthResp>),
    Sites(u64, Loaded<Vec<SiteNode>>),
    DeviceTrend(u64, Loaded<Vec<TrendPoint>>),
    IssueTrend(u64, Loaded<Vec<TrendPoint>>),
    Health(u64, Vec<String>, Loaded<Vec<SiteHealthSummary>>),
    /// Data for a drill-down view, tagged with that view's id rather than a generation.
    Drill(u64, Reply),
}

/// Runs API calls on the Tokio runtime and reports results back to the UI thread.
struct Loader {
    runtime: Runtime,
    tx: Sender<Msg>,
    client: Client,
    config: Config,
    token: Token,
}

impl Loader {
    fn spawn<F>(&self, task: impl FnOnce(Client, Config, Token) -> F)
    where
        F: Future<Output = Msg> + Send + 'static,
    {
        let tx = self.tx.clone();
        let future = task(
            self.client.clone(),
            self.config.clone(),
            latest_token(&self.token),
        );
        self.runtime.spawn(async move {
            let _ = tx.send(future.await);
        });
    }
}

fn describe(err: anyhow::Error) -> String {
    format!("{err:#}")
}

pub struct ClientBand {
    pub count: i64,
    pub health_pct: Option<f64>,
    /// Client counts per health category (GOOD, FAIR, POOR, IDLE, NODATA, NEW).
    pub breakdown: Vec<(String, i64)>,
}

#[derive(Deserialize)]
struct ClientHealthResp {
    #[serde(default, deserialize_with = "null_default")]
    response: Vec<ClientHealthSite>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ClientHealthSite {
    #[serde(default, deserialize_with = "null_default")]
    score_detail: Vec<ScoreDetail>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ScoreDetail {
    score_category: Option<ScoreCategory>,
    score_value: Option<serde_json::Value>,
    client_count: Option<serde_json::Value>,
    #[serde(default, deserialize_with = "null_default")]
    score_list: Vec<ScoreDetail>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ScoreCategory {
    value: Option<String>,
}

/// A number from the API; negative values are Catalyst Center's "no data" marker.
fn num(value: &Option<serde_json::Value>) -> Option<f64> {
    value.as_ref().and_then(value_as_f64).filter(|v| *v >= 0.0)
}

fn client_band(detail: ScoreDetail) -> ClientBand {
    ClientBand {
        count: num(&detail.client_count).unwrap_or(0.0) as i64,
        health_pct: num(&detail.score_value),
        breakdown: detail
            .score_list
            .into_iter()
            .filter_map(|s| Some((s.score_category?.value?, num(&s.client_count)? as i64)))
            .collect(),
    }
}

pub struct HealthApp {
    pub range: Range,
    picker: Option<RangePicker>,
    /// `/` filter on the site tree.
    search: Search,
    generation: u64,
    /// Overview requests (clients, sites, two trends) still running.
    pending: usize,
    pub client_total: Option<ClientBand>,
    pub client_wired: Option<ClientBand>,
    pub client_wireless: Option<ClientBand>,
    pub clients_error: Option<String>,
    pub sites: SiteTree,
    pub sites_loaded: bool,
    pub sites_error: Option<String>,
    /// Keys of expanded sites; kept across refreshes.
    pub expanded: HashSet<String>,
    /// Key of the selected site; kept across refreshes.
    pub selected: Option<String>,
    pub site_table_state: TableState,
    /// First table row on screen and how many rows fit, from the last render.
    viewport: (usize, usize),
    /// Site, device and issue views opened with Enter.
    drill: DrillDown,
    /// Latest health per site id. Kept during a refresh so the table does not blank out.
    health: HashMap<String, SiteHealthSummary>,
    /// Site ids already requested in the current generation.
    health_requested: HashSet<String>,
    health_pending: usize,
    pub health_error: Option<String>,
    pub window: TimeWindow,
    /// Issue-count window for site health and drill-downs (the whole selected range).
    issues_window: TimeWindow,
    pub device_trend: Loaded<Vec<TrendPoint>>,
    pub issue_trend: Loaded<Vec<TrendPoint>>,
}

impl HealthApp {
    fn new() -> Self {
        Self {
            range: Range::Last(3),
            picker: None,
            search: Search::default(),
            generation: 0,
            pending: 0,
            client_total: None,
            client_wired: None,
            client_wireless: None,
            clients_error: None,
            sites: SiteTree::default(),
            sites_loaded: false,
            sites_error: None,
            expanded: HashSet::new(),
            selected: None,
            site_table_state: TableState::default(),
            viewport: (0, 0),
            drill: DrillDown::default(),
            health: HashMap::new(),
            health_requested: HashSet::new(),
            health_pending: 0,
            health_error: None,
            window: TimeWindow::last_hours(1),
            issues_window: TimeWindow::last_hours(1),
            device_trend: Ok(Vec::new()),
            issue_trend: Ok(Vec::new()),
        }
    }

    fn loading(&self) -> bool {
        self.pending > 0 || self.health_pending > 0
    }

    fn set_range(&mut self, range: Range, loader: &Loader) {
        self.range = range;
        self.refresh(loader);
        // Open drill-down views reload for the new window.
        if self.drill.is_open() {
            let requests = self.drill.reload();
            self.spawn_drill(loader, requests);
        }
    }

    fn refresh(&mut self, loader: &Loader) {
        self.generation += 1;
        let generation = self.generation;
        self.pending = 4;
        self.health_requested.clear();
        self.health_pending = 0;
        self.health_error = None;

        // Assurance trend APIs reject ranges over 7 days, so the 30d view charts the last 7 days.
        let full = self.range.window();
        self.drill.range_label = self.range.describe();
        self.issues_window = full;
        self.window = TimeWindow {
            start_time: full.start_time.max(
                full.end_time
                    .saturating_sub(MAX_WINDOW_HOURS as u64 * 3_600_000),
            ),
            end_time: full.end_time,
        };
        let window = self.window;

        loader.spawn(move |client, config, token| async move {
            let url = format!("{}/dna/intent/api/v1/client-health", config.dnac_url);
            Msg::Clients(
                generation,
                http::get_authenticated(&client, &config, &token, &url)
                    .await
                    .map_err(describe),
            )
        });
        loader.spawn(move |client, config, token| async move {
            Msg::Sites(
                generation,
                hierarchy::get_site_nodes(&client, &config, &token)
                    .await
                    .map_err(describe),
            )
        });
        loader.spawn(move |client, config, token| async move {
            Msg::DeviceTrend(
                generation,
                trends::device_health_trend(&client, &config, &token, window)
                    .await
                    .map_err(describe),
            )
        });
        loader.spawn(move |client, config, token| async move {
            Msg::IssueTrend(
                generation,
                trends::issue_priority_trend(&client, &config, &token, window)
                    .await
                    .map_err(describe),
            )
        });
    }

    fn apply(&mut self, msg: Msg) {
        if let Msg::Drill(panel, reply) = msg {
            self.drill.apply(panel, reply);
            return;
        }
        let generation = match &msg {
            Msg::Clients(g, _)
            | Msg::Sites(g, _)
            | Msg::DeviceTrend(g, _)
            | Msg::IssueTrend(g, _)
            | Msg::Health(g, _, _) => *g,
            Msg::Drill(..) => return,
        };
        if generation != self.generation {
            return;
        }
        match msg {
            Msg::Clients(_, result) => {
                self.pending -= 1;
                match result {
                    Ok(response) => {
                        self.clients_error = None;
                        self.set_client_bands(response);
                    }
                    Err(e) => self.clients_error = Some(e),
                }
            }
            Msg::Sites(_, result) => {
                self.pending -= 1;
                match result {
                    Ok(sites) => {
                        self.sites_error = None;
                        self.set_sites(sites);
                    }
                    Err(e) => self.sites_error = Some(e),
                }
            }
            Msg::DeviceTrend(_, result) => {
                self.pending -= 1;
                self.device_trend = result;
            }
            Msg::IssueTrend(_, result) => {
                self.pending -= 1;
                self.issue_trend = result;
            }
            Msg::Health(_, ids, result) => {
                self.health_pending -= 1;
                match result {
                    Ok(summaries) => {
                        for id in ids {
                            self.health.remove(&id);
                        }
                        for summary in summaries {
                            if let Some(id) = summary.id.clone() {
                                self.health.insert(id, summary);
                            }
                        }
                    }
                    Err(e) => self.health_error = Some(e),
                }
            }
            Msg::Drill(..) => {}
        }
    }

    /// Open the drill-down view for the selected site.
    fn open_selected_site(&mut self, loader: &Loader) {
        let Some(index) = self.selected_index() else {
            return;
        };
        let site = &self.sites.sites[index];
        let requests = self.drill.open_site(
            self.sites.key(index),
            site.id.clone(),
            site.display_name().to_string(),
        );
        self.spawn_drill(loader, requests);
    }

    fn spawn_drill(&self, loader: &Loader, requests: Vec<Request>) {
        // Issues use the dashboard range so the list matches the site's issue counts.
        let window = if self.range.is_live() {
            self.range.window()
        } else {
            self.issues_window
        };
        let tx = loader.tx.clone();
        let fetcher = self.drill.fetcher(move |panel, reply| {
            let _ = tx.send(Msg::Drill(panel, reply));
        });
        for request in requests {
            let fetcher = fetcher.clone();
            loader.spawn(move |client, config, token| async move {
                let (panel, reply) = request
                    .fetch(&client, &config, &token, window, &fetcher)
                    .await;
                Msg::Drill(panel, reply)
            });
        }
    }

    fn set_client_bands(&mut self, response: ClientHealthResp) {
        self.client_total = None;
        self.client_wired = None;
        self.client_wireless = None;
        let details = response
            .response
            .into_iter()
            .next()
            .map(|site| site.score_detail)
            .unwrap_or_default();
        for detail in details {
            let category = detail
                .score_category
                .as_ref()
                .and_then(|c| c.value.as_deref())
                .unwrap_or_default()
                .to_uppercase();
            let band = client_band(detail);
            match category.as_str() {
                "ALL" | "TOTAL" => self.client_total = Some(band),
                "WIRED" => self.client_wired = Some(band),
                "WIRELESS" => self.client_wireless = Some(band),
                _ => {}
            }
        }
    }

    fn set_sites(&mut self, sites: Vec<SiteNode>) {
        let first_load = !self.sites_loaded;
        self.sites = SiteTree::new(sites);
        self.sites_loaded = true;
        // Open a single top-level site (normally Global) so its areas show straight away.
        if first_load && let [root] = self.sites.roots() {
            self.expanded.insert(self.sites.key(*root));
        }
        if self.selected_index().is_none() {
            self.selected = self.sites.roots().first().map(|&r| self.sites.key(r));
        }
        // Keep the selection visible if a refresh moved it under a collapsed parent.
        let mut current = self.selected_index();
        while let Some(parent) = current.and_then(|i| self.sites.parent_of(i)) {
            self.expanded.insert(self.sites.key(parent));
            current = Some(parent);
        }
    }

    /// Fetch health for sites on (or just beyond) the screen that have not been
    /// requested in this refresh, so a large area does not trigger hundreds of calls.
    fn request_visible_health(&mut self, loader: &Loader) {
        const MARGIN: usize = 20;
        let rows = self.rows();
        let (offset, height) = self.viewport;
        let start = offset.saturating_sub(MARGIN).min(rows.len());
        let end = (offset + height.max(1) + MARGIN).min(rows.len());
        let wanted: Vec<String> = rows[start..end]
            .iter()
            .filter_map(|row| self.sites.sites[row.index].id.clone())
            .filter(|id| !self.health_requested.contains(id))
            .collect();
        for chunk in wanted.chunks(SUMMARY_PAGE) {
            let ids = chunk.to_vec();
            self.health_requested.extend(ids.iter().cloned());
            self.health_pending += 1;
            let (generation, window) = (self.generation, self.issues_window);
            loader.spawn(move |client, config, token| async move {
                let result = hierarchy::get_site_summaries(&client, &config, &token, &ids, window)
                    .await
                    .map_err(describe);
                Msg::Health(generation, ids, result)
            });
        }
    }

    fn selected_index(&self) -> Option<usize> {
        self.selected
            .as_deref()
            .and_then(|key| self.sites.index_of(key))
    }

    fn move_selection(&mut self, delta: isize) {
        let rows = self.rows();
        if rows.is_empty() {
            self.selected = None;
            return;
        }
        let pos = self
            .selected_index()
            .and_then(|i| rows.iter().position(|r| r.index == i))
            .unwrap_or(0);
        let next = (pos as isize)
            .saturating_add(delta)
            .clamp(0, rows.len() as isize - 1) as usize;
        self.selected = Some(self.sites.key(rows[next].index));
    }

    /// Site rows on screen: the expanded tree, or every match while searching.
    fn rows(&self) -> Vec<VisibleRow> {
        if self.search.active() {
            self.sites.matching(&self.search)
        } else {
            self.sites.visible(&self.expanded)
        }
    }

    /// Search keys; returns true if the key was used.
    fn search_key(&mut self, code: KeyCode) -> bool {
        if self.search.editing {
            if self.search.edit(code) {
                self.move_selection(0);
            }
            return true;
        }
        match code {
            KeyCode::Char('/') => self.search.start(),
            KeyCode::Esc if self.search.active() => {
                self.search.clear();
                // Keep the site found by the search on screen.
                let mut current = self.selected_index().and_then(|i| self.sites.parent_of(i));
                while let Some(i) = current {
                    if !self.expanded.insert(self.sites.key(i)) {
                        break;
                    }
                    current = self.sites.parent_of(i);
                }
            }
            _ => return false,
        }
        true
    }

    fn toggle_selected(&mut self) {
        if let Some(i) = self.selected_index()
            && self.sites.has_children(i)
        {
            let key = self.sites.key(i);
            if !self.expanded.remove(&key) {
                self.expanded.insert(key);
            }
        }
    }

    fn expand_selected(&mut self) {
        if let Some(i) = self.selected_index()
            && self.sites.has_children(i)
        {
            self.expanded.insert(self.sites.key(i));
        }
    }

    /// Collapse the selected site, or move to its parent if it is already collapsed.
    fn collapse_selected(&mut self) {
        let Some(i) = self.selected_index() else {
            return;
        };
        if self.sites.has_children(i) && self.expanded.remove(&self.sites.key(i)) {
            return;
        }
        if let Some(parent) = self.sites.parent_of(i) {
            self.selected = Some(self.sites.key(parent));
        }
    }

    /// Health for a site: `Ok(Some)` loaded, `Ok(None)` loading, `Err(())` no data.
    fn site_health(&self, index: usize) -> std::result::Result<Option<&SiteHealthSummary>, ()> {
        let Some(id) = self.sites.sites[index].id.as_deref() else {
            return Err(());
        };
        match self.health.get(id) {
            Some(summary) => Ok(Some(summary)),
            None if self.health_requested.contains(id) && self.health_pending > 0 => Ok(None),
            None => Err(()),
        }
    }
}

fn run_app(
    session: &mut TerminalSession,
    app: &mut HealthApp,
    loader: &Loader,
    rx: &Receiver<Msg>,
) -> Result<()> {
    app.refresh(loader);
    loop {
        while let Ok(msg) = rx.try_recv() {
            app.apply(msg);
        }
        session.terminal.draw(|frame| ui(frame, app))?;
        // Scrolling or expanding may have brought sites without health onto the screen.
        app.request_visible_health(loader);

        if event::poll(Duration::from_millis(100))?
            && let Event::Key(key) = event::read()?
            && key.kind == KeyEventKind::Press
        {
            if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
                return Ok(());
            }
            if let Some(picker) = &mut app.picker {
                match picker.handle_key(key.code) {
                    PickerAction::Open => {}
                    PickerAction::Cancel => app.picker = None,
                    PickerAction::Apply(range) => {
                        app.picker = None;
                        app.set_range(range, loader);
                    }
                }
                continue;
            }
            if !app.drill.is_open() && app.search_key(key.code) {
                continue;
            }
            match key.code {
                KeyCode::Char('q') if !app.drill.captures_text() => return Ok(()),
                KeyCode::Char('w') if !app.drill.captures_text() => {
                    app.picker = Some(RangePicker::new(app.range, &PRESETS, MAX_HOURS));
                }
                _ if app.drill.is_open() => {
                    if let Outcome::Handled(requests) = app.drill.handle_key(key.code) {
                        app.spawn_drill(loader, requests);
                    }
                }
                KeyCode::Enter => app.open_selected_site(loader),
                KeyCode::Char(' ') => app.toggle_selected(),
                KeyCode::Right | KeyCode::Char('l') => app.expand_selected(),
                KeyCode::Left | KeyCode::Char('h') => app.collapse_selected(),
                KeyCode::Up | KeyCode::Char('k') => app.move_selection(-1),
                KeyCode::Down | KeyCode::Char('j') => app.move_selection(1),
                KeyCode::PageUp => app.move_selection(-10),
                KeyCode::PageDown => app.move_selection(10),
                KeyCode::Home => app.move_selection(isize::MIN),
                KeyCode::End => app.move_selection(isize::MAX),
                KeyCode::Char('r') => app.refresh(loader),
                KeyCode::Tab => {
                    let next = match app.range {
                        Range::Last(h) => PRESETS
                            .iter()
                            .position(|p| *p == h)
                            .map_or(0, |i| (i + 1) % PRESETS.len()),
                        Range::Between { .. } => 0,
                    };
                    app.set_range(Range::Last(PRESETS[next]), loader);
                }
                _ => {}
            }
        }
    }
}

const KEYS: &str = "Tab/w: time range | /: search | ↑↓: select | Space: expand/collapse | ←→: collapse/expand | Enter: site issues & devices | r: refresh | q: quit";

fn ui(frame: &mut Frame, app: &mut HealthApp) {
    let areas = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(3),
            Constraint::Min(10),
            Constraint::Length(1),
        ])
        .split(frame.area());

    let title = Paragraph::new("Catalysh — Health Dashboard").style(
        Style::default()
            .fg(Color::Cyan)
            .add_modifier(Modifier::BOLD),
    );
    frame.render_widget(title, areas[0]);

    let mut labels: Vec<String> = PRESETS.iter().map(|h| Range::Last(*h).label()).collect();
    let selected = match app.range {
        Range::Last(h) if PRESETS.contains(&h) => PRESETS.iter().position(|p| *p == h),
        other => {
            labels.push(other.label());
            Some(labels.len() - 1)
        }
    };
    let tabs = Tabs::new(
        labels
            .into_iter()
            .map(|label| Line::from(Span::raw(format!(" {label} "))))
            .collect::<Vec<_>>(),
    )
    .block(
        Block::default()
            .borders(Borders::ALL)
            .title("Range (trend charts and site issue counts) | w: pick dates"),
    )
    .select(selected)
    .highlight_style(
        Style::default()
            .fg(Color::Yellow)
            .add_modifier(Modifier::BOLD),
    );
    frame.render_widget(tabs, areas[1]);

    let body = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(8), Constraint::Length(12)])
        .split(areas[2]);
    let main = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(34), Constraint::Percentage(66)])
        .split(body[0]);

    render_client_health(frame, main[0], app);
    render_site_health(frame, main[1], app);
    render_trends(frame, body[1], app);

    let status = if app.loading() {
        Line::from(format!("Loading… | {KEYS}"))
    } else if let Some(error) = &app.health_error {
        Line::from(vec![
            Span::styled(
                format!("Site health error: {error}"),
                Style::default().fg(Color::Red),
            ),
            Span::raw(format!(" | {KEYS}")),
        ])
    } else {
        Line::from(KEYS)
    };
    let shown = if app.search.active() {
        app.rows().len()
    } else {
        app.sites.sites.len()
    };
    match app.search.line(shown, app.sites.sites.len()) {
        Some(line) => frame.render_widget(Paragraph::new(line), areas[3]),
        None => frame.render_widget(
            Paragraph::new(status).style(Style::default().fg(Color::DarkGray)),
            areas[3],
        ),
    }

    if app.drill.is_open() {
        let health = app
            .drill
            .site()
            .and_then(|site| app.sites.index_of(&site.site_key))
            .map(|index| site_detail_lines(app, index))
            .unwrap_or_default();
        app.drill.render(frame, health);
    }
    if let Some(picker) = &app.picker {
        picker.render(frame);
    }
}

fn render_trends(frame: &mut Frame, area: Rect, app: &HealthApp) {
    let halves = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
        .split(area);

    let device_series = |points: &[TrendPoint]| {
        [
            ("good", "goodDeviceCount", Color::Green),
            ("fair", "fairDeviceCount", Color::Yellow),
            ("poor", "poorDeviceCount", Color::Red),
        ]
        .map(|(name, attribute, color)| Series {
            name,
            color,
            points: points
                .iter()
                .filter_map(|p| p.attribute_f64(attribute).map(|v| (p.timestamp as f64, v)))
                .collect(),
        })
    };
    let issue_series = |points: &[TrendPoint]| {
        [
            ("P1", Color::Red),
            ("P2", Color::LightRed),
            ("P3", Color::Yellow),
            ("P4", Color::Blue),
        ]
        .map(|(name, color)| Series {
            name,
            color,
            points: points
                .iter()
                .map(|p| (p.timestamp as f64, trends::issues_with_priority(p, name)))
                .collect(),
        })
    };

    let limited = app.range.hours() > MAX_WINDOW_HOURS as f64;
    let title = |name: &str| {
        if limited {
            format!("{name} (last 7d, API limit)")
        } else {
            name.to_string()
        }
    };
    let (device_title, issue_title) = (title("Devices by health"), title("Issues by priority"));
    match &app.device_trend {
        Ok(points) => render_chart(
            frame,
            halves[0],
            &device_title,
            app.window,
            &device_series(points),
            None,
        ),
        Err(e) => render_chart(
            frame,
            halves[0],
            &device_title,
            app.window,
            &[],
            Some(&format!("Unavailable: {e}")),
        ),
    }
    match &app.issue_trend {
        Ok(points) => render_chart(
            frame,
            halves[1],
            &issue_title,
            app.window,
            &issue_series(points),
            None,
        ),
        Err(e) => render_chart(
            frame,
            halves[1],
            &issue_title,
            app.window,
            &[],
            Some(&format!("Unavailable: {e}")),
        ),
    }
}

fn health_color(pct: f64) -> Color {
    match pct {
        p if p >= 80.0 => Color::Green,
        p if p >= 50.0 => Color::Yellow,
        _ => Color::Red,
    }
}

fn pct_span(pct: Option<f64>) -> Span<'static> {
    match pct {
        Some(p) => Span::styled(format!("{p:.0}%"), Style::default().fg(health_color(p))),
        None => Span::styled("—", Style::default().fg(Color::DarkGray)),
    }
}

fn dim(text: &str) -> Span<'static> {
    Span::styled(text.to_string(), Style::default().fg(Color::DarkGray))
}

fn render_client_health(frame: &mut Frame, area: Rect, app: &HealthApp) {
    let block = Block::default()
        .title("Client health · latest")
        .borders(Borders::ALL);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if let Some(error) = &app.clients_error {
        frame.render_widget(
            Paragraph::new(format!("Unavailable: {error}"))
                .style(Style::default().fg(Color::Red))
                .wrap(ratatui::widgets::Wrap { trim: true }),
            inner,
        );
        return;
    }

    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(4),
            Constraint::Length(4),
            Constraint::Length(4),
            Constraint::Min(0),
        ])
        .split(inner);

    render_client_band(frame, rows[0], "All clients", app.client_total.as_ref());
    render_client_band(frame, rows[1], "Wired", app.client_wired.as_ref());
    render_client_band(frame, rows[2], "Wireless", app.client_wireless.as_ref());
    frame.render_widget(
        Paragraph::new("Health = share of clients with a good health score.")
            .style(Style::default().fg(Color::DarkGray)),
        rows[3],
    );
}

fn category_color(category: &str) -> Color {
    match category {
        "GOOD" => Color::Green,
        "FAIR" => Color::Yellow,
        "POOR" => Color::Red,
        _ => Color::DarkGray,
    }
}

fn render_client_band(frame: &mut Frame, area: Rect, label: &str, band: Option<&ClientBand>) {
    let lines = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(0),
        ])
        .split(area);

    let count = band.map_or("no data".to_string(), |b| format!("{} clients", b.count));
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(
                format!("{label:<12}"),
                Style::default().add_modifier(Modifier::BOLD),
            ),
            Span::raw(count),
        ])),
        lines[0],
    );

    match band.and_then(|b| b.health_pct) {
        Some(pct) => frame.render_widget(
            Gauge::default()
                .gauge_style(Style::default().fg(health_color(pct)).bg(Color::Black))
                .ratio((pct / 100.0).clamp(0.0, 1.0))
                .label(format!("{pct:.0}% healthy")),
            lines[1],
        ),
        None => frame.render_widget(
            Paragraph::new("no health score").style(Style::default().fg(Color::DarkGray)),
            lines[1],
        ),
    }

    let mut spans = Vec::new();
    for (category, count) in band.map(|b| b.breakdown.as_slice()).unwrap_or_default() {
        if *count == 0 {
            continue;
        }
        let category = category.to_uppercase();
        spans.push(Span::styled(
            "● ",
            Style::default().fg(category_color(&category)),
        ));
        let name = match category.as_str() {
            "NODATA" => "no data".to_string(),
            other => other.to_lowercase(),
        };
        spans.push(Span::raw(format!("{name} {count}   ")));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), lines[2]);
}

/// Active issues for a site; falls back to summing priorities when the total is null.
fn issue_total(summary: &SiteHealthSummary) -> f64 {
    let count = |v: Option<f64>| v.unwrap_or(0.0);
    summary.issue_count.unwrap_or(
        count(summary.p1_issue_count)
            + count(summary.p2_issue_count)
            + count(summary.p3_issue_count)
            + count(summary.p4_issue_count),
    )
}

fn issues_span(summary: &SiteHealthSummary) -> Span<'static> {
    let count = |v: Option<f64>| v.unwrap_or(0.0);
    let total = issue_total(summary);
    let color = if count(summary.p1_issue_count) > 0.0 {
        Color::Red
    } else if count(summary.p2_issue_count) > 0.0 {
        Color::Yellow
    } else if total > 0.0 {
        Color::White
    } else {
        Color::DarkGray
    };
    let mut text = format!("{total:.0}");
    if count(summary.p1_issue_count) > 0.0 {
        text.push_str(&format!(" ({:.0} P1)", count(summary.p1_issue_count)));
    }
    Span::styled(text, Style::default().fg(color))
}

fn ratio_text(good: Option<f64>, total: Option<f64>) -> String {
    match (good, total) {
        (_, Some(0.0)) => "—".to_string(),
        (Some(g), Some(t)) => format!("{g:.0}/{t:.0}"),
        (None, Some(t)) => format!("?/{t:.0}"),
        _ => "—".to_string(),
    }
}

fn render_site_health(frame: &mut Frame, area: Rect, app: &mut HealthApp) {
    let header = Row::new(vec![
        "Site".to_string(),
        "Type".to_string(),
        "Network".to_string(),
        "Devices ok".to_string(),
        "Clients".to_string(),
        "Client count".to_string(),
        format!("Issues {}", app.range.label()),
    ])
    .style(
        Style::default()
            .fg(Color::Yellow)
            .add_modifier(Modifier::BOLD),
    );

    let visible = app.rows();
    let selected = app.selected_index();
    let rows = visible.iter().map(|row| {
        let site = &app.sites.sites[row.index];
        let marker = match (row.has_children, row.expanded) {
            (true, true) => "▾ ",
            (true, false) => "▸ ",
            _ => "  ",
        };
        let mut name = vec![Span::raw(format!(
            "{}{marker}{}",
            "  ".repeat(row.depth),
            site.display_name()
        ))];
        if row.has_children && !row.expanded {
            name.push(dim(&format!(" ({})", app.sites.child_count(row.index))));
        }
        let mut cells = vec![
            Cell::from(Line::from(name)),
            Cell::from(site.kind().to_lowercase()),
        ];
        match app.site_health(row.index) {
            Ok(Some(h)) => cells.extend([
                Cell::from(pct_span(h.network_device_good_health_percentage)),
                Cell::from(ratio_text(
                    h.network_device_good_health_count,
                    h.network_device_count,
                )),
                Cell::from(pct_span(h.client_good_health_percentage)),
                Cell::from(
                    h.client_count
                        .map_or("—".to_string(), |c| format!("{c:.0}")),
                ),
                Cell::from(issues_span(h)),
            ]),
            Ok(None) => cells.extend((0..5).map(|_| Cell::from(dim("…")))),
            Err(()) => cells.extend((0..5).map(|_| Cell::from(dim("—")))),
        }
        Row::new(cells)
    });

    let title = if app.sites_loaded {
        format!(
            "Sites ({}) · Space: expand · Enter: details",
            app.sites.sites.len()
        )
    } else {
        "Sites".to_string()
    };
    let table = Table::new(
        rows,
        [
            Constraint::Min(24),
            Constraint::Length(9),
            Constraint::Length(8),
            Constraint::Length(10),
            Constraint::Length(8),
            Constraint::Length(12),
            Constraint::Length(13),
        ],
    )
    .header(header)
    .block(Block::default().title(title).borders(Borders::ALL))
    .row_highlight_style(Style::default().bg(Color::Blue).fg(Color::White))
    .highlight_symbol("› ");

    app.site_table_state
        .select(selected.and_then(|i| visible.iter().position(|r| r.index == i)));
    frame.render_stateful_widget(table, area, &mut app.site_table_state);
    // Borders and the header row take three lines.
    app.viewport = (
        app.site_table_state.offset(),
        area.height.saturating_sub(3) as usize,
    );

    let message = match (&app.sites_error, app.sites_loaded) {
        (Some(error), _) => Some((format!("Could not load sites: {error}"), Color::Red)),
        (None, false) => Some(("Loading sites…".to_string(), Color::DarkGray)),
        (None, true) if app.sites.is_empty() => {
            Some(("No sites reported.".to_string(), Color::DarkGray))
        }
        _ => None,
    };
    if let Some((message, color)) = message {
        let inner = Block::default().borders(Borders::ALL).inner(area);
        if inner.height > 2 {
            let height = inner.height - 1;
            frame.render_widget(
                Paragraph::new(message)
                    .style(Style::default().fg(color))
                    .wrap(ratatui::widgets::Wrap { trim: true }),
                Rect {
                    y: inner.y + 1,
                    height,
                    ..inner
                },
            );
        }
    }
}

/// One health line in the site detail view: label, bar, percentage and counts.
fn metric_line(
    label: &str,
    pct: Option<f64>,
    good: Option<f64>,
    total: Option<f64>,
    noun: &str,
) -> Line<'static> {
    const WIDTH: usize = 20;
    let (bar, empty, color) = match pct {
        Some(p) => {
            let filled = ((p / 100.0).clamp(0.0, 1.0) * WIDTH as f64).round() as usize;
            (filled, WIDTH - filled, health_color(p))
        }
        None => (0, WIDTH, Color::DarkGray),
    };
    let counts = match (good, total) {
        (Some(g), Some(t)) => format!("{g:.0} of {t:.0} {noun} healthy"),
        (None, Some(t)) => format!("{t:.0} {noun}"),
        _ => String::new(),
    };
    Line::from(vec![
        Span::raw(format!("  {label:<25}")),
        Span::styled("█".repeat(bar), Style::default().fg(color)),
        Span::styled("░".repeat(empty), Style::default().fg(Color::DarkGray)),
        Span::raw(" "),
        Span::styled(
            format!("{:>4}", pct.map_or("—".to_string(), |p| format!("{p:.0}%"))),
            Style::default().fg(color).add_modifier(Modifier::BOLD),
        ),
        Span::styled(format!("   {counts}"), Style::default().fg(Color::Gray)),
    ])
}

fn section(title: &str) -> Line<'static> {
    Line::from(Span::styled(
        title.to_string(),
        Style::default()
            .fg(Color::Yellow)
            .add_modifier(Modifier::BOLD),
    ))
}

fn site_detail_lines(app: &HealthApp, index: usize) -> Vec<Line<'static>> {
    let site = &app.sites.sites[index];
    let mut lines = vec![
        Line::from(Span::styled(
            app.sites.path(index),
            Style::default().add_modifier(Modifier::BOLD),
        )),
        Line::from(dim(&format!(
            "{} · {} direct sub-sites · latest health, issues in the last {}",
            site.kind().to_lowercase(),
            app.sites.child_count(index),
            app.range.label()
        ))),
        Line::raw(""),
    ];
    let h = match app.site_health(index) {
        Ok(Some(h)) => h,
        Ok(None) => {
            lines.push(Line::from(dim("Loading health…")));
            return lines;
        }
        Err(()) => {
            lines.push(Line::from(dim(
                "No health data for this site. Assurance may not cover it, or the request failed.",
            )));
            return lines;
        }
    };

    lines.extend([
        section("Network devices"),
        metric_line(
            "Overall",
            h.network_device_good_health_percentage,
            h.network_device_good_health_count,
            h.network_device_count,
            "devices",
        ),
    ]);
    let roles = [
        (
            "Access",
            h.access_device_good_health_percentage,
            h.access_device_good_health_count,
            h.access_device_count,
        ),
        (
            "Distribution",
            h.distribution_device_good_health_percentage,
            h.distribution_device_good_health_count,
            h.distribution_device_count,
        ),
        (
            "Core",
            h.core_device_good_health_percentage,
            h.core_device_good_health_count,
            h.core_device_count,
        ),
        (
            "Routers",
            h.router_device_good_health_percentage,
            h.router_device_good_health_count,
            h.router_device_count,
        ),
        (
            "Switches",
            h.switch_device_good_health_percentage,
            h.switch_device_good_health_count,
            h.switch_device_count,
        ),
        (
            "Wireless controllers",
            h.wlc_device_good_health_percentage,
            h.wlc_device_good_health_count,
            h.wlc_device_count,
        ),
        (
            "Access points",
            h.ap_device_good_health_percentage,
            h.ap_device_good_health_count,
            h.ap_device_count,
        ),
        (
            "Wireless (all)",
            h.wireless_device_good_health_percentage,
            h.wireless_device_good_health_count,
            h.wireless_device_count,
        ),
    ];
    let mut shown_roles = 0;
    for (label, pct, good, total) in roles {
        // Skip roles the site has no devices for.
        if pct.is_none() && total.unwrap_or(0.0) == 0.0 {
            continue;
        }
        lines.push(metric_line(
            &format!("  {label}"),
            pct,
            good,
            total,
            "devices",
        ));
        shown_roles += 1;
    }
    if shown_roles == 0 {
        lines.push(Line::from(dim("    No network devices with health data.")));
    }

    lines.extend([
        Line::raw(""),
        section("Clients"),
        metric_line(
            "Overall",
            h.client_good_health_percentage,
            h.client_good_health_count,
            h.client_count,
            "clients",
        ),
        metric_line(
            "  Wired",
            h.wired_client_good_health_percentage,
            h.wired_client_good_health_count,
            h.wired_client_count,
            "clients",
        ),
        metric_line(
            "  Wireless",
            h.wireless_client_good_health_percentage,
            h.wireless_client_good_health_count,
            h.wireless_client_count,
            "clients",
        ),
    ]);
    if let Some(bytes) = h.client_data_usage {
        lines.push(Line::raw(format!(
            "  {:<25}{}",
            "Data usage",
            format_bytes(Some(bytes))
        )));
    }

    let count = |v: Option<f64>| v.unwrap_or(0.0);
    let priority = |label: &str, value: Option<f64>, color: Color| {
        let n = count(value);
        Span::styled(
            format!("{label} {n:.0}   "),
            Style::default().fg(if n > 0.0 { color } else { Color::DarkGray }),
        )
    };
    lines.extend([
        Line::raw(""),
        section(&format!("Active issues (last {})", app.range.label())),
        Line::from(vec![
            Span::raw("  "),
            priority("P1", h.p1_issue_count, Color::Red),
            priority("P2", h.p2_issue_count, Color::Yellow),
            priority("P3", h.p3_issue_count, Color::White),
            priority("P4", h.p4_issue_count, Color::White),
            Span::raw(format!("total {:.0}", issue_total(h))),
        ]),
        Line::raw(""),
        Line::from(dim(
            "Health bars: green ≥ 80%, yellow ≥ 50%, red below. Tab: list this site's issues and devices",
        )),
    ]);
    lines
}

pub fn launch_health_tui() -> Result<()> {
    let runtime = Runtime::new().context("Failed to create Tokio runtime")?;
    let ctx = runtime.block_on(CommandContext::new())?;
    let client = http::build_client(&ctx.config)?;
    let (tx, rx) = channel();
    let loader = Loader {
        runtime,
        tx,
        client,
        config: ctx.config.clone(),
        token: ctx.token.clone(),
    };

    let mut session = TerminalSession::start("health")?;
    let mut app = HealthApp::new();
    run_app(&mut session, &mut app, &loader, &rx)
}
