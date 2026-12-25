//! The few icons there are, drawn around a centre in points, so that they are sharp at any size of screen.

use eframe::egui::emath::TSTransform;
use eframe::egui::layers::ShapeIdx;
use eframe::egui::{pos2, vec2, Color32, Mesh, Painter, Pos2, Rect, Shape, Stroke, StrokeKind, Vec2};

const LINE: f32 = 1.5;

fn filled(p: &Painter, c: Pos2, color: Color32, points: &[(f32, f32)]) {
    p.add(Shape::convex_polygon(points.iter().map(|(x, y)| c + vec2(*x, *y)).collect(), color, Stroke::NONE));
}

fn stroked(p: &Painter, c: Pos2, color: Color32, width: f32, points: &[(f32, f32)]) {
    p.add(Shape::line(points.iter().map(|(x, y)| c + vec2(*x, *y)).collect(), Stroke::new(width, color)));
}

fn arc(p: &Painter, c: Pos2, r: f32, from: f32, to: f32, color: Color32) {
    let points = (0..=24).map(|i| c + r * Vec2::angled(from + (to - from) * i as f32 / 24.0)).collect();
    p.add(Shape::line(points, Stroke::new(LINE, color)));
}

/// One device pixel, or a whole number of them on a denser screen.
fn hair(p: &Painter) -> f32 {
    let ppp = p.pixels_per_point();
    ppp.round().max(1.0) / ppp
}

/// What `draw` draws around `c`, `scale` times as large.
pub fn scaled(p: &Painter, c: Pos2, scale: f32, draw: impl FnOnce(&Painter)) {
    let first = p.ctx().graphics_mut(|g| g.entry(p.layer_id()).next_idx());
    draw(p);
    let grow = TSTransform::new(c.to_vec2() * (1.0 - scale), scale);
    p.ctx().graphics_mut(|g| {
        let list = g.entry(p.layer_id());
        for i in first.0..list.next_idx().0 {
            list.mutate_shape(ShapeIdx(i), |shape| shape.shape.transform(grow));
        }
    });
}

/// The middle of a device pixel, so that a hairline fills one row of them instead of half of two.
fn sharp(p: &Painter, c: Pos2) -> Pos2 {
    pos2(p.round_to_pixel_center(c.x), p.round_to_pixel_center(c.y))
}

pub fn play(p: &Painter, c: Pos2, color: Color32) {
    filled(p, c, color, &[(-4.4, -7.0), (7.7, 0.0), (-4.4, 7.0)]);
}

pub fn pause(p: &Painter, c: Pos2, color: Color32) {
    for x in [-4.0, 4.0] {
        p.rect_filled(Rect::from_center_size(c + vec2(x, 0.0), vec2(4.0, 14.0)), 1.0, color);
    }
}

pub fn replay(p: &Painter, c: Pos2, color: Color32) {
    let (from, to) = (-50_f32.to_radians(), 250_f32.to_radians());
    arc(p, c, 6.0, from, to, color);
    let head = c + 6.0 * Vec2::angled(from);
    filled(p, head, color, &[(-5.2, -1.2), (1.6, -4.6), (1.2, 3.0)]);
}

/// `level` 0 to 1 sets how many waves come out of it.
pub fn speaker(p: &Painter, c: Pos2, color: Color32, level: f32, muted: bool) {
    let c = c - vec2(4.0, 0.0);
    filled(p, c, color, &[(-5.0, -3.0), (-1.6, -3.0), (-1.6, 3.0), (-5.0, 3.0)]);
    filled(p, c, color, &[(-2.0, -3.0), (2.5, -6.5), (2.5, 6.5), (-2.0, 3.0)]);
    if muted {
        stroked(p, c, color, LINE, &[(6.5, -3.5), (13.0, 3.5)]);
        stroked(p, c, color, LINE, &[(6.5, 3.5), (13.0, -3.5)]);
        return;
    }
    if level > 0.0 {
        arc(p, c + vec2(2.5, 0.0), 5.0, -0.85, 0.85, color);
    }
    if level > 0.5 {
        arc(p, c + vec2(2.5, 0.0), 8.6, -0.85, 0.85, color);
    }
}

/// Filled rectangles on whole pixels: a straight line of a pixel and a half would be a pixel with two grey ones beside it.
struct Bars<'a> {
    p: &'a Painter,
    c: Pos2,
    color: Color32,
}

impl Bars<'_> {
    fn on_pixel(&self, v: f32) -> f32 {
        let ppp = self.p.pixels_per_point();
        (v * ppp).round() / ppp
    }

    /// How wide a line is.
    fn line(&self) -> f32 {
        self.on_pixel(LINE).max(1.0 / self.p.pixels_per_point())
    }

    fn fill(&self, x: [f32; 2], y: [f32; 2]) {
        let c = pos2(self.on_pixel(self.c.x), self.on_pixel(self.c.y));
        let at = |x: f32, y: f32| c + vec2(self.on_pixel(x), self.on_pixel(y));
        self.p.rect_filled(Rect::from_two_pos(at(x[0], y[0]), at(x[1], y[1])), 0.0, self.color);
    }
}

pub fn fullscreen(p: &Painter, c: Pos2, color: Color32, leave: bool) {
    let bars = Bars { p, c, color };
    let (inner, outer, line) = (2.0, 7.0, bars.line());
    // the side of the corner's square on which its two arms lie, and what the second has left of it
    let (thin, rest) = if leave { ([inner, inner + line], [inner + line, outer]) } else { ([outer - line, outer], [inner, outer - line]) };
    for (sx, sy) in [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
        bars.fill([inner * sx, outer * sx], thin.map(|v| v * sy));
        bars.fill(thin.map(|v| v * sx), rest.map(|v| v * sy));
    }
}

pub fn minimise(p: &Painter, c: Pos2, color: Color32) {
    let c = sharp(p, c);
    p.hline(c.x - 5.0..=c.x + 5.0, c.y, Stroke::new(hair(p), color));
}

pub fn maximise(p: &Painter, c: Pos2, color: Color32, restore: bool) {
    let c = sharp(p, c);
    let stroke = Stroke::new(hair(p), color);
    if restore {
        p.rect_stroke(Rect::from_center_size(c + vec2(-1.0, 1.0), Vec2::splat(8.0)), 1.0, stroke, StrokeKind::Middle);
        stroked(p, c, color, hair(p), &[(-2.0, -5.0), (4.0, -5.0), (5.0, -4.0), (5.0, 2.0)]);
    } else {
        p.rect_stroke(Rect::from_center_size(c, Vec2::splat(10.0)), 1.0, stroke, StrokeKind::Middle);
    }
}

pub fn close(p: &Painter, c: Pos2, color: Color32) {
    stroked(p, c, color, 1.1, &[(-5.0, -5.0), (5.0, 5.0)]);
    stroked(p, c, color, 1.1, &[(-5.0, 5.0), (5.0, -5.0)]);
}

/// A sheet with a corner cut off.
pub fn file(p: &Painter, c: Pos2, color: Color32) {
    let bars = Bars { p, c, color };
    let line = bars.line();
    bars.fill([-6.0, line - 6.0], [-7.0, 7.0]);
    bars.fill([line - 6.0, 6.0], [7.0 - line, 7.0]);
    bars.fill([6.0 - line, 6.0], [-2.5, 7.0 - line]);
    bars.fill([line - 6.0, 1.5], [-7.0, line - 7.0]);
    filled(p, c, color, &[(1.0, -7.0), (6.0, -2.0), (6.0 - 1.2 * line, -2.0), (1.0, 1.2 * line - 7.0)]);
}

/// A folder with its tab.
pub fn folder(p: &Painter, c: Pos2, color: Color32) {
    let c = sharp(p, c);
    let outline = [(-7.0, -5.0), (-2.0, -5.0), (0.0, -3.0), (7.0, -3.0), (7.0, 6.0), (-7.0, 6.0)];
    p.add(Shape::closed_line(outline.iter().map(|(x, y)| c + vec2(*x, *y)).collect(), Stroke::new(LINE, color)));
}

/// Five points, one of them up.
pub fn star(p: &Painter, c: Pos2, color: Color32, full: bool) {
    // its middle lies higher than that of the circle around it
    let c = c + vec2(0.0, 0.6);
    let points: Vec<Pos2> = (0..10).map(|i| c + if i % 2 == 0 { 7.0 } else { 3.1 } * Vec2::angled((i as f32 * 36.0 - 90.0).to_radians())).collect();
    if full {
        let mut mesh = Mesh::default();
        mesh.colored_vertex(c, color);
        points.iter().for_each(|at| mesh.colored_vertex(*at, color));
        (1..=10).for_each(|i| mesh.add_triangle(0, i, i % 10 + 1));
        p.add(mesh);
    }
    p.add(Shape::closed_line(points, Stroke::new(1.2, color)));
}

pub fn search(p: &Painter, c: Pos2, color: Color32) {
    p.circle_stroke(c + vec2(-1.2, -1.2), 4.8, Stroke::new(LINE, color));
    stroked(p, c, color, LINE, &[(2.3, 2.3), (6.4, 6.4)]);
}

/// Three lines, each shorter than the one before: an order.
pub fn sort(p: &Painter, c: Pos2, color: Color32) {
    let c = sharp(p, c);
    for (y, right) in [(-4.0, 6.5), (0.0, 3.0), (4.0, -1.0)] {
        stroked(p, c, color, LINE, &[(-6.5, y), (right, y)]);
    }
}

/// Out of a folder, into the one it is in.
pub fn up(p: &Painter, c: Pos2, color: Color32) {
    let c = sharp(p, c);
    stroked(p, c, color, LINE, &[(0.0, 6.0), (0.0, -5.5)]);
    stroked(p, c, color, LINE, &[(-5.0, -1.0), (0.0, -6.0), (5.0, -1.0)]);
}

/// More of it, in a list.
pub fn dots(p: &Painter, c: Pos2, color: Color32) {
    for x in [-5.0, 0.0, 5.0] {
        p.circle_filled(c + vec2(x, 0.0), 1.5, color);
    }
}

/// A clip that no picture can be made of.
pub fn clip(p: &Painter, c: Pos2, color: Color32) {
    p.rect_stroke(Rect::from_center_size(sharp(p, c), vec2(21.0, 15.0)), 3.0, Stroke::new(LINE, color), StrokeKind::Middle);
    filled(p, c, color, &[(-2.4, -3.8), (4.2, 0.0), (-2.4, 3.8)]);
}

pub fn chevron(p: &Painter, c: Pos2, color: Color32) {
    stroked(p, c, color, LINE, &[(-4.0, -2.0), (0.0, 2.0), (4.0, -2.0)]);
}

/// The other way round: one further up in a list.
pub fn chevron_up(p: &Painter, c: Pos2, color: Color32) {
    stroked(p, c, color, LINE, &[(-4.0, 2.0), (0.0, -2.0), (4.0, 2.0)]);
}

/// Towards the right, or the left with `back`.
pub fn arrow(p: &Painter, c: Pos2, color: Color32, back: bool) {
    let s = if back { -1.0 } else { 1.0 };
    stroked(p, c, color, LINE, &[(-2.0 * s, -4.0), (2.0 * s, 0.0), (-2.0 * s, 4.0)]);
}

/// Towards the left, with a shaft: back to where one came from.
pub fn back(p: &Painter, c: Pos2, color: Color32) {
    let c = sharp(p, c);
    stroked(p, c, color, LINE, &[(-5.5, 0.0), (6.0, 0.0)]);
    stroked(p, c, color, LINE, &[(-1.0, -5.0), (-6.0, 0.0), (-1.0, 5.0)]);
}

pub fn tick(p: &Painter, c: Pos2, color: Color32, width: f32) {
    stroked(p, c, color, width, &[(-4.0, 0.3), (-1.0, 3.2), (4.2, -3.0)]);
}

/// From the row's left edge, half-way up.
pub fn menu_tick(p: &Painter, left: Pos2, color: Color32) {
    stroked(p, left, color, 1.6, &[(9.0, 0.5), (12.5, 4.0), (19.5, -4.0)]);
}

/// The player's own mark without its tile: a play shape cut in two, yellow where it lies behind the glass. `left`: the middle
/// of its upright edge.
pub fn mark(p: &Painter, left: Pos2, height: f32, opacity: f32) {
    // on a grid of 28: the middles of the round corners, how round they are, and where the cut begins and ends
    const BACK: f32 = 1.6;
    const TIP: f32 = 23.422;
    const APART: f32 = 11.311;
    const ROUND: f32 = 1.6;
    const CUT: [f32; 2] = [9.0, 11.0];
    let k = height / (2.0 * (APART + ROUND));
    let at = |x: f32, y: f32| (x * k, y * k);
    // the sides fall by 1 in 2
    let side = |x: f32| APART + ROUND * 1.25f32.sqrt() - (x - BACK) / 2.0;
    let turn = 2f32.atan();
    let arc = |x: f32, y: f32, from: f32, to: f32| (0..=6).map(move |i| from + (to - from) * i as f32 / 6.0).map(move |a| at(x + ROUND * a.cos(), y - ROUND * a.sin()));
    let mut behind: Vec<_> = arc(BACK, -APART, std::f32::consts::PI, turn).collect();
    behind.extend([at(CUT[0], -side(CUT[0])), at(CUT[0], side(CUT[0]))]);
    behind.extend(arc(BACK, APART, -turn, -std::f32::consts::PI));
    filled(p, left, crate::theme::MARKER.gamma_multiply(opacity), &behind);
    let mut before = vec![at(CUT[1], side(CUT[1])), at(CUT[1], -side(CUT[1]))];
    before.extend(arc(TIP, 0.0, turn, -turn));
    filled(p, left, crate::theme::T1.gamma_multiply(opacity), &before);
}

/// For the rows of the menus. Each stands for one thing that can be done, and for nothing else.
pub mod menu {
    use super::*;

    pub type Icon = fn(&Painter, Pos2, Color32);

    fn line(p: &Painter, c: Pos2, color: Color32, points: &[(f32, f32)]) {
        stroked(p, c, color, LINE, points);
    }

    fn closed(p: &Painter, c: Pos2, color: Color32, points: &[(f32, f32)]) {
        p.add(Shape::closed_line(points.iter().map(|(x, y)| c + vec2(*x, *y)).collect(), Stroke::new(LINE, color)));
    }

    fn frame(p: &Painter, c: Pos2, color: Color32, half: Vec2, round: f32) {
        p.rect_stroke(Rect::from_center_size(sharp(p, c), 2.0 * half), round, Stroke::new(LINE, color), StrokeKind::Middle);
    }

    fn dot(p: &Painter, c: Pos2, color: Color32, at: (f32, f32), r: f32) {
        p.circle_filled(c + vec2(at.0, at.1), r, color);
    }

    /// A line with a head at its end. It points straight along an axis.
    fn pointer(p: &Painter, c: Pos2, color: Color32, from: (f32, f32), to: (f32, f32), head: f32) {
        let way = (vec2(to.0, to.1) - vec2(from.0, from.1)).normalized();
        let side = way.rot90();
        let tip = c + vec2(to.0, to.1);
        p.line_segment([c + vec2(from.0, from.1), tip - 0.6 * way], Stroke::new(LINE, color));
        p.add(Shape::line(vec![tip - head * (way - side), tip, tip - head * (way + side)], Stroke::new(LINE, color)));
    }

    /// A stretch between two brackets.
    pub fn trim(p: &Painter, c: Pos2, color: Color32) {
        for s in [-1.0, 1.0] {
            line(p, c, color, &[(3.6 * s, -6.0), (6.5 * s, -6.0), (6.5 * s, 6.0), (3.6 * s, 6.0)]);
        }
        p.rect_filled(Rect::from_center_size(c, vec2(6.0, 4.0)), 1.0, color);
    }

    /// Scissors.
    pub fn cut(p: &Painter, c: Pos2, color: Color32) {
        for s in [-1.0, 1.0] {
            p.circle_stroke(c + vec2(-4.0 * s, 4.6), 2.3, Stroke::new(LINE, color));
            line(p, c, color, &[(-2.8 * s, 2.6), (3.8 * s, -7.0)]);
        }
    }

    /// A clipboard.
    pub fn cut_and_copy(p: &Painter, c: Pos2, color: Color32) {
        frame(p, c + vec2(0.0, 0.8), color, vec2(5.0, 6.0), 1.5);
        p.rect_filled(Rect::from_center_size(c + vec2(0.0, -5.2), vec2(6.0, 3.6)), 1.0, color);
        line(p, c, color, &[(-2.5, 0.8), (2.5, 0.8)]);
        line(p, c, color, &[(-2.5, 3.8), (0.8, 3.8)]);
    }

    /// Out of the box.
    pub fn export(p: &Painter, c: Pos2, color: Color32) {
        line(p, c, color, &[(-0.5, -6.3), (-6.3, -6.3), (-6.3, 6.3), (-0.5, 6.3)]);
        pointer(p, c, color, (-2.4, 0.0), (7.2, 0.0), 3.4);
    }

    /// Pressed together from both sides.
    pub fn fit(p: &Painter, c: Pos2, color: Color32) {
        line(p, c, color, &[(-6.5, 0.0), (6.5, 0.0)]);
        pointer(p, c, color, (0.0, -7.6), (0.0, -2.2), 2.6);
        pointer(p, c, color, (0.0, 7.6), (0.0, 2.2), 2.6);
    }

    /// Something that is fast.
    pub fn blur(p: &Painter, c: Pos2, color: Color32) {
        p.circle_stroke(c + vec2(3.0, 0.0), 4.2, Stroke::new(LINE, color));
        for (from, to, y) in [(-6.0, -0.9, -3.6), (-7.6, -3.2, 0.0), (-6.0, -0.9, 3.6)] {
            line(p, c, color, &[(from, y), (to, y)]);
        }
    }

    /// From small to large.
    pub fn upscale(p: &Painter, c: Pos2, color: Color32) {
        frame(p, c + vec2(-3.7, 3.7), color, Vec2::splat(3.0), 0.5);
        line(p, c, color, &[(0.8, -0.8), (6.0, -6.0)]);
        line(p, c, color, &[(1.6, -6.5), (6.5, -6.5), (6.5, -1.6)]);
    }

    /// What is upright of something wide.
    pub fn vertical(p: &Painter, c: Pos2, color: Color32) {
        frame(p, c, color, vec2(3.3, 6.6), 0.5);
        for s in [-1.0, 1.0] {
            line(p, c, color, &[(5.4 * s, -4.4), (7.6 * s, -4.4), (7.6 * s, 4.4), (5.4 * s, 4.4)]);
        }
    }

    /// The three letters, framed like a picture.
    pub fn gif(p: &Painter, c: Pos2, color: Color32) {
        // as heavy as the others they would run into each other
        const THIN: f32 = 1.25;
        frame(p, c, color, vec2(7.8, 5.6), 1.5);
        stroked(p, c, color, THIN, &[(-2.2, -2.3), (-5.0, -2.3), (-5.0, 2.3), (-2.2, 2.3), (-2.2, 0.0)]);
        stroked(p, c, color, THIN, &[(0.2, -2.8), (0.2, 2.8)]);
        stroked(p, c, color, THIN, &[(5.2, -2.3), (2.4, -2.3), (2.4, 2.8)]);
        stroked(p, c, color, THIN, &[(2.4, 0.2), (4.6, 0.2)]);
    }

    /// From one to others.
    pub fn share(p: &Painter, c: Pos2, color: Color32) {
        line(p, c, color, &[(4.4, -4.6), (-4.4, 0.0), (4.4, 4.6)]);
        [(4.4, -4.6), (-4.4, 0.0), (4.4, 4.6)].into_iter().for_each(|at| dot(p, c, color, at, 2.3));
    }

    /// One for the other.
    pub fn recode(p: &Painter, c: Pos2, color: Color32) {
        pointer(p, c, color, (-6.8, -3.4), (6.9, -3.4), 2.7);
        pointer(p, c, color, (6.8, 3.4), (-6.9, 3.4), 2.7);
    }

    /// One more in a list.
    pub fn add_to_merge(p: &Painter, c: Pos2, color: Color32) {
        line(p, c, color, &[(-7.0, -5.0), (5.5, -5.0)]);
        line(p, c, color, &[(-7.0, -0.5), (5.5, -0.5)]);
        line(p, c, color, &[(-7.0, 4.0), (-1.5, 4.0)]);
        line(p, c, color, &[(0.8, 4.6), (7.2, 4.6)]);
        line(p, c, color, &[(4.0, 1.4), (4.0, 7.8)]);
    }

    /// Two that become one.
    pub fn merge(p: &Painter, c: Pos2, color: Color32) {
        line(p, c, color, &[(-7.0, -5.0), (-3.8, -5.0), (0.2, 0.0)]);
        line(p, c, color, &[(-7.0, 5.0), (-3.8, 5.0), (0.2, 0.0)]);
        pointer(p, c, color, (0.0, 0.0), (7.2, 0.0), 3.0);
    }

    /// Round and round.
    pub fn repeat(p: &Painter, c: Pos2, color: Color32) {
        for s in [-1.0, 1.0] {
            line(p, c, color, &[(-6.6 * s, 0.4 * s), (-6.6 * s, -2.6 * s), (-5.0 * s, -4.2 * s), (5.8 * s, -4.2 * s)]);
            line(p, c, color, &[(3.4 * s, -7.0 * s), (6.2 * s, -4.2 * s), (3.4 * s, -1.4 * s)]);
        }
    }

    /// The same between two marks.
    pub fn repeat_part(p: &Painter, c: Pos2, color: Color32) {
        for x in [-7.2, 7.2] {
            line(p, c, color, &[(x, -6.0), (x, 6.0)]);
        }
        let (from, to) = (-40_f32.to_radians(), 250_f32.to_radians());
        arc(p, c, 3.7, from, to, color);
        filled(p, c + 3.7 * Vec2::angled(from), color, &[(-4.0, -0.4), (1.4, -3.2), (1.0, 2.2)]);
    }

    /// A picture of a landscape.
    pub fn picture(p: &Painter, c: Pos2, color: Color32) {
        frame(p, c, color, vec2(6.8, 5.6), 1.5);
        dot(p, c, color, (-3.0, -2.0), 1.4);
        line(p, c, color, &[(-6.0, 4.4), (-1.8, 0.8), (0.8, 3.0), (3.2, 0.6), (6.4, 3.8)]);
    }

    pub fn star(p: &Painter, c: Pos2, color: Color32) {
        super::star(p, c, color, false);
    }

    pub fn star_full(p: &Painter, c: Pos2, color: Color32) {
        super::star(p, c, color, true);
    }

    /// Two sheets.
    pub fn copy(p: &Painter, c: Pos2, color: Color32) {
        frame(p, c + vec2(2.0, 2.0), color, Vec2::splat(4.6), 1.5);
        line(p, c, color, &[(-4.6, 2.6), (-5.6, 2.6), (-6.6, 1.6), (-6.6, -5.6), (-5.6, -6.6), (1.6, -6.6), (2.6, -5.6), (2.6, -4.6)]);
    }

    /// A pencil.
    pub fn rename(p: &Painter, c: Pos2, color: Color32) {
        closed(p, c, color, &[(-6.6, 6.6), (-5.6, 2.4), (3.0, -6.2), (6.2, -3.0), (-2.4, 5.6)]);
        line(p, c, color, &[(0.8, -4.0), (4.0, -0.8)]);
    }

    /// There it is, in its folder.
    pub fn show_in_folder(p: &Painter, c: Pos2, color: Color32) {
        folder(p, c, color);
        pointer(p, sharp(p, c), color, (-3.6, 1.5), (3.8, 1.5), 2.3);
    }

    pub fn new_folder(p: &Painter, c: Pos2, color: Color32) {
        folder(p, c, color);
        let c = sharp(p, c);
        line(p, c, color, &[(-2.8, 1.5), (2.8, 1.5)]);
        line(p, c, color, &[(0.0, -1.3), (0.0, 4.3)]);
    }

    /// A folder that is only half there.
    pub fn hidden_folders(p: &Painter, c: Pos2, color: Color32) {
        let c = sharp(p, c);
        let outline = [(-7.0, -5.0), (-2.0, -5.0), (0.0, -3.0), (7.0, -3.0), (7.0, 6.0), (-7.0, 6.0), (-7.0, -5.0)].map(|(x, y)| c + vec2(x, y));
        p.extend(Shape::dashed_line(&outline, Stroke::new(LINE, color), 2.6, 2.1));
    }

    /// A folder that is open.
    pub fn enter(p: &Painter, c: Pos2, color: Color32) {
        line(p, c, color, &[(-7.0, 5.5), (-7.0, -5.0), (-2.4, -5.0), (-0.6, -3.0), (4.8, -3.0), (4.8, -0.6)]);
        closed(p, c, color, &[(-7.0, 5.5), (-4.2, -0.6), (7.8, -0.6), (5.0, 5.5)]);
    }

    fn lids(p: &Painter, c: Pos2, color: Color32) {
        let bow = |way: f32| (-7..=7).map(|x| x as f32).map(|x| (x, way * 4.6 * (1.0 - (x / 7.0).powi(2)))).collect::<Vec<_>>();
        line(p, c, color, &bow(-1.0));
        line(p, c, color, &bow(1.0));
    }

    /// An eye.
    pub fn unhide(p: &Painter, c: Pos2, color: Color32) {
        lids(p, c, color);
        dot(p, c, color, (0.0, 0.0), 2.1);
    }

    /// An eye that is struck out.
    pub fn hide(p: &Painter, c: Pos2, color: Color32) {
        lids(p, c, color);
        line(p, c, color, &[(-5.6, 6.2), (5.6, -6.2)]);
    }

    /// A bin.
    pub fn recycle(p: &Painter, c: Pos2, color: Color32) {
        line(p, c, color, &[(-6.4, -4.4), (6.4, -4.4)]);
        line(p, c, color, &[(-2.4, -4.4), (-2.4, -6.8), (2.4, -6.8), (2.4, -4.4)]);
        line(p, c, color, &[(-4.8, -4.4), (-4.0, 6.8), (4.0, 6.8), (4.8, -4.4)]);
        for x in [-1.5, 1.5] {
            line(p, c, color, &[(x, -1.4), (x, 4.0)]);
        }
    }

    /// Back to where it came from.
    pub fn restore(p: &Painter, c: Pos2, color: Color32) {
        let bow = (-8..=8).map(|i| (i as f32 * std::f32::consts::FRAC_PI_2 / 8.0).sin_cos()).map(|(y, x)| (2.6 + 4.0 * x, 1.8 - 4.0 * y)).rev();
        let way: Vec<_> = bow.chain([(-3.0, 5.8)]).collect();
        line(p, c, color, &way);
        pointer(p, c, color, (2.6, -2.2), (-6.8, -2.2), 3.4);
    }

    /// What was cut last: a play triangle in two pieces, as in the player's own mark.
    pub fn last_cut(p: &Painter, c: Pos2, color: Color32) {
        filled(p, c, color, &[(-6.0, -7.0), (-2.2, -4.8), (-2.2, 4.8), (-6.0, 7.0)]);
        filled(p, c, color, &[(0.0, -3.6), (6.4, 0.0), (0.0, 3.6)]);
    }

    /// Done with it.
    pub fn finish(p: &Painter, c: Pos2, color: Color32) {
        p.circle_stroke(c, 6.6, Stroke::new(LINE, color));
        line(p, c, color, &[(-3.0, 0.3), (-0.8, 2.5), (3.2, -2.3)]);
    }

    /// A clock.
    pub fn newest(p: &Painter, c: Pos2, color: Color32) {
        p.circle_stroke(c, 6.6, Stroke::new(LINE, color));
        line(p, c, color, &[(0.0, -4.0), (0.0, 0.4), (3.0, 2.0)]);
    }

    /// A dial with its hand.
    pub fn speed(p: &Painter, c: Pos2, color: Color32) {
        let hub = c + vec2(0.0, 2.2);
        arc(p, hub, 7.0, 160_f32.to_radians(), 380_f32.to_radians(), color);
        line(p, hub, color, &[(0.0, 0.0), (3.0, -4.0)]);
        p.circle_filled(hub, 1.6, color);
    }

    /// The speaker, moved to the middle and with a single wave.
    pub fn audio(p: &Painter, c: Pos2, color: Color32) {
        super::speaker(p, c + vec2(2.0, 0.0), color, 0.4, false);
    }

    /// The volume as it stands in the control row.
    pub fn track_volume(p: &Painter, c: Pos2, color: Color32) {
        filled(p, c, color, &[(-7.0, 2.6), (7.0, -5.0), (7.0, 5.0), (-7.0, 5.0)]);
    }

    /// Lines at the foot of a picture.
    pub fn subtitles(p: &Painter, c: Pos2, color: Color32) {
        frame(p, c, color, vec2(6.8, 5.6), 1.5);
        line(p, c, color, &[(-4.2, 2.2), (0.4, 2.2)]);
        line(p, c, color, &[(2.0, 2.2), (4.2, 2.2)]);
    }

    /// A cogwheel.
    pub fn look(p: &Painter, c: Pos2, color: Color32) {
        let tooth = |i: usize| {
            let middle = i as f32 * 45.0;
            [(-15.0, 5.2), (-9.5, 7.3), (9.5, 7.3), (15.0, 5.2)].map(|(by, r)| c + r * Vec2::angled((middle + by - 90.0_f32).to_radians()))
        };
        p.add(Shape::closed_line((0..8).flat_map(tooth).collect(), Stroke::new(1.3, color)));
        p.circle_stroke(c, 2.2, Stroke::new(1.3, color));
    }

    /// A pin.
    pub fn on_top(p: &Painter, c: Pos2, color: Color32) {
        line(p, c, color, &[(-4.0, -6.6), (4.0, -6.6)]);
        line(p, c, color, &[(-2.4, -6.6), (-2.4, -1.8), (-5.2, 1.6), (5.2, 1.6), (2.4, -1.8), (2.4, -6.6)]);
        line(p, c, color, &[(0.0, 1.6), (0.0, 7.4)]);
    }

    /// A sheet that plays.
    pub fn open(p: &Painter, c: Pos2, color: Color32) {
        super::file(p, c, color);
        filled(p, c, color, &[(-2.0, -0.8), (3.0, 1.9), (-2.0, 4.6)]);
    }

    pub fn directory(p: &Painter, c: Pos2, color: Color32) {
        folder(p, c, color);
    }

    /// Up, off the ground.
    pub fn uploads(p: &Painter, c: Pos2, color: Color32) {
        line(p, c, color, &[(-6.5, 2.4), (-6.5, 6.4), (6.5, 6.4), (6.5, 2.4)]);
        pointer(p, c, color, (0.0, 3.0), (0.0, -7.0), 3.6);
    }

    /// A keyboard.
    pub fn shortcuts(p: &Painter, c: Pos2, color: Color32) {
        frame(p, c, color, vec2(7.4, 4.8), 1.5);
        [-4.5, -1.5, 1.5, 4.5].into_iter().for_each(|x| dot(p, c, color, (x, -1.6), 0.9));
        line(p, c, color, &[(-3.2, 1.9), (3.2, 1.9)]);
    }

    /// Three sliders.
    pub fn settings(p: &Painter, c: Pos2, color: Color32) {
        for (y, x) in [(-4.8, 3.0), (0.0, -3.0), (4.8, 1.0)] {
            line(p, c, color, &[(-7.0, y), (7.0, y)]);
            dot(p, c, color, (x, y), 2.2);
        }
    }

    /// Smaller than the one in the control row.
    pub fn play(p: &Painter, c: Pos2, color: Color32) {
        filled(p, c, color, &[(-3.8, -6.0), (6.6, 0.0), (-3.8, 6.0)]);
    }

    /// All of them, to look at and to compare.
    #[cfg(test)]
    pub const ALL: [(&str, Icon); 43] = [
        ("trim", trim), ("cut", cut), ("cut and copy", cut_and_copy), ("export", export), ("fit", fit), ("blur", blur), ("upscale", upscale),
        ("vertical", vertical), ("gif", gif), ("share", share), ("recode", recode), ("add to merge", add_to_merge), ("merge", merge), ("repeat", repeat),
        ("repeat part", repeat_part), ("picture", picture), ("star", star), ("star full", star_full), ("copy", copy), ("rename", rename),
        ("show in folder", show_in_folder), ("new folder", new_folder), ("hidden folders", hidden_folders), ("enter", enter), ("unhide", unhide),
        ("hide", hide), ("recycle", recycle), ("restore", restore), ("last cut", last_cut), ("finish", finish), ("newest", newest), ("speed", speed), ("audio", audio),
        ("track volume", track_volume), ("subtitles", subtitles), ("look", look), ("on top", on_top), ("open", open), ("directory", directory),
        ("uploads", uploads), ("shortcuts", shortcuts), ("settings", settings), ("play", play),
    ];
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{Context, LayerId, RawInput};

    #[test]
    fn every_row_of_the_menus_has_an_icon_of_its_own_size_and_shape() {
        let drawn = |icon: menu::Icon| {
            let ctx = Context::default();
            let mut shown = ctx.run_ui(RawInput::default(), |ui| {
                let p = Painter::new(ui.ctx().clone(), LayerId::background(), Rect::from_min_size(Pos2::ZERO, Vec2::splat(200.0)));
                icon(&p, pos2(100.0, 100.0), Color32::WHITE);
            });
            shown.textures_delta.clear();
            let shapes: Vec<Shape> = shown.shapes.into_iter().map(|s| s.shape).collect();
            (shapes.iter().fold(Rect::NOTHING, |all, s| all.union(s.visual_bounding_rect())), format!("{shapes:?}"))
        };
        let all = menu::ALL.map(|(name, icon)| (name, drawn(icon)));
        for (i, (name, (size, shapes))) in all.iter().enumerate() {
            assert!(size.width().max(size.height()) > 11.0 && size.width().max(size.height()) < 18.5, "{name} is {size:?}");
            assert!((size.center() - pos2(100.0, 100.0)).length() < 1.7, "{name} is off its middle: {size:?}");
            assert!(all[..i].iter().all(|(_, (_, other))| other != shapes), "{name} is there twice");
        }
    }
}
