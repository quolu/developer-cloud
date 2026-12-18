//! Linux P1 adapter: rootless FUSE mount over *evicted* project dirs only.
//! Root getattr never hydrates. The first real lookup/readdir/read calls the bound hydrate fn (Core::hydrate), which stages the
//! verified folder and calls `LinuxGate::remove_stub_and_activate_local`: requests are then served from the staged dir
//! (dirfd survives the rename), the mount is lazily detached, and the staged dir is exchanged into place (native fs).
use devcloud_core::{gate::OsTransparentGate, Error, Result};
use fuser::{FileAttr, FileType, Filesystem, MountOption, ReplyAttr, ReplyCreate, ReplyData, ReplyDirectory, ReplyEmpty, ReplyEntry, ReplyWrite, Request, TimeOrNow};
use std::collections::HashMap;
use std::ffi::{CString, OsStr};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, UNIX_EPOCH};

/// Restores one project (Core::hydrate). Bound after Core exists.
pub type HydrateFn = Arc<dyn Fn(&str) -> Result<bool> + Send + Sync>;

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
    /// process names (comm) that get EAGAIN instead of triggering a restore
    ignore_comms: Vec<String>,
}

impl LinuxGate {
    /// A killed daemon leaves its FUSE mounts dead (ENOTCONN); detach those under `root` before anything stats or re-mounts them.
    pub fn new(root: &Path, ignore_comms: Vec<String>) -> Arc<Self> {
        for mp in stale_mounts(&std::fs::read_to_string("/proc/mounts").unwrap_or_default(), root) { detach(&mp); }
        Arc::new(Self { mounts: Mutex::new(HashMap::new()), hydrate: Arc::new(OnceLock::new()), ignore_comms })
    }
    pub fn bind(&self, f: HydrateFn) { let _ = self.hydrate.set(f); }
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
        let fs = Gate { project: dir.file_name().unwrap().to_string_lossy().into_owned(), mount: m, hydrate: self.hydrate.clone(), inodes: Mutex::new(vec![PathBuf::new()]), ignore: self.ignore_comms.clone(), root_attr_from: dir.parent().unwrap().to_path_buf() };
        let d = dir.to_path_buf();
        // mount2 blocks for the life of the mount; it returns after the lazy detach once handles drain.
        std::thread::spawn(move || { if let Err(e) = fuser::mount2(fs, &d, &[MountOption::FSName("devcloud".into()), MountOption::DefaultPermissions]) { trace(format!("mount2 {}: {e}", d.display())); } });
        for _ in 0..100 { if self.is_stub(dir) { return Ok(()); } std::thread::sleep(Duration::from_millis(50)); }
        Err(Error::Invalid(devcloud_core::Problem::FuseMissing)) // shortcut: a mount that never appears is reported as missing fuse3, the usual cause
    }

    fn remove_stub_and_activate_local(&self, dir: &Path, staged: &Path) -> Result<()> {
        let m = self.mounts.lock().unwrap().remove(dir);
        if let Some(m) = &m { *m.dirfd.lock().unwrap() = Some(std::fs::File::open(staged).map_err(io)?); }
        // Never stat the mount path here: this runs inside a FUSE request handler and the session loop is single threaded.
        // A registered mount is attached; only an unregistered dir (external call, no pending request) may be probed.
        if m.is_some() || self.is_stub(dir) {
            let st = std::process::Command::new("fusermount3").arg("-uz").arg(dir).status().map_err(io)?;
            if !st.success() { return Err(Error::State("fusermount3 -uz failed".into())); }
        }
        // Lazy detach is immediate for new lookups; the underlying plain dir is visible now.
        let (a, b) = (CString::new(staged.as_os_str().as_bytes()).unwrap(), CString::new(dir.as_os_str().as_bytes()).unwrap());
        let r = unsafe { libc::syscall(libc::SYS_renameat2, libc::AT_FDCWD, a.as_ptr(), libc::AT_FDCWD, b.as_ptr(), libc::RENAME_EXCHANGE) };
        if r != 0 { return Err(io(std::io::Error::last_os_error())); }
        Ok(()) // committed; Core::hydrate keeps whatever was written into the old stub dir (now at `staged`) and rmdirs it
    }

    fn is_attached(&self, dir: &Path) -> Option<bool> { self.mounts.lock().unwrap().contains_key(dir).then_some(true) }

    fn is_stub(&self, dir: &Path) -> bool {
        match (dev(dir), dir.parent().and_then(dev)) { (Some(a), Some(b)) => a != b, _ => false }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stale_mounts_picks_only_devcloud_fuse_under_root() {
        let t = "devcloud /home/k/Dev/A\\040b fuse rw 0 0\ndevcloud /elsewhere/X fuse rw 0 0\nother /home/k/Dev/Y fuse rw 0 0\ndevcloud /home/k/Dev/Z ext4 rw 0 0\ndevcloud /home/k/Dev/K fuse.devcloud rw 0 0\n";
        assert_eq!(stale_mounts(t, Path::new("/home/k/Dev")), vec![PathBuf::from("/home/k/Dev/A b"), PathBuf::from("/home/k/Dev/K")]);
    }
}

struct Gate {
    project: String,
    mount: Arc<Mount>,
    hydrate: Arc<OnceLock<HydrateFn>>,
    inodes: Mutex<Vec<PathBuf>>, // ino-1 -> rel path ("" = root)
    ignore: Vec<String>,
    root_attr_from: PathBuf,
}

const TTL: Duration = Duration::from_secs(0);

fn attr(ino: u64, m: &std::fs::Metadata) -> FileAttr {
    let ft = m.file_type();
    let kind = if ft.is_dir() { FileType::Directory } else if ft.is_symlink() { FileType::Symlink } else { FileType::RegularFile };
    let t = |s: i64| UNIX_EPOCH + Duration::from_secs(s.max(0) as u64);
    FileAttr { ino, size: m.size(), blocks: m.blocks(), atime: t(m.atime()), mtime: t(m.mtime()), ctime: t(m.ctime()), crtime: t(m.ctime()), kind, perm: (m.mode() & 0o7777) as u16, nlink: m.nlink() as u32, uid: m.uid(), gid: m.gid(), rdev: 0, blksize: 4096, flags: 0 }
}

fn is_volume_probe(n: &OsStr) -> bool {
    let n = n.to_string_lossy();
    n == ".Trash" || n.starts_with(".Trash-") || matches!(n.as_ref(), ".hidden" | ".xdg-volume-info" | "autorun.inf" | ".directory" | "BDMV" | "VIDEO_TS" | "DCIM")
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
    /// Block until the project is local. Scanner processes get EAGAIN instead of triggering a restore.
    fn ensure(&self, req: &Request) -> std::result::Result<(), i32> {
        if self.hydrated() { return Ok(()); }
        let _g = self.mount.once.lock().unwrap();
        if self.hydrated() { return Ok(()); }
        let w = Self::who(req.pid());
        trace(format!("ensure project={} pid={} who={w:?}", self.project, req.pid()));
        let t15 = |s: &String| s.chars().take(15).collect::<String>();
        if w.iter().any(|n| !n.is_empty() && self.ignore.iter().any(|i| i == n || t15(i) == *n)) { return Err(libc::EAGAIN); }
        let h = self.hydrate.get().ok_or(libc::EIO)?;
        match h(&self.project) {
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
    fn rel(&self, ino: u64) -> Option<PathBuf> { self.inodes.lock().unwrap().get(ino as usize - 1).cloned() }
    fn ino_of(&self, rel: PathBuf) -> u64 {
        let mut v = self.inodes.lock().unwrap();
        if let Some(i) = v.iter().position(|p| *p == rel) { return i as u64 + 1; }
        v.push(rel);
        v.len() as u64
    }
}

impl Filesystem for Gate {
    fn getattr(&mut self, req: &Request, ino: u64, _fh: Option<u64>, reply: ReplyAttr) {
        let rel = self.rel(ino).unwrap_or_default();
        if rel.as_os_str().is_empty() && !self.hydrated() {
            // Stub root: answer without hydrating so parent listings and stat storms stay free.
            return match std::fs::metadata(&self.root_attr_from) { Ok(m) => { let mut a = attr(1, &m); a.kind = FileType::Directory; reply.attr(&TTL, &a) } Err(_) => reply.error(libc::EIO) };
        }
        if let Err(e) = self.ensure(req) { return reply.error(e); }
        match self.real(&rel).map(std::fs::symlink_metadata) { Some(Ok(m)) => reply.attr(&TTL, &attr(ino, &m)), _ => reply.error(libc::ENOENT) }
    }
    fn lookup(&mut self, req: &Request, parent: u64, name: &OsStr, reply: ReplyEntry) {
        // Desktop volume probes (GIO trash worker, autorun, ...) hit every mount root; they must not restore a project.
        if parent == 1 && !self.hydrated() && is_volume_probe(name) { return reply.error(libc::ENOENT); }
        if let Err(e) = self.ensure(req) { return reply.error(e); }
        let rel = self.rel(parent).unwrap_or_default().join(name);
        match self.real(&rel).map(std::fs::symlink_metadata) {
            Some(Ok(m)) => { let ino = self.ino_of(rel); reply.entry(&TTL, &attr(ino, &m), 0) }
            _ => reply.error(libc::ENOENT),
        }
    }
    fn readdir(&mut self, req: &Request, ino: u64, _fh: u64, off: i64, mut reply: ReplyDirectory) {
        if let Err(e) = self.ensure(req) { return reply.error(e); }
        let rel = self.rel(ino).unwrap_or_default();
        let Some(Ok(rd)) = self.real(&rel).map(std::fs::read_dir) else { return reply.error(libc::ENOENT) };
        for (i, e) in rd.flatten().enumerate().skip(off as usize) {
            let kind = match e.file_type() { Ok(t) if t.is_dir() => FileType::Directory, Ok(t) if t.is_symlink() => FileType::Symlink, _ => FileType::RegularFile };
            let child = self.ino_of(rel.join(e.file_name()));
            if reply.add(child, i as i64 + 1, kind, e.file_name()) { break; }
        }
        reply.ok();
    }
    fn readlink(&mut self, _req: &Request, ino: u64, reply: ReplyData) {
        match self.rel(ino).and_then(|r| self.real(&r)).map(std::fs::read_link) { Some(Ok(t)) => reply.data(t.as_os_str().as_bytes()), _ => reply.error(libc::EIO) }
    }
    fn read(&mut self, _req: &Request, ino: u64, _fh: u64, off: i64, size: u32, _fl: i32, _lo: Option<u64>, reply: ReplyData) {
        use std::os::unix::fs::FileExt;
        let Some(p) = self.rel(ino).and_then(|r| self.real(&r)) else { return reply.error(libc::EIO) };
        let mut buf = vec![0u8; size as usize];
        match std::fs::File::open(p).and_then(|f| f.read_at(&mut buf, off as u64)) { Ok(n) => reply.data(&buf[..n]), Err(e) => reply.error(e.raw_os_error().unwrap_or(libc::EIO)) }
    }
    // Write side: the first access may be a write. It is applied to the staged folder (same inodes as after the swap), so nothing is lost.
    fn create(&mut self, req: &Request, parent: u64, name: &OsStr, mode: u32, umask: u32, _flags: i32, reply: ReplyCreate) {
        if let Err(e) = self.ensure(req) { return reply.error(e); }
        let rel = self.rel(parent).unwrap_or_default().join(name);
        let Some(p) = self.real(&rel) else { return reply.error(libc::EIO) };
        use std::os::unix::fs::OpenOptionsExt;
        match std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(mode & !umask).open(&p).and_then(|_| std::fs::symlink_metadata(&p)) {
            Ok(m) => { let ino = self.ino_of(rel); reply.created(&TTL, &attr(ino, &m), 0, 0, 0) }
            Err(e) => reply.error(e.raw_os_error().unwrap_or(libc::EIO)),
        }
    }
    fn write(&mut self, _req: &Request, ino: u64, _fh: u64, off: i64, data: &[u8], _wf: u32, _fl: i32, _lo: Option<u64>, reply: ReplyWrite) {
        use std::os::unix::fs::FileExt;
        let Some(p) = self.rel(ino).and_then(|r| self.real(&r)) else { return reply.error(libc::EIO) };
        match std::fs::OpenOptions::new().write(true).open(p).and_then(|f| f.write_all_at(data, off as u64)) { Ok(()) => reply.written(data.len() as u32), Err(e) => reply.error(e.raw_os_error().unwrap_or(libc::EIO)) }
    }
    fn mkdir(&mut self, req: &Request, parent: u64, name: &OsStr, mode: u32, umask: u32, reply: ReplyEntry) {
        if let Err(e) = self.ensure(req) { return reply.error(e); }
        let rel = self.rel(parent).unwrap_or_default().join(name);
        let Some(p) = self.real(&rel) else { return reply.error(libc::EIO) };
        use std::os::unix::fs::DirBuilderExt;
        match std::fs::DirBuilder::new().mode(mode & !umask).create(&p).and_then(|_| std::fs::symlink_metadata(&p)) {
            Ok(m) => { let ino = self.ino_of(rel); reply.entry(&TTL, &attr(ino, &m), 0) }
            Err(e) => reply.error(e.raw_os_error().unwrap_or(libc::EIO)),
        }
    }
    fn symlink(&mut self, req: &Request, parent: u64, name: &OsStr, target: &Path, reply: ReplyEntry) {
        if let Err(e) = self.ensure(req) { return reply.error(e); }
        let rel = self.rel(parent).unwrap_or_default().join(name);
        let Some(p) = self.real(&rel) else { return reply.error(libc::EIO) };
        match std::os::unix::fs::symlink(target, &p).and_then(|_| std::fs::symlink_metadata(&p)) {
            Ok(m) => { let ino = self.ino_of(rel); reply.entry(&TTL, &attr(ino, &m), 0) }
            Err(e) => reply.error(e.raw_os_error().unwrap_or(libc::EIO)),
        }
    }
    fn unlink(&mut self, req: &Request, parent: u64, name: &OsStr, reply: ReplyEmpty) {
        if let Err(e) = self.ensure(req) { return reply.error(e); }
        let Some(p) = self.real(&self.rel(parent).unwrap_or_default().join(name)) else { return reply.error(libc::EIO) };
        match std::fs::remove_file(p) { Ok(()) => reply.ok(), Err(e) => reply.error(e.raw_os_error().unwrap_or(libc::EIO)) }
    }
    fn rmdir(&mut self, req: &Request, parent: u64, name: &OsStr, reply: ReplyEmpty) {
        if let Err(e) = self.ensure(req) { return reply.error(e); }
        let Some(p) = self.real(&self.rel(parent).unwrap_or_default().join(name)) else { return reply.error(libc::EIO) };
        match std::fs::remove_dir(p) { Ok(()) => reply.ok(), Err(e) => reply.error(e.raw_os_error().unwrap_or(libc::EIO)) }
    }
    fn rename(&mut self, req: &Request, parent: u64, name: &OsStr, newparent: u64, newname: &OsStr, _flags: u32, reply: ReplyEmpty) {
        if let Err(e) = self.ensure(req) { return reply.error(e); }
        let (a, b) = (self.real(&self.rel(parent).unwrap_or_default().join(name)), self.real(&self.rel(newparent).unwrap_or_default().join(newname)));
        let (Some(a), Some(b)) = (a, b) else { return reply.error(libc::EIO) };
        match std::fs::rename(a, b) { Ok(()) => reply.ok(), Err(e) => reply.error(e.raw_os_error().unwrap_or(libc::EIO)) }
    }
    fn setattr(&mut self, req: &Request, ino: u64, mode: Option<u32>, _uid: Option<u32>, _gid: Option<u32>, size: Option<u64>, atime: Option<TimeOrNow>, mtime: Option<TimeOrNow>, _ctime: Option<std::time::SystemTime>, _fh: Option<u64>, _crtime: Option<std::time::SystemTime>, _chg: Option<std::time::SystemTime>, _bkup: Option<std::time::SystemTime>, _flags: Option<u32>, reply: ReplyAttr) {
        if let Err(e) = self.ensure(req) { return reply.error(e); }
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
