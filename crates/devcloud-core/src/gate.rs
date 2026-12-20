//! Port P1 contract (implemented per OS) plus a portable marker-file gate used by tests and as the base for adapters. Contract: docs/architecture.md.
use crate::Result;
use std::path::{Path, PathBuf};

pub trait OsTransparentGate: Send + Sync {
    fn install_stub(&self, project_dir: &Path) -> Result<()>;
    /// Replace the stub with the fully staged native folder (same volume, atomic swap where the OS allows). Ok = the swap happened (the
    /// commit point): the caller then treats the folder as restored and salvages anything left at `staged_dir`, unless `activation_pending` says the gate
    /// still serves `staged_dir` and swaps it in later. Err = nothing was swapped.
    fn remove_stub_and_activate_local(&self, project_dir: &Path, staged_dir: &Path) -> Result<()>;
    fn is_stub(&self, project_dir: &Path) -> bool;
    /// Some(true) = this gate itself serves a stub at `project_dir` (its own registry, no filesystem access); None = it does not know.
    /// hydrate() may run INSIDE the gate's callback for that very mount, so it must ask this instead of stat-ing the project path (RC8 D-RC8-1).
    fn is_attached(&self, _project_dir: &Path) -> Option<bool> { None }
    /// After the folder holds the data (and the row is LOCAL): finish what must not hold the project lock hostage or must survive
    /// a crash, e.g. Windows turns the filled placeholder into plain NTFS. Retried by hydrate() / recover() while `is_stub` still says stub.
    fn settle(&self, _project_dir: &Path) -> Result<()> { Ok(()) }
    /// True when a restore fills the existing stub folder in place instead of swapping it (Windows cfapi): then `staged_dir` only ever holds
    /// archive data (never the old stub dir with a user's write), and a non-stub folder under an EVICTED row may be a partial fill, not user data.
    fn fills_in_place(&self) -> bool { false }
    /// True after `remove_stub_and_activate_local` returned Ok while the swap itself is still outstanding: the gate keeps serving the restored data
    /// from `staged_dir` through its mount (Linux: a shell's cwd or an open file keeps the mount busy) and swaps it into place by itself the moment
    /// the mount can be released. The caller then neither salvages `staged_dir` nor evicts the folder.
    fn activation_pending(&self, _project_dir: &Path) -> bool { false }
}

pub const STUB_MARKER: &str = ".devcloud-stub";

/// Empty directory carrying a marker file. Real adapters (cfapi, autofs, fuse) replace this.
pub struct MarkerGate;

impl OsTransparentGate for MarkerGate {
    fn install_stub(&self, d: &Path) -> Result<()> {
        std::fs::create_dir_all(d)?;
        std::fs::write(d.join(STUB_MARKER), b"")?;
        Ok(())
    }
    fn remove_stub_and_activate_local(&self, d: &Path, staged: &Path) -> Result<()> {
        if self.is_stub(d) {
            std::fs::remove_dir_all(d)?;
        } else if d.exists() {
            return Err(crate::Error::State(format!("{} is not a stub", d.display())));
        }
        std::fs::rename(staged, d)?;
        Ok(())
    }
    fn is_stub(&self, d: &Path) -> bool { d.join(STUB_MARKER).exists() }
}

pub fn staged_path(staging: &Path, project: &str) -> PathBuf { staging.join(format!("{project}.tmp")) }
