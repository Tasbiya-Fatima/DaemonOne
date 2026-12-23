use daemonone_core::model::DeviceRow;
use daemonone_core::time::now;
use daemonone_core::Result;
use rusqlite::{params, OptionalExtension, Row};

use crate::db::{se, Db};

const COLS: &str = "id, name, hostname, os, os_version, arch, ip_address, daemon_port, \
                    is_local, status, first_seen, last_seen, updated_at";

fn map(r: &Row) -> rusqlite::Result<DeviceRow> {
    Ok(DeviceRow {
        id: r.get(0)?,
        name: r.get(1)?,
        hostname: r.get(2)?,
        os: r.get(3)?,
        os_version: r.get(4)?,
        arch: r.get(5)?,
        ip_address: r.get(6)?,
        daemon_port: r.get::<_, Option<i64>>(7)?.map(|p| p as u16),
        is_local: r.get::<_, i64>(8)? != 0,
        status: r.get(9)?,
        first_seen: r.get(10)?,
        last_seen: r.get(11)?,
        updated_at: r.get(12)?,
    })
}

impl Db {
    /// Insert a device or refresh its identity fields. Status, first_seen and
    /// last_seen of an existing row are left alone (use `set_device_status`).
    pub fn upsert_device(&self, d: &DeviceRow) -> Result<()> {
        self.with(|c| {
            c.execute(
                "INSERT INTO devices (id, name, hostname, os, os_version, arch, ip_address, \
                 daemon_port, is_local, status, first_seen, last_seen, updated_at) \
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13) \
                 ON CONFLICT(id) DO UPDATE SET \
                   name=excluded.name, hostname=excluded.hostname, os=excluded.os, \
                   os_version=excluded.os_version, arch=excluded.arch, \
                   ip_address=COALESCE(excluded.ip_address, devices.ip_address), \
                   daemon_port=COALESCE(excluded.daemon_port, devices.daemon_port), \
                   is_local=MAX(devices.is_local, excluded.is_local), \
                   updated_at=excluded.updated_at",
                params![
                    d.id,
                    d.name,
                    d.hostname,
                    d.os,
                    d.os_version,
                    d.arch,
                    d.ip_address,
                    d.daemon_port.map(|p| p as i64),
                    d.is_local as i64,
                    d.status,
                    d.first_seen,
                    d.last_seen,
                    d.updated_at
                ],
            )
            .map_err(se)?;
            Ok(())
        })
    }

    /// Register `d` as THE local device (online). Any previously local row
    /// with a different id (e.g. after the key file was regenerated) is
    /// demoted to an ordinary, unknown-status device.
    pub fn register_local_device(&self, d: &DeviceRow) -> Result<()> {
        self.with(|c| {
            let tx = c.transaction().map_err(se)?;
            tx.execute(
                "UPDATE devices SET is_local=0, status='unknown' WHERE is_local=1 AND id<>?1",
                [&d.id],
            )
            .map_err(se)?;
            tx.execute(
                "INSERT INTO devices (id, name, hostname, os, os_version, arch, ip_address, \
                 daemon_port, is_local, status, first_seen, last_seen, updated_at) \
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,1,'online',?9,?9,?9) \
                 ON CONFLICT(id) DO UPDATE SET \
                   name=excluded.name, hostname=excluded.hostname, os=excluded.os, \
                   os_version=excluded.os_version, arch=excluded.arch, \
                   ip_address=COALESCE(excluded.ip_address, devices.ip_address), \
                   daemon_port=COALESCE(excluded.daemon_port, devices.daemon_port), \
                   is_local=1, status='online', last_seen=excluded.last_seen, \
                   updated_at=excluded.updated_at",
                params![
                    d.id,
                    d.name,
                    d.hostname,
                    d.os,
                    d.os_version,
                    d.arch,
                    d.ip_address,
                    d.daemon_port.map(|p| p as i64),
                    d.updated_at
                ],
            )
            .map_err(se)?;
            tx.commit().map_err(se)
        })
    }

    pub fn get_device(&self, id: &str) -> Result<Option<DeviceRow>> {
        self.with(|c| {
            c.query_row(&format!("SELECT {COLS} FROM devices WHERE id=?1"), [id], map)
                .optional()
                .map_err(se)
        })
    }

    pub fn local_device(&self) -> Result<Option<DeviceRow>> {
        self.with(|c| {
            c.query_row(&format!("SELECT {COLS} FROM devices WHERE is_local=1"), [], map)
                .optional()
                .map_err(se)
        })
    }

    pub fn list_devices(&self) -> Result<Vec<DeviceRow>> {
        self.with(|c| {
            let mut st = c
                .prepare(&format!("SELECT {COLS} FROM devices ORDER BY is_local DESC, name, id"))
                .map_err(se)?;
            let rows = st.query_map([], map).map_err(se)?;
            rows.collect::<std::result::Result<Vec<_>, _>>().map_err(se)
        })
    }

    /// Devices whose id starts with `prefix` (hex only).
    pub fn find_devices_by_prefix(&self, prefix: &str) -> Result<Vec<DeviceRow>> {
        let pattern = format!("{}%", prefix.to_ascii_lowercase());
        self.with(|c| {
            let mut st = c
                .prepare(&format!("SELECT {COLS} FROM devices WHERE id LIKE ?1 ORDER BY id"))
                .map_err(se)?;
            let rows = st.query_map([pattern], map).map_err(se)?;
            rows.collect::<std::result::Result<Vec<_>, _>>().map_err(se)
        })
    }

    pub fn set_device_status(&self, id: &str, status: &str, last_seen: Option<i64>) -> Result<()> {
        let t = now();
        self.with(|c| {
            c.execute(
                "UPDATE devices SET status=?1, last_seen=COALESCE(?2, last_seen), updated_at=?3 \
                 WHERE id=?4",
                params![status, last_seen, t, id],
            )
            .map_err(se)?;
            Ok(())
        })
    }

    /// At daemon start nothing about remote devices has been verified yet.
    pub fn mark_remote_devices_unknown(&self) -> Result<()> {
        let t = now();
        self.with(|c| {
            c.execute(
                "UPDATE devices SET status='unknown', updated_at=?1 \
                 WHERE is_local=0 AND status='online'",
                [t],
            )
            .map_err(se)?;
            c.execute(
                "UPDATE peers SET state='discovered', updated_at=?1 WHERE state='connected'",
                [t],
            )
            .map_err(se)?;
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn dev(id: &str, name: &str, local: bool) -> DeviceRow {
        DeviceRow {
            id: id.into(),
            name: name.into(),
            hostname: format!("{name}.lan"),
            os: "linux".into(),
            os_version: "1".into(),
            arch: "x86_64".into(),
            ip_address: Some("192.168.1.10".into()),
            daemon_port: Some(7878),
            is_local: local,
            status: "online".into(),
            first_seen: 100,
            last_seen: 100,
            updated_at: 100,
        }
    }

    #[test]
    fn upsert_does_not_duplicate_and_keeps_status() {
        let db = Db::open_in_memory().unwrap();
        db.upsert_device(&dev("aa", "laptop", false)).unwrap();
        db.set_device_status("aa", "offline", None).unwrap();
        let mut again = dev("aa", "renamed", false);
        again.status = "online".into();
        db.upsert_device(&again).unwrap();
        let all = db.list_devices().unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].name, "renamed");
        assert_eq!(all[0].status, "offline");
    }

    #[test]
    fn only_one_local_device_allowed() {
        let db = Db::open_in_memory().unwrap();
        db.upsert_device(&dev("aa", "one", true)).unwrap();
        assert!(db.upsert_device(&dev("bb", "two", true)).is_err());
        assert_eq!(db.local_device().unwrap().unwrap().id, "aa");
    }

    #[test]
    fn registering_a_new_local_identity_demotes_the_old_one() {
        let db = Db::open_in_memory().unwrap();
        db.register_local_device(&dev("old", "me", true)).unwrap();
        db.register_local_device(&dev("new", "me", true)).unwrap();
        assert_eq!(db.local_device().unwrap().unwrap().id, "new");
        let old = db.get_device("old").unwrap().unwrap();
        assert!(!old.is_local);
        assert_eq!(old.status, "unknown");
    }

    #[test]
    fn prefix_lookup() {
        let db = Db::open_in_memory().unwrap();
        db.upsert_device(&dev("abcdef", "x", false)).unwrap();
        db.upsert_device(&dev("abff00", "y", false)).unwrap();
        assert_eq!(db.find_devices_by_prefix("abc").unwrap().len(), 1);
        assert_eq!(db.find_devices_by_prefix("ab").unwrap().len(), 2);
    }
}
