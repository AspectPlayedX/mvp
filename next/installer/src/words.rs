//! The words on the pane. What comes along is sharp; what stays behind is out of focus. It is a real blur, made anew for every
//! step of the way: a sharp word shining through a soft one would be seen as two.

use std::sync::Arc;

use eframe::egui::epaint::text::VariationCoords;
use eframe::egui::text::{LayoutJob, TextFormat};
use eframe::egui::{pos2, vec2, Color32, ColorImage, Context, Galley, Painter, Pos2, Rect, Shape, TextureHandle, TextureOptions};

use crate::features::TOOLS;
use crate::picture::blur;
use crate::theme::T1;
use crate::turn::{settle, Turn};

/// How a word is seen: how far out of focus, in points, and how opaque.
pub type Look = [f32; 2];
pub const SHARP: Look = [0.0, 1.0];
pub const SOFT: Look = [2.2, 0.73];
/// What stays behind, once the others are on their way.
const LEFT: Look = [2.2, 0.32];
/// With the pointer on it a word comes half-way to what a press would make of it, and with the button down a bit further.
const SHARP_OVER: Look = [0.5, 0.86];
const SHARP_DOWN: Look = [1.2, 0.68];
const SOFT_OVER: Look = [0.7, 0.86];
const SOFT_DOWN: Look = [0.3, 0.94];

/// A turn from one look to another takes this long, and in a sweep each word begins so much after the one before.
const TURN: f32 = 0.34;
pub const SWEEP: f32 = 0.045;
/// Out of focus by less than this, in pixels, nobody sees it.
const NOTHING: f32 = 0.05;

/// What a word looks like. `fresh`: just pressed, so it shows what has become of it although the pointer is still there.
pub fn look(on: bool, over: bool, down: bool, keys: bool, fresh: bool) -> Look {
    match on {
        true if down && !fresh => SHARP_DOWN,
        true if over && !fresh => SHARP_OVER,
        true => SHARP,
        false if down && !fresh => SOFT_DOWN,
        false if (over || keys) && !fresh => SOFT_OVER,
        false => SOFT,
    }
}

/// The same while the work is done.
pub fn look_left(on: bool) -> Look {
    if on { SHARP } else { LEFT }
}

/// The letters of one word as a picture, with room around them for the blur.
struct Letters {
    ink: Vec<f32>,
    size: [usize; 2],
    /// from where the word stands to the corner of the picture, in pixels
    corner: [i32; 2],
    /// what they last looked like, and how far out of focus that was
    seen: Option<(TextureHandle, f32)>,
}

pub struct Words {
    pub turns: [Turn<2>; TOOLS.len()],
    letters: Vec<Letters>,
    /// the size of a pixel they were made for
    per_point: f32,
}

/// Where a line of text in one font begins for its letters to stand on `at`, on a whole pixel.
pub fn standing(p: &Painter, galley: &Galley, at: Pos2) -> Pos2 {
    let on_pixel = |v: f32| (v * p.pixels_per_point()).round() / p.pixels_per_point();
    let font = &galley.job.sections[0].format.font_id;
    // `theme` has the letters of its fonts a little higher than their line says
    let higher = p.fonts_mut(|f| {
        let fonts = f.definitions();
        fonts.families.get(&font.family).and_then(|names| fonts.font_data.get(names.first()?)).map_or(0.0, |font| font.tweak.y_offset_factor)
    });
    let row = &galley.rows[0];
    let line = row.glyphs.first().map_or(0.0, |glyph| glyph.pos.y);
    pos2(on_pixel(at.x), on_pixel(at.y) - row.pos.y - on_pixel(line + higher * font.size))
}

/// The words are the only large text there is, so they take the letters that are drawn for that; a little closer together than
/// they stand by themselves.
fn galley(p: &Painter, word: &str) -> Arc<Galley> {
    let font_id = eframe::egui::FontId::new(24.0, crate::theme::heading().family);
    let coords = VariationCoords::new([(b"opsz", 36.0)]);
    let format = TextFormat { font_id, extra_letter_spacing: -0.24, coords, color: T1, ..Default::default() };
    p.fonts_mut(|f| f.layout_job(LayoutJob::single_section(word.to_owned(), format)))
}

impl Words {
    pub fn new(look: Look) -> Words {
        Words { turns: [Turn::new(look, TURN, settle); TOOLS.len()], letters: Vec::new(), per_point: 0.0 }
    }

    pub fn width(p: &Painter, word: usize) -> f32 {
        galley(p, TOOLS[word].1).size().x
    }

    /// All the letters of the font lie in one picture. Each word is put together from there as egui would do it, pixel by
    /// pixel, so that nothing moves when a sharp word goes out of focus.
    fn gather(&mut self, p: &Painter) {
        let per_point = p.pixels_per_point();
        if self.per_point == per_point {
            return;
        }
        self.per_point = per_point;
        let galleys = TOOLS.map(|(_, word)| galley(p, word));
        let font = p.fonts_mut(|f| f.image());
        let room = (SOFT[0] * per_point * 3.0).ceil() as i32 + 1;
        self.letters = galleys.iter().map(|galley| Letters::new(galley, &font, per_point, room)).collect();
    }

    /// Draws one with its letters standing on `at`.
    pub fn draw(&mut self, p: &Painter, word: usize, at: Pos2, now: f64) {
        let [out, shown] = self.turns[word].at(now);
        let galley = galley(p, TOOLS[word].1);
        let per_point = p.pixels_per_point();
        let corner = standing(p, &galley, at);
        let color = T1.gamma_multiply(shown);
        if out * per_point < NOTHING {
            p.galley_with_override_text_color(corner, galley, color);
            return;
        }
        self.gather(p);
        let letters = &mut self.letters[word];
        let texture = letters.out_of_focus(p.ctx(), out * per_point);
        let pixel = |v: f32, by: i32| ((v * per_point).round() + by as f32) / per_point;
        let from = pos2(pixel(corner.x, letters.corner[0]), pixel(corner.y, letters.corner[1]));
        let size = vec2(letters.size[0] as f32, letters.size[1] as f32) / per_point;
        p.add(Shape::image(texture, Rect::from_min_size(from, size), Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)), color));
    }
}

impl Letters {
    fn new(galley: &Galley, font: &ColorImage, per_point: f32, room: i32) -> Letters {
        let pixel = |v: f32| (v * per_point).round() as i32;
        let all = || galley.rows.iter().flat_map(|row| row.glyphs.iter().map(move |glyph| (row.pos.to_vec2(), glyph)));
        let glyphs = || all().filter(|(_, glyph)| !glyph.uv_rect.is_nothing());
        let place = |(row, glyph): &(eframe::egui::Vec2, &eframe::egui::epaint::text::Glyph)| {
            let at = glyph.pos + glyph.uv_rect.offset;
            let [left, top] = [pixel(at.x) + pixel(row.x), pixel(at.y) + pixel(row.y)];
            let [wide, high] = std::array::from_fn(|k| i32::from(glyph.uv_rect.max[k] - glyph.uv_rect.min[k]));
            [left, top, left + wide, top + high]
        };
        let bounds = glyphs().map(|glyph| place(&glyph)).fold([i32::MAX, i32::MAX, i32::MIN, i32::MIN], |b, r| {
            [b[0].min(r[0]), b[1].min(r[1]), b[2].max(r[2]), b[3].max(r[3])]
        });
        let corner = [bounds[0] - room, bounds[1] - room];
        let size = [bounds[2] - bounds[0], bounds[3] - bounds[1]].map(|v| (v + 2 * room) as usize);
        let mut ink = vec![0.0_f32; size[0] * size[1]];
        for (row, glyph) in glyphs() {
            let [left, top, right, bottom] = place(&(row, glyph));
            let [u, v] = glyph.uv_rect.min.map(usize::from);
            for (y, from) in (top..bottom).zip(v..) {
                let to = &mut ink[(y - corner[1]) as usize * size[0]..][(left - corner[0]) as usize..(right - corner[0]) as usize];
                let letter = &font.pixels()[from * font.width() + u..];
                // letters may overlap by a pixel
                to.iter_mut().zip(letter).for_each(|(to, from)| *to += (1.0 - *to) * f32::from(from.a()) / 255.0);
            }
        }
        Letters { ink, size, corner, seen: None }
    }

    fn out_of_focus(&mut self, ctx: &Context, sigma: f32) -> eframe::egui::TextureId {
        if let Some((texture, _)) = self.seen.as_ref().filter(|(_, was)| *was == sigma) {
            return texture.id();
        }
        let soft = blur(&self.ink, self.size[0], 1, sigma);
        let image = ColorImage::new(self.size, soft.iter().map(|a| Color32::from_white_alpha((a * 255.0).round() as u8)).collect());
        match &mut self.seen {
            Some((texture, was)) => {
                texture.set(image, TextureOptions::NEAREST);
                *was = sigma;
                texture.id()
            }
            None => self.seen.insert((ctx.load_texture("word", image, TextureOptions::NEAREST), sigma)).0.id(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_word_shows_what_a_press_will_do_and_then_what_it_did() {
        let blur = |on, over, down, keys, fresh| look(on, over, down, keys, fresh)[0];
        for on in [true, false] {
            let at_rest = blur(on, false, false, false, false);
            let toward = |v: f32| if on { v > at_rest } else { v < at_rest };
            assert!(toward(blur(on, true, false, false, false)) && toward(blur(on, true, true, false, false)));
            assert_eq!(blur(on, true, true, false, true), at_rest);
        }
        assert!(look(false, false, false, true, false) == SOFT_OVER && look(true, false, false, true, false) == SHARP);
        assert_eq!(look_left(true), SHARP);
    }
}
