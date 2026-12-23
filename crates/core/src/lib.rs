//! `daemonone-core` — shared vocabulary of the whole workspace.
//!
//! * [`model`]    – data types stored in SQLite and exchanged between peers
//! * [`protocol`] – request/response messages of the peer protocol
//! * [`config`]   – TOML configuration with defaults
//! * [`error`]    – the common error type
//! * [`fmt`]      – small human-readable formatting helpers
//!
//! This crate has no async code and no I/O besides reading the config file,
//! so every other crate can depend on it cheaply.

pub mod config;
pub mod error;
pub mod fmt;
pub mod model;
pub mod protocol;
pub mod time;

pub use error::{Error, Result};
