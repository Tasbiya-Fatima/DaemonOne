use daemonone_core::model::PeerRow;
use daemonone_core::time::now;
use daemonone_core::Result;
use rusqlite::{params, OptionalExtension, Row};

use crate::db::{se, Db};

const COLS: &str = "device_id, address, port, trusted, state, consecutive_failures, source, \
                    last_connected_at, last_disconnected_at";

fn map(r: &Row) -> rusqlite::Result<PeerRow> {
    Ok(PeerRow {
        device_id: r.get(0)?,
        address: r.get(1)?,
        port: r.get::<_, i64>(2)? as u16,
        trusted: r.get::<_, i64>(3)? != 0,
        state: r.get(4)?,
        consecutive_failures: r.get::<_, i64>(5)? as u32,
        source: r.get(6)?,
        last_connected_at: r.get(7)?,
        last_disconnected_at: r.get(8)?,
    })
}

impl Db {
    /// Register or update how to reach a peer. The device row must exist.
    /// Never changes the trust flag, so re-discovery cannot grant trust.
    pub fn upsert_peer(&self, device_id: &str, address: &str, port: u16, source: &str) -> Result<()> {
        let t = now();
        self.with(|c| {
            c.execute(
                "INSERT INTO peers (device_id, address, port, source, created_at, updated_at) \
                 VALUES (?1,?2,?3,?4,?5,?5) \
                 ON CONFLICT(device_id) DO UPDATE SET \
                   address=excluded.address, port=excluded.port, updated_at=excluded.updated_at",
                params![device_id, address, port as i64, source, t],
            )
            .map_err(se)?;
            Ok(())
        })
    }

    pub fn get_peer(&self, device_id: &str) -> Result<Option<PeerRow>> {
        self.with(|c| {
            c.query_row(
                &format!("SELECT {COLS} FROM peers WHERE device_id=?1"),
                [device_id],
                map,
            )
            .optional()
            .map_err(se)
        })
    }

    pub fn list_peers(&self) -> Result<Vec<PeerRow>> {
        self.with(|c| {
            let mut st = c
                .prepare(&format!("SELECT {COLS} FROM peers ORDER BY device_id"))
                .map_err(se)?;
            let rows = st.query_map([], map).map_err(se)?;
            rows.collect::<std::result::Result<Vec<_>, _>>().map_err(se)
        })
    }

    /// Add/remove a device from the trusted list. Creates placeholder device
    /// and peer rows if the device has not been seen yet.
    pub fn set_trust(&self, device_id: &str, trusted: bool) -> Result<()> {
        let t = now();
        self.with(|c| {
            let tx = c.transaction().map_err(se)?;
            tx.execute(
                "INSERT OR IGNORE INTO devices (id, name, status, first_seen, last_seen, updated_at) \
                 VALUES (?1, 'unknown', 'unknown', ?2, ?2, ?2)",
                params![device_id, t],
            )
            .map_err(se)?;
            tx.execute(
                "INSERT OR IGNORE INTO peers (device_id, created_at, updated_at) VALUES (?1,?2,?2)",
                params![device_id, t],
            )
            .map_err(se)?;
            tx.execute(
                "UPDATE peers SET trusted=?1, updated_at=?2 WHERE device_id=?3",
                params![trusted as i64, t, device_id],
            )
            .map_err(se)?;
            tx.commit().map_err(se)?;
            Ok(())
        })
    }

    pub fn is_trusted(&self, device_id: &str) -> Result<bool> {
        self.with(|c| {
            let v: Option<i64> = c
                .query_row("SELECT trusted FROM peers WHERE device_id=?1", [device_id], |r| r.get(0))
                .optional()
                .map_err(se)?;
            Ok(v.unwrap_or(0) != 0)
        })
    }

    /// Record a successful contact. Returns `true` if the peer was not
    /// already `connected` (i.e. first contact or a reconnection).
    pub fn mark_peer_online(&self, device_id: &str, at: i64) -> Result<bool> {
        self.with(|c| {
            let tx = c.transaction().map_err(se)?;
            let prev: Option<String> = tx
                .query_row("SELECT state FROM peers WHERE device_id=?1", [device_id], |r| r.get(0))
                .optional()
                .map_err(se)?;
            let transitioned = prev.as_deref() != Some("connected");
            tx.execute(
                "UPDATE peers SET state='connected', consecutive_failures=0, \
                 last_connected_at=CASE WHEN ?1 THEN ?2 ELSE COALESCE(last_connected_at, ?2) END, \
                 updated_at=?2 WHERE device_id=?3",
                params![transitioned, at, device_id],
            )
            .map_err(se)?;
            tx.execute(
                "UPDATE devices SET status='online', last_seen=?1, updated_at=?1 WHERE id=?2",
                params![at, device_id],
            )
            .map_err(se)?;
            tx.commit().map_err(se)?;
            Ok(transitioned)
        })
    }

    /// Record a failed contact. Once `threshold` consecutive failures are
    /// reached the peer becomes `disconnected` and its device `offline`.
    /// Returns `true` only on the transition itself.
    pub fn mark_peer_failure(&self, device_id: &str, threshold: u32, at: i64) -> Result<bool> {
        self.with(|c| {
            let tx = c.transaction().map_err(se)?;
            let row: Option<(i64, String)> = tx
                .query_row(
                    "SELECT consecutive_failures, state FROM peers WHERE device_id=?1",
                    [device_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
                .map_err(se)?;
            let Some((failures, state)) = row else {
                return Ok(false);
            };
            let failures = failures + 1;
            let went_offline = failures >= threshold as i64 && state != "disconnected";
            if went_offline {
                tx.execute(
                    "UPDATE peers SET consecutive_failures=?1, state='disconnected', \
                     last_disconnected_at=?2, updated_at=?2 WHERE device_id=?3",
                    params![failures, at, device_id],
                )
                .map_err(se)?;
                tx.execute(
                    "UPDATE devices SET status='offline', updated_at=?1 WHERE id=?2",
                    params![at, device_id],
                )
                .map_err(se)?;
            } else {
                tx.execute(
                    "UPDATE peers SET consecutive_failures=?1, updated_at=?2 WHERE device_id=?3",
                    params![failures, at, device_id],
                )
                .map_err(se)?;
            }
            tx.commit().map_err(se)?;
            Ok(went_offline)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use daemonone_core::model::DeviceRow;

    fn db_with(id: &str) -> Db {
        let db = Db::open_in_memory().unwrap();
        let d = DeviceRow {
            id: id.into(),
            name: "peer".into(),
            hostname: "".into(),
            os: "linux".into(),
            os_version: "".into(),
            arch: "".into(),
            ip_address: None,
            daemon_port: None,
            is_local: false,
            status: "unknown".into(),
            first_seen: 1,
            last_seen: 1,
            updated_at: 1,
        };
        db.upsert_device(&d).unwrap();
        db.upsert_peer(id, "10.0.0.2", 7878, "mdns").unwrap();
        db
    }

    #[test]
    fn online_offline_reconnect_cycle() {
        let db = db_with("p1");
        assert!(db.mark_peer_online("p1", 10).unwrap()); // first contact
        assert!(!db.mark_peer_online("p1", 11).unwrap()); // steady state
        assert!(!db.mark_peer_failure("p1", 3, 12).unwrap());
        assert!(!db.mark_peer_failure("p1", 3, 13).unwrap());
        assert!(db.mark_peer_failure("p1", 3, 14).unwrap()); // third strike
        assert_eq!(db.get_device("p1").unwrap().unwrap().status, "offline");
        assert_eq!(db.get_peer("p1").unwrap().unwrap().state, "disconnected");
        assert!(!db.mark_peer_failure("p1", 3, 15).unwrap()); // no repeat transition
        assert!(db.mark_peer_online("p1", 20).unwrap()); // reconnection
        assert_eq!(db.get_device("p1").unwrap().unwrap().status, "online");
    }

    #[test]
    fn success_resets_failure_counter() {
        let db = db_with("p1");
        db.mark_peer_online("p1", 1).unwrap();
        db.mark_peer_failure("p1", 3, 2).unwrap();
        db.mark_peer_failure("p1", 3, 3).unwrap();
        db.mark_peer_online("p1", 4).unwrap();
        assert!(!db.mark_peer_failure("p1", 3, 5).unwrap());
        assert_eq!(db.get_peer("p1").unwrap().unwrap().consecutive_failures, 1);
    }

    #[test]
    fn trust_creates_placeholder_and_rediscovery_keeps_it() {
        let db = Db::open_in_memory().unwrap();
        assert!(!db.is_trusted("zz").unwrap());
        db.set_trust("zz", true).unwrap();
        assert!(db.is_trusted("zz").unwrap());
        db.upsert_peer("zz", "1.2.3.4", 1, "mdns").unwrap();
        assert!(db.is_trusted("zz").unwrap());
        db.set_trust("zz", false).unwrap();
        assert!(!db.is_trusted("zz").unwrap());
    }
}
