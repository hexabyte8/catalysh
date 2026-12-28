// src/api/sites/assignment.rs
// Site assignment of network devices (Site Design APIs, Catalyst Center 2.3.7.6+).

use std::collections::HashSet;

use anyhow::{Result, anyhow};
use reqwest::Client;
use serde::Deserialize;
use serde_json::json;

use crate::api::authentication::auth::Token;
use crate::app::config::Config;
use crate::helpers::http;

/// Most devices one assign request accepts.
pub const MAX_ASSIGN: usize = 100;
const PAGE: usize = 500;
/// Stop paging after this many pages, in case a controller ignores the offset.
const MAX_PAGES: usize = 100;

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct DeviceIds {
    #[serde(default, deserialize_with = "crate::api::assurance::null_default")]
    device_ids: Vec<String>,
}

#[derive(Deserialize)]
struct Unassigned {
    #[serde(default)]
    response: Option<DeviceIds>,
}

/// IDs of every network device not assigned to any site.
pub async fn list_unassigned_device_ids(
    client: &Client,
    config: &Config,
    token: &Token,
) -> Result<HashSet<String>> {
    let url = format!(
        "{}/dna/intent/api/v1/networkDevices/notAssignedToSite",
        config.dnac_url
    );
    let mut ids = HashSet::new();
    for page in 0..MAX_PAGES {
        let params = [
            ("offset", (page * PAGE + 1).to_string()),
            ("limit", PAGE.to_string()),
        ];
        let listed: Unassigned =
            http::get_authenticated_with_query(client, config, token, &url, &params).await?;
        let batch = listed.response.unwrap_or_default().device_ids;
        let before = ids.len();
        let full = batch.len() >= PAGE;
        ids.extend(batch);
        if !full || ids.len() == before {
            break;
        }
    }
    Ok(ids)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TaskRef {
    task_id: Option<String>,
}

#[derive(Deserialize)]
struct TaskResponse {
    response: Option<TaskRef>,
}

/// Assign devices (at most [`MAX_ASSIGN`]) to a building or floor and return the task ID.
/// APs and sensors go on floors; other devices go in buildings. Provisioned devices
/// cannot be moved this way.
pub async fn assign_devices_to_site(
    client: &Client,
    config: &Config,
    token: &Token,
    device_ids: &[String],
    site_id: &str,
) -> Result<String> {
    anyhow::ensure!(!device_ids.is_empty(), "No devices to assign");
    anyhow::ensure!(
        device_ids.len() <= MAX_ASSIGN,
        "Catalyst Center assigns at most {MAX_ASSIGN} devices per request"
    );
    let url = format!(
        "{}/dna/intent/api/v1/networkDevices/assignToSite/apply",
        config.dnac_url
    );
    let body = json!({ "deviceIds": device_ids, "siteId": site_id });
    let resp: TaskResponse = http::post_authenticated(client, config, token, &url, &body).await?;
    resp.response
        .and_then(|r| r.task_id)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| anyhow!("Assign to site did not return a task ID"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::MockServer;

    #[tokio::test]
    async fn pages_through_unassigned_devices() {
        let server = MockServer::start(|req| {
            let ids: Vec<String> = match req.param("offset") {
                Some("1") => (0..PAGE).map(|n| format!("d{n}")).collect(),
                _ => vec!["last".into()],
            };
            (200, json!({"response": {"deviceIds": ids}}).to_string())
        })
        .await;
        let ids = list_unassigned_device_ids(&server.client, &server.config, &server.token)
            .await
            .unwrap();
        assert_eq!(ids.len(), PAGE + 1);
        let requests = server.requests();
        assert_eq!(requests.len(), 2);
        assert_eq!(
            requests[0].path,
            "/dna/intent/api/v1/networkDevices/notAssignedToSite"
        );
        assert_eq!(requests[1].param("offset"), Some("501"));
        assert_eq!(requests[1].param("limit"), Some("500"));
    }

    #[tokio::test]
    async fn posts_device_ids_and_site_id() {
        let server = MockServer::start(|_| {
            (
                202,
                r#"{"version":"1.0","response":{"url":"/task/t9","taskId":"t9"}}"#.into(),
            )
        })
        .await;
        let ids = vec!["a".to_string(), "b".to_string()];
        let task =
            assign_devices_to_site(&server.client, &server.config, &server.token, &ids, "f1")
                .await
                .unwrap();
        assert_eq!(task, "t9");
        let request = &server.requests()[0];
        assert_eq!(request.method, "POST");
        assert_eq!(
            request.path,
            "/dna/intent/api/v1/networkDevices/assignToSite/apply"
        );
        assert_eq!(
            request.body,
            json!({"deviceIds": ["a", "b"], "siteId": "f1"})
        );
    }
}
