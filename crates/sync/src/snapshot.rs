use daemonone_core::model::DeviceRow;
use daemonone_core::protocol::Snapshot;
use daemonone_core::time::now;
use daemonone_core::{Error, Result};
use daemonone_storage::Db;

/// Snapshot of the *local* device served to a trusted peer.
/// If `known_digest` is still current the registry part is left out.
pub fn build_snapshot(db: &Db, local_id: &str, known_digest: Option<&str>) -> Result<Snapshot> {
    let device = db
        .get_device(local_id)?
        .ok_or_else(|| Error::NotFound("local device is not registered".into()))?;
    let registry = db.registry_data(local_id)?;
    let digest = registry.digest();
    let include = known_digest != Some(digest.as_str());
    Ok(Snapshot {
        device: device.to_info(env!("CARGO_PKG_VERSION")),
        metrics: db.latest_metric(local_id)?,
        digest,
        registry: if include { Some(registry) } else { None },
        generated_at: now(),
    })
}

/// Reconcile a received snapshot into the local registry.
///
/// Everything is stored under `expected_id` (the id that signed the reply);
/// a snapshot that claims a different identity is rejected. The registry
/// replacement is one transaction, so additions, changes and deletions on the
/// peer are mirrored atomically. Returns the number of registry items written.
pub fn apply_snapshot(
    db: &Db,
    expected_id: &str,
    snap: &Snapshot,
    ip: Option<&str>,
    port: Option<u16>,
    at: i64,
) -> Result<usize> {
    if snap.device.id != expected_id {
        return Err(Error::Security(format!(
            "snapshot claims device {}… but was signed by {}…",
            &snap.device.id[..snap.device.id.len().min(12)],
            &expected_id[..expected_id.len().min(12)]
        )));
    }
    let row = DeviceRow::from_info(&snap.device, ip.map(|s| s.to_string()), port, "online", false, at);
    db.upsert_device(&row)?;
    db.set_device_status(expected_id, "online", Some(at))?;
    if let Some(m) = &snap.metrics {
        db.insert_metric(expected_id, m)?;
    }
    match &snap.registry {
        Some(reg) => db.apply_registry(expected_id, reg),
        None => Ok(0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use daemonone_core::model::{DeviceInfo, MetricSample, ProjectMeta, RegistryData};

    fn local_db() -> Db {
        let db = Db::open_in_memory().unwrap();
        db.upsert_device(&DeviceRow {
            id: "local".into(),
            name: "laptop".into(),
            hostname: "laptop".into(),
            os: "linux".into(),
            os_version: "".into(),
            arch: "x86_64".into(),
            ip_address: None,
            daemon_port: None,
            is_local: true,
            status: "online".into(),
            first_seen: 1,
            last_seen: 1,
            updated_at: 1,
        })
        .unwrap();
        db
    }

    fn remote_info(id: &str) -> DeviceInfo {
        DeviceInfo {
            id: id.into(),
            name: "desktop".into(),
            hostname: "desktop".into(),
            os: "linux".into(),
            os_version: "".into(),
            arch: "x86_64".into(),
            version: "0.1.0".into(),
        }
    }

    fn snap(id: &str, projects: Vec<ProjectMeta>, cpu: f32, at: i64) -> Snapshot {
        let reg = RegistryData { projects, ..Default::default() };
        Snapshot {
            device: remote_info(id),
            metrics: Some(MetricSample { cpu_percent: cpu, mem_total_bytes: 100, mem_used_bytes: 10, sampled_at: at, ..Default::default() }),
            digest: reg.digest(),
            registry: Some(reg),
            generated_at: at,
        }
    }

    fn proj(name: &str) -> ProjectMeta {
        ProjectMeta { name: name.into(), path: format!("/{name}"), updated_at: 5, ..Default::default() }
    }

    #[test]
    fn apply_registers_device_metrics_and_registry() {
        let db = local_db();
        let n = apply_snapshot(&db, "remote", &snap("remote", vec![proj("billing")], 12.5, 100), Some("10.0.0.5"), Some(7878), 100).unwrap();
        assert_eq!(n, 1);
        let d = db.get_device("remote").unwrap().unwrap();
        assert_eq!(d.status, "online");
        assert_eq!(d.ip_address.as_deref(), Some("10.0.0.5"));
        assert!(!d.is_local);
        assert_eq!(db.latest_metric("remote").unwrap().unwrap().cpu_percent, 12.5);
        assert_eq!(db.projects(Some("remote")).unwrap().len(), 1);
    }

    #[test]
    fn reapply_reconciles_changes_and_deletions() {
        let db = local_db();
        apply_snapshot(&db, "remote", &snap("remote", vec![proj("a"), proj("b")], 1.0, 100), None, None, 100).unwrap();
        apply_snapshot(&db, "remote", &snap("remote", vec![proj("b"), proj("c")], 2.0, 200), None, None, 200).unwrap();
        let names: Vec<String> = db.projects(Some("remote")).unwrap().into_iter().map(|h| h.item.name).collect();
        assert_eq!(names, vec!["b".to_string(), "c".to_string()]);
        assert_eq!(db.latest_metric("remote").unwrap().unwrap().sampled_at, 200);
    }

    #[test]
    fn snapshot_with_wrong_identity_is_rejected_and_writes_nothing() {
        let db = local_db();
        let err = apply_snapshot(&db, "remote", &snap("someone-else", vec![proj("x")], 1.0, 1), None, None, 1).unwrap_err();
        assert!(err.to_string().contains("signed by"));
        assert!(db.get_device("remote").unwrap().is_none());
        assert!(db.projects(None).unwrap().is_empty());
    }

    #[test]
    fn remote_snapshot_cannot_touch_local_registry() {
        let db = local_db();
        db.replace_projects("local", &[proj("mine")]).unwrap();
        apply_snapshot(&db, "remote", &snap("remote", vec![proj("theirs")], 1.0, 1), None, None, 1).unwrap();
        let mine = db.projects(Some("local")).unwrap();
        assert_eq!(mine.len(), 1);
        assert_eq!(mine[0].item.name, "mine");
    }

    #[test]
    fn unchanged_digest_omits_registry() {
        let db = local_db();
        db.replace_projects("local", &[proj("p")]).unwrap();
        let full = build_snapshot(&db, "local", None).unwrap();
        assert!(full.registry.is_some());
        let again = build_snapshot(&db, "local", Some(&full.digest)).unwrap();
        assert!(again.registry.is_none());
        assert_eq!(again.digest, full.digest);
        db.replace_projects("local", &[proj("p"), proj("q")]).unwrap();
        let changed = build_snapshot(&db, "local", Some(&full.digest)).unwrap();
        assert!(changed.registry.is_some());
        assert_ne!(changed.digest, full.digest);
    }
}
