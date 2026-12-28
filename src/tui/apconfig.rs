// src/tui/apconfig.rs
// Configure one access point from its device view with the Configure Access Points V2
// API: current settings load first, blank fields stay unchanged, and nothing is sent
// until the request has been reviewed and confirmed with F8.

use std::{collections::HashSet, net::IpAddr, time::Duration};

use anyhow::{Context, Result, anyhow, bail, ensure};
use crossterm::event::KeyCode;
use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Paragraph, Wrap},
};
use reqwest::Client;
use serde_json::{Value, json};

use super::common::scroll_key;
use super::drilldown::Loaded;
use crate::api::assurance::normalize_mac;
use crate::api::{
    authentication::auth::Token,
    devices::getdevicelist::get_device_by_id,
    task::{Task, get_task_with_client},
    wireless::accesspointconfig::{configure_access_points, get_ap_configuration},
};
use crate::app::config::Config;

struct Field {
    label: &'static str,
    help: &'static str,
}

const FIELDS: [Field; 18] = [
    Field {
        label: "Hostname",
        help: "New AP hostname (1-32 characters, no spaces)",
    },
    Field {
        label: "Admin status",
        help: "enable | disable",
    },
    Field {
        label: "AP mode",
        help: "local | flexconnect | monitor | sniffer | bridge (bridge also covers flex+bridge)",
    },
    Field {
        label: "Failover priority",
        help: "low | medium | high | critical",
    },
    Field {
        label: "LED status",
        help: "on | off",
    },
    Field {
        label: "LED brightness",
        help: "1-8",
    },
    Field {
        label: "Location",
        help: "Free text, or @site to use the AP's assigned site",
    },
    Field {
        label: "Primary controller",
        help: "WLC hostname[,IP], e.g. wlc-1,10.0.0.5",
    },
    Field {
        label: "Secondary controller",
        help: "WLC hostname[,IP]; requires a primary controller",
    },
    Field {
        label: "Tertiary controller",
        help: "WLC hostname[,IP]; requires a primary controller",
    },
    Field {
        label: "CleanAir 2.4 GHz",
        help: "on | off",
    },
    Field {
        label: "CleanAir 5 GHz",
        help: "on | off",
    },
    Field {
        label: "CleanAir 6 GHz",
        help: "on | off",
    },
    Field {
        label: "2.4 GHz radio",
        help: RADIO_HELP,
    },
    Field {
        label: "5 GHz radio",
        help: RADIO_HELP,
    },
    Field {
        label: "6 GHz radio",
        help: RADIO_HELP,
    },
    Field {
        label: "XOR radio",
        help: "band=2.4|5|6 plus any radio setting: admin= role= channel= width= power= antenna= gain= cable= loss=",
    },
    Field {
        label: "Also apply to",
        help: "Optional: more AP ethernet MACs, comma-separated, to get the same settings (hostname applies only to this AP)",
    },
];
/// Index of the batch field listing other APs.
const ALSO_APPLY: usize = 17;
const RADIO_HELP: &str = "Space-separated: admin=on|off role=auto|serving|monitor channel=global|N \
    width=20|40|80|160|320 power=global|1-8 antenna=NAME|other gain=0-20 cable=NAME|other loss=dBi";
/// Catalyst Center radioType and radioBand for each radio field, in field order.
const RADIOS: [(i64, Option<&str>, &str); 4] = [
    (1, Some("RADIO24"), "2.4 GHz"),
    (2, Some("RADIO5"), "5 GHz"),
    (6, Some("RADIO6"), "6 GHz"),
    (3, None, "XOR"),
];
/// Lines above the field list in the edit view.
const EDIT_HEADER: usize = 4;

#[derive(Default)]
pub struct Form {
    values: [String; FIELDS.len()],
    field: usize,
    error: Option<String>,
}

fn on_off(label: &str, value: &str) -> Result<bool> {
    match value.to_ascii_lowercase().as_str() {
        "on" | "enable" | "enabled" | "true" => Ok(true),
        "off" | "disable" | "disabled" | "false" => Ok(false),
        _ => bail!("{label} must be on or off (enable or disable)."),
    }
}

fn hostname(label: &str, name: &str) -> Result<String> {
    ensure!(
        !name.is_empty() && name.len() <= 32 && !name.contains(char::is_whitespace),
        "{label} must be 1-32 characters with no spaces: {name:?}"
    );
    Ok(name.to_string())
}

fn controller(payload: &mut Value, prefix: &str, label: &str, value: &str) -> Result<()> {
    let (name, ip) = match value.split_once(',') {
        Some((name, ip)) => (name.trim(), Some(ip.trim())),
        None => (value, None),
    };
    payload[format!("{prefix}ControllerName")] = json!(hostname(label, name)?);
    if let Some(ip) = ip {
        let ip: IpAddr = ip
            .parse()
            .with_context(|| format!("{label} IP address is invalid: {ip:?}"))?;
        payload[format!("{prefix}IpAddress")] = json!({"address": ip.to_string()});
    }
    Ok(())
}

fn radio(value: &str, radio_type: i64, band: Option<&str>, label: &str) -> Result<Value> {
    let mut radio = json!({"radioType": radio_type});
    if let Some(band) = band {
        radio["radioBand"] = json!(band);
    }
    let error = |msg: String| anyhow!("{label} radio: {msg}");
    let mut seen = HashSet::new();
    let (mut gain, mut loss) = (None, None);
    let mut six_ghz = radio_type == 6;
    for token in value.split_whitespace() {
        let (key, val) = token
            .split_once('=')
            .ok_or_else(|| error(format!("expected key=value, got {token:?}")))?;
        let key = key.to_ascii_lowercase();
        ensure!(
            seen.insert(key.clone()),
            error(format!("{key} is set twice"))
        );
        let number = |range: std::ops::RangeInclusive<i64>| {
            val.parse::<i64>()
                .ok()
                .filter(|n| range.contains(n))
                .ok_or_else(|| error(format!("{key} must be {}-{}", range.start(), range.end())))
        };
        match key.as_str() {
            "admin" => {
                radio["configureAdminStatus"] = json!(true);
                radio["adminStatus"] = json!(on_off(&format!("{label} radio admin"), val)?);
            }
            "role" => {
                let role = val.to_ascii_lowercase();
                ensure!(
                    ["auto", "serving", "monitor"].contains(&role.as_str()),
                    error("role must be auto, serving or monitor".into())
                );
                radio["configureRadioRoleAssignment"] = json!(true);
                radio["radioRoleAssignment"] = json!(role);
            }
            "channel" => {
                radio["configureChannel"] = json!(true);
                if val.eq_ignore_ascii_case("global") {
                    radio["channelAssignmentMode"] = json!(1);
                } else {
                    radio["channelAssignmentMode"] = json!(2);
                    radio["channelNumber"] = json!(number(1..=233)?);
                }
            }
            "width" => {
                let code = match val {
                    "20" => 3,
                    "40" => 4,
                    "80" => 5,
                    "160" => 6,
                    "320" => 7,
                    _ => bail!(error("width must be 20, 40, 80, 160 or 320 MHz".into())),
                };
                radio["configureChannelWidth"] = json!(true);
                radio["channelWidth"] = json!(code);
            }
            "power" => {
                radio["configurePower"] = json!(true);
                if val.eq_ignore_ascii_case("global") {
                    radio["powerAssignmentMode"] = json!(1);
                } else {
                    radio["powerAssignmentMode"] = json!(2);
                    radio["powerlevel"] = json!(number(1..=8)?);
                }
            }
            "antenna" => {
                radio["configureAntennaPatternName"] = json!(true);
                radio["antennaPatternName"] = json!(val);
            }
            "gain" => gain = Some(number(0..=20)?),
            "cable" => {
                radio["configureAntennaCable"] = json!(true);
                radio["antennaCableName"] = json!(val);
            }
            "loss" => {
                loss = Some(
                    val.parse::<f64>()
                        .ok()
                        .filter(|n| n.is_finite() && *n >= 0.0)
                        .ok_or_else(|| error("loss must be a non-negative number".into()))?,
                );
            }
            "band" if band.is_none() => {
                let (code, six) = match val {
                    "2.4" => ("RADIO24", false),
                    "5" => ("RADIO5", false),
                    "6" => ("RADIO6", true),
                    _ => bail!(error("band must be 2.4, 5 or 6".into())),
                };
                six_ghz = six;
                radio["radioBand"] = json!(code);
            }
            _ => bail!(error(format!("unknown setting {key:?}"))),
        }
    }
    if let Some(gain) = gain {
        ensure!(
            radio["antennaPatternName"] == "other",
            error("gain requires antenna=other".into())
        );
        radio["antennaGain"] = json!(gain);
    }
    if let Some(loss) = loss {
        ensure!(
            radio["antennaCableName"] == "other",
            error("loss requires cable=other".into())
        );
        radio["cableLoss"] = json!(loss);
    }
    ensure!(
        radio["channelWidth"] != 7 || six_ghz,
        error("320 MHz width is only valid on 6 GHz".into())
    );
    ensure!(
        radio
            .as_object()
            .is_some_and(|r| r.len() > 1 + usize::from(band.is_some())),
        error("no settings given".into())
    );
    Ok(radio)
}

impl Form {
    fn payload(&self, ethernet_mac: &str, current_name: Option<&str>) -> Result<Value> {
        let v = self.values.each_ref().map(|s| s.trim());
        let label = |i: usize| FIELDS[i].label;
        let mut ap = json!({"macAddress": ethernet_mac});
        if let Some(name) = current_name {
            ap["apName"] = json!(name);
        }
        if !v[0].is_empty() && Some(v[0]) != current_name {
            ap["apNameNew"] = json!(hostname("Hostname", v[0])?);
        }
        let mut aps = vec![ap];
        let mut seen = HashSet::from([
            normalize_mac(ethernet_mac).unwrap_or_else(|| ethernet_mac.to_ascii_uppercase())
        ]);
        for entry in v[ALSO_APPLY]
            .split(',')
            .map(str::trim)
            .filter(|m| !m.is_empty())
        {
            let mac = normalize_mac(entry)
                .with_context(|| format!("Also apply to: {entry:?} is not an AP ethernet MAC."))?;
            ensure!(
                seen.insert(mac.clone()),
                "Also apply to: {mac} is listed more than once (or is this AP)."
            );
            aps.push(json!({"macAddress": mac}));
        }
        let mut payload = json!({"apList": aps, "radioConfigurations": []});
        if !v[1].is_empty() {
            payload["configureAdminStatus"] = json!(true);
            payload["adminStatus"] = json!(on_off(label(1), v[1])?);
        }
        if !v[2].is_empty() {
            let mode = match v[2].to_ascii_lowercase().as_str() {
                "local" | "flexconnect" => 0,
                "monitor" => 1,
                "sniffer" => 4,
                "bridge" | "flex+bridge" => 5,
                _ => bail!("AP mode must be local, flexconnect, monitor, sniffer or bridge."),
            };
            payload["configureApMode"] = json!(true);
            payload["apMode"] = json!(mode);
        }
        if !v[3].is_empty() {
            let priority = match v[3].to_ascii_lowercase().as_str() {
                "low" => 1,
                "medium" => 2,
                "high" => 3,
                "critical" => 4,
                _ => bail!("Failover priority must be low, medium, high or critical."),
            };
            payload["configureFailoverPriority"] = json!(true);
            payload["failoverPriority"] = json!(priority);
        }
        if !v[4].is_empty() {
            payload["configureLedStatus"] = json!(true);
            payload["ledStatus"] = json!(on_off(label(4), v[4])?);
        }
        if !v[5].is_empty() {
            let level = v[5]
                .parse::<u8>()
                .ok()
                .filter(|n| (1..=8).contains(n))
                .context("LED brightness must be an integer from 1 to 8.")?;
            payload["configureLedBrightnessLevel"] = json!(true);
            payload["ledBrightnessLevel"] = json!(level);
        }
        if v[6].eq_ignore_ascii_case("@site") {
            payload["configureLocation"] = json!(true);
            payload["isAssignedSiteAsLocation"] = json!(true);
        } else if !v[6].is_empty() {
            payload["configureLocation"] = json!(true);
            payload["location"] = json!(v[6]);
        }
        if v[7..=9].iter().any(|c| !c.is_empty()) {
            ensure!(
                !v[7].is_empty(),
                "Set a primary controller to configure HA controllers."
            );
            payload["configureHAController"] = json!(true);
            for (i, prefix) in [(7, "primary"), (8, "secondary"), (9, "tertiary")] {
                if !v[i].is_empty() {
                    controller(&mut payload, prefix, label(i), v[i])?;
                }
            }
        }
        for (i, suffix) in [(10, "24"), (11, "5"), (12, "6")] {
            if !v[i].is_empty() {
                let flag = if suffix == "24" {
                    "24Ghz"
                } else {
                    &format!("{suffix}Ghz")
                };
                payload[format!("configureCleanAirSI{flag}")] = json!(true);
                payload[format!("cleanAirSI{suffix}")] = json!(on_off(label(i), v[i])?);
            }
        }
        let mut radios = Vec::new();
        for (offset, (radio_type, band, name)) in RADIOS.into_iter().enumerate() {
            let value = v[13 + offset];
            if !value.is_empty() {
                radios.push(radio(value, radio_type, band, name)?);
            }
        }
        payload["radioConfigurations"] = json!(radios);
        let changes = payload.as_object().map_or(0, |p| p.len()) > 2
            || !radios.is_empty()
            || payload["apList"]
                .as_array()
                .is_some_and(|aps| aps.iter().any(|ap| ap.get("apNameNew").is_some()));
        ensure!(changes, "Enter at least one setting to change.");
        Ok(payload)
    }

    fn edit(&mut self, code: KeyCode) {
        match code {
            KeyCode::Tab | KeyCode::Down => self.field = (self.field + 1) % FIELDS.len(),
            KeyCode::BackTab | KeyCode::Up => {
                self.field = (self.field + FIELDS.len() - 1) % FIELDS.len()
            }
            KeyCode::Backspace => {
                self.values[self.field].pop();
            }
            KeyCode::Char(c) if !c.is_control() => self.values[self.field].push(c),
            _ => {}
        }
        self.error = None;
    }
}

/// The AP being configured and its settings before any change.
pub struct ApTarget {
    pub ethernet_mac: String,
    pub name: Option<String>,
    pub current: [String; FIELDS.len()],
}

pub struct ApResult {
    pub task_id: Loaded<String>,
    /// Last task status seen; `None` if the task could not be polled.
    pub status: Option<Loaded<Box<Task>>>,
}

pub enum Stage {
    Edit,
    Review(Value),
    Submitting,
    Done(ApResult),
}

pub enum ApAction {
    Handled,
    Back,
    Submit(Value),
    /// Leave the key to the drill-down (for example `r` to reload).
    Unhandled,
}

pub struct ApPanel {
    pub id: u64,
    pub device_id: String,
    pub name: String,
    pub target: Option<Loaded<ApTarget>>,
    pub stage: Stage,
    form: Form,
    scroll: u16,
}

fn text(value: &Value) -> Option<String> {
    match value {
        Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_string()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn controller_text(config: &Value, prefix: &str) -> String {
    let name = text(&config[format!("{prefix}ControllerName")]);
    let ip = text(&config[format!("{prefix}IpAddress")]).filter(|ip| ip != "0.0.0.0");
    match (name, ip) {
        (Some(name), Some(ip)) => format!("{name},{ip}"),
        (Some(name), None) => name,
        (None, Some(ip)) => ip,
        (None, None) => String::new(),
    }
}

fn radio_text(radio: &Value) -> String {
    let field = |key: &str| text(&radio[key]);
    let with_mode = |value: Option<String>, mode: Option<String>| match (value, mode) {
        (Some(v), Some(m)) => Some(format!("{v} ({})", m.to_ascii_lowercase())),
        (v, m) => v.or(m.map(|m| m.to_ascii_lowercase())),
    };
    [
        field("adminStatus").map(|v| format!("admin {}", v.to_ascii_lowercase())),
        text(&radio["radioRoleAssignment"]).map(|v| format!("role {}", v.to_ascii_lowercase())),
        with_mode(field("channelNumber"), field("channelAssignmentMode"))
            .map(|v| format!("channel {v}")),
        field("channelWidth").map(|v| format!("width {v}")),
        with_mode(field("powerlevel"), field("powerAssignmentMode")).map(|v| format!("power {v}")),
        field("antennaPatternName").map(|v| format!("antenna {v}")),
        field("antennaGain").map(|v| format!("gain {v}")),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" · ")
}

/// Current value for each form field, as shown next to the input.
pub fn current_values(config: &Value) -> [String; FIELDS.len()] {
    let get = |key: &str| text(&config[key]).unwrap_or_default();
    let radios = config["radioDTOs"].as_array().cloned().unwrap_or_default();
    let radio = |radio_type: i64| radios.iter().find(|r| r["ifType"] == radio_type);
    let clean_air = |radio_type: i64| {
        radio(radio_type)
            .and_then(|r| text(&r["cleanAirSI"]))
            .unwrap_or_default()
    };
    let mut current: [String; FIELDS.len()] = Default::default();
    current[0] = get("apName");
    current[1] = get("adminStatus");
    current[2] = get("apMode");
    current[3] = get("failoverPriority");
    current[4] = get("ledStatus");
    current[5] = get("ledBrightnessLevel");
    current[6] = get("location");
    current[7] = controller_text(config, "primary");
    current[8] = controller_text(config, "secondary");
    current[9] = controller_text(config, "tertiary");
    current[10] = clean_air(1);
    current[11] = clean_air(2);
    current[12] = clean_air(6);
    for (offset, (radio_type, _, _)) in RADIOS.into_iter().enumerate() {
        current[13 + offset] = radio(radio_type).map(radio_text).unwrap_or_default();
    }
    current
}

/// Find the AP's ethernet MAC in inventory and read its current configuration.
pub async fn load_target(
    client: &Client,
    config: &Config,
    token: &Token,
    device_id: &str,
) -> Result<ApTarget> {
    let device = get_device_by_id(client, config, token, device_id).await?;
    let ethernet_mac = device
        .ap_ethernet_mac_address
        .filter(|m| !m.is_empty())
        .context(
            "Inventory has no AP ethernet MAC for this device; it may not be an access point",
        )?;
    let current = get_ap_configuration(client, config, token, &ethernet_mac).await?;
    Ok(ApTarget {
        name: text(&current["apName"]).or(device.hostname),
        current: current_values(&current),
        ethernet_mac,
    })
}

/// Submit the reviewed request, then follow its task until it ends or `max_wait` passes.
pub async fn submit(
    client: &Client,
    config: &Config,
    token: &Token,
    payload: &Value,
    poll: Duration,
    max_wait: Duration,
) -> ApResult {
    let task_id = match configure_access_points(client, config, token, payload).await {
        Ok(id) => id,
        Err(e) => {
            return ApResult {
                task_id: Err(format!("{e:#}")),
                status: None,
            };
        }
    };
    let started = std::time::Instant::now();
    let status = loop {
        let task = get_task_with_client(client, config, token, &task_id)
            .await
            .and_then(|t| {
                t.response
                    .ok_or_else(|| anyhow!("No details returned for the task"))
            });
        match task {
            Err(e) => break Some(Err(format!("{e:#}"))),
            Ok(task) => {
                let ended = task.is_error == Some(true) || task.end_time.is_some_and(|t| t > 0);
                if ended || started.elapsed() >= max_wait {
                    break Some(Ok(Box::new(task)));
                }
            }
        }
        tokio::time::sleep(poll).await;
    };
    ApResult {
        task_id: Ok(task_id),
        status,
    }
}

impl ApPanel {
    pub fn new(device_id: String, name: String) -> Self {
        Self {
            id: 0,
            device_id,
            name,
            target: None,
            stage: Stage::Edit,
            form: Form::default(),
            scroll: 0,
        }
    }

    /// Typing goes to the form, so dashboard shortcuts such as `q` must not fire.
    pub fn captures_text(&self) -> bool {
        matches!(self.stage, Stage::Edit) && matches!(self.target, Some(Ok(_)))
    }

    pub fn reset(&mut self) {
        self.target = None;
        self.stage = Stage::Edit;
        self.form.error = None;
        self.scroll = 0;
    }

    pub fn handle_key(&mut self, code: KeyCode) -> ApAction {
        let Some(Ok(target)) = &self.target else {
            return match code {
                KeyCode::Esc | KeyCode::Backspace => ApAction::Back,
                _ => ApAction::Unhandled,
            };
        };
        match &self.stage {
            Stage::Edit => match code {
                KeyCode::Esc => return ApAction::Back,
                KeyCode::Enter => {
                    match self
                        .form
                        .payload(&target.ethernet_mac, target.name.as_deref())
                    {
                        Ok(payload) => {
                            self.scroll = 0;
                            self.stage = Stage::Review(payload);
                        }
                        Err(e) => self.form.error = Some(format!("{e:#}")),
                    }
                }
                code => self.form.edit(code),
            },
            Stage::Review(payload) => match code {
                KeyCode::Esc => self.stage = Stage::Edit,
                KeyCode::F(8) => {
                    let payload = payload.clone();
                    self.stage = Stage::Submitting;
                    return ApAction::Submit(payload);
                }
                code => {
                    scroll_key(&mut self.scroll, code);
                }
            },
            Stage::Submitting => {}
            Stage::Done(_) => match code {
                KeyCode::Esc | KeyCode::Backspace => return ApAction::Back,
                _ => return ApAction::Unhandled,
            },
        }
        ApAction::Handled
    }

    pub fn hint(&self) -> &'static str {
        match (&self.target, &self.stage) {
            (Some(Ok(_)), Stage::Edit) => {
                "Tab/↑↓: field | type a new value (blank = unchanged) | Enter: review | Esc: back"
            }
            (Some(Ok(_)), Stage::Review(_)) => {
                "F8: apply to the listed APs | PgUp/PgDn: scroll | Esc: edit"
            }
            (Some(Ok(_)), Stage::Submitting) => "Waiting for Catalyst Center...",
            _ => "r: reload current settings | Esc: back | q: quit",
        }
    }

    pub fn render(&mut self, frame: &mut Frame, area: Rect) {
        let target = match &self.target {
            None => {
                frame.render_widget(Paragraph::new("Loading the AP's current settings..."), area);
                return;
            }
            Some(Err(e)) => {
                frame.render_widget(
                    Paragraph::new(format!("Could not load the AP's configuration: {e}"))
                        .wrap(Wrap { trim: true }),
                    area,
                );
                return;
            }
            Some(Ok(target)) => target,
        };
        let dim = Style::default().fg(Color::DarkGray);
        let ap = format!(
            "{} · ethernet MAC {}",
            target.name.as_deref().unwrap_or(&self.name),
            target.ethernet_mac
        );
        let lines: Vec<Line> = match &self.stage {
            Stage::Edit => {
                let field = &FIELDS[self.form.field];
                let current = &target.current[self.form.field];
                let mut lines = vec![
                    Line::styled(ap, Style::default().add_modifier(Modifier::BOLD)),
                    Line::from(vec![
                        Span::styled(
                            format!("{}: ", field.label),
                            Style::default().fg(Color::Cyan),
                        ),
                        Span::raw(field.help),
                    ]),
                    Line::styled(
                        format!(
                            "Current: {}",
                            if current.is_empty() { "—" } else { current }
                        ),
                        dim,
                    ),
                    match &self.form.error {
                        Some(e) => Line::styled(e.clone(), Style::default().fg(Color::Red)),
                        None => Line::raw(""),
                    },
                ];
                let visible = area.height as usize;
                let first = (EDIT_HEADER + self.form.field + 1).saturating_sub(visible);
                for (i, field) in FIELDS.iter().enumerate().skip(first) {
                    let selected = i == self.form.field;
                    let value = &self.form.values[i];
                    let current = crate::api::assurance::truncate(&target.current[i], 34);
                    let style = if selected {
                        Style::default()
                            .add_modifier(Modifier::BOLD)
                            .fg(Color::Yellow)
                    } else {
                        Style::default()
                    };
                    lines.push(Line::from(vec![
                        Span::styled(
                            format!("{} {:<21}", if selected { "▶" } else { " " }, field.label),
                            style,
                        ),
                        Span::styled(format!("{current:<35}"), dim),
                        Span::styled(
                            if value.is_empty() && !selected {
                                "·".to_string()
                            } else {
                                format!("→ {value}{}", if selected { "▏" } else { "" })
                            },
                            style,
                        ),
                    ]));
                }
                frame.render_widget(Paragraph::new(lines), area);
                return;
            }
            Stage::Review(payload) => {
                let count = payload["apList"].as_array().map_or(1, Vec::len);
                let mut lines = vec![
                    Line::styled(ap, Style::default().add_modifier(Modifier::BOLD)),
                    Line::raw(format!(
                        "Review the Configure Access Points request for {count} AP(s). Only the settings below change.",
                    )),
                    Line::raw(""),
                ];
                lines.extend(
                    serde_json::to_string_pretty(payload)
                        .unwrap_or_default()
                        .lines()
                        .map(|l| Line::raw(l.to_string())),
                );
                lines
            }
            Stage::Submitting => vec![Line::raw(format!(
                "Applying the configuration to {ap}; following the Catalyst Center task..."
            ))],
            Stage::Done(result) => {
                let mut lines = vec![Line::styled(
                    ap,
                    Style::default().add_modifier(Modifier::BOLD),
                )];
                match (&result.task_id, &result.status) {
                    (Err(e), _) => lines.push(Line::styled(
                        format!("Not submitted: {e}"),
                        Style::default().fg(Color::Red),
                    )),
                    (Ok(id), status) => {
                        lines.push(Line::raw(format!("Task ID: {id}")));
                        let (state, color, detail) = match status {
                            None | Some(Err(_)) => (
                                "Submitted; task status unavailable",
                                Color::Yellow,
                                match status {
                                    Some(Err(e)) => e.clone(),
                                    _ => String::new(),
                                },
                            ),
                            Some(Ok(task)) if task.is_error == Some(true) => (
                                "Failed",
                                Color::Red,
                                task.failure_reason
                                    .clone()
                                    .or(task.progress.clone())
                                    .unwrap_or_default(),
                            ),
                            Some(Ok(task)) if task.end_time.is_some_and(|t| t > 0) => (
                                "Completed",
                                Color::Green,
                                task.progress.clone().unwrap_or_default(),
                            ),
                            Some(Ok(task)) => (
                                "Still running; check the task in Catalyst Center",
                                Color::Yellow,
                                task.progress.clone().unwrap_or_default(),
                            ),
                        };
                        lines.push(Line::styled(state, Style::default().fg(color)));
                        if !detail.is_empty() {
                            lines.push(Line::raw(detail));
                        }
                    }
                }
                lines.push(Line::raw(""));
                lines.push(Line::styled("r: reload current settings", dim));
                lines
            }
        };
        frame.render_widget(
            Paragraph::new(lines)
                .wrap(Wrap { trim: false })
                .scroll((self.scroll, 0)),
            area,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::MockServer;

    const MAC: &str = "AA:BB:CC:DD:EE:FF";

    fn form(entries: &[(usize, &str)]) -> Form {
        let mut form = Form::default();
        for (i, value) in entries {
            form.values[*i] = value.to_string();
        }
        form
    }

    #[test]
    fn rejects_invalid_or_empty_ap_changes() {
        for (entries, expected) in [
            (vec![], "at least one setting"),
            (vec![(0, "AP-1")], "at least one setting"),
            (vec![(0, "ap 1")], "no spaces"),
            (vec![(4, "maybe")], "on or off"),
            (vec![(5, "9")], "1 to 8"),
            (vec![(2, "mesh")], "AP mode"),
            (vec![(8, "wlc-2")], "primary controller"),
            (vec![(7, "wlc-1,10.0.0.300")], "IP address is invalid"),
            (vec![(13, "power=9")], "power must be 1-8"),
            (vec![(13, "gain=4")], "gain requires antenna=other"),
            (vec![(13, "width=320")], "only valid on 6 GHz"),
            (vec![(13, "band=5")], "unknown setting"),
            (vec![(14, "channel")], "expected key=value"),
            (vec![(16, "band=7")], "band must be"),
            (
                vec![(ALSO_APPLY, "00:11:22:33:44:55")],
                "at least one setting",
            ),
            (
                vec![(4, "on"), (ALSO_APPLY, "not-a-mac")],
                "not an AP ethernet MAC",
            ),
            (
                vec![(4, "on"), (ALSO_APPLY, "aabb.ccdd.eeff")],
                "more than once",
            ),
            (
                vec![(4, "on"), (ALSO_APPLY, "0011.2233.4455, 00-11-22-33-44-55")],
                "more than once",
            ),
        ] {
            let error = format!(
                "{:#}",
                form(&entries).payload(MAC, Some("AP-1")).unwrap_err()
            );
            assert!(error.contains(expected), "{entries:?}: {error}");
        }
    }

    #[test]
    fn builds_every_configure_access_points_v2_setting() {
        let payload = form(&[
            (0, "TVC-04-AP117"),
            (1, "disable"),
            (2, "flexconnect"),
            (3, "critical"),
            (4, "off"),
            (5, "3"),
            (6, "@site"),
            (7, "wlc-1,10.0.0.5"),
            (8, "wlc-2"),
            (9, "wlc-3,2001:db8::3"),
            (10, "on"),
            (11, "off"),
            (12, "on"),
            (13, "admin=off role=monitor"),
            (
                14,
                "channel=36 width=80 power=global antenna=other gain=4 cable=other loss=1.5",
            ),
            (15, "channel=global width=320 power=2"),
            (16, "band=5 role=serving"),
        ])
        .payload(MAC, Some("AP-OLD"))
        .unwrap();
        let mut expected = json!({
            "apList": [{"macAddress": MAC, "apName": "AP-OLD", "apNameNew": "TVC-04-AP117"}],
            "configureAdminStatus": true, "adminStatus": false,
            "configureApMode": true, "apMode": 0,
            "configureFailoverPriority": true, "failoverPriority": 4,
            "configureLedStatus": true, "ledStatus": false,
            "configureLedBrightnessLevel": true, "ledBrightnessLevel": 3,
            "configureLocation": true, "isAssignedSiteAsLocation": true,
            "configureHAController": true,
            "primaryControllerName": "wlc-1", "primaryIpAddress": {"address": "10.0.0.5"},
            "secondaryControllerName": "wlc-2",
            "tertiaryControllerName": "wlc-3", "tertiaryIpAddress": {"address": "2001:db8::3"},
            "configureCleanAirSI24Ghz": true, "cleanAirSI24": true,
            "configureCleanAirSI5Ghz": true, "cleanAirSI5": false,
            "configureCleanAirSI6Ghz": true, "cleanAirSI6": true,
            "radioConfigurations": []
        });
        expected["radioConfigurations"] = json!([
            {"radioType": 1, "radioBand": "RADIO24",
             "configureAdminStatus": true, "adminStatus": false,
             "configureRadioRoleAssignment": true, "radioRoleAssignment": "monitor"},
            {"radioType": 2, "radioBand": "RADIO5",
             "configureChannel": true, "channelAssignmentMode": 2, "channelNumber": 36,
             "configureChannelWidth": true, "channelWidth": 5,
             "configurePower": true, "powerAssignmentMode": 1,
             "configureAntennaPatternName": true, "antennaPatternName": "other",
             "antennaGain": 4,
             "configureAntennaCable": true, "antennaCableName": "other", "cableLoss": 1.5},
            {"radioType": 6, "radioBand": "RADIO6",
             "configureChannel": true, "channelAssignmentMode": 1,
             "configureChannelWidth": true, "channelWidth": 7,
             "configurePower": true, "powerAssignmentMode": 2, "powerlevel": 2},
            {"radioType": 3, "radioBand": "RADIO5",
             "configureRadioRoleAssignment": true, "radioRoleAssignment": "serving"}
        ]);
        assert_eq!(payload, expected);
    }

    #[test]
    fn applies_the_same_settings_to_additional_aps_in_one_request() {
        let payload = form(&[
            (0, "AP-NEW"),
            (4, "off"),
            (ALSO_APPLY, "0011.2233.4455, 66-77-88-99-aa-bb"),
        ])
        .payload("aa:bb:cc:dd:ee:ff", Some("AP-1"))
        .unwrap();
        assert_eq!(
            payload["apList"],
            json!([
                {"macAddress": "aa:bb:cc:dd:ee:ff", "apName": "AP-1", "apNameNew": "AP-NEW"},
                {"macAddress": "00:11:22:33:44:55"},
                {"macAddress": "66:77:88:99:AA:BB"}
            ])
        );
        assert_eq!(payload["ledStatus"], false);
    }

    #[tokio::test]
    async fn reports_a_failed_ap_task_with_its_reason() {
        let server = MockServer::start(|req| match req.path.as_str() {
            "/dna/intent/api/v2/wireless/accesspoint-configuration" => {
                (200, r#"{"response":{"taskId":"t1"}}"#.into())
            }
            "/dna/intent/api/v1/task/t1" => (
                200,
                r#"{"response":{"id":"t1","isError":true,"failureReason":"AP not joined"}}"#.into(),
            ),
            _ => (404, "{}".into()),
        })
        .await;
        let payload = form(&[(4, "on")]).payload(MAC, None).unwrap();
        let result = submit(
            &server.client,
            &server.config,
            &server.token,
            &payload,
            Duration::ZERO,
            Duration::ZERO,
        )
        .await;
        assert_eq!(result.task_id.as_deref(), Ok("t1"));
        assert!(matches!(&result.status,
            Some(Ok(task)) if task.failure_reason.as_deref() == Some("AP not joined")));
        assert_eq!(
            server.requests()[0].body["apList"],
            json!([{"macAddress": MAC}])
        );
    }
}
