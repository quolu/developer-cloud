//! Starts the daemon half of Developer Cloud for one OS: shared by `devcloud serve` and the desktop app.
use devcloud_core::control::Engine;
#[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
use devcloud_core::gate::MarkerGate;
use devcloud_core::events::Event;
use devcloud_core::{Config, Core, Result};
use std::{path::PathBuf, sync::Arc, time::Duration};

/// The OS gate must live in the same process as the Core that hydrates for it. Returns the Engine with its control socket listening.
pub fn start_engine(cfg: Config, config_path: PathBuf, has_window: bool) -> Result<Arc<Engine>> {
    #[cfg(target_os = "linux")]
    let (core, bind): (Arc<Core>, Box<dyn Fn(Arc<Core>)>) = {
        // Desktop indexers re-hydrate evicted stubs at once; GNOME 48+ renamed tracker-miner-fs-3 to localsearch-3. config scanner_images adds to these.
        let mut scanners: Vec<String> = ["localsearch-3", "localsearch", "localsearch-extractor-3", "tracker-miner-fs-3", "tracker-extract-3", "baloo_file", "baloo_file_extractor", "gvfs-udisks2-volume-monitor", "gvfsd-trash", "gvfsd-metadata"].map(String::from).into();
        scanners.extend(cfg.scanner_images.iter().cloned());
        let g = gate_linux::LinuxGate::new(&cfg.developer_root, scanners);
        (Arc::new(Core::new(cfg, g.clone())?), Box::new(move |c: Arc<Core>| { let t = c.clone(); g.bind(Arc::new(move |p, why| c.hydrate_with_trigger(p, Some(why))), Arc::new(move |p| t.tree(p))) }))
    };
    #[cfg(windows)]
    let (core, bind): (Arc<Core>, Box<dyn Fn(Arc<Core>)>) = {
        let g = gate_windows::WindowsGate::start(&cfg.developer_root, &cfg.scanner_images)?;
        (Arc::new(Core::new(cfg, g.clone())?), Box::new(move |c: Arc<Core>| { let t = c.clone(); g.bind(Arc::new(move |p, why| c.hydrate_with_trigger(p, Some(why))), Arc::new(move |p| t.tree(p))) }))
    };
    #[cfg(target_os = "macos")]
    let (core, bind): (Arc<Core>, Box<dyn Fn(Arc<Core>)>) = {
        let g = gate_macos::MacGate::start(&cfg.developer_root)?;
        (Arc::new(Core::new(cfg, g.clone())?), Box::new(move |c: Arc<Core>| { let (t, i) = (c.clone(), c.clone()); g.bind(Arc::new(move |p, why| c.hydrate_with_trigger(p, Some(why))), Arc::new(move |p| t.tree(p)), Arc::new(move |p| i.queue_info_fill(p))) }))
    };
    #[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
    let (core, bind): (Arc<Core>, Box<dyn Fn(Arc<Core>)>) = (Arc::new(Core::new(cfg, Arc::new(MarkerGate))?), Box::new(|_| {}));
    bind(core.clone());
    core.restore_stubs()?;
    let engine = Engine::new(core, config_path);
    engine.set_has_window(has_window); // before the socket answers: a second launch asks whether this daemon has a window
    engine.serve_ipc()?;
    Ok(engine)
}

/// The lifecycle loop: remount the share if needed, run one cycle, wait 60s. Returns after a Shutdown request.
pub fn run_cycles(engine: &Engine) -> Result<()> {
    loop {
        tick(engine);
        if engine.wait_shutdown(Duration::from_secs(60)) { return Ok(()); }
    }
}

fn tick(engine: &Engine) {
    let core = &engine.core;
    {
        let hot = core.hot();
        if let Some(m) = &hot.mount { if let Err(e) = devcloud_core::mount::ensure_remote(m, &hot.remote_root) { eprintln!("mount: {e}"); } }
        // a failed cycle (e.g. developer_root briefly unreadable) is logged and retried on the next tick, never the end of the loop
        match core.cycle() {
            Ok(errs) => for (n, e) in errs { eprintln!("{n}: {e}"); core.events.emit(Event::Error { project: n, message: e.to_string(), code: e.code().into() }); },
            Err(e) => { eprintln!("cycle: {e}"); core.events.emit(Event::Error { project: String::new(), message: e.to_string(), code: e.code().into() }); }
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    /// F3: a cycle that fails as a whole (developer_root gone) becomes an Error event and the next tick works again.
    #[test]
    fn failed_cycle_is_an_error_event_and_the_next_tick_recovers() {
        let t = tempfile::tempdir().unwrap();
        let (root, remote, sd) = (t.path().join("Dev"), t.path().join("arch"), t.path().join("st"));
        for d in [&root, &remote] { std::fs::create_dir_all(d).unwrap(); }
        let cfg = Config { developer_root: root.clone(), remote_root: remote, state_dir: sd, idle_secs: 3600, zstd_level: 3, mount: None, scanner_images: vec![], pins: vec![], language: String::new() };
        let e = start_engine(cfg, t.path().join("config.toml"), false).unwrap();
        let rx = e.core.events.subscribe();
        std::fs::remove_dir(&root).unwrap();
        tick(&e);
        assert!(matches!(rx.try_recv(), Ok(Event::Error { .. })), "the failure is an Error event");
        std::fs::create_dir(&root).unwrap();
        tick(&e);
        assert!(rx.try_recv().is_err(), "the next tick runs clean");
    }
}
