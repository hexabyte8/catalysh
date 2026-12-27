// src/api/assurance/trends.rs
// Time-series data from the Assurance `trendAnalytics` endpoints.

use super::{TimeWindow, TrendPoint};
use crate::api::authentication::auth::Token;
use crate::app::config::Config;
use crate::helpers::http;
use anyhow::Result;
use reqwest::Client;
use serde::Deserialize;
use serde_json::{Value, json};

const PAGE_LIMIT: usize = 100;
const MAX_PAGES: usize = 10;

#[derive(Deserialize, Default)]
struct TrendPage {
    cursor: Option<String>,
}

#[derive(Deserialize)]
struct TrendResponse {
    #[serde(default, deserialize_with = "super::null_default")]
    response: Vec<TrendPoint>,
    #[serde(default)]
    page: Option<TrendPage>,
}

/// Fetch every page of an offset-paginated trend endpoint, oldest point first.
async fn fetch_offset_pages(
    client: &Client,
    config: &Config,
    token: &Token,
    url: &str,
    mut body: Value,
) -> Result<Vec<TrendPoint>> {
    let mut points = Vec::new();
    for page in 0..MAX_PAGES {
        body["page"] = json!({
            "limit": PAGE_LIMIT,
            "offset": page * PAGE_LIMIT + 1,
            "timestampOrder": "asc",
        });
        let resp: TrendResponse =
            http::post_authenticated(client, config, token, url, &body).await?;
        let received = resp.response.len();
        points.extend(resp.response);
        if received < PAGE_LIMIT {
            break;
        }
    }
    points.sort_by_key(|p| p.timestamp);
    Ok(points)
}

/// Fetch every page of a cursor-paginated trend endpoint (clients), oldest point first.
async fn fetch_cursor_pages(
    client: &Client,
    config: &Config,
    token: &Token,
    url: &str,
    mut body: Value,
) -> Result<Vec<TrendPoint>> {
    let mut points = Vec::new();
    let mut cursor = String::new();
    for _ in 0..MAX_PAGES {
        body["page"] = json!({
            "limit": PAGE_LIMIT,
            "cursor": cursor,
            "timeSortOrder": "asc",
        });
        let resp: TrendResponse =
            http::post_authenticated(client, config, token, url, &body).await?;
        let received = resp.response.len();
        points.extend(resp.response);
        match resp.page.and_then(|p| p.cursor) {
            Some(next) if received > 0 && !next.is_empty() && next != cursor => cursor = next,
            _ => break,
        }
    }
    points.sort_by_key(|p| p.timestamp);
    points.dedup_by_key(|p| p.timestamp);
    Ok(points)
}

pub const CLIENT_AGGREGATES: [(&str, &str); 7] = [
    ("overallScore", "avg"),
    ("rssi", "avg"),
    ("rssi", "min"),
    ("snr", "avg"),
    ("dataRate", "avg"),
    ("usage", "sum"),
    ("failedRoamingCount", "sum"),
];

fn client_interval(window: TimeWindow) -> &'static str {
    match window.hours() {
        h if h <= 3.0 => "5MIN",
        h if h <= 12.0 => "10MIN",
        _ => "1HR",
    }
}

/// RSSI/SNR/health/throughput history for one client.
pub async fn client_trend(
    client: &Client,
    config: &Config,
    token: &Token,
    mac: &str,
    window: TimeWindow,
) -> Result<Vec<TrendPoint>> {
    let url = format!(
        "{}/dna/data/api/v1/clients/{}/trendAnalytics",
        config.dnac_url, mac
    );
    let body = json!({
        "startTime": window.start_time,
        "endTime": window.end_time,
        "trendInterval": client_interval(window),
        "attributes": ["connectedNetworkDeviceName", "ssid", "band"],
        "aggregateAttributes": CLIENT_AGGREGATES
            .iter()
            .map(|(name, function)| json!({"name": name, "function": function}))
            .collect::<Vec<_>>(),
    });
    fetch_cursor_pages(client, config, token, &url, body).await
}

/// CPU, memory and health history for one network device.
pub async fn device_trend(
    client: &Client,
    config: &Config,
    token: &Token,
    device_id: &str,
    window: TimeWindow,
) -> Result<Vec<TrendPoint>> {
    let url = format!(
        "{}/dna/data/api/v1/networkDevices/{}/trendAnalytics",
        config.dnac_url, device_id
    );
    // The API requires 60-minute buckets for ranges longer than a day.
    let interval = if window.hours() <= 12.0 { 10 } else { 60 };
    let body = json!({
        "startTime": window.start_time,
        "endTime": window.end_time,
        "trendIntervalInMinutes": interval,
        "aggregateAttributes": [
            {"name": "overallHealthScore", "function": "avg"},
            {"name": "cpuUtilization", "function": "avg"},
            {"name": "cpuUtilization", "function": "max"},
            {"name": "memoryUtilization", "function": "avg"},
        ],
    });
    fetch_offset_pages(client, config, token, &url, body).await
}

/// Network-wide count of good/fair/poor devices over time.
pub async fn device_health_trend(
    client: &Client,
    config: &Config,
    token: &Token,
    window: TimeWindow,
) -> Result<Vec<TrendPoint>> {
    let url = format!(
        "{}/dna/data/api/v1/networkDevices/trendAnalytics",
        config.dnac_url
    );
    let interval = match window.hours() {
        h if h <= 6.0 => "10MIN",
        h if h <= 24.0 => "30MIN",
        _ => "1HR",
    };
    let body = json!({
        "startTime": window.start_time,
        "endTime": window.end_time,
        "trendInterval": interval,
        "attributes": ["goodDeviceCount", "fairDeviceCount", "poorDeviceCount", "noHealthDeviceCount"],
    });
    fetch_offset_pages(client, config, token, &url, body).await
}

/// Distinct issue count per priority over time.
pub async fn issue_priority_trend(
    client: &Client,
    config: &Config,
    token: &Token,
    window: TimeWindow,
) -> Result<Vec<TrendPoint>> {
    let url = format!(
        "{}/dna/data/api/v1/assuranceIssues/trendAnalytics",
        config.dnac_url
    );
    let interval = match window.hours() {
        h if h <= 6.0 => "15MIN",
        h if h <= 24.0 => "30MIN",
        _ => "1HOUR",
    };
    let body = json!({
        "startTime": window.start_time,
        "endTime": window.end_time,
        "trendInterval": interval,
        "groupBy": ["priority"],
        "aggregateAttributes": [{"name": "issueId", "function": "distinctCount"}],
    });
    fetch_offset_pages(client, config, token, &url, body).await
}

/// Count of distinct issues with `priority` in one trend bucket.
pub fn issues_with_priority(point: &TrendPoint, priority: &str) -> f64 {
    point
        .groups
        .iter()
        .filter(|g| {
            g.attribute("priority").and_then(Value::as_str) == Some(priority)
                || g.id.as_deref() == Some(&format!("priority={priority}"))
        })
        .filter_map(|g| g.aggregate("issueId", "distinctCount"))
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::MockServer;

    #[tokio::test]
    async fn follows_client_trend_cursors_and_returns_points_in_time_order() {
        let server = MockServer::start(|req| {
            let body = if req.body["page"]["cursor"] == "" {
                json!({"response": [{"timestamp": 30}, {"timestamp": 10}], "page": {"cursor": "next"}})
            } else {
                json!({"response": [{"timestamp": 20}, {"timestamp": 30}], "page": {"cursor": ""}})
            };
            (200, body.to_string())
        })
        .await;
        let window = TimeWindow {
            start_time: 0,
            end_time: 24 * 3_600_000,
        };
        let points = client_trend(
            &server.client,
            &server.config,
            &server.token,
            "AA:BB:CC:DD:EE:FF",
            window,
        )
        .await
        .unwrap();
        let times: Vec<_> = points.iter().map(|p| p.timestamp).collect();
        assert_eq!(times, [10, 20, 30]);

        let requests = server.requests();
        assert_eq!(requests.len(), 2);
        assert_eq!(
            requests[0].path,
            "/dna/data/api/v1/clients/AA:BB:CC:DD:EE:FF/trendAnalytics"
        );
        assert_eq!(requests[0].body["trendInterval"], "1HR");
        assert_eq!(requests[1].body["page"]["cursor"], "next");
        assert!(
            requests[0].body["aggregateAttributes"]
                .as_array()
                .unwrap()
                .contains(&json!({"name": "rssi", "function": "avg"}))
        );
    }

    #[test]
    fn counts_grouped_issue_trend_by_priority() {
        let point: TrendPoint = serde_json::from_value(json!({
            "timestamp": 1,
            "groups": [
                {"id": "priority=P1", "attributes": [{"name": "priority", "value": "P1"}],
                 "aggregateAttributes": [{"name": "issueId", "function": "distinctCount", "value": 6}]},
                {"id": "priority=P3", "attributes": [{"name": "priority", "value": "P3"}],
                 "aggregateAttributes": [{"name": "issueId", "function": "distinctCount", "value": 2}]}
            ]
        }))
        .unwrap();
        assert_eq!(issues_with_priority(&point, "P1"), 6.0);
        assert_eq!(issues_with_priority(&point, "P2"), 0.0);
    }
}
