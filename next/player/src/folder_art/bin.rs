//! The Recycle Bin beside the folders, made of what they are made of: a back, a front, and between them what is in it. Only
//! the lid is its own. It lies on the bin, or on the cards in there, and is lifted for the pointer.

use std::sync::LazyLock;

use eframe::egui::epaint::Vertex;
use eframe::egui::{pos2, vec2, Color32, Context, Mesh, Painter, Pos2, Rect, Shape, TextureHandle, TextureOptions};

use super::{between, cover, draw, hair, inner, inset, outer, shadow, solid, to_box, to_shape, Part, Shades, EDGE, FOOT, SIZE};

/// The lid when it is shut. It is narrower than a folder.
const LID: Rect = Rect::from_min_max(pos2(EDGE, 19.0), pos2(94.0, 31.0));
const MIDDLE: f32 = (LID.min.x + LID.max.x) / 2.0;
/// How far down the back and the front begin.
const BACK: f32 = 23.0;
const FRONT: f32 = 28.0;
/// Where the lid stays on the bin when its other end goes up.
const HINGE: Pos2 = pos2(EDGE + 4.0, 27.0);
/// By how many degrees it leans on the cards, and by how many when it is lifted.
const AJAR: f32 = 7.5;
const LIFTED: f32 = 13.0;
/// The lid is drawn so much larger than it is seen, or it would be blurred when it leans.
const FINER: f32 = 2.0;

pub struct Bin {
    /// pixels to a point of `SIZE`
    scale: f32,
    zoom: f32,
    color: [u8; 3],
    empty: TextureHandle,
    full: TextureHandle,
    /// what a lid that is shut keeps the light from
    shade: TextureHandle,
    lid: TextureHandle,
}

impl Bin {
    /// How wide it is, and where its middle is: the words under it are centred on that.
    pub const WIDE: f32 = LID.max.x - LID.min.x;
    pub const MIDDLE: f32 = MIDDLE;

    pub fn new(ctx: &Context, zoom: f32, color: [u8; 3]) -> Bin {
        let (scale, shades) = (ctx.pixels_per_point() * zoom, Shades::of(color));
        let load = |name: &str, scale: f32, part: Part| ctx.load_texture(name, draw(scale, &shades, part), TextureOptions::LINEAR);
        Bin {
            scale,
            zoom,
            color,
            empty: load("bin-empty", scale, empty),
            full: load("bin-full", scale, full),
            shade: load("bin-shade", scale, shade),
            lid: load("bin-lid", scale * FINER, lid),
        }
    }

    /// Whether it was drawn for this screen, and like this.
    pub fn fits(&self, ctx: &Context, zoom: f32, color: [u8; 3]) -> bool {
        (self.scale, self.zoom, self.color) == (ctx.pixels_per_point() * zoom, zoom, color)
    }

    /// `full`: there is something in it. `lift` and `light` are what they are for a folder.
    pub fn paint(&self, p: &Painter, at: Pos2, full: bool, lift: f32, light: f32) {
        // pixel on pixel, or it would lose its edges
        let pixels = p.pixels_per_point();
        let at = (at.to_vec2() * pixels).round() / pixels;
        let piece = |picture: &TextureHandle, scale: f32, from: [Pos2; 4], to: [Pos2; 4], light: f32| {
            let (whole, color) = (picture.resolution_vec2() / scale, Color32::WHITE.gamma_multiply(light));
            let corner = |(from, to): (Pos2, Pos2)| Vertex { pos: (at + to.to_vec2() * self.zoom).to_pos2(), uv: (from.to_vec2() / whole).to_pos2(), color };
            let mut mesh = Mesh::with_texture(picture.id());
            mesh.vertices.extend(from.into_iter().zip(to).map(corner));
            mesh.indices.extend([0, 1, 2, 0, 2, 3]);
            p.add(Shape::mesh(mesh));
        };
        // what the lid hides is left out, all but a pixel, or it would be seen through one that is painted faintly
        let [left, right] = under(full, lift, 1.0 / self.scale);
        let bin = [left, right, pos2(right.x, SIZE.y), pos2(left.x, SIZE.y)];
        piece(if full { &self.full } else { &self.empty }, self.scale, bin, bin, light);
        piece(&self.shade, self.scale, bin, bin, light * (1.0 - leaning(full, lift).0 / LIFTED).max(0.0));
        let lid = [Pos2::ZERO, pos2(SIZE.x, 0.0), SIZE.to_pos2(), pos2(0.0, SIZE.y)];
        piece(&self.lid, self.scale * FINER, lid, lid.map(|at| lifted(at, full, lift)), light);
    }
}

/// By how many degrees the lid leans, and how far up it is besides. Lifted it comes down a little on the cards, or it would touch
/// the frame around whatever takes the clips that are held over it.
fn leaning(full: bool, lift: f32) -> (f32, f32) {
    if full { (AJAR + (LIFTED - AJAR) * lift, 3.0 - lift) } else { (LIFTED * lift, 0.0) }
}

/// Where a part of the lid is then.
fn lifted(at: Pos2, full: bool, lift: f32) -> Pos2 {
    let (turn, up) = leaning(full, lift);
    turned(at, -turn) - vec2(0.0, up)
}

/// The ends of its lower edge, so far `within` it.
fn under(full: bool, lift: f32, within: f32) -> [Pos2; 2] {
    [LID.left_bottom(), LID.right_bottom()].map(|end| lifted(end - vec2(0.0, within), full, lift))
}

/// Around the hinge, by so many degrees.
fn turned(at: Pos2, by: f32) -> Pos2 {
    let ((sin, cos), off) = (by.to_radians().sin_cos(), at - HINGE);
    HINGE + vec2(off.x * cos - off.y * sin, off.x * sin + off.y * cos)
}

/// It gets narrower towards its foot. `within`: so far inside its sides.
fn sides(top: f32, foot: f32, within: f32, round: f32) -> [Pos2; 4] {
    let half = |y: f32| 40.0 - within - 7.0 * (y - FRONT) / (FOOT - FRONT);
    inset([pos2(MIDDLE - half(top), top), pos2(MIDDLE + half(top), top), pos2(MIDDLE + half(foot), foot), pos2(MIDDLE - half(foot), foot)], round)
}

fn to_back(at: Pos2) -> f32 {
    static BEHIND: LazyLock<[Pos2; 4]> = LazyLock::new(|| sides(BACK, FOOT - 1.0, 1.5, 3.5));
    to_shape(at, &*BEHIND, 3.5)
}

fn to_front(at: Pos2) -> f32 {
    static BODY: LazyLock<[Pos2; 4]> = LazyLock::new(|| sides(FRONT, FOOT, 0.0, 7.0));
    // less round where the lid lies on it, or there would be a gap at its corners
    static RIM: LazyLock<[Pos2; 4]> = LazyLock::new(|| sides(FRONT, FOOT - 20.0, 0.0, 3.5));
    to_shape(at, &*BODY, 7.0).min(to_shape(at, &*RIM, 3.5))
}

/// Three hollows down its front.
fn to_hollow(at: Pos2) -> f32 {
    let down = Rect::from_x_y_ranges(-2.5..=2.5, 44.0..=87.0);
    let apart = 20.0 - 3.5 * (at.y - down.top()) / down.height();
    [-apart, 0.0, apart].map(|x| to_box(pos2(at.x - MIDDLE - x, at.y), down, 2.5)).into_iter().fold(f32::MAX, f32::min)
}

fn to_lid(at: Pos2) -> f32 {
    to_box(at, LID, 4.5)
}

/// Something in front of what is there already, `away` from here, and its shadow on that.
fn lay(under: Color32, color: [f32; 3], away: f32, scale: f32) -> Color32 {
    let [r, g, b, a] = under.to_array();
    let [r, g, b] = [r, g, b].map(|c| (f32::from(c) * (1.0 - shadow(away))).round() as u8);
    Color32::from_rgba_premultiplied(r, g, b, a).blend(solid(color, cover(away, scale)))
}

fn back(at: Pos2, scale: f32, shades: &Shades) -> Color32 {
    let away = to_back(at);
    solid(inner(at, scale, shades, at.y < BACK + 2.5, away), cover(away, scale))
}

fn front(under: Color32, at: Pos2, scale: f32, shades: &Shades) -> Color32 {
    let (away, hollow) = (to_front(at), cover(to_hollow(at), scale));
    let color = outer(at, scale, shades, FRONT, at.y < FRONT + 2.5, away);
    // the light gets to the lower end of each
    let end = (cover(to_hollow(at - vec2(0.0, 1.5)), scale) - hollow).max(0.0);
    let color = between([color, shades.light], end * 0.35);
    lay(under, between([color, between(shades.back, at.y / FOOT)], hollow * 0.7), away, scale)
}

fn empty(at: Pos2, scale: f32, shades: &Shades) -> Color32 {
    front(back(at, scale, shades), at, scale, shades)
}

fn full(at: Pos2, scale: f32, shades: &Shades) -> Color32 {
    /// How far right and down they begin, the one behind first, and what they are coloured in.
    const CARDS: [(Pos2, [f32; 3]); 2] = [(pos2(24.0, 24.0), [140.0, 143.0, 150.0]), (pos2(15.0, 30.0), [190.0, 193.0, 200.0])];
    let mut there = back(at, scale, shades);
    // the front hides the rest of them
    if at.y < FRONT + 4.0 {
        // they lean as the lid does, which lies on them
        let at = turned(at, AJAR);
        for (corner, color) in CARDS {
            let away = to_box(at, Rect::from_min_size(corner, vec2(60.0, 40.0)), 3.5);
            let edge = if at.y < corner.y + 2.5 { hair(away, 1.0, scale) * 0.5 } else { 0.0 };
            there = lay(there, between([color, [255.0; 3]], edge), away, scale);
        }
    }
    front(there, at, scale, shades)
}

fn shade(at: Pos2, scale: f32, _: &Shades) -> Color32 {
    solid([0.0; 3], shadow(to_lid(at)) * cover(to_front(at), scale))
}

/// With its handle, which stands behind it as the tab of a folder does.
fn lid(at: Pos2, scale: f32, shades: &Shades) -> Color32 {
    let grip = Rect::from_center_size(pos2(MIDDLE, LID.top()), vec2(32.0, 14.0));
    let (away, handle, seen) = (to_lid(at), to_box(at, grip, 3.5), scale / FINER);
    let behind = solid(inner(at, seen, shades, at.y < grip.top() + 2.5, handle), cover(handle, scale));
    behind.blend(solid(outer(at, seen, shades, LID.top(), at.y < LID.top() + 3.5, away), cover(away, scale)))
}

#[cfg(test)]
mod tests {
    use super::super::{GREY, USUAL};
    use super::*;

    fn sum(color: Color32) -> u32 {
        [color.r(), color.g(), color.b()].map(u32::from).iter().sum()
    }

    #[test]
    fn a_bin_fills_its_room_and_nothing_beyond() {
        let shades = Shades::of(GREY);
        for scale in [0.3, 0.6, 1.0, 1.25, 2.4] {
            for (part, inside) in [(empty as Part, pos2(MIDDLE, 95.0)), (full, pos2(MIDDLE, 95.0)), (lid, LID.center())] {
                let image = draw(scale, &shades, part);
                let [w, h] = image.resolution();
                assert_eq!([w, h], [(SIZE.x * scale).ceil() as usize, (SIZE.y * scale).ceil() as usize]);
                let at = |at: Pos2| image.pixels()[(at.y * scale) as usize * w + (at.x * scale) as usize].a();
                assert_eq!([at(inside), at(pos2(0.5, 0.5)), at(pos2(100.0, 60.0)), at(pos2(135.0, 103.0))], [255, 0, 0, 0], "{scale}");
            }
        }
        // it stands where the folders stand, and begins where they do
        assert!(to_front(pos2(MIDDLE, FOOT)).abs() < 0.01 && to_lid(pos2(EDGE, LID.center().y)).abs() < 0.01);
    }

    #[test]
    fn light_falls_on_a_bin_of_any_colour() {
        for color in USUAL.into_iter().chain([[228; 3], [255; 3], [0; 3], [255, 0, 210]]) {
            let shades = Shades::of(color);
            let [edge, below] = [LID.top() + 0.5, LID.center().y].map(|y| sum(lid(pos2(20.0, y), FINER, &shades)));
            let [rim, front, foot] = [FRONT + 0.5, 40.0, 95.0].map(|y| sum(empty(pos2(MIDDLE, y), 1.0, &shades)));
            let hollow = sum(empty(pos2(MIDDLE, 60.0), 1.0, &shades));
            assert!(edge >= below && rim >= front && front >= foot && hollow <= foot, "{color:?}");
        }
    }

    #[test]
    fn a_lid_is_shut_or_leans_on_what_is_there_or_is_lifted() {
        let corner = LID.right_top();
        assert_eq!(lifted(corner, false, 0.0), corner);
        let up = [(false, 0.0), (true, 0.0), (true, 0.6), (true, 1.0)].map(|(full, lift)| lifted(corner, full, lift).y);
        assert!(up.windows(2).all(|two| two[1] < two[0] - 1.0), "{up:?}");
        assert!(lifted(corner, false, 0.6).y < corner.y - 5.0);
        // there is no more room than that over it, and over its handle
        let handle = lifted(pos2(MIDDLE + 16.0, LID.top() - 7.0), true, 1.0).y;
        assert!(up[3].min(handle) > -3.0, "{up:?} {handle}");
        // and the cards are seen under it
        let (at, shades) = (pos2(70.0, 26.0), Shades::of(GREY));
        assert!(to_lid(turned(at + vec2(0.0, leaning(true, 0.0).1), AJAR)) > 0.0);
        assert!(sum(full(at, 1.0, &shades)) > 2 * sum(empty(at, 1.0, &shades)));
    }

    #[test]
    fn nothing_that_is_seen_is_left_out_behind_the_lid() {
        let shades = Shades::of(GREY);
        for (is_full, part) in [(false, empty as Part), (true, full)] {
            for lift in [0.0, 0.3, 0.6, 1.0] {
                let [left, right] = under(is_full, lift, 0.5);
                let (turn, up) = leaning(is_full, lift);
                for at in (0..272 * 100).map(|i| pos2((i % 272) as f32, (i / 272) as f32) / 2.0) {
                    let above = (right - left).x * (at - left).y - (right - left).y * (at - left).x < 0.0;
                    let hidden = to_lid(turned(at + vec2(0.0, up), turn)) < 0.0;
                    assert!(hidden || !above && (left.x..right.x).contains(&at.x) || part(at, 1.0, &shades).a() == 0, "{is_full} {lift} {at:?}");
                }
            }
        }
    }
}
