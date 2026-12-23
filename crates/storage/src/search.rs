//! Cross-device search over the local registry (which contains the
//! last-known metadata of every synchronised peer).

use daemonone_core::model::{SearchHit, SearchQuery};
use daemonone_core::Result;
use rusqlite::params_from_iter;

use crate::db::{se, Db};

fn escape_like(s: &str) -> String {
    s.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")
}

const COMMON: &str = "d.id AS device_id, d.name AS device_name, d.status AS device_status";

impl Db {
    /// Every whitespace-separated term must match (case-insensitively) the
    /// searchable text of an item. Online devices are listed first.
    pub fn search(&self, q: &SearchQuery) -> Result<Vec<SearchHit>> {
        let terms: Vec<String> = q
            .text
            .split_whitespace()
            .map(|t| format!("%{}%", escape_like(t)))
            .collect();
        let wants = |k: &str| q.kinds.is_empty() || q.kinds.iter().any(|x| x.eq_ignore_ascii_case(k));

        let mut parts: Vec<String> = vec![];
        let mut params: Vec<String> = vec![];

        let mut add = |select_from: String, hay: &str| {
            let mut sql = format!("{select_from} WHERE 1=1");
            for t in &terms {
                sql.push_str(&format!(" AND ({hay}) LIKE ? ESCAPE '\\'"));
                params.push(t.clone());
            }
            if let Some(dev) = &q.device {
                sql.push_str(" AND (d.id LIKE ? ESCAPE '\\' OR d.name = ? COLLATE NOCASE)");
                params.push(format!("{}%", escape_like(&dev.to_ascii_lowercase())));
                params.push(dev.clone());
            }
            parts.push(sql);
        };

        if wants("project") {
            add(
                format!(
                    "SELECT 'project' AS kind, p.name AS name, p.path AS location, \
                     COALESCE(p.branch,'') AS detail, p.updated_at AS updated_at, {COMMON} \
                     FROM projects p JOIN devices d ON d.id = p.device_id"
                ),
                "p.name||' '||p.path||' '||COALESCE(p.branch,'')||' '||COALESCE(p.remote_url,'')||' '||COALESCE(p.workspace,'')",
            );
        }
        if wants("service") {
            add(
                format!(
                    "SELECT 'service' AS kind, s.name AS name, \
                     CASE WHEN s.port IS NULL THEN s.source \
                          ELSE COALESCE(d.ip_address,'localhost')||':'||s.port END AS location, \
                     s.kind||' / '||s.status||CASE WHEN s.detail='' THEN '' ELSE ' / '||s.detail END AS detail, \
                     s.updated_at AS updated_at, {COMMON} \
                     FROM services s JOIN devices d ON d.id = s.device_id"
                ),
                "s.name||' '||s.kind||' '||s.detail||' '||COALESCE(s.port,'')",
            );
        }
        if wants("file") {
            add(
                format!(
                    "SELECT 'file' AS kind, f.name AS name, f.path AS location, \
                     CASE WHEN f.is_dir=1 THEN 'directory' ELSE f.size_bytes||' bytes' END AS detail, \
                     f.updated_at AS updated_at, {COMMON} \
                     FROM files_metadata f JOIN devices d ON d.id = f.device_id"
                ),
                "f.name||' '||f.path",
            );
        }
        if wants("device") {
            add(
                format!(
                    "SELECT 'device' AS kind, d.name AS name, COALESCE(d.ip_address,'') AS location, \
                     d.os||' '||d.os_version AS detail, d.updated_at AS updated_at, {COMMON} \
                     FROM devices d"
                ),
                "d.name||' '||d.hostname||' '||d.os||' '||COALESCE(d.ip_address,'')",
            );
        }
        if wants("task") {
            add(
                format!(
                    "SELECT 'task' AS kind, t.task_id AS name, 'approved task' AS location, \
                     t.command_line AS detail, t.updated_at AS updated_at, {COMMON} \
                     FROM approved_tasks t JOIN devices d ON d.id = t.device_id"
                ),
                "t.task_id||' '||t.description||' '||t.command_line",
            );
        }
        if parts.is_empty() {
            return Ok(vec![]);
        }

        let limit = if q.limit == 0 { 50 } else { q.limit.min(1000) };
        let sql = format!(
            "SELECT kind, name, location, detail, updated_at, device_id, device_name, device_status \
             FROM ({}) ORDER BY (device_status='online') DESC, kind, name LIMIT {}",
            parts.join(" UNION ALL "),
            limit
        );

        self.with(|c| {
            let mut st = c.prepare(&sql).map_err(se)?;
            let rows = st
                .query_map(params_from_iter(params.iter()), |r| {
                    Ok(SearchHit {
                        kind: r.get(0)?,
                        name: r.get(1)?,
                        location: r.get(2)?,
                        detail: r.get(3)?,
                        updated_at: r.get(4)?,
                        device_id: r.get(5)?,
                        device_name: r.get(6)?,
                        status: r.get(7)?,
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
    use daemonone_core::model::{DeviceRow, ProjectMeta, RegistryData, ServiceMeta};

    fn dev(id: &str, name: &str, local: bool) -> DeviceRow {
        DeviceRow {
            id: id.into(),
            name: name.into(),
            hostname: format!("{name}.lan"),
            os: "linux".into(),
            os_version: "".into(),
            arch: "".into(),
            ip_address: Some("192.168.1.20".into()),
            daemon_port: None,
            is_local: local,
            status: "online".into(),
            first_seen: 1,
            last_seen: 1,
            updated_at: 1,
        }
    }

    fn seeded() -> Db {
        let db = Db::open_in_memory().unwrap();
        db.upsert_device(&dev("aaaa", "laptop", true)).unwrap();
        db.upsert_device(&dev("bbbb", "desktop", false)).unwrap();
        db.apply_registry(
            "aaaa",
            &RegistryData {
                projects: vec![ProjectMeta { name: "DaemonONE".into(), path: "/home/u/daemonone".into(), branch: Some("main".into()), updated_at: 7, ..Default::default() }],
                ..Default::default()
            },
        )
        .unwrap();
        db.apply_registry(
            "bbbb",
            &RegistryData {
                services: vec![ServiceMeta { name: "PostgreSQL".into(), kind: "database".into(), source: "port".into(), port: Some(5432), status: "running".into(), detail: "".into(), updated_at: 9 }],
                projects: vec![ProjectMeta { name: "billing".into(), path: "/srv/billing".into(), updated_at: 9, ..Default::default() }],
                ..Default::default()
            },
        )
        .unwrap();
        db
    }

    #[test]
    fn finds_service_with_host_and_location() {
        let db = seeded();
        let hits = db.search(&SearchQuery { text: "postgresql".into(), ..Default::default() }).unwrap();
        assert_eq!(hits.len(), 1);
        let h = &hits[0];
        assert_eq!(h.kind, "service");
        assert_eq!(h.device_name, "desktop");
        assert_eq!(h.location, "192.168.1.20:5432");
        assert_eq!(h.status, "online");
        assert_eq!(h.updated_at, 9);
    }

    #[test]
    fn offline_device_results_are_still_returned_and_marked() {
        let db = seeded();
        db.set_device_status("bbbb", "offline", None).unwrap();
        let hits = db.search(&SearchQuery { text: "billing".into(), ..Default::default() }).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].status, "offline");
    }

    #[test]
    fn kind_and_device_filters() {
        let db = seeded();
        let only_projects = db
            .search(&SearchQuery { text: "".into(), kinds: vec!["project".into()], ..Default::default() })
            .unwrap();
        assert_eq!(only_projects.len(), 2);
        let on_desktop = db
            .search(&SearchQuery { text: "".into(), kinds: vec!["project".into()], device: Some("Desktop".into()), ..Default::default() })
            .unwrap();
        assert_eq!(on_desktop.len(), 1);
        assert_eq!(on_desktop[0].name, "billing");
    }

    #[test]
    fn multiple_terms_are_anded_and_wildcards_are_literal() {
        let db = seeded();
        assert_eq!(db.search(&SearchQuery { text: "daemonone main".into(), kinds: vec!["project".into()], ..Default::default() }).unwrap().len(), 1);
        assert!(db.search(&SearchQuery { text: "daemonone nomatch".into(), ..Default::default() }).unwrap().is_empty());
        assert!(db.search(&SearchQuery { text: "%".into(), ..Default::default() }).unwrap().is_empty());
    }
}
