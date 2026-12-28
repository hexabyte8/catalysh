use crate::api::assurance::hours_arg;
use crate::commands::show::client::ClientCountScope;
use clap::Subcommand;

#[derive(Debug, Subcommand)]
pub enum TuiCommands {
    /// Launch the interactive health dashboard
    Health,
    /// Watch one client's connection, events, issues and signal history
    Client {
        /// Client MAC, IPv4 address or network username
        client: String,
        /// Hours of history to show (1-168)
        #[arg(long, default_value_t = 4, value_parser = hours_arg)]
        hours: u32,
        /// Seconds between automatic refreshes (0 disables)
        #[arg(long, default_value_t = 60)]
        refresh: u64,
    },
    /// View total, wired and wireless Assurance client counts
    Connections {
        #[command(flatten)]
        scope: ClientCountScope,
    },
}
