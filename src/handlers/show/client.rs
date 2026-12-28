// src/handlers/show/client.rs

use crate::api::assurance::{
    TimeWindow,
    clients::{find_user_devices, is_username, resolve_client_mac},
    trends,
};
use crate::api::clients::{
    clientcount::{CountQuery, get_client_count, get_count_breakdown},
    clientlist, clientproximity, getclientdetail, getclientenrichment,
};
use crate::commands::show::client::ClientCommands;
use crate::helpers::{assurance_print, command_utils, http, output, resolver, utils};
use anyhow::Context;
use log::error;
use prettytable::{Table, row};

pub fn handle_client_command(subcommand: ClientCommands) {
    command_utils::execute_with_context(|ctx| async move {
        match subcommand {
            ClientCommands::Detail { selector } => {
                let mac_address = if is_username(&selector)
                    && resolver::resolve_device(&ctx.config, &ctx.token, &selector)
                        .await
                        .is_err()
                {
                    let http_client = http::build_client(&ctx.config)?;
                    resolve_client_mac(&http_client, &ctx.config, &ctx.token, &selector).await?
                } else {
                    match resolver::resolve_device(&ctx.config, &ctx.token, &selector).await {
                        Ok(device) => device.mac_address.unwrap_or(selector.clone()),
                        Err(_) => selector.clone(),
                    }
                };

                match getclientdetail::get_client_detail(
                    &ctx.config,
                    &ctx.token,
                    &mac_address,
                    None,
                )
                .await
                {
                    Ok(client_detail_response) => {
                        utils::print_client_detail(client_detail_response);
                    }
                    Err(e) => {
                        error!("Failed to retrieve client details: {}", e);
                    }
                }
            }
            ClientCommands::Enrichment {
                entity_type,
                entity_value,
                issue_category,
            } => {
                match getclientenrichment::get_client_enrichment(
                    &ctx.config,
                    &ctx.token,
                    &entity_type,
                    &entity_value,
                    issue_category.as_deref(),
                )
                .await
                {
                    Ok(enrichment_response) => {
                        utils::print_client_enrichment(enrichment_response);
                    }
                    Err(e) => {
                        error!("Failed to retrieve client enrichment details: {}", e);
                    }
                }
            }
            ClientCommands::List {
                mac,
                ipv4,
                ssid,
                client_type,
                site_id,
                limit,
                offset,
            } => {
                match clientlist::get_client_list(
                    &ctx.config,
                    &ctx.token,
                    mac.as_deref(),
                    ipv4.as_deref(),
                    None,
                    ssid.as_deref(),
                    client_type,
                    site_id.as_deref(),
                    limit,
                    offset,
                )
                .await
                {
                    Ok(clients) => {
                        utils::print_client_list(clients);
                    }
                    Err(e) => {
                        error!("Failed to retrieve client list: {}", e);
                    }
                }
            }
            ClientCommands::Count {
                scope,
                client_type,
                by_type,
            } => {
                let client = http::build_client(&ctx.config)?;
                let query = CountQuery::recent(
                    scope.minutes,
                    scope.site_id.as_deref(),
                    scope.ssid.as_deref(),
                );
                if by_type {
                    let counts =
                        get_count_breakdown(&client, &ctx.config, &ctx.token, &query).await?;
                    if output::is_json() {
                        output::print_json(&counts);
                    } else {
                        print_counts(&[
                            ("Total", counts.total),
                            ("Wired", counts.wired),
                            ("Wireless", counts.wireless),
                        ]);
                    }
                } else {
                    let count =
                        get_client_count(&client, &ctx.config, &ctx.token, &query, client_type)
                            .await?;
                    if output::is_json() {
                        output::print_json(&count);
                    } else {
                        print_counts(&[(
                            client_type.map_or("Total", |t| t.api_value()),
                            count.count,
                        )]);
                    }
                }
            }
            ClientCommands::User {
                username,
                exact,
                hours,
                limit,
            } => {
                let http_client = http::build_client(&ctx.config)?;
                let devices = find_user_devices(
                    &http_client,
                    &ctx.config,
                    &ctx.token,
                    &username,
                    exact,
                    TimeWindow::last_hours(hours),
                    limit,
                )
                .await
                .context("Failed to search clients by username")?;
                if output::is_json() {
                    output::print_json(&devices.clients);
                } else {
                    assurance_print::print_user_devices(&username, hours, &devices);
                }
            }
            ClientCommands::Trend { client, hours } => {
                let http_client = http::build_client(&ctx.config)?;
                let mac =
                    resolve_client_mac(&http_client, &ctx.config, &ctx.token, &client).await?;
                let points = trends::client_trend(
                    &http_client,
                    &ctx.config,
                    &ctx.token,
                    &mac,
                    TimeWindow::last_hours(hours),
                )
                .await
                .context("Failed to retrieve client trend")?;
                if output::is_json() {
                    output::print_json(&points);
                } else {
                    assurance_print::print_client_trend(&points);
                }
            }
            ClientCommands::Proximity { username, days } => {
                match clientproximity::get_client_proximity(
                    &ctx.config,
                    &ctx.token,
                    &username,
                    Some(days),
                    None,
                )
                .await
                {
                    Ok(resp) => {
                        if crate::helpers::output::is_json() {
                            crate::helpers::output::print_json(&resp);
                        } else {
                            println!(
                                "Execution ID: {}",
                                resp.execution_id.as_deref().unwrap_or("N/A")
                            );
                            println!(
                                "Status URL:   {}",
                                resp.execution_status_url.as_deref().unwrap_or("N/A")
                            );
                            if let Some(msg) = &resp.message {
                                println!("Message:      {}", msg);
                            }
                        }
                    }
                    Err(e) => {
                        error!("Failed to retrieve client proximity: {}", e);
                    }
                }
            }
        }
        Ok(())
    });
}

fn print_counts(counts: &[(&str, u64)]) {
    let mut table = Table::new();
    table.add_row(row!["Client Type", "Count"]);
    for (label, count) in counts {
        table.add_row(row![label, count]);
    }
    table.printstd();
}
