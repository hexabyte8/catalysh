use std::time::Duration;

use anyhow::Result;
use chrono::{DateTime, Utc};
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::widgets::{Block, Paragraph, Wrap};
use tokio::runtime::Runtime;

use super::common::{TerminalSession, latest_token};

use crate::api::clients::clientcount::{CountBreakdown, CountQuery, get_count_breakdown};
use crate::commands::show::client::ClientCountScope;
use crate::helpers::{command_utils::CommandContext, http};

pub fn launch(scope: ClientCountScope) -> Result<()> {
    use std::io::IsTerminal;
    anyhow::ensure!(
        std::io::stdin().is_terminal() && std::io::stdout().is_terminal(),
        "The connections dashboard requires an interactive terminal"
    );
    let runtime = Runtime::new()?;
    let ctx = runtime.block_on(CommandContext::new())?;
    let client = http::build_client(&ctx.config)?;
    let refresh = || {
        let (client, config, token, scope) = (
            client.clone(),
            ctx.config.clone(),
            latest_token(&ctx.token),
            scope.clone(),
        );
        runtime.spawn(async move {
            let query = CountQuery::recent(
                scope.minutes,
                scope.site_id.as_deref(),
                scope.ssid.as_deref(),
            );
            get_count_breakdown(&client, &config, &token, &query).await
        })
    };

    let mut session = TerminalSession::start("connections")?;
    let terminal = &mut session.terminal;
    let mut pending = Some(refresh());
    let mut counts: Option<Result<CountBreakdown>> = None;
    loop {
        if let Some(task) = pending.take_if(|task| task.is_finished()) {
            counts = Some(runtime.block_on(task)?);
        }
        terminal.draw(|frame| {
            let summary = match (&counts, pending.is_some()) {
                (_, true) => "Loading client counts...".to_string(),
                (Some(Ok(counts)), false) => {
                    let end = DateTime::<Utc>::from_timestamp_millis(counts.end_time as i64)
                        .map(|time| time.format("%Y-%m-%d %H:%M:%S UTC").to_string())
                        .unwrap_or_default();
                    format!(
                        "Total:    {}\nWired:    {}\nWireless: {}\n\nWindow ends: {end}",
                        counts.total, counts.wired, counts.wireless
                    )
                }
                (Some(Err(err)), false) => format!("Could not load counts: {err:#}"),
                (None, false) => String::new(),
            };
            let text = format!(
                "Clients seen over {} min (not a live session count)\nSite: {} | SSID: {}\n\n{}",
                scope.minutes,
                scope.site_id.as_deref().unwrap_or("All"),
                scope.ssid.as_deref().unwrap_or("All"),
                summary,
            );
            frame.render_widget(
                Paragraph::new(text).wrap(Wrap { trim: false }).block(
                    Block::bordered()
                        .title("Catalysh - Connections")
                        .title_bottom(" r: refresh | q: quit "),
                ),
                frame.area(),
            );
        })?;
        if event::poll(Duration::from_millis(100))?
            && let Event::Key(key) = event::read()?
            && key.kind == KeyEventKind::Press
        {
            match key.code {
                KeyCode::Char('q') | KeyCode::Esc => return Ok(()),
                KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    return Ok(());
                }
                KeyCode::Char('r') if pending.is_none() => pending = Some(refresh()),
                _ => {}
            }
        }
    }
}
