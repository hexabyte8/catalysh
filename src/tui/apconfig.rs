// src/tui/apconfig.rs
// Configure one access point from its device view with the Configure Access Points V2
// API: current settings load first, settings left unchanged are not sent, and nothing
// is sent until the request has been reviewed and confirmed with F8. Most settings are
// picked from a list; only names, location and cable loss are typed.

use std::{net::IpAddr, sync::LazyLock, time::Duration};

use anyhow::{Context, Result, anyhow, bail, ensure};
use crossterm::event::KeyCode;
use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, List, ListItem, ListState, Paragraph, Wrap},
};
use reqwest::Client;
use serde_json::{Value, json};

use super::common::{Waiting, centered, scroll_key};
use super::drilldown::Loaded;
use crate::api::{
    authentication::auth::Token,
    devices::getdevicelist::{get_device_by_id, list_wireless_controllers},
    task::{Task, follow_task_with},
    wireless::accesspointconfig::{configure_access_points, get_ap_configuration},
};
use crate::app::config::Config;

/// Settings of one radio, in form order.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum RadioSetting {
    /// XOR radios only: which band the radio serves.
    Band,
    Admin,
    Role,
    Channel,
    Width,
    Power,
    Antenna,
    Gain,
    Cable,
    Loss,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Setting {
    Hostname,
    AdminStatus,
    Mode,
    Failover,
    Led,
    LedLevel,
    Location,
    /// Primary, secondary, tertiary.
    Controller(usize),
    /// Index into [`RADIOS`].
    CleanAir(usize),
    Radio(usize, RadioSetting),
}

pub struct Field {
    pub label: String,
    pub help: &'static str,
    pub setting: Setting,
    /// Heading shown above the field when it starts a group.
    pub section: Option<&'static str>,
}

/// Catalyst Center radioType, radioBand and name of each radio.
const RADIOS: [(i64, Option<&str>, &str); 4] = [
    (1, Some("RADIO24"), "2.4 GHz"),
    (2, Some("RADIO5"), "5 GHz"),
    (6, Some("RADIO6"), "6 GHz"),
    (3, None, "XOR"),
];
const XOR: usize = 3;
const CONTROLLERS: [&str; 3] = ["primary", "secondary", "tertiary"];

pub static FIELDS: LazyLock<Vec<Field>> = LazyLock::new(|| {
    let field = |label: &str, help, setting, section| Field {
        label: label.to_string(),
        help,
        setting,
        section,
    };
    let mut fields = vec![
        field(
            "Hostname",
            "New AP hostname: 1-32 characters, no spaces",
            Setting::Hostname,
            Some("General"),
        ),
        field("Admin status", "", Setting::AdminStatus, None),
        field(
            "AP mode",
            "bridge also covers flex+bridge",
            Setting::Mode,
            None,
        ),
        field("Failover priority", "", Setting::Failover, None),
        field("LED status", "", Setting::Led, None),
        field("LED brightness", "", Setting::LedLevel, None),
        field(
            "Location",
            "Free text, or @site to use the AP's assigned site",
            Setting::Location,
            None,
        ),
    ];
    for (i, name) in ["Primary", "Secondary", "Tertiary"].into_iter().enumerate() {
        fields.push(field(
            &format!("{name} controller"),
            "Wireless controllers in inventory; secondary and tertiary need a primary",
            Setting::Controller(i),
            (i == 0).then_some("HA controllers"),
        ));
    }
    for (i, (_, _, band)) in RADIOS.iter().take(3).enumerate() {
        fields.push(field(
            &format!("CleanAir {band}"),
            "",
            Setting::CleanAir(i),
            (i == 0).then_some("CleanAir"),
        ));
    }
    const SECTIONS: [&str; 4] = ["2.4 GHz radio", "5 GHz radio", "6 GHz radio", "XOR radio"];
    for (r, (_, _, band)) in RADIOS.iter().enumerate() {
        let mut settings = vec![
            (RadioSetting::Admin, "admin status", ""),
            (RadioSetting::Role, "role", ""),
            (RadioSetting::Channel, "channel", "global = assigned by RRM"),
            (RadioSetting::Width, "width", "320 MHz is 6 GHz only"),
            (
                RadioSetting::Power,
                "power",
                "global = assigned by RRM; 1 is highest",
            ),
            (
                RadioSetting::Antenna,
                "antenna",
                "Antenna pattern name as shown in Catalyst Center, or other",
            ),
            (RadioSetting::Gain, "antenna gain", "Needs antenna other"),
            (RadioSetting::Cable, "cable", "Antenna cable name, or other"),
            (RadioSetting::Loss, "cable loss", "dB; needs cable other"),
        ];
        if r == XOR {
            settings.insert(0, (RadioSetting::Band, "band", "Band the XOR radio serves"));
        }
        for (n, (setting, name, help)) in settings.into_iter().enumerate() {
            fields.push(field(
                &format!("{band} {name}"),
                help,
                Setting::Radio(r, setting),
                (n == 0).then_some(SECTIONS[r]),
            ));
        }
    }
    fields
});

/// Index of the field for a setting.
pub fn field_index(setting: Setting) -> usize {
    FIELDS
        .iter()
        .position(|f| f.setting == setting)
        .expect("every setting has a field")
}

const CHANNELS_24: &[u32] = &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13];
const CHANNELS_5: &[u32] = &[
    36, 40, 44, 48, 52, 56, 60, 64, 100, 104, 108, 112, 116, 120, 124, 128, 132, 136, 140, 144,
    149, 153, 157, 161, 165, 169, 173, 177,
];

/// Band (`2.4`, `5`, `6`) of a radio; for XOR the chosen band, if any.
fn band_of(radio: usize, xor_band: &str) -> Option<&str> {
    match radio {
        0 => Some("2.4"),
        1 => Some("5"),
        2 => Some("6"),
        _ => (!xor_band.is_empty()).then_some(xor_band),
    }
}

fn channels(band: Option<&str>) -> Vec<u32> {
    match band {
        Some("2.4") => CHANNELS_24.to_vec(),
        Some("5") => CHANNELS_5.to_vec(),
        Some("6") => (1..=233).step_by(4).collect(),
        _ => CHANNELS_24.iter().chain(CHANNELS_5).copied().collect(),
    }
}

fn widths(band: Option<&str>) -> &'static [&'static str] {
    match band {
        Some("2.4") => &["20", "40"],
        Some("6") => &["20", "40", "80", "160", "320"],
        _ => &["20", "40", "80", "160"],
    }
}

/// One choice: what is shown and the value the form keeps.
#[derive(Clone, Debug, PartialEq)]
pub struct Choice {
    pub label: String,
    pub value: String,
}

fn choice(label: impl Into<String>, value: impl Into<String>) -> Choice {
    Choice {
        label: label.into(),
        value: value.into(),
    }
}

fn plain(values: &[&str]) -> Vec<Choice> {
    values.iter().map(|v| choice(*v, *v)).collect()
}

fn numbers(values: impl IntoIterator<Item = u32>) -> Vec<Choice> {
    values
        .into_iter()
        .map(|n| choice(n.to_string(), n.to_string()))
        .collect()
}

#[derive(Default)]
pub struct Form {
    values: Vec<String>,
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
        Some((name, ip)) => (name.trim(), Some(ip.trim()).filter(|ip| !ip.is_empty())),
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

/// One entry of `radioConfigurations` from the settings chosen for a radio.
fn radio(
    settings: &[(RadioSetting, &str)],
    radio_type: i64,
    band: Option<&str>,
    label: &str,
) -> Result<Value> {
    let mut radio = json!({"radioType": radio_type});
    if let Some(band) = band {
        radio["radioBand"] = json!(band);
    }
    let error = |msg: String| anyhow!("{label} radio: {msg}");
    let (mut gain, mut loss) = (None, None);
    let mut six_ghz = radio_type == 6;
    for (setting, val) in settings {
        let number = |key: &str, range: std::ops::RangeInclusive<i64>| {
            val.parse::<i64>()
                .ok()
                .filter(|n| range.contains(n))
                .ok_or_else(|| error(format!("{key} must be {}-{}", range.start(), range.end())))
        };
        match setting {
            RadioSetting::Admin => {
                radio["configureAdminStatus"] = json!(true);
                radio["adminStatus"] = json!(on_off(&format!("{label} radio admin"), val)?);
            }
            RadioSetting::Role => {
                let role = val.to_ascii_lowercase();
                ensure!(
                    ["auto", "serving", "monitor"].contains(&role.as_str()),
                    error("role must be auto, serving or monitor".into())
                );
                radio["configureRadioRoleAssignment"] = json!(true);
                radio["radioRoleAssignment"] = json!(role);
            }
            RadioSetting::Channel => {
                radio["configureChannel"] = json!(true);
                if val.eq_ignore_ascii_case("global") {
                    radio["channelAssignmentMode"] = json!(1);
                } else {
                    radio["channelAssignmentMode"] = json!(2);
                    radio["channelNumber"] = json!(number("channel", 1..=233)?);
                }
            }
            RadioSetting::Width => {
                let code = match *val {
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
            RadioSetting::Power => {
                radio["configurePower"] = json!(true);
                if val.eq_ignore_ascii_case("global") {
                    radio["powerAssignmentMode"] = json!(1);
                } else {
                    radio["powerAssignmentMode"] = json!(2);
                    radio["powerlevel"] = json!(number("power", 1..=8)?);
                }
            }
            RadioSetting::Antenna => {
                radio["configureAntennaPatternName"] = json!(true);
                radio["antennaPatternName"] = json!(val);
            }
            RadioSetting::Gain => gain = Some(number("gain", 0..=20)?),
            RadioSetting::Cable => {
                radio["configureAntennaCable"] = json!(true);
                radio["antennaCableName"] = json!(val);
            }
            RadioSetting::Loss => {
                loss = Some(
                    val.parse::<f64>()
                        .ok()
                        .filter(|n| n.is_finite() && *n >= 0.0)
                        .ok_or_else(|| error("cable loss must be a non-negative number".into()))?,
                );
            }
            RadioSetting::Band => {
                let (code, six) = match *val {
                    "2.4" => ("RADIO24", false),
                    "5" => ("RADIO5", false),
                    "6" => ("RADIO6", true),
                    _ => bail!(error("band must be 2.4, 5 or 6".into())),
                };
                six_ghz = six;
                radio["radioBand"] = json!(code);
            }
        }
    }
    if let Some(gain) = gain {
        ensure!(
            radio["antennaPatternName"] == "other",
            error("antenna gain requires antenna other".into())
        );
        radio["antennaGain"] = json!(gain);
    }
    if let Some(loss) = loss {
        ensure!(
            radio["antennaCableName"] == "other",
            error("cable loss requires cable other".into())
        );
        radio["cableLoss"] = json!(loss);
    }
    ensure!(
        radio["channelWidth"] != 7 || six_ghz,
        error("320 MHz width is only valid on 6 GHz".into())
    );
    Ok(radio)
}

impl Form {
    fn new() -> Self {
        Self {
            values: vec![String::new(); FIELDS.len()],
            ..Self::default()
        }
    }

    fn value(&self, setting: Setting) -> &str {
        self.values[field_index(setting)].trim()
    }

    fn set(&mut self, setting: Setting, value: &str) {
        self.values[field_index(setting)] = value.to_string();
    }

    /// The choices for a field, or `None` if its value is typed.
    fn choices(&self, setting: Setting, controllers: &[(String, String)]) -> Option<Vec<Choice>> {
        let xor_band = self.value(Setting::Radio(XOR, RadioSetting::Band));
        Some(match setting {
            Setting::Hostname | Setting::Location => return None,
            Setting::AdminStatus => plain(&["enable", "disable"]),
            Setting::Mode => plain(&["local", "flexconnect", "monitor", "sniffer", "bridge"]),
            Setting::Failover => plain(&["low", "medium", "high", "critical"]),
            Setting::Led | Setting::CleanAir(_) => plain(&["on", "off"]),
            Setting::LedLevel => numbers(1..=8),
            Setting::Controller(_) if controllers.is_empty() => return None,
            Setting::Controller(_) => controllers
                .iter()
                .map(|(name, ip)| {
                    let label = if ip.is_empty() {
                        name.clone()
                    } else {
                        format!("{name} ({ip})")
                    };
                    choice(label, format!("{name},{ip}"))
                })
                .collect(),
            Setting::Radio(r, s) => match s {
                RadioSetting::Band => plain(&["2.4", "5", "6"]),
                RadioSetting::Admin => plain(&["on", "off"]),
                RadioSetting::Role => vec![
                    choice("auto", "auto"),
                    choice("client serving", "serving"),
                    choice("monitor", "monitor"),
                ],
                RadioSetting::Channel => {
                    let mut list = vec![choice("global (RRM)", "global")];
                    list.extend(numbers(channels(band_of(r, xor_band))));
                    list
                }
                RadioSetting::Width => widths(band_of(r, xor_band))
                    .iter()
                    .map(|w| choice(format!("{w} MHz"), *w))
                    .collect(),
                RadioSetting::Power => {
                    let mut list = vec![choice("global (RRM)", "global")];
                    list.extend(numbers(1..=8));
                    list
                }
                RadioSetting::Gain => numbers(0..=20),
                RadioSetting::Antenna | RadioSetting::Cable | RadioSetting::Loss => return None,
            },
        })
    }

    fn payload(&self, ethernet_mac: &str, current_name: Option<&str>) -> Result<Value> {
        let label = |setting: Setting| FIELDS[field_index(setting)].label.as_str();
        let mut ap = json!({"macAddress": ethernet_mac});
        if let Some(name) = current_name {
            ap["apName"] = json!(name);
        }
        let new_name = self.value(Setting::Hostname);
        if !new_name.is_empty() && Some(new_name) != current_name {
            ap["apNameNew"] = json!(hostname("Hostname", new_name)?);
        }
        let renamed = ap.get("apNameNew").is_some();
        let mut payload = json!({"apList": [ap], "radioConfigurations": []});
        let v = self.value(Setting::AdminStatus);
        if !v.is_empty() {
            payload["configureAdminStatus"] = json!(true);
            payload["adminStatus"] = json!(on_off(label(Setting::AdminStatus), v)?);
        }
        let v = self.value(Setting::Mode);
        if !v.is_empty() {
            let mode = match v.to_ascii_lowercase().as_str() {
                "local" | "flexconnect" => 0,
                "monitor" => 1,
                "sniffer" => 4,
                "bridge" | "flex+bridge" => 5,
                _ => bail!("AP mode must be local, flexconnect, monitor, sniffer or bridge."),
            };
            payload["configureApMode"] = json!(true);
            payload["apMode"] = json!(mode);
        }
        let v = self.value(Setting::Failover);
        if !v.is_empty() {
            let priority = match v.to_ascii_lowercase().as_str() {
                "low" => 1,
                "medium" => 2,
                "high" => 3,
                "critical" => 4,
                _ => bail!("Failover priority must be low, medium, high or critical."),
            };
            payload["configureFailoverPriority"] = json!(true);
            payload["failoverPriority"] = json!(priority);
        }
        let v = self.value(Setting::Led);
        if !v.is_empty() {
            payload["configureLedStatus"] = json!(true);
            payload["ledStatus"] = json!(on_off(label(Setting::Led), v)?);
        }
        let v = self.value(Setting::LedLevel);
        if !v.is_empty() {
            let level = v
                .parse::<u8>()
                .ok()
                .filter(|n| (1..=8).contains(n))
                .context("LED brightness must be an integer from 1 to 8.")?;
            payload["configureLedBrightnessLevel"] = json!(true);
            payload["ledBrightnessLevel"] = json!(level);
        }
        let v = self.value(Setting::Location);
        if v.eq_ignore_ascii_case("@site") {
            payload["configureLocation"] = json!(true);
            payload["isAssignedSiteAsLocation"] = json!(true);
        } else if !v.is_empty() {
            payload["configureLocation"] = json!(true);
            payload["location"] = json!(v);
        }
        let controllers: Vec<&str> = (0..3).map(|i| self.value(Setting::Controller(i))).collect();
        if controllers.iter().any(|c| !c.is_empty()) {
            ensure!(
                !controllers[0].is_empty(),
                "Set a primary controller to configure HA controllers."
            );
            payload["configureHAController"] = json!(true);
            for (i, prefix) in CONTROLLERS.into_iter().enumerate() {
                if !controllers[i].is_empty() {
                    controller(
                        &mut payload,
                        prefix,
                        label(Setting::Controller(i)),
                        controllers[i],
                    )?;
                }
            }
        }
        for (i, suffix) in ["24", "5", "6"].into_iter().enumerate() {
            let v = self.value(Setting::CleanAir(i));
            if !v.is_empty() {
                payload[format!("configureCleanAirSI{suffix}Ghz")] = json!(true);
                payload[format!("cleanAirSI{suffix}")] =
                    json!(on_off(label(Setting::CleanAir(i)), v)?);
            }
        }
        let mut radios = Vec::new();
        for (r, (radio_type, band, name)) in RADIOS.into_iter().enumerate() {
            let settings: Vec<(RadioSetting, &str)> = FIELDS
                .iter()
                .zip(&self.values)
                .filter_map(|(field, value)| match field.setting {
                    Setting::Radio(n, s) if n == r && !value.trim().is_empty() => {
                        Some((s, value.trim()))
                    }
                    _ => None,
                })
                .collect();
            // A band on its own changes nothing.
            if settings.iter().any(|(s, _)| *s != RadioSetting::Band) {
                radios.push(radio(&settings, radio_type, band, name)?);
            }
        }
        payload["radioConfigurations"] = json!(radios);
        let changes =
            payload.as_object().map_or(0, |p| p.len()) > 2 || !radios.is_empty() || renamed;
        ensure!(changes, "Choose at least one setting to change.");
        Ok(payload)
    }
}

/// An open list of choices for one field, filtered by what is typed.
struct OptionList {
    choices: Vec<Choice>,
    query: String,
    state: ListState,
}

impl OptionList {
    fn shown(&self) -> Vec<&Choice> {
        let query = self.query.to_lowercase();
        self.choices
            .iter()
            .filter(|c| c.label.to_lowercase().contains(&query))
            .collect()
    }
}

/// The AP being configured and its settings before any change.
pub struct ApTarget {
    pub ethernet_mac: String,
    pub name: Option<String>,
    /// Current value of each field, for display.
    pub current: Vec<String>,
    /// Wireless controllers to offer as HA controllers: hostname and IP.
    pub controllers: Vec<(String, String)>,
    /// Why the controller list is unavailable, if it is.
    pub controllers_error: Option<String>,
}

pub struct ApResult {
    pub task_id: Loaded<String>,
    /// Last task status seen; `None` if the task could not be polled.
    pub status: Option<Loaded<Box<Task>>>,
}

pub enum Stage {
    Edit,
    Review(Value),
    Submitting(Waiting),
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
    options: Option<OptionList>,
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

fn controller_parts(config: &Value, prefix: &str) -> Option<(String, String)> {
    let name = text(&config[format!("{prefix}ControllerName")]);
    let ip = text(&config[format!("{prefix}IpAddress")]).filter(|ip| ip != "0.0.0.0");
    match (name, ip) {
        (None, None) => None,
        (name, ip) => Some((name.unwrap_or_default(), ip.unwrap_or_default())),
    }
}

fn with_mode(value: Option<String>, mode: Option<String>) -> String {
    match (value, mode) {
        (Some(v), Some(m)) => format!("{v} ({})", m.to_ascii_lowercase()),
        (v, m) => v.or(m.map(|m| m.to_ascii_lowercase())).unwrap_or_default(),
    }
}

/// Current value of each form field, as shown next to the input.
pub fn current_values(config: &Value) -> Vec<String> {
    let get = |key: &str| text(&config[key]).unwrap_or_default();
    let radios = config["radioDTOs"].as_array().cloned().unwrap_or_default();
    let radio = |r: usize| radios.iter().find(|d| d["ifType"] == RADIOS[r].0);
    FIELDS
        .iter()
        .map(|field| match field.setting {
            Setting::Hostname => get("apName"),
            Setting::AdminStatus => get("adminStatus"),
            Setting::Mode => get("apMode"),
            Setting::Failover => get("failoverPriority"),
            Setting::Led => get("ledStatus"),
            Setting::LedLevel => get("ledBrightnessLevel"),
            Setting::Location => get("location"),
            Setting::Controller(i) => match controller_parts(config, CONTROLLERS[i]) {
                Some((name, ip)) if !name.is_empty() && !ip.is_empty() => format!("{name},{ip}"),
                Some((name, ip)) => name + &ip,
                None => String::new(),
            },
            Setting::CleanAir(r) => radio(r)
                .and_then(|d| text(&d["cleanAirSI"]))
                .unwrap_or_default(),
            Setting::Radio(r, s) => {
                let Some(d) = radio(r) else {
                    return String::new();
                };
                let f = |key: &str| text(&d[key]);
                match s {
                    RadioSetting::Band => f("radioBand").unwrap_or_default(),
                    RadioSetting::Admin => f("adminStatus").unwrap_or_default(),
                    RadioSetting::Role => f("radioRoleAssignment").unwrap_or_default(),
                    RadioSetting::Channel => {
                        with_mode(f("channelNumber"), f("channelAssignmentMode"))
                    }
                    RadioSetting::Width => f("channelWidth").unwrap_or_default(),
                    RadioSetting::Power => with_mode(f("powerlevel"), f("powerAssignmentMode")),
                    RadioSetting::Antenna => f("antennaPatternName").unwrap_or_default(),
                    RadioSetting::Gain => f("antennaGain").unwrap_or_default(),
                    RadioSetting::Cable => f("antennaCableName").unwrap_or_default(),
                    RadioSetting::Loss => f("cableLoss").unwrap_or_default(),
                }
            }
        })
        .collect()
}

/// Find the AP's ethernet MAC in inventory, read its current configuration, and list
/// the wireless controllers it can use.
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
    let (mut controllers, controllers_error) =
        match list_wireless_controllers(client, config, token).await {
            Ok(list) => (list, None),
            Err(e) => (Vec::new(), Some(format!("{e:#}"))),
        };
    // Offer the AP's own controllers even if inventory does not list them.
    for prefix in CONTROLLERS {
        if let Some((name, ip)) = controller_parts(&current, prefix).filter(|(n, _)| !n.is_empty())
            && !controllers
                .iter()
                .any(|(n, _)| n.eq_ignore_ascii_case(&name))
        {
            controllers.push((name, ip));
        }
    }
    controllers.sort();
    Ok(ApTarget {
        name: text(&current["apName"]).or(device.hostname),
        current: current_values(&current),
        ethernet_mac,
        controllers,
        controllers_error,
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
    on_status: impl Fn(&str, &Task),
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
    on_status(&task_id, &Task::default());
    let status = follow_task_with(client, config, token, &task_id, poll, max_wait, |task| {
        on_status(&task_id, task)
    })
    .await
    .map(Box::new)
    .map_err(|e| format!("{e:#}"));
    ApResult {
        task_id: Ok(task_id),
        status: Some(status),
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
            form: Form::new(),
            options: None,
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
        self.options = None;
        self.scroll = 0;
    }

    /// Store a value; changing the XOR band drops a channel or width the new band lacks.
    fn set_value(&mut self, field: usize, value: String, controllers: &[(String, String)]) {
        self.form.values[field] = value;
        self.form.error = None;
        if FIELDS[field].setting == Setting::Radio(XOR, RadioSetting::Band) {
            for s in [RadioSetting::Channel, RadioSetting::Width] {
                let setting = Setting::Radio(XOR, s);
                let current = self.form.value(setting).to_string();
                let valid = self
                    .form
                    .choices(setting, controllers)
                    .is_some_and(|c| c.iter().any(|c| c.value == current));
                if !current.is_empty() && !valid {
                    self.form.set(setting, "");
                }
            }
        }
    }

    /// Keys while the option list is open.
    fn option_key(&mut self, code: KeyCode, controllers: &[(String, String)]) {
        let Some(list) = &mut self.options else {
            return;
        };
        let len = list.shown().len();
        let selected = list.state.selected().unwrap_or(0);
        match code {
            KeyCode::Esc => self.options = None,
            KeyCode::Up => list.state.select(Some(selected.saturating_sub(1))),
            KeyCode::Down => list
                .state
                .select(Some((selected + 1).min(len.saturating_sub(1)))),
            KeyCode::PageUp => list.state.select(Some(selected.saturating_sub(10))),
            KeyCode::PageDown => list
                .state
                .select(Some((selected + 10).min(len.saturating_sub(1)))),
            KeyCode::Backspace => {
                list.query.pop();
                list.state.select(Some(0));
            }
            KeyCode::Char(c) if !c.is_control() => {
                list.query.push(c);
                list.state.select(Some(0));
            }
            KeyCode::Enter => {
                let picked = list.shown().get(selected).map(|c| c.value.clone());
                self.options = None;
                if let Some(value) = picked {
                    self.set_value(self.form.field, value, controllers);
                }
            }
            _ => {}
        }
    }

    fn edit_key(&mut self, code: KeyCode, controllers: &[(String, String)]) {
        let n = FIELDS.len();
        let field = self.form.field;
        let choices = self.form.choices(FIELDS[field].setting, controllers);
        match (code, &choices) {
            (KeyCode::Tab | KeyCode::Down, _) => self.form.field = (field + 1) % n,
            (KeyCode::BackTab | KeyCode::Up, _) => self.form.field = (field + n - 1) % n,
            (KeyCode::PageDown, _) => self.form.field = (field + 10).min(n - 1),
            (KeyCode::PageUp, _) => self.form.field = field.saturating_sub(10),
            (KeyCode::Home, _) => self.form.field = 0,
            (KeyCode::End, _) => self.form.field = n - 1,
            (KeyCode::Delete, _) | (KeyCode::Backspace, Some(_)) => {
                self.set_value(field, String::new(), controllers)
            }
            (KeyCode::Left | KeyCode::Right, Some(list)) => {
                // Cycle through "unchanged" and every choice.
                let current = list.iter().position(|c| c.value == self.form.values[field]);
                let slots = list.len() + 1;
                let at = current.map_or(0, |i| i + 1);
                let next = if code == KeyCode::Right {
                    (at + 1) % slots
                } else {
                    (at + slots - 1) % slots
                };
                let value = next
                    .checked_sub(1)
                    .map_or(String::new(), |i| list[i].value.clone());
                self.set_value(field, value, controllers);
            }
            (KeyCode::Char(c), Some(list)) if !c.is_control() => {
                // Space opens the list; any other character opens it filtered.
                let mut state = ListState::default();
                let current = list.iter().position(|c| c.value == self.form.values[field]);
                state.select(Some(if c == ' ' { current.unwrap_or(0) } else { 0 }));
                self.options = Some(OptionList {
                    choices: list.clone(),
                    query: if c == ' ' {
                        String::new()
                    } else {
                        c.to_string()
                    },
                    state,
                });
            }
            (KeyCode::Backspace, None) => {
                self.form.values[field].pop();
                self.form.error = None;
            }
            (KeyCode::Char(c), None) if !c.is_control() => {
                self.form.values[field].push(c);
                self.form.error = None;
            }
            _ => {}
        }
    }

    pub fn handle_key(&mut self, code: KeyCode) -> ApAction {
        let Some(Ok(target)) = &self.target else {
            return match code {
                KeyCode::Esc | KeyCode::Backspace => ApAction::Back,
                _ => ApAction::Unhandled,
            };
        };
        let controllers = target.controllers.clone();
        match &self.stage {
            Stage::Edit if self.options.is_some() => self.option_key(code, &controllers),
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
                code => self.edit_key(code, &controllers),
            },
            Stage::Review(payload) => match code {
                KeyCode::Esc => self.stage = Stage::Edit,
                KeyCode::F(8) => {
                    let payload = payload.clone();
                    self.stage = Stage::Submitting(Waiting::new());
                    return ApAction::Submit(payload);
                }
                code => {
                    scroll_key(&mut self.scroll, code);
                }
            },
            Stage::Submitting(_) => {}
            Stage::Done(_) => match code {
                KeyCode::Esc | KeyCode::Backspace => return ApAction::Back,
                _ => return ApAction::Unhandled,
            },
        }
        ApAction::Handled
    }

    pub fn hint(&self) -> &'static str {
        match (&self.target, &self.stage) {
            (Some(Ok(_)), Stage::Edit) if self.options.is_some() => {
                "↑↓: choose | type to filter | Enter: pick | Esc: close"
            }
            (Some(Ok(_)), Stage::Edit) => {
                "↑↓: field | ←→: change | Space: list | Del: unchanged | Enter: review | Esc: back"
            }
            (Some(Ok(_)), Stage::Review(_)) => {
                "F8: apply to the AP | PgUp/PgDn: scroll | Esc: edit"
            }
            (Some(Ok(_)), Stage::Submitting(_)) => "Waiting for Catalyst Center...",
            _ => "r: reload current settings | Esc: back | q: quit",
        }
    }

    fn render_options(&mut self, frame: &mut Frame) {
        let Some(list) = &mut self.options else {
            return;
        };
        let area = centered(frame.area(), 40, 60);
        let items: Vec<ListItem> = list
            .shown()
            .into_iter()
            .map(|c| ListItem::new(c.label.clone()))
            .collect();
        let empty = items.is_empty();
        let title = format!(
            " {} {}",
            FIELDS[self.form.field].label,
            if list.query.is_empty() {
                String::new()
            } else {
                format!("· /{} ", list.query)
            }
        );
        frame.render_widget(Clear, area);
        let block = Block::default()
            .title(title)
            .borders(Borders::ALL)
            .border_style(Style::default().fg(Color::Yellow));
        if empty {
            frame.render_widget(Paragraph::new("No matching choices").block(block), area);
            return;
        }
        frame.render_stateful_widget(
            List::new(items)
                .block(block)
                .highlight_style(
                    Style::default()
                        .fg(Color::Yellow)
                        .add_modifier(Modifier::BOLD | Modifier::REVERSED),
                )
                .highlight_symbol("▶ "),
            area,
            &mut list.state,
        );
    }

    fn edit_lines(&self, target: &ApTarget, ap: String, height: usize) -> Vec<Line<'static>> {
        let dim = Style::default().fg(Color::DarkGray);
        let field = &FIELDS[self.form.field];
        let current = &target.current[self.form.field];
        let mut help = field.help.to_string();
        if matches!(field.setting, Setting::Controller(_))
            && let Some(e) = &target.controllers_error
        {
            help = format!("Could not list controllers ({e}); type hostname[,IP]");
        } else if matches!(field.setting, Setting::Controller(_)) && target.controllers.is_empty() {
            help = "No controllers in inventory; type hostname[,IP]".into();
        }
        let mut lines = vec![
            Line::styled(ap, Style::default().add_modifier(Modifier::BOLD)),
            Line::from(vec![
                Span::styled(
                    format!("{}: ", field.label),
                    Style::default().fg(Color::Cyan),
                ),
                Span::raw(help),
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
        let header = lines.len();
        // Rows for each field, with section headings, then scroll to keep the
        // selected field on screen.
        let mut rows: Vec<(Line<'static>, bool)> = Vec::new();
        for (i, f) in FIELDS.iter().enumerate() {
            if let Some(section) = f.section {
                rows.push((
                    Line::styled(format!("── {section} "), Style::default().fg(Color::Cyan)),
                    false,
                ));
            }
            let selected = i == self.form.field;
            let value = &self.form.values[i];
            let choices = self.form.choices(f.setting, &target.controllers);
            let shown = match &choices {
                Some(list) => list
                    .iter()
                    .find(|c| &c.value == value)
                    .map(|c| c.label.clone())
                    .unwrap_or_else(|| value.clone()),
                None => value.clone(),
            };
            let current = crate::api::assurance::truncate(&target.current[i], 30);
            let style = if selected {
                Style::default()
                    .add_modifier(Modifier::BOLD)
                    .fg(Color::Yellow)
            } else {
                Style::default()
            };
            let new = match (&choices, selected, shown.is_empty()) {
                (Some(_), true, true) => "‹ unchanged ›".to_string(),
                (Some(_), true, false) => format!("‹ {shown} ›"),
                (None, true, _) => format!("→ {shown}▏"),
                (_, false, true) => "·".to_string(),
                (_, false, false) => format!("→ {shown}"),
            };
            rows.push((
                Line::from(vec![
                    Span::styled(
                        format!("{} {:<22}", if selected { "▶" } else { " " }, f.label),
                        style,
                    ),
                    Span::styled(format!("{current:<31}"), dim),
                    Span::styled(new, style),
                ]),
                selected,
            ));
        }
        let at = rows.iter().position(|(_, s)| *s).unwrap_or(0);
        let room = height.saturating_sub(header).max(1);
        let first = (at + 1).saturating_sub(room);
        lines.extend(rows.into_iter().skip(first).map(|(line, _)| line));
        lines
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
                let lines = self.edit_lines(target, ap, area.height as usize);
                frame.render_widget(Paragraph::new(lines), area);
                self.render_options(frame);
                return;
            }
            Stage::Review(payload) => {
                let mut lines = vec![
                    Line::styled(ap, Style::default().add_modifier(Modifier::BOLD)),
                    Line::raw(
                        "Review the Configure Access Points request. Only the settings below change.",
                    ),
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
            Stage::Submitting(waiting) => {
                let mut lines = vec![
                    Line::styled(ap, Style::default().add_modifier(Modifier::BOLD)),
                    Line::raw(""),
                ];
                lines.extend(waiting.lines("Applying the configuration"));
                lines
            }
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
    use RadioSetting as R;

    const MAC: &str = "AA:BB:CC:DD:EE:FF";

    fn form(entries: &[(Setting, &str)]) -> Form {
        let mut form = Form::new();
        for (setting, value) in entries {
            form.set(*setting, value);
        }
        form
    }

    fn radio5(s: RadioSetting) -> Setting {
        Setting::Radio(1, s)
    }

    #[test]
    fn rejects_invalid_or_empty_ap_changes() {
        for (entries, expected) in [
            (vec![], "at least one setting"),
            (vec![(Setting::Hostname, "AP-1")], "at least one setting"),
            (vec![(Setting::Hostname, "ap 1")], "no spaces"),
            (
                vec![(Setting::Controller(1), "wlc-2,")],
                "primary controller",
            ),
            (
                vec![(Setting::Controller(0), "wlc-1,10.0.0.300")],
                "IP address is invalid",
            ),
            (vec![(radio5(R::Gain), "4")], "requires antenna other"),
            (vec![(radio5(R::Loss), "-1")], "non-negative"),
            (vec![(radio5(R::Width), "320")], "only valid on 6 GHz"),
            (
                vec![(Setting::Radio(XOR, R::Band), "5")],
                "at least one setting",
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
            (Setting::Hostname, "TVC-04-AP117"),
            (Setting::AdminStatus, "disable"),
            (Setting::Mode, "flexconnect"),
            (Setting::Failover, "critical"),
            (Setting::Led, "off"),
            (Setting::LedLevel, "3"),
            (Setting::Location, "@site"),
            (Setting::Controller(0), "wlc-1,10.0.0.5"),
            (Setting::Controller(1), "wlc-2,"),
            (Setting::Controller(2), "wlc-3,2001:db8::3"),
            (Setting::CleanAir(0), "on"),
            (Setting::CleanAir(1), "off"),
            (Setting::CleanAir(2), "on"),
            (Setting::Radio(0, R::Admin), "off"),
            (Setting::Radio(0, R::Role), "monitor"),
            (radio5(R::Channel), "36"),
            (radio5(R::Width), "80"),
            (radio5(R::Power), "global"),
            (radio5(R::Antenna), "other"),
            (radio5(R::Gain), "4"),
            (radio5(R::Cable), "other"),
            (radio5(R::Loss), "1.5"),
            (Setting::Radio(2, R::Channel), "global"),
            (Setting::Radio(2, R::Width), "320"),
            (Setting::Radio(2, R::Power), "2"),
            (Setting::Radio(XOR, R::Band), "5"),
            (Setting::Radio(XOR, R::Role), "serving"),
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
    fn offers_band_specific_channels_and_widths() {
        let mut form = Form::new();
        let values = |form: &Form, s| -> Vec<String> {
            form.choices(s, &[])
                .unwrap()
                .into_iter()
                .map(|c| c.value)
                .collect()
        };
        let ch24 = values(&form, Setting::Radio(0, R::Channel));
        assert_eq!(ch24.first().map(String::as_str), Some("global"));
        assert_eq!(ch24.last().map(String::as_str), Some("13"));
        assert_eq!(values(&form, Setting::Radio(0, R::Width)), ["20", "40"]);
        assert!(values(&form, radio5(R::Channel)).contains(&"149".to_string()));
        let ch6 = values(&form, Setting::Radio(2, R::Channel));
        assert_eq!(ch6.len(), 1 + 59);
        assert!(values(&form, Setting::Radio(2, R::Width)).contains(&"320".to_string()));
        form.set(Setting::Radio(XOR, R::Band), "2.4");
        assert_eq!(values(&form, Setting::Radio(XOR, R::Width)), ["20", "40"]);
        // Controllers come from inventory; with none, the field is typed.
        assert!(form.choices(Setting::Controller(0), &[]).is_none());
        let wlcs = [("wlc-1".to_string(), "10.0.0.5".to_string())];
        assert_eq!(
            form.choices(Setting::Controller(0), &wlcs).unwrap(),
            [choice("wlc-1 (10.0.0.5)", "wlc-1,10.0.0.5")]
        );
    }

    #[test]
    fn picks_choices_with_arrows_and_a_filtered_list() {
        let mut panel = ApPanel::new("d1".into(), "AP".into());
        panel.target = Some(Ok(ApTarget {
            ethernet_mac: MAC.into(),
            name: Some("AP".into()),
            current: vec![String::new(); FIELDS.len()],
            controllers: vec![
                ("wlc-1".into(), "10.0.0.5".into()),
                ("wlc-2".into(), "10.0.0.6".into()),
            ],
            controllers_error: None,
        }));
        panel.form.field = field_index(Setting::Led);
        panel.handle_key(KeyCode::Right);
        assert_eq!(panel.form.value(Setting::Led), "on");
        panel.handle_key(KeyCode::Right);
        panel.handle_key(KeyCode::Right);
        assert_eq!(panel.form.value(Setting::Led), "");
        panel.handle_key(KeyCode::Left);
        assert_eq!(panel.form.value(Setting::Led), "off");

        panel.form.field = field_index(Setting::Controller(0));
        for c in "wlc-2".chars() {
            panel.handle_key(KeyCode::Char(c));
        }
        panel.handle_key(KeyCode::Enter);
        assert!(panel.options.is_none());
        assert_eq!(panel.form.value(Setting::Controller(0)), "wlc-2,10.0.0.6");

        // A 6 GHz channel on the XOR radio is dropped when the band changes to 5 GHz.
        panel.form.set(Setting::Radio(XOR, R::Band), "6");
        panel.form.set(Setting::Radio(XOR, R::Channel), "233");
        panel.form.field = field_index(Setting::Radio(XOR, R::Band));
        panel.handle_key(KeyCode::Left);
        assert_eq!(panel.form.value(Setting::Radio(XOR, R::Band)), "5");
        assert_eq!(panel.form.value(Setting::Radio(XOR, R::Channel)), "");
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
        let payload = form(&[(Setting::Led, "on")]).payload(MAC, None).unwrap();
        let seen = std::sync::Mutex::new(Vec::new());
        let result = submit(
            &server.client,
            &server.config,
            &server.token,
            &payload,
            Duration::ZERO,
            Duration::ZERO,
            |id, task| {
                seen.lock()
                    .unwrap()
                    .push((id.to_string(), task.failure_reason.clone()))
            },
        )
        .await;
        // The view hears about the task as soon as it exists, then each status.
        assert_eq!(
            seen.into_inner().unwrap(),
            [
                ("t1".to_string(), None),
                ("t1".to_string(), Some("AP not joined".to_string()))
            ]
        );
        assert_eq!(result.task_id.as_deref(), Ok("t1"));
        assert!(matches!(&result.status,
            Some(Ok(task)) if task.failure_reason.as_deref() == Some("AP not joined")));
        assert_eq!(
            server.requests()[0].body["apList"],
            json!([{"macAddress": MAC}])
        );
    }
}
