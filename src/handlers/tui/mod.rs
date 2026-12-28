use crate::commands::tui::TuiCommands;
use crate::tui::{client, connections, health, issues, workflows};
use log::error;

pub fn handle_tui_command(subcommand: TuiCommands) {
    let result = match subcommand {
        TuiCommands::Health => health::launch_health_tui(),
        TuiCommands::Issues { hours } => issues::launch(hours, None),
        TuiCommands::Triage { device } => issues::launch(24, Some(&device)),
        TuiCommands::Workflows => workflows::launch(),
        TuiCommands::Connections { scope } => connections::launch(scope),
        TuiCommands::Client {
            client: selector,
            hours,
            refresh,
        } => client::launch(selector, hours, refresh),
    };
    if let Err(e) = result {
        error!("TUI error: {:#}", e);
    }
}
