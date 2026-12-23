//! Repositories for the project / service / data / execution layers.
//!
//! "Replace" semantics: the registry of one device is replaced as a whole
//! inside a single transaction, which reconciles additions, changes and
//! deletions atomically (readers never see a half-applied update).

use daemonone_core::model::{
    FileMeta, Hosted, ProjectMeta, RegistryData, ServiceMeta, TaskDef,
};
use daemonone_core::time::now;
use daemonone_core::Result;
use rusqlite::{params, Connection};

use crate::db::{se, Db};

fn json_vec(s: String) -> Vec<String> {
    serde_json::from_str(&s).unwrap_or_default()
}

fn replace_projects_conn(c: &Connection, device_id: &str, items: &[ProjectMeta]) -> Result<()> {
    c.execute("DELETE FROM projects WHERE device_id=?1", [device_id]).map_err(se)?;
    let mut st = c
        .prepare(
            "INSERT OR REPLACE INTO projects \
             (device_id, name, path, branch, remote_url, workspace, build_targets, updated_at) \
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
        )
        .map_err(se)?;
    for p in items {
        st.execute(params![
            device_id,
            p.name,
            p.path,
            p.branch,
            p.remote_url,
            p.workspace,
            serde_json::to_string(&p.build_targets)?,
            p.updated_at
        ])
        .map_err(se)?;
    }
    Ok(())
}

fn replace_services_conn(c: &Connection, device_id: &str, items: &[ServiceMeta]) -> Result<()> {
    c.execute("DELETE FROM services WHERE device_id=?1", [device_id]).map_err(se)?;
    let mut st = c
        .prepare(
            "INSERT OR REPLACE INTO services \
             (device_id, name, kind, source, port, status, detail, updated_at) \
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
        )
        .map_err(se)?;
    for s in items {
        st.execute(params![
            device_id,
            s.name,
            s.kind,
            s.source,
            s.port.map(|p| p as i64),
            s.status,
            s.detail,
            s.updated_at
        ])
        .map_err(se)?;
    }
    Ok(())
}

fn replace_files_conn(c: &Connection, device_id: &str, items: &[FileMeta]) -> Result<()> {
    c.execute("DELETE FROM files_metadata WHERE device_id=?1", [device_id]).map_err(se)?;
    let mut st = c
        .prepare(
            "INSERT OR REPLACE INTO files_metadata \
             (device_id, path, name, is_dir, size_bytes, modified_at, updated_at) \
             VALUES (?1,?2,?3,?4,?5,?6,?7)",
        )
        .map_err(se)?;
    for f in items {
        st.execute(params![
            device_id,
            f.path,
            f.name,
            f.is_dir as i64,
            f.size_bytes as i64,
            f.modified_at,
            f.updated_at
        ])
        .map_err(se)?;
    }
    Ok(())
}

fn replace_tasks_conn(c: &Connection, device_id: &str, items: &[TaskDef]) -> Result<()> {
    let t = now();
    c.execute("DELETE FROM approved_tasks WHERE device_id=?1", [device_id]).map_err(se)?;
    let mut st = c
        .prepare(
            "INSERT OR REPLACE INTO approved_tasks \
             (device_id, task_id, description, command_line, requires_project, allowed_flags, \
              timeout_secs, updated_at) VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
        )
        .map_err(se)?;
    for d in items {
        st.execute(params![
            device_id,
            d.id,
            d.description,
            d.command_line(),
            d.requires_project as i64,
            serde_json::to_string(&d.allowed_flags)?,
            d.timeout_secs.max(1) as i64,
            t
        ])
        .map_err(se)?;
    }
    Ok(())
}

impl Db {
    pub fn replace_projects(&self, device_id: &str, items: &[ProjectMeta]) -> Result<()> {
        self.with(|c| {
            let tx = c.transaction().map_err(se)?;
            replace_projects_conn(&tx, device_id, items)?;
            tx.commit().map_err(se)
        })
    }

    pub fn replace_services(&self, device_id: &str, items: &[ServiceMeta]) -> Result<()> {
        self.with(|c| {
            let tx = c.transaction().map_err(se)?;
            replace_services_conn(&tx, device_id, items)?;
            tx.commit().map_err(se)
        })
    }

    pub fn replace_files(&self, device_id: &str, items: &[FileMeta]) -> Result<()> {
        self.with(|c| {
            let tx = c.transaction().map_err(se)?;
            replace_files_conn(&tx, device_id, items)?;
            tx.commit().map_err(se)
        })
    }

    pub fn replace_tasks(&self, device_id: &str, items: &[TaskDef]) -> Result<()> {
        self.with(|c| {
            let tx = c.transaction().map_err(se)?;
            replace_tasks_conn(&tx, device_id, items)?;
            tx.commit().map_err(se)
        })
    }

    /// Replace all four registry layers of `device_id` in ONE transaction.
    /// Returns the number of items written.
    pub fn apply_registry(&self, device_id: &str, data: &RegistryData) -> Result<usize> {
        self.with(|c| {
            let tx = c.transaction().map_err(se)?;
            replace_projects_conn(&tx, device_id, &data.projects)?;
            replace_services_conn(&tx, device_id, &data.services)?;
            replace_files_conn(&tx, device_id, &data.files)?;
            replace_tasks_conn(&tx, device_id, &data.tasks)?;
            tx.commit().map_err(se)?;
            Ok(data.projects.len() + data.services.len() + data.files.len() + data.tasks.len())
        })
    }

    /// Projects of all devices (or one), joined with host availability.
    pub fn projects(&self, device_id: Option<&str>) -> Result<Vec<Hosted<ProjectMeta>>> {
        self.with(|c| {
            let mut st = c
                .prepare(
                    "SELECT d.id, d.name, d.status, p.name, p.path, p.branch, p.remote_url, \
                     p.workspace, p.build_targets, p.updated_at \
                     FROM projects p JOIN devices d ON d.id = p.device_id \
                     WHERE (?1 IS NULL OR p.device_id = ?1) \
                     ORDER BY d.is_local DESC, d.name, p.name, p.path",
                )
                .map_err(se)?;
            let rows = st
                .query_map([device_id], |r| {
                    Ok(Hosted {
                        device_id: r.get(0)?,
                        device_name: r.get(1)?,
                        device_status: r.get(2)?,
                        item: ProjectMeta {
                            name: r.get(3)?,
                            path: r.get(4)?,
                            branch: r.get(5)?,
                            remote_url: r.get(6)?,
                            workspace: r.get(7)?,
                            build_targets: json_vec(r.get(8)?),
                            updated_at: r.get(9)?,
                        },
                    })
                })
                .map_err(se)?;
            rows.collect::<std::result::Result<Vec<_>, _>>().map_err(se)
        })
    }

    pub fn services(&self, device_id: Option<&str>) -> Result<Vec<Hosted<ServiceMeta>>> {
        self.with(|c| {
            let mut st = c
                .prepare(
                    "SELECT d.id, d.name, d.status, s.name, s.kind, s.source, s.port, s.status, \
                     s.detail, s.updated_at \
                     FROM services s JOIN devices d ON d.id = s.device_id \
                     WHERE (?1 IS NULL OR s.device_id = ?1) \
                     ORDER BY d.is_local DESC, d.name, s.source, s.name",
                )
                .map_err(se)?;
            let rows = st
                .query_map([device_id], |r| {
                    Ok(Hosted {
                        device_id: r.get(0)?,
                        device_name: r.get(1)?,
                        device_status: r.get(2)?,
                        item: ServiceMeta {
                            name: r.get(3)?,
                            kind: r.get(4)?,
                            source: r.get(5)?,
                            port: r.get::<_, Option<i64>>(6)?.map(|p| p as u16),
                            status: r.get(7)?,
                            detail: r.get(8)?,
                            updated_at: r.get(9)?,
                        },
                    })
                })
                .map_err(se)?;
            rows.collect::<std::result::Result<Vec<_>, _>>().map_err(se)
        })
    }

    pub fn files_of(&self, device_id: &str) -> Result<Vec<FileMeta>> {
        self.with(|c| {
            let mut st = c
                .prepare(
                    "SELECT path, name, is_dir, size_bytes, modified_at, updated_at \
                     FROM files_metadata WHERE device_id=?1 ORDER BY path",
                )
                .map_err(se)?;
            let rows = st
                .query_map([device_id], |r| {
                    Ok(FileMeta {
                        path: r.get(0)?,
                        name: r.get(1)?,
                        is_dir: r.get::<_, i64>(2)? != 0,
                        size_bytes: r.get::<_, i64>(3)? as u64,
                        modified_at: r.get(4)?,
                        updated_at: r.get(5)?,
                    })
                })
                .map_err(se)?;
            rows.collect::<std::result::Result<Vec<_>, _>>().map_err(se)
        })
    }

    pub fn count_files(&self, device_id: &str) -> Result<i64> {
        self.with(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM files_metadata WHERE device_id=?1",
                [device_id],
                |r| r.get(0),
            )
            .map_err(se)
        })
    }

    /// Allow-listed tasks as stored for each device (execution layer view).
    pub fn tasks(&self, device_id: Option<&str>) -> Result<Vec<Hosted<TaskDef>>> {
        self.with(|c| {
            let mut st = c
                .prepare(
                    "SELECT d.id, d.name, d.status, t.task_id, t.description, t.command_line, \
                     t.requires_project, t.allowed_flags, t.timeout_secs \
                     FROM approved_tasks t JOIN devices d ON d.id = t.device_id \
                     WHERE (?1 IS NULL OR t.device_id = ?1) \
                     ORDER BY d.is_local DESC, d.name, t.task_id",
                )
                .map_err(se)?;
            let rows = st
                .query_map([device_id], |r| {
                    let cmd: String = r.get(5)?;
                    let mut parts = cmd.split_whitespace().map(|s| s.to_string());
                    let program = parts.next().unwrap_or_default();
                    Ok(Hosted {
                        device_id: r.get(0)?,
                        device_name: r.get(1)?,
                        device_status: r.get(2)?,
                        item: TaskDef {
                            id: r.get(3)?,
                            description: r.get(4)?,
                            program,
                            args: parts.collect(),
                            requires_project: r.get::<_, i64>(6)? != 0,
                            requires_files_any: vec![],
                            allowed_flags: json_vec(r.get(7)?),
                            timeout_secs: r.get::<_, i64>(8)? as u64,
                        },
                    })
                })
                .map_err(se)?;
            rows.collect::<std::result::Result<Vec<_>, _>>().map_err(se)
        })
    }

    /// Everything that is synchronised for `device_id`, in deterministic order
    /// (so that `RegistryData::digest` is stable).
    pub fn registry_data(&self, device_id: &str) -> Result<RegistryData> {
        let mut projects: Vec<ProjectMeta> =
            self.projects(Some(device_id))?.into_iter().map(|h| h.item).collect();
        projects.sort_by(|a, b| a.path.cmp(&b.path));
        let mut services: Vec<ServiceMeta> =
            self.services(Some(device_id))?.into_iter().map(|h| h.item).collect();
        services.sort_by(|a, b| (&a.source, &a.name).cmp(&(&b.source, &b.name)));
        let files = self.files_of(device_id)?;
        let mut tasks: Vec<TaskDef> =
            self.tasks(Some(device_id))?.into_iter().map(|h| h.item).collect();
        tasks.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(RegistryData { projects, services, files, tasks })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use daemonone_core::model::DeviceRow;

    fn add_dev(db: &Db, id: &str) {
        db.upsert_device(&DeviceRow {
            id: id.into(),
            name: id.into(),
            hostname: "".into(),
            os: "linux".into(),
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
    }

    fn project(name: &str, path: &str) -> ProjectMeta {
        ProjectMeta {
            name: name.into(),
            path: path.into(),
            branch: Some("main".into()),
            build_targets: vec!["cargo build".into()],
            updated_at: 5,
            ..Default::default()
        }
    }

    #[test]
    fn replace_reconciles_additions_changes_and_deletions() {
        let db = Db::open_in_memory().unwrap();
        add_dev(&db, "d1");
        db.replace_projects("d1", &[project("a", "/a"), project("b", "/b")]).unwrap();
        assert_eq!(db.projects(Some("d1")).unwrap().len(), 2);
        // b removed, a changed, c added
        let mut a2 = project("a", "/a");
        a2.branch = Some("dev".into());
        db.replace_projects("d1", &[a2, project("c", "/c")]).unwrap();
        let list = db.projects(Some("d1")).unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list.iter().find(|h| h.item.name == "a").unwrap().item.branch.as_deref(), Some("dev"));
        assert!(list.iter().all(|h| h.item.name != "b"));
    }

    #[test]
    fn replace_is_scoped_per_device() {
        let db = Db::open_in_memory().unwrap();
        add_dev(&db, "d1");
        add_dev(&db, "d2");
        db.replace_projects("d1", &[project("a", "/a")]).unwrap();
        db.replace_projects("d2", &[project("z", "/z")]).unwrap();
        db.replace_projects("d1", &[]).unwrap();
        assert_eq!(db.projects(None).unwrap().len(), 1);
    }

    #[test]
    fn registry_roundtrip_and_stable_digest() {
        let db = Db::open_in_memory().unwrap();
        add_dev(&db, "d1");
        let data = RegistryData {
            projects: vec![project("a", "/a")],
            services: vec![ServiceMeta {
                name: "PostgreSQL".into(),
                kind: "database".into(),
                source: "port".into(),
                port: Some(5432),
                status: "running".into(),
                detail: "".into(),
                updated_at: 5,
            }],
            files: vec![FileMeta { path: "/a/x.rs".into(), name: "x.rs".into(), size_bytes: 10, updated_at: 5, ..Default::default() }],
            tasks: vec![TaskDef {
                id: "cargo-build".into(),
                description: "".into(),
                program: "cargo".into(),
                args: vec!["build".into()],
                requires_project: true,
                requires_files_any: vec![],
                allowed_flags: vec!["--release".into()],
                timeout_secs: 60,
            }],
        };
        assert_eq!(db.apply_registry("d1", &data).unwrap(), 4);
        let back = db.registry_data("d1").unwrap();
        assert_eq!(back.projects.len(), 1);
        assert_eq!(back.services[0].port, Some(5432));
        assert_eq!(back.tasks[0].allowed_flags, vec!["--release".to_string()]);
        assert_eq!(back.digest(), db.registry_data("d1").unwrap().digest());
    }

    #[test]
    fn deleting_device_cascades() {
        let db = Db::open_in_memory().unwrap();
        add_dev(&db, "d1");
        db.replace_projects("d1", &[project("a", "/a")]).unwrap();
        db.with(|c| c.execute("DELETE FROM devices WHERE id='d1'", []).map_err(se)).unwrap();
        assert!(db.projects(None).unwrap().is_empty());
    }
}
