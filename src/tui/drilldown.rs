// src/tui/drilldown.rs
// Nested views opened from the health dashboard: a site's issues and devices, a device's
// health and issues, and full issue details. Views form a stack; Esc goes back one level.

use crossterm::event::KeyCode;
use ratatui::{
    Frame,
    layout::{Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Cell, Clear, Paragraph, Row, Table, TableState, Tabs, Wrap},
};

use super::common::{centered, scroll_key};
use crate::api::assurance::{
    TimeWindow, display_value, format_opt_ms,
    issues::{AssuranceIssue, IssueQuery, IssueStatus, get_issue, search_issues},
    networkdevices::{
        AssuranceDevice, InterfaceStats, MAX_SITE_DEVICES, get_device_metrics, get_interface_stats,
        list_site_devices,
    },
    truncate,
};
use crate::{api::authentication::auth::Token, app::config::Config};
use reqwest::Client;

pub type Loaded<T> = std::result::Result<T, String>;

/// Most issues fetched for one site or device.
pub const ISSUE_LIMIT: usize = 100;

/// Background work a view needs; the dashboard runs it and replies with `Loaded`.
pub enum Request {
    SiteIssues { panel: u64, site_id: String },
    SiteDevices { panel: u64, site_id: String },
    DeviceIssues { panel: u64, device_id: String },
    AllIssues { panel: u64 },
    IssueDetail { panel: u64, issue_id: String },
    DeviceDetail { panel: u64, device_id: String },
    Triage { panel: u64, device_id: String },
}

pub enum Reply {
    Issues(Loaded<Vec<AssuranceIssue>>),
    Devices(Loaded<Vec<AssuranceDevice>>),
    Issue(Loaded<Box<AssuranceIssue>>),
    Device(Loaded<Box<AssuranceDevice>>),
    Triage(Box<TriageData>),
}

pub struct TriageData {
    device: Loaded<AssuranceDevice>,
    interfaces: Loaded<Vec<InterfaceStats>>,
}

impl Request {
    pub async fn fetch(
        self,
        client: &Client,
        config: &Config,
        token: &Token,
        window: TimeWindow,
    ) -> (u64, Reply) {
        let error = |e| format!("{e:#}");
        let issues = |site: Option<String>, device: Option<String>| async move {
            let query = IssueQuery {
                window: Some(window),
                statuses: vec![IssueStatus::Active],
                site_hierarchy_id: site.map(|id| format!("*{id}*")),
                network_device_id: device,
                limit: ISSUE_LIMIT,
                ..Default::default()
            };
            Reply::Issues(
                search_issues(client, config, token, &query)
                    .await
                    .map_err(error),
            )
        };
        match self {
            Self::SiteIssues { panel, site_id } => (panel, issues(Some(site_id), None).await),
            Self::DeviceIssues { panel, device_id } => (panel, issues(None, Some(device_id)).await),
            Self::AllIssues { panel } => (panel, issues(None, None).await),
            Self::SiteDevices { panel, site_id } => (
                panel,
                Reply::Devices(
                    list_site_devices(client, config, token, &site_id)
                        .await
                        .map_err(error),
                ),
            ),
            Self::IssueDetail { panel, issue_id } => (
                panel,
                Reply::Issue(
                    get_issue(client, config, token, &issue_id)
                        .await
                        .map(Box::new)
                        .map_err(error),
                ),
            ),
            Self::DeviceDetail { panel, device_id } => (
                panel,
                Reply::Device(
                    get_device_metrics(client, config, token, &device_id)
                        .await
                        .map(Box::new)
                        .map_err(error),
                ),
            ),
            Self::Triage { panel, device_id } => {
                let (device, interfaces) = tokio::join!(
                    get_device_metrics(client, config, token, &device_id),
                    get_interface_stats(client, config, token, &device_id)
                );
                (
                    panel,
                    Reply::Triage(Box::new(TriageData {
                        device: device.map_err(error),
                        interfaces: interfaces.map_err(error),
                    })),
                )
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum SiteTab {
    Health,
    Issues,
    Devices,
}

impl SiteTab {
    const ALL: [Self; 3] = [Self::Health, Self::Issues, Self::Devices];

    fn index(self) -> usize {
        Self::ALL.iter().position(|t| *t == self).unwrap_or(0)
    }

    fn step(self, delta: isize) -> Self {
        let n = Self::ALL.len() as isize;
        Self::ALL[(self.index() as isize + delta).rem_euclid(n) as usize]
    }
}

pub struct SitePanel {
    id: u64,
    /// Tree key of the site, used by the dashboard to render its health summary.
    pub site_key: String,
    site_id: Option<String>,
    title: String,
    pub tab: SiteTab,
    issues: Option<Loaded<Vec<AssuranceIssue>>>,
    devices: Option<Loaded<Vec<AssuranceDevice>>>,
    issue_rows: TableState,
    device_rows: TableState,
}

pub struct DevicePanel {
    id: u64,
    device: Box<AssuranceDevice>,
    lookup: Option<String>,
    detail_status: Option<Loaded<()>>,
    issues: Option<Loaded<Vec<AssuranceIssue>>>,
    rows: TableState,
}

pub struct IssuePanel {
    id: u64,
    issue: Box<AssuranceIssue>,
    detail: Option<Loaded<Box<AssuranceIssue>>>,
    notice: Option<&'static str>,
    scroll: u16,
}

pub struct IssueList {
    id: u64,
    issues: Option<Loaded<Vec<AssuranceIssue>>>,
    rows: TableState,
}

pub struct TriagePanel {
    id: u64,
    device_id: String,
    data: Option<Box<TriageData>>,
    scroll: u16,
}

pub enum Panel {
    Site(SitePanel),
    Device(DevicePanel),
    Issue(IssuePanel),
    Issues(IssueList),
    Triage(TriagePanel),
}

impl Panel {
    fn title(&self) -> String {
        match self {
            Panel::Site(p) => p.title.clone(),
            Panel::Device(p) => p.device.name.clone().unwrap_or_else(|| "Device".into()),
            Panel::Issue(p) => truncate(p.issue.title(), 40),
            Panel::Issues(_) => "Active issues".into(),
            Panel::Triage(p) => format!("Read-only triage: {}", p.device_id),
        }
    }
}

/// What a key press did to the drill-down stack.
pub enum Outcome {
    /// The key was not for the drill-down views.
    Ignored,
    Handled(Vec<Request>),
}

#[derive(Default)]
pub struct DrillDown {
    pub stack: Vec<Panel>,
    next_id: u64,
}

fn select_first(state: &mut TableState, len: usize) {
    state.select((len > 0).then_some(0));
}

fn move_row(state: &mut TableState, len: usize, delta: isize) {
    if len == 0 {
        state.select(None);
        return;
    }
    let current = state.selected().unwrap_or(0) as isize;
    let next = current.saturating_add(delta).clamp(0, len as isize - 1);
    state.select(Some(next as usize));
}

impl DrillDown {
    pub fn open_issues(&mut self) -> Vec<Request> {
        self.stack.push(Panel::Issues(IssueList {
            id: 0,
            issues: None,
            rows: TableState::default(),
        }));
        self.reload()
    }

    pub fn open_triage(&mut self, device_id: String) -> Vec<Request> {
        self.stack.push(triage_panel(device_id));
        self.reload()
    }

    pub fn is_open(&self) -> bool {
        !self.stack.is_empty()
    }

    fn new_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    /// Open a site's view and start loading its issues and devices.
    pub fn open_site(
        &mut self,
        site_key: String,
        site_id: Option<String>,
        title: String,
    ) -> Vec<Request> {
        let id = self.new_id();
        self.stack.clear();
        self.stack.push(Panel::Site(SitePanel {
            id,
            site_key,
            site_id,
            title,
            tab: SiteTab::Health,
            issues: None,
            devices: None,
            issue_rows: TableState::default(),
            device_rows: TableState::default(),
        }));
        self.reload()
    }

    /// The site panel at the bottom of the stack, if any.
    pub fn site(&self) -> Option<&SitePanel> {
        match self.stack.first() {
            Some(Panel::Site(p)) => Some(p),
            _ => None,
        }
    }

    /// Re-request data for the top view under a new id, so older replies are dropped.
    pub fn reload(&mut self) -> Vec<Request> {
        let id = self.new_id();
        match self.stack.last_mut() {
            Some(Panel::Site(p)) => {
                p.id = id;
                let Some(site_id) = p.site_id.clone() else {
                    p.issues = Some(Err("This site has no id.".into()));
                    p.devices = Some(Err("This site has no id.".into()));
                    return Vec::new();
                };
                p.issues = None;
                p.devices = None;
                vec![
                    Request::SiteIssues {
                        panel: id,
                        site_id: site_id.clone(),
                    },
                    Request::SiteDevices { panel: id, site_id },
                ]
            }
            Some(Panel::Device(p)) => {
                p.id = id;
                match p.lookup.clone().or_else(|| p.device.id.clone()) {
                    Some(device_id) => {
                        p.issues = None;
                        let mut requests = vec![Request::DeviceIssues {
                            panel: id,
                            device_id: device_id.clone(),
                        }];
                        if p.lookup.is_some() {
                            p.detail_status = None;
                            requests.push(Request::DeviceDetail {
                                panel: id,
                                device_id,
                            });
                        }
                        requests
                    }
                    None => {
                        p.issues = Some(Err("This device has no id.".into()));
                        Vec::new()
                    }
                }
            }
            Some(Panel::Issue(p)) => {
                p.id = id;
                p.detail = None;
                p.issue
                    .issue_id
                    .clone()
                    .filter(|id| !id.is_empty())
                    .map(|issue_id| {
                        vec![Request::IssueDetail {
                            panel: id,
                            issue_id,
                        }]
                    })
                    .unwrap_or_default()
            }
            Some(Panel::Issues(p)) => {
                p.id = id;
                p.issues = None;
                vec![Request::AllIssues { panel: id }]
            }
            Some(Panel::Triage(p)) => {
                p.id = id;
                p.data = None;
                p.scroll = 0;
                vec![Request::Triage {
                    panel: id,
                    device_id: p.device_id.clone(),
                }]
            }
            _ => Vec::new(),
        }
    }

    /// Deliver a finished request to the view that asked for it, if it is still open.
    pub fn apply(&mut self, panel: u64, reply: Reply) {
        let Some(view) = self.stack.iter_mut().find(|v| match v {
            Panel::Site(p) => p.id == panel,
            Panel::Device(p) => p.id == panel,
            Panel::Issue(p) => p.id == panel,
            Panel::Issues(p) => p.id == panel,
            Panel::Triage(p) => p.id == panel,
        }) else {
            return;
        };
        match (view, reply) {
            (Panel::Site(p), Reply::Issues(result)) => {
                select_first(&mut p.issue_rows, result.as_ref().map_or(0, Vec::len));
                p.issues = Some(result);
            }
            (Panel::Site(p), Reply::Devices(result)) => {
                select_first(&mut p.device_rows, result.as_ref().map_or(0, Vec::len));
                p.devices = Some(result);
            }
            (Panel::Device(p), Reply::Issues(result)) => {
                select_first(&mut p.rows, result.as_ref().map_or(0, Vec::len));
                p.issues = Some(result);
            }
            (Panel::Device(p), Reply::Device(result)) => {
                p.detail_status = Some(result.map(|d| p.device = d));
            }
            (Panel::Issue(p), Reply::Issue(result)) => {
                p.detail = Some(result);
                p.notice = None;
            }
            (Panel::Issues(p), Reply::Issues(result)) => {
                select_first(&mut p.rows, result.as_ref().map_or(0, Vec::len));
                p.issues = Some(result);
            }
            (Panel::Triage(p), Reply::Triage(data)) => p.data = Some(data),
            _ => {}
        }
    }

    pub fn handle_key(&mut self, code: KeyCode) -> Outcome {
        let Some(top) = self.stack.last_mut() else {
            return Outcome::Ignored;
        };
        let mut open: Option<Panel> = None;
        match top {
            Panel::Site(p) => {
                let (state, len) = match p.tab {
                    SiteTab::Issues => (&mut p.issue_rows, loaded_len(&p.issues)),
                    SiteTab::Devices => (&mut p.device_rows, loaded_len(&p.devices)),
                    SiteTab::Health => (&mut p.issue_rows, 0),
                };
                match code {
                    KeyCode::Tab | KeyCode::Right | KeyCode::Char('l') => p.tab = p.tab.step(1),
                    KeyCode::BackTab | KeyCode::Left | KeyCode::Char('h') => p.tab = p.tab.step(-1),
                    KeyCode::Char('1') => p.tab = SiteTab::Health,
                    KeyCode::Char('2') | KeyCode::Char('i') => p.tab = SiteTab::Issues,
                    KeyCode::Char('3') | KeyCode::Char('d') => p.tab = SiteTab::Devices,
                    KeyCode::Up | KeyCode::Char('k') => move_row(state, len, -1),
                    KeyCode::Down | KeyCode::Char('j') => move_row(state, len, 1),
                    KeyCode::PageUp => move_row(state, len, -10),
                    KeyCode::PageDown => move_row(state, len, 10),
                    KeyCode::Home => move_row(state, len, isize::MIN),
                    KeyCode::End => move_row(state, len, isize::MAX),
                    KeyCode::Enter => match p.tab {
                        SiteTab::Issues => {
                            open = selected(&p.issues, &p.issue_rows).map(issue_panel);
                        }
                        SiteTab::Devices => {
                            open = selected(&p.devices, &p.device_rows).map(|d| {
                                Panel::Device(DevicePanel {
                                    id: 0,
                                    device: Box::new(d.clone()),
                                    lookup: None,
                                    detail_status: None,
                                    issues: None,
                                    rows: TableState::default(),
                                })
                            });
                        }
                        SiteTab::Health => {}
                    },
                    _ => return self.common_key(code),
                }
            }
            Panel::Device(p) => {
                let len = loaded_len(&p.issues);
                match code {
                    KeyCode::Up | KeyCode::Char('k') => move_row(&mut p.rows, len, -1),
                    KeyCode::Down | KeyCode::Char('j') => move_row(&mut p.rows, len, 1),
                    KeyCode::PageUp => move_row(&mut p.rows, len, -10),
                    KeyCode::PageDown => move_row(&mut p.rows, len, 10),
                    KeyCode::Enter => open = selected(&p.issues, &p.rows).map(issue_panel),
                    KeyCode::Char('t') => {
                        open = p
                            .lookup
                            .clone()
                            .or_else(|| p.device.id.clone())
                            .map(triage_panel);
                    }
                    _ => return self.common_key(code),
                }
            }
            Panel::Issue(p) => match code {
                KeyCode::Char('d') => {
                    if let Some(device_id) = p
                        .detail
                        .as_ref()
                        .and_then(|r| r.as_ref().ok())
                        .and_then(|i| i.affected_device_id())
                        .or_else(|| p.issue.affected_device_id())
                    {
                        open = Some(linked_device(device_id));
                    } else {
                        p.notice = Some(
                            "No device UUID in this issue; wait for details or check the affected entity.",
                        );
                        p.scroll = 0;
                    }
                }
                code if scroll_key(&mut p.scroll, code) => {}
                _ => return self.common_key(code),
            },
            Panel::Issues(p) => {
                let len = loaded_len(&p.issues);
                match code {
                    KeyCode::Up | KeyCode::Char('k') => move_row(&mut p.rows, len, -1),
                    KeyCode::Down | KeyCode::Char('j') => move_row(&mut p.rows, len, 1),
                    KeyCode::PageUp => move_row(&mut p.rows, len, -10),
                    KeyCode::PageDown => move_row(&mut p.rows, len, 10),
                    KeyCode::Home => move_row(&mut p.rows, len, isize::MIN),
                    KeyCode::End => move_row(&mut p.rows, len, isize::MAX),
                    KeyCode::Enter => open = selected(&p.issues, &p.rows).map(issue_panel),
                    _ => return self.common_key(code),
                }
            }
            Panel::Triage(p) => {
                if !scroll_key(&mut p.scroll, code) {
                    return self.common_key(code);
                }
            }
        }
        let Some(panel) = open else {
            return Outcome::Handled(Vec::new());
        };
        self.stack.push(panel);
        Outcome::Handled(self.reload())
    }

    fn common_key(&mut self, code: KeyCode) -> Outcome {
        match code {
            KeyCode::Esc | KeyCode::Backspace => {
                self.stack.pop();
                Outcome::Handled(Vec::new())
            }
            KeyCode::Char('r') => Outcome::Handled(self.reload()),
            _ => Outcome::Ignored,
        }
    }

    /// Draw the top view. `site_health` renders the Health tab of a site view.
    pub fn render(&mut self, frame: &mut Frame, site_health: Vec<Line<'static>>) {
        let breadcrumb = self
            .stack
            .iter()
            .map(Panel::title)
            .collect::<Vec<_>>()
            .join(" › ");
        let Some(top) = self.stack.last_mut() else {
            return;
        };
        let width = if frame.area().width < 130 { 98 } else { 80 };
        let area = centered(frame.area(), width, 90);
        frame.render_widget(Clear, area);
        let block = Block::default()
            .title(format!(" {breadcrumb} "))
            .borders(Borders::ALL)
            .border_style(Style::default().fg(Color::Cyan));
        let inner = block.inner(area);
        frame.render_widget(block, area);
        let rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(3), Constraint::Length(1)])
            .split(inner);
        let (body, footer) = (rows[0], rows[1]);
        let hint = match top {
            Panel::Site(p) => {
                render_site(frame, body, p, site_health);
                match p.tab {
                    SiteTab::Health => "Tab/←→: issues, devices | r: reload | Esc: back | q: quit",
                    _ => {
                        "Tab/←→: switch list | ↑↓: select | Enter: details | r: reload | Esc: back"
                    }
                }
            }
            Panel::Device(p) => {
                render_device(frame, body, p);
                "↑↓: select | Enter: issue | t: triage | r: reload | Esc: back"
            }
            Panel::Issue(p) => {
                render_issue(frame, body, p);
                "↑↓/PgUp/PgDn: scroll | d: device | r: reload | Esc: back"
            }
            Panel::Issues(p) => {
                match list_status(&p.issues, "No active issues in this time range.") {
                    Some(status) => frame.render_widget(Paragraph::new(status), body),
                    None => render_issue_table(frame, body, &p.issues, &mut p.rows),
                }
                "↑↓: select | Enter: issue details | r: reload | q: quit"
            }
            Panel::Triage(p) => {
                render_triage(frame, body, p);
                "↑↓/PgUp/PgDn: scroll | r: rerun triage | Esc: back | q: quit"
            }
        };
        frame.render_widget(
            Paragraph::new(hint).style(Style::default().fg(Color::DarkGray)),
            footer,
        );
    }
}

fn loaded_len<T>(data: &Option<Loaded<Vec<T>>>) -> usize {
    match data {
        Some(Ok(items)) => items.len(),
        _ => 0,
    }
}

fn selected<'a, T>(data: &'a Option<Loaded<Vec<T>>>, state: &TableState) -> Option<&'a T> {
    match data {
        Some(Ok(items)) => items.get(state.selected()?),
        _ => None,
    }
}

fn issue_panel(issue: &AssuranceIssue) -> Panel {
    Panel::Issue(IssuePanel {
        id: 0,
        issue: Box::new(issue.clone()),
        detail: None,
        notice: None,
        scroll: 0,
    })
}

fn linked_device(id: &str) -> Panel {
    Panel::Device(DevicePanel {
        id: 0,
        device: Box::new(AssuranceDevice {
            id: Some(id.into()),
            ..Default::default()
        }),
        lookup: Some(id.into()),
        detail_status: None,
        issues: None,
        rows: TableState::default(),
    })
}

fn triage_panel(device_id: String) -> Panel {
    Panel::Triage(TriagePanel {
        id: 0,
        device_id,
        data: None,
        scroll: 0,
    })
}

fn dim(text: impl Into<String>) -> Span<'static> {
    Span::styled(text.into(), Style::default().fg(Color::DarkGray))
}

fn heading(text: impl Into<String>) -> Line<'static> {
    Line::from(Span::styled(
        text.into(),
        Style::default()
            .fg(Color::Yellow)
            .add_modifier(Modifier::BOLD),
    ))
}

fn priority_color(priority: Option<&str>) -> Color {
    match priority.unwrap_or_default().to_ascii_uppercase().as_str() {
        "P1" => Color::Red,
        "P2" => Color::LightRed,
        "P3" => Color::Yellow,
        _ => Color::White,
    }
}

/// Catalyst Center device health: 1-3 poor, 4-7 fair, 8-10 good.
fn score_color(score: Option<f64>) -> Color {
    match score {
        Some(s) if s >= 8.0 => Color::Green,
        Some(s) if s >= 4.0 => Color::Yellow,
        Some(s) if s >= 1.0 => Color::Red,
        _ => Color::DarkGray,
    }
}

fn score_text(score: Option<f64>) -> String {
    match score {
        Some(s) if s >= 0.0 => format!("{s:.0}/10"),
        _ => "—".into(),
    }
}

/// The last `n` levels of a site hierarchy, e.g. `Building 1/Floor 2`.
fn short_site(hierarchy: Option<&str>, n: usize) -> String {
    let parts: Vec<&str> = hierarchy.unwrap_or_default().split('/').collect();
    parts[parts.len().saturating_sub(n)..].join("/")
}

/// Status text for a list that is loading, failed or empty; `None` when it has rows.
fn list_status<T>(data: &Option<Loaded<Vec<T>>>, empty: &str) -> Option<Line<'static>> {
    match data {
        None => Some(Line::from(dim("Loading…"))),
        Some(Err(e)) => Some(Line::from(Span::styled(
            format!("Could not load: {e}"),
            Style::default().fg(Color::Red),
        ))),
        Some(Ok(items)) if items.is_empty() => Some(Line::from(dim(empty.to_string()))),
        Some(Ok(_)) => None,
    }
}

fn count_label<T>(name: &str, data: &Option<Loaded<Vec<T>>>, cap: usize) -> String {
    match data {
        None => format!(" {name} (…) "),
        Some(Err(_)) => format!(" {name} (!) "),
        Some(Ok(items)) if items.len() >= cap => format!(" {name} ({}+) ", items.len()),
        Some(Ok(items)) => format!(" {name} ({}) ", items.len()),
    }
}

fn highlight() -> Style {
    Style::default()
        .bg(Color::DarkGray)
        .add_modifier(Modifier::BOLD)
}

fn render_site(frame: &mut Frame, area: Rect, p: &mut SitePanel, health: Vec<Line<'static>>) {
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(2), Constraint::Min(1)])
        .split(area);
    let titles = vec![
        Line::from(" Health "),
        Line::from(count_label("Issues", &p.issues, ISSUE_LIMIT)),
        Line::from(count_label("Devices", &p.devices, MAX_SITE_DEVICES)),
    ];
    frame.render_widget(
        Tabs::new(titles)
            .select(p.tab.index())
            .block(Block::default().borders(Borders::BOTTOM))
            .highlight_style(
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD | Modifier::REVERSED),
            ),
        rows[0],
    );
    let body = rows[1];
    match p.tab {
        SiteTab::Health => frame.render_widget(Paragraph::new(health), body),
        SiteTab::Issues => {
            let scope = "Active issues at this site and the sites below it.";
            match list_status(&p.issues, "No active issues in this time range.") {
                Some(status) => {
                    frame.render_widget(Paragraph::new(vec![Line::from(dim(scope)), status]), body)
                }
                None => render_issue_table(frame, body, &p.issues, &mut p.issue_rows),
            }
        }
        SiteTab::Devices => match list_status(&p.devices, "No network devices assigned here.") {
            Some(status) => frame.render_widget(Paragraph::new(status), body),
            None => render_device_table(frame, body, p),
        },
    }
}

fn render_issue_table(
    frame: &mut Frame,
    area: Rect,
    issues: &Option<Loaded<Vec<AssuranceIssue>>>,
    state: &mut TableState,
) {
    let Some(Ok(issues)) = issues else { return };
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

fn render_device_table(frame: &mut Frame, area: Rect, p: &mut SitePanel) {
    let Some(Ok(devices)) = &p.devices else {
        return;
    };
    let rows = devices.iter().map(|d| {
        let score = d
            .metrics_details
            .as_ref()
            .and_then(|m| m.overall_health_score);
        let reach = d.communication_state.clone().unwrap_or_default();
        let reach_color = if reach.eq_ignore_ascii_case("reachable") {
            Color::Green
        } else if reach.is_empty() {
            Color::DarkGray
        } else {
            Color::Red
        };
        Row::new(vec![
            Cell::from(score_text(score)).style(Style::default().fg(score_color(score))),
            Cell::from(d.name.clone().unwrap_or_default()),
            Cell::from(d.management_ip_address.clone().unwrap_or_default()),
            Cell::from(format!(
                "{} {}",
                d.device_family.as_deref().unwrap_or_default(),
                d.device_role.as_deref().unwrap_or_default()
            )),
            Cell::from(reach).style(Style::default().fg(reach_color)),
            Cell::from(d.client_count.map_or(String::new(), |c| c.to_string())),
            Cell::from(short_site(d.site_hierarchy.as_deref(), 2)),
        ])
    });
    let table = Table::new(
        rows,
        [
            Constraint::Length(6),
            Constraint::Min(20),
            Constraint::Length(15),
            Constraint::Length(28),
            Constraint::Length(12),
            Constraint::Length(7),
            Constraint::Length(24),
        ],
    )
    .header(
        Row::new([
            "Health",
            "Name",
            "IP",
            "Family / role",
            "Reach",
            "Clients",
            "Site",
        ])
        .style(Style::default().add_modifier(Modifier::BOLD)),
    )
    .row_highlight_style(highlight())
    .highlight_symbol("▶ ");
    frame.render_stateful_widget(table, area, &mut p.device_rows);
}

/// Score bar for device health (scores are 1-10).
fn score_line(label: &str, score: Option<f64>, extra: String) -> Line<'static> {
    const WIDTH: usize = 20;
    let filled = score.map_or(0, |s| {
        ((s / 10.0).clamp(0.0, 1.0) * WIDTH as f64).round() as usize
    });
    let color = score_color(score);
    Line::from(vec![
        Span::raw(format!("  {label:<22}")),
        Span::styled("█".repeat(filled), Style::default().fg(color)),
        Span::styled(
            "░".repeat(WIDTH - filled),
            Style::default().fg(Color::DarkGray),
        ),
        Span::styled(
            format!(" {:>5}", score_text(score)),
            Style::default().fg(color).add_modifier(Modifier::BOLD),
        ),
        Span::styled(format!("   {extra}"), Style::default().fg(Color::Gray)),
    ])
}

fn device_lines(d: &AssuranceDevice) -> Vec<Line<'static>> {
    let joined = |parts: &[Option<&str>]| {
        parts
            .iter()
            .flatten()
            .filter(|s| !s.is_empty())
            .copied()
            .collect::<Vec<_>>()
            .join(" · ")
    };
    let mut lines = vec![
        Line::from(dim(joined(&[
            d.management_ip_address.as_deref(),
            d.device_family.as_deref(),
            d.device_role.as_deref(),
            d.platform_id.as_deref(),
            d.software_version.as_deref(),
        ]))),
        Line::from(vec![
            Span::raw("Reachability "),
            Span::styled(
                d.communication_state.clone().unwrap_or("—".into()),
                Style::default().fg(
                    if d.communication_state
                        .as_deref()
                        .is_some_and(|s| s.eq_ignore_ascii_case("reachable"))
                    {
                        Color::Green
                    } else {
                        Color::Red
                    },
                ),
            ),
            Span::raw(format!(
                "   Last boot {}   Clients {}{}",
                format_opt_ms(d.last_boot_time),
                match (d.wired_client_count, d.wireless_client_count) {
                    (None, None) => d.client_count.map_or("—".into(), |c| c.to_string()),
                    (wired, wireless) => format!(
                        "{} wired / {} wireless",
                        wired.unwrap_or(0),
                        wireless.unwrap_or(0)
                    ),
                },
                if d.maintenance_mode_enabled == Some(true) {
                    "   MAINTENANCE MODE"
                } else {
                    ""
                }
            )),
        ]),
        Line::from(dim(format!(
            "Site {}",
            d.site_hierarchy.as_deref().unwrap_or("—")
        ))),
        Line::raw(""),
        heading("Health"),
    ];
    let Some(m) = &d.metrics_details else {
        lines.push(Line::from(dim(
            "  No health metrics reported for this device.",
        )));
        return lines;
    };
    let list = |items: &[String]| {
        if items.is_empty() {
            String::new()
        } else {
            format!("on {}", truncate(&items.join(", "), 60))
        }
    };
    lines.push(score_line("Overall", m.overall_health_score, String::new()));
    let pct = |v: Option<f64>, what: &str| v.map_or(String::new(), |v| format!("{v:.1}% {what}"));
    let metrics = [
        ("CPU", m.cpu_score, pct(m.cpu_utilization, "used")),
        ("Memory", m.memory_score, pct(m.memory_utilization, "used")),
        ("Link errors", m.error_score, list(&m.error_interfaces)),
        (
            "Link discards",
            m.discard_score,
            list(&m.discard_interfaces),
        ),
        (
            "Inter-device links",
            m.inter_device_link_score,
            if m.inter_device_connected_down_interfaces.is_empty() {
                String::new()
            } else {
                format!("down: {}", list(&m.inter_device_connected_down_interfaces))
            },
        ),
        (
            "Link utilization",
            m.link_utilization_score,
            list(&m.high_link_utilization_interfaces),
        ),
        ("Radio noise", m.noise_score, String::new()),
        ("Channel utilization", m.utilization_score, String::new()),
        ("Interference", m.interference_score, String::new()),
        ("Air quality", m.air_quality_score, String::new()),
    ];
    for (label, score, extra) in metrics {
        if score.is_some() || !extra.is_empty() {
            lines.push(score_line(label, score, extra));
        }
    }
    if let (Some(avg), max) = (m.avg_temperature, m.max_temperature) {
        lines.push(Line::raw(format!(
            "  {:<22}{avg:.0}°C avg{}",
            "Temperature",
            max.map_or(String::new(), |m| format!(", {m:.0}°C max"))
        )));
    }
    if let Some(aps) = m.ap_count {
        lines.push(Line::raw(format!("  {:<22}{aps:.0}", "Access points")));
    }
    lines
}

fn render_device(frame: &mut Frame, area: Rect, p: &mut DevicePanel) {
    let mut lines = device_lines(&p.device);
    if p.lookup.is_some() {
        match &p.detail_status {
            None => lines.insert(0, Line::raw("Loading device metrics...")),
            Some(Err(e)) => lines.insert(0, Line::raw(format!("Device metrics unavailable: {e}"))),
            Some(Ok(())) => {}
        }
    }
    let name = p.device.name.clone().unwrap_or_default();
    lines.push(Line::from(dim(format!(
        "  CLI: show device stats {name} · show device interface-stats {name}"
    ))));
    let top = (lines.len() as u16 + 1).min(area.height.saturating_sub(5));
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(top),
            Constraint::Length(1),
            Constraint::Min(3),
        ])
        .split(area);
    frame.render_widget(Paragraph::new(lines), rows[0]);
    frame.render_widget(
        Paragraph::new(heading(
            count_label("Active issues", &p.issues, ISSUE_LIMIT)
                .trim()
                .to_string(),
        )),
        rows[1],
    );
    match list_status(&p.issues, "No active issues for this device.") {
        Some(status) => frame.render_widget(Paragraph::new(status), rows[2]),
        None => render_issue_table(frame, rows[2], &p.issues, &mut p.rows),
    }
}

fn issue_lines(issue: &AssuranceIssue) -> Vec<Line<'static>> {
    let field = |label: &str, value: String| {
        Line::from(vec![
            Span::styled(format!("{label:<14} "), Style::default().fg(Color::Gray)),
            Span::raw(value),
        ])
    };
    let text = |v: &Option<String>| v.clone().unwrap_or_else(|| "—".into());
    let pri = issue.priority.as_deref();
    let mut lines = vec![
        Line::from(Span::styled(
            issue.title().to_string(),
            Style::default().add_modifier(Modifier::BOLD),
        )),
        Line::from(vec![
            Span::styled(
                format!("{} ", pri.unwrap_or("—")),
                Style::default()
                    .fg(priority_color(pri))
                    .add_modifier(Modifier::BOLD),
            ),
            dim(format!(
                "· severity {} · {} · {}",
                text(&issue.severity),
                text(&issue.status),
                text(&issue.category)
            )),
        ]),
        Line::raw(""),
        field("First seen", format_opt_ms(issue.first_occurred_time)),
        field("Last seen", format_opt_ms(issue.most_recent_occurred_time)),
        field("Site", text(&issue.site_hierarchy)),
        field(
            "Affects",
            format!("{} {}", text(&issue.entity_type), text(&issue.entity_id)),
        ),
    ];
    if let Some(t) = issue.device_type.as_deref().filter(|t| !t.is_empty()) {
        lines.push(field("Device type", t.to_string()));
    }
    if let Some(id) = issue.affected_device_id() {
        lines.push(field("Device UUID", id.to_string()));
    }
    for attr in &issue.additional_attributes {
        if let Some(key) = attr.key.as_deref() {
            let value = display_value(attr.value.as_ref());
            if !value.is_empty() {
                lines.push(field(key, value));
            }
        }
    }
    if let Some(notes) = issue.notes.as_deref().filter(|n| !n.is_empty()) {
        lines.push(field("Notes", notes.to_string()));
    }
    if let Some(description) = issue.description.as_deref().filter(|d| !d.is_empty()) {
        lines.extend([
            Line::raw(""),
            heading("Description"),
            Line::raw(description.to_string()),
        ]);
    }
    if !issue.suggested_actions.is_empty() {
        lines.extend([Line::raw(""), heading("Suggested actions")]);
        for (n, action) in issue.suggested_actions.iter().enumerate() {
            lines.push(Line::raw(format!(
                "{}. {}",
                n + 1,
                action.message.as_deref().unwrap_or_default()
            )));
            for step in &action.steps {
                if let Some(d) = step.description.as_deref().filter(|d| !d.is_empty()) {
                    lines.push(Line::raw(format!("   - {d}")));
                }
                if let Some(c) = step.command.as_deref().filter(|c| !c.is_empty()) {
                    lines.push(Line::from(vec![
                        Span::raw("     "),
                        Span::styled(c.to_string(), Style::default().fg(Color::Cyan)),
                    ]));
                }
            }
        }
    }
    if !issue.other.is_empty() {
        lines.extend([Line::raw(""), heading("Additional details")]);
        for (key, value) in &issue.other {
            if !value.is_null() {
                lines.push(field(
                    key,
                    value
                        .as_str()
                        .map_or_else(|| value.to_string(), str::to_string),
                ));
            }
        }
    }
    if let Some(id) = &issue.issue_id {
        lines.extend([
            Line::raw(""),
            Line::from(dim(format!(
                "From the shell: issue resolve {id} · issue ignore {id} · show issue detail {id}"
            ))),
        ]);
    }
    lines
}

fn render_issue(frame: &mut Frame, area: Rect, p: &mut IssuePanel) {
    let issue = p
        .detail
        .as_ref()
        .and_then(|r| r.as_ref().ok())
        .unwrap_or(&p.issue);
    let mut lines = Vec::new();
    if let Some(notice) = p.notice {
        lines.push(Line::raw(notice));
    }
    match &p.detail {
        Some(Err(e)) => lines.push(Line::raw(format!(
            "Full details unavailable; showing list data: {e}"
        ))),
        None if p.issue.issue_id.as_deref().is_none_or(str::is_empty) => {
            lines.push(Line::raw("No issue ID returned; showing list data."));
        }
        None => lines.push(Line::raw("Loading full issue details...")),
        Some(Ok(_)) => {}
    }
    lines.extend(issue_lines(issue));
    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .scroll((p.scroll, 0)),
        area,
    );
}

fn render_triage(frame: &mut Frame, area: Rect, p: &TriagePanel) {
    let Some(data) = &p.data else {
        frame.render_widget(
            Paragraph::new("Collecting the latest Assurance device and interface data..."),
            area,
        );
        return;
    };
    let mut lines = match &data.device {
        Ok(device) => device_lines(device),
        Err(e) => vec![Line::raw(format!("Device metrics unavailable: {e}"))],
    };
    lines.extend([
        Line::raw(""),
        heading("Interface findings (latest Assurance sample)"),
    ]);
    match &data.interfaces {
        Ok(interfaces) => {
            let down = |i: &InterfaceStats| {
                let up = |s: &str| s.eq_ignore_ascii_case("up");
                i.admin_status.as_deref().is_some_and(up)
                    && i.oper_status
                        .as_deref()
                        .is_some_and(|s| s.eq_ignore_ascii_case("down"))
            };
            let mut flagged: Vec<_> = interfaces
                .iter()
                .filter(|i| down(i) || i.problem_count() > 0.0 || i.peak_utilization() >= 80.0)
                .collect();
            flagged.sort_by(|a, b| {
                down(b)
                    .cmp(&down(a))
                    .then_with(|| b.problem_count().total_cmp(&a.problem_count()))
                    .then_with(|| b.peak_utilization().total_cmp(&a.peak_utilization()))
            });
            lines.push(Line::raw(if interfaces.is_empty() {
                "No interface telemetry returned for this device.".into()
            } else {
                format!("{} interface(s) flagged out of {} returned: link down, errors/discards, or utilization >=80%.", flagged.len(), interfaces.len())
            }));
            for i in flagged {
                lines.push(Line::raw(format!(
                    "{} | admin/oper {}/{} | errors + discards {:.0} | peak utilization {:.1}% | {}",
                    i.name.as_deref().or(i.id.as_deref()).unwrap_or("Unknown interface"),
                    i.admin_status.as_deref().unwrap_or("?"),
                    i.oper_status.as_deref().unwrap_or("?"),
                    i.problem_count(),
                    i.peak_utilization(),
                    format_opt_ms(i.timestamp)
                )));
            }
        }
        Err(e) => lines.push(Line::raw(format!("Interface statistics unavailable: {e}"))),
    }
    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .scroll((p.scroll, 0)),
        area,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{MockServer, by_path};
    use serde_json::json;

    fn issue(id: &str) -> AssuranceIssue {
        serde_json::from_value(serde_json::json!({"issueId": id, "name": id})).unwrap()
    }

    #[tokio::test]
    async fn loads_site_and_device_issue_details_and_traces_to_read_only_triage() {
        const DEVICE: &str = "c30cd70d-6665-4985-b27c-0f2e3c00edd1";
        const DEVICE_PATH: &str =
            "/dna/data/api/v1/networkDevices/c30cd70d-6665-4985-b27c-0f2e3c00edd1";
        let server = MockServer::start(|req| {
            let response = match req.path.as_str() {
                "/dna/data/api/v1/assuranceIssues" => json!([{"issueId":"issue-1","name":"High CPU"}]),
                "/dna/data/api/v1/assuranceIssues/issue-1" => json!({
                    "issueId":"issue-1", "summary":"CPU threshold exceeded", "entityType":"network device",
                    "entityId": DEVICE, "suggestedActions":[{"message":"Review CPU history"}]
                }),
                "/dna/data/api/v1/networkDevices" => json!([{"id":DEVICE,"name":"switch-1"}]),
                DEVICE_PATH => json!({"id":DEVICE,"name":"switch-1","metricsDetails":{"cpuUtilization":95}}),
                "/dna/data/api/v1/interfaces" => json!([{
                    "name":"Gi1/0/1", "adminStatus":"UP", "operStatus":"DOWN", "rxError":5
                }]),
                _ => return (404, "{}".into()),
            };
            (200, json!({"response":response}).to_string())
        }).await;
        let window = TimeWindow {
            start_time: 1000,
            end_time: 2000,
        };
        let mut drill = DrillDown::default();
        async fn apply(
            drill: &mut DrillDown,
            server: &MockServer,
            window: TimeWindow,
            requests: Vec<Request>,
        ) {
            for request in requests {
                let (panel, reply) = request
                    .fetch(&server.client, &server.config, &server.token, window)
                    .await;
                drill.apply(panel, reply);
            }
        }
        fn press(drill: &mut DrillDown, key: KeyCode) -> Vec<Request> {
            let Outcome::Handled(requests) = drill.handle_key(key) else {
                panic!("ignored {key:?}")
            };
            requests
        }

        let requests = drill.open_site("site".into(), Some("site-1".into()), "Floor 1".into());
        apply(&mut drill, &server, window, requests).await;
        press(&mut drill, KeyCode::Char('2'));
        let requests = press(&mut drill, KeyCode::Enter);
        apply(&mut drill, &server, window, requests).await;
        assert!(matches!(drill.stack.last(), Some(Panel::Issue(p))
            if p.detail.as_ref().and_then(|d| d.as_ref().ok()).unwrap().suggested_actions[0].message.as_deref() == Some("Review CPU history")));

        let requests = press(&mut drill, KeyCode::Char('d'));
        apply(&mut drill, &server, window, requests).await;
        assert!(
            matches!(drill.stack.last(), Some(Panel::Device(p)) if p.device.name.as_deref() == Some("switch-1"))
        );
        let requests = press(&mut drill, KeyCode::Enter);
        apply(&mut drill, &server, window, requests).await;
        press(&mut drill, KeyCode::Esc);
        let requests = press(&mut drill, KeyCode::Char('t'));
        apply(&mut drill, &server, window, requests).await;
        assert!(matches!(drill.stack.last(), Some(Panel::Triage(p))
            if p.data.as_ref().unwrap().interfaces.as_ref().unwrap()[0].rx_error == Some(5.0)));

        let mut issues = DrillDown::default();
        let requests = issues.open_issues();
        apply(&mut issues, &server, window, requests).await;
        assert!(
            matches!(issues.stack.last(), Some(Panel::Issues(p)) if p.rows.selected() == Some(0))
        );

        let requests = by_path(&server.requests());
        assert!(
            requests
                .values()
                .flatten()
                .all(|req| req.method == "GET" && req.headers["x-auth-token"] == "mock-token")
        );
        let issue_queries = &requests["/dna/data/api/v1/assuranceIssues"];
        assert_eq!(issue_queries[0].param("siteHierarchyId"), Some("*site-1*"));
        assert_eq!(issue_queries[1].param("networkDeviceId"), Some(DEVICE));
        assert_eq!(issue_queries[2].param("networkDeviceId"), None);
        assert_eq!(issue_queries[2].param("siteHierarchyId"), None);
        for query in issue_queries {
            assert_eq!(query.param("startTime"), Some("1000"));
            assert_eq!(query.param("endTime"), Some("2000"));
            assert_eq!(query.param("status"), Some("active"));
        }
        let details = &requests["/dna/data/api/v1/assuranceIssues/issue-1"];
        assert_eq!(details.len(), 2);
        assert!(details.iter().all(|req| req.query.is_empty()));
        assert_eq!(
            requests[DEVICE_PATH][0].params("view"),
            ["configuration", "metrics"]
        );
        let interfaces = &requests["/dna/data/api/v1/interfaces"][0];
        assert_eq!(interfaces.param("networkDeviceId"), Some(DEVICE));
        assert_eq!(interfaces.params("view"), ["configuration", "statistics"]);
    }

    #[test]
    fn navigates_site_device_issue_and_back() {
        let mut drill = DrillDown::default();
        let requests = drill.open_site("k".into(), Some("site-1".into()), "Floor 1".into());
        let ids: Vec<u64> = requests
            .iter()
            .map(|r| match r {
                Request::SiteIssues { panel, site_id }
                | Request::SiteDevices { panel, site_id } => {
                    assert_eq!(site_id, "site-1");
                    *panel
                }
                _ => panic!("unexpected request"),
            })
            .collect();
        assert_eq!(ids.len(), 2);

        // A reply for an older request is ignored.
        drill.apply(ids[0] + 100, Reply::Issues(Ok(vec![issue("stale")])));
        assert!(drill.site().unwrap().issues.is_none());

        let device: AssuranceDevice =
            serde_json::from_value(serde_json::json!({"id": "dev-1", "name": "sw1"})).unwrap();
        drill.apply(ids[0], Reply::Issues(Ok(vec![issue("a"), issue("b")])));
        drill.apply(ids[1], Reply::Devices(Ok(vec![device])));

        // Devices tab, open the device: it asks for that device's issues.
        drill.handle_key(KeyCode::Char('3'));
        let Outcome::Handled(requests) = drill.handle_key(KeyCode::Enter) else {
            panic!("enter ignored")
        };
        let panel = match requests.as_slice() {
            [Request::DeviceIssues { panel, device_id }] if device_id == "dev-1" => *panel,
            _ => panic!("expected one device issue request"),
        };
        drill.apply(panel, Reply::Issues(Ok(vec![issue("c")])));
        drill.handle_key(KeyCode::Enter);
        assert!(
            matches!(drill.stack.last(), Some(Panel::Issue(p)) if p.issue.issue_id.as_deref() == Some("c"))
        );

        // Esc walks back to the site, which still has the second issue selectable.
        drill.handle_key(KeyCode::Esc);
        drill.handle_key(KeyCode::Esc);
        assert_eq!(drill.stack.len(), 1);
        drill.handle_key(KeyCode::Char('2'));
        drill.handle_key(KeyCode::Down);
        drill.handle_key(KeyCode::Enter);
        assert!(
            matches!(drill.stack.last(), Some(Panel::Issue(p)) if p.issue.issue_id.as_deref() == Some("b"))
        );
        drill.handle_key(KeyCode::Esc);
        drill.handle_key(KeyCode::Esc);
        assert!(!drill.is_open());
        assert!(matches!(drill.handle_key(KeyCode::Esc), Outcome::Ignored));
    }
}
