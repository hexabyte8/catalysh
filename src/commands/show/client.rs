// src/commands/show/client.rs

use crate::api::assurance::hours_arg;
use crate::api::clients::ClientType;
use clap::{Args, Subcommand};

#[derive(Clone, Debug, Args)]
pub struct ClientCountScope {
    /// Minutes of Assurance data to query
    #[arg(long, default_value_t = 60, value_parser = clap::value_parser!(u32).range(1..))]
    pub minutes: u32,
    /// Filter by site UUID
    #[arg(long)]
    pub site_id: Option<String>,
    /// Filter by SSID
    #[arg(long)]
    pub ssid: Option<String>,
}

#[derive(Debug, Subcommand)]
pub enum ClientCommands {
    /// Show client details by MAC address, IP address, or username
    Detail {
        /// MAC address, IP address, or username
        selector: String,
    },
    /// Show client enrichment by network user ID or MAC address
    Enrichment {
        /// The entity type (network_user_id or mac_address)
        #[arg(value_parser = ["network_user_id", "mac_address"])]
        entity_type: String,
        /// The value of the entity (user ID or MAC address)
        entity_value: String,
        /// Optional issue category
        #[arg(long)]
        issue_category: Option<String>,
    },
    /// List clients with optional filters
    List {
        /// Filter by MAC address
        #[arg(long)]
        mac: Option<String>,
        /// Filter by IPv4 address
        #[arg(long)]
        ipv4: Option<String>,
        /// Filter by SSID
        #[arg(long)]
        ssid: Option<String>,
        /// Filter by type (wired or wireless)
        #[arg(long, value_enum)]
        client_type: Option<ClientType>,
        /// Filter by site ID
        #[arg(long)]
        site_id: Option<String>,
        /// Max results
        #[arg(long, default_value_t = 100, value_parser = clap::value_parser!(u32).range(1..=500))]
        limit: u32,
        /// Starting record (one-based)
        #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u32).range(1..))]
        offset: u32,
    },
    /// Count clients seen by Assurance during a time window
    Count {
        #[command(flatten)]
        scope: ClientCountScope,
        /// Count only wired or wireless clients
        #[arg(long, value_enum)]
        client_type: Option<ClientType>,
        /// Show separate total, wired and wireless counts
        #[arg(long, conflicts_with = "client_type")]
        by_type: bool,
    },
    /// Client 360 by network username: every device the user is on, with health
    User {
        /// Network username; partial names match unless --exact (e.g. jdoe finds CORP\\jdoe)
        username: String,
        /// Match the username exactly instead of as a partial name
        #[arg(long)]
        exact: bool,
        /// Hours of history to search (1-168)
        #[arg(long, default_value_t = 24, value_parser = hours_arg)]
        hours: u32,
        /// Maximum devices to list
        #[arg(long, default_value_t = 100, value_parser = clap::value_parser!(u32).range(1..=500))]
        limit: u32,
    },
    /// Show RSSI, SNR, health and usage over time for one client
    Trend {
        /// Client MAC, IPv4 address or network username
        client: String,
        /// Hours of history (1-168)
        #[arg(long, default_value_t = 24, value_parser = hours_arg)]
        hours: u32,
    },
    /// Show which APs/locations a user has connected from recently
    Proximity {
        /// Username to look up
        username: String,
        /// Number of days to look back
        #[arg(long, default_value = "14")]
        days: u32,
    },
}
