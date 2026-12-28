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

use std::time::Duration;

use super::apconfig::{self, ApAction, ApPanel, ApResult, ApTarget};
use super::common::{centered, scroll_key};
use super::issuedetail::{self, IssueSort};
use super::triage::{self, Target, TriageAction, TriagePanel};
use crate::api::assurance::{
    TimeWindow, format_opt_ms,
    issues::{AssuranceIssue, IssueQuery, IssueStatus, get_issue, search_issues},
    networkdevices::{AssuranceDevice, MAX_SITE_DEVICES, get_device_metrics, list_site_devices},
    truncate,
};
use crate::api::commandrunner::{CommandOutput, run_read_commands};
use crate::{api::authentication::auth::Token, app::config::Config};
use serde_json::Value;

/// How often and how long to follow Command Runner and AP configuration tasks.
const TASK_POLL: Duration = Duration::from_secs(3);
const COMMAND_WAIT: Duration = Duration::from_secs(180);
const AP_TASK_WAIT: Duration = Duration::from_secs(120);
use reqwest::Client;

pub type Loaded<T> = std::result::Result<T, String>;

/// Most issues fetched for one site or device.
pub const ISSUE_LIMIT: usize = 5000;

/// Background work a view needs; the dashboard runs it and replies with `Loaded`.
pub enum Request {
    SiteIssues {
        panel: u64,
        site_id: String,
    },
    SiteDevices {
        panel: u64,
        site_id: String,
    },
    DeviceIssues {
        panel: u64,
        device_id: String,
    },
    AllIssues {
        panel: u64,
    },
    IssueDetail {
        panel: u64,
        issue_id: String,
    },
    DeviceDetail {
        panel: u64,
        device_id: String,
    },
    ApLoad {
        panel: u64,
        device_id: String,
    },
    ApSubmit {
        panel: u64,
        payload: Value,
    },
    TriagePrepare {
        panel: u64,
        device_id: String,
    },
    RunCommands {
        panel: u64,
        runner_id: String,
        commands: Vec<String>,
    },
}

pub enum Reply {
    Issues(Loaded<Vec<AssuranceIssue>>),
    Devices(Loaded<Vec<AssuranceDevice>>),
    Issue(Loaded<Box<AssuranceIssue>>),
    Device(Loaded<Box<AssuranceDevice>>),
    ApTarget(Loaded<Box<ApTarget>>),
    ApResult(Box<ApResult>),
    TriageTarget(Loaded<Target>),
    Output(Loaded<Vec<CommandOutput>>),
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
            Self::ApLoad { panel, device_id } => (
                panel,
                Reply::ApTarget(
                    apconfig::load_target(client, config, token, &device_id)
                        .await
                        .map(Box::new)
                        .map_err(error),
                ),
            ),
            Self::ApSubmit { panel, payload } => (
                panel,
                Reply::ApResult(Box::new(
                    apconfig::submit(client, config, token, &payload, TASK_POLL, AP_TASK_WAIT)
                        .await,
                )),
            ),
            Self::TriagePrepare { panel, device_id } => (
                panel,
                Reply::TriageTarget(
                    triage::prepare(client, config, token, &device_id)
                        .await
                        .map_err(error),
                ),
            ),
            Self::RunCommands {
                panel,
                runner_id,
                commands,
            } => (
                panel,
                Reply::Output(
                    run_read_commands(
                        client,
                        config,
                        token,
                        &runner_id,
                        &commands,
                        TASK_POLL,
                        COMMAND_WAIT,
                    )
                    .await
                    .map_err(error),
                ),
            ),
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
    /// Show every attribute under its Catalyst Center key instead of the labelled view.
    raw: bool,
    scroll: u16,
}

pub struct IssueList {
    id: u64,
    issues: Option<Loaded<Vec<AssuranceIssue>>>,
    rows: TableState,
}

pub enum Panel {
    Site(SitePanel),
    Device(DevicePanel),
    Issue(IssuePanel),
    Issues(IssueList),
    Triage(Box<TriagePanel>),
    ApConfig(Box<ApPanel>),
}

impl Panel {
    fn title(&self) -> String {
        match self {
            Panel::Site(p) => p.title.clone(),
            Panel::Device(p) => p.device.name.clone().unwrap_or_else(|| "Device".into()),
            Panel::Issue(p) => truncate(p.issue.title(), 40),
            Panel::Issues(p) => count_label("Active issues", &p.issues, ISSUE_LIMIT)
                .trim()
                .to_string(),
            Panel::Triage(p) => format!("Run commands: {}", p.name),
            Panel::ApConfig(p) => format!("Configure {}", p.name),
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
    /// Order of every issue list; shared so it survives moving between views.
    sort: IssueSort,
}

/// Sort a loaded issue list, keeping the same issue selected.
fn sort_issues(
    sort: IssueSort,
    issues: &mut Option<Loaded<Vec<AssuranceIssue>>>,
    rows: &mut TableState,
) {
    let Some(Ok(list)) = issues else { return };
    let current = rows
        .selected()
        .and_then(|i| list.get(i))
        .and_then(|i| i.issue_id.clone());
    sort.apply(list);
    let index = current
        .and_then(|id| list.iter().position(|i| i.issue_id.as_deref() == Some(&id)))
        .unwrap_or(0);
    rows.select((!list.is_empty()).then_some(index));
}

fn store_issues(
    sort: IssueSort,
    slot: &mut Option<Loaded<Vec<AssuranceIssue>>>,
    rows: &mut TableState,
    result: Loaded<Vec<AssuranceIssue>>,
) {
    *slot = Some(result);
    rows.select(None);
    sort_issues(sort, slot, rows);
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
    fn cycle_sort(&mut self) {
        self.sort = self.sort.next();
        for panel in &mut self.stack {
            match panel {
                Panel::Site(p) => sort_issues(self.sort, &mut p.issues, &mut p.issue_rows),
                Panel::Device(p) => sort_issues(self.sort, &mut p.issues, &mut p.rows),
                Panel::Issues(p) => sort_issues(self.sort, &mut p.issues, &mut p.rows),
                _ => {}
            }
        }
    }

    pub fn open_issues(&mut self) -> Vec<Request> {
        self.stack.push(Panel::Issues(IssueList {
            id: 0,
            issues: None,
            rows: TableState::default(),
        }));
        self.reload()
    }

    /// Open a device by inventory UUID, as if it had been picked from a site.
    pub fn open_device(&mut self, device_id: &str) -> Vec<Request> {
        self.stack.push(linked_device(device_id));
        self.reload()
    }

    /// True while the top view takes typed text, so `q` and other shortcuts must not fire.
    pub fn captures_text(&self) -> bool {
        match self.stack.last() {
            Some(Panel::ApConfig(p)) => p.captures_text(),
            Some(Panel::Triage(p)) => p.captures_text(),
            _ => false,
        }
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
                p.reset();
                vec![Request::TriagePrepare {
                    panel: id,
                    device_id: p.device_id.clone(),
                }]
            }
            Some(Panel::ApConfig(p)) => {
                p.id = id;
                p.reset();
                vec![Request::ApLoad {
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
            Panel::ApConfig(p) => p.id == panel,
        }) else {
            return;
        };
        let sort = self.sort;
        match (view, reply) {
            (Panel::Site(p), Reply::Issues(result)) => {
                store_issues(sort, &mut p.issues, &mut p.issue_rows, result);
            }
            (Panel::Site(p), Reply::Devices(result)) => {
                select_first(&mut p.device_rows, result.as_ref().map_or(0, Vec::len));
                p.devices = Some(result);
            }
            (Panel::Device(p), Reply::Issues(result)) => {
                store_issues(sort, &mut p.issues, &mut p.rows, result);
            }
            (Panel::Device(p), Reply::Device(result)) => {
                p.detail_status = Some(result.map(|d| p.device = d));
            }
            (Panel::Issue(p), Reply::Issue(result)) => {
                p.detail = Some(result);
                p.notice = None;
            }
            (Panel::Issues(p), Reply::Issues(result)) => {
                store_issues(sort, &mut p.issues, &mut p.rows, result);
            }
            (Panel::Triage(p), Reply::TriageTarget(target)) => p.set_target(target),
            (Panel::Triage(p), Reply::Output(output)) => p.set_output(output),
            (Panel::ApConfig(p), Reply::ApTarget(target)) => p.target = Some(target.map(|t| *t)),
            (Panel::ApConfig(p), Reply::ApResult(result)) => {
                p.stage = apconfig::Stage::Done(*result);
            }
            _ => {}
        }
    }

    pub fn handle_key(&mut self, code: KeyCode) -> Outcome {
        let Some(top) = self.stack.last_mut() else {
            return Outcome::Ignored;
        };
        let mut open: Option<Panel> = None;
        let mut resort = false;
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
                    KeyCode::Char('s') if p.tab == SiteTab::Issues => resort = true,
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
                    KeyCode::Char('s') => resort = true,
                    KeyCode::Char('t') => {
                        open = p
                            .lookup
                            .clone()
                            .or_else(|| p.device.id.clone())
                            .map(|id| triage_panel(id, device_title(&p.device), Vec::new()));
                    }
                    KeyCode::Char('c') if is_ap(&p.device) => {
                        open = p.lookup.clone().or_else(|| p.device.id.clone()).map(|id| {
                            Panel::ApConfig(Box::new(ApPanel::new(id, device_title(&p.device))))
                        });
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
                KeyCode::Char('a') => {
                    p.raw = !p.raw;
                    p.scroll = 0;
                }
                KeyCode::Char('t') => {
                    let issue = p
                        .detail
                        .as_ref()
                        .and_then(|r| r.as_ref().ok())
                        .map_or(&*p.issue, |d| &**d);
                    if let Some(device_id) = issue.affected_device_id() {
                        let name = issuedetail::sections(issue)
                            .into_iter()
                            .flat_map(|(_, e)| e)
                            .find(|(label, _)| label == "Name")
                            .map_or_else(|| device_id.to_string(), |(_, v)| v);
                        open = Some(triage_panel(
                            device_id.to_string(),
                            name,
                            suggested_commands(issue),
                        ));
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
                    KeyCode::Char('s') => resort = true,
                    _ => return self.common_key(code),
                }
            }
            Panel::Triage(p) => match p.handle_key(code) {
                TriageAction::Handled => {}
                TriageAction::Back => return self.pop(),
                TriageAction::Unhandled => return self.common_key(code),
                TriageAction::Run {
                    runner_id,
                    commands,
                } => {
                    return Outcome::Handled(vec![Request::RunCommands {
                        panel: p.id,
                        runner_id,
                        commands,
                    }]);
                }
            },
            Panel::ApConfig(p) => match p.handle_key(code) {
                ApAction::Handled => {}
                ApAction::Back => return self.pop(),
                ApAction::Unhandled => return self.common_key(code),
                ApAction::Submit(payload) => {
                    return Outcome::Handled(vec![Request::ApSubmit {
                        panel: p.id,
                        payload,
                    }]);
                }
            },
        }
        if resort {
            self.cycle_sort();
        }
        let Some(panel) = open else {
            return Outcome::Handled(Vec::new());
        };
        self.stack.push(panel);
        Outcome::Handled(self.reload())
    }

    fn pop(&mut self) -> Outcome {
        self.stack.pop();
        Outcome::Handled(Vec::new())
    }

    fn common_key(&mut self, code: KeyCode) -> Outcome {
        match code {
            KeyCode::Esc | KeyCode::Backspace => self.pop(),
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
        let sort = format!("s: sort ({})", self.sort.label());
        let hint: String = match top {
            Panel::Site(p) => {
                render_site(frame, body, p, site_health);
                match p.tab {
                    SiteTab::Health => {
                        "Tab/←→: issues, devices | r: reload | Esc: back | q: quit".into()
                    }
                    SiteTab::Issues => format!(
                        "Tab/←→: switch list | ↑↓: select | Enter: details | {sort} | r: reload | Esc: back"
                    ),
                    SiteTab::Devices => {
                        "Tab/←→: switch list | ↑↓: select | Enter: details | r: reload | Esc: back"
                            .into()
                    }
                }
            }
            Panel::Device(p) => {
                render_device(frame, body, p);
                let configure = if is_ap(&p.device) {
                    " | c: configure AP"
                } else {
                    ""
                };
                format!(
                    "↑↓: select | Enter: issue | {sort} | t: run commands{configure} | r: reload | Esc: back"
                )
            }
            Panel::Issue(p) => {
                render_issue(frame, body, p);
                format!(
                    "↑↓/PgUp/PgDn: scroll | d: device | t: run commands | a: {} | r: reload | Esc: back",
                    if p.raw {
                        "labelled view"
                    } else {
                        "all raw attributes"
                    }
                )
            }
            Panel::Issues(p) => {
                match list_status(&p.issues, "No active issues in this time range.") {
                    Some(status) => frame.render_widget(Paragraph::new(status), body),
                    None => render_issue_table(frame, body, &p.issues, &mut p.rows),
                }
                format!("↑↓: select | Enter: issue details | {sort} | r: reload | q: quit")
            }
            Panel::Triage(p) => {
                p.render(frame, body);
                p.hint().into()
            }
            Panel::ApConfig(p) => {
                p.render(frame, body);
                p.hint().into()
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
        raw: false,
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

fn triage_panel(device_id: String, name: String, suggested: Vec<String>) -> Panel {
    Panel::Triage(Box::new(TriagePanel::new(device_id, name, suggested)))
}

fn device_title(device: &AssuranceDevice) -> String {
    device
        .name
        .clone()
        .or_else(|| device.id.clone())
        .unwrap_or_else(|| "device".into())
}

fn is_ap(device: &AssuranceDevice) -> bool {
    device.device_family.as_deref() == Some("Unified AP")
}

/// Command Runner steps from the issue's suggested actions, in order and without repeats.
fn suggested_commands(issue: &AssuranceIssue) -> Vec<String> {
    let mut commands: Vec<String> = Vec::new();
    for step in issue.suggested_actions.iter().flat_map(|a| &a.steps) {
        let runner = step
            .step_type
            .as_deref()
            .is_none_or(|t| t.to_ascii_lowercase().contains("command"));
        if let Some(command) = step
            .command
            .as_deref()
            .map(str::trim)
            .filter(|c| !c.is_empty())
            && runner
            && !commands.iter().any(|c| c == command)
        {
            commands.push(command.to_string());
        }
    }
    commands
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

fn issue_lines(issue: &AssuranceIssue, raw: bool) -> Vec<Line<'static>> {
    let field = |label: &str, value: String| {
        Line::from(vec![
            Span::styled(format!("{label:<17} "), Style::default().fg(Color::Gray)),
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
            format!(
                "{} {}",
                issuedetail::humanize_value(&text(&issue.entity_type)),
                text(&issue.entity_id)
            ),
        ),
    ];
    if let Some(t) = issue.device_type.as_deref().filter(|t| !t.is_empty()) {
        lines.push(field("Device type", t.to_string()));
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
    if raw {
        lines.extend([
            Line::raw(""),
            heading("Raw attributes (Catalyst Center keys)"),
        ]);
        for (key, value) in issuedetail::raw_attributes(issue) {
            let value = value
                .as_str()
                .map_or_else(|| value.to_string(), str::to_string);
            lines.push(field(&key, value));
        }
    } else {
        for (section, entries) in issuedetail::sections(issue) {
            lines.extend([Line::raw(""), heading(section)]);
            for (label, value) in entries {
                lines.push(field(&label, value));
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
    lines.extend(issue_lines(issue, p.raw));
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
    use serde_json::{Value, json};

    fn issue(id: &str) -> AssuranceIssue {
        serde_json::from_value(serde_json::json!({"issueId": id, "name": id})).unwrap()
    }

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

    fn type_text(drill: &mut DrillDown, text: &str) {
        for c in text.chars() {
            press(drill, KeyCode::Char(c));
        }
    }

    /// Draw the top view at a roomy and a cramped size; rendering must never panic.
    fn render_all_sizes(drill: &mut DrillDown) -> String {
        use ratatui::{Terminal, backend::TestBackend};
        let mut screen = String::new();
        for (width, height) in [(140, 40), (50, 10), (20, 5)] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal
                .draw(|frame| drill.render(frame, Vec::new()))
                .unwrap();
            if width == 140 {
                let buffer = terminal.backend().buffer();
                for y in 0..height {
                    for x in 0..width {
                        screen.push_str(buffer[(x, y)].symbol());
                    }
                    screen.push('\n');
                }
            }
        }
        screen
    }

    const WINDOW: TimeWindow = TimeWindow {
        start_time: 1000,
        end_time: 2000,
    };

    #[tokio::test]
    async fn traces_an_issue_to_its_device_and_runs_suggested_commands() {
        const DEVICE: &str = "c30cd70d-6665-4985-b27c-0f2e3c00edd1";
        let server = MockServer::start(|req| {
            let wrap = |v: Value| (200, json!({"response": v}).to_string());
            match (req.method.as_str(), req.path.as_str()) {
                (_, "/dna/data/api/v1/assuranceIssues") => {
                    wrap(json!([{"issueId":"issue-1","name":"High CPU"}]))
                }
                (_, "/dna/data/api/v1/assuranceIssues/issue-1") => wrap(json!({
                    "issueId":"issue-1", "summary":"CPU threshold exceeded",
                    "entityType":"network device", "entityId": DEVICE,
                    "additionalAttributes":[{"key":"nwDeviceName","value":"switch-1"}],
                    "suggestedActions":[{"message":"Check the CPU history", "steps":[
                        {"command":"show proc cpu history","stepType":"command-Runner","entityId":DEVICE}
                    ]}]
                })),
                (_, "/dna/data/api/v1/networkDevices") => {
                    wrap(json!([{"id":DEVICE,"name":"switch-1"}]))
                }
                (_, p) if p == format!("/dna/data/api/v1/networkDevices/{DEVICE}") => wrap(json!({
                    "id":DEVICE,"name":"switch-1","deviceFamily":"Switches and Hubs",
                    "metricsDetails":{"cpuUtilization":95}
                })),
                (_, p) if p == format!("/dna/intent/api/v1/network-device/{DEVICE}") => wrap(
                    json!({"id":DEVICE,"hostname":"switch-1","family":"Switches and Hubs"}),
                ),
                ("POST", "/dna/intent/api/v1/network-device-poller/cli/read-request") => {
                    wrap(json!({"taskId":"cr-1","url":"/api/v1/task/cr-1"}))
                }
                (_, "/dna/intent/api/v1/task/cr-1") => {
                    wrap(json!({"id":"cr-1","progress":"{\"fileId\":\"file-1\"}"}))
                }
                (_, "/dna/intent/api/v1/file/file-1") => (
                    200,
                    json!([{"deviceUuid": DEVICE, "commandResponses": {
                        "SUCCESS": {"show proc cpu history": "CPU% per second (last 60 seconds)"},
                        "FAILURE": {}, "BLACKLISTED": {}
                    }}])
                    .to_string(),
                ),
                _ => (404, "{}".into()),
            }
        })
        .await;
        let mut drill = DrillDown::default();

        let requests = drill.open_site("site".into(), Some("site-1".into()), "Floor 1".into());
        apply(&mut drill, &server, WINDOW, requests).await;
        press(&mut drill, KeyCode::Char('2'));
        let requests = press(&mut drill, KeyCode::Enter);
        apply(&mut drill, &server, WINDOW, requests).await;
        assert!(
            matches!(drill.stack.last(), Some(Panel::Issue(p)) if p.detail.as_ref().is_some_and(Result::is_ok))
        );

        // From the issue, run its suggested command on the affected device.
        let requests = press(&mut drill, KeyCode::Char('t'));
        apply(&mut drill, &server, WINDOW, requests).await;
        let Some(Panel::Triage(triage)) = drill.stack.last() else {
            panic!("expected the command view")
        };
        assert_eq!(triage.name, "switch-1");
        let requests = press(&mut drill, KeyCode::Enter);
        let [Request::RunCommands { commands, .. }] = requests.as_slice() else {
            panic!("expected one command run")
        };
        // Only the suggested command is preselected; presets stay opt-in.
        assert_eq!(commands, &["show proc cpu history"]);
        apply(&mut drill, &server, WINDOW, requests).await;
        let Some(Panel::Triage(triage)) = drill.stack.last() else {
            panic!("expected the command view")
        };
        let Some(triage::RunState::Done(Ok(outputs))) = &triage.run else {
            panic!("expected command output")
        };
        assert_eq!(outputs[0].status, "SUCCESS");
        assert!(outputs[0].output.contains("CPU%"));
        let screen = render_all_sizes(&mut drill);
        assert!(screen.contains("$ show proc cpu history"), "{screen}");

        // Back to the issue, then open its device; it offers commands but not AP configuration.
        press(&mut drill, KeyCode::Esc);
        press(&mut drill, KeyCode::Esc);
        let requests = press(&mut drill, KeyCode::Char('d'));
        apply(&mut drill, &server, WINDOW, requests).await;
        assert!(
            matches!(drill.stack.last(), Some(Panel::Device(p)) if p.device.name.as_deref() == Some("switch-1"))
        );
        assert!(matches!(
            drill.handle_key(KeyCode::Char('c')),
            Outcome::Ignored
        ));
        assert!(matches!(drill.stack.last(), Some(Panel::Device(_))));

        let mut issues = DrillDown::default();
        let requests = issues.open_issues();
        apply(&mut issues, &server, WINDOW, requests).await;
        assert!(
            matches!(issues.stack.last(), Some(Panel::Issues(p)) if p.rows.selected() == Some(0))
        );

        let requests = by_path(&server.requests());
        assert!(
            server
                .requests()
                .iter()
                .all(|req| req.headers["x-auth-token"] == "mock-token")
        );
        let issue_queries = &requests["/dna/data/api/v1/assuranceIssues"];
        assert_eq!(issue_queries[0].param("siteHierarchyId"), Some("*site-1*"));
        assert_eq!(issue_queries[1].param("networkDeviceId"), Some(DEVICE));
        assert_eq!(issue_queries[2].param("networkDeviceId"), None);
        for query in issue_queries {
            assert_eq!(query.param("startTime"), Some("1000"));
            assert_eq!(query.param("endTime"), Some("2000"));
            assert_eq!(query.param("status"), Some("active"));
        }
        let run = &requests["/dna/intent/api/v1/network-device-poller/cli/read-request"];
        assert_eq!(run.len(), 1);
        assert_eq!(run[0].method, "POST");
        assert_eq!(run[0].body["commands"], json!(["show proc cpu history"]));
        assert_eq!(run[0].body["deviceUuids"], json!([DEVICE]));
    }

    #[tokio::test]
    async fn configures_an_ap_from_its_device_view() {
        const AP: &str = "ccc9bcbc-635c-4d83-aa89-eac504739f78";
        let server = MockServer::start(|req| {
            let wrap = |v: Value| (200, json!({"response": v}).to_string());
            match (req.method.as_str(), req.path.as_str()) {
                (_, p) if p == format!("/dna/data/api/v1/networkDevices/{AP}") => {
                    wrap(json!({"id":AP,"name":"TVC-04-AP117","deviceFamily":"Unified AP"}))
                }
                (_, "/dna/data/api/v1/assuranceIssues") => wrap(json!([])),
                (_, p) if p == format!("/dna/intent/api/v1/network-device/{AP}") => wrap(json!({
                    "id":AP, "hostname":"TVC-04-AP117", "family":"Unified AP",
                    "apEthernetMacAddress":"dc:8c:37:80:a4:20"
                })),
                ("GET", "/dna/intent/api/v1/wireless/accesspoint-configuration/summary") => (
                    200,
                    json!({"apName":"TVC-04-AP117","adminStatus":"Enabled","apMode":"Local",
                        "ledStatus":"Enabled","primaryControllerName":"wlc-1",
                        "primaryIpAddress":"10.96.255.20",
                        "radioDTOs":[{"ifType":2,"adminStatus":"Enabled","channelNumber":36,
                            "channelAssignmentMode":"Global","powerlevel":3,
                            "powerAssignmentMode":"Global","cleanAirSI":"Enabled"}]})
                    .to_string(),
                ),
                ("POST", "/dna/intent/api/v2/wireless/accesspoint-configuration") => {
                    wrap(json!({"taskId":"ap-task"}))
                }
                (_, "/dna/intent/api/v1/task/ap-task") => {
                    wrap(json!({"id":"ap-task","isError":false,"endTime":5,"progress":"done"}))
                }
                _ => (404, "{}".into()),
            }
        })
        .await;
        let mut drill = DrillDown::default();
        let requests = drill.open_device(AP);
        apply(&mut drill, &server, WINDOW, requests).await;

        let requests = press(&mut drill, KeyCode::Char('c'));
        apply(&mut drill, &server, WINDOW, requests).await;
        let Some(Panel::ApConfig(ap)) = drill.stack.last() else {
            panic!("expected AP configuration")
        };
        let target = ap.target.as_ref().unwrap().as_ref().unwrap();
        assert_eq!(target.ethernet_mac, "dc:8c:37:80:a4:20");
        assert_eq!(target.current[7], "wlc-1,10.96.255.20");
        assert_eq!(
            target.current[14],
            "admin enabled · channel 36 (global) · power 3 (global)"
        );
        assert!(drill.captures_text());
        let screen = render_all_sizes(&mut drill);
        assert!(screen.contains("Primary controller"), "{screen}");
        assert!(screen.contains("wlc-1,10.96.255.20"), "{screen}");

        // Typing `q` and `r` edits the form instead of quitting or reloading.
        type_text(&mut drill, "TVC-04-AP117-rq");
        for _ in 0..4 {
            press(&mut drill, KeyCode::Down);
        }
        type_text(&mut drill, "off");
        assert!(press(&mut drill, KeyCode::Enter).is_empty());
        assert!(!drill.captures_text());
        let requests = press(&mut drill, KeyCode::F(8));
        apply(&mut drill, &server, WINDOW, requests).await;
        let screen = render_all_sizes(&mut drill);
        assert!(screen.contains("Completed"), "{screen}");
        let Some(Panel::ApConfig(ap)) = drill.stack.last() else {
            panic!("expected AP configuration")
        };
        let apconfig::Stage::Done(result) = &ap.stage else {
            panic!("expected a finished submission")
        };
        assert_eq!(result.task_id.as_deref(), Ok("ap-task"));
        assert!(matches!(&result.status, Some(Ok(task)) if task.end_time == Some(5)));

        let requests = by_path(&server.requests());
        let summary = &requests["/dna/intent/api/v1/wireless/accesspoint-configuration/summary"][0];
        assert_eq!(summary.param("key"), Some("dc:8c:37:80:a4:20"));
        let submitted = &requests["/dna/intent/api/v2/wireless/accesspoint-configuration"];
        assert_eq!(submitted.len(), 1);
        assert_eq!(
            submitted[0].body,
            json!({
                "apList": [{"macAddress":"dc:8c:37:80:a4:20","apName":"TVC-04-AP117",
                            "apNameNew":"TVC-04-AP117-rq"}],
                "radioConfigurations": [],
                "configureLedStatus": true, "ledStatus": false
            })
        );
    }

    #[test]
    fn sort_key_reorders_issue_lists_and_keeps_the_selection() {
        let mk = |id: &str, pri: &str, site: &str, at: i64| -> AssuranceIssue {
            serde_json::from_value(json!({"issueId": id, "priority": pri,
                "siteHierarchy": site, "mostRecentOccurredTime": at}))
            .unwrap()
        };
        let mut drill = DrillDown::default();
        let Request::AllIssues { panel } = drill.open_issues().remove(0) else {
            panic!("expected issue list request")
        };
        drill.apply(
            panel,
            Reply::Issues(Ok(vec![
                mk("old-p1", "P1", "Global/B", 10),
                mk("new-p3", "P3", "Global/A", 30),
                mk("mid-p2", "P2", "Global/C", 20),
            ])),
        );
        let order = |drill: &DrillDown| match drill.stack.last() {
            Some(Panel::Issues(p)) => {
                let issues = p.issues.as_ref().unwrap().as_ref().unwrap();
                let ids: Vec<_> = issues.iter().map(|i| i.issue_id.clone().unwrap()).collect();
                (
                    ids,
                    issues[p.rows.selected().unwrap()].issue_id.clone().unwrap(),
                )
            }
            _ => panic!("issue list closed"),
        };
        assert_eq!(order(&drill).0, ["new-p3", "mid-p2", "old-p1"]);
        drill.handle_key(KeyCode::Down);
        assert_eq!(order(&drill).1, "mid-p2");

        drill.handle_key(KeyCode::Char('s'));
        assert_eq!(
            order(&drill),
            (
                vec!["old-p1".into(), "mid-p2".into(), "new-p3".into()],
                "mid-p2".into()
            )
        );
        drill.handle_key(KeyCode::Char('s'));
        assert_eq!(
            order(&drill),
            (
                vec!["new-p3".into(), "old-p1".into(), "mid-p2".into()],
                "mid-p2".into()
            )
        );
        drill.handle_key(KeyCode::Char('s'));
        assert_eq!(order(&drill).0, ["new-p3", "mid-p2", "old-p1"]);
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
