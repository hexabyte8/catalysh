// src/tui/devicelist.rs
// Device tables: the inventory view (every device, sortable by site, filterable to
// unassigned devices) and the table shared with a site's Devices tab.

use std::collections::HashSet;

use anyhow::Result;
use ratatui::{
    Frame,
    layout::{Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    text::Line,
    widgets::{Cell, Paragraph, Row, Table, TableState},
};
use reqwest::Client;

use super::drilldown::{Loaded, highlight, short_site};
use super::search::Search;
use crate::api::{
    assurance::networkdevices::{AssuranceDevice, list_all_devices},
    authentication::auth::Token,
    devices::getdevicelist::{AllDevices, get_devices_by_ids},
    sites::assignment::list_unassigned_device_ids,
};
use crate::app::config::Config;

/// A device to assign to a site.
#[derive(Clone, Debug, PartialEq)]
pub struct AssignTarget {
    pub id: String,
    pub name: String,
    /// APs and sensors go on floors; other devices go in buildings.
    pub floor_only: bool,
}

impl AssignTarget {
    pub fn of(device: &AssuranceDevice, id: Option<&str>) -> Option<Self> {
        let id = id.or(device.id.as_deref())?.to_string();
        let family = device.device_family.as_deref().unwrap_or_default();
        Some(Self {
            name: device.name.clone().unwrap_or_else(|| id.clone()),
            id,
            floor_only: family == "Unified AP" || family.to_ascii_lowercase().contains("sensor"),
        })
    }
}

pub fn device_matches(search: &Search, d: &AssuranceDevice) -> bool {
    let other = |key: &str| {
        d.other
            .get(key)
            .and_then(|v| v.as_str())
            .unwrap_or_default()
    };
    search.matches([
        d.name.as_deref().unwrap_or_default(),
        d.management_ip_address.as_deref().unwrap_or_default(),
        d.device_family.as_deref().unwrap_or_default(),
        d.device_role.as_deref().unwrap_or_default(),
        d.platform_id.as_deref().unwrap_or_default(),
        d.software_version.as_deref().unwrap_or_default(),
        d.site_hierarchy.as_deref().unwrap_or_default(),
        other("serialNumber"),
        other("macAddress"),
    ])
}

/// Every device with its site, and which devices have no site.
pub struct Inventory {
    pub devices: Vec<AssuranceDevice>,
    pub unassigned: HashSet<String>,
    /// The unassigned-devices API failed; unassigned is then guessed from the site.
    pub unassigned_error: Option<String>,
}

impl Inventory {
    pub fn is_unassigned(&self, d: &AssuranceDevice) -> bool {
        if let Some(id) = &d.id
            && self.unassigned.contains(id)
        {
            return true;
        }
        let site = d.site_hierarchy.as_deref().unwrap_or_default().trim();
        site.is_empty() || site.eq_ignore_ascii_case("global")
    }
}

fn from_inventory(d: AllDevices) -> AssuranceDevice {
    AssuranceDevice {
        id: d.id,
        name: d.hostname,
        management_ip_address: d.management_ip_address,
        device_family: d.family,
        device_role: d.role,
        platform_id: d.platform_id,
        software_version: d.software_version,
        communication_state: d.reachability_status,
        ..Default::default()
    }
}

/// All network devices (Assurance, with site and health), plus devices without a site
/// that only inventory knows.
pub async fn load_inventory(client: &Client, config: &Config, token: &Token) -> Result<Inventory> {
    let mut devices = list_all_devices(client, config, token).await?;
    let (unassigned, unassigned_error) =
        match list_unassigned_device_ids(client, config, token).await {
            Ok(ids) => (ids, None),
            Err(e) => (HashSet::new(), Some(format!("{e:#}"))),
        };
    let known: HashSet<&str> = devices.iter().filter_map(|d| d.id.as_deref()).collect();
    let mut missing: Vec<String> = unassigned
        .iter()
        .filter(|id| !known.contains(id.as_str()))
        .cloned()
        .collect();
    missing.sort();
    if !missing.is_empty() {
        let extra = get_devices_by_ids(client, config, token, &missing).await?;
        devices.extend(extra.into_iter().map(from_inventory));
    }
    Ok(Inventory {
        devices,
        unassigned,
        unassigned_error,
    })
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Show {
    All,
    Unassigned,
    Assigned,
}

impl Show {
    fn next(self) -> Self {
        match self {
            Self::All => Self::Unassigned,
            Self::Unassigned => Self::Assigned,
            Self::Assigned => Self::All,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Unassigned => "unassigned",
            Self::Assigned => "assigned",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Order {
    Site,
    Name,
    Health,
}

impl Order {
    fn next(self) -> Self {
        match self {
            Self::Site => Self::Name,
            Self::Name => Self::Health,
            Self::Health => Self::Site,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Site => "site",
            Self::Name => "name",
            Self::Health => "health",
        }
    }
}

fn health(d: &AssuranceDevice) -> f64 {
    d.metrics_details
        .as_ref()
        .and_then(|m| m.overall_health_score)
        .unwrap_or(f64::INFINITY)
}

pub struct InventoryPanel {
    pub id: u64,
    pub data: Option<Loaded<Inventory>>,
    pub rows: TableState,
    pub search: Search,
    pub show: Show,
    pub order: Order,
    /// Devices marked with Space, by id, to assign together.
    pub marked: HashSet<String>,
}

impl InventoryPanel {
    pub fn new(show: Show) -> Self {
        Self {
            id: 0,
            data: None,
            rows: TableState::default(),
            search: Search::default(),
            show,
            order: Order::Site,
            marked: HashSet::new(),
        }
    }

    pub fn shown(&self) -> Vec<&AssuranceDevice> {
        let Some(Ok(inv)) = &self.data else {
            return Vec::new();
        };
        inv.devices
            .iter()
            .filter(|d| match self.show {
                Show::All => true,
                Show::Unassigned => inv.is_unassigned(d),
                Show::Assigned => !inv.is_unassigned(d),
            })
            .filter(|d| device_matches(&self.search, d))
            .collect()
    }

    pub fn len(&self) -> usize {
        self.shown().len()
    }

    pub fn selected(&self) -> Option<&AssuranceDevice> {
        self.shown().get(self.rows.selected()?).copied()
    }

    /// Filters changed: select the first row.
    pub fn refilter(&mut self) {
        let len = self.len();
        self.rows.select((len > 0).then_some(0));
    }

    pub fn set(&mut self, result: Loaded<Inventory>) {
        self.data = Some(result.map(|mut inv| {
            sort(&mut inv, self.order);
            inv
        }));
        let ids: HashSet<String> = self.shown().iter().filter_map(|d| d.id.clone()).collect();
        self.marked.retain(|id| ids.contains(id));
        self.refilter();
    }

    pub fn cycle_show(&mut self) {
        self.show = self.show.next();
        self.refilter();
    }

    pub fn cycle_order(&mut self) {
        self.order = self.order.next();
        if let Some(Ok(inv)) = &mut self.data {
            sort(inv, self.order);
        }
        self.refilter();
    }

    pub fn toggle_mark(&mut self) {
        if let Some(id) = self.selected().and_then(|d| d.id.clone())
            && !self.marked.remove(&id)
        {
            self.marked.insert(id);
        }
    }

    /// Marked devices, or the selected one if none are marked.
    pub fn targets(&self) -> Vec<AssignTarget> {
        let Some(Ok(inv)) = &self.data else {
            return Vec::new();
        };
        if self.marked.is_empty() {
            return self
                .selected()
                .and_then(|d| AssignTarget::of(d, None))
                .into_iter()
                .collect();
        }
        inv.devices
            .iter()
            .filter(|d| d.id.as_ref().is_some_and(|id| self.marked.contains(id)))
            .filter_map(|d| AssignTarget::of(d, None))
            .collect()
    }

    pub fn title(&self) -> String {
        let total = match &self.data {
            Some(Ok(inv)) => inv.devices.len().to_string(),
            Some(Err(_)) => "!".into(),
            None => "…".into(),
        };
        format!("Devices ({total})")
    }

    pub fn hint(&self) -> String {
        format!(
            "↑↓: select | Enter: device | Space: mark | a: assign to site | u: show {} | o: sort by {} | /: search | r: reload",
            self.show.next().label(),
            self.order.next().label()
        )
    }

    pub fn render(&mut self, frame: &mut Frame, area: Rect) {
        let dim = Style::default().fg(Color::DarkGray);
        let inv = match &self.data {
            None => {
                frame.render_widget(
                    Paragraph::new("Loading devices… (large inventories take a few seconds)")
                        .style(dim),
                    area,
                );
                return;
            }
            Some(Err(e)) => {
                frame.render_widget(
                    Paragraph::new(format!("Could not load devices: {e}"))
                        .style(Style::default().fg(Color::Red)),
                    area,
                );
                return;
            }
            Some(Ok(inv)) => inv,
        };
        let unassigned = inv.devices.iter().filter(|d| inv.is_unassigned(d)).count();
        let mut header = vec![Line::styled(
            format!(
                "Showing {} · sorted by {} · {unassigned} without a site{}",
                self.show.label(),
                self.order.label(),
                if self.marked.is_empty() {
                    String::new()
                } else {
                    format!(" · {} marked", self.marked.len())
                }
            ),
            dim,
        )];
        if let Some(e) = &inv.unassigned_error {
            header.push(Line::styled(
                format!("Unassigned devices API unavailable ({e}); using Assurance site data."),
                Style::default().fg(Color::Yellow),
            ));
        }
        let parts = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(header.len() as u16), Constraint::Min(1)])
            .split(area);
        frame.render_widget(Paragraph::new(header), parts[0]);
        let shown: Vec<&AssuranceDevice> = inv
            .devices
            .iter()
            .filter(|d| match self.show {
                Show::All => true,
                Show::Unassigned => inv.is_unassigned(d),
                Show::Assigned => !inv.is_unassigned(d),
            })
            .filter(|d| device_matches(&self.search, d))
            .collect();
        if shown.is_empty() {
            frame.render_widget(Paragraph::new("No devices match.").style(dim), parts[1]);
            return;
        }
        render_devices(
            frame,
            parts[1],
            &shown,
            &mut self.rows,
            |d| inv.is_unassigned(d),
            &self.marked,
        );
    }
}

fn sort(inv: &mut Inventory, order: Order) {
    let unassigned = inv.unassigned.clone();
    let no_site = |d: &AssuranceDevice| {
        d.id.as_ref().is_some_and(|id| unassigned.contains(id))
            || d.site_hierarchy
                .as_deref()
                .is_none_or(|s| s.trim().is_empty())
    };
    match order {
        // Devices without a site first, then by site, then by name.
        Order::Site => inv.devices.sort_by(|a, b| {
            no_site(b)
                .cmp(&no_site(a))
                .then_with(|| a.site_hierarchy.cmp(&b.site_hierarchy))
                .then_with(|| a.name.cmp(&b.name))
        }),
        Order::Name => inv.devices.sort_by(|a, b| a.name.cmp(&b.name)),
        Order::Health => inv.devices.sort_by(|a, b| {
            health(a)
                .total_cmp(&health(b))
                .then_with(|| a.name.cmp(&b.name))
        }),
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

/// Health, name, IP, family/role, reachability, clients and site for each device.
pub fn render_devices(
    frame: &mut Frame,
    area: Rect,
    devices: &[&AssuranceDevice],
    state: &mut TableState,
    unassigned: impl Fn(&AssuranceDevice) -> bool,
    marked: &HashSet<String>,
) {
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
        let mark = if d.id.as_ref().is_some_and(|id| marked.contains(id)) {
            "● "
        } else {
            ""
        };
        let site = if unassigned(d) {
            Cell::from("unassigned").style(Style::default().fg(Color::Yellow))
        } else {
            Cell::from(short_site(d.site_hierarchy.as_deref(), 2))
        };
        Row::new(vec![
            Cell::from(score_text(score)).style(Style::default().fg(score_color(score))),
            Cell::from(format!("{mark}{}", d.name.as_deref().unwrap_or_default())),
            Cell::from(d.management_ip_address.clone().unwrap_or_default()),
            Cell::from(format!(
                "{} {}",
                d.device_family.as_deref().unwrap_or_default(),
                d.device_role.as_deref().unwrap_or_default()
            )),
            Cell::from(reach).style(Style::default().fg(reach_color)),
            Cell::from(d.client_count.map_or(String::new(), |c| c.to_string())),
            site,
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
    frame.render_stateful_widget(table, area, state);
}
