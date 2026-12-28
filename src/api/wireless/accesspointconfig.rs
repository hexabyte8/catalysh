// src/api/wireless/getaccesspointconfig.rs

use crate::api::authentication::auth::Token;
use crate::app::config::Config;
use crate::helpers::http;
use anyhow::{Result, anyhow};
use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize, Deserialize)]
#[allow(non_snake_case)]
#[allow(dead_code)]
pub struct ApConfig {
    pub instanceUuid: Option<serde_json::Value>,
    pub instanceId: Option<f64>,
    pub authEntityId: Option<serde_json::Value>,
    pub displayName: Option<String>,
    pub authEntityClass: Option<serde_json::Value>,
    pub instanceTenantId: Option<String>,
    pub _orderedListOEIndex: Option<f64>,
    pub _orderedListOEAssocName: Option<serde_json::Value>,
    pub _creationOrderIndex: Option<f64>,
    pub _isBeingChanged: Option<bool>,
    pub deployPending: Option<String>,
    pub instanceCreatedOn: Option<serde_json::Value>,
    pub instanceUpdatedOn: Option<serde_json::Value>,
    pub changeLogList: Option<serde_json::Value>,
    pub instanceOrigin: Option<serde_json::Value>,
    pub lazyLoadedEntities: Option<serde_json::Value>,
    pub instanceVersion: Option<f64>,
    pub adminStatus: Option<String>,
    pub apHeight: Option<f64>,
    pub apMode: Option<String>,
    pub apName: Option<String>,
    pub ethMac: Option<String>,
    pub failoverPriority: Option<String>,
    pub ledBrightnessLevel: Option<i64>,
    pub ledStatus: Option<String>,
    pub location: Option<String>,
    pub macAddress: Option<String>,
    pub primaryControllerName: Option<String>,
    pub primaryIpAddress: Option<String>,
    pub secondaryControllerName: Option<String>,
    pub secondaryIpAddress: Option<String>,
    pub tertiaryControllerName: Option<String>,
    pub tertiaryIpAddress: Option<String>,
    pub meshDTOs: Option<Vec<serde_json::Value>>,
    pub radioDTOs: Option<Vec<RadioDTO>>,
    pub internalKey: Option<InternalKey>,
}

#[derive(Debug, Serialize, Deserialize)]
#[allow(non_snake_case)]
#[allow(dead_code)]
pub struct RadioDTO {
    pub instanceUuid: Option<serde_json::Value>,
    pub instanceId: Option<f64>,
    pub authEntityId: Option<serde_json::Value>,
    pub displayName: Option<String>,
    pub authEntityClass: Option<serde_json::Value>,
    pub instanceTenantId: Option<String>,
    pub _orderedListOEIndex: Option<f64>,
    pub _orderedListOEAssocName: Option<serde_json::Value>,
    pub _creationOrderIndex: Option<f64>,
    pub _isBeingChanged: Option<bool>,
    pub deployPending: Option<String>,
    pub instanceCreatedOn: Option<serde_json::Value>,
    pub instanceUpdatedOn: Option<serde_json::Value>,
    pub changeLogList: Option<serde_json::Value>,
    pub instanceOrigin: Option<serde_json::Value>,
    pub lazyLoadedEntities: Option<serde_json::Value>,
    pub instanceVersion: Option<f64>,
    pub adminStatus: Option<String>,
    pub antennaAngle: Option<f64>,
    pub antennaElevAngle: Option<f64>,
    pub antennaGain: Option<i64>,
    pub antennaPatternName: Option<String>,
    pub channelAssignmentMode: Option<String>,
    pub channelNumber: Option<i64>,
    pub channelWidth: Option<String>,
    pub cleanAirSI: Option<String>,
    pub ifType: Option<i64>,
    pub ifTypeValue: Option<String>,
    pub macAddress: Option<String>,
    pub powerAssignmentMode: Option<String>,
    pub powerlevel: Option<i64>,
    pub radioBand: Option<serde_json::Value>,
    pub radioRoleAssignment: Option<serde_json::Value>,
    pub slotId: Option<i64>,
    pub internalKey: Option<InternalKey>,
}

#[derive(Debug, Serialize, Deserialize)]
#[allow(non_snake_case)]
#[allow(dead_code)]
pub struct InternalKey {
    #[serde(rename = "type")]
    pub type_field: Option<String>,
    pub id: Option<f64>,
    pub longType: Option<String>,
    pub url: Option<String>,
}

pub async fn get_ap_config(config: &Config, token: &Token, mac_address: &str) -> Result<ApConfig> {
    let client = http::build_client(config)?;

    let url = format!(
        "{}/dna/intent/api/v1/wireless/accesspoint-configuration/summary",
        config.dnac_url
    );

    let resp = client
        .get(&url)
        .header("X-Auth-Token", &token.value)
        .query(&[("key", mac_address)])
        .send()
        .await?;

    if !resp.status().is_success() {
        return Err(anyhow!("Failed to retrieve AP config: {}", resp.status()));
    }

    let ap_config = resp.json::<ApConfig>().await?;
    Ok(ap_config)
}

/// Submit a reviewed Configure Access Points V2 request and return its task ID.
pub async fn configure_access_points(
    client: &reqwest::Client,
    config: &Config,
    token: &Token,
    payload: &serde_json::Value,
) -> Result<String> {
    use crate::api::workflows::approvision::ApProvisionResponse;

    let url = format!(
        "{}/dna/intent/api/v2/wireless/accesspoint-configuration",
        config.dnac_url
    );
    let result: ApProvisionResponse =
        http::post_authenticated(client, config, token, &url, payload).await?;
    result
        .response
        .and_then(|task| task.task_id)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| anyhow!("Configure Access Points did not return a task ID"))
}

/// Current AP settings (name, mode, LEDs, controllers, radios) by AP ethernet MAC.
pub async fn get_ap_configuration(
    client: &reqwest::Client,
    config: &Config,
    token: &Token,
    ethernet_mac: &str,
) -> Result<serde_json::Value> {
    let url = format!(
        "{}/dna/intent/api/v1/wireless/accesspoint-configuration/summary",
        config.dnac_url
    );
    let found: serde_json::Value =
        http::get_authenticated_with_query(client, config, token, &url, &[("key", ethernet_mac)])
            .await?;
    // Releases differ on whether the summary is wrapped in `response` or a list.
    let found = match found.get("response") {
        Some(inner) => inner.clone(),
        None => found,
    };
    let found = match found {
        serde_json::Value::Array(mut items) if !items.is_empty() => items.swap_remove(0),
        other => other,
    };
    if !found.is_object() {
        return Err(anyhow!("No AP configuration returned for {ethernet_mac}"));
    }
    Ok(found)
}
