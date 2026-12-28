use crate::api::assurance::{MAX_WINDOW_HOURS, hours_arg};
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
        #[arg(long, default_value_t = MAX_WINDOW_HOURS, value_parser = hours_arg)]
        hours: u32,
        /// Seconds between automatic refreshes (0 disables)
        #[arg(long, default_value_t = 60)]
        refresh: u64,
    },
    /// Browse active Assurance issues and trace them to affected devices
    Issues {
        /// Hours of issue history (1-168)
        #[arg(long, default_value_t = 24, value_parser = hours_arg)]
        hours: u32,
    },
    /// Open one device: health, active issues, Command Runner triage and AP configuration
    Device {
        /// Device hostname, IP address, MAC address, serial number or UUID
        device: String,
    },
    /// Browse every network device by site, find devices without a site, and assign them
    Devices {
        /// Start with only devices that are not assigned to a site
        #[arg(long)]
        unassigned: bool,
    },
    /// View total, wired and wireless Assurance client counts
    Connections {
        #[command(flatten)]
        scope: ClientCountScope,
    },
}
