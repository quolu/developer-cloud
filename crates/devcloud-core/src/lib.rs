//! devcloud-core: Port P2. Single-latest-copy tar.zst mirror, activity DB, SafetyGuard, single-flight hydration.
pub mod activity;
pub mod archive;
pub mod config;
pub mod control;
pub mod core;
pub mod events;
pub mod lock;
pub mod gate;
pub mod mount;
pub mod safety;

pub use crate::core::Core;
pub use config::Config;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("db: {0}")]
    Db(#[from] rusqlite::Error),
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),
    #[error("config: {0}")]
    Config(String),
    #[error("remote unreachable: {0}")]
    RemoteUnreachable(String),
    #[error("checksum mismatch for {0}")]
    Checksum(String),
    #[error("not safe to evict {project}: {reason}")]
    Unsafe { project: String, reason: String },
    #[error("{0}")]
    State(String),
}
pub type Result<T> = std::result::Result<T, Error>;
