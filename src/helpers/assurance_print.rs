// src/helpers/assurance_print.rs
// Table output for Assurance events, issues, trends and statistics.

use crate::api::assurance::{
    TrendPoint, display_value,
    events::{AssuranceEvent, severity_label},
    format_bytes, format_number, format_opt_ms,
    issues::AssuranceIssue,
    networkdevices::{AssuranceDevice, InterfaceStats},
    truncate,
};
use prettytable::{Table, row};

fn opt(value: Option<&str>) -> &str {
    value.filter(|v| !v.is_empty()).unwrap_or("N/A")
}

/// Two-column table that skips empty values.
pub struct Fields(Table);

impl Default for Fields {
    fn default() -> Self {
        Self::new()
    }
}

impl Fields {
    pub fn new() -> Self {
        Self(Table::new())
    }

    pub fn add(&mut self, label: &str, value: impl Into<String>) -> &mut Self {
        let value = value.into();
        if !value.is_empty() && value != "N/A" {
            self.0.add_row(row![label, value]);
        }
        self
    }

    pub fn print(&self) {
        if !self.0.is_empty() {
            self.0.printstd();
        }
    }
}

pub fn event_result(event: &AssuranceEvent) -> String {
    let mut parts = Vec::new();
    if let Some(status) = event.result_status.as_deref().filter(|s| !s.is_empty()) {
        parts.push(status.to_string());
    }
    if let Some(category) = event.failure_category.as_deref().filter(|s| !s.is_empty()) {
        parts.push(category.to_string());
    }
    let severity = severity_label(event.severity);
    if parts.is_empty() && !severity.is_empty() {
        parts.push(severity.to_string());
    }
    parts.join(" / ")
}

pub fn print_events(events: &[AssuranceEvent]) {
    if events.is_empty() {
        println!("No events found.");
        return;
    }
    let mut table = Table::new();
    table.add_row(row!["Time", "Event", "Result", "Where", "Details", "ID"]);
    for event in events {
        let mut row = row![
            format_opt_ms(event.timestamp),
            opt(event.name.as_deref()),
            event_result(event),
            truncate(&event.location(), 40),
            truncate(&event.summary(), 60),
            opt(event.id.as_deref()),
        ];
        if event.is_failure() {
            row.iter_mut().for_each(|cell| {
                cell.style(prettytable::Attr::ForegroundColor(prettytable::color::RED))
            });
        }
        table.add_row(row);
    }
    table.printstd();
}

pub fn print_event_detail(event: &AssuranceEvent) {
    let mut fields = Fields::new();
    fields
        .add("Event", opt(event.name.as_deref()))
        .add("ID", opt(event.id.as_deref()))
        .add("Time", format_opt_ms(event.timestamp))
        .add("Family", opt(event.device_family.as_deref()))
        .add("Type", opt(event.message_type.as_deref()))
        .add("Severity", severity_label(event.severity))
        .add("Result", event_result(event))
        .add("Reason", opt(event.reason_description.as_deref()))
        .add("Sub-reason", opt(event.sub_reason_description.as_deref()))
        .add("Details", opt(event.details.as_deref()))
        .add("Device", opt(event.network_device_name.as_deref()))
        .add("Device IP", opt(event.management_ip_address.as_deref()))
        .add("Interface", opt(event.connected_interface_name.as_deref()))
        .add("Client MAC", opt(event.client_mac.as_deref()))
        .add("Client IP", opt(event.ipv4.as_deref()))
        .add("Username", opt(event.username.as_deref()))
        .add("AP MAC", opt(event.ap_mac.as_deref()))
        .add("WLC", opt(event.wlc_name.as_deref()))
        .add("SSID", opt(event.ssid.as_deref()))
        .add("VLAN", opt(event.vlan_id.as_deref()))
        .add("Band", opt(event.frequency.as_deref()))
        .add("Roam type", opt(event.roam_type.as_deref()))
        .add(
            "Assoc RSSI / SNR",
            match (event.assoc_rssi, event.assoc_snr) {
                (None, None) => String::new(),
                (rssi, snr) => format!(
                    "{} dBm / {} dB",
                    rssi.map_or("?".into(), |v| v.to_string()),
                    snr.map_or("?".into(), |v| v.to_string())
                ),
            },
        )
        .add("Site", opt(event.site_hierarchy.as_deref()));
    for key in [
        "failureIpAddress",
        "authServerIp",
        "dhcpServerIp",
        "auditSessionId",
    ] {
        if let Some(value) = event.other.get(key) {
            fields.add(key, display_value(Some(value)));
        }
    }
    fields.print();

    if !event.child_events.is_empty() {
        println!("\nOnboarding steps:");
        let mut table = Table::new();
        table.add_row(row!["Time", "Step", "Result", "Reason"]);
        for child in &event.child_events {
            let result = [
                child.result_status.as_deref(),
                child.failure_category.as_deref(),
            ]
            .into_iter()
            .flatten()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" / ");
            let reason = [
                child.reason_description.as_deref(),
                child.sub_reason_description.as_deref(),
                child.details.as_deref(),
            ]
            .into_iter()
            .flatten()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" — ");
            table.add_row(row![
                format_opt_ms(child.timestamp),
                opt(child.name.as_deref()),
                result,
                truncate(&reason, 70),
            ]);
        }
        table.printstd();
    }
}

pub fn print_issues(issues: &[AssuranceIssue]) {
    if issues.is_empty() {
        println!("No issues found.");
        return;
    }
    let mut table = Table::new();
    table.add_row(row![
        "Priority",
        "Status",
        "Issue",
        "Category",
        "Last seen",
        "Site",
        "ID"
    ]);
    for issue in issues {
        table.add_row(row![
            opt(issue.priority.as_deref()),
            opt(issue.status.as_deref()),
            truncate(issue.title(), 60),
            opt(issue.category.as_deref()),
            format_opt_ms(issue.most_recent_occurred_time),
            truncate(opt(issue.site_hierarchy.as_deref()), 30),
            opt(issue.issue_id.as_deref()),
        ]);
    }
    table.printstd();
}

pub fn print_issue_detail(issue: &AssuranceIssue) {
    let mut fields = Fields::new();
    fields
        .add("Issue", issue.title())
        .add("ID", opt(issue.issue_id.as_deref()))
        .add("Priority", opt(issue.priority.as_deref()))
        .add("Severity", opt(issue.severity.as_deref()))
        .add("Status", opt(issue.status.as_deref()))
        .add("Category", opt(issue.category.as_deref()))
        .add("Device type", opt(issue.device_type.as_deref()))
        .add(
            "Affects",
            format!(
                "{} {}",
                opt(issue.entity_type.as_deref()),
                opt(issue.entity_id.as_deref())
            ),
        )
        .add("First seen", format_opt_ms(issue.first_occurred_time))
        .add("Last seen", format_opt_ms(issue.most_recent_occurred_time))
        .add("Site", opt(issue.site_hierarchy.as_deref()))
        .add(
            "Updated",
            match issue.updated_by.as_deref() {
                Some(by) if !by.is_empty() => {
                    format!("{} by {}", format_opt_ms(issue.updated_time), by)
                }
                _ => String::new(),
            },
        )
        .add("Notes", opt(issue.notes.as_deref()));
    for attr in &issue.additional_attributes {
        if let Some(key) = &attr.key {
            fields.add(key, display_value(attr.value.as_ref()));
        }
    }
    fields.print();

    if let Some(description) = issue.description.as_deref().filter(|d| !d.is_empty()) {
        println!("\n{description}");
    }
    print_suggested_actions(issue);
}

pub fn print_suggested_actions(issue: &AssuranceIssue) {
    if issue.suggested_actions.is_empty() {
        return;
    }
    println!("\nSuggested actions:");
    for (i, action) in issue.suggested_actions.iter().enumerate() {
        println!("  {}. {}", i + 1, opt(action.message.as_deref()));
        for step in &action.steps {
            let text = step
                .description
                .as_deref()
                .filter(|d| !d.is_empty())
                .or(step.command.as_deref())
                .unwrap_or_default();
            println!("     - {text}");
            if let Some(command) = step
                .command
                .as_deref()
                .filter(|c| !c.is_empty() && *c != text)
            {
                println!("       $ {command}");
            }
        }
    }
}

pub fn print_client_trend(points: &[TrendPoint]) {
    if points.is_empty() {
        println!("No trend data for this window.");
        return;
    }
    let mut table = Table::new();
    table.add_row(row![
        "Time",
        "Health",
        "RSSI avg (min)",
        "SNR",
        "Data rate",
        "Usage",
        "Connected to",
        "SSID / band"
    ]);
    for p in points {
        let rssi = match (p.aggregate("rssi", "avg"), p.aggregate("rssi", "min")) {
            (None, None) => "N/A".to_string(),
            (avg, min) => format!("{} ({})", format_number(avg, 0), format_number(min, 0)),
        };
        let ssid_band = [p.attribute("ssid"), p.attribute("band")]
            .into_iter()
            .flatten()
            .map(|v| display_value(Some(v)))
            .collect::<Vec<_>>()
            .join(" / ");
        table.add_row(row![
            crate::api::assurance::format_ms(p.timestamp),
            format_number(p.aggregate("overallScore", "avg"), 1),
            rssi,
            format_number(p.aggregate("snr", "avg"), 0),
            format_number(p.aggregate("dataRate", "avg"), 0),
            format_bytes(p.aggregate("usage", "sum")),
            display_value(p.attribute("connectedNetworkDeviceName")),
            if ssid_band.is_empty() {
                "N/A".to_string()
            } else {
                ssid_band
            },
        ]);
    }
    table.printstd();
}

pub fn print_device_trend(points: &[TrendPoint]) {
    if points.is_empty() {
        println!("No trend data for this window.");
        return;
    }
    let mut table = Table::new();
    table.add_row(row!["Time", "Health", "CPU avg %", "CPU max %", "Memory %"]);
    for p in points {
        table.add_row(row![
            crate::api::assurance::format_ms(p.timestamp),
            format_number(p.aggregate("overallHealthScore", "avg"), 1),
            format_number(p.aggregate("cpuUtilization", "avg"), 1),
            format_number(p.aggregate("cpuUtilization", "max"), 1),
            format_number(p.aggregate("memoryUtilization", "avg"), 1),
        ]);
    }
    table.printstd();
}

fn score(value: Option<f64>) -> String {
    format_number(value, 0)
}

pub fn print_device_metrics(device: &AssuranceDevice) {
    let m = device.metrics_details.clone().unwrap_or_default();
    let mut fields = Fields::new();
    fields
        .add("Device", opt(device.name.as_deref()))
        .add(
            "Management IP",
            opt(device.management_ip_address.as_deref()),
        )
        .add(
            "Family / role",
            format!(
                "{} / {}",
                opt(device.device_family.as_deref()),
                opt(device.device_role.as_deref())
            ),
        )
        .add("Platform", opt(device.platform_id.as_deref()))
        .add("Software", opt(device.software_version.as_deref()))
        .add("Reachability", opt(device.communication_state.as_deref()))
        .add("Collection", opt(device.collection_status.as_deref()))
        .add("Last boot", format_opt_ms(device.last_boot_time))
        .add("Site", opt(device.site_hierarchy.as_deref()))
        .add(
            "Maintenance mode",
            device
                .maintenance_mode_enabled
                .map(|m| if m { "yes" } else { "no" }.to_string())
                .unwrap_or_default(),
        )
        .add(
            "Clients (wired / wireless)",
            match (device.wired_client_count, device.wireless_client_count) {
                (None, None) => device
                    .client_count
                    .map(|c| c.to_string())
                    .unwrap_or_default(),
                (wired, wireless) => format!("{} / {}", wired.unwrap_or(0), wireless.unwrap_or(0)),
            },
        )
        .add("Health score", score(m.overall_health_score))
        .add(
            "CPU",
            match m.cpu_utilization {
                Some(cpu) => format!("{cpu:.1}% (score {})", score(m.cpu_score)),
                None => String::new(),
            },
        )
        .add(
            "Memory",
            match m.memory_utilization {
                Some(mem) => format!("{mem:.1}% (score {})", score(m.memory_score)),
                None => String::new(),
            },
        )
        .add(
            "Temperature",
            match (m.avg_temperature, m.max_temperature) {
                (None, None) => String::new(),
                (avg, max) => format!(
                    "avg {} / max {} °C",
                    format_number(avg, 1),
                    format_number(max, 1)
                ),
            },
        )
        .add("Error score", score(m.error_score))
        .add("Discard score", score(m.discard_score))
        .add("Link utilization score", score(m.link_utilization_score))
        .add("Inter-device link score", score(m.inter_device_link_score))
        .add("APs", score(m.ap_count))
        .add("Air quality score", score(m.air_quality_score))
        .add("Interference score", score(m.interference_score))
        .add("Noise score", score(m.noise_score))
        .add("Utilization score", score(m.utilization_score))
        .add("Interfaces with errors", m.error_interfaces.join(", "))
        .add("Interfaces with discards", m.discard_interfaces.join(", "))
        .add(
            "Highly utilized interfaces",
            m.high_link_utilization_interfaces.join(", "),
        )
        .add(
            "Down inter-device links",
            m.inter_device_connected_down_interfaces.join(", "),
        );
    fields.print();
}

pub fn print_interface_stats(interfaces: &[InterfaceStats]) {
    if interfaces.is_empty() {
        println!("No interfaces found.");
        return;
    }
    let mut table = Table::new();
    table.add_row(row![
        "Interface",
        "Status",
        "Speed",
        "VLAN / mode",
        "Rx %",
        "Tx %",
        "Rx errors",
        "Tx errors",
        "Rx discards",
        "Tx discards",
        "Description"
    ]);
    for i in interfaces {
        let status = format!(
            "{}/{}",
            opt(i.admin_status.as_deref()),
            opt(i.oper_status.as_deref())
        );
        let mut row = row![
            opt(i.name.as_deref()),
            status,
            opt(i.speed.as_deref()),
            format!(
                "{} / {}",
                opt(i.vlan_id.as_deref()),
                opt(i.port_mode.as_deref())
            ),
            format_number(i.rx_utilization, 1),
            format_number(i.tx_utilization, 1),
            format_number(i.rx_error, 0),
            format_number(i.tx_error, 0),
            format_number(i.rx_discards, 0),
            format_number(i.tx_discards, 0),
            truncate(opt(i.description.as_deref()), 30),
        ];
        if i.problem_count() > 0.0 {
            row.iter_mut().for_each(|cell| {
                cell.style(prettytable::Attr::ForegroundColor(prettytable::color::RED))
            });
        }
        table.add_row(row);
    }
    table.printstd();
}
