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
    Canceller, Clarity, CodecKey, Container, CutOptions, Encoding, FitAction, FitPlan, FitPrefs, FitSource, GifPrefs, MediaInfo, Tools, Tracks, CODECS,
    FIT_FPS, FIT_HEIGHTS,
};

use crate::features::{Feature, Features, TOOLS};
use crate::library::rebased;
use crate::settings::{Settings, FIT_MB, FOLDER_SIZES, MENU_SIZES, START_SIZES, TRANSPARENCIES};
use crate::shell::{self, Trashed};
use crate::theme::{self, Fill, ERROR, MARKER, T1, T2, T3, WARN};
use crate::update::Stage;
use crate::upload::{Expiry, Host, Shared};
use crate::work::{file_name, EncoderInfo};
use crate::{folder, folder_art, icons, input, motion};

mod blur;
mod controls;
mod gif;
mod look;
mod merge;
mod upscale;
mod vertical;
mod volume;

pub use blur::{blur, texture, BlurAction, BlurForm, Render};
pub use gif::gif_prefs;
use gif::{gif_outcome, gif_rows};
pub use look::{look, LookForm};
pub use merge::{merge, MergeAction, MergeForm, Piece};
pub use upscale::{upscale, UpscaleAction, UpscaleForm};
pub use vertical::{vertical, VerticalAction, VerticalForm};
pub use volume::{volume, VolumeAction, VolumeForm, LOUDEST};

// Layout

/// How wide dialogs are.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Width {
    Usual,
    /// Uploads, Shortcuts and Merge
    Wide,
    /// around one picture with this many rows below it, larger in a larger window
    Picture(u8),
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
        let margin = if window.y < 600.0 { 8.0 } else { 16.0 };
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
            Width::Usual => 456.0,
            // no wider than the picture gets high in this window: the title and the foot take the rest. Any narrower, and
            // what comes out would have no room beside the buttons
            Width::Picture(rows) => ((highest - 180.0 - f32::from(rows) * (GAP + ROW)) * 16.0 / 9.0 + 48.0).min(window.x * 0.5).clamp(428.0, 960.0),
            // Inter is a little wider than Windows' own letters
            _ if cfg!(windows) => 560.0,
            _ => 600.0,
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
/// How much each of several buttons there can give away: on other systems the letters are wider.
const TIGHTER: f32 = 8.0;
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
        let color = [self.color, self.detail_color].into_iter().find(|color| [WARN, ERROR].contains(color))?;
        Some((self.line(" · "), color))
    }
}

/// What stands left of the buttons.
enum Aside {
    Nothing,
    Outcome(Outcome),
    /// one more button, for something beside the point
    Button(&'static str),
    Buttons(&'static [&'static str]),
}

impl Aside {
    /// As wide as it likes to be, or if there is less room than that, as narrow as it can.
    fn width(&self, ui: &Ui, room: f32) -> f32 {
        match self {
            Aside::Nothing => 0.0,
            Aside::Outcome(outcome) => outcome.width(ui),
            Aside::Button(name) => theme::button_width(ui, name, 72.0),
            Aside::Buttons(names) => {
                let usual = names.iter().map(|name| theme::button_width(ui, name, 72.0) + 8.0).sum::<f32>() - 8.0;
                usual.min(room.max(usual - names.len() as f32 * TIGHTER))
            }
        }
    }

    /// Which of its buttons was pressed. `id` is that of the dialog.
    fn show(&self, ui: &mut Ui, id: Id, rect: Rect) -> Option<Pressed> {
        let one;
        let names = match *self {
            Aside::Nothing => return None,
            Aside::Outcome(ref outcome) => {
                outcome.show(ui, id.with(Pressed::Aside as u8), rect);
                return None;
            }
            Aside::Button(name) => {
                one = [name];
                &one[..]
            }
            Aside::Buttons(names) => names,
        };
        let less = ((self.width(ui, f32::INFINITY) - self.width(ui, rect.width())) / names.len() as f32).ceil();
        let (mut left, mut pressed) = (rect.min, None);
        for (button, name) in [Pressed::Aside, Pressed::Second, Pressed::Third].into_iter().zip(names) {
            let rect = Rect::from_min_size(left, vec2(theme::button_width(ui, name, 72.0) - less, ROW));
            if theme::button_at(ui, rect, id.with(button as u8), name, Fill::Quiet, true).clicked() {
                pressed = Some(button);
            }
            left.x = rect.right() + 8.0;
        }
        pressed
    }
}

struct Foot {
    aside: Aside,
    /// one more thing that can be done, before the others
    more: Option<&'static str>,
    quiet: Option<&'static str>,
    bright: &'static str,
    enabled: bool,
    /// the original will be gone from where it is: that takes a click, not just Enter
    destructive: bool,
    /// when in doubt it is the quiet button that should be pressed: it is the lit one, and the one for Enter
    hold: bool,
    /// its button does nothing but close the dialog, and isn't lit
    only_closes: bool,
}

impl Foot {
    fn new(bright: &'static str, outcome: Outcome) -> Foot {
        Foot { aside: Aside::Outcome(outcome), more: None, quiet: Some("Cancel"), bright, enabled: true, destructive: false, hold: false, only_closes: false }
    }

    /// For a dialog that only has to be closed again.
    fn close(aside: Aside) -> Foot {
        Foot { aside, more: None, quiet: None, bright: "Close", enabled: true, destructive: false, hold: false, only_closes: true }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Pressed {
    Aside,
    /// the second one of `Aside::Buttons`, and the third
    Second,
    Third,
    More,
    Quiet,
    Bright,
}

/// Lays out a dialog. `second` is the line under the title: a name, which gives way where there isn't room for all of it,
/// what comes after it, and the colour. `rows` draws the controls and then says what the foot is, which may depend on them.
fn page(ui: &mut Ui, title: &str, second: Option<(&str, &str, Color32)>, rows: impl FnOnce(&mut Ui) -> Foot) -> Option<Pressed> {
    page_with(ui, title, second, &mut (), |ui, ()| rows(ui), None::<fn(&mut Ui, &mut ())>, no_corner)
}

fn no_corner(_: &mut Ui, _: Id, _: Pos2) {}

/// Where the settings, if they are open, have a button beside their title.
pub fn beside_title(ctx: &Context) -> Option<Rect> {
    ctx.read_response(Id::unique(("dialog", SETTINGS)).with("corner")).map(|button| button.rect)
}

/// The same, with a `side` that stays put while the rows scroll, as high as everything over the foot. It is only there in
/// a dialog of `Width::Broad` that has room for it: `has_side` tells. `corner` draws what is at the far end of the title's line,
/// given its id and where that end is.
fn page_with<S>(
    ui: &mut Ui,
    title: &str,
    second: Option<(&str, &str, Color32)>,
    state: &mut S,
    rows: impl FnOnce(&mut Ui, &mut S) -> Foot,
    side: Option<impl FnOnce(&mut Ui, &mut S)>,
    corner: impl FnOnce(&mut Ui, Id, Pos2),
) -> Option<Pressed> {
    let id = Id::unique(("dialog", title));
    let up_for = up_for(ui.ctx(), id);
    // the very first time egui only draws it to see how large it gets: nobody sees that
    let sizing = ui.is_sizing_pass();
    let unseen = ui.data_mut(|d| std::mem::replace(d.get_temp_mut_or(id.with("unseen"), false), sizing));
    let opening = up_for.is_none() || unseen;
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
        corner(ui, id.with("corner"), at + vec2(room.x, 9.0));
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
            let left = room.x - APART - buttons(ui, &foot, room.x).1;
            let beside = beside && foot.aside.width(ui, left) <= left;
            let (mut pressed, mut hidden) = (None, false);
            if !beside {
                let (_, rect) = ui.allocate_space(vec2(room.x, ROW));
                pressed = foot.aside.show(ui, id, rect);
                hidden = !ui.clip_rect().contains_rect(rect);
            }
            keep_in_view(ui, id, most, beside, opening);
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
        if beside {
            pressed = foot.aside.show(ui, id, line.with_max_x(line.right() - width - APART));
        }
        // what can't be taken back takes a click that was meant for it
        let unread = if foot.destructive || foot.hold { input::read_after(ui.ctx()) - up_for.unwrap_or(0.0) } else { 0.0 };
        wake_when_read(ui, unread);
        for (button, name, x) in placed {
            let fill = if (button == Pressed::Bright) != foot.hold && !foot.only_closes { Fill::Light } else { Fill::Quiet };
            let enabled = foot.enabled || button != Pressed::Bright;
            let rect = Rect::from_min_size(line.min + vec2(x.min, 0.0), vec2(x.span(), ROW));
            let read = unread <= 0.0 || button != Pressed::Bright;
            if theme::answer_at(ui, rect, id.with(button as u8), name, fill, enabled, read).clicked() {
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
    let whole: f32 = [Some(foot.bright), foot.quiet, foot.more].into_iter().flatten().map(|name| theme::button_width(ui, name, 72.0) + 8.0).sum();
    // in a narrow window there is no room for three: Esc closes it as well
    let quiet = foot.quiet.filter(|_| foot.more.is_none() || whole - 8.0 <= width);
    for (button, name) in [(Pressed::Bright, Some(foot.bright)), (Pressed::Quiet, quiet), (Pressed::More, foot.more)] {
        if let Some(name) = name {
            let left = x - theme::button_width(ui, name, 72.0);
            placed.insert(0, (button, name, egui::Rangef::new(left, x)));
            x = left - 8.0;
        }
    }
    (placed, width - x - 8.0)
}

/// In so many seconds the button that answers a question takes a click, and only a frame makes it so.
fn wake_when_read(ui: &Ui, unread: f64) {
    if unread > 0.0 {
        ui.ctx().request_repaint_after(Duration::from_secs_f64(unread) + Duration::from_millis(1));
    }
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
fn keep_in_view(ui: &mut Ui, id: Id, page: f32, aside_is_outside: bool, opening: bool) {
    let turns = input::repeated(ui.ctx(), Key::PageDown) as f32 - input::repeated(ui.ctx(), Key::PageUp) as f32;
    if turns != 0.0 {
        ui.scroll_with_delta(vec2(0.0, -turns * page));
    }
    let among = |f: Id, buttons: &[Pressed]| buttons.iter().any(|b| id.with(*b as u8) == f);
    let outside = |f: Id| f == id.with("corner") || among(f, &[Pressed::More, Pressed::Quiet, Pressed::Bright]) || aside_is_outside && among(f, &[Pressed::Aside, Pressed::Second, Pressed::Third]);
    follow_focus(ui, id, outside, opening);
}

/// Scrolls to what has just got the focus, unless it is `outside` of what scrolls or in another layer, as an open list is. A dialog
/// that is `opening` begins at its top, wherever the cursor is.
fn follow_focus(ui: &mut Ui, id: Id, outside: impl Fn(Id) -> bool, opening: bool) {
    let focused = ui.memory(|m| m.focused());
    let before = ui.data_mut(|d| std::mem::replace(d.get_temp_mut_or(id.with("focused"), None), focused));
    let Some(new) = focused.filter(|f| focused != before && !opening && !outside(*f)) else { return };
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
        follow_focus(ui, ui.scope_id(), |_| false, false);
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
    ui.painter().rect_filled(rect, 6.0, theme::veiled(ui, &response, 11.0, 18.0, 24.0));
    theme::lit_edge(ui.painter(), rect, 6.0, 13.0);
    // where a drop-down has its arrow
    icons::folder(ui.painter(), pos2(rect.right() - 16.0, rect.center().y), T2);
    let mut inside = Rect::from_min_max(rect.min + vec2(10.0, 0.0), rect.max - vec2(34.0, 0.0));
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
        Container::Same => ("Same As Source", source.map(|s| kind(&c.extension(s))).unwrap_or_default()),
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
        if theme::segmented_some(ui, &mut on, &[(false, "CPU", true), (true, if possible { "GPU" } else { "GPU Unavailable" }, possible)]) {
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
        ..25 => "Very Low",
        25..45 => "Low",
        45..65 => "Medium",
        65..85 => "High",
        _ => "Very High",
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

const TO_BIN: &str = if cfg!(windows) { "Move To Recycle Bin" } else { "Move To Trash" };
/// Windows only lets the user choose, on a page of its own.
const DEFAULT: &str = "Set As Default";
/// The button for it, wherever something has been made that could take a clip's place.
pub const REPLACE: &str = "Replace Original";
pub const REPLACE_ALL: &str = "Replace Originals";
const RECYCLES: &str = if cfg!(windows) { "Original Goes To The Recycle Bin" } else { "Original Goes To The Trash" };
const RECYCLES_ALL: &str = if cfg!(windows) { "Originals Go To The Recycle Bin" } else { "Originals Go To The Trash" };
/// The same where all but one of its audio tracks go for good with it. Any longer, and there is no room for it beside the buttons.
const RECYCLES_TRACKS: &str = if cfg!(windows) { "Recycles Original · Keeps One Track" } else { "Trashes Original · Keeps One Track" };
const RECYCLES_TRACKS_ALL: &str = if cfg!(windows) { "Recycles Originals · One Track Each" } else { "Trashes Originals · One Track Each" };

/// `name`: `REPLACE`, or `REPLACE_ALL` for several clips.
fn output_row(ui: &mut Ui, replace: &mut bool, name: &str) {
    row(ui, "Output", COLUMN, |ui| theme::segmented(ui, replace, &[(false, "New File"), (true, name)]));
}

/// Whether the tracks of recordings stay apart in what is made of them. Only for clips that have several.
fn audio_row(ui: &mut Ui, separate: &mut bool) {
    row(ui, "Audio", COLUMN, |ui| theme::segmented(ui, separate, &[(true, "Separate Tracks"), (false, "One Track")]));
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
            return Err("FFmpeg Not Found".into());
        }
        let info = recoder::probe_until(tools, file, cancel)?;
        if info.video.is_none() && info.audio.is_empty() {
            return Err("No Video Or Audio".into());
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

    /// Whether any of its sound is gone where only one track is left, as Fit does it.
    pub fn has_tracks_to_lose(&self) -> bool {
        self.info.audio.len() > 1
    }

    /// What its sound fits in as it is, e.g. ".m4a"; None without any.
    fn audio_ext(&self) -> Option<&'static str> {
        self.info.audio.first().map(|first| recoder::audio_extension(&first.codec, self.info.audio.len()))
    }

    /// Starting on any frame means encoding up to the next keyframe, which the recoder does for these.
    fn exact_possible(&self) -> bool {
        self.info.video.as_ref().is_some_and(|v| ["h264", "hevc", "av1"].contains(&v.codec.as_str()))
    }

    /// " · 148.2 MB · 24.0 s"
    fn size_and_length(&self) -> String {
        let length = Some(self.info.duration).filter(|d| *d > 0.0).map(|d| format!(" · {}", length_text(d)));
        size_text(self.info.size) + &length.unwrap_or_default()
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
    const SAYS: &str = "Can't Read File";
    (SAYS, if reason == SAYS { "" } else { reason })
}

/// For what is done to the picture.
fn picture_problem(known: Known) -> Option<Problem> {
    match known? {
        Err(reason) => Some(unreadable(reason)),
        Ok(facts) => (!facts.has_video()).then_some(("No Picture", "")),
    }
}

const NO_LENGTH: &str = "Length Unknown";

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

/// What is made of a clip.
#[derive(Clone, Copy, PartialEq)]
enum Content {
    Video,
    Gif,
    /// just the sound, copied into what it fits in
    Sound,
}

pub struct ExportForm {
    pub source: PathBuf,
    /// only this much of it, in seconds
    range: Option<(f64, f64)>,
    /// without the extension
    name: String,
    /// typed by hand: a click beside the dialog mustn't throw it away
    pub name_edited: bool,
    /// only for this one: whatever is exported next begins as a video again
    content: Content,
    estimate: SizeEstimate<GifPrefs>,
    /// the clip takes the original's place: asked for each time, never remembered
    replace: bool,
    /// not drawn yet
    fresh: bool,
}

impl ExportForm {
    pub fn new(source: PathBuf, start: f64, end: f64) -> Self {
        let name = recoder::cut_file_name(&source, start, end, "");
        ExportForm { source, range: Some((start, end)), name, name_edited: false, content: Content::Video, estimate: SizeEstimate::default(), replace: false, fresh: true }
    }

    /// To be a GIF: of all of the clip, or of this stretch, which can still be something else.
    pub fn gif(source: PathBuf, range: Option<(f64, f64)>) -> Self {
        let (start, end) = range.unwrap_or_default();
        // where the clip was named, more may have been allowed than we do
        let own = range.is_none().then(|| recoder::file_name(&source.file_stem().unwrap_or_default().to_string_lossy(), ""));
        let form = ExportForm::new(source, start, end);
        ExportForm { range, content: Content::Gif, name: own.unwrap_or(form.name), ..form }
    }

    pub fn is_gif(&self) -> bool {
        self.content == Content::Gif
    }

    /// Whether it is about the marks, and not about the whole clip.
    pub fn is_of_part(&self) -> bool {
        self.range.is_some()
    }

    /// Where a new file goes. The recoder won't write over what it reads, so the original's own name gets a number.
    fn target(&self, ext: &str, settings: &Settings) -> PathBuf {
        let target = clip_folder(&self.source, settings).join(recoder::file_name(&self.name, ext));
        let plain = |path: &Path| folder::spelled(&std::path::absolute(path).unwrap_or_default());
        if plain(&target) == plain(&self.source) { recoder::unique_path(target) } else { target }
    }
}

/// What is wrong with a name. Lesser things, like an extension typed out of habit, `recoder::file_name` mends. What Windows has no
/// room for is refused on other systems as well: clips are passed on, and kept on disks that belong to both.
fn name_problem(name: &str) -> Option<Problem<'static>> {
    if name.trim_matches([' ', '.']).is_empty() {
        Some(("Name Required", ""))
    } else if name.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|']) || name.contains(char::is_control) {
        Some(("Invalid Name", "Not Allowed: \\ / : * ? \" < > |"))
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
    /// as a GIF, with what is in the settings
    Gif { range: Option<(f64, f64)>, target: PathBuf },
}

/// Of all of a clip there is only a GIF. `tools`: without them there is none.
pub fn export_options(ui: &mut Ui, form: &mut ExportForm, known: Known, settings: &mut Settings, tools: Option<&Tools>) -> Option<ExportAction> {
    let tools = tools.filter(|_| settings.features.has(Feature::Gif));
    let facts = known.and_then(|k| k.as_ref().ok());
    let unknown = known.is_some_and(Result::is_err).then_some(("Unknown", ""));
    let (has_video, has_audio) = (facts.is_none_or(Facts::has_video), facts.is_none_or(|f| f.audio_ext().is_some()));
    let whole = form.range.is_none();
    let mut content = match form.content {
        _ if whole => Content::Gif,
        _ if !has_video => Content::Sound,
        Content::Sound if !has_audio => Content::Video,
        Content::Gif if tools.is_none() => Content::Video,
        content => content,
    };
    let (start, end) = form.range.unwrap_or_default();
    let length = end - start;
    let times = format!("{} – {} · {}", precise_time(start), precise_time(end), length_text(length));
    let (name, after) = (file_name(&form.source), facts.map(Facts::size_and_length).unwrap_or_default());
    let (title, second) = if whole { ("Export As GIF", (&*name, &*after, T2)) } else { ("Export", (&*times, "", T2)) };
    let (mut action, mut ext, mut replace) = (None, String::new(), false);
    let pressed = page(ui, title, Some(second), |ui| {
        if !whole {
            row(ui, "Content", COLUMN, |ui| {
                let all = [(Content::Video, "Video", has_video), (Content::Gif, "GIF", has_video), (Content::Sound, "Audio Only", has_audio)];
                let there: Vec<_> = all.into_iter().filter(|(content, ..)| *content != Content::Gif || tools.is_some()).collect();
                if theme::segmented_some(ui, &mut content, &there) {
                    form.content = content;
                }
            });
        }
        let sound = facts.and_then(Facts::audio_ext);
        // empty while it isn't known, which only the sound's can be
        ext = match content {
            Content::Video => settings.container.extension(&form.source),
            Content::Gif => ".gif".into(),
            Content::Sound => sound.unwrap_or_default().into(),
        };
        if content == Content::Gif {
            gif_rows(ui, facts.and_then(|f| f.info.video.as_ref()), settings);
        } else {
            form.estimate.stop();
            row(ui, "Format", COLUMN, |ui| match content {
                Content::Sound => fact(ui, sound.map(kind).as_deref().map(|k| (k, "")).or(unknown)),
                _ => {
                    format_combo(ui, &mut settings.container, Some(&form.source));
                    ext = settings.container.extension(&form.source);
                }
            });
            row(ui, "Tracks", COLUMN, |ui| {
                let text = facts.map(|f| tracks_text(&f.info.tracks(), &ext, content == Content::Sound));
                fact(ui, text.as_ref().map(|(kept, left_out)| (kept.as_str(), *left_out)).or(unknown));
            });
        }
        // the clip takes over the original's folder and name then
        let can_replace = content == Content::Video;
        replace = form.replace && can_replace;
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
            row(ui, "File Name", COLUMN, |ui| {
                let mut original = form.source.file_stem().unwrap_or_default().to_string_lossy().into_owned();
                form.name_edited |= name_field(ui, if replace { &mut original } else { &mut form.name }, &ext, &mut form.fresh);
            });
        });
        let exact_possible = facts.is_none_or(Facts::exact_possible);
        let mut never = false;
        let on = if exact_possible { &mut settings.exact_cut } else { &mut never };
        // a GIF always does, and has a row more above
        if content != Content::Gif {
            check_row(ui, "Start", exact_possible && content == Content::Video, on, "Exact Frame");
        }
        if !whole {
            when(ui, can_replace, |ui| {
                let mut shown = form.replace && can_replace;
                output_row(ui, &mut shown, REPLACE);
                if can_replace {
                    form.replace = shown;
                }
            });
        }
        replace = form.replace && can_replace;

        let unread = known.and_then(|k| k.as_ref().err()).map(|reason| unreadable(reason));
        let lacks = facts.filter(|_| whole).and_then(|f| if !has_video { Some(("No Picture", "")) } else { (f.length() <= 0.0).then_some((NO_LENGTH, "")) });
        let problem = unread.or(lacks).or(name_problem(&form.name).filter(|_| !replace));
        let outcome = match (problem, content) {
            (Some((says, detail)), _) => Outcome::error(says, detail),
            (None, Content::Gif) => tools.map_or(Outcome::UNKNOWN, |tools| gif_outcome(ui.ctx(), &mut form.estimate, &form.source, form.range, facts, settings, tools)),
            (None, _) => {
                let how = if settings.exact_cut && exact_possible && content == Content::Video { "Exact Start, Rest Lossless" } else { "Lossless" };
                let info = facts.map(|f| &f.info).filter(|info| info.duration > 0.0 && content == Content::Video);
                let size = info.map(|info| info.size as f64 * (length / info.duration).min(1.0));
                let outcome = match (size, facts.is_some() || content == Content::Sound) {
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
        Some(Pressed::Bright) if content == Content::Gif => Some(ExportAction::Gif { range: form.range, target: form.target(&ext, settings) }),
        Some(Pressed::Bright) => {
            let target = if replace {
                form.source.with_file_name(recoder::cut_file_name(&form.source, start, end, &ext))
            } else {
                form.target(&ext, settings)
            };
            let cut = CutOptions { audio_only: content == Content::Sound, ..cut_to(target, &form.source, start, end, settings) };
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
    if field.changed() {
        // egui leaves a field alone that is out of sight
        ui.scroll_to_rect(field.rect.expand(RING), None);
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
        let name = file_name(&recoder::unique_path(dir.join("New Folder")));
        Self::of(None, dir, name, String::new())
    }

    /// It has been called something else meanwhile, or is another kind of file. What is typed here stays.
    pub fn renamed(&mut self, old: &Path, new: &Path) {
        let Some(there) = self.source.as_ref().and_then(|source| rebased(source, old, new)) else { return };
        // a folder has none, whatever its name looks like
        let ext = if self.ext.is_empty() { String::new() } else { extension(&there) };
        let dir = there.parent().unwrap_or(Path::new("")).to_path_buf();
        (self.source, self.dir, self.ext, self.taken) = (Some(there), dir, ext, (String::new(), false));
    }

    /// Without the extension.
    pub fn name(&mut self) -> &mut String {
        &mut self.name
    }

    pub fn extension(&self) -> &str {
        &self.ext
    }

    /// Where it will be. A name that nobody has touched stays, even one that couldn't be typed here.
    pub fn target(&self) -> PathBuf {
        let source = self.source.as_ref().filter(|source| file_name(source) == format!("{}{}", self.name, self.ext));
        source.cloned().unwrap_or_else(|| self.dir.join(recoder::file_name(&self.name, &self.ext)))
    }

    /// The disk is only asked when the name has changed.
    fn is_taken(&mut self) -> bool {
        if self.taken.0 != self.name {
            let new = self.target();
            let same = self.source.as_ref().is_some_and(|source| folder::spelled(&new) == folder::spelled(source));
            self.taken = (self.name.clone(), !same && new.exists());
        }
        self.taken.1
    }

    /// What is wrong with the name, if anything, and more about it.
    pub fn problem(&mut self) -> Option<(&'static str, &'static str)> {
        let untouched = self.source.as_ref() == Some(&self.target());
        name_problem(&self.name).filter(|_| !untouched).or_else(|| self.is_taken().then_some(("Name Taken", "")))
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
        None => ("New Folder", crate::folder::dir_name(&form.dir), "Create"),
    };
    let pressed = page(ui, title, Some((&about, "", T2)), |ui| {
        let ext = form.ext.clone();
        row(ui, if ext.is_empty() { "Name" } else { "File Name" }, COLUMN, |ui| form.edited |= name_field(ui, &mut form.name, &ext, &mut form.fresh));
        let problem = form.problem();
        let outcome = problem.map_or(Outcome::new("", ""), |(says, detail)| Outcome::error(says, detail));
        Foot { enabled: problem.is_none(), ..Foot::new(does, outcome) }
    });
    pressed.map(|pressed| (pressed == Pressed::Bright).then(|| form.target()))
}

/// "1 video · 2 audio", and what this format leaves out.
fn tracks_text(tracks: &Tracks, ext: &str, audio_only: bool) -> (String, &'static str) {
    if audio_only {
        return (format!("{} Audio", tracks.audio), "");
    }
    let subtitles = tracks.kept(ext).saturating_sub(tracks.video + tracks.audio);
    let kinds = [(tracks.video, "Video"), (tracks.audio, "Audio"), (subtitles, "Subtitles")];
    let kept = kinds.iter().filter(|(n, _)| *n > 0).map(|(n, kind)| format!("{n} {kind}")).collect::<Vec<_>>().join(" · ");
    let left_out = match (subtitles < tracks.subtitle, tracks.other > 0) {
        (true, _) => "Subtitles Need MKV",
        (false, true) => "Data Left Out",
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
        let recode = settings.convert_after_export && settings.features.has(Feature::Recode) && recoder::is_video_path(&exported);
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
    // just the sound has no picture to re-encode
    let can_recode = settings.features.has(Feature::Recode) && recoder::is_video_path(&form.exported);
    let pressed = page(ui, "Finish Clip", Some((&file_name(&form.exported), &size, T2)), |ui| {
        row(ui, "Original", COLUMN, |ui| theme::check(ui, &mut form.recycle, TO_BIN));
        if can_recode {
            row(ui, "Clip", COLUMN, |ui| theme::check(ui, &mut form.recode, "Re-encode"));
            when(ui, form.recode, |ui| codec_rows(ui, settings, encoders));
        }
        let (aside, enabled) = (Aside::Button(crate::shell::SHOW), form.recycle || form.recode);
        Foot { aside, enabled, destructive: form.recycle, ..Foot::new("Finish", Outcome::UNKNOWN) }
    });
    pressed.map(|pressed| match pressed {
        Pressed::Aside | Pressed::Second | Pressed::Third => AfterAction::ShowInFolder,
        Pressed::Quiet | Pressed::More => AfterAction::Skip,
        Pressed::Bright => {
            settings.trash_original = form.recycle;
            if can_recode {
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
struct SizeEstimate<W> {
    wanted: Option<W>,
    since: f64,
    /// one at a time: a slider dragged to and fro mustn't pile them up
    running: Option<TestEncode<W>>,
    known: Vec<(W, Result<u64, String>)>,
    /// the last one that was told, or a first idea of the one wanted
    last: Option<u64>,
}

impl<W> Default for SizeEstimate<W> {
    fn default() -> Self {
        SizeEstimate { wanted: None, since: 0.0, running: None, known: Vec::new(), last: None }
    }
}

/// Given up as soon as nobody waits for it. Until it ends, Windows lets nobody rename or delete the file.
struct TestEncode<W> {
    wanted: W,
    size: Receiver<Told>,
    cancel: Canceller,
}

enum Told {
    /// a first idea, and it goes on
    Rough(u64),
    Size(Result<u64, String>),
}

impl<W> Drop for TestEncode<W> {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

/// A slider must sit still this long, in seconds, before a test encode is worth it.
const STILL: f64 = 0.4;

impl<W: Copy + PartialEq> SizeEstimate<W> {
    /// `still`: so long must it have been the same that is wanted. `begin` prepares the encode, which then runs in a thread and may
    /// tell a first idea before it is done.
    fn of<E>(&mut self, ctx: &Context, wanted: W, still: f64, begin: impl FnOnce() -> E) -> Option<&Result<u64, String>>
    where
        E: FnOnce(&Canceller, &mut dyn FnMut(u64)) -> Result<u64, String> + Send + 'static,
    {
        let now = ctx.input(|i| i.time);
        if self.wanted != Some(wanted) {
            (self.wanted, self.since) = (Some(wanted), now);
        }
        while let Some(running) = &self.running {
            let size = match running.size.try_recv() {
                Ok(Told::Rough(bytes)) => {
                    self.last = Some(bytes);
                    continue;
                }
                Ok(Told::Size(size)) => size,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => Err("Test Encode Failed".into()),
            };
            self.known.push((running.wanted, size));
            self.running = None;
        }
        let found = self.known.iter().position(|(w, _)| *w == wanted);
        if found.is_none() && self.running.as_ref().is_none_or(|r| r.wanted != wanted) {
            let wait = still - (now - self.since);
            if wait > 0.0 {
                ctx.request_repaint_after(Duration::from_secs_f64(wait));
            } else {
                let ((tx, size), cancel) = (mpsc::channel(), Canceller::default());
                let (ctx, stop, encode) = (ctx.clone(), cancel.clone(), begin());
                std::thread::spawn(move || {
                    let tell = |told| {
                        let _ = tx.send(told);
                        ctx.request_repaint();
                    };
                    let size = encode(&stop, &mut |bytes| tell(Told::Rough(bytes)));
                    tell(Told::Size(size));
                });
                self.running = Some(TestEncode { wanted, size, cancel });
            }
        }
        let found = found.map(|i| &self.known[i].1);
        self.last = found.and_then(|size| size.as_ref().ok()).copied().or(self.last);
        found
    }

    /// Nobody waits for it any more.
    fn stop(&mut self) {
        self.running = None;
    }

    /// What was told last, maybe about other settings.
    fn last(&self) -> Option<u64> {
        self.last
    }
}

pub struct RecodeForm {
    pub source: PathBuf,
    /// only this much of it
    pub part: Option<CutOptions>,
    /// asked for each time, never remembered
    replace: bool,
    estimate: SizeEstimate<Wanted>,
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
            output_row(ui, &mut form.replace, REPLACE);
        }

        let codec = settings.codec.codec();
        // which one of the graphics card's works takes a while to find out, the processor's always does
        let encoder = if settings.hardware { encoders.map(|e| recoder::pick_encoder(codec, true, &e.usable)) } else { Some(codec.software) };
        let size = encoder.filter(|_| facts.is_some() && problem.is_none()).and_then(|encoder| {
            let (codec, quality) = (settings.codec, settings.quality);
            let size = form.estimate.of(ui.ctx(), (codec, quality, encoder), STILL, || {
                let (tools, source) = (tools.clone(), form.source.clone());
                move |cancel, _| recoder::estimate_size(&tools, &source, codec, quality, encoder, cancel)
            });
            size.cloned()
        });
        let outcome = match (problem, facts, size) {
            (Some((says, detail)), ..) => Outcome::error(says, detail),
            (_, Some(f), Some(Ok(bytes))) => {
                let size = format!("~{}", recoder::human_size((bytes as f64 * f.share(form.part.as_ref())) as u64));
                match ((bytes as f64 / f.info.size.max(1) as f64 - 1.0) * 100.0).round() as i64 {
                    0 => Outcome::new(size, "Same Size"),
                    n @ 1.. => Outcome::new(size, "").warn(format!("{n}% Larger")),
                    n => Outcome::new(size, format!("{}% Smaller", -n)),
                }
            }
            (_, _, Some(Err(why))) => Outcome::new("Size Unknown", why),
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
        20 => "Free Accounts",
        50 => "Nitro Basic",
        _ => "Link Embeds",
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
const ORIGINAL: &str = "Original";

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
                    None => wrong = Some(format!("{} To {}", with_unit(*limits.start()), with_unit(*limits.end()))),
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
    pub source: PathBuf,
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
    /// asked for each time, never remembered
    replace: bool,
    /// one of several clips has more than one audio track
    pub loses_tracks: bool,
}

impl FitForm {
    /// The first track is the one heard, unless `hearing` says otherwise.
    pub fn new(source: PathBuf, heard: Option<String>) -> Self {
        FitForm { source, several: 1, part: None, heard, tracks: vec![0], levels: Vec::new(), height: None, fps: None, replace: false, loses_tracks: false }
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
    /// `replace`: as for `RecodeAction::Convert`.
    Fit { target_bytes: u64, prefs: FitPrefs, replace: bool },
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
const UNTOUCHED: &str = "Original Quality";

/// How long a clip may be for what is left of it to fit: size and length go hand in hand.
fn trim_to(duration: f64, target: u64, needed_mb: u64) -> String {
    format!("Trim To {} Min", (duration * target as f64 / (needed_mb * MB) as f64 / 60.0) as u64)
}

/// How long a clip may be to keep more of its lines than this one can, e.g. " · 1080p up to 17 s".
fn up_to(clip: &FitSource, target: u64, prefs: FitPrefs) -> Option<String> {
    let FitAction::Encode(encoding) = clip.plan(target, FitPrefs { height: None, ..prefs }).action else { return None };
    // the plan gives up frames before it goes below that
    let most = clip.height().min(1080);
    let seconds = clip.clear_up_to(target, most, prefs.fps.unwrap_or(24), prefs.fast).floor();
    let length = if seconds < 60.0 { format!("{seconds} s") } else { length_text(seconds) };
    (lines(&encoding) < most && seconds >= 3.0).then(|| format!(" · {most}p Up To {length}"))
}

pub fn fit(ui: &mut Ui, form: &mut FitForm, known: Known, settings: &mut Settings, encoders: Option<&EncoderInfo>) -> Option<FitChoice> {
    let problem = picture_problem(known);
    let facts = known.and_then(|k| k.as_ref().ok()).filter(|_| problem.is_none());
    let after = facts.map(Facts::size_and_length).unwrap_or_default();
    let (name, after, color) = match form.several {
        1 => about(&form.source, form.part.as_ref(), after),
        n => (format!("{n} Clips"), facts.map(|f| format!(" · Longest {}", length_text(f.info.duration))).unwrap_or_default(), T2),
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
    let (mut plan, mut replace): (Option<FitPlan>, bool) = (None, false);
    let pressed = page(ui, "Fit For Discord", Some((&name, &after, color)), |ui| {
        row(ui, "Size Limit", COLUMN, |ui| {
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
            name: "Frame Rate",
            unit: " FPS",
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
        encoder_row(ui, &mut settings.fit_fast, CodecKey::H264, encoders, Some(["Sharper, Slower", "Faster, Slightly Softer"]));
        if let Some(heard) = &form.heard {
            row(ui, "Audio", COLUMN, |ui| fact(ui, Some((heard, ""))));
        }

        let chosen = prefs(settings);
        plan = clip.map(|c| c.plan(target, chosen));
        let action = plan.as_ref().map(|p| &p.action);
        // nothing is made of a clip that fits, and so nothing takes its place
        let fits = form.several == 1 && matches!(action, Some(FitAction::AlreadyFits));
        if form.part.is_none() {
            when(ui, !fits, |ui| {
                let mut shown = form.replace && !fits;
                output_row(ui, &mut shown, if form.several > 1 { REPLACE_ALL } else { REPLACE });
                if !fits {
                    form.replace = shown;
                }
            });
        }
        replace = form.replace && !fits;
        let problem = problem.or(facts.zip(action).filter(|(f, a)| lacks_length(f, a)).map(|_| (NO_LENGTH, "")));
        let outcome = match (problem, &wrong, clip.zip(action)) {
            (Some((says, detail)), ..) => Outcome::error(says, detail),
            (_, Some(limits), _) => Outcome::error("Out Of Range", limits),
            (.., None) => Outcome::UNKNOWN,
            (.., Some((_, FitAction::AlreadyFits | FitAction::Remux))) if form.several > 1 => Outcome::new(format!("Under {} MB Each", settings.fit_mb), ""),
            (.., Some((_, FitAction::AlreadyFits))) => Outcome::new("Already Fits", ""),
            (.., Some((clip, FitAction::Remux))) => Outcome::new(format!("{}p · {} FPS", clip.height(), clip.fps().round()), UNTOUCHED),
            (.., Some((_, FitAction::Encode(e)))) => encoding_outcome(e),
            (.., Some((clip, FitAction::TooLong { needed_mb }))) => {
                let trim = trim_to(clip.duration(), target, *needed_mb);
                let bigger = FIT_MB.iter().find(|mb| *mb >= needed_mb);
                Outcome::error("Too Long", bigger.map_or(trim.clone(), |mb| format!("{trim} Or Choose {mb} MB")))
            }
        };
        let possible = problem.is_none() && wrong.is_none() && !matches!(action, Some(FitAction::TooLong { .. }));
        let goes = match (form.several > 1, form.loses_tracks || facts.is_some_and(Facts::has_tracks_to_lose)) {
            (false, false) => RECYCLES,
            (false, true) => RECYCLES_TRACKS,
            (true, false) => RECYCLES_ALL,
            (true, true) => RECYCLES_TRACKS_ALL,
        };
        let outcome = if replace && possible { outcome.warn(goes) } else { outcome };
        Foot { enabled: possible, destructive: replace, ..Foot::new(if fits { "Copy File" } else { "Fit" }, outcome) }
    });
    pressed.map(|pressed| match (pressed, plan.map(|p| p.action)) {
        (Pressed::Bright, Some(FitAction::AlreadyFits)) if form.several == 1 => FitChoice::CopyOriginal,
        (Pressed::Bright, _) => FitChoice::Fit { target_bytes: settings.fit_mb * MB, prefs: prefs(settings), replace },
        _ => FitChoice::Cancel,
    })
}

// Share

/// Discord shows a player for linked videos up to about this size, and a plain link above it.
pub const EMBED_BYTES: u64 = 100 * MB;

pub struct ShareForm {
    pub source: PathBuf,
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
            theme::muted(ui, if catbox { "Permanent, 200 MB Max" } else { "Temporary, 1 GB Max" });
        });
        // one in the place of the other
        if settings.share_host == Host::Catbox {
            row(ui, "Userhash", COLUMN, |ui| {
                let hint = RichText::new("Optional, To Delete Uploads").font(theme::text(13.0)).color(T3);
                let edit = TextEdit::singleline(&mut settings.catbox_userhash).password(true).char_limit(64).hint_text(hint);
                theme::field(ui, edit, None).accessible_name("Userhash");
                settings.catbox_userhash.retain(|c| c.is_ascii_alphanumeric());
            });
        } else {
            row(ui, "Expires After", COLUMN, |ui| {
                pick(ui, "Expires After", form.expiry.label(), "", |ui| {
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
        check_row(ui, "Video", needed, on, if size > EMBED_BYTES { "Shrink Under 100 MB" } else { "Convert For Discord" });

        shrink = needed && settings.share_fit_first;
        let host = settings.share_host;
        let public = |detail: &str| Outcome::new("Public Link", detail);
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
                        (Outcome::error("Too Long To Shrink", trim_to(length, EMBED_BYTES, *needed_mb)), false)
                    }
                    Some(_) if shrink && no_length => (Outcome::error("Can't Shrink", NO_LENGTH), false),
                    _ if sent > host.max_bytes() => {
                        let elsewhere = host == Host::Catbox && size <= Host::Litterbox(form.expiry).max_bytes();
                        let instead = match (needed && !too_long && !no_length, elsewhere) {
                            (true, true) => "Shrink It Or Use Litterbox",
                            (true, false) => "Shrink It Or Trim It",
                            (false, true) => "Trim It Or Use Litterbox",
                            (false, false) => "Trim It First",
                        };
                        (Outcome::error(format!("Too Big For {}", host.name()), instead), false)
                    }
                    Some(FitAction::Encode(e)) if shrink => {
                        let public = public(&format!("{}p · {}", lines(e), e.clarity.word()));
                        (Outcome { detail_color: clarity_color(e.clarity), ..public }, true)
                    }
                    Some(FitAction::Remux) if shrink => (public(UNTOUCHED), true),
                    Some(_) if size > EMBED_BYTES => (public("").warn("Over 100 MB: No Player In Discord"), true),
                    // so it isn't the picture that needs work, but the sound
                    Some(FitAction::Remux) if facts.fit.plays_everywhere() => (public("").warn("Plays Only The First Audio Track"), true),
                    Some(FitAction::AlreadyFits) => (public("Plays In Discord"), true),
                    Some(_) => (public("").warn("May Not Play In Discord"), true),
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
        ..60 => "Just Now".into(),
        60..3600 => format!("{} Min Ago", seconds / 60),
        3600..86_400 => format!("{} Hr Ago", seconds / 3600),
        86_400..172_800 => "Yesterday".into(),
        _ => format!("{} Days Ago", seconds / 86_400),
    }
}

fn left(seconds: i64) -> String {
    match seconds {
        ..=0 => "Expired".into(),
        1..3600 => format!("Expires In {} Min", (seconds + 59) / 60),
        _ => format!("Expires In {} Hr", (seconds + 3599) / 3600),
    }
}

/// Newest first; `list` has them the other way round. `now` is `upload::now()`.
pub fn shared(ui: &mut Ui, list: &[Shared], userhash: &str, now: u64) -> Option<SharedChoice> {
    let mut choice = None;
    let pressed = page(ui, "Uploads", None, |ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        if list.is_empty() {
            let (_, place) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::hover());
            long_text(ui, place, ("No Uploads", T2), "", theme::text(13.0));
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

fn upload_row(ui: &mut Ui, id: Id, item: &Shared, userhash: &str, now: u64) -> Option<SharedChoice> {
    let expires = item.expires_in(now);
    let gone = expires.is_some_and(|s| s <= 0);
    let last = if item.host == Host::Catbox && !userhash.is_empty() { "Delete" } else { "Forget" };
    let names: &[&str] = if gone { &[last] } else { &["Copy Link", "Open", last] };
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
            "Copy Link" if since < COPIED => ("Copied", Fill::Quiet, COPIED),
            "Copy Link" => (name, Fill::Quiet, COPIED),
            "Open" => (name, Fill::Bare, COPIED),
            _ if since < ASKING => ("Confirm", Fill::Light, ASKING),
            _ => (name, Fill::Bare, ASKING),
        };
        if since < lasts {
            ui.ctx().request_repaint_after(Duration::from_secs_f64(lasts - since));
        }
        let asks = name == last && since < ASKING;
        let unread = if asks { input::read_after(ui.ctx()) - since } else { 0.0 };
        wake_when_read(ui, unread);
        let mut button = theme::answer_at(ui, Rect::from_min_size(at, vec2(width, 28.0)), id, shown, fill, true, unread <= 0.0);
        if name == "Copy Link" {
            button = theme::tip(button, &item.url, "");
        }
        if button.clicked() {
            let (url, mut clicked) = (item.url.clone(), time);
            choice = match name {
                "Copy Link" => Some(SharedChoice::Copy(url)),
                "Open" => Some(SharedChoice::Open(url)),
                // an expired link is no loss, but any other can't be found again
                _ if !gone && !asks => None,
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

// Numbers

/// Room for the number beside a slider.
const NUMBER: f32 = 72.0;

/// Without zeros at its end.
fn trimmed(number: f64, digits: usize) -> String {
    let text = format!("{number:.digits$}");
    if digits == 0 { text } else { text.trim_end_matches('0').trim_end_matches('.').to_owned() }
}

/// Where a slider goes, how fine, and what may be typed in beside it.
struct Scale {
    range: RangeInclusive<f64>,
    step: f64,
    leap: f64,
    typed: RangeInclusive<f64>,
    unit: &'static str,
}

impl Scale {
    fn new(range: RangeInclusive<f64>, step: f64, leap: f64) -> Scale {
        Scale { typed: range.clone(), range, step, leap, unit: "" }
    }

    fn digits(&self) -> usize {
        if self.step >= 1.0 { 0 } else if self.step >= 0.1 { 1 } else { 2 }
    }
}

/// A slider with its number beside it, which can be typed in as well. True when it was changed.
fn number(ui: &mut Ui, name: &str, value: &mut f64, scale: &Scale) -> bool {
    let before = *value;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = GAP;
        let width = ui.available_width() - NUMBER - GAP;
        theme::slide(ui, name, value, scale.range.clone(), scale.step, scale.leap, width);
        let id = ui.scope_id().with("typed");
        let kept = Some(ui.memory(|m| m.has_focus(id))).filter(|typing| *typing).and_then(|_| ui.data(|d| d.get_temp::<String>(id)));
        let mut text = kept.unwrap_or_else(|| trimmed(*value, scale.digits()));
        let suffix = RichText::new(scale.unit).font(theme::text(13.0)).color(T2);
        let field = theme::field(ui, TextEdit::singleline(&mut text).id(id).char_limit(6).suffix(suffix), Some(NUMBER));
        if field.changed() {
            if let Some(n) = text.trim().replace(',', ".").parse().ok().filter(|n| scale.typed.contains(n)) {
                *value = n;
            }
        }
        ui.data_mut(|d| d.insert_temp(id, text));
        not_for_the_dialog(ui, &field);
        field.accessible_name(format!("{name}, Typed"));
    });
    *value != before
}

/// Enter only finishes what was typed in, instead of pressing the bright button.
fn not_for_the_dialog(ui: &Ui, field: &Response) {
    if field.lost_focus() {
        input::fresh(ui.ctx(), Key::Enter);
    }
}

// Settings

pub enum SettingsAction {
    Close,
    Shortcuts,
    Features,
    /// where Windows lets the default player be chosen
    Default,
    /// ask for a folder and put it in `settings.export_folder`
    Folder,
    /// whatever comes next for the newer version
    Update,
}

const SETTINGS: &str = "Settings";

/// What has no dialog of its own to be set in; the rest is remembered where it is used.
/// `plain`: whoever sits here needs so much contrast that there is no glass, whatever is chosen. `update`: a newer version, if there
/// is one, beside the title, where it moves nothing when it turns up.
pub fn settings(ui: &mut Ui, s: &mut Settings, ffmpeg_missing: bool, plain: bool, update: Option<&Stage>) -> Option<SettingsAction> {
    const COLUMN: f32 = 148.0;
    let (mut action, mut wanted) = (None, false);
    let corner = |ui: &mut Ui, id: Id, end: Pos2| wanted = update_button(ui, id, end, update);
    let warning = ffmpeg_missing.then_some(("FFmpeg Not Found", "", WARN));
    let rows = |ui: &mut Ui, (): &mut ()| {
        // more rows than elsewhere: closer together they all fit into the usual window, and with the warning still closer
        let (gap, between, tick) = match stacked(ui, COLUMN) {
            true => (GAP, 0.0, 24.0),
            _ if ui.ctx().content_rect().height() >= 720.0 => (GAP, GAP, 24.0),
            _ if ffmpeg_missing => (1.0, 0.0, 18.0),
            _ => (3.0, 3.0, 18.0),
        };
        ui.spacing_mut().item_spacing.y = gap;
        // and a tick box needn't be as high as a button, nor have a row of its own
        let ticks = |ui: &mut Ui, name: &str, ticks: [Option<(&mut bool, &str)>; 2]| {
            let usual = ui.spacing().interact_size.y;
            ui.spacing_mut().interact_size.y = usual.min(tick);
            row(ui, name, COLUMN, |ui| {
                ui.horizontal_wrapped(|ui| {
                    // a box is nearer to its own words than to those before it
                    ui.spacing_mut().item_spacing.x = 20.0;
                    ticks.into_iter().flatten().for_each(|(on, string)| drop(theme::check(ui, on, string)));
                })
            });
            ui.spacing_mut().interact_size.y = usual;
        };
        // a size in percent, and the tick boxes that go with it
        let size = |ui: &mut Ui, name: &str, percent: (&mut f64, RangeInclusive<f64>), ticks: [Option<(&mut bool, &str)>; 2]| {
            row(ui, name, COLUMN, |ui| {
                // the slider has air enough below its line
                ui.spacing_mut().item_spacing.y = 0.0;
                number(ui, name, percent.0, &Scale { unit: "%", ..Scale::new(percent.1, 1.0, 5.0) });
                let usual = ui.spacing().interact_size.y;
                ui.spacing_mut().interact_size.y = usual.min(tick);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 20.0;
                    ticks.into_iter().flatten().for_each(|(on, string)| drop(theme::check(ui, on, string)));
                });
            });
        };
        row(ui, "Look", COLUMN, |ui| theme::segmented(ui, &mut s.glass, &[(true, "Glass"), (false, "Solid")]));
        when(ui, s.glass && !plain, |ui| {
            row(ui, "Transparency", COLUMN, |ui| number(ui, "Transparency", &mut s.transparency, &Scale { unit: "%", ..Scale::new(TRANSPARENCIES, 1.0, 5.0) }))
        });
        row(ui, "Spectrograph Timeline", COLUMN, |ui| theme::segmented(ui, &mut s.spectrograph, &[(true, "Enabled"), (false, "Disabled")]));
        size(ui, "Start Screen Size", (&mut s.start_size, START_SIZES), [Some((&mut s.large_latest, "Large Latest Clips")), None]);
        row(ui, "Folders", COLUMN, |ui| {
            // or in a narrow window what is beside the colour would hang lower
            ui.spacing_mut().interact_size.y = ROW;
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = GAP;
                look::solid_swatch(ui, "Folder Colour", &mut s.folder_color, folder_art::USUAL);
                number(ui, "Folder Size", &mut s.folder_size, &Scale { unit: "%", ..Scale::new(FOLDER_SIZES, 1.0, 5.0) });
            })
        });
        let ticks_of_menu = [Some((&mut s.menu_follows, "Scale With Window")), Some((&mut s.menu_icons, "Show Icons"))];
        size(ui, "Menu Size", (&mut s.menu_size, MENU_SIZES), ticks_of_menu);
        ticks(ui, "Playback", [Some((&mut s.ambient, "Ambient Light")), Some((&mut s.hear_all, "All Audio Tracks"))]);

        ui.add_space(between);
        ticks(ui, "Clip Start", [Some((&mut s.exact_cut, "Exact Frame")), None]);
        row(ui, "Clip Format", COLUMN, |ui| format_combo(ui, &mut s.container, None));
        row(ui, "Clip Folder", COLUMN, |ui| {
            let folder = s.export_folder.as_ref().map_or("Same As Source".into(), |f| f.to_string_lossy());
            match folder_field(ui, "Clip Folder", &folder, s.export_folder.is_some()) {
                Some(FolderPressed::Choose) => action = Some(SettingsAction::Folder),
                Some(FolderPressed::Reset) => s.export_folder = None,
                None => {}
            }
        });

        ui.add_space(between);
        ticks(ui, "Interface", [Some((&mut s.recent, "Recent Clips")), Some((&mut s.movable_dialogs, "Movable Dialogs"))]);
        Foot::close(Aside::Buttons(&["Shortcuts", "Features", DEFAULT]))
    };
    let pressed = page_with(ui, SETTINGS, warning, &mut (), rows, None::<fn(&mut Ui, &mut ())>, corner);
    if wanted {
        return Some(SettingsAction::Update);
    }
    match pressed {
        Some(Pressed::Aside) => Some(SettingsAction::Shortcuts),
        Some(Pressed::Second) => Some(SettingsAction::Features),
        Some(Pressed::Third) => Some(SettingsAction::Default),
        Some(_) => Some(SettingsAction::Close),
        None => action,
    }
}

/// Says how far the newer version is, up to `end`. True when it was pressed. As wide whatever it says: it changes under the pointer.
fn update_button(ui: &mut Ui, id: Id, end: Pos2, stage: Option<&Stage>) -> bool {
    let opacity = ui.opacity();
    let come = motion::fade(ui.ctx(), id.with("come"), stage.is_some(), 0.2, 0.0);
    let Some(stage) = stage else { return false };
    let (says, share) = match stage {
        Stage::Out(version) => (format!("Update To {version}"), None),
        Stage::Loading(share) => (format!("Updating {}%", (share * 100.0) as u32), Some(*share)),
        Stage::Placing => ("Installing".into(), Some(1.0)),
        Stage::Placed => ("Restart".into(), None),
        Stage::Failed(_) => ("Update Failed".into(), None),
    };
    let width = ["Update To 0.0.0", "Updating 100%", "Update Failed", &says].map(|says| theme::button_width(ui, says, 0.0)).into_iter().fold(0.0, f32::max);
    let rect = Rect::from_min_size(pos2(end.x - width, end.y - 14.0), vec2(width, 28.0));
    ui.set_opacity(opacity * come);
    let pressed = match share {
        None => {
            let button = theme::button_at(ui, rect, id, &says, Fill::Quiet, true);
            let clicked = button.clicked();
            if let Stage::Failed(why) = stage {
                theme::tip(button, why, "");
            }
            clicked
        }
        // it fills up. Pressed with the keyboard, it keeps the focus for what comes after
        Some(share) => {
            let kept = ui.memory(|m| m.has_focus(id));
            let response = ui.interact(rect, id, if kept { Sense::focusable_noninteractive() } else { Sense::hover() });
            response.widget_info(|| WidgetInfo::labeled(Role::Button, false, &says));
            let done = rect.with_max_x(rect.left() + (rect.width() * share).round());
            ui.painter().rect_filled(rect, 6.0, theme::veil(6.0));
            ui.painter().with_clip_rect(done.intersect(ui.clip_rect())).rect_filled(rect, 6.0, theme::veil(12.0));
            let font = theme::text(13.0);
            let left = rect.center().x - theme::figures_width(ui.painter(), &says, &font) / 2.0;
            theme::figures(ui.painter(), pos2(left, rect.center().y), &says, &font, T1);
            theme::focus_ring(ui, &response, rect, 6.0);
            false
        }
    };
    ui.set_opacity(opacity);
    pressed
}

// Features

/// Which tools there are. True when it was closed.
pub fn features(ui: &mut Ui, with: &mut Features) -> bool {
    // there is no ffmpeg then
    let only = !with.has(Feature::Trim);
    let second = only.then_some(("Player Only · Run The Setup Again To Add The Others", "", T2));
    page(ui, "Features", second, |ui| {
        for (feature, name) in TOOLS {
            when(ui, !only || feature == Feature::Volume, |ui| {
                let mut on = with.has(feature);
                if theme::check(ui, &mut on, name).changed() {
                    with.set(feature, on);
                }
            });
        }
        Foot::close(Aside::Nothing)
    })
    .is_some()
}

// Deleting

/// These clips in the bin are to be deleted for good. `whole`: they are all that is in it. True: they are.
pub fn purge(ui: &mut Ui, all: &[Trashed], whole: bool) -> Option<bool> {
    let count = if let [_] = all { "Clip".to_owned() } else { format!("{} Clips", all.len()) };
    let title = if whole { format!("Empty {}", shell::BIN) } else { format!("Delete {count}") };
    let size = recoder::human_size(all.iter().map(|trashed| trashed.size).sum());
    let (what, more) = match all {
        [one] => (file_name(&one.file), format!(" · {size}")),
        _ if whole => (count, format!(" · {size}")),
        // the title says how many they are
        _ => (size, String::new()),
    };
    let pressed = page(ui, &title, Some((&what, &more, T2)), |_| {
        let foot = Foot::new("Delete", Outcome::new("This Can't Be Undone", if whole { "Other Files Stay" } else { "" }));
        Foot { destructive: true, hold: true, ..foot }
    });
    pressed.map(|pressed| pressed == Pressed::Bright)
}

// Leaving

/// The window was to close while `job` was running. True: close it all the same.
pub fn leaving(ui: &mut Ui, job: &str) -> Option<bool> {
    let pressed = page(ui, "Still Working", Some((job, "", T2)), |_| {
        let foot = Foot::close(Aside::Nothing);
        Foot { quiet: Some("Keep Open"), bright: "Stop And Close", hold: true, ..foot }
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
                ("Play Or Pause", &["Space", "K"]),
                ("Seek, Hold To Glide", &["←", "→"]),
                ("Start Or End", &["Ctrl+←", "Ctrl+→"]),
                ("Previous Or Next ×2", &["Ctrl+←", "Ctrl+→"]),
                ("Frame By Frame", &[",", "."]),
                ("Slower Or Faster", &["J", "L"]),
            ],
        ),
        ("Sound", &[("Volume", &["↑", "↓", "Wheel"]), ("Mute", &["M"]), ("Audio Track", &["A"])]),
        ("View", &[("Fullscreen", &["F", "F11", "Enter"]), ("Subtitles", &["S"]), ("Shortcuts", &["F1"]), ("Back", &["Esc"])]),
        (
            "Browse",
            &[("Move", &["Arrows", "WASD"]), ("Play", &["Enter"]), ("Select", &["Shift+Arrows"]), ("Select All", &["Ctrl+A"]), ("Search", &["Ctrl+F"])],
        ),
    ],
    &[
        (
            "Trim",
            &[
                ("Mark Start, Then End", &["T"]),
                ("Set Start Or End", &["I", "O"]),
                ("Go To Start Or End", &["Ctrl+←", "Ctrl+→"]),
                ("Cut", &["Enter"]),
                ("Cut And Copy", &["Ctrl+C"]),
                ("Export", &["E"]),
            ],
        ),
        (
            "Clip",
            &[
                ("Open", &["O", "Ctrl+O"]),
                ("Previous Or Next", &["Page Up", "Page Down"]),
                ("Newest", &["N"]),
                ("Copy File", &["Ctrl+C"]),
                ("Copy Frame", &["Ctrl+Shift+C"]),
                ("Export As GIF", &["G"]),
                ("Rename", &["F2"]),
                ("Favourite", &["B"]),
                (shell::RECYCLE, &["Delete"]),
                ("Restore", &["R"]),
                ("Undo", &["Ctrl+Z"]),
            ],
        ),
    ],
];

/// True when it was closed.
pub fn shortcuts(ui: &mut Ui, with: Features) -> bool {
    let trims = with.has(Feature::Trim);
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
            for (name, keys) in column.iter().filter(|(name, _)| trims || *name != "Trim") {
                if at.y > whole.top() {
                    at.y += 10.0;
                }
                ui.painter().text(at + vec2(0.0, 10.0), Align2::LEFT_CENTER, name, theme::strong(12.0), T2);
                at.y += 20.0;
                let there = |does: &str| match does {
                    "Copy Frame" => trims,
                    "Export As GIF" => with.has(Feature::Gif),
                    _ => true,
                };
                for (does, caps) in keys.iter().filter(|(does, _)| there(does)) {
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
    let caps: Vec<_> = caps.iter().map(|cap| crate::input::key_name(cap)).collect();
    ui.painter().text(rect.left_center(), Align2::LEFT_CENTER, does, theme::text(13.0), T1);
    let mut right = rect.right();
    for cap in caps.iter().rev() {
        let galley = ui.painter().layout_no_wrap(cap.to_string(), theme::text(12.0), T2);
        let width = (galley.size().x + 10.0).max(18.0).ceil();
        let key = Rect::from_min_size(pos2(right - width, rect.center().y - 9.0), vec2(width, 18.0));
        ui.painter().rect_filled(key, 4.0, theme::veil(10.0));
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
    use crate::cinema::Cinema;
    use crate::desktop::native_path;
    use crate::presets::Presets;
    use std::cell::{Cell, RefCell};
    use std::env::consts::EXE_SUFFIX;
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
            Some(dir) => Tools { ffmpeg: Some(dir.join(format!("ffmpeg{EXE_SUFFIX}"))), ffprobe: Some(dir.join(format!("ffprobe{EXE_SUFFIX}"))), source: recoder::ToolSource::System },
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
            let folder = std::env::temp_dir().join(format!("mvp-panels-{name}-{}", std::process::id()));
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
        let source = || native_path("C:\\Users\\someone\\Videos\\Radeon ReLive\\Counter-Strike 2").join(LONG);
        let export_folder = source().parent().map(Path::to_path_buf);
        let settings = || Settings { export_folder: export_folder.clone(), fit_height: Some(1000), fit_fps: Some(45), ..Settings::default() };
        let (encoders, tools) = (all_encoders(), no_tools());

        let (mut s, mut form) = (settings(), ExportForm::new(source(), 3601.18, 3617.18));
        look("Export", Room::new(window, Width::Usual, |ui| drop(export_options(ui, &mut form, known, &mut s, Some(&tools)))));
        for range in [None, Some((3601.18, 3617.18))] {
            let (mut s, mut form) = (settings(), ExportForm::gif(source(), range));
            look(if range.is_some() { "Export" } else { "Export As GIF" }, Room::new(window, Width::Usual, |ui| drop(export_options(ui, &mut form, known, &mut s, Some(&tools)))));
        }
        let (mut s, mut form) = (settings(), AfterExport::new(source(), source(), "12.4 MB".into(), &settings()));
        (form.recycle, form.recode) = (true, true);
        look("Finish Clip", Room::new(window, Width::Usual, |ui| drop(after_export(ui, &mut form, &mut s, Some(&encoders)))));
        let (mut s, mut form) = (settings(), RecodeForm::new(source()));
        look("Re-encode", Room::new(window, Width::Usual, |ui| drop(recode(ui, &mut form, known, &mut s, Some(&encoders), &tools))));
        let heard = "Game + Microphone + Voice chat + Soundboard and some more";
        let (mut s, mut form) = (settings(), FitForm::new(source(), Some(heard.into())).hearing(vec![0, 1]));
        look("Fit For Discord", Room::new(window, Width::Usual, |ui| drop(fit(ui, &mut form, known, &mut s, Some(&encoders)))));
        let (mut s, mut form) = (settings(), FitForm::new(PathBuf::new(), None).of_several(12));
        look("Fit For Discord", Room::new(window, Width::Usual, |ui| drop(fit(ui, &mut form, known, &mut s, Some(&encoders)))));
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
            look("CTT Upscale", Room::new(window, Width::Usual, |ui| drop(upscale(ui, &mut form, known, &mut s, Some(&encoders)))));
            // everything on, and a name being typed in
            let mut s = Settings { blur_preset: LONG.into(), ..settings() };
            let mut form = BlurForm::new(source(), 1.0, None, Presets::default(), &mut s).of(part);
            let c = &mut form.config;
            (c.pre_interpolate, c.deduplicate, c.timescale, c.filters, c.advanced, c.manual_svp) = (true, true, true, true, true, true);
            c.weighting = "1, 2, 3, 2, 1".into();
            form.name(None, "Mine");
            let broad = Room::open(window, Width::Broad, |ui| drop(blur(ui, &mut form, known, &mut s, Some(&encoders), None, None)));
            look("Blur", broad.rested());
        }
        for part in [None, part()] {
            let (mut s, mut form) = (settings(), VerticalForm::new(source(), 1.0).knowing(known).of(part));
            look("Vertical Crop", Room::new(window, form.width(), |ui| drop(vertical(ui, &mut form, known, &mut s, Some(&encoders), &mut Cinema::default()))));
        }
        let (mut form, mut chosen) = (LookForm::new(source(), 1.0, String::new()), crate::subtitles::Look { plate: true, ..Default::default() });
        look("Visual Options", Room::new(window, Width::Broad, |ui| _ = super::look(ui, &mut form, &mut chosen, &mut Cinema::default(), window)));
        let (mut s, piece) = (settings(), |range| Piece { source: source(), range, heard: None });
        let mut form = MergeForm::new(vec![piece(None), piece(Some((2.0, 9.5))), piece(None)], true);
        look("Merge", Room::new(window, Width::Wide, |ui| drop(merge(ui, &mut form, |_| known, &mut s, Some(&encoders)))));
        let names = ["Game", LONG, "Voice chat"].map(String::from).to_vec();
        let mut form = VolumeForm::new(source(), names, &[1.0, 0.4], &[0, 1]);
        look("Track Volume", Room::new(window, Width::Usual, |ui| drop(volume(ui, &mut form))));
        let list = uploads();
        look("Uploads", Room::new(window, Width::Wide, |ui| drop(shared(ui, &list, "abc", NOW))));
        let mut s = settings();
        for update in [None, Some(Stage::Out("10.10.10".into())), Some(Stage::Loading(0.42)), Some(Stage::Failed("Disk Full".into()))] {
            look("Settings", Room::new(window, Width::Usual, |ui| drop(super::settings(ui, &mut s, true, false, update.as_ref()))));
        }
        look("Shortcuts", Room::new(window, Width::Wide, |ui| {
            shortcuts(ui, Features::default());
        }));
        for mut with in [Features::default(), Features::player_only()] {
            look("Features", Room::new(window, Width::Usual, |ui| {
                super::features(ui, &mut with);
            }));
        }
        let mut form = RenameForm::new(&source());
        look("Rename", Room::new(window, Width::Usual, |ui| drop(rename(ui, &mut form))));
        let mut form = RenameForm::new_folder(&native_path("C:\\Clips"));
        look("New Folder", Room::new(window, Width::Usual, |ui| drop(rename(ui, &mut form))));
        look("Still Working", Room::new(window, Width::Usual, |ui| {
            leaving(ui, "Uploading to Catbox");
        }));
        let trashed = Trashed::at(&source(), Path::new("$R0.mp4"));
        for (title, count, whole) in [("Delete Clip".to_owned(), 1, false), ("Delete 1234 Clips".into(), 1234, false), (format!("Empty {}", shell::BIN), 1234, true)] {
            let all = vec![trashed.clone(); count];
            look(&title, Room::new(window, Width::Usual, |ui| {
                purge(ui, &all, whole);
            }));
        }
    }

    #[test]
    fn the_second_click_of_a_double_click_deletes_nothing() {
        let (all, answer) = (vec![Trashed::at(&native_path("C:\\v\\a.mp4"), Path::new("$R0.mp4"))], Cell::new(None));
        let at = Room::new(HIGH, Width::Usual, |ui| _ = purge(ui, &all, false)).find("Delete").rect.center();
        // the first one was on "Delete" in the menu, which lay there
        let mut room = Room::open(HIGH, Width::Usual, |ui| answer.set(purge(ui, &all, false).or(answer.get())));
        room.click_at(at);
        assert_eq!(answer.take(), None, "nobody has read the question yet");
    }

    #[test]
    fn what_cannot_be_undone_waits_until_it_can_have_been_read() {
        let (all, answer) = (vec![Trashed::at(&native_path("C:\\v\\a.mp4"), Path::new("$R0.mp4"))], Cell::new(None));
        type Question<'a> = Box<dyn Fn(&mut Ui) -> Option<bool> + 'a>;
        let mut form = AfterExport::new("a.mp4".into(), "b.mp4".into(), "12.4 MB".into(), &Settings::default());
        form.recycle = true;
        let (form, settings) = (RefCell::new(form), RefCell::new(Settings::default()));
        let questions: [(&str, Question); 3] = [
            ("Delete", Box::new(|ui| purge(ui, &all, false))),
            ("Stop And Close", Box::new(|ui| leaving(ui, "Uploading"))),
            ("Finish", Box::new(|ui| after_export(ui, &mut form.borrow_mut(), &mut settings.borrow_mut(), None).map(|_| true))),
        ];
        for (yes, ask) in &questions {
            let at = Room::new(HIGH, Width::Usual, |ui| _ = ask(ui)).find(yes).rect.center();
            let mut room = Room::open(HIGH, Width::Usual, |ui| answer.set(ask(ui).or(answer.get())));
            // whoever has set Windows to a slower double-click
            input::set_double_click(&room.ctx, 0.9);
            let button = |pressed| Event::PointerButton { pos: at, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
            room.frame(vec![Event::PointerMoved(at)], 0.6);
            room.frame(vec![button(true)], 0.02);
            room.frame(vec![button(false)], 0.02);
            // it begins too early, and ends when a yes would count
            room.frame(vec![button(true)], 0.2);
            room.frame(vec![], 0.3);
            room.frame(vec![button(false)], 0.02);
            // all of it at once, right after a frame that took long
            assert_eq!((answer.take(), room.closed), (None, false), "{yes}");
            room.frame(vec![button(true), button(false)], 0.02);
            assert_eq!(answer.take(), Some(true), "{yes}");
        }
    }

    #[test]
    fn a_click_that_waited_for_a_slow_frame_is_none() {
        let (all, answer) = (vec![Trashed::at(&native_path("C:\\v\\a.mp4"), Path::new("$R0.mp4"))], Cell::new(None));
        let at = Room::new(HIGH, Width::Usual, |ui| _ = purge(ui, &all, false)).find("Delete").rect.center();
        let mut room = Room::open(HIGH, Width::Usual, |ui| answer.set(purge(ui, &all, false).or(answer.get())));
        let button = |pressed| Event::PointerButton { pos: at, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        // the window has been busy for two seconds, and nobody has seen the question
        room.frame(vec![], 0.02);
        room.frame(vec![Event::PointerMoved(at), button(true), button(false)], 2.0);
        assert_eq!(answer.take(), None);
        room.click_at(at);
        assert_eq!(answer.take(), Some(true));
    }

    #[test]
    fn a_button_looks_the_same_before_it_takes_a_click() {
        let rect = Rect::from_min_size(pos2(20.0, 20.0), vec2(80.0, ROW));
        for (fill, over) in [(Fill::Quiet, false), (Fill::Quiet, true), (Fill::Light, false), (Fill::Light, true)] {
            let looks = [true, false].map(|read| {
                let ctx = Context::default();
                theme::install(&ctx);
                let pointer = if over { Event::PointerMoved(rect.center()) } else { Event::PointerGone };
                let frame = |n: u32| {
                    let screen_rect = Some(Rect::from_min_size(Pos2::ZERO, vec2(200.0, 100.0)));
                    let input = RawInput { screen_rect, time: Some(f64::from(n)), events: vec![pointer.clone()], focused: true, ..Default::default() };
                    let mut out = ctx.run_ui(input, |ui| _ = theme::answer_at(ui, rect, Id::unique("button"), "Delete", fill, true, read));
                    out.textures_delta.clear();
                    format!("{:?}", out.shapes)
                };
                (0..4).map(frame).next_back().unwrap()
            });
            assert!(looks[0].contains("Delete") && looks[0] == looks[1], "{looks:?}");
        }
    }

    #[test]
    fn deleting_for_good_takes_a_click() {
        let (all, answer) = (vec![Trashed::at(&native_path("C:\\v\\a.mp4"), Path::new("$R0.mp4")); 2], Cell::new(None));
        let mut room = Room::new(HIGH, Width::Usual, |ui| answer.set(purge(ui, &all, false).or(answer.get())));
        room.wait(0.3);
        for key in [Key::Enter, Key::Tab, Key::Enter] {
            room.press(key);
        }
        assert_eq!(answer.take(), Some(false), "the keyboard begins at Cancel");
        room.press(Key::Delete);
        assert_eq!(answer.take(), None);
        room.click("Delete");
        assert_eq!(answer.take(), Some(true));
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
                let foot = ["Cancel", "Close", "Close Menu", "Keep Open"].into_iter().find(|name| room.has(name)).unwrap();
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
                    let in_title = now.name.starts_with("Update ") && room.sheet.contains_rect(now.rect);
                    assert!(in_foot || in_view || in_title, "{dialog} at {window}: {now:?} above {foot} in {:?}", room.sheet);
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
                "Export" | "Export As GIF" | "Rename" => Some("File Name"),
                "New Folder" => Some("Name"),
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
                closed.set(shortcuts(ui, Features::default()) || closed.get());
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
        let (mut s, mut form, asked) = (Settings::default(), ExportForm::new(native_path("C:\\v\\a.mp4"), 1.0, 3.0), RefCell::new(None));
        let mut room = Room::new(HIGH, Width::Usual, |ui| {
            if let Some(action) = export_options(ui, &mut form, None, &mut s, None) {
                *asked.borrow_mut() = Some(action);
            }
        });
        let answer = || asked.borrow_mut().take();
        assert!(!room.find("Replace Original").on, "never remembered");
        room.write("ace");
        room.press(Key::Enter);
        let Some(ExportAction::Export { cut, replace: false }) = answer() else { panic!("no export") };
        assert_eq!(cut.target, native_path("C:\\v\\ace.mp4"));

        room.click("Replace Original");
        assert!(room.has(RECYCLES));
        room.press(Key::Enter);
        assert!(answer().is_none(), "Enter alone must not cost anyone the original");
        room.click("Export");
        assert!(matches!(answer(), Some(ExportAction::Export { replace: true, .. })));
    }

    #[test]
    fn whatever_makes_a_file_of_a_clip_can_replace_it_and_takes_a_click_then() {
        let (encoders, tools, said) = (all_encoders(), no_tools(), Cell::new(None));
        let source = || native_path("C:\\v\\a.mp4");
        for (window, part) in [HIGH, vec2(960.0, 540.0)].into_iter().flat_map(|window| [(window, None), (window, part(3.0, 9.0))]) {
            let check = |mut room: Room, bright: &str, name: &str, warning: &str| {
                assert!(room.nodes.iter().all(|n| n.role != Role::ScrollBar), "{bright} at {window} scrolls");
                if part.is_some() {
                    return assert!(!room.has(name), "a part of it can't stand in for all of it: {bright}");
                }
                assert!(!room.find(name).on, "never remembered: {bright}");
                let places = |room: &Room| (room.sheet, room.find(bright).rect, room.find(name).rect);
                let before = places(&room);
                room.press(Key::Enter);
                assert_eq!(said.take(), Some(false), "{bright}");
                room.click(name);
                assert!(room.nodes.iter().any(|n| n.name.ends_with(warning)), "{bright}: {:?}", room.nodes);
                assert_eq!(places(&room), before, "{bright} at {window}");
                room.press(Key::Enter);
                assert_eq!(said.take(), None, "Enter alone must not cost anyone the original: {bright}");
                room.click(bright);
                assert_eq!(said.take(), Some(true), "{bright}");
            };
            let (mut s, mut form) = (Settings::default(), RecodeForm::new(source()).of(part.clone()));
            let draw = |ui: &mut Ui| match recode(ui, &mut form, facts(), &mut s, Some(&encoders), &tools) {
                Some(RecodeAction::Convert { replace }) => said.set(Some(replace)),
                _ => {}
            };
            check(Room::new(window, Width::Usual, draw), "Re-encode", REPLACE, RECYCLES);
            let (mut s, mut form) = (Settings::default(), UpscaleForm::new(source()).of(part.clone()));
            let draw = |ui: &mut Ui| match upscale(ui, &mut form, facts(), &mut s, Some(&encoders)) {
                Some(UpscaleAction::Upscale { replace }) => said.set(Some(replace)),
                _ => {}
            };
            check(Room::new(window, Width::Usual, draw), "Upscale", REPLACE, RECYCLES);
            let (mut s, mut form) = (Settings::default(), VerticalForm::new(source(), 1.0).knowing(facts()).of(part.clone()));
            let width = form.width();
            let draw = |ui: &mut Ui| match vertical(ui, &mut form, facts(), &mut s, Some(&encoders), &mut Cinema::default()) {
                Some(VerticalAction::Crop { replace }) => said.set(Some(replace)),
                _ => {}
            };
            check(Room::new(window, width, draw), "Crop", REPLACE, RECYCLES);
            // which has room for one track only
            let one = recording(|info| info.audio.truncate(1));
            let texts = [(1, REPLACE, RECYCLES, RECYCLES_TRACKS), (3, REPLACE_ALL, RECYCLES_ALL, RECYCLES_TRACKS_ALL)];
            for (several, name, warning, lost) in texts {
                for (known, warning) in [(Some(&one), warning), (facts(), lost)] {
                    let (mut s, mut form) = (Settings::default(), FitForm::new(source(), None).of(part.clone()).of_several(several));
                    let draw = |ui: &mut Ui| match fit(ui, &mut form, known, &mut s, Some(&encoders)) {
                        Some(FitChoice::Fit { replace, .. }) => said.set(Some(replace)),
                        _ => {}
                    };
                    check(Room::new(window, Width::Usual, draw), "Fit", name, warning);
                }
            }
        }
    }

    #[test]
    fn of_several_clips_any_may_have_tracks_to_lose() {
        // what is known here is about the longest of them
        let one = recording(|info| info.audio.truncate(1));
        let (mut s, mut form) = (Settings::default(), FitForm::new(PathBuf::new(), None).of_several(3));
        form.loses_tracks = true;
        let mut room = Room::new(HIGH, Width::Usual, |ui| _ = fit(ui, &mut form, Some(&one), &mut s, None));
        room.click(REPLACE_ALL);
        assert!(room.nodes.iter().any(|n| n.name.ends_with(RECYCLES_TRACKS_ALL)), "{:?}", room.nodes);
    }

    #[test]
    fn tracks_stay_apart_or_not_where_there_are_several() {
        let one = recording(|info| info.audio.truncate(1));
        let film = recording(|info| info.audio.iter_mut().zip(["eng", "deu"]).for_each(|(track, language)| track.language = language.into()));
        let (settings, known) = (RefCell::new(Settings::default()), Cell::new(None));
        let form = RefCell::new(VerticalForm::new("a.mp4".into(), 1.0));
        let mut room = Room::new(HIGH, Width::Picture(4), |ui| _ = vertical(ui, &mut form.borrow_mut(), known.get(), &mut settings.borrow_mut(), None, &mut Cinema::default()));
        for (what, rows) in [(None, 3), (Some(&one), 3), (Some(&film), 3), (facts(), 4)] {
            known.set(what);
            room.wait(0.1);
            assert_eq!((room.has("Separate Tracks"), form.borrow().width()), (rows == 4, Width::Picture(rows)));
        }
        assert!(room.find("Separate Tracks").on && !room.find("One Track").on);
        room.click("One Track");
        assert!(!settings.borrow().separate_tracks && room.find("One Track").on);
        // what was known stays while the file is read again
        known.set(None);
        room.wait(0.1);
        assert!(room.has("One Track") && VerticalForm::new("a.mp4".into(), 1.0).knowing(facts()).width() == Width::Picture(4));
        drop(room);
        // one of them will do, and the choice is the same one
        for (last, there) in [(&one, false), (&film, false), (facts().unwrap(), true)] {
            let mut form = MergeForm::new(["a.mp4", "b.mp4"].map(|name| PathBuf::from(name).into()).to_vec(), false);
            let known = |file: &Path| Some(if file == Path::new("a.mp4") { &one } else { last });
            let room = Room::new(HIGH, Width::Wide, |ui| _ = merge(ui, &mut form, known, &mut settings.borrow_mut(), None));
            assert_eq!(room.has("Separate Tracks"), there);
            assert!(!there || room.find("One Track").on, "remembered");
        }
    }

    #[test]
    fn nothing_takes_the_place_of_a_clip_that_fits() {
        let small = recording(|i| (i.size, _) = (9 * MB, i.audio.truncate(1)));
        let (known, copied) = (Cell::new(None), Cell::new(false));
        let (mut s, mut form) = (Settings::default(), FitForm::new(native_path("C:\\v\\a.mp4"), None));
        let mut room = Room::new(HIGH, Width::Usual, |ui| copied.set(matches!(fit(ui, &mut form, known.get(), &mut s, None), Some(FitChoice::CopyOriginal)) || copied.get()));
        room.click(REPLACE);
        assert!(room.find(REPLACE).on);
        known.set(Some(&small));
        room.wait(0.2);
        let output = room.find(REPLACE);
        assert!(!output.on && !output.usable && room.has("Already Fits"), "{:?}", room.nodes);
        room.press(Key::Enter);
        assert!(copied.get(), "it costs nobody anything");
        drop(room);
        // of several each is asked for by itself
        let (mut s, mut form) = (Settings::default(), FitForm::new(PathBuf::new(), None).of_several(3));
        assert!(Room::new(HIGH, Width::Usual, |ui| drop(fit(ui, &mut form, Some(&small), &mut s, None))).find(REPLACE_ALL).usable);
    }

    #[test]
    fn a_refused_enter_leaves_the_cursor_in_the_field() {
        let (mut s, mut form, asked) = (Settings::default(), ExportForm::new(native_path("C:\\v\\a.mp4"), 1.0, 3.0), Cell::new(false));
        let mut room = Room::new(HIGH, Width::Usual, |ui| {
            asked.set(export_options(ui, &mut form, None, &mut s, None).is_some() || asked.get());
        });
        room.write("what?");
        assert!(room.nodes.iter().any(|n| n.name.starts_with("Invalid Name")));
        room.press(Key::Enter);
        assert!(!asked.get());
        assert_eq!(room.focused().unwrap().name, "File Name");
        room.press(Key::Backspace);
        room.press(Key::Enter);
        assert!(asked.get());
    }

    #[test]
    fn a_list_is_worked_by_the_keys_alone() {
        let (mut s, mut form, asked) = (Settings::default(), ExportForm::new(native_path("C:\\v\\a.mp4"), 1.0, 3.0), Cell::new(false));
        let mut room = Room::new(HIGH, Width::Usual, |ui| {
            asked.set(export_options(ui, &mut form, None, &mut s, None).is_some() || asked.get());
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
        let answers = [recording(|_| {}), recording(|i| i.size = 9 * MB), recording(|i| i.duration = 5400.0), Err("FFmpeg Not Found".into())];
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
            for (range, gif) in [(None, true), (Some((1.0, 3.0)), true), (Some((1.0, 3.0)), false)] {
                let (mut s, mut form) = (settings(), if gif { ExportForm::gif(source.clone(), range) } else { ExportForm::new(source.clone(), 1.0, 3.0) });
                compare(Room::new(window, Width::Usual, |ui| drop(export_options(ui, &mut form, known.get(), &mut s, Some(&tools)))));
            }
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
            compare(Room::new(window, Width::Broad, |ui| drop(blur(ui, &mut form, known.get(), &mut s, Some(&encoders), None, None))));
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
            (recording(|i| (small(i), i.audio.truncate(1)).1), 20, "Already Fits", "go"),
            (recording(small), 20, "1440p · 60 FPS, Original Quality", "go"),
            (recording(|i| (small(i), i.duration = 0.0).1), 20, "1440p · 60 FPS, Original Quality", "go"),
            (recording(|i| i.duration = 0.0), 20, "Length Unknown", "no"),
            (recording(long(40.0)), 20, "Too Long, Trim To 9 Min Or Choose 100 MB", "no"),
            (recording(long(120.0)), 100, "Too Long, Trim To 48 Min", "no"),
            (recording(|i| i.video = None), 20, "No Picture", "no"),
        ] {
            let mut s = Settings { fit_mb: mb, ..Settings::default() };
            let mut form = FitForm::new(native_path("C:\\v\\a.mp4"), None);
            let room = Room::new(HIGH, Width::Usual, |ui| drop(fit(ui, &mut form, Some(&facts), &mut s, None)));
            assert_eq!(promise(&room, &["Fit", "Copy File"]), (says.into(), can));
        }
    }

    #[test]
    fn a_clip_too_long_for_1080p_says_how_long_it_may_be() {
        for (mb, fps, fast) in [(20, None, false), (20, Some(60), false), (50, None, true), (100, Some(30), false)] {
            let prefs = FitPrefs { fps, fast, ..FitPrefs::default() };
            let clip = recording(|i| (i.size, i.duration) = (2000 * MB, 400.0)).unwrap().fit;
            let said = up_to(&clip, mb * MB, prefs).unwrap();
            let words: Vec<&str> = said.strip_prefix(" · 1080p Up To ").unwrap().split(' ').collect();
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
            let mut form = AfterExport::new(native_path("C:\\v\\a.mp4"), file.into(), "1 MB".into(), s);
            let ticked = (form.recycle, form.recode);
            let mut room = Room::new(HIGH, Width::Usual, |ui| drop(after_export(ui, &mut form, s, None)));
            clicks.iter().for_each(|name| room.click(name));
            ticked
        };
        assert_eq!(finish(&mut s, &[TO_BIN, "Cancel"], "C:\\v\\b.mp4"), (false, false));
        assert_eq!(finish(&mut s, &[TO_BIN, "Re-encode", "Finish"], "C:\\v\\b.mp4"), (false, false));
        // just the sound can't be re-encoded, which says nothing about the next clip
        assert_eq!(finish(&mut s, &[TO_BIN, TO_BIN, "Finish"], "C:\\v\\b.m4a"), (true, false));
        assert_eq!(finish(&mut s, &[TO_BIN, "Finish"], "C:\\v\\b.mp4"), (true, true));
        assert_eq!(finish(&mut s, &[], "C:\\v\\b.mp4"), (false, true));
    }

    #[test]
    fn sharing_says_how_it_will_look_in_discord() {
        let of_size = |mb: u64| move |i: &mut MediaInfo| i.size = mb * MB;
        let one_track = |i: &mut MediaInfo| (i.size, i.audio) = (9 * MB, i.audio[..1].to_vec());
        let film = |i: &mut MediaInfo| (i.size, i.duration) = (1500 * MB, 10_000.0);
        for (facts, shrink, says, can) in [
            (recording(one_track), true, "Public Link, Plays In Discord", "go"),
            (recording(of_size(9)), true, "Public Link, Original Quality", "go"),
            (recording(of_size(9)), false, "Public Link, Plays Only The First Audio Track", "go"),
            (recording(of_size(148)), true, "Public Link, 1440p · Sharp", "go"),
            (recording(of_size(148)), false, "Public Link, Over 100 MB: No Player In Discord", "go"),
            (recording(of_size(300)), false, "Too Big For Catbox, Shrink It Or Use Litterbox", "no"),
            (recording(film), true, "Too Long To Shrink, Trim To 48 Min", "no"),
            (recording(film), false, "Too Big For Catbox, Trim It First", "no"),
            (recording(|i| i.duration = 0.0), true, "Can't Shrink, Length Unknown", "no"),
            (recording(|i| (i.size, i.video) = (9 * MB, None)), true, "Public Link", "go"),
        ] {
            let mut s = Settings { share_fit_first: shrink, ..Settings::default() };
            let mut form = ShareForm::new(native_path("C:\\v\\a.mp4"), &s);
            let room = Room::new(HIGH, Width::Usual, |ui| drop(share(ui, &mut form, Some(&facts), &mut s)));
            assert_eq!(promise(&room, &["Upload"]), (says.into(), can));
        }
    }

    #[test]
    fn a_number_of_ones_own_is_typed_right_away() {
        let (mut s, mut form) = (Settings::default(), FitForm::new(native_path("C:\\v\\a.mp4"), None));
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
        assert!(matches!(last.take(), Some(FitChoice::Fit { target_bytes: 20_000_000, prefs: FitPrefs { height: Some(998), .. }, replace: false })));

        room.click("Custom resolution");
        (0..4).for_each(|_| room.press(Key::Backspace));
        room.write("99");
        assert!(room.nodes.iter().any(|n| n.name.starts_with("Out Of Range")));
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
        assert!(room.has("Catbox · 5.0 MB · Yesterday") && room.has("Litterbox · 5.0 MB · Expired"));
        room.click("Copy Link");
        assert!(matches!(last.take(), Some(SharedChoice::Copy(url)) if url.ends_with("a.mp4")));
        assert!(room.has("Copied") && !room.has("Copy Link"));
        room.wait(2.0);
        assert!(room.has("Copy Link"));

        let place = room.find("Delete").rect;
        room.click("Delete");
        assert!(last.take().is_none(), "it couldn't be taken back");
        assert_eq!(room.find("Confirm").rect, place);
        room.wait(3.0);
        assert!(!room.has("Confirm"));
        // a slow double-click is one, too
        room.click_at(place.center());
        room.click_at(place.center());
        assert!(last.take().is_none() && room.has("Confirm"));
        room.wait(0.1);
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
        let dir = std::env::temp_dir().join(format!("mvp-rename-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // only for Windows are these the same
        const TAKEN: &str = if cfg!(windows) { "taken" } else { "Taken" };
        for name in ["Ace.MP4", "Taken.MP4"] {
            std::fs::write(dir.join(name), "x").unwrap();
        }
        let mut form = RenameForm::new(&dir.join("Ace.MP4"));
        for (name, file) in [("Clutch 1.5k", "Clutch 1.5k.MP4"), ("Clutch.mp4", "Clutch.MP4")] {
            form.name = name.into();
            assert_eq!(form.target(), dir.join(file));
        }
        for (name, taken) in [("Ace", false), ("ace", false), (TAKEN, true), ("Free", false)] {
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
        std::fs::create_dir_all(dir.join("New Folder")).unwrap();
        let mut form = RenameForm::folder(&dir.join("Season 1.5"));
        assert_eq!((form.name.as_str(), form.target()), ("Season 1.5", dir.join("Season 1.5")));
        form.name = if cfg!(windows) { "new folder" } else { "New Folder" }.into();
        assert_eq!(form.problem(), Some(("Name Taken", "")));
        // nobody is made to change a name that another system has allowed, but once it is changed, it must be right
        let mut form = RenameForm::new(&dir.join("Ace 12:30.mp4"));
        assert_eq!((form.problem(), form.target()), (None, dir.join("Ace 12:30.mp4")));
        form.name.push('?');
        assert_eq!(form.problem().map(|p| p.0), Some("Invalid Name"));
        assert_eq!(RenameForm::new_folder(&dir).target(), dir.join("New Folder (2)"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_clip_always_gets_an_extension_and_never_two() {
        let (mut form, settings) = (ExportForm::new(native_path("C:\\v\\a.mp4"), 1.0, 3.0), Settings::default());
        for (typed, name) in [("ace", "ace.mkv"), ("clutch 1.5k", "clutch 1.5k.mkv"), ("clip.", "clip.mkv"), (" clip.MP4 ", "clip.mkv"), ("ü", "ü.mkv")] {
            form.name = typed.into();
            assert_eq!(name_problem(&form.name), None, "{typed}");
            assert_eq!(form.target(".mkv", &settings), native_path("C:\\v").join(name));
        }
        for typed in ["", "  ", "...", "a/b", "a:b", "what?", "a\tb"] {
            form.name = typed.into();
            assert!(name_problem(&form.name).is_some(), "{typed}");
        }
        form.name = "ü".repeat(300);
        assert_eq!(form.target(".mkv", &settings).file_stem().unwrap().to_string_lossy().chars().count(), if cfg!(windows) { LONGEST } else { LONGEST / "ü".len() });
    }

    #[test]
    fn a_long_name_leaves_room_for_the_times() {
        let form = ExportForm::new(PathBuf::from("😀".repeat(120) + ".mp4"), 1.0, 3.0);
        assert!(form.name.encode_utf16().count() <= LONGEST && form.name.ends_with("00.00.01.000-00.00.03.000"), "{}", form.name);
        assert_eq!(ExportForm::new(native_path("C:\\v\\a.b.mp4"), 1.0, 3.0).name, "a.b-00.00.01.000-00.00.03.000");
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
            // for Windows that is the clip itself, whatever the capitals
            if cfg!(windows) { ("Film", Container::Same, "Film (2).mp4") } else { ("film", Container::Same, "film (2).mp4") },
        ] {
            let mut s = Settings { container, ..Settings::default() };
            let (mut form, asked) = (ExportForm::new(film_.clone(), 1.0, 2.0), RefCell::new(None));
            let mut room = Room::new(HIGH, Width::Usual, |ui| {
                if let Some(ExportAction::Export { cut, .. }) = export_options(ui, &mut form, known.as_ref(), &mut s, Some(&tools)) {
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
    fn a_gif_offers_what_the_clip_has_and_remembers_what_was_picked() {
        let of = |width: u32, height: u32, fps: f64| recording(|i| i.video.iter_mut().for_each(|v| (v.width, v.height, v.fps) = (width, height, fps)));
        let tools = no_tools();
        let heights = ["1080p", "720p", "480p", "360p", "240p"];
        let rates = ["30 FPS", "25 FPS", "20 FPS", "15 FPS", "10 FPS"];
        for (facts, auto, listed, shape) in [
            (of(2560, 1440, 60.0), ["480p", "20 FPS"], [5, 5], "854 × 480 · 20 FPS"),
            (of(1080, 1920, 30_000.0 / 1001.0), ["480p", "20 FPS"], [5, 5], "480 × 854 · 20 FPS"),
            (of(852, 480, 24.0), ["480p", "20 FPS"], [3, 3], "852 × 480 · 20 FPS"),
            (of(320, 180, 12.0), ["180p", "12 FPS"], [0, 1], "320 × 180 · 12 FPS"),
        ] {
            // what was picked for a larger clip counts as Auto here
            let saved = Settings { gif_height: (listed[0] < 5).then_some(1080), gif_fps: (listed[1] < 5).then_some(30), ..Settings::default() };
            let (mut s, mut form) = (saved.clone(), ExportForm::gif(native_path("C:\\v\\a.mp4"), None));
            let mut room = Room::new(HIGH, Width::Usual, |ui| drop(export_options(ui, &mut form, Some(&facts), &mut s, Some(&tools))));
            for ((row, all), (auto, count)) in [("Resolution", heights), ("Frame Rate", rates)].into_iter().zip(auto.into_iter().zip(listed)) {
                room.click(&format!("{row}: Auto, {auto}"));
                let there: Vec<&str> = all.into_iter().filter(|name| room.has(name)).collect();
                assert_eq!(there, all[all.len() - count..], "{shape}");
                room.press(Key::Escape);
                room.wait(0.2);
            }
            // that is found out beside, and may take a moment
            let (since, unknown) = (std::time::Instant::now(), |room: &Room| room.nodes.iter().any(|n| n.name.contains("Size Unknown")));
            while !unknown(&room) && since.elapsed() < Duration::from_secs(30) {
                std::thread::sleep(Duration::from_millis(20));
                room.frame(vec![], 0.02);
            }
            assert!(unknown(&room) && room.find("Export").usable, "nothing to measure with: {:?}", room.nodes);
            drop(room);
            assert!(s == saved);
        }
        let (mut s, mut form, known) = (Settings::default(), ExportForm::gif(native_path("C:\\v\\a.mp4"), None), Cell::new(None));
        let asked = RefCell::new(None);
        let mut room = Room::new(HIGH, Width::Usual, |ui| {
            if let Some(action) = export_options(ui, &mut form, known.get(), &mut s, Some(&tools)) {
                *asked.borrow_mut() = Some(action);
            }
        });
        // before anything is known about the clip there is everything
        room.click("Resolution: Auto");
        room.click("720p");
        known.set(facts());
        room.wait(0.2);
        room.click("Frame Rate: Auto, 20 FPS");
        room.click("10 FPS");
        assert!(room.find("Medium").on, "what suits most clips");
        room.click("High");
        assert!(room.has("Resolution: 720p") && room.has("Frame Rate: 10 FPS") && room.find("High").on, "{:?}", room.nodes);
        room.ctx.memory_mut(|m| m.focused().into_iter().for_each(|f| m.surrender_focus(f)));
        room.press(Key::Enter);
        assert!(matches!(asked.take(), Some(ExportAction::Gif { range: None, target }) if target == native_path("C:\\v\\a.gif")), "it costs nobody anything");
        drop(room);
        assert_eq!(gif_prefs(&s), GifPrefs { quality: recoder::GifQuality::High, height: Some(720), fps: Some(10) });
        let mut form = ExportForm::gif(native_path("C:\\v\\a.mp4"), None);
        let endless = recording(|i| i.duration = 0.0);
        assert_eq!(promise(&Room::new(HIGH, Width::Usual, |ui| drop(export_options(ui, &mut form, Some(&endless), &mut s, Some(&tools)))), &["Export"]), ("Length Unknown".into(), "no"));
        let sound = recording(|i| i.video = None);
        assert_eq!(promise(&Room::new(HIGH, Width::Usual, |ui| drop(export_options(ui, &mut form, Some(&sound), &mut s, Some(&tools)))), &["Export"]), ("No Picture".into(), "no"));
        // of a stretch of that there is the sound, whatever was asked for
        let mut form = ExportForm::gif(native_path("C:\\v\\a.mp4"), Some((1.0, 3.0)));
        let room = Room::new(HIGH, Width::Usual, |ui| drop(export_options(ui, &mut form, Some(&sound), &mut s, Some(&tools))));
        assert!(room.find("Audio Only").on && !room.find("GIF").usable && !room.has("Resolution: 720p"), "{:?}", room.nodes);
    }

    #[test]
    fn a_selection_can_be_exported_as_a_gif() {
        let (tools, known, asked) = (no_tools(), recording(|_| {}), RefCell::new(None));
        let source = || native_path("C:\\v\\a.mp4");
        let (mut s, mut form) = (Settings { container: Container::Mkv, ..Settings::default() }, ExportForm::new(source(), 1.0, 3.0));
        let mut room = Room::new(HIGH, Width::Usual, |ui| {
            if let Some(action) = export_options(ui, &mut form, Some(&known), &mut s, Some(&tools)) {
                *asked.borrow_mut() = Some(action);
            }
        });
        let foot = room.find("Export").rect;
        room.write("ace");
        assert!(room.has("Format: MKV") && !room.has("Quality") && !room.has("Resolution: Auto, 480p"));
        room.click("GIF");
        room.wait(0.2);
        assert!(["Low", "Medium", "High"].iter().all(|quality| room.has(quality)) && room.has("Resolution: Auto, 480p") && room.has("Frame Rate: Auto, 20 FPS"), "{:?}", room.nodes);
        assert!(!room.has("Format: MKV") && !room.has("Exact Frame"));
        assert!(!room.find("Replace Original").usable && room.find("Export").rect == foot, "it isn't a video, and nothing jumps");
        room.click("Export");
        let answer = asked.borrow_mut().take();
        assert!(matches!(&answer, Some(ExportAction::Gif { range: Some((1.0, 3.0)), target }) if *target == native_path("C:\\v\\ace.gif")));
        // the sound alone is no GIF, and a video is one again
        room.click("Audio Only");
        assert!(!room.has("Resolution: Auto, 480p"));
        room.click("Video");
        room.wait(0.2);
        assert!(room.has("Format: MKV") && room.has("Exact Frame") && room.find("Replace Original").usable);
        // without the tool, or ffmpeg, there is none, even where it is asked for
        let without = Settings { features: Features::parse("gif"), ..Settings::default() };
        for (mut s, tools) in [(without, Some(&tools)), (Settings::default(), None)] {
            let mut form = ExportForm::gif(source(), Some((1.0, 3.0)));
            let room = Room::new(HIGH, Width::Usual, |ui| drop(export_options(ui, &mut form, Some(&known), &mut s, tools)));
            assert!(room.has("Format: Same As Source, MP4") && room.find("Video").on && !room.has("GIF"));
        }
    }

    #[test]
    fn all_of_a_clip_can_only_be_a_gif() {
        let (tools, known) = (no_tools(), recording(|_| {}));
        for (name, field) in [("a.b.mp4", "a.b"), ("ace.gif", "ace"), ("Screen 12:30.mp4", "Screen 12-30")] {
            let form = ExportForm::gif(PathBuf::from(name), None);
            assert_eq!((form.name.as_str(), name_problem(&form.name)), (field, None));
        }
        let (mut s, mut form) = (Settings::default(), ExportForm::gif(native_path("C:\\v\\a.mp4"), None));
        let room = Room::new(HIGH, Width::Usual, |ui| drop(export_options(ui, &mut form, Some(&known), &mut s, Some(&tools))));
        assert!(room.has("Export As GIF") && room.has("a.mp4 · 141.1 MB · 24.0 s"), "{:?}", room.nodes);
        assert!(["Video", "Audio Only", "Replace Original", "Exact Frame"].iter().all(|other| !room.has(other)) && room.has("Quality"));
    }

    #[test]
    fn a_low_window_shows_the_first_rows_and_then_what_is_typed() {
        let (tools, known, up) = (no_tools(), recording(|_| {}), Cell::new(true));
        let fresh = || ExportForm::gif(native_path("C:\\v\\a.mp4"), Some((1.0, 3.0)));
        let (mut s, form) = (Settings::default(), RefCell::new(fresh()));
        let mut room = Room::new(vec2(640.0, 360.0), Width::Usual, |ui| {
            if up.get() {
                drop(export_options(ui, &mut form.borrow_mut(), Some(&known), &mut s, Some(&tools)));
            }
        });
        let seen = |room: &Room, name: &str| {
            let at = room.find(name).rect;
            at.top() >= room.sheet.top() + 84.0 && at.bottom() <= room.find("Cancel").rect.top()
        };
        // egui knows how large it gets from the second time on
        for time in ["first", "second", "third"] {
            assert!(seen(&room, "Video") && seen(&room, "Medium") && !seen(&room, "File Name"), "the {time} time");
            assert_eq!(room.focused().unwrap().name, "File Name");
            room.write("ace");
            room.wait(0.2);
            assert!(seen(&room, "File Name") && form.borrow().name == "ace", "the {time} time");
            up.set(false);
            room.wait(0.2);
            *form.borrow_mut() = fresh();
            up.set(true);
            room.wait(0.5);
        }
    }

    #[test]
    fn a_first_idea_of_a_size_is_told_before_the_size() {
        let (ctx, (go, wait)) = (Context::default(), mpsc::channel::<()>());
        let (mut estimate, mut wait) = (SizeEstimate::<u8>::default(), Some(wait));
        let mut ask = |estimate: &mut SizeEstimate<u8>| {
            let begin = || {
                let wait = wait.take().expect("it is only begun once");
                move |_: &Canceller, rough: &mut dyn FnMut(u64)| {
                    rough(5);
                    wait.recv().map(|()| 7).map_err(|e| e.to_string())
                }
            };
            std::thread::sleep(Duration::from_millis(5));
            estimate.of(&ctx, 1, 0.0, begin).cloned()
        };
        let mut until = |last| {
            for _ in 0..2000 {
                let size = ask(&mut estimate);
                if estimate.last() == Some(last) {
                    return size;
                }
            }
            panic!("{last} hasn't been told in ten seconds");
        };
        assert_eq!(until(5), None, "it isn't the size yet");
        go.send(()).unwrap();
        assert_eq!(until(7), Some(Ok(7)));
    }

    #[test]
    fn the_size_of_a_gif_stays_in_sight_while_another_is_measured() {
        let Some(tools) = tools() else { return };
        let folder = Folder::new("gif");
        let file = folder.0.join("film.mp4");
        film(&tools, &file);
        let known = Some(Facts::read(&tools, &file, &Canceller::default()));
        let (mut s, mut form) = (Settings::default(), ExportForm::gif(file.clone(), None));
        let mut room = Room::open(HIGH, Width::Usual, |ui| drop(export_options(ui, &mut form, known.as_ref(), &mut s, Some(&tools))));
        let said = |room: &Room, shape: &str| {
            let line = room.nodes.iter().find(|n| n.role == Role::Label && n.name.ends_with(shape)).unwrap_or_else(|| panic!("no {shape} in {:?}", room.nodes));
            line.name.strip_suffix(shape).unwrap().trim_end_matches(", ").to_owned()
        };
        room.frame(vec![], 0.02);
        assert_eq!(said(&room, "320 × 180 · 20 FPS"), "", "the size takes a moment, its shape doesn't");
        let until = |room: &mut Room, shape: &str, before: &str| {
            let since = std::time::Instant::now();
            while said(room, shape) == before {
                assert!(since.elapsed() < Duration::from_secs(60), "{:?}", room.nodes);
                std::thread::sleep(Duration::from_millis(20));
                room.frame(vec![], 0.02);
            }
            said(room, shape)
        };
        let first = until(&mut room, "320 × 180 · 20 FPS", "");
        assert!(first.starts_with('~') && first.ends_with("B"), "{first}");
        room.click("Frame Rate: Auto, 20 FPS");
        room.click("10 FPS");
        let second = until(&mut room, "320 × 180 · 10 FPS", &first);
        assert!(second.starts_with('~') && second != first);
        // what is known already is there at once
        room.click("Frame Rate: 10 FPS");
        room.click("Auto");
        assert_eq!(said(&room, "320 × 180 · 20 FPS"), first);
        room.click("Frame Rate: Auto, 20 FPS");
        room.click("15 FPS");
        assert_ne!(said(&room, "320 × 180 · 15 FPS"), "", "the one before stays until the new one is there");
        // whoever closes it can move the clip
        drop(room);
        drop(form);
        std::thread::sleep(Duration::from_millis(500));
        std::fs::rename(&file, folder.0.join("other.mp4")).unwrap();
    }

    #[test]
    fn clips_are_put_in_order_before_they_are_merged() {
        let settings = RefCell::new(Settings::default());
        let form = RefCell::new(MergeForm::new(["a", "b", "c"].map(|name| native_path("C:\\v").join(format!("{name}.mp4")).into()).to_vec(), true));
        assert_eq!(form.borrow().target(), native_path("C:\\v\\a - Merged.mp4"));
        let order = || form.borrow().pieces().iter().map(|p| p.source.file_stem().unwrap().to_string_lossy().into_owned()).collect::<String>();
        let asked = RefCell::new(None);
        let mut room = Room::new(HIGH, Width::Wide, |ui| {
            let answer = merge(ui, &mut form.borrow_mut(), |_| facts(), &mut settings.borrow_mut(), None);
            *asked.borrow_mut() = answer.or(asked.take());
        });
        assert!(room.has("3 Clips") && room.has("1 min 12 s · 2560 × 1440, 60 FPS"), "{:?}", room.nodes);
        let button = |room: &Room, name: &str, n: usize| {
            let mut all: Vec<Pos2> = room.controls().iter().filter(|c| c.name == name).map(|c| c.rect.center()).collect();
            all.sort_by(|a, b| a.y.total_cmp(&b.y));
            all[n]
        };
        // the first can't go up, so the first of these is the one of the second clip
        let at = button(&room, "Move Up", 0);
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
        assert!(room.has("Add Another Clip") && !room.find("Merge").usable, "{:?}", room.nodes);
    }

    #[test]
    fn a_clip_that_cannot_be_read_is_named() {
        let (mut settings, mut form) = (Settings::default(), MergeForm::new(["a", "gone"].map(|name| PathBuf::from(format!("{name}.mp4")).into()).to_vec(), false));
        let gone = Err("File Not Found".to_string());
        let known = |file: &Path| if file == Path::new("gone.mp4") { Some(&gone) } else { facts() };
        let room = Room::new(HIGH, Width::Wide, |ui| drop(merge(ui, &mut form, known, &mut settings, None)));
        assert!(room.has("Can't Read File, gone.mp4") && !room.find("Merge").usable, "{:?}", room.nodes);
    }

    #[test]
    fn the_frame_goes_where_it_is_pulled() {
        let (settings, form) = (RefCell::new(Settings::default()), RefCell::new(VerticalForm::new(native_path("C:\\v\\a.mp4"), 1.0)));
        let mut room = Room::new(HIGH, Width::Picture(4), |ui| drop(vertical(ui, &mut form.borrow_mut(), facts(), &mut settings.borrow_mut(), None, &mut Cinema::default())));
        assert!(room.has("1080 × 1920 · 60 FPS, From 810 × 1440"), "{:?}", room.nodes);
        let place = room.find("Frame").rect;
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
        assert_eq!(form.borrow().target(), native_path("C:\\v\\a - Vertical.mp4"));
    }

    #[test]
    fn the_picture_is_as_large_as_the_window_allows() {
        for window in [vec2(960.0, 540.0), vec2(1280.0, 720.0), vec2(1600.0, 900.0), vec2(2560.0, 1440.0)] {
            let one = recording(|info| info.audio.truncate(1));
            for (known, part, around) in [(facts(), None, 372.0), (facts(), part(1.0, 3.0), 328.0), (Some(&one), None, 328.0), (Some(&one), part(1.0, 3.0), 284.0)] {
                let (mut settings, mut form) = (Settings::default(), VerticalForm::new("a.mp4".into(), 1.0).knowing(known).of(part));
                let room = Room::new(window, form.width(), |ui| drop(vertical(ui, &mut form, known, &mut settings, None, &mut Cinema::default())));
                let (place, sheet) = (room.find("Frame").rect, room.sheet);
                // the foot needs so much width, for which a low window may not have the height
                let wide = place.width() > sheet.width() - 60.0 || sheet.width() <= 428.5;
                assert!(wide && sheet.height() - place.height() < around, "{window}: {place:?} in {sheet:?}");
                assert!(room.nodes.iter().all(|n| n.role != Role::ScrollBar), "{window}: it scrolls");
            }
        }
    }

    #[test]
    fn what_is_upright_already_stays() {
        let tall = recording(|info| info.video.iter_mut().for_each(|v| (v.width, v.height) = (1080, 1920)));
        let (mut settings, mut form) = (Settings::default(), VerticalForm::new("a.mp4".into(), 1.0).knowing(Some(&tall)));
        let room = Room::new(HIGH, form.width(), |ui| drop(vertical(ui, &mut form, Some(&tall), &mut settings, None, &mut Cinema::default())));
        assert!(room.has("Already Vertical") && !room.find("Crop").usable, "{:?}", room.nodes);
    }

    #[test]
    fn a_track_is_heard_as_the_slider_moves_and_set_once_it_rests() {
        let form = RefCell::new(VolumeForm::new("a.mp4".into(), vec!["Game".into(), "Mic".into()], &[], &[0, 1]));
        let said = RefCell::new(Vec::new());
        let mut room = Room::new(HIGH, Width::Usual, |ui| said.borrow_mut().extend(volume(ui, &mut form.borrow_mut())));
        assert!(!room.has("Reset"));
        room.press(Key::Tab);
        room.press(Key::Tab);
        for _ in 0..4 {
            room.press(Key::ArrowLeft);
        }
        assert_eq!(form.borrow().levels(), [1.0, 0.8]);
        assert!(said.borrow().len() == 4 && said.take().iter().all(|s| *s == VolumeAction::Hear), "at every step");
        room.wait(0.5);
        assert_eq!(said.take(), [VolumeAction::Set], "once");
        room.press(Key::Space);
        assert_eq!(said.take(), [VolumeAction::Play]);
        room.click("Reset");
        assert_eq!((form.borrow().levels(), said.take()), (vec![1.0, 1.0], vec![VolumeAction::Set]));
        room.click("Close");
        assert_eq!(said.take(), [VolumeAction::Close]);
    }

    #[test]
    fn times_are_said_the_way_people_do() {
        let said: Vec<String> = [5, 59, 61, 3599, 7200, 86_399, 90_000, 172_799, 172_800, 900_000].map(ago).into();
        assert_eq!(said[..5], ["Just Now", "Just Now", "1 Min Ago", "59 Min Ago", "2 Hr Ago"]);
        assert_eq!(said[5..], ["23 Hr Ago", "Yesterday", "Yesterday", "2 Days Ago", "10 Days Ago"]);
        let said = [0, 30, 61, 3600, 7100].map(left);
        assert_eq!(said, ["Expired", "Expires In 1 Min", "Expires In 2 Min", "Expires In 1 Hr", "Expires In 2 Hr"]);
        let said = [0.0, 6.04, 59.94, 59.97, 65.2, 3599.7, 3725.0].map(length_text);
        assert_eq!(said, ["0.0 s", "6.0 s", "59.9 s", "1 min 00 s", "1 min 05 s", "1 h 00 min", "1 h 02 min"]);
        assert_eq!([9.8534, 3723.5].map(precise_time), ["0:09.853", "1:02:03.500"]);
    }

    #[test]
    fn a_path_loses_whole_folders_from_its_front() {
        let path = native_path("C:\\Users\\someone\\Videos\\Radeon ReLive\\Apex Legends\\Clips");
        let path = path.to_str().unwrap();
        let to = |path, most| shorten(path, |s| s.chars().count() <= most);
        assert_eq!(to(path, 100), path);
        assert_eq!(to(path, 35), ["Radeon ReLive", "Apex Legends", "Clips"].join(std::path::MAIN_SEPARATOR_STR));
        assert_eq!(to(path, 3), "Clips");
        assert_eq!(to("D:\\", 1), "D:\\");
    }

    #[test]
    fn a_problem_the_rows_hide_is_said_under_the_title() {
        for (window, hides) in [(LEAST, true), (HIGH, false)] {
            let (mut s, mut form) = (Settings::default(), ExportForm::new(native_path("C:\\v\\a.mp4"), 1.0, 3.0));
            let mut room = Room::new(window, Width::Usual, |ui| drop(export_options(ui, &mut form, None, &mut s, None)));
            let (times, problem) = ("0:01.000 – 0:03.000 · 2.0 s", "Invalid Name · Not Allowed: \\ / : * ? \" < > |");
            assert!(room.has(times));
            room.write("what?");
            assert_eq!((room.has(problem), room.has(times)), (hides, !hides), "at {window}");
            room.press(Key::Backspace);
            assert!(room.has(times) && !room.has(problem));
        }
    }

    #[test]
    fn all_settings_are_in_sight_in_the_usual_window() {
        for (height, ffmpeg_missing) in [540.0, 700.0, 720.0].into_iter().flat_map(|height| [(height, false), (height, true)]) {
            let mut s = Settings::default();
            let room = Room::new(vec2(960.0, height), Width::Usual, |ui| drop(settings(ui, &mut s, ffmpeg_missing, false, None)));
            let below_the_rows = room.find("Close").rect.top() - room.find("Movable Dialogs").rect.bottom();
            assert_eq!(below_the_rows, 24.0, "at {height} with rows out of sight it would be less");
        }
    }

    #[test]
    fn a_newer_version_moves_nothing_in_the_settings() {
        for window in SIZES {
            let (update, pressed) = (RefCell::new(None), RefCell::new(0));
            let mut s = Settings::default();
            let mut room = Room::new(window, Width::Usual, |ui| {
                if let Some(SettingsAction::Update) = settings(ui, &mut s, false, false, update.borrow().as_ref()) {
                    *pressed.borrow_mut() += 1;
                }
            });
            let all = |room: &Room| room.nodes.iter().filter(|n| n.rect.is_positive()).map(|n| (n.name.clone(), n.rect)).collect::<Vec<_>>();
            let before = all(&room);
            let mut places = Vec::new();
            for (stage, says, presses) in [
                (Stage::Out("1.0.2".into()), "Update To 1.0.2", 1),
                (Stage::Loading(0.0), "Updating 0%", 0),
                (Stage::Loading(0.429), "Updating 42%", 0),
                (Stage::Loading(1.0), "Updating 100%", 0),
                (Stage::Placing, "Installing", 0),
                (Stage::Failed("Disk Full".into()), "Update Failed", 1),
                (Stage::Placed, "Restart", 1),
            ] {
                *update.borrow_mut() = Some(stage);
                *pressed.borrow_mut() = 0;
                room.wait(0.5);
                let button = room.find(says);
                room.click(says);
                assert_eq!(*pressed.borrow(), presses, "{says} at {window}");
                let now = all(&room);
                assert_eq!(beside_title(&room.ctx), Some(button.rect));
                assert!(room.sheet.contains_rect(button.rect) && before.iter().all(|one| now.contains(one)), "{says} at {window}: {button:?}");
                places.push(button.rect);
            }
            assert!(places.windows(2).all(|two| two[0] == two[1]), "{places:?}");
        }
    }

    #[test]
    fn how_clear_the_glass_is_can_only_be_set_while_there_is_some() {
        for (glass, plain) in [(true, false), (false, false), (true, true)] {
            let mut s = Settings { glass, ..Settings::default() };
            let room = Room::new(HIGH, Width::Usual, |ui| drop(settings(ui, &mut s, false, plain, None)));
            let [slider, typed] = ["Transparency", "Transparency, Typed"].map(|name| room.find(name).usable);
            assert_eq!([slider, typed], [glass && !plain; 2]);
        }
    }

    #[test]
    fn the_colour_of_folders_is_beside_their_size_in_any_window() {
        for window in [LEAST, vec2(420.0, 720.0), HIGH] {
            let mut s = Settings::default();
            let room = Room::new(window, Width::Usual, |ui| drop(settings(ui, &mut s, false, false, None)));
            let [color, size, typed] = ["Folder Colour", "Folder Size", "Folder Size, Typed"].map(|name| room.find(name).rect);
            assert_eq!([size.center().y, typed.center().y], [color.center().y; 2], "at {window}");
            assert!(color.right() < size.left() && size.right() < typed.left(), "at {window}");
        }
    }

    #[test]
    fn a_long_list_can_be_read_to_its_end_in_a_low_window() {
        let (mut s, mut form) = (Settings::default(), FitForm::new(native_path("C:\\v\\a.mp4"), None));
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
        let failed = Some(Err("File Is Damaged Or Incomplete".to_owned()));
        let source = || native_path("C:\\v\\a.mp4");
        let (tools, choice) = (no_tools(), RefCell::new(None));
        let (mut s, mut form) = (Settings::default(), ShareForm::new(source(), &Settings::default()));
        let mut room = Room::new(HIGH, Width::Usual, |ui| {
            if let Some(chosen) = share(ui, &mut form, failed.as_ref(), &mut s) {
                *choice.borrow_mut() = Some(chosen);
            }
        });
        assert!(room.has("Public Link, File Is Damaged Or Incomplete") && !room.find("Convert For Discord").usable);
        room.click("Upload");
        assert!(matches!(choice.take(), Some(ShareChoice::Upload { shrink: false })));
        drop(room);
        assert!(s.share_fit_first, "the wish to shrink is kept for the next one");

        let (mut s, mut form) = (Settings::default(), ExportForm::new(source(), 1.0, 3.0));
        let room = Room::new(HIGH, Width::Usual, |ui| drop(export_options(ui, &mut form, failed.as_ref(), &mut s, None)));
        let says = "Can't Read File, File Is Damaged Or Incomplete";
        assert!(room.has("Unknown") && room.has(says) && !room.find("Export").usable);
        let (mut s, mut form) = (Settings::default(), RecodeForm::new(source()));
        let room = Room::new(HIGH, Width::Usual, |ui| drop(recode(ui, &mut form, failed.as_ref(), &mut s, None, &tools)));
        assert!(room.has(says) && !room.find("Re-encode").usable);
        let (mut s, mut form) = (Settings::default(), FitForm::new(source(), None));
        let room = Room::new(HIGH, Width::Usual, |ui| drop(fit(ui, &mut form, failed.as_ref(), &mut s, None)));
        assert!(room.has(says) && !room.find("Fit").usable);

        let failed = Some(Err("Can't Read File".to_owned()));
        let (mut s, mut form) = (Settings::default(), FitForm::new(source(), None));
        let room = Room::new(HIGH, Width::Usual, |ui| drop(fit(ui, &mut form, failed.as_ref(), &mut s, None)));
        assert!(room.has("Can't Read File"), "once is enough");
    }
    fn part(start: f64, end: f64) -> Option<CutOptions> {
        Some(quick_cut(&native_path("C:\\v\\a.mp4"), start, end, &Settings::default()))
    }

    #[test]
    fn a_dialog_about_a_part_counts_with_that_part_alone() {
        let source = || native_path("C:\\v\\a.mp4");
        let marks = "Selection 0:03.000 – 0:09.000 · 6.0 s";
        // 40 minutes don't fit into 20 MB, six seconds of them do
        let long = recording(|i| (i.size, i.duration) = (900 * MB, 2400.0));
        for (part, can) in [(None, "no"), (part(3.0, 9.0), "go")] {
            let (mut s, mut form) = (Settings { fit_mb: 20, ..Settings::default() }, FitForm::new(source(), None).of(part.clone()));
            let room = Room::new(HIGH, Width::Usual, |ui| drop(fit(ui, &mut form, Some(&long), &mut s, None)));
            assert_eq!((promise(&room, &["Fit", "Copy File"]).1, room.has(marks)), (can, part.is_some()));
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
            assert_eq!((room.has("Replace Original"), room.has(marks)), (whole, !whole));
        }
    }

    #[test]
    fn upscaling_promises_what_will_come_of_it() {
        let tall = |height: u32, fps: f64| recording(|i| i.video.iter_mut().for_each(|v| (v.width, v.height, v.fps) = (height * 16 / 9, height, fps)));
        for (facts, lines, says, can) in [
            (tall(1080, 60.0), 2160, "3840 × 2160 · 60 FPS, Higher Bitrate On YouTube", "go"),
            (tall(1080, 120.0), 1440, "2560 × 1440 · 120 FPS, YouTube Caps At 60 FPS", "go"),
            (tall(1080, 60.0), 4320, "7680 × 4320 · 60 FPS, H.264 This Size Encodes On The CPU", "go"),
            (tall(2160, 60.0), 2160, "Already 2160p, Pick A Higher Resolution", "no"),
            (recording(|i| i.video = None), 2160, "No Picture", "no"),
        ] {
            let (mut s, encoders) = (Settings { upscale_lines: lines, ..Settings::default() }, all_encoders());
            let mut form = UpscaleForm::new(native_path("C:\\v\\a.mp4"));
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
        let mut form = BlurForm::new(native_path("C:\\v\\a.mp4"), 1.0, None, presets(), &mut s);
        let mut room = Room::new(HIGH, Width::Broad, |ui| asked.borrow_mut().extend(blur(ui, &mut form, facts(), &mut s, None, None, None)));
        assert!(room.has("Preset: Default"));
        // from the menu by the keys alone, the focus is on a button by then
        room.press(Key::Tab);
        assert!(room.focused().is_some());
        room.frame(vec![Event::Paste("not a config".into())], 0.02);
        room.wait(0.2);
        assert!(room.has("No Blur Config On The Clipboard") && room.has("Preset: Default"));

        room.frame(vec![Event::Paste("[blur v2.42]\n\n- blur\nblur: true\nblur amount: 0.5\nblur output fps: 30\n".into())], 0.02);
        room.wait(0.2);
        assert!(room.has("Preset: Unsaved") && room.focused().unwrap().role == Role::TextInput);
        // Esc is for the name alone; what was pasted stays, and can still be given one
        room.press(Key::Escape);
        room.wait(0.2);
        assert!(!room.closed && !room.has("Name") && room.has("Preset: Unsaved"));
        room.click("Preset Options");
        room.click("Save As");
        room.write("Default");
        room.press(Key::Enter);
        room.wait(0.2);
        assert!(room.has("Name Already Used"));
        room.click("Save");
        assert!(room.has("Name Already Used"));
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
        room.click("Motion Blur");
        assert!(room.has("Preset: DbD, Edited"));
        room.click("Preset Options");
        room.click("Reset Changes");
        assert!(room.has("Preset: DbD") && room.find("Motion Blur").on);
        room.click("Motion Blur");
        room.click("Preset Options");
        room.click("Save");
        assert!(room.has("Preset: DbD") && !presets().load("DbD").unwrap().blur);

        room.click("Preset: DbD");
        room.click("Default");
        assert!(room.has("Preset: Default") && room.find("Motion Blur").on);
        room.click("Preset: Default");
        room.click("DbD");
        assert!(room.has("Preset: DbD") && !room.find("Motion Blur").on);

        room.click("Preset Options");
        room.click("Copy Config");
        room.click("Preset Options");
        room.click("Delete");
        assert!(room.has("Preset: Unsaved") && !room.closed);
        drop(room);
        drop(form);
        let asked = asked.into_inner();
        let [BlurAction::Copy(text), BlurAction::Recycle(file)] = &asked[..] else { panic!("{} answers", asked.len()) };
        assert!(recoder::BlurConfig::parse(text).is_some_and(|c| !c.blur), "{text}");
        assert!(file.ends_with(Path::new("blur").join("DbD.cfg")) && file.exists());
        // the next time it goes on from here
        let mut s = Settings::default();
        let form = BlurForm::new(native_path("C:\\v\\a.mp4"), 1.0, None, presets(), &mut s);
        assert!(!form.config.blur && form.config.amount == 0.5);
    }

    #[test]
    fn a_render_is_watched_and_stopped_where_it_was_started() {
        let (how, asked) = (RefCell::new(None), RefCell::new(Vec::new()));
        let mut s = Settings { blur_preset: "Default".into(), ..Settings::default() };
        let mut form = BlurForm::new(native_path("C:\\v\\a.mp4"), 1.0, None, Presets::default(), &mut s);
        let config = form.config.clone();
        form.follow(1, config);
        assert_eq!(form.ticket(), Some(1));
        let says = |says: &str| Some(Render::Running { says: says.into(), share: Some(0.4), stopping: false, picture: None });
        *how.borrow_mut() = says("40% · 0:18 left");
        let mut room = Room::new(HIGH, Width::Broad, |ui| {
            let render = how.borrow_mut().take();
            let again = match &render {
                Some(Render::Running { says, share, stopping, .. }) => Some(Render::Running { says: says.clone(), share: *share, stopping: *stopping, picture: None }),
                Some(Render::Waiting) => Some(Render::Waiting),
                Some(Render::Done(facts)) => Some(Render::Done(facts)),
                Some(Render::Failed(why)) => Some(Render::Failed(why)),
                None => None,
            };
            asked.borrow_mut().extend(blur(ui, &mut form, facts(), &mut s, None, None, render));
            *how.borrow_mut() = again;
        });
        room.wait(1.0);
        assert!(room.has("40%, 0:18 left") && room.has("Close Menu") && !room.has("Cancel") && room.has("Live Preview"), "{:?}", room.nodes);
        assert!(!room.find("Motion Blur").usable, "it has its settings");
        room.press(Key::Enter);
        assert!(asked.borrow().is_empty(), "the Enter that started it mustn't stop it");
        room.click("Stop");
        room.wait(0.1);
        assert!(asked.borrow().is_empty() && room.has("Stop Blur?, 40% · 0:18 left"), "{:?}", room.nodes);
        room.click("Keep Going");
        room.wait(0.1);
        assert!(asked.borrow().is_empty() && room.has("40%, 0:18 left"));
        room.click("Stop");
        room.wait(0.1);
        room.click("Stop");
        assert!(matches!(asked.take()[..], [BlurAction::Stop]));
        *how.borrow_mut() = Some(Render::Running { says: "40%".into(), share: Some(0.4), stopping: true, picture: None });
        room.wait(0.1);
        assert!(room.has("Stopping") && !room.find("Stop").usable);
        *how.borrow_mut() = Some(Render::Done("19.3 MB"));
        room.wait(0.1);
        assert!(room.has("Blurred, 19.3 MB") && room.find("Motion Blur").usable && !room.has("Stop"));
        room.click("Motion Blur");
        room.wait(0.1);
        assert!(!room.has("Blurred, 19.3 MB"), "it is about something else now");
        room.click("Close Menu");
        assert!(matches!(asked.take()[..], [BlurAction::Close]));
    }

    #[test]
    fn a_key_is_only_told_of_where_it_does_something() {
        for (without, there) in [("", [true, true]), ("gif", [true, false]), ("trim", [false, false])] {
            let room = Room::new(HIGH, Width::Wide, |ui| _ = shortcuts(ui, Features::parse(without)));
            let told = ["Copy Frame", "Export As GIF"].map(|does| room.nodes.iter().any(|n| n.name.starts_with(does)));
            assert_eq!(told, there, "without {without}");
        }
    }

    #[test]
    fn numbers_can_be_typed_and_enter_only_finishes_them() {
        let asked = Cell::new(false);
        let mut s = Settings { blur_preset: "Default".into(), ..Settings::default() };
        let mut form = BlurForm::new(native_path("C:\\v\\a.mp4"), 1.0, None, Presets::default(), &mut s);
        let mut room = Room::new(HIGH, Width::Broad, |ui| asked.set(blur(ui, &mut form, facts(), &mut s, None, None, None).is_some() || asked.get()));
        room.click("Output FPS, Typed");
        let all = || vec![Event::Key { key: Key::A, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::COMMAND }];
        room.frame(all(), 0.02);
        room.write("30");
        room.press(Key::Enter);
        room.wait(0.1);
        assert!(!asked.get() && !room.closed);
        // nonsense changes nothing
        room.click("Gamma, Typed");
        room.frame(all(), 0.02);
        room.write("99x");
        room.press(Key::Enter);
        drop(room);
        assert_eq!((form.config.output_fps, form.config.amount, form.config.gamma), (30, 0.5, 1.0), "the amount follows");
    }
}
