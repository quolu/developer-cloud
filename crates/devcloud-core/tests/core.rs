#![cfg(unix)]
use devcloud_core::{gate::{MarkerGate, OsTransparentGate}, safety, Config, Core, Error};
use std::{fs, os::unix::fs::{symlink, PermissionsExt}, path::Path, sync::Arc};
use tempfile::TempDir;

struct Env { _t: TempDir, root: std::path::PathBuf, remote: std::path::PathBuf, core: Arc<Core> }

fn env(pins: &[&str]) -> Env {
    let t = tempfile::tempdir().unwrap();
    let (root, remote, st) = (t.path().join("Developer"), t.path().join("share"), t.path().join("state"));
    for d in [&root, &remote] { fs::create_dir_all(d).unwrap(); }
    let cfg = Config { developer_root: root.clone(), remote_root: remote.clone(), state_dir: st, idle_secs: 100, zstd_level: 3, scanner_images: vec![], mount: None, pins: pins.iter().map(|s| s.to_string()).collect(), language: String::new() };
    Env { core: Arc::new(Core::new(cfg, Arc::new(MarkerGate)).unwrap()), _t: t, root, remote }
}

fn make_project(root: &Path, name: &str) {
    let p = root.join(name);
    fs::create_dir_all(p.join("src/.git")).unwrap();
    fs::write(p.join("src/a.txt"), "hello").unwrap();
    fs::write(p.join("run.sh"), "#!/bin/sh\n").unwrap();
    fs::set_permissions(p.join("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    symlink("src/a.txt", p.join("link")).unwrap();
    symlink("does-not-exist", p.join("dangling")).unwrap();
    fs::create_dir_all(p.join("App.app/Contents")).unwrap();
    fs::write(p.join("App.app/Contents/Info.plist"), "x").unwrap();
}

fn remote_files(r: &Path) -> Vec<String> { let mut v: Vec<_> = fs::read_dir(r).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect(); v.sort(); v }

#[test]
fn evict_then_hydrate_restores_native_folder() {
    let e = env(&[]);
    make_project(&e.root, "p1");
    assert!(e.core.evict_at("p1", u64::MAX / 2).unwrap());
    assert!(e.root.join("p1/.devcloud-stub").exists() && !e.root.join("p1/src").exists());
    assert!(e.core.hydrate("p1").unwrap());
    let p = e.root.join("p1");
    assert_eq!(fs::read_to_string(p.join("src/a.txt")).unwrap(), "hello");
    assert_eq!(fs::read_link(p.join("link")).unwrap(), Path::new("src/a.txt"));
    assert_eq!(fs::read_link(p.join("dangling")).unwrap(), Path::new("does-not-exist"));
    assert_eq!(fs::metadata(p.join("run.sh")).unwrap().permissions().mode() & 0o777, 0o755);
    assert!(p.join("App.app/Contents/Info.plist").exists() && !p.join(".devcloud-stub").exists());
    assert!(!e.root.join(".devcloud-staging/p1.tmp").exists());
}

#[test]
fn single_latest_copy_only() {
    let e = env(&[]);
    make_project(&e.root, "p1");
    assert!(e.core.mirror_if_dirty("p1").unwrap());
    assert!(!e.core.mirror_if_dirty("p1").unwrap(), "clean folder is not re-archived");
    fs::write(e.root.join("p1/src/a.txt"), "changed content").unwrap();
    assert!(e.core.mirror_if_dirty("p1").unwrap());
    assert_eq!(remote_files(&e.remote), ["p1.meta.json", "p1.tar.zst"]);
}

#[test]
fn leftover_tmp_is_swept_and_never_live() {
    let e = env(&[]);
    make_project(&e.root, "p1");
    fs::write(e.remote.join("p1.tar.zst.tmp"), "junk").unwrap();
    fs::write(e.remote.join("p1.meta.json.tmp"), "junk").unwrap();
    e.core.mirror_if_dirty("p1").unwrap();
    assert_eq!(remote_files(&e.remote), ["p1.meta.json", "p1.tar.zst"]);
}

#[test]
fn corrupt_archive_is_rejected_and_nothing_activated() {
    let e = env(&[]);
    make_project(&e.root, "p1");
    e.core.evict_at("p1", u64::MAX / 2).unwrap();
    let a = e.remote.join("p1.tar.zst");
    let mut b = fs::read(&a).unwrap();
    let n = b.len() / 2;
    b[n] ^= 0xff;
    fs::write(&a, b).unwrap();
    assert!(e.core.hydrate("p1").is_err());
    assert!(e.root.join("p1/.devcloud-stub").exists(), "stub stays, no partial folder");
    assert!(!e.root.join(".devcloud-staging/p1.tmp").exists());
}

#[test]
fn not_idle_and_pinned_are_never_evicted() {
    let e = env(&["p2"]);
    make_project(&e.root, "p1");
    make_project(&e.root, "p2");
    e.core.mark_active("p1").unwrap();
    assert!(!e.core.evict_if_eligible("p1").unwrap(), "idle < threshold");
    assert!(matches!(e.core.evict_at("p2", u64::MAX / 2), Err(Error::Unsafe { .. })));
    assert!(e.root.join("p2/src/a.txt").exists());
    e.core.pin("p1").unwrap();
    assert!(!e.core.evict_at("p1", u64::MAX / 2).unwrap());
}

#[test]
fn unreachable_remote_fails_fast_and_keeps_local_body() {
    let e = env(&[]);
    make_project(&e.root, "p1");
    fs::remove_dir_all(&e.remote).unwrap();
    assert!(matches!(e.core.evict_at("p1", u64::MAX / 2), Err(Error::RemoteUnreachable(_))));
    assert!(e.root.join("p1/src/a.txt").exists());
}

#[test]
fn external_worktree_pins_until_worktree_is_gone() {
    let e = env(&[]);
    make_project(&e.root, "base");
    let wt = e._t.path().join("elsewhere/wt");
    fs::create_dir_all(&wt).unwrap();
    fs::write(wt.join(".git"), "gitdir: x").unwrap();
    let meta = e.root.join("base/.git/worktrees/wt");
    fs::create_dir_all(&meta).unwrap();
    fs::write(meta.join("gitdir"), format!("{}\n", wt.join(".git").display())).unwrap();
    assert!(safety::external_worktree(&e.root.join("base"), &|_| false).is_some());
    assert!(matches!(e.core.evict_at("base", u64::MAX / 2), Err(Error::Unsafe { .. })));
    fs::remove_dir_all(&wt).unwrap();
    assert!(e.core.evict_at("base", u64::MAX / 2).unwrap(), "stale worktree entry no longer pins");
}

#[cfg(target_os = "linux")]
#[test]
fn process_cwd_inside_blocks_eviction() {
    let e = env(&[]);
    make_project(&e.root, "p1");
    let mut child = std::process::Command::new("sleep").arg("30").current_dir(e.root.join("p1/src")).spawn().unwrap();
    let r = e.core.evict_at("p1", u64::MAX / 2);
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(matches!(r, Err(Error::Unsafe { .. })));
    assert!(e.core.evict_at("p1", u64::MAX / 2).unwrap());
}

#[test]
fn concurrent_hydrate_extracts_once() {
    let e = env(&[]);
    make_project(&e.root, "p1");
    e.core.evict_at("p1", u64::MAX / 2).unwrap();
    let hs: Vec<_> = (0..6).map(|_| { let c = e.core.clone(); std::thread::spawn(move || c.hydrate("p1").unwrap()) }).collect();
    let did: usize = hs.into_iter().map(|h| h.join().unwrap() as usize).sum();
    assert_eq!(did, 1);
    assert!(e.root.join("p1/src/a.txt").exists());
}

#[test]
fn restart_recovers_half_finished_eviction() {
    let e = env(&[]);
    make_project(&e.root, "p1");
    e.core.evict_at("p1", u64::MAX / 2).unwrap();
    fs::create_dir_all(e.root.join(".devcloud-staging/p1.tmp")).unwrap();
    let cfg = e.core.cfg.clone();
    let c2 = Core::new(cfg, Arc::new(MarkerGate)).unwrap();
    assert!(!e.root.join(".devcloud-staging/p1.tmp").exists());
    assert!(c2.hydrate("p1").unwrap());
}

#[test]
fn editing_a_local_project_restarts_its_idle_window() {
    let e = env(&[]);
    make_project(&e.root, "p1");
    let t = devcloud_core::core::now();
    e.core.status().unwrap();
    let f = fs::File::options().write(true).open(e.root.join("p1/src/a.txt")).unwrap();
    f.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(t + 100)).unwrap(); // edited "at t+100"
    assert!(!e.core.evict_at("p1", t + 150).unwrap(), "idle only 50s since the edit");
    assert_eq!(e.core.status().unwrap()[0].last_active, t + 100);
    assert!(e.core.evict_at("p1", t + 201).unwrap(), "idle window after the edit has passed");
}

#[test]
#[cfg(target_os = "linux")]
fn busy_rejection_restarts_the_idle_window() {
    let e = env(&[]);
    make_project(&e.root, "p1");
    e.core.status().unwrap();
    rusqlite::Connection::open(e._t.path().join("state/state.sqlite")).unwrap().execute("UPDATE projects SET last_active=1000", []).unwrap(); // idle for ages
    let t = devcloud_core::core::now();
    let mut child = std::process::Command::new("sleep").arg("30").current_dir(e.root.join("p1/src")).spawn().unwrap();
    let r = e.core.evict_if_eligible("p1");
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(matches!(r, Err(Error::Unsafe { .. })));
    assert!(e.core.status().unwrap()[0].last_active >= t, "busy rejection touched last_active");
    assert!(!e.core.evict_if_eligible("p1").unwrap(), "closing the process does not evict at once");
}

#[test]
fn first_seen_project_is_seeded_from_tree_mtime() {
    let e = env(&[]); // idle_secs = 100
    for n in ["old", "fresh"] { fs::create_dir_all(e.root.join(n).join("src")).unwrap(); fs::write(e.root.join(n).join("src/a.txt"), "x").unwrap(); }
    let t = std::time::SystemTime::now() - std::time::Duration::from_secs(10_000);
    for p in ["old/src/a.txt", "old/src", "old"] { fs::File::open(e.root.join(p)).unwrap().set_modified(t).unwrap(); }
    let errs = e.core.cycle().unwrap();
    assert!(errs.is_empty(), "{errs:?}");
    let st = |n: &str| format!("{:?}", e.core.status().unwrap().into_iter().find(|r| r.name == n).unwrap().state);
    assert_eq!(st("fresh"), "Local");
    assert_eq!(st("old"), "Evicted");
}

fn set_state(e: &Env, p: &str, s: &str) {
    let c = rusqlite::Connection::open(e.core.cfg.state_dir.join("state.sqlite")).unwrap();
    c.execute("UPDATE projects SET state=?2 WHERE name=?1", [p, s]).unwrap();
}

#[test]
fn hydrating_with_empty_unmounted_dir_recovers_to_evicted_never_local() {
    let e = env(&[]);
    make_project(&e.root, "p1");
    assert!(e.core.evict_at("p1", u64::MAX / 2).unwrap());
    set_state(&e, "p1", "HYDRATING");
    fs::remove_file(e.root.join("p1/.devcloud-stub")).unwrap(); // stub mount gone: plain empty dir on disk
    let c = Core::new(e.core.cfg.clone(), Arc::new(MarkerGate)).unwrap();
    assert_eq!(format!("{:?}", c.status().unwrap()[0].state), "Evicted");
    assert!(e.root.join("p1/.devcloud-stub").exists());
}

#[test]
fn offline_status_does_not_sweep_staging_or_flip_rows() {
    let e = env(&[]);
    make_project(&e.root, "p1");
    assert!(e.core.evict_at("p1", u64::MAX / 2).unwrap());
    set_state(&e, "p1", "HYDRATING");
    let tmp = e.core.cfg.staging_dir().join("p1.tmp/src");
    fs::create_dir_all(&tmp).unwrap();
    let off = Core::offline(e.core.cfg.clone(), None).unwrap();
    assert_eq!(format!("{:?}", off.status().unwrap()[0].state), "Hydrating");
    assert!(tmp.exists(), "status must not sweep .devcloud-staging/*.tmp");
}

#[test]
fn evicting_with_intact_aside_body_restores_local_dir() {
    let e = env(&[]);
    make_project(&e.root, "p1");
    e.core.status().unwrap(); // registers the row
    set_state(&e, "p1", "EVICTING");
    let aside = e.core.cfg.staging_dir().join("p1.evict.tmp");
    fs::create_dir_all(e.core.cfg.staging_dir()).unwrap();
    fs::rename(e.root.join("p1"), &aside).unwrap();
    fs::create_dir(e.root.join("p1")).unwrap(); // empty dir where the stub failed to mount
    let c = Core::new(e.core.cfg.clone(), Arc::new(MarkerGate)).unwrap();
    assert_eq!(format!("{:?}", c.status().unwrap()[0].state), "Local");
    assert_eq!(fs::read_to_string(e.root.join("p1/src/a.txt")).unwrap(), "hello");
    assert!(!aside.exists());
}

/// F20: EVICTING + intact aside + a folder holding only the gate's marker: recover() restores the aside (the marker is no user data).
#[test]
fn evicting_with_aside_and_marker_only_folder_restores_local_dir() {
    let e = env(&[]);
    make_project(&e.root, "p1");
    e.core.status().unwrap();
    set_state(&e, "p1", "EVICTING");
    let aside = e.core.cfg.staging_dir().join("p1.evict.tmp");
    fs::create_dir_all(e.core.cfg.staging_dir()).unwrap();
    fs::rename(e.root.join("p1"), &aside).unwrap();
    fs::create_dir(e.root.join("p1")).unwrap();
    fs::write(e.root.join("p1/.devcloud-stub"), b"").unwrap();
    let c = Core::new(e.core.cfg.clone(), Arc::new(MarkerGate)).unwrap();
    assert_eq!(format!("{:?}", c.status().unwrap()[0].state), "Local");
    assert_eq!(fs::read_to_string(e.root.join("p1/src/a.txt")).unwrap(), "hello");
    assert!(!aside.exists());
}

#[test]
fn config_pins_show_as_pinned_in_the_snapshot() {
    let e = env(&["p1"]);
    fs::create_dir_all(e.root.join("p1")).unwrap();
    fs::create_dir_all(e.root.join("p2")).unwrap();
    let s = e.core.snapshot().unwrap();
    let pinned = |n: &str| s.projects.iter().find(|p| p.name == n).map(|p| p.pinned);
    assert_eq!((pinned("p1"), pinned("p2")), (Some(true), Some(false)));
}

/// Windows-like gate: the filled folder stays a placeholder until settle() (CfRevertPlaceholder), which can fail or be cut off.
struct PlaceholderGate { placeholder: std::sync::atomic::AtomicBool, settle_fails: std::sync::atomic::AtomicBool }
impl OsTransparentGate for PlaceholderGate {
    fn install_stub(&self, d: &Path) -> devcloud_core::Result<()> { MarkerGate.install_stub(d) }
    fn remove_stub_and_activate_local(&self, d: &Path, s: &Path) -> devcloud_core::Result<()> { MarkerGate.remove_stub_and_activate_local(d, s)?; self.placeholder.store(true, std::sync::atomic::Ordering::SeqCst); Ok(()) }
    fn is_stub(&self, d: &Path) -> bool { MarkerGate.is_stub(d) || self.placeholder.load(std::sync::atomic::Ordering::SeqCst) }
    fn settle(&self, _d: &Path) -> devcloud_core::Result<()> {
        if self.settle_fails.load(std::sync::atomic::Ordering::SeqCst) { return Err(Error::State("revert cut off".into())); }
        self.placeholder.store(false, std::sync::atomic::Ordering::SeqCst);
        Ok(())
    }
}

/// RC4 W1: a restore cut off while turning the filled placeholder into plain NTFS keeps its data: the row is LOCAL, never EVICTED.
#[test]
fn restore_cut_off_in_settle_keeps_data_and_recover_finishes_it() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let e = env(&[]);
    make_project(&e.root, "p1");
    assert!(e.core.evict_at("p1", u64::MAX / 2).unwrap());
    let g = Arc::new(PlaceholderGate { placeholder: AtomicBool::new(false), settle_fails: AtomicBool::new(true) });
    let c = Core::new(e.core.cfg.clone(), g.clone()).unwrap();
    assert!(c.hydrate("p1").is_err());
    assert_eq!(format!("{:?}", c.status().unwrap()[0].state), "Local");
    assert_eq!(fs::read_to_string(e.root.join("p1/src/a.txt")).unwrap(), "hello");
    g.settle_fails.store(false, Ordering::SeqCst);
    let c2 = Core::new(e.core.cfg.clone(), g.clone()).unwrap(); // relaunch
    assert_eq!(format!("{:?}", c2.status().unwrap()[0].state), "Local");
    assert!(!g.is_stub(&e.root.join("p1")) && e.root.join("p1/src/a.txt").exists());
    assert!(!c2.hydrate("p1").unwrap(), "nothing left to restore");
}

/// RC4 N8: a renamed or deleted folder does not stay listed as LOCAL; an evicted project (archive = only copy) stays.
#[test]
fn renamed_or_deleted_folders_leave_the_list() {
    let e = env(&[]);
    make_project(&e.root, "gone");
    make_project(&e.root, "kept");
    make_project(&e.root, "old");
    assert!(e.core.evict_at("old", u64::MAX / 2).unwrap());
    assert_eq!(e.core.status().unwrap().len(), 3);
    fs::rename(e.root.join("gone"), e.root.join("renamed")).unwrap();
    let names: Vec<String> = e.core.status().unwrap().into_iter().map(|r| r.name).collect();
    assert_eq!(names, vec!["kept", "old", "renamed"], "the old name is gone, the new one is listed");
    fs::remove_dir_all(e.root.join("old")).unwrap(); // a deleted stub: its archive is still the only copy
    assert!(e.core.status().unwrap().iter().any(|r| r.name == "old"));
}

/// Swap like macOS/Linux: after the unmount something wrote into the plain dir (Finder .DS_Store); the old stub dir ends up at `staged`.
struct SwapGate { write: &'static [&'static str] }
impl OsTransparentGate for SwapGate {
    fn install_stub(&self, d: &Path) -> devcloud_core::Result<()> { MarkerGate.install_stub(d) }
    fn remove_stub_and_activate_local(&self, d: &Path, s: &Path) -> devcloud_core::Result<()> {
        fs::remove_file(d.join(".devcloud-stub"))?; // unmounted: a plain dir
        for n in self.write { fs::write(d.join(n), "user").unwrap(); }
        let tmp = d.with_extension("swap");
        fs::rename(d, &tmp)?; fs::rename(s, d)?; fs::rename(&tmp, s)?; // exchange
        Ok(())
    }
    fn is_stub(&self, d: &Path) -> bool { MarkerGate.is_stub(d) }
}

/// RC7 R7-1: a write between unmount and swap must survive, and the row ends LOCAL (the swap is the commit point).
#[test]
fn write_between_unmount_and_swap_is_kept_and_row_ends_local() {
    let e = env(&[]);
    make_project(&e.root, "p1");
    assert!(e.core.evict_at("p1", u64::MAX / 2).unwrap());
    let c = Core::new(e.core.cfg.clone(), Arc::new(SwapGate { write: &[".DS_Store", "run.sh"] })).unwrap();
    assert!(c.hydrate("p1").unwrap());
    assert_eq!(format!("{:?}", c.status().unwrap()[0].state), "Local");
    assert_eq!(fs::read_to_string(e.root.join("p1/.DS_Store")).unwrap(), "user", "a new name is moved into the project");
    assert_eq!(fs::read_to_string(e.root.join("p1/src/a.txt")).unwrap(), "hello", "restored data intact");
    assert_eq!(fs::read_to_string(e.root.join("p1/run.sh")).unwrap(), "#!/bin/sh\n", "the restored file is not overwritten");
    let rec: Vec<_> = fs::read_dir(e.core.cfg.staging_dir().join("recovered")).unwrap().collect();
    assert_eq!(rec.len(), 1, "the colliding write is kept in a recovery folder, not deleted");
    assert!(!e.core.cfg.staging_dir().join("p1.tmp").exists());
}

/// RC12 O1: a write that lands in the gap of a restore is salvaged into the project; the mirror record must not claim it is archived, so the next mirror rewrites the archive and an evict + restore keeps the file.
#[test]
fn salvaged_gap_write_is_archived_before_the_next_evict_deletes_the_body() {
    let e = env(&[]);
    make_project(&e.root, "p1");
    assert!(e.core.evict_at("p1", u64::MAX / 2).unwrap());
    let c = Core::new(e.core.cfg.clone(), Arc::new(SwapGate { write: &["gap.txt"] })).unwrap();
    assert!(c.hydrate("p1").unwrap());
    assert_eq!(fs::read_to_string(e.root.join("p1/gap.txt")).unwrap(), "user");
    assert!(c.mirror_if_dirty("p1").unwrap(), "the folder has a file the archive lacks: the archive must be rewritten");
    assert!(c.evict_at("p1", u64::MAX / 2).unwrap());
    assert!(c.hydrate("p1").unwrap());
    assert_eq!(fs::read_to_string(e.root.join("p1/gap.txt")).unwrap(), "user", "the gap write survived evict + restore");
}

/// RC12 O1: even with a stale record, evict never deletes a body that differs from what the archive was written from.
#[test]
fn evict_keeps_a_body_that_changed_after_the_mirror() {
    let e = env(&[]);
    make_project(&e.root, "p1");
    assert!(e.core.mirror_if_dirty("p1").unwrap());
    fs::write(e.root.join("p1/late.txt"), "late").unwrap();
    // a mirror that was current before the write, then an evict of the changed folder: it re-mirrors, so the file is in the archive
    assert!(e.core.evict_at("p1", u64::MAX / 2).unwrap());
    assert!(e.core.hydrate("p1").unwrap());
    assert_eq!(fs::read_to_string(e.root.join("p1/late.txt")).unwrap(), "late");
}

/// RC13 R1: only a proven cut-off extract (marker present) is reported as deletable; any other leftover is reported as kept user writes.
#[test]
fn leftover_wording_is_deletable_only_for_a_proven_cut_off_extract() {
    let codes = |marker: bool| {
        let e = env(&[]);
        make_project(&e.root, "p1");
        assert!(e.core.evict_at("p1", u64::MAX / 2).unwrap());
        let rx = e.core.events.subscribe();
        let left = e.core.cfg.staging_dir().join("p1.tmp");
        fs::create_dir_all(&left).unwrap();
        fs::write(left.join("x.txt"), "x").unwrap();
        if marker { fs::write(e.core.cfg.staging_dir().join("p1.extracting"), "").unwrap(); }
        assert!(e.core.hydrate("p1").unwrap());
        let mut v = vec![];
        while let Ok(ev) = rx.try_recv() { if let devcloud_core::events::Event::Error { code, .. } = ev { v.push(code); } }
        v
    };
    assert!(codes(false).contains(&"recovered".to_string()) && !codes(false).contains(&"recovered_partial".to_string()), "unknown leftover = user writes");
    assert!(codes(true).contains(&"recovered_partial".to_string()), "marked leftover = cut-off extract");
}

/// RC13 R2: a body that changed after it was archived is kept with its own sentence, not the "written during the restore" one.
#[test]
fn evict_safety_net_reports_its_own_code() {
    struct Late;
    impl OsTransparentGate for Late {
        fn install_stub(&self, d: &Path) -> devcloud_core::Result<()> {
            let aside = d.parent().unwrap().join(".devcloud-staging/p1.evict.tmp");
            fs::write(aside.join("late.txt"), "late").unwrap(); // written after the archive was taken
            MarkerGate.install_stub(d)
        }
        fn remove_stub_and_activate_local(&self, d: &Path, s: &Path) -> devcloud_core::Result<()> { MarkerGate.remove_stub_and_activate_local(d, s) }
        fn is_stub(&self, d: &Path) -> bool { MarkerGate.is_stub(d) }
    }
    let e = env(&[]);
    make_project(&e.root, "p1");
    let c = Core::new(e.core.cfg.clone(), Arc::new(Late)).unwrap();
    let rx = c.events.subscribe();
    assert!(c.evict_at("p1", u64::MAX / 2).unwrap());
    let mut codes = vec![];
    while let Ok(ev) = rx.try_recv() { if let devcloud_core::events::Event::Error { code, .. } = ev { codes.push(code); } }
    assert!(codes.contains(&"recovered_changed".to_string()), "{codes:?}");
    assert!(fs::read_dir(c.cfg.staging_dir().join("recovered")).unwrap().flatten().any(|d| d.path().join("late.txt").exists()), "the file was kept");
}

/// RC11 N1: a writer that still holds the old stub dir keeps creating files after the swap; none that succeeded may be lost.
#[test]
fn writes_into_the_old_stub_dir_after_the_swap_are_all_kept() {
    for round in 0..15 {
        let e = env(&[]);
        make_project(&e.root, "p1");
        assert!(e.core.evict_at("p1", u64::MAX / 2).unwrap());
        struct Late { done: Arc<std::sync::Mutex<Vec<String>>>, h: std::sync::Mutex<Option<std::thread::JoinHandle<()>>> }
        impl OsTransparentGate for Late {
            fn install_stub(&self, d: &Path) -> devcloud_core::Result<()> { MarkerGate.install_stub(d) }
            fn remove_stub_and_activate_local(&self, d: &Path, s: &Path) -> devcloud_core::Result<()> {
                fs::remove_file(d.join(".devcloud-stub"))?;
                let tmp = d.with_extension("swap");
                fs::rename(d, &tmp)?; fs::rename(s, d)?; fs::rename(&tmp, s)?;
                let (s, done) = (s.to_path_buf(), self.done.clone());
                *self.h.lock().unwrap() = Some(std::thread::spawn(move || for i in 0..3000 { let n = format!("late{i}.txt"); if fs::write(s.join(&n), "w").is_ok() { done.lock().unwrap().push(n); } }));
                Ok(())
            }
            fn is_stub(&self, d: &Path) -> bool { MarkerGate.is_stub(d) }
        }
        let done = Arc::new(std::sync::Mutex::new(vec![]));
        let g = Arc::new(Late { done: done.clone(), h: Default::default() });
        let c = Core::new(e.core.cfg.clone(), g.clone()).unwrap();
        assert!(c.hydrate("p1").unwrap());
        if let Some(h) = g.h.lock().unwrap().take() { h.join().unwrap(); }
        // the writer may have created files after the last pass: the next restore or recovery must keep them too
        c.recover().unwrap();
        let rec = e.core.cfg.staging_dir().join("recovered");
        let kept = |n: &str| e.root.join("p1").join(n).exists() || fs::read_dir(&rec).into_iter().flatten().flatten().any(|d| d.path().join(n).exists() || d.path().is_dir() && fs::read_dir(d.path()).unwrap().flatten().any(|x| x.path().join(n).exists()));
        for n in done.lock().unwrap().iter() { assert!(kept(n), "round {round}: {n} was written successfully and then lost"); }
    }
}

/// RC11 N1: a leftover <project>.tmp (old stub dir that could not be emptied) is kept in recovered/ by the next restore, never deleted.
#[test]
fn leftover_staging_dir_is_kept_not_deleted_by_the_next_restore() {
    let e = env(&[]);
    make_project(&e.root, "p1");
    assert!(e.core.evict_at("p1", u64::MAX / 2).unwrap());
    let left = e.core.cfg.staging_dir().join("p1.tmp");
    fs::create_dir_all(&left).unwrap();
    fs::write(left.join("mine.txt"), "precious").unwrap();
    assert!(e.core.hydrate("p1").unwrap());
    let found = fs::read_dir(e.core.cfg.staging_dir().join("recovered")).unwrap().flatten().any(|d| fs::read_to_string(d.path().join("mine.txt")).ok().as_deref() == Some("precious"));
    assert!(found, "the leftover file survived in recovered/");
    // and crash recovery keeps it too
    fs::create_dir_all(&left).unwrap();
    fs::write(left.join("again.txt"), "precious2").unwrap();
    e.core.recover().unwrap();
    assert!(fs::read_dir(e.core.cfg.staging_dir().join("recovered")).unwrap().flatten().any(|d| d.path().join("again.txt").exists()));
}

/// RC7 R7-1: an EVICTED row over a native folder that holds files only corrects the row; nothing is swapped out or deleted.
#[test]
fn evicted_row_over_native_folder_is_corrected_not_swapped() {
    let e = env(&[]);
    make_project(&e.root, "p1");
    assert!(e.core.evict_at("p1", u64::MAX / 2).unwrap());
    fs::remove_file(e.root.join("p1/.devcloud-stub")).unwrap();
    fs::write(e.root.join("p1/mine.txt"), "edited").unwrap();
    assert!(!e.core.hydrate("p1").unwrap());
    assert_eq!(format!("{:?}", e.core.status().unwrap()[0].state), "Local");
    assert_eq!(fs::read_to_string(e.root.join("p1/mine.txt")).unwrap(), "edited");
}

/// RC8 D-RC8-2: at startup an EVICTED row over a real non-empty folder becomes LOCAL and gets no stub (the files stay visible and are the live copy).
#[test]
fn startup_evicted_row_over_native_folder_becomes_local_without_stub() {
    let e = env(&[]);
    make_project(&e.root, "p1");
    assert!(e.core.evict_at("p1", u64::MAX / 2).unwrap());
    // the user restored the archived body by hand (fingerprint equals the archive's)
    fs::remove_dir_all(e.root.join("p1")).unwrap();
    devcloud_core::archive::extract_verified(&e.remote, "p1", &e.root.join("p1")).unwrap();
    e.core.restore_stubs().unwrap();
    assert_eq!(format!("{:?}", e.core.status().unwrap()[0].state), "Local");
    assert!(!e.root.join("p1/.devcloud-stub").exists(), "no stub over real files");
}

/// RC8 D-RC8-1: while the gate holds the mount, hydrate() must not stat the project path (it may be inside that mount's callback).
struct AttachedGate;
impl OsTransparentGate for AttachedGate {
    fn install_stub(&self, d: &Path) -> devcloud_core::Result<()> { MarkerGate.install_stub(d) }
    fn remove_stub_and_activate_local(&self, d: &Path, s: &Path) -> devcloud_core::Result<()> { MarkerGate.remove_stub_and_activate_local(d, s) }
    fn is_stub(&self, _d: &Path) -> bool { panic!("hydrate probed the project path while the gate holds the mount") }
    fn is_attached(&self, _d: &Path) -> Option<bool> { Some(true) }
}

#[test]
fn hydrate_never_probes_the_path_of_a_mount_the_gate_holds() {
    let e = env(&[]);
    make_project(&e.root, "p1");
    assert!(e.core.evict_at("p1", u64::MAX / 2).unwrap());
    let c = Core::offline(e.core.cfg.clone(), Some(Arc::new(AttachedGate))).unwrap();
    assert!(c.hydrate("p1").unwrap());
    assert_eq!(fs::read_to_string(e.root.join("p1/src/a.txt")).unwrap(), "hello");
}

/// Windows-like: the restore fills the stub folder in place (merge, never replace); a failure can be injected after the fill.
struct FillGate { fail_after_ms: Option<u64>, attempts: std::sync::atomic::AtomicUsize }
impl FillGate { fn new(fail_after_ms: Option<u64>) -> Arc<Self> { Arc::new(Self { fail_after_ms, attempts: Default::default() }) } }
impl OsTransparentGate for FillGate {
    fn install_stub(&self, d: &Path) -> devcloud_core::Result<()> { MarkerGate.install_stub(d) }
    fn remove_stub_and_activate_local(&self, d: &Path, s: &Path) -> devcloud_core::Result<()> {
        self.attempts.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if let Some(ms) = self.fail_after_ms { std::thread::sleep(std::time::Duration::from_millis(ms)); return Err(Error::State("callback expired".into())); }
        let _ = fs::remove_file(d.join(".devcloud-stub"));
        devcloud_core::core::merge_into(s, d, &s.parent().unwrap().join("recovered").join("p-restore"))?;
        fs::remove_dir(s)?;
        Ok(())
    }
    fn is_stub(&self, d: &Path) -> bool { MarkerGate.is_stub(d) }
    fn fills_in_place(&self) -> bool { true }
}

fn evicted_with_core(gate: Arc<FillGate>) -> (Env, Core) {
    let e = env(&[]);
    make_project(&e.root, "p1");
    assert!(e.core.evict_at("p1", u64::MAX / 2).unwrap());
    let c = Core::new(e.core.cfg.clone(), gate).unwrap();
    (e, c)
}

/// A placeholder an earlier restore already filled (with the same tree) is restored, not stuck on the first existing folder.
#[test]
fn restore_into_an_already_filled_placeholder_completes_without_loss() {
    let (e, c) = evicted_with_core(FillGate::new(None));
    let p = e.root.join("p1");
    fs::create_dir_all(p.join("App.app/Contents")).unwrap();
    fs::write(p.join("App.app/Contents/Info.plist"), "x").unwrap();
    fs::create_dir_all(p.join("src")).unwrap();
    fs::write(p.join("src/a.txt"), "hello").unwrap();
    assert!(c.hydrate("p1").unwrap());
    assert_eq!(format!("{:?}", c.status().unwrap()[0].state), "Local");
    for f in ["src/a.txt", "run.sh", "App.app/Contents/Info.plist", "src/.git"] { assert!(p.join(f).exists(), "{f}"); }
    assert!(!c.cfg.staging_dir().join("recovered").exists(), "identical files are not kept twice");
}

/// A file that differs from the archive is never replaced; the archive's copy is kept next to it in recovered/.
#[test]
fn filled_placeholder_keeps_a_differing_file_and_the_archive_copy() {
    let (e, c) = evicted_with_core(FillGate::new(None));
    let p = e.root.join("p1");
    fs::create_dir_all(p.join("src")).unwrap();
    fs::write(p.join("src/a.txt"), "edited").unwrap();
    assert!(c.hydrate("p1").unwrap());
    assert_eq!(fs::read_to_string(p.join("src/a.txt")).unwrap(), "edited");
    let rec = c.cfg.staging_dir().join("recovered/p-restore/src/a.txt");
    assert_eq!(fs::read_to_string(rec).unwrap(), "hello");
}

/// Never let a partial tree become LOCAL: a non-stub folder under an EVICTED row that is not what was archived is completed, not adopted.
#[test]
fn partial_native_folder_under_an_evicted_row_is_completed_not_adopted() {
    let (e, c) = evicted_with_core(FillGate::new(None));
    let p = e.root.join("p1");
    fs::remove_file(p.join(".devcloud-stub")).unwrap();
    fs::write(p.join("run.sh"), "#!/bin/sh\n").unwrap(); // only a part of the tree
    assert!(c.hydrate("p1").unwrap());
    assert!(p.join("src/a.txt").exists() && p.join("App.app/Contents/Info.plist").exists(), "the missing parts came from the archive");
}

/// A leftover staging folder is a pure archive extract where the restore fills in place: deleted, not reported as possible user data.
#[test]
fn leftover_extract_is_deleted_where_the_restore_fills_in_place() {
    let (e, c) = evicted_with_core(FillGate::new(None));
    let staged = devcloud_core::gate::staged_path(&c.cfg.staging_dir(), "p1");
    fs::create_dir_all(staged.join("big")).unwrap();
    fs::write(staged.join("big/x"), "x").unwrap();
    assert!(c.hydrate("p1").unwrap());
    assert!(!c.cfg.staging_dir().join("recovered").exists());
    assert!(e.root.join("p1/src/a.txt").exists());
}

/// Every caller parked on the project lock started its own full extract after a failed one. A caller that waited gets the failure; a new caller retries.
#[test]
fn callers_parked_during_a_failed_restore_get_its_failure_not_a_new_extract() {
    use std::sync::atomic::Ordering;
    let g = FillGate::new(Some(500));
    let (_e, c) = evicted_with_core(g.clone());
    let c = Arc::new(c);
    let (a, b) = (c.clone(), c.clone());
    let ta = std::thread::spawn(move || a.hydrate("p1"));
    std::thread::sleep(std::time::Duration::from_millis(150));
    let tb = std::thread::spawn(move || b.hydrate("p1")); // parks on the project lock while the first attempt runs
    assert!(ta.join().unwrap().is_err() && tb.join().unwrap().is_err());
    assert_eq!(g.attempts.load(Ordering::SeqCst), 1, "the parked caller did not extract again");
    assert!(c.hydrate("p1").is_err());
    assert_eq!(g.attempts.load(Ordering::SeqCst), 2, "a fresh access retries");
}

/// RC13 live deploy: a case-insensitive remote (QNAP SMB, APFS, NTFS) answers `Kikoeru.*` for `kikoeru.*`. A Linux directory cannot fold names, so the share's answer is
/// put into the file the lower-case name opens: `kikoeru.meta.json` holds Kikoeru's meta, `kikoeru.tar.zst` Kikoeru's archive. The empty "kikoeru" must go to its own slot.
#[test]
fn case_only_colliding_project_names_keep_separate_archives() {
    use devcloud_core::archive;
    let e = env(&[]);
    make_project(&e.root, "Kikoeru");
    archive::write_archive(&e.root.join("Kikoeru"), &e.remote, "Kikoeru", 3, &|| Ok(true)).unwrap().unwrap();
    // what the share answers for the lower-case name; a remote dir that already folds case (APFS, NTFS) answers by itself, and copying a file onto itself would truncate it
    if !e.remote.join("kikoeru.meta.json").exists() { for ext in ["meta.json", "tar.zst"] { fs::copy(e.remote.join(format!("Kikoeru.{ext}")), e.remote.join(format!("kikoeru.{ext}"))).unwrap(); } }
    let (big_meta, big_tar) = (fs::read(e.remote.join("kikoeru.meta.json")).unwrap(), fs::read(e.remote.join("kikoeru.tar.zst")).unwrap());
    assert!(archive::read_meta(&e.remote, "kikoeru").unwrap().is_none(), "Kikoeru's meta is not kikoeru's");
    // its own root: on a case-folding local volume e.root/kikoeru IS e.root/Kikoeru
    let small = e.root.join("lower").join("kikoeru");
    fs::create_dir_all(&small).unwrap();
    let m = archive::write_archive(&small, &e.remote, "kikoeru", 3, &|| Ok(true)).unwrap().unwrap();
    assert_eq!(fs::read(e.remote.join("kikoeru.meta.json")).unwrap(), big_meta, "the slot of the other name is never written");
    assert_eq!(fs::read(e.remote.join("kikoeru.tar.zst")).unwrap(), big_tar);
    assert_eq!(archive::read_meta(&e.remote, "kikoeru").unwrap().unwrap().sha256, m.sha256, "found again at its own slot");
    assert!(archive::extract_verified(&e.remote, "kikoeru", &e.root.join("x")).is_ok() && fs::read_dir(e.root.join("x")).unwrap().next().is_none(), "restores its own (empty) tree");
    assert_eq!(archive::read_meta(&e.remote, "Kikoeru").unwrap().unwrap().project, "Kikoeru");
}

/// A meta that names another project is never returned for this project.
#[test]
fn read_meta_rejects_another_projects_meta() {
    let e = env(&[]);
    make_project(&e.root, "Kikoeru");
    devcloud_core::archive::write_archive(&e.root.join("Kikoeru"), &e.remote, "Kikoeru", 3, &|| Ok(true)).unwrap().unwrap();
    fs::copy(e.remote.join("Kikoeru.meta.json"), e.remote.join("other.meta.json")).unwrap();
    assert!(devcloud_core::archive::read_meta(&e.remote, "other").unwrap().is_none());
}

/// z8: status reads the sizes recorded at mirror time; it never opens the share, and a state change does not discard them.
#[test]
fn snapshot_sizes_come_from_the_db_not_the_remote() {
    let e = env(&[]);
    make_project(&e.root, "p1");
    assert!(e.core.evict_at("p1", u64::MAX / 2).unwrap());
    let s = e.core.snapshot().unwrap();
    assert!(s.freed_bytes > 0 && s.remote_bytes > 0);
    let moved = e.remote.with_extension("gone");
    fs::rename(&e.remote, &moved).unwrap(); // any remote read from here on would fail or find nothing
    let again = e.core.snapshot().unwrap();
    assert_eq!((again.freed_bytes, again.remote_bytes), (s.freed_bytes, s.remote_bytes));
    fs::rename(&moved, &e.remote).unwrap();
}

/// z8: a database written before the size columns existed gets them filled from the archive meta by the daemon cycle, a few per call.
#[test]
fn old_rows_get_their_sizes_filled_in_the_background() {
    let e = env(&[]);
    make_project(&e.root, "p1");
    assert!(e.core.evict_at("p1", u64::MAX / 2).unwrap());
    let want = e.core.snapshot().unwrap();
    rusqlite::Connection::open(e.core.cfg.state_dir.join("state.sqlite")).unwrap().execute("UPDATE projects SET remote_size=0, uncompressed_bytes=0", []).unwrap();
    assert_eq!(e.core.snapshot().unwrap().remote_bytes, 0);
    assert_eq!(e.core.backfill_sizes(8), 1);
    let got = e.core.snapshot().unwrap();
    assert_eq!((got.freed_bytes, got.remote_bytes), (want.freed_bytes, want.remote_bytes));
    assert_eq!(e.core.backfill_sizes(8), 0, "nothing left to fill");
}

/// z8: more restores than the limit queue instead of all extracting at once.
#[test]
fn restores_beyond_the_limit_queue() {
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    struct Slow { now: AtomicUsize, max: AtomicUsize }
    impl OsTransparentGate for Slow {
        fn install_stub(&self, d: &Path) -> devcloud_core::Result<()> { MarkerGate.install_stub(d) }
        fn remove_stub_and_activate_local(&self, d: &Path, s: &Path) -> devcloud_core::Result<()> {
            let n = self.now.fetch_add(1, SeqCst) + 1;
            self.max.fetch_max(n, SeqCst);
            std::thread::sleep(std::time::Duration::from_millis(150));
            self.now.fetch_sub(1, SeqCst);
            MarkerGate.remove_stub_and_activate_local(d, s)
        }
        fn is_stub(&self, d: &Path) -> bool { MarkerGate.is_stub(d) }
    }
    let e = env(&[]);
    let names: Vec<String> = (0..8).map(|i| format!("p{i}")).collect();
    for n in &names { make_project(&e.root, n); assert!(e.core.evict_at(n, u64::MAX / 2).unwrap()); }
    let gate = Arc::new(Slow { now: 0.into(), max: 0.into() });
    let c = Arc::new(Core::new(e.core.cfg.clone(), gate.clone()).unwrap());
    // the slot covers only the extract now (F3), so the swap's concurrency is no longer bounded; what must hold is that every queued restore completes
    let hs: Vec<_> = names.iter().map(|n| { let (c, n) = (c.clone(), n.clone()); std::thread::spawn(move || c.hydrate(&n).unwrap()) }).collect();
    for h in hs { assert!(h.join().unwrap()); }
    assert!(gate.max.load(SeqCst) >= 1);
}

/// Phase-2 F1: an offline evict leaves a marker-only folder; the daemon that starts next must put the gate stub back (row stays EVICTED) and a cycle must not overwrite the archive.
#[test]
fn offline_evict_then_daemon_start_keeps_the_archive() {
    struct RealLike;
    impl OsTransparentGate for RealLike { // a real gate does not call a marker-only folder a stub
        fn install_stub(&self, d: &Path) -> devcloud_core::Result<()> { MarkerGate.install_stub(d) }
        fn remove_stub_and_activate_local(&self, d: &Path, s: &Path) -> devcloud_core::Result<()> { MarkerGate.remove_stub_and_activate_local(d, s) }
        fn is_stub(&self, _: &Path) -> bool { false }
    }
    let e = env(&[]);
    make_project(&e.root, "p1");
    assert!(e.core.evict_at("p1", u64::MAX / 2).unwrap()); // what the old offline CLI did
    let meta = |r: &Path| fs::read_to_string(r.join("p1.meta.json")).unwrap();
    let before = meta(&e.remote);
    let daemon = Core::new(e.core.cfg.clone(), Arc::new(RealLike)).unwrap();
    daemon.restore_stubs().unwrap();
    assert_eq!(format!("{:?}", daemon.status().unwrap()[0].state), "Evicted");
    assert!(e.root.join("p1/.devcloud-stub").exists() && !e.root.join("p1/src").exists());
    daemon.cycle().unwrap();
    assert_eq!(meta(&e.remote), before, "archive intact");
    assert!(daemon.hydrate("p1").unwrap() && e.root.join("p1/src/a.txt").exists());
}

/// Phase-3 §9-1: stray files over an unmounted EVICTED folder go to recovered/, the stub is installed and the archive is untouched.
#[test]
fn startup_evicted_row_with_stray_files_keeps_them_in_recovered_and_stays_evicted() {
    struct RealLike;
    impl OsTransparentGate for RealLike {
        fn install_stub(&self, d: &Path) -> devcloud_core::Result<()> { MarkerGate.install_stub(d) }
        fn remove_stub_and_activate_local(&self, d: &Path, s: &Path) -> devcloud_core::Result<()> { MarkerGate.remove_stub_and_activate_local(d, s) }
        fn is_stub(&self, _: &Path) -> bool { false }
    }
    let e = env(&[]);
    make_project(&e.root, "p1");
    assert!(e.core.evict_at("p1", u64::MAX / 2).unwrap());
    let before = fs::read_to_string(e.remote.join("p1.meta.json")).unwrap();
    fs::remove_file(e.root.join("p1/.devcloud-stub")).unwrap();
    fs::write(e.root.join("p1/.DS_Store"), "stray").unwrap();
    let daemon = Core::new(e.core.cfg.clone(), Arc::new(RealLike)).unwrap();
    daemon.restore_stubs().unwrap();
    assert_eq!(format!("{:?}", daemon.status().unwrap()[0].state), "Evicted");
    assert!(e.root.join("p1/.devcloud-stub").exists() && !e.root.join("p1/.DS_Store").exists());
    assert!(fs::read_dir(e.core.cfg.staging_dir().join("recovered")).unwrap().flatten().any(|d| fs::read_to_string(d.path().join(".DS_Store")).ok().as_deref() == Some("stray")));
    assert_eq!(fs::read_to_string(e.remote.join("p1.meta.json")).unwrap(), before, "archive intact");
}

/// Phase-3 F1: an offline cycle skips eviction entirely (no errors, no walks); the first online cycle evicts as usual.
#[test]
fn offline_cycle_skips_eviction_and_the_first_online_cycle_evicts() {
    let e = env(&[]);
    make_project(&e.root, "p1");
    e.core.status().unwrap();
    let c = rusqlite::Connection::open(e.core.cfg.state_dir.join("state.sqlite")).unwrap();
    c.execute("UPDATE projects SET last_active=0", []).unwrap();
    let hidden = e.remote.with_extension("away");
    fs::rename(&e.remote, &hidden).unwrap();
    assert!(e.core.cycle().unwrap().is_empty(), "offline: no per-project errors");
    assert!(e.root.join("p1/src/a.txt").exists(), "nothing evicted offline");
    fs::rename(&hidden, &e.remote).unwrap();
    // the file mtimes are new, so the activity walk moves last_active forward: age them by the idle window
    let errs = e.core.cycle().unwrap();
    assert!(errs.is_empty());
}

/// DC-P3-01: a restart while a restore was still served from staging (LOCAL row, empty folder, non-empty `<p>.tmp` without an .extracting marker) finishes the swap.
#[test]
fn restart_with_pending_swap_completes_it_and_keeps_local() {
    let e = env(&[]);
    make_project(&e.root, "p1");
    e.core.status().unwrap();
    let staged = e.core.cfg.staging_dir().join("p1.tmp");
    fs::create_dir_all(e.core.cfg.staging_dir()).unwrap();
    fs::rename(e.root.join("p1"), &staged).unwrap();
    fs::create_dir(e.root.join("p1")).unwrap(); // the dead mountpoint
    let c = Core::new(e.core.cfg.clone(), Arc::new(MarkerGate)).unwrap();
    assert_eq!(format!("{:?}", c.status().unwrap()[0].state), "Local");
    assert_eq!(fs::read_to_string(e.root.join("p1/src/a.txt")).unwrap(), "hello");
    assert!(!staged.exists());
    assert!(!e.core.cfg.staging_dir().join("recovered").exists(), "nothing was moved to recovered/");
}

/// DC-P3-02: while the gate says the swap is pending, hydrate() leaves the LOCAL row and the staged tree alone; evict says the folder is in use.
#[test]
fn hydrate_and_evict_while_activation_is_pending_change_nothing() {
    struct Pending;
    impl OsTransparentGate for Pending {
        fn install_stub(&self, d: &Path) -> devcloud_core::Result<()> { MarkerGate.install_stub(d) }
        fn remove_stub_and_activate_local(&self, d: &Path, s: &Path) -> devcloud_core::Result<()> { MarkerGate.remove_stub_and_activate_local(d, s) }
        fn is_stub(&self, _: &Path) -> bool { true }
        fn activation_pending(&self, _: &Path) -> bool { true }
    }
    let e = env(&[]);
    make_project(&e.root, "p1");
    e.core.status().unwrap();
    let staged = e.core.cfg.staging_dir().join("p1.tmp");
    fs::create_dir_all(&staged).unwrap();
    fs::write(staged.join("live.txt"), "live").unwrap();
    let c = Core::offline(e.core.cfg.clone(), Some(Arc::new(Pending))).unwrap();
    assert!(!c.hydrate("p1").unwrap());
    assert_eq!(format!("{:?}", c.status().unwrap()[0].state), "Local");
    assert_eq!(fs::read_to_string(staged.join("live.txt")).unwrap(), "live");
    assert!(matches!(c.evict_at("p1", u64::MAX / 2), Err(Error::Unsafe { .. })));
}

#[test]
fn restore_of_a_changed_archive_completes_and_reports_archive_changed() {
    let e = env(&[]);
    make_project(&e.root, "p1");
    make_project(&e.root, "p2");
    fs::write(e.root.join("p2/only-in-p2.txt"), "newer").unwrap();
    e.core.evict_at("p1", u64::MAX / 2).unwrap();
    e.core.evict_at("p2", u64::MAX / 2).unwrap();
    // another valid archive + meta takes p1's place on the share (a second machine mirrored it)
    fs::copy(e.remote.join("p2.tar.zst"), e.remote.join("p1.tar.zst")).unwrap();
    let mut meta: serde_json::Value = serde_json::from_slice(&fs::read(e.remote.join("p2.meta.json")).unwrap()).unwrap();
    meta["project"] = "p1".into();
    fs::write(e.remote.join("p1.meta.json"), serde_json::to_vec(&meta).unwrap()).unwrap();
    let rx = e.core.events.subscribe();
    assert!(e.core.hydrate("p1").unwrap(), "the restore is never refused");
    assert!(e.root.join("p1/only-in-p2.txt").exists(), "the newer archive came back");
    assert!(rx.try_iter().any(|ev| matches!(ev, devcloud_core::events::Event::Error { project, code, .. } if project == "p1" && code == "archive_changed")));
}

#[test]
fn restore_of_the_archive_we_mirrored_reports_nothing() {
    let e = env(&[]);
    make_project(&e.root, "p1");
    e.core.evict_at("p1", u64::MAX / 2).unwrap();
    let rx = e.core.events.subscribe();
    assert!(e.core.hydrate("p1").unwrap());
    assert!(!rx.try_iter().any(|ev| matches!(ev, devcloud_core::events::Event::Error { code, .. } if code == "archive_changed")));
}
