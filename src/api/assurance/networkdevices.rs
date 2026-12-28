// src/api/assurance/networkdevices.rs
// Assurance device metrics and interface statistics.

use super::{DataResponse, PagedResponse};
use crate::api::authentication::auth::Token;
use crate::app::config::Config;
use crate::helpers::http;
use anyhow::Result;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

const INTERFACE_PAGE_LIMIT: usize = 500;
const MAX_INTERFACE_PAGES: usize = 20;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceMetrics {
    pub overall_health_score: Option<f64>,
    pub cpu_utilization: Option<f64>,
    pub cpu_score: Option<f64>,
    pub memory_utilization: Option<f64>,
    pub memory_score: Option<f64>,
    pub avg_temperature: Option<f64>,
    pub max_temperature: Option<f64>,
    pub discard_score: Option<f64>,
    #[serde(default, deserialize_with = "super::null_default")]
    pub discard_interfaces: Vec<String>,
    pub error_score: Option<f64>,
    #[serde(default, deserialize_with = "super::null_default")]
    pub error_interfaces: Vec<String>,
    pub inter_device_link_score: Option<f64>,
    #[serde(default, deserialize_with = "super::null_default")]
    pub inter_device_connected_down_interfaces: Vec<String>,
    pub link_utilization_score: Option<f64>,
    #[serde(default, deserialize_with = "super::null_default")]
    pub high_link_utilization_interfaces: Vec<String>,
    pub ap_count: Option<f64>,
    pub noise_score: Option<f64>,
    pub utilization_score: Option<f64>,
    pub interference_score: Option<f64>,
    pub air_quality_score: Option<f64>,
    #[serde(flatten)]
    pub other: BTreeMap<String, serde_json::Value>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssuranceDevice {
    pub id: Option<String>,
    pub name: Option<String>,
    pub management_ip_address: Option<String>,
    pub device_family: Option<String>,
    pub device_role: Option<String>,
    pub platform_id: Option<String>,
    pub software_version: Option<String>,
    pub communication_state: Option<String>,
    pub collection_status: Option<String>,
    pub site_hierarchy: Option<String>,
    pub up_time: Option<i64>,
    pub last_boot_time: Option<i64>,
    pub maintenance_mode_enabled: Option<bool>,
    pub wired_client_count: Option<i64>,
    pub wireless_client_count: Option<i64>,
    pub client_count: Option<i64>,
    pub port_count: Option<i64>,
    pub metrics_details: Option<DeviceMetrics>,
    #[serde(flatten)]
    pub other: BTreeMap<String, serde_json::Value>,
}

/// Current inventory plus health metrics for one device.
pub async fn get_device_metrics(
    client: &Client,
    config: &Config,
    token: &Token,
    device_id: &str,
) -> Result<AssuranceDevice> {
    let url = format!(
        "{}/dna/data/api/v1/networkDevices/{}",
        config.dnac_url, device_id
    );
    let params = [("view", "configuration"), ("view", "metrics")];
    let resp: DataResponse<AssuranceDevice> =
        http::get_authenticated_with_query(client, config, token, &url, &params).await?;
    Ok(resp.response)
}

/// Most devices `list_site_devices` returns; one page of the API.
pub const MAX_SITE_DEVICES: usize = 500;

/// Devices at a site and every site below it (buildings, floors), with health metrics,
/// least healthy first.
pub async fn list_site_devices(
    client: &Client,
    config: &Config,
    token: &Token,
    site_id: &str,
) -> Result<Vec<AssuranceDevice>> {
    let url = format!("{}/dna/data/api/v1/networkDevices", config.dnac_url);
    let params = [
        ("siteHierarchyId", format!("*{site_id}*")),
        ("view", "configuration".to_string()),
        ("view", "metrics".to_string()),
        ("limit", MAX_SITE_DEVICES.to_string()),
        ("offset", "1".to_string()),
    ];
    let page: PagedResponse<AssuranceDevice> =
        http::get_authenticated_with_query(client, config, token, &url, &params).await?;
    let mut devices = page.response;
    let health = |d: &AssuranceDevice| {
        d.metrics_details
            .as_ref()
            .and_then(|m| m.overall_health_score)
            .unwrap_or(f64::INFINITY)
    };
    devices.sort_by(|a, b| {
        health(a)
            .total_cmp(&health(b))
            .then_with(|| a.name.cmp(&b.name))
    });
    Ok(devices)
}

/// Page size of the network devices API (its maximum).
const DEVICE_PAGE: usize = 500;
/// Stop after this many pages (50,000 devices), in case a controller ignores the offset.
const MAX_DEVICE_PAGES: usize = 100;

/// Pages fetched at once when the device count is known.
const PARALLEL_DEVICE_PAGES: usize = 4;

#[derive(Deserialize)]
struct Count {
    count: Option<usize>,
}

/// Number of network devices Assurance knows.
pub async fn count_devices(client: &Client, config: &Config, token: &Token) -> Result<usize> {
    let url = format!("{}/dna/data/api/v1/networkDevices/count", config.dnac_url);
    let counted: DataResponse<Count> = http::get_authenticated(client, config, token, &url).await?;
    counted
        .response
        .count
        .ok_or_else(|| anyhow::anyhow!("No device count returned"))
}

/// Every network device Assurance knows, with site and health, by name. Each page is
/// passed to `on_page` with the total (if the count API answered) as it arrives;
/// returning false stops loading.
pub async fn list_all_devices_with(
    client: &Client,
    config: &Config,
    token: &Token,
    mut on_page: impl FnMut(&[AssuranceDevice], Option<usize>) -> bool,
) -> Result<Vec<AssuranceDevice>> {
    use futures_util::StreamExt;
    let url = format!("{}/dna/data/api/v1/networkDevices", config.dnac_url);
    let fetch = |page: usize| {
        let url = url.clone();
        async move {
            let params = [
                ("view", "configuration".to_string()),
                ("view", "metrics".to_string()),
                ("limit", DEVICE_PAGE.to_string()),
                ("offset", (page * DEVICE_PAGE + 1).to_string()),
            ];
            http::get_authenticated_with_query::<PagedResponse<AssuranceDevice>, _>(
                client, config, token, &url, &params,
            )
            .await
            .map(|p| p.response)
        }
    };
    let mut devices: Vec<AssuranceDevice> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    // Adds a page, reporting its new devices; returns how many the page held.
    let mut take = |batch: Vec<AssuranceDevice>,
                    devices: &mut Vec<AssuranceDevice>,
                    total: Option<usize>|
     -> Result<(usize, usize)> {
        let (len, before) = (batch.len(), devices.len());
        devices.extend(
            batch
                .into_iter()
                .filter(|d| d.id.as_ref().is_none_or(|id| seen.insert(id.clone()))),
        );
        anyhow::ensure!(
            on_page(&devices[before..], total),
            "Stopped loading devices"
        );
        Ok((len, devices.len() - before))
    };

    let total = count_devices(client, config, token).await.ok();
    let (mut page, mut more) = (0, true);
    if let Some(total) = total {
        let pages = total.div_ceil(DEVICE_PAGE).clamp(1, MAX_DEVICE_PAGES);
        let mut stream = futures_util::stream::iter(0..pages)
            .map(fetch)
            .buffered(PARALLEL_DEVICE_PAGES);
        let mut last = 0;
        while let Some(batch) = stream.next().await {
            last = take(batch?, &mut devices, Some(total))?.0;
        }
        // The count can be stale; keep going while pages come back full.
        page = pages;
        more = last >= DEVICE_PAGE;
    }
    while more && page < MAX_DEVICE_PAGES {
        let (len, added) = take(fetch(page).await?, &mut devices, total)?;
        // A controller that ignores the offset would return the same page forever.
        more = len >= DEVICE_PAGE && added > 0;
        page += 1;
    }
    devices.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(devices)
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InterfaceStats {
    pub id: Option<String>,
    pub name: Option<String>,
    pub description: Option<String>,
    pub admin_status: Option<String>,
    pub oper_status: Option<String>,
    pub speed: Option<String>,
    pub duplex_oper: Option<String>,
    pub port_mode: Option<String>,
    pub vlan_id: Option<String>,
    pub rx_utilization: Option<f64>,
    pub tx_utilization: Option<f64>,
    pub rx_rate: Option<f64>,
    pub tx_rate: Option<f64>,
    pub rx_error: Option<f64>,
    pub tx_error: Option<f64>,
    pub rx_discards: Option<f64>,
    pub tx_discards: Option<f64>,
    pub timestamp: Option<i64>,
    #[serde(flatten)]
    pub other: BTreeMap<String, serde_json::Value>,
}

impl InterfaceStats {
    pub fn problem_count(&self) -> f64 {
        [
            self.rx_error,
            self.tx_error,
            self.rx_discards,
            self.tx_discards,
        ]
        .into_iter()
        .flatten()
        .sum()
    }

    pub fn peak_utilization(&self) -> f64 {
        self.rx_utilization
            .unwrap_or(0.0)
            .max(self.tx_utilization.unwrap_or(0.0))
    }
}

/// Configuration and traffic/error statistics for every interface on a device.
pub async fn get_interface_stats(
    client: &Client,
    config: &Config,
    token: &Token,
    device_id: &str,
) -> Result<Vec<InterfaceStats>> {
    let url = format!("{}/dna/data/api/v1/interfaces", config.dnac_url);
    let mut interfaces = Vec::new();
    for page in 0..MAX_INTERFACE_PAGES {
        let params = [
            ("networkDeviceId", device_id.to_string()),
            ("view", "configuration".to_string()),
            ("view", "statistics".to_string()),
            ("limit", INTERFACE_PAGE_LIMIT.to_string()),
            ("offset", (page * INTERFACE_PAGE_LIMIT + 1).to_string()),
        ];
        let resp: PagedResponse<InterfaceStats> =
            http::get_authenticated_with_query(client, config, token, &url, &params).await?;
        let received = resp.response.len();
        interfaces.extend(resp.response);
        if received < INTERFACE_PAGE_LIMIT {
            break;
        }
    }
    Ok(interfaces)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::MockServer;

    #[tokio::test]
    async fn loads_device_pages_in_parallel_and_reports_progress() {
        let server = MockServer::start(|req| match req.path.as_str() {
            "/dna/data/api/v1/networkDevices/count" => {
                (200, r#"{"response":{"count":1100},"version":"1.0"}"#.into())
            }
            _ => {
                let offset: usize = req.param("offset").unwrap().parse().unwrap();
                let n = 1100usize.saturating_sub(offset - 1).min(500);
                let page: Vec<_> = (0..n)
                    .map(|i| serde_json::json!({"id": format!("d{}", offset + i)}))
                    .collect();
                (200, serde_json::json!({"response": page}).to_string())
            }
        })
        .await;
        let mut seen = Vec::new();
        let devices =
            list_all_devices_with(&server.client, &server.config, &server.token, |p, t| {
                seen.push((p.len(), t));
                true
            })
            .await
            .unwrap();
        assert_eq!(devices.len(), 1100);
        assert_eq!(
            seen,
            [(500, Some(1100)), (500, Some(1100)), (100, Some(1100))]
        );
        let mut offsets: Vec<String> = server
            .requests()
            .iter()
            .filter(|r| r.path == "/dna/data/api/v1/networkDevices")
            .map(|r| r.param("offset").unwrap().to_string())
            .collect();
        offsets.sort();
        assert_eq!(offsets, ["1", "1001", "501"]);
    }

    #[tokio::test]
    async fn pages_until_short_when_the_count_is_unavailable() {
        let server = MockServer::start(|req| match req.path.as_str() {
            "/dna/data/api/v1/networkDevices/count" => (404, "{}".into()),
            _ if req.param("offset") == Some("1") => {
                let page: Vec<_> = (0..500)
                    .map(|i| serde_json::json!({"id": format!("d{i}")}))
                    .collect();
                (200, serde_json::json!({"response": page}).to_string())
            }
            _ => (200, r#"{"response":[{"id":"last"}]}"#.into()),
        })
        .await;
        let devices =
            list_all_devices_with(&server.client, &server.config, &server.token, |_, t| {
                assert_eq!(t, None);
                true
            })
            .await
            .unwrap();
        assert_eq!(devices.len(), 501);
    }

    #[tokio::test]
    async fn site_devices_include_child_sites_and_sort_worst_first() {
        let server = MockServer::start(|_| {
            (
                200,
                serde_json::json!({"response": [
                    {"name": "ap-b", "metricsDetails": {"overallHealthScore": 9}},
                    {"name": "unknown"},
                    {"name": "sw-a", "metricsDetails": {"overallHealthScore": 3}}
                ]})
                .to_string(),
            )
        })
        .await;
        let devices = list_site_devices(&server.client, &server.config, &server.token, "s1")
            .await
            .unwrap();
        let names: Vec<_> = devices.iter().map(|d| d.name.as_deref().unwrap()).collect();
        assert_eq!(names, ["sw-a", "ap-b", "unknown"]);
        let req = &server.requests()[0];
        assert_eq!(req.path, "/dna/data/api/v1/networkDevices");
        assert_eq!(req.param("siteHierarchyId"), Some("*s1*"));
        assert_eq!(req.params("view"), ["configuration", "metrics"]);
    }
}
