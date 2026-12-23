//! Data model shared by storage, sync and UI crates.

use serde::{Deserialize, Serialize};

pub const STATUS_ONLINE: &str = "online";
pub const STATUS_OFFLINE: &str = "offline";
pub const STATUS_UNKNOWN: &str = "unknown";

/// Identity facts a device reports about itself (sent over the wire).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeviceInfo {
    /// Hex-encoded Ed25519 public key; this *is* the device id.
    pub id: String,
    pub name: String,
    pub hostname: String,
    pub os: String,
    pub os_version: String,
    pub arch: String,
    pub version: String,
}

/// A row of the `devices` table.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeviceRow {
    pub id: String,
    pub name: String,
    pub hostname: String,
    pub os: String,
    pub os_version: String,
    pub arch: String,
    pub ip_address: Option<String>,
    pub daemon_port: Option<u16>,
    pub is_local: bool,
    /// `online`, `offline` or `unknown`.
    pub status: String,
    pub first_seen: i64,
    pub last_seen: i64,
    pub updated_at: i64,
}

impl DeviceRow {
    pub fn from_info(
        info: &DeviceInfo,
        ip: Option<String>,
        port: Option<u16>,
        status: &str,
        is_local: bool,
        now: i64,
    ) -> Self {
        DeviceRow {
            id: info.id.clone(),
            name: info.name.clone(),
            hostname: info.hostname.clone(),
            os: info.os.clone(),
            os_version: info.os_version.clone(),
            arch: info.arch.clone(),
            ip_address: ip,
            daemon_port: port,
            is_local,
            status: status.to_string(),
            first_seen: now,
            last_seen: now,
            updated_at: now,
        }
    }

    pub fn to_info(&self, version: &str) -> DeviceInfo {
        DeviceInfo {
            id: self.id.clone(),
            name: self.name.clone(),
            hostname: self.hostname.clone(),
            os: self.os.clone(),
            os_version: self.os_version.clone(),
            arch: self.arch.clone(),
            version: version.to_string(),
        }
    }
}

/// A row of the `peers` table: connection + trust state for a remote device.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PeerRow {
    pub device_id: String,
    /// Host or IP; empty when the peer was only added to the trust list.
    pub address: String,
    pub port: u16,
    pub trusted: bool,
    /// `discovered`, `connected` or `disconnected`.
    pub state: String,
    pub consecutive_failures: u32,
    /// `mdns` or `static`.
    pub source: String,
    pub last_connected_at: Option<i64>,
    pub last_disconnected_at: Option<i64>,
}

/// Data layer: one file or directory (metadata only, never contents).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FileMeta {
    pub path: String,
    pub name: String,
    pub is_dir: bool,
    pub size_bytes: u64,
    pub modified_at: i64,
    pub updated_at: i64,
}

/// Project layer: one Git repository.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ProjectMeta {
    pub name: String,
    pub path: String,
    pub branch: Option<String>,
    pub remote_url: Option<String>,
    pub workspace: Option<String>,
    pub build_targets: Vec<String>,
    pub updated_at: i64,
}

/// Service layer: a database, cache, container or local API server.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ServiceMeta {
    pub name: String,
    /// `database`, `cache`, `api`, `docker`, ...
    pub kind: String,
    /// How it was detected: `port` or `docker`.
    pub source: String,
    pub port: Option<u16>,
    /// `running` or `stopped`.
    pub status: String,
    pub detail: String,
    pub updated_at: i64,
}

/// Resource layer: one sample of local resource usage.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct MetricSample {
    pub cpu_percent: f32,
    pub mem_total_bytes: u64,
    pub mem_used_bytes: u64,
    pub disk_total_bytes: u64,
    pub disk_available_bytes: u64,
    pub net_rx_bytes: u64,
    pub net_tx_bytes: u64,
    pub sampled_at: i64,
}

impl MetricSample {
    pub fn mem_percent(&self) -> f32 {
        percent(self.mem_used_bytes, self.mem_total_bytes)
    }
    pub fn disk_used_bytes(&self) -> u64 {
        self.disk_total_bytes.saturating_sub(self.disk_available_bytes)
    }
    pub fn disk_percent(&self) -> f32 {
        percent(self.disk_used_bytes(), self.disk_total_bytes)
    }
}

pub fn percent(used: u64, total: u64) -> f32 {
    if total == 0 {
        0.0
    } else {
        (used as f64 / total as f64 * 100.0) as f32
    }
}

fn default_task_timeout() -> u64 {
    600
}

/// Execution layer: one entry of the task allow-list.
///
/// A task is a *fixed* program + fixed arguments. Callers can only choose the
/// task id, a registered project and flags from `allowed_flags`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskDef {
    pub id: String,
    #[serde(default)]
    pub description: String,
    pub program: String,
    #[serde(default)]
    pub args: Vec<String>,
    /// Task runs inside a registered project directory.
    #[serde(default)]
    pub requires_project: bool,
    /// If non-empty, at least one of these files must exist in the project.
    #[serde(default)]
    pub requires_files_any: Vec<String>,
    /// Extra flags a caller may append (exact string match only).
    #[serde(default)]
    pub allowed_flags: Vec<String>,
    #[serde(default = "default_task_timeout")]
    pub timeout_secs: u64,
}

impl TaskDef {
    pub fn command_line(&self) -> String {
        let mut s = self.program.clone();
        for a in &self.args {
            s.push(' ');
            s.push_str(a);
        }
        s
    }
}

/// Task ids: 1-64 chars of `[a-z0-9_-]`.
pub fn valid_task_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

/// A request to run an allow-listed task.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskRequest {
    pub task_id: String,
    /// Registered project name or path on the executing device.
    #[serde(default)]
    pub project: Option<String>,
    #[serde(default)]
    pub flags: Vec<String>,
}

/// Outcome of a task. `status`: completed | failed | timeout | rejected | error.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskResult {
    pub task_id: String,
    pub status: String,
    pub success: bool,
    pub exit_code: Option<i32>,
    pub output: String,
    pub truncated: bool,
    pub duration_ms: u64,
    pub error: Option<String>,
}

impl TaskResult {
    pub fn rejected(task_id: &str, reason: String) -> Self {
        TaskResult {
            task_id: task_id.to_string(),
            status: "rejected".into(),
            success: false,
            exit_code: None,
            output: String::new(),
            truncated: false,
            duration_ms: 0,
            error: Some(reason),
        }
    }
}

/// Any registry item together with the device hosting it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Hosted<T> {
    pub device_id: String,
    pub device_name: String,
    pub device_status: String,
    pub item: T,
}

/// A device with its most recent metric sample.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceResources {
    pub device: DeviceRow,
    pub metric: Option<MetricSample>,
}

/// Per-peer synchronization bookkeeping (`sync_state` table).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncStateRow {
    pub device_id: String,
    /// `never`, `in_progress`, `ok`, `error`.
    pub status: String,
    pub last_attempt_at: Option<i64>,
    pub last_success_at: Option<i64>,
    pub last_digest: Option<String>,
    pub last_error: Option<String>,
    pub items_received: i64,
}

/// A row of `task_execution_history`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistoryRow {
    pub id: i64,
    pub task_id: String,
    pub target_device_id: String,
    pub requester_device_id: String,
    /// `incoming` (we executed) or `outgoing` (we requested).
    pub direction: String,
    pub project: Option<String>,
    pub flags: String,
    pub status: String,
    pub exit_code: Option<i32>,
    pub output: String,
    pub duration_ms: i64,
    pub started_at: i64,
    pub finished_at: i64,
}

/// Parameters of a cross-device search.
#[derive(Debug, Clone, Default)]
pub struct SearchQuery {
    pub text: String,
    /// Subset of `project`, `service`, `file`, `device`, `task`; empty = all.
    pub kinds: Vec<String>,
    /// Device id prefix or (case-insensitive) device name.
    pub device: Option<String>,
    pub limit: usize,
}

/// One search result.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchHit {
    pub name: String,
    pub kind: String,
    pub device_id: String,
    pub device_name: String,
    pub location: String,
    pub detail: String,
    /// Availability of the hosting device: online / offline / unknown.
    pub status: String,
    pub updated_at: i64,
}

/// Everything in the registry that is synchronised as a unit.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RegistryData {
    pub projects: Vec<ProjectMeta>,
    pub services: Vec<ServiceMeta>,
    pub files: Vec<FileMeta>,
    pub tasks: Vec<TaskDef>,
}

impl RegistryData {
    /// Stable content digest. `updated_at` timestamps are ignored so that a
    /// periodic re-scan that finds nothing new does not trigger a transfer.
    pub fn digest(&self) -> String {
        use sha2::{Digest, Sha256};
        let mut c = self.clone();
        for p in &mut c.projects {
            p.updated_at = 0;
        }
        for s in &mut c.services {
            s.updated_at = 0;
        }
        for f in &mut c.files {
            f.updated_at = 0;
        }
        let bytes = serde_json::to_vec(&c).unwrap_or_default();
        hex::encode(Sha256::digest(&bytes))
    }
}

/// A peer announced through mDNS (unauthenticated claim).
#[derive(Debug, Clone)]
pub struct DiscoveredPeer {
    pub device_id: String,
    pub name: String,
    pub os: String,
    pub addrs: Vec<String>,
    pub port: u16,
}

#[derive(Debug, Clone)]
pub enum DiscoveryEvent {
    Found(DiscoveredPeer),
    /// mDNS service removed; `instance` is the first 16 hex chars of the id.
    Lost { instance: String },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digest_ignores_timestamps_but_not_content() {
        let mut a = RegistryData::default();
        a.projects.push(ProjectMeta {
            name: "x".into(),
            path: "/x".into(),
            updated_at: 1,
            ..Default::default()
        });
        let mut b = a.clone();
        b.projects[0].updated_at = 999;
        assert_eq!(a.digest(), b.digest());
        b.projects[0].branch = Some("main".into());
        assert_ne!(a.digest(), b.digest());
    }

    #[test]
    fn task_id_rules() {
        assert!(valid_task_id("cargo-build"));
        assert!(!valid_task_id(""));
        assert!(!valid_task_id("Cargo Build"));
        assert!(!valid_task_id("a;b"));
        assert!(!valid_task_id(&"a".repeat(65)));
    }

    #[test]
    fn metric_percentages() {
        let m = MetricSample {
            mem_total_bytes: 200,
            mem_used_bytes: 50,
            disk_total_bytes: 1000,
            disk_available_bytes: 250,
            ..Default::default()
        };
        assert_eq!(m.mem_percent(), 25.0);
        assert_eq!(m.disk_percent(), 75.0);
    }
}
