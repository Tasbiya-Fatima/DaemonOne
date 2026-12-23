use daemonone_core::model::{DeviceResources, MetricSample};
use daemonone_core::Result;
use rusqlite::{params, OptionalExtension, Row};

use crate::db::{se, Db};

fn map(r: &Row) -> rusqlite::Result<MetricSample> {
    Ok(MetricSample {
        cpu_percent: r.get::<_, f64>(0)? as f32,
        mem_total_bytes: r.get::<_, i64>(1)? as u64,
        mem_used_bytes: r.get::<_, i64>(2)? as u64,
        disk_total_bytes: r.get::<_, i64>(3)? as u64,
        disk_available_bytes: r.get::<_, i64>(4)? as u64,
        net_rx_bytes: r.get::<_, i64>(5)? as u64,
        net_tx_bytes: r.get::<_, i64>(6)? as u64,
        sampled_at: r.get(7)?,
    })
}

const COLS: &str = "cpu_percent, mem_total_bytes, mem_used_bytes, disk_total_bytes, \
                    disk_available_bytes, net_rx_bytes, net_tx_bytes, sampled_at";

impl Db {
    pub fn insert_metric(&self, device_id: &str, m: &MetricSample) -> Result<()> {
        self.with(|c| {
            c.execute(
                "INSERT OR IGNORE INTO resource_metrics \
                 (device_id, cpu_percent, mem_total_bytes, mem_used_bytes, disk_total_bytes, \
                  disk_available_bytes, net_rx_bytes, net_tx_bytes, sampled_at) \
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
                params![
                    device_id,
                    m.cpu_percent as f64,
                    m.mem_total_bytes as i64,
                    m.mem_used_bytes as i64,
                    m.disk_total_bytes as i64,
                    m.disk_available_bytes as i64,
                    m.net_rx_bytes as i64,
                    m.net_tx_bytes as i64,
                    m.sampled_at
                ],
            )
            .map_err(se)?;
            Ok(())
        })
    }

    pub fn latest_metric(&self, device_id: &str) -> Result<Option<MetricSample>> {
        self.with(|c| {
            c.query_row(
                &format!(
                    "SELECT {COLS} FROM resource_metrics WHERE device_id=?1 \
                     ORDER BY sampled_at DESC LIMIT 1"
                ),
                [device_id],
                map,
            )
            .optional()
            .map_err(se)
        })
    }

    /// Most recent samples, newest first.
    pub fn metric_history(&self, device_id: &str, limit: usize) -> Result<Vec<MetricSample>> {
        self.with(|c| {
            let mut st = c
                .prepare(&format!(
                    "SELECT {COLS} FROM resource_metrics WHERE device_id=?1 \
                     ORDER BY sampled_at DESC LIMIT ?2"
                ))
                .map_err(se)?;
            let rows = st.query_map(params![device_id, limit as i64], map).map_err(se)?;
            rows.collect::<std::result::Result<Vec<_>, _>>().map_err(se)
        })
    }

    /// Delete samples older than `older_than` (unix seconds). Returns rows removed.
    pub fn prune_metrics(&self, older_than: i64) -> Result<usize> {
        self.with(|c| {
            c.execute("DELETE FROM resource_metrics WHERE sampled_at < ?1", [older_than])
                .map_err(se)
        })
    }

    /// Resource layer: every device with its last known sample. Offline devices
    /// keep their last-known values.
    pub fn device_resources(&self) -> Result<Vec<DeviceResources>> {
        let devices = self.list_devices()?;
        let mut out = Vec::with_capacity(devices.len());
        for d in devices {
            let metric = self.latest_metric(&d.id)?;
            out.push(DeviceResources { device: d, metric });
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use daemonone_core::model::DeviceRow;

    #[test]
    fn insert_latest_prune() {
        let db = Db::open_in_memory().unwrap();
        db.upsert_device(&DeviceRow {
            id: "d".into(),
            name: "d".into(),
            hostname: "".into(),
            os: "".into(),
            os_version: "".into(),
            arch: "".into(),
            ip_address: None,
            daemon_port: None,
            is_local: true,
            status: "online".into(),
            first_seen: 1,
            last_seen: 1,
            updated_at: 1,
        })
        .unwrap();
        for t in [100, 200, 300] {
            db.insert_metric(
                "d",
                &MetricSample { cpu_percent: t as f32 / 10.0, mem_total_bytes: 8, mem_used_bytes: 4, sampled_at: t, ..Default::default() },
            )
            .unwrap();
        }
        // duplicate timestamp is ignored
        db.insert_metric("d", &MetricSample { sampled_at: 300, ..Default::default() }).unwrap();
        assert_eq!(db.latest_metric("d").unwrap().unwrap().sampled_at, 300);
        assert_eq!(db.metric_history("d", 10).unwrap().len(), 3);
        assert_eq!(db.prune_metrics(250).unwrap(), 2);
        assert_eq!(db.metric_history("d", 10).unwrap().len(), 1);
        assert_eq!(db.device_resources().unwrap()[0].metric.as_ref().unwrap().sampled_at, 300);
    }
}
