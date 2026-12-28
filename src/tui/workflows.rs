use std::{
    collections::HashSet,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::{
    Frame,
    text::Text,
    widgets::{Block, Paragraph, Wrap},
};
use serde_json::{Value, json};
use tokio::{runtime::Runtime, task::JoinHandle, time::timeout};

use super::common::{TerminalSession, latest_token, scroll_key};
use crate::{
    api::{
        assurance::normalize_mac,
        task::{Task, get_task_with_client},
        wireless::accesspointconfig::configure_access_points,
    },
    helpers::{command_utils::CommandContext, http},
};

const FIELDS: [&str; 4] = [
    "AP ethernet MACs (comma-separated)",
    "Location (optional)",
    "LED (on/off; optional)",
    "LED brightness (1-8; optional)",
];
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const POLL_INTERVAL: Duration = Duration::from_secs(5);

#[derive(Default)]
struct Form {
    values: [String; FIELDS.len()],
    field: usize,
    error: Option<String>,
}

impl Form {
    fn payload(&self) -> Result<Value> {
        let [macs, location, led, brightness] = self.values.each_ref().map(|s| s.trim());
        let mut seen = HashSet::new();
        let mut aps = Vec::new();
        for mac in macs.split(',').map(str::trim) {
            let mac =
                normalize_mac(mac).with_context(|| format!("Invalid AP ethernet MAC: {mac:?}"))?;
            if seen.insert(mac.clone()) {
                aps.push(json!({"macAddress": mac}));
            }
        }
        ensure!(
            !location.is_empty() || !led.is_empty() || !brightness.is_empty(),
            "Enter at least one setting to change."
        );
        let mut payload = json!({"apList": aps, "radioConfigurations": []});
        if !location.is_empty() {
            payload["configureLocation"] = json!(true);
            payload["location"] = json!(location);
        }
        if !led.is_empty() {
            let on = match led.to_ascii_lowercase().as_str() {
                "on" => true,
                "off" => false,
                _ => anyhow::bail!("LED status must be on or off."),
            };
            payload["configureLedStatus"] = json!(true);
            payload["ledStatus"] = json!(on);
        }
        if !brightness.is_empty() {
            let level = brightness
                .parse::<u8>()
                .ok()
                .filter(|n| (1..=8).contains(n))
                .context("LED brightness must be an integer from 1 to 8.")?;
            payload["configureLedBrightnessLevel"] = json!(true);
            payload["ledBrightnessLevel"] = json!(level);
        }
        Ok(payload)
    }

    fn edit(&mut self, code: KeyCode) {
        match code {
            KeyCode::Tab | KeyCode::Down => self.field = (self.field + 1) % FIELDS.len(),
            KeyCode::BackTab | KeyCode::Up => {
                self.field = (self.field + FIELDS.len() - 1) % FIELDS.len()
            }
            KeyCode::Backspace => {
                self.values[self.field].pop();
            }
            KeyCode::Char(c) if !c.is_control() => self.values[self.field].push(c),
            _ => {}
        }
        self.error = None;
    }
}

enum Screen {
    Edit,
    Review(Value),
    Submitting(JoinHandle<Result<String>>),
    SubmitFailed(String),
    Task {
        id: String,
        fetch: Option<JoinHandle<Result<Box<Task>>>>,
        status: Option<Result<Box<Task>>>,
        next_poll: Option<Instant>,
    },
}

pub fn launch() -> Result<()> {
    let runtime = Runtime::new()?;
    let ctx = runtime.block_on(CommandContext::new())?;
    let client = http::build_client(&ctx.config)?;
    let mut session = TerminalSession::start("workflows")?;
    let mut form = Form::default();
    let mut screen = Screen::Edit;
    let mut scroll = 0;
    loop {
        if let Screen::Submitting(task) = &mut screen
            && task.is_finished()
        {
            screen = match runtime.block_on(task)? {
                Ok(id) => Screen::Task {
                    id,
                    fetch: None,
                    status: None,
                    next_poll: Some(Instant::now()),
                },
                Err(e) => Screen::SubmitFailed(format!("{e:#}")),
            };
        }
        if let Screen::Task {
            id,
            fetch,
            status,
            next_poll,
        } = &mut screen
        {
            if let Some(task) = fetch.take_if(|task| task.is_finished()) {
                let result = runtime.block_on(task)?;
                *next_poll = result
                    .as_ref()
                    .is_ok_and(|t| {
                        t.end_time.is_none_or(|end| end <= 0) && t.is_error != Some(true)
                    })
                    .then(|| Instant::now() + POLL_INTERVAL);
                *status = Some(result);
            }
            if fetch.is_none() && next_poll.is_some_and(|at| Instant::now() >= at) {
                *next_poll = None;
                let (id, client, config, token) = (
                    id.clone(),
                    client.clone(),
                    ctx.config.clone(),
                    latest_token(&ctx.token),
                );
                *fetch = Some(runtime.spawn(async move {
                    timeout(
                        REQUEST_TIMEOUT,
                        get_task_with_client(&client, &config, &token, &id),
                    )
                    .await??
                    .response
                    .map(Box::new)
                    .context("Catalyst Center did not return task details")
                }));
            }
        }
        session
            .terminal
            .draw(|frame| draw(frame, &form, &screen, scroll))?;
        if event::poll(Duration::from_millis(150))?
            && let Event::Key(key) = event::read()?
            && key.kind == KeyEventKind::Press
        {
            if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
                return Ok(());
            }
            match (&mut screen, key.code) {
                (Screen::Edit, KeyCode::Esc) => return Ok(()),
                (Screen::Edit, KeyCode::Enter) => match form.payload() {
                    Ok(payload) => {
                        scroll = 0;
                        screen = Screen::Review(payload);
                    }
                    Err(e) => form.error = Some(format!("{e:#}")),
                },
                (Screen::Edit, code) => form.edit(code),
                (Screen::Review(_), KeyCode::Esc) => screen = Screen::Edit,
                (Screen::Review(payload), KeyCode::F(8)) => {
                    let (client, config, token, payload) = (
                        client.clone(),
                        ctx.config.clone(),
                        latest_token(&ctx.token),
                        payload.clone(),
                    );
                    scroll = 0;
                    screen = Screen::Submitting(runtime.spawn(async move {
                        timeout(
                            REQUEST_TIMEOUT,
                            configure_access_points(&client, &config, &token, &payload),
                        )
                        .await
                        .context("Timed out waiting for submission acknowledgment")?
                    }));
                }
                (
                    Screen::Task {
                        next_poll,
                        fetch: None,
                        ..
                    },
                    KeyCode::Char('r'),
                ) => {
                    *next_poll = Some(Instant::now());
                }
                (
                    Screen::Task { .. } | Screen::SubmitFailed(_),
                    KeyCode::Esc | KeyCode::Char('q'),
                ) => {
                    return Ok(());
                }
                (_, code) => {
                    scroll_key(&mut scroll, code);
                }
            }
        }
    }
}

fn draw(frame: &mut Frame, form: &Form, screen: &Screen, scroll: u16) {
    let text = match screen {
        Screen::Edit => {
            let mut text = String::from(
                "Tab/Up/Down: field | Enter: review | Esc: quit\n\
                Use AP ethernet MACs, not radio MACs. Blank settings are unchanged.\n\n",
            );
            for (i, (label, value)) in FIELDS.iter().zip(&form.values).enumerate() {
                text.push_str(&format!(
                    "{} {label}: {value}\n",
                    if i == form.field { ">" } else { " " }
                ));
            }

            if let Some(error) = &form.error {
                text.push_str(&format!("\n{error}"));
            }
            text
        }
        Screen::Review(payload) => format!(
            "F8: submit this configuration to Catalyst Center | Esc: edit | PgUp/PgDn: scroll\n\n{}",
            serde_json::to_string_pretty(payload).unwrap_or_default()
        ),
        Screen::Submitting(_) => {
            "Submitting Configure Access Points; waiting for a task ID...".into()
        }
        Screen::SubmitFailed(error) => format!(
            "No task ID confirmed: {error}\n\nCheck Catalyst Center before submitting again. Esc: quit"
        ),
        Screen::Task { id, status, .. } => {
            let result = match status {
                None => "Waiting for task status...".into(),
                Some(Err(e)) => format!("Task status unavailable: {e:#}"),
                Some(Ok(task)) => {
                    let state = match (task.is_error, task.end_time) {
                        (Some(true), _) => "Failed",
                        (Some(false), Some(end)) if end > 0 => "Completed",
                        (_, Some(end)) if end > 0 => "Ended; outcome not reported",
                        _ => "In progress",
                    };
                    format!(
                        "{state}\n{}\n{}",
                        task.progress.as_deref().unwrap_or_default(),
                        task.failure_reason.as_deref().unwrap_or_default()
                    )
                }
            };
            format!("Task ID: {id} | r: check status | Esc: quit\n\n{result}")
        }
    };
    frame.render_widget(
        Paragraph::new(Text::raw(text))
            .wrap(Wrap { trim: false })
            .scroll((scroll, 0))
            .block(Block::bordered().title(" Workflows / Configure Access Points ")),
        frame.area(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::MockServer;

    #[test]
    fn refuses_empty_or_invalid_ap_changes() {
        let mut form = Form::default();
        form.values[0] = "not-a-mac".into();
        form.values[1] = "Lobby".into();
        assert!(form.payload().is_err());
        form.values[0] = "aabb.ccdd.eeff".into();
        form.values[1].clear();
        assert!(form.payload().is_err());
        form.values[2] = "yes".into();
        assert!(form.payload().is_err());
        form.values[2].clear();
        form.values[3] = "9".into();
        assert!(form.payload().is_err());
    }

    #[tokio::test]
    async fn submits_reviewed_ap_settings_and_gets_the_returned_task() {
        let server = MockServer::start(|req| match (req.method.as_str(), req.path.as_str()) {
            ("POST", "/dna/intent/api/v2/wireless/accesspoint-configuration") => (
                200, r#"{"response":{"taskId":"ap-config-task","url":"/dna/intent/api/v1/task/ap-config-task"},"version":"1.0"}"#.into()
            ),
            ("GET", "/dna/intent/api/v1/task/ap-config-task") => (
                200, r#"{"response":{"id":"ap-config-task","isError":false,"endTime":1700809670931}}"#.into()
            ),
            _ => (404, "{}".into()),
        }).await;
        let form = Form {
            values: [
                "aabb.ccdd.eeff, AA:BB:CC:DD:EE:FF, 00-11-22-33-44-55",
                "Lobby",
                "off",
                "3",
            ]
            .map(str::to_string),
            ..Default::default()
        };
        let payload = form.payload().unwrap();
        let id = configure_access_points(&server.client, &server.config, &server.token, &payload)
            .await
            .unwrap();
        let task = get_task_with_client(&server.client, &server.config, &server.token, &id)
            .await
            .unwrap()
            .response
            .unwrap();
        assert_eq!(task.is_error, Some(false));
        assert!(task.end_time.is_some());
        let requests = server.requests();
        assert_eq!(requests.len(), 2);
        assert!(
            requests
                .iter()
                .all(|req| req.headers["x-auth-token"] == "mock-token" && req.query.is_empty())
        );
        assert_eq!(requests[0].headers["content-type"], "application/json");
        assert_eq!(
            requests[0].body,
            json!({
                "apList": [{"macAddress":"AA:BB:CC:DD:EE:FF"}, {"macAddress":"00:11:22:33:44:55"}],
                "radioConfigurations": [],
                "configureLocation": true, "location": "Lobby",
                "configureLedStatus": true, "ledStatus": false,
                "configureLedBrightnessLevel": true, "ledBrightnessLevel": 3
            })
        );
    }
}
