// src/commands/show/app.rs

use crate::api::assurance::{applications::AppSort, hours_arg};
use clap::Subcommand;

#[derive(Debug, Subcommand)]
pub enum AppCommands {
    /// List application health, throughput, loss and latency
    List {
        /// Building site UUID (required by Catalyst Center; see `show site list`)
        #[arg(long)]
        site_id: String,
        /// Filter by SSID
        #[arg(long)]
        ssid: Option<String>,
        /// Filter by application name (supports * wildcards)
        #[arg(long)]
        name: Option<String>,
        /// Hours of history to summarise (1-168)
        #[arg(long, default_value_t = 24, value_parser = hours_arg)]
        hours: u32,
        /// Sort order; health lists the worst applications first
        #[arg(long, value_enum, default_value_t = AppSort::Health)]
        sort: AppSort,
        /// Maximum applications to return
        #[arg(long, default_value_t = 25, value_parser = clap::value_parser!(u32).range(1..=100))]
        limit: u32,
    },
}
