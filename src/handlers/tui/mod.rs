use crate::commands::tui::TuiCommands;
use crate::tui::{client, connections, health, issues};
use log::error;

pub fn handle_tui_command(subcommand: TuiCommands) {
    let result = match subcommand {
        TuiCommands::Health => health::launch_health_tui(),
        TuiCommands::Issues { hours } => issues::launch(hours, issues::Start::Issues),
        TuiCommands::Device { device } => issues::launch(24, issues::Start::Device(&device)),
        TuiCommands::Devices { unassigned } => {
            issues::launch(24, issues::Start::Devices { unassigned })
        }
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
