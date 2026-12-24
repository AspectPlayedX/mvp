//! What the ground of the window is made of (see `ground`): a picture, the same picture out of focus, and the light of the play
//! shape of the icon. The clear one is painted for the pixels a window really has, and all of them show the whole picture: so they
//! only have to be laid somewhere else, not painted anew, before they can be seen in a window of another size.

use std::f32::consts::{PI, TAU};
use std::ops::Range;
use std::thread;

use eframe::egui::{pos2, vec2, Color32, ColorImage, Pos2, Rect, Vec2};
use zune_jpeg::zune_core::bytestream::ZCursor;
use zune_jpeg::JpegDecoder;

use crate::{mark, theme};

/// What the window opens with, and what still has room for everything.
pub const SIZE: Vec2 = vec2(800.0, 480.0);
pub const SMALLEST: Vec2 = vec2(640.0, 440.0);
/// The foot stays out of focus for good; the pane is what lies above it.
pub const FOOT: f32 = 72.0;
/// The words take this much of the left. The rest of the pane is free for the play shape.
pub const WORDS: f32 = 200.0;

/// A frame of our own, as large as it has to be on a screen at 250 %.
const PICTURE: &[u8] = include_bytes!("../assets/paper-waves.jpg");

/// How far across a window of `SIZE` the middle of the play shape is, how many points one of the 256 pixels of the icon is wide
/// there, and how much larger it gets at most in a larger one.
const PLAY_ACROSS: f32 = 448.0;
const PLAY_SCALE: f32 = 1.3;
const PLAY_GROWS: f32 = 1.6;
/// What is in the middle of the icon's shape, seen from left to right.
const PLAY_MIDDLE: f32 = 122.0;

/// What is blurred is painted with a pixel for this many points, as large as a window of `SIZE` needs it.
const COARSE: f32 = 2.0;
/// How much further the blurred picture goes on around itself, so that it has no dark rim.
const MARGIN: f32 = 80.0;
const BLUR: f32 = 20.0;
const SATURATION: f32 = 1.7;
const BRIGHTNESS: f32 = 0.8;
/// The two blurs of the play shape, in pixels of the icon: a wide one in amber under a narrow one in yellow.
const HALO: f32 = 2.0 * 10.0 / 0.92;
const CORE: f32 = 2.0 * 5.75 / 0.92;
const HALO_SHARE: f32 = 0.4;

type Rgb = [f32; 3];
const AMBER: Rgb = [230.0, 112.0, 20.0];
const GLASS: Rgb = [43.0, 45.0, 50.0];
const GLASS_SHARE: f32 = 0.16;
/// Side of the tile of noise, and how opaque it is: without, the slow gradients would show steps.
pub const GRAIN: usize = 128;
const GRAIN_SHARE: f32 = 7.0;

fn rgb(color: Color32) -> Rgb {
    [color.r(), color.g(), color.b()].map(f32::from)
}

/// The play shape of the icon: a triangle with round corners whose sides fall by 1 in 2.
#[derive(Clone, Copy)]
pub struct Play {
    pub middle: Pos2,
    scale: f32,
    /// centres of the round corners: x of the two on the left, x of the tip's, half the distance of the two
    back: f32,
    tip: f32,
    apart: f32,
    round: f32,
}

impl Play {
    /// In a window of this size it is in the middle of the pane's height, and always the same share of the way from the words to the
    /// right. It grows with the pane.
    pub fn within(window: Vec2) -> Play {
        let (free, high) = (window.x - WORDS, window.y - FOOT);
        let grows = (free / (SIZE.x - WORDS)).min(high / (SIZE.y - FOOT)).min(PLAY_GROWS);
        Play::new(pos2(WORDS + free * (PLAY_ACROSS - WORDS) / (SIZE.x - WORDS), high / 2.0), PLAY_SCALE * grows)
    }

    fn new(middle: Pos2, scale: f32) -> Play {
        let [_, edge, _, left, half, round] = mark::SIZES[mark::SIZES.len() - 1].1;
        let slant = round * 1.25f32.sqrt();
        let back = left + round;
        let x = |v: f32| middle.x + (v - PLAY_MIDDLE) * scale;
        let apart = half - (back - edge) / 2.0 - slant;
        Play { middle, scale, back: x(back), tip: x(edge + 2.0 * (half - slant)), apart: apart * scale, round: round * scale }
    }

    /// Half its height at x, below 0 beside it.
    fn half(&self, x: f32) -> f32 {
        let r = self.round;
        let arc = |centre: f32| (r * r - (x - centre).powi(2)).max(0.0).sqrt();
        let (across, up) = (r / 5f32.sqrt(), 2.0 * r / 5f32.sqrt());
        if x < self.back - r || x > self.tip + r {
            -1.0
        } else if x < self.back + across {
            self.apart + arc(self.back)
        } else if x < self.tip + across {
            self.apart + up - (x - self.back - across) / 2.0
        } else {
            arc(self.tip)
        }
    }

    pub fn has(&self, at: Pos2) -> bool {
        (at.y - self.middle.y).abs() <= self.half(at.x)
    }

    pub fn rect(&self) -> Rect {
        let high = self.apart + self.round;
        Rect::from_min_max(pos2(self.back - self.round, self.middle.y - high), pos2(self.tip + self.round, self.middle.y + high))
    }

    /// The square that its light reaches.
    pub fn lit(&self) -> Rect {
        self.rect().expand(3.0 * HALO * self.scale)
    }

    /// All around it, clockwise.
    pub fn outline(&self) -> Vec<Pos2> {
        const STEPS: usize = 32;
        let turn = 2f32.atan();
        let corner = |x: f32, y: f32, from: f32, to: f32| {
            (0..=STEPS).map(move |i| pos2(x, y) + self.round * Vec2::angled(from + (to - from) * i as f32 / STEPS as f32))
        };
        let upper = corner(self.back, self.middle.y - self.apart, PI, TAU - turn);
        let tip = corner(self.tip, self.middle.y, -turn, turn);
        let lower = corner(self.back, self.middle.y + self.apart, turn, PI);
        upper.chain(tip).chain(lower).collect()
    }

    /// How much it fills of each of `side` times `side` squares with this `edge` that begin at `corner`.
    fn filled(&self, corner: Pos2, edge: f32, side: usize) -> Vec<f32> {
        const SLICES: usize = 8;
        let mut out = vec![0.0; side * side];
        for x in 0..side {
            for slice in 0..SLICES {
                let half = self.half(corner.x + (x as f32 + (slice as f32 + 0.5) / SLICES as f32) * edge);
                for y in 0..side {
                    let top = corner.y + y as f32 * edge;
                    let inside = (top + edge).min(self.middle.y + half) - top.max(self.middle.y - half);
                    out[y * side + x] += inside.max(0.0) / edge / SLICES as f32;
                }
            }
        }
        out
    }
}

/// A Gaussian blur of a picture with `channels` numbers for each pixel. It goes on at its edges as it ends there, so that
/// they get no darker, and nothing of it is lost.
pub fn blur(picture: &[f32], width: usize, channels: usize, sigma: f32) -> Vec<f32> {
    let reach = (sigma * 3.0).ceil() as usize;
    let mut kernel: Vec<f32> = (0..=reach).map(|n| (-(n as f32).powi(2) / (2.0 * sigma * sigma)).exp()).collect();
    let sum = kernel[0] + 2.0 * kernel[1..].iter().sum::<f32>();
    kernel.iter_mut().for_each(|k| *k /= sum);
    let (row, height) = (width * channels, picture.len() / (width * channels));

    let mut across = vec![0.0; picture.len()];
    let mut long = vec![0.0; row + 2 * reach * channels];
    for (from, to) in picture.chunks_exact(row).zip(across.chunks_exact_mut(row)) {
        let end = reach * channels;
        long[end..end + row].copy_from_slice(from);
        for n in 0..end {
            long[n] = from[n % channels];
            long[end + row + n] = from[row - channels + n % channels];
        }
        to.iter_mut().zip(&long[end..]).for_each(|(to, v)| *to = v * kernel[0]);
        for (n, k) in kernel.iter().enumerate().skip(1) {
            let sides = long[end - n * channels..].iter().zip(&long[end + n * channels..]);
            to.iter_mut().zip(sides).for_each(|(to, (a, b))| *to += (a + b) * k);
        }
    }
    let mut out = vec![0.0; picture.len()];
    let line = |y: usize| &across[y * row..(y + 1) * row];
    for (y, to) in out.chunks_exact_mut(row).enumerate() {
        to.iter_mut().zip(line(y)).for_each(|(to, v)| *to = v * kernel[0]);
        for (n, k) in kernel.iter().enumerate().skip(1) {
            let sides = line(y.saturating_sub(n)).iter().zip(line((y + n).min(height - 1)));
            to.iter_mut().zip(sides).for_each(|(to, (a, b))| *to += (a + b) * k);
        }
    }
    out
}

pub struct Picture {
    width: usize,
    height: usize,
    rgb: Vec<u8>,
}

impl Picture {
    pub fn new() -> Picture {
        let mut decoder = JpegDecoder::new(ZCursor::new(PICTURE));
        let rgb = decoder.decode().expect("the picture in the program can be read");
        let info = decoder.info().expect("a picture has a size");
        Picture { width: info.width.into(), height: info.height.into(), rgb }
    }

    /// Where the whole of it lies when it covers a window of this size: its middle is in the middle of that.
    pub fn covering(&self, window: Vec2) -> Rect {
        let whole = vec2(self.width as f32, self.height as f32);
        Rect::from_center_size((window / 2.0).to_pos2(), whole * (window.x / whole.x).max(window.y / whole.y))
    }
}

/// Which pixels one of a scaled picture is made of, and how much of each.
struct Taps {
    from: usize,
    share: Vec<f32>,
}

/// For `count` pixels, when the `whole` of a picture lies on `length` of them, beginning at `start`. Catmull-Rom.
fn taps(whole: usize, start: f32, length: f32, count: usize) -> Vec<Taps> {
    let scale = whole as f32 / length;
    let wide = scale.max(1.0);
    let curve = |x: f32| match x.abs() {
        x if x < 1.0 => (1.5 * x - 2.5) * x * x + 1.0,
        x if x < 2.0 => ((-0.5 * x + 2.5) * x - 4.0) * x + 2.0,
        _ => 0.0,
    };
    let one = |i: usize| {
        let middle = (i as f32 + 0.5 - start) * scale - 0.5;
        let (first, last) = ((middle - 2.0 * wide).ceil(), (middle + 2.0 * wide).floor());
        let end = whole as f32 - 1.0;
        let (from, to) = (first.clamp(0.0, end), last.clamp(0.0, end));
        let mut share = vec![0.0; (to - from) as usize + 1];
        // what lies beyond the edge is the edge again
        for n in first as i32..=last as i32 {
            share[((n as f32).clamp(from, to) - from) as usize] += curve((n as f32 - middle) / wide);
        }
        let sum: f32 = share.iter().sum();
        share.iter_mut().for_each(|s| *s /= sum);
        Taps { from: from as usize, share }
    };
    (0..count).map(one).collect()
}

/// The picture laid on a place, for as many pixels as are wanted of it.
struct Laid<'a> {
    picture: &'a Picture,
    across: Vec<Taps>,
    down: Vec<Taps>,
    /// the columns of the picture that are needed at all
    needed: Range<usize>,
}

impl<'a> Laid<'a> {
    fn new(picture: &'a Picture, place: Rect, width: usize, height: usize) -> Laid<'a> {
        let across = taps(picture.width, place.left(), place.width(), width);
        let down = taps(picture.height, place.top(), place.height(), height);
        let needed = across[0].from..across.iter().map(|t| t.from + t.share.len()).max().unwrap_or(0);
        Laid { picture, across, down, needed }
    }

    fn row(&self, y: usize, line: &mut Vec<f32>, out: &mut [f32]) {
        let (row, cut) = (self.picture.width * 3, self.needed.start * 3..self.needed.end * 3);
        line.clear();
        line.resize(cut.len(), 0.0);
        let down = &self.down[y];
        for (n, share) in down.share.iter().enumerate() {
            let from = &self.picture.rgb[(down.from + n) * row..][cut.clone()];
            line.iter_mut().zip(from).for_each(|(to, v)| *to += f32::from(*v) * share);
        }
        for (to, tap) in out.as_chunks_mut::<3>().0.iter_mut().zip(&self.across) {
            let mut sum = [0.0; 3];
            for (from, share) in line[(tap.from - self.needed.start) * 3..].as_chunks::<3>().0.iter().zip(&tap.share) {
                (0..3).for_each(|k| sum[k] += from[k] * share);
            }
            *to = sum;
        }
    }
}

/// Something painted, and which part of the whole picture it shows: from 0 to 1 is all of that, and what is beyond goes on around it.
pub struct Painted {
    pub image: ColorImage,
    pub part: Rect,
}

/// Which part of `place` these are.
fn part_of(place: Rect, rect: Rect) -> Rect {
    let of = |at: Pos2| ((at - place.min) / place.size()).to_pos2();
    Rect::from_min_max(of(rect.min), of(rect.max))
}

/// The picture out of focus, with the colours of what is seen through glass. Like the light it is soft enough to be drawn at any size.
pub fn soft(picture: &Picture) -> Painted {
    let whole = picture.covering(SIZE).size();
    let [width, height] = [whole.x, whole.y].map(|v| ((v + 2.0 * MARGIN) / COARSE).ceil() as usize);
    let all = Rect::from_min_size(Pos2::ZERO, vec2(width as f32, height as f32));
    let place = Rect::from_min_size(pos2(MARGIN, MARGIN) / COARSE, whole / COARSE);
    // around it lies the same picture, a little larger: it goes on in the same colours
    let (inner, outer) = (Laid::new(picture, place, width, height), Laid::new(picture, all, width, height));
    let mut out = vec![0.0; width * height * 3];
    let (mut line, mut over_it) = (Vec::new(), vec![0.0; width * 3]);
    for (y, row) in out.chunks_exact_mut(width * 3).enumerate() {
        outer.row(y, &mut line, row);
        if place.y_range().contains(y as f32 + 0.5) {
            inner.row(y, &mut line, &mut over_it);
            let on = (0..width).filter(|x| place.x_range().contains(*x as f32 + 0.5));
            on.for_each(|x| row[x * 3..x * 3 + 3].copy_from_slice(&over_it[x * 3..x * 3 + 3]));
        }
    }
    let out = blur(&out, width, 3, BLUR / COARSE);
    let colors = out.as_chunks::<3>().0.iter().map(|c| {
        let grey = 0.213 * c[0] + 0.715 * c[1] + 0.072 * c[2];
        let mut c = c.map(|v| (grey + (v - grey) * SATURATION).clamp(0.0, 255.0) * BRIGHTNESS);
        over(&mut c, GLASS, GLASS_SHARE);
        let [r, g, b] = c.map(|v| v.round() as u8);
        Color32::from_rgb(r, g, b)
    });
    Painted { image: ColorImage::new([width, height], colors.collect()), part: part_of(place, all) }
}

fn over(c: &mut Rgb, color: Rgb, share: f32) {
    (0..3).for_each(|k| c[k] += (color[k] - c[k]) * share);
}

/// Black with this much of a colour.
fn premultiplied(c: Rgb, share: f32) -> Color32 {
    let [r, g, b] = c.map(|v| v.round() as u8);
    Color32::from_rgba_premultiplied(r, g, b, (share * 255.0).round() as u8)
}

/// A tile of noise, to be laid over the pane pixel by pixel.
pub fn grain(per_point: f32) -> ColorImage {
    let mut seed = 7_u64;
    // it is as fine as a screen at 200 % can show it; on a coarser one several of its grains share a pixel
    let rough = (per_point / 2.0).min(1.0);
    let one = |_| {
        seed = seed * 16_807 % 2_147_483_647;
        let grey = 127.5 + ((seed % 256) as f32 - 127.5) * rough;
        premultiplied([grey * GRAIN_SHARE / 255.0; 3], GRAIN_SHARE / 255.0)
    };
    ColorImage::new([GRAIN; 2], (0..GRAIN * GRAIN).map(one).collect())
}

/// The light of the play shape under the glass, as large as `Play::lit`. It is soft enough to be drawn at any size.
pub fn glow() -> ColorImage {
    let play = Play::new(Pos2::ZERO, PLAY_SCALE);
    let place = play.lit();
    let side = (place.width() / COARSE).ceil() as usize;
    let edge = place.width() / side as f32;
    let shape = play.filled(place.min, edge, side);
    let [halo, core] = [HALO, CORE].map(|sigma| blur(&shape, side, 1, sigma * PLAY_SCALE / edge));
    let yellow = rgb(theme::MARKER);
    let colors = halo.iter().zip(&core).map(|(halo, core)| {
        let halo = halo * HALO_SHARE * (1.0 - core);
        premultiplied(std::array::from_fn(|k| AMBER[k] * halo + yellow[k] * core), halo + core)
    });
    ColorImage::new([side; 2], colors.collect())
}

/// The picture as it is, laid on this place in points, for a screen with so many pixels per point.
pub fn clear(picture: &Picture, place: Rect, per_point: f32) -> Painted {
    let place = place * per_point;
    // all the pixels it touches
    let pixels = Rect::from_min_max(place.min.floor(), place.max.ceil());
    let [width, height] = [pixels.width(), pixels.height()].map(|v| v as usize);
    let laid = Laid::new(picture, place.translate(-pixels.min.to_vec2()), width, height);
    let mut colors = vec![Color32::BLACK; width * height];
    let part = height.div_ceil(thread::available_parallelism().map_or(1, |n| n.get().min(4)));
    let laid = &laid;
    thread::scope(|s| {
        for (n, rows) in colors.chunks_mut(part * width).enumerate() {
            s.spawn(move || {
                let (mut line, mut from) = (Vec::new(), vec![0.0; width * 3]);
                for (y, row) in rows.chunks_exact_mut(width).enumerate().map(|(y, row)| (n * part + y, row)) {
                    laid.row(y, &mut line, &mut from);
                    for (x, (to, c)) in row.iter_mut().zip(from.as_chunks::<3>().0).enumerate() {
                        let noise = (52.982_918 * (0.067_110_56 * x as f32 + 0.005_837_15 * y as f32).fract()).fract() - 0.5;
                        let [r, g, b] = c.map(|v| (v + noise).round() as u8);
                        *to = Color32::from_rgb(r, g, b);
                    }
                }
            });
        }
    });
    Painted { image: ColorImage::new([width, height], colors), part: part_of(place, pixels) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_blur_loses_nothing_and_darkens_no_edge() {
        // a word with room around it: all its ink is still there, and spread out
        let (width, height) = (60, 40);
        let mut word = vec![0.0; width * height];
        (18..22).for_each(|y| word[y * width + 20..y * width + 40].fill(1.0));
        let soft = blur(&word, width, 1, 4.0);
        let sum = |v: &[f32]| v.iter().sum::<f32>();
        assert!((sum(&soft) - sum(&word)).abs() < 0.01, "{} of {}", sum(&soft), sum(&word));
        assert!(soft.iter().all(|v| *v < 0.5) && soft[16 * width + 30] > 0.1);
        // one colour stays that colour up to the corners, each channel for itself
        let flat: Vec<f32> = [10.0, 100.0, 200.0].repeat(12 * 9);
        for (v, was) in blur(&flat, 12, 3, 5.0).iter().zip(&flat) {
            assert!((v - was).abs() < 0.01, "{v} was {was}");
        }
    }

    #[test]
    fn a_scaled_picture_is_the_same_picture() {
        for (whole, start, length, count) in [(100, 0.0, 40.0, 40), (100, -10.0, 60.0, 40), (30, 0.0, 90.0, 90)] {
            let taps = taps(whole, start, length, count);
            for (i, tap) in taps.iter().enumerate() {
                assert!((tap.share.iter().sum::<f32>() - 1.0).abs() < 1e-4 && tap.from + tap.share.len() <= whole);
                // a slope from left to right is still one, but for its ends
                let value: f32 = tap.share.iter().enumerate().map(|(n, s)| (tap.from + n) as f32 * s).sum();
                let wanted = (i as f32 + 0.5 - start) * whole as f32 / length - 0.5;
                let edge = 3.0 * (whole as f32 / length).max(1.0);
                assert!((value - wanted).abs() < 0.02 || wanted < edge || wanted > whole as f32 - edge, "{value} for {wanted}");
            }
        }
    }

    #[test]
    fn the_play_shape_is_that_of_the_icon() {
        let play = Play::within(SIZE);
        let (rect, middle) = (play.rect(), play.middle);
        // as the approved drawing has it: 44 to 216.8 of 256 across, 41.6 to 214.4 down
        for (is, wanted) in [(rect.left(), 346.6), (rect.right(), 571.2), (rect.top(), 91.7), (rect.bottom(), 316.3)] {
            assert!((is - wanted).abs() < 0.1, "{is} instead of {wanted}");
        }
        assert!(play.has(middle) && play.has(rect.left_center() + vec2(1.0, 0.0)) && play.has(rect.right_center() - vec2(1.0, 0.0)));
        assert!(!play.has(rect.left_top() + vec2(1.0, 1.0)) && !play.has(rect.right_top() + vec2(-20.0, 20.0)) && !play.has(pos2(0.0, middle.y)));
        for at in play.outline() {
            assert!((play.half(at.x) - (at.y - middle.y).abs()).abs() < 0.6 || (at.x - rect.left()).min(rect.right() - at.x) < 1.0, "{at:?}");
        }
        let area: f32 = play.filled(rect.min, 2.0, 120).iter().sum::<f32>() * 4.0;
        let exact: f32 = (0..SIZE.x as usize * 10).map(|x| play.half(x as f32 / 10.0).max(0.0) * 0.2).sum();
        assert!((area - exact).abs() < 60.0, "{area} instead of {exact}");
    }

    #[test]
    fn the_play_shape_grows_with_the_pane_and_keeps_clear_of_the_words() {
        for window in [SMALLEST, SIZE, vec2(1100.0, 480.0), vec2(800.0, 800.0), vec2(640.0, 1400.0), vec2(1280.0, 720.0), vec2(2560.0, 1400.0)] {
            let play = Play::within(window);
            let (rect, lit) = (play.rect(), play.lit());
            assert!(rect.left() > WORDS + 40.0 && rect.right() < window.x - 40.0, "{rect:?} in {window:?}");
            // its light ends within the pane
            assert!(lit.top() >= 0.0 && lit.bottom() <= window.y - FOOT && (lit.width() - lit.height()).abs() < 0.1, "{lit:?} in {window:?}");
            assert!((rect.center().y - (window.y - FOOT) / 2.0).abs() < 0.01);
        }
        let grows = |x: f32, y: f32| Play::within(vec2(x, y)).scale / PLAY_SCALE;
        assert!(grows(1100.0, 480.0) == 1.0 && grows(800.0, 800.0) == 1.0 && grows(2560.0, 1400.0) == PLAY_GROWS);
        assert!(grows(640.0, 440.0) < 1.0 && grows(1000.0, 600.0) > 1.2);
    }

    #[test]
    fn the_light_is_yellow_in_the_middle_and_ends_softly() {
        let glow = glow();
        let [side, _] = glow.resolution();
        let at = |x: f32, y: f32| glow.pixels()[(y * side as f32) as usize * side + (x * side as f32) as usize];
        assert_eq!(at(0.45, 0.5), theme::MARKER);
        for n in 0..side {
            for edge in [n, n * side, n * side + side - 1, (side - 1) * side + n] {
                assert!(glow.pixels()[edge].a() <= 1, "{:?}", glow.pixels()[edge]);
            }
        }
    }

    #[test]
    fn it_covers_a_window_of_any_shape_and_scale() {
        let picture = Picture::new();
        let soft = soft(&picture);
        for (window, per_point) in [(SIZE, 1.0), (vec2(300.0, 350.0), 1.25), (vec2(500.0, 170.0), 1.5)] {
            let place = picture.covering(window);
            let whole = Rect::from_min_size(Pos2::ZERO, window);
            assert!(place.expand(0.01).contains_rect(whole) && (place.width() - window.x).min(place.height() - window.y) < 0.01, "{place:?}");
            // never stretched
            assert!((place.aspect_ratio() - picture.width as f32 / picture.height as f32).abs() < 1e-3);
            let clear = clear(&picture, place, per_point);
            for part in [clear.part, soft.part] {
                let seen = |at: Pos2| place.min + at.to_vec2() * place.size();
                let lies = Rect::from_min_max(seen(part.min), seen(part.max));
                assert!(lies.expand(0.01).contains_rect(whole), "{lies:?} in {window:?}");
            }
            // each of its pixels is one of the window
            let [width, height] = clear.image.resolution().map(|n| n as f32 / per_point);
            let lies = clear.part.size() * place.size();
            assert!((lies.x - width).abs() < 0.01 && (lies.y - height).abs() < 0.01, "{lies:?}, {width} x {height}");
        }
    }
}
