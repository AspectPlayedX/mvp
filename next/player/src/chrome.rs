//! The controls over the picture: the title strip, the control row, the trim row and the volume. They only draw and say
//! what was pressed; the player does it.

use std::path::Path;

use eframe::egui::{
    lerp, pos2, vec2, Align2, Color32, Frame, Id, Key, Painter, Pos2, Rect, Response, Role, Sense, Shape, Stroke, StrokeKind, TextEdit, Ui, Vec2, WidgetInfo,
};

use crate::clock::{clock, length, Detail};
use crate::input::GROUND;
use crate::panels::{select_all, RenameForm, LONGEST};
use crate::theme::{self, tip, Fill, MARKER, T1, T2};
use crate::told::Caption;
use crate::transport::Now;
use crate::trim::Trim;
use crate::{icons, motion, timeline};

/// As high as the control row at the foot of the window.
pub const TITLE: f32 = 48.0;
pub const ROW: f32 = 48.0;
/// Room for the filmstrip above the row, and its distance to the window's sides.
const STRIP: f32 = 56.0;
const STRIP_GAP: f32 = 8.0;
/// The same with a long clip, whose line has its place between the two.
const LINE_GAP: f32 = 20.0;
const SIDE: f32 = 16.0;
const CAPTION: f32 = 46.0;
/// Around the clip's name, which is a button.
const NAME_PAD: f32 = 8.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Press {
    PlayPause,
    Mute,
    Volume(f64),
    NormalSpeed,
    Fullscreen,
    Minimise,
    Maximise,
    Close,
    SetStart,
    SetEnd,
    Cancel,
    Export,
    Copy,
    Cut,
    /// to the start screen
    Back,
    /// the list of clips, by the clip's name
    Clips,
}

/// How much detail the running time has: tenths, except in long films.
fn detail(now: &Now) -> Detail {
    if now.duration < 600.0 {
        Detail::Tenths
    } else {
        Detail::Seconds
    }
}

/// Where everything in the control row goes.
#[derive(Debug, PartialEq)]
pub struct Layout {
    /// in a dialog, with the window's own behind it: the same buttons have other ids there
    inner: bool,
    play: Rect,
    elapsed: Pos2,
    total: Pos2,
    speed: Option<Rect>,
    speaker: Rect,
    ramp: Option<Rect>,
    fullscreen: Rect,
    /// the timeline at rest; its lower edge is what the ridge stands on
    pub rest: Rect,
    /// the timeline as a filmstrip
    pub strip: Rect,
    /// where the line below that is caught, with a clip that is too long for it
    pub whole: Rect,
}

impl Layout {
    fn new(window: Rect, long: bool, elapsed: f32, total: f32, speed: f32) -> Layout {
        let y = window.bottom() - ROW / 2.0;
        let button = |x: f32| Rect::from_center_size(pos2(x, y), Vec2::splat(32.0));
        let wide = window.width() >= 440.0;
        let speaker = button(window.right() - if wide { 114.0 } else { 64.0 });
        let mut right = speaker.left() - 8.0;
        let speed = (speed > 0.0).then(|| {
            let rect = Rect::from_min_max(pos2(right - speed - 12.0, y - 14.0), pos2(right, y + 14.0));
            right = rect.left() - 6.0;
            rect
        });
        let left = window.left() + 48.0;
        let foot = window.bottom() - 19.0;
        let strip_tall = if window.height() < 300.0 { 40.0 } else { STRIP };
        let strip_foot = window.bottom() - ROW - if long { LINE_GAP } else { STRIP_GAP };
        Layout {
            inner: false,
            play: button(window.left() + 24.0),
            elapsed: pos2(left, y),
            total: pos2(right - total, y),
            speed,
            speaker,
            ramp: wide.then(|| Rect::from_min_max(pos2(window.right() - 96.0, foot - 12.0), pos2(window.right() - 48.0, foot))),
            fullscreen: button(window.right() - 24.0),
            rest: Rect::from_min_max(pos2(left + elapsed + 14.0, foot - 26.0), pos2(right - total - 14.0, foot)),
            strip: Rect::from_min_max(pos2(window.left() + SIDE, strip_foot - strip_tall), pos2(window.right() - SIDE, strip_foot)),
            // down to the buttons
            whole: Rect::from_min_max(pos2(window.left() + SIDE, window.bottom() - ROW - LINE_GAP + 6.0), pos2(window.right() - SIDE, y - 14.0)),
        }
    }

    fn id(&self, name: &'static str) -> Id {
        if self.inner { Id::unique(("inner", name)) } else { Id::unique(name) }
    }
}

/// The same row in a dialog, on a line of its own: with the volume, and a plain timeline in `rest`.
pub fn within(p: &Painter, line: Rect, now: &Now) -> Layout {
    let slot = |detail| theme::figures_width(p, &clock(now.duration, detail), &theme::text(13.0));
    let y = line.center().y;
    let button = |x: f32| Rect::from_center_size(pos2(x, y), Vec2::splat(32.0));
    let play = button(line.left() + 16.0);
    let ramp = Rect::from_min_max(pos2(line.right() - 52.0, y - 7.0), pos2(line.right() - 4.0, y + 5.0));
    let speaker = button(ramp.left() - 18.0);
    let elapsed = pos2(play.right() + 4.0, y);
    let total = pos2(speaker.left() - 6.0 - slot(Detail::Seconds), y);
    let rest = Rect::from_min_max(pos2(elapsed.x + slot(detail(now)) + 10.0, y - 16.0), pos2(total.x - 10.0, y + 16.0));
    Layout { inner: true, play, elapsed, total, speed: None, speaker, ramp: Some(ramp), fullscreen: Rect::NOTHING, rest, strip: Rect::NOTHING, whole: Rect::NOTHING }
}

/// Measure the row for this window and clip.
pub fn layout(p: &Painter, window: Rect, now: &Now) -> Layout {
    let font = theme::text(13.0);
    // nobody knows how long some recordings are
    let longest = if now.duration > 0.0 { now.duration } else { 35_999.0 };
    let slot = |detail| theme::figures_width(p, &clock(longest, detail), &font);
    let speed = if is_normal(now.speed) { 0.0 } else { p.layout_no_wrap(speed_text(now.speed), font.clone(), T1).size().x };
    // as wide as this clip's time ever gets, so that the timeline never moves
    Layout::new(window, now.duration > timeline::LONG, slot(detail(now)), slot(Detail::Seconds), speed)
}

fn is_normal(speed: f64) -> bool {
    (speed - 1.0).abs() < 0.001
}

/// What the menus offer.
pub const SPEEDS: [f64; 5] = [0.25, 0.5, 1.0, 1.5, 2.0];

pub fn speed_text(speed: f64) -> String {
    format!("{speed}×")
}

/// The control row up to its timeline.
pub fn row(ui: &mut Ui, at: &Layout, now: &Now) -> Option<Press> {
    let mut press = play_button(ui, at.play, at.id("play"), now);
    let font = theme::text(13.0);
    theme::figures(ui.painter(), at.elapsed, &clock(now.position, detail(now)), &font, T1);
    if now.duration > 0.0 {
        theme::figures(ui.painter(), at.total, &clock(now.duration, Detail::Seconds), &font, T1);
    }
    if let Some(rect) = at.speed {
        if tip(flat(ui, rect, Id::unique("speed"), "Normal Speed"), "Normal Speed", "").clicked() {
            press = Some(Press::NormalSpeed);
        }
        ui.painter().text(rect.center(), Align2::CENTER_CENTER, speed_text(now.speed), font, T1);
    }
    press
}

/// Its last button. Drawn after the volume: Tab goes through them in the order in which they are drawn.
pub fn fullscreen(ui: &mut Ui, at: &Layout, fullscreen: bool) -> Option<Press> {
    let name = if fullscreen { "Exit Fullscreen" } else { "Fullscreen" };
    let button = theme::icon_button(ui, at.fullscreen, Id::unique("fullscreen"), name, |p, c, color| icons::fullscreen(p, c, color, fullscreen));
    tip(button, name, "F").clicked().then_some(Press::Fullscreen)
}

fn play_button(ui: &mut Ui, rect: Rect, id: Id, now: &Now) -> Option<Press> {
    let name = if now.ended {
        "Replay"
    } else if now.paused {
        "Play"
    } else {
        "Pause"
    };
    let ctx = ui.ctx().clone();
    let still = motion::fade(&ctx, id.with("icon"), now.paused || now.ended, 0.10, 0.10);
    let button = theme::icon_button(ui, rect, id, name, |p, c, color| {
        if still < 1.0 {
            icons::pause(p, c, color.gamma_multiply(1.0 - still));
        }
        if still > 0.0 {
            let icon = if now.ended { icons::replay } else { icons::play };
            icon(p, c, color.gamma_multiply(still));
        }
    });
    tip(button, name, "Space").clicked().then_some(Press::PlayPause)
}

/// The speaker and its ramp. `pane`: nothing else is up, so it has one of its own, of glass or not, with its number beside
/// it. `changing`: show the number.
pub fn volume(ui: &mut Ui, at: &Layout, now: &Now, pane: Option<bool>, changing: f32) -> Option<Press> {
    let mut press = None;
    let level = if now.muted { 0.0 } else { (now.volume / 100.0).clamp(0.0, 1.0) as f32 };
    let text = if now.muted { "Muted".to_owned() } else { format!("{:.0}", now.volume) };
    if let Some(glass) = pane {
        // as wide as its widest number, so that it holds still while that changes
        let number = theme::figures_width(ui.painter(), if now.muted { "Muted" } else { "100" }, &theme::text(13.0));
        let right = at.ramp.map_or(at.speaker.right() + 4.0, |ramp| ramp.right() + 14.0);
        let x = at.speaker.left() - 4.0 - number - 14.0..=right;
        let pane = Rect::from_x_y_ranges(x, at.speaker.center().y - 15.0..=at.speaker.center().y + 15.0);
        ui.painter().add(theme::pane(glass, theme::Pane::Raised).corner_radius(15).paint(pane));
    }
    let name = if now.muted { "Unmute" } else { "Mute" };
    let icon = |p: &Painter, c: Pos2, color: Color32| icons::speaker(p, c, color, level, now.muted);
    if tip(theme::icon_button(ui, at.speaker, at.id("mute"), name, icon), name, "M").clicked() {
        press = Some(Press::Mute);
    }

    let mut above = at.speaker.center_top();
    if let Some(ramp) = at.ramp {
        above = pos2(ramp.center().x, ramp.top());
        let response = ui.interact(ramp.expand2(vec2(4.0, 10.0)), at.id("volume"), GROUND);
        response.widget_info(|| WidgetInfo::slider(true, now.volume, "Volume"));
        let held = response.is_pointer_button_down_on() && ui.input(|i| i.pointer.primary_down());
        if let Some(at) = response.interact_pointer_pos().filter(|_| held || response.clicked()) {
            let to = f64::from(((at.x - ramp.left()) / ramp.width()).clamp(0.0, 1.0)) * 100.0;
            if (to - now.volume).abs() > 0.4 || now.muted {
                press = Some(Press::Volume(to.round()));
            }
        }
        // 3 high at the left and 12 at the right: louder is higher, as on the timeline
        let shown = if held { level } else { motion::spring(ui.ctx(), at.id("volume-level"), level, 0.15) };
        let height = |x: f32| lerp(3.0..=12.0, x);
        let part = |from: f32, to: f32, color: Color32| {
            if to > from {
                let x = |t: f32| lerp(ramp.left()..=ramp.right(), t);
                let foot = ramp.bottom();
                let points = vec![pos2(x(from), foot - height(from)), pos2(x(to), foot - height(to)), pos2(x(to), foot), pos2(x(from), foot)];
                ui.painter().add(Shape::convex_polygon(points, color, Stroke::NONE));
            }
        };
        part(0.0, 1.0, theme::veil(42.0));
        part(0.0, shown, T1);
    }

    if changing > 0.0 || pane.is_some() {
        let font = theme::text(13.0);
        let mut p = ui.painter().clone();
        if pane.is_some() {
            let width = theme::figures_width(&p, &text, &font);
            theme::figures(&p, pos2(at.speaker.left() - 4.0 - width, at.speaker.center().y), &text, &font, T1);
        } else {
            p.multiply_opacity(changing);
            let half = theme::figures_width(&p, &text, &theme::text(12.0)) / 2.0 + 6.0;
            let plate = Rect::from_center_size(pos2(above.x, above.y - 18.0), vec2(2.0 * half, 20.0));
            p.rect_filled(plate, 4.0, theme::shade(62.0));
            theme::figures(&p, pos2(plate.left() + 6.0, plate.center().y), &text, &theme::text(12.0), T1);
        }
    }
    press
}

/// What the row says while trimming.
pub struct Marks<'a> {
    pub trim: &'a Trim,
    /// where a lossless cut would really start
    pub lead_in: Option<f64>,
    /// the two marks were too close together
    pub too_short: bool,
    /// a cut is running: what it is doing, and how far it is
    pub cutting: Option<(&'static str, f32)>,
    pub can_copy: bool,
}

/// The control row while trimming. What doesn't fit goes, least important first.
pub fn trim_row(ui: &mut Ui, window: Rect, now: &Now, marks: &Marks) -> Option<Press> {
    let y = window.bottom() - ROW / 2.0;
    let mut press = play_button(ui, Rect::from_center_size(pos2(window.left() + 24.0, y), Vec2::splat(32.0)), Id::unique("play"), now);
    let (plain, bold) = (theme::text(13.0), theme::strong(13.0));
    let wide = |s: &str, font| ui.painter().layout_no_wrap(s.to_owned(), font, T1).size().x;
    let figures = |s: &str| theme::figures_width(ui.painter(), s, &plain);

    let marking = marks.trim.anchor;
    let long = if marks.too_short { "Too Short".to_owned() } else { length(marks.trim.length()) };
    let note = match marks.lead_in {
        _ if marking.is_some() => Some(("T To Set End".to_owned(), T1)),
        Some(at) => Some((format!("Starts At {}", clock(at, Detail::Exact)), MARKER)),
        None => None,
    };

    let words = ["Start", "End"].map(|word| wide(word, plain.clone()) + 6.0);
    let long_wide = theme::figures_width(ui.painter(), &long, &bold);
    // as wide as in the row without marks, where it stands in the same place
    let elapsed = figures(&clock(now.duration, detail(now)));
    let note_wide = note.as_ref().map_or(0.0, |(s, _)| wide(s, plain.clone()) + 20.0);
    let times = |detail| [marks.trim.start, marks.trim.end].map(|t| clock(t, detail));
    let time_wide = |times: &[String; 2]| figures(&times[0]).max(figures(&times[1]));
    // in the order they go: the note, the running time, the words, Cancel's word, Export, Copy, the length, the thousandths
    let has = |gone: usize, what: usize| gone <= what;
    let fits = |gone: &usize| {
        let when = |what: usize, width: f32| if has(*gone, what) { width } else { 0.0 };
        // 12 of padding around each time, which is a button
        let time = time_wide(&times(if has(*gone, 7) { Detail::Exact } else { Detail::Tenths })) + 12.0;
        let words = if has(*gone, 2) { words[0] + words[1] } else { 8.0 };
        let left = 48.0 + when(1, elapsed + 10.0) + 2.0 * time + words + when(6, 16.0 + long_wide) + when(0, note_wide);
        let right = SIDE + 64.0 + if marks.can_copy { when(5, 80.0) } else { 0.0 } + when(4, 80.0) + if has(*gone, 3) { 80.0 } else { 36.0 };
        left + right + 12.0 <= window.width()
    };
    let gone = (0..8).find(fits).unwrap_or(8);
    let [note_too, elapsed_too, words_too, cancel_word, export, copy, length_too, exact] = std::array::from_fn(|what| has(gone, what));
    let shown = times(if exact { Detail::Exact } else { Detail::Tenths });
    let time_wide = time_wide(&shown);

    // where there is no room for the length, it takes the place of the times
    let refused = marks.too_short && !length_too;
    if refused {
        ui.painter().text(pos2(window.left() + 52.0, y), Align2::LEFT_CENTER, &long, bold.clone(), T1);
    }
    let mut x = window.left() + 46.0;
    if elapsed_too {
        theme::figures(ui.painter(), pos2(window.left() + 48.0, y), &clock(now.position, detail(now)), &plain, T1);
        x += elapsed + 10.0;
    }
    for (i, (word, key, id, what)) in [("Start", "I", "mark-start", Press::SetStart), ("End", "O", "mark-end", Press::SetEnd)].into_iter().enumerate() {
        let width = 12.0 + time_wide + if words_too { words[i] } else { 0.0 };
        let rect = Rect::from_min_size(pos2(x, y - 14.0), vec2(width, 28.0));
        let response = flat(ui, rect, Id::unique(id), &format!("{word} {}", shown[i]));
        if tip(response, if i == 0 { "Set Start" } else { "Set End" }, key).clicked() {
            press = Some(what);
        }
        let mut at = rect.left() + 6.0;
        if refused {
            x = rect.right() + 8.0;
            continue;
        }
        if words_too {
            ui.painter().text(pos2(at, y), Align2::LEFT_CENTER, word, plain.clone(), T2);
            at += words[i];
        }
        // the one that still runs along with the playhead isn't set yet
        let open = marking.is_some_and(|anchor| (marks.trim.start < anchor) == (i == 0));
        theme::figures(ui.painter(), pos2(at, y), &shown[i], &plain, if open { T2 } else { T1 });
        x = rect.right();
        if i == 0 && !words_too {
            ui.painter().text(pos2(x + 4.0, y), Align2::CENTER_CENTER, "–", plain.clone(), T2);
            x += 8.0;
        }
    }
    x += 10.0;
    if length_too {
        theme::figures(ui.painter(), pos2(x, y), &long, &bold, T1);
    }
    x += long_wide;
    if let Some((text, color)) = note.filter(|_| note_too) {
        ui.painter().text(pos2(x + 20.0, y), Align2::LEFT_CENTER, text, plain.clone(), color);
    }

    let idle = marks.cutting.is_none();
    let copy = copy && marks.can_copy;
    let widths = [if cancel_word { 72.0 } else { 28.0 }, if export { 72.0 } else { 0.0 }, if copy { 72.0 } else { 0.0 }, 64.0];
    let gaps = 8.0 * (widths.iter().filter(|w| **w > 0.0).count() - 1) as f32;
    let mut left = window.right() - SIDE - gaps - widths.iter().sum::<f32>();
    let mut place = |width: f32| {
        let rect = Rect::from_min_size(pos2(left, y - 14.0), vec2(width, 28.0));
        left += width + 8.0;
        rect
    };
    let button = |ui: &mut Ui, rect: Rect, name: &str, fill: Fill, enabled: bool| {
        if fill == Fill::Quiet {
            // its own ground is no more than a veil
            ui.painter().rect_filled(rect, 6.0, theme::shade(30.0));
        }
        theme::button_at(ui, rect, Id::unique(("trim", name)), name, fill, enabled)
    };
    let rect = place(widths[0]);
    let cancel = if cancel_word {
        button(ui, rect, "Cancel", Fill::Quiet, true)
    } else {
        theme::icon_button(ui, rect, Id::unique("trim-cancel"), "Cancel", icons::close)
    };
    if tip(cancel, "Cancel", "Esc").clicked() {
        press = Some(Press::Cancel);
    }
    if export && tip(button(ui, place(widths[1]), "Export", Fill::Quiet, idle), "Export", "E").clicked() {
        press = Some(Press::Export);
    }
    if copy && tip(button(ui, place(widths[2]), "Copy", Fill::Quiet, idle), "Cut And Copy", "Ctrl+C").clicked() {
        press = Some(Press::Copy);
    }
    let rect = place(widths[3]);
    if let Some((does, share)) = marks.cutting {
        progress_button(ui.painter(), rect, does, share);
    } else if tip(button(ui, rect, "Cut", Fill::Marker, true), "Cut", "Enter").clicked() {
        press = Some(Press::Cut);
    }
    press
}

/// A button that has become its own progress bar.
fn progress_button(p: &Painter, rect: Rect, name: &str, share: f32) {
    p.rect_filled(rect, 6.0, theme::veil(14.0));
    let done = rect.with_max_x(lerp(rect.left()..=rect.right(), share.clamp(0.0, 1.0)));
    p.with_clip_rect(done.intersect(p.clip_rect())).rect_filled(rect, 6.0, MARKER);
    let text = |clip: Rect, color: Color32| {
        p.with_clip_rect(clip.intersect(p.clip_rect())).text(rect.center(), Align2::CENTER_CENTER, name, theme::strong(13.0), color);
    };
    text(done, theme::INK);
    text(rect.with_min_x(done.right()), T1);
}

pub struct Title<'a> {
    /// what the file is called
    pub name: &'a str,
    /// the same, and what else there is to say
    pub said: &'a Caption,
    /// which clip of its folder it is
    pub place: Option<(usize, usize)>,
    /// there is a clip, and a way back from it
    pub open: bool,
    /// the way back and the name can be pressed
    pub live: bool,
    /// it can be called something else
    pub renames: bool,
    /// the list of clips is out
    pub listing: bool,
    pub active: bool,
    pub maximised: bool,
    /// not in fullscreen, nor when a dialog lies over them: the player's X would pass for the dialog's
    pub buttons: bool,
    /// a dialog begins here, and the name ends
    pub until: f32,
}

/// The open clip's name while it is being typed over.
pub struct Naming {
    pub form: RenameForm,
    fresh: bool,
    /// it is over: whether the new name counts
    pub done: Option<bool>,
}

impl Naming {
    pub fn of(file: &Path) -> Naming {
        Naming { form: RenameForm::new(file), fresh: true, done: None }
    }

    /// In the place of the name, as wide as what is in it.
    fn field(&mut self, ui: &mut Ui, room: Rect) {
        let id = Id::unique("clip-naming");
        let problem = self.form.problem().map(|(says, _)| says);
        let measure = |text: &str, size| ui.painter().layout_no_wrap(text.to_owned(), theme::text(size), T1).size().x;
        let ext = self.form.extension().to_owned();
        let beside = measure(&ext, 13.0) + problem.map_or(0.0, |says| measure(says, 12.0) + 14.0);
        let wide = (measure(self.form.name(), 13.0) + 2.0).max(60.0).min(room.width() - beside - 8.0);
        let whole = Rect::from_min_max(pos2(room.left() - NAME_PAD, room.center().y - 14.0), pos2(room.left() + wide + 2.0 + measure(&ext, 13.0) + NAME_PAD, room.center().y + 14.0));
        ui.painter().rect_filled(whole, 6.0, ui.visuals().extreme_bg_color);
        ui.painter().rect_stroke(whole, 6.0, Stroke::new(1.0, if problem.is_some() { theme::ERROR } else { T1 }), StrokeKind::Inside);
        let place = Rect::from_min_max(pos2(room.left(), whole.top()), pos2(room.left() + wide + 2.0, whole.bottom()));
        let edit = TextEdit::singleline(self.form.name()).id(id).char_limit(LONGEST).frame(Frame::NONE).align(Align2::LEFT_CENTER).font(theme::text(13.0)).text_color(T1);
        let field = ui.put(place, edit);
        field.widget_info(|| WidgetInfo::labeled(Role::TextInput, true, "File Name"));
        ui.painter().text(pos2(place.right(), room.center().y), Align2::LEFT_CENTER, &ext, theme::text(13.0), T2);
        if let Some(says) = problem {
            ui.painter().text(pos2(whole.right() + 8.0, room.center().y), Align2::LEFT_CENTER, says, theme::text(12.0), theme::ERROR);
        }
        if std::mem::take(&mut self.fresh) {
            select_all(ui.ctx(), id, self.form.name());
        } else if field.lost_focus() {
            let pressed = |key| ui.input(|i| i.key_pressed(key));
            if pressed(Key::Enter) && problem.is_some() {
                // there is still something to put right
                field.request_focus();
            } else {
                self.done = Some(!pressed(Key::Escape));
            }
        }
    }
}

/// The window's own buttons, counted from the right: close, maximise, minimise.
fn caption(strip: Rect, i: usize) -> Rect {
    Rect::from_min_size(pos2(strip.right() - CAPTION * (i + 1) as f32, strip.top()), vec2(CAPTION, TITLE))
}

/// All three of them.
#[cfg(not(target_os = "macos"))]
pub fn captions(strip: Rect) -> Rect {
    caption(strip, 2).union(caption(strip, 0))
}

/// On a Mac they are the system's, at the left: the first begins this far in, and the last ends this far from the edge.
#[cfg(target_os = "macos")]
pub const CAPTIONS_IN: f32 = 18.0;
#[cfg(target_os = "macos")]
const CAPTIONS: f32 = 76.0;

#[cfg(target_os = "macos")]
pub fn captions(strip: Rect) -> Rect {
    strip.with_max_x(strip.left() + CAPTIONS)
}

/// What the window's own buttons leave of its title strip.
pub fn beside_captions(strip: Rect) -> Rect {
    let buttons = captions(strip);
    if cfg!(target_os = "macos") { strip.with_min_x(buttons.right()) } else { strip.with_max_x(buttons.left()) }
}

/// Where the maximise button is: Windows wants to know, for its snap layouts.
pub fn maximise_button(strip: Rect) -> Rect {
    caption(strip, 1)
}

/// The way back, the name, and the window's own buttons.
pub fn title(ui: &mut Ui, strip: Rect, title: &Title, naming: Option<&mut Naming>) -> Option<Press> {
    let mut press = None;
    let buttons = if title.buttons { 3.0 * CAPTION } else { 0.0 };
    let sense = if title.live { Sense::click() } else { Sense::hover() };
    let mut left = strip.left() + SIDE;
    // a dialog that lies over it doesn't lead back to there
    if title.open && title.until > strip.left() + 44.0 {
        // right over Play
        let rect = Rect::from_center_size(pos2(strip.left() + 24.0, strip.center().y), Vec2::splat(32.0));
        let back = ui.interact(rect, Id::unique("back"), sense);
        back.widget_info(|| WidgetInfo::labeled(Role::Button, title.live, "Start Screen"));
        ui.painter().rect_filled(rect, 6.0, theme::veiled(ui, &back, 0.0, 12.0, 18.0));
        icons::back(ui.painter(), rect.center(), T1);
        theme::focus_ring(ui, &back, rect, 6.0);
        if theme::tip(back, "Start Screen", "").clicked() {
            press = Some(Press::Back);
        }
        left = rect.right() + 4.0 + NAME_PAD;
    }
    let room = Rect::from_min_max(pos2(left, strip.top()), pos2(title.until.min(strip.right() - buttons) - 12.0 - NAME_PAD, strip.bottom()));
    if let Some(naming) = naming {
        naming.field(ui, room);
    } else if !title.said.title.is_empty() && room.width() > 24.0 {
        let place = title.place.map(|(n, of)| format!("{n} / {of}"));
        let small = theme::text(12.0);
        let taken = place.as_ref().map_or(0.0, |s| theme::wide(ui.painter(), s, &small) + 10.0);
        let place = place.filter(|_| room.width() > taken + 120.0);
        let taken = if place.is_some() { taken } else { 0.0 };
        let name = room.with_max_x(room.right() - taken);
        let measure = |text: &str, font| ui.painter().layout_no_wrap(text.to_owned(), font, T1).size().x;
        let full = measure(&title.said.title, theme::strong(13.0));
        let known = full.min(name.width());
        let beside = name.with_min_x(name.left() + known + 8.0);
        let more = title.said.fitting(|more| measure(more, theme::text(13.0)) <= beside.width());
        let wide = known + if more.is_empty() { 0.0 } else { 8.0 + measure(more, theme::text(13.0)) };
        let whole = Rect::from_min_max(pos2(left - NAME_PAD, strip.center().y - 14.0), pos2(left + wide + taken + NAME_PAD, strip.center().y + 14.0));
        let button = ui.interact(whole, Id::unique("clip-name"), sense);
        button.widget_info(|| WidgetInfo::selected(Role::Button, title.live, title.listing, format!("Clips, {}", title.name)));
        let rest = if title.listing { 14.0 } else { 0.0 };
        ui.painter().rect_filled(whole, 6.0, theme::veiled(ui, &button, rest, rest + 10.0, rest + 14.0));
        // not dimmed with the window's buttons: it has to stand on snow
        theme::fading_text(ui.painter(), name, &title.said.title, theme::strong(13.0), T1);
        if !more.is_empty() {
            theme::fading_text(ui.painter(), beside, more, theme::text(13.0), T1);
        }
        if let Some(place) = place {
            ui.painter().text(pos2(left + wide + 10.0, theme::beside(ui.painter(), strip.center().y)), Align2::LEFT_CENTER, place, small, T1);
        }
        theme::focus_ring(ui, &button, whole.shrink(2.0), 4.0);
        // the list itself says what it is
        let says = if full <= name.width() { "Clips" } else { title.name };
        let button = if title.listing { button } else { theme::tip(button, says, if title.renames { "Double-Click To Rename" } else { "" }) };
        if button.clicked() {
            press = Some(Press::Clips);
        }
    }
    if !title.buttons {
        return press;
    }
    let icon = |i: usize, p: &Painter, c: Pos2, color: Color32| match i {
        0 => icons::close(p, c, color),
        1 => icons::maximise(p, c, color, title.maximised),
        _ => icons::minimise(p, c, color),
    };
    let maximise = if title.maximised { "Restore" } else { "Maximise" };
    let rest = if title.active { T1 } else { T2 };
    for (i, name, what) in [(2, "Minimise", Press::Minimise), (1, maximise, Press::Maximise), (0, "Close", Press::Close)] {
        let rect = caption(strip, i);
        // Tab doesn't stop at them, as in any other window: they would come before all that a dialog has
        let response = ui.interact(rect, Id::unique(("caption", i)), Sense::CLICK);
        response.widget_info(|| WidgetInfo::labeled(Role::Button, true, name));
        let (down, over) = (response.is_pointer_button_down_on(), response.hovered());
        let back = match (i, down, over) {
            (0, true, _) => theme::CLOSE.lerp_to_gamma(Color32::BLACK, 0.17),
            (0, _, true) => theme::CLOSE,
            _ => theme::veiled(ui, &response, 0.0, 12.0, 18.0),
        };
        ui.painter().rect_filled(rect, 0.0, back);
        icon(i, ui.painter(), rect.center(), if over || down { T1 } else { rest });
        if response.clicked() {
            press = Some(what);
        }
    }
    press
}

/// Something to press that is only text, until the pointer is on it.
fn flat(ui: &mut Ui, rect: Rect, id: Id, name: &str) -> Response {
    let response = ui.interact(rect, id, Sense::click());
    response.widget_info(|| WidgetInfo::labeled(Role::Button, true, name));
    ui.painter().rect_filled(rect, 6.0, theme::veiled(ui, &response, 0.0, 12.0, 18.0));
    theme::focus_ring(ui, &response, rect, 6.0);
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui;

    fn window(w: f32, h: f32) -> Rect {
        Rect::from_min_size(Pos2::ZERO, vec2(w, h))
    }

    #[test]
    fn the_row_stands_where_it_was_drawn() {
        let l = Layout::new(window(960.0, 540.0), false, 41.0, 28.0, 0.0);
        assert_eq!((l.play.left(), l.play.right()), (8.0, 40.0));
        assert_eq!(l.elapsed.x, 48.0);
        assert_eq!(l.speaker.center().x, 846.0);
        assert_eq!(l.ramp.unwrap().x_range(), eframe::egui::Rangef::new(864.0, 912.0));
        assert_eq!(l.rest.x_range(), eframe::egui::Rangef::new(103.0, 780.0));
        assert_eq!(l.rest.bottom(), 521.0);
        assert_eq!(l.strip, Rect::from_min_max(pos2(16.0, 428.0), pos2(944.0, 484.0)));
        // with a long clip there is a line between strip and buttons, tall enough to be hit
        let l = Layout::new(window(960.0, 540.0), true, 41.0, 28.0, 0.0);
        assert_eq!(l.strip.y_range(), eframe::egui::Rangef::new(416.0, 472.0));
        assert_eq!(l.whole.y_range(), eframe::egui::Rangef::new(478.0, 502.0));
    }

    #[test]
    fn the_smallest_window_still_has_a_timeline() {
        let l = Layout::new(window(360.0, 220.0), true, 60.0, 48.0, 0.0);
        assert!(l.ramp.is_none());
        assert!(l.rest.width() > 40.0, "{}", l.rest.width());
        assert!(l.strip.top() > TITLE);
        // with another speed there may be no room, but nothing overlaps
        let l = Layout::new(window(360.0, 220.0), true, 60.0, 48.0, 30.0);
        assert!(l.total.x + 48.0 <= l.speed.unwrap().left());
    }

    /// What is written in the trim row and what can be pressed there, in a window this wide.
    fn trim_row_in(ctx: &egui::Context, width: f32, marks: &Marks, duration: f64) -> [Vec<(String, Rect)>; 2] {
        let now = Now { loaded: true, paused: true, position: marks.trim.end, duration, ..Now::default() };
        let input = egui::RawInput { screen_rect: Some(window(width, 220.0)), ..Default::default() };
        let mut out = ctx.run_ui(input, |ui| {
            let _ = trim_row(ui, window(width, 220.0), &now, marks);
        });
        out.textures_delta.clear();
        let mut texts = Vec::new();
        for shape in &out.shapes {
            if let egui::Shape::Text(text) = &shape.shape {
                texts.push((text.galley.text().to_owned(), text.galley.mesh_bounds.translate(text.pos.to_vec2())));
            }
        }
        let nodes = out.platform_output.accesskit_update.expect("switched on").nodes;
        let buttons = nodes.iter().filter(|(_, n)| n.role() == Role::Button).map(|(_, n)| {
            let b = n.bounds().unwrap();
            (n.label().unwrap_or_default().to_owned(), Rect::from_min_max(pos2(b.x0 as f32, b.y0 as f32), pos2(b.x1 as f32, b.y1 as f32)))
        });
        [texts, buttons.collect()]
    }

    #[test]
    fn nothing_in_the_trim_row_touches_anything_else() {
        const HOUR: f64 = 3600.0;
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        theme::install(&ctx);
        // the typeface is there from the second frame on
        ctx.run_ui(egui::RawInput::default(), |_| {}).textures_delta.clear();
        for (start, end) in [(1.15, 11.15), (725.5, 801.25), (4321.15, 4331.15), (43081.15, 43151.15), (4321.15, 40321.15), (43189.999, 43199.999)] {
            for width in (360..960).step_by(4) {
                for (anchor, lead_in, too_short) in [(None, None, false), (None, Some(start - 0.9), false), (Some(start), None, false), (Some(start), None, true)] {
                    let trim = Trim { start, end, anchor };
                    let marks = Marks { trim: &trim, lead_in, too_short, cutting: None, can_copy: true };
                    let [texts, buttons] = trim_row_in(&ctx, width as f32, &marks, 12.0 * HOUR);
                    let case = format!("{start} to {end} at {width}, {anchor:?}, {lead_in:?}, {too_short}");
                    assert!(buttons.iter().any(|(name, _)| name == "Cut") && buttons.iter().any(|(name, _)| name == "Cancel"), "{case}");
                    for (i, (text, at)) in texts.iter().enumerate() {
                        assert!(at.left() >= 0.0 && at.right() <= width as f32, "{text} out of the window: {case}");
                        for (name, button) in &buttons {
                            // said in place of the times where there is no other room for it
                            let instead = text == "Too Short" && (name.starts_with("Start") || name.starts_with("End"));
                            assert!(instead || button.contains_rect(*at) || !button.shrink(0.5).intersects(*at), "{text} on {name}: {case}");
                        }
                        for (other, near) in &texts[..i] {
                            assert!(!near.shrink(0.5).intersects(at.shrink(0.5)), "{text} on {other}: {case}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn a_speed_reads_plainly() {
        assert_eq!(speed_text(0.5), "0.5×");
        assert_eq!(speed_text(2.0), "2×");
    }
}
