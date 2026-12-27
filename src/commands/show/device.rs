// src/commands/show/device.rs

use crate::api::assurance::hours_arg;
use clap::{Subcommand, ValueEnum};

#[derive(Debug, Subcommand)]
pub enum DeviceCommands {
    /// List devices
    List {
        #[command(subcommand)]
        filter: DeviceListFilter,
    },
    /// Show device details
    Detail {
        #[command(subcommand)]
        filter: DeviceDetailFilter,
    },
    /// Show device enrichment detail
    Enrichment {
        #[command(subcommand)]
        filter: DeviceEnrichmentFilter,
    },
    /// Show CDP/LLDP neighbors for any device
    Neighbors {
        /// Hostname, management IP address, or MAC address
        selector: String,
    },
    /// Show total device count
    Count,
    /// Show device health scores
    Health {
        /// Optional device role filter (e.g. ACCESS, CORE, DISTRIBUTION, BORDER ROUTER)
        #[arg(long)]
        device_role: Option<String>,
    },
    /// Show live CPU, memory, temperature and health metrics for a device
    Stats {
        /// Hostname, management IP address, MAC address, or serial
        selector: String,
    },
    /// Show per-interface utilization, errors and discards
    InterfaceStats {
        /// Hostname, management IP address, MAC address, or serial
        selector: String,
        /// Only interfaces with errors or discards
        #[arg(long)]
        problems: bool,
        /// Sort order
        #[arg(long, value_enum, default_value_t = InterfaceSort::Problems)]
        sort: InterfaceSort,
    },
    /// Show health, CPU and memory over time for a device
    Trend {
        /// Hostname, management IP address, MAC address, or serial
        selector: String,
        /// Hours of history (1-168)
        #[arg(long, default_value_t = 24, value_parser = hours_arg)]
        hours: u32,
    },
    /// Show device compliance status
    Compliance {
        /// Optional compliance type filter
        #[arg(long)]
        compliance_type: Option<String>,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum InterfaceSort {
    /// Most errors and discards first
    Problems,
    /// Busiest first
    Utilization,
    /// Interface name
    Name,
}

#[derive(Debug, Subcommand)]
pub enum DeviceListFilter {
    /// List all devices
    All,
    /// List devices filtered by hostname
    Hostname {
        /// Optional partial hostname to filter by
        partial_hostname: Option<String>,
    },
    /// List devices filtered by IP address
    Ip {
        /// Optional partial IP address to filter by
        partial_ip: Option<String>,
    },
    /// List devices filtered by WLC IP address
    Wlc {
        /// Optional partial WLC ip to filter by
        partial_wlc: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum DeviceDetailFilter {
    /// Show device detail by any identifier (hostname, IP, or MAC)
    By {
        /// Hostname, management IP address, or MAC address
        selector: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum DeviceEnrichmentFilter {
    /// Enrichment by any identifier (hostname, IP, or MAC) — entity type is auto-detected
    By {
        /// Hostname, management IP address, or MAC address
        selector: String,
    },
}
