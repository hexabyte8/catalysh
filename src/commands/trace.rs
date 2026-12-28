// src/commands/trace.rs

use crate::api::assurance::hours_arg;
use clap::{Args, Subcommand};

#[derive(Debug, Subcommand)]
pub enum TraceCommands {
    /// Collect everything Assurance knows about a client in one report
    Client(TraceClientArgs),
}

#[derive(Debug, Args)]
pub struct TraceClientArgs {
    /// Client MAC, IPv4 address or network username
    pub client: String,
    /// Hours of history to include (1-168)
    #[arg(long, default_value_t = 4, value_parser = hours_arg)]
    pub hours: u32,
    /// Maximum events to include
    #[arg(long, default_value_t = 20, value_parser = clap::value_parser!(u32).range(1..=200))]
    pub events: u32,
    /// Also run a path trace from the client to this destination IP
    #[arg(long)]
    pub dest: Option<String>,
    /// Destination port for the path trace
    #[arg(long, requires = "dest")]
    pub dest_port: Option<String>,
    /// Protocol for the path trace (tcp or udp)
    #[arg(long, requires = "dest")]
    pub protocol: Option<String>,
}
