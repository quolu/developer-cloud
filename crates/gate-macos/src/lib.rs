//! macOS P1 adapter. An evicted project is an empty dir with a rootless, read-only loopback WebDAV mount (`mount_webdav -o nobrowse`) on it,
//! served by one in-process HTTP server (route /<project>/). Parent-level stat/listing never restores: only the first real child access does.
//! Restore runs on a worker thread; request threads only wait, so the mount can be unmounted once the staged folder is served.
//! No kext, no root, no autofs, no File Provider (so symlinks and .app/.xcresult bundles stay intact after the swap to plain APFS).
//! The listener serves only this daemon's mounts: every request carries a per-run secret (see `guard`) and may not leave the staged folder.
pub mod guard;
pub mod meta;
// also built for tests on Linux: the server is plain sockets
#[cfg(any(target_os = "macos", all(test, target_os = "linux")))]
mod gate;
#[cfg(target_os = "macos")]
pub use gate::*;
