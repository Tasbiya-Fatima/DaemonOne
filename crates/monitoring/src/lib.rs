//! `daemonone-monitoring` — samples CPU, RAM, disk and network counters of the
//! local device with `sysinfo` and stores them in SQLite from a Tokio task.
//!
//! Only the specific counters needed are refreshed (no process list), so the
//! overhead stays small; the interval is configurable.

use std::collections::HashSet;
use std::time::Duration;

use daemonone_core::model::{DeviceInfo, MetricSample};
use daemonone_core::time::now;
use daemonone_storage::Db;
use sysinfo::{Disks, Networks, System};
use tokio::sync::watch;
use tracing::{debug, warn};

/// Static facts about this machine.
pub fn local_device_info(device_id: &str, name_override: Option<&str>) -> DeviceInfo {
    let hostname = System::host_name().unwrap_or_else(|| "unknown-host".to_string());
    DeviceInfo {
        id: device_id.to_string(),
        name: name_override.map(|s| s.to_string()).unwrap_or_else(|| hostname.clone()),
        hostname,
        os: System::name().unwrap_or_else(|| std::env::consts::OS.to_string()),
        os_version: System::os_version().unwrap_or_default(),
        arch: std::env::consts::ARCH.to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
    }
}

/// Stateful sampler (CPU usage needs two refreshes to be meaningful).
pub struct Collector {
    sys: System,
    disks: Disks,
    networks: Networks,
}

impl Default for Collector {
    fn default() -> Self {
        Self::new()
    }
}

impl Collector {
    pub fn new() -> Collector {
        let mut sys = System::new();
        sys.refresh_cpu();
        sys.refresh_memory();
        Collector {
            sys,
            disks: Disks::new_with_refreshed_list(),
            networks: Networks::new_with_refreshed_list(),
        }
    }

    pub fn sample(&mut self) -> MetricSample {
        self.sys.refresh_cpu();
        self.sys.refresh_memory();
        self.disks.refresh();
        self.networks.refresh();

        // Count each physical device once (bind mounts / overlays repeat names).
        let mut seen = HashSet::new();
        let mut disk_total = 0u64;
        let mut disk_avail = 0u64;
        for d in self.disks.list() {
            let key = d.name().to_string_lossy().to_string();
            if d.total_space() == 0 || !seen.insert(key) {
                continue;
            }
            disk_total += d.total_space();
            disk_avail += d.available_space();
        }

        let (mut rx, mut tx) = (0u64, 0u64);
        for (_name, data) in &self.networks {
            rx += data.total_received();
            tx += data.total_transmitted();
        }

        MetricSample {
            cpu_percent: self.sys.global_cpu_info().cpu_usage().clamp(0.0, 100.0),
            mem_total_bytes: self.sys.total_memory(),
            mem_used_bytes: self.sys.used_memory(),
            disk_total_bytes: disk_total,
            disk_available_bytes: disk_avail,
            net_rx_bytes: rx,
            net_tx_bytes: tx,
            sampled_at: now(),
        }
    }
}

/// Background loop: sample every `interval`, store, prune old rows.
/// Ends when `shutdown` changes (or its sender is dropped).
pub async fn run(
    db: Db,
    device_id: String,
    interval: Duration,
    retention_secs: i64,
    mut shutdown: watch::Receiver<bool>,
) {
    let mut collector = Collector::new();
    // A short pause so the first CPU reading is meaningful.
    tokio::select! {
        _ = tokio::time::sleep(Duration::from_millis(300)) => {}
        _ = shutdown.changed() => return,
    }
    let mut ticker = tokio::time::interval(interval);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut count: u64 = 0;
    loop {
        let sample = collector.sample();
        if let Err(e) = db.insert_metric(&device_id, &sample) {
            warn!("could not store local metrics: {e}");
        } else {
            let _ = db.set_device_status(&device_id, "online", Some(sample.sampled_at));
            debug!(cpu = sample.cpu_percent, "metrics sampled");
        }
        count += 1;
        if count % 100 == 0 {
            let _ = db.prune_metrics(now() - retention_secs);
        }
        tokio::select! {
            _ = ticker.tick() => {}
            _ = shutdown.changed() => break,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_info_has_basics() {
        let i = local_device_info("abc", Some("my-box"));
        assert_eq!(i.id, "abc");
        assert_eq!(i.name, "my-box");
        assert!(!i.arch.is_empty());
    }

    #[test]
    fn sample_is_plausible() {
        let mut c = Collector::new();
        std::thread::sleep(Duration::from_millis(250));
        let s = c.sample();
        assert!(s.mem_total_bytes > 0);
        assert!(s.mem_used_bytes <= s.mem_total_bytes);
        assert!(s.cpu_percent >= 0.0 && s.cpu_percent <= 100.0);
        assert!(s.disk_available_bytes <= s.disk_total_bytes);
        assert!(s.sampled_at > 0);
    }
}
