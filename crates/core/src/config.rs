//! Configuration. Every field has a default so the config file is optional.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::model::{valid_task_id, TaskDef};
use crate::{Error, Result};

/// `$DAEMONONE_HOME`, or `~/.daemonone`.
pub fn default_home() -> PathBuf {
    if let Ok(h) = std::env::var("DAEMONONE_HOME") {
        return PathBuf::from(h);
    }
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    home.join(".daemonone")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ServiceProbe {
    pub name: String,
    pub kind: String,
    pub port: u16,
}

impl ServiceProbe {
    fn new(name: &str, kind: &str, port: u16) -> Self {
        ServiceProbe { name: name.into(), kind: kind.into(), port }
    }
}

impl Default for ServiceProbe {
    fn default() -> Self {
        ServiceProbe::new("service", "api", 0)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ScanConfig {
    /// Directories searched for Git repositories and listed in the data layer.
    /// Empty = `~/projects`, `~/dev`, `~/code`, `~/src`, `~/work` if they exist.
    pub roots: Vec<PathBuf>,
    pub max_depth: usize,
    pub max_entries: usize,
    /// Directory/file names never descended into or listed.
    pub ignore: Vec<String>,
    pub enable_docker: bool,
    pub service_probes: Vec<ServiceProbe>,
}

impl Default for ScanConfig {
    fn default() -> Self {
        ScanConfig {
            roots: vec![],
            max_depth: 4,
            max_entries: 5000,
            ignore: ["node_modules", "target", "venv", "__pycache__", "dist", "build"]
                .iter()
                .map(|s| s.to_string())
                .collect(),
            enable_docker: true,
            service_probes: vec![
                ServiceProbe::new("PostgreSQL", "database", 5432),
                ServiceProbe::new("MySQL", "database", 3306),
                ServiceProbe::new("Redis", "cache", 6379),
                ServiceProbe::new("MongoDB", "database", 27017),
                ServiceProbe::new("Local API :3000", "api", 3000),
                ServiceProbe::new("Local API :8000", "api", 8000),
                ServiceProbe::new("Local API :8080", "api", 8080),
            ],
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Display name; defaults to the hostname.
    pub device_name: Option<String>,
    pub data_dir: PathBuf,
    pub listen_addr: String,
    /// Peer protocol port. `0` = pick a free port (mostly for tests).
    pub listen_port: u16,
    /// Local control port (127.0.0.1) used by `stop`/`status`. `0` disables it.
    pub control_port: u16,
    /// IP to advertise through mDNS. Default: auto-detect.
    pub advertise_ip: Option<String>,
    pub enable_mdns: bool,
    pub log_level: String,
    pub monitor_interval_secs: u64,
    pub registry_scan_interval_secs: u64,
    pub heartbeat_interval_secs: u64,
    pub sync_interval_secs: u64,
    /// Consecutive failed heartbeats before a peer is marked offline.
    pub peer_failure_threshold: u32,
    pub max_clock_skew_secs: i64,
    pub request_timeout_secs: u64,
    /// How long a remote task call may take in total.
    pub task_call_timeout_secs: u64,
    pub metrics_retention_secs: i64,
    pub scan: ScanConfig,
    /// `host:port` peers contacted even without mDNS.
    pub static_peers: Vec<String>,
    /// Extra allow-listed tasks (same id as a built-in replaces it).
    pub tasks: Vec<TaskDef>,
    pub include_default_tasks: bool,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            device_name: None,
            data_dir: default_home(),
            listen_addr: "0.0.0.0".into(),
            listen_port: 7878,
            control_port: 7879,
            advertise_ip: None,
            enable_mdns: true,
            log_level: "info".into(),
            monitor_interval_secs: 5,
            registry_scan_interval_secs: 60,
            heartbeat_interval_secs: 10,
            sync_interval_secs: 30,
            peer_failure_threshold: 3,
            max_clock_skew_secs: 120,
            request_timeout_secs: 10,
            task_call_timeout_secs: 1800,
            metrics_retention_secs: 24 * 3600,
            scan: ScanConfig::default(),
            static_peers: vec![],
            tasks: vec![],
            include_default_tasks: true,
        }
    }
}

impl Config {
    /// Load from `path`, `$DAEMONONE_CONFIG`, or `<home>/config.toml`;
    /// fall back to defaults when none exists.
    pub fn load(path: Option<&Path>) -> Result<Config> {
        let candidate = match path {
            Some(p) => Some(p.to_path_buf()),
            None => std::env::var_os("DAEMONONE_CONFIG").map(PathBuf::from).or_else(|| {
                let p = default_home().join("config.toml");
                p.exists().then_some(p)
            }),
        };
        match candidate {
            Some(p) => {
                let text = std::fs::read_to_string(&p)
                    .map_err(|e| Error::Config(format!("cannot read {}: {e}", p.display())))?;
                let cfg: Config = toml::from_str(&text)
                    .map_err(|e| Error::Config(format!("invalid {}: {e}", p.display())))?;
                cfg.validate()?;
                Ok(cfg)
            }
            None => Ok(Config::default()),
        }
    }

    pub fn validate(&self) -> Result<()> {
        let positive = [
            ("monitor_interval_secs", self.monitor_interval_secs),
            ("registry_scan_interval_secs", self.registry_scan_interval_secs),
            ("heartbeat_interval_secs", self.heartbeat_interval_secs),
            ("sync_interval_secs", self.sync_interval_secs),
            ("request_timeout_secs", self.request_timeout_secs),
        ];
        for (name, v) in positive {
            if v == 0 {
                return Err(Error::Config(format!("{name} must be greater than 0")));
            }
        }
        if self.peer_failure_threshold == 0 {
            return Err(Error::Config("peer_failure_threshold must be at least 1".into()));
        }
        for t in &self.tasks {
            if !valid_task_id(&t.id) {
                return Err(Error::Config(format!(
                    "task id {:?} invalid (use 1-64 chars of a-z 0-9 - _)",
                    t.id
                )));
            }
            if t.program.trim().is_empty() || t.program.contains('\0') {
                return Err(Error::Config(format!("task {} has an empty program", t.id)));
            }
        }
        Ok(())
    }

    pub fn db_path(&self) -> PathBuf {
        self.data_dir.join("daemonone.db")
    }
    pub fn key_path(&self) -> PathBuf {
        self.data_dir.join("identity.key")
    }
    pub fn control_token_path(&self) -> PathBuf {
        self.data_dir.join("control.token")
    }
    pub fn pid_path(&self) -> PathBuf {
        self.data_dir.join("daemonone.pid")
    }
    pub fn log_path(&self) -> PathBuf {
        self.data_dir.join("daemonone.log")
    }

    /// Scan roots with the documented fallback applied.
    pub fn effective_roots(&self) -> Vec<PathBuf> {
        if !self.scan.roots.is_empty() {
            return self.scan.roots.clone();
        }
        let home = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from);
        let mut out = vec![];
        if let Some(h) = home {
            for d in ["projects", "dev", "code", "src", "work"] {
                let p = h.join(d);
                if p.is_dir() {
                    out.push(p);
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_valid() {
        Config::default().validate().unwrap();
    }

    #[test]
    fn partial_toml_uses_defaults() {
        let c: Config = toml::from_str("listen_port = 9000\n[scan]\nmax_depth = 2").unwrap();
        assert_eq!(c.listen_port, 9000);
        assert_eq!(c.scan.max_depth, 2);
        assert_eq!(c.heartbeat_interval_secs, 10);
        assert!(c.include_default_tasks);
    }

    #[test]
    fn custom_task_parses_and_validates() {
        let c: Config = toml::from_str(
            "[[tasks]]\nid = \"echo-test\"\nprogram = \"echo\"\nargs = [\"hi\"]\n",
        )
        .unwrap();
        assert_eq!(c.tasks[0].timeout_secs, 600);
        c.validate().unwrap();
    }

    #[test]
    fn bad_task_id_rejected() {
        let c: Config =
            toml::from_str("[[tasks]]\nid = \"Bad Id\"\nprogram = \"echo\"\n").unwrap();
        assert!(c.validate().is_err());
    }
}
