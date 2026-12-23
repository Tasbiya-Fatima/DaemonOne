use thiserror::Error;

/// Common error type used across all DaemonONE crates.
#[derive(Debug, Error)]
pub enum Error {
    #[error("configuration error: {0}")]
    Config(String),
    #[error("storage error: {0}")]
    Storage(String),
    #[error("security error: {0}")]
    Security(String),
    #[error("transport error: {0}")]
    Transport(String),
    #[error("task rejected: {0}")]
    TaskRejected(String),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("serialization error: {0}")]
    Serde(#[from] serde_json::Error),
}

pub type Result<T> = std::result::Result<T, Error>;
