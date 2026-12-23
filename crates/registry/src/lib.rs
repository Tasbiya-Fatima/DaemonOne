//! `daemonone-registry` — builds the local side of the unified registry.
//!
//! * [`projects`] – Git repositories (reads `.git` metadata directly, no `git`
//!   binary needed), workspace kind and build targets
//! * [`files`]    – data layer: file/directory metadata (never contents)
//! * [`services`] – service layer: TCP port probes and Docker containers
//!   (via the `docker` CLI)
//! * [`refresh_local`] – runs all collectors and stores the result in one
//!   transaction
//!
//! Search lives in `daemonone-storage` (SQL) and is re-exported here as
//! [`search`] for callers that only know about the registry.

pub mod files;
pub mod projects;
pub mod services;

use daemonone_core::config::Config;
use daemonone_core::model::{RegistryData, SearchHit, SearchQuery, TaskDef};
use daemonone_core::{Error, Result};
use daemonone_storage::Db;

/// Cross-device search over the local registry.
pub fn search(db: &Db, query: &SearchQuery) -> Result<Vec<SearchHit>> {
    db.search(query)
}

/// Scan the machine and replace the local device's registry rows.
/// `tasks` is the effective allow-list to publish in the execution layer.
pub async fn refresh_local(
    db: &Db,
    cfg: &Config,
    local_id: &str,
    tasks: &[TaskDef],
) -> Result<RegistryData> {
    let scan = cfg.scan.clone();
    let roots = cfg.effective_roots();
    let (projects, files) = {
        let scan = scan.clone();
        let roots = roots.clone();
        tokio::task::spawn_blocking(move || {
            (projects::collect_projects(&roots, &scan), files::collect_files(&roots, &scan))
        })
        .await
        .map_err(|e| Error::Storage(format!("scan task failed: {e}")))?
    };
    let previous: Vec<_> = db.services(Some(local_id))?.into_iter().map(|h| h.item).collect();
    let services = services::collect_services(&scan, &previous).await;

    let data = RegistryData { projects, services, files, tasks: tasks.to_vec() };
    db.apply_registry(local_id, &data)?;
    Ok(data)
}
