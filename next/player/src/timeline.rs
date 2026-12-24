//! The timeline. At rest it is a line in the control row that rises where the clip is loud. Under the pointer it shows
//! that moment. While trimming it opens up into a filmstrip, with the cut marked in yellow.

use std::path::{Path, PathBuf};

use eframe::egui::epaint::{BandPoint, BandShape, RectShape};
use eframe::egui::{
    lerp, pos2, vec2, Color32, ColorImage, Context, CornerRadius, CursorIcon, Id, Painter, Pos2, Rangef, Rect, Response, Shape, Stroke, StrokeKind,
    TextureHandle, TextureOptions, Ui,
};

use crate::clock::{clock, Detail};
use crate::input::GROUND;
use crate::peek::{For, Peek, Picture};
use crate::reel::Preview;
use crate::scan::Ridge;
use crate::theme::{self, MARKER, T1};
use crate::transport::Now;
use crate::trim::{snap, Trim};
use crate::motion;

/// How high the ridge stands: at rest, and under the pointer or over the filmstrip. The line it stands on is part of it.
const LOW: f32 = 14.0;
pub const HIGH: f32 = 26.0;
const FLOOR: f32 = 3.0;
/// The shadow around it on the picture: how far out, and how dark.
const LIFTED: [(f32, f32); 5] = [(1.0, 42.0), (2.0, 26.0), (3.0, 17.0), (4.5, 10.0), (6.0, 5.0)];
/// A clip longer than `LONG` seconds shows `SPAN` of them while trimming, or a cut of ten seconds would be a sliver.
/// A line below the strip then stands for the whole clip.
pub const LONG: f64 = 180.0;
const SPAN: f64 = 120.0;
const HANDLE: f32 = 12.0;
const RAIL: f32 = 3.0;
/// How round the frame of the cut is on its inside.
const INNER: f32 = 3.0;
/// No more small pictures than this along the timeline, however wide the window is.
const MOST_CELLS: usize = 40;

#[derive(Clone, Copy)]
pub struct View<'a> {
    pub path: &'a Path,
    pub now: Now,
    pub ridge: Option<&'a Ridge>,
    pub trim: Option<Trim>,
    /// where a cut would really start, if that isn't the start marker
    pub lead_in: Option<f64>,
    /// where cuts have to start, for the marker to snap to
    pub keyframes: &'a [f64],
    /// width over height
    pub shape: f32,
    /// small pictures of all of it, as far as they have been read
    pub preview: Option<&'a Preview>,
}

pub struct Place {
    /// in the control row; its lower edge is what the ridge stands on
    pub rest: Rect,
    /// while trimming
    pub strip: Rect,
    /// where the line for the whole of a long clip can be caught while trimming; it runs through the middle
    pub whole: Rect,
    /// how far it has opened from one into the other, 0-1
    pub open: f32,
    /// how far down it can be caught in the row
    pub foot: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Does {
    Nothing,
    Seek(f64),
    Start(f64),
    End(f64),
}

#[derive(Clone, Copy)]
enum Held {
    Playhead,
    /// that too, by the line for the whole clip
    Whole,
    /// `offset` from the pointer to the marker, so that it doesn't jump when caught; `press` is where that was
    Marker { start: bool, offset: f32, press: f32, moved: bool, caught: Option<f32> },
}

/// A picture in the filmstrip.
struct Still {
    asked: f64,
    exact: bool,
    landed: f64,
    texture: TextureHandle,
}

#[derive(Default)]
pub struct Timeline {
    held: Option<Held>,
    /// where the playhead was when that began
    origin: f64,
    told: Option<Does>,
    hovered: bool,
    /// the pointer is over the line for the whole clip
    on_line: bool,
    /// the picture over the pointer, and its number among the small ones if it is one of them
    over: Option<(Option<usize>, TextureHandle)>,
    film: Vec<Still>,
    /// what the pictures were last asked for: the clip, seconds per cell, first and last cell
    film_for: Option<(PathBuf, f64, i64, i64)>,
    /// where the stretch shown of a long clip begins
    from: f64,
    was_trimming: bool,
    /// the last ridge drawn: from, to, how many columns
    drawn: Option<([f64; 2], usize, Vec<f32>)>,
    /// and the shadow around it, for as long as that is the same
    lifted: Option<Lifted>,
}

/// The shadow around the ridge, and what it was made for: where it lies, how tall and how dark it is, and the heights.
struct Lifted {
    by: ([f32; 5], Vec<f32>),
    shapes: Vec<Shape>,
}

/// Between times and places.
#[derive(Clone, Copy)]
struct Scale {
    x: Rangef,
    from: f64,
    to: f64,
}

impl Scale {
    fn x(&self, t: f64) -> f32 {
        self.x.min + self.x.span() * ((t - self.from) / (self.to - self.from)) as f32
    }

    fn t(&self, x: f32) -> f64 {
        self.from + (self.to - self.from) * f64::from((x - self.x.min) / self.x.span())
    }
}

impl Timeline {
    /// Another clip is open.
    pub fn reset(&mut self) {
        *self = Timeline::default();
    }

    pub fn is_held(&self) -> bool {
        self.held.is_some()
    }

    pub fn is_marker_held(&self) -> bool {
        matches!(self.held, Some(Held::Marker { .. }))
    }

    /// Let go of the playhead or marker without having moved it. Returns where the playhead came from.
    pub fn cancel(&mut self) -> Option<f64> {
        self.held.take().map(|_| self.origin)
    }

    /// For a test: the moment under the pointer, and what stands for it.
    #[cfg(feature = "robot")]
    pub fn told_over(&self) -> String {
        match &self.over {
            None => "\"shown\": null".to_owned(),
            Some((Some(number), _)) => format!("\"shown\": \"small {number}\""),
            Some((None, texture)) => format!("\"shown\": \"large {:?}\"", texture.id()),
        }
    }

    /// The loudness is that of another track from now on.
    pub fn forget_ridge(&mut self) {
        self.drawn = None;
    }

    /// The loudness has just arrived: it rises out of the line.
    pub fn rise(&mut self, ctx: &Context) {
        self.forget_ridge();
        motion::restart(ctx, Id::unique("ridge-rise"), 0.0);
    }

    /// A picture asked for here has arrived.
    pub fn take(&mut self, ctx: &Context, picture: Picture) {
        if picture.what == For::Pointer {
            // one that comes too late would be a step back from a small one of the moment
            if self.over.as_ref().is_none_or(|(number, _)| number.is_none()) {
                self.put_over(ctx, None, picture.image);
            }
            return;
        }
        let now = ctx.input(|i| i.time);
        let texture = ctx.load_texture("film", picture.image, TextureOptions::LINEAR);
        match self.film.iter_mut().find(|s| s.asked == picture.asked) {
            // the exact frame after its keyframe: no second fade
            Some(still) if still.exact && !picture.exact => {}
            Some(still) => (still.texture, still.exact) = (texture, picture.exact),
            None => self.film.push(Still { asked: picture.asked, exact: picture.exact, landed: now, texture }),
        }
    }

    fn put_over(&mut self, ctx: &Context, number: Option<usize>, image: ColorImage) {
        match &mut self.over {
            Some((shown, texture)) => {
                *shown = number;
                texture.set(image, TextureOptions::LINEAR);
            }
            None => self.over = Some((number, ctx.load_texture("over", image, TextureOptions::LINEAR))),
        }
    }

    pub fn show(&mut self, ui: &mut Ui, view: &View, place: &Place, peek: &Peek) -> Does {
        let duration = view.now.duration;
        if duration <= 0.0 || place.rest.width() < 40.0 {
            (self.held, self.hovered) = (None, false);
            return Does::Nothing;
        }
        let trimming = view.trim.is_some();
        let scale = self.scale(ui, view, place);
        let id = Id::unique("timeline");
        let hit = if trimming {
            place.strip.expand2(vec2(HANDLE + 2.0, 6.0))
        } else {
            Rect::from_x_y_ranges(place.rest.x_range().expand(6.0), place.rest.bottom() - 30.0..=place.foot)
        };
        let response = ui.interact(hit, id, GROUND);
        let whole = Scale { x: place.whole.x_range(), from: 0.0, to: duration };
        let line = (trimming && duration > LONG).then(|| ui.interact(place.whole.expand2(vec2(6.0, 0.0)), Id::unique("whole-clip"), GROUND));
        let (pressed, down, pointer, alt) = ui.input(|i| {
            let p = &i.pointer;
            (p.primary_pressed(), p.primary_down(), p.interact_pos().or(p.latest_pos()), i.modifiers.alt)
        });
        let marker_under = |x: f32| {
            let t = view.trim?;
            let Some(anchor) = t.anchor else { return marker_at(x, scale.x(t.start), scale.x(t.end)) };
            // the other end is still on the playhead, and next to this one is where that starts out: only by its handle
            let (start, at) = (t.start >= anchor, scale.x(anchor));
            let handle = if start { at - HANDLE - 2.0..=at - 1.0 } else { at + 1.0..=at + HANDLE + 2.0 };
            handle.contains(&x).then_some(start)
        };

        let mut does = Does::Nothing;
        if let Some(at) = pointer {
            let taken = |r: &Response| (pressed && r.is_pointer_button_down_on()) || (r.clicked() && self.held.is_none());
            if line.as_ref().is_some_and(taken) {
                (self.origin, self.told, self.held) = (view.now.position, None, Some(Held::Whole));
            } else if taken(&response) {
                self.origin = view.now.position;
                self.told = None;
                self.held = Some(match (marker_under(at.x), view.trim) {
                    (Some(start), Some(t)) => {
                        let marker = scale.x(if start { t.start } else { t.end });
                        Held::Marker { start, offset: marker - at.x, press: at.x, moved: false, caught: None }
                    }
                    _ => Held::Playhead,
                });
            }
            does = self.drag(at.x, alt, view, &scale, &whole);
            if self.told == Some(does) {
                does = Does::Nothing;
            } else if does != Does::Nothing {
                self.told = Some(does);
            }
        }
        if !down {
            self.held = None;
        }

        self.hovered = response.hovered() || self.held.is_some();
        self.on_line = line.is_some_and(|line| line.hovered());
        let over = pointer.filter(|_| (response.hovered() || self.on_line) && self.held.is_none());
        // the picture behind takes a moment to follow the playhead; the small one is there at once
        let along = pointer.filter(|_| matches!(self.held, Some(Held::Playhead | Held::Whole)));
        let on_line = self.on_line || matches!(self.held, Some(Held::Whole));
        let on_marker = match self.held {
            Some(Held::Marker { .. }) => true,
            Some(Held::Playhead | Held::Whole) => false,
            None => over.is_some_and(|at| !self.on_line && marker_under(at.x).is_some()),
        };
        if on_marker {
            ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal);
        }
        // drawn as it will be once the player has done it, or the playhead would trail the pointer by a frame
        let mut view = *view;
        match (does, &mut view.trim) {
            (Does::Seek(to), _) => view.now.position = to,
            (Does::Start(to), Some(trim)) => {
                trim.set_start(to);
                view.now.position = trim.start;
            }
            (Does::End(to), Some(trim)) => {
                trim.set_end(to, duration);
                view.now.position = trim.end;
            }
            _ => {}
        }
        // the strip goes along with what is held below it, in the same frame
        let scale = if matches!(self.held, Some(Held::Whole)) { self.scale(ui, &view, place) } else { scale };
        self.paint(ui, &view, place, &scale, peek);
        if duration > LONG && place.open > 0.0 {
            paint_whole(ui, &view, place, &whole, [scale.from, scale.to], on_line);
        }
        match over.or(along).filter(|_| !on_marker) {
            Some(at) => self.show_moment(ui, &view, place, if on_line { &whole } else { &scale }, (at.x, on_line), peek),
            None => {
                self.over = None;
                peek.stop_hover();
            }
        }
        does
    }

    /// What the pointer at `x` does to what it holds.
    fn drag(&mut self, x: f32, alt: bool, view: &View, scale: &Scale, whole: &Scale) -> Does {
        let duration = view.now.duration;
        match &mut self.held {
            None => Does::Nothing,
            Some(Held::Whole) => Does::Seek(whole.t(x).clamp(0.0, duration)),
            Some(Held::Playhead) => Does::Seek(scale.t(x).clamp(0.0, duration)),
            Some(Held::Marker { start, offset, press, moved, caught }) => {
                *moved |= (x - *press).abs() >= 2.0;
                if !*moved {
                    return Does::Nothing;
                }
                let x = x + *offset;
                let ends = [scale.x(self.origin), scale.x(0.0), scale.x(duration)];
                let keyframes = view.keyframes.iter().map(|t| scale.x(*t)).filter(|_| *start);
                *caught = if alt { None } else { snap(x, ends.into_iter().chain(keyframes), *caught) };
                let to = scale.t(caught.unwrap_or(x)).clamp(0.0, duration);
                if *start {
                    Does::Start(to)
                } else {
                    Does::End(to)
                }
            }
        }
    }

    /// The stretch of the clip there is room for. Opening into the filmstrip of a long clip, it closes in on the playhead.
    fn scale(&mut self, ui: &Ui, view: &View, place: &Place) -> Scale {
        let duration = view.now.duration;
        let x = Rangef::new(lerp(place.rest.left()..=place.strip.left(), place.open), lerp(place.rest.right()..=place.strip.right(), place.open));
        if duration <= LONG {
            return Scale { x, from: 0.0, to: duration };
        }
        let last = duration - SPAN;
        let trimming = view.trim.is_some();
        if trimming && (!self.was_trimming || matches!(self.held, Some(Held::Whole))) {
            self.from = (view.now.position - SPAN / 2.0).clamp(0.0, last);
        }
        self.was_trimming = trimming;
        if trimming {
            const MARGIN: f64 = SPAN / 20.0;
            let focus = match (self.held, view.trim) {
                (Some(Held::Marker { start, .. }), Some(t)) => if start { t.start } else { t.end },
                _ => view.now.position,
            };
            let mut by = (focus - self.from - MARGIN).min(0.0) + (focus - self.from - SPAN + MARGIN).max(0.0);
            if self.held.is_some() {
                // at the edge the clip scrolls along under what is held, at a speed that can still be steered
                let most = 40.0 * f64::from(ui.input(|i| i.stable_dt).min(0.05));
                by = by.clamp(-most, most);
            }
            if by != 0.0 && (0.0..=last).contains(&(self.from + by)) {
                ui.ctx().request_repaint();
            }
            self.from = (self.from + by).clamp(0.0, last);
        }
        let open = f64::from(place.open);
        Scale { x, from: self.from * open, to: duration + (self.from + SPAN - duration) * open }
    }

    fn paint(&mut self, ui: &Ui, view: &View, place: &Place, scale: &Scale, peek: &Peek) {
        let (p, ctx) = (ui.painter(), ui.ctx());
        let open = place.open;
        let px = 1.0 / ui.pixels_per_point();
        let strip = place.strip;
        if open > 0.0 {
            // grows out of the ridge's own place in the row
            let from = Rect::from_x_y_ranges(place.rest.x_range(), place.rest.bottom() - LOW..=place.rest.bottom());
            let frame = Rect::from_min_max(from.min.lerp(strip.min, open), from.max.lerp(strip.max, open));
            let mut faint = p.clone();
            faint.multiply_opacity(open);
            faint.rect_filled(frame, 6.0, theme::DIALOG);
            self.paint_film(&faint, ctx, view, frame, scale, peek);
            fade_up(&faint, frame.with_min_y(frame.bottom() - 34.0));
            faint.rect_stroke(frame, 6.0, Stroke::new(px, theme::shade(60.0)), StrokeKind::Outside);
        }

        // the ridge
        let grown = motion::spring(ctx, Id::unique("ridge-grown"), f32::from(self.hovered && open == 0.0), 0.13);
        let tall = lerp(lerp(LOW..=HIGH, grown)..=HIGH, open);
        let foot = lerp(place.rest.bottom()..=strip.bottom(), open);
        let snapped = |x: f32| (x / px).round() * px;
        let head = snapped(scale.x(view.now.position));
        let played = Color32::WHITE.lerp_to_gamma(theme::veil(86.0), open);
        let ahead = theme::veil(lerp(42.0..=86.0, open));
        let top = match view.ridge {
            Some(ridge) => {
                let rise = motion::spring(ctx, Id::unique("ridge-rise"), 1.0, 0.24);
                let count = (scale.x.span() / px).round().max(4.0) as usize;
                let key = ([scale.from, scale.to], count);
                if self.drawn.as_ref().is_none_or(|(span, n, _)| (*span, *n) != key) {
                    self.drawn = Some((key.0, count, ridge.columns(scale.from, scale.to, count)));
                }
                let heights = &self.drawn.as_ref().expect("just made").2;
                // over the pictures of the strip it has a dark ground already
                lift_ridge(&mut self.lifted, p, scale.x, foot, heights, (tall - FLOOR) * rise, 1.0 - open);
                paint_ridge(p, scale.x, foot, heights, (tall - FLOOR) * rise, head, [played, ahead], 7.0 * open);
                foot - lerp(FLOOR..=tall, rise)
            }
            None => {
                // a plain line, with a knob to take hold of
                let thick = lerp(FLOOR..=5.0, grown);
                let line = Rect::from_x_y_ranges(scale.x, foot - FLOOR / 2.0 - thick / 2.0..=foot - FLOOR / 2.0 + thick / 2.0);
                // under the pictures it would say nothing
                let mut p = p.clone();
                p.multiply_opacity(1.0 - open);
                for (out, dark) in LIFTED {
                    p.rect_filled(line.expand(out), thick / 2.0 + out, theme::shade(dark));
                }
                p.rect_filled(line, thick / 2.0, ahead);
                p.rect_filled(line.with_max_x(head.clamp(line.left(), line.right())), thick / 2.0, played);
                if grown > 0.01 && open == 0.0 {
                    p.circle(pos2(head, line.center().y), 6.0 * grown, T1, Stroke::new(1.0, theme::shade(35.0)));
                }
                line.top()
            }
        };

        // where it was taken from, unless a long clip has moved on from there
        if let Some(x) = self.held.map(|_| snapped(scale.x(self.origin))).filter(|x| scale.x.contains(*x) && !on_playhead(view, place, scale, *x)) {
            hair(p, x, Rangef::new(top, foot), px, 50.0);
        }
        if let Some(trim) = &view.trim {
            let mut faint = p.clone();
            faint.multiply_opacity(open);
            paint_cut(&faint, strip, scale, trim, view.lead_in, px);
            if let Some(Held::Marker { start, .. }) = self.held {
                let t = if start { trim.start } else { trim.end };
                let x = scale.x(t) + if start { -HANDLE / 2.0 } else { HANDLE / 2.0 };
                time_pill(&faint, ctx, pos2(x, strip.top() - 14.0), &clock(t, Detail::Exact));
            }
        }
        // the playhead. Never eased: it is where it is
        if view.ridge.is_some() || open > 0.0 || grown <= 0.01 {
            let ends = Rangef::new(lerp(top - 3.0..=strip.top() - 7.0, open), lerp(foot + 4.0..=strip.bottom() + 7.0, open));
            if scale.x.expand(1.0).contains(head) {
                let line = Rect::from_x_y_ranges(head - 1.0..=head + 1.0, ends);
                p.rect_filled(line.expand(1.0), 2.0, theme::shade(55.0));
                p.rect_filled(line, 1.0, Color32::WHITE);
            }
        }
    }

    fn paint_film(&mut self, p: &Painter, ctx: &Context, view: &View, frame: Rect, scale: &Scale, peek: &Peek) {
        let full = (scale.to - scale.from).max(0.001);
        // counted for the open strip, whatever is on screen while it opens
        let whole = if view.now.duration <= LONG { view.now.duration } else { SPAN };
        let count = (p.clip_rect().width().min(4000.0) / (56.0 * view.shape)).ceil().clamp(1.0, MOST_CELLS as f32);
        let each = whole / f64::from(count);
        let (first, last) = ((scale.from / each).floor() as i64, ((scale.to / each).ceil() as i64 - 1).max(0));
        let last = last.min((view.now.duration / each).ceil() as i64 - 1).max(first);
        let middle = |i: i64| ((i as f64 + 0.5) * each).min(view.now.duration);

        let now = ctx.input(|i| i.time);
        if let Some(preview) = view.preview.filter(|_| view.trim.is_some()) {
            for t in (first..=last).map(middle) {
                if !self.film.iter().any(|s| s.asked == t && s.exact) {
                    if let Some(image) = preview.at(t).and_then(|number| preview.image(number)) {
                        self.film.retain(|s| s.asked != t);
                        self.film.push(Still { asked: t, exact: true, landed: now, texture: ctx.load_texture("film", image, TextureOptions::LINEAR) });
                    }
                }
            }
        }
        let wanted = (view.path.to_path_buf(), each, first, last);
        // not while it is still closing in on its two minutes
        if full <= whole * 1.01 && view.trim.is_some() && self.film_for.as_ref() != Some(&wanted) {
            let has = |t: f64, exact: bool| self.film.iter().any(|s| s.asked == t && (s.exact || !exact));
            let cells = || (first..=last).map(middle);
            let quick = cells().filter(|t| !has(*t, false)).map(|t| (view.path.to_path_buf(), t, false));
            let exact = cells().filter(|t| !has(*t, true)).map(|t| (view.path.to_path_buf(), t, true));
            let px = p.pixels_per_point();
            let tall = (56.0 * px).ceil();
            peek.row(For::Film, quick.chain(exact).collect::<Vec<_>>(), [(tall * view.shape.max(1.0)).ceil() as u32, tall as u32]);
            self.film_for = Some(wanted);
            if self.film.len() > 200 {
                let near = (scale.from + scale.to) / 2.0;
                self.film.sort_by(|a, b| (a.asked - near).abs().total_cmp(&(b.asked - near).abs()));
                self.film.truncate(120);
            }
        }

        for i in first..=last {
            let t = middle(i);
            let away = |s: &Still| (s.asked - t).abs();
            // until its own is there, the picture of a neighbour from another width of the window
            let Some(still) = self.film.iter().min_by(|a, b| away(a).total_cmp(&away(b))).filter(|s| away(s) < each * 1.5) else { continue };
            let shown = (((now - still.landed) / 0.12) as f32).clamp(0.0, 1.0);
            if shown < 1.0 {
                ctx.request_repaint();
            }
            let cell = Rect::from_x_y_ranges(scale.x(i as f64 * each)..=scale.x((i + 1) as f64 * each), frame.y_range()).intersect(frame);
            if cell.width() < 0.5 {
                continue;
            }
            let round = |on: bool| if on { 6 } else { 0 };
            let (left, right) = (cell.left() <= frame.left() + 0.5, cell.right() >= frame.right() - 0.5);
            let corners = CornerRadius { nw: round(left), sw: round(left), ne: round(right), se: round(right) };
            let picture = RectShape::filled(cell, corners, Color32::from_white_alpha((shown * 255.0) as u8));
            p.add(picture.with_texture(still.texture.id(), theme::crop(still.texture.resolution_vec2(), cell.size())));
        }
    }

    /// The line, the picture and the time over the pointer.
    fn show_moment(&mut self, ui: &Ui, view: &View, place: &Place, scale: &Scale, (x, on_line): (f32, bool), peek: &Peek) {
        let (p, ctx) = (ui.painter(), ui.ctx());
        let px = 1.0 / ui.pixels_per_point();
        let x = ((x.clamp(scale.x.min, scale.x.max)) / px).round() * px;
        let t = scale.t(x).clamp(0.0, view.now.duration);
        let foot = lerp(place.rest.bottom()..=place.strip.bottom(), place.open);
        let top = if place.open > 0.5 { place.strip.top() } else { foot - HIGH };
        let held = self.held.is_some();
        if !held {
            let tick = if on_line { Rangef::point(place.whole.center().y).expand(6.0) } else { Rangef::new(top, foot) };
            if on_line || !on_playhead(view, place, scale, x) {
                hair(p, x, tick, px, 70.0);
            }
        }

        let window = ctx.content_rect();
        let most = (window.width() / 8.0).clamp(160.0, 320.0);
        let most = vec2(most, 0.75 * most);
        let small = view.preview.and_then(|preview| {
            preview.want(t);
            Some((preview, preview.at(t)?))
        });
        match small {
            Some((preview, number)) => {
                peek.stop_hover();
                if self.over.as_ref().is_none_or(|(shown, _)| *shown != Some(number)) {
                    if let Some(image) = preview.image(number) {
                        self.put_over(ctx, Some(number), image);
                    }
                }
            }
            // the picture behind is all there is to go by
            None if held => {
                self.over = None;
                return peek.stop_hover();
            }
            None => {
                self.over.iter_mut().for_each(|(number, _)| *number = None);
                let fit = most * ui.pixels_per_point();
                peek.hover(view.path, t, [fit.x as u32, fit.y as u32]);
            }
        }
        let fine = view.now.duration < 60.0 || (view.trim.is_some() && !on_line);
        let time = clock(t, if fine { Detail::Tenths } else { Detail::Seconds });
        let Some((_, texture)) = &self.over else {
            return time_pill(p, ctx, pos2(x, top - 20.0), &time);
        };
        // all of them at the same size, whatever they were read at
        let size = if view.shape * most.y > most.x { vec2(most.x, most.x / view.shape) } else { vec2(most.y * view.shape, most.y) };
        let left = (x - size.x / 2.0).clamp(window.left() + 8.0, (window.right() - 8.0 - size.x).max(window.left() + 8.0));
        let rect = Rect::from_min_size(pos2((left / px).round() * px, ((top - 10.0 - size.y) / px).round() * px), size);
        if rect.top() < window.top() + 8.0 {
            return time_pill(p, ctx, pos2(x, top - 20.0), &time);
        }
        let shadow = eframe::egui::Shadow { offset: [0, 6], blur: 20, spread: 0, color: theme::shade(50.0) };
        p.add(shadow.as_shape(rect, 6.0));
        p.add(RectShape::filled(rect, 6.0, Color32::WHITE).with_texture(texture.id(), Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0))));
        p.rect_stroke(rect, 6.0, Stroke::new(px, theme::veil(12.0)), StrokeKind::Inside);
        time_pill(p, ctx, pos2(rect.center().x, rect.bottom() - 15.0), &time);
    }
}

/// Which marker the pointer can take hold of: true for the start. Biased inwards, where there is room.
fn marker_at(x: f32, start: f32, end: f32) -> Option<bool> {
    let on_start = (start - 14.0..=start + 10.0).contains(&x);
    let on_end = (end - 10.0..=end + 14.0).contains(&x);
    match (on_start, on_end) {
        (false, false) => None,
        (true, true) => Some((x - start).abs() < (x - end).abs()),
        (start, _) => Some(start),
    }
}

/// `heights` side by side over `x`, standing on `foot`, brighter as far as it has played. `round`: the lower corners.
#[allow(clippy::too_many_arguments)]
fn paint_ridge(p: &Painter, x: Rangef, foot: f32, heights: &[f32], tall: f32, head: f32, [played, ahead]: [Color32; 2], round: f32) {
    if heights.len() < 4 {
        return;
    }
    let step = x.span() / heights.len() as f32;
    let point = |i: usize| {
        let at = (i as f32 + 0.5) * step;
        let into = (round - at.min(x.span() - at)).max(0.0);
        let foot = foot - (round - (round * round - into * into).sqrt());
        BandPoint::new(x.min + at, (foot - FLOOR - heights[i] * tall).min(foot)..=foot)
    };
    if played == ahead {
        p.add(Shape::Band(BandShape::filled((0..heights.len()).map(point).collect(), played)));
        return;
    }
    let at = (((head - x.min) / step).round().max(0.0) as usize).clamp(2, heights.len() - 2);
    p.add(Shape::Band(BandShape::filled((0..at).map(point).collect(), played)));
    p.add(Shape::Band(BandShape::filled((at - 1..heights.len()).map(point).collect(), ahead)));
}

/// A soft shadow close around the ridge, for it to stand out from any picture.
fn lift_ridge(last: &mut Option<Lifted>, p: &Painter, x: Rangef, foot: f32, heights: &[f32], tall: f32, alpha: f32) {
    if heights.len() < 4 || alpha <= 0.0 {
        return;
    }
    let by = [x.min, x.max, foot, tall, alpha];
    if last.as_ref().is_none_or(|last| last.by.0 != by || last.by.1 != heights) {
        *last = Some(Lifted { by: (by, heights.to_vec()), shapes: around_ridge(x, foot, heights, tall, alpha) });
    }
    p.extend(last.iter().flat_map(|last| last.shapes.iter().cloned()));
}

fn around_ridge(x: Rangef, foot: f32, heights: &[f32], tall: f32, alpha: f32) -> Vec<Shape> {
    let step = x.span() / heights.len() as f32;
    LIFTED.into_iter().map(|(out, dark)| {
        // round every point of it, and so round the peaks as well
        let near = (out / step) as usize;
        let around: Vec<f32> = (0..=near).map(|k| (out * out - (k as f32 * step).powi(2)).max(0.0).sqrt()).collect();
        let top = |i: usize| {
            let nearby = i.saturating_sub(near)..(i + near + 1).min(heights.len());
            nearby.map(|j| heights[j] * tall + around[i.abs_diff(j)]).fold(0.0, f32::max)
        };
        let mut points: Vec<Pos2> = (0..heights.len()).map(|i| pos2(x.min + (i as f32 + 0.5) * step, foot - FLOOR - top(i))).collect();
        points.insert(0, pos2(x.min - out, points[0].y));
        points.push(pos2(x.max + out, points[points.len() - 1].y));
        let points = fewer(&points).into_iter().map(|at| BandPoint::new(at.x, at.y..=foot + out)).collect();
        Shape::Band(BandShape::filled(points, theme::shade(dark * alpha)))
    }).collect()
}

/// Those of the points that a line needs to pass all of them by no more than a tenth of a point.
fn fewer(points: &[Pos2]) -> Vec<Pos2> {
    const OFF: f32 = 0.1;
    let mut kept: Vec<Pos2> = points.first().into_iter().copied().collect();
    // how steep it may be from the last one kept
    let (mut least, mut most) = (f32::NEG_INFINITY, f32::INFINITY);
    for pair in points.windows(2) {
        let (before, at) = (pair[0], pair[1]);
        let steep = |from: Pos2, off: f32| (at.y - from.y + off) / (at.x - from.x);
        let from = kept[kept.len() - 1];
        if (least..=most).contains(&steep(from, 0.0)) {
            (least, most) = (least.max(steep(from, -OFF)), most.min(steep(from, OFF)));
        } else {
            kept.push(before);
            (least, most) = (steep(before, -OFF), steep(before, OFF));
        }
    }
    kept.extend(points.last().filter(|_| points.len() > 1));
    kept
}

/// Whether a line there would lie on the playhead, or on the knob of a plain timeline.
fn on_playhead(view: &View, place: &Place, scale: &Scale, x: f32) -> bool {
    let reach = if view.ridge.is_some() || place.open > 0.0 { 2.0 } else { 7.0 };
    (x - scale.x(view.now.position)).abs() <= reach
}

/// A line one pixel wide, with a dark one on either side for bright pictures.
fn hair(p: &Painter, x: f32, y: Rangef, px: f32, strength: f32) {
    p.rect_filled(Rect::from_x_y_ranges(x - px..=x + 2.0 * px, y), 0.0, theme::shade(45.0));
    p.rect_filled(Rect::from_x_y_ranges(x..=x + px, y), 0.0, theme::veil(strength));
}

/// Everything outside the cut darker, and a yellow frame around it.
fn paint_cut(p: &Painter, strip: Rect, scale: &Scale, trim: &Trim, lead_in: Option<f64>, px: f32) {
    let inside = strip.x_range();
    let dark = theme::shade(45.0);
    let (from, to) = (scale.x(trim.start), scale.x(trim.end));
    if to < inside.min || from > inside.max {
        // all of it lies in another part of a long clip
        p.rect_filled(strip, 6.0, dark);
        return;
    }
    let x = |t: f64| inside.clamp(scale.x(t));
    let (start, end) = (inside.clamp(from), inside.clamp(to));
    // a marker out there has no handle: the frame is open on that side
    let (far_left, far_right) = (from < inside.min - 0.5, to > inside.max + 0.5);
    p.rect_filled(strip.with_max_x(start), CornerRadius { nw: 6, sw: 6, ne: 0, se: 0 }, dark);
    p.rect_filled(strip.with_min_x(end), CornerRadius { nw: 0, sw: 0, ne: 6, se: 6 }, dark);

    let rails = |p: &Painter, from: f32, to: f32, color: Color32| {
        if to > from {
            p.rect_filled(Rect::from_x_y_ranges(from..=to, strip.top() - RAIL..=strip.top()), 0.0, color);
            p.rect_filled(Rect::from_x_y_ranges(from..=to, strip.bottom()..=strip.bottom() + RAIL), 0.0, color);
        }
    };
    if let Some(from) = lead_in.map(x).filter(|_| !far_left) {
        // what a lossless cut takes along before the marker
        let to = start - HANDLE;
        if to - from > 1.0 {
            let part = Rect::from_x_y_ranges(from..=to, strip.y_range());
            let hatch = p.with_clip_rect(part.intersect(p.clip_rect()));
            let tall = part.height();
            let mut left = ((from - tall) / 8.0).floor() * 8.0;
            while left < to {
                hatch.line_segment([pos2(left, part.bottom()), pos2(left + tall, part.top())], Stroke::new(2.0, MARKER.gamma_multiply(0.75)));
                left += 8.0;
            }
            rails(p, from, to, MARKER.gamma_multiply(0.55));
        }
    }

    // while the end is still open, that side has no handle, only an edge that rides the playhead
    let (open_left, open_right) = trim.anchor.map_or((false, false), |a| (trim.start < a, trim.start >= a));
    let thick = |far: bool, open: bool| if far { 0.0 } else if open { RAIL } else { HANDLE };
    let left = start - thick(far_left, open_left);
    let right = end + thick(far_right, open_right);
    let outline = Rect::from_x_y_ranges(left..=right, strip.top() - RAIL..=strip.bottom() + RAIL);
    // the strip's own corners, and the rail around them
    let round = |far: bool, open: bool| if far { 0 } else if open { 1 } else { 9 };
    let (l, r) = (round(far_left, open_left), round(far_right, open_right));
    let corners = CornerRadius { nw: l, sw: l, ne: r, se: r };
    p.rect_stroke(outline, corners, Stroke::new(px, theme::shade(50.0)), StrokeKind::Outside);
    if end - start >= 4.0 {
        // yellow on a bright picture has no edge of its own
        p.rect_stroke(Rect::from_x_y_ranges(start..=end, strip.y_range()), INNER, Stroke::new(px, theme::shade(60.0)), StrokeKind::Inside);
    }
    if far_left || far_right {
        rails(p, start, end, MARKER);
    } else {
        p.rect_stroke(Rect::from_x_y_ranges(start..=end, strip.y_range()), INNER.min((end - start) / 2.0), Stroke::new(RAIL, MARKER), StrokeKind::Outside);
    }
    let side = |from: f32, to: f32, corners: CornerRadius| {
        let rect = Rect::from_x_y_ranges(from..=to, outline.y_range());
        p.rect_filled(rect, corners, MARKER);
        if to - from > RAIL {
            p.rect_filled(Rect::from_center_size(rect.center(), vec2(2.0, 18.0)), 1.0, theme::INK.gamma_multiply(0.85));
        }
    };
    if !far_left {
        side(left, start, CornerRadius { ne: 0, se: 0, ..corners });
    }
    if !far_right {
        side(end, right, CornerRadius { nw: 0, sw: 0, ..corners });
    }
}

/// The whole of a long clip as a line below the strip: the part that the strip shows, the cut, and the playhead.
fn paint_whole(ui: &Ui, view: &View, place: &Place, whole: &Scale, [from, to]: [f64; 2], lit: bool) {
    let mut p = ui.painter().clone();
    p.multiply_opacity(place.open);
    let y = place.whole.center().y;
    let grown = motion::fade(ui.ctx(), Id::unique("whole-lit"), lit, 0.08, 0.12);
    let line = |x: Rangef, thick: f32| Rect::from_x_y_ranges(x, y - thick / 2.0..=y + thick / 2.0);
    // in a recording of many hours two minutes would be too short to see
    let span = |from: f64, to: f64, least: f32| {
        let half = ((whole.x(to) - whole.x(from)) / 2.0).max(least / 2.0);
        let middle = ((whole.x(to) + whole.x(from)) / 2.0).clamp(whole.x.min + half, whole.x.max - half);
        Rangef::new(middle - half, middle + half)
    };
    let thick = lerp(2.0..=4.0, grown);
    for (out, dark) in LIFTED {
        p.rect_filled(line(whole.x, thick).expand(out), thick / 2.0 + out, theme::shade(dark));
    }
    p.rect_filled(line(whole.x, thick), thick / 2.0, theme::veil(24.0));
    if let Some(trim) = &view.trim {
        p.rect_filled(line(span(trim.start, trim.end, 2.0), thick), thick / 2.0, MARKER);
    }
    let shown = line(span(from, to, 12.0), thick + 4.0);
    p.rect_stroke(shown, 3.0, Stroke::new(1.0, theme::veil(80.0)), StrokeKind::Outside);
}

/// Dark towards the lower edge, for the ridge to stand out from the pictures.
fn fade_up(p: &Painter, rect: Rect) {
    let mut mesh = eframe::egui::Mesh::default();
    for (y, color) in [(rect.top(), Color32::TRANSPARENT), (rect.bottom(), theme::shade(62.0))] {
        mesh.colored_vertex(pos2(rect.left(), y), color);
        mesh.colored_vertex(pos2(rect.right(), y), color);
    }
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(1, 2, 3);
    p.add(mesh);
}

/// A time on a small dark plate, kept inside the window.
fn time_pill(p: &Painter, ctx: &Context, center: Pos2, time: &str) {
    let font = theme::text(12.0);
    let width = theme::figures_width(p, time, &font);
    let window = ctx.content_rect();
    let half = width / 2.0 + 6.0;
    let x = center.x.clamp(window.left() + 4.0 + half, (window.right() - 4.0 - half).max(window.left() + 4.0 + half));
    let plate = Rect::from_center_size(pos2(x, center.y), vec2(2.0 * half, 20.0));
    p.rect_filled(plate, 4.0, theme::shade(62.0));
    theme::figures(p, pos2(plate.left() + 6.0, plate.center().y), time, &font, T1);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_of_fewer_points_looks_the_same() {
        assert!(fewer(&[]).is_empty());
        assert_eq!(fewer(&[Pos2::ZERO]), [Pos2::ZERO]);
        // level, a steep rise, a round top and something jagged
        let y = |i: usize| match i {
            0..100 => 3.0,
            100..104 => 3.0 + 5.0 * (i - 99) as f32,
            104..300 => 23.0 - ((i as f32 - 200.0) / 30.0).powi(2),
            _ => (i * 7919 % 23) as f32,
        };
        let points: Vec<Pos2> = (0..400).map(|i| pos2(i as f32, y(i))).collect();
        let kept = fewer(&points);
        assert_eq!((kept[0], kept[kept.len() - 1]), (points[0], points[399]));
        assert!(kept.iter().filter(|at| at.x < 300.0).count() < 45, "{}", kept.len());
        for at in &points {
            let i = kept.partition_point(|kept| kept.x < at.x);
            let (a, b) = (kept[i.max(1) - 1], kept[i.max(1)]);
            let passes = lerp(a.y..=b.y, (at.x - a.x) / (b.x - a.x));
            assert!((passes - at.y).abs() < 0.101, "{at:?}: {passes}");
        }
    }

    #[test]
    fn the_shadow_around_the_ridge_is_made_once() {
        let (ctx, mut last) = (Context::default(), None);
        ctx.run_ui(eframe::egui::RawInput::default(), |ui| {
            let mut made = |tall: f32| {
                lift_ridge(&mut last, ui.painter(), Rangef::new(10.0, 210.0), 90.0, &[0.2, 0.9, 0.1, 0.4, 0.4], tall, 1.0);
                let Shape::Band(band) = &last.as_ref().unwrap().shapes[4] else { panic!("a band") };
                (band.points.as_ptr(), band.points.iter().map(|at| at.y.min).fold(f32::MAX, f32::min))
            };
            let (first, again, taller) = (made(10.0), made(10.0), made(20.0));
            assert_eq!(first, again);
            // the highest column, and the shadow as far beyond it as it goes
            assert!((first.1 - (90.0 - FLOOR - 9.0 - 6.0)).abs() < 0.2 && (taller.1 - (90.0 - FLOOR - 18.0 - 6.0)).abs() < 0.2, "{first:?} {taller:?}");
        })
        .textures_delta
        .clear();
    }

    #[test]
    fn the_nearer_marker_is_caught() {
        assert_eq!(marker_at(100.0, 100.0, 300.0), Some(true));
        assert_eq!(marker_at(310.0, 100.0, 300.0), Some(false));
        assert_eq!(marker_at(200.0, 100.0, 300.0), None);
        // close together, both still within reach
        assert_eq!(marker_at(103.0, 100.0, 108.0), Some(true));
        assert_eq!(marker_at(106.0, 100.0, 108.0), Some(false));
    }

    #[test]
    fn pictures_are_cropped_not_squeezed() {
        let wide = theme::crop(vec2(160.0, 90.0), vec2(45.0, 45.0));
        assert_eq!((wide.height(), (wide.width() * 16.0 / 9.0 * 1000.0).round()), (1.0, 1000.0));
        let tall = theme::crop(vec2(90.0, 160.0), vec2(90.0, 90.0));
        assert_eq!((tall.width(), tall.height()), (1.0, 0.5625));
    }

    #[test]
    fn times_and_places_agree() {
        let s = Scale { x: Rangef::new(100.0, 500.0), from: 60.0, to: 180.0 };
        assert_eq!(s.x(120.0), 300.0);
        assert_eq!(s.t(300.0), 120.0);
    }
}
