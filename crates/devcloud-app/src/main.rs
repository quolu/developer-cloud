//! Developer Cloud desktop app: tray / menu bar resident, window on demand.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
mod app;
mod fonts;
mod i18n;
mod localtime;
mod p6;
mod share;
mod theme;
mod tray;
mod ui;
mod window;

use devcloud_core::config::{default_config_path, default_state_dir, discover_config, Config};
use devcloud_core::control::{Client, Request};
use devcloud_core::lock::AppLock;
use std::time::{Duration, Instant};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let [flag, size, out] = &args[..] { if flag == "--write-icon" { // used by packaging scripts
        if let Err(e) = size.parse().map_err(|e: std::num::ParseIntError| e.to_string()).and_then(|n| tray::write_icon_png(n, std::path::Path::new(out))) { eprintln!("error: {e}"); std::process::exit(1) }
        return;
    } }
    let relaunch = args.iter().any(|a| a == "--relaunch");
    let config_path = discover_config().or_else(default_config_path).unwrap_or_else(|| "devcloud-config.toml".into());
    // A config we cannot read is kept aside (one copy) and the setup wizard opens, so the user can fix it instead of seeing a dead tray icon.
    let cfg = match config_path.is_file().then(|| Config::load(&config_path)) {
        Some(Ok(c)) => Some(c),
        Some(Err(e)) => { eprintln!("config unreadable ({e}); moved to config.toml.broken"); let _ = std::fs::rename(&config_path, config_path.with_extension("toml.broken")); None }
        None => None,
    };
    let Some(state_dir) = cfg.as_ref().map(|c| c.state_dir.clone()).or_else(default_state_dir) else { eprintln!("no per-user data folder"); std::process::exit(1) };
    // A relaunch starts while the old process is still exiting: wait for its lock.
    let t = Instant::now();
    let lock = loop {
        match AppLock::acquire(&state_dir) {
            Ok(Some(l)) => break l,
            Ok(None) if relaunch && t.elapsed() < Duration::from_secs(15) => std::thread::sleep(Duration::from_millis(200)),
            Ok(None) => { if let Ok(mut c) = Client::connect(&state_dir) { let _ = c.call(&Request::ShowDashboard); } return; } // already running: raise its window and leave
            Err(e) => { eprintln!("lock: {e}"); std::process::exit(1) }
        }
    };
    i18n::set_language(cfg.as_ref().map_or("", |c| c.language.as_str()));
    let backend = app::AppBackend::new(config_path, lock, cfg.clone());
    if let Some(c) = cfg { backend.start(c); }
    if let Err(e) = window::run(backend, args.iter().any(|a| a == "--show")) { eprintln!("error: {e}"); std::process::exit(1) }
}
