//! The look of everything that isn't video: dark, quiet panels in the same greys as the control pill.

use eframe::egui::{self, Color32, CornerRadius, Frame, Margin, Response, RichText, Shadow, Stroke, Ui, Vec2};

pub const TEXT: Color32 = Color32::from_gray(236);
pub const MUTED: Color32 = Color32::from_gray(150);
pub const PANEL: Color32 = Color32::from_rgb(24, 24, 24);
pub const ERROR: Color32 = Color32::from_rgb(240, 149, 149);
pub const GOOD: Color32 = Color32::from_rgb(150, 214, 166);
pub const WARN: Color32 = Color32::from_rgb(235, 196, 120);

pub fn apply(ctx: &egui::Context) {
    ctx.all_styles_mut(|style| {
        let v = &mut style.visuals;
        v.dark_mode = true;
        v.window_fill = PANEL;
        v.panel_fill = PANEL;
        v.extreme_bg_color = Color32::from_gray(14);
        v.faint_bg_color = Color32::from_gray(30);
        v.window_stroke = Stroke::new(1.0, Color32::from_white_alpha(18));
        v.window_corner_radius = CornerRadius::same(10);
        v.menu_corner_radius = CornerRadius::same(8);
        v.window_shadow = Shadow { offset: [0, 8], blur: 28, spread: 0, color: Color32::from_black_alpha(140) };
        v.popup_shadow = Shadow { offset: [0, 6], blur: 18, spread: 0, color: Color32::from_black_alpha(120) };
        v.hyperlink_color = TEXT;
        v.selection.bg_fill = Color32::from_gray(225);
        v.selection.stroke = Stroke::new(1.0, Color32::from_gray(20));
        v.warn_fg_color = WARN;
        v.error_fg_color = ERROR;

        let w = &mut v.widgets;
        w.noninteractive.fg_stroke = Stroke::new(1.0, Color32::from_gray(215));
        w.noninteractive.bg_stroke = Stroke::new(1.0, Color32::from_white_alpha(18));
        for (state, fill) in [(&mut w.inactive, 40), (&mut w.hovered, 56), (&mut w.active, 68), (&mut w.open, 48)] {
            state.bg_fill = Color32::from_gray(fill);
            state.weak_bg_fill = Color32::from_gray(fill);
            state.bg_stroke = Stroke::NONE;
            state.fg_stroke = Stroke::new(1.5, TEXT);
            state.corner_radius = CornerRadius::same(6);
            state.expansion = 0.0;
        }

        let s = &mut style.spacing;
        s.item_spacing = Vec2::new(8.0, 8.0);
        s.button_padding = Vec2::new(12.0, 5.0);
        s.interact_size.y = 26.0;
        s.slider_width = 200.0;
        s.combo_width = 240.0;
    });
}

/// The frame of a dialog: the control pill's colour, a hairline edge, soft shadow.
pub fn panel_frame(ctx: &egui::Context) -> Frame {
    let style = ctx.global_style();
    Frame::new()
        .fill(PANEL)
        .stroke(style.visuals.window_stroke)
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::same(20))
        .shadow(style.visuals.window_shadow)
}

/// The small floating strips laid over the video, same as the control pill.
pub fn strip_fill(alpha: f32) -> Color32 {
    Color32::from_rgba_unmultiplied(24, 24, 24, (225.0 * alpha) as u8)
}

pub fn title(ui: &mut Ui, text: &str) {
    ui.label(RichText::new(text).size(17.0).strong().color(TEXT));
}

pub fn muted(ui: &mut Ui, text: impl Into<String>) -> Response {
    ui.label(RichText::new(text.into()).color(MUTED))
}

/// The one button in a dialog that carries it forward: light on dark, like the seek bar's fill.
pub fn primary(ui: &mut Ui, text: &str, enabled: bool) -> Response {
    let button = egui::Button::new(RichText::new(text).color(Color32::from_gray(18)).strong())
        .fill(Color32::from_gray(if enabled { 232 } else { 120 }))
        .corner_radius(CornerRadius::same(6))
        .min_size(Vec2::new(96.0, 30.0));
    ui.add_enabled(enabled, button)
}

pub fn secondary(ui: &mut Ui, text: &str) -> Response {
    ui.add(egui::Button::new(RichText::new(text).color(TEXT)).corner_radius(CornerRadius::same(6)).min_size(Vec2::new(84.0, 30.0)))
}
