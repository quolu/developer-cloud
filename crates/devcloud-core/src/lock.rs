//! Single-instance guard: an exclusive lock on <state_dir>/app.lock. The OS drops it when the holder dies, so a crash never leaves it stuck.
use crate::Result;
use std::fs::{File, OpenOptions, TryLockError};
use std::io::Write;
use std::path::Path;

#[allow(dead_code)] // the File is held only for its lock
pub struct AppLock(File);

impl AppLock {
    /// Ok(None) = another live instance holds it.
    pub fn acquire(state_dir: &Path) -> Result<Option<AppLock>> {
        std::fs::create_dir_all(state_dir)?;
        let mut f = OpenOptions::new().create(true).write(true).truncate(false).open(state_dir.join("app.lock"))?;
        match f.try_lock() {
            Ok(()) => { f.set_len(0)?; let _ = write!(f, "{}", std::process::id()); Ok(Some(AppLock(f))) }
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(e)) => Err(e.into()),
        }
    }
}
