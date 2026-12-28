// src/api/assurance/clients.rs
// Look up a single client with its connection, health and onboarding details, and
// find the devices a network user is logged in on.

use super::{DataResponse, PagedResponse, TimeWindow, normalize_mac, null_default};
use crate::api::authentication::auth::Token;
use crate::api::clients::clientlist::ClientListItem;
use crate::app::config::Config;
use crate::helpers::http;
use anyhow::{Result, anyhow};
use reqwest::Client;
use serde::Deserialize;
use serde_json::json;

fn views(client_type: Option<&str>) -> Vec<(&'static str, &'static str)> {
    let mut views = match client_type {
        Some(t) if t.eq_ignore_ascii_case("wired") => vec![
            "Wired",
            "WiredHealth",
            "WiredTraffic",
            "WiredConnectedNetworkDevice",
            "WiredConnection",
        ],
        _ => vec![
            "Wireless",
            "WirelessHealth",
            "WirelessTraffic",
            "WirelessConnectedNetworkDevice",
            "WirelessConnection",
            "Latency",
        ],
    };
    views.push("Onboarding");
    views.into_iter().map(|v| ("view", v)).collect()
}

/// True when `selector` is neither a MAC nor an IPv4 address, so it is treated as a username.
pub fn is_username(selector: &str) -> bool {
    normalize_mac(selector).is_none() && selector.parse::<std::net::Ipv4Addr>().is_err()
}

/// Most devices returned for one username search (the query API's page limit).
pub const MAX_USER_DEVICES: u32 = 500;

pub struct UserDevices {
    /// Best match first: exact username, then connected, then most recently seen.
    pub clients: Vec<ClientListItem>,
    /// Total matches reported by Catalyst Center, which may exceed `clients.len()`.
    pub total: Option<u64>,
}

impl UserDevices {
    /// Distinct usernames among the matches (a partial search can match several people).
    pub fn usernames(&self) -> Vec<String> {
        let mut names: Vec<String> = Vec::new();
        for name in self.clients.iter().filter_map(|c| c.username.clone()) {
            if !names.iter().any(|n| n.eq_ignore_ascii_case(&name)) {
                names.push(name);
            }
        }
        names
    }
}

/// Whether a stored username is `wanted`, ignoring case and a `DOMAIN\` or `@domain` part.
pub fn username_matches(stored: &str, wanted: &str) -> bool {
    let (stored, wanted) = (stored.to_lowercase(), wanted.to_lowercase());
    stored == wanted
        || stored.rsplit('\\').next() == Some(wanted.as_str())
        || stored.split('@').next() == Some(wanted.as_str())
}

#[derive(Deserialize)]
struct QueryPage {
    count: Option<u64>,
}

#[derive(Deserialize)]
struct QueryResponse {
    #[serde(default, deserialize_with = "null_default")]
    response: Vec<ClientListItem>,
    page: Option<QueryPage>,
}

/// Devices whose network username matches, via POST /dna/data/api/v1/clients/query.
/// A partial match (the default) also finds forms like `CORP\jdoe` and `jdoe@corp.com`.
pub async fn find_user_devices(
    client: &Client,
    config: &Config,
    token: &Token,
    username: &str,
    exact: bool,
    window: TimeWindow,
    limit: u32,
) -> Result<UserDevices> {
    let url = format!("{}/dna/data/api/v1/clients/query", config.dnac_url);
    let filter = if exact {
        json!({"key": "username", "operator": "eq", "value": username})
    } else {
        json!({"key": "username", "operator": "like", "value": format!("*{username}*")})
    };
    let body = json!({
        "startTime": window.start_time,
        "endTime": window.end_time,
        "filters": [filter],
        "page": {
            "limit": limit.clamp(1, MAX_USER_DEVICES),
            "offset": 1,
            "sortBy": [{"name": "username", "order": "asc"}],
        },
    });
    let found: QueryResponse = http::post_authenticated(client, config, token, &url, &body).await?;
    let mut clients = found.response;
    let exact_match = |c: &ClientListItem| {
        c.username
            .as_deref()
            .is_some_and(|u| username_matches(u, username))
    };
    let connected = |c: &ClientListItem| {
        c.connection_status
            .as_deref()
            .is_some_and(|s| s.eq_ignore_ascii_case("connected"))
    };
    clients.sort_by(|a, b| {
        exact_match(b)
            .cmp(&exact_match(a))
            .then_with(|| connected(b).cmp(&connected(a)))
            .then_with(|| b.last_updated_time.cmp(&a.last_updated_time))
    });
    Ok(UserDevices {
        total: found.page.and_then(|p| p.count),
        clients,
    })
}

/// Pick the device to troubleshoot for a username: the best match, as long as the
/// search did not match several different people.
pub fn pick_user_device<'a>(
    username: &str,
    devices: &'a UserDevices,
) -> Result<&'a ClientListItem> {
    let names = devices.usernames();
    let best = devices.clients.first().ok_or_else(|| {
        anyhow!("No client found for username '{username}' in the requested time range")
    })?;
    let best_is_exact = best
        .username
        .as_deref()
        .is_some_and(|u| username_matches(u, username));
    if names.len() > 1 && !best_is_exact {
        let shown: Vec<_> = names.iter().take(10).map(String::as_str).collect();
        return Err(anyhow!(
            "'{username}' matches several users ({}{}); use the full username or `show client user {username}`",
            shown.join(", "),
            if names.len() > 10 { ", …" } else { "" }
        ));
    }
    Ok(best)
}

/// Accept a client MAC (any notation), IPv4 address or network username and return
/// the MAC. For a username with several devices, the best match is used.
pub async fn resolve_client_mac(
    client: &Client,
    config: &Config,
    token: &Token,
    selector: &str,
) -> Result<String> {
    if let Some(mac) = normalize_mac(selector) {
        return Ok(mac);
    }
    if is_username(selector) {
        let devices = find_user_devices(
            client,
            config,
            token,
            selector,
            false,
            TimeWindow::last_hours(24),
            MAX_USER_DEVICES,
        )
        .await?;
        let best = pick_user_device(selector, &devices)?;
        let mac = best
            .mac_address
            .as_deref()
            .and_then(normalize_mac)
            .ok_or_else(|| anyhow!("Client for '{selector}' has no MAC address"))?;
        let others = devices
            .clients
            .iter()
            .filter(|c| c.username == best.username)
            .count()
            .saturating_sub(1);
        if others > 0 && crate::api::authentication::auth::is_interactive() {
            eprintln!(
                "{} has {} other device(s); using {mac}. See `show client user {selector}`.",
                best.username.as_deref().unwrap_or(selector),
                others
            );
        }
        return Ok(mac);
    }
    let url = format!("{}/dna/data/api/v1/clients", config.dnac_url);
    let params = [("ipv4Address", selector), ("limit", "1")];
    let found: PagedResponse<ClientListItem> =
        http::get_authenticated_with_query(client, config, token, &url, &params).await?;
    found
        .response
        .into_iter()
        .find_map(|c| c.mac_address)
        .and_then(|mac| normalize_mac(&mac))
        .ok_or_else(|| anyhow!("No client found with IP address {selector}"))
}

/// Find a client by MAC address, IPv4 address or username and return its full detail
/// as seen during `window`. Without a window Catalyst Center only searches the last 24
/// hours, so a client seen earlier in the week would not be found.
pub async fn find_client(
    client: &Client,
    config: &Config,
    token: &Token,
    selector: &str,
    window: TimeWindow,
) -> Result<ClientListItem> {
    let mac = resolve_client_mac(client, config, token, selector).await?;
    match client_detail(client, config, token, &mac, window).await {
        Ok(found) => Ok(found),
        Err(e) => {
            // Not seen in a narrow window: show its latest record from the past week.
            let week = TimeWindow::last_hours(super::MAX_WINDOW_HOURS);
            if window.end_time.saturating_sub(window.start_time)
                >= week.end_time.saturating_sub(week.start_time)
            {
                return Err(e);
            }
            client_detail(client, config, token, &mac, week)
                .await
                .map_err(|_| e)
        }
    }
}

async fn client_detail(
    client: &Client,
    config: &Config,
    token: &Token,
    mac: &str,
    window: TimeWindow,
) -> Result<ClientListItem> {
    let url = format!("{}/dna/data/api/v1/clients/{}", config.dnac_url, mac);
    let (start, end) = (window.start_time.to_string(), window.end_time.to_string());
    let mut params = vec![("startTime", start.as_str()), ("endTime", end.as_str())];
    let basic: DataResponse<ClientListItem> =
        http::get_authenticated_with_query(client, config, token, &url, &params).await?;
    params.extend(views(basic.response.client_type.as_deref()));
    let detailed = http::get_authenticated_with_query::<DataResponse<ClientListItem>, _>(
        client, config, token, &url, &params,
    )
    .await;
    // Fall back to the basic record if this release rejects one of the views.
    Ok(detailed.map(|d| d.response).unwrap_or(basic.response))
}

#[cfg(test)]
mod username_tests {
    use super::*;
    use crate::test_support::MockServer;

    #[test]
    fn username_matches_domain_forms() {
        assert!(username_matches("JDoe", "jdoe"));
        assert!(username_matches("CORP\\jdoe", "jdoe"));
        assert!(username_matches("jdoe@corp.com", "JDOE"));
        assert!(!username_matches("jdoe2", "jdoe"));
        assert!(is_username("jdoe"));
        assert!(!is_username("aa:bb:cc:dd:ee:ff"));
        assert!(!is_username("10.1.2.3"));
    }

    #[tokio::test]
    async fn finds_clients_seen_earlier_in_the_window() {
        const WEEK_MS: u64 = 168 * 3_600_000;
        // Like Catalyst Center: a client last seen 3 days ago is only found when the
        // window reaches back that far.
        let server = MockServer::start(|req| {
            let start: u64 = req.param("startTime").unwrap_or("0").parse().unwrap();
            let end: u64 = req.param("endTime").unwrap_or("0").parse().unwrap();
            if end.saturating_sub(start) >= 72 * 3_600_000 {
                (
                    200,
                    r#"{"response":{"macAddress":"66:8E:ED:6F:D1:62","type":"Wireless"}}"#.into(),
                )
            } else {
                (
                    404,
                    r#"{"response":[{"errorCode":1005,"message":"Entity not found"}]}"#.into(),
                )
            }
        })
        .await;
        let mac = "66:8e:ed:6f:d1:62";
        let week = TimeWindow::last_hours(168);
        let found = find_client(&server.client, &server.config, &server.token, mac, week)
            .await
            .unwrap();
        assert_eq!(found.mac_address.as_deref(), Some("66:8E:ED:6F:D1:62"));
        let first = &server.requests()[0];
        assert_eq!(first.path, "/dna/data/api/v1/clients/66:8E:ED:6F:D1:62");
        let span = first.param("endTime").unwrap().parse::<u64>().unwrap()
            - first.param("startTime").unwrap().parse::<u64>().unwrap();
        assert_eq!(span, WEEK_MS);
        assert!(server.requests()[1].params("view").len() > 1);

        // A 3-hour window misses it, so the last week is used for the client record.
        let found = find_client(
            &server.client,
            &server.config,
            &server.token,
            mac,
            TimeWindow::last_hours(3),
        )
        .await
        .unwrap();
        assert_eq!(found.mac_address.as_deref(), Some("66:8E:ED:6F:D1:62"));
    }

    #[tokio::test]
    async fn find_user_devices_filters_and_orders() {
        let server = MockServer::start(|_| {
            (
                200,
                serde_json::json!({
                    "response": [
                        {"username": "jdoe2", "macAddress": "00:00:00:00:00:01",
                         "connectionStatus": "CONNECTED", "lastUpdatedTime": 30},
                        {"username": "CORP\\jdoe", "macAddress": "00:00:00:00:00:02",
                         "connectionStatus": "DISCONNECTED", "lastUpdatedTime": 20},
                        {"username": "CORP\\jdoe", "macAddress": "00:00:00:00:00:03",
                         "connectionStatus": "CONNECTED", "lastUpdatedTime": 10}
                    ],
                    "page": {"count": 7}
                })
                .to_string(),
            )
        })
        .await;
        let window = TimeWindow::last_hours(24);
        let found = find_user_devices(
            &server.client,
            &server.config,
            &server.token,
            "jdoe",
            false,
            window,
            9999,
        )
        .await
        .unwrap();
        let macs: Vec<_> = found
            .clients
            .iter()
            .map(|c| c.mac_address.as_deref().unwrap())
            .collect();
        assert_eq!(
            macs,
            [
                "00:00:00:00:00:03",
                "00:00:00:00:00:02",
                "00:00:00:00:00:01"
            ]
        );
        assert_eq!(found.total, Some(7));

        let req = &server.requests()[0];
        assert_eq!(req.method, "POST");
        assert_eq!(req.path, "/dna/data/api/v1/clients/query");
        assert_eq!(req.body["filters"][0]["operator"], "like");
        assert_eq!(req.body["filters"][0]["value"], "*jdoe*");
        assert_eq!(req.body["page"]["limit"], MAX_USER_DEVICES);

        // Best device is an exact match, so a partial hit on another user is fine.
        let best = pick_user_device("jdoe", &found).unwrap();
        assert_eq!(best.mac_address.as_deref(), Some("00:00:00:00:00:03"));

        // A partial name matching only other people is ambiguous.
        let ambiguous = UserDevices {
            clients: serde_json::from_value(serde_json::json!([
                {"username": "jdoe2"}, {"username": "jdoe3"}
            ]))
            .unwrap(),
            total: None,
        };
        assert!(pick_user_device("jdoe", &ambiguous).is_err());
    }
}
