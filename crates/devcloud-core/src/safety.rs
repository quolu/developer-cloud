//! SafetyGuard: static pins, external git worktree detector, open handle / process check.
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

pub struct SafetyGuard { pub pins: HashSet<String> }

impl SafetyGuard {
    pub fn new(pins: &[String]) -> Self { Self { pins: pins.iter().cloned().collect() } }

    /// Err(reason) = must not evict now. Every refusal clears by itself when the named condition ends.
    /// `is_stub` = the gate's own answer for a worktree folder: an evicted one is not "in use".
    pub fn check(&self, project: &str, dir: &Path, is_stub: &dyn Fn(&Path) -> bool) -> Result<(), String> {
        if self.pins.contains(project) { return Err("pinned in config".into()); }
        if let Some(w) = external_worktree(dir, is_stub) { return Err(format!("linked git worktree in use: {}", w.display())); }
        match open_handles(dir) {
            Ok(v) if v.is_empty() => Ok(()),
            Ok(v) => Err(format!("{} process(es) hold files or cwd inside (pid {})", v.len(), v[0])),
            Err(e) => Err(format!("cannot inspect open handles: {e}")), // protects against data loss; clears once the probe works
        }
    }
}

/// A repo whose `.git/worktrees/*/gitdir` points into a still-existing folder outside the repo is the base of a live linked worktree.
/// Only the worktree folder itself is looked at, never its `.git`: a path inside an evicted stub would ask the gate for a child.
pub fn external_worktree(dir: &Path, is_stub: &dyn Fn(&Path) -> bool) -> Option<PathBuf> {
    let canon = fs::canonicalize(dir).ok()?;
    for e in fs::read_dir(dir.join(".git/worktrees")).ok()?.flatten() {
        let Ok(s) = fs::read_to_string(e.path().join("gitdir")) else { continue };
        // git may write the path relative to `.git/worktrees/<id>`
        let mut wt = PathBuf::new();
        for c in e.path().join(s.trim()).components() {
            match c { std::path::Component::CurDir => {} std::path::Component::ParentDir => { wt.pop(); } c => wt.push(c) }
        }
        if wt.file_name().is_some_and(|n| n == ".git") { wt.pop(); }
        if !wt.starts_with(&canon) && !wt.starts_with(dir) && fs::symlink_metadata(&wt).is_ok() && !is_stub(&wt) { return Some(wt); }
    }
    None
}

/// PIDs (excluding ourselves) with cwd, exe, root, or an open fd inside `dir`.
#[cfg(target_os = "linux")]
pub fn open_handles(dir: &Path) -> std::io::Result<Vec<u32>> {
    let canon = fs::canonicalize(dir)?;
    let me = std::process::id();
    let mut out = vec![];
    for e in fs::read_dir("/proc")?.flatten() {
        let Some(pid) = e.file_name().to_str().and_then(|s| s.parse::<u32>().ok()) else { continue };
        if pid == me { continue; }
        let p = e.path();
        let inside = |l: PathBuf| l.starts_with(&canon);
        let mut hit = ["cwd", "exe", "root"].iter().any(|n| fs::read_link(p.join(n)).map(&inside).unwrap_or(false));
        if !hit {
            if let Ok(rd) = fs::read_dir(p.join("fd")) { hit = rd.flatten().any(|f| fs::read_link(f.path()).map(&inside).unwrap_or(false)); }
        }
        if hit { out.push(pid); }
    }
    Ok(out)
}

/// macOS: native libproc, no child process and no directory walk, so a WebDAV stub mount is never touched (the old `lsof +D` stat-ed it and wedged apps in U state).
/// Checks every process's cwd, root dir and open vnode fds against `dir`; processes we may not inspect (other users) are skipped, as before.
#[cfg(target_os = "macos")]
pub fn open_handles(dir: &Path) -> std::io::Result<Vec<u32>> {
    use std::ffi::{c_int, c_void, CStr};
    extern "C" {
        fn proc_listallpids(buf: *mut c_void, size: c_int) -> c_int;
        fn proc_pidinfo(pid: c_int, flavor: c_int, arg: u64, buf: *mut c_void, size: c_int) -> c_int;
        fn proc_pidfdinfo(pid: c_int, fd: c_int, flavor: c_int, buf: *mut c_void, size: c_int) -> c_int;
    }
    const PROC_PIDLISTFDS: c_int = 1;
    const PROC_PIDVNODEPATHINFO: c_int = 9;
    const PROC_PIDFDVNODEPATHINFO: c_int = 2;
    const PROX_FDTYPE_VNODE: u32 = 1;
    // Layouts from <sys/proc_info.h>: proc_vnodepathinfo = {vnode_info_path cdir, rdir}, vnode_info_path = vnode_info (152 bytes) + char path[1024];
    // vnode_fdinfowithpath = proc_fileinfo (24 bytes) + vnode_info_path.
    const VIP: usize = 152 + 1024;
    let path_at = |b: &[u8], off: usize| -> Option<PathBuf> {
        let c = CStr::from_bytes_until_nul(b.get(off..off + 1024)?).ok()?;
        Some(PathBuf::from(std::ffi::OsStr::from_bytes(c.to_bytes())))
    };
    use std::os::unix::ffi::OsStrExt;
    let canon = fs::canonicalize(dir)?;
    let me = std::process::id();
    let n = unsafe { proc_listallpids(std::ptr::null_mut(), 0) };
    if n <= 0 { return Err(std::io::Error::last_os_error()); }
    let mut pids = vec![0 as c_int; n as usize + 64];
    let n = unsafe { proc_listallpids(pids.as_mut_ptr().cast(), (pids.len() * 4) as c_int) };
    if n <= 0 { return Err(std::io::Error::last_os_error()); }
    pids.truncate(n as usize);
    let mut out = vec![];
    for pid in pids.into_iter().filter(|p| *p > 0 && *p as u32 != me) {
        let mut b = vec![0u8; 2 * VIP];
        let got = unsafe { proc_pidinfo(pid, PROC_PIDVNODEPATHINFO, 0, b.as_mut_ptr().cast(), b.len() as c_int) };
        let mut hit = got as usize == b.len() && [152, VIP + 152].iter().any(|o| path_at(&b, *o).map_or(false, |p| p.starts_with(&canon)));
        if !hit {
            let sz = unsafe { proc_pidinfo(pid, PROC_PIDLISTFDS, 0, std::ptr::null_mut(), 0) };
            if sz > 0 {
                let mut fds = vec![0u32; (sz as usize / 4 + 16) & !1]; // proc_fdinfo = {int32 fd; uint32 type}
                let got = unsafe { proc_pidinfo(pid, PROC_PIDLISTFDS, 0, fds.as_mut_ptr().cast(), (fds.len() * 4) as c_int) };
                for f in fds[..(got.max(0) as usize / 4)].chunks_exact(2).filter(|f| f[1] == PROX_FDTYPE_VNODE) {
                    let mut fb = vec![0u8; 24 + VIP];
                    let g = unsafe { proc_pidfdinfo(pid, f[0] as c_int, PROC_PIDFDVNODEPATHINFO, fb.as_mut_ptr().cast(), fb.len() as c_int) };
                    if g as usize == fb.len() && path_at(&fb, 24 + 152).map_or(false, |p| p.starts_with(&canon)) { hit = true; break; }
                }
            }
        }
        if hit { out.push(pid as u32); }
    }
    Ok(out)
}

/// Does a process of this user have its cwd at or inside `canon_dir`? The path is compared component by component and never touched: it
/// may be a live stub mount. Nothing is remembered between calls. A process list that cannot be read answers yes, so the user is never locked out.
#[cfg(target_os = "macos")]
pub fn has_cwd_in(canon_dir: &Path) -> bool {
    use std::ffi::{c_int, c_void, CStr, OsStr};
    use std::os::unix::ffi::OsStrExt;
    extern "C" {
        fn proc_listpids(kind: u32, typeinfo: u32, buf: *mut c_void, size: c_int) -> c_int; // returns bytes, not PIDs
        fn proc_pidinfo(pid: c_int, flavor: c_int, arg: u64, buf: *mut c_void, size: c_int) -> c_int;
    }
    const PROC_UID_ONLY: u32 = 4;
    const PROC_PIDVNODEPATHINFO: c_int = 9;
    const VIP: usize = 152 + 1024; // vnode_info (152 bytes) + char path[1024], cwd first
    static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let uid = unsafe { libc::geteuid() };
    let size = unsafe { proc_listpids(PROC_UID_ONLY, uid, std::ptr::null_mut(), 0) };
    if size <= 0 { return true; }
    let mut pids = vec![0 as c_int; size as usize / 4 + 64];
    let got = unsafe { proc_listpids(PROC_UID_ONLY, uid, pids.as_mut_ptr().cast(), (pids.len() * 4) as c_int) };
    if got <= 0 { return true; }
    pids.truncate(got as usize / 4);
    let me = std::process::id();
    let mut b = vec![0u8; 2 * VIP];
    pids.into_iter().filter(|p| *p > 0 && *p as u32 != me).any(|pid| {
        let n = unsafe { proc_pidinfo(pid, PROC_PIDVNODEPATHINFO, 0, b.as_mut_ptr().cast(), b.len() as c_int) };
        n as usize == b.len() && CStr::from_bytes_until_nul(&b[152..VIP]).is_ok_and(|c| !c.is_empty() && Path::new(OsStr::from_bytes(c.to_bytes())).starts_with(canon_dir))
    })
}

/// Other unix (BSDs): lsof from the base system.
#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
pub fn open_handles(dir: &Path) -> std::io::Result<Vec<u32>> {
    let o = std::process::Command::new("lsof").args(["-t", "+D"]).arg(dir).output()?;
    let me = std::process::id();
    Ok(String::from_utf8_lossy(&o.stdout).lines().filter_map(|l| l.trim().parse().ok()).filter(|p| *p != me).collect())
}

/// Windows: a handle opened without FILE_SHARE_DELETE (a process cwd, an editor, a build) makes any later open with DELETE access
/// fail with ERROR_SHARING_VIOLATION. Opening each entry with DELETE access, full share mode and no delete disposition is therefore
/// an exact "in use" probe that changes nothing (the old rename-away-and-back probe left a project renamed inside a Cloud Filter sync root).
/// shortcut: handles opened with FILE_SHARE_DELETE (e.g. some watchers) are not seen; upgrade to Restart Manager per-file if that bites.
#[cfg(windows)]
pub fn open_handles(dir: &Path) -> std::io::Result<Vec<u32>> {
    use std::os::windows::fs::OpenOptionsExt;
    const DELETE: u32 = 0x10000;
    const BACKUP_SEMANTICS: u32 = 0x0200_0000; // needed to open a directory
    const OPEN_REPARSE_POINT: u32 = 0x0020_0000; // probe the link itself, never follow it out of the project
    fn busy(p: &Path) -> std::io::Result<bool> {
        match fs::OpenOptions::new().access_mode(DELETE).share_mode(7).custom_flags(BACKUP_SEMANTICS | OPEN_REPARSE_POINT).open(p) {
            Ok(_) => Ok(false),
            Err(e) if e.raw_os_error() == Some(32) => Ok(true), // ERROR_SHARING_VIOLATION
            Err(_) => Ok(false), // e.g. read-only file refuses DELETE access: says nothing about other handles
        }
    }
    fn walk(d: &Path) -> std::io::Result<bool> {
        if busy(d)? { return Ok(true); }
        for e in fs::read_dir(d)? {
            let p = e?.path();
            let m = fs::symlink_metadata(&p)?;
            if m.is_dir() && !m.file_type().is_symlink() { if walk(&p)? { return Ok(true); } } else if busy(&p)? { return Ok(true); }
        }
        Ok(false)
    }
    Ok(if walk(dir)? { vec![0] } else { vec![] })
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    #[test]
    fn probe_sees_cwd_and_never_renames() {
        let t = std::env::temp_dir().join(format!("dcprobe-{}", std::process::id()));
        let d = t.join("p");
        fs::create_dir_all(&d).unwrap();
        assert!(open_handles(&d).unwrap().is_empty());
        assert!(d.is_dir() && !t.join(".devcloud-probe-p").exists(), "probe must not touch the folder");
        let mut c = std::process::Command::new("ping").args(["-n", "20", "127.0.0.1"]).current_dir(&d).stdout(std::process::Stdio::null()).spawn().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(500));
        assert!(!open_handles(&d).unwrap().is_empty(), "cwd inside must read as busy");
        c.kill().unwrap(); c.wait().unwrap();
        assert!(open_handles(&d).unwrap().is_empty());
        use std::os::windows::fs::OpenOptionsExt;
        fs::create_dir_all(d.join("sub")).unwrap();
        let _held = fs::OpenOptions::new().write(true).create(true).share_mode(3).open(d.join("sub/f.txt")).unwrap(); // no FILE_SHARE_DELETE
        assert!(!open_handles(&d).unwrap().is_empty(), "open file must read as busy");
        drop(_held);
        assert!(open_handles(&d).unwrap().is_empty());
        fs::remove_dir_all(&t).unwrap();
    }
}

#[cfg(all(test, target_os = "macos"))]
mod mac_tests {
    use super::*;
    use std::process::{Command, Stdio};
    #[test]
    fn libproc_sees_child_cwd_and_open_fd_without_lsof() {
        let t = tempfile::tempdir().unwrap();
        let d = t.path().join("p");
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("f"), "x").unwrap();
        assert!(open_handles(&d).unwrap().is_empty());
        let canon = fs::canonicalize(&d).unwrap();
        assert!(!has_cwd_in(&canon));
        let mut cwd = Command::new("sleep").arg("30").current_dir(&d).stdout(Stdio::null()).spawn().unwrap();
        let mut fd = Command::new("sh").args(["-c", "exec 3<f; exec sleep 30"]).current_dir(t.path().join("p")).spawn().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(300));
        let hits = open_handles(&d).unwrap();
        assert!(hits.contains(&cwd.id()), "cwd inside must read as busy");
        assert!(has_cwd_in(&canon) && !has_cwd_in(&canon.with_file_name("p2")));
        cwd.kill().unwrap(); cwd.wait().unwrap();
        assert!(hits.contains(&fd.id()) || open_handles(&d).unwrap().contains(&fd.id()), "open fd must read as busy");
        fd.kill().unwrap(); fd.wait().unwrap();
        assert!(open_handles(&d).unwrap().is_empty());
    }
}
