//! The dialogs. Each draws what is inside its frame and says what was pressed; the player draws the frame and acts.
//! `page` lays all of them out the same way: a title with a line under it, rows that scroll by themselves when the
//! window is too low for them, and a foot that stays put: what will come of it on the left, the buttons on the right.
//!
//! Nothing here waits. What only ffprobe can say comes in as `Facts` when it is there; until then its place is kept.

use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::Duration;

use eframe::egui::text::{CCursor, CCursorRange};
use eframe::egui::{
    self, pos2, vec2, Align, Align2, Color32, Context, FontId, Frame, Galley, Id, InnerResponse, Key, Margin, Popup, Pos2, Rect, Response, RichText, Role,
    ScrollArea, Sense, Stroke, StrokeKind, TextEdit, Ui, UiBuilder, Vec2, WidgetInfo,
};
use recoder::{
    Canceller, Clarity, CodecKey, Container, CutOptions, Encoding, FitAction, FitPlan, FitPrefs, FitSource, MediaInfo, Tools, Tracks, CODECS, FIT_FPS,
    FIT_HEIGHTS,
};

use crate::input;
use crate::settings::{Settings, FIT_MB};
use crate::theme::{self, Fill, ERROR, MARKER, T1, T2, T3, WARN};
use crate::upload::{Expiry, Host, Shared};
use crate::work::{file_name, EncoderInfo};

mod blur;
mod merge;
mod upscale;
mod vertical;
mod volume;

pub use blur::{blur, BlurAction, BlurForm};
pub use merge::{merge, MergeAction, MergeForm, Piece};
pub use upscale::{upscale, UpscaleAction, UpscaleForm};
pub use vertical::{vertical, VerticalAction, VerticalForm};
pub use volume::{volume, VolumeAction, VolumeForm};

// Layout

/// How wide dialogs are.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Width {
    Usual,
    /// Uploads, Shortcuts and Merge
    Wide,
    /// around one picture, larger in a larger window
    Picture,
    /// lying: the rows on the left, and a picture as big as it gets beside them, where the window has room for that
    Broad,
}

/// How big a dialog may get in a window of some size.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sheet {
    width: f32,
    /// the most it may have; it takes what it needs
    height: f32,
    padding: f32,
}

impl Sheet {
    pub fn of(window: Vec2, width: Width) -> Sheet {
        // a low window has nothing to give away
        let margin = if window.y < 480.0 { 8.0 } else { 16.0 };
        let padding = if window.y < 300.0 { 16.0 } else { 24.0 };
        let (widest, highest) = (window.x - 32.0, window.y - 2.0 * margin);
        if width == Width::Broad && window.x >= BROAD {
            let width = (window.x * 0.54).max(1100.0).min(widest);
            let beside = width - 2.0 * padding;
            // no higher than that picture needs
            let height = (beside - rows_width(beside) - ASIDE) * 9.0 / 16.0 + BELOW + 24.0 + ROW + 2.0 * padding;
            return Sheet { width, height: height.max(560.0).min(highest), padding };
        }
        let width: f32 = match width {
            Width::Usual => 440.0,
            // no wider than the picture gets high in this window
            Width::Picture => ((highest - 212.0) * 16.0 / 9.0 + 48.0).min(window.x * 0.5).clamp(560.0, 960.0),
            _ => 560.0,
        };
        Sheet { width: width.min(widest), height: highest, padding }
    }

    /// Draws one of the dialogs below. What is behind it goes into the response's rectangle.
    pub fn show<R>(self, ui: &mut Ui, dialog: impl FnOnce(&mut Ui) -> R) -> InnerResponse<R> {
        Frame::NONE.inner_margin(self.padding).show(ui, |ui| {
            ui.set_width(self.width - 2.0 * self.padding);
            ui.set_max_height(self.height - 2.0 * self.padding);
            dialog(ui)
        })
    }
}

/// From this width of the window on there is room for a picture beside the rows.
const BROAD: f32 = 800.0;
/// How far it is from them, and what is told below it, with the space in between.
const ASIDE: f32 = 28.0;
const BELOW: f32 = 64.0;

/// How wide the rows are in a dialog with so much room inside that has a picture beside them. Any narrower, and the names
/// would go over the controls.
fn rows_width(room: f32) -> f32 {
    (room * 0.375).clamp(352.0, 400.0)
}

/// The labels' column.
const COLUMN: f32 = 104.0;
/// Every control is this high, and so is the foot.
const ROW: f32 = 32.0;
const GAP: f32 = 12.0;
/// A focus ring reaches this far out of its control and must not be cut off where the rows end.
const RING: f32 = 4.0;
/// The scroll bar stands in the padding, so that the rows keep their width when it comes.
const GUTTER: f32 = 12.0;
/// The least there must be between the outcome and the buttons.
const APART: f32 = 16.0;
/// Enter presses nothing before a dialog has been up this long, in seconds: it may still be meant for what was there before.
const SETTLED: f64 = 0.25;

/// What will come of it: a line that says it and a quieter one below. None while it isn't known.
struct Outcome {
    says: Option<String>,
    color: Color32,
    detail: Option<String>,
    detail_color: Color32,
}

impl Outcome {
    const UNKNOWN: Outcome = Outcome { says: None, color: T1, detail: None, detail_color: T2 };

    fn new(says: impl Into<String>, detail: impl Into<String>) -> Outcome {
        Outcome { says: Some(says.into()), detail: Some(detail.into()), ..Outcome::UNKNOWN }
    }

    fn error(says: impl Into<String>, detail: impl Into<String>) -> Outcome {
        Outcome { color: ERROR, ..Outcome::new(says, detail) }
    }

    /// Something to know before going on.
    fn warn(self, detail: impl Into<String>) -> Outcome {
        Outcome { detail: Some(detail.into()), detail_color: WARN, ..self }
    }

    fn width(&self, ui: &Ui) -> f32 {
        let width = |line: &Option<String>, font, blank| line.as_ref().map_or(blank, |s| ui.painter().layout_no_wrap(s.clone(), font, T1).size().x);
        width(&self.says, theme::strong(14.0), 84.0).max(width(&self.detail, theme::text(12.0), 108.0))
    }

    fn show(&self, ui: &mut Ui, id: Id, rect: Rect) {
        let alone = self.detail.as_deref() == Some("");
        let line = |y: f32| Rect::from_min_max(pos2(rect.left(), rect.top() + y - 9.0), pos2(rect.right(), rect.top() + y + 9.0));
        let blank = |line: Rect, size: Vec2| Rect::from_min_size(pos2(line.left(), line.center().y - size.y / 2.0), size);
        let (first, second) = (line(if alone { 16.0 } else { 8.5 }), line(25.0));
        match &self.says {
            Some(says) => drop(theme::fading_text(ui.painter(), first, says, theme::strong(14.0), self.color)),
            None => drop(ui.painter().rect_filled(blank(first, vec2(84.0, 10.0)), 4.0, theme::veil(9.0))),
        }
        match &self.detail {
            Some(detail) => drop(theme::fading_text(ui.painter(), second, detail, theme::text(12.0), self.detail_color)),
            None => drop(ui.painter().rect_filled(blank(second, vec2(108.0, 8.0)), 4.0, theme::veil(7.0))),
        }
        let response = ui.interact(rect, id, Sense::hover());
        response.widget_info(|| WidgetInfo::labeled(Role::Label, true, self.line(", ")));
        // a reason in ffmpeg's own words can be longer than the dialog is wide
        if self.width(ui) > rect.width() {
            in_full(response, &self.line(": "));
        }
    }

    fn line(&self, between: &str) -> String {
        [&self.says, &self.detail].into_iter().flatten().filter(|s| !s.is_empty()).cloned().collect::<Vec<_>>().join(between)
    }

    /// All of it in one line if it is something to heed, for when the outcome itself is out of sight.
    fn notice(&self) -> Option<(String, Color32)> {
        let color = if self.color == T1 { self.detail_color } else { self.color };
        (color != T2).then(|| (self.line(" · "), color))
    }
}

/// What stands left of the buttons.
enum Aside {
    Nothing,
    Outcome(Outcome),
    /// one more button, for something beside the point
    Button(&'static str),
}

impl Aside {
    fn width(&self, ui: &Ui) -> f32 {
        match self {
            Aside::Nothing => 0.0,
            Aside::Outcome(outcome) => outcome.width(ui),
            Aside::Button(name) => theme::button_width(ui, name, 72.0),
        }
    }

    /// Whether it was pressed.
    fn show(&self, ui: &mut Ui, id: Id, rect: Rect) -> bool {
        match self {
            Aside::Nothing => false,
            Aside::Outcome(outcome) => {
                outcome.show(ui, id, rect);
                false
            }
            Aside::Button(name) => {
                let rect = Rect::from_min_size(rect.min, vec2(self.width(ui), ROW));
                theme::button_at(ui, rect, id, name, Fill::Quiet, true).clicked()
            }
        }
    }
}

struct Foot {
    aside: Aside,
    quiet: Option<&'static str>,
    bright: &'static str,
    enabled: bool,
    /// the original will be gone from where it is: that takes a click, not just Enter
    destructive: bool,
    /// when in doubt it is the quiet button that should be pressed: it is the lit one, and the one for Enter
    hold: bool,
}

impl Foot {
    fn new(bright: &'static str, outcome: Outcome) -> Foot {
        Foot { aside: Aside::Outcome(outcome), quiet: Some("Cancel"), bright, enabled: true, destructive: false, hold: false }
    }

    /// For a dialog that only has to be closed again.
    fn close(aside: Aside) -> Foot {
        Foot { aside, quiet: None, bright: "Close", enabled: true, destructive: false, hold: false }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Pressed {
    Aside,
    Quiet,
    Bright,
}

/// Lays out a dialog. `second` is the line under the title: a name, which gives way where there isn't room for all of it,
/// what comes after it, and the colour. `rows` draws the controls and then says what the foot is, which may depend on them.
fn page(ui: &mut Ui, title: &str, second: Option<(&str, &str, Color32)>, rows: impl FnOnce(&mut Ui) -> Foot) -> Option<Pressed> {
    page_with(ui, title, second, &mut (), |ui, ()| rows(ui), None::<fn(&mut Ui, &mut ())>)
}

/// The same, with a `side` that stays put while the rows scroll, as high as everything over the foot. It is only there in
/// a dialog of `Width::Broad` that has room for it: `has_side` tells.
fn page_with<S>(
    ui: &mut Ui,
    title: &str,
    second: Option<(&str, &str, Color32)>,
    state: &mut S,
    rows: impl FnOnce(&mut Ui, &mut S) -> Foot,
    side: Option<impl FnOnce(&mut Ui, &mut S)>,
) -> Option<Pressed> {
    let id = Id::unique(("dialog", title));
    let up_for = up_for(ui.ctx(), id);
    if up_for.is_none() {
        // what was in use behind it must not hear keys meant for the dialog
        ui.memory_mut(|m| m.focused().into_iter().for_each(|old| m.surrender_focus(old)));
    }
    let (list_open, focused) = (Popup::is_any_open(ui.ctx()), ui.memory(|m| m.focused()));
    let dialog = UiBuilder::new().scope_id(id).accessibility_role(Role::Dialog).accessibility_label(title);
    ui.scope_builder(dialog, |ui| {
        let (at, room) = (ui.max_rect().min, ui.available_size());
        let low = room.y < 240.0;
        let head = match (second, low) {
            (Some(_), false) => 64.0,
            (Some(_), true) => 44.0,
            (None, false) => 36.0,
            (None, true) => 30.0,
        };
        ui.painter().text(at + vec2(0.0, 8.7), Align2::LEFT_CENTER, title, theme::heading(), T1);
        // read out in this place, though what it says is only known when the rows are
        let beside_them = side.is_some() && has_side(ui);
        let wide = if beside_them { rows_width(room.x) } else { room.x };
        let line = Rect::from_min_size(at + vec2(0.0, if low { 21.0 } else { 24.8 }), vec2(wide, 16.0));
        let second_line = ui.interact(line, id.with("second"), Sense::hover());

        let gap = if low { 10.0 } else { 24.0 };
        let most = (room.y - head - gap - ROW).max(ROW);
        let view = Rect::from_min_size(at + vec2(0.0, head - RING), vec2(wide + GUTTER, most + 2.0 * RING));
        let mut inside = ui.new_child(UiBuilder::new().scope_id(id.with("rows")).max_rect(view));
        theme::calm_scroll(&mut inside);
        let margin = Margin::symmetric(0, RING as i8);
        let mut area = ScrollArea::vertical().auto_shrink([false, true]).min_scrolled_height(0.0).animated(false).content_margin(margin);
        if up_for.is_none() {
            // egui would go on where it was left the last time
            area = area.vertical_scroll_offset(0.0);
        }
        let shown = area.show(&mut inside, |ui| {
            ui.set_width(wide);
            ui.spacing_mut().item_spacing.y = GAP;
            ui.spacing_mut().interact_size.y = ROW;
            ui.visuals_mut().disabled_alpha = 0.45;
            ui.data_mut(|d| d.insert_temp(row_tops(), Vec::<f32>::new()));
            let foot = rows(ui, state);
            let beside = room.x >= 380.0 || !matches!(foot.aside, Aside::Outcome(_));
            let beside = beside && foot.aside.width(ui) + APART + buttons(ui, &foot, room.x).1 <= room.x;
            let (mut pressed, mut hidden) = (None, false);
            if !beside {
                let (_, rect) = ui.allocate_space(vec2(room.x, ROW));
                pressed = foot.aside.show(ui, id.with(Pressed::Aside as u8), rect).then_some(Pressed::Aside);
                hidden = !ui.clip_rect().contains_rect(rect);
            }
            keep_in_view(ui, id, most, beside);
            (foot, beside, pressed, hidden)
        });
        let (foot, beside, mut pressed, hidden) = shown.inner;
        if let Some((name, after, color)) = second {
            // why the bright button is off, or what it will cost, can't be left for somebody to scroll to
            let notice = if let (Aside::Outcome(outcome), true) = (&foot.aside, hidden) { outcome.notice() } else { None };
            match notice {
                Some((notice, color)) => long_text(ui, second_line, (&notice, color), "", theme::text(12.0)),
                None => long_text(ui, second_line, (name, color), after, theme::text(12.0)),
            }
        }

        // egui tells how tall the view could have been, not how tall it is
        let view = if beside_them { view } else { view.with_max_y(view.top() + shown.content_size.y.min(view.height())) };
        // a line where the rows go on out of sight
        let (above, over) = (shown.state.clamped_offset().y, shown.content_size.y - view.height());
        for (more, y) in [(above > 0.5, view.top()), (above < over - 0.5, view.bottom())] {
            if more {
                theme::hairline(ui.painter(), egui::Rangef::new(at.x, at.x + wide), y, theme::veil(12.0));
            }
        }
        if let Some(side) = side.filter(|_| beside_them) {
            let place = Rect::from_min_max(pos2(at.x + wide + ASIDE, at.y), pos2(at.x + room.x, view.bottom() - RING));
            side(&mut ui.new_child(UiBuilder::new().scope_id(id.with("side")).max_rect(place)), state);
        }

        // with no rows between them, what the head leaves below itself is enough
        let top = view.bottom() - RING + if low || shown.content_size.y > 2.0 * RING + 0.5 { gap } else { 0.0 };
        let line = Rect::from_min_size(pos2(at.x, top), vec2(room.x, ROW));
        let (placed, width) = buttons(ui, &foot, room.x);
        // in reading order, which is the order Tab goes in
        if beside && foot.aside.show(ui, id.with(Pressed::Aside as u8), line.with_max_x(line.right() - width - APART)) {
            pressed = Some(Pressed::Aside);
        }
        for (button, name, x) in placed {
            let fill = if (button == Pressed::Bright) != foot.hold { Fill::Light } else { Fill::Quiet };
            let enabled = foot.enabled || button == Pressed::Quiet;
            let rect = Rect::from_min_size(line.min + vec2(x.min, 0.0), vec2(x.span(), ROW));
            if theme::button_at(ui, rect, id.with(button as u8), name, fill, enabled).clicked() {
                pressed = Some(button);
            }
        }
        // a control with the focus answers Enter itself, and a field has just given it up
        if !list_open && ui.memory(|m| m.focused()).is_none() && input::fresh(ui.ctx(), Key::Enter) {
            if (foot.hold || foot.enabled && !foot.destructive) && up_for.is_some_and(|t| t >= SETTLED) {
                pressed = Some(if foot.hold { Pressed::Quiet } else { Pressed::Bright });
            } else if let Some(field) = focused {
                ui.memory_mut(|m| m.request_focus(field));
            }
        }
        ui.advance_cursor_after_rect(Rect::from_min_max(at, line.max));
        pressed
    })
    .inner
}

fn has_side(ui: &Ui) -> bool {
    ui.available_width() > 560.0
}

/// Where the buttons go in a foot this wide, left to right, and how much of it they take.
fn buttons(ui: &Ui, foot: &Foot, width: f32) -> (Vec<(Pressed, &'static str, egui::Rangef)>, f32) {
    let mut placed = Vec::new();
    let mut x = width;
    for (button, name) in [(Pressed::Bright, Some(foot.bright)), (Pressed::Quiet, foot.quiet)] {
        if let Some(name) = name {
            let left = x - theme::button_width(ui, name, 72.0);
            placed.insert(0, (button, name, egui::Rangef::new(left, x)));
            x = left - 8.0;
        }
    }
    (placed, width - x - 8.0)
}

/// How long the dialog has been up, in seconds; None the first time. Not being drawn once starts it over.
fn up_for(ctx: &Context, id: Id) -> Option<f64> {
    let (now, pass) = (ctx.input(|i| i.time), ctx.cumulative_pass_nr());
    ctx.data_mut(|d| {
        let (since, last) = d.get_temp_mut_or(id, (now, 0));
        let goes_on = *last + 1 == pass;
        if !goes_on {
            *since = now;
        }
        *last = pass;
        goes_on.then_some(now - *since)
    })
}

/// Everything in the rows can be got at without a mouse: they follow Tab, and turn over with Page Up and Page Down.
fn keep_in_view(ui: &mut Ui, id: Id, page: f32, aside_is_outside: bool) {
    let turns = input::repeated(ui.ctx(), Key::PageDown) as f32 - input::repeated(ui.ctx(), Key::PageUp) as f32;
    if turns != 0.0 {
        ui.scroll_with_delta(vec2(0.0, -turns * page));
    }
    let outside = |f: Id| [Pressed::Quiet, Pressed::Bright].map(|b| id.with(b as u8)).contains(&f) || aside_is_outside && f == id.with(Pressed::Aside as u8);
    follow_focus(ui, id, outside);
}

/// Scrolls to what has just got the focus, unless it is `outside` of what scrolls or in another layer, as an open list is.
fn follow_focus(ui: &mut Ui, id: Id, outside: impl Fn(Id) -> bool) {
    let focused = ui.memory(|m| m.focused());
    let before = ui.data_mut(|d| std::mem::replace(d.get_temp_mut_or(id.with("focused"), None), focused));
    let Some(new) = focused.filter(|f| focused != before && !outside(*f)) else { return };
    // asking for its response instead would take the focus away again when a click elsewhere has just given it
    let Some(control) = ui.ctx().viewport(|v| v.this_pass.widgets.get(new).copied()) else { return };
    if control.layer_id != ui.layer_id() {
        return;
    }
    let (view, rect) = (ui.clip_rect(), control.rect.expand(RING));
    let tops: Vec<f32> = ui.data(|d| d.get_temp(row_tops())).unwrap_or_default();
    let Some(own) = tops.iter().copied().rfind(|top| *top <= control.rect.top() + 0.5) else { return ui.scroll_to_rect(rect, None) };
    if rect.top() >= view.top() - 0.5 && rect.bottom() <= view.bottom() + 0.5 {
        return;
    }
    // no row half out of sight at the top: from below, as few of them go as have to, but whole ones
    let least = if rect.top() < view.top() { own } else { rect.bottom() - view.height() + RING };
    let first = tops.into_iter().find(|top| *top >= least).unwrap_or(own).min(own) - RING;
    ui.scroll_to_rect(Rect::from_min_size(pos2(view.left(), first), vec2(1.0, view.height())), Some(Align::Min));
}

/// Where the rows of the dialog begin on the screen, top down.
fn row_tops() -> Id {
    Id::unique("dialog-row-tops")
}

/// One line of text where `place` is: `string` fades out if there isn't room for it in front of `after`.
fn long_text(ui: &Ui, place: Response, (string, color): (&str, Color32), after: &str, font: FontId) {
    let width = |s: &str| ui.painter().layout_no_wrap(s.to_owned(), font.clone(), color).size().x;
    let room = place.rect.width() - width(after);
    let shown = theme::fading_text(ui.painter(), place.rect.with_max_x(place.rect.left() + room), string, font.clone(), color);
    ui.painter().text(place.rect.left_center() + vec2(shown, 0.0), Align2::LEFT_CENTER, after, font.clone(), T2);
    place.widget_info(|| WidgetInfo::labeled(Role::Label, true, format!("{string}{after}")));
    if width(string) > room {
        in_full(place, string);
    }
}

/// What there was no room for, all of it, for a pointer that stops there.
fn in_full(response: Response, string: &str) {
    theme::tip(response, string, "");
}

/// Small print that ends at `right`, on the line the row's other text stands on. At the same middle it would hang higher.
fn small_print(ui: &Ui, right: Pos2, string: &str, color: Color32) {
    let lay = |s: &str, size| ui.painter().layout_no_wrap(s.to_owned(), theme::text(size), color);
    let (small, usual) = (lay(string, 12.0), lay("x", 13.0));
    let baseline = |g: &Galley| g.rows.first().and_then(|r| r.glyphs.first()).map_or(0.0, |g| g.pos.y);
    let top = right.y - usual.size().y / 2.0 + baseline(&usual) - baseline(&small);
    ui.painter().galley(pos2(right.x - small.size().x, top), small, color);
}

// Rows

/// Whether `theme::row` puts the label on top of the control for want of room.
fn stacked(ui: &Ui, column: f32) -> bool {
    ui.available_width() < column + 230.0
}

/// What it is on the left and the control on the right. The control keeps its id whatever comes and goes above it.
fn row<R>(ui: &mut Ui, name: &str, column: f32, add: impl FnOnce(&mut Ui) -> R) -> R {
    let (group, top) = (UiBuilder::new().scope_id(ui.scope_id().with(name)).accessibility_role(Role::Group).accessibility_label(name), ui.cursor().top());
    ui.data_mut(|d| d.get_temp_mut_or_default::<Vec<f32>>(row_tops()).push(top));
    ui.scope_builder(group, |ui| {
        if stacked(ui, column) {
            // a line of text needn't be as high as a control there
            ui.spacing_mut().interact_size.y = 20.0;
        }
        ui.name_inputs(name, |ui| theme::row(ui, name, column, add))
    })
    .inner
}

/// Dims what can't be used now instead of taking it away: nothing below it moves.
fn when<R>(ui: &mut Ui, usable: bool, add: impl FnOnce(&mut Ui) -> R) -> R {
    ui.scope(|ui| {
        if !usable {
            ui.disable();
        }
        add(ui)
    })
    .inner
}

/// A tick box dims itself when it can't be used, and so does the label in front of it: not once more with the row.
fn check_row(ui: &mut Ui, name: &str, usable: bool, on: &mut bool, string: &str) {
    let opacity = ui.opacity();
    when(ui, usable, |ui| {
        ui.set_opacity(opacity);
        row(ui, name, COLUMN, |ui| theme::check(ui, on, string));
    });
}

/// Something to read where other rows have a control: a word, and a quieter one after it. None keeps its place.
fn fact(ui: &mut Ui, said: Option<(&str, &str)>) {
    let (rect, place) = ui.allocate_exact_size(vec2(ui.available_width(), ui.spacing().interact_size.y), Sense::hover());
    match said {
        Some((says, "")) => long_text(ui, place, (says, T1), "", theme::text(13.0)),
        Some((says, detail)) => long_text(ui, place, (says, T1), &format!("  {detail}"), theme::text(13.0)),
        None => {
            let blank = Rect::from_min_size(rect.left_center() - vec2(0.0, 5.0), vec2(120.0, 10.0));
            ui.painter().rect_filled(blank, 4.0, theme::veil(9.0));
        }
    }
}

/// A list to pick from; `add` says whether something was. Its keyboard focus comes back to it then.
fn pick(ui: &mut Ui, name: &str, shown: &str, detail: &str, add: impl FnOnce(&mut Ui) -> bool) {
    let mut picked = false;
    let combo = theme::combo(ui, name, shown, detail, |ui| {
        picked = add(ui);
        follow_focus(ui, ui.scope_id(), |_| false);
        if picked {
            ui.close();
        }
    });
    if picked && ui.memory(|m| m.focused()).is_some() {
        combo.request_focus();
    }
}

/// Puts the cursor in a field with all of it selected, ready to be typed over. The cursor goes to the front, or a long
/// name would show its tail.
pub fn select_all(ctx: &Context, id: Id, text: &str) {
    let mut state = TextEdit::load_state(ctx, id).unwrap_or_default();
    state.cursor.set_char_range(Some(CCursorRange::two(CCursor::end_of_str(text), CCursor::default())));
    state.store(ctx, id);
    ctx.memory_mut(|m| m.request_focus(id));
}

enum FolderPressed {
    Choose,
    Reset,
}

/// Looks like a field and opens Windows' own dialog. Reset is there when there is something to go back to.
fn folder_field(ui: &mut Ui, name: &str, folder: &str, can_reset: bool) -> Option<FolderPressed> {
    let (id, rect) = ui.allocate_space(vec2(ui.available_width(), ROW));
    let response = ui.interact(rect, id, Sense::click());
    response.widget_info(|| WidgetInfo::labeled(Role::Button, ui.is_enabled(), format!("{name}: {folder}")));
    ui.painter().rect_filled(rect, 6.0, ui.visuals().extreme_bg_color);
    ui.painter().rect_stroke(rect, 6.0, Stroke::new(1.0, theme::veiled(ui, &response, 10.0, 18.0, 24.0)), StrokeKind::Inside);
    let mut inside = rect.shrink2(vec2(10.0, 0.0));
    let mut pressed = response.clicked().then_some(FolderPressed::Choose);
    theme::focus_ring(ui, &response, rect, 6.0);

    if can_reset {
        let reset = ui.painter().layout_no_wrap("Reset".into(), theme::text(12.0), T2).size();
        let area = Rect::from_center_size(pos2(inside.right() - reset.x / 2.0, rect.center().y), vec2(reset.x + 12.0, 24.0));
        let response = ui.interact(area, id.with("reset"), Sense::click());
        response.widget_info(|| WidgetInfo::labeled(Role::Button, ui.is_enabled(), "Reset"));
        let color = if response.hovered() { T1 } else { T2 };
        small_print(ui, pos2(inside.right(), rect.center().y), "Reset", color);
        theme::focus_ring(ui, &response, area.shrink(2.0), 4.0);
        if response.clicked() {
            pressed = Some(FolderPressed::Reset);
        }
        inside.max.x = area.left() - 8.0;
    }
    let width = |s: &str| ui.painter().layout_no_wrap(s.to_owned(), theme::text(13.0), T1).size().x;
    let short = shorten(folder, |s| width(s) <= inside.width());
    theme::fading_text(ui.painter(), inside, short, theme::text(13.0), T1);
    if short != folder {
        in_full(response, folder);
    }
    pressed
}

/// The end of a path says most: whole folders go from its front until it fits.
fn shorten(path: &str, fits: impl Fn(&str) -> bool) -> &str {
    let mut rest = path;
    while !fits(rest) {
        let Some((_, shorter)) = rest.split_once(['\\', '/']).filter(|(_, s)| !s.is_empty()) else { break };
        rest = shorter;
    }
    rest
}

// Rows more than one dialog has

/// ".mkv" as it is written everywhere else.
fn kind(ext: &str) -> String {
    ext.trim_start_matches('.').to_uppercase()
}

/// `source` tells what "Same as source" comes to.
fn format_combo(ui: &mut Ui, container: &mut Container, source: Option<&Path>) {
    let text = |c: Container| match c {
        Container::Same => ("Same as source", source.map(|s| kind(&c.extension(s))).unwrap_or_default()),
        Container::Mp4 => ("MP4", String::new()),
        Container::Mkv => ("MKV", String::new()),
        Container::Mov => ("MOV", String::new()),
    };
    let (shown, detail) = text(*container);
    pick(ui, "Format", shown, &detail, |ui| {
        let mut picked = false;
        for c in Container::ALL {
            let (name, detail) = text(c);
            if theme::choice(ui, name, &detail, c == *container) {
                (*container, picked) = (c, true);
            }
        }
        picked
    });
}

/// Whether the graphics card can encode this; None until that has been tried.
fn gpu_usable(codec: CodecKey, encoders: Option<&EncoderInfo>) -> Option<bool> {
    encoders.map(|e| recoder::pick_encoder(codec.codec(), true, &e.usable) != codec.codec().software)
}

/// A graphics card that can't says so in its own place, and why to a pointer that stops there. That it was wished for is
/// kept, for the next codec. `captions`: what is to be said of either.
fn encoder_row(ui: &mut Ui, gpu: &mut bool, codec: CodecKey, encoders: Option<&EncoderInfo>, captions: Option<[&str; 2]>) {
    row(ui, "Encoder", COLUMN, |ui| {
        let possible = gpu_usable(codec, encoders) != Some(false);
        let mut on = *gpu && possible;
        if theme::segmented_some(ui, &mut on, &[(false, "CPU", true), (true, if possible { "GPU" } else { "GPU unavailable" }, possible)]) {
            *gpu = on;
        }
        let why = encoders.filter(|_| !possible).and_then(|e| codec.codec().hardware.iter().find_map(|name| e.reasons.get(*name)));
        if let Some(why) = why {
            let both = ui.min_rect();
            in_full(ui.interact(both.with_min_x(both.center().x), ui.scope_id().with("why"), Sense::hover()), why);
        }
        if let Some(captions) = captions {
            theme::muted(ui, captions[usize::from(on)]);
        }
    });
}

/// How it will look. What that does to the size is said in the foot.
fn quality_word(value: u8) -> &'static str {
    match value {
        ..25 => "Very low",
        25..45 => "Low",
        45..65 => "Medium",
        65..85 => "High",
        _ => "Very high",
    }
}

fn codec_rows(ui: &mut Ui, settings: &mut Settings, encoders: Option<&EncoderInfo>) {
    row(ui, "Codec", COLUMN, |ui| {
        let now = settings.codec.codec();
        pick(ui, "Codec", now.name, now.description, |ui| {
            let mut picked = false;
            for c in &CODECS {
                if theme::choice(ui, c.name, c.description, c.key == settings.codec) {
                    (settings.codec, picked) = (c.key, true);
                }
            }
            picked
        });
    });
    row(ui, "Quality", COLUMN, |ui| {
        ui.horizontal(|ui| {
            // the slider mustn't change its length under the pointer, whatever the word is
            let width = |word: &str| ui.painter().layout_no_wrap(word.to_owned(), theme::text(12.0), T2).size().x;
            let widest = (0..=100).step_by(5).map(|q| width(quality_word(q))).fold(0.0, f32::max).ceil();
            let whole = ui.available_width();
            theme::slider(ui, "Quality", &mut settings.quality, whole - widest - GAP);
            let (_, rect) = ui.allocate_space(vec2(ui.available_width(), ROW));
            small_print(ui, rect.right_center(), quality_word(settings.quality), T2);
        });
    });
    encoder_row(ui, &mut settings.hardware, settings.codec, encoders, None);
}

const RECYCLES: &str = "Original goes to the Recycle Bin";

fn output_row(ui: &mut Ui, replace: &mut bool) {
    row(ui, "Output", COLUMN, |ui| theme::segmented(ui, replace, &[(false, "New file"), (true, "Replace original")]));
}

// What is known about a file

/// What only ffprobe can say about a file.
#[derive(Clone)]
pub struct Facts {
    info: MediaInfo,
    fit: FitSource,
}

impl Facts {
    /// Runs ffprobe, a tenth of a second or so: never on the thread that draws.
    pub fn read(tools: &Tools, file: &Path, cancel: &Canceller) -> Result<Facts, String> {
        // whatever a dialog is about takes both
        if tools.ffmpeg.is_none() || tools.ffprobe.is_none() {
            return Err("ffmpeg not found".into());
        }
        let info = recoder::probe_until(tools, file, cancel)?;
        if info.video.is_none() && info.audio.is_empty() {
            return Err("No video or audio".into());
        }
        Ok(Facts { fit: FitSource::new(&info), info })
    }

    pub fn info(&self) -> &MediaInfo {
        &self.info
    }

    /// In seconds, 0 when even reading all of it didn't tell.
    pub fn length(&self) -> f64 {
        self.info.duration
    }

    /// This much of it is in the part, by its length: 0-1.
    fn share(&self, part: Option<&CutOptions>) -> f64 {
        part.filter(|_| self.info.duration > 0.0).map_or(1.0, |cut| ((cut.end - cut.start) / self.info.duration).min(1.0))
    }

    fn has_video(&self) -> bool {
        self.info.video.is_some()
    }

    /// What its sound fits in as it is, e.g. ".m4a"; None without any.
    fn audio_ext(&self) -> Option<&'static str> {
        self.info.audio.first().map(|first| recoder::audio_extension(&first.codec, self.info.audio.len()))
    }

    /// Starting on any frame means encoding up to the next keyframe, which the recoder does for these.
    fn exact_possible(&self) -> bool {
        self.info.video.as_ref().is_some_and(|v| ["h264", "hevc", "av1"].contains(&v.codec.as_str()))
    }

    /// " · H.265 · 148.2 MB"
    fn codec_and_size(&self) -> String {
        let codec = self.info.video.as_ref().map(|v| &v.codec).or(self.info.audio.first().map(|a| &a.codec));
        let codec = match codec.map_or("", String::as_str) {
            "h264" => "H.264".into(),
            "hevc" => "H.265".into(),
            other => other.to_uppercase(),
        };
        format!(" · {codec}{}", size_text(self.info.size))
    }
}

/// " · 148.2 MB", to go after a name.
fn size_text(bytes: u64) -> String {
    format!(" · {}", recoder::human_size(bytes))
}

/// None while ffprobe is still looking.
pub type Known<'a> = Option<&'a Result<Facts, String>>;

/// The line under the title: which file it is about and `after`, or, in the colour of the marks, which part of it.
fn about(source: &Path, part: Option<&CutOptions>, after: String) -> (String, String, Color32) {
    match part {
        Some(cut) => {
            let marks = format!("Selection {} – {}", precise_time(cut.start), precise_time(cut.end));
            (marks, format!(" · {}", length_text(cut.end - cut.start)), MARKER)
        }
        None => (file_name(source), after, T2),
    }
}

/// Why nothing can be done with a file, and a few words on it.
type Problem<'a> = (&'a str, &'a str);

/// Where the recoder can't tell why, its reason is that same line.
fn unreadable(reason: &str) -> Problem<'_> {
    const SAYS: &str = "Can't read file";
    (SAYS, if reason == SAYS { "" } else { reason })
}

/// For what is done to the picture.
fn picture_problem(known: Known) -> Option<Problem> {
    match known? {
        Err(reason) => Some(unreadable(reason)),
        Ok(facts) => (!facts.has_video()).then_some(("No picture", "")),
    }
}

const NO_LENGTH: &str = "Length unknown";

/// A recording that broke off may not say how long it is. It can be copied, but not encoded down to a size: there is no
/// telling how many bits a second that leaves.
fn lacks_length(facts: &Facts, action: &FitAction) -> bool {
    facts.info.duration <= 0.0 && matches!(action, FitAction::Encode(_))
}

// Export

/// `recoder::file_name` cuts off what is longer.
pub const LONGEST: usize = 230;

fn clip_folder(source: &Path, settings: &Settings) -> PathBuf {
    settings.export_folder.clone().unwrap_or_else(|| source.parent().map(Path::to_path_buf).unwrap_or_default())
}

pub struct ExportForm {
    source: PathBuf,
    start: f64,
    end: f64,
    /// without the extension
    name: String,
    /// typed by hand: a click beside the dialog mustn't throw it away
    pub name_edited: bool,
    /// just the sound, copied into what it fits in
    audio_only: bool,
    /// the clip takes the original's place: asked for each time, never remembered
    replace: bool,
    /// not drawn yet
    fresh: bool,
}

impl ExportForm {
    pub fn new(source: PathBuf, start: f64, end: f64) -> Self {
        let name = recoder::cut_file_name(&source, start, end, "");
        ExportForm { source, start, end, name, name_edited: false, audio_only: false, replace: false, fresh: true }
    }


    /// Where a new file goes. The recoder won't write over what it reads, so the original's own name gets a number.
    fn target(&self, ext: &str, settings: &Settings) -> PathBuf {
        let target = clip_folder(&self.source, settings).join(recoder::file_name(&self.name, ext));
        let plain = |path: &Path| std::path::absolute(path).unwrap_or_default().to_string_lossy().to_lowercase();
        if plain(&target) == plain(&self.source) { recoder::unique_path(target) } else { target }
    }
}

/// What is wrong with a name. Lesser things, like an extension typed out of habit, `recoder::file_name` mends.
fn name_problem(name: &str) -> Option<Problem<'static>> {
    if name.trim_matches([' ', '.']).is_empty() {
        Some(("Name required", ""))
    } else if name.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|']) || name.contains(char::is_control) {
        Some(("Invalid name", "Not allowed: \\ / : * ? \" < > |"))
    } else {
        None
    }
}

pub enum ExportAction {
    Cancel,
    /// ask for a folder and put it in `settings.export_folder`
    Folder,
    /// `replace`: the clip takes the original's place, which goes to the Recycle Bin
    Export { cut: CutOptions, replace: bool },
}

pub fn export_options(ui: &mut Ui, form: &mut ExportForm, known: Known, settings: &mut Settings) -> Option<ExportAction> {
    let facts = known.and_then(|k| k.as_ref().ok());
    let unknown = known.is_some_and(Result::is_err).then_some(("Unknown", ""));
    let (has_video, has_audio) = (facts.is_none_or(Facts::has_video), facts.is_none_or(|f| f.audio_ext().is_some()));
    form.audio_only = form.audio_only && has_audio || !has_video;
    let length = form.end - form.start;
    let times = format!("{} – {} · {}", precise_time(form.start), precise_time(form.end), length_text(length));
    let (mut action, mut ext, mut replace) = (None, String::new(), false);
    let pressed = page(ui, "Export", Some((&times, "", T2)), |ui| {
        row(ui, "Content", COLUMN, |ui| {
            theme::segmented_some(ui, &mut form.audio_only, &[(false, "Video", has_video), (true, "Audio only", has_audio)]);
        });
        let sound = facts.and_then(Facts::audio_ext);
        row(ui, "Format", COLUMN, |ui| {
            if form.audio_only {
                fact(ui, sound.map(kind).as_deref().map(|k| (k, "")).or(unknown));
            } else {
                format_combo(ui, &mut settings.container, Some(&form.source));
            }
        });
        // empty while it isn't known, which only the sound's can be
        ext = if form.audio_only { sound.unwrap_or_default().into() } else { settings.container.extension(&form.source) };
        row(ui, "Tracks", COLUMN, |ui| {
            let text = facts.map(|f| tracks_text(&f.info.tracks(), &ext, form.audio_only));
            fact(ui, text.as_ref().map(|(kept, left_out)| (kept.as_str(), *left_out)).or(unknown));
        });
        // the clip takes over the original's folder and name then
        replace = form.replace && !form.audio_only;
        when(ui, !replace, |ui| {
            row(ui, "Folder", COLUMN, |ui| {
                let own = replace.then(|| form.source.parent().unwrap_or(Path::new("")).to_path_buf());
                let folder = own.unwrap_or_else(|| clip_folder(&form.source, settings));
                match folder_field(ui, "Folder", &folder.to_string_lossy(), settings.export_folder.is_some() && !replace) {
                    Some(FolderPressed::Choose) => action = Some(ExportAction::Folder),
                    Some(FolderPressed::Reset) => settings.export_folder = None,
                    None => {}
                }
            });
            row(ui, "File name", COLUMN, |ui| {
                let mut original = form.source.file_stem().unwrap_or_default().to_string_lossy().into_owned();
                form.name_edited |= name_field(ui, if replace { &mut original } else { &mut form.name }, &ext, &mut form.fresh);
            });
        });
        let exact_possible = facts.is_none_or(Facts::exact_possible);
        let mut never = false;
        let on = if exact_possible { &mut settings.exact_cut } else { &mut never };
        check_row(ui, "Start", exact_possible && !form.audio_only, on, "Exact frame");
        when(ui, !form.audio_only, |ui| {
            let mut shown = form.replace && !form.audio_only;
            output_row(ui, &mut shown);
            if !form.audio_only {
                form.replace = shown;
            }
        });
        replace = form.replace && !form.audio_only;

        let unread = known.and_then(|k| k.as_ref().err()).map(|reason| unreadable(reason));
        let problem = unread.or(name_problem(&form.name).filter(|_| !replace));
        let outcome = match problem {
            Some((says, detail)) => Outcome::error(says, detail),
            None => {
                let how = if settings.exact_cut && exact_possible && !form.audio_only { "Exact start, rest lossless" } else { "Lossless" };
                let whole = facts.map(|f| &f.info).filter(|info| info.duration > 0.0 && !form.audio_only);
                let size = whole.map(|info| info.size as f64 * (length / info.duration).min(1.0));
                let outcome = match (size, facts.is_some() || form.audio_only) {
                    (Some(size), _) => Outcome::new(format!("~{}", recoder::human_size(size as u64)), how),
                    (None, true) => Outcome::new(length_text(length), how),
                    (None, false) => Outcome { says: None, ..Outcome::new("", how) },
                };
                if replace { outcome.warn(RECYCLES) } else { outcome }
            }
        };
        let possible = problem.is_none() && !ext.is_empty();
        Foot { enabled: possible, destructive: replace, ..Foot::new("Export", outcome) }
    });
    match pressed {
        Some(Pressed::Bright) => {
            let target = if replace {
                form.source.with_file_name(recoder::cut_file_name(&form.source, form.start, form.end, &ext))
            } else {
                form.target(&ext, settings)
            };
            let cut = CutOptions { audio_only: form.audio_only, ..cut_to(target, &form.source, form.start, form.end, settings) };
            Some(ExportAction::Export { cut, replace })
        }
        Some(_) => Some(ExportAction::Cancel),
        None => action,
    }
}

/// The name alone can be typed in; what comes after it is there to be read. All of it is selected when it is `fresh`.
/// Returns whether it was changed.
fn name_field(ui: &mut Ui, name: &mut String, ext: &str, fresh: &mut bool) -> bool {
    const APART: f32 = 8.0;
    ui.spacing_mut().icon_spacing = APART;
    let id = ui.scope_id().with("name");
    let width = |text: &str| ui.painter().layout_no_wrap(text.to_owned(), theme::text(13.0), T1).size().x;
    let room = ui.available_width() - 20.0 - width(ext) - APART;
    // left as it is, a name too long for the field would stop half-way a letter
    let fades = !ui.memory(|m| m.has_focus(id)) && width(name) > room;
    let shown = fades.then(|| name.clone());
    let mut unseen = |ui: &Ui, text: &dyn egui::TextBuffer, _: f32| {
        ui.painter().layout_no_wrap(text.as_str().to_owned(), theme::text(13.0), Color32::TRANSPARENT)
    };
    let suffix = RichText::new(ext).font(theme::text(13.0)).color(T2);
    let mut edit = TextEdit::singleline(&mut *name).id(id).char_limit(LONGEST).suffix(suffix);
    if fades {
        edit = edit.layouter(&mut unseen);
    }
    let field = theme::field(ui, edit, None);
    if let Some(name) = shown {
        let inside = Rect::from_min_size(field.rect.min + vec2(10.0, 0.0), vec2(room, field.rect.height()));
        theme::fading_text(ui.painter(), inside, &name, theme::text(13.0), T1);
    }
    if *fresh && !ui.is_sizing_pass() {
        *fresh = false;
        select_all(ui.ctx(), id, name);
    }
    field.changed()
}

// Rename

/// For a clip or a folder that is to be called something else, or for a folder that is yet to be.
pub struct RenameForm {
    /// None: there is no such folder yet
    source: Option<PathBuf>,
    dir: PathBuf,
    /// what stays as it is after the name, with its dot
    ext: String,
    /// without that
    name: String,
    /// typed by hand: a click beside the dialog mustn't throw it away
    pub edited: bool,
    fresh: bool,
    /// the last name looked for, and whether something is called that already
    taken: (String, bool),
}

impl RenameForm {
    fn of(source: Option<PathBuf>, dir: &Path, name: String, ext: String) -> Self {
        RenameForm { source, dir: dir.to_path_buf(), ext, name, edited: false, fresh: true, taken: (String::new(), false) }
    }

    /// A clip stays in its folder, and the kind of file it is.
    pub fn new(source: &Path) -> Self {
        let name = source.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        Self::of(Some(source.to_path_buf()), source.parent().unwrap_or(Path::new("")), name, extension(source))
    }

    pub fn folder(source: &Path) -> Self {
        Self::of(Some(source.to_path_buf()), source.parent().unwrap_or(Path::new("")), file_name(source), String::new())
    }

    pub fn new_folder(dir: &Path) -> Self {
        let name = file_name(&recoder::unique_path(dir.join("New folder")));
        Self::of(None, dir, name, String::new())
    }

    /// Without the extension.
    pub fn name(&mut self) -> &mut String {
        &mut self.name
    }

    pub fn extension(&self) -> &str {
        &self.ext
    }

    /// Where it will be.
    pub fn target(&self) -> PathBuf {
        self.dir.join(recoder::file_name(&self.name, &self.ext))
    }

    /// The disk is only asked when the name has changed.
    fn is_taken(&mut self) -> bool {
        if self.taken.0 != self.name {
            let new = self.target();
            let same = self.source.as_ref().is_some_and(|source| new.to_string_lossy().to_lowercase() == source.to_string_lossy().to_lowercase());
            self.taken = (self.name.clone(), !same && new.exists());
        }
        self.taken.1
    }

    /// What is wrong with the name, if anything, and more about it.
    pub fn problem(&mut self) -> Option<(&'static str, &'static str)> {
        name_problem(&self.name).or_else(|| self.is_taken().then_some(("Name taken", "")))
    }
}

/// With its dot, as it is written.
fn extension(file: &Path) -> String {
    file.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default()
}

/// None as long as nothing is decided, and then what it will be called, with its folder, unless it was cancelled.
pub fn rename(ui: &mut Ui, form: &mut RenameForm) -> Option<Option<PathBuf>> {
    let (title, about, does) = match &form.source {
        Some(source) => ("Rename", file_name(source), "Rename"),
        None => ("New folder", crate::folder::dir_name(&form.dir), "Create"),
    };
    let pressed = page(ui, title, Some((&about, "", T2)), |ui| {
        let ext = form.ext.clone();
        row(ui, if ext.is_empty() { "Name" } else { "File name" }, COLUMN, |ui| form.edited |= name_field(ui, &mut form.name, &ext, &mut form.fresh));
        let problem = form.problem();
        let outcome = problem.map_or(Outcome::new("", ""), |(says, detail)| Outcome::error(says, detail));
        Foot { enabled: problem.is_none(), ..Foot::new(does, outcome) }
    });
    pressed.map(|pressed| (pressed == Pressed::Bright).then(|| form.target()))
}

/// "1 video · 2 audio", and what this format leaves out.
fn tracks_text(tracks: &Tracks, ext: &str, audio_only: bool) -> (String, &'static str) {
    if audio_only {
        return (format!("{} audio", tracks.audio), "");
    }
    let subtitles = tracks.kept(ext).saturating_sub(tracks.video + tracks.audio);
    let kinds = [(tracks.video, "video"), (tracks.audio, "audio"), (subtitles, "subtitles")];
    let kept = kinds.iter().filter(|(n, _)| *n > 0).map(|(n, kind)| format!("{n} {kind}")).collect::<Vec<_>>().join(" · ");
    let left_out = match (subtitles < tracks.subtitle, tracks.other > 0) {
        (true, _) => "subtitles need MKV",
        (false, true) => "data left out",
        (false, false) => "",
    };
    (kept, left_out)
}

/// What Export would save with the settings last used, without asking: Enter while trimming. `keyframes` is left for
/// whoever knows them already.
pub fn quick_cut(source: &Path, start: f64, end: f64, settings: &Settings) -> CutOptions {
    let name = recoder::cut_file_name(source, start, end, &settings.container.extension(source));
    cut_to(clip_folder(source, settings).join(name), source, start, end, settings)
}

fn cut_to(target: PathBuf, source: &Path, start: f64, end: f64, settings: &Settings) -> CutOptions {
    let (source, exact) = (source.to_path_buf(), settings.exact_cut);
    CutOptions { source, target, start, end, exact, overwrite: false, audio_only: false, keyframes: None, levels: Vec::new() }
}

// After a cut

pub struct AfterExport {
    pub source: PathBuf,
    pub exported: PathBuf,
    /// e.g. "12.4 MB"
    pub size: String,
    recycle: bool,
    recode: bool,
}

impl AfterExport {
    /// What was ticked the last time is ticked again.
    pub fn new(source: PathBuf, exported: PathBuf, size: String, settings: &Settings) -> Self {
        let recode = settings.convert_after_export && recoder::is_video_path(&exported);
        AfterExport { source, exported, size, recycle: settings.trash_original, recode }
    }
}

pub enum AfterAction {
    Skip,
    /// `recode` with the codec, quality and encoder in the settings, in the clip's own place
    Continue { recycle: bool, recode: bool },
    ShowInFolder,
}

pub fn after_export(ui: &mut Ui, form: &mut AfterExport, settings: &mut Settings, encoders: Option<&EncoderInfo>) -> Option<AfterAction> {
    let size = format!(" · {}", form.size);
    let pressed = page(ui, "Finish clip", Some((&file_name(&form.exported), &size, T2)), |ui| {
        row(ui, "Original", COLUMN, |ui| theme::check(ui, &mut form.recycle, "Move to Recycle Bin"));
        // just the sound has no picture to re-encode
        if recoder::is_video_path(&form.exported) {
            row(ui, "Clip", COLUMN, |ui| theme::check(ui, &mut form.recode, "Re-encode"));
            when(ui, form.recode, |ui| codec_rows(ui, settings, encoders));
        }
        let (aside, enabled) = (Aside::Button("Show in folder"), form.recycle || form.recode);
        Foot { aside, enabled, destructive: form.recycle, ..Foot::new("Finish", Outcome::UNKNOWN) }
    });
    pressed.map(|pressed| match pressed {
        Pressed::Aside => AfterAction::ShowInFolder,
        Pressed::Quiet => AfterAction::Skip,
        Pressed::Bright => {
            settings.trash_original = form.recycle;
            if recoder::is_video_path(&form.exported) {
                settings.convert_after_export = form.recode;
            }
            AfterAction::Continue { recycle: form.recycle, recode: form.recode }
        }
    })
}

// Re-encode

/// Codec, quality and encoder: what a test encode depends on.
type Wanted = (CodecKey, u8, &'static str);

/// What a file will weigh with the settings chosen, found out by encoding a few seconds of it in the background.
#[derive(Default)]
struct SizeEstimate {
    wanted: Option<Wanted>,
    since: f64,
    /// one at a time: a slider dragged to and fro mustn't pile them up
    running: Option<TestEncode>,
    known: Vec<(Wanted, Result<u64, String>)>,
}

/// Given up as soon as nobody waits for it. Until it ends, Windows lets nobody rename or delete the file.
struct TestEncode {
    wanted: Wanted,
    size: Receiver<Result<u64, String>>,
    cancel: Canceller,
}

impl Drop for TestEncode {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

/// The settings must sit still this long, in seconds, before a test encode is worth it.
const STILL: f64 = 0.4;

impl SizeEstimate {
    fn of(&mut self, ctx: &Context, tools: &Tools, source: &Path, wanted: Wanted) -> Option<&Result<u64, String>> {
        let now = ctx.input(|i| i.time);
        if self.wanted != Some(wanted) {
            (self.wanted, self.since) = (Some(wanted), now);
        }
        if let Some(running) = &self.running {
            let size = match running.size.try_recv() {
                Ok(size) => Some(size),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => Some(Err("Test encode failed".into())),
            };
            if let Some(size) = size {
                self.known.push((running.wanted, size));
                self.running = None;
            }
        }
        let found = self.known.iter().position(|(w, _)| *w == wanted);
        if found.is_none() && self.running.as_ref().is_none_or(|r| r.wanted != wanted) {
            let wait = STILL - (now - self.since);
            if wait > 0.0 {
                ctx.request_repaint_after(Duration::from_secs_f64(wait));
            } else {
                let ((tx, size), cancel) = (mpsc::channel(), Canceller::default());
                let (ctx, tools, source, stop) = (ctx.clone(), tools.clone(), source.to_path_buf(), cancel.clone());
                std::thread::spawn(move || {
                    let _ = tx.send(recoder::estimate_size(&tools, &source, wanted.0, wanted.1, wanted.2, &stop));
                    ctx.request_repaint();
                });
                self.running = Some(TestEncode { wanted, size, cancel });
            }
        }
        found.map(|i| &self.known[i].1)
    }
}

pub struct RecodeForm {
    source: PathBuf,
    /// only this much of it
    pub part: Option<CutOptions>,
    /// asked for each time, never remembered
    replace: bool,
    estimate: SizeEstimate,
}

impl RecodeForm {
    pub fn new(source: PathBuf) -> Self {
        RecodeForm { source, part: None, replace: false, estimate: SizeEstimate::default() }
    }

    pub fn of(self, part: Option<CutOptions>) -> Self {
        RecodeForm { part, ..self }
    }
}

pub enum RecodeAction {
    Cancel,
    /// With the codec, quality and encoder in the settings. `replace`: the new file takes the original's place, which
    /// goes to the Recycle Bin.
    Convert { replace: bool },
}

pub fn recode(
    ui: &mut Ui,
    form: &mut RecodeForm,
    known: Known,
    settings: &mut Settings,
    encoders: Option<&EncoderInfo>,
    tools: &Tools,
) -> Option<RecodeAction> {
    let facts = known.and_then(|k| k.as_ref().ok());
    let problem = picture_problem(known);
    let (name, after, color) = about(&form.source, form.part.as_ref(), facts.map(Facts::codec_and_size).unwrap_or_default());
    let pressed = page(ui, "Re-encode", Some((&name, &after, color)), |ui| {
        codec_rows(ui, settings, encoders);
        // a part of it can't stand in for all of it
        if form.part.is_none() {
            output_row(ui, &mut form.replace);
        }

        let codec = settings.codec.codec();
        // which one of the graphics card's works takes a while to find out, the processor's always does
        let encoder = if settings.hardware { encoders.map(|e| recoder::pick_encoder(codec, true, &e.usable)) } else { Some(codec.software) };
        let size = encoder.filter(|_| facts.is_some() && problem.is_none()).and_then(|encoder| {
            form.estimate.of(ui.ctx(), tools, &form.source, (settings.codec, settings.quality, encoder)).cloned()
        });
        let outcome = match (problem, facts, size) {
            (Some((says, detail)), ..) => Outcome::error(says, detail),
            (_, Some(f), Some(Ok(bytes))) => {
                let size = format!("~{}", recoder::human_size((bytes as f64 * f.share(form.part.as_ref())) as u64));
                match ((bytes as f64 / f.info.size.max(1) as f64 - 1.0) * 100.0).round() as i64 {
                    0 => Outcome::new(size, "Same size"),
                    n @ 1.. => Outcome::new(size, "").warn(format!("{n}% larger")),
                    n => Outcome::new(size, format!("{}% smaller", -n)),
                }
            }
            (_, _, Some(Err(why))) => Outcome::new("Size unknown", why),
            _ => Outcome::UNKNOWN,
        };
        let outcome = if form.replace && problem.is_none() { outcome.warn(RECYCLES) } else { outcome };
        Foot { enabled: problem.is_none(), destructive: form.replace, ..Foot::new("Re-encode", outcome) }
    });
    pressed.map(|pressed| if pressed == Pressed::Bright { RecodeAction::Convert { replace: form.replace } } else { RecodeAction::Cancel })
}

// Fit for Discord

/// What each of the sizes is for.
fn fit_caption(mb: u64) -> &'static str {
    match mb {
        20 => "Free accounts",
        50 => "Nitro Basic",
        _ => "Link embeds",
    }
}

/// A number being typed in after Custom was picked.
struct Typed {
    text: String,
    /// not drawn yet
    fresh: bool,
}

/// The resolution or the frame rate: left to the plan, picked from a list or typed in.
struct Number<'a> {
    name: &'static str,
    unit: &'static str,
    listed: &'a [u32],
    /// what this clip can have
    limits: RangeInclusive<u32>,
    /// an encoder wants an even height
    step: u32,
    saved: &'a mut Option<u32>,
    typed: &'a mut Option<Typed>,
    /// said after what Auto comes to
    more: String,
}

/// The clip's own size or rate, as good as it gets.
const ORIGINAL: &str = "original";

impl Number<'_> {
    /// `comes_to` says what a choice leads to: the number, and a word for how it will look. Returns what may be typed
    /// in when something else was.
    fn row(self, ui: &mut Ui, comes_to: impl Fn(Option<u32>) -> Option<(u32, &'static str)>) -> Option<String> {
        let Number { name, unit, listed, limits, step, saved, typed, more } = self;
        // more than this clip has counts as Auto, and stays saved for the next one
        let now = saved.filter(|n| limits.contains(n));
        if let (None, Some(n)) = (&typed, now.filter(|n| !listed.contains(n))) {
            *typed = Some(Typed { text: n.to_string(), fresh: false });
        }
        let with_unit = |n: u32| format!("{n}{unit}");
        let word = |n: Option<u32>| comes_to(n).map_or("", |(_, word)| word);
        let read = |text: &str| text.trim().parse().ok().filter(|n| limits.contains(n));
        let mut wrong = None;
        row(ui, name, COLUMN, |ui| {
            ui.horizontal(|ui| {
                const FIELD: f32 = 88.0;
                let id = ui.scope_id().with("typed");
                let typing = ui.memory(|m| m.has_focus(id));
                if now.is_none() && !typing {
                    // it was typed in for a larger clip, before anything was known about this one
                    *typed = None;
                }
                let whole = ui.available_width();
                ui.scope(|ui| {
                    ui.set_width(if typed.is_some() { whole - FIELD - 8.0 } else { whole });
                    let (shown, detail) = match (&typed, now) {
                        (Some(typed), _) => ("Custom".into(), read(&typed.text).map_or("", |n| word(Some(n))).into()),
                        (None, Some(n)) => (with_unit(n), word(now).into()),
                        (None, None) => ("Auto".into(), comes_to(None).map(|(n, _)| with_unit(n) + &more).unwrap_or_default()),
                    };
                    pick(ui, name, &shown, &detail, |ui| {
                        let mut picked = false;
                        let auto = comes_to(None).map(|(n, word)| format!("{} · {word}", with_unit(n))).unwrap_or_default();
                        if theme::choice(ui, "Auto", &auto, typed.is_none() && now.is_none()) {
                            (*saved, *typed, picked) = (None, None, true);
                        }
                        for &n in listed.iter().filter(|n| limits.contains(n)) {
                            if theme::choice(ui, &with_unit(n), word(Some(n)), typed.is_none() && now == Some(n)) {
                                (*saved, *typed, picked) = (Some(n), None, true);
                            }
                        }
                        if theme::choice(ui, "Custom", "", typed.is_some()) && typed.is_none() {
                            // from what it would be now
                            let n = now.or(comes_to(None).map(|(n, _)| n)).unwrap_or(*limits.end());
                            (*saved, *typed, picked) = (Some(n - n % step), Some(Typed { text: (n - n % step).to_string(), fresh: true }), true);
                        }
                        picked
                    });
                });
                let Some(typed) = typed else { return };
                if !typing {
                    typed.text = saved.unwrap_or(*limits.end()).to_string();
                }
                let suffix = RichText::new(unit.trim_start()).font(theme::text(13.0)).color(T2);
                let field = theme::field(ui, TextEdit::singleline(&mut typed.text).id(id).char_limit(4).suffix(suffix), Some(FIELD));
                field.accessible_name(format!("Custom {}", name.to_lowercase()));
                match read(&typed.text) {
                    Some(n) => *saved = Some(n - n % step),
                    None => wrong = Some(format!("{} to {}", with_unit(*limits.start()), with_unit(*limits.end()))),
                }
                if std::mem::take(&mut typed.fresh) {
                    select_all(ui.ctx(), id, &typed.text);
                }
            });
        });
        wrong
    }
}

pub struct FitForm {
    source: PathBuf,
    /// so many clips at once; what is said here is about the longest of them then
    several: usize,
    /// only this much of it
    pub part: Option<CutOptions>,
    /// the tracks that will be heard, e.g. "Game + Mic"; None when there aren't several to mix
    heard: Option<String>,
    /// the same for `FitOptions::heard`, counted from 0: what is promised here is worked out for these
    pub tracks: Vec<usize>,
    /// how loud each track of the clip is to be, where that isn't as it was recorded
    levels: Vec<f32>,
    height: Option<Typed>,
    fps: Option<Typed>,
}

impl FitForm {
    /// The first track is the one heard, unless `hearing` says otherwise.
    pub fn new(source: PathBuf, heard: Option<String>) -> Self {
        FitForm { source, several: 1, part: None, heard, tracks: vec![0], levels: Vec::new(), height: None, fps: None }
    }

    pub fn of(self, part: Option<CutOptions>) -> Self {
        FitForm { part, ..self }
    }

    pub fn hearing(self, tracks: Vec<usize>) -> Self {
        FitForm { tracks, ..self }
    }

    pub fn at_levels(self, levels: Vec<f32>) -> Self {
        FitForm { levels, ..self }
    }

    pub fn of_several(self, several: usize) -> Self {
        FitForm { several, ..self }
    }

    /// Which tracks are heard was only found out now.
    pub fn hear(&mut self, names: Option<String>, tracks: Vec<usize>) {
        (self.heard, self.tracks) = (names, tracks);
    }
}

pub enum FitChoice {
    Cancel,
    Fit { target_bytes: u64, prefs: FitPrefs },
    /// it already fits: put the original on the clipboard instead
    CopyOriginal,
}

fn clarity_color(clarity: Clarity) -> Color32 {
    match clarity {
        Clarity::Sharp | Clarity::Clear => T2,
        Clarity::Soft => WARN,
        Clarity::Blurry => ERROR,
    }
}

/// The number in "1080p": the shorter side, whichever way up the picture is.
fn lines(encoding: &Encoding) -> u32 {
    encoding.width.min(encoding.height)
}

/// "720p · 60 fps" over "1.7 Mbps · clear"
fn encoding_outcome(encoding: &Encoding) -> Outcome {
    let all = encoding.describe();
    let (picture, rate) = all.rsplit_once(" · ").unwrap_or((&all, ""));
    Outcome { detail_color: clarity_color(encoding.clarity), ..Outcome::new(picture, format!("{rate} · {}", encoding.clarity.word())) }
}

const MB: u64 = 1_000_000;

/// The picture stays as it is; only its wrapping or the sound changes.
const UNTOUCHED: &str = "Original quality";

/// How long a clip may be for what is left of it to fit: size and length go hand in hand.
fn trim_to(duration: f64, target: u64, needed_mb: u64) -> String {
    format!("Trim to {} min", (duration * target as f64 / (needed_mb * MB) as f64 / 60.0) as u64)
}

/// How long a clip may be to keep more of its lines than this one can, e.g. " · 1080p up to 17 s".
fn up_to(clip: &FitSource, target: u64, prefs: FitPrefs) -> Option<String> {
    let FitAction::Encode(encoding) = clip.plan(target, FitPrefs { height: None, ..prefs }).action else { return None };
    // the plan gives up frames before it goes below that
    let most = clip.height().min(1080);
    let seconds = clip.clear_up_to(target, most, prefs.fps.unwrap_or(24), prefs.fast).floor();
    let length = if seconds < 60.0 { format!("{seconds} s") } else { length_text(seconds) };
    (lines(&encoding) < most && seconds >= 3.0).then(|| format!(" · {most}p up to {length}"))
}

pub fn fit(ui: &mut Ui, form: &mut FitForm, known: Known, settings: &mut Settings, encoders: Option<&EncoderInfo>) -> Option<FitChoice> {
    let problem = picture_problem(known);
    let facts = known.and_then(|k| k.as_ref().ok()).filter(|_| problem.is_none());
    let length = facts.map(|f| f.info.duration).filter(|d| *d > 0.0).map(|d| format!(" · {}", length_text(d)));
    let after = facts.map(|f| size_text(f.info.size)).unwrap_or_default() + &length.unwrap_or_default();
    let (name, after, color) = match form.several {
        1 => about(&form.source, form.part.as_ref(), after),
        n => (format!("{n} clips"), facts.map(|f| format!(" · longest {}", length_text(f.info.duration))).unwrap_or_default(), T2),
    };
    let as_loud = |f: &Facts| if form.levels.is_empty() { f.fit.clone() } else { FitSource::new(&f.info.clone().at_levels(&form.levels)) };
    let clip = facts.map(|f| as_loud(f).hearing(&form.tracks)).map(|clip| match &form.part {
        Some(cut) => clip.stretch(cut.end - cut.start),
        None => clip,
    });
    let clip = clip.as_ref();
    let heights = clip.map_or(144..=4320, |c| 144.min(c.height())..=c.height());
    let rates = clip.map_or(1..=240, |c| 1..=(c.fps().round() as u32).clamp(1, 240));
    let gpu = gpu_usable(CodecKey::H264, encoders);
    // the choices this clip can take
    let prefs = |s: &Settings| FitPrefs {
        height: s.fit_height.filter(|h| heights.contains(h)),
        fps: s.fit_fps.filter(|f| rates.contains(f)),
        fast: s.fit_fast && gpu != Some(false),
    };
    let mut plan: Option<FitPlan> = None;
    let pressed = page(ui, "Fit for Discord", Some((&name, &after, color)), |ui| {
        row(ui, "Size limit", COLUMN, |ui| {
            let names = FIT_MB.map(|mb| (mb, format!("{mb} MB")));
            theme::segmented(ui, &mut settings.fit_mb, &names.each_ref().map(|(mb, name)| (*mb, name.as_str())));
            theme::muted(ui, fit_caption(settings.fit_mb));
        });
        let (target, chosen) = (settings.fit_mb * MB, prefs(settings));
        let height = Number {
            name: "Resolution",
            unit: "p",
            listed: &FIT_HEIGHTS,
            limits: heights.clone(),
            step: 2,
            saved: &mut settings.fit_height,
            typed: &mut form.height,
            more: clip.and_then(|c| up_to(c, target, chosen)).unwrap_or_default(),
        };
        let mut wrong = height.row(ui, |height| match &clip?.plan(target, FitPrefs { height, ..chosen }).action {
            FitAction::Encode(e) => Some((lines(e), e.clarity.word())),
            FitAction::AlreadyFits | FitAction::Remux => Some((clip?.height(), ORIGINAL)),
            FitAction::TooLong { .. } => None,
        });
        let chosen = prefs(settings);
        let fps = Number {
            name: "Frame rate",
            unit: " fps",
            listed: &FIT_FPS,
            limits: rates.clone(),
            step: 1,
            saved: &mut settings.fit_fps,
            typed: &mut form.fps,
            more: String::new(),
        };
        wrong = wrong.or(fps.row(ui, |fps| match &clip?.plan(target, FitPrefs { fps, ..chosen }).action {
            FitAction::Encode(e) => Some((e.fps.round() as u32, e.clarity.word())),
            FitAction::AlreadyFits | FitAction::Remux => Some((clip?.fps().round() as u32, ORIGINAL)),
            FitAction::TooLong { .. } => None,
        }));
        encoder_row(ui, &mut settings.fit_fast, CodecKey::H264, encoders, Some(["Sharper, slower", "Faster, slightly softer"]));
        if let Some(heard) = &form.heard {
            row(ui, "Audio", COLUMN, |ui| fact(ui, Some((heard, ""))));
        }

        let chosen = prefs(settings);
        plan = clip.map(|c| c.plan(target, chosen));
        let action = plan.as_ref().map(|p| &p.action);
        let problem = problem.or(facts.zip(action).filter(|(f, a)| lacks_length(f, a)).map(|_| (NO_LENGTH, "")));
        let outcome = match (problem, &wrong, clip.zip(action)) {
            (Some((says, detail)), ..) => Outcome::error(says, detail),
            (_, Some(limits), _) => Outcome::error("Out of range", limits),
            (.., None) => Outcome::UNKNOWN,
            (.., Some((_, FitAction::AlreadyFits | FitAction::Remux))) if form.several > 1 => Outcome::new(format!("Under {} MB each", settings.fit_mb), ""),
            (.., Some((_, FitAction::AlreadyFits))) => Outcome::new("Already fits", ""),
            (.., Some((clip, FitAction::Remux))) => Outcome::new(format!("{}p · {} fps", clip.height(), clip.fps().round()), UNTOUCHED),
            (.., Some((_, FitAction::Encode(e)))) => encoding_outcome(e),
            (.., Some((clip, FitAction::TooLong { needed_mb }))) => {
                let trim = trim_to(clip.duration(), target, *needed_mb);
                let bigger = FIT_MB.iter().find(|mb| *mb >= needed_mb);
                Outcome::error("Too long", bigger.map_or(trim.clone(), |mb| format!("{trim} or choose {mb} MB")))
            }
        };
        let possible = problem.is_none() && wrong.is_none() && !matches!(action, Some(FitAction::TooLong { .. }));
        let bright = if form.several == 1 && matches!(action, Some(FitAction::AlreadyFits)) { "Copy file" } else { "Fit" };
        Foot { enabled: possible, ..Foot::new(bright, outcome) }
    });
    pressed.map(|pressed| match (pressed, plan.map(|p| p.action)) {
        (Pressed::Bright, Some(FitAction::AlreadyFits)) if form.several == 1 => FitChoice::CopyOriginal,
        (Pressed::Bright, _) => FitChoice::Fit { target_bytes: settings.fit_mb * MB, prefs: prefs(settings) },
        _ => FitChoice::Cancel,
    })
}

// Share

/// Discord shows a player for linked videos up to about this size, and a plain link above it.
pub const EMBED_BYTES: u64 = 100 * MB;

pub struct ShareForm {
    source: PathBuf,
    /// only this much of it
    pub part: Option<CutOptions>,
    /// in bytes: this much is known without ffprobe, and what is offered depends on it
    size: u64,
    /// comes back when Litterbox is chosen again
    expiry: Expiry,
    /// the audio tracks that are heard, counted from 0: what goes up shrunk has these in one
    pub tracks: Vec<usize>,
}

impl ShareForm {
    pub fn new(source: PathBuf, settings: &Settings) -> Self {
        let expiry = if let Host::Litterbox(expiry) = settings.share_host { expiry } else { Expiry::Day };
        let size = std::fs::metadata(&source).map_or(0, |m| m.len());
        ShareForm { source, part: None, size, expiry, tracks: vec![0] }
    }

    pub fn of(self, part: Option<CutOptions>) -> Self {
        // how much of the file that is will be known when its length is
        ShareForm { size: if part.is_some() { 0 } else { self.size }, part, ..self }
    }

    pub fn hearing(self, tracks: Vec<usize>) -> Self {
        ShareForm { tracks, ..self }
    }
}

pub enum ShareChoice {
    Cancel,
    /// To the host in the settings. `shrink`: fit it under `EMBED_BYTES` first.
    Upload { shrink: bool },
}

pub fn share(ui: &mut Ui, form: &mut ShareForm, known: Known, settings: &mut Settings) -> Option<ShareChoice> {
    let facts = known.and_then(|k| k.as_ref().ok());
    let size = facts.map_or(form.size, |f| (f.info.size as f64 * f.share(form.part.as_ref())) as u64);
    let (name, after, color) = about(&form.source, form.part.as_ref(), if size > 0 { size_text(size) } else { String::new() });
    let prefs = FitPrefs { fast: settings.fit_fast, ..Default::default() };
    // mere sound goes up as it is
    let action = facts.filter(|f| f.has_video()).map(|f| {
        let clip = f.fit.clone().hearing(&form.tracks);
        let clip = if let Some(cut) = &form.part { clip.cut_out(cut.end - cut.start) } else { clip };
        clip.plan(EMBED_BYTES, prefs).action
    });
    let needed = known.is_none() || action.as_ref().is_some_and(|a| *a != FitAction::AlreadyFits);
    let mut shrink = false;
    let pressed = page(ui, "Share", Some((&name, &after, color)), |ui| {
        row(ui, "Host", COLUMN, |ui| {
            let mut catbox = settings.share_host == Host::Catbox;
            if theme::segmented(ui, &mut catbox, &[(true, "Catbox"), (false, "Litterbox")]) {
                settings.share_host = if catbox { Host::Catbox } else { Host::Litterbox(form.expiry) };
            }
            theme::muted(ui, if catbox { "Permanent, 200 MB max" } else { "Temporary, 1 GB max" });
        });
        // one in the place of the other
        if settings.share_host == Host::Catbox {
            row(ui, "Userhash", COLUMN, |ui| {
                let hint = RichText::new("Optional, to delete uploads").font(theme::text(13.0)).color(T3);
                let edit = TextEdit::singleline(&mut settings.catbox_userhash).password(true).char_limit(64).hint_text(hint);
                theme::field(ui, edit, None).accessible_name("Userhash");
                settings.catbox_userhash.retain(|c| c.is_ascii_alphanumeric());
            });
        } else {
            row(ui, "Expires after", COLUMN, |ui| {
                pick(ui, "Expires after", form.expiry.label(), "", |ui| {
                    let mut picked = false;
                    for expiry in Expiry::ALL {
                        if theme::choice(ui, expiry.label(), "", expiry == form.expiry) {
                            (form.expiry, settings.share_host, picked) = (expiry, Host::Litterbox(expiry), true);
                        }
                    }
                    picked
                });
            });
        }
        let mut never = false;
        let on = if needed { &mut settings.share_fit_first } else { &mut never };
        check_row(ui, "Video", needed, on, if size > EMBED_BYTES { "Shrink under 100 MB" } else { "Convert for Discord" });

        shrink = needed && settings.share_fit_first;
        let host = settings.share_host;
        let public = |detail: &str| Outcome::new("Public link", detail);
        let (outcome, possible) = match (known, facts) {
            // it can go up as it is all the same
            (Some(Err(reason)), _) => (public("").warn(reason), true),
            (_, Some(facts)) => {
                let sent = if shrink { size.min(EMBED_BYTES) } else { size };
                let no_length = action.as_ref().is_some_and(|a| lacks_length(facts, a));
                let too_long = matches!(action, Some(FitAction::TooLong { .. }));
                match &action {
                    Some(FitAction::TooLong { needed_mb }) if shrink => {
                        let length = facts.info.duration * facts.share(form.part.as_ref());
                        (Outcome::error("Too long to shrink", trim_to(length, EMBED_BYTES, *needed_mb)), false)
                    }
                    Some(_) if shrink && no_length => (Outcome::error("Can't shrink", NO_LENGTH), false),
                    _ if sent > host.max_bytes() => {
                        let elsewhere = host == Host::Catbox && size <= Host::Litterbox(form.expiry).max_bytes();
                        let instead = match (needed && !too_long && !no_length, elsewhere) {
                            (true, true) => "Shrink it or use Litterbox",
                            (true, false) => "Shrink it or trim it",
                            (false, true) => "Trim it or use Litterbox",
                            (false, false) => "Trim it first",
                        };
                        (Outcome::error(format!("Too big for {}", host.name()), instead), false)
                    }
                    Some(FitAction::Encode(e)) if shrink => {
                        let public = public(&format!("{}p · {}", lines(e), e.clarity.word()));
                        (Outcome { detail_color: clarity_color(e.clarity), ..public }, true)
                    }
                    Some(FitAction::Remux) if shrink => (public(UNTOUCHED), true),
                    Some(_) if size > EMBED_BYTES => (public("").warn("Over 100 MB: no player in Discord"), true),
                    // so it isn't the picture that needs work, but the sound
                    Some(FitAction::Remux) if facts.fit.plays_everywhere() => (public("").warn("Plays only the first audio track"), true),
                    Some(FitAction::AlreadyFits) => (public("Plays in Discord"), true),
                    Some(_) => (public("").warn("May not play in Discord"), true),
                    None => (public(""), true),
                }
            }
            _ => (Outcome { detail: None, ..public("") }, true),
        };
        Foot { enabled: possible, ..Foot::new("Upload", outcome) }
    });
    pressed.map(|pressed| if pressed == Pressed::Bright { ShareChoice::Upload { shrink } } else { ShareChoice::Cancel })
}

// Uploads

/// What was asked for with the link in it. Where something would be gone for good, a second click has confirmed it.
pub enum SharedChoice {
    Close,
    Copy(String),
    Open(String),
    /// from Catbox, and then from the list
    Delete(String),
    /// from the list only
    Forget(String),
}

fn ago(seconds: i64) -> String {
    match seconds {
        ..60 => "just now".into(),
        60..3600 => format!("{} min ago", seconds / 60),
        3600..86_400 => format!("{} h ago", seconds / 3600),
        86_400..172_800 => "yesterday".into(),
        _ => format!("{} days ago", seconds / 86_400),
    }
}

fn left(seconds: i64) -> String {
    match seconds {
        ..=0 => "expired".into(),
        1..3600 => format!("expires in {} min", (seconds + 59) / 60),
        _ => format!("expires in {} h", (seconds + 3599) / 3600),
    }
}

/// Newest first; `list` has them the other way round. `now` is `upload::now()`.
pub fn shared(ui: &mut Ui, list: &[Shared], userhash: &str, now: u64) -> Option<SharedChoice> {
    let mut choice = None;
    let pressed = page(ui, "Uploads", None, |ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        if list.is_empty() {
            let (_, place) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::hover());
            long_text(ui, place, ("No uploads", T2), "", theme::text(13.0));
        }
        for (i, item) in list.iter().enumerate().rev() {
            // `page` draws a line of its own where the rows go on out of sight, and two close together look like a mistake
            let (y, view) = (ui.cursor().top(), ui.clip_rect().y_range().shrink(12.0));
            if i + 1 < list.len() && view.contains(y) {
                theme::hairline(ui.painter(), ui.max_rect().x_range(), y, theme::veil(10.0));
            }
            // by its place and not by its link alone: Catbox gives the same file the same one twice
            let id = ui.scope_id().with((i, &item.url));
            // there is a "Copy link" in every row
            let group = UiBuilder::new().scope_id(id).accessibility_role(Role::Group).accessibility_label(&item.name);
            choice = ui.scope_builder(group, |ui| upload_row(ui, id, item, userhash, now)).inner.or(choice.take());
        }
        Foot::close(Aside::Nothing)
    });
    if pressed.is_some() { Some(SharedChoice::Close) } else { choice }
}

/// For so many seconds a button says that the link was copied.
const COPIED: f64 = 1.5;
/// For so many it asks for a second click before a link or a file is gone for good.
const ASKING: f64 = 3.0;
/// Two clicks closer together than this are a double click and count as one.
const DOUBLE: f64 = 0.3;

fn upload_row(ui: &mut Ui, id: Id, item: &Shared, userhash: &str, now: u64) -> Option<SharedChoice> {
    let expires = item.expires_in(now);
    let gone = expires.is_some_and(|s| s <= 0);
    let last = if item.host == Host::Catbox && !userhash.is_empty() { "Delete" } else { "Forget" };
    let names: &[&str] = if gone { &[last] } else { &["Copy link", "Open", last] };
    // as wide as what it asks, so that nothing moves when it does
    let widest = |name| if name == last { "Confirm" } else { name };
    let widths: Vec<f32> = names.iter().map(|name| theme::button_width(ui, widest(name), 56.0)).collect();
    let buttons = widths.iter().sum::<f32>() + 8.0 * (names.len() - 1) as f32;

    let below = ui.available_width() < 420.0;
    let (_, rect) = ui.allocate_space(vec2(ui.available_width(), if below { 48.0 + 28.0 + 10.0 } else { 48.0 }));
    let text = if below { rect } else { rect.with_max_x(rect.right() - buttons - APART) };
    let line = |y: f32| Rect::from_min_size(text.min + vec2(0.0, y - 9.0), vec2(text.width(), 18.0));
    let name = ui.interact(line(16.0), id.with("name"), Sense::hover());
    long_text(ui, name, (&item.name, if gone { T3 } else { T1 }), "", theme::text(13.0));
    // how long it still lasts matters more than how old it is, and there isn't always room for both
    let when = expires.map_or_else(|| ago(now as i64 - item.at as i64), left);
    let details = [item.host.name(), &recoder::human_size(item.size), &when].join(" · ");
    let place = ui.interact(line(33.0), id.with("details"), Sense::hover());
    long_text(ui, place, (&details, if gone { T3 } else { T2 }), "", theme::text(12.0));

    let mut choice = None;
    let mut at = if below { rect.left_top() + vec2(0.0, 48.0) } else { pos2(rect.right() - buttons, rect.top() + 10.0) };
    for (&name, width) in names.iter().zip(widths) {
        let (id, time) = (id.with(name), ui.input(|i| i.time));
        let since = time - ui.data(|d| d.get_temp(id)).unwrap_or(f64::NEG_INFINITY);
        let (shown, fill, lasts) = match name {
            "Copy link" if since < COPIED => ("Copied", Fill::Quiet, COPIED),
            "Copy link" | "Open" => (name, Fill::Quiet, COPIED),
            _ if since < ASKING => ("Confirm", Fill::Light, ASKING),
            _ => (name, Fill::Quiet, ASKING),
        };
        if since < lasts {
            ui.ctx().request_repaint_after(Duration::from_secs_f64(lasts - since));
        }
        let mut button = theme::button_at(ui, Rect::from_min_size(at, vec2(width, 28.0)), id, shown, fill, true);
        if name == "Copy link" {
            button = theme::tip(button, &item.url, "");
        }
        if button.clicked() {
            let (url, mut clicked) = (item.url.clone(), time);
            choice = match name {
                "Copy link" => Some(SharedChoice::Copy(url)),
                "Open" => Some(SharedChoice::Open(url)),
                // an expired link is no loss, but any other can't be found again
                _ if !gone && !(DOUBLE..ASKING).contains(&since) => None,
                _ => {
                    clicked = f64::NEG_INFINITY;
                    Some(if name == "Delete" { SharedChoice::Delete(url) } else { SharedChoice::Forget(url) })
                }
            };
            ui.data_mut(|d| d.insert_temp(id, clicked));
            ui.ctx().request_repaint_after(Duration::from_secs_f64(lasts));
        }
        at.x += width + 8.0;
    }
    choice
}

// Settings

pub enum SettingsAction {
    Close,
    Shortcuts,
    /// where Windows lets the default player be chosen
    WindowsSettings,
    /// ask for a folder and put it in `settings.export_folder`
    Folder,
}

/// What has no dialog of its own to be set in; the rest is remembered where it is used.
pub fn settings(ui: &mut Ui, s: &mut Settings, ffmpeg_missing: bool) -> Option<SettingsAction> {
    const COLUMN: f32 = 148.0;
    let mut action = None;
    let warning = ffmpeg_missing.then_some(("ffmpeg not found", "", WARN));
    let pressed = page(ui, "Settings", warning, |ui| {
        // more rows than elsewhere: closer together, and in groups, they all fit into the usual window, the warning as well
        let (gap, between) = match (stacked(ui, COLUMN), ffmpeg_missing) {
            (true, _) => (GAP, 0.0),
            (_, false) => (6.0, 10.0),
            (_, true) => (4.0, 10.0),
        };
        ui.spacing_mut().item_spacing.y = gap;
        // and a tick box needn't be as high as a button
        let tick = |ui: &mut Ui, name: &str, on: &mut bool, string: &str| {
            let usual = ui.spacing().interact_size.y;
            ui.spacing_mut().interact_size.y = usual.min(24.0);
            row(ui, name, COLUMN, |ui| theme::check(ui, on, string));
            ui.spacing_mut().interact_size.y = usual;
        };
        row(ui, "Look", COLUMN, |ui| theme::segmented(ui, &mut s.glass, &[(true, "Glass"), (false, "Solid")]));
        row(ui, "Spectrograph timeline", COLUMN, |ui| theme::segmented(ui, &mut s.spectrograph, &[(true, "Enabled"), (false, "Disabled")]));
        tick(ui, "Black bars", &mut s.ambient, "Ambient light");
        tick(ui, "Audio", &mut s.hear_all, "All tracks");

        ui.add_space(between);
        tick(ui, "Clip start", &mut s.exact_cut, "Exact frame");
        row(ui, "Clip format", COLUMN, |ui| format_combo(ui, &mut s.container, None));
        row(ui, "Clip folder", COLUMN, |ui| {
            let folder = s.export_folder.as_ref().map_or("Same as source".into(), |f| f.to_string_lossy());
            match folder_field(ui, "Clip folder", &folder, s.export_folder.is_some()) {
                Some(FolderPressed::Choose) => action = Some(SettingsAction::Folder),
                Some(FolderPressed::Reset) => s.export_folder = None,
                None => {}
            }
        });

        ui.add_space(between);
        tick(ui, "Start screen", &mut s.recent, "Recent clips");
        tick(ui, "Dialogs", &mut s.movable_dialogs, "Draggable");
        row(ui, "Default player", COLUMN, |ui| {
            if theme::secondary(ui, "Windows settings").clicked() {
                action = Some(SettingsAction::WindowsSettings);
            }
        });
        Foot::close(Aside::Button("Shortcuts"))
    });
    match pressed {
        Some(Pressed::Aside) => Some(SettingsAction::Shortcuts),
        Some(_) => Some(SettingsAction::Close),
        None => action,
    }
}

// Leaving

/// The window was to close while `job` was running. True: close it all the same.
pub fn leaving(ui: &mut Ui, job: &str) -> Option<bool> {
    let pressed = page(ui, "Still working", Some((job, "", T2)), |_| {
        let foot = Foot::close(Aside::Nothing);
        Foot { quiet: Some("Keep open"), bright: "Stop and close", hold: true, ..foot }
    });
    pressed.map(|pressed| pressed == Pressed::Bright)
}

// Shortcuts

type Group = (&'static str, &'static [(&'static str, &'static [&'static str])]);

/// The two columns, or the one after the other.
const SHORTCUTS: [&[Group]; 2] = [
    &[
        (
            "Playback",
            &[
                ("Play or pause", &["Space", "K"]),
                ("Seek, hold to glide", &["←", "→"]),
                ("Start or end", &["Ctrl+←", "Ctrl+→"]),
                ("Previous or next, twice", &["Ctrl+←", "Ctrl+→"]),
                ("Frame by frame", &[",", "."]),
                ("Slower or faster", &["J", "L"]),
            ],
        ),
        ("Sound", &[("Volume", &["↑", "↓", "Wheel"]), ("Mute", &["M"]), ("Audio track", &["A"])]),
        ("View", &[("Fullscreen", &["F", "F11", "Enter"]), ("Subtitles", &["S"]), ("Shortcuts", &["F1"]), ("Back", &["Esc"])]),
        (
            "Browse",
            &[("Move", &["Arrows", "WASD"]), ("Play", &["Enter"]), ("Select", &["Shift+Arrows"]), ("Select all", &["Ctrl+A"]), ("Search", &["Ctrl+F"])],
        ),
    ],
    &[
        (
            "Trim",
            &[
                ("Mark start, then end", &["T"]),
                ("Set start or end", &["I", "O"]),
                ("Go to start or end", &["Ctrl+←", "Ctrl+→"]),
                ("Cut", &["Enter"]),
                ("Cut and copy", &["Ctrl+C"]),
                ("Export", &["E"]),
            ],
        ),
        (
            "Clip",
            &[
                ("Open", &["O", "Ctrl+O"]),
                ("Previous or next", &["Page Up", "Page Down"]),
                ("Newest", &["N"]),
                ("Copy file", &["Ctrl+C"]),
                ("Copy frame", &["Ctrl+Shift+C"]),
                ("Rename", &["F2"]),
                ("Favourite", &["B"]),
                ("Recycle", &["Delete"]),
                ("Undo", &["Ctrl+Z"]),
            ],
        ),
    ],
];

/// True when it was closed.
pub fn shortcuts(ui: &mut Ui) -> bool {
    page(ui, "Shortcuts", None, |ui| {
        let whole = Rect::from_min_size(ui.cursor().min, vec2(ui.available_width(), 0.0));
        let two = whole.width() >= 480.0;
        let width = if two { (whole.width() - 32.0) / 2.0 } else { whole.width() };
        let mut at = whole.min;
        let mut bottom = at.y;
        for (i, column) in SHORTCUTS.iter().enumerate() {
            if two {
                at = whole.min + vec2(i as f32 * (width + 32.0), 0.0);
            }
            for (name, keys) in column.iter() {
                if at.y > whole.top() {
                    at.y += 10.0;
                }
                ui.painter().text(at + vec2(0.0, 10.0), Align2::LEFT_CENTER, name, theme::strong(12.0), T2);
                at.y += 20.0;
                for (does, caps) in keys.iter() {
                    shortcut(ui, Rect::from_min_size(at, vec2(width, 22.0)), does, caps);
                    at.y += 22.0;
                }
            }
            bottom = bottom.max(at.y);
        }
        ui.advance_cursor_after_rect(whole.with_max_y(bottom));
        Foot::close(Aside::Nothing)
    })
    .is_some()
}

fn shortcut(ui: &mut Ui, rect: Rect, does: &str, caps: &[&str]) {
    ui.painter().text(rect.left_center(), Align2::LEFT_CENTER, does, theme::text(13.0), T1);
    let mut right = rect.right();
    for cap in caps.iter().rev() {
        let galley = ui.painter().layout_no_wrap((*cap).to_owned(), theme::text(12.0), T2);
        let width = (galley.size().x + 10.0).max(18.0).ceil();
        let key = Rect::from_min_size(pos2(right - width, rect.center().y - 9.0), vec2(width, 18.0));
        ui.painter().rect(key, 4.0, theme::veil(6.0), Stroke::new(1.0, theme::veil(20.0)), StrokeKind::Inside);
        ui.painter().galley(key.center() - galley.size() / 2.0, galley, T2);
        right = key.left() - 4.0;
    }
    let (id, read) = (ui.scope_id().with((rect.min.x as i32, does)), format!("{does}: {}", caps.join(", ")));
    ui.interact(rect, id, Sense::hover()).widget_info(|| WidgetInfo::labeled(Role::Label, true, &read));
}

// Times

/// "0:09.853", or "1:02:03.500" past an hour.
pub fn precise_time(seconds: f64) -> String {
    let ms = (seconds.max(0.0) * 1000.0).round() as u64;
    let (h, m, s, frac) = (ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60, ms % 1000);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}.{frac:03}")
    } else {
        format!("{m}:{s:02}.{frac:03}")
    }
}

/// "6.0 s", "1 min 05 s", "1 h 02 min"
pub fn length_text(seconds: f64) -> String {
    let tenths = (seconds.max(0.0) * 10.0).round() as u64;
    let s = seconds.max(0.0).round() as u64;
    match (tenths, s) {
        (..600, _) => format!("{}.{} s", tenths / 10, tenths % 10),
        (_, ..3600) => format!("{} min {:02} s", s / 60, s % 60),
        _ => format!("{} h {:02} min", s / 3600, s % 3600 / 60),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presets::Presets;
    use std::cell::{Cell, RefCell};
    use std::process::Command;
    use std::sync::OnceLock;

    use eframe::egui::accesskit::Toggled;
    use eframe::egui::{Event, Modal, Modifiers, PointerButton, RawInput};
    use recoder::{Audio, Video};

    /// So high that nothing has to scroll.
    const HIGH: Vec2 = vec2(960.0, 900.0);
    const SMALL: Vec2 = vec2(480.0, 400.0);
    const LEAST: Vec2 = vec2(360.0, 220.0);
    const SIZES: [Vec2; 5] = [HIGH, vec2(960.0, 540.0), SMALL, vec2(420.0, 720.0), LEAST];
    const LONG: &str = "Counter-Strike 2 Geschwindigkeitsübertretung im letzten Überstundenentscheid 2026-12-19 21-04-33.03.mp4";

    #[derive(Clone, Debug)]
    struct Node {
        role: Role,
        name: String,
        rect: Rect,
        focused: bool,
        /// ticked or chosen
        on: bool,
        usable: bool,
    }

    impl Node {
        fn is_control(&self) -> bool {
            use Role::*;
            matches!(self.role, Button | CheckBox | RadioButton | ComboBox | Slider | TextInput | PasswordInput)
        }
    }

    /// A window nobody sees with a dialog in it, worked by the names a screen reader would say.
    struct Room<'a> {
        ctx: Context,
        window: Vec2,
        width: Width,
        draw: Box<dyn FnMut(&mut Ui) + 'a>,
        time: f64,
        sheet: Rect,
        /// egui's own answer to Esc and to clicks beside it
        closed: bool,
        nodes: Vec<Node>,
    }

    impl<'a> Room<'a> {
        /// The dialog has just been drawn for the first time.
        fn open(window: Vec2, width: Width, draw: impl FnMut(&mut Ui) + 'a) -> Room<'a> {
            let ctx = Context::default();
            ctx.enable_accesskit();
            theme::install(&ctx);
            let (draw, nodes) = (Box::new(draw), Vec::new());
            let mut room = Room { ctx, window, width, draw, time: 10.0, sheet: Rect::NOTHING, closed: false, nodes };
            room.frame(vec![], 0.0);
            room
        }

        /// It has been up for a while.
        fn new(window: Vec2, width: Width, draw: impl FnMut(&mut Ui) + 'a) -> Room<'a> {
            let mut room = Room::open(window, width, draw);
            room.wait(0.5);
            room
        }

        /// It has been up for a while, and nobody is typing.
        fn rested(mut self) -> Room<'a> {
            self.wait(0.5);
            self.ctx.memory_mut(|m| m.focused().into_iter().for_each(|f| m.surrender_focus(f)));
            self.wait(0.1);
            self
        }

        fn frame(&mut self, events: Vec<Event>, seconds: f64) {
            self.time += seconds;
            let screen_rect = Some(Rect::from_min_size(Pos2::ZERO, self.window));
            let input = RawInput { screen_rect, time: Some(self.time), events, focused: true, ..Default::default() };
            let mut out = self.ctx.run_ui(input, |ui| {
                let modal = Modal::new(Id::unique("sheet")).frame(Frame::NONE);
                let shown = modal.show(ui.ctx(), |ui| Sheet::of(self.window, self.width).show(ui, |ui| (self.draw)(ui)).response.rect);
                self.closed |= shown.should_close();
                self.sheet = shown.inner;
            });
            out.textures_delta.clear();
            let update = out.platform_output.accesskit_update.expect("switched on");
            let node = |(id, n): &(_, egui::accesskit::Node)| {
                let at = |x: f64, y: f64| pos2(x as f32, y as f32);
                let rect = n.bounds().map_or(Rect::NOTHING, |b| Rect::from_min_max(at(b.x0, b.y0), at(b.x1, b.y1)));
                let name = n.label().or(n.value()).unwrap_or_default().to_owned();
                let (focused, on) = (*id == update.focus, n.toggled() == Some(Toggled::True));
                Node { role: n.role(), name, rect, focused, on, usable: !n.is_disabled() }
            };
            self.nodes = update.nodes.iter().map(node).collect();
        }

        fn wait(&mut self, seconds: f64) {
            for _ in 0..4 {
                self.frame(vec![], seconds / 4.0);
            }
        }

        fn controls(&self) -> Vec<Node> {
            self.nodes.iter().filter(|n| n.is_control() && n.usable).cloned().collect()
        }

        fn has(&self, name: &str) -> bool {
            self.nodes.iter().any(|n| n.name == name)
        }

        /// The control of this name, or else the text.
        fn find(&self, name: &str) -> Node {
            let found = self.nodes.iter().filter(|n| n.name == name).max_by_key(|n| n.is_control());
            found.unwrap_or_else(|| panic!("no {name} among {:?}", self.nodes.iter().map(|n| &n.name).collect::<Vec<_>>())).clone()
        }

        fn focused(&self) -> Option<Node> {
            self.controls().into_iter().find(|n| n.focused)
        }

        fn click(&mut self, name: &str) {
            let at = self.find(name).rect.center();
            assert!(at.is_finite(), "{name} is not something to click on");
            self.click_at(at);
        }

        fn click_at(&mut self, at: Pos2) {
            self.pull(at, at);
        }

        /// Pressed here, let go of there.
        fn pull(&mut self, from: Pos2, to: Pos2) {
            let button = |pos, pressed| Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
            self.frame(vec![Event::PointerMoved(from)], 0.02);
            self.frame(vec![button(from, true)], 0.02);
            if from != to {
                for step in 1..=4 {
                    self.frame(vec![Event::PointerMoved(from + (to - from) * (step as f32 / 4.0))], 0.02);
                }
            }
            self.frame(vec![button(to, false)], 0.02);
            self.frame(vec![Event::PointerGone], 0.4);
            // it may be of another height now, and egui puts it back into the middle a frame later
            self.frame(vec![], 0.02);
        }

        fn press(&mut self, key: Key) {
            for pressed in [true, false] {
                self.frame(vec![Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: Modifiers::NONE }], 0.02);
            }
        }

        fn write(&mut self, text: &str) {
            self.frame(vec![Event::Text(text.into())], 0.02);
            self.frame(vec![], 0.02);
        }
    }

    /// None without ffmpeg: what needs it isn't tested then.
    fn tools() -> Option<Tools> {
        let tools = match std::env::var_os("RECODER_TEST_FFMPEG_DIR").map(PathBuf::from) {
            Some(dir) => Tools { ffmpeg: Some(dir.join("ffmpeg.exe")), ffprobe: Some(dir.join("ffprobe.exe")), source: recoder::ToolSource::System },
            None => recoder::find_tools(),
        };
        (tools.ffmpeg.is_some() && tools.ffprobe.is_some()).then_some(tools)
    }

    fn no_tools() -> Tools {
        Tools { ffmpeg: None, ffprobe: None, source: recoder::ToolSource::System }
    }

    /// Three seconds of a test picture with two tracks of sound.
    fn film(tools: &Tools, file: &Path) {
        let mut ffmpeg = Command::new(tools.ffmpeg.as_ref().unwrap());
        ffmpeg.args(["-v", "error", "-f", "lavfi", "-i", "testsrc2=size=320x180:rate=60:duration=3", "-f", "lavfi", "-i", "sine=duration=3"]);
        ffmpeg.args(["-map", "0:v", "-map", "1:a", "-map", "1:a", "-c:v", "libx264", "-preset", "ultrafast", "-pix_fmt", "yuv420p", "-g", "60"]);
        assert!(ffmpeg.args(["-c:a", "aac"]).arg(file).status().unwrap().success());
    }

    /// A folder of its own, gone again at the end.
    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Folder {
            let folder = std::env::temp_dir().join(format!("mvp-next-panels-{name}-{}", std::process::id()));
            std::fs::create_dir_all(&folder).unwrap();
            Folder(folder)
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A recording of 24 seconds in 1440p with two tracks of sound, or what `change` makes of it.
    fn recording(change: impl FnOnce(&mut MediaInfo)) -> Result<Facts, String> {
        let mut video = Video::default();
        (video.codec, video.pix_fmt) = ("h264".into(), "yuv420p".into());
        (video.width, video.height, video.fps) = (2560, 1440, 60.0);
        let mut audio = Audio::default();
        (audio.codec, audio.channels, audio.bitrate) = ("aac".into(), 2, Some(160_000.0));
        let mut info = MediaInfo::default();
        (info.path, info.format) = ("a.mp4".into(), "mov,mp4,m4a,3gp,3g2,mj2".into());
        (info.size, info.duration) = (148 * MB, 24.0);
        (info.video, info.audio) = (Some(video), vec![audio.clone(), audio]);
        change(&mut info);
        Ok(Facts { fit: FitSource::new(&info), info })
    }

    fn facts() -> Known<'static> {
        static FACTS: OnceLock<Result<Facts, String>> = OnceLock::new();
        Some(FACTS.get_or_init(|| recording(|_| {})))
    }

    fn all_encoders() -> EncoderInfo {
        let names: Vec<String> = ["libx264", "libx265", "libsvtav1", "libvpx-vp9", "h264_nvenc", "hevc_nvenc", "av1_nvenc"].map(String::from).into();
        EncoderInfo { usable: names, ..EncoderInfo::default() }
    }

    const NOW: u64 = 1_800_000_000;

    fn uploads() -> Vec<Shared> {
        let one = |host, ago, name: &str| {
            let url = format!("https://files.catbox.moe/{ago}.mp4");
            Shared { at: NOW - ago, host, url, name: name.into(), size: 5 << 20 }
        };
        let (hour, day) = (Host::Litterbox(Expiry::Hour), Host::Litterbox(Expiry::Day));
        let mut list = vec![one(Host::Catbox, 90_000, LONG), one(hour, 7200, "gone.mp4"), one(day, 7200, LONG)];
        list.extend((1..5).map(|n| one(Host::Catbox, 60 * n, "ace.mp4")));
        list
    }

    /// Each dialog in turn, as full as it gets.
    fn each(window: Vec2, known: Known, mut look: impl FnMut(&str, Room)) {
        let source = || PathBuf::from("C:\\Users\\someone\\Videos\\Radeon ReLive\\Counter-Strike 2").join(LONG);
        let export_folder = source().parent().map(Path::to_path_buf);
        let settings = || Settings { export_folder: export_folder.clone(), fit_height: Some(1000), fit_fps: Some(45), ..Settings::default() };
        let (encoders, tools) = (all_encoders(), no_tools());

        let (mut s, mut form) = (settings(), ExportForm::new(source(), 3601.18, 3617.18));
        look("Export", Room::new(window, Width::Usual, |ui| drop(export_options(ui, &mut form, known, &mut s))));
        let (mut s, mut form) = (settings(), AfterExport::new(source(), source(), "12.4 MB".into(), &settings()));
        (form.recycle, form.recode) = (true, true);
        look("Finish clip", Room::new(window, Width::Usual, |ui| drop(after_export(ui, &mut form, &mut s, Some(&encoders)))));
        let (mut s, mut form) = (settings(), RecodeForm::new(source()));
        look("Re-encode", Room::new(window, Width::Usual, |ui| drop(recode(ui, &mut form, known, &mut s, Some(&encoders), &tools))));
        let heard = "Game + Microphone + Voice chat + Soundboard and some more";
        let (mut s, mut form) = (settings(), FitForm::new(source(), Some(heard.into())).hearing(vec![0, 1]));
        look("Fit for Discord", Room::new(window, Width::Usual, |ui| drop(fit(ui, &mut form, known, &mut s, Some(&encoders)))));
        for host in [Host::Catbox, Host::Litterbox(Expiry::Day)] {
            let mut s = Settings { share_host: host, ..settings() };
            let mut form = ShareForm::new(source(), &s);
            look("Share", Room::new(window, Width::Usual, |ui| drop(share(ui, &mut form, known, &mut s))));
        }
        let part = || part(3601.18, 3617.18);
        for part in [None, part()] {
            let mut s = Settings { upscale_filter: recoder::Scaler::Fsrcnnx, ..settings() };
            let mut form = UpscaleForm::new(source()).of(part.clone());
            form.has_shader = false;
            look("CTT upscale", Room::new(window, Width::Usual, |ui| drop(upscale(ui, &mut form, known, &mut s, Some(&encoders)))));
            // everything on, and a name being typed in
            let mut s = Settings { blur_preset: LONG.into(), ..settings() };
            let mut form = BlurForm::new(source(), 1.0, None, Presets::default(), &mut s).of(part);
            let c = &mut form.config;
            (c.pre_interpolate, c.deduplicate, c.timescale, c.filters, c.advanced, c.manual_svp) = (true, true, true, true, true, true);
            c.weighting = "1, 2, 3, 2, 1".into();
            form.name(None, "Mine");
            let broad = Room::open(window, Width::Broad, |ui| drop(blur(ui, &mut form, known, &mut s, Some(&encoders), None)));
            look("Blur", broad.rested());
        }
        let mut s = settings();
        let mut form = VerticalForm::new(source(), 1.0).of(part());
        look("Vertical crop", Room::new(window, Width::Picture, |ui| drop(vertical(ui, &mut form, known, &mut s, Some(&encoders), None))));
        let (mut s, piece) = (settings(), |range| Piece { source: source(), range, heard: None });
        let mut form = MergeForm::new(vec![piece(None), piece(Some((2.0, 9.5))), piece(None)], true);
        look("Merge", Room::new(window, Width::Wide, |ui| drop(merge(ui, &mut form, |_| known, &mut s, Some(&encoders)))));
        let names = ["Game", LONG, "Voice chat"].map(String::from).to_vec();
        let mut form = VolumeForm::new(source(), names, &[1.0, 0.4], &[0, 1]);
        look("Track volume", Room::new(window, Width::Usual, |ui| drop(volume(ui, &mut form))));
        let list = uploads();
        look("Uploads", Room::new(window, Width::Wide, |ui| drop(shared(ui, &list, "abc", NOW))));
        let mut s = settings();
        look("Settings", Room::new(window, Width::Usual, |ui| drop(super::settings(ui, &mut s, true))));
        look("Shortcuts", Room::new(window, Width::Wide, |ui| {
            shortcuts(ui);
        }));
        let mut form = RenameForm::new(&source());
        look("Rename", Room::new(window, Width::Usual, |ui| drop(rename(ui, &mut form))));
        let mut form = RenameForm::new_folder(Path::new("C:\\Clips"));
        look("New folder", Room::new(window, Width::Usual, |ui| drop(rename(ui, &mut form))));
        look("Still working", Room::new(window, Width::Usual, |ui| {
            leaving(ui, "Uploading to Catbox");
        }));
    }

    #[test]
    fn every_control_says_its_name() {
        each(HIGH, facts(), |dialog, room| {
            assert!(room.controls().iter().all(|n| !n.name.is_empty()), "{dialog}: {:?}", room.controls());
            assert!(room.nodes.iter().any(|n| n.role == Role::Dialog && n.name == dialog), "{dialog}");
        });
    }

    #[test]
    fn nothing_sticks_out_of_any_window() {
        for window in SIZES {
            each(window, facts(), |dialog, room| {
                let whole = Rect::from_min_size(Pos2::ZERO, window);
                assert!(whole.contains_rect(room.sheet), "{dialog} at {window}: {:?}", room.sheet);
                // a field shows what fits of its text, and the scroll bar stands in the padding
                let others = [Role::TextRun, Role::ScrollBar, Role::GenericContainer, Role::Window];
                for n in room.nodes.iter().filter(|n| n.rect.is_positive() && !others.contains(&n.role)) {
                    let inside = n.rect.left() >= room.sheet.left() + 15.0 && n.rect.right() <= room.sheet.right() - 15.0;
                    assert!(inside, "{dialog} at {window}: {n:?} in {:?}", room.sheet);
                }
            });
        }
    }

    #[test]
    fn tab_goes_through_all_of_it_in_reading_order_and_brings_it_into_view() {
        // Blur has more than fits into any window: only in one like this, too narrow for a picture beside the rows, can
        // all of it be compared
        let tower = vec2(780.0, 3200.0);
        for window in [tower, HIGH, SMALL, LEAST] {
            each(window, facts(), |dialog, mut room| {
                let foot = ["Cancel", "Close", "Keep open"].into_iter().find(|name| room.has(name)).unwrap();
                let foot = room.find(foot).rect.top();
                let expected = room.controls().len();
                // Export starts out in its name field
                room.ctx.memory_mut(|m| m.focused().into_iter().for_each(|f| m.surrender_focus(f)));
                let mut seen: Vec<Node> = Vec::new();
                for _ in 0..expected {
                    room.press(Key::Tab);
                    let now = room.focused().unwrap_or_else(|| panic!("{dialog} at {window}: lost after {seen:?}"));
                    let in_foot = now.rect.top() == foot && now.rect.bottom() < room.sheet.bottom();
                    let in_view = now.rect.top() > room.sheet.top() + 40.0 && now.rect.bottom() < foot;
                    assert!(in_foot || in_view, "{dialog} at {window}: {now:?} above {foot} in {:?}", room.sheet);
                    seen.push(now);
                }
                if window == tower {
                    let places: Vec<_> = seen.iter().map(|n| (n.rect.center().y.round() as i32, n.rect.left().round() as i32)).collect();
                    assert!(places.is_sorted() && places.windows(2).all(|p| p[0] != p[1]), "{dialog}: {seen:?}");
                }
            });
        }
    }

    #[test]
    fn only_a_field_to_type_in_has_the_focus_at_first() {
        each(HIGH, None, |dialog, room| {
            let focused = room.focused().map(|n| n.name);
            let field = match dialog {
                "Export" | "Rename" => Some("File name"),
                "New folder" => Some("Name"),
                _ => None,
            };
            assert_eq!(focused.as_deref(), field, "{dialog}");
        });
    }

    #[test]
    fn keys_meant_for_what_was_there_before_do_nothing() {
        let (up, closed) = (Cell::new(false), Cell::new(false));
        let mut room = Room::new(HIGH, Width::Wide, |ui| {
            if up.get() {
                closed.set(shortcuts(ui) || closed.get());
            } else {
                theme::secondary(ui, "Behind it");
            }
        });
        room.press(Key::Tab);
        assert_eq!(room.focused().unwrap().name, "Behind it");
        up.set(true);
        room.press(Key::Enter);
        room.press(Key::Enter);
        assert!(!closed.get() && room.focused().is_none());
        room.wait(0.3);
        room.press(Key::Enter);
        assert!(closed.get());
    }

    #[test]
    fn enter_exports_from_the_name_field_and_replacing_takes_a_click() {
        let (mut s, mut form, asked) = (Settings::default(), ExportForm::new("C:\\v\\a.mp4".into(), 1.0, 3.0), RefCell::new(None));
        let mut room = Room::new(HIGH, Width::Usual, |ui| {
            if let Some(action) = export_options(ui, &mut form, None, &mut s) {
                *asked.borrow_mut() = Some(action);
            }
        });
        let answer = || asked.borrow_mut().take();
        assert!(!room.find("Replace original").on, "never remembered");
        room.write("ace");
        room.press(Key::Enter);
        let Some(ExportAction::Export { cut, replace: false }) = answer() else { panic!("no export") };
        assert_eq!(cut.target, Path::new("C:\\v\\ace.mp4"));

        room.click("Replace original");
        assert!(room.has(RECYCLES));
        room.press(Key::Enter);
        assert!(answer().is_none(), "Enter alone must not cost anyone the original");
        room.click("Export");
        assert!(matches!(answer(), Some(ExportAction::Export { replace: true, .. })));
    }

    #[test]
    fn a_refused_enter_leaves_the_cursor_in_the_field() {
        let (mut s, mut form, asked) = (Settings::default(), ExportForm::new("C:\\v\\a.mp4".into(), 1.0, 3.0), Cell::new(false));
        let mut room = Room::new(HIGH, Width::Usual, |ui| {
            asked.set(export_options(ui, &mut form, None, &mut s).is_some() || asked.get());
        });
        room.write("what?");
        assert!(room.nodes.iter().any(|n| n.name.starts_with("Invalid name")));
        room.press(Key::Enter);
        assert!(!asked.get());
        assert_eq!(room.focused().unwrap().name, "File name");
        room.press(Key::Backspace);
        room.press(Key::Enter);
        assert!(asked.get());
    }

    #[test]
    fn a_list_is_worked_by_the_keys_alone() {
        let (mut s, mut form, asked) = (Settings::default(), ExportForm::new("C:\\v\\a.mp4".into(), 1.0, 3.0), Cell::new(false));
        let mut room = Room::new(HIGH, Width::Usual, |ui| {
            asked.set(export_options(ui, &mut form, None, &mut s).is_some() || asked.get());
        });
        while !room.focused().is_some_and(|n| n.role == Role::ComboBox) {
            room.press(Key::Tab);
        }
        room.press(Key::Enter);
        room.wait(0.1);
        assert!(room.has("MKV"), "it is open");
        while !room.focused().is_some_and(|n| n.name == "MKV") {
            room.press(Key::ArrowDown);
        }
        room.press(Key::Enter);
        room.wait(0.1);
        assert!(!room.has("MKV") && !asked.get() && !room.closed, "only the list closes");
        assert_eq!(room.focused().unwrap().name, "Format: MKV");

        room.press(Key::Enter);
        room.wait(0.1);
        room.press(Key::Escape);
        room.wait(0.1);
        assert!(!room.has("MOV") && !room.closed, "Esc closes one thing at a time");
        room.press(Key::Escape);
        assert!(room.closed);
    }

    #[test]
    fn nothing_moves_when_the_facts_arrive() {
        let folder = Folder::new("facts");
        let source = folder.0.join(LONG);
        let film = std::fs::File::create(&source).unwrap();
        let answers = [recording(|_| {}), recording(|i| i.size = 9 * MB), recording(|i| i.duration = 5400.0), Err("ffmpeg not found".into())];
        for (window, answer) in SIZES.into_iter().flat_map(|w| answers.iter().map(move |a| (w, a))) {
            film.set_len(answer.as_ref().map_or(1, |f| f.info.size)).unwrap();
            let known = Cell::new(None);
            let places = |room: &Room| {
                let controls = room.nodes.iter().filter(|n| n.is_control()).map(|n| (n.role, n.rect));
                let mut all: Vec<_> = controls.chain([(Role::Dialog, room.sheet)]).collect();
                all.sort_by(|a, b| (a.1.top(), a.1.left()).partial_cmp(&(b.1.top(), b.1.left())).unwrap());
                all
            };
            let compare = |mut room: Room| {
                let before = places(&room);
                known.set(Some(answer));
                room.wait(0.2);
                assert_eq!(places(&room), before, "at {window}");
                known.set(None);
            };
            let settings = || Settings { fit_height: Some(1000), ..Settings::default() };
            let (encoders, tools) = (all_encoders(), no_tools());
            let (mut s, mut form) = (settings(), ExportForm::new(source.clone(), 1.0, 3.0));
            compare(Room::new(window, Width::Usual, |ui| drop(export_options(ui, &mut form, known.get(), &mut s))));
            let (mut s, mut form) = (settings(), RecodeForm::new(source.clone()));
            compare(Room::new(window, Width::Usual, |ui| drop(recode(ui, &mut form, known.get(), &mut s, Some(&encoders), &tools))));
            let (mut s, mut form) = (settings(), FitForm::new(source.clone(), None));
            compare(Room::new(window, Width::Usual, |ui| drop(fit(ui, &mut form, known.get(), &mut s, Some(&encoders)))));
            let mut s = settings();
            let mut form = ShareForm::new(source.clone(), &s);
            compare(Room::new(window, Width::Usual, |ui| drop(share(ui, &mut form, known.get(), &mut s))));
            let (mut s, mut form) = (settings(), UpscaleForm::new(source.clone()));
            compare(Room::new(window, Width::Usual, |ui| drop(upscale(ui, &mut form, known.get(), &mut s, Some(&encoders)))));
            let mut s = settings();
            let mut form = BlurForm::new(source.clone(), 1.0, None, Presets::default(), &mut s);
            compare(Room::new(window, Width::Broad, |ui| drop(blur(ui, &mut form, known.get(), &mut s, Some(&encoders), None))));
        }
    }

    /// What a dialog promises, and whether its bright button can be pressed.
    fn promise(room: &Room, buttons: &[&str]) -> (String, &'static str) {
        let foot = room.find("Cancel").rect;
        let outcome = room.nodes.iter().find(|n| n.role == Role::Label && (n.rect.top() - foot.top()).abs() < 1.0).unwrap();
        let bright = room.nodes.iter().find(|n| n.is_control() && n.rect.top() == foot.top() && n.rect.left() > foot.right()).unwrap();
        assert!(buttons.contains(&bright.name.as_str()), "{bright:?}");
        (outcome.name.clone(), if bright.usable { "go" } else { "no" })
    }

    #[test]
    fn fitting_promises_what_the_recoder_will_do() {
        let small = |i: &mut MediaInfo| i.size = 9 * MB;
        let long = |minutes: f64| move |i: &mut MediaInfo| (i.size, i.duration) = (900 * MB, minutes * 60.0);
        for (facts, mb, says, can) in [
            (recording(|i| (small(i), i.audio.truncate(1)).1), 20, "Already fits", "go"),
            (recording(small), 20, "1440p · 60 fps, Original quality", "go"),
            (recording(|i| (small(i), i.duration = 0.0).1), 20, "1440p · 60 fps, Original quality", "go"),
            (recording(|i| i.duration = 0.0), 20, "Length unknown", "no"),
            (recording(long(40.0)), 20, "Too long, Trim to 9 min or choose 100 MB", "no"),
            (recording(long(120.0)), 100, "Too long, Trim to 48 min", "no"),
            (recording(|i| i.video = None), 20, "No picture", "no"),
        ] {
            let mut s = Settings { fit_mb: mb, ..Settings::default() };
            let mut form = FitForm::new("C:\\v\\a.mp4".into(), None);
            let room = Room::new(HIGH, Width::Usual, |ui| drop(fit(ui, &mut form, Some(&facts), &mut s, None)));
            assert_eq!(promise(&room, &["Fit", "Copy file"]), (says.into(), can));
        }
    }

    #[test]
    fn a_clip_too_long_for_1080p_says_how_long_it_may_be() {
        for (mb, fps, fast) in [(20, None, false), (20, Some(60), false), (50, None, true), (100, Some(30), false)] {
            let prefs = FitPrefs { fps, fast, ..FitPrefs::default() };
            let clip = recording(|i| (i.size, i.duration) = (2000 * MB, 400.0)).unwrap().fit;
            let said = up_to(&clip, mb * MB, prefs).unwrap();
            let words: Vec<&str> = said.strip_prefix(" · 1080p up to ").unwrap().split(' ').collect();
            let seconds: f64 = match words[..] {
                [s, "s"] => s.parse().unwrap(),
                [min, "min", s, "s"] => min.parse::<f64>().unwrap() * 60.0 + s.parse::<f64>().unwrap(),
                _ => panic!("{said}"),
            };
            let tall = |seconds: f64| match clip.clone().stretch(seconds).plan(mb * MB, prefs).action {
                FitAction::Encode(e) => lines(&e) >= 1080,
                other => panic!("{other:?}"),
            };
            assert!(tall(seconds) && !tall(seconds * 1.04 + 1.0), "{mb} MB, {fps:?}, {fast}: {said}");
            // and nothing where it gets that anyway
            assert_eq!(up_to(&clip.clone().stretch(seconds), mb * MB, prefs), None);
        }
    }

    #[test]
    fn what_was_ticked_after_a_cut_is_ticked_the_next_time() {
        let mut s = Settings::default();
        let finish = |s: &mut Settings, clicks: &[&str], file: &str| {
            let mut form = AfterExport::new("C:\\v\\a.mp4".into(), file.into(), "1 MB".into(), s);
            let ticked = (form.recycle, form.recode);
            let mut room = Room::new(HIGH, Width::Usual, |ui| drop(after_export(ui, &mut form, s, None)));
            clicks.iter().for_each(|name| room.click(name));
            ticked
        };
        assert_eq!(finish(&mut s, &["Move to Recycle Bin", "Cancel"], "C:\\v\\b.mp4"), (false, false));
        assert_eq!(finish(&mut s, &["Move to Recycle Bin", "Re-encode", "Finish"], "C:\\v\\b.mp4"), (false, false));
        // just the sound can't be re-encoded, which says nothing about the next clip
        assert_eq!(finish(&mut s, &["Move to Recycle Bin", "Move to Recycle Bin", "Finish"], "C:\\v\\b.m4a"), (true, false));
        assert_eq!(finish(&mut s, &["Move to Recycle Bin", "Finish"], "C:\\v\\b.mp4"), (true, true));
        assert_eq!(finish(&mut s, &[], "C:\\v\\b.mp4"), (false, true));
    }

    #[test]
    fn sharing_says_how_it_will_look_in_discord() {
        let of_size = |mb: u64| move |i: &mut MediaInfo| i.size = mb * MB;
        let one_track = |i: &mut MediaInfo| (i.size, i.audio) = (9 * MB, i.audio[..1].to_vec());
        let film = |i: &mut MediaInfo| (i.size, i.duration) = (1500 * MB, 10_000.0);
        for (facts, shrink, says, can) in [
            (recording(one_track), true, "Public link, Plays in Discord", "go"),
            (recording(of_size(9)), true, "Public link, Original quality", "go"),
            (recording(of_size(9)), false, "Public link, Plays only the first audio track", "go"),
            (recording(of_size(148)), true, "Public link, 1440p · sharp", "go"),
            (recording(of_size(148)), false, "Public link, Over 100 MB: no player in Discord", "go"),
            (recording(of_size(300)), false, "Too big for Catbox, Shrink it or use Litterbox", "no"),
            (recording(film), true, "Too long to shrink, Trim to 48 min", "no"),
            (recording(film), false, "Too big for Catbox, Trim it first", "no"),
            (recording(|i| i.duration = 0.0), true, "Can't shrink, Length unknown", "no"),
            (recording(|i| (i.size, i.video) = (9 * MB, None)), true, "Public link", "go"),
        ] {
            let mut s = Settings { share_fit_first: shrink, ..Settings::default() };
            let mut form = ShareForm::new("C:\\v\\a.mp4".into(), &s);
            let room = Room::new(HIGH, Width::Usual, |ui| drop(share(ui, &mut form, Some(&facts), &mut s)));
            assert_eq!(promise(&room, &["Upload"]), (says.into(), can));
        }
    }

    #[test]
    fn a_number_of_ones_own_is_typed_right_away() {
        let (mut s, mut form) = (Settings::default(), FitForm::new("C:\\v\\a.mp4".into(), None));
        let (saved, last) = (Cell::new(None), RefCell::new(None));
        let mut room = Room::new(HIGH, Width::Usual, |ui| {
            if let Some(choice) = fit(ui, &mut form, facts(), &mut s, None) {
                *last.borrow_mut() = Some(choice);
            }
            saved.set(s.fit_height);
        });
        room.click("Resolution: Auto, 1080p");
        room.click("Custom");
        assert_eq!(room.focused().unwrap().name, "Custom resolution");
        room.write("999");
        assert_eq!(saved.get(), Some(998), "encoders want an even height");
        room.press(Key::Enter);
        assert!(matches!(last.take(), Some(FitChoice::Fit { target_bytes: 20_000_000, prefs: FitPrefs { height: Some(998), .. } })));

        room.click("Custom resolution");
        (0..4).for_each(|_| room.press(Key::Backspace));
        room.write("99");
        assert!(room.nodes.iter().any(|n| n.name.starts_with("Out of range")));
        room.press(Key::Enter);
        assert!(last.take().is_none());
        assert_eq!(saved.get(), Some(998), "what made sense last is kept");
    }

    #[test]
    fn links_can_be_copied_and_taken_down_and_expired_ones_only_forgotten() {
        let one = |ago, host, name: &str| Shared { at: NOW - ago, host, url: format!("https://host/{name}"), name: name.into(), size: 5 << 20 };
        let list = [one(90_000, Host::Catbox, "a.mp4"), one(7200, Host::Litterbox(Expiry::Hour), "b.mp4")];
        let last = RefCell::new(None);
        let mut room = Room::new(HIGH, Width::Wide, |ui| {
            if let Some(choice) = shared(ui, &list, "abc", NOW) {
                *last.borrow_mut() = Some(choice);
            }
        });
        assert!(room.has("Catbox · 5.0 MB · yesterday") && room.has("Litterbox · 5.0 MB · expired"));
        room.click("Copy link");
        assert!(matches!(last.take(), Some(SharedChoice::Copy(url)) if url.ends_with("a.mp4")));
        assert!(room.has("Copied") && !room.has("Copy link"));
        room.wait(2.0);
        assert!(room.has("Copy link"));

        let place = room.find("Delete").rect;
        room.click("Delete");
        assert!(last.take().is_none(), "it couldn't be taken back");
        assert_eq!(room.find("Confirm").rect, place);
        room.wait(3.0);
        assert!(!room.has("Confirm"));
        room.click("Delete");
        room.click("Confirm");
        assert!(matches!(last.take(), Some(SharedChoice::Delete(url)) if url.ends_with("a.mp4")));
        assert!(!room.has("Confirm"));
        room.click("Forget");
        assert!(matches!(last.take(), Some(SharedChoice::Forget(url)) if url.ends_with("b.mp4")));
        room.click("Close");
        assert!(matches!(last.take(), Some(SharedChoice::Close)));
    }

    #[test]
    fn a_clip_is_renamed_to_what_is_free() {
        let dir = std::env::temp_dir().join(format!("mvp-next-rename-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for name in ["Ace.MP4", "Taken.MP4"] {
            std::fs::write(dir.join(name), "x").unwrap();
        }
        let mut form = RenameForm::new(&dir.join("Ace.MP4"));
        for (name, file) in [("Clutch 1.5k", "Clutch 1.5k.MP4"), ("Clutch.mp4", "Clutch.MP4")] {
            form.name = name.into();
            assert_eq!(form.target(), dir.join(file));
        }
        for (name, taken) in [("Ace", false), ("ace", false), ("taken", true), ("Free", false)] {
            form.name = name.into();
            assert_eq!(form.is_taken(), taken, "{name}");
        }
        let last = Cell::new(None);
        let mut room = Room::new(vec2(960.0, 540.0), Width::Usual, |ui| {
            if let Some(done) = rename(ui, &mut form) {
                last.set(Some(done));
            }
        });
        room.click("Rename");
        assert_eq!(last.take(), Some(Some(dir.join("Free.MP4"))));
        room.click("Cancel");
        assert_eq!(last.take(), Some(None));
        drop(room);
        // a folder's name has no extension, whatever it looks like
        std::fs::create_dir_all(dir.join("New folder")).unwrap();
        let mut form = RenameForm::folder(&dir.join("Season 1.5"));
        assert_eq!((form.name.as_str(), form.target()), ("Season 1.5", dir.join("Season 1.5")));
        form.name = "new folder".into();
        assert_eq!(form.problem(), Some(("Name taken", "")));
        assert_eq!(RenameForm::new_folder(&dir).target(), dir.join("New folder (2)"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_clip_always_gets_an_extension_and_never_two() {
        let (mut form, settings) = (ExportForm::new("C:\\v\\a.mp4".into(), 1.0, 3.0), Settings::default());
        for (typed, name) in [("ace", "ace.mkv"), ("clutch 1.5k", "clutch 1.5k.mkv"), ("clip.", "clip.mkv"), (" clip.MP4 ", "clip.mkv"), ("ü", "ü.mkv")] {
            form.name = typed.into();
            assert_eq!(name_problem(&form.name), None, "{typed}");
            assert_eq!(form.target(".mkv", &settings), Path::new("C:\\v").join(name));
        }
        for typed in ["", "  ", "...", "a/b", "a:b", "what?", "a\tb"] {
            form.name = typed.into();
            assert!(name_problem(&form.name).is_some(), "{typed}");
        }
        form.name = "ü".repeat(300);
        assert_eq!(form.target(".mkv", &settings).file_stem().unwrap().to_string_lossy().chars().count(), LONGEST);
    }

    #[test]
    fn a_long_name_leaves_room_for_the_times() {
        let form = ExportForm::new(PathBuf::from("😀".repeat(120) + ".mp4"), 1.0, 3.0);
        assert!(form.name.encode_utf16().count() <= LONGEST && form.name.ends_with("00.00.01.000-00.00.03.000"), "{}", form.name);
        assert_eq!(ExportForm::new("C:\\v\\a.b.mp4".into(), 1.0, 3.0).name, "a.b-00.00.01.000-00.00.03.000");
    }

    #[test]
    fn whatever_is_typed_is_cut_and_stays_in_the_chosen_format() {
        let Some(tools) = tools() else { return };
        let folder = Folder::new("cuts");
        let film_ = folder.0.join("film.mp4");
        film(&tools, &film_);
        let known = Some(Facts::read(&tools, &film_, &Canceller::default()));
        for (typed, container, made) in [
            ("ace", Container::Same, "ace.mp4"),
            ("clutch 1.5k", Container::Mkv, "clutch 1.5k.mkv"),
            ("clip.", Container::Same, "clip.mp4"),
            ("Film", Container::Same, "Film (2).mp4"),
        ] {
            let mut s = Settings { container, ..Settings::default() };
            let (mut form, asked) = (ExportForm::new(film_.clone(), 1.0, 2.0), RefCell::new(None));
            let mut room = Room::new(HIGH, Width::Usual, |ui| {
                if let Some(ExportAction::Export { cut, .. }) = export_options(ui, &mut form, known.as_ref(), &mut s) {
                    *asked.borrow_mut() = Some(cut);
                }
            });
            room.write(typed);
            room.click("Export");
            let cut = recoder::cut(&tools, &asked.take().unwrap(), &Canceller::default(), |_| {}).unwrap();
            assert_eq!(cut.file_name().unwrap(), made);
        }
    }

    #[test]
    fn a_size_is_worked_out_once_the_slider_rests_and_not_again() {
        let Some(tools) = tools() else { return };
        let folder = Folder::new("size");
        let file = folder.0.join("film.mp4");
        film(&tools, &file);
        let known = Some(Facts::read(&tools, &file, &Canceller::default()));
        let encoders = EncoderInfo::default();
        let (mut s, mut form) = (Settings { codec: CodecKey::H264, quality: 50, ..Settings::default() }, RecodeForm::new(file));
        let mut room = Room::open(HIGH, Width::Usual, |ui| drop(recode(ui, &mut form, known.as_ref(), &mut s, Some(&encoders), &tools)));
        let size = |room: &Room| room.nodes.iter().find(|n| n.name.starts_with('~')).map(|n| n.name.clone());
        let wait = |room: &mut Room| {
            let since = std::time::Instant::now();
            while size(room).is_none() {
                assert!(since.elapsed() < Duration::from_secs(60), "{:?}", room.nodes);
                std::thread::sleep(Duration::from_millis(20));
                room.frame(vec![], 0.02);
            }
        };
        wait(&mut room);
        let first = size(&room);
        assert!(first.as_ref().unwrap().contains("% "), "{first:?}");
        while !room.focused().is_some_and(|n| n.role == Role::Slider) {
            room.press(Key::Tab);
        }
        room.press(Key::ArrowLeft);
        assert_eq!(size(&room), None, "nothing is said about settings not tried yet");
        room.press(Key::ArrowRight);
        assert_eq!(size(&room), first, "and what was found out is remembered");
    }

    #[test]
    fn clips_are_put_in_order_before_they_are_merged() {
        let settings = RefCell::new(Settings::default());
        let form = RefCell::new(MergeForm::new(["a", "b", "c"].map(|name| PathBuf::from(format!("C:\\v\\{name}.mp4")).into()).to_vec(), true));
        assert_eq!(form.borrow().target(), Path::new("C:\\v\\a - Merged.mp4"));
        let order = || form.borrow().pieces().iter().map(|p| p.source.file_stem().unwrap().to_string_lossy().into_owned()).collect::<String>();
        let asked = RefCell::new(None);
        let mut room = Room::new(HIGH, Width::Wide, |ui| {
            let answer = merge(ui, &mut form.borrow_mut(), |_| facts(), &mut settings.borrow_mut(), None);
            *asked.borrow_mut() = answer.or(asked.take());
        });
        assert!(room.has("3 clips") && room.has("1 min 12 s · 2560 × 1440, 60 fps"), "{:?}", room.nodes);
        let button = |room: &Room, name: &str, n: usize| room.controls().iter().filter(|c| c.name == name).nth(n).unwrap().rect.center();
        // the first can't go up, so the first of these is the one of the second clip
        let at = button(&room, "Move up", 0);
        room.click_at(at);
        assert_eq!(order(), "bac");
        // pulled past the last one
        let rows: Vec<Pos2> = room.nodes.iter().filter(|n| n.role == Role::ListItem).map(|n| n.rect.left_center() + vec2(60.0, 0.0)).collect();
        room.pull(rows[0], rows[2]);
        assert_eq!(order(), "acb");
        let at = button(&room, "Remove", 0);
        room.click_at(at);
        assert_eq!(order(), "cb");
        room.click("Merge");
        assert!(matches!(asked.take(), Some(MergeAction::Merge)));
        let at = button(&room, "Remove", 1);
        room.click_at(at);
        assert!(room.has("Add another clip") && !room.find("Merge").usable, "{:?}", room.nodes);
    }

    #[test]
    fn a_clip_that_cannot_be_read_is_named() {
        let (mut settings, mut form) = (Settings::default(), MergeForm::new(["a", "gone"].map(|name| PathBuf::from(format!("{name}.mp4")).into()).to_vec(), false));
        let gone = Err("File not found".to_string());
        let known = |file: &Path| if file == Path::new("gone.mp4") { Some(&gone) } else { facts() };
        let room = Room::new(HIGH, Width::Wide, |ui| drop(merge(ui, &mut form, known, &mut settings, None)));
        assert!(room.has("Can't read file, gone.mp4") && !room.find("Merge").usable, "{:?}", room.nodes);
    }

    #[test]
    fn the_frame_goes_where_it_is_pulled() {
        let (settings, form) = (RefCell::new(Settings::default()), RefCell::new(VerticalForm::new("C:\\v\\a.mp4".into(), 1.0)));
        let mut room = Room::new(HIGH, Width::Picture, |ui| drop(vertical(ui, &mut form.borrow_mut(), facts(), &mut settings.borrow_mut(), None, None)));
        assert!(room.has("1080 × 1920 · 60 fps, From 810 × 1440"), "{:?}", room.nodes);
        let place = room.nodes.iter().find(|n| n.name == "Frame" || n.role == Role::Slider).unwrap().rect;
        assert!((place.width() / place.height() - 16.0 / 9.0).abs() < 0.02 && place.width() > 400.0, "{place:?}");
        assert_eq!(form.borrow().at, 0.5);
        room.pull(place.center(), place.center() + vec2(place.width() / 8.0, 0.0));
        let at = form.borrow().at;
        // an eighth of the picture, of a way that is as long as the picture less the frame
        assert!((at - (0.5 + 0.125 / (1.0 - 810.0 / 2560.0))).abs() < 0.01, "{at}");
        room.pull(place.center() + vec2(20.0, 0.0), place.right_center() + vec2(300.0, 0.0));
        assert_eq!(form.borrow().at, 1.0);
        // nearly the middle is the middle
        room.click_at(place.center() + vec2(3.0, 0.0));
        assert_eq!(form.borrow().at, 0.5);
        room.press(Key::Tab);
        room.press(Key::ArrowLeft);
        assert!((form.borrow().at - 0.48).abs() < 1e-9, "{:?} {}", room.focused(), form.borrow().at);
        assert_eq!(form.borrow().target(), Path::new("C:\\v\\a - Vertical.mp4"));
    }

    #[test]
    fn the_picture_is_as_large_as_the_window_allows() {
        for window in [vec2(960.0, 540.0), vec2(1280.0, 720.0), vec2(1600.0, 900.0), vec2(2560.0, 1440.0)] {
            let (mut settings, mut form) = (Settings::default(), VerticalForm::new("a.mp4".into(), 1.0));
            let room = Room::new(window, Width::Picture, |ui| drop(vertical(ui, &mut form, facts(), &mut settings, None, None)));
            let (place, sheet) = (room.find("Frame").rect, room.sheet);
            assert!(place.width() > sheet.width() - 60.0 && sheet.height() - place.height() < 240.0, "{window}: {place:?} in {sheet:?}");
        }
    }

    #[test]
    fn what_is_upright_already_stays() {
        let tall = recording(|info| info.video.iter_mut().for_each(|v| (v.width, v.height) = (1080, 1920)));
        let (mut settings, mut form) = (Settings::default(), VerticalForm::new("a.mp4".into(), 1.0));
        let room = Room::new(HIGH, Width::Picture, |ui| drop(vertical(ui, &mut form, Some(&tall), &mut settings, None, None)));
        assert!(room.has("Already vertical") && !room.find("Crop").usable, "{:?}", room.nodes);
    }

    #[test]
    fn a_track_is_heard_as_it_is_set_once_the_slider_rests() {
        let form = RefCell::new(VolumeForm::new("a.mp4".into(), vec!["Game".into(), "Mic".into()], &[], &[0, 1]));
        let said = RefCell::new(Vec::new());
        let mut room = Room::new(HIGH, Width::Usual, |ui| said.borrow_mut().extend(volume(ui, &mut form.borrow_mut())));
        assert!(!room.has("Reset"));
        room.press(Key::Tab);
        room.press(Key::Tab);
        for _ in 0..4 {
            room.press(Key::ArrowLeft);
        }
        assert_eq!((form.borrow().levels(), said.borrow().len()), (vec![1.0, 0.8], 0), "not yet");
        room.wait(0.4);
        assert_eq!(said.take(), [VolumeAction::Hear], "once");
        room.press(Key::Space);
        assert_eq!(said.take(), [VolumeAction::Play]);
        room.click("Reset");
        assert_eq!((form.borrow().levels(), said.take()), (vec![1.0, 1.0], vec![VolumeAction::Hear]));
        room.click("Close");
        assert_eq!(said.take(), [VolumeAction::Close]);
    }

    #[test]
    fn times_are_said_the_way_people_do() {
        let said: Vec<String> = [5, 59, 61, 3599, 7200, 86_399, 90_000, 172_799, 172_800, 900_000].map(ago).into();
        assert_eq!(said[..5], ["just now", "just now", "1 min ago", "59 min ago", "2 h ago"]);
        assert_eq!(said[5..], ["23 h ago", "yesterday", "yesterday", "2 days ago", "10 days ago"]);
        let said = [0, 30, 61, 3600, 7100].map(left);
        assert_eq!(said, ["expired", "expires in 1 min", "expires in 2 min", "expires in 1 h", "expires in 2 h"]);
        let said = [0.0, 6.04, 59.94, 59.97, 65.2, 3599.7, 3725.0].map(length_text);
        assert_eq!(said, ["0.0 s", "6.0 s", "59.9 s", "1 min 00 s", "1 min 05 s", "1 h 00 min", "1 h 02 min"]);
        assert_eq!([9.8534, 3723.5].map(precise_time), ["0:09.853", "1:02:03.500"]);
    }

    #[test]
    fn a_path_loses_whole_folders_from_its_front() {
        let path = "C:\\Users\\someone\\Videos\\Radeon ReLive\\Apex Legends\\Clips";
        let to = |path, most| shorten(path, |s| s.chars().count() <= most);
        assert_eq!(to(path, 100), path);
        assert_eq!(to(path, 35), "Radeon ReLive\\Apex Legends\\Clips");
        assert_eq!(to(path, 3), "Clips");
        assert_eq!(to("D:\\", 1), "D:\\");
    }

    #[test]
    fn a_problem_the_rows_hide_is_said_under_the_title() {
        for (window, hides) in [(LEAST, true), (HIGH, false)] {
            let (mut s, mut form) = (Settings::default(), ExportForm::new("C:\\v\\a.mp4".into(), 1.0, 3.0));
            let mut room = Room::new(window, Width::Usual, |ui| drop(export_options(ui, &mut form, None, &mut s)));
            let (times, problem) = ("0:01.000 – 0:03.000 · 2.0 s", "Invalid name · Not allowed: \\ / : * ? \" < > |");
            assert!(room.has(times));
            room.write("what?");
            assert_eq!((room.has(problem), room.has(times)), (hides, !hides), "at {window}");
            room.press(Key::Backspace);
            assert!(room.has(times) && !room.has(problem));
        }
    }

    #[test]
    fn all_settings_are_in_sight_in_the_usual_window() {
        for ffmpeg_missing in [false, true] {
            let mut s = Settings::default();
            let room = Room::new(vec2(960.0, 540.0), Width::Usual, |ui| drop(settings(ui, &mut s, ffmpeg_missing)));
            let below_the_rows = room.find("Close").rect.top() - room.find("Windows settings").rect.bottom();
            assert_eq!(below_the_rows, 24.0, "with rows out of sight it would be less");
        }
    }

    #[test]
    fn a_long_list_can_be_read_to_its_end_in_a_low_window() {
        let (mut s, mut form) = (Settings::default(), FitForm::new("C:\\v\\a.mp4".into(), None));
        let mut room = Room::new(LEAST, Width::Usual, |ui| drop(fit(ui, &mut form, None, &mut s, None)));
        while !room.focused().is_some_and(|n| n.name == "Resolution: Auto") {
            room.press(Key::Tab);
        }
        room.press(Key::Enter);
        room.wait(0.1);
        for name in ["Auto", "1440p", "1080p", "900p", "720p", "540p", "480p", "360p", "Custom"] {
            while !room.focused().is_some_and(|n| n.name == name) {
                room.press(Key::ArrowDown);
            }
            room.wait(0.1);
            let row = room.focused().unwrap().rect;
            assert!(row.top() >= 0.0 && row.bottom() <= LEAST.y, "{name} at {row:?}");
        }
    }

    #[test]
    fn buttons_of_the_same_name_are_told_apart_by_their_file() {
        let list = uploads();
        let room = Room::new(HIGH, Width::Wide, |ui| drop(shared(ui, &list, "abc", NOW)));
        let groups = room.nodes.iter().filter(|n| n.role == Role::Group).map(|n| n.name.as_str()).collect::<Vec<_>>();
        assert_eq!(groups.len(), list.len());
        assert!(groups.contains(&LONG) && groups.contains(&"gone.mp4"));
    }

    #[test]
    fn a_file_nothing_is_known_about_can_be_shared_but_not_worked_on() {
        let failed = Some(Err("File is damaged or incomplete".to_owned()));
        let source = || PathBuf::from("C:\\v\\a.mp4");
        let (tools, choice) = (no_tools(), RefCell::new(None));
        let (mut s, mut form) = (Settings::default(), ShareForm::new(source(), &Settings::default()));
        let mut room = Room::new(HIGH, Width::Usual, |ui| {
            if let Some(chosen) = share(ui, &mut form, failed.as_ref(), &mut s) {
                *choice.borrow_mut() = Some(chosen);
            }
        });
        assert!(room.has("Public link, File is damaged or incomplete") && !room.find("Convert for Discord").usable);
        room.click("Upload");
        assert!(matches!(choice.take(), Some(ShareChoice::Upload { shrink: false })));
        drop(room);
        assert!(s.share_fit_first, "the wish to shrink is kept for the next one");

        let (mut s, mut form) = (Settings::default(), ExportForm::new(source(), 1.0, 3.0));
        let room = Room::new(HIGH, Width::Usual, |ui| drop(export_options(ui, &mut form, failed.as_ref(), &mut s)));
        let says = "Can't read file, File is damaged or incomplete";
        assert!(room.has("Unknown") && room.has(says) && !room.find("Export").usable);
        let (mut s, mut form) = (Settings::default(), RecodeForm::new(source()));
        let room = Room::new(HIGH, Width::Usual, |ui| drop(recode(ui, &mut form, failed.as_ref(), &mut s, None, &tools)));
        assert!(room.has(says) && !room.find("Re-encode").usable);
        let (mut s, mut form) = (Settings::default(), FitForm::new(source(), None));
        let room = Room::new(HIGH, Width::Usual, |ui| drop(fit(ui, &mut form, failed.as_ref(), &mut s, None)));
        assert!(room.has(says) && !room.find("Fit").usable);

        let failed = Some(Err("Can't read file".to_owned()));
        let (mut s, mut form) = (Settings::default(), FitForm::new(source(), None));
        let room = Room::new(HIGH, Width::Usual, |ui| drop(fit(ui, &mut form, failed.as_ref(), &mut s, None)));
        assert!(room.has("Can't read file"), "once is enough");
    }
    fn part(start: f64, end: f64) -> Option<CutOptions> {
        Some(quick_cut(Path::new("C:\\v\\a.mp4"), start, end, &Settings::default()))
    }

    #[test]
    fn a_dialog_about_a_part_counts_with_that_part_alone() {
        let source = || PathBuf::from("C:\\v\\a.mp4");
        let marks = "Selection 0:03.000 – 0:09.000 · 6.0 s";
        // 40 minutes don't fit into 20 MB, six seconds of them do
        let long = recording(|i| (i.size, i.duration) = (900 * MB, 2400.0));
        for (part, can) in [(None, "no"), (part(3.0, 9.0), "go")] {
            let (mut s, mut form) = (Settings { fit_mb: 20, ..Settings::default() }, FitForm::new(source(), None).of(part.clone()));
            let room = Room::new(HIGH, Width::Usual, |ui| drop(fit(ui, &mut form, Some(&long), &mut s, None)));
            assert_eq!((promise(&room, &["Fit", "Copy file"]).1, room.has(marks)), (can, part.is_some()));
        }
        // of 148 MB in 24 seconds a quarter
        let (mut s, mut form) = (Settings::default(), ShareForm::new(source(), &Settings::default()).of(part(3.0, 9.0)));
        let room = Room::new(HIGH, Width::Usual, |ui| drop(share(ui, &mut form, facts(), &mut s)));
        assert!(room.has(marks) && !room.nodes.iter().any(|n| n.name.contains("148")), "{:?}", room.nodes);
        // a part of a clip can't take the place of all of it
        let tools = no_tools();
        for part in [None, part(3.0, 9.0)] {
            let whole = part.is_none();
            let (mut s, mut form) = (Settings::default(), RecodeForm::new(source()).of(part));
            let room = Room::new(HIGH, Width::Usual, |ui| drop(recode(ui, &mut form, facts(), &mut s, None, &tools)));
            assert_eq!((room.has("Replace original"), room.has(marks)), (whole, !whole));
        }
    }

    #[test]
    fn upscaling_promises_what_will_come_of_it() {
        let tall = |height: u32, fps: f64| recording(|i| i.video.iter_mut().for_each(|v| (v.width, v.height, v.fps) = (height * 16 / 9, height, fps)));
        for (facts, lines, says, can) in [
            (tall(1080, 60.0), 2160, "3840 × 2160 · 60 fps, Higher bitrate on YouTube", "go"),
            (tall(1080, 120.0), 1440, "2560 × 1440 · 120 fps, YouTube caps at 60 fps", "go"),
            (tall(1080, 60.0), 4320, "7680 × 4320 · 60 fps, H.264 this size encodes on the CPU", "go"),
            (tall(2160, 60.0), 2160, "Already 2160p, Pick a higher resolution", "no"),
            (recording(|i| i.video = None), 2160, "No picture", "no"),
        ] {
            let (mut s, encoders) = (Settings { upscale_lines: lines, ..Settings::default() }, all_encoders());
            let mut form = UpscaleForm::new("C:\\v\\a.mp4".into());
            let room = Room::new(HIGH, Width::Usual, |ui| drop(upscale(ui, &mut form, Some(&facts), &mut s, Some(&encoders))));
            assert_eq!(promise(&room, &["Upscale"]), (says.into(), can));
        }
    }

    #[test]
    fn a_config_is_pasted_named_changed_and_loaded_again() {
        let folder = Folder::new("presets");
        let presets = || Presets::new(Some(folder.0.clone()));
        let asked = RefCell::new(Vec::new());
        let mut s = Settings { blur_preset: "Default".into(), ..Settings::default() };
        let mut form = BlurForm::new("C:\\v\\a.mp4".into(), 1.0, None, presets(), &mut s);
        let mut room = Room::new(HIGH, Width::Broad, |ui| asked.borrow_mut().extend(blur(ui, &mut form, facts(), &mut s, None, None)));
        assert!(room.has("Preset: Default"));
        // from the menu by the keys alone, the focus is on a button by then
        room.press(Key::Tab);
        assert!(room.focused().is_some());
        room.frame(vec![Event::Paste("not a config".into())], 0.02);
        room.wait(0.2);
        assert!(room.has("No Blur config on the clipboard") && room.has("Preset: Default"));

        room.frame(vec![Event::Paste("[blur v2.42]\n\n- blur\nblur: true\nblur amount: 0.5\nblur output fps: 30\n".into())], 0.02);
        room.wait(0.2);
        assert!(room.has("Preset: Unsaved") && room.focused().unwrap().role == Role::TextInput);
        // Esc is for the name alone; what was pasted stays, and can still be given one
        room.press(Key::Escape);
        room.wait(0.2);
        assert!(!room.closed && !room.has("Name") && room.has("Preset: Unsaved"));
        room.click("Preset options");
        room.click("Save as");
        room.write("Default");
        room.press(Key::Enter);
        room.wait(0.2);
        assert!(room.has("Name already used"));
        room.click("Save");
        assert!(room.has("Name already used"));
        room.frame(vec![Event::Key { key: Key::A, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::COMMAND }], 0.02);
        while !room.focused().is_some_and(|n| n.role == Role::TextInput) {
            room.press(Key::Tab);
        }
        room.frame(vec![Event::Key { key: Key::A, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::COMMAND }], 0.02);
        room.write("DbD");
        room.press(Key::Enter);
        room.wait(0.2);
        assert!(room.has("Preset: DbD") && !room.has("Name"), "{:?}", room.nodes.iter().map(|n| &n.name).collect::<Vec<_>>());
        assert_eq!(presets().load("DbD").map(|c| (c.amount, c.output_fps)), Some((0.5, 30)));

        // changed, it is still that one, but says so until it is saved or taken back
        room.click("Motion blur");
        assert!(room.has("Preset: DbD, edited"));
        room.click("Preset options");
        room.click("Reset changes");
        assert!(room.has("Preset: DbD") && room.find("Motion blur").on);
        room.click("Motion blur");
        room.click("Preset options");
        room.click("Save");
        assert!(room.has("Preset: DbD") && !presets().load("DbD").unwrap().blur);

        room.click("Preset: DbD");
        room.click("Default");
        assert!(room.has("Preset: Default") && room.find("Motion blur").on);
        room.click("Preset: Default");
        room.click("DbD");
        assert!(room.has("Preset: DbD") && !room.find("Motion blur").on);

        room.click("Preset options");
        room.click("Copy config");
        room.click("Preset options");
        room.click("Delete");
        assert!(room.has("Preset: Unsaved") && !room.closed);
        drop(room);
        drop(form);
        let asked = asked.into_inner();
        let [BlurAction::Copy(text), BlurAction::Recycle(file)] = &asked[..] else { panic!("{} answers", asked.len()) };
        assert!(recoder::BlurConfig::parse(text).is_some_and(|c| !c.blur), "{text}");
        assert!(file.ends_with("blur\\DbD.cfg") && file.exists());
        // the next time it goes on from here
        let mut s = Settings::default();
        let form = BlurForm::new("C:\\v\\a.mp4".into(), 1.0, None, presets(), &mut s);
        assert!(!form.config.blur && form.config.amount == 0.5);
    }

    #[test]
    fn numbers_can_be_typed_and_enter_only_finishes_them() {
        let asked = Cell::new(false);
        let mut s = Settings { blur_preset: "Default".into(), ..Settings::default() };
        let mut form = BlurForm::new("C:\\v\\a.mp4".into(), 1.0, None, Presets::default(), &mut s);
        let mut room = Room::new(HIGH, Width::Broad, |ui| asked.set(blur(ui, &mut form, facts(), &mut s, None, None).is_some() || asked.get()));
        room.click("Output fps, typed");
        let all = || vec![Event::Key { key: Key::A, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::COMMAND }];
        room.frame(all(), 0.02);
        room.write("30");
        room.press(Key::Enter);
        room.wait(0.1);
        assert!(!asked.get() && !room.closed);
        // nonsense changes nothing
        room.click("Gamma, typed");
        room.frame(all(), 0.02);
        room.write("99x");
        room.press(Key::Enter);
        drop(room);
        assert_eq!((form.config.output_fps, form.config.amount, form.config.gamma), (30, 0.5, 1.0), "the amount follows");
    }
}
