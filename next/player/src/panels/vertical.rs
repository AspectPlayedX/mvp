//! An upright video out of a piece of the picture: the clip with a 9:16 frame on it that is pulled to where it matters.

use eframe::egui::{CursorIcon, EventFilter, Modifiers, TextureHandle};
use recoder::{Picture, VERTICAL};

use super::*;
use crate::later::Later;

/// How high the picture is read, in pixels.
const TALL: u32 = 1080;
/// It stays in the middle when it comes this near, in points.
const NEAR: f32 = 6.0;
/// An arrow key goes so far, of the whole way.
const STEP: f64 = 0.02;

pub struct VerticalForm {
    source: PathBuf,
    /// only this much of it
    pub part: Option<CutOptions>,
    /// the audio tracks that go in, counted from 0
    pub tracks: Vec<usize>,
    /// where the frame is: 0 at the left or the top, 1 at the other end
    pub at: f64,
    /// where the pointer has hold of it, from its middle
    held: Option<f32>,
    moment: f64,
    look: Later<Result<Picture, String>>,
    shown: Option<TextureHandle>,
}

impl VerticalForm {
    /// `moment`: what the clip is shown at, in seconds.
    pub fn new(source: PathBuf, moment: f64) -> Self {
        VerticalForm { source, part: None, tracks: vec![0], at: 0.5, held: None, moment, look: Later::default(), shown: None }
    }

    pub fn of(mut self, part: Option<CutOptions>) -> Self {
        if let Some(cut) = &part {
            self.moment = self.moment.clamp(cut.start, (cut.end - 0.05).max(cut.start));
        }
        self.part = part;
        self
    }

    pub fn hearing(self, tracks: Vec<usize>) -> Self {
        VerticalForm { tracks, ..self }
    }

    /// Beside the clip, or where the cut would have gone.
    pub fn target(&self) -> PathBuf {
        recoder::beside(self.part.as_ref().map_or(&self.source, |cut| &cut.target), " - Vertical")
    }

    fn keep_up(&mut self, ctx: &Context, tools: &Tools, info: &MediaInfo) {
        let (tools, info, at) = (tools.clone(), info.clone(), self.moment);
        self.look.ask(ctx, move || recoder::grab_small_frame(&tools, &info, at, TALL));
        if self.look.poll() {
            if let Some(Ok(picture)) = self.look.get() {
                self.shown = Some(super::blur::texture(ctx, picture));
                self.look = Later::Here(Err(String::new()));
            }
        }
    }

    /// The clip in `place`, dark where nothing of it is kept. `share`: how much of its width and height is.
    fn stage(&mut self, ui: &mut Ui, place: Rect, share: Option<(f64, f64)>) {
        let id = ui.scope_id().with("frame");
        let response = ui.interact(place, id, if share.is_some() { Sense::click_and_drag() } else { Sense::hover() });
        ui.painter().rect_filled(place, 6.0, theme::veil(5.0));
        let whole = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
        if let Some(picture) = &self.shown {
            ui.painter().image(picture.id(), place, whole, Color32::WHITE);
        } else if let Some(Err(why)) = self.look.get() {
            ui.painter().text(place.center(), Align2::CENTER_CENTER, why, theme::text(12.0), T2);
        }
        let Some((wide, high)) = share else {
            response.widget_info(|| WidgetInfo::labeled(Role::Image, true, "Preview"));
            return;
        };
        let size = vec2(place.width() * wide as f32, place.height() * high as f32);
        let across = wide < 1.0;
        let along = |v: Vec2| if across { v.x } else { v.y };
        let way = along(place.size() - size).max(1.0);
        let at = |share: f64| Rect::from_min_size(place.min + if across { vec2(way * share as f32, 0.0) } else { vec2(0.0, way * share as f32) }, size);

        if let Some(pointer) = response.interact_pointer_pos().filter(|_| response.is_pointer_button_down_on()) {
            let frame = at(self.at);
            // beside it, its middle comes to the pointer
            let held = *self.held.get_or_insert(if frame.contains(pointer) { along(pointer - frame.center()) } else { 0.0 });
            let to = along(pointer - place.min) - held - along(size) / 2.0;
            self.at = f64::from(if (to - way / 2.0).abs() < NEAR { 0.5 } else { (to / way).clamp(0.0, 1.0) });
            ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
        } else {
            self.held = None;
            if response.hovered() {
                ui.ctx().set_cursor_icon(CursorIcon::Grab);
            }
        }
        if response.has_focus() {
            ui.memory_mut(|m| m.set_focus_lock_filter(id, EventFilter { horizontal_arrows: across, vertical_arrows: !across, ..Default::default() }));
            let (less, more) = if across { (Key::ArrowLeft, Key::ArrowRight) } else { (Key::ArrowUp, Key::ArrowDown) };
            let steps = ui.input_mut(|i| i.count_and_consume_key(Modifiers::NONE, more) as f64 - i.count_and_consume_key(Modifiers::NONE, less) as f64);
            self.at = (self.at + steps * STEP).clamp(0.0, 1.0);
        }
        response.widget_info(|| WidgetInfo::slider(ui.is_enabled(), (self.at * 100.0).round(), "Frame"));

        let frame = at(self.at);
        let gone = if across { [place.with_max_x(frame.left()), place.with_min_x(frame.right())] } else { [place.with_max_y(frame.top()), place.with_min_y(frame.bottom())] };
        for side in gone.into_iter().filter(Rect::is_positive) {
            ui.painter().rect_filled(side, 0.0, theme::shade(62.0));
        }
        if self.held.is_some() && self.at == 0.5 {
            // it has caught on the middle
            let (a, b) = if across { (frame.center_top(), frame.center_bottom()) } else { (frame.left_center(), frame.right_center()) };
            ui.painter().line_segment([a, b], Stroke::new(1.0, theme::veil(50.0)));
        }
        ui.painter().rect_stroke(frame, 2.0, Stroke::new(2.0, T1), StrokeKind::Inside);
        theme::focus_ring(ui, &response, place, 2.0);
    }
}

pub enum VerticalAction {
    Cancel,
    Crop,
}

pub fn vertical(ui: &mut Ui, form: &mut VerticalForm, known: Known, settings: &mut Settings, encoders: Option<&EncoderInfo>, tools: Option<&Tools>) -> Option<VerticalAction> {
    let problem = picture_problem(known);
    let facts = known.and_then(|k| k.as_ref().ok()).filter(|_| problem.is_none());
    let video = facts.and_then(|f| f.info.video.as_ref());
    if let (Some(tools), Some(facts), Some(_)) = (tools, facts, video) {
        form.keep_up(ui.ctx(), tools, &facts.info);
    }
    let after = video.map(|v| format!(" · {} × {} · {} fps", v.width, v.height, v.fps.round())).unwrap_or_default();
    let (name, after, color) = about(&form.source, form.part.as_ref(), after);
    let share = video.and_then(|v| recoder::vertical_frame(v.width, v.height));
    let pressed = page(ui, "Vertical crop", Some((&name, &after, color)), |ui| {
        let shape = video.map_or(vec2(16.0, 9.0), |v| vec2(v.width.max(1) as f32, v.height.max(1) as f32));
        // all of the dialog without scrolling, if the window has room for that
        let (wide, view) = (ui.available_width(), ui.clip_rect().height() - 2.0 * RING);
        let least = view.clamp(48.0, 120.0);
        let high = (view - GAP - ROW).clamp(least, (wide * 9.0 / 16.0).max(least));
        let (_, room) = ui.allocate_space(vec2(wide, high));
        let size = shape * (room.width() / shape.x).min(room.height() / shape.y);
        form.stage(ui, Rect::from_center_size(room.center(), size), share);
        encoder_row(ui, &mut settings.hardware, CodecKey::H264, encoders, None);

        let outcome = match (problem, video, share) {
            (Some((says, detail)), ..) => Outcome::error(says, detail),
            (_, None, _) => Outcome::UNKNOWN,
            (.., None) => Outcome::error("Already vertical", ""),
            (_, Some(v), Some((wide, high))) => {
                let from = [(v.width, wide), (v.height, high)].map(|(side, share)| (f64::from(side) * share).round());
                Outcome::new(format!("{} × {} · {} fps", VERTICAL.0, VERTICAL.1, v.fps.round().min(60.0)), format!("From {} × {}", from[0], from[1]))
            }
        };
        let possible = problem.is_none() && (video.is_none() || share.is_some());
        Foot { enabled: possible, ..Foot::new("Crop", outcome) }
    });
    pressed.map(|pressed| if pressed == Pressed::Bright { VerticalAction::Crop } else { VerticalAction::Cancel })
}
