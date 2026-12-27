// src/handlers/show/event.rs

use crate::api::assurance::{
    TimeWindow,
    clients::resolve_client_mac,
    events::{self, EventFamily, EventQuery},
    normalize_mac,
};
use crate::commands::show::event::{EventCommands, EventListArgs};
use crate::helpers::{assurance_print, command_utils, http, output, resolver};
use anyhow::{Context, Result, anyhow, bail};

pub fn handle_event_command(subcommand: EventCommands) {
    command_utils::execute_with_context(|ctx| async move {
        let client = http::build_client(&ctx.config)?;
        match subcommand {
            EventCommands::List(args) => {
                let query = build_query(&ctx, &client, &args).await?;
                let mut found = events::query_events(&client, &ctx.config, &ctx.token, &query)
                    .await
                    .context("Failed to retrieve events")?;
                if args.failures {
                    found.retain(|e| e.is_failure());
                }
                if output::is_json() {
                    output::print_json(&found);
                } else {
                    assurance_print::print_events(&found);
                }
            }
            EventCommands::Detail { id } => {
                let event = events::get_event(&client, &ctx.config, &ctx.token, &id)
                    .await
                    .context("Failed to retrieve event")?;
                if output::is_json() {
                    output::print_json(&event);
                } else {
                    assurance_print::print_event_detail(&event);
                }
            }
        }
        Ok(())
    });
}

async fn build_query(
    ctx: &command_utils::CommandContext,
    client: &reqwest::Client,
    args: &EventListArgs,
) -> Result<EventQuery> {
    let mut query = EventQuery {
        families: args.family.clone(),
        window: TimeWindow::last_hours(args.hours),
        client_mac: None,
        ap_mac: None,
        network_device_id: None,
        site_id: args.site_id.clone(),
        max_severity: args.severity,
        limit: args.limit as usize,
    };

    if let Some(selector) = &args.client {
        query.client_mac =
            Some(resolve_client_mac(client, &ctx.config, &ctx.token, selector).await?);
        query.families = EventFamily::CLIENTS.to_vec();
    } else if let Some(selector) = &args.device {
        let device = resolver::resolve_device(&ctx.config, &ctx.token, selector).await?;
        let family = device
            .family
            .as_deref()
            .and_then(EventFamily::from_inventory)
            .ok_or_else(|| {
                anyhow!(
                    "Device '{}' has family {:?}, which has no Assurance events",
                    selector,
                    device.family
                )
            })?;
        if family == EventFamily::Ap {
            query.ap_mac = device.mac_address.as_deref().and_then(normalize_mac);
            if query.ap_mac.is_none() {
                bail!("Access point '{selector}' has no radio MAC address in inventory");
            }
            query.families = if args.ap_clients {
                vec![EventFamily::WirelessClient]
            } else {
                vec![EventFamily::Ap]
            };
        } else {
            if args.ap_clients {
                bail!("--ap-clients requires an access point in --device");
            }
            query.network_device_id = device.id;
            query.families = vec![family];
        }
    } else if query.families.is_empty() {
        bail!("Specify --client, --device, or --family");
    }
    Ok(query)
}
