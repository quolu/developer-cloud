//! devcloud-core: Port P2. Single-latest-copy tar.zst mirror, activity DB, SafetyGuard, single-flight hydration. Contract: docs/architecture.md.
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
pub mod tree;
#[cfg(windows)]
mod winlink;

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
    /// A share that did not answer while macOS may be holding back the app's Local Network permission: the app words both causes, the detail is the tool's own text.
    #[error("remote unreachable (check the address; macOS Local Network permission): {0}")]
    LocalNetwork(String),
    #[error("checksum mismatch for {0}")]
    Checksum(String),
    #[error("not safe to evict {project}: {reason}")]
    Unsafe { project: String, reason: String },
    #[error("{0}")]
    State(String),
    #[error("{0}")]
    Invalid(Problem),
}

/// A setting the user can fix; the desktop app turns each code into a localized sentence, so nothing parses English text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Problem { RootsRequired, RootIsHome, RootsOverlap, IdleZero, ZstdRange, ArchiveEmpty, ArchiveMissing, MountpointRequired, ShareUrlInvalid, FuseMissing, Changed, NotLocal, SocketPath }

impl Problem {
    pub fn code(self) -> &'static str {
        match self { Problem::RootsRequired => "roots_required", Problem::RootIsHome => "root_is_home", Problem::RootsOverlap => "roots_overlap", Problem::IdleZero => "idle_zero", Problem::ZstdRange => "zstd_range", Problem::ArchiveEmpty => "archive_empty", Problem::ArchiveMissing => "archive_missing", Problem::MountpointRequired => "mountpoint_required", Problem::ShareUrlInvalid => "share_url_invalid", Problem::FuseMissing => "fuse_missing", Problem::Changed => "changed", Problem::NotLocal => "not_local", Problem::SocketPath => "socket_path" }
    }
}

impl std::fmt::Display for Problem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Problem::RootsRequired => "projects folder, archive folder and state folder are required",
            Problem::RootIsHome => "the projects folder must not be a disk root or your home folder",
            Problem::RootsOverlap => "the projects folder and the archive folder must be separate (neither inside the other)",
            Problem::IdleZero => "the idle time must be above 0",
            Problem::ZstdRange => "the compression level must be 1 to 22",
            Problem::ArchiveEmpty => "the archive folder is empty",
            Problem::ArchiveMissing => "the archive folder does not exist",
            Problem::MountpointRequired => "a mount folder is required on macOS",
            Problem::ShareUrlInvalid => "the network share address must look like smb://user@host/share",
            Problem::FuseMissing => "fuse3 is needed to move folders on Linux",
            Problem::Changed => "the folder changed while it was being archived",
            Problem::NotLocal => "the folder is not in its local state",
            Problem::SocketPath => "cannot reach the daemon: the state folder path is too long for the control socket (the whole path must stay under 104 bytes)",
        })
    }
}

impl Error {
    /// The message without the "io:" / "remote unreachable:" style prefix.
    pub fn detail(&self) -> String {
        match self { Error::RemoteUnreachable(m) | Error::LocalNetwork(m) | Error::Config(m) | Error::State(m) | Error::Checksum(m) => m.clone(), Error::Unsafe { reason, .. } => reason.clone(), Error::Io(e) => e.to_string(), Error::Db(e) => e.to_string(), Error::Json(e) => e.to_string(), Error::Invalid(p) => p.to_string() }
    }

    /// Machine-readable kind for the UI and the control port.
    pub fn code(&self) -> &'static str {
        match self { Error::Io(_) => "io", Error::Db(_) => "db", Error::Json(_) => "json", Error::Config(_) => "config", Error::RemoteUnreachable(_) => "remote_unreachable", Error::LocalNetwork(_) => "local_network", Error::Checksum(_) => "checksum", Error::Unsafe { .. } => "unsafe", Error::State(_) => "state", Error::Invalid(p) => p.code() }
    }
}
pub type Result<T> = std::result::Result<T, Error>;
