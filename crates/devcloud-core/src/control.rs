//! Port P5 AppControlPort: one control surface for the tray/dashboard (in-process `Engine::handle`) and the CLI (JSON lines over a local socket). Contract: docs/architecture.md.
//! Unix: <state_dir>/control.sock, mode 0600. Elsewhere: loopback TCP + a random token in <state_dir>/control.port (user-private folder).
use crate::activity::State;
use crate::config::Config;
use crate::core::{Core, Snapshot};
use crate::events::Event;
use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{atomic::{AtomicBool, AtomicUsize, Ordering}, Arc, Condvar, Mutex};
use std::time::Duration;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op")]
pub enum Request {
    Ping,
    ShowDashboard,
    GetSnapshot,
    SubscribeEvents,
    Pin { project: String },
    Unpin { project: String },
    EvictNow { project: String },
    HydrateNow { project: String },
    SetPaused { paused: bool },
    GetConfig,
    /// None = test the running config's remote folder.
    TestRemote { config: Option<Config> },
    SaveConfig { config: Config },
    /// Restore every evicted project, then save: the safe way to change developer_root.
    RestoreAllAndSave { config: Config },
    SetAutostart { enabled: bool },
    GetLogs,
    Shutdown,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Response {
    pub ok: bool,
    pub error: Option<String>,
    /// Machine-readable failure kind, e.g. "evicted_projects_exist".
    pub code: Option<String>,
    /// The error without its English prefix, for the app to show next to a localized sentence.
    #[serde(default)]
    pub detail: Option<String>,
    pub data: Option<serde_json::Value>,
}

impl Response {
    fn ok<T: Serialize>(d: T) -> Self { Self { ok: true, error: None, code: None, detail: None, data: serde_json::to_value(d).ok() } }
    fn err(code: &str, m: impl ToString) -> Self { let m = m.to_string(); Self { ok: false, detail: Some(m.clone()), error: Some(m), code: Some(code.into()), data: None } }
    fn from<T: Serialize>(r: Result<T>) -> Self { match r { Ok(v) => Self::ok(v), Err(e) => { let mut r = Self::err(e.code(), &e); r.detail = Some(e.detail()); r } } }
}

/// Pre-auth limits of a loopback listener (SEC-258): a peer that has not proven itself gets a few seconds, a few hundred bytes and one of a fixed number of threads.
pub const MAX_CONNS: usize = 64;
pub const PRE_AUTH_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_TOKEN_LINE: usize = 256;
const MAX_REQUEST_LINE: usize = 1 << 20;

/// One line without its `\n`, at most `max` bytes: never buffers more than `max + 1`. None = end of input before any byte; a longer line is `InvalidData`; a read timeout is the reader's own error.
pub fn read_line_bounded<R: BufRead>(r: &mut R, max: usize) -> std::io::Result<Option<String>> {
    let mut b = Vec::new();
    (&mut *r).take(max as u64 + 1).read_until(b'\n', &mut b)?;
    if b.is_empty() { return Ok(None); }
    if b.last() == Some(&b'\n') { b.pop(); } else if b.len() > max { return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "line too long")); }
    Ok(Some(String::from_utf8_lossy(&b).into_owned()))
}

/// Equality that does not stop at the first differing byte (a length difference is not secret).
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool { a.len() == b.len() && a.iter().zip(b).fold(0u8, |d, (x, y)| d | (x ^ y)) == 0 }

/// True when the first line of the connection is exactly `token`.
fn token_ok<R: BufRead>(r: &mut R, token: &str) -> bool {
    matches!(read_line_bounded(r, MAX_TOKEN_LINE), Ok(Some(l)) if ct_eq(l.trim().as_bytes(), token.as_bytes()))
}

/// Counts live connection threads: `try_acquire` fails at `max` (the caller drops the connection), the slot frees when it is dropped.
#[derive(Clone, Default)]
pub struct ConnLimit(Arc<AtomicUsize>);
pub struct ConnSlot(Arc<AtomicUsize>);
impl ConnLimit {
    pub fn try_acquire(&self, max: usize) -> Option<ConnSlot> {
        if self.0.fetch_add(1, Ordering::SeqCst) >= max { self.0.fetch_sub(1, Ordering::SeqCst); return None; }
        Some(ConnSlot(self.0.clone()))
    }
}
impl Drop for ConnSlot { fn drop(&mut self) { self.0.fetch_sub(1, Ordering::SeqCst); } }

type AutostartFn = Box<dyn Fn(bool) -> Result<()> + Send + Sync>;

/// Mounts the share if the config says how and it is not there, then writes/reads back/deletes a probe file. Needs no running engine (the setup wizard calls it).
pub fn probe(cfg: &Config) -> Result<()> {
    let bad = |p: crate::Problem| Err(crate::Error::Invalid(p));
    if cfg.remote_root.as_os_str().is_empty() { return bad(crate::Problem::ArchiveEmpty); }
    let canon = |p: &std::path::Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    if !cfg.developer_root.as_os_str().is_empty() {
        let (d, r) = (canon(&cfg.developer_root), canon(&cfg.remote_root));
        if d.starts_with(&r) || r.starts_with(&d) { return bad(crate::Problem::RootsOverlap); }
    }
    if cfg.mount.is_none() && !cfg.remote_root.is_dir() { return bad(crate::Problem::ArchiveMissing); }
    if let Some(m) = &cfg.mount { crate::mount::ensure_remote(m, &cfg.remote_root)?; }
    if !cfg.remote_root.is_dir() { return bad(crate::Problem::ArchiveMissing); } // the same coded answer on every OS, mounted or not
    Core::test_remote(&cfg.remote_root)
}

/// What the daemon (devcloud serve or devcloud-app) wires up once: the Core, where config.toml lives, and the OS-specific autostart hook (P6).
pub struct Engine {
    pub core: Arc<Core>,
    config_path: PathBuf,
    autostart: Mutex<Option<AutostartFn>>,
    shutdown: (Mutex<bool>, Condvar),
    /// Runs once, at the first Shutdown request: the desktop app uses it to quit its window loop (`devcloud stop` must end the app, not only the engine).
    on_shutdown: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// True in the desktop app (it has a window to show); false for `devcloud serve`. Ping and ShowDashboard report it (P5).
    has_window: AtomicBool,
}

impl Engine {
    pub fn new(core: Arc<Core>, config_path: PathBuf) -> Arc<Self> { Arc::new(Self { core, config_path, autostart: Mutex::new(None), shutdown: (Mutex::new(false), Condvar::new()), on_shutdown: Mutex::new(None), has_window: AtomicBool::new(false) }) }
    pub fn set_has_window(&self, w: bool) { self.has_window.store(w, Ordering::Relaxed); }
    pub fn set_shutdown_hook(&self, f: Box<dyn FnOnce() + Send>) { *self.on_shutdown.lock().unwrap() = Some(f); }
    pub fn set_autostart_hook(&self, f: AutostartFn) { *self.autostart.lock().unwrap() = Some(f); }

    /// Blocks up to `d`; true once Shutdown was requested.
    pub fn wait_shutdown(&self, d: Duration) -> bool {
        let g = self.shutdown.0.lock().unwrap();
        *self.shutdown.1.wait_timeout_while(g, d, |s| !*s).unwrap().0
    }

    /// What is saved in config.toml now (hot-reloaded fields included); the startup config if the file is unreadable.
    pub fn current_config(&self) -> Config { Config::load(&self.config_path).unwrap_or_else(|_| self.core.cfg.clone()) }

    fn evicted_count(&self) -> Result<usize> {
        Ok(self.core.status()?.iter().filter(|r| matches!(r.state, State::Evicted | State::Hydrating | State::Evicting)).count())
    }

    /// Saves config.toml atomically and hot-reloads what can change live. A different developer_root/state_dir is refused while projects are evicted
    /// (their stubs and archives would be orphaned) and otherwise needs a restart of the engine, reported as restart_required.
    pub fn save_config(&self, new: Config) -> Result<serde_json::Value> {
        new.validate()?;
        let cur = &self.core.cfg;
        let restart = new.developer_root != cur.developer_root || new.state_dir != cur.state_dir || new.scanner_images != cur.scanner_images;
        if new.developer_root != cur.developer_root || new.state_dir != cur.state_dir {
            let n = self.evicted_count()?;
            if n > 0 { return Err(Error::State(format!("evicted_projects_exist:{n}"))); }
        }
        new.save_atomic(&self.config_path)?;
        self.core.reload_config(&new);
        Ok(serde_json::json!({ "restart_required": restart }))
    }

    pub fn handle(&self, req: Request) -> Response {
        let c = &self.core;
        match req {
            Request::Ping => Response::ok(serde_json::json!({ "version": env!("CARGO_PKG_VERSION"), "window": self.has_window.load(Ordering::Relaxed) })),
            Request::ShowDashboard => { c.events.emit(Event::ShowDashboard); Response::ok(serde_json::json!({ "window": self.has_window.load(Ordering::Relaxed) })) }
            Request::GetSnapshot => Response::from::<Snapshot>(c.snapshot()),
            Request::SubscribeEvents => Response::err("stream", "SubscribeEvents is a stream: use the connection API"),
            Request::Pin { project } => Response::from(c.pin(&project)),
            Request::Unpin { project } => {
                // a pin that lives in config.toml is removed there (hot reload), or the button would appear to do nothing
                let cfg = self.current_config();
                if cfg.pins.contains(&project) {
                    let _ = c.unpin(&project);
                    return self.handle(Request::SaveConfig { config: Config { pins: cfg.pins.iter().filter(|p| **p != project).cloned().collect(), ..cfg } });
                }
                Response::from(c.unpin(&project))
            }
            Request::EvictNow { project } => Response::from(c.evict_at(&project, u64::MAX / 2)),
            Request::HydrateNow { project } => Response::from(c.hydrate_with_trigger(&project, Some("HydrateNow"))),
            Request::SetPaused { paused } => Response::from(c.set_paused(paused)),
            Request::GetConfig => Response::ok(self.current_config()),
            Request::TestRemote { config } => {
                Response::from(probe(&config.unwrap_or_else(|| c.cfg.clone())))
            }
            Request::SaveConfig { config } => match self.save_config(config) {
                Err(Error::State(m)) if m.starts_with("evicted_projects_exist:") => Response::err("evicted_projects_exist", m.trim_start_matches("evicted_projects_exist:")),
                r => Response::from(r),
            },
            Request::RestoreAllAndSave { config } => Response::from((|| {
                for r in c.status()?.into_iter().filter(|r| r.state == State::Evicted) { c.hydrate_with_trigger(&r.name, Some("RestoreAllAndSave"))?; }
                self.save_config(config)
            })()),
            Request::SetAutostart { enabled } => match &*self.autostart.lock().unwrap() {
                Some(f) => Response::from(f(enabled)),
                None => Response::err("unsupported", "this build has no autostart support (use the desktop app)"),
            },
            Request::GetLogs => Response::ok(c.events.logs()),
            Request::Shutdown => {
                *self.shutdown.0.lock().unwrap() = true; self.shutdown.1.notify_all();
                let hook = self.on_shutdown.lock().unwrap().take();
                if let Some(f) = hook { f(); }
                Response::ok(())
            }
        }
    }

    /// Starts the IPC listener on a background thread. Call only while holding the app.lock (a leftover socket from a dead daemon is replaced).
    pub fn serve_ipc(self: &Arc<Self>) -> Result<()> {
        let l = transport::bind(&self.core.cfg.state_dir)?;
        let me = self.clone();
        let limit = ConnLimit::default();
        std::thread::spawn(move || loop {
            let Ok(conn) = l.accept() else { continue };
            let Some(slot) = limit.try_acquire(MAX_CONNS) else { continue }; // over the cap: `conn` drops, the peer sees a closed connection
            let me = me.clone();
            std::thread::spawn(move || { let _slot = slot; me.serve_conn(conn) });
        });
        Ok(())
    }

    fn serve_conn(&self, mut conn: transport::Conn) {
        let Ok(mut w) = conn.writer() else { return };
        let set_timeout = conn.timeout_setter();
        let mut r = BufReader::new(conn.reader());
        if let Some(t) = conn.token() {
            set_timeout(Some(PRE_AUTH_TIMEOUT));
            if !token_ok(&mut r, &t) { return; }
            set_timeout(None); // SubscribeEvents waits for events without limit
        }
        loop {
            let Ok(Some(line)) = read_line_bounded(&mut r, MAX_REQUEST_LINE) else { return };
            let send = |w: &mut dyn Write, v: &serde_json::Value| writeln!(w, "{v}").and_then(|_| w.flush());
            match serde_json::from_str::<Request>(&line) {
                Ok(Request::SubscribeEvents) => {
                    let rx = self.core.events.subscribe();
                    if send(&mut w, &serde_json::to_value(Response::ok(())).unwrap()).is_err() { return; }
                    while let Ok(e) = rx.recv() { if send(&mut w, &serde_json::to_value(e).unwrap()).is_err() { return; } }
                    return;
                }
                Ok(req) => { let down = matches!(req, Request::Shutdown); if send(&mut w, &serde_json::to_value(self.handle(req)).unwrap()).is_err() || down { return; } }
                Err(e) => { if send(&mut w, &serde_json::to_value(Response::err("bad_request", e)).unwrap()).is_err() { return; } }
            }
        }
    }
}

/// Client side: the CLI and a second app launch use this to reach the running daemon.
pub struct Client { r: BufReader<Box<dyn std::io::Read + Send>>, w: Box<dyn Write + Send>, set_timeout: Box<dyn Fn(Option<Duration>) + Send> }

/// How long a query waits for the daemon's answer. Restore/evict requests run as long as the work does, so they are not limited.
pub const REPLY_TIMEOUT: Duration = Duration::from_secs(60);

/// Unix sockets cannot have a path of 104 bytes or more (macOS; Linux 108): such a state folder can never reach a daemon, which must not look like "no daemon is running".
pub fn path_problem(state_dir: &Path) -> Option<String> {
    #[cfg(unix)]
    { let n = state_dir.join("control.sock").as_os_str().len(); if n >= 104 { return Some(format!("cannot reach the daemon: the control socket path {} is {n} bytes, over the 103-byte limit; use a shorter state folder", state_dir.join("control.sock").display())); } }
    #[cfg(not(unix))]
    let _ = state_dir;
    None
}

impl Client {
    /// Err = no live daemon for this state_dir.
    pub fn connect(state_dir: &Path) -> Result<Client> {
        let mut conn = transport::connect(state_dir)?;
        let w = conn.writer()?;
        let set_timeout = conn.timeout_setter();
        Ok(Client { r: BufReader::new(conn.reader()), w: Box::new(w), set_timeout })
    }
    pub fn call(&mut self, req: &Request) -> Result<Response> {
        let long = matches!(req, Request::EvictNow { .. } | Request::HydrateNow { .. } | Request::RestoreAllAndSave { .. });
        self.call_within(req, if long { None } else { Some(REPLY_TIMEOUT) })
    }
    pub fn call_within(&mut self, req: &Request, limit: Option<Duration>) -> Result<Response> {
        writeln!(self.w, "{}", serde_json::to_string(req)?)?;
        self.w.flush()?;
        let mut l = String::new();
        (self.set_timeout)(limit);
        let n = self.r.read_line(&mut l);
        (self.set_timeout)(None); // the event stream after SubscribeEvents waits without limit
        match n {
            Ok(0) => return Err(Error::State("daemon closed the connection".into())),
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => return Err(Error::State(format!("the daemon did not answer within {} s; it is busy (for example restoring many folders). Try again in a moment.", limit.map_or(0, |d| d.as_secs_f32().round() as u64)))),
            Err(e) => return Err(e.into()),
            Ok(_) => {}
        }
        Ok(serde_json::from_str(&l)?)
    }
    /// After a successful SubscribeEvents call: next pushed event (None when the daemon went away).
    pub fn next_event(&mut self) -> Option<Event> {
        let mut l = String::new();
        if self.r.read_line(&mut l).ok()? == 0 { return None; }
        serde_json::from_str(&l).ok()
    }
}

#[cfg(unix)]
mod transport {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::{UnixListener, UnixStream};

    pub struct Listener(UnixListener);
        /// One socket handle for reader, writer and timeout: on Windows a try_clone() is a separate handle, so a timeout set on one clone does not reach the others.
    pub struct Shared<S>(std::sync::Arc<S>);
    impl<S> Clone for Shared<S> { fn clone(&self) -> Self { Shared(self.0.clone()) } }
    impl std::io::Read for Shared<UnixStream> { fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> { (&*self.0).read(b) } }
    impl std::io::Write for Shared<UnixStream> { fn write(&mut self, b: &[u8]) -> std::io::Result<usize> { (&*self.0).write(b) } fn flush(&mut self) -> std::io::Result<()> { (&*self.0).flush() } }
    pub struct Conn(Shared<UnixStream>);
    impl Listener { pub fn accept(&self) -> std::io::Result<Conn> { self.0.accept().map(|c| Conn(Shared(std::sync::Arc::new(c.0)))) } }
    impl Conn {
        pub fn writer(&mut self) -> std::io::Result<Shared<UnixStream>> { Ok(self.0.clone()) }
        pub fn reader(&mut self) -> Box<dyn std::io::Read + Send> { Box::new(self.0.clone()) }
        pub fn token(&self) -> Option<String> { None }
        pub fn timeout_setter(&mut self) -> Box<dyn Fn(Option<Duration>) + Send> { let s = self.0.clone(); Box::new(move |d| { let _ = s.0.set_read_timeout(d); }) }
    }
    fn path(d: &Path) -> PathBuf { d.join("control.sock") }
    pub fn bind(d: &Path) -> Result<Listener> {
        if super::path_problem(d).is_some() { return Err(Error::Invalid(crate::Problem::SocketPath)); } // coded so the app can say it in the user's language
        let p = path(d);
        let _ = std::fs::remove_file(&p); // stale socket of a dead daemon: the caller holds app.lock
        let l = UnixListener::bind(&p)?;
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600))?;
        Ok(Listener(l))
    }
    pub fn connect(d: &Path) -> Result<Conn> { if let Some(m) = super::path_problem(d) { return Err(Error::State(m)); } Ok(Conn(Shared(std::sync::Arc::new(UnixStream::connect(path(d))?)))) }
}

#[cfg(not(unix))]
mod transport {
    use super::*;
    use std::net::{TcpListener, TcpStream};

    pub struct Listener(TcpListener, String);
        /// One socket handle for reader, writer and timeout: on Windows a try_clone() is a separate handle, so a timeout set on one clone does not reach the others.
    pub struct Shared<S>(std::sync::Arc<S>);
    impl<S> Clone for Shared<S> { fn clone(&self) -> Self { Shared(self.0.clone()) } }
    impl std::io::Read for Shared<TcpStream> { fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> { (&*self.0).read(b) } }
    impl std::io::Write for Shared<TcpStream> { fn write(&mut self, b: &[u8]) -> std::io::Result<usize> { (&*self.0).write(b) } fn flush(&mut self) -> std::io::Result<()> { (&*self.0).flush() } }
    pub struct Conn(Shared<TcpStream>, Option<String>);
    impl Listener { pub fn accept(&self) -> std::io::Result<Conn> { self.0.accept().map(|c| Conn(Shared(std::sync::Arc::new(c.0)), Some(self.1.clone()))) } }
    impl Conn {
        pub fn writer(&mut self) -> std::io::Result<Shared<TcpStream>> { Ok(self.0.clone()) }
        pub fn reader(&mut self) -> Box<dyn std::io::Read + Send> { Box::new(self.0.clone()) }
        pub fn token(&self) -> Option<String> { self.1.clone() }
        pub fn timeout_setter(&mut self) -> Box<dyn Fn(Option<Duration>) + Send> { let s = self.0.clone(); Box::new(move |d| { let _ = s.0.set_read_timeout(d); }) }
    }
    fn path(d: &Path) -> PathBuf { d.join("control.port") }
    // shortcut: token from the OS-seeded RandomState hasher, upgrade to a CSPRNG crate (getrandom) when this carries more than same-user loopback control.
    fn token() -> String {
        use std::hash::{BuildHasher, Hasher};
        (0..4).map(|i| { let mut h = std::collections::hash_map::RandomState::new().build_hasher(); h.write_u32(i); format!("{:016x}", h.finish()) }).collect()
    }
    pub fn bind(d: &Path) -> Result<Listener> {
        let l = TcpListener::bind("127.0.0.1:0")?;
        let t = token();
        std::fs::write(path(d), format!("{} {}", l.local_addr()?.port(), t))?;
        Ok(Listener(l, t))
    }
    pub fn connect(d: &Path) -> Result<Conn> {
        let s = std::fs::read_to_string(path(d))?;
        let (port, tok) = s.split_once(' ').ok_or_else(|| Error::State("bad control.port".into()))?;
        let mut c = TcpStream::connect_timeout(&format!("127.0.0.1:{port}").parse().map_err(|_| Error::State("bad port".into()))?, Duration::from_secs(2))?;
        writeln!(c, "{tok}")?;
        Ok(Conn(Shared(std::sync::Arc::new(c)), None))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn ct_eq_equal_unequal_and_different_length() {
        assert!(ct_eq(b"abc123", b"abc123"));
        assert!(ct_eq(b"", b""));
        assert!(!ct_eq(b"abc123", b"abc124"));
        assert!(!ct_eq(b"abc123", b"abc12"));
        assert!(!ct_eq(b"abc", b"abc123"));
    }

    #[test]
    fn bounded_line_accepts_the_limit_and_refuses_one_more() {
        let mut ok = Cursor::new(format!("{}\nnext\n", "a".repeat(8)));
        assert_eq!(read_line_bounded(&mut ok, 8).unwrap().as_deref(), Some("a".repeat(8).as_str()));
        assert_eq!(read_line_bounded(&mut ok, 8).unwrap().as_deref(), Some("next"));
        assert!(read_line_bounded(&mut ok, 8).unwrap().is_none());
        let mut long = Cursor::new(format!("{}\n", "a".repeat(9)));
        assert_eq!(read_line_bounded(&mut long, 8).unwrap_err().kind(), std::io::ErrorKind::InvalidData);
        let mut endless = Cursor::new(vec![b'a'; 1 << 20]); // no newline at all: stops after max + 1 bytes
        assert!(read_line_bounded(&mut endless, 8).is_err());
        assert_eq!(endless.position(), 9);
    }

    #[test]
    fn token_must_match_exactly_and_fit() {
        assert!(token_ok(&mut Cursor::new("s3cret\n"), "s3cret"));
        assert!(token_ok(&mut Cursor::new("s3cret\r\n"), "s3cret"));
        for bad in ["s3cre\n", "s3cret2\n", "\n", ""] { assert!(!token_ok(&mut Cursor::new(bad), "s3cret"), "{bad:?}"); }
        assert!(!token_ok(&mut Cursor::new("x".repeat(100_000)), "s3cret"));
    }

    #[test]
    fn silent_peer_is_dropped_by_the_pre_auth_timeout() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let _c = std::net::TcpStream::connect(l.local_addr().unwrap()).unwrap(); // connects, sends nothing
        let (s, _) = l.accept().unwrap();
        s.set_read_timeout(Some(Duration::from_millis(100))).unwrap();
        let t = std::time::Instant::now();
        assert!(!token_ok(&mut BufReader::new(s), "s3cret"));
        assert!(t.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn conn_limit_refuses_past_max_and_frees_on_drop() {
        let l = ConnLimit::default();
        let a = l.try_acquire(2).unwrap();
        let _b = l.try_acquire(2).unwrap();
        assert!(l.try_acquire(2).is_none());
        drop(a);
        assert!(l.try_acquire(2).is_some());
    }
}
