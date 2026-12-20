//! Look of the whole app: one dark palette (text contrast >= 4.5:1 everywhere), type scale, cards, buttons and badges.
use egui::{Color32, CornerRadius, Margin, RichText, Stroke, Vec2};

pub const BG: Color32 = Color32::from_rgb(0x12, 0x15, 0x1C);
pub const PANEL: Color32 = Color32::from_rgb(0x16, 0x1A, 0x23);
pub const CARD: Color32 = Color32::from_rgb(0x1B, 0x20, 0x2B);
pub const CARD_BORDER: Color32 = Color32::from_rgb(0x2D, 0x35, 0x45);
pub const INPUT: Color32 = Color32::from_rgb(0x14, 0x18, 0x21);
pub const INPUT_BORDER: Color32 = Color32::from_rgb(0x3A, 0x45, 0x59);
pub const TEXT: Color32 = Color32::from_rgb(0xF3, 0xF6, 0xFC);
pub const TEXT2: Color32 = Color32::from_rgb(0xC2, 0xCC, 0xE0);
pub const BLUE: Color32 = Color32::from_rgb(0x25, 0x63, 0xEB);
const BLUE_HOVER: Color32 = Color32::from_rgb(0x3B, 0x82, 0xF6);
const BLUE_ACTIVE: Color32 = Color32::from_rgb(0x1D, 0x4E, 0xD8);
pub const GREEN: Color32 = Color32::from_rgb(0x22, 0xC5, 0x5E);
pub const AMBER: Color32 = Color32::from_rgb(0xF5, 0x9E, 0x0B);
/// Coral, lightened from #EF4444 so text on cards keeps 4.5:1.
pub const RED: Color32 = Color32::from_rgb(0xF8, 0x71, 0x71);
pub const VIOLET: Color32 = Color32::from_rgb(0xA7, 0x8B, 0xFA);
pub const SKY: Color32 = Color32::from_rgb(0x60, 0xA5, 0xFA);
#[allow(dead_code)] // macOS-only callout
pub const CALLOUT_FILL: Color32 = Color32::from_rgb(0x2B, 0x22, 0x12);
#[allow(dead_code)]
pub const CALLOUT_BORDER: Color32 = Color32::from_rgb(0x85, 0x4D, 0x0E);
#[allow(dead_code)]
pub const CALLOUT_TEXT: Color32 = Color32::from_rgb(0xFD, 0xE6, 0x8A);

pub fn apply(ctx: &egui::Context) {
    let mut v = egui::Visuals::dark();
    v.override_text_color = Some(TEXT);
    v.panel_fill = BG;
    v.window_fill = CARD;
    v.window_stroke = Stroke::new(1.0_f32, CARD_BORDER);
    v.extreme_bg_color = INPUT;
    v.faint_bg_color = Color32::from_rgb(0x20, 0x26, 0x33);
    v.selection.bg_fill = BLUE;
    v.selection.stroke = Stroke::new(1.0_f32, Color32::WHITE);
    v.hyperlink_color = SKY;
    let r = CornerRadius::same(8);
    v.window_corner_radius = CornerRadius::same(10);
    let w = &mut v.widgets;
    w.noninteractive.bg_fill = CARD;
    w.noninteractive.bg_stroke = Stroke::new(1.0_f32, CARD_BORDER);
    w.noninteractive.fg_stroke = Stroke::new(1.0_f32, TEXT);
    for (s, fill, stroke) in [(&mut w.inactive, Color32::from_rgb(0x26, 0x2E, 0x3D), INPUT_BORDER), (&mut w.hovered, Color32::from_rgb(0x30, 0x3A, 0x4D), Color32::from_rgb(0x5A, 0x68, 0x82)), (&mut w.active, Color32::from_rgb(0x1F, 0x26, 0x33), BLUE), (&mut w.open, Color32::from_rgb(0x26, 0x2E, 0x3D), INPUT_BORDER)] {
        s.bg_fill = fill; s.weak_bg_fill = fill; s.bg_stroke = Stroke::new(1.0_f32, stroke); s.fg_stroke = Stroke::new(1.5_f32, TEXT); s.corner_radius = r;
    }
    w.noninteractive.corner_radius = r;
    // egui draws keyboard focus (radio circles, checkboxes, links, buttons) with the active style: a 2 px light ring is visible on cards
    w.active.bg_stroke = Stroke::new(2.0_f32, SKY);
    ctx.set_visuals(v);
    ctx.global_style_mut(|st| {
        use egui::{FontFamily::Proportional as P, FontFamily::Monospace as M, FontId, TextStyle::*};
        st.text_styles = [(Heading, FontId::new(22.0, P)), (Body, FontId::new(15.0, P)), (Button, FontId::new(15.0, P)), (Small, FontId::new(13.0, P)), (Monospace, FontId::new(13.5, M))].into();
        st.spacing.item_spacing = Vec2::new(10.0, 10.0);
        st.spacing.button_padding = Vec2::new(14.0, 7.0);
        st.spacing.interact_size.y = 32.0;
        st.spacing.text_edit_width = 220.0;
        st.scroll_animation = egui::style::ScrollAnimation::none(); // focus scrolls land in one frame (RC13 F2)
    });
}

pub fn secondary(s: impl Into<String>) -> RichText { RichText::new(s).color(TEXT2) }
pub fn title(s: impl Into<String>) -> RichText { RichText::new(s).size(15.5).strong() }

pub fn card<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    egui::Frame::new().fill(CARD).stroke(Stroke::new(1.0_f32, CARD_BORDER)).corner_radius(10).inner_margin(Margin::same(18)).show(ui, |ui| { ui.set_width(ui.available_width()); add(ui) }).inner
}

#[allow(dead_code)] // macOS-only callout
pub fn callout(ui: &mut egui::Ui, text: &str) {
    egui::Frame::new().fill(CALLOUT_FILL).stroke(Stroke::new(1.0_f32, CALLOUT_BORDER)).corner_radius(10).inner_margin(Margin::same(14)).show(ui, |ui| { ui.set_width(ui.available_width()); ui.label(RichText::new(text).color(CALLOUT_TEXT)); });
}

/// Blue call-to-action button.
pub fn primary(ui: &mut egui::Ui, text: &str, min: Vec2, enabled: bool) -> egui::Response {
    ui.add_enabled_ui(enabled, |ui| {
        let w = &mut ui.visuals_mut().widgets;
        for (s, c) in [(&mut w.inactive, BLUE), (&mut w.hovered, BLUE_HOVER), (&mut w.active, BLUE_ACTIVE)] { s.weak_bg_fill = c; s.bg_fill = c; s.bg_stroke = Stroke::new(1.0_f32, c); s.fg_stroke = Stroke::new(1.5_f32, Color32::WHITE); }
        // egui draws the keyboard-focus ring with the active style's stroke: on blue it must be a visible ring, not the fill colour
        w.active.bg_stroke = Stroke::new(2.0_f32, Color32::WHITE);
        ui.add(egui::Button::new(RichText::new(text).color(Color32::WHITE).strong()).min_size(min))
    }).inner
}

/// Always inside the same enabled-scope as `primary`: egui adds the widget directly when `add_enabled(true)`, so a button that toggles enabled/disabled or
/// switches between this and `primary` (the selected tab) would change its widget id, and Orca drops the replaced node (RC7 R7-2).
pub fn button(ui: &mut egui::Ui, text: &str, min: Vec2, enabled: bool) -> egui::Response { ui.add_enabled_ui(enabled, |ui| ui.add(egui::Button::new(text).min_size(min))).inner }

/// A plain button with the same stable-id scope (see `button`).
pub fn plain(ui: &mut egui::Ui, text: &str, enabled: bool) -> egui::Response { ui.add_enabled_ui(enabled, |ui| ui.add(egui::Button::new(text))).inner }

fn mix(a: Color32, b: Color32, t: f32) -> Color32 { let f = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8; Color32::from_rgb(f(a.r(), b.r()), f(a.g(), b.g()), f(a.b(), b.b())) }

/// (opaque fill, text) of a badge: the fill is solid, so the contrast is the same on a card and on a striped row.
pub fn badge_colors(col: Color32) -> (Color32, Color32) { (mix(CARD, col, 0.22), mix(col, Color32::WHITE, 0.45)) }

/// Rounded tinted label: the colour carries the state, the word says it too.
pub fn badge(ui: &mut egui::Ui, text: &str, col: Color32) {
    // The "●" of the catalog text is painted: egui's built-in fonts have no such glyph.
    let (dot, word) = match text.strip_prefix("● ") { Some(w) => (true, w), None => (false, text) };
    let (fill, fg) = badge_colors(col);
    egui::Frame::new().fill(fill).corner_radius(12).inner_margin(Margin::symmetric(10, 3)).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let dot_ui = |ui: &mut egui::Ui| { let (r, _) = ui.allocate_exact_size(Vec2::splat(9.0), egui::Sense::hover()); ui.painter().circle_filled(r.center(), 4.5, col); };
            let rtl = ui.layout().main_dir() == egui::Direction::RightToLeft; // the dot stays on the left of the word either way
            if dot && !rtl { dot_ui(ui); }
            ui.label(RichText::new(word).color(fg).strong());
            if dot && rtl { dot_ui(ui); }
        });
    });
}

/// The cloud icon as a small texture (created once per context).
pub fn app_icon(ctx: &egui::Context, size: f32) -> egui::Image<'static> {
    let id = egui::Id::new("devcloud-app-icon");
    let tex = ctx.data_mut(|d| d.get_temp::<egui::TextureHandle>(id));
    let tex = tex.unwrap_or_else(|| {
        let img = egui::ColorImage::from_rgba_unmultiplied([64, 64], &crate::tray::icon_rgba_n(crate::tray::IconState::Idle, 64));
        let h = ctx.load_texture("devcloud-app-icon", img, egui::TextureOptions::LINEAR);
        ctx.data_mut(|d| d.insert_temp(id, h.clone()));
        h
    });
    egui::Image::new(&tex).fit_to_exact_size(Vec2::splat(size)).into()
}

#[cfg(test)]
mod tests {
    use super::*;
    fn lum(c: Color32) -> f32 { let f = |v: u8| { let s = v as f32 / 255.0; if s <= 0.03928 { s / 12.92 } else { ((s + 0.055) / 1.055).powf(2.4) } }; 0.2126 * f(c.r()) + 0.7152 * f(c.g()) + 0.0722 * f(c.b()) }
    fn ratio(a: Color32, b: Color32) -> f32 { let (x, y) = (lum(a), lum(b)); (x.max(y) + 0.05) / (x.min(y) + 0.05) }

    #[test]
    fn every_badge_meets_aa_on_cards_and_striped_rows() {
        let stripe = Color32::from_rgb(32, 38, 51);
        for (col, name) in [(GREEN, "online"), (AMBER, "paused"), (RED, "offline"), (SKY, "archive"), (VIOLET, "pinned")] {
            let (fill, fg) = badge_colors(col);
            assert_eq!(fill.a(), 255, "{name}: opaque fill");
            for (bg, on) in [(CARD, "card"), (stripe, "stripe")] {
                let shown = if fill.a() == 255 { fill } else { mix(bg, fill, fill.a() as f32 / 255.0) };
                assert!(ratio(fg, shown) >= 4.5, "{name} on {on}: {:.2}", ratio(fg, shown));
            }
        }
    }

    #[test]
    fn palette_meets_wcag_aa() {
        for (fg, bg, name) in [(TEXT, BG, "text/bg"), (TEXT, CARD, "text/card"), (TEXT2, CARD, "secondary/card"), (TEXT2, BG, "secondary/bg"), (Color32::WHITE, BLUE, "cta"), (CALLOUT_TEXT, CALLOUT_FILL, "callout"), (TEXT, INPUT, "input")] {
            assert!(ratio(fg, bg) >= 4.5, "{name}: {:.2}", ratio(fg, bg));
        }
    }
}

// ---------------------------------------------------------------- spinner: animated without re-running the UI

/// Where one spinner is on screen. The widget only reserves its space and registers this; the window paints it after the egui shapes are tessellated,
/// so an animation-only frame (nothing but a spinner changed) redraws the spinner alone instead of laying out and tessellating the whole window.
#[derive(Clone, Debug, PartialEq)]
pub struct SpinnerSpec { pub center: egui::Pos2, pub radius: f32, pub color: Color32, pub clip: egui::Rect }

thread_local! { static SPINNERS: std::cell::RefCell<Vec<SpinnerSpec>> = const { std::cell::RefCell::new(Vec::new()) }; }

/// Drop-in for `ui.spinner()`: same size, color and accessibility role as egui's, but it does not ask egui for a repaint.
pub fn spinner(ui: &mut egui::Ui) -> egui::Response {
    let size = ui.style().spacing.interact_size.y;
    let (rect, response) = ui.allocate_exact_size(egui::vec2(size, size), egui::Sense::hover());
    response.widget_info(|| egui::WidgetInfo::new(egui::WidgetType::ProgressIndicator));
    if ui.is_rect_visible(rect) {
        let spec = SpinnerSpec { center: rect.center(), radius: rect.height().min(rect.width()) / 2.0 - 2.0, color: ui.visuals().strong_text_color(), clip: ui.clip_rect() };
        SPINNERS.with(|s| s.borrow_mut().push(spec));
    }
    response
}

/// The spinners drawn by the frame that just ran (and forgets them): call once before a frame to reset, once after to collect.
pub fn take_spinners() -> Vec<SpinnerSpec> { SPINNERS.with(|s| std::mem::take(&mut *s.borrow_mut())) }

/// egui's own spinner arc at `time` seconds, one clipped shape per spinner.
pub fn spinner_shapes(specs: &[SpinnerSpec], time: f64) -> Vec<egui::epaint::ClippedShape> {
    specs.iter().map(|s| {
        let n = (s.radius.round() as u32).clamp(8, 128);
        let start = time * std::f64::consts::TAU;
        let end = start + 240f64.to_radians() * time.sin();
        let pts: Vec<egui::Pos2> = (0..n).map(|i| { let a = start + (end - start) * (i as f64 / n as f64); let (sin, cos) = a.sin_cos(); s.center + s.radius * egui::vec2(cos as f32, sin as f32) }).collect();
        egui::epaint::ClippedShape { clip_rect: s.clip, shape: egui::Shape::line(pts, Stroke::new(3.0, s.color)) }
    }).collect()
}
