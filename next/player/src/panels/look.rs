//! How subtitles look, tried on what is being said in the clip that is open.

use eframe::egui::ecolor::Hsva;
use eframe::egui::widgets::color_picker::{color_picker_hsva_2d, Alpha};
use eframe::egui::PopupCloseBehavior;

use super::*;
use crate::cinema::Cinema;
use crate::later::Later;
use crate::subtitles::{Look, Rgba, Side};

/// What subtitles are often coloured in.
const USUAL: [[u8; 3]; 8] =
    [[255, 255, 255], [190, 190, 190], [255, 221, 0], [255, 153, 51], [102, 224, 255], [120, 230, 120], [255, 120, 120], [0, 0, 0]];
pub(super) const SWATCH: Vec2 = vec2(44.0, 24.0);
/// Room for the number beside a slider.
const NUMBER: f32 = 48.0;

pub struct LookForm {
    pub source: PathBuf,
    /// what the clip is shown at, in seconds
    pub moment: f64,
    /// and what is said there
    pub words: String,
    fonts: Later<Vec<String>>,
}

impl LookForm {
    pub fn new(source: PathBuf, moment: f64, words: String) -> Self {
        LookForm { source, moment, words, fonts: Later::default() }
    }
}

/// True once it is done with. `shape` is the window's: that is where the subtitles have their place, bars and all.
pub fn look(ui: &mut Ui, form: &mut LookForm, look: &mut Look, cinema: &mut Cinema, shape: Vec2) -> bool {
    form.fonts.ask(ui.ctx(), crate::fonts::families);
    form.fonts.poll();
    let beside = has_side(ui);
    let mut state = (form, look, cinema);
    let rows = |ui: &mut Ui, (form, look, cinema): &mut (&mut LookForm, &mut Look, &mut Cinema)| {
        ui.spacing_mut().item_spacing.y = 8.0;
        if !beside {
            let (_, room) = ui.allocate_space(vec2(ui.available_width(), 160.0));
            controls::screen(ui, cinema, within(room, shape));
        }
        words(ui, form, look);
        surroundings(ui, look);
        place(ui, look);
        Foot::close(if **look == Look::default() { Aside::Nothing } else { Aside::Button("Reset") })
    };
    let side = |ui: &mut Ui, (_, _, cinema): &mut (&mut LookForm, &mut Look, &mut Cinema)| {
        let room = ui.max_rect();
        let picture = within(room, shape);
        controls::screen(ui, cinema, picture.translate(vec2(0.0, room.top() - picture.top())));
    };
    match page_with(ui, "Visual Options", Some(("Subtitles", "", T2)), &mut state, rows, Some(side), no_corner) {
        Some(Pressed::Aside) => {
            *state.1 = Look::default();
            false
        }
        pressed => pressed.is_some(),
    }
}

/// As big as something of this shape gets in there.
fn within(room: Rect, shape: Vec2) -> Rect {
    Rect::from_center_size(room.center(), shape * (room.width() / shape.x).min(room.height() / shape.y))
}

fn words(ui: &mut Ui, form: &LookForm, look: &mut Look) {
    row(ui, "Font", COLUMN, |ui| {
        let shown = if look.font.is_empty() { "Default" } else { &look.font };
        let mut chosen = None;
        pick(ui, "Font", shown, "", |ui| {
            if theme::choice(ui, "Default", "", look.font.is_empty()) {
                chosen = Some(String::new());
            }
            for name in form.fonts.get().into_iter().flatten() {
                if theme::choice(ui, name, "", *name == look.font) {
                    chosen = Some(name.clone());
                }
            }
            chosen.is_some()
        });
        if let Some(name) = chosen {
            look.font = name;
        }
    });
    amount(ui, "Size", &mut look.size, 50.0..=250.0, 5.0, |v| format!("{v:.0}%"), None);
    row(ui, "Style", COLUMN, |ui| {
        ui.horizontal(|ui| {
            theme::check(ui, &mut look.bold, "Bold");
            ui.add_space(12.0);
            theme::check(ui, &mut look.italic, "Italic");
        })
    });
    row(ui, "Colour", COLUMN, |ui| swatch(ui, "Colour", &mut look.color));
    amount(ui, "Letter Spacing", &mut look.letter_gap, -5.0..=10.0, 0.5, plain, None);
    amount(ui, "Line Spacing", &mut look.line_gap, -20.0..=60.0, 1.0, plain, None);
}

fn surroundings(ui: &mut Ui, look: &mut Look) {
    amount(ui, "Outline", &mut look.outline, 0.0..=8.0, 0.25, plain, Some(("Outline Colour", &mut look.outline_color)));
    // the plate is drawn in its place
    when(ui, !look.plate, |ui| amount(ui, "Shadow", &mut look.shadow, 0.0..=8.0, 0.25, plain, Some(("Shadow Colour", &mut look.shadow_color))));
    amount(ui, "Softness", &mut look.blur, 0.0..=8.0, 0.25, plain, None);
    row(ui, "Background", COLUMN, |ui| {
        ui.horizontal(|ui| {
            let right = ui.max_rect().right();
            theme::check(ui, &mut look.plate, "Show");
            ui.spacing_mut().item_spacing.x = 0.0;
            ui.add_space(right - SWATCH.x - ui.cursor().left());
            when(ui, look.plate, |ui| swatch(ui, "Background Colour", &mut look.plate_color));
        })
    });
}

fn place(ui: &mut Ui, look: &mut Look) {
    row(ui, "Position", COLUMN, |ui| theme::segmented(ui, &mut look.side, &[(Side::Left, "Left"), (Side::Middle, "Middle"), (Side::Right, "Right")]));
    amount(ui, "Height", &mut look.raised, 0.0..=100.0, 1.0, |v| format!("{v:.0}%"), None);
    amount(ui, "Side Margin", &mut look.margin, 0.0..=300.0, 5.0, plain, None);
    check_row(ui, "Black Bars", true, &mut look.on_bars, "Allow Subtitles On Them");
    check_row(ui, "Styled Tracks", true, &mut look.over_styled, "Override Their Style");
}

fn plain(value: f64) -> String {
    let text = format!("{value:.2}");
    text.trim_end_matches('0').trim_end_matches('.').replace('-', "−")
}

/// A slider with its number, and a colour where it has one.
fn amount(ui: &mut Ui, name: &str, value: &mut f64, range: RangeInclusive<f64>, step: f64, told: impl Fn(f64) -> String, color: Option<(&str, &mut Rgba)>) {
    row(ui, name, COLUMN, |ui| {
        ui.horizontal(|ui| {
            let beside = NUMBER + if color.is_some() { SWATCH.x + GAP } else { 0.0 };
            theme::slide(ui, name, value, range, step, step, ui.available_width() - beside);
            ui.spacing_mut().item_spacing.x = 0.0;
            let (_, rect) = ui.allocate_space(vec2(NUMBER - 8.0, ROW));
            small_print(ui, rect.right_center(), &told(*value), if ui.is_enabled() { T1 } else { T3 });
            if let Some((name, color)) = color {
                ui.add_space(GAP);
                swatch(ui, name, color);
            }
        })
    });
}

/// The colour of subtitles or what is around them.
fn swatch(ui: &mut Ui, name: &str, color: &mut Rgba) {
    any_swatch(ui, color, name, USUAL, Alpha::OnlyBlend, egui::RectAlign::BOTTOM_END);
}

/// A colour that hides what is behind it. None is the first of the `usual` ones.
pub(super) fn solid_swatch(ui: &mut Ui, name: &str, color: &mut Option<[u8; 3]>, usual: [[u8; 3]; 8]) {
    let [r, g, b] = color.unwrap_or(usual[0]);
    let mut now = [r, g, b, 255];
    let response = any_swatch(ui, &mut now, name, usual, Alpha::Opaque, egui::RectAlign::BOTTOM_START);
    if !Popup::is_id_open(ui.ctx(), Popup::default_response_id(&response)) {
        theme::tip(response, name, "");
    }
    let [r, g, b, _] = now;
    *color = Some([r, g, b]).filter(|color| *color != usual[0]);
}

/// A colour, which opens what it can be changed with.
fn any_swatch(ui: &mut Ui, color: &mut Rgba, name: &str, usual: [[u8; 3]; 8], alpha: Alpha, under: egui::RectAlign) -> Response {
    let (id, rect) = ui.allocate_space(vec2(SWATCH.x, ROW));
    let response = ui.interact(rect, id, Sense::click());
    response.widget_info(|| WidgetInfo::labeled(Role::Button, ui.is_enabled(), name));
    let plate = Rect::from_center_size(rect.center(), SWATCH);
    sample(ui, plate, *color, 6);
    let edge = if response.hovered() { theme::veil(50.0) } else { theme::veil(24.0) };
    ui.painter().rect_stroke(plate, 6.0, Stroke::new(1.0, edge), StrokeKind::Inside);
    theme::focus_ring(ui, &response, plate, 6.0);
    let frame = theme::pane(false, theme::Pane::Raised).inner_margin(12.0);
    Popup::menu(&response).close_behavior(PopupCloseBehavior::CloseOnClickOutside).align(under).gap(4.0).frame(frame).show(|ui| {
        ui.spacing_mut().slider_width = 234.0;
        ui.spacing_mut().item_spacing = vec2(6.0, 8.0);
        ui.horizontal(|ui| {
            for usual in usual {
                let (id, rect) = ui.allocate_space(vec2(24.0, 24.0));
                let response = ui.interact(rect, id, Sense::click());
                let on = usual == color[..3];
                response.widget_info(|| WidgetInfo::selected(Role::RadioButton, true, on, format!("#{:02X}{:02X}{:02X}", usual[0], usual[1], usual[2])));
                ui.painter().circle_filled(rect.center(), 10.0, Color32::from_rgb(usual[0], usual[1], usual[2]));
                let edge = if on { Stroke::new(2.0, T1) } else { Stroke::new(1.0, theme::veil(if response.hovered() { 60.0 } else { 24.0 })) };
                ui.painter().circle_stroke(rect.center(), if on { 12.0 } else { 10.0 }, edge);
                theme::focus_ring(ui, &response, rect, 12.0);
                if response.clicked() {
                    color[..3].copy_from_slice(&usual);
                }
            }
        });
        // a grey has no hue of its own: what the picker was at is kept beside what came of it
        let kept = ui.scope_id().with("hue");
        let (from, mut hue) = ui.data(|d| d.get_temp::<(Rgba, Hsva)>(kept)).filter(|(from, _)| from == color).unwrap_or((*color, Hsva::from_srgba_unmultiplied(*color)));
        if color_picker_hsva_2d(ui, &mut hue, alpha) {
            *color = hue.to_srgba_unmultiplied();
            ui.data_mut(|d| d.insert_temp(kept, (*color, hue)));
        } else {
            ui.data_mut(|d| d.insert_temp(kept, (from, hue)));
        }
    });
    response
}

/// The colour as it is, and beside it as opaque as it is set to, on squares that show through.
fn sample(ui: &Ui, place: Rect, [r, g, b, a]: Rgba, radius: u8) {
    let solid = Color32::from_rgb(r, g, b);
    if a == 255 {
        ui.painter().rect_filled(place, radius, solid);
        return;
    }
    let half = place.with_min_x(place.center().x);
    ui.painter().rect_filled(place, radius, solid);
    let cell = place.height() / 4.0;
    let right = egui::CornerRadius { nw: 0, sw: 0, ne: radius, se: radius };
    ui.painter().rect_filled(half, right, Color32::from_gray(150));
    let clip = ui.painter().with_clip_rect(half.shrink(1.0).intersect(ui.clip_rect()));
    for y in 0..4 {
        for x in (y % 2..6).step_by(2) {
            let at = half.min + vec2(x as f32, y as f32) * cell;
            clip.rect_filled(Rect::from_min_size(at, Vec2::splat(cell)), 0.0, Color32::from_gray(90));
        }
    }
    ui.painter().rect_filled(half, right, Color32::from_rgba_unmultiplied(r, g, b, a));
}
