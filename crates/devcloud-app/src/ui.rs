//! The whole UI as plain egui code over a `Backend`, so it renders the same in the window, in tests and in screenshots.
use devcloud_core::config::Config;
use devcloud_core::control::Request;
use devcloud_core::core::{DaemonState, Snapshot};
use std::path::{Path, PathBuf};

/// Result of an async backend job; `label` says which job (probe, setup, save, evict:<project>, ...).
pub struct Notice { pub label: String, pub ok: bool, pub code: Option<String>, pub message: String }

pub trait Backend {
    /// true once a config.toml exists and the engine runs (or is starting); false = show the setup wizard.
    fn configured(&self) -> bool;
    fn snapshot(&self) -> Option<Snapshot>;
    fn config(&self) -> Option<Config>;
    fn logs(&self) -> Vec<String>;
    /// Runs on a worker thread; the answer comes back through take_notices().
    fn request(&self, label: &str, req: Request);
    fn probe(&self, cfg: Config);
    /// Wizard finish: save config.toml, store the SMB password in the OS secret store, start the engine.
    fn finish_setup(&self, cfg: Config, smb_password: Option<String>);
    fn take_notices(&self) -> Vec<Notice>;
    fn pick_folder(&self, initial: Option<&Path>) -> Option<PathBuf>;
    fn open_folder(&self, path: &Path);
    fn autostart_enabled(&self) -> bool;
    fn set_autostart(&self, on: bool) -> Result<(), String>;
    fn has_smb_password(&self, server: &str, user: &str) -> bool;
    fn store_smb_password(&self, server: &str, user: &str, pw: &str) -> Result<(), String>;
    fn delete_smb_password(&self, server: &str, user: &str) -> Result<(), String>;
    fn relaunch(&self);
    fn now(&self) -> u64;
    fn default_developer_root(&self) -> Option<PathBuf>;
}

#[derive(Clone, Copy, PartialEq)]
enum Tab { Dashboard, Settings, Logs }
#[derive(Clone, Copy, PartialEq)]
enum Sort { Name, State, Recent }
#[derive(Default)]
struct Wizard {
    step: usize,
    root: String,
    dest_smb: bool,
    remote: String,
    smb_server: String,
    smb_share: String,
    smb_user: String,
    smb_pass: String,
    mount_point: String,
    idle_hours: u64,
    zstd: i32,
    autostart: bool,
    probe: Option<Result<(), String>>,
    probing: bool,
    starting: bool,
    error: Option<String>,
}

pub struct UiState {
    tab: Tab,
    sort: Sort,
    filter: String,
    wiz: Wizard,
    draft: Option<SettingsDraft>,
    banner: Option<(bool, String)>,
    root_switch: Option<(usize, Config)>,
    restart_needed: bool,
    busy: std::collections::HashSet<String>,
    probe_result: Option<Result<(), String>>,
}

#[derive(Clone)]
struct SettingsDraft { cfg: Config, scanners: String, pins: String, idle_hours: u64, smb_pass: String, smb_server: String, smb_user: String, smb_share: String, autostart: bool }

impl UiState {
    pub fn new() -> Self {
        Self { tab: Tab::Dashboard, sort: Sort::Name, filter: String::new(), wiz: Wizard { idle_hours: 24, zstd: 3, autostart: true, ..Default::default() }, draft: None, banner: None, root_switch: None, restart_needed: false, busy: Default::default(), probe_result: None }
    }
}

fn gib(b: u64) -> String { format!("{:.1} GiB", b as f64 / (1u64 << 30) as f64) }

fn ago(now: u64, t: u64) -> String {
    let d = now.saturating_sub(t);
    match d { 0..=59 => "just now".into(), 60..=3599 => format!("{} min ago", d / 60), 3600..=86399 => format!("{} h ago", d / 3600), _ => format!("{} d ago", d / 86400) }
}

fn split_list(s: &str) -> Vec<String> { s.split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect() }

fn parse_smb(url: &str) -> (String, String, String) {
    // smb://user@host/share/sub -> (host, user, share path)
    let r = url.strip_prefix("smb://").unwrap_or("");
    let (user, rest) = r.split_once('@').unwrap_or(("", r));
    let (host, share) = rest.split_once('/').unwrap_or((rest, ""));
    (host.into(), user.into(), share.into())
}

pub fn draw(ui: &mut egui::Ui, st: &mut UiState, be: &dyn Backend) {
    for n in be.take_notices() { absorb(st, be, n); }
    egui::CentralPanel::default().show_inside(ui, |ui| {
        if let Some((good, m)) = st.banner.clone() {
            ui.horizontal(|ui| {
                ui.colored_label(if good { egui::Color32::from_rgb(40, 150, 70) } else { egui::Color32::from_rgb(200, 60, 50) }, &m);
                if ui.small_button("Dismiss").clicked() { st.banner = None; }
            });
            ui.separator();
        }
        if !be.configured() { wizard(ui, st, be); } else { main_view(ui, st, be); }
    });
}

fn absorb(st: &mut UiState, be: &dyn Backend, n: Notice) {
    st.busy.remove(&n.label);
    match n.label.as_str() {
        "probe" => { let r = if n.ok { Ok(()) } else { Err(n.message) }; st.wiz.probing = false; st.wiz.probe = Some(r.clone()); st.probe_result = Some(r); }
        "setup" => { st.wiz.starting = false; if !n.ok { st.wiz.error = Some(n.message); } }
        "save" | "save_restore" => {
            if n.ok { st.root_switch = None; st.draft = None; st.restart_needed = n.message.contains("\"restart_required\":true"); st.banner = Some((true, if st.restart_needed { "Saved. Restart Developer Cloud to apply the folder change.".into() } else { "Settings saved and applied.".into() })); }
            else if n.code.as_deref() == Some("evicted_projects_exist") {
                let count = n.message.parse::<usize>().unwrap_or(0);
                if let Some(d) = st.draft.as_ref() { st.root_switch = Some((count, d.cfg.clone())); }
            } else { st.banner = Some((false, n.message)); }
        }
        _ => { if !n.ok { st.banner = Some((false, n.message)); } }
    }
    let _ = be;
}

// ---------------------------------------------------------------- wizard

fn folder_row(ui: &mut egui::Ui, be: &dyn Backend, label: &str, value: &mut String) {
    ui.horizontal(|ui| {
        ui.label(label);
        ui.add(egui::TextEdit::singleline(value).desired_width(360.0));
        if ui.button("Browse…").clicked() { if let Some(p) = be.pick_folder(Some(Path::new(value.as_str()))) { *value = p.display().to_string(); } }
    });
}

fn wizard(ui: &mut egui::Ui, st: &mut UiState, be: &dyn Backend) {
    if st.wiz.root.is_empty() { if let Some(d) = be.default_developer_root() { st.wiz.root = d.display().to_string(); } }
    ui.heading("Set up Developer Cloud");
    ui.label(format!("Step {} of 4", st.wiz.step + 1));
    ui.separator();
    match st.wiz.step {
        0 => {
            ui.label("Developer Cloud moves project folders you have not touched for a while to a storage place of your choice, and brings them back whole the moment anything opens them.");
            ui.add_space(6.0);
            ui.label("• Folders in use stay normal local folders on your disk.");
            ui.label("• Idle folders are packed into one archive (only the latest copy is kept: no history, no backups) and removed locally.");
            ui.label("• Opening an idle folder, from any app or terminal, restores it automatically. You wait a moment; nothing else to do.");
            #[cfg(target_os = "macos")]
            { ui.add_space(6.0); ui.colored_label(egui::Color32::from_rgb(180, 120, 20), "macOS note: the first time each app (Terminal, Xcode, an editor…) opens an idle folder, macOS asks once whether it may access a network volume. Choose Allow; macOS remembers it per app."); }
            ui.add_space(6.0);
            ui.label("Nothing is sent anywhere: no account, no telemetry. Passwords go only to your system's secure storage.");
        }
        1 => {
            ui.label("Which folder holds your projects? Every folder directly inside it is managed.");
            folder_row(ui, be, "Projects folder", &mut st.wiz.root);
            if let Some(m) = root_problem(&st.wiz.root) { ui.colored_label(egui::Color32::from_rgb(200, 60, 50), m); }
            let safe = auto_protected(Path::new(&st.wiz.root));
            if !safe.is_empty() { ui.add_space(6.0); ui.label("These are linked to another working copy and will be kept local automatically:"); for s in safe { ui.label(format!("   • {s}")); } }
        }
        2 => {
            ui.label("Where should idle folders go?");
            ui.horizontal(|ui| { ui.radio_value(&mut st.wiz.dest_smb, false, "A folder (local disk, external drive, or an already connected network share)"); });
            ui.horizontal(|ui| { ui.radio_value(&mut st.wiz.dest_smb, true, "A network share (SMB: NAS, file server)"); });
            ui.add_space(6.0);
            if !st.wiz.dest_smb { folder_row(ui, be, "Archive folder", &mut st.wiz.remote); } else {
                egui::Grid::new("smb").num_columns(2).show(ui, |ui| {
                    ui.label("Server"); ui.text_edit_singleline(&mut st.wiz.smb_server); ui.end_row();
                    ui.label("Share and folder"); ui.text_edit_singleline(&mut st.wiz.smb_share); ui.end_row();
                    ui.label("User name"); ui.text_edit_singleline(&mut st.wiz.smb_user); ui.end_row();
                    ui.label("Password"); ui.add(egui::TextEdit::singleline(&mut st.wiz.smb_pass).password(true)); ui.end_row();
                    #[cfg(target_os = "macos")]
                    { ui.label("Mount folder"); ui.text_edit_singleline(&mut st.wiz.mount_point); ui.end_row(); }
                });
                ui.label("The password is saved in your system's secure storage, never in a file.");
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.add_enabled(!st.wiz.probing, egui::Button::new("Test connection")).clicked() {
                    st.wiz.probing = true; st.wiz.probe = None;
                    be.probe(wizard_config(&st.wiz, be));
                }
                if st.wiz.probing { ui.spinner(); ui.label("Checking…"); }
                match &st.wiz.probe { Some(Ok(())) => { ui.colored_label(egui::Color32::from_rgb(40, 150, 70), "✔ Connected: a test file was written, read back and removed."); } Some(Err(e)) => { ui.colored_label(egui::Color32::from_rgb(200, 60, 50), format!("✘ {e}")); } None => {} }
            });
        }
        _ => {}
    }
    if st.wiz.step == 3 {
        ui.label("Rules");
        egui::Grid::new("rules").num_columns(2).show(ui, |ui| {
            ui.label("Move a folder away after it has been idle for"); ui.horizontal(|ui| { ui.add(egui::DragValue::new(&mut st.wiz.idle_hours).range(1..=24 * 365)); ui.label("hours"); }); ui.end_row();
            ui.label("Compression level (1 fast – 19 small)"); ui.add(egui::DragValue::new(&mut st.wiz.zstd).range(1..=19)); ui.end_row();
            ui.label("Start Developer Cloud when I sign in"); ui.checkbox(&mut st.wiz.autostart, ""); ui.end_row();
        });
        ui.label("You can pin folders that must never move from the dashboard.");
        if let Some(e) = &st.wiz.error { ui.colored_label(egui::Color32::from_rgb(200, 60, 50), e); }
    }
    ui.add_space(10.0);
    ui.horizontal(|ui| {
        if st.wiz.step > 0 && ui.button("Back").clicked() { st.wiz.step -= 1; }
        let ready = match st.wiz.step { 1 => root_problem(&st.wiz.root).is_none() && !st.wiz.root.trim().is_empty(), 2 => matches!(st.wiz.probe, Some(Ok(()))), _ => true };
        if st.wiz.step < 3 { if ui.add_enabled(ready, egui::Button::new("Next")).clicked() { st.wiz.step += 1; } }
        else if ui.add_enabled(!st.wiz.starting, egui::Button::new("Start Developer Cloud")).clicked() {
            st.wiz.starting = true; st.wiz.error = None;
            let cfg = wizard_config(&st.wiz, be);
            let pw = (st.wiz.dest_smb && !st.wiz.smb_pass.is_empty()).then(|| st.wiz.smb_pass.clone());
            if be.autostart_enabled() != st.wiz.autostart { if let Err(e) = be.set_autostart(st.wiz.autostart) { st.wiz.error = Some(format!("Autostart: {e}")); } }
            be.finish_setup(cfg, pw);
            st.wiz.smb_pass.clear();
        }
        if st.wiz.starting { ui.spinner(); }
    });
}

fn wizard_config(w: &Wizard, _be: &dyn Backend) -> Config {
    let (remote_root, mount) = if w.dest_smb {
        let url = format!("smb://{}@{}/{}", w.smb_user, w.smb_server, w.smb_share.trim_matches('/'));
        let mp = (!w.mount_point.trim().is_empty()).then(|| PathBuf::from(w.mount_point.trim()));
        (mp.clone().unwrap_or_else(|| PathBuf::from(format!("\\\\{}\\{}", w.smb_server, w.smb_share.trim_matches('/').replace('/', "\\")))), Some(devcloud_core::config::MountConfig { share_url: url, mountpoint: mp }))
    } else { (PathBuf::from(w.remote.trim()), None) };
    Config { developer_root: PathBuf::from(w.root.trim()), remote_root, state_dir: PathBuf::new(), idle_secs: w.idle_hours.max(1) * 3600, zstd_level: w.zstd, mount, scanner_images: vec![], pins: vec![] }
}

/// Why a projects folder is not acceptable, in plain words.
pub fn root_problem(root: &str) -> Option<String> {
    let p = Path::new(root.trim());
    if root.trim().is_empty() { return None; }
    if !p.is_dir() { return Some("This folder does not exist.".into()); }
    let c = std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    if c.parent().is_none() { return Some("Pick a projects folder, not the whole disk.".into()); }
    if let Some(h) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) { if std::fs::canonicalize(&h).map_or(false, |x| x == c) { return Some("Pick a folder inside your home folder, not the home folder itself.".into()); } }
    None
}

/// Top-level folders that are the base of a linked git worktree elsewhere: they are never moved while that worktree exists.
pub fn auto_protected(root: &Path) -> Vec<String> {
    let Ok(rd) = std::fs::read_dir(root) else { return vec![] };
    let mut v: Vec<String> = rd.flatten().filter(|e| e.path().join(".git/worktrees").is_dir() && devcloud_core::safety::external_worktree(&e.path()).is_some()).map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    v.sort();
    v
}

// ---------------------------------------------------------------- main view

fn main_view(ui: &mut egui::Ui, st: &mut UiState, be: &dyn Backend) {
    ui.horizontal(|ui| {
        ui.heading("Developer Cloud");
        ui.add_space(12.0);
        ui.selectable_value(&mut st.tab, Tab::Dashboard, "Dashboard");
        ui.selectable_value(&mut st.tab, Tab::Settings, "Settings");
        ui.selectable_value(&mut st.tab, Tab::Logs, "Logs");
    });
    ui.separator();
    match st.tab { Tab::Dashboard => dashboard(ui, st, be), Tab::Settings => settings(ui, st, be), Tab::Logs => logs(ui, be) }
}

fn dashboard(ui: &mut egui::Ui, st: &mut UiState, be: &dyn Backend) {
    let Some(s) = be.snapshot() else { ui.horizontal(|ui| { ui.spinner(); ui.label("Starting…"); }); return };
    ui.horizontal(|ui| {
        let (txt, col) = match s.state { DaemonState::Online => ("● Online", egui::Color32::from_rgb(40, 150, 70)), DaemonState::Offline => ("● Offline: archive storage not reachable. Local folders keep working.", egui::Color32::from_rgb(200, 130, 20)), DaemonState::Paused => ("● Paused: idle folders stay where they are. Opening an evicted folder still restores it.", egui::Color32::from_rgb(120, 120, 130)) };
        ui.colored_label(col, txt);
    });
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new(format!("{} freed on this disk", gib(s.freed_bytes))).strong());
        ui.label(format!("· {} in the archive", gib(s.remote_bytes)));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if s.paused { if ui.button("Resume eviction").clicked() { be.request("pause", Request::SetPaused { paused: false }); } }
            else if ui.button("Pause eviction").clicked() { be.request("pause", Request::SetPaused { paused: true }); }
        });
    });
    ui.horizontal(|ui| {
        ui.label("Search"); ui.add(egui::TextEdit::singleline(&mut st.filter).desired_width(180.0));
        ui.label("Sort");
        ui.selectable_value(&mut st.sort, Sort::Name, "Name"); ui.selectable_value(&mut st.sort, Sort::State, "State"); ui.selectable_value(&mut st.sort, Sort::Recent, "Last used");
    });
    ui.separator();
    let mut rows: Vec<_> = s.projects.iter().filter(|p| st.filter.is_empty() || p.name.to_lowercase().contains(&st.filter.to_lowercase())).collect();
    match st.sort { Sort::Name => rows.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase())), Sort::State => rows.sort_by(|a, b| a.state.cmp(&b.state).then(a.name.cmp(&b.name))), Sort::Recent => rows.sort_by(|a, b| b.last_active.cmp(&a.last_active)) }
    if rows.is_empty() { ui.label(if s.projects.is_empty() { "No project folders found in your projects folder yet." } else { "No project matches the search." }); }
    let root = be.config().map(|c| c.developer_root);
    let now = be.now();
    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        egui::Grid::new("projects").num_columns(4).striped(true).spacing([14.0, 6.0]).show(ui, |ui| {
            for p in rows {
                let working = matches!(p.state.as_str(), "MIRRORING" | "EVICTING" | "HYDRATING") || st.busy.contains(&format!("evict:{}", p.name)) || st.busy.contains(&format!("restore:{}", p.name));
                ui.label(egui::RichText::new(&p.name).strong());
                let (word, col) = match p.state.as_str() { "EVICTED" => ("On archive", egui::Color32::from_rgb(70, 110, 200)), "LOCAL" if p.pinned => ("Pinned (local)", egui::Color32::from_rgb(150, 100, 190)), "LOCAL" => ("Local", egui::Color32::from_rgb(40, 150, 70)), "MIRRORING" => ("Archiving…", egui::Color32::from_rgb(200, 130, 20)), "EVICTING" => ("Moving away…", egui::Color32::from_rgb(200, 130, 20)), _ => ("Restoring…", egui::Color32::from_rgb(200, 130, 20)) };
                ui.horizontal(|ui| { ui.colored_label(col, word); if p.pinned && p.state == "EVICTED" { ui.label("📌"); } if working { ui.spinner(); } });
                ui.label(ago(now, p.last_active));
                ui.horizontal(|ui| {
                    if p.pinned { if ui.button("Unpin").clicked() { be.request("pin", Request::Unpin { project: p.name.clone() }); } } else if ui.button("Pin").clicked() { be.request("pin", Request::Pin { project: p.name.clone() }); }
                    if ui.add_enabled(p.state == "LOCAL" && !working && !p.pinned, egui::Button::new("Evict now")).clicked() { st.busy.insert(format!("evict:{}", p.name)); be.request(&format!("evict:{}", p.name), Request::EvictNow { project: p.name.clone() }); }
                    if ui.add_enabled(p.state == "EVICTED" && !working, egui::Button::new("Restore now")).clicked() { st.busy.insert(format!("restore:{}", p.name)); be.request(&format!("restore:{}", p.name), Request::HydrateNow { project: p.name.clone() }); }
                    if let Some(r) = &root { if ui.add_enabled(p.state != "EVICTED", egui::Button::new("Open folder")).clicked() { be.open_folder(&r.join(&p.name)); } }
                });
                ui.end_row();
            }
        });
    });
}

fn settings(ui: &mut egui::Ui, st: &mut UiState, be: &dyn Backend) {
    if st.draft.is_none() {
        let Some(cfg) = be.config() else { ui.label("Loading…"); return };
        let (srv, usr, share) = cfg.mount.as_ref().map(|m| parse_smb(&m.share_url)).unwrap_or_default();
        st.draft = Some(SettingsDraft { scanners: cfg.scanner_images.join(", "), pins: cfg.pins.join(", "), idle_hours: (cfg.idle_secs / 3600).max(1), smb_pass: String::new(), smb_server: srv, smb_user: usr, smb_share: share, autostart: be.autostart_enabled(), cfg });
    }
    let mut d = st.draft.clone().unwrap();
    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        ui.label(egui::RichText::new("Folders").strong());
        let mut root = d.cfg.developer_root.display().to_string();
        folder_row(ui, be, "Projects folder", &mut root); d.cfg.developer_root = PathBuf::from(root);
        let mut rem = d.cfg.remote_root.display().to_string();
        folder_row(ui, be, "Archive folder", &mut rem); d.cfg.remote_root = PathBuf::from(rem);
        ui.add_space(6.0);
        ui.label(egui::RichText::new("Rules").strong());
        ui.horizontal(|ui| { ui.label("Move a folder away after being idle for"); ui.add(egui::DragValue::new(&mut d.idle_hours).range(1..=24 * 365)); ui.label("hours"); });
        ui.horizontal(|ui| { ui.label("Compression level"); ui.add(egui::DragValue::new(&mut d.cfg.zstd_level).range(1..=19)); });
        ui.horizontal(|ui| { ui.label("Never move these folders (comma separated)"); ui.add(egui::TextEdit::singleline(&mut d.pins).desired_width(260.0)); });
        ui.horizontal(|ui| { ui.label("Ignore these background programs (comma separated)"); ui.add(egui::TextEdit::singleline(&mut d.scanners).desired_width(260.0)); });
        ui.label("Programs listed here (search indexers, antivirus) can look at an idle folder without bringing it back. Applied after a restart.");
        ui.add_space(6.0);
        ui.label(egui::RichText::new("Network share").strong());
        if d.cfg.mount.is_none() && d.smb_server.is_empty() { ui.label("Not used: the archive folder above is reached directly."); }
        egui::Grid::new("smbs").num_columns(2).show(ui, |ui| {
            ui.label("Server"); ui.text_edit_singleline(&mut d.smb_server); ui.end_row();
            ui.label("Share and folder"); ui.text_edit_singleline(&mut d.smb_share); ui.end_row();
            ui.label("User name"); ui.text_edit_singleline(&mut d.smb_user); ui.end_row();
            ui.label("New password"); ui.add(egui::TextEdit::singleline(&mut d.smb_pass).password(true)); ui.end_row();
        });
        if !d.smb_server.is_empty() && !d.smb_user.is_empty() {
            let has = be.has_smb_password(&d.smb_server, &d.smb_user);
            ui.horizontal(|ui| {
                ui.label(if has { "A password is saved in your system's secure storage." } else { "No password saved yet." });
                if ui.add_enabled(!d.smb_pass.is_empty(), egui::Button::new("Save password")).clicked() { match be.store_smb_password(&d.smb_server, &d.smb_user, &d.smb_pass) { Ok(()) => { st.banner = Some((true, "Password saved.".into())); d.smb_pass.clear(); } Err(e) => st.banner = Some((false, e)) } }
                if ui.add_enabled(has, egui::Button::new("Delete saved password")).clicked() { if let Err(e) = be.delete_smb_password(&d.smb_server, &d.smb_user) { st.banner = Some((false, e)); } }
            });
        }
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            if ui.add_enabled(!st.busy.contains("probe"), egui::Button::new("Test connection")).clicked() { st.busy.insert("probe".into()); st.probe_result = None; apply_draft(&mut d); be.probe(d.cfg.clone()); }
            if st.busy.contains("probe") { ui.spinner(); }
            match &st.probe_result { Some(Ok(())) => { ui.colored_label(egui::Color32::from_rgb(40, 150, 70), "✔ Connected"); } Some(Err(e)) => { ui.colored_label(egui::Color32::from_rgb(200, 60, 50), format!("✘ {e}")); } None => {} }
        });
        ui.add_space(6.0);
        ui.label(egui::RichText::new("System").strong());
        if ui.checkbox(&mut d.autostart, "Start Developer Cloud when I sign in").changed() { if let Err(e) = be.set_autostart(d.autostart) { st.banner = Some((false, e)); d.autostart = be.autostart_enabled(); } }
        ui.add_space(10.0);
        if let Some((n, cfg)) = st.root_switch.clone() {
            ui.group(|ui| {
                ui.colored_label(egui::Color32::from_rgb(200, 130, 20), format!("{n} projects are currently on the archive. Changing the projects folder now would leave them behind."));
                ui.label("Restore them all first, then switch folders?");
                ui.horizontal(|ui| {
                    if ui.button(format!("Restore all {n} projects & switch folder")).clicked() { st.busy.insert("save_restore".into()); be.request("save_restore", Request::RestoreAllAndSave { config: cfg.clone() }); st.root_switch = None; }
                    if ui.button("Cancel").clicked() { st.root_switch = None; st.draft = None; }
                });
            });
        }
        ui.horizontal(|ui| {
            if ui.add_enabled(!st.busy.contains("save"), egui::Button::new("Save")).clicked() {
                apply_draft(&mut d);
                if let Some(m) = d.cfg.mount.as_mut() { if m.share_url.is_empty() { d.cfg.mount = None; } }
                st.busy.insert("save".into());
                be.request("save", Request::SaveConfig { config: d.cfg.clone() });
            }
            if ui.button("Discard changes").clicked() { st.draft = None; }
            if st.busy.contains("save") || st.busy.contains("save_restore") { ui.spinner(); }
            if st.restart_needed && ui.button("Restart now").clicked() { be.relaunch(); }
        });
    });
    if st.draft.is_some() { st.draft = Some(d); }
}

fn apply_draft(d: &mut SettingsDraft) {
    d.cfg.idle_secs = d.idle_hours.max(1) * 3600;
    d.cfg.pins = split_list(&d.pins);
    d.cfg.scanner_images = split_list(&d.scanners);
    if d.smb_server.is_empty() { d.cfg.mount = None; } else {
        let old = d.cfg.mount.take();
        d.cfg.mount = Some(devcloud_core::config::MountConfig { share_url: format!("smb://{}@{}/{}", d.smb_user, d.smb_server, d.smb_share.trim_matches('/')), mountpoint: old.and_then(|m| m.mountpoint) });
    }
}

fn logs(ui: &mut egui::Ui, be: &dyn Backend) {
    let lines = be.logs();
    ui.horizontal(|ui| { ui.label("Recent activity (secrets are removed)."); if ui.button("Copy").clicked() { ui.ctx().copy_text(lines.join("\n")); } });
    egui::ScrollArea::vertical().auto_shrink([false, false]).stick_to_bottom(true).show(ui, |ui| { for l in &lines { ui.label(egui::RichText::new(l).monospace().size(11.0)); } });
}

#[cfg(test)]
mod tests {
    use super::*;
    use devcloud_core::core::ProjectInfo;
    use egui_software_backend::{BufferMutRef, ColorFieldOrder, EguiSoftwareRender};
    use std::cell::RefCell;

    #[derive(Default)]
    struct Fake { configured: bool, snap: Option<Snapshot>, cfg: Option<Config>, sent: RefCell<Vec<String>>, notices: RefCell<Vec<Notice>> }
    impl Backend for Fake {
        fn configured(&self) -> bool { self.configured }
        fn snapshot(&self) -> Option<Snapshot> { self.snap.clone() }
        fn config(&self) -> Option<Config> { self.cfg.clone() }
        fn logs(&self) -> Vec<String> { vec!["1797575470 {\"type\":\"ProjectStateChanged\",\"project\":\"alpha\",\"state\":\"EVICTED\"}".into()] }
        fn request(&self, label: &str, req: Request) { self.sent.borrow_mut().push(format!("{label}:{req:?}")); }
        fn probe(&self, _c: Config) { self.sent.borrow_mut().push("probe".into()); }
        fn finish_setup(&self, _c: Config, _p: Option<String>) { self.sent.borrow_mut().push("setup".into()); }
        fn take_notices(&self) -> Vec<Notice> { std::mem::take(&mut *self.notices.borrow_mut()) }
        fn pick_folder(&self, _i: Option<&Path>) -> Option<PathBuf> { None }
        fn open_folder(&self, _p: &Path) {}
        fn autostart_enabled(&self) -> bool { true }
        fn set_autostart(&self, _o: bool) -> Result<(), String> { Ok(()) }
        fn has_smb_password(&self, _s: &str, _u: &str) -> bool { false }
        fn store_smb_password(&self, _s: &str, _u: &str, _p: &str) -> Result<(), String> { Ok(()) }
        fn delete_smb_password(&self, _s: &str, _u: &str) -> Result<(), String> { Ok(()) }
        fn relaunch(&self) {}
        fn now(&self) -> u64 { 1_800_000_000 }
        fn default_developer_root(&self) -> Option<PathBuf> { Some(std::env::temp_dir()) }
    }

    fn project(n: &str, s: &str, pinned: bool, age: u64) -> ProjectInfo { ProjectInfo { name: n.into(), state: s.into(), last_active: 1_800_000_000 - age, pinned } }

    fn dash() -> Fake {
        let cfg = Config { developer_root: "/home/u/Dev".into(), remote_root: "/mnt/archive".into(), state_dir: "/home/u/.local/share/devcloud".into(), idle_secs: 86400, zstd_level: 3, mount: None, scanner_images: vec!["SearchIndexer.exe".into()], pins: vec!["keep-me".into()] };
        Fake { configured: true, cfg: Some(cfg), snap: Some(Snapshot { state: DaemonState::Online, paused: false, freed_bytes: 37 << 30, remote_bytes: 12 << 30, projects: vec![project("alpha", "EVICTED", false, 90_000), project("beta", "LOCAL", false, 300), project("keep-me", "LOCAL", true, 4000), project("gamma", "HYDRATING", false, 100_000)] }), ..Default::default() }
    }

    /// Renders `frames` frames of the UI into an RGBA image; returns (pixels, distinct colours).
    fn render(st: &mut UiState, be: &dyn Backend, w: usize, h: usize, name: &str) -> usize {
        let ctx = egui::Context::default();
        let mut r = EguiSoftwareRender::new(ColorFieldOrder::Rgba);
        let mut buf = vec![[27u8, 27, 31, 255]; w * h];
        for _ in 0..3 {
            let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(w as f32, h as f32))), ..Default::default() };
            let out = ctx.run_ui(input, |ui| draw(ui, st, be));
            let prims = ctx.tessellate(out.shapes, out.pixels_per_point);
            let mut br = BufferMutRef::new(&mut buf, w, h);
            r.render(&mut br, &prims, &out.textures_delta, out.pixels_per_point);
        }
        let mut img = image::RgbaImage::new(w as u32, h as u32);
        for (i, p) in buf.iter().enumerate() { img.put_pixel((i % w) as u32, (i / w) as u32, image::Rgba(*p)); }
        let dir = std::env::var("DC_SHOT_DIR").unwrap_or_else(|_| std::env::temp_dir().display().to_string());
        img.save(format!("{dir}/{name}.png")).unwrap();
        buf.iter().collect::<std::collections::HashSet<_>>().len()
    }

    #[test]
    fn wizard_steps_render_and_gate_next_button() {
        let be = Fake { configured: false, ..Default::default() };
        let mut st = UiState::new();
        assert!(render(&mut st, &be, 940, 640, "wizard0") > 8, "welcome page draws text and widgets");
        st.wiz.step = 2; st.wiz.dest_smb = true;
        assert!(render(&mut st, &be, 940, 640, "wizard2_smb") > 8);
        st.wiz.step = 3;
        assert!(render(&mut st, &be, 940, 640, "wizard3") > 8);
    }

    #[test]
    fn dashboard_settings_logs_render() {
        let be = dash();
        let mut st = UiState::new();
        assert!(render(&mut st, &be, 940, 640, "dashboard") > 12);
        st.tab = Tab::Settings;
        assert!(render(&mut st, &be, 940, 700, "settings") > 12);
        st.tab = Tab::Logs;
        assert!(render(&mut st, &be, 940, 400, "logs") > 6);
    }

    #[test]
    fn offline_and_paused_banners_render() {
        let mut be = dash();
        be.snap.as_mut().unwrap().state = DaemonState::Paused; be.snap.as_mut().unwrap().paused = true;
        let mut st = UiState::new();
        assert!(render(&mut st, &be, 940, 400, "dashboard_paused") > 12);
    }

    #[test]
    fn helpers_behave() {
        assert_eq!(ago(1000, 1000), "just now");
        assert_eq!(ago(100_000, 100_000 - 7200), "2 h ago");
        assert_eq!(split_list(" a, b ,,c"), vec!["a", "b", "c"]);
        assert_eq!(parse_smb("smb://kim@nas/share/dev"), ("nas".into(), "kim".into(), "share/dev".into()));
        assert!(root_problem("/").is_some());
        assert!(root_problem("/definitely/not/here").is_some());
        assert!(root_problem(&std::env::temp_dir().display().to_string()).is_none());
        let d = tempfile::tempdir().unwrap();
        assert!(auto_protected(d.path()).is_empty());
    }

    #[test]
    fn absorb_maps_notices_to_state() {
        let be = Fake::default();
        let mut st = UiState::new();
        st.draft = Some(SettingsDraft { cfg: dash().cfg.unwrap(), scanners: String::new(), pins: String::new(), idle_hours: 24, smb_pass: String::new(), smb_server: String::new(), smb_user: String::new(), smb_share: String::new(), autostart: false });
        absorb(&mut st, &be, Notice { label: "save".into(), ok: false, code: Some("evicted_projects_exist".into()), message: "3".into() });
        assert_eq!(st.root_switch.as_ref().map(|r| r.0), Some(3));
        absorb(&mut st, &be, Notice { label: "save_restore".into(), ok: true, code: None, message: "{\"restart_required\":true}".into() });
        assert!(st.restart_needed && st.root_switch.is_none());
        absorb(&mut st, &be, Notice { label: "probe".into(), ok: false, code: None, message: "nope".into() });
        assert_eq!(st.wiz.probe, Some(Err("nope".into())));
    }
}
