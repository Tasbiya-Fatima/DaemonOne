//! `daemonone` — command-line interface.
//!
//! Read-only commands (`devices`, `search`, `resources`, ...) read the local
//! SQLite database directly, so they work offline and even when the daemon is
//! stopped (data is then last-known). Commands that talk to other devices
//! (`sync`, `tasks run`, `peers add`) sign their requests with this device's
//! key, exactly like the daemon does.

mod output;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use clap::{Parser, Subcommand};
use daemonone_core::config::Config;
use daemonone_core::fmt::{ago, bar, human_bytes};
use daemonone_core::model::{DeviceRow, SearchQuery, TaskRequest};
use daemonone_core::time::now;
use daemonone_daemon::control;
use daemonone_security::Identity;
use daemonone_storage::Db;
use daemonone_sync::{add_static_peer, list_remote_tasks, run_remote_task, sync_with_peer, SyncContext};
use daemonone_transport::Client;
use output::{availability, print_table, short_id};

#[derive(Parser)]
#[command(
    name = "daemonone",
    version,
    about = "Local-first peer-to-peer coordination of your own devices",
    long_about = "DaemonONE lets the daemons on your laptops, desktops and servers discover each other, \
                  exchange metadata (never file contents), and run a small allow-list of approved tasks.\n\
                  It coordinates devices logically; it does not combine their CPU, RAM or storage and it \
                  provides no remote shell."
)]
struct Cli {
    /// Path to config.toml (default: $DAEMONONE_CONFIG or <data dir>/config.toml)
    #[arg(short, long, global = true)]
    config: Option<PathBuf>,
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Write a default config.toml (and create the data directory)
    Init {
        #[arg(long)]
        force: bool,
    },
    /// Start the daemon (foreground by default)
    Start {
        /// Detach and run in the background; logs go to <data dir>/daemonone.log
        #[arg(short, long)]
        background: bool,
    },
    /// Stop the running daemon gracefully
    Stop,
    /// Show daemon state and a summary of the local registry
    Status,
    /// Show this device's id (needed for `trust add` on other machines)
    Identity,
    /// List known devices and their availability
    Devices,
    /// Search the unified registry (projects, services, files, devices, tasks)
    Search {
        /// Search words; every word must match
        #[arg(required = true)]
        query: Vec<String>,
        /// Restrict to: project, service, file, device, task (repeatable)
        #[arg(short, long)]
        kind: Vec<String>,
        /// Restrict to a device (name or id prefix)
        #[arg(short, long)]
        device: Option<String>,
        #[arg(short, long, default_value_t = 50)]
        limit: usize,
    },
    /// CPU, RAM and disk of every device (last reported values)
    Resources,
    /// Git projects on all devices
    Projects,
    /// Services (databases, Docker containers, local APIs) on all devices
    Services,
    /// Synchronise metadata with trusted peers now
    Sync {
        /// Only this device (name or id prefix)
        #[arg(short, long)]
        device: Option<String>,
    },
    /// List approved tasks, run one on a peer, or show history
    Tasks {
        #[command(subcommand)]
        cmd: Option<TaskCmd>,
    },
    /// Manage the trusted-device list
    Trust {
        #[command(subcommand)]
        cmd: TrustCmd,
    },
    /// Manage peers reachable without mDNS
    Peers {
        #[command(subcommand)]
        cmd: PeersCmd,
    },
    /// Open the terminal dashboard
    #[command(alias = "tui")]
    Dashboard,
}

#[derive(Subcommand)]
enum TaskCmd {
    /// List approved tasks (local and last-known remote)
    List {
        /// Ask this trusted peer for its live task list
        #[arg(short, long)]
        device: Option<String>,
    },
    /// Run an approved task on a trusted peer
    Run {
        /// Target device (name or id prefix)
        device: String,
        /// Task id from the peer's allow-list, e.g. cargo-build
        task: String,
        /// Registered project (name or path on the target device)
        #[arg(short, long)]
        project: Option<String>,
        /// Extra flag allowed by the task, e.g. --flag=--release (repeatable)
        #[arg(short, long = "flag", allow_hyphen_values = true)]
        flags: Vec<String>,
    },
    /// Show recent task executions (incoming and outgoing)
    History {
        #[arg(short, long, default_value_t = 20)]
        limit: usize,
    },
}

#[derive(Subcommand)]
enum TrustCmd {
    /// List trusted and known-but-untrusted peers
    List,
    /// Trust a device (full 64-char id, or a prefix of a discovered device)
    Add { id: String },
    /// Remove a device from the trusted list
    Remove { id: String },
}

#[derive(Subcommand)]
enum PeersCmd {
    /// Contact host:port, verify its identity and register it as a peer
    Add { addr: String },
    /// List peers with connection state
    List,
}

fn main() {
    let cli = Cli::parse();
    let rt = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("error: cannot start async runtime: {e}");
            std::process::exit(1);
        }
    };
    if let Err(e) = rt.block_on(run(cli)) {
        eprintln!("error: {e:#}");
        std::process::exit(1);
    }
}

fn init_logging(level: &str, default_quiet: bool) {
    let default = if default_quiet { "warn".to_string() } else { level.to_string() };
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(default));
    let _ = tracing_subscriber::fmt().with_env_filter(filter).with_target(false).try_init();
}

async fn run(cli: Cli) -> Result<()> {
    let cfg = Config::load(cli.config.as_deref()).context("loading configuration")?;
    let is_start = matches!(cli.command, Cmd::Start { .. });
    init_logging(&cfg.log_level, !is_start);

    match cli.command {
        Cmd::Init { force } => cmd_init(&cfg, cli.config.as_deref(), force),
        Cmd::Start { background } => cmd_start(cfg, cli.config.as_deref(), background).await,
        Cmd::Stop => cmd_stop(&cfg),
        Cmd::Status => cmd_status(&cfg),
        Cmd::Identity => cmd_identity(&cfg),
        Cmd::Devices => cmd_devices(&cfg),
        Cmd::Search { query, kind, device, limit } => cmd_search(&cfg, query, kind, device, limit),
        Cmd::Resources => cmd_resources(&cfg),
        Cmd::Projects => cmd_projects(&cfg),
        Cmd::Services => cmd_services(&cfg),
        Cmd::Sync { device } => cmd_sync(&cfg, device).await,
        Cmd::Tasks { cmd } => cmd_tasks(&cfg, cmd).await,
        Cmd::Trust { cmd } => cmd_trust(&cfg, cmd),
        Cmd::Peers { cmd } => cmd_peers(&cfg, cmd).await,
        Cmd::Dashboard => cmd_dashboard(cfg).await,
    }
}

// ---- helpers -----------------------------------------------------------

fn open_db(cfg: &Config) -> Result<Db> {
    Db::open(&cfg.db_path()).with_context(|| format!("opening {}", cfg.db_path().display()))
}

fn sync_ctx(cfg: &Config) -> Result<Arc<SyncContext>> {
    let db = open_db(cfg)?;
    let identity = Arc::new(Identity::load_or_create(&cfg.key_path()).context("loading device key")?);
    let name = db
        .local_device()?
        .map(|d| d.name)
        .or_else(|| cfg.device_name.clone())
        .unwrap_or_else(|| "daemonone-cli".into());
    let client = Client::new(
        identity,
        name,
        Duration::from_secs(cfg.request_timeout_secs),
        cfg.max_clock_skew_secs,
    );
    Ok(Arc::new(SyncContext::new(db, client, Duration::from_secs(cfg.task_call_timeout_secs))))
}

/// Resolve a device by exact name (case-insensitive) or unique id prefix.
fn resolve_device(db: &Db, spec: &str) -> Result<DeviceRow> {
    let devices = db.list_devices()?;
    let lower = spec.to_ascii_lowercase();
    let by_name: Vec<&DeviceRow> = devices.iter().filter(|d| d.name.to_ascii_lowercase() == lower).collect();
    if by_name.len() == 1 {
        return Ok(by_name[0].clone());
    }
    let by_id: Vec<&DeviceRow> = devices.iter().filter(|d| d.id.starts_with(&lower)).collect();
    match (by_name.len(), by_id.len()) {
        (0, 1) => Ok(by_id[0].clone()),
        (0, 0) => bail!("no known device matches '{spec}' (see `daemonone devices`)"),
        _ => bail!("'{spec}' is ambiguous; use more characters of the device id"),
    }
}

fn running(cfg: &Config) -> bool {
    control::is_running(cfg)
}

// ---- commands ----------------------------------------------------------

const EXAMPLE_CONFIG: &str = include_str!("../../../config/daemonone.example.toml");

fn cmd_init(cfg: &Config, explicit: Option<&Path>, force: bool) -> Result<()> {
    std::fs::create_dir_all(&cfg.data_dir)?;
    let path = explicit.map(|p| p.to_path_buf()).unwrap_or_else(|| cfg.data_dir.join("config.toml"));
    if path.exists() && !force {
        bail!("{} already exists (use --force to overwrite)", path.display());
    }
    std::fs::write(&path, EXAMPLE_CONFIG)?;
    let identity = Identity::load_or_create(&cfg.key_path())?;
    println!("Wrote {}", path.display());
    println!("Device id: {}", identity.device_id());
    println!("Edit `scan.roots` to point at your project directories, then run `daemonone start`.");
    Ok(())
}

async fn cmd_start(cfg: Config, explicit: Option<&Path>, background: bool) -> Result<()> {
    if running(&cfg) {
        bail!("a daemon is already running (see `daemonone status`)");
    }
    if background {
        std::fs::create_dir_all(&cfg.data_dir)?;
        let exe = std::env::current_exe()?;
        let log = std::fs::OpenOptions::new().create(true).append(true).open(cfg.log_path())?;
        let mut cmd = std::process::Command::new(exe);
        if let Some(p) = explicit {
            cmd.arg("--config").arg(p);
        }
        cmd.arg("start")
            .stdin(std::process::Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log);
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0); // detach from the terminal's process group
        }
        let child = cmd.spawn().context("spawning background daemon")?;
        for _ in 0..30 {
            tokio::time::sleep(Duration::from_millis(200)).await;
            if running(&cfg) {
                println!("DaemonONE started in the background (pid {}). Logs: {}", child.id(), cfg.log_path().display());
                return Ok(());
            }
        }
        bail!("daemon did not come up within 6s; see {}", cfg.log_path().display());
    }

    let handle = daemonone_daemon::start(cfg.clone()).await?;
    println!("DaemonONE running as '{}'", handle.device_name);
    println!("  device id : {}", handle.device_id);
    println!("  listening : {}", handle.listen_addr);
    println!("  data dir  : {}", cfg.data_dir.display());
    println!("Press Ctrl-C (or run `daemonone stop`) to stop.");

    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = handle.stop_requested.notified() => {}
    }
    handle.stop().await;
    Ok(())
}

fn cmd_stop(cfg: &Config) -> Result<()> {
    if !running(cfg) {
        println!("DaemonONE is not running.");
        return Ok(());
    }
    control::query(cfg, "SHUTDOWN")?;
    for _ in 0..50 {
        std::thread::sleep(Duration::from_millis(200));
        if !running(cfg) {
            println!("DaemonONE stopped.");
            return Ok(());
        }
    }
    bail!("daemon did not stop within 10s")
}

fn cmd_status(cfg: &Config) -> Result<()> {
    let state = control::query(cfg, "STATUS");
    match &state {
        Ok(s) => println!("Daemon : RUNNING ({s})"),
        Err(_) => println!("Daemon : not running"),
    }
    println!("Data   : {}", cfg.data_dir.display());
    if !cfg.db_path().exists() {
        println!("No database yet. Run `daemonone start`.");
        return Ok(());
    }
    let db = open_db(cfg)?;
    if let Some(l) = db.local_device()? {
        println!("Device : {} ({} {}, {})", l.name, l.os, l.os_version, l.arch);
        println!("Id     : {}", l.id);
    }
    let devices = db.list_devices()?;
    let remote: Vec<_> = devices.iter().filter(|d| !d.is_local).collect();
    let up = state.is_ok();
    println!(
        "Peers  : {} known, {} online, {} offline, {} trusted",
        remote.len(),
        remote.iter().filter(|d| d.status == "online").count(),
        remote.iter().filter(|d| d.status == "offline").count(),
        db.list_peers()?.iter().filter(|p| p.trusted).count()
    );
    println!("Registry: {} projects, {} services", db.projects(None)?.len(), db.services(None)?.len());
    if !up && !remote.is_empty() {
        println!("Note   : daemon stopped — remote availability below is last-known, not verified.");
    }
    Ok(())
}

fn cmd_identity(cfg: &Config) -> Result<()> {
    let id = Identity::load_or_create(&cfg.key_path())?;
    println!("{}", id.device_id());
    eprintln!("(run `daemonone trust add <this id>` on the other machines)");
    Ok(())
}

fn cmd_devices(cfg: &Config) -> Result<()> {
    let db = open_db(cfg)?;
    let up = running(cfg);
    let devices = db.list_devices()?;
    if devices.is_empty() {
        println!("No devices registered yet. Start the daemon with `daemonone start`.");
        return Ok(());
    }
    let peers = db.list_peers()?;
    let t = now();
    let rows: Vec<Vec<String>> = devices
        .iter()
        .map(|d| {
            let trusted = peers.iter().any(|p| p.device_id == d.id && p.trusted);
            vec![
                if d.is_local { format!("{} (this device)", d.name) } else { d.name.clone() },
                format!("{} {}", d.os, d.os_version).trim().to_string(),
                d.ip_address.clone().unwrap_or_else(|| "-".into()),
                availability(&d.status, d.is_local, up),
                ago(d.last_seen, t),
                if d.is_local { "-".into() } else if trusted { "yes".into() } else { "no".into() },
                short_id(&d.id),
            ]
        })
        .collect();
    print_table(&["DEVICE", "OS", "IP", "AVAILABILITY", "LAST SEEN", "TRUSTED", "ID"], &rows);
    if !up {
        println!("\nDaemon not running: availability is last-known, not verified.");
    }
    Ok(())
}

fn cmd_search(cfg: &Config, query: Vec<String>, kinds: Vec<String>, device: Option<String>, limit: usize) -> Result<()> {
    let db = open_db(cfg)?;
    let device_id = match device {
        Some(spec) => Some(resolve_device(&db, &spec)?.id),
        None => None,
    };
    let hits = db.search(&SearchQuery { text: query.join(" "), kinds, device: device_id, limit })?;
    if hits.is_empty() {
        println!("No matches in the local registry.");
        return Ok(());
    }
    let t = now();
    let rows: Vec<Vec<String>> = hits
        .iter()
        .map(|h| {
            vec![
                h.name.clone(),
                h.kind.clone(),
                h.device_name.clone(),
                h.location.clone(),
                if h.status == "offline" { "OFFLINE (last known)".into() } else { h.status.clone() },
                ago(h.updated_at, t),
            ]
        })
        .collect();
    print_table(&["NAME", "TYPE", "DEVICE", "LOCATION", "AVAILABILITY", "UPDATED"], &rows);
    println!("\nResults come from synchronised metadata; file contents of other devices are not copied.");
    Ok(())
}

fn cmd_resources(cfg: &Config) -> Result<()> {
    let db = open_db(cfg)?;
    let up = running(cfg);
    let res = db.device_resources()?;
    if res.is_empty() {
        println!("No devices registered yet.");
        return Ok(());
    }
    let t = now();
    let rows: Vec<Vec<String>> = res
        .iter()
        .map(|r| {
            let avail = availability(&r.device.status, r.device.is_local, up);
            match &r.metric {
                Some(m) => vec![
                    r.device.name.clone(),
                    format!("{} {:>5.1}%", bar(m.cpu_percent, 10), m.cpu_percent),
                    format!("{} / {} ({:.0}%)", human_bytes(m.mem_used_bytes), human_bytes(m.mem_total_bytes), m.mem_percent()),
                    format!("{} free / {} ({:.0}% used)", human_bytes(m.disk_available_bytes), human_bytes(m.disk_total_bytes), m.disk_percent()),
                    avail,
                    ago(m.sampled_at, t),
                ],
                None => vec![r.device.name.clone(), "-".into(), "-".into(), "-".into(), avail, "no data".into()],
            }
        })
        .collect();
    print_table(&["DEVICE", "CPU", "RAM", "DISK", "AVAILABILITY", "SAMPLED"], &rows);
    println!("\nValues are the last reported samples of each device, not live readings for offline ones.");
    Ok(())
}

fn cmd_projects(cfg: &Config) -> Result<()> {
    let db = open_db(cfg)?;
    let list = db.projects(None)?;
    if list.is_empty() {
        println!("No projects found. Set `scan.roots` in config.toml to your project directories.");
        return Ok(());
    }
    let rows: Vec<Vec<String>> = list
        .iter()
        .map(|p| {
            vec![
                p.item.name.clone(),
                p.item.path.clone(),
                p.item.branch.clone().unwrap_or_else(|| "-".into()),
                p.device_name.clone(),
                if p.device_status == "offline" { "OFFLINE".into() } else { p.device_status.clone() },
                p.item.workspace.clone().unwrap_or_default(),
            ]
        })
        .collect();
    print_table(&["PROJECT", "LOCATION", "BRANCH", "HOST", "HOST STATUS", "WORKSPACE"], &rows);
    Ok(())
}

fn cmd_services(cfg: &Config) -> Result<()> {
    let db = open_db(cfg)?;
    let list = db.services(None)?;
    if list.is_empty() {
        println!("No services detected (PostgreSQL, MySQL, Redis, Docker containers, local APIs).");
        return Ok(());
    }
    let rows: Vec<Vec<String>> = list
        .iter()
        .map(|s| {
            vec![
                s.item.name.clone(),
                s.item.kind.clone(),
                s.device_name.clone(),
                s.item.status.clone(),
                s.item.port.map(|p| p.to_string()).unwrap_or_else(|| "-".into()),
                if s.device_status == "offline" { "host OFFLINE (last known)".into() } else { s.device_status.clone() },
            ]
        })
        .collect();
    print_table(&["SERVICE", "TYPE", "HOST", "STATUS", "PORT", "HOST STATUS"], &rows);
    Ok(())
}

async fn cmd_sync(cfg: &Config, device: Option<String>) -> Result<()> {
    let ctx = sync_ctx(cfg)?;
    let targets: Vec<DeviceRow> = match device {
        Some(spec) => vec![resolve_device(&ctx.db, &spec)?],
        None => {
            let peers = ctx.db.list_peers()?;
            ctx.db
                .list_devices()?
                .into_iter()
                .filter(|d| peers.iter().any(|p| p.device_id == d.id && p.trusted))
                .collect()
        }
    };
    if targets.is_empty() {
        println!("No trusted peers. Use `daemonone trust add <device-id>` (on both machines).");
        return Ok(());
    }
    let mut failures = 0;
    for d in targets {
        match sync_with_peer(&ctx, &d.id).await {
            Ok(r) if r.changed => println!("{:<20} synchronised ({} items updated)", d.name, r.items),
            Ok(_) => println!("{:<20} already up to date", d.name),
            Err(e) => {
                failures += 1;
                println!("{:<20} FAILED: {e}  (last-known data kept)", d.name);
            }
        }
    }
    if failures > 0 {
        bail!("{failures} peer(s) could not be synchronised");
    }
    Ok(())
}

async fn cmd_tasks(cfg: &Config, cmd: Option<TaskCmd>) -> Result<()> {
    match cmd.unwrap_or(TaskCmd::List { device: None }) {
        TaskCmd::List { device } => {
            let ctx = sync_ctx(cfg)?;
            if let Some(spec) = device {
                let dev = resolve_device(&ctx.db, &spec)?;
                let tasks = list_remote_tasks(&ctx, &dev.id).await?;
                let rows: Vec<Vec<String>> = tasks
                    .iter()
                    .map(|t| vec![t.id.clone(), t.command_line(), if t.requires_project { "yes".into() } else { "no".into() }, t.allowed_flags.join(" ")])
                    .collect();
                print_table(&["TASK", "COMMAND", "PROJECT", "ALLOWED FLAGS"], &rows);
                return Ok(());
            }
            let list = ctx.db.tasks(None)?;
            if list.is_empty() {
                println!("No approved tasks recorded yet. Start the daemon once to publish them.");
                return Ok(());
            }
            let rows: Vec<Vec<String>> = list
                .iter()
                .map(|t| {
                    vec![
                        t.item.id.clone(),
                        t.device_name.clone(),
                        t.item.command_line(),
                        if t.item.requires_project { "yes".into() } else { "no".into() },
                        t.item.allowed_flags.join(" "),
                    ]
                })
                .collect();
            print_table(&["TASK", "DEVICE", "COMMAND", "PROJECT", "ALLOWED FLAGS"], &rows);
            println!("\nRun one with: daemonone tasks run <device> <task> [--project NAME] [--flag=--release]");
            Ok(())
        }
        TaskCmd::Run { device, task, project, flags } => {
            let ctx = sync_ctx(cfg)?;
            let dev = resolve_device(&ctx.db, &device)?;
            if dev.is_local {
                bail!("tasks are requested on remote devices; run local commands directly");
            }
            println!("Requesting '{}' on {} …", task, dev.name);
            let res = run_remote_task(&ctx, &dev.id, TaskRequest { task_id: task, project, flags }).await?;
            println!("status   : {}", res.status.to_uppercase());
            if let Some(c) = res.exit_code {
                println!("exit code: {c}");
            }
            println!("duration : {} ms", res.duration_ms);
            if let Some(e) = &res.error {
                println!("error    : {e}");
            }
            if !res.output.is_empty() {
                println!("--- output ---\n{}", res.output.trim_end());
                if res.truncated {
                    println!("… (truncated)");
                }
            }
            if !res.success {
                std::process::exit(2);
            }
            Ok(())
        }
        TaskCmd::History { limit } => {
            let db = open_db(cfg)?;
            let names: std::collections::HashMap<String, String> =
                db.list_devices()?.into_iter().map(|d| (d.id, d.name)).collect();
            let name_of = |id: &str| names.get(id).cloned().unwrap_or_else(|| short_id(id));
            let h = db.list_history(limit)?;
            if h.is_empty() {
                println!("No task executions recorded.");
                return Ok(());
            }
            let t = now();
            let rows: Vec<Vec<String>> = h
                .iter()
                .map(|r| {
                    vec![
                        ago(r.started_at, t),
                        r.direction.clone(),
                        r.task_id.clone(),
                        if r.direction == "incoming" { format!("from {}", name_of(&r.requester_device_id)) } else { format!("on {}", name_of(&r.target_device_id)) },
                        r.status.clone(),
                        r.exit_code.map(|c| c.to_string()).unwrap_or_else(|| "-".into()),
                        format!("{} ms", r.duration_ms),
                    ]
                })
                .collect();
            print_table(&["WHEN", "DIRECTION", "TASK", "PEER", "STATUS", "EXIT", "TIME"], &rows);
            Ok(())
        }
    }
}

fn cmd_trust(cfg: &Config, cmd: TrustCmd) -> Result<()> {
    let db = open_db(cfg)?;
    match cmd {
        TrustCmd::List => {
            let peers = db.list_peers()?;
            if peers.is_empty() {
                println!("No peers known yet.");
                return Ok(());
            }
            let rows: Vec<Vec<String>> = peers
                .iter()
                .map(|p| {
                    let name = db.get_device(&p.device_id).ok().flatten().map(|d| d.name).unwrap_or_default();
                    vec![name, p.device_id.clone(), if p.trusted { "TRUSTED".into() } else { "not trusted".into() }, p.state.clone()]
                })
                .collect();
            print_table(&["DEVICE", "ID", "TRUST", "CONNECTION"], &rows);
            Ok(())
        }
        TrustCmd::Add { id } => {
            let full = resolve_trust_id(&db, &id)?;
            db.set_trust(&full, true)?;
            let name = db.get_device(&full)?.map(|d| d.name).unwrap_or_default();
            println!("Trusted {} ({}…).", name, short_id(&full));
            println!("Note: the other device must also trust THIS device ({}…) before metadata or tasks are accepted.", short_id(&Identity::load_or_create(&cfg.key_path())?.device_id().to_string()));
            Ok(())
        }
        TrustCmd::Remove { id } => {
            let full = resolve_trust_id(&db, &id)?;
            db.set_trust(&full, false)?;
            println!("No longer trusting {}….", short_id(&full));
            Ok(())
        }
    }
}

/// Accept a full 64-hex id, or a prefix that matches exactly one known device.
fn resolve_trust_id(db: &Db, id: &str) -> Result<String> {
    let id = id.trim().to_ascii_lowercase();
    if !id.bytes().all(|b| b.is_ascii_hexdigit()) || id.is_empty() {
        return Err(anyhow!("'{id}' is not a hex device id"));
    }
    if id.len() == 64 {
        return Ok(id);
    }
    let m = db.find_devices_by_prefix(&id)?;
    match m.len() {
        1 => Ok(m[0].id.clone()),
        0 => bail!("no known device starts with '{id}'. Use the full 64-character id (`daemonone identity` on the other machine)."),
        _ => bail!("'{id}' matches several devices; use more characters"),
    }
}

async fn cmd_peers(cfg: &Config, cmd: PeersCmd) -> Result<()> {
    match cmd {
        PeersCmd::Add { addr } => {
            let ctx = sync_ctx(cfg)?;
            let hello = add_static_peer(&ctx, &addr).await?;
            println!("Found '{}' at {} (id {}…). It is NOT trusted yet.", hello.device.name, addr, short_id(&hello.device.id));
            println!("Run `daemonone trust add {}` here and the equivalent on that device.", hello.device.id);
            Ok(())
        }
        PeersCmd::List => {
            let db = open_db(cfg)?;
            let peers = db.list_peers()?;
            if peers.is_empty() {
                println!("No peers yet.");
                return Ok(());
            }
            let t = now();
            let rows: Vec<Vec<String>> = peers
                .iter()
                .map(|p| {
                    let name = db.get_device(&p.device_id).ok().flatten().map(|d| d.name).unwrap_or_default();
                    vec![
                        name,
                        if p.address.is_empty() { "-".into() } else { format!("{}:{}", p.address, p.port) },
                        p.state.clone(),
                        p.source.clone(),
                        if p.trusted { "yes".into() } else { "no".into() },
                        p.last_connected_at.map(|x| ago(x, t)).unwrap_or_else(|| "never".into()),
                    ]
                })
                .collect();
            print_table(&["PEER", "ADDRESS", "STATE", "SOURCE", "TRUSTED", "CONNECTED"], &rows);
            Ok(())
        }
    }
}

async fn cmd_dashboard(cfg: Config) -> Result<()> {
    let ctx = sync_ctx(&cfg)?;
    let handle = tokio::runtime::Handle::current();
    let probe_cfg = cfg.clone();
    let probe: Arc<dyn Fn() -> bool + Send + Sync> = Arc::new(move || control::is_running(&probe_cfg));
    tokio::task::spawn_blocking(move || daemonone_dashboard::run(ctx, handle, probe))
        .await
        .map_err(|e| anyhow!("dashboard task failed: {e}"))??;
    Ok(())
}
