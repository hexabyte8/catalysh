// src/tui/drilldown.rs
// Nested views opened from the health dashboard: a site's issues and devices, a device's
// health and issues, and full issue details. Views form a stack; Esc goes back one level.

use crossterm::event::KeyCode;
use ratatui::{
    Frame,
    layout::{Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Paragraph, TableState, Tabs, Wrap},
};

use std::collections::HashSet;
use std::time::{Duration, Instant};

use super::apconfig::{self, ApAction, ApPanel, ApResult, ApTarget};
use super::assign::{self, AssignAction, AssignPanel, Batch};
use super::common::{centered, scroll_key};
use super::devicelist::{
    AssignTarget, Cached, INVENTORY_TTL, Inventory, InventoryPanel, Show, device_matches,
    load_inventory, render_devices,
};
use super::issuedetail::{self, IssueSort};
use super::issuelist::{Fetcher, IssueCache, IssueSlot, LiveViews};
use super::search::Search;
use super::triage::{self, Target, TriageAction, TriagePanel};
use crate::api::assurance::{
    TimeWindow, format_opt_ms,
    issues::{AssuranceIssue, IssueQuery, IssueStatus, get_issue, search_issues_with},
    networkdevices::{AssuranceDevice, MAX_SITE_DEVICES, get_device_metrics, list_site_devices},
    truncate,
};
use crate::api::commandrunner::{CommandOutput, run_read_commands};
use crate::api::sites::hierarchy::{SiteNode, get_site_nodes};
use crate::{api::authentication::auth::Token, app::config::Config};
use serde_json::Value;

/// How often and how long to follow Command Runner and AP configuration tasks.
const TASK_POLL: Duration = Duration::from_secs(3);
const COMMAND_WAIT: Duration = Duration::from_secs(180);
const AP_TASK_WAIT: Duration = Duration::from_secs(120);
const ASSIGN_WAIT: Duration = Duration::from_secs(120);
use reqwest::Client;

pub type Loaded<T> = std::result::Result<T, String>;

/// Background work a view needs; the dashboard runs it and replies with `Loaded`.
pub enum Request {
    SiteIssues {
        panel: u64,
        site_id: String,
        /// Skip the cache (the user asked to reload).
        fresh: bool,
    },
    SiteDevices {
        panel: u64,
        site_id: String,
    },
    DeviceIssues {
        panel: u64,
        device_id: String,
        fresh: bool,
    },
    AllIssues {
        panel: u64,
        fresh: bool,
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
    Inventory {
        panel: u64,
        /// Skip the cache (the user asked to reload).
        fresh: bool,
    },
    Sites {
        panel: u64,
    },
    Assign {
        panel: u64,
        device_ids: Vec<String>,
        site_id: String,
    },
}

pub enum Reply {
    /// A complete issue list, or why it could not be loaded.
    Issues(Loaded<Vec<AssuranceIssue>>),
    /// More issues for a list that is still loading, and the total if known.
    IssuesPage(Vec<AssuranceIssue>, Option<usize>),
    /// An issue list reused from the cache, and when it was loaded.
    CachedIssues(Instant, Vec<AssuranceIssue>),
    Devices(Loaded<Vec<AssuranceDevice>>),
    Issue(Loaded<Box<AssuranceIssue>>),
    Device(Loaded<Box<AssuranceDevice>>),
    ApTarget(Loaded<Box<ApTarget>>),
    ApResult(Box<ApResult>),
    TriageTarget(Loaded<Target>),
    Output(Loaded<Vec<CommandOutput>>),
    /// The device list, and when it was loaded if it came from the cache.
    Inventory(Loaded<Box<Inventory>>, Option<Instant>),
    /// More devices for a list that is still loading, and the total if known.
    InventoryPage(Vec<AssuranceDevice>, Option<usize>),
    Sites(Loaded<Vec<SiteNode>>),
    Assigned(Vec<Batch>),
    /// Latest status of a task the view is waiting for.
    TaskProgress(String, Option<String>),
}

impl Request {
    pub async fn fetch(
        self,
        client: &Client,
        config: &Config,
        token: &Token,
        window: TimeWindow,
        ctx: &Fetcher,
    ) -> (u64, Reply) {
        let error = |e| format!("{e:#}");
        let progress = |panel: u64, id: &str, task: &crate::api::task::Task| {
            (ctx.notify)(
                panel,
                Reply::TaskProgress(id.to_string(), task.progress.clone()),
            );
        };
        let issues = |panel: u64, fresh: bool, site: Option<String>, device: Option<String>| async move {
            let scope = match (&site, &device) {
                (Some(id), _) => format!("site:{id}"),
                (_, Some(id)) => format!("device:{id}"),
                _ => "all".to_string(),
            };
            let key = IssueCache::key(&scope, window);
            if !fresh && let Some((at, list)) = ctx.cache.get(&key) {
                return (panel, Reply::CachedIssues(at, list));
            }
            let query = IssueQuery {
                window: Some(window),
                statuses: vec![IssueStatus::Active],
                site_hierarchy_id: site.map(|id| format!("*{id}*")),
                network_device_id: device,
                // Every page Catalyst Center reports; issue lists are not capped.
                limit: usize::MAX,
                ..Default::default()
            };
            // Show pages as they arrive, and stop once the view is closed so an abandoned
            // site does not keep using the controller's rate limit.
            let result = search_issues_with(client, config, token, &query, |page, total| {
                if !ctx.live.contains(panel) {
                    return false;
                }
                (ctx.notify)(panel, Reply::IssuesPage(page.to_vec(), total));
                true
            })
            .await;
            if let Ok(list) = &result {
                ctx.cache.put(key, list.clone());
            }
            (panel, Reply::Issues(result.map_err(error)))
        };
        match self {
            Self::SiteIssues {
                panel,
                site_id,
                fresh,
            } => issues(panel, fresh, Some(site_id), None).await,
            Self::DeviceIssues {
                panel,
                device_id,
                fresh,
            } => issues(panel, fresh, None, Some(device_id)).await,
            Self::AllIssues { panel, fresh } => issues(panel, fresh, None, None).await,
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
                    apconfig::submit(
                        client,
                        config,
                        token,
                        &payload,
                        TASK_POLL,
                        AP_TASK_WAIT,
                        |id, task| progress(panel, id, task),
                    )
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
            Self::Inventory { panel, fresh } => {
                if !fresh && let Some((at, inv)) = ctx.devices.get(INVENTORY_TTL) {
                    return (panel, Reply::Inventory(Ok(Box::new(inv)), Some(at)));
                }
                let result = load_inventory(client, config, token, |page, total| {
                    if !ctx.live.contains(panel) {
                        return false;
                    }
                    (ctx.notify)(panel, Reply::InventoryPage(page.to_vec(), total));
                    true
                })
                .await;
                if let Ok(inv) = &result {
                    ctx.devices.put(inv.clone());
                }
                (
                    panel,
                    Reply::Inventory(result.map(Box::new).map_err(error), None),
                )
            }
            Self::Sites { panel } => {
                if let Some((_, sites)) = ctx.sites.get(INVENTORY_TTL) {
                    return (panel, Reply::Sites(Ok(sites)));
                }
                let result = get_site_nodes(client, config, token).await;
                if let Ok(sites) = &result {
                    ctx.sites.put(sites.clone());
                }
                (panel, Reply::Sites(result.map_err(error)))
            }
            Self::Assign {
                panel,
                device_ids,
                site_id,
            } => (
                panel,
                Reply::Assigned(
                    assign::assign(
                        client,
                        config,
                        token,
                        &device_ids,
                        &site_id,
                        (TASK_POLL, ASSIGN_WAIT),
                        |id, task| progress(panel, id, task),
                    )
                    .await,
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
    issues: IssueSlot,
    devices: Option<Loaded<Vec<AssuranceDevice>>>,
    device_rows: TableState,
    device_search: Search,
}

impl SitePanel {
    /// The site's devices that match the search.
    fn shown_devices(&self) -> Vec<&AssuranceDevice> {
        match &self.devices {
            Some(Ok(list)) => list
                .iter()
                .filter(|d| device_matches(&self.device_search, d))
                .collect(),
            _ => Vec::new(),
        }
    }
}

pub struct DevicePanel {
    id: u64,
    device: Box<AssuranceDevice>,
    lookup: Option<String>,
    detail_status: Option<Loaded<()>>,
    issues: IssueSlot,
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
    issues: IssueSlot,
}

pub enum Panel {
    Site(SitePanel),
    Device(DevicePanel),
    Issue(IssuePanel),
    Issues(IssueList),
    Triage(Box<TriagePanel>),
    ApConfig(Box<ApPanel>),
    Inventory(Box<InventoryPanel>),
    Assign(Box<AssignPanel>),
}

impl Panel {
    fn id(&self) -> u64 {
        match self {
            Panel::Site(p) => p.id,
            Panel::Device(p) => p.id,
            Panel::Issue(p) => p.id,
            Panel::Issues(p) => p.id,
            Panel::Triage(p) => p.id,
            Panel::ApConfig(p) => p.id,
            Panel::Inventory(p) => p.id,
            Panel::Assign(p) => p.id,
        }
    }

    fn title(&self) -> String {
        match self {
            Panel::Site(p) => p.title.clone(),
            Panel::Device(p) => p.device.name.clone().unwrap_or_else(|| "Device".into()),
            Panel::Issue(p) => truncate(p.issue.title(), 40),
            Panel::Issues(p) => p.issues.label("Active issues").trim().to_string(),
            Panel::Triage(p) => format!("Run commands: {}", p.name),
            Panel::ApConfig(p) => format!("Configure {}", p.name),
            Panel::Inventory(p) => p.title(),
            Panel::Assign(p) => p.title(),
        }
    }

    fn search(&self) -> Option<&Search> {
        match self {
            Panel::Site(p) => match p.tab {
                SiteTab::Issues => Some(&p.issues.search),
                SiteTab::Devices => Some(&p.device_search),
                SiteTab::Health => None,
            },
            Panel::Device(p) => Some(&p.issues.search),
            Panel::Issues(p) => Some(&p.issues.search),
            Panel::Inventory(p) => Some(&p.search),
            _ => None,
        }
    }

    fn search_mut(&mut self) -> Option<&mut Search> {
        match self {
            Panel::Site(p) => match p.tab {
                SiteTab::Issues => Some(&mut p.issues.search),
                SiteTab::Devices => Some(&mut p.device_search),
                SiteTab::Health => None,
            },
            Panel::Device(p) => Some(&mut p.issues.search),
            Panel::Issues(p) => Some(&mut p.issues.search),
            Panel::Inventory(p) => Some(&mut p.search),
            _ => None,
        }
    }

    /// The search changed: select the first matching row.
    fn refilter(&mut self) {
        match self {
            Panel::Site(p) if p.tab == SiteTab::Devices => {
                let len = p.shown_devices().len();
                select_first(&mut p.device_rows, len);
            }
            Panel::Site(p) => p.issues.refilter(),
            Panel::Device(p) => p.issues.refilter(),
            Panel::Issues(p) => p.issues.refilter(),
            Panel::Inventory(p) => p.refilter(),
            _ => {}
        }
    }

    /// Rows shown and total rows of the searchable list.
    fn counts(&self) -> (usize, usize) {
        match self {
            Panel::Site(p) if p.tab == SiteTab::Devices => {
                (p.shown_devices().len(), loaded_len(&p.devices))
            }
            Panel::Site(p) => (p.issues.len(), p.issues.items().len()),
            Panel::Device(p) => (p.issues.len(), p.issues.items().len()),
            Panel::Issues(p) => (p.issues.len(), p.issues.items().len()),
            Panel::Inventory(p) => (
                p.len(),
                match &p.data {
                    Some(Ok(inv)) => inv.devices.len(),
                    _ => 0,
                },
            ),
            _ => (0, 0),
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
    /// Views on screen, so background loads for closed views stop.
    live: LiveViews,
    cache: IssueCache,
    /// Device and site lists, so reopening or going back is instant.
    devices: Cached<Inventory>,
    sites: Cached<Vec<SiteNode>>,
    /// Time range of the issue lists, shown in the title.
    pub range_label: String,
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
                Panel::Site(p) => p.issues.sort(self.sort),
                Panel::Device(p) => p.issues.sort(self.sort),
                Panel::Issues(p) => p.issues.sort(self.sort),
                _ => {}
            }
        }
    }

    /// Context for running this view stack's requests; `notify` receives partial results.
    pub fn fetcher(&self, notify: impl Fn(u64, Reply) + Send + Sync + 'static) -> Fetcher {
        Fetcher {
            live: self.live.clone(),
            cache: self.cache.clone(),
            devices: self.devices.clone(),
            sites: self.sites.clone(),
            notify: std::sync::Arc::new(notify),
        }
    }

    /// Publish which views are open, so loads for any others stop.
    fn sync_live(&self) {
        self.live.set(self.stack.iter().map(Panel::id));
    }

    pub fn open_issues(&mut self) -> Vec<Request> {
        self.stack.push(Panel::Issues(IssueList {
            id: 0,
            issues: IssueSlot::default(),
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
            Some(Panel::Assign(p)) => p.captures_text(),
            Some(panel) => panel.search().is_some_and(|s| s.editing),
            None => false,
        }
    }

    /// Open the device inventory, optionally showing only devices without a site.
    pub fn open_inventory(&mut self, unassigned: bool) -> Vec<Request> {
        self.stack
            .push(Panel::Inventory(Box::new(InventoryPanel::new(
                if unassigned {
                    Show::Unassigned
                } else {
                    Show::All
                },
            ))));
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
            issues: IssueSlot::default(),
            devices: None,
            device_rows: TableState::default(),
            device_search: Search::default(),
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

    /// Load data for the top view, reusing cached issue lists.
    pub fn reload(&mut self) -> Vec<Request> {
        self.load(false)
    }

    /// Re-request data for the top view under a new id, so older replies are dropped and
    /// older loads stop. `fresh` skips the issue cache.
    fn load(&mut self, fresh: bool) -> Vec<Request> {
        let id = self.new_id();
        let requests = self.load_top(id, fresh);
        self.sync_live();
        requests
    }

    fn load_top(&mut self, id: u64, fresh: bool) -> Vec<Request> {
        match self.stack.last_mut() {
            Some(Panel::Site(p)) => {
                p.id = id;
                let Some(site_id) = p.site_id.clone() else {
                    p.issues.fail("This site has no id.");
                    p.devices = Some(Err("This site has no id.".into()));
                    return Vec::new();
                };
                p.issues.start();
                p.devices = None;
                vec![
                    Request::SiteIssues {
                        panel: id,
                        site_id: site_id.clone(),
                        fresh,
                    },
                    Request::SiteDevices { panel: id, site_id },
                ]
            }
            Some(Panel::Device(p)) => {
                p.id = id;
                match p.lookup.clone().or_else(|| p.device.id.clone()) {
                    Some(device_id) => {
                        p.issues.start();
                        let mut requests = vec![Request::DeviceIssues {
                            panel: id,
                            device_id: device_id.clone(),
                            fresh,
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
                        p.issues.fail("This device has no id.");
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
                p.issues.start();
                vec![Request::AllIssues { panel: id, fresh }]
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
            Some(Panel::Inventory(p)) => {
                p.id = id;
                p.start();
                vec![Request::Inventory { panel: id, fresh }]
            }
            Some(Panel::Assign(p)) => {
                p.id = id;
                p.reset();
                vec![Request::Sites { panel: id }]
            }
            _ => Vec::new(),
        }
    }

    /// Deliver a finished request to the view that asked for it, if it is still open.
    pub fn apply(&mut self, panel: u64, reply: Reply) {
        let Some(view) = self.stack.iter_mut().find(|v| v.id() == panel) else {
            return;
        };
        let sort = self.sort;
        let issues = match &mut *view {
            Panel::Site(p) => Some(&mut p.issues),
            Panel::Device(p) => Some(&mut p.issues),
            Panel::Issues(p) => Some(&mut p.issues),
            _ => None,
        };
        if let Some(slot) = issues {
            match reply {
                Reply::Issues(result) => return slot.finish(sort, result, None),
                Reply::IssuesPage(page, total) => return slot.page(sort, page, total),
                Reply::CachedIssues(at, list) => return slot.finish(sort, Ok(list), Some(at)),
                other => return self.apply_other(panel, other),
            }
        }
        self.apply_other(panel, reply);
    }

    fn apply_other(&mut self, panel: u64, reply: Reply) {
        let Some(view) = self.stack.iter_mut().find(|v| v.id() == panel) else {
            return;
        };
        match (view, reply) {
            (Panel::Site(p), Reply::Devices(result)) => {
                select_first(&mut p.device_rows, result.as_ref().map_or(0, Vec::len));
                p.devices = Some(result);
            }
            (Panel::Device(p), Reply::Device(result)) => {
                p.detail_status = Some(result.map(|d| p.device = d));
            }
            (Panel::Issue(p), Reply::Issue(result)) => {
                p.detail = Some(result);
                p.notice = None;
            }
            (Panel::Triage(p), Reply::TriageTarget(target)) => p.set_target(target),
            (Panel::Triage(p), Reply::Output(output)) => p.set_output(output),
            (Panel::ApConfig(p), Reply::ApTarget(target)) => p.target = Some(target.map(|t| *t)),
            (Panel::ApConfig(p), Reply::ApResult(result)) => {
                p.stage = apconfig::Stage::Done(*result);
            }
            (Panel::Inventory(p), Reply::Inventory(result, at)) => p.set(result.map(|i| *i), at),
            (Panel::Inventory(p), Reply::InventoryPage(devices, total)) => p.page(devices, total),
            (Panel::Assign(p), Reply::Sites(sites)) => p.set_sites(sites),
            (Panel::ApConfig(p), Reply::TaskProgress(id, progress)) => {
                if let apconfig::Stage::Submitting(waiting) = &mut p.stage {
                    waiting.update(id, progress);
                }
            }
            (Panel::Assign(p), Reply::TaskProgress(id, progress)) => {
                if let assign::Stage::Submitting(waiting) = &mut p.stage {
                    waiting.update(id, progress);
                }
            }
            (Panel::Assign(p), Reply::Assigned(batches)) => {
                p.stage = assign::Stage::Done(batches);
            }
            _ => {}
        }
    }

    pub fn handle_key(&mut self, code: KeyCode) -> Outcome {
        let Some(top) = self.stack.last_mut() else {
            return Outcome::Ignored;
        };
        if let Some(search) = top.search_mut() {
            if search.editing {
                if search.edit(code) {
                    top.refilter();
                }
                return Outcome::Handled(Vec::new());
            }
            match code {
                KeyCode::Char('/') => {
                    search.start();
                    return Outcome::Handled(Vec::new());
                }
                KeyCode::Esc if search.active() => {
                    search.clear();
                    top.refilter();
                    return Outcome::Handled(Vec::new());
                }
                _ => {}
            }
        }
        let mut open: Option<Panel> = None;
        let mut resort = false;
        match top {
            Panel::Site(p) => {
                let device_count = p.shown_devices().len();
                let (state, len) = match p.tab {
                    SiteTab::Issues => {
                        let len = p.issues.len();
                        (&mut p.issues.rows, len)
                    }
                    SiteTab::Devices => (&mut p.device_rows, device_count),
                    SiteTab::Health => (&mut p.issues.rows, 0),
                };
                match code {
                    KeyCode::Tab | KeyCode::Right | KeyCode::Char('l') => p.tab = p.tab.step(1),
                    KeyCode::BackTab | KeyCode::Left | KeyCode::Char('h') => p.tab = p.tab.step(-1),
                    KeyCode::Char('1') => p.tab = SiteTab::Health,
                    KeyCode::Char('2') | KeyCode::Char('i') => p.tab = SiteTab::Issues,
                    KeyCode::Char('3') | KeyCode::Char('d') => p.tab = SiteTab::Devices,
                    KeyCode::Char('s') if p.tab == SiteTab::Issues => resort = true,
                    KeyCode::Char('a') if p.tab == SiteTab::Devices => {
                        open = p
                            .device_rows
                            .selected()
                            .and_then(|i| p.shown_devices().get(i).copied())
                            .and_then(|d| AssignTarget::of(d, None))
                            .map(|t| Panel::Assign(Box::new(AssignPanel::new(vec![t]))));
                    }
                    KeyCode::Up | KeyCode::Char('k') => move_row(state, len, -1),
                    KeyCode::Down | KeyCode::Char('j') => move_row(state, len, 1),
                    KeyCode::PageUp => move_row(state, len, -10),
                    KeyCode::PageDown => move_row(state, len, 10),
                    KeyCode::Home => move_row(state, len, isize::MIN),
                    KeyCode::End => move_row(state, len, isize::MAX),
                    KeyCode::Enter => match p.tab {
                        SiteTab::Issues => {
                            open = p.issues.selected().map(issue_panel);
                        }
                        SiteTab::Devices => {
                            let shown = p.shown_devices();
                            open = p
                                .device_rows
                                .selected()
                                .and_then(|i| shown.get(i))
                                .map(|d| {
                                    Panel::Device(DevicePanel {
                                        id: 0,
                                        device: Box::new((*d).clone()),
                                        lookup: None,
                                        detail_status: None,
                                        issues: IssueSlot::default(),
                                    })
                                });
                        }
                        SiteTab::Health => {}
                    },
                    _ => return self.common_key(code),
                }
            }
            Panel::Device(p) => {
                let len = p.issues.len();
                let rows = &mut p.issues.rows;
                match code {
                    KeyCode::Up | KeyCode::Char('k') => move_row(rows, len, -1),
                    KeyCode::Down | KeyCode::Char('j') => move_row(rows, len, 1),
                    KeyCode::PageUp => move_row(rows, len, -10),
                    KeyCode::PageDown => move_row(rows, len, 10),
                    KeyCode::Enter => open = p.issues.selected().map(issue_panel),
                    KeyCode::Char('s') => resort = true,
                    KeyCode::Char('t') => {
                        open = p
                            .lookup
                            .clone()
                            .or_else(|| p.device.id.clone())
                            .map(|id| triage_panel(id, device_title(&p.device), Vec::new()));
                    }
                    KeyCode::Char('a') => {
                        open = AssignTarget::of(&p.device, p.lookup.as_deref())
                            .map(|t| Panel::Assign(Box::new(AssignPanel::new(vec![t]))));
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
                let len = p.issues.len();
                let rows = &mut p.issues.rows;
                match code {
                    KeyCode::Up | KeyCode::Char('k') => move_row(rows, len, -1),
                    KeyCode::Down | KeyCode::Char('j') => move_row(rows, len, 1),
                    KeyCode::PageUp => move_row(rows, len, -10),
                    KeyCode::PageDown => move_row(rows, len, 10),
                    KeyCode::Home => move_row(rows, len, isize::MIN),
                    KeyCode::End => move_row(rows, len, isize::MAX),
                    KeyCode::Enter => open = p.issues.selected().map(issue_panel),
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
            Panel::Inventory(p) => {
                let len = p.len();
                match code {
                    KeyCode::Up | KeyCode::Char('k') => move_row(&mut p.rows, len, -1),
                    KeyCode::Down | KeyCode::Char('j') => move_row(&mut p.rows, len, 1),
                    KeyCode::PageUp => move_row(&mut p.rows, len, -10),
                    KeyCode::PageDown => move_row(&mut p.rows, len, 10),
                    KeyCode::Home => move_row(&mut p.rows, len, isize::MIN),
                    KeyCode::End => move_row(&mut p.rows, len, isize::MAX),
                    KeyCode::Char(' ') => {
                        p.toggle_mark();
                        move_row(&mut p.rows, len, 1);
                    }
                    KeyCode::Char('u') => p.cycle_show(),
                    KeyCode::Char('o') => p.cycle_order(),
                    KeyCode::Char('a') => {
                        let targets = p.targets();
                        if !targets.is_empty() {
                            open = Some(Panel::Assign(Box::new(AssignPanel::new(targets))));
                        }
                    }
                    KeyCode::Enter => {
                        open = p.selected().map(|d| {
                            Panel::Device(DevicePanel {
                                id: 0,
                                device: Box::new(d.clone()),
                                lookup: d.id.clone(),
                                detail_status: None,
                                issues: IssueSlot::default(),
                            })
                        });
                    }
                    _ => return self.common_key(code),
                }
            }
            Panel::Assign(p) => match p.handle_key(code) {
                AssignAction::Handled => {}
                AssignAction::Back => return self.pop(),
                AssignAction::Unhandled => return self.common_key(code),
                AssignAction::Submit { site_id } => {
                    return Outcome::Handled(vec![Request::Assign {
                        panel: p.id,
                        device_ids: p.devices.iter().map(|d| d.id.clone()).collect(),
                        site_id,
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
        let popped = self.stack.pop();
        self.sync_live();
        if let Some(Panel::Assign(p)) = popped
            && let assign::Stage::Done(batches) = &p.stage
        {
            // Show assigned devices under their new site without reloading the device
            // list, here and in the cache.
            let ids: HashSet<String> = batches
                .iter()
                .filter(|b| b.succeeded())
                .flat_map(|b| b.ids.iter().cloned())
                .collect();
            let site = p.chosen.as_ref().and_then(|s| s.name_hierarchy.clone());
            if let Some(site) = site.filter(|_| !ids.is_empty()) {
                self.devices.update(|inv| inv.apply_assignment(&ids, &site));
                for panel in &mut self.stack {
                    match panel {
                        Panel::Inventory(list) => list.apply_assignment(&ids, &site),
                        Panel::Device(d)
                            if d.device.id.as_ref().is_some_and(|i| ids.contains(i)) =>
                        {
                            d.device.site_hierarchy = Some(site.clone());
                        }
                        _ => {}
                    }
                }
            }
            // A site's device list is one quick request; reload it to show the move.
            if matches!(self.stack.last(), Some(Panel::Site(_))) {
                return Outcome::Handled(self.reload());
            }
        }
        Outcome::Handled(Vec::new())
    }

    fn common_key(&mut self, code: KeyCode) -> Outcome {
        match code {
            KeyCode::Esc | KeyCode::Backspace => self.pop(),
            KeyCode::Char('r') => Outcome::Handled(self.load(true)),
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
        let title = if self.range_label.is_empty() {
            format!(" {breadcrumb} ")
        } else {
            format!(" {breadcrumb} · issues {} ", self.range_label)
        };
        let block = Block::default()
            .title(title)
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
                    "↑↓: select | Enter: issue | {sort} | t: run commands{configure} | w: time range | r: reload | Esc: back"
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
                p.issues
                    .render(frame, body, None, "No active issues in this time range.");
                format!(
                    "↑↓: select | Enter: issue details | {sort} | w: time range | r: reload | q: quit"
                )
            }
            Panel::Triage(p) => {
                p.render(frame, body);
                p.hint().into()
            }
            Panel::ApConfig(p) => {
                p.render(frame, body);
                p.hint().into()
            }
            Panel::Inventory(p) => {
                p.render(frame, body);
                p.hint()
            }
            Panel::Assign(p) => {
                p.render(frame, body);
                p.hint().into()
            }
        };
        let (shown, total) = top.counts();
        let search = top.search().and_then(|s| s.line(shown, total));
        match search {
            Some(line) => frame.render_widget(Paragraph::new(line), footer),
            None => frame.render_widget(
                Paragraph::new(hint).style(Style::default().fg(Color::DarkGray)),
                footer,
            ),
        }
    }
}

fn loaded_len<T>(data: &Option<Loaded<Vec<T>>>) -> usize {
    match data {
        Some(Ok(items)) => items.len(),
        _ => 0,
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
        issues: IssueSlot::default(),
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

pub(super) fn priority_color(priority: Option<&str>) -> Color {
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
pub(super) fn short_site(hierarchy: Option<&str>, n: usize) -> String {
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

pub(super) fn highlight() -> Style {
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
        Line::from(p.issues.label("Issues")),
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
        SiteTab::Issues => p.issues.render(
            frame,
            body,
            Some("Active issues at this site and the sites below it."),
            "No active issues in this time range.",
        ),
        SiteTab::Devices => match list_status(&p.devices, "No network devices assigned here.") {
            Some(status) => frame.render_widget(Paragraph::new(status), body),
            None => render_device_table(frame, body, p),
        },
    }
}

fn render_device_table(frame: &mut Frame, area: Rect, p: &mut SitePanel) {
    let Some(Ok(devices)) = &p.devices else {
        return;
    };
    let shown: Vec<&AssuranceDevice> = devices
        .iter()
        .filter(|d| device_matches(&p.device_search, d))
        .collect();
    if shown.is_empty() {
        frame.render_widget(Paragraph::new(dim("No devices match the search.")), area);
        return;
    }
    render_devices(
        frame,
        area,
        &shown,
        &mut p.device_rows,
        |_| false,
        &Default::default(),
    );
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
        Paragraph::new(heading(p.issues.label("Active issues").trim().to_string())),
        rows[1],
    );
    p.issues
        .render(frame, rows[2], None, "No active issues for this device.");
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
        let fetcher = drill.fetcher(|_, _| {});
        for request in requests {
            let (panel, reply) = request
                .fetch(
                    &server.client,
                    &server.config,
                    &server.token,
                    window,
                    &fetcher,
                )
                .await;
            drill.apply(panel, reply);
        }
    }

    #[tokio::test]
    async fn stops_loading_closed_sites_and_reuses_recent_issue_lists() {
        let server = MockServer::start(|req| match req.path.as_str() {
            "/dna/data/api/v1/assuranceIssues" => {
                let issues: Vec<_> = (0..25)
                    .map(|n| json!({"issueId": format!("{n}-{}", req.param("offset").unwrap())}))
                    .collect();
                (
                    200,
                    json!({"response": issues, "page": {"count": 100}}).to_string(),
                )
            }
            _ => (200, json!({"response": []}).to_string()),
        })
        .await;
        let window = TimeWindow::last_hours(24);
        let issue_calls = |server: &MockServer| {
            by_path(&server.requests())
                .get("/dna/data/api/v1/assuranceIssues")
                .map_or(0, Vec::len)
        };

        // Leaving the site before its issues load stops the load after the first page.
        let mut drill = DrillDown::default();
        let requests = drill.open_site("k".into(), Some("site-1".into()), "Site".into());
        drill.handle_key(KeyCode::Esc);
        apply(&mut drill, &server, window, requests).await;
        assert_eq!(issue_calls(&server), 1);

        // A finished load is reused when the site is opened again; `r` fetches it fresh.
        let requests = drill.open_site("k".into(), Some("site-1".into()), "Site".into());
        apply(&mut drill, &server, window, requests).await;
        assert_eq!(issue_calls(&server), 5);
        assert_eq!(drill.site().unwrap().issues.len(), 100);
        drill.handle_key(KeyCode::Esc);
        let requests = drill.open_site("k".into(), Some("site-1".into()), "Site".into());
        apply(&mut drill, &server, window, requests).await;
        assert_eq!(issue_calls(&server), 5);
        assert_eq!(drill.site().unwrap().issues.len(), 100);
        assert!(drill.site().unwrap().issues.label("Issues").contains("100"));
        let requests = press(&mut drill, KeyCode::Char('r'));
        apply(&mut drill, &server, window, requests).await;
        assert_eq!(issue_calls(&server), 9);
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
    async fn lists_devices_finds_unassigned_ones_and_assigns_them_to_a_floor() {
        let server = MockServer::start(|req| {
            let wrap = |v: Value| (200, json!({"response": v}).to_string());
            match (req.method.as_str(), req.path.as_str()) {
                ("GET", "/dna/data/api/v1/networkDevices/count") => wrap(json!({"count": 2})),
                ("GET", "/dna/data/api/v1/networkDevices") => wrap(json!([
                    {"id":"sw1","name":"W01-SW1","deviceFamily":"Switches and Hubs",
                     "siteHierarchy":"Global/Nashville/W01"},
                    {"id":"ap1","name":"W01-AP7","deviceFamily":"Unified AP",
                     "siteHierarchy":""}
                ])),
                ("GET", "/dna/intent/api/v1/networkDevices/notAssignedToSite") => {
                    wrap(json!({"deviceIds":["ap1","ap2"]}))
                }
                ("GET", "/dna/intent/api/v1/network-device") => wrap(json!([
                    {"id":"ap2","hostname":"W02-AP1","family":"Unified AP",
                     "managementIpAddress":"10.0.0.2"}
                ])),
                ("GET", "/dna/intent/api/v1/sites") => wrap(json!([
                    {"id":"g","name":"Global","nameHierarchy":"Global","type":"global"},
                    {"id":"b1","name":"W01","nameHierarchy":"Global/Nashville/W01",
                     "type":"building"},
                    {"id":"f1","name":"Floor 1","nameHierarchy":"Global/Nashville/W01/Floor 1",
                     "type":"floor"},
                    {"id":"f2","name":"Floor 2","nameHierarchy":"Global/Nashville/W01/Floor 2",
                     "type":"floor"}
                ])),
                ("POST", "/dna/intent/api/v1/networkDevices/assignToSite/apply") => {
                    wrap(json!({"taskId":"as-1","url":"/task/as-1"}))
                }
                (_, "/dna/intent/api/v1/task/as-1") => {
                    wrap(json!({"id":"as-1","isError":false,"endTime":9}))
                }
                _ => (404, "{}".into()),
            }
        })
        .await;
        let mut drill = DrillDown::default();
        let requests = drill.open_inventory(true);
        apply(&mut drill, &server, WINDOW, requests).await;
        let screen = render_all_sizes(&mut drill);
        assert!(
            screen.contains("W01-AP7") && screen.contains("W02-AP1"),
            "{screen}"
        );
        assert!(!screen.contains("W01-SW1"), "{screen}");

        // `/` searches; typed text does not trigger shortcuts.
        press(&mut drill, KeyCode::Char('/'));
        assert!(drill.captures_text());
        type_text(&mut drill, "w02");
        press(&mut drill, KeyCode::Enter);
        assert!(!drill.captures_text());
        let screen = render_all_sizes(&mut drill);
        assert!(
            screen.contains("W02-AP1") && !screen.contains("W01-AP7"),
            "{screen}"
        );
        assert!(screen.contains("/w02"), "{screen}");
        press(&mut drill, KeyCode::Esc);
        assert_eq!(drill.stack.len(), 1, "Esc clears the search first");

        // Mark both APs and assign them; APs can only go on floors.
        press(&mut drill, KeyCode::Char(' '));
        press(&mut drill, KeyCode::Char(' '));
        let requests = press(&mut drill, KeyCode::Char('a'));
        apply(&mut drill, &server, WINDOW, requests).await;
        let screen = render_all_sizes(&mut drill);
        assert!(
            screen.contains("Floor 1") && !screen.contains("Nashville/W01 "),
            "{screen}"
        );
        type_text(&mut drill, "floor 2");
        press(&mut drill, KeyCode::Enter);
        assert!(
            press(&mut drill, KeyCode::Enter).is_empty(),
            "only F8 sends"
        );
        let requests = press(&mut drill, KeyCode::F(8));
        apply(&mut drill, &server, WINDOW, requests).await;
        assert!(render_all_sizes(&mut drill).contains("Assigned 2 device(s)"));
        // Going back shows the move at once, without reloading the list.
        assert!(press(&mut drill, KeyCode::Esc).is_empty());
        let screen = render_all_sizes(&mut drill);
        assert!(
            !screen.contains("W01-AP7") && !screen.contains("W02-AP1"),
            "{screen}"
        );
        press(&mut drill, KeyCode::Char('u'));
        press(&mut drill, KeyCode::Char('u'));
        let screen = render_all_sizes(&mut drill);
        assert!(
            screen.contains("W01-AP7") && screen.contains("W01/Floor 2"),
            "{screen}"
        );

        // Reopening uses the cached list (with the assignment); `r` loads it again.
        let listed = |server: &MockServer| {
            server
                .requests()
                .iter()
                .filter(|r| r.path == "/dna/data/api/v1/networkDevices")
                .count()
        };
        press(&mut drill, KeyCode::Esc);
        assert!(!drill.is_open());
        let requests = drill.open_inventory(true);
        apply(&mut drill, &server, WINDOW, requests).await;
        assert_eq!(listed(&server), 1);
        let screen = render_all_sizes(&mut drill);
        assert!(screen.contains("Loaded 0 min ago"), "{screen}");
        assert!(!screen.contains("W01-AP7"), "{screen}");
        let requests = press(&mut drill, KeyCode::Char('r'));
        apply(&mut drill, &server, WINDOW, requests).await;
        assert_eq!(listed(&server), 2);
        // The site list for assigning is cached too.
        let sites = by_path(&server.requests())["/dna/intent/api/v1/sites"].len();
        assert_eq!(sites, 1);

        let requests = by_path(&server.requests());
        let assign = &requests["/dna/intent/api/v1/networkDevices/assignToSite/apply"][0];
        assert_eq!(assign.method, "POST");
        let mut ids: Vec<String> =
            serde_json::from_value(assign.body["deviceIds"].clone()).unwrap();
        ids.sort();
        assert_eq!(ids, ["ap1", "ap2"]);
        assert_eq!(assign.body["siteId"], "f2");
        let lookup = &requests["/dna/intent/api/v1/network-device"][0];
        assert_eq!(lookup.param("id"), Some("ap2"));
        let listed = &requests["/dna/data/api/v1/networkDevices"][0];
        assert_eq!(listed.params("view"), ["configuration", "metrics"]);
        assert_eq!(listed.param("offset"), Some("1"));
    }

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
            matches!(issues.stack.last(), Some(Panel::Issues(p)) if p.issues.rows.selected() == Some(0))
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
                ("GET", "/dna/intent/api/v1/network-device")
                    if req.param("family") == Some("Wireless Controller") =>
                {
                    wrap(json!([{"hostname":"wlc-9","managementIpAddress":"10.0.0.9"}]))
                }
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
        use apconfig::{RadioSetting, Setting, field_index};
        assert_eq!(
            target.current[field_index(Setting::Controller(0))],
            "wlc-1,10.96.255.20"
        );
        let radio5 = |s| target.current[field_index(Setting::Radio(1, s))].clone();
        assert_eq!(radio5(RadioSetting::Channel), "36 (global)");
        assert_eq!(radio5(RadioSetting::Power), "3 (global)");
        // Controllers to choose from come from inventory, plus the AP's own.
        assert_eq!(
            target.controllers,
            [
                ("wlc-1".to_string(), "10.96.255.20".to_string()),
                ("wlc-9".to_string(), "10.0.0.9".to_string())
            ]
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
        press(&mut drill, KeyCode::Left);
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
        let Request::AllIssues { panel, .. } = drill.open_issues().remove(0) else {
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
                let issues = p.issues.items();
                let ids: Vec<_> = issues.iter().map(|i| i.issue_id.clone().unwrap()).collect();
                (
                    ids,
                    issues[p.issues.rows.selected().unwrap()]
                        .issue_id
                        .clone()
                        .unwrap(),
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
                Request::SiteIssues { panel, site_id, .. }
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
        assert!(drill.site().unwrap().issues.len() == 0);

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
            [
                Request::DeviceIssues {
                    panel, device_id, ..
                },
            ] if device_id == "dev-1" => *panel,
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
