//! `daemonone-storage` — the per-device SQLite database.
//!
//! One [`Db`] handle wraps a single connection behind a mutex (WAL mode, so
//! the CLI and dashboard can read while the daemon writes). All multi-row
//! updates run inside transactions.

mod db;
mod devices;
mod history;
mod metrics;
mod peers;
mod registry_tables;
mod schema;
mod search;
mod sync_state;

pub use db::Db;
pub use schema::SCHEMA_V1;
