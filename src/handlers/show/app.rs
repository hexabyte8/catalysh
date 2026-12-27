// src/handlers/show/app.rs

use crate::api::assurance::{
    TimeWindow,
    applications::{self, AppQuery},
    format_bytes, format_number, truncate,
};
use crate::commands::show::app::AppCommands;
use crate::helpers::{command_utils, http, output};
use anyhow::Context;
use prettytable::{Table, row};

pub fn handle_app_command(subcommand: AppCommands) {
    command_utils::execute_with_context(|ctx| async move {
        let AppCommands::List {
            site_id,
            ssid,
            name,
            hours,
            sort,
            limit,
        } = subcommand;
        let client = http::build_client(&ctx.config)?;
        let query = AppQuery {
            window: TimeWindow::last_hours(hours),
            site_id,
            ssid,
            application: name,
            sort,
            limit,
        };
        let apps = applications::list_applications(&client, &ctx.config, &ctx.token, &query)
            .await
            .context("Failed to retrieve applications")?;
        if output::is_json() {
            output::print_json(&apps);
            return Ok(());
        }
        if apps.is_empty() {
            println!("No application data. Application visibility (NBAR/AVC) may not be enabled.");
            return Ok(());
        }
        let mut table = Table::new();
        table.add_row(row![
            "Application",
            "Health",
            "Usage",
            "Throughput",
            "Loss %",
            "Net latency ms",
            "Jitter",
            "Class",
            "SSID"
        ]);
        for app in apps {
            table.add_row(row![
                truncate(app.application_name.as_deref().unwrap_or("N/A"), 30),
                format_number(app.health_score, 0),
                format_bytes(app.usage),
                format_number(app.throughput, 2),
                format_number(app.packet_loss_percent, 2),
                format_number(app.network_latency, 1),
                format_number(app.jitter, 1),
                app.traffic_class.as_deref().unwrap_or("N/A"),
                app.ssid.as_deref().unwrap_or("N/A"),
            ]);
        }
        table.printstd();
        Ok(())
    });
}
