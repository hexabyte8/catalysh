// src/tui/client.rs
// Live troubleshooting view for one client: connection, findings, events,
// issues and signal/health history. Data refreshes in the background.

use std::io::IsTerminal;
use std::time::{Duration, Instant};

use anyhow::{Result, ensure};
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::{
    Frame,
    layout::{Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Cell, Clear, Paragraph, Row, Table, TableState, Wrap},
};
use tokio::{runtime::Runtime, task::JoinHandle};

use super::common::{Series, TerminalSession, centered, latest_token, render_chart, scroll_key};
use super::eventdetail;
use super::search::Search;
use super::timerange::{PickerAction, Range, RangePicker};
use crate::api::assurance::{
    TimeWindow,
    clients::{MAX_USER_DEVICES, find_user_devices, is_username, pick_user_device},
    clienttrace::{ClientTrace, collect_client_trace},
    events::{AssuranceEvent, get_event},
    format_ms, format_number, truncate,
};
use crate::helpers::{assurance_print::event_result, command_utils::CommandContext, http};

const EVENT_LIMIT: usize = 100;
/// Assurance keeps client events for 7 days.
const MAX_HOURS: u32 = 168;
const PRESETS: [u32; 3] = [3, 24, 168];

/// One of the devices being watched; a username can have several.
struct Device {
    mac: String,
    label: String,
}

struct App {
    selector: String,
    /// Set when the dashboard was opened for a network username.
    username: Option<String>,
    devices: Vec<Device>,
    device: usize,
    range: Range,
    refresh: Option<Duration>,
    trace: Option<std::result::Result<ClientTrace, String>>,
    fetched_at: Option<Instant>,
    events: TableState,
    detail: Option<EventDetail>,
    picker: Option<RangePicker>,
    search: Search,
}

/// Text a search can match in an event row.
fn event_matches(search: &Search, e: &AssuranceEvent) -> bool {
    let result = event_result(e);
    let location = e.location();
    search.matches([
        e.name.as_deref().unwrap_or_default(),
        e.details.as_deref().unwrap_or_default(),
        result.as_str(),
        location.as_str(),
        e.ssid.as_deref().unwrap_or_default(),
        e.ap_mac.as_deref().unwrap_or_default(),
        e.network_device_name.as_deref().unwrap_or_default(),
        e.reason_description.as_deref().unwrap_or_default(),
        e.failure_category.as_deref().unwrap_or_default(),
    ])
}

struct EventDetail {
    summary: AssuranceEvent,
    full: Option<Result<AssuranceEvent>>,
    scroll: u16,
    raw: bool,
}

impl App {
    fn all_events(&self) -> &[AssuranceEvent] {
        match &self.trace {
            Some(Ok(trace)) => trace.events.data.as_deref().unwrap_or_default(),
            _ => &[],
        }
    }

    /// Events that match the search, as shown in the table.
    fn events(&self) -> Vec<&AssuranceEvent> {
        self.all_events()
            .iter()
            .filter(|e| event_matches(&self.search, e))
            .collect()
    }

    fn move_selection(&mut self, delta: isize) {
        let len = self.events().len();
        if len == 0 {
            self.events.select(None);
            return;
        }
        let current = self.events.selected().unwrap_or(0) as isize;
        self.events
            .select(Some((current + delta).clamp(0, len as isize - 1) as usize));
    }
}

/// A background trace, tagged with the index of the device it is for.
type Fetch = JoinHandle<(usize, Result<ClientTrace>)>;

pub fn launch(selector: String, hours: u32, refresh_secs: u64) -> Result<()> {
    ensure!(
        std::io::stdin().is_terminal() && std::io::stdout().is_terminal(),
        "The client dashboard requires an interactive terminal"
    );
    let runtime = Runtime::new()?;
    let ctx = runtime.block_on(CommandContext::new())?;
    let client = http::build_client(&ctx.config)?;
    // Resolve a username to the user's devices before taking over the terminal.
    let (username, devices) = if is_username(&selector) {
        let found = runtime.block_on(find_user_devices(
            &client,
            &ctx.config,
            &ctx.token,
            &selector,
            false,
            TimeWindow::last_hours(hours),
            MAX_USER_DEVICES,
        ))?;
        let best = pick_user_device(&selector, &found)?;
        let name = best.username.clone().unwrap_or_else(|| selector.clone());
        let devices: Vec<Device> = found
            .clients
            .iter()
            .filter(|c| c.username.as_deref() == Some(name.as_str()))
            .filter_map(|c| {
                let mac = c.mac_address.clone()?;
                let kind = c.name.clone().or(c.os_type.clone()).unwrap_or_default();
                let tail = mac.get(mac.len().saturating_sub(5)..).unwrap_or(&mac);
                Some(Device {
                    label: if kind.is_empty() {
                        mac.clone()
                    } else {
                        format!("{kind} …{tail}")
                    },
                    mac,
                })
            })
            .collect();
        (Some(name), devices)
    } else {
        (
            None,
            vec![Device {
                mac: selector.clone(),
                label: selector.clone(),
            }],
        )
    };
    ensure!(!devices.is_empty(), "No devices found for '{selector}'");

    let spawn_fetch = |index: usize, selector: String, range: Range| -> Fetch {
        let (client, config, token) =
            (client.clone(), ctx.config.clone(), latest_token(&ctx.token));
        runtime.spawn(async move {
            let trace = collect_client_trace(
                &client,
                &config,
                &token,
                &selector,
                range.window(),
                EVENT_LIMIT,
            )
            .await;
            (index, trace)
        })
    };

    // Fail fast on an unknown client before taking over the terminal.
    let range = Range::Last(hours.clamp(1, MAX_HOURS));
    let first = runtime
        .block_on(spawn_fetch(0, devices[0].mac.clone(), range))?
        .1?;

    let mut app = App {
        selector: selector.clone(),
        username,
        devices,
        device: 0,
        range,
        refresh: (refresh_secs > 0).then(|| Duration::from_secs(refresh_secs)),
        trace: Some(Ok(first)),
        fetched_at: Some(Instant::now()),
        events: TableState::default(),
        detail: None,
        picker: None,
        search: Search::default(),
    };
    app.move_selection(0);

    let mut session = TerminalSession::start("client")?;
    let mut pending: Option<Fetch> = None;
    let mut detail_fetch: Option<JoinHandle<Result<AssuranceEvent>>> = None;
    loop {
        if let Some(task) = detail_fetch.take_if(|t| t.is_finished())
            && let Some(detail) = &mut app.detail
        {
            detail.full = Some(runtime.block_on(task)?);
        }
        if let Some(task) = pending.take_if(|t| t.is_finished()) {
            let (index, result) = runtime.block_on(task)?;
            // Ignore a trace for a device the user has already switched away from.
            if index == app.device {
                app.trace = Some(result.map_err(|e| format!("{e:#}")));
                app.fetched_at = Some(Instant::now());
                app.move_selection(0);
            }
        }
        if pending.is_none()
            && app.range.is_live()
            && let (Some(every), Some(at)) = (app.refresh, app.fetched_at)
            && at.elapsed() >= every
        {
            pending = Some(spawn_fetch(
                app.device,
                app.devices[app.device].mac.clone(),
                app.range,
            ));
        }

        session.terminal.draw(|frame| {
            draw(frame, &mut app, pending.is_some());
            if let Some(detail) = &app.detail {
                draw_event_detail(frame, detail);
            }
            if let Some(picker) = &app.picker {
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
            if let Some(picker) = &mut app.picker {
                match picker.handle_key(key.code) {
                    PickerAction::Open => {}
                    PickerAction::Cancel => app.picker = None,
                    PickerAction::Apply(range) => {
                        app.picker = None;
                        app.range = range;
                        app.trace = None;
                        app.events.select(None);
                        if let Some(old) = pending.take() {
                            old.abort();
                        }
                        pending = Some(spawn_fetch(
                            app.device,
                            app.devices[app.device].mac.clone(),
                            app.range,
                        ));
                    }
                }
                continue;
            }
            if app.detail.is_none() {
                if app.search.editing {
                    if app.search.edit(key.code) {
                        app.events.select(None);
                        app.move_selection(0);
                    }
                    continue;
                }
                match key.code {
                    KeyCode::Char('/') => {
                        app.search.start();
                        continue;
                    }
                    KeyCode::Esc if app.search.active() => {
                        app.search.clear();
                        app.events.select(None);
                        app.move_selection(0);
                        continue;
                    }
                    _ => {}
                }
            }
            match key.code {
                KeyCode::Char('q') => return Ok(()),
                KeyCode::Char('a') if app.detail.is_some() => {
                    if let Some(detail) = &mut app.detail {
                        detail.raw = !detail.raw;
                        detail.scroll = 0;
                    }
                }
                code if app.detail.is_some() => {
                    if matches!(code, KeyCode::Esc | KeyCode::Enter) {
                        app.detail = None;
                        if let Some(task) = detail_fetch.take() {
                            task.abort();
                        }
                    } else if let Some(detail) = &mut app.detail {
                        scroll_key(&mut detail.scroll, code);
                    }
                }
                KeyCode::Esc => return Ok(()),
                KeyCode::Char('r') if pending.is_none() => {
                    pending = Some(spawn_fetch(
                        app.device,
                        app.devices[app.device].mac.clone(),
                        app.range,
                    ));
                }
                KeyCode::Char('w') => {
                    app.picker = Some(RangePicker::new(app.range, &PRESETS, MAX_HOURS));
                }
                KeyCode::Tab | KeyCode::BackTab if app.devices.len() > 1 => {
                    let n = app.devices.len();
                    app.device = if key.code == KeyCode::Tab {
                        (app.device + 1) % n
                    } else {
                        (app.device + n - 1) % n
                    };
                    app.trace = None;
                    app.events.select(None);
                    if let Some(old) = pending.take() {
                        old.abort();
                    }
                    pending = Some(spawn_fetch(
                        app.device,
                        app.devices[app.device].mac.clone(),
                        app.range,
                    ));
                }
                KeyCode::Up | KeyCode::Char('k') => app.move_selection(-1),
                KeyCode::Down | KeyCode::Char('j') => app.move_selection(1),
                KeyCode::PageUp => app.move_selection(-10),
                KeyCode::PageDown => app.move_selection(10),
                KeyCode::Enter => {
                    let summary = app
                        .events
                        .selected()
                        .and_then(|i| app.events().get(i).map(|e| (*e).clone()));
                    if let Some(summary) = summary {
                        if let Some(id) = summary.id.clone().filter(|id| !id.is_empty()) {
                            let (client, config, token) =
                                (client.clone(), ctx.config.clone(), latest_token(&ctx.token));
                            detail_fetch = Some(runtime.spawn(async move {
                                get_event(&client, &config, &token, &id).await
                            }));
                        }
                        app.detail = Some(EventDetail {
                            summary,
                            full: None,
                            scroll: 0,
                            raw: false,
                        });
                    }
                }
                _ => {}
            }
        }
    }
}

/// Top bar listing a user's devices; Tab/Shift-Tab switch between them.
fn draw_device_bar(frame: &mut Frame, area: Rect, app: &App) {
    let user = app.username.as_deref().unwrap_or(&app.selector);
    let mut spans = vec![Span::styled(
        format!("User {user}: "),
        Style::default().add_modifier(Modifier::BOLD),
    )];
    for (i, device) in app.devices.iter().enumerate() {
        let style = if i == app.device {
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD | Modifier::REVERSED)
        } else {
            Style::default()
        };
        spans.push(Span::styled(format!(" {} ", device.label), style));
        spans.push(Span::raw(" "));
    }
    if app.devices.len() > 1 {
        spans.push(Span::styled(
            "(Tab/Shift-Tab: switch device)",
            Style::default().fg(Color::DarkGray),
        ));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn draw(frame: &mut Frame, app: &mut App, loading: bool) {
    let mut body = frame.area();
    if app.username.is_some() {
        let split = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(1), Constraint::Min(0)])
            .split(body);
        draw_device_bar(frame, split[0], app);
        body = split[1];
    }
    let device = &app.devices[app.device];
    let trace = match &app.trace {
        Some(Ok(trace)) => trace,
        Some(Err(error)) => {
            frame.render_widget(
                Paragraph::new(format!(
                    "Could not load {}: {error}\n\nr: retry | q: quit",
                    device.mac
                ))
                .wrap(Wrap { trim: true })
                .block(Block::bordered().title("Catalysh - Client")),
                body,
            );
            return;
        }
        None => {
            frame.render_widget(
                Paragraph::new(format!("Loading {}…", device.mac))
                    .block(Block::bordered().title("Catalysh - Client")),
                body,
            );
            return;
        }
    };
    let findings = trace.findings();

    let areas = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(6),
            Constraint::Length((findings.len().clamp(1, 5) + 2) as u16),
            Constraint::Min(8),
            Constraint::Length(10),
            Constraint::Length(1),
        ])
        .split(body);

    draw_header(frame, areas[0], trace);
    draw_findings(frame, areas[1], &findings);

    let middle = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(62), Constraint::Percentage(38)])
        .split(areas[2]);
    draw_events(frame, middle[0], trace, &app.search, &mut app.events);
    draw_issues(frame, middle[1], trace);
    draw_trends(frame, areas[3], trace);

    let age = app
        .fetched_at
        .map(|t| format!("updated {}s ago", t.elapsed().as_secs()))
        .unwrap_or_default();
    let status = if loading {
        "Refreshing…".to_string()
    } else {
        let auto = app
            .refresh
            .filter(|_| app.range.is_live())
            .map(|d| format!(" (auto every {}s)", d.as_secs()))
            .unwrap_or_default();
        format!(
            "{}, {age}{auto} | ↑↓ select event | Enter: details | /: search | w: time range{} | r: refresh | q: quit",
            app.range.describe(),
            if app.devices.len() > 1 {
                " | Tab: device"
            } else {
                ""
            }
        )
    };
    let search = app.search.line(app.events().len(), app.all_events().len());
    match search {
        Some(line) => frame.render_widget(Paragraph::new(line), areas[4]),
        None => frame.render_widget(
            Paragraph::new(status).style(Style::default().fg(Color::DarkGray)),
            areas[4],
        ),
    }
}

fn draw_event_detail(frame: &mut Frame, detail: &EventDetail) {
    let area = centered(frame.area(), 90, 85);
    let event = match &detail.full {
        Some(Ok(event)) => event,
        _ => &detail.summary,
    };
    let status = match &detail.full {
        Some(Ok(_)) => None,
        Some(Err(e)) => Some(format!(
            "Could not load full event: {e:#}. Showing timeline data."
        )),
        None if detail.summary.id.as_deref().is_none_or(str::is_empty) => {
            Some("No event ID returned; showing timeline data.".into())
        }
        None => Some("Loading full event; showing timeline data…".into()),
    };
    let mut lines: Vec<Line> = status
        .map(|s| Line::styled(s, Style::default().fg(Color::DarkGray)))
        .into_iter()
        .collect();
    lines.extend(eventdetail::lines(event, detail.raw));
    let title = format!(
        " Event details | PgUp/PgDn: scroll | a: {} | Esc: back ",
        if detail.raw {
            "formatted"
        } else {
            "all attributes"
        }
    );
    frame.render_widget(Clear, area);
    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .scroll((detail.scroll, 0))
            .block(Block::bordered().title(title)),
        area,
    );
}

fn draw_header(frame: &mut Frame, area: Rect, trace: &ClientTrace) {
    let c = &trace.client;
    let conn = c.connection.as_ref();
    let dev = c.connected_network_device.as_ref();
    let s = |v: Option<&str>| v.filter(|s| !s.is_empty()).unwrap_or("N/A").to_string();
    let status = s(c.connection_status.as_deref());
    let status_color = if status.eq_ignore_ascii_case("connected") {
        Color::Green
    } else {
        Color::Red
    };
    let health = c.health.as_ref().and_then(|h| h.overall_score);
    let health_color = match health {
        Some(8..) => Color::Green,
        Some(4..=7) => Color::Yellow,
        Some(_) => Color::Red,
        None => Color::DarkGray,
    };
    // Only show optional identity fields that Catalyst Center actually reported.
    let present = |parts: &[Option<String>]| {
        parts
            .iter()
            .flatten()
            .filter(|p| !p.is_empty())
            .fold(String::new(), |acc, p| acc + "  " + p)
    };
    let mac = s(c.mac_address.as_deref());
    let name = c.name.clone().filter(|n| !n.is_empty() && *n != mac);
    let lines = vec![
        Line::from(vec![
            Span::styled(
                name.clone().unwrap_or_else(|| mac.clone()),
                Style::default().add_modifier(Modifier::BOLD),
            ),
            Span::raw(present(&[
                name.map(|_| mac.clone()),
                c.ipv4_address.clone(),
                c.client_type.clone(),
                c.user_id.as_ref().map(|u| format!("user {u}")),
            ])),
        ]),
        Line::from(vec![
            Span::raw("Status "),
            Span::styled(status, Style::default().fg(status_color)),
            Span::raw("   Health "),
            Span::styled(
                health.map_or("N/A".into(), |h| format!("{h}/10")),
                Style::default().fg(health_color),
            ),
            Span::raw(present(&[c.os_type.clone(), c.vendor.clone()])),
        ]),
        Line::from(format!(
            "Connected to {} {}   VLAN {}",
            s(dev.and_then(|d| d.connected_network_device_name.as_deref())),
            dev.and_then(|d| d.interface_name.as_deref()).unwrap_or(""),
            s(conn.and_then(|c| c.vlan_id.as_deref())),
        )),
        Line::from(match conn.filter(|_| !trace.is_wired()) {
            Some(conn) => format!(
                "SSID {}   {} ch {}   RSSI {} dBm   SNR {} dB   rate {}",
                s(conn.ssid.as_deref()),
                s(conn.band.as_deref()),
                s(conn.channel.as_deref()),
                format_number(conn.rssi, 0),
                format_number(conn.snr, 0),
                format_number(conn.data_rate, 0),
            ),
            None => format!("Site {}", s(c.site_hierarchy.as_deref())),
        }),
    ];
    frame.render_widget(
        Paragraph::new(lines).block(Block::bordered().title("Catalysh - Client")),
        area,
    );
}

fn draw_findings(frame: &mut Frame, area: Rect, findings: &[String]) {
    let lines: Vec<Line> = if findings.is_empty() {
        vec![Line::styled(
            "Nothing abnormal detected.",
            Style::default().fg(Color::Green),
        )]
    } else {
        findings
            .iter()
            .map(|f| Line::styled(format!("• {f}"), Style::default().fg(Color::Yellow)))
            .collect()
    };
    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: true })
            .block(Block::bordered().title("Findings")),
        area,
    );
}

fn draw_events(
    frame: &mut Frame,
    area: Rect,
    trace: &ClientTrace,
    search: &Search,
    state: &mut TableState,
) {
    let title = if trace
        .events
        .data
        .as_ref()
        .is_some_and(|events| events.len() >= EVENT_LIMIT)
    {
        format!("Events (latest {EVENT_LIMIT}; limit reached)")
    } else {
        "Events (newest first)".into()
    };
    let block = Block::bordered().title(title);
    if let Some(error) = &trace.events.error {
        frame.render_widget(
            Paragraph::new(format!("Unavailable: {error}"))
                .wrap(Wrap { trim: true })
                .block(block),
            area,
        );
        return;
    }
    let rows: Vec<Row> = trace
        .events
        .data
        .as_deref()
        .unwrap_or_default()
        .iter()
        .filter(|e| event_matches(search, e))
        .map(|e| {
            let style = if e.is_failure() {
                Style::default().fg(Color::Red)
            } else {
                Style::default()
            };
            Row::new(vec![
                Cell::from(e.timestamp.map(format_ms).unwrap_or_default()),
                Cell::from(e.name.clone().unwrap_or_default()),
                Cell::from(event_result(e)),
                Cell::from(truncate(&e.location(), 30)),
            ])
            .style(style)
        })
        .collect();
    let table = Table::new(
        rows,
        [
            Constraint::Length(19),
            Constraint::Percentage(30),
            Constraint::Percentage(25),
            Constraint::Percentage(45),
        ],
    )
    .header(
        Row::new(vec!["Time", "Event", "Result", "Where"]).style(
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        ),
    )
    .block(block)
    .row_highlight_style(Style::default().bg(Color::Blue).fg(Color::White));
    frame.render_stateful_widget(table, area, state);
}

fn draw_issues(frame: &mut Frame, area: Rect, trace: &ClientTrace) {
    let block = Block::bordered().title("Issues");
    let lines: Vec<Line> = match (&trace.issues.data, &trace.issues.error) {
        (_, Some(error)) => vec![Line::from(format!("Unavailable: {error}"))],
        (Some(issues), _) if !issues.is_empty() => issues
            .iter()
            .flat_map(|i| {
                let color = match i.priority.as_deref() {
                    Some("P1") | Some("P2") => Color::Red,
                    _ => Color::Yellow,
                };
                let mut lines = vec![Line::from(vec![
                    Span::styled(
                        format!("{} ", i.priority.as_deref().unwrap_or("--")),
                        Style::default().fg(color).add_modifier(Modifier::BOLD),
                    ),
                    Span::raw(format!(
                        "[{}] {}",
                        i.status.as_deref().unwrap_or("?"),
                        i.title()
                    )),
                ])];
                if let Some(action) = i
                    .suggested_actions
                    .first()
                    .and_then(|a| a.message.as_deref())
                {
                    lines.push(Line::styled(
                        format!("   → {action}"),
                        Style::default().fg(Color::DarkGray),
                    ));
                }
                lines
            })
            .collect(),
        _ => vec![Line::styled(
            "No issues.",
            Style::default().fg(Color::Green),
        )],
    };
    frame.render_widget(
        Paragraph::new(lines).wrap(Wrap { trim: true }).block(block),
        area,
    );
}

fn draw_trends(frame: &mut Frame, area: Rect, trace: &ClientTrace) {
    let halves = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
        .split(area);
    let points = trace.trend.data.as_deref().unwrap_or_default();
    let series = |name: &'static str, function: &str, color: Color| Series {
        name,
        color,
        points: points
            .iter()
            .filter_map(|p| p.aggregate(name, function).map(|v| (p.timestamp as f64, v)))
            .collect(),
    };
    let error = trace
        .trend
        .error
        .as_deref()
        .map(|e| format!("Unavailable: {e}"));
    render_chart(
        frame,
        halves[0],
        "Health score",
        trace.window,
        &[series("overallScore", "avg", Color::Green)],
        error.as_deref(),
    );
    let signal = if trace.is_wired() {
        vec![Series {
            name: "usage MB",
            color: Color::Cyan,
            points: points
                .iter()
                .filter_map(|p| {
                    p.aggregate("usage", "sum")
                        .map(|v| (p.timestamp as f64, v / 1_048_576.0))
                })
                .collect(),
        }]
    } else {
        vec![
            series("rssi", "avg", Color::Cyan),
            series("snr", "avg", Color::Magenta),
        ]
    };
    render_chart(
        frame,
        halves[1],
        if trace.is_wired() {
            "Usage"
        } else {
            "RSSI dBm / SNR dB"
        },
        trace.window,
        &signal,
        error.as_deref(),
    );
}
