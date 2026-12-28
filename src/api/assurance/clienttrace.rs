// src/api/assurance/clienttrace.rs
// Gather everything Assurance knows about one client. Each section is fetched
// independently so one unavailable API does not hide the rest of the picture.

use super::{
    TimeWindow, TrendPoint,
    clients::find_client,
    events::{self, AssuranceEvent, EventFamily, EventQuery},
    issues::{self, AssuranceIssue, IssueQuery},
    networkdevices::{self, AssuranceDevice, InterfaceStats},
    normalize_mac, trends,
};
use crate::api::authentication::auth::Token;
use crate::api::clients::clientlist::ClientListItem;
use crate::app::config::Config;
use anyhow::Result;
use reqwest::Client;
use serde::Serialize;
use std::collections::BTreeMap;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Section<T> {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<T>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl<T> Section<T> {
    fn from(result: Result<T>) -> Self {
        match result {
            Ok(data) => Self {
                data: Some(data),
                error: None,
            },
            Err(e) => Self {
                data: None,
                error: Some(format!("{e:#}")),
            },
        }
    }

    fn skipped() -> Self {
        Self {
            data: None,
            error: None,
        }
    }
}

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrendSummary {
    pub samples: usize,
    pub avg_health: Option<f64>,
    pub min_health: Option<f64>,
    pub avg_rssi: Option<f64>,
    pub min_rssi: Option<f64>,
    pub avg_snr: Option<f64>,
    pub min_snr: Option<f64>,
    pub total_usage_bytes: Option<f64>,
    /// Devices/APs the client was connected to, in order of first appearance.
    pub connected_to: Vec<String>,
}

fn mean(values: &[f64]) -> Option<f64> {
    (!values.is_empty()).then(|| values.iter().sum::<f64>() / values.len() as f64)
}

fn min(values: &[f64]) -> Option<f64> {
    values.iter().copied().reduce(f64::min)
}

pub fn summarize_trend(points: &[TrendPoint]) -> TrendSummary {
    let collect = |name: &str, function: &str| -> Vec<f64> {
        points
            .iter()
            .filter_map(|p| p.aggregate(name, function))
            .collect()
    };
    let health = collect("overallScore", "avg");
    let rssi = collect("rssi", "avg");
    let rssi_min = collect("rssi", "min");
    let snr = collect("snr", "avg");
    let usage = collect("usage", "sum");
    let mut connected_to: Vec<String> = Vec::new();
    for name in points
        .iter()
        .filter_map(|p| p.attribute("connectedNetworkDeviceName"))
        .filter_map(|v| v.as_str())
        .filter(|s| !s.is_empty())
    {
        if !connected_to.iter().any(|c| c == name) {
            connected_to.push(name.to_string());
        }
    }
    TrendSummary {
        samples: points.len(),
        avg_health: mean(&health),
        min_health: min(&health),
        avg_rssi: mean(&rssi),
        min_rssi: min(&rssi_min).or(min(&rssi)),
        avg_snr: mean(&snr),
        min_snr: min(&snr),
        total_usage_bytes: (!usage.is_empty()).then(|| usage.iter().sum()),
        connected_to,
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClientTrace {
    pub client: ClientListItem,
    pub window: TimeWindow,
    pub connected_device: Section<AssuranceDevice>,
    pub connected_port: Section<InterfaceStats>,
    pub issues: Section<Vec<AssuranceIssue>>,
    pub events: Section<Vec<AssuranceEvent>>,
    pub trend: Section<Vec<TrendPoint>>,
    pub trend_summary: Option<TrendSummary>,
}

impl ClientTrace {
    pub fn is_wired(&self) -> bool {
        self.client
            .client_type
            .as_deref()
            .is_some_and(|t| t.eq_ignore_ascii_case("wired"))
    }

    /// Plain-language observations that point at the likely cause.
    pub fn findings(&self) -> Vec<String> {
        let mut findings = Vec::new();
        let client = &self.client;

        if let Some(status) = client.connection_status.as_deref()
            && !status.eq_ignore_ascii_case("connected")
        {
            findings.push(format!("Client is currently {status}."));
        }
        if let Some(score) = client.health.as_ref().and_then(|h| h.overall_score) {
            match score {
                1..=3 => findings.push(format!("Client health is poor ({score}/10).")),
                4..=7 => findings.push(format!("Client health is fair ({score}/10).")),
                _ => {}
            }
        }
        if let Some(conn) = &client.connection {
            let thresholds = client.health.as_ref();
            let rssi_limit = thresholds.and_then(|h| h.rssi_threshold).unwrap_or(-72.0);
            let snr_limit = thresholds.and_then(|h| h.snr_threshold).unwrap_or(9.0);
            if let Some(rssi) = conn.rssi.filter(|r| *r < rssi_limit) {
                findings.push(format!(
                    "Weak signal: RSSI {rssi:.0} dBm is below the {rssi_limit:.0} dBm threshold."
                ));
            }
            if let Some(snr) = conn.snr.filter(|s| *s < snr_limit) {
                findings.push(format!(
                    "Noisy RF: SNR {snr:.0} dB is below the {snr_limit:.0} dB threshold."
                ));
            }
        }
        if let Some(reason) = client
            .onboarding
            .as_ref()
            .and_then(|o| o.latest_failure_reason.as_deref())
            // Catalyst Center reports "SUCCESS" (or similar) when the last onboarding worked.
            .filter(|r| {
                !r.is_empty()
                    && !["success", "none", "n/a", "na"]
                        .iter()
                        .any(|ok| r.trim().eq_ignore_ascii_case(ok))
            })
        {
            findings.push(format!("Latest onboarding failure: {reason}."));
        }
        if let Some(onboarding) = &client.onboarding
            && let Some(failed) = onboarding.failed_roaming_count.filter(|c| *c > 0)
        {
            findings.push(format!(
                "{failed} failed roam(s) out of {} attempt(s).",
                onboarding.total_roaming_attempts.unwrap_or(failed)
            ));
        }

        if let Some(events) = &self.events.data {
            let failures: Vec<_> = events.iter().filter(|e| e.is_failure()).collect();
            if !failures.is_empty() {
                let mut by_kind: BTreeMap<String, usize> = BTreeMap::new();
                for event in &failures {
                    let kind = event
                        .failure_category
                        .clone()
                        .filter(|c| !c.is_empty())
                        .or_else(|| event.name.clone())
                        .unwrap_or_else(|| "unknown".to_string());
                    *by_kind.entry(kind).or_default() += 1;
                }
                let (kind, count) = by_kind.iter().max_by_key(|(_, c)| **c).unwrap();
                findings.push(format!(
                    "{} of the last {} event(s) failed; most common: {kind} ({count}).",
                    failures.len(),
                    events.len()
                ));
            }
        }
        if let Some(issues) = &self.issues.data {
            let active: Vec<_> = issues
                .iter()
                .filter(|i| i.status.as_deref() == Some("active"))
                .collect();
            if !active.is_empty() {
                findings.push(format!(
                    "{} active issue(s), e.g. {} {}.",
                    active.len(),
                    active[0].priority.as_deref().unwrap_or(""),
                    active[0].title()
                ));
            }
        }
        if let Some(summary) = &self.trend_summary
            && summary.connected_to.len() > 1
        {
            findings.push(format!(
                "Moved between {} devices/APs in this window: {}.",
                summary.connected_to.len(),
                summary.connected_to.join(", ")
            ));
        }
        if let Some(device) = &self.connected_device.data {
            let name = device.name.as_deref().unwrap_or("Connected device");
            if let Some(m) = &device.metrics_details {
                if let Some(score) = m.overall_health_score.filter(|s| *s > 0.0 && *s < 4.0) {
                    findings.push(format!("{name} health is poor ({score:.0}/10)."));
                }
                if let Some(cpu) = m.cpu_utilization.filter(|c| *c >= 80.0) {
                    findings.push(format!("{name} CPU is high ({cpu:.0}%)."));
                }
                if let Some(mem) = m.memory_utilization.filter(|m| *m >= 90.0) {
                    findings.push(format!("{name} memory is high ({mem:.0}%)."));
                }
            }
            if let Some(state) = device
                .communication_state
                .as_deref()
                .filter(|s| !s.eq_ignore_ascii_case("reachable"))
            {
                findings.push(format!("{name} is {state}."));
            }
        }
        if let Some(port) = &self.connected_port.data {
            if port.problem_count() > 0.0 {
                findings.push(format!(
                    "Port {} has errors/discards (rx err {:.0}, tx err {:.0}, rx disc {:.0}, tx disc {:.0}).",
                    port.name.as_deref().unwrap_or("?"),
                    port.rx_error.unwrap_or(0.0),
                    port.tx_error.unwrap_or(0.0),
                    port.rx_discards.unwrap_or(0.0),
                    port.tx_discards.unwrap_or(0.0)
                ));
            }
            if port.peak_utilization() >= 80.0 {
                findings.push(format!(
                    "Port {} is {:.0}% utilized.",
                    port.name.as_deref().unwrap_or("?"),
                    port.peak_utilization()
                ));
            }
        }
        findings
    }
}

pub async fn collect_client_trace(
    client: &Client,
    config: &Config,
    token: &Token,
    selector: &str,
    window: TimeWindow,
    event_limit: usize,
) -> Result<ClientTrace> {
    let detail = find_client(client, config, token, selector, window).await?;
    let mac = detail
        .mac_address
        .as_deref()
        .and_then(normalize_mac)
        .unwrap_or_else(|| selector.to_string());
    let connected = detail.connected_network_device.as_ref();
    let device_id = connected.and_then(|d| d.connected_network_device_id.clone());
    let port_name = connected.and_then(|d| d.interface_name.clone());
    let client_type = detail.client_type.as_deref().unwrap_or_default();
    let wired = client_type.eq_ignore_ascii_case("wired");
    // Query only the client's own family when known; each family is a separate request.
    let families = if wired {
        vec![EventFamily::WiredClient]
    } else if client_type.eq_ignore_ascii_case("wireless") {
        vec![EventFamily::WirelessClient]
    } else {
        EventFamily::CLIENTS.to_vec()
    };

    let event_query = EventQuery {
        families,
        window,
        client_mac: Some(mac.clone()),
        ap_mac: None,
        network_device_id: None,
        site_id: None,
        max_severity: None,
        limit: event_limit,
    };
    let issue_query = IssueQuery {
        window: Some(window),
        mac_address: Some(mac.clone()),
        limit: 25,
        ..Default::default()
    };

    let device_fut = async {
        match &device_id {
            Some(id) => {
                Section::from(networkdevices::get_device_metrics(client, config, token, id).await)
            }
            None => Section::skipped(),
        }
    };
    let port_fut = async {
        match (&device_id, &port_name, wired) {
            (Some(id), Some(port), true) => Section::from(
                networkdevices::get_interface_stats(client, config, token, id)
                    .await
                    .and_then(|ports| {
                        ports
                            .into_iter()
                            .find(|p| p.name.as_deref() == Some(port.as_str()))
                            .ok_or_else(|| anyhow::anyhow!("Port {port} not found"))
                    }),
            ),
            _ => Section::skipped(),
        }
    };
    let (connected_device, connected_port, issues, events, trend) = tokio::join!(
        device_fut,
        port_fut,
        async { Section::from(issues::search_issues(client, config, token, &issue_query).await) },
        async { Section::from(events::query_events(client, config, token, &event_query).await) },
        async { Section::from(trends::client_trend(client, config, token, &mac, window).await) },
    );
    let trend_summary = trend.data.as_deref().map(summarize_trend);

    Ok(ClientTrace {
        client: detail,
        window,
        connected_device,
        connected_port,
        issues,
        events,
        trend,
        trend_summary,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{MockServer, by_path};
    use serde_json::json;

    #[tokio::test]
    async fn keeps_other_sections_when_one_api_fails_and_reports_findings() {
        use crate::commands::{Cli, Commands, tui::TuiCommands};
        use clap::Parser;

        let cli = Cli::try_parse_from(["catalysh", "tui", "client", "aabb.ccdd.eeff"]).unwrap();
        let Commands::Tui {
            subcommand: TuiCommands::Client { hours, .. },
        } = cli.command
        else {
            panic!("expected client TUI");
        };
        let window = TimeWindow::last_hours(hours);
        let server = MockServer::start(|req| match req.path.as_str() {
            "/dna/data/api/v1/clients/AA:BB:CC:DD:EE:FF" => (
                200,
                json!({"response": {
                    "macAddress": "aa:bb:cc:dd:ee:ff",
                    "type": "Wireless",
                    "connectionStatus": "connected",
                    "health": {"overallScore": 3, "rssiThreshold": -72, "snrThreshold": 9},
                    "connection": {"rssi": -80, "snr": 20, "ssid": "corp"},
                    "connectedNetworkDevice": {"connectedNetworkDeviceId": "ap-1",
                                               "connectedNetworkDeviceName": "AP1"},
                    "onboarding": {"latestFailureReason": "DHCP timeout"}
                }})
                .to_string(),
            ),
            "/dna/data/api/v1/assuranceEvents" => (500, r#"{"error":"events down"}"#.into()),
            "/dna/data/api/v1/assuranceIssues" => (
                200,
                json!({"response": [{"issueId": "i1", "status": "active", "priority": "P2",
                                     "summary": "Client failed DHCP"}]})
                .to_string(),
            ),
            "/dna/data/api/v1/networkDevices/ap-1" => (
                200,
                json!({"response": {"name": "AP1", "communicationState": "REACHABLE",
                                    "metricsDetails": {"cpuUtilization": 95.0}}})
                .to_string(),
            ),
            "/dna/data/api/v1/clients/AA:BB:CC:DD:EE:FF/trendAnalytics" => (
                200,
                json!({"response": [
                    {"timestamp": 1, "attributes": [{"name": "connectedNetworkDeviceName", "value": "AP1"}],
                     "aggregateAttributes": [{"name": "rssi", "function": "avg", "value": -70}]},
                    {"timestamp": 2, "attributes": [{"name": "connectedNetworkDeviceName", "value": "AP2"}],
                     "aggregateAttributes": [{"name": "rssi", "function": "avg", "value": -80}]}
                ], "page": {"cursor": ""}})
                .to_string(),
            ),
            other => panic!("unexpected request {other}"),
        })
        .await;

        let trace = collect_client_trace(
            &server.client,
            &server.config,
            &server.token,
            "aabb.ccdd.eeff",
            window,
            10,
        )
        .await
        .unwrap();

        assert!(
            trace
                .events
                .error
                .as_deref()
                .unwrap()
                .contains("events down")
        );
        assert_eq!(trace.issues.data.as_ref().unwrap().len(), 1);
        assert!(trace.connected_port.data.is_none() && trace.connected_port.error.is_none());
        let summary = trace.trend_summary.as_ref().unwrap();
        assert_eq!(summary.avg_rssi, Some(-75.0));
        assert_eq!(summary.connected_to, ["AP1", "AP2"]);

        let findings = trace.findings().join("\n");
        for expected in [
            "Client health is poor (3/10)",
            "RSSI -80 dBm is below the -72 dBm threshold",
            "Latest onboarding failure: DHCP timeout",
            "1 active issue(s), e.g. P2 Client failed DHCP",
            "Moved between 2 devices/APs",
            "AP1 CPU is high (95%)",
        ] {
            assert!(
                findings.contains(expected),
                "missing {expected:?} in:\n{findings}"
            );
        }
        assert!(!findings.contains("SNR"));

        let requests = by_path(&server.requests());
        let issue_query = &requests["/dna/data/api/v1/assuranceIssues"][0];
        assert_eq!(issue_query.param("macAddress"), Some("AA:BB:CC:DD:EE:FF"));
        for req in [
            issue_query,
            &requests["/dna/data/api/v1/assuranceEvents"][0],
        ] {
            let millis = |key| req.param(key).unwrap().parse::<u64>().unwrap();
            assert_eq!(millis("endTime") - millis("startTime"), 604_800_000);
        }
        let trend = &requests["/dna/data/api/v1/clients/AA:BB:CC:DD:EE:FF/trendAnalytics"][0];
        assert_eq!(
            trend.body["endTime"].as_u64().unwrap() - trend.body["startTime"].as_u64().unwrap(),
            604_800_000
        );
        assert_eq!(trend.body["trendInterval"], "1HR");
        // A wireless client has no switch port to inspect.
        assert!(!requests.contains_key("/dna/data/api/v1/interfaces"));
    }
}
