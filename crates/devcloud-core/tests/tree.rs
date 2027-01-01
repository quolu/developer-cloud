#![cfg(unix)]
use devcloud_core::{events::Event, gate::{MarkerGate, OsTransparentGate}, safety, tree::Kind, Config, Core};
use std::{fs, os::unix::fs::symlink, path::Path, sync::Arc};

fn setup() -> (tempfile::TempDir, Config) {
    let t = tempfile::tempdir().unwrap();
    let cfg = Config { developer_root: t.path().join("Developer"), remote_root: t.path().join("share"), state_dir: t.path().join("state"), idle_secs: 100, zstd_level: 3, mount: None, scanner_images: vec![], pins: vec![], language: String::new() };
    for d in [&cfg.developer_root, &cfg.remote_root] { fs::create_dir_all(d).unwrap(); }
    (t, cfg)
}
fn core(cfg: &Config) -> Arc<Core> { Arc::new(Core::new(cfg.clone(), Arc::new(MarkerGate)).unwrap()) }
fn manifests(cfg: &Config) -> usize { fs::read_dir(cfg.state_dir.join("trees")).map_or(0, |r| r.count()) }

#[test]
fn manifest_is_written_cached_backfilled_and_fails_closed_offline() {
    let (t, cfg) = setup();
    let p = cfg.developer_root.join("p");
    let long = format!("src/{}", "n".repeat(160));
    fs::create_dir_all(p.join("src")).unwrap(); fs::create_dir(p.join("empty")).unwrap();
    fs::write(p.join("src/a.txt"), "hello").unwrap(); fs::write(p.join(&long), "L").unwrap();
    symlink(&long, p.join("link")).unwrap(); // over the 100 byte ustar limit
    assert!(std::process::Command::new("mkfifo").arg(p.join("fifo")).status().unwrap().success());
    let c = core(&cfg);
    assert!(c.evict_at("p", u64::MAX / 2).unwrap());
    assert_eq!(manifests(&cfg), 1);
    let check = |c: &Core| {
        let tr = c.tree("p").unwrap();
        assert_eq!(tr.children(""), ["empty", "link", "src"], "the FIFO is skipped, the empty folder kept");
        assert_eq!(tr.get("src/a.txt").unwrap().size, 5);
        assert_eq!(tr.get("link").unwrap().kind, Kind::Symlink);
        assert_eq!(tr.get("link").unwrap().target.as_deref(), Some(long.as_str()));
        assert_eq!(tr.resolve("link").unwrap().size, 1);
        tr
    };
    let a = check(&c);
    assert!(Arc::ptr_eq(&a, &c.tree("p").unwrap()), "kept in RAM");
    // no manifest (an archive from before 2.1.1): rebuilt from the archive
    fs::remove_dir_all(cfg.state_dir.join("trees")).unwrap();
    check(&core(&cfg));
    assert_eq!(manifests(&cfg), 1);
    // manifest present: the share is not needed; absent and share away: an error, and nothing is restored
    fs::rename(&cfg.remote_root, t.path().join("away")).unwrap();
    check(&core(&cfg));
    fs::remove_dir_all(cfg.state_dir.join("trees")).unwrap();
    assert!(core(&cfg).tree("p").is_err());
    assert!(MarkerGate.is_stub(&p), "still evicted");
    fs::rename(t.path().join("away"), &cfg.remote_root).unwrap();
    let c = core(&cfg);
    let events = c.events.subscribe();
    assert!(c.hydrate_with_trigger("p", Some("GET .git/HEAD")).unwrap());
    let whys: Vec<_> = events.try_iter().filter_map(|e| match e { Event::ProjectStateChanged { state, trigger, .. } => Some((state, trigger)), _ => None }).collect();
    assert_eq!(whys, [("HYDRATING".to_string(), Some("GET .git/HEAD".to_string())), ("LOCAL".to_string(), None)]);
    assert_eq!(fs::read_link(p.join("link")).unwrap(), Path::new(&long));
    assert!(p.join("empty").is_dir() && !p.join("fifo").exists());
    assert!(!c.mirror_if_dirty("p").unwrap(), "the restored tree has the archived fingerprint");
}

#[test]
fn bundle_info_bytes_are_kept_and_an_old_manifest_loads_and_is_filled_without_a_restore() {
    let (_t, cfg) = setup();
    let app = cfg.developer_root.join("p/X.app/Contents");
    fs::create_dir_all(app.join("MacOS")).unwrap();
    fs::write(app.join("Info.plist"), "plist").unwrap(); fs::write(app.join("MacOS/X"), "bin").unwrap();
    let c = core(&cfg);
    assert!(c.evict_at("p", u64::MAX / 2).unwrap());
    let rel = "X.app/Contents/Info.plist";
    assert_eq!(c.tree("p").unwrap().info(rel), Some(b"plist".as_slice()), "kept at mirror time");
    assert_eq!(c.tree("p").unwrap().info("X.app/Contents/MacOS/X"), None);
    // backfilled from the archive: the same bytes
    fs::remove_dir_all(cfg.state_dir.join("trees")).unwrap();
    assert_eq!(core(&cfg).tree("p").unwrap().info(rel), Some(b"plist".as_slice()));
    // a manifest written before the bytes were kept
    let path = fs::read_dir(cfg.state_dir.join("trees")).unwrap().next().unwrap().unwrap().path();
    let text = fs::read_to_string(&path).unwrap();
    let old = format!("{}}}", &text[..text.find(",\"info\":").unwrap()]);
    fs::write(&path, old).unwrap();
    let c = core(&cfg);
    let tr = c.tree("p").unwrap();
    assert_eq!((tr.get(rel).unwrap().size, tr.info(rel)), (5, None));
    c.queue_info_fill("p");
    let start = std::time::Instant::now();
    while c.tree("p").unwrap().info(rel).is_none() { assert!(start.elapsed().as_secs() < 10, "not filled"); std::thread::sleep(std::time::Duration::from_millis(20)); }
    assert!(MarkerGate.is_stub(&cfg.developer_root.join("p")), "still evicted");
}

#[test]
fn an_evicted_linked_worktree_neither_blocks_its_repo_nor_is_looked_into() {
    let (_t, cfg) = setup();
    let (repo, wt) = (cfg.developer_root.join("repo"), cfg.developer_root.join("repo--wt"));
    fs::create_dir_all(repo.join(".git/worktrees/wt")).unwrap(); fs::create_dir(&wt).unwrap();
    fs::write(repo.join(".git/worktrees/wt/gitdir"), format!("{}\n", wt.join(".git").display())).unwrap();
    // the folder itself counts, with or without a .git file inside
    assert_eq!(safety::external_worktree(&repo, &|_| false), Some(wt.clone()));
    assert_eq!(safety::external_worktree(&repo, &|p| p == wt), None);
    fs::write(repo.join(".git/worktrees/wt/gitdir"), "../../../../repo--wt/.git\n").unwrap();
    assert_eq!(safety::external_worktree(&repo, &|_| false), Some(wt.clone()));
    fs::remove_dir(&wt).unwrap();
    assert_eq!(safety::external_worktree(&repo, &|_| false), None);
}
