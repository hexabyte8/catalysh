use std::{cell::Cell, sync::mpsc::channel, time::Duration};

use anyhow::{Result, ensure};
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use tokio::runtime::Runtime;

use super::{
    common::{TerminalSession, latest_token},
    drilldown::{DrillDown, Outcome, Request},
    timerange::{PickerAction, Range, RangePicker},
};
use crate::helpers::{command_utils::CommandContext, http, resolver};

const PRESETS: [u32; 4] = [3, 24, 168, 720];
const MAX_HOURS: u32 = 720;

pub fn launch(hours: u32, device: Option<&str>) -> Result<()> {
    let runtime = Runtime::new()?;
    let ctx = runtime.block_on(CommandContext::new())?;
    let client = http::build_client(&ctx.config)?;
    let mut drill = DrillDown::default();
    let range = Cell::new(Range::Last(hours.clamp(1, MAX_HOURS)));
    drill.range_label = range.get().describe();
    let mut picker: Option<RangePicker> = None;
    let requests = match device {
        Some(device) => {
            let device = device.trim();
            ensure!(!device.is_empty(), "A device selector is required");
            let id = if resolver::is_uuid(device) {
                device.into()
            } else {
                runtime.block_on(resolver::resolve_device_id(&ctx.config, &ctx.token, device))?
            };
            drill.open_device(&id)
        }
        None => drill.open_issues(),
    };
    let mut session = TerminalSession::start(if device.is_some() { "device" } else { "issues" })?;
    let (tx, rx) = channel();
    let notify = tx.clone();
    let fetcher = drill.fetcher(move |panel, reply| {
        let _ = notify.send((panel, reply));
    });
    let spawn = |requests: Vec<Request>| {
        let window = range.get().window();
        for request in requests {
            let (tx, client, config, token, fetcher) = (
                tx.clone(),
                client.clone(),
                ctx.config.clone(),
                latest_token(&ctx.token),
                fetcher.clone(),
            );
            runtime.spawn(async move {
                let _ = tx.send(
                    request
                        .fetch(&client, &config, &token, window, &fetcher)
                        .await,
                );
            });
        }
    };
    spawn(requests);
    loop {
        for (panel, reply) in rx.try_iter() {
            drill.apply(panel, reply);
        }
        session.terminal.draw(|frame| {
            drill.render(frame, Vec::new());
            if let Some(picker) = &picker {
                picker.render(frame);
            }
        })?;
        if event::poll(Duration::from_millis(150))?
            && let Event::Key(key) = event::read()?
            && key.kind == KeyEventKind::Press
        {
            if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
                return Ok(());
            }
            if let Some(open) = &mut picker {
                match open.handle_key(key.code) {
                    PickerAction::Open => {}
                    PickerAction::Cancel => picker = None,
                    PickerAction::Apply(new) => {
                        picker = None;
                        range.set(new);
                        drill.range_label = new.describe();
                        spawn(drill.reload());
                    }
                }
                continue;
            }
            if !drill.captures_text() {
                match key.code {
                    KeyCode::Char('q') => return Ok(()),
                    KeyCode::Char('w') => {
                        picker = Some(RangePicker::new(range.get(), &PRESETS, MAX_HOURS));
                        continue;
                    }
                    _ => {}
                }
            }
            if let Outcome::Handled(requests) = drill.handle_key(key.code) {
                if !drill.is_open() {
                    return Ok(());
                }
                spawn(requests);
            }
        }
    }
}
