// src/tui/eventdetail.rs
// Readable view of one Assurance event: grouped, labelled fields and the step-by-step
// child events of a wireless client event, instead of the raw API attributes.

use ratatui::{
    style::{Color, Modifier, Style},
    text::{Line, Span},
};
use serde_json::{Map, Value};

use super::issuedetail::{humanize_key, humanize_value};
use crate::api::assurance::{events::AssuranceEvent, events::severity_label, format_ms};

/// Groups shown in order; any other non-empty field goes under "Other details".
const SECTIONS: [(&str, &[&str]); 4] = [
    (
        "Result",
        &[
            "resultStatus",
            "failureCategory",
            "reasonDescription",
            "subReasonDescription",
            "details",
            "eventStatus",
            "lastApDisconnectReason",
            "lastApResetType",
            "wirelessClientEventStartTime",
            "wirelessClientEventEndTime",
        ],
    ),
    (
        "Client",
        &[
            "username",
            "clientMac",
            "identifier",
            "ipv4",
            "ipv6",
            "isPrivateMac",
            "ssid",
            "vlanId",
            "frequency",
            "radioChannelSlot",
            "roamType",
            "assocRssi",
            "assocSnr",
            "authServerIp",
            "dhcpServerIp",
            "failureIpAddress",
            "udnName",
            "duid",
            "auditSessionId",
        ],
    ),
    (
        "Where",
        &[
            "networkDeviceName",
            "managementIpAddress",
            "apMac",
            "apRole",
            "wlcName",
            "connectedInterfaceName",
            "apSwitchName",
            "switchNumber",
            "deviceFamily",
            "siteHierarchy",
        ],
    ),
    (
        "AP and radio",
        &[
            "apRadioOperationState",
            "currentRadioPowerLevel",
            "previousRadioPowerLevel",
            "oldRadioChannelList",
            "newRadioChannelList",
            "oldRadioChannelWidth",
            "newRadioChannelWidth",
            "radioNoise",
            "radioInterference",
            "radioChannelUtilization",
            "affectedClients",
            "candidateAPs",
            "invalidIeAPs",
            "missingResponseAPs",
        ],
    ),
];

/// Shown in the heading, or only useful to the API.
const HIDDEN: [&str; 14] = [
    "id",
    "name",
    "timestamp",
    "severity",
    "childEvents",
    "messageType",
    "siteHierarchyId",
    "networkDeviceId",
    "wlcId",
    "apSwitchId",
    "udnId",
    "instanceId",
    "facility",
    "mnemonic",
];

fn label(key: &str) -> String {
    match key {
        "clientMac" => "Client MAC".into(),
        "assocRssi" => "Association RSSI".into(),
        "assocSnr" => "Association SNR".into(),
        "networkDeviceName" => "Device".into(),
        "wlcName" => "Controller".into(),
        "connectedInterfaceName" => "Switch port".into(),
        "siteHierarchy" => "Site".into(),
        "wirelessClientEventStartTime" => "Started".into(),
        "wirelessClientEventEndTime" => "Ended".into(),
        "isPrivateMac" => "Random MAC".into(),
        _ => humanize_key(key),
    }
}

/// `CL_SUCCESS` -> `Success`, `CL_FAIL_DHCP` -> `Fail DHCP`.
fn status_text(status: &str) -> String {
    humanize_value(status.strip_prefix("CL_").unwrap_or(status))
}

fn is_failure(status: &str) -> bool {
    let s = status.to_ascii_uppercase();
    s.contains("FAIL") || s.contains("ERROR") || s.contains("TIMEOUT")
}

fn value_text(key: &str, value: &Value) -> Option<String> {
    let text = match value {
        Value::Null => return None,
        Value::Bool(b) => if *b { "yes" } else { "no" }.to_string(),
        Value::Number(n) => {
            let lower = key.to_ascii_lowercase();
            match n.as_i64() {
                Some(ms) if lower.ends_with("time") && ms > 1_000_000_000_000 => format_ms(ms),
                _ => n.to_string(),
            }
        }
        Value::String(s) if s.trim().is_empty() => return None,
        Value::String(s) if key == "resultStatus" => status_text(s),
        Value::String(s) => s.clone(),
        Value::Array(items) => {
            let parts: Vec<String> = items.iter().filter_map(|v| value_text(key, v)).collect();
            if parts.is_empty() {
                return None;
            }
            parts.join(", ")
        }
        Value::Object(_) => value.to_string(),
    };
    Some(match key {
        "assocRssi" => format!("{text} dBm"),
        "assocSnr" => format!("{text} dB"),
        _ => text,
    })
}

fn heading(text: &str) -> Line<'static> {
    Line::styled(
        text.to_string(),
        Style::default()
            .fg(Color::Yellow)
            .add_modifier(Modifier::BOLD),
    )
}

fn field(label: String, value: String, color: Option<Color>) -> Line<'static> {
    Line::from(vec![
        Span::styled(format!("  {label:<22} "), Style::default().fg(Color::Gray)),
        Span::styled(
            value,
            color.map_or_else(Style::default, |c| Style::default().fg(c)),
        ),
    ])
}

/// Every attribute of the event as returned by the API, sorted by key.
fn attributes(event: &AssuranceEvent) -> Map<String, Value> {
    match serde_json::to_value(event) {
        Ok(Value::Object(map)) => map,
        _ => Map::new(),
    }
}

pub fn lines(event: &AssuranceEvent, raw: bool) -> Vec<Line<'static>> {
    let attrs = attributes(event);
    let mut lines = vec![Line::styled(
        format!(
            "{}  {}",
            event.timestamp.map(format_ms).unwrap_or_default(),
            event.name.as_deref().unwrap_or("Event")
        ),
        Style::default().add_modifier(Modifier::BOLD),
    )];
    if raw {
        lines.push(Line::raw(""));
        for (key, value) in &attrs {
            if !value.is_null() && key != "childEvents" {
                lines.push(field(
                    key.clone(),
                    value_text(key, value).unwrap_or_default(),
                    None,
                ));
            }
        }
        for (n, child) in event.child_events.iter().enumerate() {
            lines.push(heading(&format!("childEvents[{n}]")));
            if let Ok(Value::Object(map)) = serde_json::to_value(child) {
                for (key, value) in map.iter().filter(|(_, v)| !v.is_null()) {
                    lines.push(field(
                        key.clone(),
                        value_text(key, value).unwrap_or_default(),
                        None,
                    ));
                }
            }
        }
        return lines;
    }
    let severity = severity_label(event.severity);
    if !severity.is_empty() {
        lines.push(Line::styled(
            format!("Severity: {severity}"),
            Style::default().fg(Color::DarkGray),
        ));
    }

    let mut shown: Vec<&str> = HIDDEN.to_vec();
    for (title, keys) in SECTIONS {
        let entries: Vec<Line> = keys
            .iter()
            .filter_map(|key| {
                let value = value_text(key, attrs.get(*key)?)?;
                let color = match *key {
                    "resultStatus" | "failureCategory"
                        if is_failure(&value) || *key == "failureCategory" =>
                    {
                        Some(Color::Red)
                    }
                    "resultStatus" => Some(Color::Green),
                    _ => None,
                };
                Some(field(label(key), value, color))
            })
            .collect();
        shown.extend(keys.iter());
        if !entries.is_empty() {
            lines.push(Line::raw(""));
            lines.push(heading(title));
            lines.extend(entries);
        }
    }

    if !event.child_events.is_empty() {
        lines.push(Line::raw(""));
        lines.push(heading("Steps"));
        let first = event.child_events.iter().filter_map(|c| c.timestamp).min();
        for child in &event.child_events {
            let when = match (child.timestamp, first) {
                (Some(t), Some(first)) if t == first => format_ms(t),
                (Some(t), Some(first)) => format!("+{:.3}s", (t - first) as f64 / 1000.0),
                _ => String::new(),
            };
            let status = child.result_status.as_deref().unwrap_or_default();
            let (mark, color) = if status.is_empty() {
                (" ", Color::Gray)
            } else if is_failure(status) {
                ("✗", Color::Red)
            } else {
                ("✓", Color::Green)
            };
            let reason = child
                .reason_description
                .clone()
                .or(child.sub_reason_description.clone())
                .or_else(|| {
                    child
                        .reason_code
                        .as_deref()
                        .filter(|c| !matches!(*c, "" | "0"))
                        .map(|c| format!("reason code {c}"))
                });
            let mut spans = vec![
                Span::styled(
                    format!("  {when:>19}  "),
                    Style::default().fg(Color::DarkGray),
                ),
                Span::styled(format!("{mark} "), Style::default().fg(color)),
                Span::raw(child.name.clone().unwrap_or_default()),
            ];
            let extra: Vec<String> = [child.details.clone(), reason]
                .into_iter()
                .flatten()
                .filter(|s| !s.trim().is_empty())
                .collect();
            if !extra.is_empty() {
                spans.push(Span::styled(
                    format!(" — {}", extra.join(" · ")),
                    Style::default().fg(Color::Gray),
                ));
            }
            if is_failure(status) {
                spans.push(Span::styled(
                    format!(" ({})", status_text(status)),
                    Style::default().fg(Color::Red),
                ));
            }
            lines.push(Line::from(spans));
        }
    }

    let other: Vec<Line> = attrs
        .iter()
        .filter(|(key, _)| !key.starts_with('_') && !shown.contains(&key.as_str()))
        .filter_map(|(key, value)| Some(field(label(key), value_text(key, value)?, None)))
        .collect();
    if !other.is_empty() {
        lines.push(Line::raw(""));
        lines.push(heading("Other details"));
        lines.extend(other);
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(lines: &[Line]) -> String {
        lines
            .iter()
            .map(|l| {
                l.spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn groups_fields_and_lists_child_events_as_steps() {
        let event: AssuranceEvent = serde_json::from_value(serde_json::json!({
            "id": "e1", "name": "INTRA-WLC Roaming", "timestamp": 1798481943895i64,
            "resultStatus": "CL_SUCCESS", "apMac": "F8:C6:50:B7:42:B0", "apRole": "Local",
            "assocRssi": -36, "assocSnr": 60, "authServerIp": "10.100.172.143",
            "ssid": "VUMCEmployee", "siteHierarchyId": "/a/b/", "isPrivateMac": false,
            "someNewField": "kept",
            "childEvents": [
                {"name": "Association Start", "timestamp": 1798481943895i64,
                 "details": "802.11 Assoc Request", "reasonCode": "1169",
                 "resultStatus": "CL_SUCCESS", "failureCategory": null},
                {"name": "DHCP", "timestamp": 1798481943959i64, "reasonCode": "0",
                 "resultStatus": "CL_FAIL_DHCP_TIMEOUT"}
            ]
        }))
        .unwrap();
        let shown = text(&lines(&event, false));
        for expected in [
            "Result",
            "Success",
            "Association RSSI       -36 dBm",
            "Association SNR        60 dB",
            "Auth server IP         10.100.172.143",
            "Random MAC             no",
            "AP MAC                 F8:C6:50:B7:42:B0",
            "Steps",
            "✓ Association Start — 802.11 Assoc Request · reason code 1169",
            "+0.064s  ✗ DHCP (Fail DHCP timeout)",
            "Other details",
            "Some new field         kept",
        ] {
            assert!(
                shown.contains(expected),
                "missing {expected:?} in:\n{shown}"
            );
        }
        for hidden in ["siteHierarchyId", "Site hierarchy ID", "{", "\"apMac\""] {
            assert!(!shown.contains(hidden), "{hidden:?} shown in:\n{shown}");
        }
        assert!(text(&lines(&event, true)).contains("siteHierarchyId"));
    }
}
