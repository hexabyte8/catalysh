#![allow(dead_code)]
// src/api/task/mod.rs
use crate::api::authentication::auth::Token;
use crate::app::config::Config;
use crate::helpers::http;
use anyhow::Result;
use serde::{Deserialize, Serialize};

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Task {
    pub id: Option<String>,
    pub data: Option<String>,
    pub service_type: Option<String>,
    pub is_error: Option<bool>,
    pub start_time: Option<i64>,
    pub end_time: Option<i64>,
    pub username: Option<String>,
    pub progress: Option<String>,
    pub error_code: Option<String>,
    pub failure_reason: Option<String>,
    pub instance_tenant_id: Option<String>,
    pub root_id: Option<String>,
    pub parent_id: Option<String>,
    pub version: Option<i64>,
    pub last_update: Option<i64>,
    pub operation_id_list: Option<serde_json::Value>,
    pub additional_status_url: Option<String>,
    pub result_location: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct TaskListResponse {
    pub response: Option<Vec<Task>>,
    pub version: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct TaskDetailResponse {
    pub response: Option<Task>,
    pub version: Option<String>,
}

pub async fn list_tasks(
    config: &Config,
    token: &Token,
    offset: u32,
    limit: u32,
) -> Result<TaskListResponse> {
    let client = http::build_client(config)?;
    let url = format!(
        "{}/dna/intent/api/v1/task?offset={}&limit={}",
        config.dnac_url, offset, limit
    );
    http::get_authenticated(&client, config, token, &url).await
}

pub async fn get_task(config: &Config, token: &Token, task_id: &str) -> Result<TaskDetailResponse> {
    let client = http::build_client(config)?;
    get_task_with_client(&client, config, token, task_id).await
}

pub async fn get_task_with_client(
    client: &reqwest::Client,
    config: &Config,
    token: &Token,
    task_id: &str,
) -> Result<TaskDetailResponse> {
    let url = format!("{}/dna/intent/api/v1/task/{}", config.dnac_url, task_id);
    http::get_authenticated(client, config, token, &url).await
}

/// Poll a task until it fails, ends, or `max_wait` passes, and return its last status.
pub async fn follow_task(
    client: &reqwest::Client,
    config: &Config,
    token: &Token,
    task_id: &str,
    poll: std::time::Duration,
    max_wait: std::time::Duration,
) -> Result<Task> {
    follow_task_with(client, config, token, task_id, poll, max_wait, |_| {}).await
}

/// [`follow_task`], calling `on_status` with each status seen while it runs.
pub async fn follow_task_with(
    client: &reqwest::Client,
    config: &Config,
    token: &Token,
    task_id: &str,
    poll: std::time::Duration,
    max_wait: std::time::Duration,
    on_status: impl Fn(&Task),
) -> Result<Task> {
    let started = std::time::Instant::now();
    loop {
        let task = get_task_with_client(client, config, token, task_id)
            .await?
            .response
            .ok_or_else(|| anyhow::anyhow!("No details returned for the task"))?;
        on_status(&task);
        let ended = task.is_error == Some(true) || task.end_time.is_some_and(|t| t > 0);
        if ended || started.elapsed() >= max_wait {
            return Ok(task);
        }
        tokio::time::sleep(poll).await;
    }
}
