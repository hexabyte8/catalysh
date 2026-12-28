#![allow(dead_code)]
// src/api/platform/mod.rs
use crate::api::assurance::lenient_string;
use crate::api::authentication::auth::Token;
use crate::app::config::Config;
use crate::helpers::http;
use anyhow::Result;
use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DnacRelease {
    #[serde(default, deserialize_with = "lenient_string")]
    pub version: Option<String>,
    #[serde(default, deserialize_with = "lenient_string")]
    pub name: Option<String>,
    #[serde(default, deserialize_with = "lenient_string")]
    pub installed_version: Option<String>,
    #[serde(default, deserialize_with = "lenient_string")]
    pub system_version: Option<String>,
    pub packages: Option<Vec<DnacPackage>>,
    pub core_packages_install_status: Option<Vec<serde_json::Value>>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct DnacReleaseResponse {
    pub response: Option<DnacRelease>,
    pub version: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DnacPackage {
    pub name: Option<String>,
    pub version: Option<String>,
    pub install_mode: Option<String>,
}

// The release API lists packages as "name:version" strings; the packages API uses objects.
impl<'de> Deserialize<'de> for DnacPackage {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Object {
            #[serde(default, deserialize_with = "lenient_string")]
            name: Option<String>,
            #[serde(default, deserialize_with = "lenient_string")]
            version: Option<String>,
            #[serde(default, deserialize_with = "lenient_string")]
            install_mode: Option<String>,
        }
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Text(String),
            Object(Object),
        }
        Ok(match Raw::deserialize(deserializer)? {
            Raw::Text(text) => {
                let (name, version) = match text.rsplit_once(':') {
                    Some((name, version)) => (name.to_string(), Some(version.to_string())),
                    None => (text, None),
                };
                DnacPackage {
                    name: Some(name),
                    version,
                    install_mode: None,
                }
            }
            Raw::Object(o) => DnacPackage {
                name: o.name,
                version: o.version,
                install_mode: o.install_mode,
            },
        })
    }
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
    #[serde(default, deserialize_with = "lenient_string")]
    pub severity: Option<String>,
    #[serde(default, deserialize_with = "lenient_string")]
    pub hostname: Option<String>,
    #[serde(default, deserialize_with = "lenient_string")]
    pub instance: Option<String>,
    #[serde(default, deserialize_with = "lenient_string")]
    pub domain: Option<String>,
    #[serde(default, deserialize_with = "lenient_string")]
    pub sub_domain: Option<String>,
    #[serde(default, deserialize_with = "lenient_string")]
    pub description: Option<String>,
    #[serde(default, deserialize_with = "lenient_string")]
    pub state: Option<String>,
    #[serde(default, deserialize_with = "lenient_string")]
    pub status: Option<String>,
    #[serde(default, deserialize_with = "lenient_string")]
    pub timestamp: Option<String>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SystemHealthResponse {
    #[serde(default, deserialize_with = "crate::api::assurance::null_default")]
    pub health_events: Vec<SystemHealthEvent>,
    #[serde(default, deserialize_with = "lenient_string")]
    pub host_name: Option<String>,
    #[serde(default, deserialize_with = "crate::api::assurance::null_default")]
    pub cimcaddress: Vec<serde_json::Value>,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_release_packages_listed_as_name_version_strings() {
        let release: DnacReleaseResponse = serde_json::from_value(serde_json::json!({
            "response": {
                "name": "Catalyst Center",
                "installedVersion": "2.3.7.9",
                "packages": ["access-control-application:2.1.723.60765", {"name": "ai-network-analytics", "version": "3.1"}]
            }
        }))
        .unwrap();
        let packages = release.response.unwrap().packages.unwrap();
        assert_eq!(
            packages[0].name.as_deref(),
            Some("access-control-application")
        );
        assert_eq!(packages[0].version.as_deref(), Some("2.1.723.60765"));
        assert_eq!(packages[1].version.as_deref(), Some("3.1"));
    }

    #[test]
    fn reads_numeric_system_health_fields() {
        let health: SystemHealthResponse = serde_json::from_value(serde_json::json!({
            "healthEvents": [{"severity": 1, "timestamp": 1766848893000_i64, "description": "Disk full"}],
            "hostName": "cc-1",
            "cimcaddress": [{"ip": "10.0.0.9"}]
        }))
        .unwrap();
        assert_eq!(health.health_events[0].severity.as_deref(), Some("1"));
        assert_eq!(
            health.health_events[0].timestamp.as_deref(),
            Some("1766848893000")
        );
    }
}
