// src/commands/issue.rs
// Commands that change issue state in Catalyst Center.

use clap::Subcommand;

#[derive(Debug, Subcommand)]
pub enum IssueActionCommands {
    /// Mark Assurance issues as resolved
    Resolve {
        /// Issue IDs from `show issue search`
        #[arg(required = true)]
        ids: Vec<String>,
        /// Skip the confirmation prompt
        #[arg(long, short = 'y')]
        yes: bool,
    },
    /// Ignore Assurance issues for a number of hours
    Ignore {
        /// Issue IDs from `show issue search`
        #[arg(required = true)]
        ids: Vec<String>,
        /// How long to ignore the issues
        #[arg(long, default_value_t = 24, value_parser = clap::value_parser!(u32).range(1..))]
        hours: u32,
        /// Skip the confirmation prompt
        #[arg(long, short = 'y')]
        yes: bool,
    },
}
