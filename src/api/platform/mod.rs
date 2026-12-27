#![allow(dead_code)]
// src/api/platform/mod.rs
use crate::api::authentication::auth::Token;
use crate::app::config::Config;
use crate::helpers::http;
use anyhow::Result;
use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DnacRelease {
    pub version: Option<String>,
    pub name: Option<String>,
    pub installed_version: Option<String>,
    pub system_version: Option<String>,
    pub packages: Option<Vec<DnacPackage>>,
    pub core_packages_install_status: Option<Vec<serde_json::Value>>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct DnacReleaseResponse {
    pub response: Option<DnacRelease>,
    pub version: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DnacPackage {
    pub name: Option<String>,
    pub version: Option<String>,
    pub install_mode: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct DnacPackagesResponse {
    pub response: Option<Vec<DnacPackage>>,
    pub version: Option<String>,
}

pub async fn get_release(config: &Config, token: &Token) -> Result<DnacReleaseResponse> {
    let client = http::build_client(config)?;
    let url = format!("{}/dna/intent/api/v1/dnac-release", config.dnac_url);
    http::get_authenticated(&client, config, token, &url).await
}

pub async fn get_packages(config: &Config, token: &Token) -> Result<DnacPackagesResponse> {
    let client = http::build_client(config)?;
    let url = format!("{}/dna/intent/api/v1/dnac-packages", config.dnac_url);
    http::get_authenticated(&client, config, token, &url).await
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SystemHealthEvent {
    pub severity: Option<String>,
    pub hostname: Option<String>,
    pub instance: Option<String>,
    pub domain: Option<String>,
    pub sub_domain: Option<String>,
    pub description: Option<String>,
    pub state: Option<String>,
    pub status: Option<String>,
    pub timestamp: Option<String>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SystemHealthResponse {
    #[serde(default, deserialize_with = "crate::api::assurance::null_default")]
    pub health_events: Vec<SystemHealthEvent>,
    pub host_name: Option<String>,
    #[serde(default, deserialize_with = "crate::api::assurance::null_default")]
    pub cimcaddress: Vec<String>,
    pub version: Option<String>,
}

/// Latest Catalyst Center system health events
/// (GET /dna/intent/api/v1/diagnostics/system/health).
pub async fn get_system_health(
    config: &Config,
    token: &Token,
    summary: bool,
    domain: Option<&str>,
    subdomain: Option<&str>,
    limit: u32,
) -> Result<SystemHealthResponse> {
    let client = http::build_client(config)?;
    let url = format!(
        "{}/dna/intent/api/v1/diagnostics/system/health",
        config.dnac_url
    );
    let mut params = vec![
        ("summary", summary.to_string()),
        ("limit", limit.to_string()),
        ("offset", "0".to_string()),
    ];
    if let Some(domain) = domain {
        params.push(("domain", domain.to_string()));
    }
    if let Some(subdomain) = subdomain {
        params.push(("subdomain", subdomain.to_string()));
    }
    http::get_authenticated_with_query(&client, config, token, &url, &params).await
}
