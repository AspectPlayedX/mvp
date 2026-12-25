//! Clips pulled off a list: onto a folder here, which moves them, or, on Windows and on a Mac, out of the window into another program, which
//! gets copies.

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use eframe::egui::epaint::RectShape;
use eframe::egui::{self, vec2, Align2, Context, CursorIcon, Id, Key, Order, PointerButton, Pos2, Rect, Response, Stroke, StrokeKind, TextureId, Ui, Vec2};

use super::start::Thumbnail;
use super::{Facts, Player};
use crate::folder::in_bin;
use crate::input::fresh;
use crate::native::DRAGS_OUT;
use crate::theme::{self, T1};

/// Points the pointer has to go before it is no longer a click.
const FAR: f32 = 6.0;
/// The picture under the pointer.
const GHOST: Vec2 = vec2(112.0, 63.0);
/// The system takes a moment to take them over.
const TAKING: Duration = Duration::from_millis(500);

pub struct Pull {
    files: Rc<[PathBuf]>,
    /// the clip that was caught: its texture, and how much of that is seen
    picture: Option<(TextureId, Rect)>,
    /// they have left the window, and are the system's to look after, since then
    out: Option<Instant>,
}

/// The pointer with the clips under it, for the folders to look at.
#[derive(Clone)]
pub struct Over {
    at: Pos2,
    files: Rc<[PathBuf]>,
}

impl Over {
    /// Whether they would go in there: the pointer is on it, and they aren't in there already.
    pub fn into(&self, ui: &Ui, place: Rect, dir: &Path) -> bool {
        place.intersect(ui.clip_rect()).contains(self.at) && self.files.iter().any(|file| file.parent() != Some(dir))
    }

    /// How fast to scroll a list for the pointer near its upper or lower end, in points a second.
    pub fn scrolls(&self, body: Rect) -> f32 {
        const NEAR: f32 = 40.0;
        if !body.contains(self.at) {
            return 0.0;
        }
        let (above, below) = (NEAR - (self.at.y - body.top()), NEAR - (body.bottom() - self.at.y));
        (above.max(0.0) - below.max(0.0)) * 20.0
    }
}

/// Whether this is being pulled away rather than clicked. A press that takes long doesn't make it so.
pub fn is_pulled(ui: &Ui, response: &Response) -> bool {
    let from = ui.input(|i| i.pointer.press_origin().zip(i.pointer.latest_pos()));
    response.dragged_by(PointerButton::Primary) && from.is_some_and(|(from, at)| from.distance(at) >= FAR)
}

/// Around a folder that would take them.
pub fn welcome(ui: &Ui, place: Rect) {
    ui.painter().rect_filled(place, 6.0, theme::veil(14.0));
    ui.painter().rect_stroke(place, 6.0, Stroke::new(2.0, T1), StrokeKind::Inside);
}

impl Player {
    /// This clip was caught and pulled; and with it all that are selected, if it is one of those.
    pub(super) fn pull(&mut self, file: &Path, picture: Option<&Thumbnail>) {
        // out of the bin there is one way, which is Restore
        if self.pull.is_some() || in_bin(file) {
            return;
        }
        if !self.picked.has(file) {
            self.picked.clear();
        }
        let files: Vec<PathBuf> = if self.picked.len() > 0 { self.picked.files() } else { vec![file.to_path_buf()] };
        let picture = picture.map(|p| (p.texture.id(), theme::crop(p.texture.resolution_vec2(), GHOST)));
        self.pull = Some(Pull { files: files.into(), picture, out: None });
    }

    /// Where the clips are in this frame, for whatever is drawn to know. Before anything is.
    pub(super) fn follow_pull(&mut self, ctx: &Context) {
        self.drop_on = None;
        self.landed = false;
        self.over = None;
        let Some(pull) = &self.pull else { return };
        let at = if pull.out.is_some() {
            let landed = self.native.drags().landed();
            self.landed = landed.is_some();
            landed.or(self.native.drags().back())
        } else {
            ctx.input(|i| i.pointer.latest_pos())
        };
        self.over = at.map(|at| Over { at, files: Rc::clone(&pull.files) });
    }

    /// And what comes of it, once all folders have been drawn.
    pub(super) fn carry_pull(&mut self, ctx: &Context, f: &Facts) {
        let Some(pull) = &mut self.pull else { return };
        if let Some(since) = pull.out {
            self.native.drags().welcome(self.drop_on.is_some());
            let over = !self.native.dragging() && since.elapsed() > TAKING;
            if self.landed || over {
                self.let_fall(ctx, self.landed);
            }
            return;
        }
        if fresh(ctx, Key::Escape) {
            return self.let_fall(ctx, false);
        }
        if !ctx.input(|i| i.pointer.primary_down()) {
            return self.let_fall(ctx, true);
        }
        let Some(at) = ctx.input(|i| i.pointer.latest_pos()).filter(|at| !DRAGS_OUT || f.window.contains(*at) && f.active) else {
            if !DRAGS_OUT {
                return;
            }
            // on into another program, or onto the desktop
            pull.out = Some(Instant::now());
            // a player under test keeps to its own window
            if !cfg!(feature = "robot") {
                self.native.drag_out(&pull.files);
            }
            return ctx.request_repaint_after(TAKING + Duration::from_millis(1));
        };
        ctx.set_cursor_icon(if self.drop_on.is_some() { CursorIcon::Grabbing } else { CursorIcon::Grab });
        let (count, picture) = (pull.files.len(), pull.picture);
        egui::Area::new(Id::unique("pulled")).order(Order::Tooltip).fixed_pos(at + vec2(14.0, 14.0)).constrain(false).interactable(false).show(ctx, |ui| {
            let (rect, _) = ui.allocate_exact_size(GHOST, egui::Sense::hover());
            let p = ui.painter();
            for behind in (1..count.min(3)).rev() {
                let place = rect.translate(Vec2::splat(4.0 * behind as f32));
                p.rect_filled(place, 6.0, theme::RAISED);
                p.rect_stroke(place, 6.0, Stroke::new(1.0, theme::veil(30.0)), StrokeKind::Inside);
            }
            p.rect_filled(rect, 6.0, theme::RAISED);
            if let Some((texture, part)) = picture {
                p.add(RectShape::filled(rect, 6.0, egui::Color32::WHITE).with_texture(texture, part));
            }
            p.rect_stroke(rect, 6.0, Stroke::new(1.0, theme::veil(40.0)), StrokeKind::Inside);
            if count > 1 {
                let text = p.layout_no_wrap(count.to_string(), theme::strong(12.0), theme::INK);
                let plate = Rect::from_center_size(rect.left_top() + vec2(4.0, 4.0), vec2((text.size().x + 12.0).max(22.0), 22.0));
                p.rect_filled(plate, 11.0, T1);
                p.text(plate.center(), Align2::CENTER_CENTER, count.to_string(), theme::strong(12.0), theme::INK);
            }
        });
    }

    /// They are let go of, over a folder or over nothing.
    fn let_fall(&mut self, ctx: &Context, counts: bool) {
        let Some(pull) = self.pull.take() else { return };
        match self.drop_on.take().filter(|_| counts) {
            Some(dir) if in_bin(&dir) => self.put_all_away(ctx, pull.files.to_vec()),
            Some(dir) => self.move_clips(ctx, pull.files.to_vec(), dir),
            None => {}
        }
        self.over = None;
        ctx.request_repaint();
    }
}
