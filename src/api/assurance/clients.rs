// src/api/assurance/clients.rs
// Look up a single client with its connection, health and onboarding details.

use super::{DataResponse, PagedResponse, normalize_mac};
use crate::api::authentication::auth::Token;
use crate::api::clients::clientlist::ClientListItem;
use crate::app::config::Config;
use crate::helpers::http;
use anyhow::{Result, anyhow, bail};
use reqwest::Client;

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

/// Accept a client MAC (any notation) or IPv4 address and return the MAC.
pub async fn resolve_client_mac(
    client: &Client,
    config: &Config,
    token: &Token,
    selector: &str,
) -> Result<String> {
    if let Some(mac) = normalize_mac(selector) {
        return Ok(mac);
    }
    if selector.parse::<std::net::Ipv4Addr>().is_err() {
        bail!("'{selector}' is not a client MAC or IPv4 address");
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

/// Find a client by MAC address or IPv4 address and return its full detail.
pub async fn find_client(
    client: &Client,
    config: &Config,
    token: &Token,
    selector: &str,
) -> Result<ClientListItem> {
    let mac = resolve_client_mac(client, config, token, selector).await?;
    let url = format!("{}/dna/data/api/v1/clients/{}", config.dnac_url, mac);
    let basic: DataResponse<ClientListItem> =
        http::get_authenticated(client, config, token, &url).await?;
    let detailed = http::get_authenticated_with_query::<DataResponse<ClientListItem>, _>(
        client,
        config,
        token,
        &url,
        &views(basic.response.client_type.as_deref()),
    )
    .await;
    // Fall back to the basic record if this release rejects one of the views.
    Ok(detailed.map(|d| d.response).unwrap_or(basic.response))
}
