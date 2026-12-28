// src/api/sites/hierarchy.rs
// Site inventory (GET /dna/intent/api/v1/sites) and per-site Assurance health
// (GET /dna/data/api/v1/siteHealthSummaries). Both need Catalyst Center 2.3.7.6 or later.

use std::collections::HashSet;

use anyhow::Result;
use reqwest::Client;
use serde::{Deserialize, Serialize};

use crate::api::assurance::null_default;
use crate::api::authentication::auth::Token;
use crate::app::config::Config;
use crate::helpers::http;

/// Largest page the sites API returns.
const SITES_PAGE: usize = 500;
/// Stop paging after this many requests even if full pages keep coming.
const MAX_SITE_PAGES: usize = 40;
/// Largest page the site health summaries API returns.
pub const SUMMARY_PAGE: usize = 20;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SiteNode {
    pub id: Option<String>,
    pub parent_id: Option<String>,
    pub name: Option<String>,
    pub name_hierarchy: Option<String>,
    /// global, area, building or floor.
    #[serde(rename = "type")]
    pub site_type: Option<String>,
    pub floor_number: Option<f64>,
}

#[derive(Deserialize)]
#[serde(bound(deserialize = "T: Deserialize<'de>"))]
struct Listed<T> {
    #[serde(default, deserialize_with = "null_default")]
    response: Vec<T>,
}

/// Every site in the hierarchy, including Global and floors.
pub async fn get_site_nodes(
    client: &Client,
    config: &Config,
    token: &Token,
) -> Result<Vec<SiteNode>> {
    let url = format!("{}/dna/intent/api/v1/sites", config.dnac_url);
    let mut sites = Vec::new();
    let mut seen = HashSet::new();
    for page in 0..MAX_SITE_PAGES {
        let params = [
            ("offset", (page * SITES_PAGE + 1).to_string()),
            ("limit", SITES_PAGE.to_string()),
        ];
        let listed: Listed<SiteNode> =
            http::get_authenticated_with_query(client, config, token, &url, &params).await?;
        let full_page = listed.response.len() >= SITES_PAGE;
        let before = sites.len();
        for site in listed.response {
            if site.id.as_ref().is_none_or(|id| seen.insert(id.clone())) {
                sites.push(site);
            }
        }
        // A controller that ignores the offset would return the same page forever.
        if !full_page || sites.len() == before {
            break;
        }
    }
    Ok(sites)
}

/// Health counts for one site. Percentages are null when there is no data.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SiteHealthSummary {
    pub id: Option<String>,
    pub network_device_good_health_percentage: Option<f64>,
    pub network_device_good_health_count: Option<f64>,
    pub network_device_count: Option<f64>,
    pub access_device_good_health_percentage: Option<f64>,
    pub access_device_good_health_count: Option<f64>,
    pub access_device_count: Option<f64>,
    pub distribution_device_good_health_percentage: Option<f64>,
    pub distribution_device_good_health_count: Option<f64>,
    pub distribution_device_count: Option<f64>,
    pub core_device_good_health_percentage: Option<f64>,
    pub core_device_good_health_count: Option<f64>,
    pub core_device_count: Option<f64>,
    pub router_device_good_health_percentage: Option<f64>,
    pub router_device_good_health_count: Option<f64>,
    pub router_device_count: Option<f64>,
    pub switch_device_good_health_percentage: Option<f64>,
    pub switch_device_good_health_count: Option<f64>,
    pub switch_device_count: Option<f64>,
    pub wlc_device_good_health_percentage: Option<f64>,
    pub wlc_device_good_health_count: Option<f64>,
    pub wlc_device_count: Option<f64>,
    pub ap_device_good_health_percentage: Option<f64>,
    pub ap_device_good_health_count: Option<f64>,
    pub ap_device_count: Option<f64>,
    pub wireless_device_good_health_percentage: Option<f64>,
    pub wireless_device_good_health_count: Option<f64>,
    pub wireless_device_count: Option<f64>,
    pub client_good_health_percentage: Option<f64>,
    pub client_good_health_count: Option<f64>,
    pub client_count: Option<f64>,
    pub wired_client_good_health_percentage: Option<f64>,
    pub wired_client_good_health_count: Option<f64>,
    pub wired_client_count: Option<f64>,
    pub wireless_client_good_health_percentage: Option<f64>,
    pub wireless_client_good_health_count: Option<f64>,
    pub wireless_client_count: Option<f64>,
    pub client_data_usage: Option<f64>,
    pub p1_issue_count: Option<f64>,
    pub p2_issue_count: Option<f64>,
    pub p3_issue_count: Option<f64>,
    pub p4_issue_count: Option<f64>,
    pub issue_count: Option<f64>,
}

/// Latest health for up to [`SUMMARY_PAGE`] sites, with active issues counted from
/// `issues_since` (epoch ms).
pub async fn get_site_summaries(
    client: &Client,
    config: &Config,
    token: &Token,
    ids: &[String],
    window: crate::api::assurance::TimeWindow,
) -> Result<Vec<SiteHealthSummary>> {
    let url = format!("{}/dna/data/api/v1/siteHealthSummaries", config.dnac_url);
    let mut params = vec![
        ("startTime", window.start_time.to_string()),
        ("endTime", window.end_time.to_string()),
        ("limit", SUMMARY_PAGE.to_string()),
        ("offset", "1".to_string()),
        ("view", "network".to_string()),
        ("view", "client".to_string()),
        ("view", "issue".to_string()),
    ];
    params.extend(ids.iter().take(SUMMARY_PAGE).map(|id| ("id", id.clone())));
    let listed: Listed<SiteHealthSummary> =
        http::get_authenticated_with_query(client, config, token, &url, &params).await?;
    Ok(listed.response)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::MockServer;
    use serde_json::json;

    #[tokio::test]
    async fn pages_through_the_site_inventory() {
        let server = MockServer::start(|req| {
            let offset: usize = req.param("offset").unwrap().parse().unwrap();
            // 501 sites: one full page, then a single site.
            let count = if offset == 1 { 500 } else { 1 };
            let sites: Vec<_> = (0..count)
                .map(
                    |i| json!({"id": format!("s{}", offset + i), "parentId": "g", "type": "floor"}),
                )
                .collect();
            (200, json!({"response": sites}).to_string())
        })
        .await;
        let sites = get_site_nodes(&server.client, &server.config, &server.token)
            .await
            .unwrap();
        assert_eq!(sites.len(), 501);
        assert_eq!(sites[0].site_type.as_deref(), Some("floor"));
        let offsets: Vec<_> = server
            .requests()
            .iter()
            .map(|r| r.param("offset").unwrap().to_string())
            .collect();
        assert_eq!(offsets, ["1", "501"]);
    }

    #[tokio::test]
    async fn requests_health_for_specific_sites() {
        let server = MockServer::start(|_| {
            (
                200,
                json!({"response": [{"id": "b1", "networkDeviceGoodHealthPercentage": null,
                                     "clientCount": 12, "p1IssueCount": 2}]})
                .to_string(),
            )
        })
        .await;
        let ids = vec!["b1".to_string(), "f2".to_string()];
        let window = crate::api::assurance::TimeWindow {
            start_time: 5,
            end_time: 9,
        };
        let summaries =
            get_site_summaries(&server.client, &server.config, &server.token, &ids, window)
                .await
                .unwrap();
        assert_eq!(summaries[0].client_count, Some(12.0));
        assert_eq!(summaries[0].network_device_good_health_percentage, None);
        let request = &server.requests()[0];
        assert_eq!(request.path, "/dna/data/api/v1/siteHealthSummaries");
        assert_eq!(request.params("id"), ["b1", "f2"]);
        assert_eq!(request.params("view"), ["network", "client", "issue"]);
        assert_eq!(request.param("startTime"), Some("5"));
        assert_eq!(request.param("endTime"), Some("9"));
    }
}
