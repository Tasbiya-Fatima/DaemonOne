use daemonone_core::model::SyncStateRow;
use daemonone_core::Result;
use rusqlite::{params, OptionalExtension, Row};

use crate::db::{se, Db};

const COLS: &str = "device_id, status, last_attempt_at, last_success_at, last_digest, \
                    last_error, items_received";

fn map(r: &Row) -> rusqlite::Result<SyncStateRow> {
    Ok(SyncStateRow {
        device_id: r.get(0)?,
        status: r.get(1)?,
        last_attempt_at: r.get(2)?,
        last_success_at: r.get(3)?,
        last_digest: r.get(4)?,
        last_error: r.get(5)?,
        items_received: r.get(6)?,
    })
}

impl Db {
    pub fn get_sync_state(&self, device_id: &str) -> Result<Option<SyncStateRow>> {
        self.with(|c| {
            c.query_row(
                &format!("SELECT {COLS} FROM sync_state WHERE device_id=?1"),
                [device_id],
                map,
            )
            .optional()
            .map_err(se)
        })
    }

    pub fn list_sync_states(&self) -> Result<Vec<SyncStateRow>> {
        self.with(|c| {
            let mut st = c
                .prepare(&format!("SELECT {COLS} FROM sync_state ORDER BY device_id"))
                .map_err(se)?;
            let rows = st.query_map([], map).map_err(se)?;
            rows.collect::<std::result::Result<Vec<_>, _>>().map_err(se)
        })
    }

    pub fn begin_sync(&self, device_id: &str, at: i64) -> Result<()> {
        self.with(|c| {
            c.execute(
                "INSERT INTO sync_state (device_id, status, last_attempt_at, updated_at) \
                 VALUES (?1,'in_progress',?2,?2) \
                 ON CONFLICT(device_id) DO UPDATE SET status='in_progress', \
                   last_attempt_at=excluded.last_attempt_at, updated_at=excluded.updated_at",
                params![device_id, at],
            )
            .map_err(se)?;
            Ok(())
        })
    }

    pub fn record_sync_success(&self, device_id: &str, digest: &str, items: i64, at: i64) -> Result<()> {
        self.with(|c| {
            c.execute(
                "INSERT INTO sync_state (device_id, status, last_attempt_at, last_success_at, \
                   last_digest, last_error, items_received, updated_at) \
                 VALUES (?1,'ok',?2,?2,?3,NULL,?4,?2) \
                 ON CONFLICT(device_id) DO UPDATE SET status='ok', last_attempt_at=?2, \
                   last_success_at=?2, last_digest=?3, last_error=NULL, \
                   items_received=sync_state.items_received + ?4, updated_at=?2",
                params![device_id, at, digest, items],
            )
            .map_err(se)?;
            Ok(())
        })
    }

    /// Keeps `last_success_at` / `last_digest`: the last-known data is still
    /// what we show, only the error is recorded.
    pub fn record_sync_error(&self, device_id: &str, error: &str, at: i64) -> Result<()> {
        self.with(|c| {
            c.execute(
                "INSERT INTO sync_state (device_id, status, last_attempt_at, last_error, updated_at) \
                 VALUES (?1,'error',?2,?3,?2) \
                 ON CONFLICT(device_id) DO UPDATE SET status='error', last_attempt_at=?2, \
                   last_error=?3, updated_at=?2",
                params![device_id, at, error],
            )
            .map_err(se)?;
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use daemonone_core::model::DeviceRow;

    #[test]
    fn error_keeps_last_success() {
        let db = Db::open_in_memory().unwrap();
        db.upsert_device(&DeviceRow {
            id: "p".into(),
            name: "p".into(),
            hostname: "".into(),
            os: "".into(),
            os_version: "".into(),
            arch: "".into(),
            ip_address: None,
            daemon_port: None,
            is_local: false,
            status: "online".into(),
            first_seen: 1,
            last_seen: 1,
            updated_at: 1,
        })
        .unwrap();
        db.begin_sync("p", 10).unwrap();
        assert_eq!(db.get_sync_state("p").unwrap().unwrap().status, "in_progress");
        db.record_sync_success("p", "abc", 5, 11).unwrap();
        db.record_sync_error("p", "connection refused", 20).unwrap();
        let s = db.get_sync_state("p").unwrap().unwrap();
        assert_eq!(s.status, "error");
        assert_eq!(s.last_success_at, Some(11));
        assert_eq!(s.last_digest.as_deref(), Some("abc"));
        assert_eq!(s.last_error.as_deref(), Some("connection refused"));
    }
}
