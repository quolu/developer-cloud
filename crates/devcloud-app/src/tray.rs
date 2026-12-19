//! Tray / menu bar icon. Linux: pure-Rust StatusNotifierItem over D-Bus (ksni, no GTK). macOS/Windows: tray-icon. The icon is drawn in code (no image assets).
use crate::i18n::t;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum IconState { Idle, Paused, Offline, Setup }

#[derive(Clone, Debug)]
pub struct TrayStatus { pub icon: IconState, pub title: String, pub lines: Vec<String>, pub paused: bool, /// the engine failed to start: nothing to pause
    pub failed: bool }

#[derive(Clone, Copy, Debug)]
pub enum TrayCmd { Show, TogglePause, Quit }

/// `n`x`n` RGBA: a colored disc with a white cloud; the color says the state. Drawn in code, so there are no image assets.
pub fn icon_rgba_n(s: IconState, n: usize) -> Vec<u8> {
    let col = match s { IconState::Idle => [38, 132, 255], IconState::Paused => [120, 124, 132], IconState::Offline => [224, 140, 24], IconState::Setup => [150, 90, 200] };
    let k = n as f32 / 32.0;
    let mut v = vec![0u8; n * n * 4];
    let inside = |x: f32, y: f32, cx: f32, cy: f32, r: f32| (x - cx * k).powi(2) + (y - cy * k).powi(2) <= (r * k).powi(2);
    for y in 0..n { for x in 0..n {
        let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
        let cloud = inside(fx, fy, 12.0, 18.0, 5.5) || inside(fx, fy, 18.5, 14.5, 7.0) || inside(fx, fy, 24.0, 18.5, 4.5) || (fx > 12.0 * k && fx < 24.0 * k && fy > 18.0 * k && fy < 23.0 * k);
        let p = (y * n + x) * 4;
        if cloud && inside(fx, fy, 16.0, 16.0, 15.0) { v[p..p + 4].copy_from_slice(&[255, 255, 255, 255]); }
        else if inside(fx, fy, 16.0, 16.0, 15.5) { v[p..p + 3].copy_from_slice(&col); v[p + 3] = 255; }
    } }
    v
}

#[allow(dead_code)] // the macOS / Windows tray draws it; Linux shows title and description separately
/// At most `max` characters; a longer text ends in "…" instead of being cut mid-sentence.
pub fn ellipsize(s: &str, max: usize) -> String {
    if s.chars().count() <= max { return s.to_string(); }
    s.chars().take(max - 1).chain(std::iter::once('…')).collect()
}

/// Hover text: the title, then the status lines. Windows shows at most 127 UTF-16 units (it cuts silently), so a longer text is
/// shortened at a character boundary with "…" instead, keeping the title and the first lines whole.
pub fn tooltip_text(s: &TrayStatus, limit: usize) -> String {
    let full = format!("{}\n{}", s.title, s.lines.join("\n"));
    if full.encode_utf16().count() <= limit { return full; }
    let mut out = String::new();
    let mut n = 0;
    for c in full.chars() {
        n += c.len_utf16();
        if n > limit - 1 { break; }
        out.push(c);
    }
    out.push('…');
    out
}

pub fn icon_rgba(s: IconState) -> Vec<u8> { icon_rgba_n(s, 32) }

/// For packaging scripts: the app icon as a PNG (`devcloud-app --write-icon 512 icon.png`).
pub fn write_icon_png(n: u32, path: &std::path::Path) -> Result<(), String> {
    let f = std::fs::File::create(path).map_err(|e| e.to_string())?;
    let mut enc = png::Encoder::new(std::io::BufWriter::new(f), n, n);
    enc.set_color(png::ColorType::Rgba); enc.set_depth(png::BitDepth::Eight);
    enc.write_header().and_then(|mut w| w.write_image_data(&icon_rgba_n(IconState::Idle, n as usize))).map_err(|e| e.to_string())
}

pub struct Tray(Inner);
impl Tray {
    /// None = no tray available (the app still works through its window and control socket).
    pub fn new(on_cmd: impl Fn(TrayCmd) + Send + Sync + 'static) -> Option<Tray> { Inner::new(std::sync::Arc::new(on_cmd)).map(Tray) }
    pub fn set(&self, s: &TrayStatus) { self.0.set(s) }
}

#[cfg(target_os = "linux")]
use linux::Inner;
#[cfg(any(target_os = "macos", windows))]
use desktop::Inner;

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use ksni::blocking::{Handle, TrayMethods};
    use std::sync::{Arc, Mutex};

    struct Dc { s: TrayStatus, cb: Arc<dyn Fn(TrayCmd) + Send + Sync> }
    impl ksni::Tray for Dc {
        fn id(&self) -> String { "devcloud".into() }
        fn title(&self) -> String { self.s.title.clone() }
        fn icon_pixmap(&self) -> Vec<ksni::Icon> {
            // StatusNotifierItem wants ARGB32 in network byte order
            let rgba = icon_rgba(self.s.icon);
            vec![ksni::Icon { width: 32, height: 32, data: rgba.chunks(4).flat_map(|p| [p[3], p[0], p[1], p[2]]).collect() }]
        }
        fn tool_tip(&self) -> ksni::ToolTip { ksni::ToolTip { title: self.s.title.clone(), description: self.s.lines.join("\n"), ..Default::default() } }
        fn activate(&mut self, _x: i32, _y: i32) { (self.cb)(TrayCmd::Show) }
        fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
            use ksni::menu::StandardItem;
            let mut m: Vec<ksni::MenuItem<Self>> = vec![StandardItem { label: t("tray.open"), activate: Box::new(|t: &mut Self| (t.cb)(TrayCmd::Show)), ..Default::default() }.into()];
            for l in &self.s.lines { m.push(StandardItem { label: l.clone(), enabled: false, ..Default::default() }.into()); }
            m.push(ksni::MenuItem::Separator);
            if !self.s.failed { m.push(StandardItem { label: t(if self.s.paused { "tray.resume" } else { "tray.pause" }), activate: Box::new(|t: &mut Self| (t.cb)(TrayCmd::TogglePause)), ..Default::default() }.into()); }
            m.push(StandardItem { label: t("tray.quit"), activate: Box::new(|t: &mut Self| (t.cb)(TrayCmd::Quit)), ..Default::default() }.into());
            m
        }
    }

    pub struct Inner { h: Arc<Mutex<Option<Handle<Dc>>>>, last: Arc<Mutex<TrayStatus>> }
    impl Inner {
        pub fn new(cb: Arc<dyn Fn(TrayCmd) + Send + Sync>) -> Option<Inner> {
            let first = TrayStatus { icon: IconState::Setup, title: t("app.name"), lines: vec![], paused: false, failed: false };
            let (h, last) = (Arc::new(Mutex::new(None)), Arc::new(Mutex::new(first.clone())));
            // A desktop without a StatusNotifier host (minimal WM) must not break the app: keep retrying quietly.
            let (h2, last2) = (h.clone(), last.clone());
            std::thread::spawn(move || loop {
                if h2.lock().unwrap().is_none() {
                    let s = last2.lock().unwrap().clone();
                    if let Ok(handle) = (Dc { s, cb: cb.clone() }).spawn() { *h2.lock().unwrap() = Some(handle); }
                }
                std::thread::sleep(std::time::Duration::from_secs(30));
            });
            Some(Inner { h, last })
        }
        pub fn set(&self, s: &TrayStatus) {
            *self.last.lock().unwrap() = s.clone();
            if let Some(h) = &*self.h.lock().unwrap() { let s = s.clone(); h.update(move |t: &mut Dc| t.s = s); }
        }
    }
}

#[cfg(any(target_os = "macos", windows))]
mod desktop {
    use super::*;
    use std::sync::Arc;
    use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
    use tray_icon::{Icon, TrayIcon, TrayIconBuilder, TrayIconEvent};

    pub struct Inner { icon: TrayIcon, open: MenuItem, pause: MenuItem, status: MenuItem, quit: MenuItem }
    impl Inner {
        /// Must run on the main thread after the event loop started (macOS NSStatusItem rule).
        pub fn new(cb: Arc<dyn Fn(TrayCmd) + Send + Sync>) -> Option<Inner> {
            let menu = Menu::new();
            let (open, status, pause, quit) = (MenuItem::new(t("tray.open"), true, None), MenuItem::new(t("tray.starting"), false, None), MenuItem::new(t("tray.pause"), true, None), MenuItem::new(t("tray.quit"), true, None));
            menu.append_items(&[&open, &status, &PredefinedMenuItem::separator(), &pause, &quit]).ok()?;
            let ids = (open.id().clone(), pause.id().clone(), quit.id().clone());
            let c = cb.clone();
            MenuEvent::set_event_handler(Some(Arc::new(move |e: MenuEvent| { if e.id == ids.0 { c(TrayCmd::Show) } else if e.id == ids.1 { c(TrayCmd::TogglePause) } else if e.id == ids.2 { c(TrayCmd::Quit) } })));
            let c = cb.clone();
            TrayIconEvent::set_event_handler(Some(move |e: TrayIconEvent| { if let TrayIconEvent::Click { button: tray_icon::MouseButton::Left, button_state: tray_icon::MouseButtonState::Up, .. } = e { c(TrayCmd::Show) } }));
            let icon = TrayIconBuilder::new().with_menu(Box::new(menu)).with_tooltip(t("app.name")).with_icon(Icon::from_rgba(icon_rgba(IconState::Setup), 32, 32).ok()?).build().ok()?;
            Some(Inner { icon, open, pause, status, quit })
        }
        pub fn set(&self, s: &TrayStatus) {
            let _ = self.icon.set_icon(Icon::from_rgba(icon_rgba(s.icon), 32, 32).ok());
            let _ = self.icon.set_tooltip(Some(tooltip_text(s, if cfg!(windows) { 127 } else { usize::MAX })));
            // a failed start shows its title ("could not start") above the reason, as the tooltip does
            self.status.set_text(match (s.lines.first(), s.failed) { (Some(l), true) => format!("{}: {l}", s.title), (Some(l), false) => l.clone(), (None, _) => s.title.clone() });
            self.pause.set_text(t(if s.paused { "tray.resume" } else { "tray.pause" }));
            self.pause.set_enabled(!s.failed);
            self.open.set_text(t("tray.open"));
            self.quit.set_text(t("tray.quit"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_reason_ends_in_an_ellipsis() {
        assert_eq!(ellipsize("abc", 5), "abc");
        let l = ellipsize(&"あ".repeat(130), 120);
        assert_eq!(l.chars().count(), 120);
        assert!(l.ends_with('…'));
    }

    #[test]
    fn tooltip_fits_the_windows_limit_without_cutting_the_title() {
        let s = TrayStatus { icon: IconState::Offline, title: "Developer Cloud could not start".into(), lines: vec!["あ".repeat(200)], paused: false, failed: true };
        let t = tooltip_text(&s, 127);
        assert!(t.encode_utf16().count() <= 127 && t.ends_with('…') && t.starts_with("Developer Cloud could not start\n"));
        let short = TrayStatus { lines: vec!["ok".into()], ..s };
        assert_eq!(tooltip_text(&short, 127), "Developer Cloud could not start\nok");
    }
}
