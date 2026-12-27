// src/handlers/trace.rs
// `trace client`: one report combining client detail, connected device health,
// issues, events, signal history and an optional path trace.

use crate::api::assurance::{
    TimeWindow,
    clienttrace::{ClientTrace, Section, collect_client_trace},
    format_bytes, format_number, format_opt_ms,
};
use crate::api::pathanalysis::{self, FlowAnalysisDetail};
use crate::commands::trace::{TraceClientArgs, TraceCommands};
use crate::helpers::{assurance_print, command_utils, http, output};
use anyhow::{Context, Result, anyhow};
use prettytable::{Table, row};
use serde::Serialize;
use std::time::Duration;

const PATH_TRACE_TIMEOUT: Duration = Duration::from_secs(90);

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct TraceReport {
    #[serde(flatten)]
    trace: ClientTrace,
    findings: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    path_trace: Option<Section<FlowAnalysisDetail>>,
}

pub fn handle_trace_command(subcommand: TraceCommands) {
    command_utils::execute_with_context(|ctx| async move {
        let TraceCommands::Client(args) = subcommand;
        let client = http::build_client(&ctx.config)?;
        let trace = collect_client_trace(
            &client,
            &ctx.config,
            &ctx.token,
            &args.client,
            TimeWindow::last_hours(args.hours),
            args.events as usize,
        )
        .await
        .context("Failed to look up client")?;

        let path_trace = match &args.dest {
            Some(dest) => Some(match trace.client.ipv4_address.as_deref() {
                Some(source) if !source.is_empty() => {
                    if !output::is_json() {
                        println!("Running path trace {source} -> {dest} …");
                    }
                    path_trace_result(run_path_trace(&ctx, source, dest, &args).await)
                }
                _ => path_trace_result(Err(anyhow!("Client has no IPv4 address to trace from"))),
            }),
            None => None,
        };

        let findings = trace.findings();
        let report = TraceReport {
            trace,
            findings,
            path_trace,
        };
        if output::is_json() {
            output::print_json(&report);
        } else {
            print_report(&report);
        }
        Ok(())
    });
}

fn path_trace_result(result: Result<FlowAnalysisDetail>) -> Section<FlowAnalysisDetail> {
    match result {
        Ok(data) => Section {
            data: Some(data),
            error: None,
        },
        Err(e) => Section {
            data: None,
            error: Some(format!("{e:#}")),
        },
    }
}

async fn run_path_trace(
    ctx: &command_utils::CommandContext,
    source: &str,
    dest: &str,
    args: &TraceClientArgs,
) -> Result<FlowAnalysisDetail> {
    let started = pathanalysis::start_path_trace(
        &ctx.config,
        &ctx.token,
        source,
        dest,
        None,
        args.dest_port.as_deref(),
        args.protocol.as_deref(),
    )
    .await?;
    let id = started
        .response
        .and_then(|r| r.flow_analysis_id)
        .ok_or_else(|| anyhow!("Catalyst Center did not return a flow analysis ID"))?;

    let deadline = tokio::time::Instant::now() + PATH_TRACE_TIMEOUT;
    loop {
        tokio::time::sleep(Duration::from_secs(3)).await;
        let detail = pathanalysis::get_flow_analysis(&ctx.config, &ctx.token, &id)
            .await?
            .response
            .ok_or_else(|| anyhow!("Flow analysis {id} not found"))?;
        let status = detail.status.as_deref().unwrap_or("").to_ascii_uppercase();
        if !matches!(
            status.as_str(),
            "INPROGRESS" | "IN_PROGRESS" | "PENDING" | ""
        ) {
            return Ok(detail);
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(anyhow!(
                "Path trace {id} still running; check later with `show path get {id}`"
            ));
        }
    }
}

fn heading(title: &str) {
    println!("\n== {title} ==");
}

fn print_section_error<T>(section: &Section<T>) -> bool {
    if let Some(error) = &section.error {
        println!("Unavailable: {error}");
        true
    } else {
        false
    }
}

fn print_report(report: &TraceReport) {
    let trace = &report.trace;
    let c = &trace.client;
    let conn = c.connection.as_ref();
    let dev = c.connected_network_device.as_ref();

    heading("Client");
    let mut fields = assurance_print::Fields::new();
    let s = |v: Option<&String>| v.cloned().unwrap_or_default();
    fields
        .add("Name", s(c.name.as_ref()))
        .add("MAC", s(c.mac_address.as_ref()))
        .add("IPv4", s(c.ipv4_address.as_ref()))
        .add("User", s(c.user_id.as_ref()))
        .add("Type", s(c.client_type.as_ref()))
        .add("Status", s(c.connection_status.as_ref()))
        .add(
            "OS / vendor",
            [
                c.os_type.as_deref(),
                c.os_version.as_deref(),
                c.vendor.as_deref(),
            ]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" "),
        )
        .add("Site", s(c.site_hierarchy.as_ref()))
        .add(
            "Health",
            c.health
                .as_ref()
                .and_then(|h| h.overall_score)
                .map(|v| format!("{v}/10"))
                .unwrap_or_default(),
        )
        .add(
            "Connected to",
            [
                dev.and_then(|d| d.connected_network_device_name.as_deref()),
                dev.and_then(|d| d.interface_name.as_deref()),
            ]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" "),
        )
        .add("SSID", s(conn.and_then(|c| c.ssid.as_ref())))
        .add(
            "Band / channel",
            [
                conn.and_then(|c| c.band.clone()),
                conn.and_then(|c| c.channel.clone()),
            ]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" / "),
        )
        .add(
            "RSSI / SNR",
            match conn.map(|c| (c.rssi, c.snr)) {
                Some((None, None)) | None => String::new(),
                Some((rssi, snr)) => format!(
                    "{} dBm / {} dB",
                    format_number(rssi, 0),
                    format_number(snr, 0)
                ),
            },
        )
        .add("VLAN", s(conn.and_then(|c| c.vlan_id.as_ref())))
        .add("WLC", s(conn.and_then(|c| c.wlc_name.as_ref())))
        .add("Auth", s(conn.and_then(|c| c.auth_type.as_ref())))
        .add(
            "Last updated",
            c.last_updated_time
                .map(|t| format_opt_ms(Some(t)))
                .unwrap_or_default(),
        );
    fields.print();

    heading("Findings");
    if report.findings.is_empty() {
        println!(
            "Nothing abnormal detected in the last {:.0} hour(s).",
            trace.window.hours()
        );
    } else {
        for finding in &report.findings {
            println!("  • {finding}");
        }
    }

    if trace.connected_device.data.is_some() || trace.connected_device.error.is_some() {
        heading("Connected device");
        if !print_section_error(&trace.connected_device)
            && let Some(device) = &trace.connected_device.data
        {
            assurance_print::print_device_metrics(device);
        }
    }
    if trace.connected_port.data.is_some() || trace.connected_port.error.is_some() {
        heading("Switch port");
        if !print_section_error(&trace.connected_port)
            && let Some(port) = &trace.connected_port.data
        {
            assurance_print::print_interface_stats(std::slice::from_ref(port));
        }
    }

    heading(&format!("Issues (last {:.0}h)", trace.window.hours()));
    if !print_section_error(&trace.issues)
        && let Some(issues) = &trace.issues.data
    {
        assurance_print::print_issues(issues);
        for issue in issues
            .iter()
            .filter(|i| i.status.as_deref() == Some("active"))
        {
            if !issue.suggested_actions.is_empty() {
                println!(
                    "\n{} — {}",
                    issue.priority.as_deref().unwrap_or(""),
                    issue.title()
                );
                assurance_print::print_suggested_actions(issue);
            }
        }
    }

    heading("Recent events");
    if !print_section_error(&trace.events)
        && let Some(events) = &trace.events.data
    {
        assurance_print::print_events(events);
    }

    heading("Signal and health history");
    if !print_section_error(&trace.trend)
        && let Some(summary) = &trace.trend_summary
    {
        if summary.samples == 0 {
            println!("No trend data for this window.");
        } else {
            let mut table = Table::new();
            table.add_row(row!["Metric", "Average", "Worst"]);
            table.add_row(row![
                "Health",
                format_number(summary.avg_health, 1),
                format_number(summary.min_health, 0)
            ]);
            if summary.avg_rssi.is_some() {
                table.add_row(row![
                    "RSSI dBm",
                    format_number(summary.avg_rssi, 0),
                    format_number(summary.min_rssi, 0)
                ]);
                table.add_row(row![
                    "SNR dB",
                    format_number(summary.avg_snr, 0),
                    format_number(summary.min_snr, 0)
                ]);
            }
            table.add_row(row!["Usage", format_bytes(summary.total_usage_bytes), ""]);
            table.printstd();
            println!(
                "{} samples. Use `show client trend` for the full series.",
                summary.samples
            );
        }
    }

    if let Some(path) = &report.path_trace {
        heading("Path trace");
        if !print_section_error(path)
            && let Some(detail) = &path.data
        {
            println!(
                "{} -> {}: {}",
                detail.source_i_p.as_deref().unwrap_or("?"),
                detail.dest_i_p.as_deref().unwrap_or("?"),
                detail.status.as_deref().unwrap_or("unknown")
            );
            if let Some(hops) = &detail.network_elements_info {
                let mut table = Table::new();
                table.add_row(row!["#", "Name", "IP", "Type", "Role"]);
                for (i, hop) in hops.iter().enumerate() {
                    table.add_row(row![
                        i + 1,
                        hop.name.as_deref().unwrap_or("N/A"),
                        hop.ip.as_deref().unwrap_or("N/A"),
                        hop.r#type.as_deref().unwrap_or("N/A"),
                        hop.role.as_deref().unwrap_or("N/A"),
                    ]);
                }
                table.printstd();
            }
        }
    }
}
