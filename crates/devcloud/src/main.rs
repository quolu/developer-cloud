use devcloud_core::config::discover_config;
use devcloud_core::control::{Client, Request};
use devcloud_core::core::Snapshot;
use devcloud_core::lock::AppLock;
use devcloud_core::{gate::MarkerGate, Config, Core, Result};
use std::{path::{Path, PathBuf}, process::exit, sync::Arc};

const USAGE: &str = "usage: devcloud [config.toml] <status|mirror|evict|hydrate|pin|unpin|pause|resume|stop> [project]\n       devcloud [config.toml] serve [--evict-now <project>...]   (daemon: OS gate + lifecycle cycle every 60s + local control socket)\n       devcloud [config.toml] unregister                         (Windows: remove the sync root)\nconfig.toml defaults to the per-user config folder (v1 ~/.config/devcloud/config.toml is still found).\nWith a running daemon, commands go to it; without one, status/pin/unpin/mirror/pause/resume work offline (evict and hydrate need the app or `devcloud serve`).";

fn serve(cfg: Config, config_path: PathBuf, evict_now: Vec<String>) -> Result<()> {
    let engine = devcloud_runtime::start_engine(cfg, config_path, false)?;
    for p in evict_now { println!("evicted {p}: {:?}", engine.core.evict_at(&p, u64::MAX / 2)); }
    println!("ready");
    devcloud_runtime::run_cycles(&engine)?;
    println!("stopping");
    Ok(())
}

const COMMANDS: [&str; 10] = ["status", "mirror", "evict", "hydrate", "pin", "unpin", "pause", "resume", "stop", "serve"];

/// With a running daemon every command goes through P5, so the daemon's gate, lock and event bus see it.
fn via_daemon(cl: &mut Client, cmd: &str, project: Option<&String>) -> Result<bool> {
    let p = || project.cloned().ok_or_else(|| devcloud_core::Error::State("project required".into()));
    let req = match cmd {
        "status" => Request::GetSnapshot,
        "pin" => Request::Pin { project: p()? },
        "unpin" => Request::Unpin { project: p()? },
        "evict" => Request::EvictNow { project: p()? },
        "hydrate" => Request::HydrateNow { project: p()? },
        "pause" => Request::SetPaused { paused: true },
        "resume" => Request::SetPaused { paused: false },
        "stop" => Request::Shutdown,
        _ => return Ok(false),
    };
    let r = cl.call(&req)?;
    if !r.ok { return Err(devcloud_core::Error::State(r.error.unwrap_or_default())); }
    if cmd == "status" {
        let s: Snapshot = serde_json::from_value(r.data.unwrap_or_default())?;
        println!("daemon\t{:?}\tfreed={}\tremote={}", s.state, s.freed_bytes, s.remote_bytes);
        for p in s.projects { println!("{}\t{}\tlast_active={}\tpinned={}", p.name, p.state, p.last_active, p.pinned); }
    } else if let Some(d) = r.data.filter(|d| !d.is_null()) { println!("{d}"); }
    Ok(true)
}

/// `devcloud --version` output.
fn version_line() -> String { format!("devcloud {}", env!("CARGO_PKG_VERSION")) }

fn main() {
    let mut a: Vec<String> = std::env::args().skip(1).collect();
    if matches!(a.first().map(String::as_str), Some("--version" | "-V")) { println!("{}", version_line()); return; }
    // The config path is optional: `devcloud status` finds the per-user config (or the v1 one).
    let config_path = if a.first().map_or(false, |x| COMMANDS.contains(&x.as_str()) && !Path::new(x).is_file()) { discover_config() } else if a.is_empty() { None } else { Some(PathBuf::from(a.remove(0))) };
    if a.is_empty() { eprintln!("{USAGE}"); exit(2) }
    let run = || -> Result<()> {
        let config_path = config_path.clone().ok_or_else(|| devcloud_core::Error::Config("no config.toml found: pass its path, or run the Developer Cloud app once to set up".into()))?;
        let cfg = Config::load(&config_path)?;
        if a[0] == "serve" {
            let Some(_lock) = AppLock::acquire(&cfg.state_dir)? else {
                if let Ok(mut c) = Client::connect(&cfg.state_dir) { let _ = c.call(&Request::ShowDashboard); }
                println!("devcloud is already running");
                return Ok(());
            };
            return serve(cfg, config_path, if a.get(1).map(String::as_str) == Some("--evict-now") { a[2..].to_vec() } else { vec![] });
        }
        #[cfg(windows)]
        if a[0] == "unregister" { return gate_windows::WindowsGate::unregister(&cfg.developer_root); }
        if let Some(m) = devcloud_core::control::path_problem(&cfg.state_dir) { return Err(devcloud_core::Error::State(m)); }
        if let Ok(mut cl) = Client::connect(&cfg.state_dir) { if via_daemon(&mut cl, &a[0], a.get(1))? { return Ok(()); } }
        // No daemon: state and archive only; evict/hydrate need the OS gate, which lives in the daemon.
        if matches!(a[0].as_str(), "evict" | "hydrate") { return Err(devcloud_core::Error::State(format!("{} needs the running Developer Cloud app or `devcloud serve` (no daemon is running)", a[0]))); }
        let core = Core::offline(cfg, Arc::new(MarkerGate))?;
        let p = || a.get(1).ok_or_else(|| devcloud_core::Error::State("project required".into()));
        match a[0].as_str() {
            "status" => for r in core.status()? { println!("{}\t{:?}\tlast_active={}\tpinned={}", r.name, r.state, r.last_active, r.pinned); },
            "mirror" => println!("{}", core.mirror_if_dirty(p()?)?),
            "pin" => core.pin(p()?)?,
            "unpin" => core.unpin(p()?)?,
            "pause" | "resume" => core.set_paused(a[0] == "pause")?, // applies when the daemon next starts: the flag is persisted
            _ => return Err(devcloud_core::Error::State(USAGE.into())),
        }
        Ok(())
    };
    if let Err(e) = run() { eprintln!("error: {e}"); exit(1) }
}

#[cfg(test)]
mod tests {
    #[test]
    fn version_line_names_the_workspace_version() { assert_eq!(super::version_line(), "devcloud 2.0.0"); }
}
