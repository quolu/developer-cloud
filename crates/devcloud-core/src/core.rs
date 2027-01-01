//! DevCloudCore (Port P2): hydrate / mirror_if_dirty / evict_if_eligible / status / pin / unpin.
use crate::activity::{Activity, Row, State};
use crate::archive::{self, Meta};
use crate::config::{Config, MountConfig};
use crate::events::{Event, EventBus};
use crate::gate::{staged_path, OsTransparentGate};
use crate::safety::SafetyGuard;
use crate::tree::{self, IndexedTree};
use crate::{Error, Result};
use std::fs::{self, File};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// An empty folder is never a whole project: after a crash it is an unmounted stub whose archive is the only copy.
/// Empty, or holding only the gate's marker file (an offline stub left by an older CLI): no user data either way.
fn dir_is_empty(dir: &std::path::Path) -> bool { fs::read_dir(dir).map(|r| r.flatten().all(|e| e.file_name() == crate::gate::STUB_MARKER)).unwrap_or(false) }

/// The gate of a Core with no OS gate: it serves no stub and refuses to install or remove one.
struct NoGate;
impl OsTransparentGate for NoGate {
    fn install_stub(&self, _: &std::path::Path) -> Result<()> { Err(Error::State("no OS gate in this process".into())) }
    fn remove_stub_and_activate_local(&self, _: &std::path::Path, _: &std::path::Path) -> Result<()> { Err(Error::State("no OS gate in this process".into())) }
    fn is_stub(&self, _: &std::path::Path) -> bool { false }
}

/// `base` inside `dir`, or `base-1`, `base-2`, ...: the first name that is free, so two recoveries in one second never collide.
fn unique_in(dir: &std::path::Path, base: &str) -> PathBuf {
    let mut to = dir.join(base);
    let mut n = 1;
    while to.symlink_metadata().is_ok() { to = dir.join(format!("{base}-{n}")); n += 1; }
    to
}

/// Removes the marker file of a marker-only folder (an offline stub, or a stub that never mounted) so the folder is really empty.
fn clear_marker(dir: &std::path::Path) { let _ = fs::remove_file(dir.join(crate::gate::STUB_MARKER)); }

/// Moves `from` to `to` without ever replacing something that is already there (AlreadyExists instead). Files go through a hard link (atomic, fails if `to` exists), folders through create_dir + rename.
pub(crate) fn move_noreplace(from: &std::path::Path, to: &std::path::Path) -> std::io::Result<()> {
    let m = fs::symlink_metadata(from)?;
    // Windows: a link or junction is renamed as itself (a hard link would not carry a folder link)
    #[cfg(windows)]
    if m.file_type().is_symlink() { if to.symlink_metadata().is_ok() { return Err(std::io::ErrorKind::AlreadyExists.into()); } return fs::rename(from, to); }
    if m.is_dir() {
        #[cfg(unix)]
        { fs::create_dir(to)?; if let Err(e) = fs::rename(from, to) { let _ = fs::remove_dir(to); return Err(e); } return Ok(()); }
        #[cfg(not(unix))]
        { if to.symlink_metadata().is_ok() { return Err(std::io::ErrorKind::AlreadyExists.into()); } return fs::rename(from, to); }
    }
    fs::hard_link(from, to)?;
    fs::remove_file(from)
}

/// `dir/name`, or `dir/name (2)`, `(3)`... when that name is taken, so a second file of the same name never replaces the first.
fn place_unique(from: &std::path::Path, dir: &std::path::Path, name: &std::ffi::OsStr) -> std::io::Result<()> {
    let p = std::path::Path::new(name);
    let (stem, ext) = (p.file_stem().unwrap_or(name).to_string_lossy().into_owned(), p.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default());
    for n in 1u32.. {
        let to = if n == 1 { dir.join(name) } else { dir.join(format!("{stem} ({n}){ext}")) };
        match move_noreplace(from, &to) { Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue, r => return r }
    }
    unreachable!()
}

/// Moves the entries of `staged` into `dir`, which may already hold part (or all) of the same tree (a placeholder an earlier, cut-off restore filled).
/// Never replaces: a free name is renamed in, two folders are merged, a byte-identical file is dropped, and a different file stays where it is while the
/// staged copy goes to `rec` (created on demand). `staged` is left empty. Returns true if `rec` was used.
pub fn merge_into(staged: &std::path::Path, dir: &std::path::Path, rec: &std::path::Path) -> std::io::Result<bool> {
    let mut used = false;
    for e in fs::read_dir(staged)? {
        let (from, name) = { let e = e?; (e.path(), e.file_name()) };
        let to = dir.join(&name);
        match move_noreplace(&from, &to) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                let (fm, tm) = (fs::symlink_metadata(&from)?, fs::symlink_metadata(&to)?);
                if fm.is_dir() && tm.is_dir() { used |= merge_into(&from, &to, &rec.join(&name))?; fs::remove_dir(&from)?; }
                else if fm.is_file() && tm.is_file() && same_bytes(&from, &to)? { fs::remove_file(&from)?; }
                else if fm.file_type().is_symlink() && tm.file_type().is_symlink() && fs::read_link(&from)? == fs::read_link(&to)? { fs::remove_file(&from).or_else(|_| fs::remove_dir(&from))?; }
                else { fs::create_dir_all(rec)?; place_unique(&from, rec, &name)?; used = true; }
            }
            Err(err) => return Err(err),
        }
    }
    Ok(used)
}

fn same_bytes(a: &std::path::Path, b: &std::path::Path) -> std::io::Result<bool> {
    use std::io::Read;
    if fs::metadata(a)?.len() != fs::metadata(b)?.len() { return Ok(false); }
    let (mut x, mut y) = (std::io::BufReader::new(fs::File::open(a)?), std::io::BufReader::new(fs::File::open(b)?));
    let (mut p, mut q) = ([0u8; 65536], [0u8; 65536]);
    loop {
        let n = x.read(&mut p)?;
        if n == 0 { return Ok(true); }
        y.read_exact(&mut q[..n])?;
        if p[..n] != q[..n] { return Ok(false); }
    }
}

pub fn now() -> u64 { SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() }

/// Settings that change while the daemon runs (Settings > Save). Everything else in `cfg` needs a restart (see control::Engine::save_config).
#[derive(Clone)]
pub struct Hot { pub idle_secs: u64, pub zstd_level: i32, pub remote_root: PathBuf, pub mount: Option<MountConfig> }

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum DaemonState { Online, Offline, Paused }

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ProjectInfo { pub name: String, pub state: String, pub last_active: u64, pub pinned: bool }

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Snapshot { pub state: DaemonState, pub paused: bool, pub freed_bytes: u64, pub remote_bytes: u64, pub projects: Vec<ProjectInfo> }

pub struct Core {
    /// Startup config. Hot-reloadable fields are read through `hot()`, not from here.
    pub cfg: Config,
    pub events: EventBus,
    db: Mutex<Activity>,
    gate: Arc<dyn OsTransparentGate>,
    guard: RwLock<SafetyGuard>,
    hot: RwLock<Hot>,
    online: AtomicBool,
    /// Full extracts running now (queued callers wait on the condvar): one SMB link shared by dozens of extracts made every one of them crawl.
    extracts: (Mutex<usize>, std::sync::Condvar),
    /// Per project: (restore attempts finished, last failure as (text, remote unreachable)). A caller that waited on the project lock while an attempt failed gets that failure instead of starting another full extract.
    hydrations: Mutex<std::collections::HashMap<String, (u64, Option<(String, bool)>)>>,
    /// Tree manifests of evicted projects in RAM; the per-project lock makes one reader do a backfill.
    trees: Mutex<std::collections::HashMap<String, TreeSlot>>,
    /// Projects whose Info.plist fill is queued or running, and the turn that reads one archive at a time.
    filling: Mutex<std::collections::HashSet<String>>,
    fill_turn: Mutex<()>,
    /// Projects whose last mirror/evict failed with a local I/O error.
    backoff: Mutex<std::collections::HashMap<String, Backoff>>,
}

type TreeSlot = Arc<Mutex<Option<Arc<IndexedTree>>>>;
struct Backoff { fingerprint: String, fails: usize, until: Instant }
/// Waits after the 1st, 2nd and every later failure of one (project, fingerprint). The retry after the wait is the self-exit.
const BACKOFF: [Duration; 3] = [Duration::from_secs(5 * 60), Duration::from_secs(15 * 60), Duration::from_secs(60 * 60)];

/// Held for the whole hydrate/mirror/evict of one project. flock/LockFileEx locks are per open handle, so this
/// also excludes other threads of this process, not only other processes.
#[allow(dead_code)] // the File is held only for its lock
struct Flight(File);

/// Most full archive extracts running at once; further restores queue.
const MAX_EXTRACTS: usize = 3;
struct ExtractSlot<'a>(&'a (Mutex<usize>, std::sync::Condvar));
impl Drop for ExtractSlot<'_> { fn drop(&mut self) { *self.0.0.lock().unwrap() -= 1; self.0.1.notify_one(); } }

impl Core {
    /// The daemon's Core: settles half-finished transitions first (only the daemon owns the real gate and the staging folders).
    pub fn new(cfg: Config, gate: Arc<dyn OsTransparentGate>) -> Result<Self> {
        let c = Self::offline(cfg, Some(gate))?;
        c.recover()?;
        Ok(c)
    }

    /// For one-shot CLI commands: no recover(), so a status/pin call can never sweep staging or flip another run's HYDRATING/EVICTING rows.
    /// `gate` None = no OS gate (one-shot CLI commands never install or remove a stub).
    pub fn offline(cfg: Config, gate: Option<Arc<dyn OsTransparentGate>>) -> Result<Self> {
        let gate = gate.unwrap_or_else(|| Arc::new(NoGate) as Arc<dyn OsTransparentGate>);
        fs::create_dir_all(cfg.state_dir.join("locks"))?;
        let db = Activity::open(&cfg.state_dir.join("state.sqlite"))?;
        let guard = RwLock::new(SafetyGuard::new(&cfg.pins));
        let hot = RwLock::new(Hot { idle_secs: cfg.idle_secs, zstd_level: cfg.zstd_level, remote_root: cfg.remote_root.clone(), mount: cfg.mount.clone() });
        Ok(Self { cfg, events: EventBus::default(), db: Mutex::new(db), gate, guard, hot, online: AtomicBool::new(true), extracts: Default::default(), hydrations: Mutex::new(Default::default()), trees: Default::default(), filling: Default::default(), fill_turn: Default::default(), backoff: Default::default() })
    }

    pub fn hot(&self) -> Hot { self.hot.read().unwrap().clone() }
    pub fn remote_root(&self) -> PathBuf { self.hot.read().unwrap().remote_root.clone() }

    /// Applies the hot-reloadable part of a saved config (pins, idle window, zstd level, remote folder, mount) without touching mounted stubs.
    pub fn reload_config(&self, new: &Config) {
        *self.hot.write().unwrap() = Hot { idle_secs: new.idle_secs, zstd_level: new.zstd_level, remote_root: new.remote_root.clone(), mount: new.mount.clone() };
        *self.guard.write().unwrap() = SafetyGuard::new(&new.pins);
        self.backoff.lock().unwrap().clear();
        self.events.emit(Event::ConfigUpdated);
    }

    /// Persisted user preference: pause stops only background eviction (cycle). Hydration never looks at it.
    pub fn paused(&self) -> bool { self.db().meta("paused").ok().flatten().as_deref() == Some("1") }
    pub fn set_paused(&self, p: bool) -> Result<()> {
        self.db().set_meta("paused", if p { "1" } else { "0" })?;
        self.events.emit(Event::PausedChanged { paused: p });
        Ok(())
    }

    fn set_state(&self, project: &str, s: State) -> Result<()> { self.set_state_by(project, s, None) }

    fn set_state_by(&self, project: &str, s: State, trigger: Option<&str>) -> Result<()> {
        self.db().set_state(project, s)?;
        if s == State::Local { self.drop_tree(project); }
        self.events.emit(Event::ProjectStateChanged { project: project.into(), state: s.as_str().into(), trigger: trigger.map(Into::into) });
        Ok(())
    }

    /// Re-probes the remote folder (bounded, 5s) and remembers the answer for snapshot().
    pub fn refresh_online(&self) -> bool { let up = self.remote_up().is_ok(); self.online.store(up, Ordering::Relaxed); up }

    pub fn daemon_state(&self) -> DaemonState {
        if self.paused() { DaemonState::Paused } else if self.online.load(Ordering::Relaxed) { DaemonState::Online } else { DaemonState::Offline }
    }

    /// Everything the tray and dashboard draw. Reads only the local DB (sizes are recorded at mirror/restore): never touches the remote, so it stays fast under any restore load.
    pub fn snapshot(&self) -> Result<Snapshot> {
        let rows = self.scan()?;
        let remote_bytes = rows.iter().map(|r| r.remote_size).sum();
        let freed_bytes = rows.iter().filter(|r| r.state == State::Evicted).map(|r| r.uncompressed_bytes).sum();
        // a folder pinned in config.toml is protected by the guard, so it shows as pinned too
        let guard = self.guard.read().unwrap();
        let projects = rows.into_iter().map(|r| ProjectInfo { pinned: r.pinned || guard.pins.contains(&r.name), name: r.name, state: r.state.as_str().into(), last_active: r.last_active }).collect();
        Ok(Snapshot { state: self.daemon_state(), paused: self.paused(), freed_bytes, remote_bytes, projects })
    }

    /// Probes the remote folder like a real mirror would: write a probe file, read it back by SHA-256, delete it.
    pub fn test_remote(remote_root: &std::path::Path) -> Result<()> {
        use sha2::{Digest, Sha256};
        let nonce = hex::encode(Sha256::digest(format!("{}{:?}{:p}", std::process::id(), SystemTime::now(), &remote_root)))[..16].to_string();
        let probe = remote_root.join(format!(".devcloud-probe-{nonce}"));
        let body = format!("devcloud probe {nonce}").into_bytes();
        let res = (|| -> Result<()> {
            fs::write(&probe, &body).map_err(|e| Error::RemoteUnreachable(e.to_string()))?;
            let back = fs::read(&probe).map_err(|e| Error::RemoteUnreachable(e.to_string()))?;
            if Sha256::digest(&back) != Sha256::digest(&body) { return Err(Error::Checksum("probe read-back".into())); }
            Ok(())
        })();
        let _ = fs::remove_file(&probe);
        res
    }

    fn db(&self) -> std::sync::MutexGuard<'_, Activity> { self.db.lock().unwrap() }

    fn flight(&self, project: &str) -> Result<Flight> {
        let f = File::create(self.cfg.state_dir.join("locks").join(format!("{project}.lock")))?;
        f.lock()?;
        Ok(Flight(f))
    }

    /// Crash recovery: sweep the share's interrupted archive writes, settle half-finished transitions.
    pub fn recover(&self) -> Result<()> {
        // An eviction that died after moving the body aside but before the stub was usable: the aside copy is the only whole local body, put it back BEFORE sweeping *.tmp.
        let rows = self.db().list()?; // released before set_state below: the DB mutex is not re-entrant
        // A restart while the gate still served the restored tree from staging (Linux activation_pending): `<p>.tmp` without an `.extracting` marker is the live tree.
        // Finish the swap BEFORE keep_leftover/sweep, so the folder is never left empty under a LOCAL row (the next mirror would overwrite the archive).
        for r in &rows {
            if !matches!(r.state, State::Local | State::Hydrating) || self.gate.fills_in_place() { continue; }
            let (dir, staged) = (self.cfg.project_dir(&r.name), staged_path(&self.cfg.staging_dir(), &r.name));
            if !staged.is_dir() || dir_is_empty(&staged) || self.cfg.staging_dir().join(format!("{}.extracting", r.name)).exists() { continue; }
            if dir.exists() && !dir_is_empty(&dir) {
                // the folder gained files after the mount died: they are kept in recovered/ only when staging is provably the restored tree
                if self.gate.is_stub(&dir) || archive::fingerprint(&staged).map(|f| f.0 != r.fingerprint).unwrap_or(true) { continue; }
                let rec = self.cfg.staging_dir().join("recovered");
                fs::create_dir_all(&rec)?;
                let to = unique_in(&rec, &format!("{}-{}-stray", r.name, now()));
                move_noreplace(&dir, &to)?;
                self.events.emit(Event::Error { project: r.name.clone(), message: to.display().to_string(), code: "recovered".into() });
            } else if dir.exists() { clear_marker(&dir); fs::remove_dir(&dir)?; }
            fs::rename(&staged, &dir)?;
            self.set_state(&r.name, State::Local)?;
        }
        let rows = self.db().list()?;
        for r in rows {
            let dir = self.cfg.project_dir(&r.name);
            let aside = self.cfg.staging_dir().join(format!("{}.evict.tmp", r.name));
            if r.state == State::Evicting && aside.is_dir() && (!dir.exists() || dir_is_empty(&dir)) {
                if dir.exists() { clear_marker(&dir); fs::remove_dir(&dir)?; }
                fs::rename(&aside, &dir)?;
                self.set_state(&r.name, State::Local)?;
            }
        }
        // an old stub dir left by a restore may hold a user write: keep it before the blanket sweep deletes every *.tmp
        for r in self.db().list()? { self.keep_leftover(&r.name, &crate::gate::staged_path(&self.cfg.staging_dir(), &r.name))?; }
        if self.remote_up().is_ok() { archive::sweep_tmp(&self.hot().remote_root)?; }
        let rows = self.db().list()?;
        for r in rows {
            let dir = self.cfg.project_dir(&r.name);
            match r.state {
                State::Mirroring => self.set_state(&r.name, State::Local)?,
                State::Evicting | State::Hydrating => {
                    // Local body is either still whole (delete had not begun) or already gone; the archive is the source of truth only if the folder is empty/stub.
                    if self.gate.is_stub(&dir) || !dir.exists() || dir_is_empty(&dir) { if !self.gate.is_stub(&dir) { clear_marker(&dir); } self.gate.install_stub(&dir)?; self.set_state(&r.name, State::Evicted)?; }
                    // a HYDRATING row over files: the restored tree (LOCAL) or only what was written after the restart before the stub mounted (kept in recovered/, EVICTED)
                    else if r.state == State::Hydrating && !self.gate.fills_in_place() && archive::fingerprint(&dir).map(|f| f.0 != r.fingerprint).unwrap_or(false) {
                        let rec = self.cfg.staging_dir().join("recovered");
                        fs::create_dir_all(&rec)?;
                        let to = unique_in(&rec, &format!("{}-{}-stray", r.name, now()));
                        move_noreplace(&dir, &to)?;
                        self.events.emit(Event::Error { project: r.name.clone(), message: to.display().to_string(), code: "recovered".into() });
                        self.gate.install_stub(&dir)?;
                        self.set_state(&r.name, State::Evicted)?;
                    }
                    else { self.set_state(&r.name, State::Local)?; }
                }
                // a LOCAL row whose folder is still a stub holds the data of a restore cut off before settle(): finish it
                State::Local if self.gate.is_stub(&dir) => { let _ = self.gate.settle(&dir); } // retried by the next hydrate() if it fails
                _ => {}
            }
        }
        Ok(())
    }

    /// After a reboot the FUSE/placeholder stubs are gone: re-install them for every evicted project. Call once the gate is bound.
    pub fn restore_stubs(&self) -> Result<()> {
        let rows = self.db().list()?; // released before set_state: the DB mutex is not re-entrant
        for r in rows {
            let dir = self.cfg.project_dir(&r.name);
            if r.state == State::Evicted && !self.gate.is_stub(&dir) {
                // A real folder with files (the stub never mounted, or the user restored by hand): it holds the data. A stub over it would hide
                // the files, and the next Restore would make the archive the live copy (RC8 D-RC8-2).
                if dir.is_dir() && !dir_is_empty(&dir) {
                    if archive::fingerprint(&dir).map(|f| f.0 == r.fingerprint).unwrap_or(false) { self.set_state(&r.name, State::Local)?; continue; }
                    // Stray files (written after reboot before the stub mounted) are not the archived body: keep them in recovered/, never delete, never overwrite the archive.
                    let rec = self.cfg.staging_dir().join("recovered");
                    fs::create_dir_all(&rec)?;
                    let to = unique_in(&rec, &format!("{}-{}-stray", r.name, now()));
                    move_noreplace(&dir, &to)?;
                    self.events.emit(Event::Error { project: r.name.clone(), message: to.display().to_string(), code: "recovered".into() });
                } else { clear_marker(&dir); } // a marker-only folder is no stub of this gate: the gate stub replaces it
                self.gate.install_stub(&dir)?;
            }
        }
        Ok(())
    }

    /// Fail fast (no hang) when the share is unreachable.
    fn remote_up(&self) -> Result<()> {
        let p = self.hot().remote_root.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || { let _ = tx.send(fs::metadata(&p).map(|m| m.is_dir())); });
        match rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(true)) => Ok(()),
            Ok(Ok(false)) => Err(Error::RemoteUnreachable("remote_root is not a directory".into())),
            Ok(Err(e)) => Err(Error::RemoteUnreachable(e.to_string())),
            Err(_) => Err(Error::RemoteUnreachable("timeout".into())),
        }
    }

    /// The tree of a mirrored project, for a gate answering listing and metadata of its stub. Never takes the project lock
    /// (a gate callback may run while a restore holds it) and never restores. Errors when there is no usable manifest and the share is away.
    pub fn tree(&self, project: &str) -> Result<Arc<IndexedTree>> {
        let path = tree::manifest_path(&self.cfg.state_dir, project)?;
        let slot = self.trees.lock().unwrap().entry(project.to_string()).or_default().clone();
        let mut cached = slot.lock().unwrap();
        if let Some(t) = &*cached { return Ok(t.clone()); }
        let sha = self.db().get(project)?.map(|r| r.remote_sha).unwrap_or_default();
        let m = match tree::load(&path, project).filter(|m| sha.is_empty() || m.archive_sha256 == sha) {
            Some(m) => m,
            None => {
                self.remote_up()?;
                let m = tree::from_archive(&self.remote_root(), project)?;
                let _ = tree::save(&path, &m); // an unwritable state folder only costs another backfill
                m
            }
        };
        let t = Arc::new(IndexedTree::new(m.entries).with_info(m.info.unwrap_or_default()));
        *cached = Some(t.clone());
        Ok(t)
    }

    /// A manifest from before the Info.plist bytes were kept gets them from the archive, in the background. Returns at once, never restores.
    pub fn queue_info_fill(self: &Arc<Self>, project: &str) {
        if !self.filling.lock().unwrap().insert(project.to_string()) { return; }
        let (c, project) = (self.clone(), project.to_string());
        std::thread::spawn(move || {
            {
                let _turn = c.fill_turn.lock().unwrap();
                if let Err(e) = c.fill_info(&project) { c.events.emit(Event::Error { project: project.clone(), message: e.to_string(), code: e.code().into() }); }
            }
            c.filling.lock().unwrap().remove(&project);
        });
    }

    /// No project lock: a restore of the same project must not wait for this.
    fn fill_info(&self, project: &str) -> Result<()> {
        let path = tree::manifest_path(&self.cfg.state_dir, project)?;
        let old = || tree::load(&path, project).filter(|m| m.info.is_none());
        if old().is_none() { return Ok(()); }
        self.remote_up()?;
        let m = tree::from_archive(&self.remote_root(), project)?;
        // a mirror may have replaced the manifest while the archive was read
        if old().is_some_and(|x| x.archive_sha256 == m.archive_sha256) {
            tree::save(&path, &m)?;
            self.drop_tree(project);
        }
        Ok(())
    }

    fn drop_tree(&self, project: &str) { self.trees.lock().unwrap().remove(project); }

    /// Writes the manifest of the folder that was just found equal to archive `m`. A failure is covered by the backfill in `tree`.
    fn write_manifest(&self, project: &str, dir: &std::path::Path, m: &Meta) {
        let Ok(path) = tree::manifest_path(&self.cfg.state_dir, project) else { return };
        if tree::load(&path, project).is_some_and(|x| x.archive_sha256 == m.sha256 && x.info.is_some()) { return; }
        let res = tree::from_dir(dir).and_then(|(entries, info)| tree::save(&path, &tree::Manifest { project: project.into(), fingerprint: m.fingerprint.clone(), archive_sha256: m.sha256.clone(), entries, info: Some(info) }));
        if let Err(e) = res { self.events.emit(Event::Error { project: project.into(), message: e.to_string(), code: e.code().into() }); }
        self.drop_tree(project);
    }

    /// Sync the DB with top-level directories (ignores files and dot-dirs).
    pub fn scan(&self) -> Result<Vec<Row>> {
        let t = now();
        let mut seen = std::collections::HashSet::new();
        for e in fs::read_dir(&self.cfg.developer_root)?.flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            if n.starts_with('.') || !e.file_type()?.is_dir() { continue; }
            seen.insert(n.clone());
            // Only a first sighting walks the tree (steady-state cycles stay I/O-free): seed from real activity so stale projects evict at once.
            if self.db().get(&n)?.is_none() {
                let m = archive::max_mtime(&e.path()).unwrap_or(0);
                self.db().ensure(&n, if m == 0 { t } else { m })?;
            }
        }
        // A LOCAL row whose folder is gone (renamed / deleted) is a ghost: nothing local to protect, and no archive is needed for it.
        // Other states keep their row: a transition may be mid-flight, and an EVICTED project's archive is its only copy.
        let rows = self.db().list()?; // released before forget(): the DB mutex is not re-entrant
        let mut forgot = false;
        for r in &rows {
            if r.state == State::Local && !seen.contains(&r.name) && !self.cfg.project_dir(&r.name).exists() {
                self.db().forget(&r.name)?;
                forgot = true;
                self.drop_tree(&r.name);
                if let Ok(p) = tree::manifest_path(&self.cfg.state_dir, &r.name) { let _ = fs::remove_file(p); }
            }
        }
        if forgot { self.db().list() } else { Ok(rows) }
    }
    pub fn status(&self) -> Result<Vec<Row>> { self.scan() }
    pub fn mark_active(&self, project: &str) -> Result<()> { self.db().touch(project, now()) }
    pub fn pin(&self, project: &str) -> Result<()> { self.db().set_pinned(project, true, now()) }
    pub fn unpin(&self, project: &str) -> Result<()> { self.db().set_pinned(project, false, now()) }

    fn row(&self, project: &str) -> Result<Row> { self.db().ensure(project, now()) }

    /// Returns true if a new archive was written, false if the mirror was already current.
    pub fn mirror_if_dirty(&self, project: &str) -> Result<bool> {
        self.backoff.lock().unwrap().remove(project);
        let _f = self.flight(project)?;
        self.mirror_locked(project).map(|m| m.1)
    }

    fn mirror_locked(&self, project: &str) -> Result<(Meta, bool)> {
        let row = self.row(project)?;
        if row.state != State::Local { return Err(Error::Invalid(crate::Problem::NotLocal)); }
        self.remote_up()?;
        let dir = self.cfg.project_dir(project);
        let fpr = archive::fingerprint(&dir)?;
        let fp = fpr.0.clone();
        if let Some(m) = archive::read_meta(&self.hot().remote_root, project)? {
            let on_disk = fs::metadata(archive::archive_path(&self.hot().remote_root, project)).map(|x| x.len()).ok();
            if row.fingerprint == fp && row.remote_sha == m.sha256 && on_disk == Some(m.size) { self.write_manifest(project, &dir, &m); return Ok((m, false)); }
        }
        self.set_state(project, State::Mirroring)?;
        let res = archive::write_archive_with(&dir, &self.hot().remote_root, project, self.hot().zstd_level, fpr, &|| Ok(archive::fingerprint(&dir)?.0 == fp));
        self.set_state(project, State::Local)?;
        let m = res?.ok_or_else(|| Error::Invalid(crate::Problem::Changed))?;
        self.db().set_mirror(project, &fp, &m)?;
        self.write_manifest(project, &dir, &m);
        Ok((m, true))
    }

    /// Evict only when idle, safe, and the mirror is verified. Returns true if evicted.
    pub fn evict_if_eligible(&self, project: &str) -> Result<bool> { self.evict_locking(project, now()) }

    /// A manual "evict now": also forgets the backoff of earlier failures.
    pub fn evict_at(&self, project: &str, at: u64) -> Result<bool> {
        self.backoff.lock().unwrap().remove(project);
        self.evict_locking(project, at)
    }

    fn evict_locking(&self, project: &str, at: u64) -> Result<bool> {
        let _f = self.flight(project)?;
        let row = self.row(project)?;
        if row.state != State::Local || row.pinned || at < row.last_active + self.hot().idle_secs { return Ok(false); }
        let dir = self.cfg.project_dir(project);
        let unsafe_ = |reason: String| Error::Unsafe { project: project.into(), reason };
        // the restore's swap is still outstanding: the folder is still the gate's mount, so it is "in use" like a busy folder
        if self.gate.activation_pending(&dir) { self.db().touch(project, at.min(now()))?; return Err(unsafe_("the restore is still being put in place".into())); }
        // A busy folder is in use right now: restart its idle window instead of evicting it the moment the editor closes.
        if let Err(r) = self.guard.read().unwrap().check(project, &dir, &|p| self.gate.is_stub(p)) { self.db().touch(project, at.min(now()))?; return Err(unsafe_(r)); }
        // Nothing writes last_active while a project is edited, so the newest mtime in the tree is the activity evidence.
        let newest = archive::max_mtime(&dir)?;
        if newest > row.last_active { self.db().touch(project, newest)?; if at < newest + self.hot().idle_secs { return Ok(false); } }
        self.mirror_locked(project)?;
        // Re-check after the (possibly long) mirror: handles and content must be unchanged.
        self.guard.read().unwrap().check(project, &dir, &|p| self.gate.is_stub(p)).map_err(unsafe_)?;
        if archive::fingerprint(&dir)?.0 != self.row(project)?.fingerprint { return Err(Error::Invalid(crate::Problem::Changed)); }
        self.set_state(project, State::Evicting)?;
        // Move the body aside (one rename event at the project path), mount the stub, only then delete: deleting in place makes
        // file watchers stat the vanished children of the fresh stub, which would restore it at once (seen on macOS).
        let aside = self.cfg.staging_dir().join(format!("{project}.evict.tmp"));
        fs::create_dir_all(self.cfg.staging_dir())?;
        let _ = fs::remove_dir_all(&aside);
        fs::rename(&dir, &aside)?;
        if let Err(e) = self.gate.install_stub(&dir) {
            let _ = fs::remove_dir(&dir);
            fs::rename(&aside, &dir)?; // stub failed: the project is whole again
            self.set_state(project, State::Local)?;
            return Err(e);
        }
        self.set_state(project, State::Evicted)?;
        // Last check before anything is deleted: the body must still be exactly what the archive was written from; otherwise keep it (RC12 O1).
        if archive::fingerprint(&aside).map(|f| f.0).ok().as_deref() != Some(self.row(project)?.fingerprint.as_str()) {
            let rec = self.cfg.staging_dir().join("recovered");
            fs::create_dir_all(&rec)?;
            let to = unique_in(&rec, &format!("{project}-{}-evict", now()));
            move_noreplace(&aside, &to)?;
            self.events.emit(Event::Error { project: project.into(), message: to.display().to_string(), code: "recovered_changed".into() }); // not "written during the restore" (RC13 R2)
            return Ok(true);
        }
        fs::remove_dir_all(&aside)?;
        Ok(true)
    }

    /// Block until the whole folder is native and local. Returns true if this call did the restore.
    pub fn hydrate(&self, project: &str) -> Result<bool> { self.hydrate_with_trigger(project, None) }

    /// Same, recording what asked for it (operation and path) in the log.
    pub fn hydrate_with_trigger(&self, project: &str, trigger: Option<&str>) -> Result<bool> {
        let seen = self.hydrations.lock().unwrap().get(project).map_or(0, |h| h.0);
        let _f = self.flight(project)?; // concurrent callers wait here, then see LOCAL below
        // An attempt finished while this caller waited: if it failed, this caller gets that failure. Every parked caller starting its own full extract kept a failing restore alive for ever.
        if let Some((n, Some((msg, unreachable)))) = self.hydrations.lock().unwrap().get(project).cloned() {
            if n > seen { return Err(if unreachable { Error::RemoteUnreachable(msg) } else { Error::State(msg) }); }
        }
        let r = self.hydrate_locked(project, trigger);
        let mut h = self.hydrations.lock().unwrap();
        let e = h.entry(project.to_string()).or_insert((0, None));
        e.0 += 1;
        e.1 = r.as_ref().err().map(|x| match x { Error::RemoteUnreachable(m) => (m.clone(), true), x => (x.to_string(), false) });
        r
    }

    fn hydrate_locked(&self, project: &str, trigger: Option<&str>) -> Result<bool> {
        let dir = self.cfg.project_dir(project);
        let row = self.row(project)?;
        if row.state == State::Local && self.gate.activation_pending(&dir) { self.db().touch(project, now())?; return Ok(false); } // already restored; the gate swaps it in by itself
        if row.state == State::Local && self.gate.is_stub(&dir) { self.gate.settle(&dir)?; } // an earlier restore was cut off before the folder became native
        if row.state == State::Local && !self.gate.is_stub(&dir) { self.db().touch(project, now())?; return Ok(false); }
        // A native folder with content is never swapped out (RC7 R7-1: a later Restore would delete the user's current files): it only fixes the row.
        // Never stat the project path when the gate holds the mount: this may be running inside that mount's own callback (D-RC8-1).
        // Where the restore fills the folder in place, a non-stub folder under an EVICTED/HYDRATING row may be a PARTIAL fill: it is LOCAL only when it is exactly what was archived, otherwise the restore completes it below. LOCAL would mirror the partial tree over the full archive.
        // Asked last, and only of a folder that is no stub: the walk must never run over a live placeholder stub.
        let partial_possible = || self.gate.fills_in_place() && archive::fingerprint(&dir).map(|f| f.0 != row.fingerprint).unwrap_or(true);
        if row.state != State::Local && self.gate.is_attached(&dir) != Some(true) && !self.gate.is_stub(&dir) && dir.is_dir() && !dir_is_empty(&dir) && !partial_possible() {
            self.set_state_by(project, State::Local, trigger)?;
            self.db().touch(project, now())?;
            return Ok(false);
        }
        self.remote_up()?;
        self.set_state_by(project, State::Hydrating, trigger)?;
        let staged = staged_path(&self.cfg.staging_dir(), project);
        let res = (|| -> Result<(Meta, String)> {
            fs::create_dir_all(self.cfg.staging_dir())?;
            self.keep_leftover(project, &staged)?; // never remove_dir_all here: a leftover old stub dir may hold a write made during an earlier restore (RC11 N1)
            // a marker proves a later leftover is only a cut-off extract (no user writes in it); the old stub dir never has one (RC13 R1)
            let marker = self.cfg.staging_dir().join(format!("{project}.extracting"));
            fs::write(&marker, b"")?;
            // the slot covers only the extract: the swap can wait on the OS (macOS umount took 31.7 s) and must not starve the pool
            let m = { let _permit = self.extract_slot(); archive::extract_verified(&self.hot().remote_root, project, &staged)? };
            let _ = fs::remove_file(&marker);
            // The mirror record must describe the ARCHIVE: fingerprint the extracted tree before the swap, never the live folder afterwards (RC12 O1)
            let fp = archive::fingerprint(&staged)?.0;
            self.gate.remove_stub_and_activate_local(&dir, &staged)?;
            Ok((m, fp))
        })();
        // The swap is the commit point: once it happened the folder holds the data, whatever is left at `staged` is the old stub dir.
        if res.is_ok() && !self.gate.activation_pending(&dir) { self.salvage_old_stub(project, &dir, &staged); }
        let m = match res {
            Ok(m) => m,
            Err(e) => { let _ = fs::remove_dir_all(&staged); let _ = fs::remove_file(self.cfg.staging_dir().join(format!("{project}.extracting"))); self.set_state(project, State::Evicted)?; return Err(e); }
        };
        // The folder holds the data now: record that BEFORE settle(), which may block or be cut off (recover() then keeps the data).
        self.set_state(project, State::Local)?;
        self.gate.settle(&dir)?;
        let (m, fp) = m;
        // The restore itself never waits on this: a changed archive is the newer data, the user is only told which one came back.
        if !row.remote_sha.is_empty() && row.remote_sha != m.sha256 {
            let short = |s: &str| s[..s.len().min(8)].to_string();
            self.events.emit(Event::Error { project: project.into(), message: format!("{} -> {}", short(&row.remote_sha), short(&m.sha256)), code: "archive_changed".into() });
        }
        let d = self.db();
        d.set_mirror(project, &fp, &m)?; // any file the live folder has beyond the extract makes the next mirror rewrite the archive
        d.touch(project, now())?;
        Ok(true)
    }

    /// Waits until fewer than MAX_EXTRACTS full extracts run; the slot frees when the guard drops.
    fn extract_slot(&self) -> ExtractSlot<'_> {
        let mut n = self.extracts.0.lock().unwrap();
        while *n >= MAX_EXTRACTS { n = self.extracts.1.wait(n).unwrap(); }
        *n += 1;
        ExtractSlot(&self.extracts)
    }

    /// Records the archive sizes of rows mirrored before they were kept in the DB (at most `limit` per call, remote reads only here).
    pub fn backfill_sizes(&self, limit: usize) -> usize {
        let todo: Vec<String> = self.db().list().unwrap_or_default().into_iter().filter(|r| r.remote_size == 0 && (r.state == State::Evicted || !r.fingerprint.is_empty())).take(limit).map(|r| r.name).collect();
        let root = self.remote_root();
        todo.iter().filter(|n| matches!(archive::read_meta(&root, n), Ok(Some(m)) if self.db().set_sizes(n, &m).is_ok())).count()
    }

    /// After the swap, `staged` is the old stub dir. Anything written into it between unmount and swap (Finder .DS_Store, an editor) is user data:
    /// move it into the project, or into <staging>/recovered/<project>-<time> when the name is taken; never delete it. Failures are logged.
    fn salvage_old_stub(&self, project: &str, dir: &std::path::Path, staged: &std::path::Path) {
        let mut recovered: Option<PathBuf> = None;
        // A writer that held a directory fd from before the swap can still create files here, so read again until the directory is really empty (RC11 N1).
        loop {
        let Ok(rd) = fs::read_dir(staged) else { break };
        let entries: Vec<_> = rd.flatten().collect();
        if entries.is_empty() {
            match fs::remove_dir(staged) {
                Ok(()) => break,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
                Err(e) if e.kind() == std::io::ErrorKind::DirectoryNotEmpty => continue, // a file arrived after the read
                Err(err) => { self.events.emit(Event::Error { project: project.into(), message: format!("restore cleanup left {}: {err}", staged.display()), code: "io".into() }); break }
            }
        }
        let mut moved_any = false;
        for e in entries {
            // never replace: a user file may appear at `to` at any moment, and two gap writes of one name may come in different passes (RC12 O2)
            let moved = match move_noreplace(&e.path(), &dir.join(e.file_name())) {
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                    let rec = recovered.get_or_insert_with(|| self.cfg.staging_dir().join("recovered").join(format!("{project}-{}", now()))).clone();
                    fs::create_dir_all(&rec).and_then(|_| place_unique(&e.path(), &rec, &e.file_name()))
                }
                r => r,
            };
            match moved { Ok(()) => moved_any = true, Err(err) => self.events.emit(Event::Error { project: project.into(), message: format!("could not keep {} written during the restore: {err}", e.path().display()), code: "io".into() }) }
        }
        if !moved_any { break } // nothing could be moved: stop, the leftover is kept for keep_leftover
        }
        if let Some(r) = recovered { self.events.emit(Event::Error { project: project.into(), message: r.display().to_string(), code: "recovered".into() }); }
    }

    /// A `<project>.tmp` that is still in staging before a restore is the old stub dir of an earlier restore (or a cut-off extract): move it to recovered/, never delete it.
    fn keep_leftover(&self, project: &str, staged: &std::path::Path) -> Result<()> {
        let marker = self.cfg.staging_dir().join(format!("{project}.extracting"));
        let cut_off = marker.exists();
        if !staged.exists() { let _ = fs::remove_file(&marker); return Ok(()); }
        // Where the restore fills the placeholder in place, a leftover staging folder is only ever an archive extract (never the old stub dir): nothing of the user's is in it.
        if self.gate.fills_in_place() { let _ = fs::remove_file(&marker); return Ok(fs::remove_dir_all(staged)?); }
        if dir_is_empty(staged) { let _ = fs::remove_file(&marker); return Ok(fs::remove_dir(staged)?); }
        let rec = self.cfg.staging_dir().join("recovered");
        fs::create_dir_all(&rec)?;
        let mut to = rec.join(format!("{project}-{}-leftover", now()));
        let mut n = 1; while to.symlink_metadata().is_ok() { to = rec.join(format!("{project}-{}-leftover-{n}", now())); n += 1; }
        move_noreplace(staged, &to)?;
        let _ = fs::remove_file(&marker);
        // Only a proven cut-off extract may be called deletable (RC12 O3); anything else may be the old stub dir with the user's only copy of a write (RC13 R1).
        self.events.emit(Event::Error { project: project.into(), message: to.display().to_string(), code: if cut_off { "recovered_partial" } else { "recovered" }.into() });
        Ok(())
    }

    /// One lifecycle pass: mirror dirty idle folders and evict eligible ones. Per-project errors are collected, never fatal.
    pub fn cycle(&self) -> Result<Vec<(String, Error)>> { self.cycle_at(Instant::now()) }

    fn cycle_at(&self, at: Instant) -> Result<Vec<(String, Error)>> {
        let mut errs = vec![];
        let rows = self.scan()?;
        let online = self.refresh_online();
        if online { self.backfill_sizes(8); }
        // Pause stops only this background eviction. hydrate() never reads the flag, so opening an evicted folder always restores it.
        // Offline: no eviction can complete (mirror needs the share), so skip the tree walks and safety scans; the first online cycle evicts.
        if self.paused() || !online { return Ok(errs); }
        for r in rows {
            if r.state != State::Local { continue; }
            let current = || archive::fingerprint(&self.cfg.project_dir(&r.name)).map(|f| f.0).unwrap_or_default();
            let waiting = self.backoff.lock().unwrap().get(&r.name).map(|b| (b.fingerprint.clone(), at < b.until));
            if let Some((fp, true)) = waiting { if current() == fp { continue; } }
            match self.evict_if_eligible(&r.name) {
                Err(e @ Error::Io(_)) => {
                    let fp = current();
                    let mut b = self.backoff.lock().unwrap();
                    let fails = b.get(&r.name).filter(|x| x.fingerprint == fp).map_or(0, |x| x.fails);
                    b.insert(r.name.clone(), Backoff { fingerprint: fp, fails: fails + 1, until: at + BACKOFF[fails.min(BACKOFF.len() - 1)] });
                    if fails == 0 { errs.push((r.name, e)); } // reported once per (project, fingerprint)
                }
                Err(e) => errs.push((r.name, e)),
                Ok(_) => { self.backoff.lock().unwrap().remove(&r.name); }
            }
        }
        Ok(errs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    /// RC12 O2: two same-name files from different passes both survive; nothing is replaced.
    #[test]
    fn same_name_files_get_unique_names_and_never_replace() {
        let t = tempfile::tempdir().unwrap();
        let (rec, src) = (t.path().join("rec"), t.path().join("src"));
        fs::create_dir_all(&rec).unwrap(); fs::create_dir_all(&src).unwrap();
        for (i, body) in ["one", "two", "three"].iter().enumerate() {
            let p = src.join(format!("in{i}")); fs::write(&p, body).unwrap();
            place_unique(&p, &rec, std::ffi::OsStr::new("README.md")).unwrap();
        }
        let mut got: Vec<_> = fs::read_dir(&rec).unwrap().map(|e| fs::read_to_string(e.unwrap().path()).unwrap()).collect();
        got.sort();
        assert_eq!(got, ["one", "three", "two"]);
        assert!(rec.join("README (2).md").exists());
        let (a, b) = (src.join("a"), src.join("b"));
        fs::write(&a, "x").unwrap(); fs::write(&b, "y").unwrap();
        assert_eq!(move_noreplace(&a, &b).unwrap_err().kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read_to_string(&b).unwrap(), "y");
        assert!(a.exists(), "a refused move leaves the source");
        let (d1, d2) = (src.join("d1"), src.join("d2"));
        fs::create_dir(&d1).unwrap(); fs::create_dir(&d2).unwrap(); fs::write(d2.join("k"), "k").unwrap();
        assert!(move_noreplace(&d1, &d2).is_err());
        assert!(d2.join("k").exists());
    }

    /// A local I/O failure is retried after 5, 15, then 60 minutes, reported once, and retried at once after a change.
    #[test]
    fn cycle_backs_off_a_failing_project_and_recovers() {
        let t = tempfile::tempdir().unwrap();
        let (root, remote) = (t.path().join("Dev"), t.path().join("share"));
        fs::create_dir_all(root.join("p")).unwrap(); fs::create_dir_all(&remote).unwrap();
        fs::write(root.join("p/f"), "x").unwrap();
        let cfg = Config { developer_root: root.clone(), remote_root: remote.clone(), state_dir: t.path().join("st"), idle_secs: 0, zstd_level: 3, mount: None, scanner_images: vec![], pins: vec![], language: String::new() };
        let c = Core::new(cfg, Arc::new(crate::gate::MarkerGate)).unwrap();
        let block = remote.join("p.tar.zst.tmp");
        fs::create_dir(&block).unwrap(); // the archive cannot be written
        let (t0, min) = (Instant::now(), Duration::from_secs(60));
        let state = || c.scan().unwrap()[0].state;
        let fails = || c.backoff.lock().unwrap().get("p").map_or(0, |b| b.fails);
        assert_eq!(c.cycle_at(t0).unwrap().len(), 1);
        assert_eq!(c.cycle_at(t0 + min).unwrap().len(), 0);
        assert_eq!(fails(), 1, "not retried inside the wait");
        assert_eq!(c.cycle_at(t0 + 6 * min).unwrap().len(), 0, "the same failure is not reported twice");
        assert_eq!(fails(), 2);
        fs::write(root.join("p/g"), "new").unwrap();
        assert_eq!(c.cycle_at(t0 + 7 * min).unwrap().len(), 1, "a changed folder is tried at once");
        fs::remove_dir(&block).unwrap();
        c.cycle_at(t0 + 13 * min).unwrap();
        assert_eq!(state(), State::Evicted);
        assert_eq!(fails(), 0);
    }
}
