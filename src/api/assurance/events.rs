// src/api/assurance/events.rs
// Assurance event timeline: GET /dna/data/api/v1/assuranceEvents

use super::{DataResponse, PagedResponse, TimeWindow};
use crate::api::authentication::auth::Token;
use crate::app::config::Config;
use crate::helpers::http;
use anyhow::{Result, ensure};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

const PAGE_LIMIT: usize = 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum EventFamily {
    Switches,
    Routers,
    Wlc,
    Ap,
    ThirdParty,
    WiredClient,
    WirelessClient,
}

impl EventFamily {
    pub fn api_value(self) -> &'static str {
        match self {
            Self::Switches => "Switches and Hubs",
            Self::Routers => "Routers",
            Self::Wlc => "Wireless Controller",
            Self::Ap => "Unified AP",
            Self::ThirdParty => "Third Party Device",
            Self::WiredClient => "Wired Client",
            Self::WirelessClient => "Wireless Client",
        }
    }

    fn view(self) -> &'static str {
        match self {
            Self::Ap => "ap",
            Self::WiredClient => "wiredClient",
            Self::WirelessClient => "wirelessClient",
            _ => "network",
        }
    }

    /// Map an inventory `family` value to the matching event family.
    pub fn from_inventory(family: &str) -> Option<Self> {
        Some(match family {
            "Switches and Hubs" => Self::Switches,
            "Routers" => Self::Routers,
            "Wireless Controller" => Self::Wlc,
            "Unified AP" => Self::Ap,
            "Third Party Device" => Self::ThirdParty,
            _ => return None,
        })
    }

    pub const CLIENTS: [Self; 2] = [Self::WiredClient, Self::WirelessClient];

    /// Families that one request can combine. Only network device families can be
    /// combined; Catalyst Center rejects wired and wireless clients together (error 2600).
    fn group(self) -> u8 {
        match self {
            Self::WiredClient => 0,
            Self::WirelessClient => 1,
            Self::Ap => 2,
            _ => 3,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChildEvent {
    pub id: Option<String>,
    pub name: Option<String>,
    pub timestamp: Option<i64>,
    pub details: Option<String>,
    pub reason_code: Option<String>,
    pub reason_description: Option<String>,
    pub sub_reason_description: Option<String>,
    pub result_status: Option<String>,
    pub failure_category: Option<String>,
    #[serde(flatten)]
    pub other: BTreeMap<String, serde_json::Value>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssuranceEvent {
    pub id: Option<String>,
    pub name: Option<String>,
    pub timestamp: Option<i64>,
    pub severity: Option<i64>,
    pub details: Option<String>,
    pub message_type: Option<String>,
    pub device_family: Option<String>,
    pub network_device_id: Option<String>,
    pub network_device_name: Option<String>,
    pub management_ip_address: Option<String>,
    pub site_hierarchy: Option<String>,
    pub client_mac: Option<String>,
    pub ap_mac: Option<String>,
    pub ssid: Option<String>,
    pub wlc_name: Option<String>,
    pub connected_interface_name: Option<String>,
    pub vlan_id: Option<String>,
    pub reason_description: Option<String>,
    pub sub_reason_description: Option<String>,
    pub result_status: Option<String>,
    pub failure_category: Option<String>,
    pub roam_type: Option<String>,
    pub assoc_rssi: Option<i64>,
    pub assoc_snr: Option<i64>,
    pub frequency: Option<String>,
    pub username: Option<String>,
    pub ipv4: Option<String>,
    #[serde(default, deserialize_with = "super::null_default")]
    pub child_events: Vec<ChildEvent>,
    #[serde(flatten)]
    pub other: BTreeMap<String, serde_json::Value>,
}

impl AssuranceEvent {
    pub fn is_failure(&self) -> bool {
        self.failure_category
            .as_deref()
            .is_some_and(|c| !c.is_empty())
            || self.result_status.as_deref().is_some_and(|s| {
                s.eq_ignore_ascii_case("failure") || s.eq_ignore_ascii_case("fail")
            })
            || self.severity.is_some_and(|s| s <= 3)
    }

    /// Best one-line explanation of what happened.
    pub fn summary(&self) -> String {
        [
            self.reason_description.as_deref(),
            self.sub_reason_description.as_deref(),
            self.details.as_deref(),
        ]
        .into_iter()
        .flatten()
        .filter(|s| !s.trim().is_empty())
        .collect::<Vec<_>>()
        .join(" — ")
    }

    /// Device or AP the event happened on.
    pub fn location(&self) -> String {
        let mut parts = Vec::new();
        if let Some(name) = self
            .network_device_name
            .as_deref()
            .filter(|s| !s.is_empty())
        {
            parts.push(name.to_string());
        }
        if let Some(port) = self
            .connected_interface_name
            .as_deref()
            .filter(|s| !s.is_empty())
        {
            parts.push(port.to_string());
        }
        if let Some(ssid) = self.ssid.as_deref().filter(|s| !s.is_empty()) {
            parts.push(format!("SSID {ssid}"));
        }
        if parts.is_empty() {
            "N/A".to_string()
        } else {
            parts.join(" / ")
        }
    }
}

pub fn severity_label(severity: Option<i64>) -> &'static str {
    match severity {
        Some(0) => "Emergency",
        Some(1) => "Alert",
        Some(2) => "Critical",
        Some(3) => "Error",
        Some(4) => "Warning",
        Some(5) => "Notice",
        Some(6) => "Info",
        _ => "",
    }
}

#[derive(Clone, Debug)]
pub struct EventQuery {
    pub families: Vec<EventFamily>,
    pub window: TimeWindow,
    pub client_mac: Option<String>,
    pub ap_mac: Option<String>,
    pub network_device_id: Option<String>,
    pub site_id: Option<String>,
    pub max_severity: Option<u8>,
    pub limit: usize,
}

impl EventQuery {
    fn params(&self, offset: usize, page_limit: usize) -> Vec<(&'static str, String)> {
        let mut params = vec![
            ("startTime", self.window.start_time.to_string()),
            ("endTime", self.window.end_time.to_string()),
            ("limit", page_limit.to_string()),
            ("offset", offset.to_string()),
            ("sortBy", "timestamp".to_string()),
            ("order", "desc".to_string()),
            ("view", "basic".to_string()),
        ];
        let mut views: Vec<&str> = self.families.iter().map(|f| f.view()).collect();
        views.sort_unstable();
        views.dedup();
        for family in &self.families {
            params.push(("deviceFamily", family.api_value().to_string()));
        }
        params.extend(views.into_iter().map(|v| ("view", v.to_string())));
        if let Some(mac) = &self.client_mac {
            params.push(("clientMac", mac.clone()));
        }
        if let Some(mac) = &self.ap_mac {
            params.push(("apMac", mac.clone()));
        }
        if let Some(id) = &self.network_device_id {
            params.push(("networkDeviceId", id.clone()));
        }
        if let Some(id) = &self.site_id {
            params.push(("siteId", id.clone()));
        }
        if let Some(max) = self.max_severity {
            params.extend((0..=max.min(6)).map(|s| ("severity", s.to_string())));
        }
        params
    }
}

/// Fetch up to `query.limit` events, newest first. Families that cannot share a
/// request (such as wired and wireless clients) are fetched separately and merged.
pub async fn query_events(
    client: &Client,
    config: &Config,
    token: &Token,
    query: &EventQuery,
) -> Result<Vec<AssuranceEvent>> {
    ensure!(!query.families.is_empty(), "No event family selected");
    let mut groups: Vec<Vec<EventFamily>> = Vec::new();
    for &family in &query.families {
        match groups.iter_mut().find(|g| g[0].group() == family.group()) {
            Some(group) if !group.contains(&family) => group.push(family),
            Some(_) => {}
            None => groups.push(vec![family]),
        }
    }
    let mut events = Vec::new();
    for families in groups {
        let sub = EventQuery {
            families,
            ..query.clone()
        };
        events.extend(query_family_group(client, config, token, &sub).await?);
    }
    events.sort_by_key(|e| std::cmp::Reverse(e.timestamp));
    events.truncate(query.limit);
    Ok(events)
}

/// Page through events for families that can share one request.
async fn query_family_group(
    client: &Client,
    config: &Config,
    token: &Token,
    query: &EventQuery,
) -> Result<Vec<AssuranceEvent>> {
    let url = format!("{}/dna/data/api/v1/assuranceEvents", config.dnac_url);
    let mut events = Vec::new();
    while events.len() < query.limit {
        let page_limit = (query.limit - events.len()).min(PAGE_LIMIT);
        let params = query.params(events.len() + 1, page_limit);
        let page: PagedResponse<AssuranceEvent> =
            http::get_authenticated_with_query(client, config, token, &url, &params).await?;
        let received = page.response.len();
        events.extend(page.response);
        if received < page_limit {
            break;
        }
    }
    Ok(events)
}

pub async fn get_event(
    client: &Client,
    config: &Config,
    token: &Token,
    id: &str,
) -> Result<AssuranceEvent> {
    let mut url = reqwest::Url::parse(&format!(
        "{}/dna/data/api/v1/assuranceEvents",
        config.dnac_url
    ))?;
    url.path_segments_mut()
        .map_err(|_| anyhow::anyhow!("Invalid Catalyst Center URL"))?
        .push(id);
    let params = [
        ("view", "basic"),
        ("view", "network"),
        ("view", "ap"),
        ("view", "wiredClient"),
        ("view", "wirelessClient"),
    ];
    let resp: DataResponse<AssuranceEvent> =
        http::get_authenticated_with_query(client, config, token, url.as_str(), &params).await?;
    let mut event = resp.response;
    if event.child_events.is_empty()
        && event.device_family.as_deref() == Some(EventFamily::WirelessClient.api_value())
    {
        let url = format!("{url}/childEvents");
        // Child events are supplementary; keep the parent event if they are unavailable.
        if let Ok(children) =
            http::get_authenticated::<DataResponse<Vec<ChildEvent>>>(client, config, token, &url)
                .await
        {
            event.child_events = children.response;
        }
    }
    Ok(event)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::MockServer;

    #[tokio::test]
    async fn fetches_all_event_views_and_wireless_children() {
        let server = MockServer::start(|req| match req.path.as_str() {
            "/dna/data/api/v1/assuranceEvents/event%231" => (
                200,
                r#"{"response":{"id":"event#1","deviceFamily":"Wireless Client","authServerIp":"192.0.2.1"}}"#.into(),
            ),
            "/dna/data/api/v1/assuranceEvents/event%231/childEvents" => (
                200,
                r#"{"response":[{"name":"Association Start","wirelessEventType":1}]}"#.into(),
            ),
            _ => (404, "{}".into()),
        }).await;
        let event = get_event(&server.client, &server.config, &server.token, "event#1")
            .await
            .unwrap();
        assert_eq!(event.other["authServerIp"], "192.0.2.1");
        assert_eq!(
            event.child_events[0].name.as_deref(),
            Some("Association Start")
        );
        assert_eq!(event.child_events[0].other["wirelessEventType"], 1);
        let requests = server.requests();
        assert_eq!(requests.len(), 2);
        assert!(
            requests
                .iter()
                .all(|req| req.method == "GET" && req.headers["x-auth-token"] == "mock-token")
        );
        assert_eq!(
            requests[0].params("view"),
            ["basic", "network", "ap", "wiredClient", "wirelessClient"]
        );
        assert!(requests[1].query.is_empty());
    }

    fn query(families: Vec<EventFamily>, limit: usize) -> EventQuery {
        EventQuery {
            families,
            window: TimeWindow {
                start_time: 1_000,
                end_time: 2_000,
            },
            client_mac: Some("AA:BB:CC:DD:EE:FF".into()),
            ap_mac: None,
            network_device_id: None,
            site_id: None,
            max_severity: None,
            limit,
        }
    }

    #[tokio::test]
    async fn pages_through_the_20_event_limit_until_a_short_page() {
        let server = MockServer::start(|req| {
            let offset: usize = req.param("offset").unwrap().parse().unwrap();
            let limit: usize = req.param("limit").unwrap().parse().unwrap();
            // 43 events exist in total.
            let count = limit.min(43usize.saturating_sub(offset - 1));
            let events: Vec<_> = (0..count)
                .map(|i| serde_json::json!({"id": format!("e{}", offset + i), "childEvents": null}))
                .collect();
            (200, serde_json::json!({"response": events}).to_string())
        })
        .await;

        let q = query(vec![EventFamily::WirelessClient], 60);
        let events = query_events(&server.client, &server.config, &server.token, &q)
            .await
            .unwrap();

        assert_eq!(events.len(), 43);
        assert_eq!(events[42].id.as_deref(), Some("e43"));
        let requests = server.requests();
        let pages: Vec<_> = requests
            .iter()
            .map(|r| (r.param("offset").unwrap(), r.param("limit").unwrap()))
            .collect();
        assert_eq!(pages, [("1", "20"), ("21", "20"), ("41", "20")]);
        let first = &requests[0];
        assert_eq!(first.path, "/dna/data/api/v1/assuranceEvents");
        assert_eq!(first.params("deviceFamily"), ["Wireless Client"]);
        assert_eq!(first.params("view"), ["basic", "wirelessClient"]);
        assert_eq!(first.param("clientMac"), Some("AA:BB:CC:DD:EE:FF"));
        assert_eq!(first.param("startTime"), Some("1000"));
        assert_eq!(first.param("order"), Some("desc"));
    }

    #[tokio::test]
    async fn stops_at_the_requested_limit() {
        let server = MockServer::start(|req| {
            let limit: usize = req.param("limit").unwrap().parse().unwrap();
            let events: Vec<_> = (0..limit).map(|_| serde_json::json!({})).collect();
            (200, serde_json::json!({"response": events}).to_string())
        })
        .await;
        let q = query(vec![EventFamily::Switches], 25);
        let events = query_events(&server.client, &server.config, &server.token, &q)
            .await
            .unwrap();
        assert_eq!(events.len(), 25);
        let limits: Vec<_> = server
            .requests()
            .iter()
            .map(|r| r.param("limit").unwrap().to_string())
            .collect();
        assert_eq!(limits, ["20", "5"]);
    }

    #[tokio::test]
    async fn splits_families_that_cannot_share_a_request() {
        let server = MockServer::start(|req| {
            let family = req.param("deviceFamily").unwrap().to_string();
            let ts = if family == "Wired Client" { 10 } else { 20 };
            let events = serde_json::json!([{"id": family, "timestamp": ts}]);
            (200, serde_json::json!({"response": events}).to_string())
        })
        .await;
        let q = query(
            vec![
                EventFamily::WiredClient,
                EventFamily::WirelessClient,
                EventFamily::Switches,
                EventFamily::Routers,
            ],
            10,
        );
        let events = query_events(&server.client, &server.config, &server.token, &q)
            .await
            .unwrap();
        let requests = server.requests();
        let families: Vec<Vec<&str>> = requests.iter().map(|r| r.params("deviceFamily")).collect();
        assert_eq!(
            families,
            [
                vec!["Wired Client"],
                vec!["Wireless Client"],
                vec!["Switches and Hubs", "Routers"]
            ]
        );
        // Merged newest first.
        assert_eq!(events[0].timestamp, Some(20));
        assert_eq!(events.len(), 3);
    }
}
