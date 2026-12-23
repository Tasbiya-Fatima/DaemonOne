//! Dashboard state, data loading and keyboard handling.

use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use daemonone_core::model::{
    DeviceResources, DeviceRow, HistoryRow, Hosted, PeerRow, ProjectMeta, SearchHit, SearchQuery,
    ServiceMeta, SyncStateRow, TaskDef, TaskRequest, TaskResult,
};
use daemonone_core::Result;
use daemonone_sync::{run_remote_task, SyncContext};
use ratatui::widgets::TableState;

pub const TABS: [&str; 8] =
    ["Overview", "Devices", "Resources", "Projects", "Services", "Search", "Tasks", "Sync"];
pub const TAB_SEARCH: usize = 5;
pub const TAB_TASKS: usize = 6;
pub const KINDS: [&str; 6] = ["all", "project", "service", "file", "device", "task"];

/// Everything the screens display, loaded from SQLite.
pub struct Data {
    pub devices: Vec<DeviceRow>,
    pub resources: Vec<DeviceResources>,
    pub projects: Vec<Hosted<ProjectMeta>>,
    pub services: Vec<Hosted<ServiceMeta>>,
    pub peers: Vec<PeerRow>,
    pub sync: Vec<SyncStateRow>,
    pub tasks: Vec<Hosted<TaskDef>>,
    pub history: Vec<HistoryRow>,
}

fn load(ctx: &SyncContext) -> Result<Data> {
    let db = &ctx.db;
    Ok(Data {
        devices: db.list_devices()?,
        resources: db.device_resources()?,
        projects: db.projects(None)?,
        services: db.services(None)?,
        peers: db.list_peers()?,
        sync: db.list_sync_states()?,
        tasks: db.tasks(None)?,
        history: db.list_history(10)?,
    })
}

pub struct SearchState {
    pub query: String,
    pub editing: bool,
    pub kind: usize,
    /// 0 = all devices, n = devices[n-1].
    pub device: usize,
    pub hits: Vec<SearchHit>,
    pub error: Option<String>,
}

pub struct TasksState {
    /// 0 = devices, 1 = tasks, 2 = projects
    pub focus: usize,
    pub device: usize,
    pub task: usize,
    /// 0 = "(none)", n = projects[n-1]
    pub project: usize,
    pub confirm: bool,
    pub running: bool,
    pub status: String,
    pub output: Vec<String>,
}

struct Outcome {
    label: String,
    result: std::result::Result<TaskResult, String>,
}

pub struct App {
    ctx: Arc<SyncContext>,
    handle: tokio::runtime::Handle,
    daemon_running: Arc<dyn Fn() -> bool + Send + Sync>,
    pub tab: usize,
    pub data: Option<Data>,
    pub error: Option<String>,
    pub daemon_up: bool,
    pub tables: Vec<TableState>,
    pub search: SearchState,
    pub tasks: TasksState,
    pub notice: Option<String>,
    pub quit: bool,
    last_load: Option<Instant>,
    last_daemon_check: Option<Instant>,
    tx: Sender<Outcome>,
    rx: Receiver<Outcome>,
}

impl App {
    pub fn new(
        ctx: Arc<SyncContext>,
        handle: tokio::runtime::Handle,
        daemon_running: Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> App {
        let (tx, rx) = channel();
        App {
            ctx,
            handle,
            daemon_running,
            tab: 0,
            data: None,
            error: None,
            daemon_up: true,
            tables: (0..TABS.len()).map(|_| TableState::default()).collect(),
            search: SearchState { query: String::new(), editing: false, kind: 0, device: 0, hits: vec![], error: None },
            tasks: TasksState {
                focus: 0,
                device: 0,
                task: 0,
                project: 0,
                confirm: false,
                running: false,
                status: "Select a trusted device, a task and (if needed) a project, then press Enter.".into(),
                output: vec![],
            },
            notice: None,
            quit: false,
            last_load: None,
            last_daemon_check: None,
            tx,
            rx,
        }
    }

    pub fn needs_reload(&self, now: Instant) -> bool {
        match self.last_load {
            None => true,
            Some(t) => now.duration_since(t) >= Duration::from_secs(1),
        }
    }

    pub fn reload(&mut self) {
        self.last_load = Some(Instant::now());
        match load(&self.ctx) {
            Ok(d) => {
                self.data = Some(d);
                self.error = None;
            }
            Err(e) => self.error = Some(format!("cannot read the local database: {e}")),
        }
        let check_due = self
            .last_daemon_check
            .map(|t| t.elapsed() >= Duration::from_secs(3))
            .unwrap_or(true);
        if check_due {
            self.daemon_up = (self.daemon_running)();
            self.last_daemon_check = Some(Instant::now());
        }
        if self.tab == TAB_SEARCH && self.search.hits.is_empty() && !self.search.query.is_empty() {
            self.run_search();
        }
    }

    // ---- derived lists for the Tasks screen -----------------------------

    /// Trusted remote devices.
    pub fn task_devices(&self) -> Vec<DeviceRow> {
        let Some(d) = &self.data else { return vec![] };
        d.devices
            .iter()
            .filter(|dev| !dev.is_local && d.peers.iter().any(|p| p.device_id == dev.id && p.trusted))
            .cloned()
            .collect()
    }

    pub fn tasks_for(&self, device_id: &str) -> Vec<TaskDef> {
        self.data
            .as_ref()
            .map(|d| d.tasks.iter().filter(|t| t.device_id == device_id).map(|t| t.item.clone()).collect())
            .unwrap_or_default()
    }

    pub fn projects_for(&self, device_id: &str) -> Vec<ProjectMeta> {
        self.data
            .as_ref()
            .map(|d| d.projects.iter().filter(|p| p.device_id == device_id).map(|p| p.item.clone()).collect())
            .unwrap_or_default()
    }

    pub fn device_choices(&self) -> Vec<DeviceRow> {
        self.data.as_ref().map(|d| d.devices.clone()).unwrap_or_default()
    }

    // ---- background task results ---------------------------------------

    pub fn poll_task_results(&mut self) {
        while let Ok(o) = self.rx.try_recv() {
            self.tasks.running = false;
            match o.result {
                Ok(r) => {
                    self.tasks.status = format!(
                        "{} -> {}{}",
                        o.label,
                        r.status.to_uppercase(),
                        r.exit_code.map(|c| format!(" (exit {c}, {} ms)", r.duration_ms)).unwrap_or_default()
                    );
                    let mut lines: Vec<String> = vec![];
                    if let Some(e) = &r.error {
                        lines.push(format!("error: {e}"));
                    }
                    lines.extend(r.output.lines().map(|l| l.to_string()));
                    if r.truncated {
                        lines.push("… output truncated by the executing device".into());
                    }
                    self.tasks.output = lines;
                }
                Err(e) => {
                    self.tasks.status = format!("{} -> FAILED to reach the device", o.label);
                    self.tasks.output = vec![format!("network error: {e}")];
                }
            }
            self.last_load = None; // refresh history soon
        }
    }

    // ---- keyboard --------------------------------------------------------

    pub fn on_key(&mut self, key: KeyEvent) {
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            self.quit = true;
            return;
        }
        self.notice = None;

        if self.tab == TAB_SEARCH && self.search.editing {
            match key.code {
                KeyCode::Esc | KeyCode::Enter => self.search.editing = false,
                KeyCode::Backspace => {
                    self.search.query.pop();
                    self.run_search();
                }
                KeyCode::Char(c) => {
                    self.search.query.push(c);
                    self.run_search();
                }
                _ => {}
            }
            return;
        }
        if self.tab == TAB_TASKS && self.tasks.confirm {
            match key.code {
                KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter => self.start_task(),
                _ => {
                    self.tasks.confirm = false;
                    self.notice = Some("Cancelled.".into());
                }
            }
            return;
        }

        match key.code {
            KeyCode::Char('q') => self.quit = true,
            KeyCode::Tab => self.tab = (self.tab + 1) % TABS.len(),
            KeyCode::BackTab => self.tab = (self.tab + TABS.len() - 1) % TABS.len(),
            KeyCode::Char(c @ '1'..='8') => self.tab = c as usize - '1' as usize,
            KeyCode::Char('r') if self.tab != TAB_SEARCH => self.reload(),
            _ => match self.tab {
                TAB_SEARCH => self.search_key(key),
                TAB_TASKS => self.tasks_key(key),
                _ => self.table_key(key),
            },
        }
    }

    fn row_count(&self) -> usize {
        let Some(d) = &self.data else { return 0 };
        match self.tab {
            1 => d.devices.len(),
            2 => d.resources.len(),
            3 => d.projects.len(),
            4 => d.services.len(),
            7 => d.peers.len(),
            _ => 0,
        }
    }

    fn table_key(&mut self, key: KeyEvent) {
        let len = self.row_count();
        let tab = self.tab;
        match key.code {
            KeyCode::Down | KeyCode::Char('j') => move_sel(&mut self.tables[tab], len, 1),
            KeyCode::Up | KeyCode::Char('k') => move_sel(&mut self.tables[tab], len, -1),
            _ => {}
        }
    }

    fn search_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Char('/') | KeyCode::Char('e') | KeyCode::Enter => {
                self.search.editing = true;
            }
            KeyCode::Char('k') => {
                self.search.kind = (self.search.kind + 1) % KINDS.len();
                self.run_search();
            }
            KeyCode::Char('d') => {
                let n = self.device_choices().len() + 1;
                self.search.device = (self.search.device + 1) % n;
                self.run_search();
            }
            KeyCode::Char('c') => {
                self.search.query.clear();
                self.search.hits.clear();
            }
            KeyCode::Down | KeyCode::Char('j') => {
                let len = self.search.hits.len();
                move_sel(&mut self.tables[TAB_SEARCH], len, 1)
            }
            KeyCode::Up => {
                let len = self.search.hits.len();
                move_sel(&mut self.tables[TAB_SEARCH], len, -1)
            }
            _ => {}
        }
    }

    pub fn run_search(&mut self) {
        let devices = self.device_choices();
        let q = SearchQuery {
            text: self.search.query.clone(),
            kinds: if self.search.kind == 0 { vec![] } else { vec![KINDS[self.search.kind].to_string()] },
            device: if self.search.device == 0 {
                None
            } else {
                devices.get(self.search.device - 1).map(|d| d.id.clone())
            },
            limit: 200,
        };
        match self.ctx.db.search(&q) {
            Ok(h) => {
                self.search.hits = h;
                self.search.error = None;
            }
            Err(e) => self.search.error = Some(e.to_string()),
        }
    }

    fn tasks_key(&mut self, key: KeyEvent) {
        let devices = self.task_devices();
        let dev = devices.get(self.tasks.device).cloned();
        let tasks = dev.as_ref().map(|d| self.tasks_for(&d.id)).unwrap_or_default();
        let projects = dev.as_ref().map(|d| self.projects_for(&d.id)).unwrap_or_default();
        match key.code {
            KeyCode::Left => self.tasks.focus = self.tasks.focus.saturating_sub(1),
            KeyCode::Right => self.tasks.focus = (self.tasks.focus + 1).min(2),
            KeyCode::Down | KeyCode::Char('j') => match self.tasks.focus {
                0 => {
                    self.tasks.device = (self.tasks.device + 1).min(devices.len().saturating_sub(1));
                    self.tasks.task = 0;
                    self.tasks.project = 0;
                }
                1 => self.tasks.task = (self.tasks.task + 1).min(tasks.len().saturating_sub(1)),
                _ => self.tasks.project = (self.tasks.project + 1).min(projects.len()),
            },
            KeyCode::Up | KeyCode::Char('k') => match self.tasks.focus {
                0 => {
                    self.tasks.device = self.tasks.device.saturating_sub(1);
                    self.tasks.task = 0;
                    self.tasks.project = 0;
                }
                1 => self.tasks.task = self.tasks.task.saturating_sub(1),
                _ => self.tasks.project = self.tasks.project.saturating_sub(1),
            },
            KeyCode::Enter => {
                let Some(dev) = dev else {
                    self.notice = Some("No trusted remote device. Use `daemonone trust add <id>` on both machines.".into());
                    return;
                };
                if self.tasks.running {
                    self.notice = Some("A task is already running.".into());
                    return;
                }
                if dev.status == "offline" {
                    self.notice = Some(format!("{} is offline; its data is last-known only.", dev.name));
                    return;
                }
                if tasks.get(self.tasks.task).is_none() {
                    self.notice = Some("This device has not published any tasks yet (sync first).".into());
                    return;
                }
                self.tasks.confirm = true;
            }
            _ => {}
        }
    }

    fn start_task(&mut self) {
        self.tasks.confirm = false;
        let devices = self.task_devices();
        let Some(dev) = devices.get(self.tasks.device).cloned() else { return };
        let tasks = self.tasks_for(&dev.id);
        let Some(task) = tasks.get(self.tasks.task).cloned() else { return };
        let projects = self.projects_for(&dev.id);
        let project = if self.tasks.project == 0 {
            None
        } else {
            projects.get(self.tasks.project - 1).map(|p| p.name.clone())
        };

        let req = TaskRequest { task_id: task.id.clone(), project: project.clone(), flags: vec![] };
        let label = format!("{} on {}", task.id, dev.name);
        self.tasks.running = true;
        self.tasks.output.clear();
        self.tasks.status = format!("Running {label} …");

        let ctx = self.ctx.clone();
        let tx = self.tx.clone();
        let dev_id = dev.id.clone();
        self.handle.spawn(async move {
            let result = run_remote_task(&ctx, &dev_id, req).await.map_err(|e| e.to_string());
            let _ = tx.send(Outcome { label, result });
        });
    }
}

fn move_sel(state: &mut TableState, len: usize, delta: i32) {
    if len == 0 {
        state.select(None);
        return;
    }
    let cur = state.selected().unwrap_or(0) as i32;
    let next = (cur + delta).clamp(0, len as i32 - 1);
    state.select(Some(next as usize));
}
