//! The ground of the window, drawn: glass over a picture that covers the window whatever its size. What has its place at an edge is
//! laid over the picture, so everything is where it belongs in the first frame of another size. The picture out of focus is only
//! drawn larger or smaller: so the glass looks the same at every size. The clear one is painted anew beside that, to be sharp, and
//! until that is done the last one is drawn to fit.

use std::sync::{mpsc, Arc};
use std::thread;
use std::time::Duration;

use eframe::egui::{pos2, vec2, Color32, ColorImage, Context, Painter, Pos2, Rect, Shape, TextureHandle, TextureOptions, Vec2};

use crate::picture::{self, Painted, Picture, Play, GRAIN, SIZE};
use crate::theme::{self, PAGE};

/// How far down the picture is darker: light icons lie on its upper edge.
const UNDER_TITLE: f32 = 64.0;
/// How far up from the foot, and how far from the left under the words, the glass is.
const UNDER_BAR: f32 = 150.0;
const UNDER_WORDS: f32 = 300.0;
/// Sizes that follow each other more quickly than this are those of an edge that is being pulled. A picture is painted for the first
/// of them and for the last: what a graphics driver is given it keeps for a while, and one for each came to a gigabyte.
const PULLED: f64 = 0.12;
/// A frame waits so long for a picture of its size. Up to a large window or a fine screen that is enough.
const QUICK: Duration = Duration::from_millis(12);

/// All that takes long and doesn't depend on the screen. It can be got ready before there is a window.
pub struct Ready {
    picture: Picture,
    soft: Painted,
    glow: ColorImage,
}

impl Ready {
    pub fn new() -> Ready {
        thread::scope(|s| {
            let glow = s.spawn(picture::glow);
            let picture = Picture::new();
            let soft = picture::soft(&picture);
            Ready { picture, soft, glow: glow.join().expect("painting doesn't panic") }
        })
    }
}

/// What the clear picture is painted for.
#[derive(Clone, Copy, PartialEq)]
struct Wanted {
    window: Vec2,
    per_point: f32,
}

struct Seen {
    texture: TextureHandle,
    /// of the whole picture
    part: Rect,
}

pub struct Ground {
    picture: Arc<Picture>,
    window: Vec2,
    /// when it got this size, and whether that was soon after the last one
    since: f64,
    pulled: bool,
    painted: Wanted,
    clear: Seen,
    soft: Seen,
    glow: TextureHandle,
    grain: TextureHandle,
    /// being painted
    coming: Option<mpsc::Receiver<(Wanted, Painted)>>,
}

impl Ground {
    pub fn new(ctx: &Context, ready: Ready) -> Ground {
        let (picture, wanted) = (ready.picture, Wanted { window: SIZE, per_point: ctx.pixels_per_point() });
        let load = |name: &str, image, options| ctx.load_texture(name, image, options);
        let show = |name: &str, painted: Painted| Seen { texture: load(name, painted.image, TextureOptions::LINEAR), part: painted.part };
        Ground {
            clear: show("clear", picture::clear(&picture, picture.covering(SIZE), wanted.per_point)),
            soft: show("soft", ready.soft),
            glow: load("glow", ready.glow, TextureOptions::LINEAR),
            grain: load("grain", picture::grain(wanted.per_point), TextureOptions::NEAREST_REPEAT),
            picture: Arc::new(picture),
            window: SIZE,
            since: f64::NEG_INFINITY,
            pulled: false,
            painted: wanted,
            coming: None,
        }
    }

    /// The window has this size now.
    pub fn fit(&mut self, ctx: &Context, window: Vec2) {
        // a minimised one has none
        if window.min_elem() < 1.0 {
            return;
        }
        let (now, wanted) = (ctx.input(|i| i.time), Wanted { window, per_point: ctx.pixels_per_point() });
        if self.window != window {
            self.pulled = now - self.since < PULLED;
            (self.window, self.since) = (window, now);
        }
        if self.painted != wanted && self.coming.is_none() {
            let rests = if self.pulled { self.since + PULLED - now } else { 0.0 };
            if rests > 0.0 {
                ctx.request_repaint_after_secs(rests as f32);
            } else {
                self.coming = Some(self.paint(ctx, wanted));
            }
        }
        let Some((painted, clear)) = self.coming.as_ref().and_then(|coming| coming.recv_timeout(QUICK).ok()) else { return };
        self.clear.texture.set(clear.image, TextureOptions::LINEAR);
        self.clear.part = clear.part;
        if self.painted.per_point != painted.per_point {
            self.grain.set(picture::grain(painted.per_point), TextureOptions::NEAREST_REPEAT);
        }
        (self.painted, self.coming) = (painted, None);
    }

    fn paint(&self, ctx: &Context, wanted: Wanted) -> mpsc::Receiver<(Wanted, Painted)> {
        let (done, coming) = mpsc::channel();
        let (picture, ctx) = (Arc::clone(&self.picture), ctx.clone());
        thread::spawn(move || {
            let _ = done.send((wanted, picture::clear(&picture, picture.covering(wanted.window), wanted.per_point)));
            // the window may be larger again, or not have waited
            ctx.request_repaint();
        });
        coming
    }

    /// One of the two pictures, where it covers the window.
    fn lay(&self, p: &Painter, seen: &Seen) {
        let place = self.picture.covering(self.window);
        let at = |part: Pos2| place.min + part.to_vec2() * place.size();
        image(p, &seen.texture, Rect::from_min_max(at(seen.part.min), at(seen.part.max)), pos2(1.0, 1.0));
    }

    /// The picture as it is.
    pub fn clear(&self, p: &Painter) {
        self.lay(p, &self.clear);
        slope(p, Rect::from_min_size(Pos2::ZERO, vec2(self.window.x, UNDER_TITLE)), true, &[(0.0, theme::shade(42.0)), (1.0, Color32::TRANSPARENT)]);
    }

    /// What is seen of it through the glass, with the light of the play shape.
    pub fn glass(&self, p: &Painter, play: &Play) {
        let (all, page) = (Rect::from_min_size(Pos2::ZERO, self.window), |share: f32| PAGE.gamma_multiply(share));
        self.lay(p, &self.soft);
        // white from 10 to 3 %. Its ends are beyond those of the window, where they are whole numbers of 255: or all of it would be lighter
        slope(p, all, true, &[(-0.028, theme::veil(10.2)), (1.036, theme::veil(2.75))]);
        // it is calm under the bar, and a breath darker under the words
        slope(p, all.with_min_y(all.bottom() - UNDER_BAR), true, &[(0.0, page(0.0)), (0.6, page(0.5)), (1.0, page(0.5))]);
        slope(p, all.with_max_x(UNDER_WORDS), false, &[(0.0, page(0.32)), (0.6, page(0.4)), (0.8, page(0.16)), (1.0, page(0.0))]);
        image(p, &self.grain, all, (self.window * p.pixels_per_point() / GRAIN as f32).to_pos2());
        image(p, &self.glow, play.lit(), pos2(1.0, 1.0));
    }
}

/// A picture on a place, from its beginning to `end`: 1 is all of it.
fn image(p: &Painter, texture: &TextureHandle, place: Rect, end: Pos2) {
    p.add(Shape::image(texture.id(), place, Rect::from_min_max(Pos2::ZERO, end), Color32::WHITE));
}

/// Bands of colour that run into each other, from `rect`'s left to its right, or from its top to its foot.
pub fn slope(p: &Painter, rect: Rect, down: bool, stops: &[(f32, Color32)]) {
    let mut mesh = eframe::egui::Mesh::default();
    for (i, (at, color)) in stops.iter().enumerate() {
        let ends = if down {
            [rect.left(), rect.right()].map(|x| pos2(x, rect.top() + rect.height() * at))
        } else {
            [rect.top(), rect.bottom()].map(|y| pos2(rect.left() + rect.width() * at, y))
        };
        ends.into_iter().for_each(|end| mesh.colored_vertex(end, *color));
        if i > 0 {
            let n = 2 * i as u32;
            mesh.add_triangle(n - 2, n - 1, n);
            mesh.add_triangle(n - 1, n, n + 1);
        }
    }
    p.add(mesh);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_edge_that_is_pulled_has_its_picture_painted_first_and_last() {
        let ctx = Context::default();
        let mut ground = Ground::new(&ctx, Ready::new());
        let mut now = 1.0;
        // the width it has a picture for, so much later
        let mut painted = |width: f32, later: f64| {
            now += later;
            loop {
                let raw = eframe::egui::RawInput { time: Some(now), ..Default::default() };
                ctx.run_ui(raw, |ui| ground.fit(ui.ctx(), vec2(width, 40.0))).drop_without_applying_deltas();
                if ground.coming.is_none() {
                    return ground.painted.window.x;
                }
            }
        };
        assert_eq!(painted(60.0, 1.0), 60.0);
        for step in 1..20 {
            assert_eq!(painted(60.0 + step as f32, 0.016), 60.0);
        }
        // the hand rests, on another size and then on this one
        assert_eq!((painted(79.0, PULLED / 2.0), painted(79.0, PULLED)), (60.0, 79.0));
        assert_eq!((painted(300.0, 1.0), painted(0.0, 1.0)), (300.0, 300.0));
    }
}
