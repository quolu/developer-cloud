//! Glue: the engine (devcloud-core + OS gate) behind the UI's Backend trait, the tray status pump, and first-run setup.
use crate::i18n::{self, t, tf};
use crate::p6;
use crate::tray::{IconState, TrayStatus};
use crate::ui::{Backend, Notice, ShareGot, ShareQuery, ShareReply};
use crate::window::UserEvent;
use devcloud_core::config::{default_state_dir, Config};
use devcloud_core::control::{Engine, Request, Response};
use devcloud_core::core::{DaemonState, Snapshot};
use devcloud_core::events::{Event, LogEntry};
use devcloud_core::lock::AppLock;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use winit::event_loop::EventLoopProxy;

/// State shared with the worker threads (they hold an Arc, never a reference to the backend).
struct Shared {
    engine: Mutex<Option<Arc<Engine>>>,
    snap: Mutex<Option<Snapshot>>,
    notices: Mutex<Vec<Notice>>,
    proxy: Mutex<Option<EventLoopProxy<UserEvent>>>,
    /// Serializes language saves; each save reads the newest choice inside the lock, so the last pick always wins.
    lang_save: Mutex<()>,
    /// A config.toml exists (or setup finished): the wizard is for first runs only, never for "the engine is still starting".
    configured: AtomicBool,
    /// (error code, detail) of a failed start from an existing config; the user stays in the app and can fix the settings.
    startup_error: Mutex<Option<(String, String)>>,
    /// The config.toml read at launch, so Settings is editable before (or without) a running engine.
    loaded: Mutex<Option<Config>>,
    /// A settings save made while the engine was still starting: applied as SaveConfig once it is up (never a second engine).
    pending_save: Mutex<Option<(String, Config)>>,
    /// config.toml as the engine last saved/reloaded it: the UI reads this every frame, never the file (refreshed on ConfigUpdated, after every request, every 3 s).
    cfg: Mutex<Option<Config>>,
}

pub struct AppBackend { config_path: PathBuf, sh: Arc<Shared>, _lock: AppLock }

impl Shared {
    fn send(&self, e: UserEvent) { if let Some(p) = &*self.proxy.lock().unwrap() { let _ = p.send_event(e); } }
    fn push(&self, n: Notice) { self.notices.lock().unwrap().push(n); self.send(UserEvent::Wake); }
    fn engine(&self) -> Option<Arc<Engine>> { self.engine.lock().unwrap().clone() }
    fn refresh_cfg(&self, e: &Engine) { *self.cfg.lock().unwrap() = Some(e.current_config()); }
    fn set_engine(self: &Arc<Self>, e: Arc<Engine>) {
        self.refresh_cfg(&e);
        *self.engine.lock().unwrap() = Some(e.clone());
        // `devcloud stop` reaches the engine as Shutdown; the app is only done when its window loop quits, the same way the tray's Quit does
        let sh = self.clone();
        e.set_shutdown_hook(Box::new(move || sh.send(UserEvent::Quit)));
        let e2 = e.clone();
        std::thread::spawn(move || { let _ = devcloud_runtime::run_cycles(&e2); });
        self.flush_pending(&e);
        self.send(UserEvent::Wake);
    }
    /// A save queued during STARTING whose start then failed: it is the repair, so run it as a resave (always ends in a "save" notice, which clears the UI's busy state).
    fn resave_pending(self: &Arc<Self>, path: PathBuf) {
        let Some((label, config)) = self.pending_save.lock().unwrap().take() else { return };
        resave(self.clone(), path, &label, config);
    }
    /// Sends the save that arrived during STARTING; whoever takes it from the slot (this or `request`) sends it, so it goes out exactly once.
    fn flush_pending(self: &Arc<Self>, e: &Arc<Engine>) {
        let Some((label, config)) = self.pending_save.lock().unwrap().take() else { return };
        let (e, sh) = (e.clone(), self.clone());
        std::thread::spawn(move || { let n = notice(&label, e.handle(Request::SaveConfig { config })); sh.refresh_cfg(&e); sh.push(n); });
    }
}

fn gib(b: u64) -> String { format!("{:.1} GiB", b as f64 / (1u64 << 30) as f64) }

fn share_notice(query: ShareQuery, r: devcloud_core::Result<ShareGot>) -> Notice {
    let (ok, code, message, got) = match r { Ok(got) => (true, None, String::new(), got), Err(e) => (false, Some(e.code().to_string()), e.detail(), ShareGot::Failed) };
    Notice { label: "shares".into(), ok, code, message, share: Some(ShareReply { query, got }) }
}

fn notice(label: &str, r: Response) -> Notice {
    Notice { label: label.into(), ok: r.ok, code: r.code, message: if r.ok { r.data.map(|d| d.to_string()).unwrap_or_default() } else { r.detail.or(r.error).unwrap_or_default() }, share: None }
}

impl AppBackend {
    /// `loaded` is the config.toml read at launch (None = first run).
    pub fn new(config_path: PathBuf, lock: AppLock, loaded: Option<Config>) -> Arc<Self> {
        devcloud_core::mount::set_password_provider(Box::new(|server, user| p6::get_smb_password(server, user)));
        let sh = Arc::new(Shared { engine: Mutex::new(None), snap: Mutex::new(None), notices: Mutex::new(vec![]), proxy: Mutex::new(None), lang_save: Mutex::new(()), configured: AtomicBool::new(loaded.is_some()), startup_error: Mutex::new(None), loaded: Mutex::new(loaded), pending_save: Mutex::new(None), cfg: Mutex::new(None) });
        let s2 = sh.clone();
        std::thread::spawn(move || pump(s2));
        Arc::new(Self { config_path, sh, _lock: lock })
    }

    pub fn set_proxy(&self, p: EventLoopProxy<UserEvent>) { *self.sh.proxy.lock().unwrap() = Some(p); }
    pub fn is_configured(&self) -> bool { self.sh.configured.load(Ordering::Relaxed) }

    /// Builds the OS gate + Core and runs the lifecycle loop on its own thread. Errors surface as a "start" notice.
    pub fn start(&self, cfg: Config) {
        let (sh, path) = (self.sh.clone(), self.config_path.clone());
        std::thread::spawn(move || match devcloud_runtime::start_engine(cfg, path.clone(), true) {
            Ok(e) => sh.set_engine(e),
            Err(e) => {
                *sh.startup_error.lock().unwrap() = Some((e.code().into(), e.detail()));
                sh.push(Notice { label: "start".into(), ok: false, code: Some(e.code().into()), message: e.detail(), share: None });
                sh.resave_pending(path);
            }
        });
    }

    /// The tray text in the current language (the window shell calls this right after a language switch).
    pub fn tray_status(&self) -> TrayStatus { status(&self.sh) }

    pub fn shutdown(&self) { if let Some(e) = self.sh.engine() { e.handle(Request::Shutdown); } }

    pub fn toggle_pause(&self) {
        if let Some(e) = self.sh.engine() { let p = e.core.paused(); e.handle(Request::SetPaused { paused: !p }); }
    }
}

fn status(sh: &Shared) -> TrayStatus {
    match &*sh.snap.lock().unwrap() {
        None if sh.configured.load(Ordering::Relaxed) && sh.startup_error.lock().unwrap().is_some() => {
            // the menu names the reason too, not only "could not start"
            let why = sh.startup_error.lock().unwrap().clone().map(|(c, d)| crate::tray::ellipsize(&crate::ui::localize(&c, &d), 120)).into_iter().collect();
            TrayStatus { icon: IconState::Offline, title: t("tray.start_failed"), lines: why, paused: false, failed: true }
        }
        None if sh.configured.load(Ordering::Relaxed) => TrayStatus { icon: IconState::Setup, title: t("tray.starting"), lines: vec![], paused: false, failed: false },
        None => TrayStatus { icon: IconState::Setup, title: t("tray.setup_needed"), lines: vec![], paused: false, failed: false },
        Some(s) => {
            let ev = s.projects.iter().filter(|p| p.state == "EVICTED").count();
            let (icon, word) = match s.state { DaemonState::Online => (IconState::Idle, t("status.online")), DaemonState::Offline => (IconState::Offline, t("status.offline")), DaemonState::Paused => (IconState::Paused, t("status.paused")) };
            TrayStatus { icon, title: tf("tray.title", &[("state", &word)]), lines: vec![tf("tray.freed", &[("size", &gib(s.freed_bytes))]), tf("tray.counts", &[("evicted", &ev.to_string()), ("local", &(s.projects.len() - ev).to_string())])], paused: s.paused, failed: false }
        }
    }
}

/// Refreshes the cached snapshot and the tray on every engine event and at least every 3 s.
fn pump(sh: Arc<Shared>) {
    let mut sub: Option<std::sync::mpsc::Receiver<Event>> = None;
    // The window redraws on every Status: send it only when the snapshot or the tray text changed (it was sent every 3 s, redrawing an unchanged window).
    let mut last = String::new();
    let mut announce = |sh: &Shared| { let st = status(sh); let key = format!("{:?}|{:?}", sh.snap.lock().unwrap(), st); if key != last { last = key; sh.send(UserEvent::Status(st)); } };
    loop {
        let Some(e) = sh.engine() else { announce(&sh); std::thread::sleep(Duration::from_millis(500)); continue };
        let rx = sub.get_or_insert_with(|| e.core.events.subscribe());
        if let Ok(s) = e.core.snapshot() { *sh.snap.lock().unwrap() = Some(s); }
        announce(&sh);
        // drain everything queued, but never lose a ShowDashboard among it
        let first = rx.recv_timeout(Duration::from_secs(3));
        let mut changed = !matches!(first, Ok(ref ev) if *ev != Event::ConfigUpdated); // a timeout or a ConfigUpdated: the file may have changed
        let mut show = matches!(first, Ok(Event::ShowDashboard));
        while let Ok(ev) = rx.try_recv() { show |= ev == Event::ShowDashboard; changed |= ev == Event::ConfigUpdated; }
        if changed { sh.refresh_cfg(&e); }
        if show { sh.send(UserEvent::Show); }
    }
}

    /// Saves `config` to config.toml and starts the engine again (used when the first start failed).
fn resave(sh: Arc<Shared>, path: PathBuf, label: &str, mut cfg: Config) {
    let label = label.to_string();
    std::thread::spawn(move || {
        let fail = |code: &str, m: String| sh.push(Notice { label: label.clone(), ok: false, code: Some(code.into()), message: m, share: None });
        if cfg.state_dir.as_os_str().is_empty() { if let Some(sd) = default_state_dir() { cfg.state_dir = sd; } }
        if let Err(e) = cfg.validate() { return fail(e.code(), e.detail()); }
        if let Err(e) = cfg.save_atomic(&path) { return fail(e.code(), e.detail()); }
        *sh.loaded.lock().unwrap() = Some(cfg.clone());
        match devcloud_runtime::start_engine(cfg, path, true) {
            Ok(e) => { *sh.startup_error.lock().unwrap() = None; sh.set_engine(e); sh.push(Notice { label: label.clone(), ok: true, code: None, message: "{\"restart_required\":false}".into(), share: None }); }
            Err(e) => { *sh.startup_error.lock().unwrap() = Some((e.code().into(), e.detail())); fail(e.code(), e.detail()); }
        }
    });
}

impl Backend for AppBackend {
    fn configured(&self) -> bool { self.is_configured() }
    fn snapshot(&self) -> Option<Snapshot> { self.sh.snap.lock().unwrap().clone() }
    fn config(&self) -> Option<Config> { self.sh.engine().and_then(|_| self.sh.cfg.lock().unwrap().clone()).or_else(|| self.sh.loaded.lock().unwrap().clone()) }
    fn logs(&self) -> Vec<LogEntry> { self.sh.engine().map(|e| e.core.events.entries()).unwrap_or_default() }
    fn startup_error(&self) -> Option<(String, String)> { self.sh.startup_error.lock().unwrap().clone() }

    fn request(&self, label: &str, req: Request) {
        let Some(e) = self.sh.engine() else {
            let Request::SaveConfig { config } = req else { return };
            if self.sh.startup_error.lock().unwrap().is_some() {
                // START_FAILED: saving the settings is how the user repairs it, so write them and start again.
                resave(self.sh.clone(), self.config_path.clone(), label, config);
            } else {
                // STARTING: queue it for the engine that is coming up; re-check, because it may have come up meanwhile
                *self.sh.pending_save.lock().unwrap() = Some((label.to_string(), config));
                if let Some(e) = self.sh.engine() { self.sh.flush_pending(&e); }
                // the start may have failed between the check above and the queueing: nobody else will take the slot then
                else if self.sh.startup_error.lock().unwrap().is_some() { self.sh.resave_pending(self.config_path.clone()); }
            }
            return;
        };
        let (label, sh) = (label.to_string(), self.sh.clone());
        // a failed manual action is a log line too, like the failures of the 60 s cycle
        let project = match &req { Request::EvictNow { project } | Request::HydrateNow { project } | Request::Pin { project } | Request::Unpin { project } => project.clone(), _ => String::new() };
        std::thread::spawn(move || {
            let r = e.handle(req);
            sh.refresh_cfg(&e);
            if !r.ok && !project.is_empty() { e.core.events.emit(Event::Error { project, message: r.detail.clone().or(r.error.clone()).unwrap_or_default(), code: r.code.clone().unwrap_or_else(|| "error".into()) }); }
            let n = notice(&label, r); sh.push(n);
        });
    }

    fn probe(&self, cfg: Config) {
        let sh = self.sh.clone();
        std::thread::spawn(move || {
            let r = devcloud_core::control::probe(&cfg);
            let (code, message) = match &r { Ok(()) => (None, String::new()), Err(e) => (Some(e.code().to_string()), e.detail()) };
            sh.push(Notice { label: "probe".into(), ok: r.is_ok(), code, message, share: None });
        });
    }

    fn finish_setup(&self, mut cfg: Config, smb_password: Option<String>) {
        let (sh, path) = (self.sh.clone(), self.config_path.clone());
        std::thread::spawn(move || {
            let done = |ok: bool, m: String| sh.push(Notice { label: "setup".into(), ok, code: None, message: m, share: None });
            let fail = |e: devcloud_core::Error| sh.push(Notice { label: "setup".into(), ok: false, code: Some(e.code().into()), message: e.detail(), share: None });
            let Some(sd) = default_state_dir() else { return done(false, t("app.no_data_dir")) };
            cfg.state_dir = sd;
            if let Err(e) = cfg.validate() { return fail(e); }
            if let Some(m) = &cfg.mount {
                let r = m.share_url.strip_prefix("smb://").and_then(|r| r.split_once('@')).map(|(u, rest)| (u.trim().to_string(), rest.split('/').next().unwrap_or("").trim().to_string()));
                let Some((user, host)) = r.filter(|(u, h)| !u.is_empty() && !h.is_empty()) else { return done(false, t("app.share_incomplete")) };
                if let Some(pw) = &smb_password { if let Err(e) = p6::store_smb_password(&host, &user, pw) { return sh.push(Notice { label: "setup".into(), ok: false, code: Some("secret_store".into()), message: e, share: None }); } }
            }
            if let Err(e) = cfg.save_atomic(&path) { return fail(e); }
            sh.configured.store(true, Ordering::Relaxed);
            *sh.loaded.lock().unwrap() = Some(cfg.clone());
            match devcloud_runtime::start_engine(cfg, path, true) {
                Ok(e) => { sh.set_engine(e); done(true, String::new()) }
                Err(e) => { *sh.startup_error.lock().unwrap() = Some((e.code().into(), e.detail())); fail(e) }
            }
        });
    }

    fn take_notices(&self) -> Vec<Notice> { std::mem::take(&mut *self.sh.notices.lock().unwrap()) }
    fn list_shares(&self, query: ShareQuery) {
        let sh = self.sh.clone();
        std::thread::spawn(move || {
            let r = devcloud_core::mount::list_shares(&query.0, &query.1, Some(&query.2));
            sh.push(share_notice(query, r.map(ShareGot::List)));
        });
    }
    fn browse_share(&self, query: ShareQuery, share: String, mount_point: String) {
        let sh = self.sh.clone();
        std::thread::spawn(move || {
            let mp = Some(mount_point.trim()).filter(|m| !m.is_empty()).map(Path::new);
            let r = devcloud_core::mount::mount_share_for_browse(&query.0, &query.1, &share, Some(&query.2), mp);
            sh.push(share_notice(query, r.map(ShareGot::Root)));
        });
    }
    fn pick_folder(&self, initial: Option<&Path>) -> Option<PathBuf> { p6::pick_folder(initial) }
    fn open_folder(&self, path: &Path) { p6::open_in_file_manager(path) }
    fn autostart_enabled(&self) -> bool { p6::is_autostart_enabled() }
    fn set_autostart(&self, on: bool) -> Result<(), String> { p6::set_autostart(on) }
    fn has_smb_password(&self, s: &str, u: &str) -> bool { p6::has_smb_password(s, u) }
    fn store_smb_password(&self, s: &str, u: &str, pw: &str) -> Result<(), String> { p6::store_smb_password(s, u, pw) }
    fn delete_smb_password(&self, s: &str, u: &str) -> Result<(), String> { p6::delete_smb_password(s, u) }
    fn set_language(&self, pref: &str) {
        i18n::set_language(pref);
        if let Some(e) = self.sh.engine() {
            let sh = self.sh.clone();
            std::thread::spawn(move || {
                let _g = sh.lang_save.lock().unwrap_or_else(|p| p.into_inner());
                let n = notice("language", e.handle(Request::SaveConfig { config: Config { language: i18n::preference(), ..e.current_config() } }));
                sh.refresh_cfg(&e);
                if !n.ok { sh.push(n); }
            });
        }
        self.sh.send(UserEvent::LanguageChanged);
    }

    fn relaunch(&self) {
        // quit only once the new process exists: a failed spawn must not leave the user with no app
        let spawned = std::env::current_exe().and_then(|exe| std::process::Command::new(exe).arg("--relaunch").spawn());
        match spawned { Ok(_) => self.sh.send(UserEvent::Quit), Err(e) => self.sh.push(Notice { label: "relaunch".into(), ok: false, code: None, message: e.to_string(), share: None }) }
    }
    fn now(&self) -> u64 { devcloud_core::core::now() }
    fn default_developer_root(&self) -> Option<PathBuf> { std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(|h| PathBuf::from(h).join("Developer")).filter(|p| p.is_dir()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The real engine behind the real Backend: start from a config, see the project in the snapshot, pin it over P5, get the answer as a notice.
    #[test]
    fn backend_starts_engine_and_serves_requests() {
        let _g = i18n::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let t = tempfile::tempdir().unwrap();
        let (root, remote, sd) = (t.path().join("Dev"), t.path().join("arch"), t.path().join("state"));
        for d in [root.join("proj"), remote.clone()] { std::fs::create_dir_all(d).unwrap(); }
        let cfg = Config { developer_root: root, remote_root: remote, state_dir: sd.clone(), idle_secs: 3600, zstd_level: 3, mount: None, scanner_images: vec![], pins: vec![], language: String::new() };
        let cp = t.path().join("config.toml");
        cfg.save_atomic(&cp).unwrap();
        let be = AppBackend::new(cp, AppLock::acquire(&sd).unwrap().unwrap(), None);
        assert!(!be.configured());
        be.start(cfg);
        let wait = |f: &dyn Fn() -> bool| { for _ in 0..600 { if f() { return true; } std::thread::sleep(Duration::from_millis(50)); } false }; // polls the condition; 30 s only bounds a real failure on a loaded CI host
        assert!(wait(&|| be.sh.engine().is_some()), "engine starts");
        assert!(wait(&|| be.snapshot().map_or(false, |s| s.projects.iter().any(|p| p.name == "proj"))), "snapshot lists the project");
        be.request("pin", Request::Pin { project: "proj".into() });
        assert!(wait(&|| { let n = be.take_notices(); n.iter().any(|n| n.label == "pin" && n.ok) }));
        be.request("save", Request::SaveConfig { config: Config { idle_secs: 7200, ..be.config().unwrap() } });
        assert!(wait(&|| be.take_notices().iter().any(|n| n.label == "save" && n.ok && n.message.contains("false"))));
        assert_eq!(be.config().unwrap().idle_secs, 7200);
        // live language switch: stored in config.toml and the tray text changes at once
        be.set_language("en");
        assert!(wait(&|| be.config().map_or(false, |c| c.language == "en")), "language persisted");
        assert!(std::fs::read_to_string(t.path().join("config.toml")).unwrap().contains("language = \"en\""));
        let en = be.tray_status().title;
        be.set_language("ja");
        assert_ne!(be.tray_status().title, en, "tray title follows the language without restart");
        be.set_language("");
        assert!(wait(&|| be.config().map_or(false, |c| c.language.is_empty())), "System = empty in config");
        assert!(devcloud_core::control::Client::connect(&sd).unwrap().call(&Request::Ping).unwrap().ok, "the CLI reaches the app's engine");
        be.shutdown();
    }

    /// F6: a save made while the engine is still starting waits for it and is applied once; it never starts a second engine.
    /// F9: the wizard does not report success for a share without a user. F10: the app's daemon answers that it has a window.
    #[test]
    fn save_during_starting_waits_for_the_engine_and_setup_needs_a_user() {
        let _g = i18n::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let t = tempfile::tempdir().unwrap();
        let (root, remote, sd) = (t.path().join("Dev"), t.path().join("arch"), t.path().join("state"));
        for d in [&root, &remote] { std::fs::create_dir_all(d).unwrap(); }
        let cfg = Config { developer_root: root, remote_root: remote, state_dir: sd.clone(), idle_secs: 3600, zstd_level: 3, mount: None, scanner_images: vec![], pins: vec![], language: String::new() };
        let cp = t.path().join("config.toml");
        cfg.save_atomic(&cp).unwrap();
        let be = AppBackend::new(cp, AppLock::acquire(&sd).unwrap().unwrap(), Some(cfg.clone()));
        be.request("save", Request::SaveConfig { config: Config { idle_secs: 7200, ..cfg.clone() } });
        assert!(be.sh.engine().is_none() && be.sh.pending_save.lock().unwrap().is_some() && be.take_notices().is_empty(), "queued, no second engine, no failure");
        be.start(cfg.clone());
        let wait = |f: &dyn Fn() -> bool| { for _ in 0..600 { if f() { return true; } std::thread::sleep(Duration::from_millis(50)); } false };
        assert!(wait(&|| be.take_notices().iter().any(|n| n.label == "save" && n.ok)), "applied once the engine is up");
        assert_eq!(be.config().unwrap().idle_secs, 7200);
        let r = devcloud_core::control::Client::connect(&sd).unwrap().call(&Request::Ping).unwrap();
        assert_eq!(r.data.unwrap()["window"], true);
        // wizard: a share address with no user is not a finished setup
        let mount = Some(devcloud_core::config::MountConfig { share_url: "smb://@nas.local/share".into(), mountpoint: None });
        be.finish_setup(Config { mount, ..cfg }, Some("pw".into()));
        assert!(wait(&|| be.take_notices().iter().any(|n| n.label == "setup" && !n.ok)));
        be.shutdown();
    }

    /// F21: a save queued during STARTING whose start then fails runs as a resave: a "save" notice comes out and the slot is empty.
    #[test]
    fn save_queued_during_a_failing_start_is_resaved_and_answered() {
        let _g = i18n::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let t = tempfile::tempdir().unwrap();
        let (root, remote, sd) = (t.path().join("Dev"), t.path().join("arch"), t.path().join("state"));
        std::fs::create_dir_all(&remote).unwrap();
        std::fs::write(&root, b"x").unwrap(); // developer_root is a file: the start fails
        let cfg = Config { developer_root: root, remote_root: remote, state_dir: sd.clone(), idle_secs: 3600, zstd_level: 3, mount: None, scanner_images: vec![], pins: vec![], language: String::new() };
        let be = AppBackend::new(t.path().join("config.toml"), AppLock::acquire(&sd).unwrap().unwrap(), Some(cfg.clone()));
        be.request("save", Request::SaveConfig { config: Config { idle_secs: 7200, ..cfg.clone() } });
        assert!(be.sh.pending_save.lock().unwrap().is_some(), "queued while STARTING");
        be.start(cfg);
        let mut got = false;
        for _ in 0..100 { if be.take_notices().iter().any(|n| n.label == "save") { got = true; break; } std::thread::sleep(Duration::from_millis(50)); }
        assert!(got, "the save is answered, so the UI clears busy");
        assert!(be.sh.pending_save.lock().unwrap().is_none());
    }

    /// F4: "configured" follows config.toml, not the engine, so a slow or failed start never opens the setup wizard.
    #[test]
    fn configured_is_true_while_engine_is_none_and_after_a_failed_start() {
        let _g = i18n::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        i18n::set_language("en");
        let t = tempfile::tempdir().unwrap();
        let (root, remote, sd) = (t.path().join("Dev"), t.path().join("arch"), t.path().join("state"));
        for d in [&root, &remote] { std::fs::create_dir_all(d).unwrap(); }
        let cfg = Config { developer_root: root, remote_root: remote, state_dir: sd.clone(), idle_secs: 3600, zstd_level: 3, mount: None, scanner_images: vec![], pins: vec![], language: String::new() };
        let be = AppBackend::new(t.path().join("config.toml"), AppLock::acquire(&sd).unwrap().unwrap(), Some(cfg.clone()));
        assert!(be.configured() && be.sh.engine().is_none(), "starting: configured, no engine yet");
        assert_eq!(Backend::config(&*be).map(|c| c.idle_secs), Some(3600), "settings are editable before the engine runs");
        assert_eq!(be.tray_status().title, i18n::t("tray.starting"));
        // a start that fails (state folder is a file) keeps the user in the app with the error
        let bad_state = t.path().join("afile");
        std::fs::write(&bad_state, b"x").unwrap();
        be.start(Config { state_dir: bad_state, ..cfg });
        for _ in 0..100 { if be.startup_error().is_some() { break; } std::thread::sleep(Duration::from_millis(50)); }
        assert!(be.startup_error().is_some(), "start error is kept");
        let ts = be.tray_status();
        assert!(ts.failed && ts.title == i18n::t("tray.start_failed") && !ts.lines.is_empty(), "tray names the failure and offers no pause");
        assert!(be.configured() && be.sh.engine().is_none());
    }
}
