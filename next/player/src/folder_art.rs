//! The folders on the start screen: a back with a tab, and a front that is shut, or leans open before the pictures of what
//! is in it. Both are drawn once in the size and the colour from the settings, by how far each pixel is from their edges, and
//! as sharp as the screen is.

use std::sync::LazyLock;

use eframe::egui::epaint::RectShape;
use eframe::egui::{pos2, vec2, Color32, ColorImage, Context, Painter, Pos2, Rect, Shadow, Stroke, StrokeKind, TextureHandle, TextureOptions, Vec2};

use crate::theme;

/// The room one takes at a size of 1, in points. Everything here goes by that, and is made smaller or larger as it is drawn.
pub const SIZE: Vec2 = vec2(136.0, 104.0);
/// Its left and right edges in there. Only a front that leans open reaches further.
pub const EDGE: f32 = 4.0;
/// A picture in it.
pub const CARD: Vec2 = vec2(100.0, 56.0);
/// As many of them are seen.
pub const CARDS: usize = 3;
const FOOT: f32 = 100.0;
/// How far down the front begins when it leans open.
const OPEN: f32 = 63.0;

/// The grey of the player's own surfaces, light enough to stand on the page.
pub const GREY: [u8; 3] = [82, 85, 93];
/// What else they are often coloured in, that grey first. As quiet as it: there may be many folders, and they aren't what is
/// looked for.
pub const USUAL: [[u8; 3]; 8] = [GREY, [202, 160, 68], [190, 112, 66], [176, 82, 82], [142, 104, 172], [78, 122, 184], [66, 142, 142], [96, 146, 96]];

/// The shades of one colour.
#[derive(Clone, Copy)]
struct Shades {
    /// from the top to the foot
    front: [[f32; 3]; 2],
    back: [[f32; 3]; 2],
    /// of an edge that the light falls on
    light: [f32; 3],
}

impl Shades {
    fn of(color: [u8; 3]) -> Shades {
        let color = color.map(f32::from);
        let by = |share: f32| color.map(|c| (c * share).min(255.0));
        // never darker than what it is an edge of
        Shades { front: [by(1.12), by(0.9)], back: [by(0.68), by(0.52)], light: by(1.12).map(|c| c + (255.0 - c) * 0.5) }
    }
}

pub struct Art {
    /// pixels to a point of `SIZE`
    scale: f32,
    /// how large they are, 1 being `SIZE`
    zoom: f32,
    color: [u8; 3],
    back: TextureHandle,
    shut: TextureHandle,
    open: TextureHandle,
}

impl Art {
    pub fn new(ctx: &Context, zoom: f32, color: [u8; 3]) -> Art {
        let (scale, shades) = (ctx.pixels_per_point() * zoom, Shades::of(color));
        let load = |name: &str, part: Part| ctx.load_texture(name, draw(scale, &shades, part), TextureOptions::LINEAR);
        Art { scale, zoom, color, back: load("folder-back", back), shut: load("folder-shut", shut), open: load("folder-open", open) }
    }

    /// Whether it was drawn for this screen, and like this.
    pub fn fits(&self, ctx: &Context, zoom: f32, color: [u8; 3]) -> bool {
        (self.scale, self.zoom, self.color) == (ctx.pixels_per_point() * zoom, zoom, color)
    }

    /// The pictures are those of the newest clips in it, that one first; None for one that isn't there yet. `lift`: how far
    /// it opens up for the pointer, from 0 to 1, or for something that is to go in. `light`: 1, or less for one that is hidden.
    pub fn paint(&self, p: &Painter, at: Pos2, cards: &[Option<&TextureHandle>], lift: f32, light: f32) {
        // pixel on pixel, or it would lose its edges
        let (pixels, zoom) = (p.pixels_per_point(), self.zoom);
        let at = (at.to_vec2() * pixels).round() / pixels;
        let place = Rect::from_min_size(at.to_pos2(), (SIZE * self.scale).ceil() / pixels);
        let round = 4.0 * zoom.clamp(0.5, 1.0);
        let tint = Color32::WHITE.gamma_multiply(light);
        let whole = Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0));
        p.image(self.back.id(), place, whole, tint);
        // they lie one behind the other, each a little further right and up
        let shifts: &[Vec2] = match cards.len().min(CARDS) {
            0 => &[],
            1 => &[Vec2::ZERO],
            2 => &[vec2(-5.0, 3.0), vec2(5.0, -4.0)],
            _ => &[vec2(-9.0, 4.0), vec2(0.0, -2.0), vec2(9.0, -8.0)],
        };
        for (shift, picture) in shifts.iter().zip(cards).rev() {
            let corner = place.min + (vec2((SIZE.x - CARD.x) / 2.0, 23.0 - 3.0 * lift) + *shift) * zoom;
            let card = Rect::from_min_size(corner, CARD * zoom);
            p.add(Shadow { offset: [0, 1], blur: (8.0 * zoom).round() as u8, spread: 0, color: theme::shade(50.0) }.as_shape(card, round));
            p.rect_filled(card, round, theme::RAISED);
            if let Some(picture) = picture {
                p.add(RectShape::filled(card, round, Color32::WHITE).with_texture(picture.id(), theme::crop(picture.resolution_vec2(), CARD)));
            }
            p.rect_stroke(card, round, Stroke::new(1.0, theme::veil(14.0)), StrokeKind::Inside);
        }
        if cards.is_empty() && lift <= 0.0 {
            p.image(self.shut.id(), place, whole, tint);
        } else {
            // it leans further towards whoever looks at it, and stays on its foot
            p.image(self.open.id(), place.with_min_y(place.top() + 5.0 * lift * zoom), whole, tint);
        }
    }
}

/// The bin before the folders, which takes the same room as one of them. Its lid stands open a little when there is something in it.
pub struct Bin {
    scale: f32,
    zoom: f32,
    color: [u8; 3],
}

impl Bin {
    pub fn new(ctx: &Context, zoom: f32, color: [u8; 3]) -> Bin {
        Bin { scale: ctx.pixels_per_point() * zoom, zoom, color }
    }

    /// Whether it was drawn for this screen, and like this.
    pub fn fits(&self, ctx: &Context, zoom: f32, color: [u8; 3]) -> bool {
        (self.scale, self.zoom, self.color) == (ctx.pixels_per_point() * zoom, zoom, color)
    }

    /// `full`: there is something in it. `lift` and `light` are as for a folder.
    pub fn paint(&self, p: &Painter, at: Pos2, full: bool, lift: f32, light: f32) {
        let shades = Shades::of(self.color);
        let tint = |color: [f32; 3]| solid(color, 1.0).gamma_multiply(light);
        let place = |x: f32, y: f32| at + vec2(x, y) * self.zoom;
        let up = 8.0 * lift + if full { 5.0 } else { 0.0 };
        let body = [place(42.0, 30.0), place(94.0, 30.0), place(89.0, FOOT), place(47.0, FOOT)];
        p.add(eframe::egui::Shape::convex_polygon(body.to_vec(), tint(shades.front[1]), Stroke::NONE));
        if full {
            p.rect_filled(Rect::from_min_max(place(50.0, 30.0 - up), place(86.0, 32.0)), 0.0, theme::RAISED.gamma_multiply(light));
        }
        p.rect_filled(Rect::from_min_max(place(36.0, 20.0 - up), place(100.0, 28.0 - up)), 3.0 * self.zoom, tint(shades.front[0]));
        p.rect_filled(Rect::from_min_max(place(58.0, 14.0 - up), place(78.0, 20.0 - up)), 2.0 * self.zoom, tint(shades.front[0]));
    }
}

/// The colour somewhere on a part of it.
type Part = fn(Pos2, f32, &Shades) -> Color32;

/// Each pixel by its middle, in points.
fn draw(scale: f32, shades: &Shades, part: Part) -> ColorImage {
    let [w, h] = [SIZE.x, SIZE.y].map(|n| (n * scale).ceil() as usize);
    let at = |i: usize| pos2(((i % w) as f32 + 0.5) / scale, ((i / w) as f32 + 0.5) / scale);
    ColorImage::new([w, h], (0..w * h).map(|i| part(at(i), scale, shades)).collect())
}

/// How much of a pixel is within an edge that is so far away.
fn cover(away: f32, scale: f32) -> f32 {
    (0.5 - away * scale).clamp(0.0, 1.0)
}

/// How much of a line inside an edge is seen, which is so wide but never less than a pixel.
fn hair(away: f32, wide: f32, scale: f32) -> f32 {
    let thin = scale.min(1.0);
    (wide + away * thin).clamp(0.0, 1.0)
}

/// How far it is to a rectangle with round corners; less than nothing inside.
fn to_box(at: Pos2, place: Rect, round: f32) -> f32 {
    let off = (at - place.center()).abs() - place.size() / 2.0 + Vec2::splat(round);
    off.max(Vec2::ZERO).length() + off.x.max(off.y).min(0.0) - round
}

/// The corners of a shape without hollows, given clockwise, once it is smaller by `round` on every side.
fn inset<const N: usize>(corners: [Pos2; N], round: f32) -> [Pos2; N] {
    let edge = |i: usize| (corners[i % N], (corners[(i + 1) % N] - corners[i % N]).normalized());
    std::array::from_fn(|i| {
        let ((a, along), (b, on)) = (edge(i + N - 1), edge(i));
        let (a, b) = (a + along.rot90() * -round, b + on.rot90() * -round);
        let cross = along.x * on.y - along.y * on.x;
        a + along * (((b - a).x * on.y - (b - a).y * on.x) / cross)
    })
}

/// How far it is to such a shape, rounded out by `round` again.
fn to_shape(at: Pos2, corners: &[Pos2], round: f32) -> f32 {
    let (mut nearest, mut inside) = (f32::MAX, true);
    for i in 0..corners.len() {
        let (from, to) = (corners[i], corners[(i + 1) % corners.len()]);
        let (side, off) = (to - from, at - from);
        nearest = nearest.min((off - side * (off.dot(side) / side.length_sq()).clamp(0.0, 1.0)).length());
        inside &= side.x * off.y - side.y * off.x >= 0.0;
    }
    if inside { -nearest - round } else { nearest - round }
}

fn between([from, to]: [[f32; 3]; 2], share: f32) -> [f32; 3] {
    let share = share.clamp(0.0, 1.0);
    std::array::from_fn(|i| from[i] + (to[i] - from[i]) * share)
}

fn solid(color: [f32; 3], alpha: f32) -> Color32 {
    let [r, g, b] = color.map(|c| c.round() as u8);
    Color32::from_rgba_unmultiplied(r, g, b, (alpha * 255.0).round() as u8)
}

fn to_back(at: Pos2) -> f32 {
    static TAB: LazyLock<[Pos2; 5]> = LazyLock::new(|| inset([pos2(EDGE, 4.0), pos2(50.0, 4.0), pos2(61.0, 17.0), pos2(61.0, 40.0), pos2(EDGE, 40.0)], 3.5));
    let body = Rect::from_min_max(pos2(EDGE, 12.0), pos2(SIZE.x - EDGE, FOOT - 1.0));
    to_box(at, body, 7.0).min(to_shape(at, &*TAB, 3.5))
}

fn back(at: Pos2, scale: f32, shades: &Shades) -> Color32 {
    let away = to_back(at);
    // a hair of light along its upper edge
    let upper = at.y < 24.0 && to_back(at - vec2(0.0, 1.0)) > away;
    let edge = if upper { hair(away, 1.0, scale) * 0.35 } else { 0.0 };
    solid(between([between(shades.back, at.y / FOOT), shades.light], edge), cover(away, scale))
}

fn shut(at: Pos2, scale: f32, shades: &Shades) -> Color32 {
    let top = 23.0;
    front(at, scale, shades, top, to_box(at, Rect::from_min_max(pos2(EDGE, top), pos2(SIZE.x - EDGE, FOOT)), 7.0))
}

fn open(at: Pos2, scale: f32, shades: &Shades) -> Color32 {
    static LEANING: LazyLock<[Pos2; 4]> = LazyLock::new(|| inset([pos2(0.0, OPEN), pos2(SIZE.x, OPEN), pos2(SIZE.x - EDGE - 1.0, FOOT), pos2(EDGE + 1.0, FOOT)], 6.0));
    front(at, scale, shades, OPEN, to_shape(at, &*LEANING, 6.0))
}

/// A front that begins at `top`, `away` from here, and its shadow on what stands behind it.
fn front(at: Pos2, scale: f32, shades: &Shades, top: f32, away: f32) -> Color32 {
    let within = cover(away, scale);
    if within <= 0.0 {
        let shadow = (1.0 - away / 7.0).clamp(0.0, 1.0).powi(2) * 0.4;
        return if at.y < top + 4.0 { solid([0.0; 3], shadow * cover(to_back(at), scale)) } else { Color32::TRANSPARENT };
    }
    let edge = if at.y < top + 6.0 { hair(away, 1.2, scale) * 0.7 } else { 0.0 };
    solid(between([between(shades.front, (at.y - top) / (FOOT - top)), shades.light], edge), within)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edges_are_where_they_are_said_to_be() {
        let place = Rect::from_min_max(pos2(10.0, 10.0), pos2(50.0, 30.0));
        let corners = inset([place.left_top(), place.right_top(), place.right_bottom(), place.left_bottom()], 4.0);
        for (at, away) in [(pos2(30.0, 20.0), -10.0), (pos2(30.0, 5.0), 5.0), (pos2(60.0, 20.0), 10.0), (pos2(12.0, 20.0), -2.0)] {
            assert!((to_box(at, place, 4.0) - away).abs() < 0.001, "{at:?}");
            assert!((to_shape(at, &corners, 4.0) - away).abs() < 0.001, "{at:?} {}", to_shape(at, &corners, 4.0));
        }
        // the corner itself is cut off by its rounding
        let corner = 4.0 * (2f32.sqrt() - 1.0);
        assert!((to_box(place.min, place, 4.0) - corner).abs() < 0.001 && (to_shape(place.min, &corners, 4.0) - corner).abs() < 0.001);
    }

    #[test]
    fn light_falls_on_folders_of_any_colour() {
        for color in USUAL.into_iter().chain([[228; 3], [255; 3], [0; 3], [255, 0, 210]]) {
            let shades = Shades::of(color);
            assert!((0..3).all(|i| shades.light[i] >= shades.front[0][i] && shades.front[0][i] >= shades.front[1][i]), "{color:?}");
        }
    }

    #[test]
    fn a_folder_fills_its_room_and_nothing_beyond() {
        let shades = Shades::of(GREY);
        for scale in [0.5, 1.0, 1.25, 2.0] {
            for part in [back, shut, open] {
                let image = draw(scale, &shades, part);
                assert_eq!(image.resolution(), [(SIZE.x * scale).ceil() as usize, (SIZE.y * scale).ceil() as usize]);
                let at = |x: f32, y: f32| image.pixels()[(y * scale) as usize * image.resolution()[0] + (x * scale) as usize];
                assert_eq!((at(68.0, 90.0).a(), at(0.5, 0.5).a(), at(135.0, 103.0).a()), (255, 0, 0), "{scale}");
            }
            // what is in it is seen over an open front, and the shut one hides it
            assert_eq!((shut(pos2(68.0, 40.0), scale, &shades).a(), open(pos2(68.0, 40.0), scale, &shades).a()), (255, 0));
        }
    }
}
