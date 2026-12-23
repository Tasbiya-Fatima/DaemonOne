use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use daemonone_core::{Error, Result};
use rusqlite::Connection;

use crate::schema::SCHEMA_V1;

pub(crate) fn se(e: rusqlite::Error) -> Error {
    Error::Storage(e.to_string())
}

/// Cloneable handle to the device-local SQLite database.
#[derive(Clone)]
pub struct Db {
    conn: Arc<Mutex<Connection>>,
}

impl Db {
    /// Open (creating if needed) the database file and migrate it.
    pub fn open(path: &Path) -> Result<Db> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        Self::init(Connection::open(path).map_err(se)?)
    }

    pub fn open_in_memory() -> Result<Db> {
        Self::init(Connection::open_in_memory().map_err(se)?)
    }

    fn init(conn: Connection) -> Result<Db> {
        conn.busy_timeout(Duration::from_secs(5)).map_err(se)?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON; PRAGMA synchronous=NORMAL;",
        )
        .map_err(se)?;
        let db = Db { conn: Arc::new(Mutex::new(conn)) };
        db.migrate()?;
        Ok(db)
    }

    /// Run `f` with exclusive access to the connection. Never hold this
    /// across an `.await`.
    pub fn with<T>(&self, f: impl FnOnce(&mut Connection) -> Result<T>) -> Result<T> {
        let mut guard = self
            .conn
            .lock()
            .map_err(|_| Error::Storage("database mutex poisoned".into()))?;
        f(&mut *guard)
    }

    fn migrate(&self) -> Result<()> {
        self.with(|c| {
            let v: i64 = c
                .query_row("PRAGMA user_version", [], |r| r.get(0))
                .map_err(se)?;
            if v < 1 {
                let tx = c.transaction().map_err(se)?;
                tx.execute_batch(SCHEMA_V1).map_err(se)?;
                tx.execute_batch("PRAGMA user_version = 1").map_err(se)?;
                tx.commit().map_err(se)?;
            }
            Ok(())
        })
    }

    /// Schema version, mostly for diagnostics/tests.
    pub fn schema_version(&self) -> Result<i64> {
        self.with(|c| c.query_row("PRAGMA user_version", [], |r| r.get(0)).map_err(se))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creates_all_tables() {
        let db = Db::open_in_memory().unwrap();
        assert_eq!(db.schema_version().unwrap(), 1);
        let names: Vec<String> = db
            .with(|c| {
                let mut st = c
                    .prepare("SELECT name FROM sqlite_master WHERE type='table' ORDER BY name")
                    .map_err(se)?;
                let rows = st.query_map([], |r| r.get::<_, String>(0)).map_err(se)?;
                rows.collect::<std::result::Result<Vec<_>, _>>().map_err(se)
            })
            .unwrap();
        for t in [
            "devices",
            "peers",
            "files_metadata",
            "projects",
            "services",
            "resource_metrics",
            "approved_tasks",
            "sync_state",
            "task_execution_history",
        ] {
            assert!(names.iter().any(|n| n == t), "missing table {t}");
        }
    }

    #[test]
    fn migration_is_idempotent_on_reopen() {
        let dir = std::env::temp_dir().join(format!("daemonone-db-{}", std::process::id()));
        let path = dir.join("t.db");
        {
            Db::open(&path).unwrap();
        }
        let db = Db::open(&path).unwrap();
        assert_eq!(db.schema_version().unwrap(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }
}
