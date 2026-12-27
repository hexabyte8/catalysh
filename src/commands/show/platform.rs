// src/commands/show/platform.rs
use clap::Subcommand;

#[derive(Debug, Subcommand)]
pub enum PlatformCommands {
    /// Show platform release information
    Release,
    /// List installed packages
    Packages,
    /// Show Catalyst Center system health events
    Health {
        /// Only the latest high-severity event
        #[arg(long)]
        summary: bool,
        /// Filter by event domain
        #[arg(long)]
        domain: Option<String>,
        /// Filter by event subdomain
        #[arg(long)]
        subdomain: Option<String>,
        /// Maximum events to return
        #[arg(long, default_value_t = 25, value_parser = clap::value_parser!(u32).range(1..=50))]
        limit: u32,
    },
}
