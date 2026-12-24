//! Linux P1 adapter: rootless FUSE mount over *evicted* project dirs only.
//! While evicted, getattr/lookup/readdir/readlink are answered from the bound tree fn (Core::tree) and never restore.
//! The first open or change calls the bound hydrate fn (Core::hydrate), which stages the
//! verified folder and calls `LinuxGate::remove_stub_and_activate_local`: requests are then served from the staged dir (dirfd, passthrough).
//! The mount is NOT lazily detached: a lazy detach unhooks the mount from the namespace, so a shell whose cwd is inside it gets ENOENT from getcwd()
//! (git: "Unable to read current working directory"). Instead a plain `fusermount3 -u` is retried in the background; the mount is busy while the
//! triggering request or a cwd/open file holds it, and the moment it is free the staged dir is exchanged into place (native fs).
use devcloud_core::{gate::OsTransparentGate, tree::{Entry, IndexedTree, Kind, TreeFn}, Error, Result};
use fuser::{FileAttr, FileType, Filesystem, MountOption, ReplyAttr, ReplyCreate, ReplyData, ReplyDirectory, ReplyEmpty, ReplyEntry, ReplyOpen, ReplyWrite, Request, TimeOrNow};
use std::sync::atomic::{AtomicU64, Ordering};
use std::collections::HashMap;
use std::ffi::{CString, OsStr};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, UNIX_EPOCH};

/// Restores one project (Core::hydrate). Bound after Core exists.
/// Core::hydrate_by(project, what triggered it).
pub type HydrateFn = Arc<dyn Fn(&str, &str) -> Result<bool> + Send + Sync>;

#[derive(Default)]
struct Mount {
    /// dirfd of the staged dir; survives the final rename so in-flight handles keep working.
    dirfd: Mutex<Option<std::fs::File>>,
    /// serialises the first-access hydrate trigger per mount
    once: Mutex<()>,
}

pub struct LinuxGate {
    mounts: Mutex<HashMap<PathBuf, Arc<Mount>>>,
    hydrate: Arc<OnceLock<HydrateFn>>,
    tree: Arc<OnceLock<TreeFn>>,
    /// restored projects whose mount is still held (dir -> staged dir that holds the data and is served through the mount) until a plain unmount succeeds
    pending: Arc<Mutex<HashMap<PathBuf, PathBuf>>>,
    /// process names (comm) that get EAGAIN instead of triggering a restore
    ignore_comms: Vec<String>,
}

impl LinuxGate {
    /// A killed daemon leaves its FUSE mounts dead (ENOTCONN); detach those under `root` before anything stats or re-mounts them.
    pub fn new(root: &Path, ignore_comms: Vec<String>) -> Arc<Self> {
        let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
        for mp in stale_mounts(&std::fs::read_to_string("/proc/mounts").unwrap_or_default(), &root) { detach(&mp); }
        Arc::new(Self { mounts: Mutex::new(HashMap::new()), pending: Default::default(), hydrate: Arc::new(OnceLock::new()), tree: Arc::new(OnceLock::new()), ignore_comms })
    }
    pub fn bind(&self, f: HydrateFn, t: TreeFn) { let _ = self.hydrate.set(f); let _ = self.tree.set(t); }
}

/// Mount points of `devcloud` FUSE mounts under `root` in /proc/mounts text ("src mp fstype ..."; spaces etc. are octal-escaped).
fn stale_mounts(proc_mounts: &str, root: &Path) -> Vec<PathBuf> {
    let unescape = |s: &str| { let (mut o, b, mut i) = (Vec::new(), s.as_bytes(), 0); while i < b.len() { if b[i] == b'\\' && i + 3 < b.len() + 0 && b[i + 1..i + 4].iter().all(u8::is_ascii_digit) { o.push(u8::from_str_radix(&s[i + 1..i + 4], 8).unwrap_or(b'?')); i += 4; } else { o.push(b[i]); i += 1; } } PathBuf::from(OsStr::from_bytes(&o)) };
    proc_mounts.lines().filter_map(|l| { let mut f = l.split(' '); let (src, mp, ty) = (f.next()?, f.next()?, f.next()?); (src == "devcloud" && ty.starts_with("fuse")).then(|| unescape(mp)) }).filter(|mp| mp.starts_with(root)).collect()
}

fn detach(dir: &Path) { trace(format!("detach stale mount {}: {:?}", dir.display(), std::process::Command::new("fusermount3").arg("-uz").arg(dir).status())); }

fn trace(s: String) { if std::env::var_os("DEVCLOUD_TRACE").is_some() { eprintln!("[trace] {s}"); } }
fn io(e: std::io::Error) -> Error { Error::Io(e) }
fn dev(p: &Path) -> Option<u64> { std::fs::metadata(p).ok().map(|m| m.dev()) }

impl OsTransparentGate for LinuxGate {
    fn install_stub(&self, dir: &Path) -> Result<()> {
        // A dead mount (old daemon gone) makes create_dir_all fail with EEXIST/ENOTCONN: detach it first.
        if matches!(std::fs::symlink_metadata(dir), Err(e) if e.raw_os_error() == Some(libc::ENOTCONN)) { detach(dir); }
        std::fs::create_dir_all(dir).map_err(io)?;
        if self.is_stub(dir) { return Ok(()); }
        let m = Arc::new(Mount::default());
        self.mounts.lock().unwrap().insert(dir.to_path_buf(), m.clone());
        let fs = Gate { project: dir.file_name().unwrap().to_string_lossy().into_owned(), mount: m, hydrate: self.hydrate.clone(), tree: self.tree.clone(), inodes: Mutex::new(Inodes { v: vec![PathBuf::new()], m: HashMap::from([(PathBuf::new(), 1)]) }), files: Default::default(), next_fh: AtomicU64::new(1), ignore: self.ignore_comms.clone(), root_attr_from: dir.parent().unwrap().to_path_buf() };
        let d = dir.to_path_buf();
        // mount2 blocks for the life of the mount; it returns after the lazy detach once handles drain.
        std::thread::spawn(move || { if let Err(e) = fuser::mount2(fs, &d, &[MountOption::FSName("devcloud".into()), MountOption::DefaultPermissions]) { trace(format!("mount2 {}: {e}", d.display())); } });
        for _ in 0..100 { if self.is_stub(dir) { return Ok(()); } std::thread::sleep(Duration::from_millis(50)); }
        Err(Error::Invalid(devcloud_core::Problem::FuseMissing)) // shortcut: a mount that never appears is reported as missing fuse3, the usual cause
    }

    fn remove_stub_and_activate_local(&self, dir: &Path, staged: &Path) -> Result<()> {
        if self.pending.lock().unwrap().contains_key(dir) { return Ok(()); } // already restored and waiting for its swap: never the unregistered path below
        let m = self.mounts.lock().unwrap().remove(dir);
        if let Some(m) = &m {
            // Never stat or unmount the mount path here: this runs inside a FUSE request handler (single threaded session loop) and that
            // request itself keeps the mount busy. Serve from the staged dir now; the swap happens as soon as a plain unmount works.
            *m.dirfd.lock().unwrap() = Some(std::fs::File::open(staged).map_err(io)?);
            self.pending.lock().unwrap().insert(dir.to_path_buf(), staged.to_path_buf());
            spawn_swap(self.pending.clone(), dir.to_path_buf(), staged.to_path_buf());
            return Ok(());
        }
        // An unregistered dir (external call, no pending request) may be probed and unmounted at once.
        if self.is_stub(dir) {
            let st = std::process::Command::new("fusermount3").arg("-u").arg(dir).status().map_err(io)?;
            if !st.success() { return Err(Error::State("fusermount3 -u failed (the folder is in use)".into())); }
        }
        exchange(staged, dir).map_err(io)
    }

    fn activation_pending(&self, dir: &Path) -> bool { self.pending.lock().unwrap().contains_key(dir) }

    fn is_attached(&self, dir: &Path) -> Option<bool> { (self.mounts.lock().unwrap().contains_key(dir) || self.pending.lock().unwrap().contains_key(dir)).then_some(true) }

    fn is_stub(&self, dir: &Path) -> bool {
        if self.pending.lock().unwrap().contains_key(dir) { return true; } // no stat: may be called inside the mount's own callback
        match (dev(dir), dir.parent().and_then(dev)) { (Some(a), Some(b)) => a != b, _ => false }
    }
}

/// Swaps `staged` (the restored data) into `dir` atomically; the old mountpoint dir ends up at `staged`.
fn exchange(staged: &Path, dir: &Path) -> std::io::Result<()> {
    let (a, b) = (CString::new(staged.as_os_str().as_bytes()).unwrap(), CString::new(dir.as_os_str().as_bytes()).unwrap());
    let r = unsafe { libc::syscall(libc::SYS_renameat2, libc::AT_FDCWD, a.as_ptr(), libc::AT_FDCWD, b.as_ptr(), libc::RENAME_EXCHANGE) };
    if r == 0 { Ok(()) } else { Err(std::io::Error::last_os_error()) }
}

/// True while /proc/mounts lists a devcloud FUSE mount at exactly `dir`.
/// /proc/mounts names the real path, so a symlinked ancestor is resolved first (the parent only: `dir` itself is a mount and is never stat-ed).
fn real_path(dir: &Path) -> PathBuf {
    match (dir.parent().and_then(|p| p.canonicalize().ok()), dir.file_name()) { (Some(p), Some(n)) => p.join(n), _ => dir.to_path_buf() }
}
fn mounted(dir: &Path) -> bool { let real = real_path(dir); stale_mounts(&std::fs::read_to_string("/proc/mounts").unwrap_or_default(), &real).iter().any(|m| *m == real) }

/// Retries a plain `fusermount3 -u` until it works (EBUSY while a request, a shell cwd or an open file holds the mount), then exchanges the staged dir in.
/// Ends when the swap is done or the mount is gone; the daemon exiting ends it too (the mount dies with it, recover() keeps the staged dir's data).
fn spawn_swap(pending: Arc<Mutex<HashMap<PathBuf, PathBuf>>>, dir: PathBuf, staged: PathBuf) {
    std::thread::spawn(move || {
        let mut wait = Duration::from_millis(50);
        loop {
            std::thread::sleep(wait);
            wait = (wait * 2).min(Duration::from_secs(1));
            if mounted(&dir) {
                let ok = std::process::Command::new("fusermount3").arg("-u").arg(&dir).stderr(std::process::Stdio::null()).status().map(|s| s.success()).unwrap_or(false);
                if !ok { continue; }
            }
            match exchange(&staged, &dir) {
                Ok(()) => { let _ = std::fs::remove_dir(&staged); trace(format!("swapped {} into place", dir.display())); break; }
                // still mounted (a new holder, or the unmount has not settled): stay pending and retry
                Err(e) if e.raw_os_error() == Some(libc::EBUSY) && mounted(&dir) => continue,
                Err(e) => { trace(format!("swap {} failed: {e}", dir.display())); break; }
            }
        }
        pending.lock().unwrap().remove(&dir);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stale_mounts_picks_only_devcloud_fuse_under_root() {
        let t = "devcloud /home/k/Dev/A\\040b fuse rw 0 0\ndevcloud /elsewhere/X fuse rw 0 0\nother /home/k/Dev/Y fuse rw 0 0\ndevcloud /home/k/Dev/Z ext4 rw 0 0\ndevcloud /home/k/Dev/K fuse.devcloud rw 0 0\n";
        assert_eq!(stale_mounts(t, Path::new("/home/k/Dev")), vec![PathBuf::from("/home/k/Dev/A b"), PathBuf::from("/home/k/Dev/K")]);
    }

    /// DefaultPermissions: a Windows-mirrored archive (mode 0) must still be listable, and belongs to the mounting user.
    #[test]
    fn stub_attrs_have_usable_modes_and_owner() {
        let e = |kind, mode| Entry { rel_path: "x".into(), kind, size: 7, mtime: 5, mode, target: None };
        for (kind, mode, perm) in [(Kind::Dir, 0, 0o755), (Kind::File, 0, 0o644), (Kind::Symlink, 0, 0o777), (Kind::File, 0o600, 0o600)] {
            let a = stub_attr(3, &e(kind, mode), 1000, 1001);
            assert_eq!((a.perm, a.uid, a.gid, a.size), (perm, 1000, 1001, 7));
        }
    }

    /// The request "pid" is a thread id: every thread of the daemon is itself, not only the main one.
    #[test]
    fn every_own_thread_is_self() {
        assert!(is_self(std::process::id()));
        let tid = std::thread::spawn(|| is_self(unsafe { libc::syscall(libc::SYS_gettid) } as u32)).join().unwrap();
        assert!(tid);
        assert!(!is_self(1));
    }
}

/// Is the calling thread one of this process? Its own reads must never restore a stub.
fn is_self(tid: u32) -> bool { Path::new("/proc/self/task").join(tid.to_string()).exists() }

/// Attributes of a stub child from the manifest. `mode` 0 = the archive has none (Windows).
fn stub_attr(ino: u64, e: &Entry, uid: u32, gid: u32) -> FileAttr {
    let (kind, fallback) = match e.kind { Kind::Dir => (FileType::Directory, 0o755), Kind::File => (FileType::RegularFile, 0o644), Kind::Symlink => (FileType::Symlink, 0o777) };
    let t = UNIX_EPOCH + Duration::from_secs(e.mtime);
    let perm = if e.mode == 0 { fallback } else { (e.mode & 0o7777) as u16 };
    let size = if e.kind == Kind::Symlink { e.target.as_ref().map_or(e.size, |t| t.len() as u64) } else { e.size };
    FileAttr { ino, size, blocks: size.div_ceil(512), atime: t, mtime: t, ctime: t, crtime: t, kind, perm, nlink: if e.kind == Kind::Dir { 2 } else { 1 }, uid, gid, rdev: 0, blksize: 4096, flags: 0 }
}

struct Gate {
    project: String,
    mount: Arc<Mount>,
    hydrate: Arc<OnceLock<HydrateFn>>,
    tree: Arc<OnceLock<TreeFn>>,
    inodes: Mutex<Inodes>,
    /// open file handles (fh -> file), opened once in open()/create() and closed in release()
    files: Mutex<HashMap<u64, Arc<std::fs::File>>>,
    next_fh: AtomicU64,
    ignore: Vec<String>,
    root_attr_from: PathBuf,
}

/// ino-1 -> rel path ("" = root), plus the reverse map so a lookup is O(1).
struct Inodes { v: Vec<PathBuf>, m: HashMap<PathBuf, u64> }

const TTL: Duration = Duration::from_secs(0);

fn attr(ino: u64, m: &std::fs::Metadata) -> FileAttr {
    let ft = m.file_type();
    let kind = if ft.is_dir() { FileType::Directory } else if ft.is_symlink() { FileType::Symlink } else { FileType::RegularFile };
    let t = |s: i64| UNIX_EPOCH + Duration::from_secs(s.max(0) as u64);
    FileAttr { ino, size: m.size(), blocks: m.blocks(), atime: t(m.atime()), mtime: t(m.mtime()), ctime: t(m.ctime()), crtime: t(m.ctime()), kind, perm: (m.mode() & 0o7777) as u16, nlink: m.nlink() as u32, uid: m.uid(), gid: m.gid(), rdev: 0, blksize: 4096, flags: 0 }
}

impl Gate {
    /// Names a process goes by: comm (truncated to 15 chars and renamed per thread by GLib pools), exe basename, argv[0] basename.
    fn who(pid: u32) -> Vec<String> {
        let rd = |f: &str| std::fs::read(format!("/proc/{pid}/{f}")).unwrap_or_default();
        let base = |s: &str| s.rsplit('/').next().unwrap_or("").to_string();
        let comm = String::from_utf8_lossy(&rd("comm")).trim().to_string();
        let exe = std::fs::read_link(format!("/proc/{pid}/exe")).map(|p| base(&p.to_string_lossy())).unwrap_or_default();
        let argv0 = base(&String::from_utf8_lossy(rd("cmdline").split(|b| *b == 0).next().unwrap_or(&[])));
        vec![comm, exe, argv0]
    }
    fn hydrated(&self) -> bool { self.mount.dirfd.lock().unwrap().is_some() }
    /// The manifest of the evicted project. Unavailable (share away, no manifest yet) fails the query: it never restores instead.
    fn stub_tree(&self) -> std::result::Result<Arc<IndexedTree>, i32> {
        let f = self.tree.get().ok_or(libc::EIO)?;
        f(&self.project).map_err(|e| { trace(format!("tree {}: {e}", self.project)); libc::EHOSTUNREACH })
    }
    fn stub_attr(&self, ino: u64, e: &Entry) -> std::result::Result<FileAttr, i32> {
        let m = std::fs::metadata(&self.root_attr_from).map_err(|_| libc::EIO)?;
        Ok(stub_attr(ino, e, m.uid(), m.gid()))
    }
    /// Block until the project is local. Scanner processes and this daemon itself get EAGAIN instead of triggering a restore.
    fn ensure(&self, req: &Request, op: &str, ino: u64, name: Option<&OsStr>) -> std::result::Result<(), i32> {
        if self.hydrated() { return Ok(()); }
        if is_self(req.pid()) { return Err(libc::EAGAIN); }
        let _g = self.mount.once.lock().unwrap();
        if self.hydrated() { return Ok(()); }
        let w = Self::who(req.pid());
        trace(format!("ensure project={} pid={} who={w:?}", self.project, req.pid()));
        let t15 = |s: &String| s.chars().take(15).collect::<String>();
        if w.iter().any(|n| !n.is_empty() && self.ignore.iter().any(|i| i == n || t15(i) == *n)) { return Err(libc::EAGAIN); }
        let h = self.hydrate.get().ok_or(libc::EIO)?;
        let mut rel = self.rel(ino).unwrap_or_default();
        if let Some(n) = name { rel.push(n); }
        match h(&self.project, &format!("{op} {} ({})", rel.display(), if w[1].is_empty() { &w[0] } else { &w[1] })) {
            Ok(_) if self.hydrated() => Ok(()),
            Ok(_) => Err(libc::EIO),
            Err(Error::RemoteUnreachable(_)) => Err(libc::EHOSTUNREACH), // P1 contract: no hang off-LAN
            Err(e) => { trace(format!("hydrate failed: {e}")); Err(libc::EIO) }
        }
    }
    fn real(&self, rel: &Path) -> Option<PathBuf> {
        let g = self.mount.dirfd.lock().unwrap();
        Some(PathBuf::from(format!("/proc/self/fd/{}", g.as_ref()?.as_raw_fd())).join(rel))
    }
    fn rel(&self, ino: u64) -> Option<PathBuf> { self.inodes.lock().unwrap().v.get((ino as usize).checked_sub(1)?).cloned() }
    fn ino_of(&self, rel: PathBuf) -> u64 {
        let mut t = self.inodes.lock().unwrap();
        if let Some(i) = t.m.get(&rel) { return *i; }
        t.v.push(rel.clone());
        let i = t.v.len() as u64;
        t.m.insert(rel, i);
        i
    }
    /// The handle `fh` opened by open()/create(), else a fresh open of `ino` (fh 0 or a handle the kernel made before the swap).
    fn file(&self, ino: u64, fh: u64, write: bool) -> std::io::Result<Arc<std::fs::File>> {
        if let Some(f) = self.files.lock().unwrap().get(&fh) { return Ok(f.clone()); }
        let p = self.rel(ino).and_then(|r| self.real(&r)).ok_or_else(|| std::io::Error::from_raw_os_error(libc::EIO))?;
        Ok(Arc::new(std::fs::OpenOptions::new().read(!write).write(write).open(p)?))
    }
    fn add_file(&self, f: std::fs::File) -> u64 {
        let fh = self.next_fh.fetch_add(1, Ordering::Relaxed);
        self.files.lock().unwrap().insert(fh, Arc::new(f));
        fh
    }
}

impl Filesystem for Gate {
    fn getattr(&mut self, _req: &Request, ino: u64, _fh: Option<u64>, reply: ReplyAttr) {
        let rel = self.rel(ino).unwrap_or_default();
        if rel.as_os_str().is_empty() && !self.hydrated() {
            // Stub root: answer without hydrating so parent listings and stat storms stay free.
            return match std::fs::metadata(&self.root_attr_from) { Ok(m) => { let mut a = attr(1, &m); a.kind = FileType::Directory; reply.attr(&TTL, &a) } Err(_) => reply.error(libc::EIO) };
        }
        if !self.hydrated() {
            let a = self.stub_tree().and_then(|t| t.get(&rel.to_string_lossy()).ok_or(libc::ENOENT).and_then(|e| self.stub_attr(ino, e)));
            return match a { Ok(a) => reply.attr(&TTL, &a), Err(e) => reply.error(e) };
        }
        match self.real(&rel).map(std::fs::symlink_metadata) { Some(Ok(m)) => reply.attr(&TTL, &attr(ino, &m)), _ => reply.error(libc::ENOENT) }
    }
    fn lookup(&mut self, _req: &Request, parent: u64, name: &OsStr, reply: ReplyEntry) {
        let rel = self.rel(parent).unwrap_or_default().join(name);
        if !self.hydrated() {
            let a = self.stub_tree().and_then(|t| {
                let e = rel.to_str().and_then(|r| t.get(r)).ok_or(libc::ENOENT)?;
                self.stub_attr(self.ino_of(rel.clone()), e)
            });
            return match a { Ok(a) => reply.entry(&TTL, &a, 0), Err(e) => reply.error(e) };
        }
        match self.real(&rel).map(std::fs::symlink_metadata) {
            Some(Ok(m)) => { let ino = self.ino_of(rel); reply.entry(&TTL, &attr(ino, &m), 0) }
            _ => reply.error(libc::ENOENT),
        }
    }
    fn readdir(&mut self, _req: &Request, ino: u64, _fh: u64, off: i64, mut reply: ReplyDirectory) {
        let rel = self.rel(ino).unwrap_or_default();
        if !self.hydrated() {
            let t = match self.stub_tree() { Ok(t) => t, Err(e) => return reply.error(e) };
            let dir = rel.to_string_lossy();
            if t.get(&dir).map(|e| e.kind) != Some(Kind::Dir) { return reply.error(libc::ENOENT); }
            for (i, name) in t.children(&dir).iter().enumerate().skip(off as usize) {
                let child = rel.join(name);
                let kind = match t.get(&child.to_string_lossy()).map(|e| e.kind) { Some(Kind::Dir) => FileType::Directory, Some(Kind::Symlink) => FileType::Symlink, _ => FileType::RegularFile };
                if reply.add(self.ino_of(child), i as i64 + 1, kind, name) { break; }
            }
            return reply.ok();
        }
        let Some(Ok(rd)) = self.real(&rel).map(std::fs::read_dir) else { return reply.error(libc::ENOENT) };
        for (i, e) in rd.flatten().enumerate().skip(off as usize) {
            let kind = match e.file_type() { Ok(t) if t.is_dir() => FileType::Directory, Ok(t) if t.is_symlink() => FileType::Symlink, _ => FileType::RegularFile };
            let child = self.ino_of(rel.join(e.file_name()));
            if reply.add(child, i as i64 + 1, kind, e.file_name()) { break; }
        }
        reply.ok();
    }
    fn readlink(&mut self, _req: &Request, ino: u64, reply: ReplyData) {
        if !self.hydrated() {
            let rel = self.rel(ino).unwrap_or_default();
            return match self.stub_tree().and_then(|t| t.get(&rel.to_string_lossy()).and_then(|e| e.target.clone()).ok_or(libc::ENOENT)) { Ok(t) => reply.data(t.as_bytes()), Err(e) => reply.error(e) };
        }
        match self.rel(ino).and_then(|r| self.real(&r)).map(std::fs::read_link) { Some(Ok(t)) => reply.data(t.as_os_str().as_bytes()), _ => reply.error(libc::EIO) }
    }
    fn open(&mut self, req: &Request, ino: u64, flags: i32, reply: ReplyOpen) {
        if let Err(e) = self.ensure(req, "open", ino, None) { return reply.error(e); }
        let Some(p) = self.rel(ino).and_then(|r| self.real(&r)) else { return reply.error(libc::EIO) };
        use std::os::unix::fs::OpenOptionsExt;
        let acc = flags & libc::O_ACCMODE;
        // create/excl/trunc were already applied by create()/setattr(); the rest (O_APPEND, O_SYNC, ...) is passed on
        match std::fs::OpenOptions::new().read(acc != libc::O_WRONLY).write(acc != libc::O_RDONLY).custom_flags(flags & !(libc::O_ACCMODE | libc::O_CREAT | libc::O_EXCL | libc::O_TRUNC)).open(p) {
            Ok(f) => reply.opened(self.add_file(f), 0),
            Err(e) => reply.error(e.raw_os_error().unwrap_or(libc::EIO)),
        }
    }
    fn release(&mut self, _req: &Request, _ino: u64, fh: u64, _fl: i32, _lo: Option<u64>, _flush: bool, reply: ReplyEmpty) {
        self.files.lock().unwrap().remove(&fh);
        reply.ok();
    }
    fn read(&mut self, _req: &Request, ino: u64, fh: u64, off: i64, size: u32, _fl: i32, _lo: Option<u64>, reply: ReplyData) {
        use std::os::unix::fs::FileExt;
        let mut buf = vec![0u8; size as usize];
        match self.file(ino, fh, false).and_then(|f| f.read_at(&mut buf, off as u64)) { Ok(n) => reply.data(&buf[..n]), Err(e) => reply.error(e.raw_os_error().unwrap_or(libc::EIO)) }
    }
    // Write side: the first access may be a write. It is applied to the staged folder (same inodes as after the swap), so nothing is lost.
    fn create(&mut self, req: &Request, parent: u64, name: &OsStr, mode: u32, umask: u32, flags: i32, reply: ReplyCreate) {
        if let Err(e) = self.ensure(req, "create", parent, Some(name)) { return reply.error(e); }
        let rel = self.rel(parent).unwrap_or_default().join(name);
        let Some(p) = self.real(&rel) else { return reply.error(libc::EIO) };
        use std::os::unix::fs::OpenOptionsExt;
        let acc = flags & libc::O_ACCMODE;
        let opened = std::fs::OpenOptions::new().read(acc != libc::O_WRONLY).write(true).create(true).truncate(flags & libc::O_TRUNC != 0).mode(mode & !umask).custom_flags(flags & libc::O_APPEND).open(&p);
        match opened.and_then(|f| { let m = f.metadata()?; Ok((f, m)) }) {
            Ok((f, m)) => { let ino = self.ino_of(rel); reply.created(&TTL, &attr(ino, &m), 0, self.add_file(f), 0) }
            Err(e) => reply.error(e.raw_os_error().unwrap_or(libc::EIO)),
        }
    }
    fn write(&mut self, _req: &Request, ino: u64, fh: u64, off: i64, data: &[u8], _wf: u32, _fl: i32, _lo: Option<u64>, reply: ReplyWrite) {
        use std::os::unix::fs::FileExt;
        match self.file(ino, fh, true).and_then(|f| f.write_all_at(data, off as u64)) { Ok(()) => reply.written(data.len() as u32), Err(e) => reply.error(e.raw_os_error().unwrap_or(libc::EIO)) }
    }
    fn mkdir(&mut self, req: &Request, parent: u64, name: &OsStr, mode: u32, umask: u32, reply: ReplyEntry) {
        if let Err(e) = self.ensure(req, "mkdir", parent, Some(name)) { return reply.error(e); }
        let rel = self.rel(parent).unwrap_or_default().join(name);
        let Some(p) = self.real(&rel) else { return reply.error(libc::EIO) };
        use std::os::unix::fs::DirBuilderExt;
        match std::fs::DirBuilder::new().mode(mode & !umask).create(&p).and_then(|_| std::fs::symlink_metadata(&p)) {
            Ok(m) => { let ino = self.ino_of(rel); reply.entry(&TTL, &attr(ino, &m), 0) }
            Err(e) => reply.error(e.raw_os_error().unwrap_or(libc::EIO)),
        }
    }
    fn symlink(&mut self, req: &Request, parent: u64, name: &OsStr, target: &Path, reply: ReplyEntry) {
        if let Err(e) = self.ensure(req, "symlink", parent, Some(name)) { return reply.error(e); }
        let rel = self.rel(parent).unwrap_or_default().join(name);
        let Some(p) = self.real(&rel) else { return reply.error(libc::EIO) };
        match std::os::unix::fs::symlink(target, &p).and_then(|_| std::fs::symlink_metadata(&p)) {
            Ok(m) => { let ino = self.ino_of(rel); reply.entry(&TTL, &attr(ino, &m), 0) }
            Err(e) => reply.error(e.raw_os_error().unwrap_or(libc::EIO)),
        }
    }
    fn unlink(&mut self, req: &Request, parent: u64, name: &OsStr, reply: ReplyEmpty) {
        if let Err(e) = self.ensure(req, "unlink", parent, Some(name)) { return reply.error(e); }
        let Some(p) = self.real(&self.rel(parent).unwrap_or_default().join(name)) else { return reply.error(libc::EIO) };
        match std::fs::remove_file(p) { Ok(()) => reply.ok(), Err(e) => reply.error(e.raw_os_error().unwrap_or(libc::EIO)) }
    }
    fn rmdir(&mut self, req: &Request, parent: u64, name: &OsStr, reply: ReplyEmpty) {
        if let Err(e) = self.ensure(req, "rmdir", parent, Some(name)) { return reply.error(e); }
        let Some(p) = self.real(&self.rel(parent).unwrap_or_default().join(name)) else { return reply.error(libc::EIO) };
        match std::fs::remove_dir(p) { Ok(()) => reply.ok(), Err(e) => reply.error(e.raw_os_error().unwrap_or(libc::EIO)) }
    }
    fn rename(&mut self, req: &Request, parent: u64, name: &OsStr, newparent: u64, newname: &OsStr, _flags: u32, reply: ReplyEmpty) {
        if let Err(e) = self.ensure(req, "rename", parent, Some(name)) { return reply.error(e); }
        let (a, b) = (self.real(&self.rel(parent).unwrap_or_default().join(name)), self.real(&self.rel(newparent).unwrap_or_default().join(newname)));
        let (Some(a), Some(b)) = (a, b) else { return reply.error(libc::EIO) };
        match std::fs::rename(a, b) { Ok(()) => reply.ok(), Err(e) => reply.error(e.raw_os_error().unwrap_or(libc::EIO)) }
    }
    fn setattr(&mut self, req: &Request, ino: u64, mode: Option<u32>, _uid: Option<u32>, _gid: Option<u32>, size: Option<u64>, atime: Option<TimeOrNow>, mtime: Option<TimeOrNow>, _ctime: Option<std::time::SystemTime>, _fh: Option<u64>, _crtime: Option<std::time::SystemTime>, _chg: Option<std::time::SystemTime>, _bkup: Option<std::time::SystemTime>, _flags: Option<u32>, reply: ReplyAttr) {
        if let Err(e) = self.ensure(req, "setattr", ino, None) { return reply.error(e); }
        let Some(p) = self.rel(ino).and_then(|r| self.real(&r)) else { return reply.error(libc::EIO) };
        let res = (|| -> std::io::Result<std::fs::Metadata> {
            use std::os::unix::fs::PermissionsExt;
            if let Some(m) = mode { std::fs::set_permissions(&p, std::fs::Permissions::from_mode(m))?; }
            if let Some(s) = size { std::fs::OpenOptions::new().write(true).open(&p)?.set_len(s)?; }
            if atime.is_some() || mtime.is_some() {
                let f = std::fs::OpenOptions::new().write(true).open(&p).or_else(|_| std::fs::File::open(&p))?;
                let t = |x: Option<TimeOrNow>| match x { Some(TimeOrNow::SpecificTime(s)) => Some(s), Some(TimeOrNow::Now) => Some(std::time::SystemTime::now()), None => None };
                let mut times = std::fs::FileTimes::new();
                if let Some(a) = t(atime) { times = times.set_accessed(a); }
                if let Some(m) = t(mtime) { times = times.set_modified(m); }
                f.set_times(times)?;
            }
            std::fs::symlink_metadata(&p)
        })();
        match res { Ok(m) => reply.attr(&TTL, &attr(ino, &m)), Err(e) => reply.error(e.raw_os_error().unwrap_or(libc::EIO)) }
    }
}
