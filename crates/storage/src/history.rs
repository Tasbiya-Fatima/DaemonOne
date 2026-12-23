use daemonone_core::model::HistoryRow;
use daemonone_core::Result;
use rusqlite::params;

use crate::db::{se, Db};

impl Db {
    /// Record one task execution (or rejected attempt). `row.id` is ignored.
    pub fn insert_history(&self, row: &HistoryRow) -> Result<i64> {
        self.with(|c| {
            c.execute(
                "INSERT INTO task_execution_history \
                 (task_id, target_device_id, requester_device_id, direction, project, flags, \
                  status, exit_code, output, duration_ms, started_at, finished_at) \
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
                params![
                    row.task_id,
                    row.target_device_id,
                    row.requester_device_id,
                    row.direction,
                    row.project,
                    row.flags,
                    row.status,
                    row.exit_code,
                    row.output,
                    row.duration_ms,
                    row.started_at,
                    row.finished_at
                ],
            )
            .map_err(se)?;
            Ok(c.last_insert_rowid())
        })
    }

    /// Newest first.
    pub fn list_history(&self, limit: usize) -> Result<Vec<HistoryRow>> {
        self.with(|c| {
            let mut st = c
                .prepare(
                    "SELECT id, task_id, target_device_id, requester_device_id, direction, project, \
                     flags, status, exit_code, output, duration_ms, started_at, finished_at \
                     FROM task_execution_history ORDER BY started_at DESC, id DESC LIMIT ?1",
                )
                .map_err(se)?;
            let rows = st
                .query_map([limit as i64], |r| {
                    Ok(HistoryRow {
                        id: r.get(0)?,
                        task_id: r.get(1)?,
                        target_device_id: r.get(2)?,
                        requester_device_id: r.get(3)?,
                        direction: r.get(4)?,
                        project: r.get(5)?,
                        flags: r.get(6)?,
                        status: r.get(7)?,
                        exit_code: r.get(8)?,
                        output: r.get(9)?,
                        duration_ms: r.get(10)?,
                        started_at: r.get(11)?,
                        finished_at: r.get(12)?,
                    })
                })
                .map_err(se)?;
            rows.collect::<std::result::Result<Vec<_>, _>>().map_err(se)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use daemonone_core::model::DeviceRow;

    #[test]
    fn history_status_constraint_and_order() {
        let db = Db::open_in_memory().unwrap();
        db.upsert_device(&DeviceRow {
            id: "me".into(),
            name: "me".into(),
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
        let mk = |status: &str, at: i64| HistoryRow {
            id: 0,
            task_id: "cargo-test".into(),
            target_device_id: "me".into(),
            requester_device_id: "other".into(),
            direction: "incoming".into(),
            project: None,
            flags: "[]".into(),
            status: status.into(),
            exit_code: Some(0),
            output: "ok".into(),
            duration_ms: 5,
            started_at: at,
            finished_at: at,
        };
        db.insert_history(&mk("completed", 1)).unwrap();
        db.insert_history(&mk("rejected", 2)).unwrap();
        assert!(db.insert_history(&mk("bogus", 3)).is_err());
        let h = db.list_history(10).unwrap();
        assert_eq!(h.len(), 2);
        assert_eq!(h[0].status, "rejected");
    }
}
