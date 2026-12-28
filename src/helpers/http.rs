// src/helpers/http.rs
// Shared HTTP client utilities to avoid per-module client construction

use crate::api::authentication::auth::{self, Token};
use crate::app::config::Config;
use anyhow::{Result, anyhow};
use reqwest::{Certificate, Client, RequestBuilder, StatusCode};

/// Catalyst Center answered 429 Too Many Requests. Callers that page through an API
/// can downcast to this to wait and retry instead of failing.
#[derive(Debug)]
pub struct RateLimited {
    /// The controller's `Retry-After`, when it sent one.
    pub retry_after: Option<std::time::Duration>,
}

impl std::fmt::Display for RateLimited {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Catalyst Center API rate limit reached")
    }
}

impl std::error::Error for RateLimited {}

/// Build a `reqwest::Client` respecting the SSL verification setting and any
/// custom CA certificates installed via `app config install-cert`.
pub fn build_client(config: &Config) -> Result<Client> {
    let mut builder = Client::builder().danger_accept_invalid_certs(!config.verify_ssl);

    // Load custom CA certs from ~/.config/catalysh/certs/
    if config.verify_ssl {
        let certs_dir = crate::app::config::get_certs_dir();
        if certs_dir.exists() {
            for entry in std::fs::read_dir(&certs_dir)
                .map_err(|e| anyhow!("Failed to read certs dir: {}", e))?
            {
                let entry = entry?;
                let path = entry.path();
                if path.is_file() {
                    let pem = std::fs::read(&path)
                        .map_err(|e| anyhow!("Failed to read cert '{}': {}", path.display(), e))?;
                    match Certificate::from_pem(&pem) {
                        Ok(cert) => {
                            builder = builder.add_root_certificate(cert);
                        }
                        Err(_) => {
                            // Try DER format as fallback
                            if let Ok(cert) = Certificate::from_der(&pem) {
                                builder = builder.add_root_certificate(cert);
                            } else {
                                log::warn!(
                                    "Skipping unreadable certificate file: {}",
                                    path.display()
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    builder
        .build()
        .map_err(|e| anyhow!("Failed to build HTTP client: {}", e))
}

/// Send an authenticated GET request, reauthenticating once on 401.
pub async fn get_authenticated<T>(
    client: &Client,
    config: &Config,
    token: &Token,
    url: &str,
) -> Result<T>
where
    T: serde::de::DeserializeOwned,
{
    send_authenticated(config, token, url, |token| {
        client.get(url).header("X-Auth-Token", token)
    })
    .await
}

/// Send an authenticated GET request with query parameters, reauthenticating once on 401.
pub async fn get_authenticated_with_query<T, Q>(
    client: &Client,
    config: &Config,
    token: &Token,
    url: &str,
    query: &Q,
) -> Result<T>
where
    T: serde::de::DeserializeOwned,
    Q: serde::Serialize + ?Sized,
{
    send_authenticated(config, token, url, |token| {
        client.get(url).header("X-Auth-Token", token).query(query)
    })
    .await
}

/// Send an authenticated JSON POST request, reauthenticating once on 401.
pub async fn post_authenticated<T, B>(
    client: &Client,
    config: &Config,
    token: &Token,
    url: &str,
    body: &B,
) -> Result<T>
where
    T: serde::de::DeserializeOwned,
    B: serde::Serialize + ?Sized,
{
    send_authenticated(config, token, url, |token| {
        client.post(url).header("X-Auth-Token", token).json(body)
    })
    .await
}

async fn send_authenticated<T>(
    config: &Config,
    token: &Token,
    url: &str,
    build: impl Fn(&str) -> RequestBuilder,
) -> Result<T>
where
    T: serde::de::DeserializeOwned,
{
    let mut resp = build(&token.value).send().await?;
    if resp.status() == StatusCode::UNAUTHORIZED {
        if auth::is_interactive() {
            eprintln!("Token expired. Reauthenticating...");
        }
        let token = auth::reauthenticate(config, &token.value).await?;
        resp = build(&token.value).send().await?;
    }

    let status = resp.status();
    let retry_after = resp
        .headers()
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map(std::time::Duration::from_secs);
    let body = resp.text().await?;
    if !status.is_success() {
        let detail = body.trim();
        let message = if detail.is_empty() {
            format!("Request to {} failed: {}", url, status)
        } else {
            let detail: String = detail.chars().take(500).collect();
            format!("Request to {} failed: {}: {}", url, status, detail)
        };
        return Err(if status == StatusCode::TOO_MANY_REQUESTS {
            anyhow::Error::new(RateLimited { retry_after }).context(message)
        } else {
            anyhow!(message)
        });
    }

    // Some Catalyst Center endpoints answer 204 or an empty body when there is no data.
    let body = if body.trim().is_empty() { "{}" } else { &body };
    serde_json::from_str(body).map_err(|e| anyhow!("Unexpected response from {}: {}", url, e))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::MockServer;

    #[tokio::test]
    async fn includes_the_controller_error_message_and_accepts_empty_bodies() {
        let server = MockServer::start(|req| match req.path.as_str() {
            "/bad" => (400, r#"{"error":"startTime must be within 7 days"}"#.into()),
            _ => (204, String::new()),
        })
        .await;
        let url = |p: &str| format!("{}{p}", server.config.dnac_url);

        let err = get_authenticated::<serde_json::Value>(
            &server.client,
            &server.config,
            &server.token,
            &url("/bad"),
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(
            err.contains("400") && err.contains("startTime must be within 7 days"),
            "{err}"
        );

        let empty: serde_json::Value = post_authenticated(
            &server.client,
            &server.config,
            &server.token,
            &url("/empty"),
            &serde_json::json!({"a": 1}),
        )
        .await
        .unwrap();
        assert_eq!(empty, serde_json::json!({}));
        assert_eq!(server.requests()[1].body, serde_json::json!({"a": 1}));
    }
}
