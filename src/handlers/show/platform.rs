// src/handlers/show/platform.rs
use crate::api::platform;
use crate::commands::show::platform::PlatformCommands;
use crate::helpers::command_utils;
use log::error;
use prettytable::{Table, row};

pub fn handle_platform_command(subcommand: PlatformCommands) {
    command_utils::execute_with_context(|ctx| async move {
        match subcommand {
            PlatformCommands::Release => {
                match platform::get_release(&ctx.config, &ctx.token).await {
                    Ok(resp) => {
                        if let Some(rel) = resp.response {
                            if crate::helpers::output::is_json() {
                                crate::helpers::output::print_json(&rel);
                            } else {
                                let mut table = Table::new();
                                table.add_row(row!["Field", "Value"]);
                                table.add_row(row!["Name", rel.name.as_deref().unwrap_or("N/A")]);
                                table.add_row(row![
                                    "Version",
                                    rel.version.as_deref().unwrap_or("N/A")
                                ]);
                                table.add_row(row![
                                    "Installed Version",
                                    rel.installed_version.as_deref().unwrap_or("N/A")
                                ]);
                                table.add_row(row![
                                    "System Version",
                                    rel.system_version.as_deref().unwrap_or("N/A")
                                ]);
                                table.printstd();
                            }
                        } else {
                            println!("No release info available.");
                        }
                    }
                    Err(e) => error!("Failed to retrieve platform release: {}", e),
                }
            }
            PlatformCommands::Packages => {
                match platform::get_packages(&ctx.config, &ctx.token).await {
                    Ok(resp) => {
                        if let Some(pkgs) = resp.response {
                            if crate::helpers::output::is_json() {
                                crate::helpers::output::print_json(&pkgs);
                            } else {
                                let mut table = Table::new();
                                table.add_row(row!["Package Name", "Version", "Install Mode"]);
                                for p in pkgs {
                                    table.add_row(row![
                                        p.name.as_deref().unwrap_or("N/A"),
                                        p.version.as_deref().unwrap_or("N/A"),
                                        p.install_mode.as_deref().unwrap_or("N/A"),
                                    ]);
                                }
                                table.printstd();
                            }
                        } else {
                            println!("No package data.");
                        }
                    }
                    Err(e) => error!("Failed to retrieve packages: {}", e),
                }
            }
            PlatformCommands::Health {
                summary,
                domain,
                subdomain,
                limit,
            } => {
                let resp = platform::get_system_health(
                    &ctx.config,
                    &ctx.token,
                    summary,
                    domain.as_deref(),
                    subdomain.as_deref(),
                    limit,
                )
                .await?;
                if crate::helpers::output::is_json() {
                    crate::helpers::output::print_json(&resp);
                } else if resp.health_events.is_empty() {
                    println!(
                        "No system health events reported by {}.",
                        resp.host_name.as_deref().unwrap_or("Catalyst Center")
                    );
                } else {
                    if let Some(host) = &resp.host_name {
                        println!("Cluster: {host}");
                    }
                    let mut table = Table::new();
                    table.add_row(row![
                        "Time",
                        "Severity",
                        "Host",
                        "Domain / subdomain",
                        "State",
                        "Status",
                        "Description"
                    ]);
                    for e in resp.health_events {
                        table.add_row(row![
                            match e.timestamp.as_deref() {
                                Some(t) => t
                                    .parse::<i64>()
                                    .map_or(t.to_string(), crate::api::assurance::format_ms),
                                None => "N/A".to_string(),
                            },
                            e.severity.as_deref().unwrap_or("N/A"),
                            e.hostname.as_deref().unwrap_or("N/A"),
                            format!(
                                "{} / {}",
                                e.domain.as_deref().unwrap_or("N/A"),
                                e.sub_domain.as_deref().unwrap_or("N/A")
                            ),
                            e.state.as_deref().unwrap_or("N/A"),
                            e.status.as_deref().unwrap_or("N/A"),
                            crate::api::assurance::truncate(
                                e.description.as_deref().unwrap_or(""),
                                80
                            ),
                        ]);
                    }
                    table.printstd();
                }
            }
        }
        Ok(())
    });
}
