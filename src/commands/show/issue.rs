// src/commands/show/issue.rs

use crate::api::assurance::{
    hours_arg,
    issues::{IssueEntity, IssuePriority, IssueSeverity, IssueStatus},
};
use clap::{Args, Subcommand, ValueEnum};

#[derive(Debug, Subcommand)]
pub enum IssueCommands {
    /// List issues based on search criteria
    List {
        /// Search option (e.g., device, deviceId, macAddress, priority, etc.)
        #[arg(value_enum)]
        search_option: Option<SearchOption>,
        /// Search input corresponding to the search option
        search_input: Option<String>,
    },
    /// Search Assurance issues with filters
    Search(IssueSearchArgs),
    /// Show an issue with its impact and suggested actions
    Detail {
        /// Issue ID from `show issue search`
        id: String,
    },
}

#[derive(Debug, Args)]
pub struct IssueSearchArgs {
    /// Filter by status (comma-separated)
    #[arg(long, value_enum, value_delimiter = ',')]
    pub status: Vec<IssueStatus>,
    /// Filter by priority (comma-separated)
    #[arg(long, value_enum, value_delimiter = ',')]
    pub priority: Vec<IssuePriority>,
    /// Filter by severity (comma-separated)
    #[arg(long, value_enum, value_delimiter = ',')]
    pub severity: Vec<IssueSeverity>,
    /// Filter by what the issue affects
    #[arg(long, value_enum)]
    pub entity: Option<IssueEntity>,
    /// Issues for a client MAC, IPv4 address or network username
    #[arg(long, conflicts_with = "device")]
    pub client: Option<String>,
    /// Issues for a network device (hostname, IP, MAC, or serial)
    #[arg(long)]
    pub device: Option<String>,
    /// Filter by site UUID
    #[arg(long)]
    pub site_id: Option<String>,
    /// Hours of history to search (1-168)
    #[arg(long, default_value_t = 24, value_parser = hours_arg)]
    pub hours: u32,
    /// Maximum issues to return
    #[arg(long, default_value_t = 50, value_parser = clap::value_parser!(u32).range(1..=500))]
    pub limit: u32,
}

#[derive(Debug, Clone, ValueEnum)]
#[allow(dead_code)]
pub enum SearchOption {
    /// Start time to search from when looking for issues
    StartTime,
    /// End time used in conjunction with StartTime
    EndTime,
    /// SiteID gotten from a show site detail command
    SiteId,
    /// Resolve hostname, IP, MAC, or serial to a device ID
    Device,
    /// DeviceID gotten from a show device detail command
    DeviceId,
    /// MAC Address of a device or client
    MacAddress,
    /// One of these options - P1, P2, P3, P4
    Priority,
    /// Only pull issues are/aren't AI Driven - must be "Yes" or "No"
    AiDriven,
    /// Only pull issues with a specific status
    IssueStatus,
}
