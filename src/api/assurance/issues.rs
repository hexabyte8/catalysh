// src/api/assurance/issues.rs
// Assurance issues with suggested actions, plus resolve/ignore lifecycle actions.

use super::{DataResponse, TimeWindow};
use crate::api::authentication::auth::Token;
use crate::app::config::Config;
use crate::helpers::http::{self, RateLimited};
use crate::helpers::ratelimit::RateLimiter;
use anyhow::{Result, bail};
use futures_util::StreamExt;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

const PAGE_LIMIT: usize = 25;

#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum IssueStatus {
    Active,
    Resolved,
    Ignored,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum IssuePriority {
    P1,
    P2,
    P3,
    P4,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum IssueSeverity {
    High,
    Medium,
    Low,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum IssueEntity {
    NetworkDevice,
    Client,
    Application,
    Sensor,
}

fn value_name<T: clap::ValueEnum>(value: T) -> String {
    value
        .to_possible_value()
        .map(|v| v.get_name().to_string())
        .unwrap_or_default()
}

impl IssuePriority {
    fn api_value(self) -> String {
        value_name(self).to_ascii_uppercase()
    }
}

impl IssueEntity {
    fn api_value(self) -> String {
        value_name(self).replace('-', " ")
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SuggestedStep {
    pub command: Option<String>,
    pub description: Option<String>,
    pub entity_id: Option<String>,
    pub step_type: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SuggestedAction {
    pub message: Option<String>,
    #[serde(default, deserialize_with = "super::null_default")]
    pub steps: Vec<SuggestedStep>,
}

/// Issue-specific context such as `managementIpAddr` or `areaName`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct IssueAttribute {
    pub key: Option<String>,
    pub value: Option<serde_json::Value>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssuranceIssue {
    pub issue_id: Option<String>,
    pub name: Option<String>,
    pub description: Option<String>,
    pub summary: Option<String>,
    pub priority: Option<String>,
    pub severity: Option<String>,
    pub device_type: Option<String>,
    pub category: Option<String>,
    pub entity_type: Option<String>,
    pub entity_id: Option<String>,
    pub first_occurred_time: Option<i64>,
    pub most_recent_occurred_time: Option<i64>,
    pub status: Option<String>,
    pub updated_by: Option<String>,
    pub updated_time: Option<i64>,
    pub notes: Option<String>,
    pub site_hierarchy: Option<String>,
    #[serde(default, deserialize_with = "super::null_default")]
    pub suggested_actions: Vec<SuggestedAction>,
    #[serde(default, deserialize_with = "super::null_default")]
    pub additional_attributes: Vec<IssueAttribute>,
    #[serde(flatten)]
    pub other: BTreeMap<String, serde_json::Value>,
}

impl AssuranceIssue {
    pub fn affected_device_id(&self) -> Option<&str> {
        let network_device = self
            .entity_type
            .as_deref()
            .is_some_and(|kind| kind.eq_ignore_ascii_case("network device"));
        self.other
            .get("networkDeviceId")
            .and_then(serde_json::Value::as_str)
            .into_iter()
            .chain(self.additional_attributes.iter().filter_map(
                |attr| match attr.key.as_deref()? {
                    "deviceUuid" | "networkDeviceId" => attr.value.as_ref()?.as_str(),
                    _ => None,
                },
            ))
            .chain(self.entity_id.as_deref().filter(|_| network_device))
            .find(|id| crate::helpers::resolver::is_uuid(id))
    }

    pub fn title(&self) -> &str {
        self.summary
            .as_deref()
            .or(self.name.as_deref())
            .unwrap_or("N/A")
    }
}

#[derive(Clone, Debug, Default)]
pub struct IssueQuery {
    pub window: Option<TimeWindow>,
    pub statuses: Vec<IssueStatus>,
    pub priorities: Vec<IssuePriority>,
    pub severities: Vec<IssueSeverity>,
    pub entity_type: Option<IssueEntity>,
    pub mac_address: Option<String>,
    pub network_device_id: Option<String>,
    pub site_id: Option<String>,
    /// Site id hierarchy filter; `*` wildcards are allowed (`*<siteId>*` covers child sites).
    pub site_hierarchy_id: Option<String>,
    pub limit: usize,
}

impl IssueQuery {
    fn params(&self, offset: usize, page_limit: usize) -> Vec<(&'static str, String)> {
        let mut params = vec![
            ("limit", page_limit.to_string()),
            ("offset", offset.to_string()),
            ("sortBy", "mostRecentOccurredTime".to_string()),
            ("order", "desc".to_string()),
        ];
        if let Some(window) = self.window {
            params.push(("startTime", window.start_time.to_string()));
            params.push(("endTime", window.end_time.to_string()));
        }
        params.extend(self.statuses.iter().map(|s| ("status", value_name(*s))));
        params.extend(self.priorities.iter().map(|p| ("priority", p.api_value())));
        params.extend(self.severities.iter().map(|s| ("severity", value_name(*s))));
        if let Some(entity) = self.entity_type {
            params.push(("entityType", entity.api_value()));
        }
        if let Some(mac) = &self.mac_address {
            params.push(("macAddress", mac.clone()));
        }
        if let Some(id) = &self.network_device_id {
            params.push(("networkDeviceId", id.clone()));
        }
        if let Some(id) = &self.site_id {
            params.push(("siteId", id.clone()));
        }
        if let Some(id) = &self.site_hierarchy_id {
            params.push(("siteHierarchyId", id.clone()));
        }
        params
    }
}

#[derive(Deserialize)]
struct IssuePageInfo {
    count: Option<usize>,
}

#[derive(Deserialize)]
struct IssuePage {
    #[serde(default, deserialize_with = "super::null_default")]
    response: Vec<AssuranceIssue>,
    page: Option<IssuePageInfo>,
}

/// Pages fetched at once after the first page reports the total.
const PARALLEL_PAGES: usize = 4;

/// Catalyst Center allows about 100 issue-list calls a minute. Stay under that, with
/// room for other tools, so a large site loads steadily instead of hitting 429.
pub static ISSUE_API: RateLimiter = if cfg!(test) {
    RateLimiter::new(1e9, 1e12)
} else {
    RateLimiter::new(20.0, 80.0)
};

/// Times to retry a page that is still rate limited after pacing.
const RATE_LIMIT_RETRIES: u32 = 6;

async fn fetch_issue_page(
    client: &Client,
    config: &Config,
    token: &Token,
    url: &str,
    params: &[(&'static str, String)],
) -> Result<IssuePage> {
    let mut attempt = 0;
    loop {
        ISSUE_API.acquire().await;
        match http::get_authenticated_with_query(client, config, token, url, params).await {
            Err(e) if attempt < RATE_LIMIT_RETRIES => {
                let Some(limited) = e.downcast_ref::<RateLimited>() else {
                    return Err(e);
                };
                attempt += 1;
                // Every caller waits, so parallel pages do not keep hitting the limit.
                let wait = limited
                    .retry_after
                    .unwrap_or(std::time::Duration::from_secs(10 * attempt as u64))
                    .min(std::time::Duration::from_secs(60));
                ISSUE_API.back_off(wait);
            }
            result => return result,
        }
    }
}

/// Issues matching `query`, newest first, up to `query.limit` (`usize::MAX` for all).
pub async fn search_issues(
    client: &Client,
    config: &Config,
    token: &Token,
    query: &IssueQuery,
) -> Result<Vec<AssuranceIssue>> {
    search_issues_with(client, config, token, query, |_, _| true).await
}

/// Like [`search_issues`], reporting each page as it arrives. The API returns at most 25
/// issues per request, so this follows every page; once the first page reports the total,
/// the remaining pages are fetched a few at a time in parallel, in order.
///
/// `on_page` receives the issues new in that page and the total, if known. Returning
/// `false` stops paging (for example when the view that asked has closed).
pub async fn search_issues_with(
    client: &Client,
    config: &Config,
    token: &Token,
    query: &IssueQuery,
    mut on_page: impl FnMut(&[AssuranceIssue], Option<usize>) -> bool,
) -> Result<Vec<AssuranceIssue>> {
    let url = format!("{}/dna/data/api/v1/assuranceIssues", config.dnac_url);
    let first_limit = query.limit.min(PAGE_LIMIT);
    if first_limit == 0 {
        return Ok(Vec::new());
    }
    let mut issues: Vec<AssuranceIssue> = Vec::new();
    // Issues can move between pages while they are read; keep the first copy.
    let mut seen = std::collections::HashSet::new();
    // Adds a page and reports it; returns how many issues were new.
    let mut add = |issues: &mut Vec<AssuranceIssue>,
                   page: Vec<AssuranceIssue>,
                   total: Option<usize>|
     -> Result<usize> {
        let before = issues.len();
        issues.extend(
            page.into_iter()
                .filter(|i| i.issue_id.as_ref().is_none_or(|id| seen.insert(id.clone()))),
        );
        issues.truncate(query.limit);
        if !on_page(&issues[before..], total) {
            bail!("Stopped loading issues");
        }
        Ok(issues.len() - before)
    };

    let first =
        fetch_issue_page(client, config, token, &url, &query.params(1, first_limit)).await?;
    let total = first.page.and_then(|p| p.count);
    let short = first.response.len() < first_limit;
    add(&mut issues, first.response, total)?;
    match total {
        Some(total) if !short => {
            let wanted = total.min(query.limit);
            let offsets: Vec<usize> = (first_limit..wanted).step_by(PAGE_LIMIT).collect();
            let mut pages = futures_util::stream::iter(offsets.into_iter().map(|start| {
                let params = query.params(start + 1, (wanted - start).min(PAGE_LIMIT));
                let url = &url;
                async move { fetch_issue_page(client, config, token, url, &params).await }
            }))
            .buffered(PARALLEL_PAGES);
            while let Some(page) = pages.next().await {
                add(&mut issues, page?.response, Some(total))?;
            }
        }
        // Without a total, keep reading until a short page, or a page with nothing new
        // (a server that ignores `offset` would otherwise repeat the same page forever).
        None if !short => {
            let mut offset = first_limit;
            while issues.len() < query.limit {
                let page_limit = (query.limit - issues.len()).min(PAGE_LIMIT);
                let page = fetch_issue_page(
                    client,
                    config,
                    token,
                    &url,
                    &query.params(offset + 1, page_limit),
                )
                .await?;
                let received = page.response.len();
                offset += received;
                if add(&mut issues, page.response, None)? == 0 || received < page_limit {
                    break;
                }
            }
        }
        _ => {}
    }
    Ok(issues)
}

pub async fn get_issue(
    client: &Client,
    config: &Config,
    token: &Token,
    id: &str,
) -> Result<AssuranceIssue> {
    let url = format!("{}/dna/data/api/v1/assuranceIssues/{}", config.dnac_url, id);
    let resp: DataResponse<AssuranceIssue> =
        http::get_authenticated(client, config, token, &url).await?;
    Ok(resp.response)
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LifecycleResult {
    #[serde(default, deserialize_with = "super::null_default")]
    pub successful_issue_ids: Vec<String>,
    #[serde(default, deserialize_with = "super::null_default")]
    pub failure_issue_ids: Vec<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct LifecycleRequest<'a> {
    issue_ids: &'a [String],
    #[serde(skip_serializing_if = "Option::is_none")]
    ignore_hours: Option<u32>,
}

pub async fn resolve_issues(
    client: &Client,
    config: &Config,
    token: &Token,
    ids: &[String],
) -> Result<LifecycleResult> {
    let url = format!(
        "{}/dna/intent/api/v1/assuranceIssues/resolve",
        config.dnac_url
    );
    let body = LifecycleRequest {
        issue_ids: ids,
        ignore_hours: None,
    };
    let resp: DataResponse<LifecycleResult> =
        http::post_authenticated(client, config, token, &url, &body).await?;
    Ok(resp.response)
}

pub async fn ignore_issues(
    client: &Client,
    config: &Config,
    token: &Token,
    ids: &[String],
    hours: u32,
) -> Result<LifecycleResult> {
    let url = format!(
        "{}/dna/intent/api/v1/assuranceIssues/ignore",
        config.dnac_url
    );
    let body = LifecycleRequest {
        issue_ids: ids,
        ignore_hours: Some(hours),
    };
    let resp: DataResponse<LifecycleResult> =
        http::post_authenticated(client, config, token, &url, &body).await?;
    Ok(resp.response)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::MockServer;

    #[tokio::test]
    async fn maps_filters_to_documented_values_and_pages_by_25() {
        let server = MockServer::start(|req| {
            let limit: usize = req.param("limit").unwrap().parse().unwrap();
            let offset: usize = req.param("offset").unwrap().parse().unwrap();
            let issues: Vec<_> = (offset..offset + limit)
                .map(|n| {
                    serde_json::json!({
                        "issueId": format!("i{n}"),
                        "suggestedActions": null,
                        "additionalAttributes": [{"key": "managementIpAddr", "value": "10.0.0.1"}]
                    })
                })
                .collect();
            (200, serde_json::json!({"response": issues}).to_string())
        })
        .await;
        let query = IssueQuery {
            statuses: vec![IssueStatus::Active],
            priorities: vec![IssuePriority::P1, IssuePriority::P2],
            severities: vec![IssueSeverity::High],
            entity_type: Some(IssueEntity::NetworkDevice),
            mac_address: Some("AA:BB:CC:DD:EE:FF".into()),
            limit: 30,
            ..Default::default()
        };
        let issues = search_issues(&server.client, &server.config, &server.token, &query)
            .await
            .unwrap();
        assert_eq!(issues.len(), 30);
        assert_eq!(
            issues[0].additional_attributes[0].key.as_deref(),
            Some("managementIpAddr")
        );
        let requests = server.requests();
        assert_eq!(requests.len(), 2);
        let first = &requests[0];
        assert_eq!(first.params("priority"), ["P1", "P2"]);
        assert_eq!(first.param("status"), Some("active"));
        assert_eq!(first.param("severity"), Some("high"));
        assert_eq!(first.param("entityType"), Some("network device"));
        assert_eq!(first.param("macAddress"), Some("AA:BB:CC:DD:EE:FF"));
        assert_eq!(
            (first.param("offset"), first.param("limit")),
            (Some("1"), Some("25"))
        );
        assert_eq!(
            (requests[1].param("offset"), requests[1].param("limit")),
            (Some("26"), Some("5"))
        );
    }

    #[tokio::test]
    async fn without_a_total_reads_until_a_short_or_repeated_page() {
        // 60 issues with no page count: three requests, the last one short.
        let server = MockServer::start(|req| {
            let offset: usize = req.param("offset").unwrap().parse().unwrap();
            let limit: usize = req.param("limit").unwrap().parse().unwrap();
            let issues: Vec<_> = (offset..(offset + limit).min(61))
                .map(|n| serde_json::json!({"issueId": format!("i{n}")}))
                .collect();
            (200, serde_json::json!({"response": issues}).to_string())
        })
        .await;
        let query = IssueQuery {
            limit: usize::MAX,
            ..Default::default()
        };
        let issues = search_issues(&server.client, &server.config, &server.token, &query)
            .await
            .unwrap();
        assert_eq!(issues.len(), 60);
        assert_eq!(server.requests().len(), 3);

        // A server that ignores offset returns the same full page every time.
        let server = MockServer::start(|_| {
            let issues: Vec<_> = (0..25)
                .map(|n| serde_json::json!({"issueId": format!("i{n}")}))
                .collect();
            (200, serde_json::json!({"response": issues}).to_string())
        })
        .await;
        let issues = search_issues(&server.client, &server.config, &server.token, &query)
            .await
            .unwrap();
        assert_eq!(issues.len(), 25);
        assert_eq!(server.requests().len(), 2);
    }

    #[tokio::test]
    async fn waits_and_retries_rate_limited_pages_and_reports_each_page() {
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = calls.clone();
        let server = MockServer::start(move |req| {
            // The second request is throttled once.
            if counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 1 {
                return (429, r#"{"message":"Too many requests"}"#.into());
            }
            let offset: usize = req.param("offset").unwrap().parse().unwrap();
            let issues: Vec<_> = (offset..(offset + 25).min(31))
                .map(|n| serde_json::json!({"issueId": format!("i{n}")}))
                .collect();
            let body = serde_json::json!({"response": issues, "page": {"count": 30}});
            (200, body.to_string())
        })
        .await;
        let query = IssueQuery {
            limit: usize::MAX,
            ..Default::default()
        };
        let mut pages = Vec::new();
        let issues = search_issues_with(
            &server.client,
            &server.config,
            &server.token,
            &query,
            |page, total| {
                pages.push((page.len(), total));
                true
            },
        )
        .await
        .unwrap();
        assert_eq!(issues.len(), 30);
        assert_eq!(pages, [(25, Some(30)), (5, Some(30))]);
        assert_eq!(server.requests().len(), 3);

        // Returning false stops paging after the current page.
        let server = MockServer::start(|_| {
            let issues: Vec<_> = (0..25)
                .map(|n| serde_json::json!({"issueId": format!("i{n}")}))
                .collect();
            let body = serde_json::json!({"response": issues, "page": {"count": 500}});
            (200, body.to_string())
        })
        .await;
        let stopped = search_issues_with(
            &server.client,
            &server.config,
            &server.token,
            &query,
            |_, _| false,
        )
        .await;
        assert!(stopped.is_err());
        assert_eq!(server.requests().len(), 1);
    }

    #[tokio::test]
    async fn reads_every_page_the_reported_total_allows() {
        let server = MockServer::start(|req| {
            let offset: usize = req.param("offset").unwrap().parse().unwrap();
            let limit: usize = req.param("limit").unwrap().parse().unwrap();
            // Issue 25 shows up again on the second page, as if a new issue arrived.
            let start = if offset == 26 { offset - 1 } else { offset };
            let issues: Vec<_> = (start..(start + limit).min(61))
                .map(|n| serde_json::json!({"issueId": format!("i{n}")}))
                .collect();
            let body = serde_json::json!({"response": issues, "page": {"count": 60}});
            (200, body.to_string())
        })
        .await;
        let query = IssueQuery {
            limit: usize::MAX,
            ..Default::default()
        };
        let issues = search_issues(&server.client, &server.config, &server.token, &query)
            .await
            .unwrap();
        let ids: Vec<_> = issues.iter().map(|i| i.issue_id.clone().unwrap()).collect();
        assert_eq!(ids.len(), 59);
        assert_eq!(
            ids.iter().collect::<std::collections::HashSet<_>>().len(),
            59
        );
        assert_eq!((ids[0].as_str(), ids[58].as_str()), ("i1", "i60"));
        let mut pages: Vec<_> = server
            .requests()
            .iter()
            .map(|r| {
                (
                    r.param("offset").unwrap().to_string(),
                    r.param("limit").unwrap().to_string(),
                )
            })
            .collect();
        pages.sort();
        assert_eq!(
            pages,
            [("1", "25"), ("26", "25"), ("51", "10")].map(|(o, l)| (o.to_string(), l.to_string()))
        );
    }

    #[tokio::test]
    async fn sends_lifecycle_requests_to_the_intent_api() {
        let server = MockServer::start(|_| {
            (
                200,
                r#"{"response":{"successfulIssueIds":["a"],"failureIssueIds":["b"]}}"#.into(),
            )
        })
        .await;
        let ids = vec!["a".to_string(), "b".to_string()];
        let resolved = resolve_issues(&server.client, &server.config, &server.token, &ids)
            .await
            .unwrap();
        ignore_issues(&server.client, &server.config, &server.token, &ids, 8)
            .await
            .unwrap();
        assert_eq!(resolved.failure_issue_ids, ["b"]);
        let requests = server.requests();
        assert_eq!(requests[0].method, "POST");
        assert_eq!(
            requests[0].path,
            "/dna/intent/api/v1/assuranceIssues/resolve"
        );
        assert_eq!(
            requests[0].body,
            serde_json::json!({"issueIds": ["a", "b"]})
        );
        assert_eq!(
            requests[1].path,
            "/dna/intent/api/v1/assuranceIssues/ignore"
        );
        assert_eq!(
            requests[1].body,
            serde_json::json!({"issueIds": ["a", "b"], "ignoreHours": 8})
        );
    }
}
