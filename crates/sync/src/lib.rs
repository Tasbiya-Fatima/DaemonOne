//! `daemonone-sync` — offline-aware metadata synchronisation.
//!
//! * [`snapshot`] – build the snapshot we serve, and reconcile one we received
//! * [`ops`]      – client operations: add peer, sync with a peer, run a remote task
//! * [`manager`]  – background loop: discovery events, heartbeats, offline /
//!   reconnect detection and automatic re-sync
//!
//! Model: **pull-based**. Device A asks trusted peer B for its snapshot and
//! replaces A's stored copy of B's registry in one SQLite transaction. If B
//! disappears, A simply keeps the last copy and marks B offline; data about B
//! is therefore *last-known*, not live.

pub mod manager;
pub mod ops;
pub mod snapshot;

use std::time::Duration;

use daemonone_storage::Db;
use daemonone_transport::Client;

pub use manager::{run_peer_manager, PeerParams};
pub use ops::{
    add_static_peer, hostport, list_remote_tasks, run_remote_task, sync_with_peer, SyncReport,
};
pub use snapshot::{apply_snapshot, build_snapshot};

/// Everything a sync operation needs.
pub struct SyncContext {
    pub db: Db,
    pub client: Client,
    pub local_id: String,
    /// Upper bound for a remote task call.
    pub task_call_timeout: Duration,
}

impl SyncContext {
    pub fn new(db: Db, client: Client, task_call_timeout: Duration) -> SyncContext {
        let local_id = client.local_id().to_string();
        SyncContext { db, client, local_id, task_call_timeout }
    }
}
