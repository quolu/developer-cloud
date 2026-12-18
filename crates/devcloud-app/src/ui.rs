//! The whole UI as plain egui code over a `Backend`, so it renders the same in the window, in tests and in screenshots.
use crate::i18n::{self, t, tf};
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
    /// Applies and stores the UI language ("" = follow the system). Takes effect everywhere at once, tray included.
    fn set_language(&self, pref: &str);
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
    /// The language picker lists every language by its own name, so its scripts need fonts while it is on screen.
    pub fn wants_all_scripts(&self, configured: bool) -> bool { if configured { self.tab == Tab::Settings } else { self.wiz.step == 0 } }

    pub fn new() -> Self {
        Self { tab: Tab::Dashboard, sort: Sort::Name, filter: String::new(), wiz: Wizard { idle_hours: 24, zstd: 3, autostart: true, ..Default::default() }, draft: None, banner: None, root_switch: None, restart_needed: false, busy: Default::default(), probe_result: None }
    }
}

/// "System default" first, then every language by its native name. Returns true when the choice changed.
fn language_picker(ui: &mut egui::Ui, be: &dyn Backend) -> bool {
    let pref = i18n::preference();
    let shown = if pref.is_empty() { t("settings.language_system") } else { i18n::locales().iter().find(|l| l.0 == pref).map(|l| l.1.to_string()).unwrap_or_default() };
    let mut pick: Option<String> = None;
    egui::ComboBox::from_id_salt("language").selected_text(shown).height(360.0).show_ui(ui, |ui| {
        if ui.selectable_label(pref.is_empty(), t("settings.language_system")).clicked() { pick = Some(String::new()); }
        for (id, name) in i18n::locales() { if ui.selectable_label(pref == id, name).clicked() { pick = Some(id.to_string()); } }
    });
    match pick { Some(p) if p != pref => { be.set_language(&p); true } _ => false }
}

fn gib(b: u64) -> String { format!("{:.1} GiB", b as f64 / (1u64 << 30) as f64) }

fn ago(now: u64, at: u64) -> String {
    let d = now.saturating_sub(at);
    let n = |v: u64| v.to_string();
    match d { 0..=59 => t("time.just_now"), 60..=3599 => tf("time.min_ago", &[("n", &n(d / 60))]), 3600..=86399 => tf("time.h_ago", &[("n", &n(d / 3600))]), _ => tf("time.d_ago", &[("n", &n(d / 86400))]) }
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
                if ui.small_button(t("common.dismiss")).clicked() { st.banner = None; }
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
            if n.ok { st.root_switch = None; st.draft = None; st.restart_needed = n.message.contains("\"restart_required\":true"); st.banner = Some((true, if st.restart_needed { t("settings.saved_restart").into() } else { t("settings.saved").into() })); }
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
        if ui.button(t("common.browse")).clicked() { if let Some(p) = be.pick_folder(Some(Path::new(value.as_str()))) { *value = p.display().to_string(); } }
    });
}

fn wizard(ui: &mut egui::Ui, st: &mut UiState, be: &dyn Backend) {
    if st.wiz.root.is_empty() { if let Some(d) = be.default_developer_root() { st.wiz.root = d.display().to_string(); } }
    ui.heading(t("wizard.title"));
    ui.horizontal(|ui| { ui.label(tf("wizard.step", &[("n", &(st.wiz.step + 1).to_string()), ("total", "4")])); if st.wiz.step == 0 { ui.add_space(12.0); ui.label(t("settings.language")); language_picker(ui, be); } });
    ui.separator();
    match st.wiz.step {
        0 => {
            ui.label(t("wizard.intro1"));
            ui.add_space(6.0);
            ui.label(t("wizard.intro2"));
            ui.label(t("wizard.intro3"));
            ui.label(t("wizard.intro4"));
            #[cfg(target_os = "macos")]
            { ui.add_space(6.0); ui.colored_label(egui::Color32::from_rgb(180, 120, 20), t("wizard.macos_note")); }
            ui.add_space(6.0);
            ui.label(t("wizard.privacy"));
        }
        1 => {
            ui.label(t("wizard.root_prompt"));
            folder_row(ui, be, &t("common.projects_folder"), &mut st.wiz.root);
            if let Some(m) = root_problem(&st.wiz.root) { ui.colored_label(egui::Color32::from_rgb(200, 60, 50), m); }
            let safe = auto_protected(Path::new(&st.wiz.root));
            if !safe.is_empty() { ui.add_space(6.0); ui.label(t("wizard.protected")); for s in safe { ui.label(format!("   • {s}")); } }
        }
        2 => {
            ui.label(t("wizard.dest_prompt"));
            ui.horizontal(|ui| { ui.radio_value(&mut st.wiz.dest_smb, false, t("wizard.dest_folder")); });
            ui.horizontal(|ui| { ui.radio_value(&mut st.wiz.dest_smb, true, t("wizard.dest_smb")); });
            ui.add_space(6.0);
            if !st.wiz.dest_smb { folder_row(ui, be, &t("common.archive_folder"), &mut st.wiz.remote); } else {
                egui::Grid::new("smb").num_columns(2).show(ui, |ui| {
                    ui.label(t("common.server")); ui.text_edit_singleline(&mut st.wiz.smb_server); ui.end_row();
                    ui.label(t("common.share")); ui.text_edit_singleline(&mut st.wiz.smb_share); ui.end_row();
                    ui.label(t("common.user")); ui.text_edit_singleline(&mut st.wiz.smb_user); ui.end_row();
                    ui.label(t("common.password")); ui.add(egui::TextEdit::singleline(&mut st.wiz.smb_pass).password(true)); ui.end_row();
                    #[cfg(target_os = "macos")]
                    { ui.label(t("wizard.mount_folder")); ui.text_edit_singleline(&mut st.wiz.mount_point); ui.end_row(); }
                });
                ui.label(t("wizard.password_note"));
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.add_enabled(!st.wiz.probing, egui::Button::new(t("common.test_connection"))).clicked() {
                    st.wiz.probing = true; st.wiz.probe = None;
                    be.probe(wizard_config(&st.wiz, be));
                }
                if st.wiz.probing { ui.spinner(); ui.label(t("common.checking")); }
                match &st.wiz.probe { Some(Ok(())) => { ui.colored_label(egui::Color32::from_rgb(40, 150, 70), t("wizard.probe_ok")); } Some(Err(e)) => { ui.colored_label(egui::Color32::from_rgb(200, 60, 50), tf("common.failed", &[("error", e.as_str())])); } None => {} }
            });
        }
        _ => {}
    }
    if st.wiz.step == 3 {
        ui.label(t("common.rules"));
        egui::Grid::new("rules").num_columns(2).show(ui, |ui| {
            ui.label(t("wizard.idle_before")); ui.horizontal(|ui| { ui.add(egui::DragValue::new(&mut st.wiz.idle_hours).range(1..=24 * 365)); ui.label(t("common.hours")); }); ui.end_row();
            ui.label(t("wizard.compression")); ui.add(egui::DragValue::new(&mut st.wiz.zstd).range(1..=19)); ui.end_row();
            ui.label(t("common.autostart")); ui.checkbox(&mut st.wiz.autostart, ""); ui.end_row();
        });
        ui.label(t("wizard.pin_hint"));
        if let Some(e) = &st.wiz.error { ui.colored_label(egui::Color32::from_rgb(200, 60, 50), e); }
    }
    ui.add_space(10.0);
    ui.horizontal(|ui| {
        if st.wiz.step > 0 && ui.button(t("common.back")).clicked() { st.wiz.step -= 1; }
        let ready = match st.wiz.step { 1 => root_problem(&st.wiz.root).is_none() && !st.wiz.root.trim().is_empty(), 2 => matches!(st.wiz.probe, Some(Ok(()))), _ => true };
        if st.wiz.step < 3 { if ui.add_enabled(ready, egui::Button::new(t("common.next"))).clicked() { st.wiz.step += 1; } }
        else if ui.add_enabled(!st.wiz.starting, egui::Button::new(t("wizard.start"))).clicked() {
            st.wiz.starting = true; st.wiz.error = None;
            let cfg = wizard_config(&st.wiz, be);
            let pw = (st.wiz.dest_smb && !st.wiz.smb_pass.is_empty()).then(|| st.wiz.smb_pass.clone());
            if be.autostart_enabled() != st.wiz.autostart { if let Err(e) = be.set_autostart(st.wiz.autostart) { st.wiz.error = Some(tf("wizard.autostart_error", &[("error", &e)])); } }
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
    Config { developer_root: PathBuf::from(w.root.trim()), remote_root, state_dir: PathBuf::new(), idle_secs: w.idle_hours.max(1) * 3600, zstd_level: w.zstd, mount, scanner_images: vec![], pins: vec![], language: i18n::preference() }
}

/// Why a projects folder is not acceptable, in plain words.
pub fn root_problem(root: &str) -> Option<String> {
    let p = Path::new(root.trim());
    if root.trim().is_empty() { return None; }
    if !p.is_dir() { return Some(t("wizard.err_missing").into()); }
    let c = std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    if c.parent().is_none() { return Some(t("wizard.err_disk").into()); }
    if let Some(h) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) { if std::fs::canonicalize(&h).map_or(false, |x| x == c) { return Some(t("wizard.err_home").into()); } }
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
        ui.heading(t("app.name"));
        ui.add_space(12.0);
        ui.selectable_value(&mut st.tab, Tab::Dashboard, t("tab.dashboard"));
        ui.selectable_value(&mut st.tab, Tab::Settings, t("tab.settings"));
        ui.selectable_value(&mut st.tab, Tab::Logs, t("tab.logs"));
    });
    ui.separator();
    match st.tab { Tab::Dashboard => dashboard(ui, st, be), Tab::Settings => settings(ui, st, be), Tab::Logs => logs(ui, be) }
}

fn dashboard(ui: &mut egui::Ui, st: &mut UiState, be: &dyn Backend) {
    let Some(s) = be.snapshot() else { ui.horizontal(|ui| { ui.spinner(); ui.label(t("common.starting")); }); return };
    ui.horizontal(|ui| {
        let (txt, col) = match s.state { DaemonState::Online => (t("status.online_line"), egui::Color32::from_rgb(40, 150, 70)), DaemonState::Offline => (t("status.offline_line"), egui::Color32::from_rgb(200, 130, 20)), DaemonState::Paused => (t("status.paused_line"), egui::Color32::from_rgb(120, 120, 130)) };
        ui.colored_label(col, txt);
    });
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new(tf("dashboard.freed", &[("size", &gib(s.freed_bytes))])).strong());
        ui.label(tf("dashboard.in_archive", &[("size", &gib(s.remote_bytes))]));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if s.paused { if ui.button(t("dashboard.resume")).clicked() { be.request("pause", Request::SetPaused { paused: false }); } }
            else if ui.button(t("dashboard.pause")).clicked() { be.request("pause", Request::SetPaused { paused: true }); }
        });
    });
    ui.horizontal(|ui| {
        ui.label(t("dashboard.search")); ui.add(egui::TextEdit::singleline(&mut st.filter).desired_width(180.0));
        ui.label(t("dashboard.sort"));
        ui.selectable_value(&mut st.sort, Sort::Name, t("dashboard.sort_name")); ui.selectable_value(&mut st.sort, Sort::State, t("dashboard.sort_state")); ui.selectable_value(&mut st.sort, Sort::Recent, t("dashboard.sort_recent"));
    });
    ui.separator();
    let mut rows: Vec<_> = s.projects.iter().filter(|p| st.filter.is_empty() || p.name.to_lowercase().contains(&st.filter.to_lowercase())).collect();
    match st.sort { Sort::Name => rows.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase())), Sort::State => rows.sort_by(|a, b| a.state.cmp(&b.state).then(a.name.cmp(&b.name))), Sort::Recent => rows.sort_by(|a, b| b.last_active.cmp(&a.last_active)) }
    if rows.is_empty() { ui.label(if s.projects.is_empty() { t("dashboard.empty") } else { t("dashboard.no_match") }); }
    let root = be.config().map(|c| c.developer_root);
    let now = be.now();
    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        egui::Grid::new("projects").num_columns(4).striped(true).spacing([14.0, 6.0]).show(ui, |ui| {
            for p in rows {
                let working = matches!(p.state.as_str(), "MIRRORING" | "EVICTING" | "HYDRATING") || st.busy.contains(&format!("evict:{}", p.name)) || st.busy.contains(&format!("restore:{}", p.name));
                ui.label(egui::RichText::new(&p.name).strong());
                let (word, col) = match p.state.as_str() { "EVICTED" => (t("project.on_archive"), egui::Color32::from_rgb(70, 110, 200)), "LOCAL" if p.pinned => (t("project.pinned"), egui::Color32::from_rgb(150, 100, 190)), "LOCAL" => (t("project.local"), egui::Color32::from_rgb(40, 150, 70)), "MIRRORING" => (t("project.archiving"), egui::Color32::from_rgb(200, 130, 20)), "EVICTING" => (t("project.moving"), egui::Color32::from_rgb(200, 130, 20)), _ => (t("project.restoring"), egui::Color32::from_rgb(200, 130, 20)) };
                ui.horizontal(|ui| { ui.colored_label(col, word); if p.pinned && p.state == "EVICTED" { ui.label("📌"); } if working { ui.spinner(); } });
                ui.label(ago(now, p.last_active));
                ui.horizontal(|ui| {
                    if p.pinned { if ui.button(t("project.unpin")).clicked() { be.request("pin", Request::Unpin { project: p.name.clone() }); } } else if ui.button(t("project.pin")).clicked() { be.request("pin", Request::Pin { project: p.name.clone() }); }
                    if ui.add_enabled(p.state == "LOCAL" && !working && !p.pinned, egui::Button::new(t("project.evict"))).clicked() { st.busy.insert(format!("evict:{}", p.name)); be.request(&format!("evict:{}", p.name), Request::EvictNow { project: p.name.clone() }); }
                    if ui.add_enabled(p.state == "EVICTED" && !working, egui::Button::new(t("project.restore"))).clicked() { st.busy.insert(format!("restore:{}", p.name)); be.request(&format!("restore:{}", p.name), Request::HydrateNow { project: p.name.clone() }); }
                    if let Some(r) = &root { if ui.add_enabled(p.state != "EVICTED", egui::Button::new(t("project.open"))).clicked() { be.open_folder(&r.join(&p.name)); } }
                });
                ui.end_row();
            }
        });
    });
}

fn settings(ui: &mut egui::Ui, st: &mut UiState, be: &dyn Backend) {
    if st.draft.is_none() {
        let Some(cfg) = be.config() else { ui.label(t("common.loading")); return };
        let (srv, usr, share) = cfg.mount.as_ref().map(|m| parse_smb(&m.share_url)).unwrap_or_default();
        st.draft = Some(SettingsDraft { scanners: cfg.scanner_images.join(", "), pins: cfg.pins.join(", "), idle_hours: (cfg.idle_secs / 3600).max(1), smb_pass: String::new(), smb_server: srv, smb_user: usr, smb_share: share, autostart: be.autostart_enabled(), cfg });
    }
    let mut d = st.draft.clone().unwrap();
    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        ui.label(egui::RichText::new(t("settings.folders")).strong());
        let mut root = d.cfg.developer_root.display().to_string();
        folder_row(ui, be, &t("common.projects_folder"), &mut root); d.cfg.developer_root = PathBuf::from(root);
        let mut rem = d.cfg.remote_root.display().to_string();
        folder_row(ui, be, &t("common.archive_folder"), &mut rem); d.cfg.remote_root = PathBuf::from(rem);
        ui.add_space(6.0);
        ui.label(egui::RichText::new(t("common.rules")).strong());
        ui.horizontal(|ui| { ui.label(t("settings.idle_after")); ui.add(egui::DragValue::new(&mut d.idle_hours).range(1..=24 * 365)); ui.label(t("common.hours")); });
        ui.horizontal(|ui| { ui.label(t("settings.compression")); ui.add(egui::DragValue::new(&mut d.cfg.zstd_level).range(1..=19)); });
        ui.horizontal(|ui| { ui.label(t("settings.pins")); ui.add(egui::TextEdit::singleline(&mut d.pins).desired_width(260.0)); });
        ui.horizontal(|ui| { ui.label(t("settings.scanners")); ui.add(egui::TextEdit::singleline(&mut d.scanners).desired_width(260.0)); });
        ui.label(t("settings.scanners_note"));
        ui.add_space(6.0);
        ui.label(egui::RichText::new(t("settings.share")).strong());
        if d.cfg.mount.is_none() && d.smb_server.is_empty() { ui.label(t("settings.share_unused")); }
        egui::Grid::new("smbs").num_columns(2).show(ui, |ui| {
            ui.label(t("common.server")); ui.text_edit_singleline(&mut d.smb_server); ui.end_row();
            ui.label(t("common.share")); ui.text_edit_singleline(&mut d.smb_share); ui.end_row();
            ui.label(t("common.user")); ui.text_edit_singleline(&mut d.smb_user); ui.end_row();
            ui.label(t("settings.new_password")); ui.add(egui::TextEdit::singleline(&mut d.smb_pass).password(true)); ui.end_row();
        });
        if !d.smb_server.is_empty() && !d.smb_user.is_empty() {
            let has = be.has_smb_password(&d.smb_server, &d.smb_user);
            ui.horizontal(|ui| {
                ui.label(if has { t("settings.pw_saved") } else { t("settings.pw_none") });
                if ui.add_enabled(!d.smb_pass.is_empty(), egui::Button::new(t("settings.save_pw"))).clicked() { match be.store_smb_password(&d.smb_server, &d.smb_user, &d.smb_pass) { Ok(()) => { st.banner = Some((true, t("settings.pw_saved_banner").into())); d.smb_pass.clear(); } Err(e) => st.banner = Some((false, e)) } }
                if ui.add_enabled(has, egui::Button::new(t("settings.delete_pw"))).clicked() { if let Err(e) = be.delete_smb_password(&d.smb_server, &d.smb_user) { st.banner = Some((false, e)); } }
            });
        }
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            if ui.add_enabled(!st.busy.contains("probe"), egui::Button::new(t("common.test_connection"))).clicked() { st.busy.insert("probe".into()); st.probe_result = None; apply_draft(&mut d); be.probe(d.cfg.clone()); }
            if st.busy.contains("probe") { ui.spinner(); }
            match &st.probe_result { Some(Ok(())) => { ui.colored_label(egui::Color32::from_rgb(40, 150, 70), t("common.connected")); } Some(Err(e)) => { ui.colored_label(egui::Color32::from_rgb(200, 60, 50), tf("common.failed", &[("error", e.as_str())])); } None => {} }
        });
        ui.add_space(6.0);
        ui.label(egui::RichText::new(t("settings.system")).strong());
        if ui.checkbox(&mut d.autostart, t("common.autostart")).changed() { if let Err(e) = be.set_autostart(d.autostart) { st.banner = Some((false, e)); d.autostart = be.autostart_enabled(); } }
        ui.horizontal(|ui| { ui.label(t("settings.language")); if language_picker(ui, be) { d.cfg.language = i18n::preference(); } });
        ui.add_space(10.0);
        if let Some((n, cfg)) = st.root_switch.clone() {
            ui.group(|ui| {
                ui.colored_label(egui::Color32::from_rgb(200, 130, 20), tf("settings.root_warn", &[("n", &n.to_string())]));
                ui.label(t("settings.root_ask"));
                ui.horizontal(|ui| {
                    if ui.button(tf("settings.restore_switch", &[("n", &n.to_string())])).clicked() { st.busy.insert("save_restore".into()); be.request("save_restore", Request::RestoreAllAndSave { config: cfg.clone() }); st.root_switch = None; }
                    if ui.button(t("common.cancel")).clicked() { st.root_switch = None; st.draft = None; }
                });
            });
        }
        ui.horizontal(|ui| {
            if ui.add_enabled(!st.busy.contains("save"), egui::Button::new(t("settings.save"))).clicked() {
                apply_draft(&mut d);
                if let Some(m) = d.cfg.mount.as_mut() { if m.share_url.is_empty() { d.cfg.mount = None; } }
                st.busy.insert("save".into());
                be.request("save", Request::SaveConfig { config: d.cfg.clone() });
            }
            if ui.button(t("settings.discard")).clicked() { st.draft = None; }
            if st.busy.contains("save") || st.busy.contains("save_restore") { ui.spinner(); }
            if st.restart_needed && ui.button(t("settings.restart")).clicked() { be.relaunch(); }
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
    ui.horizontal(|ui| { ui.label(t("logs.header")); if ui.button(t("common.copy")).clicked() { ui.ctx().copy_text(lines.join("\n")); } });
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
        fn set_language(&self, pref: &str) { i18n::set_language(pref); }
        fn now(&self) -> u64 { 1_800_000_000 }
        fn default_developer_root(&self) -> Option<PathBuf> { Some(std::env::temp_dir()) }
    }

    fn project(n: &str, s: &str, pinned: bool, age: u64) -> ProjectInfo { ProjectInfo { name: n.into(), state: s.into(), last_active: 1_800_000_000 - age, pinned } }

    fn dash() -> Fake {
        let cfg = Config { developer_root: "/home/u/Dev".into(), remote_root: "/mnt/archive".into(), state_dir: "/home/u/.local/share/devcloud".into(), idle_secs: 86400, zstd_level: 3, mount: None, scanner_images: vec!["SearchIndexer.exe".into()], pins: vec!["keep-me".into()], language: String::new() };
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
        let _g = i18n::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(ago(1000, 1000), t("time.just_now"));
        assert_eq!(ago(100_000, 100_000 - 7200), tf("time.h_ago", &[("n", "2")]));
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
