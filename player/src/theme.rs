//! The look of everything that isn't video: dark, quiet panels in the same greys as the control pill.

use eframe::egui::{self, pos2, Color32, CornerRadius, Frame, Margin, Rect, Response, RichText, Sense, Shadow, Stroke, StrokeKind, Ui, Vec2};

pub const TEXT: Color32 = Color32::from_gray(236);
pub const MUTED: Color32 = Color32::from_gray(150);
pub const PANEL: Color32 = Color32::from_rgb(24, 24, 24);
pub const ERROR: Color32 = Color32::from_rgb(240, 149, 149);
pub const GOOD: Color32 = Color32::from_rgb(150, 214, 166);
pub const WARN: Color32 = Color32::from_rgb(235, 196, 120);

/// Smoked glass: menus and dialogs let the video show through a dark tint, with a brighter hairline edge.
/// There is no blur behind them (that would need a shader of its own), so the tint stays dark enough to read on anything.
const GLASS: Color32 = Color32::from_rgba_unmultiplied_const(22, 22, 24, 184);

/// `glass` false is the original solid look, kept as the switch in the right-click menu.
pub fn apply(ctx: &egui::Context, glass: bool) {
    ctx.all_styles_mut(|style| {
        let v = &mut style.visuals;
        v.dark_mode = true;
        v.window_fill = if glass { GLASS } else { PANEL };
        v.panel_fill = PANEL;
        v.extreme_bg_color = if glass { Color32::from_black_alpha(110) } else { Color32::from_gray(14) };
        v.faint_bg_color = Color32::from_gray(30);
        v.window_stroke = Stroke::new(1.0, Color32::from_white_alpha(if glass { 42 } else { 18 }));
        v.window_corner_radius = CornerRadius::same(10);
        v.menu_corner_radius = CornerRadius::same(if glass { 10 } else { 8 });
        v.window_shadow = Shadow { offset: [0, 8], blur: 28, spread: 0, color: Color32::from_black_alpha(140) };
        v.popup_shadow = Shadow { offset: [0, 8], blur: if glass { 26 } else { 18 }, spread: 0, color: Color32::from_black_alpha(120) };
        v.hyperlink_color = TEXT;
        v.selection.bg_fill = Color32::from_gray(225);
        v.selection.stroke = Stroke::new(1.0, Color32::from_gray(20));
        v.warn_fg_color = WARN;
        v.error_fg_color = ERROR;

        let w = &mut v.widgets;
        w.noninteractive.fg_stroke = Stroke::new(1.0, Color32::from_gray(215));
        w.noninteractive.bg_stroke = Stroke::new(1.0, Color32::from_white_alpha(18));
        // glass: buttons are lighter veils over the tint rather than solid greys
        for (state, fill, veil) in [(&mut w.inactive, 40, 24), (&mut w.hovered, 56, 40), (&mut w.active, 68, 56), (&mut w.open, 48, 32)] {
            let fill = if glass { Color32::from_white_alpha(veil) } else { Color32::from_gray(fill) };
            state.bg_fill = fill;
            state.weak_bg_fill = fill;
            state.bg_stroke = Stroke::NONE;
            state.fg_stroke = Stroke::new(1.5, TEXT);
            state.corner_radius = CornerRadius::same(6);
            state.expansion = 0.0;
        }

        // dragging over a label moves the dialog instead of selecting its text
        style.interaction.selectable_labels = false;

        let s = &mut style.spacing;
        s.item_spacing = Vec2::new(8.0, 8.0);
        s.button_padding = Vec2::new(12.0, 5.0);
        s.interact_size.y = 26.0;
        s.slider_width = 200.0;
        s.combo_width = 240.0;
    });
}

/// The right-click menu's frame in either look, as `apply` sets it up; Mvp Settings draws its preview with it.
pub fn menu_frame(glass: bool) -> Frame {
    Frame::new()
        .fill(if glass { GLASS } else { PANEL })
        .stroke(Stroke::new(1.0, Color32::from_white_alpha(if glass { 42 } else { 18 })))
        .corner_radius(CornerRadius::same(if glass { 10 } else { 8 }))
        .inner_margin(Margin::same(6))
        .shadow(Shadow { offset: [0, 8], blur: if glass { 26 } else { 18 }, spread: 0, color: Color32::from_black_alpha(120) })
}

/// The frame of a dialog: the control pill's colour, a hairline edge, soft shadow.
pub fn panel_frame(ctx: &egui::Context) -> Frame {
    let style = ctx.global_style();
    Frame::new()
        .fill(style.visuals.window_fill)
        .stroke(style.visuals.window_stroke)
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::same(20))
        .shadow(style.visuals.window_shadow)
}

/// The small floating strips laid over the video (trim strip, toasts).
pub fn strip_fill(glass: bool, alpha: f32) -> Color32 {
    if glass {
        GLASS.gamma_multiply(alpha)
    } else {
        Color32::from_rgba_unmultiplied(24, 24, 24, (225.0 * alpha) as u8)
    }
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

/// Side of the tick box used by every on/off control.
const BOX: f32 = 15.0;

/// The tick box: light and filled with a dark tick when on, a quiet outline when off.
fn paint_box(ui: &Ui, rect: Rect, on: bool, hovered: bool) {
    let dim = |c: Color32| if ui.is_enabled() { c } else { c.gamma_multiply(0.4) };
    let painter = ui.painter();
    if on {
        painter.rect_filled(rect, 4.0, dim(TEXT));
        let c = rect.center();
        let tick = vec![c + Vec2::new(-3.6, 0.2), c + Vec2::new(-1.1, 2.6), c + Vec2::new(3.7, -2.6)];
        painter.add(egui::Shape::line(tick, Stroke::new(1.8, PANEL)));
    } else {
        let edge = Color32::from_gray(if hovered { 150 } else { 106 });
        painter.rect_stroke(rect.shrink(0.5), 4.0, Stroke::new(1.2, dim(edge)), StrokeKind::Inside);
    }
}

/// A checkbox for dialogs: the box, then the label, which wraps if it is long.
pub fn check(ui: &mut Ui, on: &mut bool, text: impl Into<String>) -> Response {
    let text = text.into();
    let color = if ui.is_enabled() { TEXT } else { MUTED };
    let wrap = (ui.available_width() - BOX - 8.0).max(40.0);
    let galley = ui.painter().layout(text.clone(), egui::TextStyle::Body.resolve(ui.style()), color, wrap);
    let size = Vec2::new(BOX + 8.0 + galley.size().x, galley.size().y.max(ui.spacing().interact_size.y));
    let (rect, mut response) = ui.allocate_exact_size(size, Sense::click());
    if response.clicked() {
        *on = !*on;
        response.mark_changed();
    }
    let box_rect = Rect::from_center_size(pos2(rect.left() + BOX / 2.0, rect.center().y), Vec2::splat(BOX));
    paint_box(ui, box_rect, *on, response.hovered());
    ui.painter().galley(pos2(box_rect.right() + 8.0, rect.center().y - galley.size().y / 2.0), galley, color);
    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::CheckBox, ui.is_enabled(), *on, &text));
    response
}

/// The menu's left column: a tick when `on`, empty otherwise, so every item's label starts at the same place.
fn gutter(on: bool) -> egui::Atom<'static> {
    egui::Atom::paint(Vec2::new(14.0, 12.0), move |ui, a| {
        if on {
            let p = |x: f32, y: f32| a.rect.left_top() + Vec2::new(x, y);
            ui.painter().add(egui::Shape::line(vec![p(1.5, 6.2), p(5.0, 9.6), p(12.5, 2.4)], Stroke::new(1.6, a.fallback_text_color)));
        }
    })
}

/// Tighter rows than the dialogs: a menu is scanned, not read. A little wider than its longest label.
pub fn menu_spacing(ui: &mut Ui) {
    ui.set_min_width(150.0);
    let s = ui.spacing_mut();
    s.item_spacing = Vec2::new(6.0, 0.0);
    s.button_padding = Vec2::new(6.0, 3.0);
    s.interact_size.y = 22.0;
}

pub fn menu_separator(ui: &mut Ui) {
    ui.add(egui::Separator::default().spacing(7.0));
}

/// A right-click menu item, with the tick column kept empty.
pub fn menu_item(text: &str) -> egui::Button<'_> {
    egui::Button::new((gutter(false), text))
}

/// An on/off menu item: a tick in the left column when on, like Windows' own menus.
pub fn menu_check(ui: &mut Ui, on: &mut bool, text: &str) -> Response {
    let mut response = ui.add(egui::Button::new((gutter(*on), text)));
    if response.clicked() {
        *on = !*on;
        response.mark_changed();
    }
    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::MenuItemCheckBox, true, *on, text));
    response
}
