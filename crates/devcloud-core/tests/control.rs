use devcloud_core::config::Config;
use devcloud_core::control::{Client, Engine, Request, Response};
use devcloud_core::core::{DaemonState, Snapshot};
use devcloud_core::events::{redact, Event};
use devcloud_core::lock::AppLock;
use devcloud_core::{gate::MarkerGate, Core};
use std::{fs, path::Path, sync::Arc, time::Duration};

struct Env { _t: tempfile::TempDir, root: std::path::PathBuf, remote: std::path::PathBuf, cfg_path: std::path::PathBuf, eng: Arc<Engine> }

fn env() -> Env {
    let t = tempfile::tempdir().unwrap();
    let (root, remote, st) = (t.path().join("Dev"), t.path().join("share"), t.path().join("st"));
    for d in [&root, &remote] { fs::create_dir_all(d).unwrap(); }
    let cfg = Config { developer_root: root.clone(), remote_root: remote.clone(), state_dir: st, idle_secs: 100, zstd_level: 3, scanner_images: vec![], mount: None, pins: vec![], language: String::new() };
    let cfg_path = t.path().join("config.toml");
    cfg.save_atomic(&cfg_path).unwrap();
    let eng = Engine::new(Arc::new(Core::new(cfg, Arc::new(MarkerGate)).unwrap()), cfg_path.clone());
    Env { _t: t, root, remote, cfg_path, eng }
}
fn project(root: &Path, n: &str) { fs::create_dir_all(root.join(n).join("src")).unwrap(); fs::write(root.join(n).join("src/a.txt"), "hello").unwrap(); }
fn ok(r: Response) -> serde_json::Value { assert!(r.ok, "{:?}", r.error); r.data.unwrap_or_default() }
fn snap(e: &Env) -> Snapshot { serde_json::from_value(ok(e.eng.handle(Request::GetSnapshot))).unwrap() }
fn state(e: &Env, p: &str) -> String { snap(e).projects.into_iter().find(|x| x.name == p).unwrap().state }

#[test]
fn snapshot_pin_evict_hydrate_roundtrip() {
    let e = env();
    project(&e.root, "p1");
    assert_eq!(state(&e, "p1"), "LOCAL");
    ok(e.eng.handle(Request::Pin { project: "p1".into() }));
    assert!(snap(&e).projects[0].pinned);
    ok(e.eng.handle(Request::Unpin { project: "p1".into() }));
    ok(e.eng.handle(Request::EvictNow { project: "p1".into() }));
    assert_eq!(state(&e, "p1"), "EVICTED");
    let s = snap(&e);
    assert!(s.freed_bytes > 0 && s.remote_bytes > 0, "sizes come from the archive meta");
    ok(e.eng.handle(Request::HydrateNow { project: "p1".into() }));
    assert_eq!(state(&e, "p1"), "LOCAL");
}

#[test]
fn pause_stops_background_eviction_but_never_hydration() {
    let e = env();
    project(&e.root, "p1");
    ok(e.eng.handle(Request::EvictNow { project: "p1".into() }));
    ok(e.eng.handle(Request::SetPaused { paused: true }));
    assert_eq!(snap(&e).state, DaemonState::Paused);
    // an evicted folder still restores while paused
    ok(e.eng.handle(Request::HydrateNow { project: "p1".into() }));
    assert_eq!(state(&e, "p1"), "LOCAL");
    // an idle project is not evicted by the cycle while paused
    project(&e.root, "p2");
    let far = fs::OpenOptions::new().write(true).open(e.root.join("p2/src/a.txt")).unwrap();
    far.set_modified(std::time::SystemTime::now() - Duration::from_secs(10_000)).unwrap();
    drop(far);
    e.eng.core.cycle().unwrap();
    assert_eq!(state(&e, "p2"), "LOCAL");
}

#[test]
fn paused_flag_survives_restart() {
    let e = env();
    ok(e.eng.handle(Request::SetPaused { paused: true }));
    let again = Core::new(e.eng.core.cfg.clone(), Arc::new(MarkerGate)).unwrap();
    assert!(again.paused());
}

#[test]
fn test_remote_probe_leaves_nothing_behind_and_reports_failure() {
    let e = env();
    ok(e.eng.handle(Request::TestRemote { config: None }));
    assert_eq!(fs::read_dir(&e.remote).unwrap().count(), 0, "probe file is deleted");
    let mut bad = e.eng.core.cfg.clone();
    bad.remote_root = e.root.join("missing");
    let r = e.eng.handle(Request::TestRemote { config: Some(bad) });
    assert!(!r.ok);
}

#[test]
fn save_config_hot_reloads_and_refuses_silent_root_switch() {
    let e = env();
    project(&e.root, "p1");
    let mut c = e.eng.core.cfg.clone();
    c.idle_secs = 7;
    c.pins = vec!["p1".into()];
    let d = ok(e.eng.handle(Request::SaveConfig { config: c.clone() }));
    assert_eq!(d["restart_required"], false);
    assert_eq!(e.eng.core.hot().idle_secs, 7);
    assert_eq!(Config::load(&e.cfg_path).unwrap().idle_secs, 7);
    assert!(e.eng.core.evict_at("p1", u64::MAX / 2).is_err(), "new pin applies without restart");
    // developer_root switch while a project is evicted: refused, nothing written
    c.pins.clear();
    ok(e.eng.handle(Request::SaveConfig { config: c.clone() }));
    ok(e.eng.handle(Request::EvictNow { project: "p1".into() }));
    let mut moved = c.clone();
    moved.developer_root = e.root.parent().unwrap().join("Dev2");
    fs::create_dir_all(&moved.developer_root).unwrap();
    let r = e.eng.handle(Request::SaveConfig { config: moved.clone() });
    assert!(!r.ok && r.code.as_deref() == Some("evicted_projects_exist") && r.error.as_deref() == Some("1"), "{r:?}");
    assert_eq!(Config::load(&e.cfg_path).unwrap().developer_root, e.root);
    // the one-click path restores first, then switches
    let d = ok(e.eng.handle(Request::RestoreAllAndSave { config: moved.clone() }));
    assert_eq!(d["restart_required"], true);
    assert_eq!(state(&e, "p1"), "LOCAL");
    assert_eq!(Config::load(&e.cfg_path).unwrap().developer_root, moved.developer_root);
}

#[test]
fn invalid_paths_are_refused() {
    let e = env();
    let mut c = e.eng.core.cfg.clone();
    c.remote_root = e.root.join("inside");
    fs::create_dir_all(&c.remote_root).unwrap();
    assert!(!e.eng.handle(Request::SaveConfig { config: c.clone() }).ok, "remote inside developer_root");
    c.remote_root = e.remote.clone();
    c.developer_root = e.remote.clone();
    assert!(!e.eng.handle(Request::SaveConfig { config: c }).ok, "same folder");
}

#[test]
fn second_instance_is_refused_and_lock_frees_on_drop() {
    let e = env();
    let sd = &e.eng.core.cfg.state_dir;
    let a = AppLock::acquire(sd).unwrap().unwrap();
    assert!(AppLock::acquire(sd).unwrap().is_none());
    drop(a);
    assert!(AppLock::acquire(sd).unwrap().is_some());
}

#[test]
fn ipc_roundtrip_events_logs_and_shutdown() {
    let e = env();
    project(&e.root, "p1");
    e.eng.serve_ipc().unwrap();
    let sd = e.eng.core.cfg.state_dir.clone();
    #[cfg(unix)]
    { use std::os::unix::fs::PermissionsExt; assert_eq!(fs::metadata(sd.join("control.sock")).unwrap().permissions().mode() & 0o777, 0o600); }
    let mut sub = Client::connect(&sd).unwrap();
    assert!(sub.call(&Request::SubscribeEvents).unwrap().ok);
    let mut c = Client::connect(&sd).unwrap();
    assert!(c.call(&Request::Ping).unwrap().ok);
    assert!(c.call(&Request::EvictNow { project: "p1".into() }).unwrap().ok);
    let ev = sub.next_event().unwrap();
    assert!(matches!(ev, Event::ProjectStateChanged { .. }), "{ev:?}");
    let logs = c.call(&Request::GetLogs).unwrap().data.unwrap();
    assert!(logs.as_array().unwrap().iter().any(|l| l.as_str().unwrap().contains("p1")));
    assert!(!e.eng.wait_shutdown(Duration::from_millis(10)));
    let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let h = hits.clone();
    e.eng.set_shutdown_hook(Box::new(move || { h.fetch_add(1, std::sync::atomic::Ordering::SeqCst); }));
    assert!(c.call(&Request::Shutdown).unwrap().ok);
    assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 1, "Shutdown runs the hook (the desktop app quits through it)");
    assert!(e.eng.wait_shutdown(Duration::from_millis(10)));
}

#[test]
fn no_daemon_means_connect_fails_and_stale_endpoint_is_replaced() {
    let e = env();
    assert!(Client::connect(&e.eng.core.cfg.state_dir).is_err());
    fs::write(e.eng.core.cfg.state_dir.join(if cfg!(unix) { "control.sock" } else { "control.port" }), b"stale").unwrap();
    assert!(Client::connect(&e.eng.core.cfg.state_dir).is_err());
    e.eng.serve_ipc().unwrap();
    assert!(Client::connect(&e.eng.core.cfg.state_dir).unwrap().call(&Request::Ping).unwrap().ok);
}

#[test]
fn logs_never_carry_secrets() {
    assert_eq!(redact("mount smb://kim:hunter2@nas/share failed"), "mount smb://***@nas/share failed");
    assert_eq!(redact("retry password=hunter2 now"), "retry password=*** now");
}

#[test]
fn probe_rejects_empty_and_overlapping_remote() {
    let d = tempfile::tempdir().unwrap();
    let (root, remote) = (d.path().join("dev"), d.path().join("arch"));
    for p in [&root, &remote] { fs::create_dir_all(p).unwrap(); }
    let mut cfg = Config { developer_root: root.clone(), remote_root: remote.clone(), state_dir: d.path().join("st"), idle_secs: 100, zstd_level: 3, scanner_images: vec![], mount: None, pins: vec![], language: String::new() };
    assert!(devcloud_core::control::probe(&cfg).is_ok());
    cfg.remote_root = "".into();
    assert!(devcloud_core::control::probe(&cfg).is_err(), "empty must not probe the current directory");
    cfg.remote_root = root.join("inner"); fs::create_dir_all(&cfg.remote_root).unwrap();
    assert!(devcloud_core::control::probe(&cfg).is_err(), "archive inside projects folder");
    cfg.remote_root = d.path().join("missing");
    assert!(devcloud_core::control::probe(&cfg).is_err(), "missing folder");
}

/// RC13 F1: the share is mounted but the archive subfolder is missing: ArchiveMissing, and no second mount attempt.
#[cfg(target_os = "linux")]
#[test]
fn missing_subfolder_on_a_mounted_share_is_archive_missing_without_mounting() {
    let t = tempfile::tempdir().unwrap();
    let share = t.path().join("smb-share:server=h,share=s");
    std::fs::create_dir_all(&share).unwrap();
    let cfg = devcloud_core::Config { developer_root: t.path().join("dev"), remote_root: share.join("sub"), state_dir: t.path().join("st"), idle_secs: 100, zstd_level: 3, scanner_images: vec![], mount: Some(devcloud_core::config::MountConfig { share_url: "smb://u@h/s".into(), mountpoint: None }), pins: vec![], language: String::new() };
    let e = devcloud_core::control::probe(&cfg).unwrap_err();
    assert!(matches!(e, devcloud_core::Error::Invalid(devcloud_core::Problem::ArchiveMissing)), "{e:?}");
}

/// RC9 K15: a state folder whose control socket path is over the Unix limit must report that the daemon cannot be reached, not look like "no daemon".
#[cfg(unix)]
#[test]
fn long_control_socket_path_is_reported() {
    let long = std::path::PathBuf::from(format!("/tmp/{}", "a".repeat(110)));
    let m = devcloud_core::control::path_problem(&long).expect("too long");
    assert!(m.contains("cannot reach the daemon"), "{m}");
    assert!(Client::connect(&long).is_err());
    assert!(devcloud_core::control::path_problem(std::path::Path::new("/tmp/short")).is_none());
}

/// z8: a daemon that never answers makes the CLI give up with a clear message instead of waiting for ever.
#[cfg(unix)]
#[test]
fn client_gives_up_when_the_daemon_does_not_answer() {
    let t = tempfile::tempdir().unwrap();
    let l = std::os::unix::net::UnixListener::bind(t.path().join("control.sock")).unwrap();
    let h = std::thread::spawn(move || { let c = l.accept().unwrap(); std::thread::sleep(std::time::Duration::from_secs(2)); drop(c); });
    let mut c = devcloud_core::control::Client::connect(t.path()).unwrap();
    let t0 = std::time::Instant::now();
    let e = c.call_within(&Request::GetSnapshot, Some(std::time::Duration::from_millis(200))).unwrap_err().to_string();
    assert!(t0.elapsed() < std::time::Duration::from_secs(1) && e.contains("did not answer"), "{e}");
    h.join().unwrap();
}
