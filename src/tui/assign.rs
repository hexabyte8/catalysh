// src/tui/assign.rs
// Assign devices to a building or floor: pick a site (type to filter), review, confirm
// with F8, then follow the Catalyst Center task.

use crossterm::event::KeyCode;
use ratatui::{
    Frame,
    layout::{Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    text::Line,
    widgets::{List, ListItem, ListState, Paragraph, Wrap},
};
use reqwest::Client;

use super::common::Waiting;
use super::devicelist::AssignTarget;
use super::drilldown::Loaded;
use crate::api::{
    authentication::auth::Token,
    sites::{
        assignment::{MAX_ASSIGN, assign_devices_to_site},
        hierarchy::SiteNode,
    },
    task::{Task, follow_task_with},
};
use crate::app::config::Config;

/// Outcome of one assign request (at most [`MAX_ASSIGN`] devices).
pub struct Batch {
    pub devices: usize,
    pub ids: Vec<String>,
    pub result: Loaded<Task>,
}

pub enum Stage {
    Pick,
    Confirm(SiteNode),
    Submitting(Waiting),
    Done(Vec<Batch>),
}

pub enum AssignAction {
    Handled,
    Back,
    Submit { site_id: String },
    Unhandled,
}

pub struct AssignPanel {
    pub id: u64,
    pub devices: Vec<AssignTarget>,
    pub sites: Option<Loaded<Vec<SiteNode>>>,
    pub query: String,
    pub list: ListState,
    pub stage: Stage,
    /// Site the devices were sent to.
    pub chosen: Option<SiteNode>,
}

impl Batch {
    /// The task finished without an error.
    pub fn succeeded(&self) -> bool {
        matches!(&self.result, Ok(t) if t.is_error != Some(true) && t.end_time.is_some_and(|e| e > 0))
    }
}

/// Assign in batches of [`MAX_ASSIGN`] and follow each task, polling every `poll` for up
/// to `max_wait`.
pub async fn assign(
    client: &Client,
    config: &Config,
    token: &Token,
    device_ids: &[String],
    site_id: &str,
    (poll, max_wait): (std::time::Duration, std::time::Duration),
    on_status: impl Fn(&str, &Task),
) -> Vec<Batch> {
    let mut batches = Vec::new();
    for chunk in device_ids.chunks(MAX_ASSIGN) {
        let result = match assign_devices_to_site(client, config, token, chunk, site_id).await {
            Ok(task_id) => {
                on_status(&task_id, &Task::default());
                follow_task_with(client, config, token, &task_id, poll, max_wait, |task| {
                    on_status(&task_id, task)
                })
                .await
            }
            Err(e) => Err(e),
        };
        batches.push(Batch {
            devices: chunk.len(),
            ids: chunk.to_vec(),
            result: result.map_err(|e| format!("{e:#}")),
        });
    }
    batches
}

impl AssignPanel {
    pub fn new(devices: Vec<AssignTarget>) -> Self {
        Self {
            id: 0,
            devices,
            sites: None,
            query: String::new(),
            list: ListState::default(),
            stage: Stage::Pick,
            chosen: None,
        }
    }

    pub fn title(&self) -> String {
        match self.devices.as_slice() {
            [one] => format!("Assign {} to a site", one.name),
            many => format!("Assign {} devices to a site", many.len()),
        }
    }

    /// The site type these devices need, or why they cannot be assigned together.
    fn site_type(&self) -> Result<&'static str, &'static str> {
        let floors = self.devices.iter().filter(|d| d.floor_only).count();
        match floors {
            0 => Ok("building"),
            n if n == self.devices.len() => Ok("floor"),
            _ => Err(
                "APs and sensors go on floors and other devices in buildings; assign them separately.",
            ),
        }
    }

    pub fn shown(&self) -> Vec<&SiteNode> {
        let (Some(Ok(sites)), Ok(kind)) = (&self.sites, self.site_type()) else {
            return Vec::new();
        };
        let words: Vec<String> = self
            .query
            .to_lowercase()
            .split_whitespace()
            .map(String::from)
            .collect();
        let mut shown: Vec<&SiteNode> = sites
            .iter()
            .filter(|s| s.site_type.as_deref() == Some(kind))
            .filter(|s| {
                let name = s
                    .name_hierarchy
                    .as_deref()
                    .unwrap_or_default()
                    .to_lowercase();
                words.iter().all(|w| name.contains(w))
            })
            .collect();
        shown.sort_by(|a, b| a.name_hierarchy.cmp(&b.name_hierarchy));
        shown
    }

    pub fn set_sites(&mut self, sites: Loaded<Vec<SiteNode>>) {
        self.sites = Some(sites);
        self.list.select(Some(0));
    }

    pub fn captures_text(&self) -> bool {
        matches!(self.stage, Stage::Pick)
    }

    pub fn reset(&mut self) {
        self.sites = None;
        self.stage = Stage::Pick;
    }

    pub fn handle_key(&mut self, code: KeyCode) -> AssignAction {
        match &self.stage {
            Stage::Pick => {
                let len = self.shown().len();
                let at = self.list.selected().unwrap_or(0);
                match code {
                    KeyCode::Esc => return AssignAction::Back,
                    KeyCode::Up => self.list.select(Some(at.saturating_sub(1))),
                    KeyCode::Down => self.list.select(Some((at + 1).min(len.saturating_sub(1)))),
                    KeyCode::PageUp => self.list.select(Some(at.saturating_sub(10))),
                    KeyCode::PageDown => {
                        self.list.select(Some((at + 10).min(len.saturating_sub(1))))
                    }
                    KeyCode::Backspace => {
                        self.query.pop();
                        self.list.select(Some(0));
                    }
                    KeyCode::Char(c) if !c.is_control() => {
                        self.query.push(c);
                        self.list.select(Some(0));
                    }
                    KeyCode::Enter => {
                        if let Some(site) = self.shown().get(at) {
                            self.stage = Stage::Confirm((*site).clone());
                        }
                    }
                    _ => {}
                }
            }
            Stage::Confirm(site) => match code {
                KeyCode::Esc => self.stage = Stage::Pick,
                KeyCode::F(8) => {
                    let Some(site_id) = site.id.clone() else {
                        return AssignAction::Handled;
                    };
                    self.chosen = Some(site.clone());
                    self.stage = Stage::Submitting(Waiting::new());
                    return AssignAction::Submit { site_id };
                }
                _ => {}
            },
            Stage::Submitting(_) => {}
            Stage::Done(_) => {
                return match code {
                    KeyCode::Esc | KeyCode::Backspace => AssignAction::Back,
                    _ => AssignAction::Unhandled,
                };
            }
        }
        AssignAction::Handled
    }

    pub fn hint(&self) -> &'static str {
        match self.stage {
            Stage::Pick => "type to filter sites | ↑↓: select | Enter: choose | Esc: back",
            Stage::Confirm(_) => "F8: assign | Esc: choose another site",
            Stage::Submitting(_) => "Waiting for Catalyst Center…",
            Stage::Done(_) => "Esc: back",
        }
    }

    pub fn render(&mut self, frame: &mut Frame, area: Rect) {
        let dim = Style::default().fg(Color::DarkGray);
        let names: Vec<&str> = self.devices.iter().map(|d| d.name.as_str()).collect();
        let devices = if names.len() > 6 {
            format!("{}, … ({} devices)", names[..6].join(", "), names.len())
        } else {
            names.join(", ")
        };
        let mut lines = vec![Line::styled(
            format!("Devices: {devices}"),
            Style::default().add_modifier(Modifier::BOLD),
        )];
        match &self.stage {
            Stage::Pick => {
                let kind = match self.site_type() {
                    Ok(kind) => kind,
                    Err(e) => {
                        lines.push(Line::styled(e, Style::default().fg(Color::Red)));
                        frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }), area);
                        return;
                    }
                };
                lines.push(Line::styled(
                    format!(
                        "Choose a {kind}. Provisioned devices cannot be moved this way. Filter: {}▏",
                        self.query
                    ),
                    dim,
                ));
                let parts = Layout::default()
                    .direction(Direction::Vertical)
                    .constraints([Constraint::Length(lines.len() as u16), Constraint::Min(1)])
                    .split(area);
                frame.render_widget(Paragraph::new(lines), parts[0]);
                let status = match &self.sites {
                    None => Some("Loading sites…".to_string()),
                    Some(Err(e)) => Some(format!("Could not load sites: {e}")),
                    Some(Ok(_)) if self.shown().is_empty() => {
                        Some(format!("No {kind}s match the filter."))
                    }
                    _ => None,
                };
                if let Some(status) = status {
                    frame.render_widget(Paragraph::new(status).style(dim), parts[1]);
                    return;
                }
                let items: Vec<ListItem> = self
                    .shown()
                    .into_iter()
                    .map(|s| ListItem::new(s.name_hierarchy.clone().unwrap_or_default()))
                    .collect();
                frame.render_stateful_widget(
                    List::new(items)
                        .highlight_style(super::drilldown::highlight())
                        .highlight_symbol("▶ "),
                    parts[1],
                    &mut self.list,
                );
                return;
            }
            Stage::Confirm(site) => {
                lines.push(Line::raw(""));
                lines.push(Line::raw(format!(
                    "Assign to {}?",
                    site.name_hierarchy.as_deref().unwrap_or_default()
                )));
                lines.push(Line::styled(
                    format!(
                        "POST /dna/intent/api/v1/networkDevices/assignToSite/apply, {} request(s). \
                         Press F8 to send.",
                        self.devices.len().div_ceil(MAX_ASSIGN)
                    ),
                    dim,
                ));
            }
            Stage::Submitting(waiting) => {
                lines.push(Line::raw(""));
                lines.extend(waiting.lines("Assigning to the site"));
            }
            Stage::Done(batches) => {
                for batch in batches {
                    let (text, color) = match &batch.result {
                        Err(e) => (format!("Not assigned: {e}"), Color::Red),
                        Ok(task) if task.is_error == Some(true) => (
                            format!(
                                "Failed: {}",
                                task.failure_reason
                                    .clone()
                                    .or(task.progress.clone())
                                    .unwrap_or_default()
                            ),
                            Color::Red,
                        ),
                        Ok(task) if task.end_time.is_some_and(|t| t > 0) => (
                            format!("Assigned {} device(s)", batch.devices),
                            Color::Green,
                        ),
                        Ok(_) => (
                            "Still running; check the task in Catalyst Center".into(),
                            Color::Yellow,
                        ),
                    };
                    lines.push(Line::styled(text, Style::default().fg(color)));
                }
            }
        }
        frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }), area);
    }
}
