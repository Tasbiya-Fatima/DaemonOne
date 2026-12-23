//! `daemonone-daemon` — the long-running background process.
//!
//! [`start`] wires the modules together and spawns these Tokio tasks:
//!
//! | task            | crate        | job                                        |
//! |-----------------|--------------|--------------------------------------------|
//! | peer server     | transport    | authenticated requests from other devices  |
//! | monitor loop    | monitoring   | CPU/RAM/disk/network samples -> SQLite     |
//! | registry loop   | registry     | projects, files, services -> SQLite        |
//! | peer manager    | sync         | heartbeats, offline/reconnect, auto-sync   |
//! | mDNS            | discovery    | advertise + browse `_daemonone._tcp`       |
//! | control server  | (this crate) | local `stop` / `status` channel            |
//!
//! [`DaemonHandle::stop`] performs a graceful shutdown.

pub mod control;
mod handler;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use daemonone_core::config::Config;
use daemonone_core::model::{DeviceRow, DiscoveryEvent, TaskDef};
use daemonone_core::time::now;
use daemonone_core::{Error, Result};
use daemonone_discovery::DiscoveryHandle;
use daemonone_security::{random_nonce, Identity};
use daemonone_storage::Db;
use daemonone_sync::{run_peer_manager, PeerParams, SyncContext};
use daemonone_task_executor::{effective_tasks, TaskExecutor};
use daemonone_transport::{Client, Server};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, watch, Notify};
use tokio::task::JoinHandle;
use tracing::{info, warn};

pub use handler::DaemonHandler;

/// A running daemon. Dropping it does not stop the tasks; call [`stop`](Self::stop).
pub struct DaemonHandle {
    pub device_id: String,
    pub device_name: String,
    pub listen_addr: SocketAddr,
    pub db: Db,
    pub identity: Arc<Identity>,
    /// Sync/transport context, also usable to issue requests from this device.
    pub ctx: Arc<SyncContext>,
    /// Notified when `daemonone stop` asks the daemon to shut down.
    pub stop_requested: Arc<Notify>,
    cfg: Config,
    shutdown_tx: watch::Sender<bool>,
    tasks: Vec<JoinHandle<()>>,
    discovery: Option<DiscoveryHandle>,
}

impl DaemonHandle {
    /// Graceful shutdown: stop accepting work, leave the mDNS group, wait for
    /// background tasks, mark the local device offline, remove runtime files.
    pub async fn stop(self) {
        let DaemonHandle { device_id, db, cfg, shutdown_tx, tasks, discovery, .. } = self;
        info!("shutting down");
        let _ = shutdown_tx.send(true);
        if let Some(d) = discovery {
            let _ = tokio::task::spawn_blocking(move || d.shutdown()).await;
        }
        for t in tasks {
            if tokio::time::timeout(Duration::from_secs(5), t).await.is_err() {
                warn!("a background task did not stop in time");
            }
        }
        if let Err(e) = db.set_device_status(&device_id, "offline", Some(now())) {
            warn!("could not mark local device offline: {e}");
        }
        let _ = std::fs::remove_file(cfg.pid_path());
        let _ = std::fs::remove_file(cfg.control_token_path());
        info!("stopped");
    }
}

/// Start the daemon. Returns once the listener is bound and tasks are running.
pub async fn start(cfg: Config) -> Result<DaemonHandle> {
    cfg.validate()?;
    std::fs::create_dir_all(&cfg.data_dir)?;

    // Bind the control port first: if it is taken, another daemon is running.
    let control_listener = if cfg.control_port != 0 {
        Some(
            TcpListener::bind(("127.0.0.1", cfg.control_port)).await.map_err(|e| {
                Error::Transport(format!(
                    "cannot bind control port {} ({e}); is another daemonone running?",
                    cfg.control_port
                ))
            })?,
        )
    } else {
        None
    };

    let db = Db::open(&cfg.db_path())?;
    let identity = Arc::new(Identity::load_or_create(&cfg.key_path())?);
    let local_id = identity.device_id().to_string();

    let info = daemonone_monitoring::local_device_info(&local_id, cfg.device_name.as_deref());
    let device_name = info.name.clone();

    let listener = TcpListener::bind((cfg.listen_addr.as_str(), cfg.listen_port))
        .await
        .map_err(|e| {
            Error::Transport(format!("cannot bind {}:{}: {e}", cfg.listen_addr, cfg.listen_port))
        })?;
    let listen_addr = listener.local_addr()?;

    let row = DeviceRow::from_info(&info, None, Some(listen_addr.port()), "online", true, now());
    db.register_local_device(&row)?;
    db.mark_remote_devices_unknown()?;

    let tasks_allowed: Vec<TaskDef> = effective_tasks(&cfg);
    db.replace_tasks(&local_id, &tasks_allowed)?;
    let executor = Arc::new(TaskExecutor::new(db.clone(), local_id.clone(), tasks_allowed.clone()));

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let stop_requested = Arc::new(Notify::new());
    let mut tasks: Vec<JoinHandle<()>> = Vec::new();

    // Local control channel + runtime files.
    if let Some(l) = control_listener {
        let token = random_nonce();
        write_secret_file(&cfg.control_token_path(), &token)?;
        let ci = control::ControlInfo { device_id: local_id.clone(), started: Instant::now() };
        tasks.push(tokio::spawn(control::serve(l, token, ci, stop_requested.clone(), shutdown_rx.clone())));
    }
    let _ = std::fs::write(cfg.pid_path(), std::process::id().to_string());

    // Peer server.
    let handler = Arc::new(DaemonHandler {
        db: db.clone(),
        local_id: local_id.clone(),
        listen_port: listen_addr.port(),
        executor,
    });
    let server = Server::new(identity.clone(), device_name.clone(), handler, cfg.max_clock_skew_secs);
    tasks.push(tokio::spawn(server.serve(listener, shutdown_rx.clone())));

    // Resource monitoring.
    tasks.push(tokio::spawn(daemonone_monitoring::run(
        db.clone(),
        local_id.clone(),
        Duration::from_secs(cfg.monitor_interval_secs),
        cfg.metrics_retention_secs,
        shutdown_rx.clone(),
    )));

    // Local registry scanning.
    tasks.push(tokio::spawn(registry_loop(
        db.clone(),
        cfg.clone(),
        local_id.clone(),
        tasks_allowed,
        shutdown_rx.clone(),
    )));

    // Peers: discovery events + heartbeats + sync.
    let client = Client::new(
        identity.clone(),
        device_name.clone(),
        Duration::from_secs(cfg.request_timeout_secs),
        cfg.max_clock_skew_secs,
    );
    let ctx = Arc::new(SyncContext::new(
        db.clone(),
        client,
        Duration::from_secs(cfg.task_call_timeout_secs),
    ));

    let (ev_tx, ev_rx) = mpsc::channel::<DiscoveryEvent>(64);
    let discovery = if cfg.enable_mdns {
        match daemonone_discovery::start(&info, listen_addr.port(), cfg.advertise_ip.as_deref(), ev_tx) {
            Ok(h) => Some(h),
            Err(e) => {
                warn!("mDNS discovery unavailable ({e}); use static_peers or `daemonone peers add`");
                None
            }
        }
    } else {
        None
    };
    let params = PeerParams {
        heartbeat: Duration::from_secs(cfg.heartbeat_interval_secs),
        sync_interval_secs: cfg.sync_interval_secs as i64,
        failure_threshold: cfg.peer_failure_threshold,
        static_peers: cfg.static_peers.clone(),
    };
    tasks.push(tokio::spawn(run_peer_manager(ctx.clone(), params, ev_rx, shutdown_rx.clone())));

    info!(device = %device_name, id = %local_id, listen = %listen_addr, "daemon started");
    Ok(DaemonHandle {
        device_id: local_id,
        device_name,
        listen_addr,
        db,
        identity,
        ctx,
        stop_requested,
        cfg,
        shutdown_tx,
        tasks,
        discovery,
    })
}

async fn registry_loop(
    db: Db,
    cfg: Config,
    local_id: String,
    tasks: Vec<TaskDef>,
    mut shutdown: watch::Receiver<bool>,
) {
    let interval = Duration::from_secs(cfg.registry_scan_interval_secs);
    loop {
        match daemonone_registry::refresh_local(&db, &cfg, &local_id, &tasks).await {
            Ok(d) => tracing::debug!(
                projects = d.projects.len(),
                services = d.services.len(),
                files = d.files.len(),
                "local registry refreshed"
            ),
            Err(e) => warn!("registry refresh failed: {e}"),
        }
        tokio::select! {
            _ = tokio::time::sleep(interval) => {}
            _ = shutdown.changed() => break,
        }
    }
}

#[cfg(unix)]
fn write_secret_file(path: &std::path::Path, content: &str) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let _ = std::fs::remove_file(path);
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    f.write_all(content.as_bytes())?;
    Ok(())
}

#[cfg(not(unix))]
fn write_secret_file(path: &std::path::Path, content: &str) -> Result<()> {
    std::fs::write(path, content)?;
    Ok(())
}
