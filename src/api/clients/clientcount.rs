use super::ClientType;
use crate::api::authentication::auth::Token;
use crate::app::config::Config;
use crate::helpers::utils::current_timestamp;
use anyhow::{Context, Result};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use std::time::Duration;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CountQuery<'a> {
    pub start_time: u64,
    pub end_time: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub site_id: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ssid: Option<&'a str>,
}

impl<'a> CountQuery<'a> {
    pub fn recent(minutes: u32, site_id: Option<&'a str>, ssid: Option<&'a str>) -> Self {
        let end_time = current_timestamp();
        Self {
            start_time: end_time.saturating_sub(u64::from(minutes) * 60_000),
            end_time,
            site_id,
            ssid,
        }
    }
}

#[derive(Deserialize)]
struct CountResponse {
    response: Count,
}

#[derive(Deserialize, Serialize)]
pub struct Count {
    pub count: u64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CountBreakdown {
    pub total: u64,
    pub wired: u64,
    pub wireless: u64,
    pub start_time: u64,
    pub end_time: u64,
}

pub async fn get_client_count(
    client: &Client,
    config: &Config,
    token: &Token,
    query: &CountQuery<'_>,
    client_type: Option<ClientType>,
) -> Result<Count> {
    let url = format!(
        "{}/dna/data/api/v1/clients/count",
        config.dnac_url.trim_end_matches('/')
    );
    let mut request = client
        .get(url)
        .header("X-Auth-Token", &token.value)
        .timeout(Duration::from_secs(15))
        .query(query);
    if let Some(client_type) = client_type {
        request = request.query(&[("type", client_type.api_value())]);
    }

    let response = request
        .send()
        .await?
        .error_for_status()?
        .json::<CountResponse>()
        .await
        .context("Invalid Catalyst Center client count response")?;
    Ok(response.response)
}

pub async fn get_count_breakdown(
    client: &Client,
    config: &Config,
    token: &Token,
    query: &CountQuery<'_>,
) -> Result<CountBreakdown> {
    let (total, wired, wireless) = tokio::try_join!(
        get_client_count(client, config, token, query, None),
        get_client_count(client, config, token, query, Some(ClientType::Wired)),
        get_client_count(client, config, token, query, Some(ClientType::Wireless)),
    )?;
    Ok(CountBreakdown {
        total: total.count,
        wired: wired.count,
        wireless: wireless.count,
        start_time: query.start_time,
        end_time: query.end_time,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use tokio::{
        io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
        net::TcpListener,
    };

    #[tokio::test]
    async fn breakdown_queries_each_count_for_the_same_window_and_filters() -> Result<()> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let config = Config {
            dnac_url: format!("http://{}/", listener.local_addr()?),
            username: String::new(),
            verify_ssl: true,
            credential_mode: Default::default(),
        };
        let token = Token {
            value: "mock-token".into(),
            obtained_at: 0,
            expires_at: 0,
        };
        let query = CountQuery {
            start_time: 1_700_000_000_000,
            end_time: 1_700_003_600_000,
            site_id: Some("site-1"),
            ssid: Some("Guest & Lab"),
        };

        let serve = async {
            let mut seen = Vec::new();
            for _ in 0..3 {
                let (socket, _) = listener.accept().await?;
                let mut connection = BufReader::new(socket);
                let mut request = String::new();
                loop {
                    let mut line = String::new();
                    if connection.read_line(&mut line).await? == 0 || line == "\r\n" {
                        break;
                    }
                    request.push_str(&line);
                }
                assert!(
                    request
                        .to_ascii_lowercase()
                        .contains("x-auth-token: mock-token")
                );
                let target = request.split_whitespace().nth(1).unwrap();
                let url = reqwest::Url::parse(&format!("http://localhost{target}"))?;
                assert_eq!(url.path(), "/dna/data/api/v1/clients/count");
                let params: BTreeMap<_, _> = url.query_pairs().collect();
                assert_eq!(params["startTime"], "1700000000000");
                assert_eq!(params["endTime"], "1700003600000");
                assert_eq!(params["siteId"], "site-1");
                assert_eq!(params["ssid"], "Guest & Lab");
                let client_type = params.get("type").map_or("", |value| value.as_ref());
                let count = match client_type {
                    "" => 10,
                    "Wired" => 0,
                    "Wireless" => 8,
                    other => panic!("unexpected client type: {other}"),
                };
                seen.push(client_type.to_string());
                let body = format!(r#"{{"response":{{"count":{count}}},"version":"1.0"}}"#);
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len(),
                );
                connection.get_mut().write_all(reply.as_bytes()).await?;
            }
            seen.sort();
            assert_eq!(seen, ["", "Wired", "Wireless"]);
            Ok(())
        };

        let client = Client::builder().no_proxy().build()?;
        let (counts, ()) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::try_join!(get_count_breakdown(&client, &config, &token, &query), serve)
        })
        .await??;
        assert_eq!((counts.total, counts.wired, counts.wireless), (10, 0, 8));
        Ok(())
    }
}
