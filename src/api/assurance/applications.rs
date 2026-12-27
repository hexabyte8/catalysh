// src/api/assurance/applications.rs
// Application experience: GET /dna/data/api/v1/networkApplications

use super::{PagedResponse, TimeWindow};
use crate::api::authentication::auth::Token;
use crate::app::config::Config;
use crate::helpers::http;
use anyhow::Result;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NetworkApplication {
    pub application_name: Option<String>,
    pub business_relevance: Option<String>,
    pub traffic_class: Option<String>,
    pub site_id: Option<String>,
    pub ssid: Option<String>,
    pub exporter_ip_address: Option<String>,
    pub health_score: Option<f64>,
    pub usage: Option<f64>,
    pub throughput: Option<f64>,
    pub packet_loss_percent: Option<f64>,
    pub network_latency: Option<f64>,
    pub application_server_latency: Option<f64>,
    pub client_network_latency: Option<f64>,
    pub server_network_latency: Option<f64>,
    pub jitter: Option<f64>,
    #[serde(flatten)]
    pub other: BTreeMap<String, serde_json::Value>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum AppSort {
    Health,
    Usage,
    Loss,
    Latency,
    Jitter,
    Name,
}

impl AppSort {
    fn api_field(self) -> (&'static str, &'static str) {
        match self {
            Self::Health => ("healthScore", "asc"),
            Self::Usage => ("usage", "desc"),
            Self::Loss => ("packetLossPercent", "desc"),
            Self::Latency => ("networkLatency", "desc"),
            Self::Jitter => ("jitter", "desc"),
            Self::Name => ("applicationName", "asc"),
        }
    }
}

#[derive(Clone, Debug)]
pub struct AppQuery {
    pub window: TimeWindow,
    /// Catalyst Center requires a building UUID here.
    pub site_id: String,
    pub ssid: Option<String>,
    pub application: Option<String>,
    pub sort: AppSort,
    pub limit: u32,
}

pub async fn list_applications(
    client: &Client,
    config: &Config,
    token: &Token,
    query: &AppQuery,
) -> Result<Vec<NetworkApplication>> {
    let url = format!("{}/dna/data/api/v1/networkApplications", config.dnac_url);
    let (sort_by, order) = query.sort.api_field();
    let mut params = vec![
        ("startTime", query.window.start_time.to_string()),
        ("endTime", query.window.end_time.to_string()),
        ("limit", query.limit.to_string()),
        ("offset", "1".to_string()),
        ("sortBy", sort_by.to_string()),
        ("order", order.to_string()),
        ("siteId", query.site_id.clone()),
    ];
    if let Some(ssid) = &query.ssid {
        params.push(("ssid", ssid.clone()));
    }
    if let Some(name) = &query.application {
        params.push(("applicationName", name.clone()));
    }
    let resp: PagedResponse<NetworkApplication> =
        http::get_authenticated_with_query(client, config, token, &url, &params).await?;
    Ok(resp.response)
}
