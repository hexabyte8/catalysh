// src/tui/issuedetail.rs
// Turns the loosely typed attributes on an Assurance issue into labelled, grouped
// details, and orders issue lists for the TUI.

use std::cmp::Ordering;

use serde_json::Value;

use crate::api::assurance::{format_ms, issues::AssuranceIssue};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum IssueSort {
    #[default]
    Recent,
    Priority,
    Site,
}

impl IssueSort {
    pub fn next(self) -> Self {
        match self {
            Self::Recent => Self::Priority,
            Self::Priority => Self::Site,
            Self::Site => Self::Recent,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Recent => "most recent",
            Self::Priority => "priority",
            Self::Site => "site",
        }
    }

    pub fn apply(self, issues: &mut [AssuranceIssue]) {
        let recent = |a: &AssuranceIssue, b: &AssuranceIssue| {
            b.most_recent_occurred_time
                .cmp(&a.most_recent_occurred_time)
        };
        // Unknown priorities and sites sort last.
        let priority = |i: &AssuranceIssue| {
            i.priority
                .as_deref()
                .and_then(|p| p.trim_start_matches(['P', 'p']).parse::<u8>().ok())
                .unwrap_or(u8::MAX)
        };
        let site = |i: &AssuranceIssue| {
            i.site_hierarchy
                .as_deref()
                .filter(|s| !s.is_empty())
                .map(str::to_ascii_lowercase)
        };
        let by_site = |a: &AssuranceIssue, b: &AssuranceIssue| match (site(a), site(b)) {
            (Some(x), Some(y)) => x.cmp(&y),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => Ordering::Equal,
        };
        match self {
            Self::Recent => issues.sort_by(recent),
            Self::Priority => {
                issues.sort_by(|a, b| priority(a).cmp(&priority(b)).then_with(|| recent(a, b)))
            }
            Self::Site => issues.sort_by(|a, b| {
                by_site(a, b)
                    .then_with(|| priority(a).cmp(&priority(b)))
                    .then_with(|| recent(a, b))
            }),
        }
    }
}

const DEVICE: &str = "Affected device";
const LOCATION: &str = "Location";
const CONNECTIVITY: &str = "Connectivity";
const EVENT: &str = "Event";
const OTHER: &str = "Other details";
pub const SECTIONS: [&str; 5] = [DEVICE, LOCATION, CONNECTIVITY, EVENT, OTHER];

/// Section and label for attributes Catalyst Center commonly returns.
fn known(key: &str) -> Option<(&'static str, &'static str)> {
    Some(match key {
        "nwDeviceName" | "deviceName" | "networkDeviceName" | "hostname" => (DEVICE, "Name"),
        "deviceUuid" | "networkDeviceId" => (DEVICE, "Device UUID"),
        "managementIpAddr" | "managementIpAddress" | "networkDeviceIpAddress" => {
            (DEVICE, "Management IP")
        }
        "macAddress" => (DEVICE, "MAC address"),
        "apMac" => (DEVICE, "AP MAC"),
        "platformId" => (DEVICE, "Platform"),
        "serialNumber" => (DEVICE, "Serial number"),
        "deviceType" => (DEVICE, "Device type"),
        "platformType" => (DEVICE, "Platform type"),
        "deviceFamily" => (DEVICE, "Family"),
        "deviceRole" => (DEVICE, "Role"),
        "deviceOS" | "softwareVersion" => (DEVICE, "Software version"),
        "apStatus" => (DEVICE, "AP status"),
        "reachabilityStatus" => (DEVICE, "Reachability"),
        "siteHierarchy" | "siteName" => (LOCATION, "Site"),
        "areaName" => (LOCATION, "Area"),
        "buildingName" => (LOCATION, "Building"),
        "floorName" => (LOCATION, "Floor"),
        "siteType" => (LOCATION, "Site type"),
        "connectedWlcName" | "wlcName" => (CONNECTIVITY, "Controller"),
        "connectedWlcIp" | "wlcIp" => (CONNECTIVITY, "Controller IP"),
        "switchName" | "connectedSwitchName" => (CONNECTIVITY, "Switch"),
        "switchIp" => (CONNECTIVITY, "Switch IP"),
        "interfaceName" | "connectedInterface" | "connectedInterfaceName" => {
            (CONNECTIVITY, "Interface")
        }
        "ssid" => (CONNECTIVITY, "SSID"),
        "vlanId" => (CONNECTIVITY, "VLAN"),
        "clientMac" => (CONNECTIVITY, "Client MAC"),
        "frequency" | "band" => (CONNECTIVITY, "Band"),
        "timeInMillis" | "_eventTime" => (EVENT, "Event time"),
        "eventSource" => (EVENT, "Source"),
        "scope" => (EVENT, "Scope"),
        _ => return None,
    })
}

/// Attributes that are internal bookkeeping, already in the issue header, or only
/// meaningful as identifiers to other APIs.
fn hidden(key: &str) -> bool {
    key.starts_with('_')
        || matches!(
            key,
            "priority"
                | "severity"
                | "status"
                | "category"
                | "entityType"
                | "entityId"
                | "eventUniqueId"
                | "timestring"
                | "tagIdList"
        )
        || [
            "Id",
            "Ids",
            "IdList",
            "UUID",
            "Uuid",
            "HierarchyId",
            "GraphId",
        ]
        .iter()
        .any(|suffix| key.ends_with(suffix))
}

/// Turn a camelCase attribute name into a label: `connectedWlcIp` -> `Connected WLC IP`.
pub fn humanize_key(key: &str) -> String {
    const ACRONYMS: [&str; 19] = [
        "ap", "ip", "mac", "wlc", "os", "ssid", "vlan", "rssi", "snr", "id", "dhcp", "udn", "duid",
        "wlan", "rf", "poe", "aaa", "ipv4", "ipv6",
    ];
    let mut words: Vec<String> = Vec::new();
    let chars: Vec<char> = key.trim_start_matches('_').chars().collect();
    for (i, c) in chars.iter().enumerate() {
        let boundary = i > 0
            && c.is_ascii_uppercase()
            && (chars[i - 1].is_ascii_lowercase()
                || chars.get(i + 1).is_some_and(|n| n.is_ascii_lowercase()));
        if words.is_empty() || boundary || *c == '_' {
            words.push(String::new());
        }
        if *c != '_' {
            words.last_mut().unwrap().push(*c);
        }
    }
    words
        .iter()
        .filter(|w| !w.is_empty())
        .enumerate()
        .map(|(i, w)| {
            let lower = w.to_ascii_lowercase();
            if let Some(version) = lower.strip_prefix("ipv") {
                format!("IPv{version}")
            } else if ACRONYMS.contains(&lower.as_str()) {
                lower.to_ascii_uppercase()
            } else if i == 0 {
                let mut c = lower.chars();
                c.next()
                    .map(|f| f.to_ascii_uppercase().to_string() + c.as_str())
                    .unwrap_or_default()
            } else {
                lower
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// `AP_DOWN` -> `AP down`, `network_device` -> `Network device`, `MEDIUM` -> `Medium`.
pub fn humanize_value(value: &str) -> String {
    if !value.contains('_') && value.chars().any(|c| c.is_ascii_lowercase()) {
        return value.to_string();
    }
    humanize_key(&value.to_ascii_lowercase())
}

fn text(value: &Value) -> Option<String> {
    match value {
        Value::Null => None,
        Value::String(s) if s.trim().is_empty() => None,
        Value::String(s) => Some(s.clone()),
        Value::Array(a) if a.is_empty() => None,
        Value::Array(a) => Some(a.iter().filter_map(text).collect::<Vec<_>>().join(", ")),
        other => Some(other.to_string()),
    }
}

/// Cisco serial numbers look like `FCW2313NVYM`: three letters, four digits, four characters.
fn looks_like_serial(value: &str) -> bool {
    let b = value.as_bytes();
    b.len() == 11
        && b[..3].iter().all(u8::is_ascii_uppercase)
        && b[3..7].iter().all(u8::is_ascii_digit)
        && b[7..].iter().all(u8::is_ascii_alphanumeric)
}

/// Every attribute on the issue, additional attributes first, without duplicates.
pub fn raw_attributes(issue: &AssuranceIssue) -> Vec<(String, Value)> {
    let mut seen = std::collections::HashSet::new();
    issue
        .additional_attributes
        .iter()
        .filter_map(|a| Some((a.key.clone()?, a.value.clone().unwrap_or(Value::Null))))
        .chain(issue.other.iter().map(|(k, v)| (k.clone(), v.clone())))
        .filter(|(k, v)| !v.is_null() && seen.insert(k.clone()))
        .collect()
}

/// Readable details grouped by section, in `SECTIONS` order.
pub fn sections(issue: &AssuranceIssue) -> Vec<(&'static str, Vec<(String, String)>)> {
    let mut grouped: Vec<(&'static str, Vec<(String, String)>)> =
        SECTIONS.iter().map(|s| (*s, Vec::new())).collect();
    for (key, value) in raw_attributes(issue) {
        let Some(mut shown) = text(&value) else {
            continue;
        };
        let (section, label) = match key.as_str() {
            // Assurance puts AP serial numbers in deviceModel.
            "deviceModel" if looks_like_serial(&shown) => (DEVICE, "Serial number".to_string()),
            "deviceModel" => (DEVICE, "Model".to_string()),
            _ => match known(&key) {
                Some((section, label)) => (section, label.to_string()),
                None if key != "deviceUuid" && hidden(&key) => continue,
                None => (OTHER, humanize_key(&key)),
            },
        };
        if label == "Event time" {
            match value.as_i64() {
                Some(ms) => shown = format_ms(ms),
                None => continue,
            }
        }
        if key.ends_with("Status") || key == "scope" {
            shown = humanize_value(&shown);
        }
        // Site is in the header; only repeat it when it differs.
        if label == "Site" && issue.site_hierarchy.as_deref() == Some(shown.as_str()) {
            continue;
        }
        let entries = &mut grouped.iter_mut().find(|(s, _)| *s == section).unwrap().1;
        // Several raw keys map to one label; keep the first value.
        if !entries.iter().any(|(l, _)| *l == label) {
            entries.push((label, shown));
        }
    }
    grouped.retain(|(_, entries)| !entries.is_empty());
    grouped
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn issue(value: Value) -> AssuranceIssue {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn labels_and_groups_ap_issue_attributes_without_internal_fields() {
        let issue = issue(json!({
            "issueId": "i1",
            "siteHierarchy": "Global/Nashville/TVC/TVC-04",
            "additionalAttributes": [
                {"key": "deviceType", "value": "Cisco 4800 Series Unified Access Points"},
                {"key": "deviceUuid", "value": "ccc9bcbc-635c-4d83-aa89-eac504739f78"},
                {"key": "switchUUID", "value": "dc798ef5-d6c9-4375-a254-65949e01c5e1"},
                {"key": "entityType", "value": "network_device"},
                {"key": "deviceOS", "value": "17.15.3.28"},
                {"key": "_eventTime", "value": 1791214532554_i64},
                {"key": "nwDeviceName", "value": "TVC-04-AP117"},
                {"key": "deviceGroupHierarchyId", "value": "/12ba/68e1/"},
                {"key": "_mostRecent", "value": 1798482705364_i64},
                {"key": "eventUniqueId", "value": "TVC-04-AP117"},
                {"key": "apMac", "value": "DC:8C:37:80:A4:20"},
                {"key": "timeInMillis", "value": 1791214532554_i64},
                {"key": "priority", "value": "P2"},
                {"key": "connectedWlcUUID", "value": "439a63d5-daa4-436d-b1a4-b7d4187ed6aa"},
                {"key": "buildingName", "value": "Global/Nashville/TVC"},
                {"key": "siteHierarchyGraphId", "value": "/cef8/7e1c/"},
                {"key": "tagIdList", "value": []},
                {"key": "apStatus", "value": "AP_DOWN"},
                {"key": "_primary_key", "value": "NetworkDevice:DC:8C:37:80:A4:20"},
                {"key": "floorName", "value": "Global/Nashville/TVC/TVC-04"},
                {"key": "siteHierarchy", "value": "Global/Nashville/TVC/TVC-04"},
                {"key": "deviceModel", "value": "FCW2313NVYM"},
                {"key": "connectedWlcIp", "value": "10.96.255.20"},
                {"key": "areaId", "value": "7e1cf1ec-8267-4538-9851-787e5085bf1d"},
                {"key": "siteId", "value": "d92d7ca6-ba51-4ceb-b775-c0c69569719f"},
                {"key": "deviceRole", "value": "Access Point"},
                {"key": "platformId", "value": "AIR-AP4800-B-K9"},
                {"key": "rogueCount", "value": 3}
            ]
        }));
        let sections = sections(&issue);
        let find = |label: &str| {
            sections
                .iter()
                .flat_map(|(section, e)| e.iter().map(move |(l, v)| (*section, l, v)))
                .find(|(_, l, _)| *l == label)
                .map(|(s, _, v)| (s, v.clone()))
        };
        assert_eq!(find("Name"), Some((DEVICE, "TVC-04-AP117".into())));
        assert_eq!(find("Serial number"), Some((DEVICE, "FCW2313NVYM".into())));
        assert_eq!(
            find("Software version"),
            Some((DEVICE, "17.15.3.28".into()))
        );
        assert_eq!(find("AP status"), Some((DEVICE, "AP down".into())));
        assert_eq!(
            find("Device UUID"),
            Some((DEVICE, "ccc9bcbc-635c-4d83-aa89-eac504739f78".into()))
        );
        assert_eq!(
            find("Controller IP"),
            Some((CONNECTIVITY, "10.96.255.20".into()))
        );
        assert_eq!(find("Floor").unwrap().0, LOCATION);
        assert_eq!(find("Event time").unwrap().1, format_ms(1791214532554));
        assert_eq!(find("Rogue count"), Some((OTHER, "3".into())));
        // Site repeats the header, so it is not listed again.
        assert_eq!(find("Site"), None);

        let shown: String = sections
            .iter()
            .flat_map(|(_, e)| e.iter().map(|(l, v)| format!("{l} {v}")))
            .collect::<Vec<_>>()
            .join("\n");
        for internal in [
            "_",
            "UUID 439a",
            "switch",
            "Hierarchy",
            "Graph",
            "Tag",
            "primary",
            "Unique",
            "P2",
            "d92d7ca6",
            "7e1cf1ec",
        ] {
            assert!(
                !shown.contains(internal),
                "{internal:?} leaked into:\n{shown}"
            );
        }
        assert_eq!(shown.matches("Event time").count(), 1);
    }

    #[test]
    fn humanizes_keys_and_enum_values() {
        assert_eq!(humanize_key("connectedWlcIp"), "Connected WLC IP");
        assert_eq!(humanize_key("deviceOS"), "Device OS");
        assert_eq!(humanize_key("rogue_ap_count"), "Rogue AP count");
        assert_eq!(humanize_value("network_device"), "Network device");
        assert_eq!(humanize_value("MEDIUM"), "Medium");
        assert_eq!(humanize_value("Access Point"), "Access Point");
    }

    #[test]
    fn sorts_by_priority_site_and_recency() {
        let mk = |id: &str, pri: Option<&str>, site: Option<&str>, at: i64| {
            issue(
                json!({"issueId": id, "priority": pri, "siteHierarchy": site,
                         "mostRecentOccurredTime": at}),
            )
        };
        let mut issues = vec![
            mk("a", Some("P3"), Some("Global/B"), 50),
            mk("b", Some("P1"), Some("Global/C"), 10),
            mk("c", None, None, 99),
            mk("d", Some("P1"), Some("global/a"), 20),
            mk("e", Some("P3"), Some("Global/B"), 60),
        ];
        let ids = |issues: &[AssuranceIssue]| {
            issues
                .iter()
                .map(|i| i.issue_id.clone().unwrap())
                .collect::<String>()
        };
        IssueSort::Priority.apply(&mut issues);
        assert_eq!(ids(&issues), "dbeac");
        IssueSort::Site.apply(&mut issues);
        assert_eq!(ids(&issues), "deabc");
        IssueSort::Recent.apply(&mut issues);
        assert_eq!(ids(&issues), "ceadb");
        assert_eq!(IssueSort::Recent.next().next().next(), IssueSort::Recent);
    }
}
