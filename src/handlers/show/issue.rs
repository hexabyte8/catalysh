// src/handlers/show/issue.rs

use crate::api::assurance::{
    TimeWindow,
    clients::resolve_client_mac,
    issues::{self, IssueQuery},
};
use crate::api::issues::getissuelist;
use crate::commands::show::issue::{IssueCommands, IssueSearchArgs, SearchOption};
use crate::helpers::{assurance_print, command_utils, http, output, resolver, utils};
use anyhow::{Context, Result};
use log::error;
use std::collections::HashMap;

pub fn handle_issue_command(subcommand: IssueCommands) {
    command_utils::execute_with_context(|ctx| async move {
        match subcommand {
            IssueCommands::List {
                search_option,
                search_input,
            } => {
                let mut search_params = HashMap::new();

                if let Some(option) = search_option {
                    if let Some(input) = search_input {
                        match option {
                            SearchOption::StartTime => {
                                search_params.insert("startTime".to_string(), input);
                            }
                            SearchOption::EndTime => {
                                search_params.insert("endTime".to_string(), input);
                            }
                            SearchOption::SiteId => {
                                search_params.insert("siteId".to_string(), input);
                            }
                            SearchOption::Device => {
                                match resolver::resolve_device_id(&ctx.config, &ctx.token, &input)
                                    .await
                                {
                                    Ok(device_id) => {
                                        search_params.insert("deviceId".to_string(), device_id);
                                    }
                                    Err(e) => {
                                        error!(
                                            "Could not resolve device selector '{}': {}",
                                            input, e
                                        );
                                        return Ok(());
                                    }
                                }
                            }
                            SearchOption::DeviceId => {
                                search_params.insert("deviceId".to_string(), input);
                            }
                            SearchOption::MacAddress => {
                                search_params.insert("macAddress".to_string(), input);
                            }
                            SearchOption::Priority => {
                                search_params.insert("priority".to_string(), input);
                            }
                            SearchOption::AiDriven => {
                                search_params.insert("aiDriven".to_string(), input);
                            }
                            SearchOption::IssueStatus => {
                                search_params.insert("issueStatus".to_string(), input);
                            }
                        }
                    } else {
                        error!("Search input is required when a search option is specified.");
                        return Ok(());
                    }
                }

                match getissuelist::get_issue_list(&ctx.config, &ctx.token, &search_params).await {
                    Ok(issue_list_response) => {
                        utils::print_issue_list(issue_list_response);
                    }
                    Err(e) => {
                        error!("Failed to retrieve issue list: {}", e);
                    }
                }
            }
            IssueCommands::Search(args) => {
                let client = http::build_client(&ctx.config)?;
                let query = build_query(&ctx, &client, &args).await?;
                let found = issues::search_issues(&client, &ctx.config, &ctx.token, &query)
                    .await
                    .context("Failed to search issues")?;
                if output::is_json() {
                    output::print_json(&found);
                } else {
                    assurance_print::print_issues(&found);
                }
            }
            IssueCommands::Detail { id } => {
                let client = http::build_client(&ctx.config)?;
                let issue = issues::get_issue(&client, &ctx.config, &ctx.token, &id)
                    .await
                    .context("Failed to retrieve issue")?;
                if output::is_json() {
                    output::print_json(&issue);
                } else {
                    assurance_print::print_issue_detail(&issue);
                }
            }
        }
        Ok(())
    });
}

async fn build_query(
    ctx: &command_utils::CommandContext,
    client: &reqwest::Client,
    args: &IssueSearchArgs,
) -> Result<IssueQuery> {
    let mut query = IssueQuery {
        window: Some(TimeWindow::last_hours(args.hours)),
        statuses: args.status.clone(),
        priorities: args.priority.clone(),
        severities: args.severity.clone(),
        entity_type: args.entity,
        site_id: args.site_id.clone(),
        limit: args.limit as usize,
        ..Default::default()
    };
    if let Some(selector) = &args.client {
        query.mac_address =
            Some(resolve_client_mac(client, &ctx.config, &ctx.token, selector).await?);
    }
    if let Some(selector) = &args.device {
        query.network_device_id =
            Some(resolver::resolve_device_id(&ctx.config, &ctx.token, selector).await?);
    }
    Ok(query)
}
