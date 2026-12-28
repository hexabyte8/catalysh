// src/tui/triage.rs
// Device triage with Command Runner, like "Run Commands" in Catalyst Center: pick
// read-only show commands (an issue's suggested commands, presets for the device type,
// or your own), run them on the device, and read the output here. Command Runner cannot
// run commands on APs, so AP commands run on the AP's wireless controller.

use anyhow::{Context, Result};
use crossterm::event::KeyCode;
use ratatui::{
    Frame,
    layout::{Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{List, ListItem, ListState, Paragraph, Wrap},
};
use reqwest::Client;

use super::common::scroll_key;
use super::drilldown::Loaded;
use crate::api::{
    authentication::auth::Token,
    commandrunner::CommandOutput,
    devices::getdevicelist::{find_device_by_ip, get_device_by_id},
};
use crate::app::config::Config;

/// Where the commands run and what they are about.
#[derive(Clone, Debug, PartialEq)]
pub struct Target {
    pub name: String,
    pub family: String,
    /// Device the commands run on: the device itself, or an AP's controller.
    pub runner_id: String,
    pub runner_name: String,
}

impl Target {
    pub fn is_ap(&self) -> bool {
        self.family == "Unified AP"
    }
}

pub async fn prepare(
    client: &Client,
    config: &Config,
    token: &Token,
    device_id: &str,
) -> Result<Target> {
    let device = get_device_by_id(client, config, token, device_id).await?;
    let name = device
        .hostname
        .clone()
        .unwrap_or_else(|| device_id.to_string());
    let family = device.family.clone().unwrap_or_default();
    if family != "Unified AP" {
        return Ok(Target {
            runner_name: name.clone(),
            name,
            family,
            runner_id: device_id.to_string(),
        });
    }
    let wlc_ip = device
        .associated_wlc_ip
        .filter(|ip| !ip.is_empty())
        .context("Inventory has no controller for this AP, and Command Runner cannot run commands on APs directly")?;
    let wlc = find_device_by_ip(client, config, token, &wlc_ip)
        .await?
        .with_context(|| format!("Controller {wlc_ip} is not in the Catalyst Center inventory"))?;
    Ok(Target {
        runner_id: wlc
            .id
            .with_context(|| format!("Controller {wlc_ip} has no device ID"))?,
        runner_name: wlc.hostname.unwrap_or(wlc_ip),
        name,
        family,
    })
}

/// Useful read-only commands for the device type; the first few are preselected.
pub fn presets(target: &Target) -> (Vec<String>, usize) {
    let ap = &target.name;
    let owned = |list: &[&str]| list.iter().map(|c| c.to_string()).collect::<Vec<_>>();
    let (commands, selected): (Vec<String>, usize) = match target.family.as_str() {
        // Run on the AP's Catalyst 9800 controller, scoped to this AP where possible.
        "Unified AP" => (
            [
                "config general",
                "ethernet statistics",
                "tag info",
                "config dot11 24ghz",
                "config dot11 5ghz",
                "config dot11 6ghz",
                "auto-rf dot11 24ghz",
                "auto-rf dot11 5ghz",
                "wlan dot11 24ghz",
                "wlan dot11 5ghz",
                "config slot 0",
                "config slot 1",
                "inventory",
                "image",
            ]
            .iter()
            .map(|c| format!("show ap name {ap} {c}"))
            .chain(owned(&[
                "show wireless stats ap join summary",
                "show ap uptime",
            ]))
            .collect(),
            3,
        ),
        "Wireless Controller" => (
            owned(&[
                "show version",
                "show redundancy",
                "show platform resources",
                "show ap summary",
                "show wireless summary",
                "show logging",
                "show wireless client summary",
                "show wlan summary",
                "show ap uptime",
                "show wireless stats ap join summary",
                "show ap dot11 24ghz summary",
                "show ap dot11 5ghz summary",
                "show wireless tag policy summary",
                "show wireless mobility summary",
                "show processes cpu sorted",
                "show processes memory sorted",
                "show ip interface brief",
                "show chassis",
                "show inventory",
            ]),
            3,
        ),
        "Switches and Hubs" => (
            owned(&[
                "show version",
                "show processes cpu sorted",
                "show interfaces status err-disabled",
                "show interfaces counters errors",
                "show logging",
                "show environment all",
                "show power inline",
                "show spanning-tree summary",
                "show ip interface brief",
                "show interfaces status",
                "show switch",
                "show inventory",
                "show cdp neighbors",
                "show lldp neighbors",
                "show vlan brief",
                "show etherchannel summary",
                "show mac address-table count",
                "show authentication sessions",
                "show spanning-tree blockedports",
                "show processes memory sorted",
                "show platform resources",
                "show ip route summary",
            ]),
            3,
        ),
        "Routers" => (
            owned(&[
                "show version",
                "show processes cpu sorted",
                "show ip interface brief",
                "show logging",
                "show environment",
                "show interfaces",
                "show inventory",
                "show processes memory sorted",
                "show platform resources",
                "show ip route summary",
                "show ip bgp summary",
                "show ip ospf neighbor",
                "show cdp neighbors",
                "show lldp neighbors",
                "show interfaces counters errors",
            ]),
            3,
        ),
        _ => (
            owned(&[
                "show version",
                "show logging",
                "show ip interface brief",
                "show inventory",
                "show cdp neighbors",
            ]),
            1,
        ),
    };
    (commands, selected)
}

struct Command {
    text: String,
    selected: bool,
    suggested: bool,
}

pub enum RunState {
    Running(usize, std::time::Instant),
    Done(Loaded<Vec<CommandOutput>>),
}

pub enum TriageAction {
    Handled,
    Back,
    Run {
        runner_id: String,
        commands: Vec<String>,
    },
    Unhandled,
}

pub struct TriagePanel {
    pub id: u64,
    pub device_id: String,
    pub name: String,
    pub target: Option<Loaded<Target>>,
    /// Commands an Assurance issue suggests for this device.
    suggested: Vec<String>,
    commands: Vec<Command>,
    rows: ListState,
    input: Option<String>,
    pub run: Option<RunState>,
    show_output: bool,
    notice: Option<&'static str>,
    scroll: u16,
}

impl TriagePanel {
    pub fn new(device_id: String, name: String, suggested: Vec<String>) -> Self {
        Self {
            id: 0,
            device_id,
            name,
            target: None,
            suggested,
            commands: Vec::new(),
            rows: ListState::default(),
            input: None,
            run: None,
            show_output: false,
            notice: None,
            scroll: 0,
        }
    }

    pub fn captures_text(&self) -> bool {
        self.input.is_some()
    }

    pub fn reset(&mut self) {
        self.target = None;
        self.run = None;
        self.show_output = false;
        self.input = None;
        self.scroll = 0;
    }

    pub fn set_target(&mut self, target: Loaded<Target>) {
        if let Ok(target) = &target {
            self.name = target.name.clone();
            // Keep custom commands and choices across reloads.
            if self.commands.is_empty() {
                let (presets, preselected) = presets(target);
                let has_suggested = !self.suggested.is_empty();
                self.commands = self
                    .suggested
                    .iter()
                    .map(|text| Command {
                        text: text.clone(),
                        selected: true,
                        suggested: true,
                    })
                    .chain(presets.into_iter().enumerate().map(|(i, text)| Command {
                        selected: !has_suggested && i < preselected,
                        suggested: false,
                        text,
                    }))
                    .fold(Vec::<Command>::new(), |mut all, c| {
                        if !all.iter().any(|a| a.text.eq_ignore_ascii_case(&c.text)) {
                            all.push(c);
                        }
                        all
                    });
                self.rows.select(Some(0));
            }
        }
        self.target = Some(target);
    }

    pub fn set_output(&mut self, output: Loaded<Vec<CommandOutput>>) {
        self.run = Some(RunState::Done(output));
        self.scroll = 0;
    }

    pub fn handle_key(&mut self, code: KeyCode) -> TriageAction {
        if let Some(input) = &mut self.input {
            match code {
                KeyCode::Esc => self.input = None,
                KeyCode::Enter => {
                    let text = input.trim().to_string();
                    self.input = None;
                    if !text.is_empty() {
                        self.commands.push(Command {
                            text,
                            selected: true,
                            suggested: false,
                        });
                        self.rows.select(Some(self.commands.len() - 1));
                    }
                }
                KeyCode::Backspace => {
                    input.pop();
                }
                KeyCode::Char(c) => input.push(c),
                _ => {}
            }
            return TriageAction::Handled;
        }
        if self.show_output {
            match code {
                KeyCode::Esc | KeyCode::Backspace | KeyCode::Char('b') => self.show_output = false,
                code if scroll_key(&mut self.scroll, code) => {}
                _ => return TriageAction::Unhandled,
            }
            return TriageAction::Handled;
        }
        let Some(Ok(target)) = &self.target else {
            return match code {
                KeyCode::Esc | KeyCode::Backspace => TriageAction::Back,
                _ => TriageAction::Unhandled,
            };
        };
        self.notice = None;
        let len = self.commands.len();
        let current = self.rows.selected().unwrap_or(0);
        match code {
            KeyCode::Up | KeyCode::Char('k') if len > 0 => {
                self.rows.select(Some(current.saturating_sub(1)));
            }
            KeyCode::Down | KeyCode::Char('j') if len > 0 => {
                self.rows.select(Some((current + 1).min(len - 1)));
            }
            KeyCode::Char(' ') => {
                if let Some(c) = self.commands.get_mut(current) {
                    c.selected = !c.selected;
                }
            }
            KeyCode::Char('a') => self.input = Some(String::new()),
            KeyCode::Char('o') if self.run.is_some() => self.show_output = true,
            KeyCode::Enter | KeyCode::Char('x') => {
                if matches!(self.run, Some(RunState::Running(..))) {
                    self.notice = Some("Commands are already running.");
                } else {
                    let commands: Vec<String> = self
                        .commands
                        .iter()
                        .filter(|c| c.selected)
                        .map(|c| c.text.clone())
                        .collect();
                    if commands.is_empty() {
                        self.notice = Some("Select at least one command with Space.");
                    } else {
                        self.run =
                            Some(RunState::Running(commands.len(), std::time::Instant::now()));
                        self.show_output = true;
                        self.scroll = 0;
                        return TriageAction::Run {
                            runner_id: target.runner_id.clone(),
                            commands,
                        };
                    }
                }
            }
            KeyCode::Esc | KeyCode::Backspace => return TriageAction::Back,
            _ => return TriageAction::Unhandled,
        }
        TriageAction::Handled
    }

    pub fn hint(&self) -> &'static str {
        if self.input.is_some() {
            "Type a read-only command | Enter: add | Esc: cancel"
        } else if self.show_output {
            "↑↓/PgUp/PgDn: scroll | Esc: back to commands | q: quit"
        } else if matches!(self.target, Some(Ok(_))) {
            "↑↓: select | Space: toggle | a: add command | Enter: run | o: last output | Esc: back"
        } else {
            "r: retry | Esc: back | q: quit"
        }
    }

    pub fn render(&mut self, frame: &mut Frame, area: Rect) {
        let target = match &self.target {
            None => {
                frame.render_widget(
                    Paragraph::new("Looking up the device in inventory..."),
                    area,
                );
                return;
            }
            Some(Err(e)) => {
                frame.render_widget(
                    Paragraph::new(format!("Cannot run commands for this device: {e}"))
                        .wrap(Wrap { trim: true }),
                    area,
                );
                return;
            }
            Some(Ok(target)) => target,
        };
        let dim = Style::default().fg(Color::DarkGray);
        let runs_on = if target.is_ap() {
            format!(
                "Commands run on controller {} (Command Runner cannot reach APs directly).",
                target.runner_name
            )
        } else {
            format!(
                "Commands run on {} with Command Runner (read-only).",
                target.runner_name
            )
        };
        if self.show_output {
            let mut lines = vec![Line::styled(runs_on, dim), Line::raw("")];
            match &self.run {
                Some(RunState::Running(n, started)) => {
                    let waiting = super::common::Waiting {
                        started: *started,
                        task_id: None,
                        progress: None,
                    };
                    let mut spinner = waiting.lines(&format!(
                        "Running {n} command(s); Command Runner can take a minute"
                    ));
                    spinner.truncate(1);
                    lines.extend(spinner);
                }
                Some(RunState::Done(Err(e))) => lines.push(Line::styled(
                    format!("Failed: {e}"),
                    Style::default().fg(Color::Red),
                )),
                Some(RunState::Done(Ok(outputs))) => {
                    for out in outputs {
                        let color = if out.status == "SUCCESS" {
                            Color::Green
                        } else {
                            Color::Red
                        };
                        lines.push(Line::from(vec![
                            Span::styled(
                                format!("$ {}", out.command),
                                Style::default()
                                    .fg(Color::Cyan)
                                    .add_modifier(Modifier::BOLD),
                            ),
                            Span::styled(format!("  [{}]", out.status), Style::default().fg(color)),
                        ]));
                        lines.extend(out.output.lines().map(|l| Line::raw(l.to_string())));
                        lines.push(Line::raw(""));
                    }
                }
                None => {}
            }
            frame.render_widget(
                Paragraph::new(lines)
                    .wrap(Wrap { trim: false })
                    .scroll((self.scroll, 0)),
                area,
            );
            return;
        }
        let rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(2),
                Constraint::Min(3),
                Constraint::Length(2),
            ])
            .split(area);
        frame.render_widget(
            Paragraph::new(vec![
                Line::styled(runs_on, dim),
                Line::raw("Select commands to run:"),
            ]),
            rows[0],
        );
        let items: Vec<ListItem> = self
            .commands
            .iter()
            .map(|c| {
                let mut spans = vec![Span::raw(format!(
                    "[{}] {}",
                    if c.selected { "x" } else { " " },
                    c.text
                ))];
                if c.suggested {
                    spans.push(Span::styled(
                        "  suggested by issue",
                        Style::default().fg(Color::Yellow),
                    ));
                }
                ListItem::new(Line::from(spans))
            })
            .collect();
        frame.render_stateful_widget(
            List::new(items)
                .highlight_style(
                    Style::default()
                        .bg(Color::DarkGray)
                        .add_modifier(Modifier::BOLD),
                )
                .highlight_symbol("▶ "),
            rows[1],
            &mut self.rows,
        );
        let footer = match (&self.input, self.notice) {
            (Some(input), _) => Line::from(vec![
                Span::styled("New command: ", Style::default().fg(Color::Cyan)),
                Span::raw(format!("{input}▏")),
            ]),
            (None, Some(notice)) => Line::styled(notice, Style::default().fg(Color::Yellow)),
            (None, None) => Line::styled(
                "Up to 5 commands run per Command Runner request; larger selections run in batches.",
                dim,
            ),
        };
        frame.render_widget(Paragraph::new(footer), rows[2]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::MockServer;
    use serde_json::json;

    #[tokio::test]
    async fn runs_ap_commands_on_its_controller() {
        let server = MockServer::start(|req| match req.path.as_str() {
            "/dna/intent/api/v1/network-device/ap-1" => (
                200,
                json!({"response": {"id": "ap-1", "hostname": "AP117",
                    "family": "Unified AP", "associatedWlcIp": "10.96.255.20"}})
                .to_string(),
            ),
            "/dna/intent/api/v1/network-device" => (
                200,
                json!({"response": [{"id": "wlc-1", "hostname": "WLC-1"}]}).to_string(),
            ),
            _ => (404, "{}".into()),
        })
        .await;
        let target = prepare(&server.client, &server.config, &server.token, "ap-1")
            .await
            .unwrap();
        assert_eq!(target.runner_id, "wlc-1");
        assert_eq!(target.runner_name, "WLC-1");
        let lookup = &server.requests()[1];
        assert_eq!(lookup.param("managementIpAddress"), Some("10.96.255.20"));

        let mut panel = TriagePanel::new("ap-1".into(), "AP117".into(), Vec::new());
        panel.set_target(Ok(target));
        panel.handle_key(KeyCode::Char('a'));
        assert!(panel.captures_text());
        for c in "show ap summary".chars() {
            panel.handle_key(KeyCode::Char(c));
        }
        panel.handle_key(KeyCode::Enter);
        let TriageAction::Run {
            runner_id,
            commands,
        } = panel.handle_key(KeyCode::Char('x'))
        else {
            panic!("expected a run")
        };
        assert_eq!(runner_id, "wlc-1");
        assert_eq!(
            commands,
            [
                "show ap name AP117 config general",
                "show ap name AP117 ethernet statistics",
                "show ap name AP117 tag info",
                "show ap summary",
            ]
        );
    }
}
