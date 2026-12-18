//! Starts the daemon half of Developer Cloud for one OS: shared by `devcloud serve` and the desktop app.
use devcloud_core::control::Engine;
#[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
use devcloud_core::gate::MarkerGate;
use devcloud_core::events::Event;
use devcloud_core::{Config, Core, Result};
use std::{path::PathBuf, sync::Arc, time::Duration};

/// The OS gate must live in the same process as the Core that hydrates for it. Returns the Engine with its control socket listening.
pub fn start_engine(cfg: Config, config_path: PathBuf) -> Result<Arc<Engine>> {
    #[cfg(target_os = "linux")]
    let (core, bind): (Arc<Core>, Box<dyn Fn(Arc<Core>)>) = {
        // Desktop indexers re-hydrate evicted stubs at once; GNOME 48+ renamed tracker-miner-fs-3 to localsearch-3. config scanner_images adds to these.
        let mut scanners: Vec<String> = ["localsearch-3", "localsearch", "localsearch-extractor-3", "tracker-miner-fs-3", "tracker-extract-3", "baloo_file", "baloo_file_extractor", "gvfs-udisks2-volume-monitor", "gvfsd-trash", "gvfsd-metadata"].map(String::from).into();
        scanners.extend(cfg.scanner_images.iter().cloned());
        let g = gate_linux::LinuxGate::new(&cfg.developer_root, scanners);
        (Arc::new(Core::new(cfg, g.clone())?), Box::new(move |c: Arc<Core>| g.bind(Arc::new(move |p| c.hydrate(p)))))
    };
    #[cfg(windows)]
    let (core, bind): (Arc<Core>, Box<dyn Fn(Arc<Core>)>) = {
        let g = gate_windows::WindowsGate::start(&cfg.developer_root, &cfg.scanner_images)?;
        (Arc::new(Core::new(cfg, g.clone())?), Box::new(move |c: Arc<Core>| g.bind(Arc::new(move |p| c.hydrate(p)))))
    };
    #[cfg(target_os = "macos")]
    let (core, bind): (Arc<Core>, Box<dyn Fn(Arc<Core>)>) = {
        let g = gate_macos::MacGate::start(&cfg.developer_root)?;
        (Arc::new(Core::new(cfg, g.clone())?), Box::new(move |c: Arc<Core>| g.bind(Arc::new(move |p| c.hydrate(p)))))
    };
    #[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
    let (core, bind): (Arc<Core>, Box<dyn Fn(Arc<Core>)>) = (Arc::new(Core::new(cfg, Arc::new(MarkerGate))?), Box::new(|_| {}));
    bind(core.clone());
    core.restore_stubs()?;
    let engine = Engine::new(core, config_path);
    engine.serve_ipc()?;
    Ok(engine)
}

/// The lifecycle loop: remount the share if needed, run one cycle, wait 60s. Returns after a Shutdown request.
pub fn run_cycles(engine: &Engine) -> Result<()> {
    let core = &engine.core;
    loop {
        let hot = core.hot();
        if let Some(m) = &hot.mount { if !hot.remote_root.is_dir() { if let Err(e) = devcloud_core::mount::ensure(m) { eprintln!("mount: {e}"); } } }
        for (n, e) in core.cycle()? { eprintln!("{n}: {e}"); core.events.emit(Event::Error { project: n, message: e.to_string(), code: e.code().into() }); }
        if engine.wait_shutdown(Duration::from_secs(60)) { return Ok(()); }
    }
}
