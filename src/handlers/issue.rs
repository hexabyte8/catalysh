// src/handlers/issue.rs
// Resolve or ignore Assurance issues after showing the user what will change.

use crate::api::assurance::issues::{self, LifecycleResult};
use crate::commands::issue::IssueActionCommands;
use crate::helpers::{assurance_print, command_utils, http, output};
use anyhow::{Context, Result};
use prettytable::{Table, row};

pub fn handle_issue_command(subcommand: IssueActionCommands) {
    command_utils::execute_with_context(|ctx| async move {
        let client = http::build_client(&ctx.config)?;
        let (ids, yes, action, duration) = match &subcommand {
            IssueActionCommands::Resolve { ids, yes } => (ids, *yes, "Resolve", String::new()),
            IssueActionCommands::Ignore { ids, hours, yes } => {
                (ids, *yes, "Ignore", format!(" for {hours} hours"))
            }
        };

        if !yes {
            preview(&client, &ctx, ids).await;
            let noun = if ids.len() == 1 { "issue" } else { "issues" };
            let prompt = format!("{action} {} {noun}{duration}?", ids.len());
            if !command_utils::confirm(&prompt)? {
                println!("Cancelled.");
                return Ok(());
            }
        }

        let result = match &subcommand {
            IssueActionCommands::Resolve { ids, .. } => {
                issues::resolve_issues(&client, &ctx.config, &ctx.token, ids)
                    .await
                    .context("Failed to resolve issues")?
            }
            IssueActionCommands::Ignore { ids, hours, .. } => {
                issues::ignore_issues(&client, &ctx.config, &ctx.token, ids, *hours)
                    .await
                    .context("Failed to ignore issues")?
            }
        };
        report(&result)
    });
}

async fn preview(client: &reqwest::Client, ctx: &command_utils::CommandContext, ids: &[String]) {
    let mut table = Table::new();
    table.add_row(row!["ID", "Priority", "Status", "Issue"]);
    for id in ids {
        match issues::get_issue(client, &ctx.config, &ctx.token, id).await {
            Ok(issue) => table.add_row(row![
                id,
                issue.priority.as_deref().unwrap_or("N/A"),
                issue.status.as_deref().unwrap_or("N/A"),
                issue.title(),
            ]),
            Err(e) => table.add_row(row![id, "?", "?", format!("Could not load issue: {e}")]),
        };
    }
    if !output::is_json() {
        table.printstd();
    }
}

fn report(result: &LifecycleResult) -> Result<()> {
    if output::is_json() {
        output::print_json(result);
    } else {
        let mut fields = assurance_print::Fields::new();
        fields
            .add("Succeeded", result.successful_issue_ids.join(", "))
            .add("Failed", result.failure_issue_ids.join(", "));
        fields.print();
        println!("Catalyst Center may take a few seconds to show the new status.");
    }
    if result.failure_issue_ids.is_empty() {
        Ok(())
    } else {
        anyhow::bail!(
            "{} issue(s) could not be updated",
            result.failure_issue_ids.len()
        )
    }
}
