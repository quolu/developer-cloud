//! The on-demand window: winit + egui + CPU rasteriser (softbuffer). The window exists only while open; closing it destroys it, the tray keeps the app resident.
use crate::app::AppBackend;
use crate::fonts;
use crate::i18n::{self, t};
use crate::tray::{Tray, TrayCmd, TrayStatus};
use crate::ui::{self, UiState};
use egui_software_backend::{BufferMutRef, ColorFieldOrder, EguiSoftwareRender};
use std::num::NonZeroU32;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};
use winit::application::ApplicationHandler;
use winit::event::{StartCause, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy, OwnedDisplayHandle};
use winit::window::{Window, WindowId};

pub enum UserEvent { Show, Quit, TogglePause, Wake, LanguageChanged, Status(TrayStatus), Access(egui_winit::accesskit_winit::Event) }

impl From<egui_winit::accesskit_winit::Event> for UserEvent { fn from(e: egui_winit::accesskit_winit::Event) -> Self { UserEvent::Access(e) } }

/// Field order matters: egui_winit, surface, then window (Wayland clipboard crashes otherwise).
struct Win { egui_winit: egui_winit::State, surface: softbuffer::Surface<OwnedDisplayHandle, Rc<Window>>, window: Rc<Window> }

struct Shell {
    ctx: egui::Context,
    sb: softbuffer::Context<OwnedDisplayHandle>,
    renderer: EguiSoftwareRender,
    ui: UiState,
    win: Option<Win>,
    tray: Option<Tray>,
    backend: Arc<AppBackend>,
    proxy: EventLoopProxy<UserEvent>,
    show_on_start: bool,
    next_wake: Instant,
    /// consecutive frames egui wanted at once; after a few, they are paced (a spinner asks every frame)
    burst: u8,
    /// (locale, all scripts) the egui fonts were last built for.
    fonts: Option<(String, bool)>,
}

pub fn run(backend: Arc<AppBackend>, show_on_start: bool) -> Result<(), String> {
    let el = EventLoop::<UserEvent>::with_user_event().build().map_err(|e| format!("event loop: {e}"))?;
    let proxy = el.create_proxy();
    backend.set_proxy(proxy.clone());
    #[cfg(unix)]
    { let p = proxy.clone(); quit_on_signals(move || { let _ = p.send_event(UserEvent::Quit); }); }
    let sb = softbuffer::Context::new(el.owned_display_handle()).map_err(|e| format!("softbuffer: {e}"))?;
    let ctx = egui::Context::default();
    let mut shell = Shell { ctx, sb, renderer: EguiSoftwareRender::new(ColorFieldOrder::Bgra), ui: UiState::new(), win: None, tray: None, backend, proxy, show_on_start, next_wake: Instant::now(), burst: 0, fonts: None };
    el.run_app(&mut shell).map_err(|e| format!("event loop: {e}"))
}

impl Shell {
    fn open_window(&mut self, el: &ActiveEventLoop) {
        if let Some(w) = &self.win { w.window.set_visible(true); w.window.focus_window(); return; }
        let icon = winit::window::Icon::from_rgba(crate::tray::icon_rgba_n(crate::tray::IconState::Idle, 64), 64, 64).ok();
        let attrs = Window::default_attributes().with_title(t("app.name")).with_window_icon(icon).with_visible(false).with_inner_size(winit::dpi::LogicalSize::new(880.0, 620.0)).with_min_inner_size(winit::dpi::LogicalSize::new(780.0, 540.0));
        let Ok(window) = el.create_window(attrs).map(Rc::new) else { return };
        let Ok(surface) = softbuffer::Surface::new(&self.sb, window.clone()) else { return };
        let mut egui_winit = egui_winit::State::new(self.ctx.clone(), egui::ViewportId::ROOT, &window, Some(window.scale_factor() as f32), None, None);
        // Screen readers (VoiceOver, UI Automation, AT-SPI) attach before the window is shown, as accesskit_winit requires.
        egui_winit.init_accesskit(el, &window, self.proxy.clone());
        window.set_visible(true);
        window.request_redraw();
        self.win = Some(Win { egui_winit, surface, window });
    }

    fn redraw(&mut self) {
        let Some(w) = self.win.as_mut() else { return };
        let size = w.window.inner_size();
        let (Some(wd), Some(ht)) = (NonZeroU32::new(size.width), NonZeroU32::new(size.height)) else { return };
        if w.surface.resize(wd, ht).is_err() { return; }
        let want = (i18n::current().to_string(), self.ui.wants_all_scripts(self.backend.is_configured()));
        if self.fonts.as_ref() != Some(&want) { fonts::install(&self.ctx, &want.0, want.1); self.fonts = Some(want); w.window.request_redraw(); }
        let input = w.egui_winit.take_egui_input(&w.window);
        let (st, be) = (&mut self.ui, &*self.backend);
        if std::env::var_os("DEVCLOUD_TRACE").is_some() { eprintln!("[trace] frame"); }
        let out = self.ctx.run_ui(input, |ui| ui::draw(ui, st, be));
        w.egui_winit.handle_platform_output(&w.window, out.platform_output);
        let prims = self.ctx.tessellate(out.shapes, out.pixels_per_point);
        if let Ok(mut buf) = w.surface.buffer_mut() {
            buf.fill(0xFF12151C);
            let mut r = BufferMutRef::new(bytemuck::cast_slice_mut(&mut buf), wd.get() as usize, ht.get() as usize);
            self.renderer.render(&mut r, &prims, &out.textures_delta, out.pixels_per_point);
            let _ = buf.present();
        }
        let delay = out.viewport_output.values().next().map_or(Duration::from_millis(500), |v| v.repaint_delay);
        // a frame egui wants at once is drawn at once (a focus scroll takes two); only a long run of them is paced. The wake-up deadline is fixed:
        // about_to_wait must not push it back, or a steady stream of events starves the frame egui asked for (RC13 F2)
        let (now, wake) = pace(delay, &mut self.burst);
        if now { w.window.request_redraw(); }
        self.next_wake = Instant::now() + wake;
    }
}

/// SIGTERM / SIGINT (service manager stop, logout, Ctrl-C) call `on_signal` from a normal thread; the handler itself only writes one byte to a pipe
/// (the one thing a handler may safely do). The app passes the Quit path, so a signal ends it like the tray's Quit.
#[cfg(unix)]
fn quit_on_signals(on_signal: impl Fn() + Send + 'static) {
    use std::sync::atomic::{AtomicI32, Ordering};
    static WRITE_FD: AtomicI32 = AtomicI32::new(-1);
    extern "C" fn handler(_: libc::c_int) { let fd = WRITE_FD.load(Ordering::Relaxed); if fd >= 0 { unsafe { libc::write(fd, [1u8].as_ptr().cast(), 1); } } }
    let mut fds = [0 as libc::c_int; 2];
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 { return; }
    WRITE_FD.store(fds[1], Ordering::Relaxed);
    for s in [libc::SIGTERM, libc::SIGINT] { unsafe { libc::signal(s, handler as extern "C" fn(libc::c_int) as libc::sighandler_t); } }
    let rfd = fds[0];
    std::thread::spawn(move || { let mut b = [0u8; 1]; while unsafe { libc::read(rfd, b.as_mut_ptr().cast(), 1) } >= 0 { on_signal(); } });
}

/// Longest sleep with nothing to show: egui says "never" when idle, and every event (engine status, input, notices) wakes the loop by itself. Only clock-based
/// labels ("5 min ago") need a visit now and then. A wake every 500 ms redrew the whole window twice a second for nothing (9.4 % of a core on a Retina Mac).
const IDLE_WAKE: Duration = Duration::from_secs(10);

/// What to do after a frame: (draw again right now, wake-up delay). A frame egui wants at once is drawn at once (a focus scroll takes two);
/// only a long run of them is paced, because a spinner asks every frame.
fn pace(delay: Duration, burst: &mut u8) -> (bool, Duration) {
    *burst = if delay.is_zero() { burst.saturating_add(1) } else { 0 };
    (delay.is_zero() && *burst <= 4, delay.clamp(Duration::from_millis(16), IDLE_WAKE))
}

#[cfg(test)]
mod tests {
    use super::*;
    /// A SIGTERM reaches the Quit callback (the handler stays installed, so the test process is not killed).
    #[cfg(unix)]
    #[test]
    fn sigterm_runs_the_quit_callback() {
        let (tx, rx) = std::sync::mpsc::channel();
        quit_on_signals(move || { let _ = tx.send(()); });
        unsafe { libc::raise(libc::SIGTERM); }
        rx.recv_timeout(Duration::from_secs(5)).expect("the signal arrives as a normal callback");
    }
    /// RC13 F2: the real loop needs a display, so its pacing is a pure function; the deadline it returns is what about_to_wait now uses unchanged.
    #[test]
    fn frames_wanted_at_once_are_drawn_at_once_and_long_runs_are_paced() {
        let mut b = 0;
        let run: Vec<bool> = (0..6).map(|_| pace(Duration::ZERO, &mut b).0).collect();
        assert_eq!(run, [true, true, true, true, false, false]);
        assert_eq!(pace(Duration::MAX, &mut b), (false, IDLE_WAKE), "an idle window sleeps long, it does not redraw twice a second");
        assert_eq!(b, 0, "an idle frame ends the run");
        assert_eq!(pace(Duration::ZERO, &mut b).1, Duration::from_millis(16));
    }
}

impl ApplicationHandler<UserEvent> for Shell {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.tray.is_none() {
            let p = self.proxy.clone();
            self.tray = Tray::new(move |c| { let _ = p.send_event(match c { TrayCmd::Show => UserEvent::Show, TrayCmd::TogglePause => UserEvent::TogglePause, TrayCmd::Quit => UserEvent::Quit }); });
        }
        if self.show_on_start || !self.backend.is_configured() { self.show_on_start = false; self.open_window(el); }
    }

    fn user_event(&mut self, el: &ActiveEventLoop, e: UserEvent) {
        match e {
            UserEvent::Show => self.open_window(el),
            UserEvent::Quit => { self.backend.shutdown(); el.exit(); }
            UserEvent::TogglePause => self.backend.toggle_pause(),
            UserEvent::LanguageChanged => {
                if let Some(t) = &self.tray { t.set(&self.backend.tray_status()); }
                if let Some(w) = &self.win { w.window.set_title(&t("app.name")); w.window.request_redraw(); }
            }
            UserEvent::Access(ev) => {
                use egui_winit::accesskit_winit::WindowEvent as A;
                match ev.window_event {
                    A::InitialTreeRequested => { self.ctx.enable_accesskit(); self.ctx.request_repaint(); }
                    A::ActionRequested(req) => { if let Some(w) = self.win.as_mut() { w.egui_winit.on_accesskit_action_request(req); w.window.request_redraw(); } }
                    A::AccessibilityDeactivated => self.ctx.disable_accesskit(),
                }
            }
            UserEvent::Wake => { if let Some(w) = &self.win { w.window.request_redraw(); } }
            UserEvent::Status(s) => { if let Some(t) = &self.tray { t.set(&s); } if let Some(w) = &self.win { w.window.request_redraw(); } }
        }
    }

    fn window_event(&mut self, _el: &ActiveEventLoop, id: WindowId, ev: WindowEvent) {
        let Some(w) = self.win.as_mut().filter(|w| w.window.id() == id) else { return };
        match ev {
            WindowEvent::CloseRequested => { self.win = None; } // window and its memory go away; the tray stays
            WindowEvent::RedrawRequested => self.redraw(),
            ev => { if w.egui_winit.on_window_event(&w.window, &ev).repaint { w.window.request_redraw(); } }
        }
    }

    fn new_events(&mut self, _el: &ActiveEventLoop, cause: StartCause) {
        if let (StartCause::ResumeTimeReached { .. }, Some(w)) = (cause, &self.win) { w.window.request_redraw(); }
    }

    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        el.set_control_flow(if self.win.is_some() { ControlFlow::WaitUntil(self.next_wake) } else { ControlFlow::Wait });
    }
}
