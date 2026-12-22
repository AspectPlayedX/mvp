//! The few icons there are, drawn around a centre in points, so that they are sharp at any size of screen.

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

/// One that is hidden: struck through, with a gap beside the stroke in the colour it lies on.
pub fn folder_hidden(p: &Painter, c: Pos2, color: Color32, ground: Color32) {
    folder(p, c, color);
    stroked(p, c, ground, 4.5, &[(-7.0, 8.5), (7.5, -6.0)]);
    stroked(p, c, color, LINE, &[(-7.5, 8.0), (7.5, -7.0)]);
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

/// The player's own mark without its plate: a play triangle cut in two, and the piece you keep in yellow.
pub fn mark(p: &Painter, c: Pos2, height: f32, opacity: f32) {
    // on the 256 grid of the app icon, whose triangle is 168 tall and 145.5 wide
    let k = height / 168.0;
    let at = |x: f32, y: f32| ((x - 144.75) * k, (y - 128.0) * k);
    let points = |list: [(f32, f32); 4]| list.map(|(x, y)| at(x, y));
    filled(p, c, crate::theme::T1.gamma_multiply(opacity), &points([(72.0, 44.0), (123.0, 73.4), (123.0, 182.6), (72.0, 212.0)]));
    let kept = [at(137.0, 81.5), at(217.5, 128.0), at(137.0, 174.5)];
    filled(p, c, crate::theme::MARKER.gamma_multiply(opacity), &kept);
}
