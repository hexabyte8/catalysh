// src/commands/show/event.rs

use crate::api::assurance::{events::EventFamily, hours_arg};
use clap::{Args, Subcommand};

#[derive(Debug, Subcommand)]
pub enum EventCommands {
    /// List Assurance events, newest first
    List(EventListArgs),
    /// Show one event with its reason codes and onboarding steps
    Detail {
        /// Event ID from `show event list`
        id: String,
    },
}

#[derive(Debug, Args)]
pub struct EventListArgs {
    /// Client MAC, IPv4 address or network username
    #[arg(long, conflicts_with_all = ["device", "family"])]
    pub client: Option<String>,
    /// Network device or access point (hostname, IP, MAC, or serial)
    #[arg(long, conflicts_with = "family")]
    pub device: Option<String>,
    /// With an access point in --device, show events for clients on that AP
    #[arg(long, requires = "device")]
    pub ap_clients: bool,
    /// Event families to query when not targeting a client or device (comma-separated)
    #[arg(long, value_enum, value_delimiter = ',')]
    pub family: Vec<EventFamily>,
    /// Filter by site UUID
    #[arg(long)]
    pub site_id: Option<String>,
    /// Hours of history to search (1-168)
    #[arg(long, default_value_t = 24, value_parser = hours_arg)]
    pub hours: u32,
    /// Only events at this syslog severity or worse (0=emergency … 6=info); network devices and wired clients only
    #[arg(long, value_parser = clap::value_parser!(u8).range(0..=6))]
    pub severity: Option<u8>,
    /// Only show failures and errors among the fetched events
    #[arg(long)]
    pub failures: bool,
    /// Maximum events to fetch
    #[arg(long, default_value_t = 50, value_parser = clap::value_parser!(u32).range(1..=500))]
    pub limit: u32,
}
