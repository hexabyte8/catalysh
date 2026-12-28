#![allow(dead_code)]
// src/api/commandrunner/mod.rs
use crate::api::authentication::auth::Token;
use crate::app::config::Config;
use crate::helpers::http;
use anyhow::{Result, anyhow};
use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandRunnerTaskResponse {
    pub task_id: Option<String>,
    pub url: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct CommandRunnerResponse {
    pub response: Option<CommandRunnerTaskResponse>,
    pub version: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct LegitReadsResponse {
    pub response: Option<Vec<String>>,
    pub version: Option<String>,
}

pub async fn exec_commands(
    config: &Config,
    token: &Token,
    commands: Vec<String>,
    device_uuids: Vec<String>,
) -> Result<CommandRunnerResponse> {
    let client = http::build_client(config)?;
    let url = format!(
        "{}/dna/intent/api/v1/network-device-poller/cli/read-request",
        config.dnac_url
    );
    let body = serde_json::json!({
        "commands": commands,
        "deviceUuids": device_uuids
    });
    let resp = client
        .post(&url)
        .header("X-Auth-Token", &token.value)
        .header("Content-Type", "application/json")
        .json(&body)
        .send()
        .await?;

    if !resp.status().is_success() {
        return Err(anyhow!("POST to {} failed: {}", url, resp.status()));
    }

    Ok(resp.json::<CommandRunnerResponse>().await?)
}

pub async fn get_legit_reads(config: &Config, token: &Token) -> Result<LegitReadsResponse> {
    let client = http::build_client(config)?;
    let url = format!(
        "{}/dna/intent/api/v1/network-device-poller/cli/legit-reads",
        config.dnac_url
    );
    http::get_authenticated(&client, config, token, &url).await
}

/// Command Runner accepts at most this many commands per request.
pub const MAX_COMMANDS_PER_REQUEST: usize = 5;

#[derive(Clone, Debug, PartialEq)]
pub struct CommandOutput {
    pub command: String,
    /// `SUCCESS`, `FAILURE` or `BLACKLISTED` as reported by Command Runner.
    pub status: String,
    pub output: String,
}

/// Run read-only commands on one device and wait for their output.
pub async fn run_read_commands(
    client: &reqwest::Client,
    config: &Config,
    token: &Token,
    device_uuid: &str,
    commands: &[String],
    poll: std::time::Duration,
    max_wait: std::time::Duration,
) -> Result<Vec<CommandOutput>> {
    let url = format!(
        "{}/dna/intent/api/v1/network-device-poller/cli/read-request",
        config.dnac_url
    );
    let mut outputs = Vec::new();
    for chunk in commands.chunks(MAX_COMMANDS_PER_REQUEST) {
        let body = serde_json::json!({
            "name": "catalysh-triage",
            "commands": chunk,
            "deviceUuids": [device_uuid],
        });
        let submitted: CommandRunnerResponse =
            http::post_authenticated(client, config, token, &url, &body).await?;
        let task_id = submitted
            .response
            .and_then(|r| r.task_id)
            .filter(|id| !id.is_empty())
            .ok_or_else(|| anyhow!("Command Runner did not return a task ID"))?;
        let file_id = wait_for_file(client, config, token, &task_id, poll, max_wait).await?;
        let file_url = format!("{}/dna/intent/api/v1/file/{}", config.dnac_url, file_id);
        let results: serde_json::Value =
            http::get_authenticated(client, config, token, &file_url).await?;
        let device = results
            .as_array()
            .and_then(|all| {
                all.iter()
                    .find(|d| d["deviceUuid"] == device_uuid)
                    .or_else(|| all.first())
            })
            .ok_or_else(|| anyhow!("Command Runner returned no results for the device"))?;
        for command in chunk {
            let found = ["SUCCESS", "FAILURE", "BLACKLISTED"]
                .iter()
                .find_map(|status| {
                    let by_command = device["commandResponses"][status].as_object()?;
                    let output = by_command.get(command).or_else(|| {
                        by_command
                            .iter()
                            .find(|(k, _)| k.trim() == command.trim())
                            .map(|(_, v)| v)
                    })?;
                    Some((
                        status.to_string(),
                        output.as_str().unwrap_or_default().to_string(),
                    ))
                });
            let (status, output) =
                found.unwrap_or_else(|| ("MISSING".into(), "No output was returned.".into()));
            outputs.push(CommandOutput {
                command: command.clone(),
                status,
                output,
            });
        }
    }
    Ok(outputs)
}

async fn wait_for_file(
    client: &reqwest::Client,
    config: &Config,
    token: &Token,
    task_id: &str,
    poll: std::time::Duration,
    max_wait: std::time::Duration,
) -> Result<String> {
    let started = std::time::Instant::now();
    loop {
        let task = crate::api::task::get_task_with_client(client, config, token, task_id)
            .await?
            .response
            .ok_or_else(|| anyhow!("Catalyst Center returned no details for task {task_id}"))?;
        let progress = task.progress.clone().unwrap_or_default();
        if task.is_error == Some(true) {
            return Err(anyhow!(
                "Command Runner task failed: {}",
                task.failure_reason
                    .filter(|r| !r.is_empty())
                    .unwrap_or(progress)
            ));
        }
        if let Some(file_id) = serde_json::from_str::<serde_json::Value>(&progress)
            .ok()
            .and_then(|p| p["fileId"].as_str().map(str::to_string))
        {
            return Ok(file_id);
        }
        if started.elapsed() >= max_wait {
            return Err(anyhow!(
                "Timed out waiting for Command Runner task {task_id}; check it in Catalyst Center"
            ));
        }
        tokio::time::sleep(poll).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{MockServer, by_path};
    use serde_json::json;
    use std::time::Duration;

    #[tokio::test]
    async fn batches_commands_by_five_and_reads_each_status() {
        let server = MockServer::start(|req| match req.path.as_str() {
            "/dna/intent/api/v1/network-device-poller/cli/read-request" => {
                let n = req.body["commands"].as_array().unwrap().len();
                (
                    200,
                    json!({"response": {"taskId": format!("task-{n}")}}).to_string(),
                )
            }
            p if p.starts_with("/dna/intent/api/v1/task/") => {
                let n = p.rsplit('-').next().unwrap();
                let progress = json!({"fileId": format!("file-{n}")}).to_string();
                (200, json!({"response": {"progress": progress}}).to_string())
            }
            "/dna/intent/api/v1/file/file-5" => (
                200,
                json!([{"deviceUuid": "dev-1", "commandResponses": {
                    "SUCCESS": {"c1": "one", "c2": "two", "c3": "three", "c4 ": "four"},
                    "FAILURE": {"c5": "% Invalid input"},
                    "BLACKLISTED": {}
                }}])
                .to_string(),
            ),
            "/dna/intent/api/v1/file/file-1" => (
                200,
                json!([{"deviceUuid": "dev-1", "commandResponses": {
                    "SUCCESS": {}, "FAILURE": {}, "BLACKLISTED": {"c6": "not allowed"}
                }}])
                .to_string(),
            ),
            _ => (404, "{}".into()),
        })
        .await;
        let commands: Vec<String> = (1..=6).map(|i| format!("c{i}")).collect();
        let outputs = run_read_commands(
            &server.client,
            &server.config,
            &server.token,
            "dev-1",
            &commands,
            Duration::ZERO,
            Duration::ZERO,
        )
        .await
        .unwrap();
        let statuses: Vec<_> = outputs.iter().map(|o| o.status.as_str()).collect();
        assert_eq!(
            statuses,
            [
                "SUCCESS",
                "SUCCESS",
                "SUCCESS",
                "SUCCESS",
                "FAILURE",
                "BLACKLISTED"
            ]
        );
        assert_eq!(outputs[3].output, "four");

        let requests = by_path(&server.requests());
        let posts = &requests["/dna/intent/api/v1/network-device-poller/cli/read-request"];
        assert_eq!(posts.len(), 2);
        assert_eq!(
            posts[0].body["commands"],
            json!(["c1", "c2", "c3", "c4", "c5"])
        );
        assert_eq!(posts[1].body["commands"], json!(["c6"]));
        assert!(
            posts
                .iter()
                .all(|p| p.body["deviceUuids"] == json!(["dev-1"]))
        );
    }

    #[tokio::test]
    async fn reports_a_failed_command_runner_task() {
        let server = MockServer::start(|req| match req.path.as_str() {
            "/dna/intent/api/v1/network-device-poller/cli/read-request" => {
                (200, r#"{"response":{"taskId":"t"}}"#.into())
            }
            _ => (
                200,
                r#"{"response":{"isError":true,"failureReason":"Device unreachable"}}"#.into(),
            ),
        })
        .await;
        let error = run_read_commands(
            &server.client,
            &server.config,
            &server.token,
            "dev-1",
            &["show version".into()],
            Duration::ZERO,
            Duration::ZERO,
        )
        .await
        .unwrap_err();
        assert!(format!("{error:#}").contains("Device unreachable"));
    }
}
