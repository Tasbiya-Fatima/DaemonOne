//! Rendering. No state changes here except table selection clamping.

use daemonone_core::fmt::{ago, bar, human_bytes};
use daemonone_core::time::now;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, Borders, Cell, Clear, List, ListItem, ListState, Paragraph, Row, Table, TableState, Tabs,
    Wrap,
};
use ratatui::Frame;

use crate::app::{App, Data, KINDS, TABS, TAB_SEARCH, TAB_TASKS};

fn status_span(status: &str) -> Span<'static> {
    match status {
        "online" | "running" | "connected" | "ok" => Span::styled(format!("● {status}"), Style::default().fg(Color::Green)),
        "offline" | "stopped" | "disconnected" | "error" => Span::styled(format!("○ {status}"), Style::default().fg(Color::Red)),
        other => Span::styled(format!("? {other}"), Style::default().fg(Color::Yellow)),
    }
}

fn header(cols: &[&str]) -> Row<'static> {
    Row::new(cols.iter().map(|c| Cell::from(c.to_string())).collect::<Vec<_>>())
        .style(Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD))
}

fn clamp(state: &mut TableState, len: usize) {
    if len == 0 {
        state.select(None);
    } else {
        state.select(Some(state.selected().unwrap_or(0).min(len - 1)));
    }
}

fn message(f: &mut Frame, area: Rect, title: &str, text: &str, color: Color) {
    let p = Paragraph::new(text.to_string())
        .style(Style::default().fg(color))
        .wrap(Wrap { trim: true })
        .block(Block::default().borders(Borders::ALL).title(title.to_string()));
    f.render_widget(p, area);
}

fn centered(area: Rect, w: u16, h: u16) -> Rect {
    let w = w.min(area.width);
    let h = h.min(area.height);
    Rect { x: area.x + (area.width - w) / 2, y: area.y + (area.height - h) / 2, width: w, height: h }
}

pub fn draw(f: &mut Frame, app: &mut App) {
    let area = f.area();
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(3), Constraint::Length(1), Constraint::Min(5), Constraint::Length(1)])
        .split(area);

    let tabs = Tabs::new(TABS.iter().enumerate().map(|(i, t)| format!("{} {}", i + 1, t)).collect::<Vec<_>>())
        .select(app.tab)
        .block(Block::default().borders(Borders::ALL).title(" DaemonONE "))
        .highlight_style(Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD));
    f.render_widget(tabs, rows[0]);

    draw_banner(f, rows[1], app);

    if app.data.is_none() {
        match &app.error {
            Some(e) => message(f, rows[2], "Error", e, Color::Red),
            None => message(f, rows[2], "Loading", "Loading registry…", Color::Gray),
        }
    } else {
        match app.tab {
            0 => draw_overview(f, rows[2], app),
            1 => draw_devices(f, rows[2], app),
            2 => draw_resources(f, rows[2], app),
            3 => draw_projects(f, rows[2], app),
            4 => draw_services(f, rows[2], app),
            TAB_SEARCH => draw_search(f, rows[2], app),
            TAB_TASKS => draw_tasks(f, rows[2], app),
            _ => draw_sync(f, rows[2], app),
        }
    }

    let help = match app.tab {
        TAB_SEARCH => "/ edit query · k kind · d device · c clear · ↑↓ scroll · Tab next · q quit",
        TAB_TASKS => "←→ column · ↑↓ select · Enter run (asks to confirm) · Tab next · q quit",
        _ => "Tab/1-8 switch screen · ↑↓ scroll · r refresh · q quit",
    };
    let footer = match &app.notice {
        Some(n) => Paragraph::new(n.clone()).style(Style::default().fg(Color::Yellow)),
        None => Paragraph::new(help).style(Style::default().fg(Color::DarkGray)),
    };
    f.render_widget(footer, rows[3]);

    if app.tab == TAB_TASKS && app.tasks.confirm {
        draw_confirm(f, area, app);
    }
}

fn draw_banner(f: &mut Frame, area: Rect, app: &App) {
    let (text, color) = if let Some(e) = &app.error {
        (format!("⚠ {e}"), Color::Red)
    } else if !app.daemon_up {
        ("⚠ Local daemon is not running — showing last-known data only (start it with `daemonone start`)".to_string(), Color::Yellow)
    } else if let Some(d) = &app.data {
        let off = d.devices.iter().filter(|x| !x.is_local && x.status == "offline").count();
        if off > 0 {
            (format!("⚠ {off} device(s) offline — their data is last-known, not live"), Color::Yellow)
        } else {
            (String::new(), Color::Gray)
        }
    } else {
        (String::new(), Color::Gray)
    };
    f.render_widget(Paragraph::new(text).style(Style::default().fg(color)), area);
}

fn draw_overview(f: &mut Frame, area: Rect, app: &App) {
    let d: &Data = app.data.as_ref().unwrap();
    let total = d.devices.len();
    let online = d.devices.iter().filter(|x| x.status == "online").count();
    let offline = d.devices.iter().filter(|x| x.status == "offline").count();
    let unknown = total - online - offline;
    let running = d.services.iter().filter(|s| s.item.status == "running").count();
    let trusted = d.peers.iter().filter(|p| p.trusted).count();

    let big = |label: &str, value: String, color: Color| {
        Line::from(vec![
            Span::styled(format!("{label:<22}"), Style::default().fg(Color::Gray)),
            Span::styled(value, Style::default().fg(color).add_modifier(Modifier::BOLD)),
        ])
    };
    let mut lines = vec![
        big("Registered devices", total.to_string(), Color::White),
        big("  online", online.to_string(), Color::Green),
        big("  offline", offline.to_string(), if offline > 0 { Color::Red } else { Color::Gray }),
        big("  unknown", unknown.to_string(), if unknown > 0 { Color::Yellow } else { Color::Gray }),
        big("Active projects", d.projects.len().to_string(), Color::White),
        big("Detected services", format!("{} ({} running)", d.services.len(), running), Color::White),
        big("Trusted peers", trusted.to_string(), Color::White),
        Line::from(""),
    ];
    if total <= 1 {
        lines.push(Line::from(Span::styled(
            "No other devices yet. Start DaemonONE on another machine on the same network, or run `daemonone peers add <host:port>`.",
            Style::default().fg(Color::Yellow),
        )));
    }
    if d.peers.iter().any(|p| !p.trusted) {
        lines.push(Line::from(Span::styled(
            "Some peers are not trusted yet: run `daemonone trust add <device-id>` on BOTH machines to exchange metadata.",
            Style::default().fg(Color::Yellow),
        )));
    }
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled("Recent task executions", Style::default().add_modifier(Modifier::BOLD))));
    if d.history.is_empty() {
        lines.push(Line::from("  none yet"));
    }
    let t = now();
    for h in d.history.iter().take(5) {
        lines.push(Line::from(format!("  {} {:<10} {:<20} {}", h.direction, h.status, h.task_id, ago(h.started_at, t))));
    }
    f.render_widget(
        Paragraph::new(lines).wrap(Wrap { trim: false }).block(Block::default().borders(Borders::ALL).title(" Overview ")),
        area,
    );
}

fn draw_devices(f: &mut Frame, area: Rect, app: &mut App) {
    let d = app.data.as_ref().unwrap();
    if d.devices.is_empty() {
        return message(f, area, " Devices ", "No devices registered yet. Is the daemon running? (`daemonone start`)", Color::Yellow);
    }
    let t = now();
    let rows: Vec<Row> = d
        .devices
        .iter()
        .map(|x| {
            Row::new(vec![
                Cell::from(if x.is_local { format!("{} (this device)", x.name) } else { x.name.clone() }),
                Cell::from(format!("{} {}", x.os, x.os_version).trim().to_string()),
                Cell::from(x.ip_address.clone().unwrap_or_else(|| "-".into())),
                Cell::from(status_span(&x.status)),
                Cell::from(ago(x.last_seen, t)),
                Cell::from(x.id.chars().take(12).collect::<String>()),
            ])
        })
        .collect();
    let len = rows.len();
    clamp(&mut app.tables[1], len);
    let table = Table::new(
        rows,
        [Constraint::Percentage(24), Constraint::Percentage(20), Constraint::Percentage(16), Constraint::Percentage(14), Constraint::Percentage(12), Constraint::Percentage(14)],
    )
    .header(header(&["Device", "OS", "IP address", "Availability", "Last seen", "ID"]))
    .block(Block::default().borders(Borders::ALL).title(" Devices "))
    .highlight_style(Style::default().bg(Color::DarkGray));
    f.render_stateful_widget(table, area, &mut app.tables[1]);
}

fn resource_status(dev_status: &str, m: Option<&daemonone_core::model::MetricSample>) -> (String, Color) {
    match m {
        None => ("no data".into(), Color::Yellow),
        Some(m) => {
            if dev_status == "offline" {
                ("offline (last known)".into(), Color::Red)
            } else if dev_status == "unknown" {
                ("unverified".into(), Color::Yellow)
            } else if m.cpu_percent >= 90.0 || m.mem_percent() >= 90.0 || m.disk_percent() >= 90.0 {
                ("HIGH LOAD".into(), Color::Red)
            } else {
                ("ok".into(), Color::Green)
            }
        }
    }
}

fn draw_resources(f: &mut Frame, area: Rect, app: &mut App) {
    let d = app.data.as_ref().unwrap();
    if d.resources.is_empty() {
        return message(f, area, " Resources ", "No resource data yet.", Color::Yellow);
    }
    let t = now();
    let rows: Vec<Row> = d
        .resources
        .iter()
        .map(|r| {
            let name = if r.device.is_local { format!("{} (this)", r.device.name) } else { r.device.name.clone() };
            match &r.metric {
                Some(m) => {
                    let (st, color) = resource_status(&r.device.status, Some(m));
                    Row::new(vec![
                        Cell::from(name),
                        Cell::from(format!("{} {:>5.1}%", bar(m.cpu_percent, 8), m.cpu_percent)),
                        Cell::from(format!("{}/{} ({:.0}%)", human_bytes(m.mem_used_bytes), human_bytes(m.mem_total_bytes), m.mem_percent())),
                        Cell::from(format!("{} free of {} ({:.0}%)", human_bytes(m.disk_available_bytes), human_bytes(m.disk_total_bytes), m.disk_percent())),
                        Cell::from(Span::styled(st, Style::default().fg(color))),
                        Cell::from(ago(m.sampled_at, t)),
                    ])
                }
                None => {
                    let (st, color) = resource_status(&r.device.status, None);
                    Row::new(vec![
                        Cell::from(name),
                        Cell::from("-"),
                        Cell::from("-"),
                        Cell::from("-"),
                        Cell::from(Span::styled(st, Style::default().fg(color))),
                        Cell::from("-"),
                    ])
                }
            }
        })
        .collect();
    let len = rows.len();
    clamp(&mut app.tables[2], len);
    let table = Table::new(
        rows,
        [Constraint::Percentage(16), Constraint::Percentage(18), Constraint::Percentage(22), Constraint::Percentage(24), Constraint::Percentage(12), Constraint::Percentage(8)],
    )
    .header(header(&["Device", "CPU", "RAM", "Disk", "Status", "Sampled"]))
    .block(Block::default().borders(Borders::ALL).title(" Resources (last reported values) "))
    .highlight_style(Style::default().bg(Color::DarkGray));
    f.render_stateful_widget(table, area, &mut app.tables[2]);
}

fn draw_projects(f: &mut Frame, area: Rect, app: &mut App) {
    let d = app.data.as_ref().unwrap();
    if d.projects.is_empty() {
        return message(
            f,
            area,
            " Projects ",
            "No Git repositories found. Set `scan.roots` in config.toml to the directories that contain your projects.",
            Color::Yellow,
        );
    }
    let rows: Vec<Row> = d
        .projects
        .iter()
        .map(|p| {
            Row::new(vec![
                Cell::from(p.item.name.clone()),
                Cell::from(p.item.path.clone()),
                Cell::from(p.item.branch.clone().unwrap_or_else(|| "-".into())),
                Cell::from(format!("{} ({})", p.device_name, p.device_status)),
                Cell::from(p.item.build_targets.join(", ")),
            ])
        })
        .collect();
    let len = rows.len();
    clamp(&mut app.tables[3], len);
    let table = Table::new(
        rows,
        [Constraint::Percentage(16), Constraint::Percentage(32), Constraint::Percentage(12), Constraint::Percentage(18), Constraint::Percentage(22)],
    )
    .header(header(&["Project", "Repository location", "Branch", "Host device", "Build targets"]))
    .block(Block::default().borders(Borders::ALL).title(" Projects "))
    .highlight_style(Style::default().bg(Color::DarkGray));
    f.render_stateful_widget(table, area, &mut app.tables[3]);
}

fn draw_services(f: &mut Frame, area: Rect, app: &mut App) {
    let d = app.data.as_ref().unwrap();
    if d.services.is_empty() {
        return message(f, area, " Services ", "No services detected (PostgreSQL, MySQL, Redis, Docker, local APIs).", Color::Yellow);
    }
    let rows: Vec<Row> = d
        .services
        .iter()
        .map(|s| {
            let state = if s.device_status == "offline" { format!("{} (host offline)", s.item.status) } else { s.item.status.clone() };
            Row::new(vec![
                Cell::from(s.item.name.clone()),
                Cell::from(s.item.kind.clone()),
                Cell::from(s.device_name.clone()),
                Cell::from(status_span(&state)),
                Cell::from(s.item.port.map(|p| p.to_string()).unwrap_or_else(|| "-".into())),
                Cell::from(s.item.detail.clone()),
            ])
        })
        .collect();
    let len = rows.len();
    clamp(&mut app.tables[4], len);
    let table = Table::new(
        rows,
        [Constraint::Percentage(20), Constraint::Percentage(10), Constraint::Percentage(14), Constraint::Percentage(18), Constraint::Percentage(8), Constraint::Percentage(30)],
    )
    .header(header(&["Service", "Type", "Host device", "Status", "Port", "Detail"]))
    .block(Block::default().borders(Borders::ALL).title(" Services "))
    .highlight_style(Style::default().bg(Color::DarkGray));
    f.render_stateful_widget(table, area, &mut app.tables[4]);
}

fn draw_search(f: &mut Frame, area: Rect, app: &mut App) {
    let parts = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(3), Constraint::Min(3)])
        .split(area);

    let device_label = if app.search.device == 0 {
        "all".to_string()
    } else {
        app.device_choices().get(app.search.device - 1).map(|d| d.name.clone()).unwrap_or_else(|| "?".into())
    };
    let cursor = if app.search.editing { "▏" } else { "" };
    let title = format!(" Search · type: {} · device: {} ", KINDS[app.search.kind], device_label);
    let input = Paragraph::new(format!("{}{}", app.search.query, cursor)).block(
        Block::default()
            .borders(Borders::ALL)
            .title(title)
            .border_style(if app.search.editing { Style::default().fg(Color::Yellow) } else { Style::default() }),
    );
    f.render_widget(input, parts[0]);

    if let Some(e) = &app.search.error {
        return message(f, parts[1], " Results ", e, Color::Red);
    }
    if app.search.query.is_empty() && app.search.hits.is_empty() {
        return message(f, parts[1], " Results ", "Press / and type a name, e.g. \"postgres\". Results come from the local registry, which includes last-known data of offline devices.", Color::Gray);
    }
    if app.search.hits.is_empty() {
        return message(f, parts[1], " Results ", "No matches.", Color::Yellow);
    }
    let t = now();
    let rows: Vec<Row> = app
        .search
        .hits
        .iter()
        .map(|h| {
            Row::new(vec![
                Cell::from(h.name.clone()),
                Cell::from(h.kind.clone()),
                Cell::from(h.device_name.clone()),
                Cell::from(h.location.clone()),
                Cell::from(status_span(&h.status)),
                Cell::from(ago(h.updated_at, t)),
            ])
        })
        .collect();
    let len = rows.len();
    clamp(&mut app.tables[TAB_SEARCH], len);
    let table = Table::new(
        rows,
        [Constraint::Percentage(20), Constraint::Percentage(9), Constraint::Percentage(15), Constraint::Percentage(30), Constraint::Percentage(14), Constraint::Percentage(12)],
    )
    .header(header(&["Name", "Type", "Device", "Location", "Availability", "Updated"]))
    .block(Block::default().borders(Borders::ALL).title(format!(" Results ({}) ", len)))
    .highlight_style(Style::default().bg(Color::DarkGray));
    f.render_stateful_widget(table, parts[1], &mut app.tables[TAB_SEARCH]);
}

fn list_pane(f: &mut Frame, area: Rect, title: &str, items: Vec<String>, selected: usize, focused: bool, empty: &str) {
    let border = if focused { Style::default().fg(Color::Yellow) } else { Style::default() };
    let block = Block::default().borders(Borders::ALL).title(title.to_string()).border_style(border);
    if items.is_empty() {
        f.render_widget(Paragraph::new(empty.to_string()).wrap(Wrap { trim: true }).style(Style::default().fg(Color::DarkGray)).block(block), area);
        return;
    }
    let list = List::new(items.into_iter().map(ListItem::new).collect::<Vec<_>>())
        .block(block)
        .highlight_style(Style::default().bg(Color::DarkGray).add_modifier(Modifier::BOLD))
        .highlight_symbol("▶ ");
    let mut st = ListState::default();
    st.select(Some(selected));
    f.render_stateful_widget(list, area, &mut st);
}

fn draw_tasks(f: &mut Frame, area: Rect, app: &mut App) {
    let parts = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Percentage(38), Constraint::Min(5)])
        .split(area);
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(30), Constraint::Percentage(40), Constraint::Percentage(30)])
        .split(parts[0]);

    let devices = app.task_devices();
    let dev = devices.get(app.tasks.device).cloned();
    let tasks = dev.as_ref().map(|d| app.tasks_for(&d.id)).unwrap_or_default();
    let projects = dev.as_ref().map(|d| app.projects_for(&d.id)).unwrap_or_default();

    list_pane(
        f,
        cols[0],
        " 1 · Authorized device ",
        devices.iter().map(|d| format!("{} [{}]", d.name, d.status)).collect(),
        app.tasks.device,
        app.tasks.focus == 0,
        "No trusted remote device. Run `daemonone trust add <id>` on both machines.",
    );
    list_pane(
        f,
        cols[1],
        " 2 · Approved task ",
        tasks
            .iter()
            .map(|t| format!("{} — {}{}", t.id, t.description, if t.requires_project { " [project]" } else { "" }))
            .collect(),
        app.tasks.task,
        app.tasks.focus == 1,
        "Select a device (and sync) to see its approved tasks.",
    );
    let mut proj_items = vec!["(none)".to_string()];
    proj_items.extend(projects.iter().map(|p| p.name.clone()));
    list_pane(f, cols[2], " 3 · Project ", proj_items, app.tasks.project, app.tasks.focus == 2, "");

    let mut lines: Vec<Line> = vec![Line::from(Span::styled(
        app.tasks.status.clone(),
        Style::default().fg(if app.tasks.running { Color::Yellow } else { Color::White }).add_modifier(Modifier::BOLD),
    ))];
    lines.push(Line::from(""));
    for l in app.tasks.output.iter().rev().take(200).rev() {
        lines.push(Line::from(l.clone()));
    }
    f.render_widget(
        Paragraph::new(lines).wrap(Wrap { trim: false }).block(Block::default().borders(Borders::ALL).title(" Result ")),
        parts[1],
    );
}

fn draw_confirm(f: &mut Frame, area: Rect, app: &App) {
    let devices = app.task_devices();
    let dev = devices.get(app.tasks.device);
    let tasks = dev.map(|d| app.tasks_for(&d.id)).unwrap_or_default();
    let projects = dev.map(|d| app.projects_for(&d.id)).unwrap_or_default();
    let task = tasks.get(app.tasks.task);
    let project = if app.tasks.project == 0 { "(none)".to_string() } else { projects.get(app.tasks.project - 1).map(|p| p.name.clone()).unwrap_or_default() };

    let text = vec![
        Line::from(format!("Run  {}", task.map(|t| t.command_line()).unwrap_or_default())),
        Line::from(format!("Task {}", task.map(|t| t.id.clone()).unwrap_or_default())),
        Line::from(format!("on   {}", dev.map(|d| d.name.clone()).unwrap_or_default())),
        Line::from(format!("in   {project}")),
        Line::from(""),
        Line::from("The device validates the request against its own allow-list."),
        Line::from(""),
        Line::from(Span::styled("y / Enter = execute     any other key = cancel", Style::default().fg(Color::Yellow))),
    ];
    let r = centered(area, 70, 12);
    f.render_widget(Clear, r);
    f.render_widget(
        Paragraph::new(text).alignment(Alignment::Left).wrap(Wrap { trim: false }).block(Block::default().borders(Borders::ALL).title(" Confirm execution ")),
        r,
    );
}

fn draw_sync(f: &mut Frame, area: Rect, app: &mut App) {
    let d = app.data.as_ref().unwrap();
    if d.peers.is_empty() {
        return message(f, area, " Synchronization ", "No peers yet. Peers appear here once discovered (mDNS) or added with `daemonone peers add <host:port>`.", Color::Yellow);
    }
    let t = now();
    let rows: Vec<Row> = d
        .peers
        .iter()
        .map(|p| {
            let dev = d.devices.iter().find(|x| x.id == p.device_id);
            let st = d.sync.iter().find(|s| s.device_id == p.device_id);
            let name = dev.map(|x| x.name.clone()).unwrap_or_else(|| p.device_id.chars().take(12).collect());
            Row::new(vec![
                Cell::from(name),
                Cell::from(if p.address.is_empty() { "-".to_string() } else { format!("{}:{}", p.address, p.port) }),
                Cell::from(status_span(&p.state)),
                Cell::from(if p.trusted { "trusted" } else { "NOT trusted" }),
                Cell::from(st.and_then(|s| s.last_success_at).map(|ts| ago(ts, t)).unwrap_or_else(|| "never".into())),
                Cell::from(st.map(|s| s.status.clone()).unwrap_or_else(|| "never".into())),
                Cell::from(Span::styled(
                    st.and_then(|s| s.last_error.clone()).unwrap_or_default(),
                    Style::default().fg(Color::Red),
                )),
            ])
        })
        .collect();
    let len = rows.len();
    clamp(&mut app.tables[7], len);
    let table = Table::new(
        rows,
        [Constraint::Percentage(14), Constraint::Percentage(16), Constraint::Percentage(13), Constraint::Percentage(11), Constraint::Percentage(11), Constraint::Percentage(9), Constraint::Percentage(26)],
    )
    .header(header(&["Peer", "Address", "Connection", "Trust", "Last sync", "Sync", "Last error"]))
    .block(Block::default().borders(Borders::ALL).title(" Synchronization "))
    .highlight_style(Style::default().bg(Color::DarkGray));
    f.render_stateful_widget(table, area, &mut app.tables[7]);
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use daemonone_core::model::{DeviceRow, ProjectMeta, RegistryData, ServiceMeta};
    use daemonone_security::Identity;
    use daemonone_storage::Db;
    use daemonone_sync::SyncContext;
    use daemonone_transport::Client;
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    use crate::app::App;

    fn dev(id: &str, name: &str, local: bool, status: &str) -> DeviceRow {
        DeviceRow {
            id: id.into(),
            name: name.into(),
            hostname: name.into(),
            os: "linux".into(),
            os_version: "6".into(),
            arch: "x86_64".into(),
            ip_address: Some("10.0.0.2".into()),
            daemon_port: Some(7878),
            is_local: local,
            status: status.into(),
            first_seen: 1,
            last_seen: 1,
            updated_at: 1,
        }
    }

    fn app(populated: bool) -> App {
        let db = Db::open_in_memory().unwrap();
        if populated {
            db.register_local_device(&dev("local", "laptop", true, "online")).unwrap();
            db.upsert_device(&dev("remote", "desktop", false, "offline")).unwrap();
            db.set_device_status("remote", "offline", None).unwrap();
            db.set_trust("remote", true).unwrap();
            db.apply_registry(
                "remote",
                &RegistryData {
                    projects: vec![ProjectMeta { name: "billing".into(), path: "/srv/billing".into(), branch: Some("main".into()), updated_at: 1, ..Default::default() }],
                    services: vec![ServiceMeta { name: "PostgreSQL".into(), kind: "database".into(), source: "port".into(), port: Some(5432), status: "running".into(), detail: "".into(), updated_at: 1 }],
                    ..Default::default()
                },
            )
            .unwrap();
        }
        let client = Client::new(Arc::new(Identity::generate()), "t".into(), Duration::from_secs(1), 120);
        let ctx = Arc::new(SyncContext::new(db, client, Duration::from_secs(5)));
        App::new(ctx, tokio::runtime::Handle::current(), Arc::new(|| false))
    }

    fn render(app: &mut App) -> String {
        let mut t = Terminal::new(TestBackend::new(140, 40)).unwrap();
        t.draw(|f| super::draw(f, app)).unwrap();
        let buf = t.backend().buffer().clone();
        buf.content().iter().map(|c| c.symbol().to_string()).collect::<Vec<_>>().join("")
    }

    #[tokio::test]
    async fn shows_loading_state_before_data() {
        let mut a = app(false);
        assert!(render(&mut a).contains("Loading registry"));
    }

    #[tokio::test]
    async fn every_screen_renders_empty_and_populated_without_panicking() {
        for populated in [false, true] {
            let mut a = app(populated);
            a.reload();
            for tab in 0..8 {
                a.tab = tab;
                let text = render(&mut a);
                assert!(text.contains("DaemonONE"), "tab {tab}");
            }
        }
    }

    #[tokio::test]
    async fn offline_and_stopped_daemon_are_called_out() {
        let mut a = app(true);
        a.reload();
        a.tab = 1;
        let text = render(&mut a);
        assert!(text.contains("offline"));
        assert!(text.contains("Local daemon is not running"));
        a.tab = 4;
        assert!(render(&mut a).contains("PostgreSQL"));
    }
}
