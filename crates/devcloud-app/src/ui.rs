//! The whole UI as plain egui code over a `Backend`, so it renders the same in the window, in tests and in screenshots.
use crate::i18n::{self, t, tf};
use crate::share::{self, Os};
use devcloud_core::mount::BrowseMount;
use crate::theme;
use devcloud_core::config::Config;
use devcloud_core::control::Request;
use devcloud_core::core::{DaemonState, Snapshot};
use devcloud_core::events::{Event, LogEntry};
use std::path::{Path, PathBuf};

/// Result of an async backend job; `label` says which job (probe, setup, save, evict:<project>, ...).
pub struct Notice { pub label: String, pub ok: bool, pub code: Option<String>, pub message: String, /** only for the SMB share jobs */ pub share: Option<ShareReply> }

/// (server, user, typed password) a share job was asked for: an answer for anything else is stale.
pub type ShareQuery = (String, String, String);
pub struct ShareReply { pub query: ShareQuery, pub got: ShareGot }
pub enum ShareGot { List(Vec<String>), Root(BrowseMount), Failed }

pub trait Backend {
    /// true once a config.toml exists and the engine runs (or is starting); false = show the setup wizard.
    fn configured(&self) -> bool;
    fn snapshot(&self) -> Option<Snapshot>;
    fn config(&self) -> Option<Config>;
    fn logs(&self) -> Vec<LogEntry>;
    /// (error code, detail) when the engine could not start from an existing config.
    fn startup_error(&self) -> Option<(String, String)>;
    /// Runs on a worker thread; the answer comes back through take_notices().
    fn request(&self, label: &str, req: Request);
    fn probe(&self, cfg: Config);
    /// Wizard finish: save config.toml, store the SMB password in the OS secret store, start the engine.
    fn finish_setup(&self, cfg: Config, smb_password: Option<String>);
    fn take_notices(&self) -> Vec<Notice>;
    /// SMB share list, on a worker thread.
    fn list_shares(&self, query: ShareQuery);
    /// Makes the share readable for the folder picker, on a worker thread.
    fn browse_share(&self, query: ShareQuery, share: String, mount_point: String);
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
/// The share list / folder browse under the SMB fields (the wizard's or Settings').
#[derive(Default)]
struct Shares {
    /// What the list and status belong to; editing server, user or password drops them.
    key: ShareQuery,
    list: Option<Vec<String>>,
    status: Option<Msg>,
    /// The running job: (asked from the wizard, share field when asked).
    pending: Option<(bool, String)>,
}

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
    probe: Option<Result<(), Msg>>,
    probing: bool,
    starting: bool,
    error: Option<Msg>,
}

pub struct UiState {
    tab: Tab,
    sort: Sort,
    filter: String,
    wiz: Wizard,
    draft: Option<SettingsDraft>,
    shares: Shares,
    banner: Option<(bool, Msg)>,
    root_switch: Option<(usize, Config)>,
    restart_needed: bool,
    busy: std::collections::HashSet<String>,
    probe_result: Option<Result<(), Msg>>,
    /// egui time until which "Copied" is shown next to the log's Copy button.
    copied_until: f64,
    /// Height of the wizard's test strip + Back/Next as drawn last frame; the form above gets the rest.
    foot_h: f32,
    /// The widget that had keyboard focus last frame (the scroll areas follow focus when it moves).
    focus_seen: FocusSeen,
    /// A keyboard step change left no focus: the next frame hands it to the first usable widget of the new step.
    focus_pending: bool,
    /// Project whose Pin button takes the focus back after its clicked Evict/Restore button went disabled.
    refocus: Option<String>,
    /// A test result that arrived and was not yet drawn as a live region: only a changed result is spoken, not a stored one on every revisit (macOS, R8-L2).
    probe_fresh: bool,
    /// Whether the app was configured when last drawn: Start flips it and the next screen gets keyboard focus (R8-L4).
    was_configured: Option<bool>,
    /// egui time until which the hidden live note says "selected": Orca speaks it after Space but not after Enter (R8-L3).
    pick_note_until: f64,
    /// F6: the grid's needed width, keyed by what it was measured from (rows, labels, language, font sizes, scale).
    grid_cache: Option<(u64, f32)>,
    /// F10: the localized log lines, keyed by (entry count, newest timestamp, language).
    log_cache: Option<((usize, u64, String), Vec<(String, String)>)>,
}

/// A message kept un-localized, so it follows a live language switch.
#[derive(Clone, PartialEq, Debug)]
enum Msg { Key(&'static str), Fmt(&'static str, String), Coded(Option<String>, String), Raw(String) }
impl Msg {
    fn coded(n: &Notice) -> Msg { Msg::Coded(n.code.clone(), n.message.clone()) }
    fn text(&self) -> String {
        match self {
            Msg::Key(k) => t(k).to_string(),
            Msg::Fmt(k, e) => tf(k, &[("error", e)]),
            Msg::Coded(Some(c), m) if c != "error" || !m.is_empty() => localize(c, m),
            Msg::Coded(_, m) | Msg::Raw(m) => m.clone(),
        }
    }
}

#[derive(Clone)]
struct SettingsDraft { cfg: Config, scanners: String, pins: String, idle_hours: u64, /** idle_hours as loaded: apply_draft keeps idle_secs unless the user changed it (a 30 min setting is not rounded) */ idle_hours0: u64, /** (server, user) -> saved? asked once per key, not per frame */ pw_state: Option<((String, String), bool)>, smb_pass: String, smb_server: String, smb_user: String, smb_share: String, smb_mount: String, autostart: bool }

impl UiState {
    /// The language picker lists every language by its own name, so its scripts need fonts while it is on screen.
    pub fn wants_all_scripts(&self, configured: bool) -> bool {
        // the picker (every wizard step, Settings) lists languages in their own scripts; logs and error text can carry OS text in any script
        let os_text = self.banner.is_some() || self.wiz.error.is_some() || matches!(self.wiz.probe, Some(Err(_))) || matches!(self.probe_result, Some(Err(_)));
        // share names and tool errors are in whatever script the server uses
        !configured || self.tab != Tab::Dashboard || os_text || self.shares.list.is_some() || self.shares.status.is_some()
    }

    pub fn new() -> Self {
        Self { tab: Tab::Dashboard, sort: Sort::Name, filter: String::new(), wiz: Wizard { idle_hours: 24, zstd: 3, autostart: true, ..Default::default() }, draft: None, shares: Shares::default(), banner: None, root_switch: None, restart_needed: false, busy: Default::default(), probe_result: None, copied_until: 0.0, foot_h: 76.0, focus_seen: FocusSeen::default(), focus_pending: true, refocus: None, probe_fresh: false, was_configured: None, pick_note_until: 0.0, grid_cache: None, log_cache: None }
    }
}

/// "System default" first, then every language by its native name. Returns true when the choice changed.
fn language_picker(ui: &mut egui::Ui, be: &dyn Backend, label: egui::Id) -> bool {
    let pref = i18n::preference();
    let shown = if pref.is_empty() { t("settings.language_system") } else { i18n::locales().iter().find(|l| l.0 == pref).map(|l| l.1.to_string()).unwrap_or_default() };
    let mut pick: Option<String> = None;
    let state = egui::Id::new("dc-language-state");
    let r = fixed(ui, "language", |ui| egui::ComboBox::from_id_salt("language").selected_text(shown).height(360.0).show_ui(ui, |ui| {
        // Tab inside the open list scrolls the list, not the page behind it
        let mut seen = ui.data(|d| d.get_temp::<FocusSeen>(state)).unwrap_or_default();
        follow_focus(ui, &mut seen);
        ui.data_mut(|d| d.insert_temp(state, seen));
        // ui.close(): a pick by keyboard (Enter / Space) does not close the list by itself, only a pointer click does
        // a list that just opened puts the focus on the chosen language, not on its container: Orca drops a container that appears with the focus on it (RC9 K12)
        // the list node must exist for a frame before it takes the focus: Orca drops the focus event of a node that appears with it (RC10 M2)
        let age = ui.data(|d| d.get_temp::<u8>(state.with("age"))).unwrap_or(0);
        let opened = age == 2;
        // a fresh node id per opening: Orca keeps a vanished node as defunct and ignores a later node under the same id
        let opens = { let k = state.with("opens"); let n = ui.data(|d| d.get_temp::<u32>(k)).unwrap_or(0) + (age == 0) as u32; ui.data_mut(|d| d.insert_temp(k, n)); n };
        ui.push_id(opens, |ui| {
        let r = ui.selectable_label(pref.is_empty(), t("settings.language_system"));
        if opened && pref.is_empty() { r.request_focus(); }
        if r.clicked() { pick = Some(String::new()); ui.close(); }
        for (id, name) in i18n::locales() { let r = ui.selectable_label(pref == id, name); if opened && pref == id { r.request_focus(); } if r.clicked() { pick = Some(id.to_string()); ui.close(); } }
        });
    }));
    let combo = r.response.labelled_by(label);
    // the open list is a focusable container: it is the first Tab stop and needs the picker's name (R7-4)
    if r.inner.is_some() { ui.ctx().accesskit_node_builder(combo.id.with("popup").with("move"), |b| b.set_label(t("settings.language"))); }
    // the page scrolled under the open list: it would hang detached from its picker, so it closes
    let (ykey, y) = (state.with("y"), combo.rect.min.y);
    let last_y = ui.data(|d| d.get_temp::<f32>(ykey));
    ui.data_mut(|d| d.insert_temp(ykey, y));
    if r.inner.is_some() && last_y.is_some_and(|l| (l - y).abs() > 0.5) { egui::Popup::close_id(ui.ctx(), combo.id.with("popup")); }
    // Esc closes the list and leaves no focus: give it back to the picker
    let key = state.with("open");
    let was_open = ui.data(|d| d.get_temp::<bool>(key)).unwrap_or(false);
    ui.data_mut(|d| d.insert_temp(key, r.inner.is_some()));
    let age_key = state.with("age");
    let age = ui.data(|d| d.get_temp::<u8>(age_key)).unwrap_or(0);
    if r.inner.is_some() && age < 3 { ui.ctx().request_repaint(); } // the list takes the focus on its second frame
    ui.data_mut(|d| d.insert_temp(age_key, if r.inner.is_some() { (age + 1).min(3) } else { 0 }));
    // A pick closes the list one frame later, and the picked item still counts as focused then: remember the pick and hand focus back once it is closed (R7-3)
    let pk = state.with("picked");
    if pick.is_some() { ui.data_mut(|d| d.insert_temp(pk, true)); }
    let picked = ui.data(|d| d.get_temp::<bool>(pk)).unwrap_or(false);
    // Esc closes the list in this very frame: the picker takes the focus now, so it never passes through the window root (RC11 N3)
    if r.inner.is_some() && ui.input(|i| i.key_pressed(egui::Key::Escape)) { combo.request_focus(); }
    if r.inner.is_none() {
        if picked { ui.data_mut(|d| d.insert_temp(pk, false)); combo.request_focus(); }
        else if was_open && (ui.memory(|m| m.focused()).is_none() || ui.input(|i| i.key_pressed(egui::Key::Escape))) { combo.request_focus(); }
    }
    match pick { Some(p) if p != pref => { be.set_language(&p); true } _ => false }
}

/// The visible "Language" label and its picker as one unit, so the picker has an accessible name.
fn language_row(ui: &mut egui::Ui, be: &dyn Backend) -> bool { ui.horizontal(|ui| { let l = fixed(ui, "language-label", |ui| ui.label(theme::secondary(t("settings.language")))); language_picker(ui, be, l.id) }).inner }

/// A localized sentence for an error code (see devcloud_core::Error::code); unknown codes keep their detail.
pub fn localize(code: &str, detail: &str) -> String {
    let d = [("detail", detail)];
    match code {
        "roots_required" => t("err.roots_required"), "root_is_home" => t("err.root_is_home"), "roots_overlap" => t("err.roots_overlap"), "idle_zero" => t("err.idle_zero"), "zstd_range" => t("err.zstd_range"),
        "archive_empty" => t("err.archive_empty"), "archive_missing" => t("err.archive_missing"), "mountpoint_required" => t("err.mountpoint_required"), "share_url_invalid" => t("err.share_url_invalid"),
        "fuse_missing" => t("err.fuse_missing"), "changed" => t("err.changed"), "not_local" => t("err.not_local"), "socket_path" => t("err.socket_path"), "local_network" => tf("err.local_network", &[("detail", &if detail.is_empty() { String::new() } else { format!(" ({detail})") })]), "state" => tf("err.state", &d), "config" => tf("err.config", &d), "db" => tf("err.db", &d), "json" => tf("err.json", &d),
        "remote_unreachable" => tf("err.remote_unreachable", &d), "io" => tf("err.io", &d), "checksum" => tf("err.checksum", &d), "unsafe" => t("err.unsafe"), "archive_changed" => t("err.archive_changed"), "secret_store" => t("err.secret_store"),
        _ => tf("err.generic", &d),
    }
}


fn state_word(s: &str) -> String {
    match s { "LOCAL" => t("project.local"), "MIRRORING" => t("project.archiving"), "EVICTING" => t("project.moving"), "EVICTED" => t("project.on_archive"), "HYDRATING" => t("project.restoring"), other => other.to_string() }
}

/// One readable log line as (local time, event in the current language).
fn log_parts(e: &LogEntry) -> (String, String) {
    let what = match &e.event {
        Event::ProjectStateChanged { project, state, trigger } => {
            let line = tf("log.state_changed", &[("project", project), ("state", &state_word(state))]);
            match trigger { Some(tr) => format!("{line} ({tr})"), None => line }
        }
        Event::Error { project, message, code } if code == "recovered" => tf("log.recovered", &[("project", project), ("folder", message)]),
        Event::Error { project, message, code } if code == "recovered_changed" => tf("log.recovered_changed", &[("project", project), ("folder", message)]),
        Event::Error { project, message, code } if code == "recovered_partial" => tf("log.recovered_partial", &[("project", project), ("folder", message)]),
        Event::Error { project, message, code } if project.is_empty() => localize(code, message),
        Event::Error { project, message, code } => tf("log.error", &[("project", project), ("error", &localize(code, message))]),
        Event::ConfigUpdated => t("log.config_updated"),
        Event::PausedChanged { paused } => t(if *paused { "log.paused" } else { "log.resumed" }),
        Event::ShowDashboard => t("log.dashboard"),
    };
    (crate::localtime::stamp(e.ts), what)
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
    theme::apply(ui.ctx());
    ui.ctx().accesskit_node_builder(egui::accesskit_root_id(), |b| { b.set_label(t("app.name")); b.set_description(t("app.name")); }); // label alone does not reach macOS: AXDescription too; the window node is what holds the focus when nothing else does: never unnamed (RC9 K10)
    // focus moved: draw the next frame at once, where follow_focus brings the focused control into view; egui draws nothing without input, so the view
    // used to stay one control behind until the next key (RC13 F2)
    { let (k, now) = (egui::Id::new("dc-last-focus"), ui.memory(|m| m.focused())); if ui.data(|d| d.get_temp::<Option<egui::Id>>(k)) != Some(now) { ui.ctx().request_repaint(); ui.data_mut(|d| d.insert_temp(k, now)); } }
    for n in be.take_notices() { absorb(st, be, n); }
    let configured = be.configured();
    // a focus hand-off needs one more frame, and egui draws nothing without input: ask for the next frames so focus never waits on the next key (RC11 N3)
    { let k = egui::Id::new("dc-fp-frames"); let n = ui.data(|d| d.get_temp::<u8>(k)).unwrap_or(0); if st.focus_pending { if n < 6 { ui.ctx().request_repaint(); } ui.data_mut(|d| d.insert_temp(k, n.saturating_add(1))); } else { ui.data_mut(|d| d.insert_temp(k, 0u8)); } }
    // Start hands the keyboard to the first control of the main screen (R8-L4)
    if st.was_configured == Some(false) && configured { st.focus_pending = true; }
    // the first-run window is the user's own launch: make it the key window on its first frame, so the first control has the focus from the start (RC13 O4)
    if st.was_configured.is_none() && !configured { ui.ctx().send_viewport_cmd(egui::ViewportCommand::Focus); }
    st.was_configured = Some(configured);
    if configured { main_header(ui, st, be); } else { wizard_chrome(ui, st, be); }
    egui::CentralPanel::default().frame(egui::Frame::new().fill(theme::BG).inner_margin(egui::Margin::same(24))).show_inside(ui, |ui| {
        if let Some((good, m)) = st.banner.clone() {
            let m = m.text();
            // text wraps inside the card, Dismiss sits under it: a long message never widens the page
            // fixed(): a fresh id after each Dismiss, so Orca does not keep the earlier banner node as defunct and ignore the next one (RC11 N2)
            fixed(ui, "banner", |ui| theme::card(ui, |ui| { let go = live_gate(ui.ctx(), "banner"); /* held: empty, so the text appearing later is the announced change */ let r = ui.colored_label(if good { theme::GREEN } else { theme::RED }, if go { m.as_str() } else { "" }); if go { announce(r); } if fixed(ui, "banner-dismiss", |ui| ui.small_button(t("common.dismiss"))).clicked() { st.banner = None; } }));
        }
        if !configured { wizard(ui, st, be); } else { match st.tab { Tab::Dashboard => dashboard(ui, st, be), Tab::Settings => settings(ui, st, be), Tab::Logs => logs(ui, st, be) } }
    });
    pick_note(ui, st);
}

fn absorb(st: &mut UiState, be: &dyn Backend, mut n: Notice) {
    if let Some(r) = n.share.take() { return share_reply(st, be, r, &n); }
    st.busy.remove(&n.label);
    // a failed engine start is already on the Dashboard card and in the tray: the same sentence in a banner would show it twice (RC11 N4)
    if !n.ok && n.label != "setup" && be.startup_error().is_some_and(|(c, d)| n.code.as_deref() == Some(c.as_str()) && d == n.message) { return; }
    match n.label.as_str() {
        "probe" => { let r = if n.ok { Ok(()) } else { Err(Msg::coded(&n)) }; st.wiz.probing = false; st.wiz.probe = Some(r.clone()); st.probe_result = Some(r); st.probe_fresh = true; }
        "setup" => { st.wiz.starting = false; if !n.ok { st.wiz.error = Some(Msg::coded(&n)); } else if let Some(e) = st.wiz.error.take() { st.banner = Some((false, e)); } } // a failed autostart is shown on the Dashboard once setup succeeded (RC10 M3)
        "save" | "save_restore" => {
            if n.ok { st.root_switch = None; st.draft = None; st.restart_needed = n.message.contains("\"restart_required\":true"); st.banner = Some((true, Msg::Key(if st.restart_needed { "settings.saved_restart" } else { "settings.saved" }))); }
            else if n.code.as_deref() == Some("evicted_projects_exist") {
                let count = n.message.parse::<usize>().unwrap_or(0);
                if let Some(d) = st.draft.as_ref() { st.root_switch = Some((count, d.cfg.clone())); }
            } else { st.banner = Some((false, Msg::coded(&n))); }
        }
        _ => { if !n.ok { st.banner = Some((false, Msg::coded(&n))); } }
    }
    let _ = be;
}

fn share_reply(st: &mut UiState, be: &dyn Backend, r: ShareReply, n: &Notice) {
    // a stale answer is dropped, and with it any mount made for it
    if r.query != st.shares.key { return; }
    let Some((wiz, asked)) = st.shares.pending.take() else { return };
    match r.got {
        ShareGot::Failed => st.shares.status = Some(Msg::coded(n)),
        ShareGot::List(v) => { st.shares.status = v.is_empty().then_some(Msg::Key("common.share_none")); st.shares.list = Some(v); }
        ShareGot::Root(m) => {
            st.shares.status = None;
            // the screen that asked must still be there, with the same share typed
            let target = if wiz { (!be.configured()).then_some(&mut st.wiz.smb_share) } else { (st.tab == Tab::Settings).then(|| st.draft.as_mut()).flatten().map(|d| &mut d.smb_share) };
            let Some(target) = target.filter(|t| t.trim() == asked) else { return };
            let Some(picked) = be.pick_folder(Some(&m.root)) else { return };
            match share::inside(&m.root, &picked) {
                Some(sub) => { let (name, _) = share::split_share(&asked); *target = if sub.is_empty() { name } else { format!("{name}/{sub}") }; st.wiz.probe = None; }
                None => st.shares.status = Some(Msg::Key("common.share_outside")),
            }
        }
    }
}

/// Under the "Share and folder" field: fetch the server's share list, pick from it, or browse to a folder inside the share.
#[allow(clippy::too_many_arguments)]
fn share_rows(ui: &mut egui::Ui, sh: &mut Shares, be: &dyn Backend, wiz: bool, server: &str, user: &str, pass: &str, share: &mut String, mount_point: &str) {
    let key: ShareQuery = (server.trim().into(), user.trim().into(), pass.into());
    if sh.key != key { *sh = Shares { key, ..Default::default() }; }
    let p = if wiz { "wiz" } else { "set" };
    ui.horizontal_wrapped(|ui| {
        // like Test connection: stays enabled while a job runs (keeps the focus), a click then does nothing
        if fixed(ui, (p, "share-fetch"), |ui| theme::plain(ui, &t("common.share_fetch"), !sh.key.0.is_empty())).clicked() && sh.pending.is_none() {
            (sh.list, sh.status, sh.pending) = (None, None, Some((wiz, share.trim().into())));
            be.list_shares(sh.key.clone());
        }
        if fixed(ui, (p, "share-browse"), |ui| theme::plain(ui, &t("common.share_browse"), !sh.key.0.is_empty() && !share.trim().is_empty())).clicked() && sh.pending.is_none() {
            (sh.status, sh.pending) = (None, Some((wiz, share.trim().into())));
            be.browse_share(sh.key.clone(), share::split_share(share).0, mount_point.to_string());
        }
        if sh.pending.is_some() { fixed(ui, (p, "share-spin"), |ui| theme::spinner(ui)); }
    });
    if let Some(list) = sh.list.as_ref().filter(|l| !l.is_empty()) {
        let l = ui.label(theme::secondary(t("common.share_list")));
        let current = share::split_share(share).0;
        let r = fixed(ui, (p, "share-list"), |ui| egui::ComboBox::from_id_salt("share-list").selected_text(current.as_str()).show_ui(ui, |ui| {
            for name in list { if ui.selectable_label(*name == current, name).clicked() { *share = name.clone(); } }
        }));
        r.response.labelled_by(l.id);
    }
    let status = if sh.pending.is_some() { Some((t("common.share_loading").to_string(), theme::TEXT2)) } else { sh.status.as_ref().map(|m| (m.text(), theme::RED)) };
    if let Some((text, col)) = status {
        fixed(ui, (p, "share-status"), |ui| { let go = live_gate(ui.ctx(), "share-status"); let r = ui.colored_label(col, if go { text } else { String::new() }); if go { announce(r); } });
    }
}

// ---------------------------------------------------------------- wizard

fn folder_row(ui: &mut egui::Ui, be: &dyn Backend, key: &str, label: &str, value: &mut String) -> egui::Response {
    let l = ui.label(theme::secondary(label));
    ui.horizontal(|ui| {
        let browse = t("common.browse");
        // the button is as wide as its word needs (German "Durchsuchen…" is wider than a fixed 130 px)
        let bw = ui.painter().layout_no_wrap(browse.clone(), egui::TextStyle::Button.resolve(ui.style()), egui::Color32::WHITE).size().x + 2.0 * ui.spacing().button_padding.x + ui.spacing().item_spacing.x + 4.0;
        let w = (ui.available_width() - bw).max(120.0);
        let id = text_id(ui.ctx(), key);
        accept_set_value(ui, id, value);
        let edit = ui.add(egui::TextEdit::singleline(value).id(id).desired_width(w).margin(egui::Margin::symmetric(8, 6))).labelled_by(l.id);
        offer_set_value(ui, id);
        if fixed(ui, (key, "browse"), |ui| ui.button(browse)).clicked() { if let Some(p) = be.pick_folder(Some(Path::new(value.as_str()))) { *value = p.display().to_string(); } }
        edit
    }).inner
}

/// A labelled single-line field.
fn field(ui: &mut egui::Ui, key: &str, label: String, value: &mut String, password: bool) {
    let l = ui.label(theme::secondary(label));
    let id = text_id(ui.ctx(), key);
    accept_set_value(ui, id, value);
    ui.add(egui::TextEdit::singleline(value).id(id).password(password).desired_width(f32::INFINITY).margin(egui::Margin::symmetric(8, 6))).labelled_by(l.id);
    offer_set_value(ui, id);
}

/// Voice Control and dictation set a text field through the AccessKit SetValue / ReplaceSelectedText actions, which egui's TextEdit ignores (RC9 K11).
fn accept_set_value(ui: &egui::Ui, id: egui::Id, value: &mut String) {
    use egui::accesskit::{Action, ActionData};
    let text = |a: Action| ui.input(|i| i.accesskit_action_requests(id, a).filter_map(|r| if let Some(ActionData::Value(v)) = &r.data { Some(v.to_string()) } else { None }).collect::<Vec<_>>());
    if let Some(v) = text(Action::SetValue).pop() { *value = v; }
    for v in text(Action::ReplaceSelectedText) { ui.memory_mut(|m| m.request_focus(id)); ui.input_mut(|i| i.events.push(egui::Event::Text(v))); }
}

/// Advertises the actions `accept_set_value` handles, so the platform reader offers them.
fn offer_set_value(ui: &egui::Ui, id: egui::Id) {
    ui.ctx().accesskit_node_builder(id, |b| { b.add_action(egui::accesskit::Action::SetValue); b.add_action(egui::accesskit::Action::ReplaceSelectedText); });
}

/// Everything that names the archive destination; a probe result is stale once any of it changes.
fn wizard_dest(w: &Wizard) -> (bool, String, String, String, String, String, String) { (w.dest_smb, w.remote.clone(), w.smb_server.clone(), w.smb_share.clone(), w.smb_user.clone(), w.smb_pass.clone(), w.mount_point.clone()) }

fn wizard_dest_filled(w: &Wizard) -> bool {
    if w.dest_smb { !w.smb_server.trim().is_empty() && !w.smb_share.trim().is_empty() && !w.smb_user.trim().is_empty() && (Os::current() != Os::Mac || !w.mount_point.trim().is_empty()) } else { !w.remote.trim().is_empty() }
}

fn wizard_ready(st: &UiState) -> bool {
    match st.wiz.step { 1 => root_problem(&st.wiz.root).is_none() && !st.wiz.root.trim().is_empty(), 2 => matches!(st.wiz.probe, Some(Ok(()))), _ => true }
}

/// Header (icon, title, language), 4-step progress bar and the pinned footer with Back / Next.
fn wizard_chrome(ui: &mut egui::Ui, st: &mut UiState, be: &dyn Backend) {
    egui::Panel::top("wiz-head").frame(egui::Frame::new().fill(theme::PANEL).inner_margin(egui::Margin::symmetric(24, 14))).show_inside(ui, |ui| {
        // title, then the "Language" label and its picker in reading order (a right-to-left row would reverse them for screen readers)
        ui.horizontal_wrapped(|ui| { ui.add(theme::app_icon(ui.ctx(), 28.0)); ui.label(egui::RichText::new(t("wizard.title")).size(22.0).strong()); ui.add_space(24.0); language_row(ui, be); });
        ui.horizontal(|ui| {
            let w = ((ui.available_width() - 150.0 - 3.0 * ui.spacing().item_spacing.x) / 4.0).max(20.0);
            for i in 0..4 {
                let (r, _) = ui.allocate_exact_size(egui::vec2(w, 6.0), egui::Sense::hover());
                ui.painter().rect_filled(r, 3.0, if i <= st.wiz.step { theme::BLUE } else { theme::CARD_BORDER });
            }
            // a live region with a stable id: when Return on Next changes the step but focus stays on Next, the new "Step n of 4" is spoken (RC13 R3)
            let r = fixed(ui, "wiz-step", |ui| ui.label(theme::secondary(tf("wizard.step", &[("n", &(st.wiz.step + 1).to_string()), ("total", "4")]))));
            announce(r);
        });
    });
}

/// Back / Next, drawn after the form so the Tab order follows the screen: form fields, then the test, then Back / Next.
fn wizard_footer(ui: &mut egui::Ui, st: &mut UiState, be: &dyn Backend) {
    ui.horizontal(|ui| {
        // fixed ids: the focused Back / Next / Start keeps its focus when the other widgets come and go
        let mut back_clicked = false; // Back may vanish with the focus: the primary button takes it in this same frame
        if st.wiz.step > 0 {
            let r = fixed(ui, "wiz-back", |ui| theme::button(ui, &t("common.back"), egui::vec2(104.0, 44.0), true));
            if r.clicked() { st.focus_pending = true; st.wiz.step -= 1; back_clicked = true; }
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if st.wiz.step < 3 {
                let r = fixed(ui, "wiz-primary", |ui| theme::primary(ui, &t("common.next"), egui::vec2(150.0, 44.0), wizard_ready(st)));
                // keyboard step change that left no focus (the old button went away or is disabled here): continue at Next
                if st.focus_pending && wizard_ready(st) && (back_clicked || ui.memory(|m| m.focused()).is_none()) { r.request_focus(); st.focus_pending = false; }
                if r.clicked() { st.focus_pending = true; st.wiz.step += 1; ui.memory_mut(|m| m.surrender_focus(r.id)); ui.ctx().request_discard("wizard step changed"); } // run the pass again at once: the new step is drawn and its first control focused before the frame is shown, so no frame has no focus (RC13 O4)
            } else {
                let r = fixed(ui, "wiz-primary", |ui| theme::primary(ui, &t("wizard.start"), egui::vec2(190.0, 44.0), !st.wiz.starting));
                if st.focus_pending && ui.memory(|m| m.focused()).is_none() { r.request_focus(); st.focus_pending = false; }
                if r.clicked() {
                    st.wiz.starting = true; st.wiz.error = None;
                    let cfg = wizard_config(&st.wiz, be);
                    let pw = (st.wiz.dest_smb && !st.wiz.smb_pass.is_empty()).then(|| st.wiz.smb_pass.clone());
                    if be.autostart_enabled() != st.wiz.autostart { if let Err(e) = be.set_autostart(st.wiz.autostart) { st.wiz.error = Some(Msg::Fmt("wizard.autostart_error", e)); } }
                    be.finish_setup(cfg, pw);
                    st.wiz.smb_pass.clear();
                }
                if st.wiz.starting { fixed(ui, "wiz-start-spin", |ui| theme::spinner(ui)); }
            }
        });
    });
}

/// The destination test: button, spinner and its answer, always on screen below the form. Only the OUTCOME (and the hint why Next is off)
/// is a live region; "checking" is plain text, because the result lands within milliseconds and Orca drops a second announcement inside
/// 0.1 s (RC6 B). The Test button stays outside the capped, scrollable answer so it never scrolls away (RC6 H).
fn wizard_test(ui: &mut egui::Ui, st: &mut UiState, be: &dyn Backend) {
    ui.horizontal(|ui| {
        // stays enabled while probing (a disabled button drops the keyboard focus); a click during a probe does nothing
        if fixed(ui, "wiz-test", |ui| theme::button(ui, &t("common.test_connection"), egui::vec2(150.0, 36.0), wizard_dest_filled(&st.wiz))).clicked() && !st.wiz.probing {
            st.wiz.probe = None;
            // the password goes to the OS secret store first (mounting reads it from there), never into config.toml
            let stored = if st.wiz.dest_smb && !st.wiz.smb_pass.is_empty() { be.store_smb_password(st.wiz.smb_server.trim(), st.wiz.smb_user.trim(), &st.wiz.smb_pass) } else { Ok(()) };
            match stored { Err(_) => { st.wiz.probe = Some(Err(Msg::Key("err.secret_store"))); st.probe_fresh = true; } Ok(()) => { st.wiz.probing = true; be.probe(wizard_config(&st.wiz, be)); } }
        }
        if st.wiz.probing { fixed(ui, "wiz-probe-spin", |ui| theme::spinner(ui)); }
    });
    // a visible (not floating) scrollbar: a clipped 4th line of a long error must be seen to be scrollable
    ui.scope(|ui| {
        ui.spacing_mut().scroll = egui::style::ScrollStyle::solid();
        egui::ScrollArea::vertical().id_salt("wiz-test").max_height(66.0).auto_shrink([false, true]).show(ui, |ui| {
            if st.wiz.probing { fixed(ui, "wiz-probe-checking", |ui| ui.label(theme::secondary(t("common.checking")))); return; }
            let (text, col) = match &st.wiz.probe {
                Some(Ok(())) => (t("wizard.probe_ok").to_string(), theme::GREEN),
                Some(Err(e)) => (tf("common.failed", &[("error", e.text().as_str())]), theme::RED),
                None => (t("wizard.test_first").to_string(), theme::TEXT2), // why Next is disabled
            };
            let say = st.probe_fresh && live_gate(ui.ctx(), "wiz-probe-status");
            let hold = st.probe_fresh && !say; // held by the gate: empty until it may speak, so the text appearing is the announced change
            if say { st.probe_fresh = false; }
            fixed(ui, "wiz-probe-status", |ui| { let r = ui.label(egui::RichText::new(if hold { String::new() } else { text }).color(col)); if say { announce(r) } else { r } });
        });
    });
}

/// Per key: (pass it was last drawn in, generation). A key that was not drawn in the previous pass starts a new generation.
type Gens = std::collections::HashMap<u64, (u64, u32)>;

/// The generation of `key`: constant while the widget stays on screen (a conditional row elsewhere does not change it, RC5 NEW-1 / N3 / N6),
/// new when it comes back after being absent. Orca keeps a node that vanished as defunct and stays silent on a later node with the same id
/// (RC6 A), so a returning control needs a new id. `update` = false only reads (tests).
fn key_gen(ctx: &egui::Context, key: &impl std::hash::Hash, update: bool) -> u32 {
    let k = egui::Id::new(key).value();
    let now = ctx.cumulative_pass_nr();
    ctx.data_mut(|d| {
        let e = d.get_temp_mut_or_default::<Gens>(egui::Id::new("dc-gens")).entry(k).or_insert((now, 0));
        if update {
            if e.0 + 1 < now { e.1 += 1; }
            e.0 = now;
        }
        e.1
    })
}

/// Runs a widget in a child ui whose id is the explicit `key` plus its generation (global scope). egui's auto ids count the widgets drawn
/// before in the same parent, so a row that appears or disappears above (a note, a spinner, a folder row) shifts every later id and drops
/// keyboard focus or makes a live label a new object. Keys must be unique per screen.
fn fixed<R>(ui: &mut egui::Ui, key: impl std::hash::Hash, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    let g = key_gen(ui.ctx(), &key, true);
    ui.scope_builder(egui::UiBuilder::new().id_salt(("dc", key, g)).global_scope(true), add).inner
}

/// The id of a TextEdit that is not wrapped by `fixed` (same generation rule).
fn text_id(ctx: &egui::Context, key: &str) -> egui::Id { egui::Id::new(("dc-text", key, key_gen(ctx, &key, true))) }

/// Marks a label as a polite live region: a screen reader speaks it when its text changes or it appears.
/// At most one live region may start speaking per 0.2 s: Orca drops the second of two announcements that arrive together, so the later one waits.
/// Returns true when `key` may be spoken now (it keeps true while it stays on screen); otherwise a repaint is scheduled to ask again.
fn live_gate(ctx: &egui::Context, key: &str) -> bool {
    #[derive(Default, Clone)] struct Gate { on: std::collections::HashMap<u64, u64>, last_start: f64, last_key: u64 }
    let (now, t, k) = (ctx.cumulative_pass_nr(), ctx.input(|i| i.time), egui::Id::new(key).value());
    ctx.data_mut(|d| {
        let g = d.get_temp_mut_or_default::<Gate>(egui::Id::new("dc-live-gate"));
        if g.on.get(&k).is_some_and(|p| p + 1 >= now) { g.on.insert(k, now); return true; }
        if t - g.last_start < 0.2 && g.last_start > 0.0 && g.last_key != k { return false; }
        g.last_start = t; g.last_key = k; g.on.insert(k, now); true
    }) || { ctx.request_repaint_after(std::time::Duration::from_millis(250)); false }
}

fn announce(r: egui::Response) -> egui::Response { r.ctx.accesskit_node_builder(r.id, |b| b.set_live(egui::accesskit::Live::Polite)); r }

/// Gives a widget an accessible name that differs from its visible text (e.g. a row button that also says which project).
fn named(r: egui::Response, name: String) -> egui::Response { r.ctx.accesskit_node_builder(r.id, |b| b.set_label(name)); r }

/// A tab button: the Tab role carries "selected" on every platform (a Button role does not on macOS / Windows).
/// Orca speaks "selected" after Space on a tab or radio but stays silent after Enter: an Enter that changed the choice says it through a hidden live note.
fn note_pick(st: &mut UiState, r: &egui::Response, changed: bool) {
    // Linux only: Orca is silent on Enter, while Narrator and VoiceOver already announce the selection event
    if cfg!(target_os = "linux") && changed && r.has_focus() && r.ctx.input(|i| i.key_pressed(egui::Key::Enter)) { let t = r.ctx.input(|i| i.time); st.pick_note_until = t + 1.5; r.ctx.request_repaint_after(std::time::Duration::from_millis(1600)); }
}

/// The hidden live region of `note_pick`: one persistent node, empty except for a moment after an Enter pick.
fn pick_note(ui: &mut egui::Ui, st: &UiState) {
    let on = ui.input(|i| i.time) < st.pick_note_until && live_gate(ui.ctx(), "pick-note");
    let text = if on { t("common.selected").to_string() } else { String::new() };
    egui::Area::new(egui::Id::new("dc-pick-note")).order(egui::Order::Foreground).fixed_pos(egui::Pos2::ZERO).interactable(false).show(ui.ctx(), |ui| { let r = ui.label(egui::RichText::new(text).size(1.0).color(egui::Color32::TRANSPARENT)); if on { announce(r); } }); // never live while empty: an empty announcement is noise
}

fn tab_role(r: egui::Response, on: bool) -> egui::Response { r.ctx.accesskit_node_builder(r.id, |b| { b.set_role(egui::accesskit::Role::Tab); b.set_selected(on); }); r }

/// One choice of a group (the sort order): the RadioButton role carries its on/off state on every platform.
fn choice_role(r: egui::Response, on: bool) -> egui::Response { r.ctx.accesskit_node_builder(r.id, |b| { b.set_role(egui::accesskit::Role::RadioButton); b.set_toggled(if on { egui::accesskit::Toggled::True } else { egui::accesskit::Toggled::False }); }); r }

/// True when a widget lies (partly) outside what its scroll area shows: `interact_rect` is the widget's rect clipped to the visible part.
fn hidden_by_scroll(rect: egui::Rect, interact: egui::Rect) -> bool {
    let shown = rect.intersect(interact);
    !(shown.is_positive() && (shown.size() - rect.size()).abs().max_elem() < 1.0)
}

/// What follow_focus saw last frame: the focused widget, the content origin and the widget's place relative to it.
#[derive(Clone, Copy, Default)]
struct FocusSeen { id: Option<egui::Id>, origin: f32, rel: f32 }

/// Call first inside a scroll area's content: when keyboard focus moved to a widget the area hides, or the focused widget moved inside
/// the content (rows above it came or went, RC6 C) and now lies outside the visible part, scroll it into view. Scrolling by the user does
/// not count: the widget's place is measured relative to the content, which a scroll does not change.
/// One rule for every widget, so no widget has to remember it (chrome outside the area is always fully visible, so it never matches).
fn follow_focus(ui: &egui::Ui, seen: &mut FocusSeen) {
    let now = ui.memory(|m| m.focused());
    let mut next = FocusSeen { id: now, origin: ui.min_rect().min.y, rel: 0.0 };
    if let Some(r) = now.and_then(|id| ui.ctx().read_response(id)) {
        // r is last frame's; `seen.origin` is last frame's content origin
        next.rel = r.rect.min.y - seen.origin;
        let moved = now != seen.id || (next.rel - seen.rel).abs() > 0.5;
        // chrome outside the area (Back/Next in the footer, the header) is clipped by the window, not by this area: its visible part lies outside our viewport
        let ours = !r.interact_rect.is_positive() || ui.clip_rect().expand(1.0).contains_rect(r.interact_rect);
        if moved && ours && r.layer_id == ui.layer_id() && hidden_by_scroll(r.rect, r.interact_rect) { ui.scroll_to_rect(r.rect, None); ui.ctx().request_repaint(); }
    }
    *seen = next;
}

fn wizard(ui: &mut egui::Ui, st: &mut UiState, be: &dyn Backend) {
    if st.wiz.root.is_empty() { if let Some(d) = be.default_developer_root() { st.wiz.root = d.display().to_string(); } }
    // the footer (test strip + Back/Next) is drawn after the form; its height from the last frame is reserved here
    let body_h = (ui.available_height() - st.foot_h).max(80.0);
    egui::ScrollArea::vertical().id_salt("wizard").max_height(body_h).auto_shrink([false, false]).show(ui, |ui| {
        follow_focus(ui, &mut st.focus_seen);
        match st.wiz.step {
            0 => {
                theme::card(ui, |ui| {
                    ui.label(egui::RichText::new(t("wizard.intro1")).size(16.0));
                    ui.add_space(4.0);
                    ui.label(t("wizard.intro2")); ui.label(t("wizard.intro3")); ui.label(t("wizard.intro4"));
                });
                if cfg!(any(target_os = "macos", test)) { theme::callout(ui, &t("wizard.macos_note")); } // tests draw it on every OS: the tallest step 1
            }
            1 => theme::card(ui, |ui| {
                ui.label(theme::title(t("wizard.root_prompt")));
                let root_edit = folder_row(ui, be, "wiz-root", &t("common.projects_folder"), &mut st.wiz.root);
                if st.focus_pending && !wizard_ready(st) && ui.memory(|m| m.focused()).is_none() { root_edit.request_focus(); st.focus_pending = false; }
                if let Some(m) = root_problem(&st.wiz.root) { ui.colored_label(theme::RED, m); }
                let safe = auto_protected(Path::new(&st.wiz.root));
                if !safe.is_empty() { ui.label(theme::secondary(t("wizard.protected"))); for s in safe { ui.label(format!("   • {s}")); } }
            }),
            2 => theme::card(ui, |ui| {
                ui.label(theme::title(t("wizard.dest_prompt")));
                let before = wizard_dest(&st.wiz);
                let r_folder = fixed(ui, "wiz-dest-folder", |ui| ui.radio_value(&mut st.wiz.dest_smb, false, t("wizard.dest_folder")));
                let r_smb = fixed(ui, "wiz-dest-smb", |ui| ui.radio_value(&mut st.wiz.dest_smb, true, t("wizard.dest_smb")));
                note_pick(st, &r_folder, r_folder.changed()); note_pick(st, &r_smb, r_smb.changed());
                if st.focus_pending && !wizard_ready(st) && ui.memory(|m| m.focused()).is_none() { (if st.wiz.dest_smb { &r_smb } else { &r_folder }).request_focus(); st.focus_pending = false; }
                if !st.wiz.dest_smb { folder_row(ui, be, "wiz-remote", &t("common.archive_folder"), &mut st.wiz.remote); } else {
                    field(ui, "wiz-server", t("common.server"), &mut st.wiz.smb_server, false);
                    field(ui, "wiz-user", t("common.user"), &mut st.wiz.smb_user, false);
                    field(ui, "wiz-pass", t("common.password"), &mut st.wiz.smb_pass, true);
                    field(ui, "wiz-share", t("common.share"), &mut st.wiz.smb_share, false);
                    let w = &mut st.wiz;
                    share_rows(ui, &mut st.shares, be, true, &w.smb_server, &w.smb_user, &w.smb_pass, &mut w.smb_share, &w.mount_point);
                    #[cfg(target_os = "macos")]
                    { if st.wiz.mount_point.is_empty() { st.wiz.mount_point = share::default_mount_point(); } folder_row(ui, be, "wiz-mount", &t("wizard.mount_folder"), &mut st.wiz.mount_point); }
                    ui.label(theme::secondary(t("wizard.password_note")));
                }
                if wizard_dest(&st.wiz) != before { st.wiz.probe = None; } // a result is only valid for the destination it tested
            }),
            _ => theme::card(ui, |ui| {
                ui.label(theme::title(t("common.rules")));
                ui.horizontal(|ui| { let l = ui.label(t("wizard.idle_before")); fixed(ui, "wiz-idle", |ui| ui.add(egui::DragValue::new(&mut st.wiz.idle_hours).range(1..=24 * 365))).labelled_by(l.id); ui.label(t("common.hours")); });
                ui.horizontal(|ui| { let l = ui.label(t("wizard.compression")); fixed(ui, "wiz-zstd", |ui| ui.add(egui::DragValue::new(&mut st.wiz.zstd).range(1..=22))).labelled_by(l.id); });
                fixed(ui, "wiz-autostart", |ui| ui.checkbox(&mut st.wiz.autostart, t("common.autostart")));
                ui.label(theme::secondary(t("wizard.pin_hint")));
                if let Some(e) = &st.wiz.error { let go = live_gate(ui.ctx(), "wiz-error"); let r = ui.colored_label(theme::RED, if go { e.text() } else { String::new() }); if go { announce(r); } }
            }),
        }
    });
    let foot = ui.scope(|ui| {
        if st.wiz.step == 2 { wizard_test(ui, st, be); }
        // outside the scroll body: tall step-1 text (macOS note) pushed this line out of view and a label cannot take focus to scroll to it
        if st.wiz.step == 0 { ui.label(theme::secondary(t("wizard.privacy"))); }
        ui.separator();
        wizard_footer(ui, st, be);
    });
    let h = foot.response.rect.height() + ui.spacing().item_spacing.y;
    if (h - st.foot_h).abs() > 0.5 { st.foot_h = h; ui.ctx().request_repaint(); }
}

fn wizard_config(w: &Wizard, _be: &dyn Backend) -> Config {
    let (remote_root, mount) = if w.dest_smb {
        let (share_name, _) = share::split_share(&w.smb_share);
        let mp = (Os::current() == Os::Mac && !w.mount_point.trim().is_empty()).then(|| PathBuf::from(w.mount_point.trim()));
        (share::remote_root(Os::current(), &w.smb_server, &w.smb_share, &w.smb_user, &w.mount_point, &share::runtime_dir()), Some(devcloud_core::config::MountConfig { share_url: share::share_url(&w.smb_user, &w.smb_server, &share_name), mountpoint: mp }))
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
    let mut v: Vec<String> = rd.flatten().filter(|e| e.path().join(".git/worktrees").is_dir() && devcloud_core::safety::external_worktree(&e.path(), &|_| false).is_some()).map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    v.sort();
    v
}

// ---------------------------------------------------------------- main view

fn main_header(ui: &mut egui::Ui, st: &mut UiState, be: &dyn Backend) {
    egui::Panel::top("head").frame(egui::Frame::new().fill(theme::PANEL).stroke(egui::Stroke::new(1.0_f32, theme::CARD_BORDER)).inner_margin(egui::Margin::symmetric(24, 12))).show_inside(ui, |ui| {
        let narrow = ui.available_width() < 760.0;
        let head = |ui: &mut egui::Ui, st: &mut UiState| {
            ui.add(theme::app_icon(ui.ctx(), 24.0));
            ui.label(egui::RichText::new(t("app.name")).size(20.0).strong());
            if !narrow { ui.add_space(12.0); }
            for (tab, key) in [(Tab::Dashboard, "tab.dashboard"), (Tab::Settings, "tab.settings"), (Tab::Logs, "tab.logs")] {
                let on = st.tab == tab;
                let r = fixed(ui, ("tab", key), |ui| if on { theme::primary(ui, &t(key), egui::vec2(110.0, 36.0), true) } else { theme::button(ui, &t(key), egui::vec2(110.0, 36.0), true) });
                if st.focus_pending && tab == Tab::Dashboard && ui.memory(|m| m.focused()).is_none() { r.request_focus(); st.focus_pending = false; }
                note_pick(st, &r, !on);
                let rr = tab_role(r, on);
                if rr.clicked() { st.tab = tab; rr.request_focus(); } // a click or AX press leaves no focus on the clicked tab otherwise (RC10 M4)
            }
        };
        let pill = |ui: &mut egui::Ui| {
            if let Some(s) = be.snapshot() {
                let (txt, col) = match s.state { DaemonState::Online => (t("status.online_line"), theme::GREEN), DaemonState::Offline => (format!("● {}", t("status.offline")), theme::RED), DaemonState::Paused => (format!("● {}", t("status.paused")), theme::AMBER) };
                theme::badge(ui, &txt, col);
            }
        };
        if narrow { ui.horizontal_wrapped(|ui| { head(ui, st); pill(ui); }); }
        else { ui.horizontal(|ui| { head(ui, st); ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| pill(ui)); }); }
    });
}

fn dashboard(ui: &mut egui::Ui, st: &mut UiState, be: &dyn Backend) {
    let Some(s) = be.snapshot() else {
        match be.startup_error() {
            Some((code, detail)) => { theme::card(ui, |ui| { ui.colored_label(theme::RED, tf("app.start_failed", &[("error", &localize(&code, &detail))])); }); }
            None => { ui.horizontal(|ui| { theme::spinner(ui); ui.label(t("common.starting")); }); }
        }
        return;
    };
    theme::card(ui, |ui| {
        let text = |ui: &mut egui::Ui| {
            ui.label(egui::RichText::new(tf("dashboard.freed", &[("size", &gib(s.freed_bytes))])).size(26.0).strong());
            ui.label(theme::secondary(tf("dashboard.in_archive", &[("size", &gib(s.remote_bytes))])));
        };
        let (key, want) = if s.paused { ("dashboard.resume", false) } else { ("dashboard.pause", true) };
        let pause = |ui: &mut egui::Ui| { if fixed(ui, "dash-pause", |ui| theme::button(ui, &t(key), egui::vec2(140.0, 40.0), true)).clicked() { be.request("pause", Request::SetPaused { paused: want }); } };
        if ui.available_width() < 620.0 { ui.vertical(|ui| { text(ui); pause(ui); }); }
        else { ui.horizontal(|ui| { ui.vertical(|ui| text(ui)); ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| pause(ui)); }); }
        match s.state {
            DaemonState::Offline => { ui.colored_label(theme::RED, t("status.offline_line").trim_start_matches("● ")); }
            DaemonState::Paused => { ui.colored_label(theme::AMBER, t("status.paused_line").trim_start_matches("● ")); }
            DaemonState::Online => {}
        }
    });
    ui.horizontal_wrapped(|ui| {
        let w = 200.0_f32.min((ui.available_width() - 80.0).max(100.0));
        let l = ui.label(theme::secondary(t("dashboard.search"))); let filter_id = text_id(ui.ctx(), "dash-filter"); accept_set_value(ui, filter_id, &mut st.filter); ui.add(egui::TextEdit::singleline(&mut st.filter).id(filter_id).desired_width(w).margin(egui::Margin::symmetric(8, 6))).labelled_by(l.id); offer_set_value(ui, filter_id);
        ui.add_space(10.0);
        ui.label(theme::secondary(t("dashboard.sort")));
        for (v, key) in [(Sort::Name, "dashboard.sort_name"), (Sort::State, "dashboard.sort_state"), (Sort::Recent, "dashboard.sort_recent")] { let r = fixed(ui, ("sort", key), |ui| ui.selectable_value(&mut st.sort, v, t(key))); note_pick(st, &r, r.changed()); choice_role(r, st.sort == v); }
    });
    let mut rows: Vec<_> = s.projects.iter().filter(|p| st.filter.is_empty() || p.name.to_lowercase().contains(&st.filter.to_lowercase())).collect();
    match st.sort { Sort::Name => rows.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase())), Sort::State => rows.sort_by(|a, b| a.state.cmp(&b.state).then(a.name.cmp(&b.name))), Sort::Recent => rows.sort_by(|a, b| b.last_active.cmp(&a.last_active)) }
    let root = be.config().map(|c| c.developer_root);
    let now = be.now();
    egui::ScrollArea::vertical().id_salt("dashboard").auto_shrink([false, false]).show(ui, |ui| theme::card(ui, |ui| {
        follow_focus(ui, &mut st.focus_seen);
        if rows.is_empty() { ui.label(theme::secondary(if s.projects.is_empty() { t("dashboard.empty") } else { t("dashboard.no_match") })); }
        ui.spacing_mut().button_padding = egui::vec2(9.0, 6.0);
        let wide = ui.available_width() >= grid_need_cached(ui, &mut st.grid_cache, &rows, now, root.is_some()); // the grid only when its columns fit; otherwise each project is a wrapping block, nothing clips
        let grid_rows = |ui: &mut egui::Ui| {
            for p in rows {
                let working = matches!(p.state.as_str(), "MIRRORING" | "EVICTING" | "HYDRATING") || st.busy.contains(&format!("evict:{}", p.name)) || st.busy.contains(&format!("restore:{}", p.name));
                let (word, col) = match p.state.as_str() { "EVICTED" => (t("project.on_archive"), theme::SKY), "LOCAL" if p.pinned => (t("project.pinned"), theme::VIOLET), "LOCAL" => (t("project.local"), theme::GREEN), _ => (match p.state.as_str() { "MIRRORING" => t("project.archiving"), "EVICTING" => t("project.moving"), _ => t("project.restoring") }, theme::AMBER) };
                let head = |ui: &mut egui::Ui| { ui.label(egui::RichText::new(&p.name).strong()); };
                let badge = |ui: &mut egui::Ui| { theme::badge(ui, &word, col); if p.pinned && p.state == "EVICTED" { ui.label("📌"); } if working { theme::spinner(ui); } };
                if wide {
                    head(ui); ui.horizontal(badge); ui.label(theme::secondary(ago(now, p.last_active)));
                    ui.horizontal(|ui| project_buttons(ui, st, be, p, working, &root));
                    ui.end_row();
                } else {
                    ui.horizontal_wrapped(|ui| { head(ui); badge(ui); ui.label(theme::secondary(ago(now, p.last_active))); });
                    ui.horizontal_wrapped(|ui| project_buttons(ui, st, be, p, working, &root));
                    ui.separator();
                }
            }
        };
        if wide { egui::Grid::new("projects").num_columns(4).striped(true).spacing([12.0, 10.0]).show(ui, |ui| grid_rows(ui)); } else { grid_rows(ui); }
    }));
}

/// `grid_need`, measured again only when what it depends on changed: the rows' name/state/pin/age text, the language, the font sizes, the scale.
fn grid_need_cached(ui: &egui::Ui, cache: &mut Option<(u64, f32)>, rows: &[&devcloud_core::core::ProjectInfo], now: u64, open: bool) -> f32 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (i18n::current().to_string(), open, ui.ctx().pixels_per_point().to_bits(), ui.spacing().item_spacing.x.to_bits()).hash(&mut h);
    for s in [egui::TextStyle::Body, egui::TextStyle::Button] { ui.style().text_styles.get(&s).map(|f| f.size.to_bits()).hash(&mut h); }
    for p in rows { (&p.name, &p.state, p.pinned, ago(now, p.last_active)).hash(&mut h); }
    let key = h.finish();
    if let Some((k, v)) = cache { if *k == key { return *v; } }
    let v = grid_need(ui, rows, now, open);
    *cache = Some((key, v));
    v
}

/// Width the 4-column grid needs for these rows: the widest cell of every column plus the gaps.
fn grid_need(ui: &egui::Ui, rows: &[&devcloud_core::core::ProjectInfo], now: u64, open: bool) -> f32 {
    let w = |s: &str, st: egui::TextStyle| ui.painter().layout_no_wrap(s.to_string(), st.resolve(ui.style()), egui::Color32::WHITE).size().x;
    let (pad, sp) = (2.0 * 9.0, ui.spacing().item_spacing.x);
    let btn = |k: &str| w(&t(k), egui::TextStyle::Button) + pad;
    let (mut c1, mut c2, mut c3, mut c4) = (0.0_f32, 0.0_f32, 0.0_f32, 0.0_f32);
    for p in rows {
        c1 = c1.max(w(&p.name, egui::TextStyle::Body) * 1.12);
        let word = match p.state.as_str() { "EVICTED" => "project.on_archive", "LOCAL" if p.pinned => "project.pinned", "LOCAL" => "project.local", "MIRRORING" => "project.archiving", "EVICTING" => "project.moving", _ => "project.restoring" };
        c2 = c2.max(w(&t(word), egui::TextStyle::Body) + 20.0 + 14.0 + 6.0 + 2.0 * (18.0 + sp)); // badge + pin mark + spinner
        c3 = c3.max(w(&ago(now, p.last_active), egui::TextStyle::Body));
        c4 = c4.max(btn(if p.pinned { "project.unpin" } else { "project.pin" }) + btn("project.evict").max(btn("project.restore")) * 2.0 + if open { btn("project.open") } else { 0.0 } + 3.0 * sp);
    }
    c1 + c2 + c3 + c4 + 3.0 * 12.0 + 16.0
}

fn project_buttons(ui: &mut egui::Ui, st: &mut UiState, be: &dyn Backend, p: &devcloud_core::core::ProjectInfo, working: bool, root: &Option<PathBuf>) {
    let nm = |key: &str, r: egui::Response| named(r, tf("common.named", &[("action", &t(key)), ("name", &p.name)]));
    let pin = if p.pinned { nm("project.unpin", fixed(ui, ("row", p.name.as_str(), "pin"), |ui| ui.button(t("project.unpin")))) } else { nm("project.pin", fixed(ui, ("row", p.name.as_str(), "pin"), |ui| ui.button(t("project.pin")))) };
    // Evict / Restore go disabled once clicked, which drops the keyboard focus: it moves to the always-enabled Pin button of the same row
    if st.refocus.as_deref() == Some(p.name.as_str()) { pin.request_focus(); st.refocus = None; }
    if pin.clicked() { be.request("pin", if p.pinned { Request::Unpin { project: p.name.clone() } } else { Request::Pin { project: p.name.clone() } }); }
    if nm("project.evict", fixed(ui, ("row", p.name.as_str(), "evict"), |ui| theme::plain(ui, &t("project.evict"), p.state == "LOCAL" && !working && !p.pinned))).clicked() { st.refocus = Some(p.name.clone()); st.busy.insert(format!("evict:{}", p.name)); be.request(&format!("evict:{}", p.name), Request::EvictNow { project: p.name.clone() }); }
    if nm("project.restore", fixed(ui, ("row", p.name.as_str(), "restore"), |ui| theme::plain(ui, &t("project.restore"), p.state == "EVICTED" && !working))).clicked() { st.refocus = Some(p.name.clone()); st.busy.insert(format!("restore:{}", p.name)); be.request(&format!("restore:{}", p.name), Request::HydrateNow { project: p.name.clone() }); }
    if let Some(r) = root { if nm("project.open", fixed(ui, ("row", p.name.as_str(), "open"), |ui| theme::plain(ui, &t("project.open"), matches!(p.state.as_str(), "LOCAL" | "MIRRORING")))).clicked() { be.open_folder(&r.join(&p.name)); } }
}

fn settings(ui: &mut egui::Ui, st: &mut UiState, be: &dyn Backend) {
    if st.draft.is_none() {
        let Some(cfg) = be.config() else { ui.label(t("common.loading")); return };
        let (srv, usr, share) = cfg.mount.as_ref().map(|m| parse_smb(&m.share_url)).unwrap_or_default();
        let mount = cfg.mount.as_ref().and_then(|m| m.mountpoint.as_ref()).map(|p| p.display().to_string()).unwrap_or_else(share::default_mount_point);
        let sub = if srv.is_empty() { String::new() } else { share::sub_of(Os::current(), &srv, &share, &usr, &mount, &share::runtime_dir(), &cfg.remote_root) };
        let share = if sub.is_empty() { share } else { format!("{share}/{sub}") };
        st.draft = Some(SettingsDraft { scanners: cfg.scanner_images.join(", "), pins: cfg.pins.join(", "), idle_hours: (cfg.idle_secs / 3600).max(1), idle_hours0: (cfg.idle_secs / 3600).max(1), pw_state: None, smb_pass: String::new(), smb_server: srv, smb_user: usr, smb_share: share, smb_mount: mount, autostart: be.autostart_enabled(), cfg });
    }
    let mut d = st.draft.clone().unwrap();
    let body_h = (ui.available_height() - 64.0).max(100.0);
    egui::ScrollArea::vertical().id_salt("settings").max_height(body_h).auto_shrink([false, false]).show(ui, |ui| {
        follow_focus(ui, &mut st.focus_seen);
        theme::card(ui, |ui| {
            ui.label(theme::title(t("settings.folders")));
            let mut root = d.cfg.developer_root.display().to_string();
            folder_row(ui, be, "set-root", &t("common.projects_folder"), &mut root); d.cfg.developer_root = PathBuf::from(root);
            if d.smb_server.trim().is_empty() {
                let mut rem = d.cfg.remote_root.display().to_string();
                folder_row(ui, be, "set-remote", &t("common.archive_folder"), &mut rem); d.cfg.remote_root = PathBuf::from(rem);
            }
        });
        theme::card(ui, |ui| {
            ui.label(theme::title(t("common.rules")));
            ui.horizontal(|ui| { let l = ui.label(t("settings.idle_after")); fixed(ui, "set-idle", |ui| ui.add(egui::DragValue::new(&mut d.idle_hours).range(1..=24 * 365))).labelled_by(l.id); ui.label(t("common.hours")); });
            ui.horizontal(|ui| { let l = ui.label(t("settings.compression")); fixed(ui, "set-zstd", |ui| ui.add(egui::DragValue::new(&mut d.cfg.zstd_level).range(1..=22))).labelled_by(l.id); });
            field(ui, "set-pins", t("settings.pins"), &mut d.pins, false);
            #[cfg(not(target_os = "macos"))]
            { field(ui, "set-scanners", t("settings.scanners"), &mut d.scanners, false); ui.label(theme::secondary(t("settings.scanners_note"))); }
            #[cfg(target_os = "macos")]
            ui.label(theme::secondary(t("settings.mac_scanners_note")));
        });
        theme::card(ui, |ui| {
            ui.label(theme::title(t("settings.share")));
            if d.cfg.mount.is_none() && d.smb_server.is_empty() { ui.label(theme::secondary(t("settings.share_unused"))); }
            field(ui, "set-server", t("common.server"), &mut d.smb_server, false);
            field(ui, "set-user", t("common.user"), &mut d.smb_user, false);
            field(ui, "set-pass", t("settings.new_password"), &mut d.smb_pass, true);
            if !d.smb_server.trim().is_empty() && !d.smb_user.trim().is_empty() {
                let key = (d.smb_server.trim().to_string(), d.smb_user.trim().to_string());
                if d.pw_state.as_ref().map(|s| &s.0) != Some(&key) { let h = be.has_smb_password(&key.0, &key.1); d.pw_state = Some((key, h)); }
                let has = d.pw_state.as_ref().map_or(false, |s| s.1);
                ui.label(theme::secondary(if has { t("settings.pw_saved") } else { t("settings.pw_none") }));
                ui.horizontal(|ui| {
                    if fixed(ui, "set-save-pw", |ui| theme::plain(ui, &t("settings.save_pw"), !d.smb_pass.is_empty())).clicked() { match be.store_smb_password(&d.smb_server, &d.smb_user, &d.smb_pass) { Ok(()) => { st.banner = Some((true, Msg::Key("settings.pw_saved_banner"))); d.smb_pass.clear(); d.pw_state = None; } Err(_) => st.banner = Some((false, Msg::Key("err.secret_store"))) } }
                    if fixed(ui, "set-del-pw", |ui| theme::plain(ui, &t("settings.delete_pw"), has)).clicked() { d.pw_state = None; if let Err(_) = be.delete_smb_password(&d.smb_server, &d.smb_user) { st.banner = Some((false, Msg::Key("err.secret_store"))); } }
                });
            }
            field(ui, "set-share", t("common.share"), &mut d.smb_share, false);
            share_rows(ui, &mut st.shares, be, false, &d.smb_server, &d.smb_user, &d.smb_pass, &mut d.smb_share, &d.smb_mount);
            #[cfg(target_os = "macos")]
            folder_row(ui, be, "set-mount", &t("wizard.mount_folder"), &mut d.smb_mount);
            ui.horizontal_wrapped(|ui| {
                // stays enabled while probing (a disabled button drops the keyboard focus); a click during a probe does nothing
                if fixed(ui, "set-test", |ui| ui.add(egui::Button::new(t("common.test_connection")))).clicked() && !st.busy.contains("probe") {
                    st.probe_result = None;
                    apply_draft(&mut d);
                    let stored = if !d.smb_server.trim().is_empty() && !d.smb_pass.is_empty() { be.store_smb_password(d.smb_server.trim(), d.smb_user.trim(), &d.smb_pass) } else { Ok(()) };
                    match stored { Err(_) => { st.probe_result = Some(Err(Msg::Key("err.secret_store"))); st.probe_fresh = true; } Ok(()) => { d.pw_state = None; st.busy.insert("probe".into()); be.probe(d.cfg.clone()); } }
                }
                if st.busy.contains("probe") { fixed(ui, "set-probe-spin", |ui| theme::spinner(ui)); }
                if let Some(res) = &st.probe_result { let say = st.probe_fresh && live_gate(ui.ctx(), "set-probe-status"); let hold = st.probe_fresh && !say; if say { st.probe_fresh = false; } fixed(ui, "set-probe-status", |ui| { let (txt, col) = match res { Ok(()) => (t("common.connected").to_string(), theme::GREEN), Err(e) => (tf("common.failed", &[("error", e.text().as_str())]), theme::RED) }; let r = ui.colored_label(col, if hold { String::new() } else { txt }); if say { announce(r); } }); }
            });
        });
        theme::card(ui, |ui| {
            ui.label(theme::title(t("settings.system")));
            if fixed(ui, "set-autostart", |ui| ui.checkbox(&mut d.autostart, t("common.autostart"))).changed() { if let Err(e) = be.set_autostart(d.autostart) { st.banner = Some((false, Msg::Fmt("wizard.autostart_error", e))); d.autostart = be.autostart_enabled(); } }
            if language_row(ui, be) { d.cfg.language = i18n::preference(); }
        });
        theme::card(ui, |ui| {
            ui.label(theme::title(t("settings.about")));
            ui.label(tf("settings.version", &[("version", env!("CARGO_PKG_VERSION"))]));
            ui.label(t("settings.license"));
            let link = fixed(ui, "set-link", |ui| ui.hyperlink_to("github.com/quolu/developer-cloud", "https://github.com/quolu/developer-cloud"));
            link.ctx.accesskit_node_builder(link.id, |b| b.set_role(egui::accesskit::Role::Link)); // the role must not flip to a label while focused (R8-L3)
            if link.has_focus() { ui.painter().rect_stroke(link.rect.expand(2.0), 3.0, egui::Stroke::new(2.0_f32, theme::SKY), egui::StrokeKind::Outside); } // egui draws no ring on a link
        });
        if let Some((n, cfg)) = st.root_switch.clone() {
            theme::card(ui, |ui| {
                ui.colored_label(theme::AMBER, tf("settings.root_warn", &[("n", &n.to_string())]));
                ui.label(t("settings.root_ask"));
                ui.horizontal(|ui| {
                    if fixed(ui, "set-restore-switch", |ui| ui.button(tf("settings.restore_switch", &[("n", &n.to_string())]))).clicked() { st.busy.insert("save_restore".into()); be.request("save_restore", Request::RestoreAllAndSave { config: cfg.clone() }); st.root_switch = None; }
                    if fixed(ui, "set-cancel", |ui| ui.button(t("common.cancel"))).clicked() { st.root_switch = None; st.draft = None; }
                });
            });
        }
    });
    ui.separator();
    ui.horizontal(|ui| {
        if fixed(ui, "set-save", |ui| theme::primary(ui, &t("settings.save"), egui::vec2(130.0, 44.0), !st.busy.contains("save"))).clicked() {
            apply_draft(&mut d);
            let mut ok = true;
            if !d.smb_server.trim().is_empty() && !d.smb_pass.is_empty() {
                match be.store_smb_password(d.smb_server.trim(), d.smb_user.trim(), &d.smb_pass) { Ok(()) => { d.smb_pass.clear(); d.pw_state = None; } Err(_) => { st.banner = Some((false, Msg::Key("err.secret_store"))); ok = false; } }
            }
            if ok {
            if let Some(m) = d.cfg.mount.as_mut() { if m.share_url.is_empty() { d.cfg.mount = None; } }
            st.busy.insert("save".into());
            be.request("save", Request::SaveConfig { config: d.cfg.clone() });
            }
        }
        if fixed(ui, "set-discard", |ui| theme::button(ui, &t("settings.discard"), egui::vec2(110.0, 44.0), true)).clicked() { st.draft = None; }
        if st.busy.contains("save") || st.busy.contains("save_restore") { fixed(ui, "set-save-spin", |ui| theme::spinner(ui)); }
        if st.restart_needed && fixed(ui, "set-restart", |ui| theme::button(ui, &t("settings.restart"), egui::vec2(110.0, 44.0), true)).clicked() { be.relaunch(); }
    });
    if st.draft.is_some() { st.draft = Some(d); }
}

/// Rebuilds everything the share fields decide (address, mount folder, where the archive folder shows up) from the draft.
fn apply_draft(d: &mut SettingsDraft) {
    if d.idle_hours != d.idle_hours0 { d.cfg.idle_secs = d.idle_hours.max(1) * 3600; }
    d.cfg.pins = split_list(&d.pins);
    d.cfg.scanner_images = split_list(&d.scanners);
    if d.smb_server.trim().is_empty() { d.cfg.mount = None; } else {
        let (share_name, _) = share::split_share(&d.smb_share);
        let mp = (Os::current() == Os::Mac && !d.smb_mount.trim().is_empty()).then(|| PathBuf::from(d.smb_mount.trim()));
        d.cfg.remote_root = share::remote_root(Os::current(), &d.smb_server, &d.smb_share, &d.smb_user, &d.smb_mount, &share::runtime_dir());
        d.cfg.mount = Some(devcloud_core::config::MountConfig { share_url: share::share_url(&d.smb_user, &d.smb_server, &share_name), mountpoint: mp });
    }
}

fn logs(ui: &mut egui::Ui, st: &mut UiState, be: &dyn Backend) {
    let entries = be.logs();
    let key = (entries.len(), entries.last().map_or(0, |e| e.ts), i18n::current().to_string());
    if st.log_cache.as_ref().map(|c| &c.0) != Some(&key) { st.log_cache = Some((key, entries.iter().map(log_parts).collect())); }
    let parts = st.log_cache.as_ref().map(|c| c.1.clone()).unwrap_or_default();
    let now = ui.input(|i| i.time);
    theme::card(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(theme::title(t("logs.header")));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if fixed(ui, "log-copy", |ui| theme::button(ui, &t("common.copy"), egui::vec2(90.0, 36.0), true)).clicked() { ui.ctx().copy_text(parts.iter().map(|(s, w)| format!("{s}  {w}")).collect::<Vec<_>>().join("\n")); st.copied_until = now + 2.5; }
                if now < st.copied_until { ui.colored_label(theme::GREEN, t("common.copied")); ui.ctx().request_repaint_after(std::time::Duration::from_millis(300)); }
            });
        });
        // the timestamp (Latin, monospace) and the message (any script, the UI font chain) are separate labels: one mixed-font label overlapped its own wrapped lines
        egui::ScrollArea::vertical().auto_shrink([false, false]).stick_to_bottom(true).show(ui, |ui| { for (stamp, what) in &parts { ui.horizontal_top(|ui| { ui.label(egui::RichText::new(stamp).monospace().color(theme::TEXT2)); ui.add(egui::Label::new(egui::RichText::new(what).color(theme::TEXT2)).wrap()); }); } });
    });
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_log_line_names_what_triggered_the_restore() {
        let line = |trigger: Option<&str>| super::log_parts(&super::LogEntry { ts: 0, event: super::Event::ProjectStateChanged { project: "alpha".into(), state: "HYDRATING".into(), trigger: trigger.map(Into::into) } }).1;
        assert_eq!(line(Some("GET .git/HEAD")), format!("{} (GET .git/HEAD)", line(None)));
    }
    use super::*;
    use devcloud_core::core::ProjectInfo;
    use egui_software_backend::{BufferMutRef, ColorFieldOrder, EguiSoftwareRender};
    use std::cell::RefCell;

    #[derive(Default)]
    struct Fake { configured: bool, snap: Option<Snapshot>, cfg: Option<Config>, sent: RefCell<Vec<String>>, notices: RefCell<Vec<Notice>>, pick: Option<PathBuf> }
    impl Backend for Fake {
        fn configured(&self) -> bool { self.configured }
        fn snapshot(&self) -> Option<Snapshot> { self.snap.clone() }
        fn config(&self) -> Option<Config> { self.cfg.clone() }
        fn logs(&self) -> Vec<LogEntry> { vec![LogEntry { ts: 1_797_575_470, event: Event::ProjectStateChanged { project: "alpha".into(), state: "EVICTED".into(), trigger: None } }] }
        fn startup_error(&self) -> Option<(String, String)> { None }
        fn request(&self, label: &str, req: Request) { self.sent.borrow_mut().push(format!("{label}:{req:?}")); }
        fn probe(&self, _c: Config) { self.sent.borrow_mut().push("probe".into()); }
        fn finish_setup(&self, _c: Config, _p: Option<String>) { self.sent.borrow_mut().push("setup".into()); }
        fn take_notices(&self) -> Vec<Notice> { std::mem::take(&mut *self.notices.borrow_mut()) }
        fn list_shares(&self, q: ShareQuery) { self.sent.borrow_mut().push(format!("list:{}", q.0)); }
        fn browse_share(&self, q: ShareQuery, share: String, _mp: String) { self.sent.borrow_mut().push(format!("browse:{}/{share}", q.0)); }
        fn pick_folder(&self, _i: Option<&Path>) -> Option<PathBuf> { self.pick.clone() }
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
        let _g = i18n::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        i18n::set_language("en"); // the build machine has no CJK font; English shows the layout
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
        assert!(render(&mut st, &be, 800, 560, "wizard0") > 8, "welcome page draws text and widgets");
        st.wiz.step = 2; st.wiz.dest_smb = true;
        assert!(render(&mut st, &be, 800, 560, "wizard2_smb") > 8);
        st.wiz.step = 3;
        assert!(render(&mut st, &be, 800, 560, "wizard3") > 8);
    }

    #[test]
    fn dashboard_settings_logs_render() {
        let be = dash();
        let mut st = UiState::new();
        assert!(render(&mut st, &be, 800, 560, "dashboard") > 12);
        st.tab = Tab::Settings;
        assert!(render(&mut st, &be, 800, 560, "settings") > 12);
        st.tab = Tab::Logs;
        assert!(render(&mut st, &be, 800, 400, "logs") > 6);
    }

    #[test]
    fn default_window_keeps_actions_on_screen() {
        let mut be = dash();
        let long = "gio: smb://kim@nas.invalid/backup: volume doesn't exist or is not mounted, check that the NAS is switched on and reachable";
        let mut wst = UiState::new();
        wst.wiz.step = 2; wst.wiz.dest_smb = true; wst.wiz.smb_server = "nas".into(); wst.wiz.smb_share = "backup".into();
        wst.wiz.probe = Some(Err(Msg::Raw(long.into())));
        assert!(render(&mut wst, &Fake { configured: false, ..Default::default() }, 880, 620, "r2_wizard_smb_err") > 8);
        assert!(wst.foot_h < 200.0, "a long probe error must not grow the footer past its cap: {}", wst.foot_h);
        wst.wiz.probe = None;
        assert!(render(&mut wst, &Fake { configured: false, ..Default::default() }, 880, 620, "r2_wizard_smb_hint") > 8);
        let snap = be.snap.as_mut().unwrap();
        snap.projects = vec![project("developer-cloud-public-website", "LOCAL", true, 300), project("my-company-internal-tools-monorepo", "EVICTING", false, 400), project("alpha", "EVICTED", true, 90_000)];
        let mut st = UiState::new();
        st.banner = Some((false, Msg::Raw(format!("Something went wrong: {long} {long}"))));
        assert!(render(&mut st, &be, 880, 620, "r2_dashboard_banner") > 12);
        st.tab = Tab::Settings;
        assert!(render(&mut st, &be, 880, 620, "r2_settings_banner") > 12);
    }

    #[test]
    fn new_error_codes_have_sentences() {
        let _g = i18n::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        i18n::set_language("en");
        for c in ["fuse_missing", "changed", "not_local", "state", "config", "db", "json"] { assert!(!localize(c, "x").starts_with("Something went wrong"), "{c}"); }
        assert!(localize("fuse_missing", "").contains("fuse3"));
    }

    #[test]
    fn language_picker_scripts_load_on_every_wizard_step_and_with_os_text() {
        let mut st = UiState::new();
        for step in 0..4 { st.wiz.step = step; assert!(st.wants_all_scripts(false), "wizard step {step}"); }
        assert!(!st.wants_all_scripts(true), "plain dashboard needs only the UI language");
        st.banner = Some((false, Msg::Raw("x".into())));
        assert!(st.wants_all_scripts(true), "an error banner can carry OS text in any script");
        st.banner = None; st.tab = Tab::Settings;
        assert!(st.wants_all_scripts(true));
    }

    #[test]
    fn narrow_windows_render_every_screen() {
        let be = dash();
        let mut st = UiState::new();
        for (w, h) in [(440, 310), (720, 450)] {
            for tab in [Tab::Dashboard, Tab::Settings, Tab::Logs] { st.tab = tab; assert!(render(&mut st, &be, w, h, &format!("narrow_{w}")) > 6); }
            let wiz = Fake { configured: false, ..Default::default() };
            let mut ws = UiState::new();
            assert!(render(&mut ws, &wiz, w, h, &format!("narrow_wiz_{w}")) > 6);
        }
    }

    #[test]
    fn offline_and_paused_banners_render() {
        let mut be = dash();
        be.snap.as_mut().unwrap().state = DaemonState::Paused; be.snap.as_mut().unwrap().paused = true;
        let mut st = UiState::new();
        assert!(render(&mut st, &be, 800, 400, "dashboard_paused") > 12);
    }

    #[test]
    fn stored_messages_follow_a_language_switch() {
        let _g = i18n::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let m = Msg::Coded(Some("changed".into()), String::new());
        i18n::set_language("en");
        let en = m.text();
        i18n::set_language("de");
        assert_ne!(m.text(), en, "a stored result is localized when drawn, not when it arrived");
        i18n::set_language("en");
    }

    /// RC13 F4: the step-1 privacy line wraps inside the window in every language (it was cut off at the right edge).
    #[test]
    fn wizard_privacy_line_stays_inside_the_window_in_every_locale() {
        let _g = i18n::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        for (id, _) in i18n::locales() {
            i18n::set_language(id);
            let be = Fake { configured: false, ..Default::default() };
            let (s, mut st) = (Session::new(), UiState::new());
            s.frame(&mut st, &be, vec![]);
            let nodes = s.frame(&mut st, &be, vec![]);
            let want = t("wizard.privacy");
            let b = nodes.iter().find(|(_, n)| n.value().or(n.label()) == Some(want.as_str())).and_then(|(_, n)| n.bounds()).unwrap_or_else(|| panic!("{id}: privacy line missing"));
            assert!(b.x1 <= 880.0 - 8.0 && b.y1 <= 620.0, "{id}: privacy line {b:?} leaves the window");
        }
        i18n::set_language("en");
    }

    /// RC13 F2: Tab through Settings; the focused control is on screen once the frames egui asks for (no further input) are drawn.
    #[test]
    fn settings_scroll_follows_keyboard_focus_in_the_same_frame() {
        let _g = i18n::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        i18n::set_language("en");
        let be = dash();
        let (s, mut st) = (Session::new(), UiState::new());
        st.tab = Tab::Settings;
        s.frame(&mut st, &be, vec![]); s.frame(&mut st, &be, vec![]);
        let mut scrolled = false;
        for i in 0..40 {
            s.frame(&mut st, &be, key(egui::Key::Tab));
            for _ in 0..8 { if s.again.get() { s.frame(&mut st, &be, vec![]); } }
            s.frame(&mut st, &be, vec![]); // read_response lags a pass behind
            let id = s.ctx.memory(|m| m.focused());
            let Some(r) = id.and_then(|id| s.ctx.read_response(id)) else { continue };
            assert!(!hidden_by_scroll(r.rect, r.interact_rect) || r.rect.min.y < 60.0, "tab {i}: focused control is out of view {:?} / {:?}", r.rect, r.interact_rect);
            scrolled |= r.rect.min.y > 400.0;
        }
        assert!(scrolled, "the test must reach controls below the first screen");
    }

    /// RC13 F2 (first launch): focus-follow ignores chrome outside the scroll area, so the first-run wizard starts at the top in every language
    /// (Next sits in the footer whose height is only known after its first frame; it used to scroll the form).
    #[test]
    fn first_run_step_one_starts_at_the_top_in_every_locale() {
        let _g = i18n::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        for (id, _) in i18n::locales() {
            i18n::set_language(id);
            let be = Fake { configured: false, ..Default::default() };
            let (s, mut st) = (Session::new(), UiState::new());
            let want = t("wizard.intro1");
            let top = |nodes: &[(egui::accesskit::NodeId, egui::accesskit::Node)]| nodes.iter().find(|(_, n)| n.value().or(n.label()) == Some(want.as_str())).and_then(|(_, n)| n.bounds()).map(|b| b.y0);
            let mut first = None;
            for i in 0..12 { let y = top(&s.frame(&mut st, &be, vec![])); if i == 2 { first = y; } if i == 11 { assert_eq!(first, y, "{id}: the form moved after the first frames"); assert!(y.is_some(), "{id}: intro line missing"); } }
        }
        i18n::set_language("en");
    }

    #[test]
    fn scroll_follows_only_widgets_the_area_hides() {
        let r = egui::Rect::from_min_size(egui::pos2(10.0, 500.0), egui::vec2(100.0, 30.0));
        assert!(hidden_by_scroll(r, egui::Rect::NOTHING), "clipped away entirely");
        assert!(hidden_by_scroll(r, egui::Rect::from_min_size(egui::pos2(10.0, 500.0), egui::vec2(100.0, 12.0))), "half clipped");
        assert!(!hidden_by_scroll(r, r), "fully visible");
    }

    /// Runs frames of the UI in one persistent context (focus and ids live across frames), optionally with input events.
    struct Session { ctx: egui::Context, t: std::cell::Cell<f64>, again: std::cell::Cell<bool> }
    impl Session {
        fn new() -> Self { let ctx = egui::Context::default(); ctx.enable_accesskit(); Self { ctx, t: std::cell::Cell::new(10.0), again: Default::default() } }
        fn frame(&self, st: &mut UiState, be: &dyn Backend, events: Vec<egui::Event>) -> Vec<(egui::accesskit::NodeId, egui::accesskit::Node)> {
            let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(880.0, 620.0))), events, time: Some(self.t.replace(self.t.get() + 0.05)), ..Default::default() };
            let out = self.ctx.run_ui(input, |ui| draw(ui, st, be));
            self.again.set(out.viewport_output.values().any(|v| v.repaint_delay.is_zero()));
            out.platform_output.accesskit_update.map(|u| u.nodes).unwrap_or_default()
        }
    }

    /// RC5 NEW-1: typing into Server removes the archive-folder row above it. Every character must still land in the field.
    #[test]
    fn typing_into_settings_server_survives_the_rows_that_vanish_above_it() {
        let _g = i18n::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        i18n::set_language("en");
        let be = dash();
        let (s, mut st) = (Session::new(), UiState::new());
        st.tab = Tab::Settings;
        s.frame(&mut st, &be, vec![]); s.frame(&mut st, &be, vec![]);
        let server = egui::Id::new(("dc-text", "set-server", key_gen(&s.ctx, &"set-server", false)));
        s.ctx.memory_mut(|m| m.request_focus(server));
        s.frame(&mut st, &be, vec![]);
        for c in "xyz".chars() { s.frame(&mut st, &be, vec![egui::Event::Text(c.to_string())]); }
        assert_eq!(st.draft.as_ref().unwrap().smb_server, "xyz");
        for c in "abc".chars() { s.frame(&mut st, &be, vec![egui::Event::Text(c.to_string())]); } // and it keeps focus afterwards
        assert_eq!(st.draft.as_ref().unwrap().smb_server, "xyzabc");
    }

    /// RC5 N3 / N6: the wizard's buttons and its one live status label keep their accessibility node ids while the
    /// conditional rows around them (spinner, result, folder row vs share fields, Back) come and go.
    #[test]
    fn wizard_node_ids_do_not_shift_with_conditional_rows() {
        use egui::accesskit::{Live, NodeId};
        let _g = i18n::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        i18n::set_language("en");
        let be = Fake { configured: false, ..Default::default() };
        let s = Session::new();
        let ids = |nodes: &[(NodeId, egui::accesskit::Node)]| -> Vec<(String, NodeId)> {
            let mut v: Vec<(String, NodeId)> = nodes.iter().filter_map(|(id, n)| {
                let name = n.label().unwrap_or_default().to_string();
                if n.live() == Some(Live::Polite) && !(name.starts_with("Step ") || n.value().unwrap_or_default().starts_with("Step ")) /* the step label is its own live region (RC13 R3) */ && !(name.is_empty() && n.value().unwrap_or_default().is_empty()) { Some(("live status".to_string(), *id)) }
                else if [t("common.back"), t("common.next"), t("common.test_connection")].iter().any(|b| *b == name) { Some((name, *id)) } else { None }
            }).collect();
            v.sort_by(|a, b| a.0.cmp(&b.0));
            v
        };
        let mut st = UiState::new();
        st.wiz.step = 2; st.wiz.smb_server = "nas".into(); st.wiz.smb_share = "backup".into();
        s.frame(&mut st, &be, vec![]);
        st.probe_fresh = true; // only a result that just arrived is a live region
        let base = ids(&s.frame(&mut st, &be, vec![]));
        assert_eq!(base.len(), 4, "Back, Next, Test and one live status: {base:?}");
        let buttons = |v: &[(String, NodeId)]| v.iter().filter(|x| x.0 != "live status").cloned().collect::<Vec<_>>();
        for (smb, probing, probe) in [(true, true, None), (true, false, Some(Ok(()))), (true, false, Some(Err(Msg::Raw("e".into())))), (false, false, None), (false, true, None)] {
            st.wiz.dest_smb = smb; st.wiz.probing = probing; st.wiz.probe = probe;
            s.frame(&mut st, &be, vec![]);
            st.probe_fresh = true;
            let now = ids(&s.frame(&mut st, &be, vec![]));
            assert_eq!(buttons(&now), buttons(&base), "button ids changed with smb={smb} probing={probing}");
            // RC6 B: "checking" is not a live region, only the outcome is
            assert_eq!(now.len() - buttons(&now).len(), usize::from(!probing), "live status while probing={probing}");
        }
    }

    /// RC6 A: Orca treats a node that vanished and returned under the same id as defunct. Ids are stable within a visit
    /// (typing, conditional rows) and new on every new visit of a screen.
    #[test]
    fn control_ids_are_stable_within_a_visit_and_new_on_each_visit() {
        let _g = i18n::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        i18n::set_language("en");
        let be = dash();
        let (s, mut st) = (Session::new(), UiState::new());
        let pass_id = |s: &Session, st: &mut UiState| -> Option<egui::accesskit::NodeId> {
            s.frame(st, &be, vec![]);
            let nodes = s.frame(st, &be, vec![]);
            nodes.iter().find(|(_, n)| n.label() == Some(t("common.test_connection").as_ref())).map(|x| x.0)
        };
        st.tab = Tab::Settings;
        let first = pass_id(&s, &mut st).expect("Test button");
        st.draft.as_mut().unwrap().smb_server = "nas".into(); // conditional rows come and go inside the visit
        assert_eq!(pass_id(&s, &mut st), Some(first), "stable within a visit");
        st.draft.as_mut().unwrap().smb_server.clear();
        assert_eq!(pass_id(&s, &mut st), Some(first));
        st.tab = Tab::Dashboard;
        s.frame(&mut st, &be, vec![]);
        st.tab = Tab::Settings;
        let second = pass_id(&s, &mut st).expect("Test button");
        assert_ne!(first, second, "a returning control is a new node");
        assert_eq!(pass_id(&s, &mut st), Some(second));
    }

    /// RC7 R7-2: the selected tab is drawn with another style, but it is the same node: its id must not change when the tab switches.
    #[test]
    fn header_tab_ids_survive_switching_tabs() {
        let _g = i18n::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        i18n::set_language("en");
        let be = dash();
        let (s, mut st) = (Session::new(), UiState::new());
        let tab_ids = |s: &Session, st: &mut UiState| {
            s.frame(st, &be, vec![]);
            let mut v: Vec<_> = s.frame(st, &be, vec![]).into_iter().filter(|(_, n)| n.role() == egui::accesskit::Role::Tab).map(|(id, n)| (n.label().unwrap_or_default().to_string(), id)).collect();
            v.sort_by(|a, b| a.0.cmp(&b.0));
            v
        };
        let first = tab_ids(&s, &mut st);
        assert_eq!(first.len(), 3);
        for tab in [Tab::Settings, Tab::Logs, Tab::Dashboard] { st.tab = tab; assert_eq!(tab_ids(&s, &mut st), first, "tab ids changed after switching to another tab"); }
    }

    /// v2.1.0: server, user, password, then share and folder; the list and browse buttons sit under the share field.
    #[test]
    fn smb_fields_are_asked_in_order_in_wizard_and_settings() {
        let _g = i18n::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        i18n::set_language("en");
        let order = |texts: Vec<String>, password: &str| {
            let at = |want: &str| texts.iter().position(|x| x == want).unwrap_or_else(|| panic!("{want} missing in {texts:?}"));
            let v = [at("Server"), at("User name"), at(password), at("Share and folder"), at("Get share list"), at("Browse folder…")];
            assert!(v.windows(2).all(|w| w[0] < w[1]), "{v:?} {texts:?}");
        };
        let shot = |st: &mut UiState, be: &Fake| {
            let s = Session::new();
            s.frame(st, be, vec![]);
            let out = s.ctx.run_ui(egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(Default::default(), egui::vec2(900.0, 2400.0))), time: Some(20.0), ..Default::default() }, |ui| draw(ui, st, be));
            let mut texts = vec![];
            fn walk(s: &egui::Shape, v: &mut Vec<String>) { match s { egui::Shape::Text(t) => v.push(t.galley.text().to_string()), egui::Shape::Vec(x) => x.iter().for_each(|s| walk(s, v)), _ => {} } }
            out.shapes.iter().for_each(|c| walk(&c.shape, &mut texts));
            texts
        };
        let mut st = UiState::new();
        (st.wiz.step, st.wiz.dest_smb) = (2, true);
        order(shot(&mut st, &Fake { configured: false, ..Default::default() }), "Password");
        let mut st = UiState::new();
        st.tab = Tab::Settings;
        order(shot(&mut st, &dash()), "New password");
    }

    #[test]
    fn share_answers_fill_the_field_and_refuse_folders_outside_the_share() {
        let _g = i18n::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let key: ShareQuery = ("nas".into(), "kim".into(), "".into());
        let mut st = UiState::new();
        let reply = |got| ShareReply { query: ("nas".into(), "kim".into(), "".into()), got };
        let n = || Notice { label: "shares".into(), ok: true, code: None, message: String::new(), share: None };
        let ask = |st: &mut UiState| { st.shares.key = key.clone(); st.shares.pending = Some((true, "backup".into())); st.wiz.smb_share = "backup".into(); };
        let mut be = Fake { configured: false, ..Default::default() };
        ask(&mut st);
        absorb(&mut st, &be, Notice { share: Some(reply(ShareGot::List(vec![]))), ..n() });
        assert!(st.shares.status == Some(Msg::Key("common.share_none")) && st.shares.pending.is_none());
        be.pick = Some("/nowhere/share/dev/a".into());
        ask(&mut st);
        absorb(&mut st, &be, Notice { share: Some(reply(ShareGot::Root(BrowseMount::kept("/nowhere/share".into())))), ..n() });
        assert_eq!(st.wiz.smb_share, "backup/dev/a");
        be.pick = Some("/nowhere/other".into());
        ask(&mut st);
        absorb(&mut st, &be, Notice { share: Some(reply(ShareGot::Root(BrowseMount::kept("/nowhere/share".into())))), ..n() });
        assert!(st.wiz.smb_share == "backup" && st.shares.status == Some(Msg::Key("common.share_outside")));
        // an answer for a server that was edited meanwhile changes nothing
        ask(&mut st);
        st.shares.key.0 = "nas2".into();
        absorb(&mut st, &be, Notice { share: Some(reply(ShareGot::List(vec!["x".into()]))), ..n() });
        assert!(st.shares.list.as_ref().is_none_or(|l| l.is_empty()) && st.shares.pending.is_some());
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
        st.draft = Some(SettingsDraft { cfg: dash().cfg.unwrap(), scanners: String::new(), pins: String::new(), idle_hours: 24, idle_hours0: 24, pw_state: None, smb_pass: String::new(), smb_server: String::new(), smb_user: String::new(), smb_share: String::new(), smb_mount: String::new(), autostart: false });
        absorb(&mut st, &be, Notice { label: "save".into(), ok: false, code: Some("evicted_projects_exist".into()), message: "3".into(), share: None });
        assert_eq!(st.root_switch.as_ref().map(|r| r.0), Some(3));
        absorb(&mut st, &be, Notice { label: "save_restore".into(), ok: true, code: None, message: "{\"restart_required\":true}".into(), share: None });
        assert!(st.restart_needed && st.root_switch.is_none());
        absorb(&mut st, &be, Notice { label: "probe".into(), ok: false, code: None, message: "nope".into(), share: None });
        assert_eq!(st.wiz.probe.as_ref().map(|r| r.clone().map_err(|m| m.text())), Some(Err("nope".into())));
    }
    /// R7-4: the open language list is a focusable container and the first Tab stop: every focusable node in it has a name.
    #[test]
    fn open_language_list_has_no_unnamed_tab_stop() {
        let _g = i18n::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        i18n::set_language("en");
        let be = Fake { configured: false, ..dash() };
        let (s, mut st) = (Session::new(), UiState::new());
        s.frame(&mut st, &be, vec![]); let n = s.frame(&mut st, &be, vec![]);
        let c = n.iter().find(|(_, x)| x.role() == egui::accesskit::Role::ComboBox).unwrap();
        let b = c.1.bounds().unwrap(); let p = egui::pos2(((b.x0 + b.x1) / 2.0) as f32, ((b.y0 + b.y1) / 2.0) as f32);
        s.frame(&mut st, &be, vec![egui::Event::PointerMoved(p)]);
        for pressed in [true, false] { s.frame(&mut st, &be, vec![egui::Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() }]); }
        s.frame(&mut st, &be, vec![]);
        let n = s.frame(&mut st, &be, vec![]);
        assert!(n.iter().any(|(_, x)| x.label() == Some("Deutsch")), "the list is open");
        let unnamed: Vec<_> = n.iter().filter(|(_, x)| x.supports_action(egui::accesskit::Action::Focus) && x.role() != egui::accesskit::Role::ComboBox && x.label().is_none_or(|l| l.is_empty())).map(|(_, x)| x.role()).collect();
        assert!(unnamed.is_empty(), "unnamed focusable nodes: {unnamed:?}");
    }

    fn key(k: egui::Key) -> Vec<egui::Event> { vec![egui::Event::Key { key: k, physical_key: Some(k), pressed: true, repeat: false, modifiers: Default::default() }] }
    fn labels(n: &[(egui::accesskit::NodeId, egui::accesskit::Node)]) -> Vec<String> { n.iter().filter_map(|(_, x)| x.label().or(x.value()).map(String::from)).collect() }

    /// R8-L1: the "kept in recovered/" notice is an info line naming the folder, not a failure-labelled English error.
    #[test]
    fn recovered_notice_is_a_localized_info_line() {
        let _g = i18n::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let e = LogEntry { ts: 0, event: Event::Error { project: "p".into(), message: "/x/recovered/p-1".into(), code: "recovered".into() } };
        i18n::set_language("en");
        let en = log_parts(&e).1;
        i18n::set_language("de");
        let de = log_parts(&e).1;
        i18n::set_language("en");
        assert!(en.contains("/x/recovered/p-1") && en.contains("kept") && !en.contains("failed"), "{en}");
        assert!(de.contains("/x/recovered/p-1") && de != en, "{de}");
    }

    /// F: two live regions that start together are spoken one after the other (Orca drops the second inside 0.1 s).
    #[test]
    fn live_regions_start_one_at_a_time() {
        let ctx = egui::Context::default();
        let at = |t: f64, f: &mut dyn FnMut(&egui::Context)| { ctx.run_ui(egui::RawInput { time: Some(t), ..Default::default() }, |ui| f(ui.ctx())); };
        let (mut a, mut b) = (false, false);
        at(5.0, &mut |c| { a = live_gate(c, "a"); b = live_gate(c, "b"); });
        assert!(a && !b, "the second waits");
        at(5.1, &mut |c| { a = live_gate(c, "a"); b = live_gate(c, "b"); });
        assert!(a && !b, "the first stays on, the second still waits");
        at(5.4, &mut |c| { a = live_gate(c, "a"); b = live_gate(c, "b"); });
        assert!(a && b, "the second starts after 0.2 s");
    }

    /// R8-L2 (macOS): a stored test result is not announced again on a revisit; only a result that just arrived is live.
    #[test]
    fn stored_test_result_is_announced_once() {
        use egui::accesskit::Live;
        let _g = i18n::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        i18n::set_language("en");
        let be = dash();
        let (s, mut st) = (Session::new(), UiState::new());
        let live = |s: &Session, st: &mut UiState| s.frame(st, &be, vec![]).iter().filter(|(_, n)| n.live() == Some(Live::Polite) && (n.label() == Some(t("common.connected").as_ref()) || n.value() == Some(t("common.connected").as_ref()))).count();
        st.tab = Tab::Settings;
        st.probe_result = Some(Ok(())); st.probe_fresh = true;
        assert_eq!(live(&s, &mut st), 1, "a new result is spoken");
        assert_eq!(live(&s, &mut st), 0, "and not again while it stays");
        st.tab = Tab::Dashboard; live(&s, &mut st); st.tab = Tab::Settings;
        assert_eq!(live(&s, &mut st), 0, "nor on a revisit");
    }

    /// R8-L4 + R8-L3: Start hands the keyboard to the Dashboard tab, and Enter on a tab says "selected" through the hidden live note.
    #[test]
    fn start_focuses_the_main_screen_and_enter_on_a_tab_says_selected() {
        let _g = i18n::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        i18n::set_language("en");
        let (wiz, main) = (Fake { configured: false, ..dash() }, dash());
        let (s, mut st) = (Session::new(), UiState::new());
        st.focus_pending = false;
        s.frame(&mut st, &wiz, vec![]); s.frame(&mut st, &wiz, vec![]);
        s.ctx.memory_mut(|m| m.surrender_focus(m.focused().unwrap_or(egui::Id::NULL)));
        for _ in 0..3 { s.frame(&mut st, &main, vec![]); }
        assert!(s.ctx.memory(|m| m.focused()).is_some(), "the main screen has keyboard focus after Start");
        s.frame(&mut st, &main, key(egui::Key::Tab));
        s.frame(&mut st, &main, vec![]);
        s.frame(&mut st, &main, key(egui::Key::Enter));
        assert!(st.tab == Tab::Settings);
        let said = labels(&s.frame(&mut st, &main, vec![]));
        // Linux only: Orca is silent on Enter, so the app says it; macOS / Windows readers announce the selection event themselves (RC9 K4)
        assert_eq!(said.iter().any(|l| *l == t("common.selected")), cfg!(target_os = "linux"), "{said:?}");
    }

    /// RC13 O4: Enter on Next shows the next step with its first control focused in the SAME frame (no frame without focus).
    #[test]
    fn next_hands_focus_to_the_next_step_in_the_same_frame() {
        let _g = i18n::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        i18n::set_language("en");
        let wiz = Fake { configured: false, ..dash() };
        let (s, mut st) = (Session::new(), UiState::new());
        for _ in 0..4 { s.frame(&mut st, &wiz, vec![]); }
        assert!(s.ctx.memory(|m| m.focused()).is_some(), "Next has the focus at launch");
        let nodes = s.frame(&mut st, &wiz, key(egui::Key::Enter));
        assert_eq!(st.wiz.step, 1, "one Enter, one step");
        assert!(s.ctx.memory(|m| m.focused()).is_some(), "focus is set in the frame that shows the new step");
        assert!(nodes.iter().any(|(_, n)| n.label() == Some(t("common.projects_folder").as_ref()) || n.value().is_some()), "the new step was in this frame's tree");
    }

    /// RC9 K1: the secret-store failure is a code, so it follows a language switch.
    #[test]
    fn secret_store_code_is_localized() {
        let _g = i18n::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        i18n::set_language("en");
        let en = localize("secret_store", "ignored");
        i18n::set_language("de");
        let de = localize("secret_store", "ignored");
        i18n::set_language("en");
        assert_eq!(en, t("err.secret_store"));
        assert!(de != en && !de.contains("ignored"));
    }

    /// RC9 K3: a banner and a test result that arrive together are spoken one after the other.
    #[test]
    fn banner_and_test_result_do_not_start_together() {
        use egui::accesskit::Live;
        let _g = i18n::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        i18n::set_language("en");
        let be = dash();
        let (s, mut st) = (Session::new(), UiState::new());
        st.tab = Tab::Settings;
        s.frame(&mut st, &be, vec![]);
        let speaking = |n: &[(egui::accesskit::NodeId, egui::accesskit::Node)]| n.iter().filter(|(_, x)| x.live() == Some(Live::Polite) && x.label().or(x.value()).is_some_and(|l| !l.is_empty())).count();
        st.banner = Some((true, Msg::Key("settings.saved"))); st.probe_result = Some(Ok(())); st.probe_fresh = true;
        assert_eq!(speaking(&s.frame(&mut st, &be, vec![])), 1, "one starts now");
        let later: usize = (0..8).map(|_| speaking(&s.frame(&mut st, &be, vec![]))).sum();
        assert!(later >= 2, "the other follows after 0.2 s (banner stays live, the result is live for its frame)");
    }

    /// RC10 M1: a message held by the gate is not drawn yet, so its later appearance is a text change the screen reader speaks.
    #[test]
    fn held_message_appears_as_a_text_change() {
        let _g = i18n::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        i18n::set_language("en");
        let be = dash();
        let (s, mut st) = (Session::new(), UiState::new());
        st.tab = Tab::Settings;
        s.frame(&mut st, &be, vec![]);
        st.banner = Some((true, Msg::Key("settings.saved"))); st.probe_result = Some(Ok(())); st.probe_fresh = true;
        let seen = |n: &[(egui::accesskit::NodeId, egui::accesskit::Node)]| [t("settings.saved"), t("common.connected")].iter().filter(|w| n.iter().any(|(_, x)| x.label().or(x.value()) == Some(w.as_ref()))).count();
        assert_eq!(seen(&s.frame(&mut st, &be, vec![])), 1, "only the one that may speak is drawn");
        let mut both = false;
        for _ in 0..8 { both |= seen(&s.frame(&mut st, &be, vec![])) == 2; }
        assert!(both, "the held one is drawn once the gate opens");
    }

    /// RC10 M3 / M5: a failed autostart survives into the Dashboard banner; the socket-path code has its own sentence.
    #[test]
    fn autostart_error_moves_to_the_banner_and_socket_path_is_localized() {
        let _g = i18n::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        i18n::set_language("en");
        let be = Fake::default();
        let mut st = UiState::new();
        st.wiz.error = Some(Msg::Raw("autostart failed".into()));
        absorb(&mut st, &be, Notice { label: "setup".into(), ok: true, code: None, message: String::new(), share: None });
        assert!(st.wiz.error.is_none());
        assert_eq!(st.banner.as_ref().map(|b| (b.0, b.1.text())), Some((false, "autostart failed".to_string())));
        assert_eq!(localize("socket_path", ""), t("err.socket_path"));
        assert!(!localize("local_network", "").contains('(') && localize("local_network", "Unknown host").contains("(Unknown host)"));
    }

    /// RC9 K13: a visibly disabled button is disabled for assistive technology too.
    #[test]
    fn disabled_buttons_report_disabled() {
        let _g = i18n::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        i18n::set_language("en");
        let be = Fake { configured: false, ..dash() };
        let (s, mut st) = (Session::new(), UiState::new());
        st.wiz.step = 2;
        s.frame(&mut st, &be, vec![]);
        let n = s.frame(&mut st, &be, vec![]);
        let next = n.iter().find(|(_, x)| x.label() == Some(t("common.next").as_ref())).expect("Next");
        assert!(next.1.is_disabled(), "Next is not ready, so it must report disabled");
        let back = n.iter().find(|(_, x)| x.label() == Some(t("common.back").as_ref())).expect("Back");
        assert!(!back.1.is_disabled());
    }

    /// RC9 K11: Voice Control / dictation set a text field through SetValue and ReplaceSelectedText.
    #[test]
    fn text_fields_accept_set_value_and_replace_selected_text() {
        use egui::accesskit::{Action, ActionData, ActionRequest, TreeId};
        let _g = i18n::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        i18n::set_language("en");
        let be = dash();
        let (s, mut st) = (Session::new(), UiState::new());
        s.frame(&mut st, &be, vec![]);
        let n = s.frame(&mut st, &be, vec![]);
        let edit = n.iter().find(|(_, x)| x.role() == egui::accesskit::Role::TextInput && x.supports_action(Action::SetValue)).map(|x| x.0).expect("a text field offers SetValue");
        let req = |a: Action, v: &str| egui::Event::AccessKitActionRequest(ActionRequest { action: a, target_tree: TreeId::ROOT, target_node: edit, data: Some(ActionData::Value(v.into())) });
        s.frame(&mut st, &be, vec![req(Action::SetValue, "abc")]);
        assert_eq!(st.filter, "abc");
        s.frame(&mut st, &be, vec![req(Action::ReplaceSelectedText, "def")]);
        s.frame(&mut st, &be, vec![]);
        assert!(st.filter.contains("def"), "{}", st.filter);
    }

    /// RC9 K9: the hidden "selected" note is never a live region while it is empty.
    #[test]
    fn pick_note_is_never_an_empty_live_region() {
        use egui::accesskit::Live;
        let _g = i18n::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        i18n::set_language("en");
        let be = dash();
        let (s, mut st) = (Session::new(), UiState::new());
        for _ in 0..3 { let n = s.frame(&mut st, &be, vec![]); assert!(!n.iter().any(|(_, x)| x.live() == Some(Live::Polite) && x.label().or(x.value()).unwrap_or("").is_empty()), "empty live region"); }
        st.pick_note_until = 10.0 + 0.25;
        let on = s.frame(&mut st, &be, vec![]);
        assert!(on.iter().any(|(_, x)| x.live() == Some(Live::Polite) && x.label().or(x.value()) == Some(t("common.selected").as_ref())));
        for _ in 0..8 { s.frame(&mut st, &be, vec![]); }
        let off = s.frame(&mut st, &be, vec![]);
        assert!(!off.iter().any(|(_, x)| x.live() == Some(Live::Polite) && x.label().or(x.value()).unwrap_or("").is_empty()), "the cleared note must not be live");
    }

}
