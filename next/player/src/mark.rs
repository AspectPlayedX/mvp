//! The player's own mark: a play shape of light, half of it behind a pane of glass. build.rs paints the icon of the exe from
//! it. Every size has whole pixels of its own for the edge of the glass and its line of light.

/// One size of the icon, in its own pixels: corner radius of the tile, right edge of the glass, width of the line on that
/// edge, left end of the play shape, half its height at the edge of the glass, its corner radius.
pub const SIZES: [(u32, [f32; 6]); 8] = [
    (16, [3.5, 6.0, 1.0, 2.0, 5.0, 1.6]),
    (20, [4.5, 8.0, 1.0, 2.0, 6.0, 2.4]),
    (24, [5.0, 10.0, 1.0, 3.0, 7.0, 2.4]),
    (32, [7.0, 14.0, 1.0, 4.0, 9.0, 3.2]),
    (40, [8.5, 17.0, 1.0, 5.0, 11.0, 3.8]),
    (48, [10.0, 21.0, 1.0, 8.0, 12.0, 4.5]),
    (64, [14.0, 28.0, 1.0, 11.0, 17.0, 6.0]),
    (256, [56.0, 112.0, 3.0, 44.0, 66.0, 22.0]),
];

type Rgb = [f32; 3];
const TOP: Rgb = [52.0, 55.0, 62.0];
const FOOT: Rgb = [20.0, 21.0, 25.0];
const TIP: Rgb = [237.0, 238.0, 240.0];
const GLOW: Rgb = [248.0, 209.0, 79.0];
const AMBER: Rgb = [230.0, 112.0, 20.0];
const WHITE: Rgb = [255.0; 3];
const BLACK: Rgb = [0.0; 3];

/// Points looked at along each side of a pixel, and upright slices the blurred shape is summed from.
const SAMPLES: u32 = 8;
const SLICES: usize = 48;

/// A triangle with round corners that points right. Its sides fall by 1 in 2.
struct Play {
    left: f32,
    right: f32,
    /// centres of the round corners: x of the two on the left, half their distance, x of the tip's
    back: f32,
    apart: f32,
    tip: f32,
    round: f32,
}

impl Play {
    fn new([_, edge, _, left, half, round]: [f32; 6]) -> Self {
        let slant = round * 1.25f32.sqrt();
        let (back, tip) = (left + round, edge + 2.0 * (half - slant));
        Play { left, right: tip + round, back, apart: half - (back - edge) / 2.0 - slant, tip, round }
    }

    /// Half its height at x.
    fn half(&self, x: f32) -> f32 {
        let r = self.round;
        let arc = |centre: f32| (r * r - (x - centre).powi(2)).max(0.0).sqrt();
        let (across, up) = (r / 5f32.sqrt(), 2.0 * r / 5f32.sqrt());
        if x < self.left || x > self.right {
            0.0
        } else if x < self.back + across {
            self.apart + arc(self.back)
        } else if x < self.tip + across {
            self.apart + up - (x - self.back - across) / 2.0
        } else {
            arc(self.tip)
        }
    }

    /// How much light of the shape blurred by `sigma` reaches the middle of every pixel, 0 to 1.
    fn blurred(&self, size: u32, sigma: f32) -> Vec<f32> {
        let wide = (self.right - self.left) / SLICES as f32;
        let step = |v: f32| 1.0 / (1.0 + (-1.702 * v / sigma).exp());
        let (mut across, mut down) = (Vec::new(), Vec::new());
        for pixel in (0..size).map(|p| p as f32 + 0.5) {
            for slice in 0..SLICES {
                let x = self.left + (slice as f32 + 0.5) * wide;
                let (half, y) = (self.half(x), pixel - size as f32 / 2.0);
                across.push((-(pixel - x).powi(2) / (2.0 * sigma * sigma)).exp() * wide / (sigma * 2.5066));
                down.push(step(y + half) - step(y - half));
            }
        }
        let sum = |x: usize, y: usize| (0..SLICES).map(|s| across[x * SLICES + s] * down[y * SLICES + s]).sum::<f32>();
        let n = size as usize;
        (0..n * n).map(|i| sum(i % n, i / n).min(1.0)).collect()
    }
}

/// The picture from the top row down, in RGBA with straight alpha.
pub fn rgba(size: u32, cut: [f32; 6]) -> Vec<u8> {
    let [round, edge, line, ..] = cut;
    let (n, unit, large) = (size as f32, size as f32 / 256.0, size >= 48);
    let play = Play::new(cut);
    let (halo, core) = (play.blurred(size, 32.0 * unit), play.blurred(size, 11.0 * unit));
    let (bright, rim) = (if size > 24 { 0.40 } else { 0.30 }, (1.5 * unit).max(1.0));
    // on a dark taskbar the foot of the line would stick out of a tile this small
    let foot = if size > 32 { 0.30 } else { 0.12 };
    // None outside the tile
    let colour = |x: f32, y: f32, pixel: usize| {
        // distance to the edge of the tile, below 0 inside
        let side = |v: f32| (v - n / 2.0).abs() - n / 2.0 + round;
        let (a, b) = (side(x), side(y));
        let out = a.max(0.0).hypot(b.max(0.0)) + a.max(b).min(0.0) - round;
        if out > 0.0 {
            return None;
        }
        let t = y / n;
        let mut c: Rgb = std::array::from_fn(|k| TOP[k] + (FOOT[k] - TOP[k]) * t);
        let mut over = |colour: Rgb, alpha: f32| (0..3).for_each(|k| c[k] += (colour[k] - c[k]) * alpha);
        if x < edge {
            over(WHITE, 0.17 - 0.08 * t);
            over(AMBER, 0.28 * halo[pixel]);
            over(GLOW, 0.97 * core[pixel]);
            if x >= edge - line {
                over(WHITE, if t < 0.22 { 0.4 + 2.5 * t } else { 0.95 - (0.95 - foot) * (t - 0.22) / 0.78 });
            }
        } else {
            if (y - n / 2.0).abs() <= play.half(x) {
                over(TIP, 1.0);
            }
            if large {
                // the pane throws a shadow
                over(BLACK, 0.38 * (-(x - edge) / (9.0 * unit)).exp());
            }
        }
        if out > -rim {
            over(WHITE, (bright - (bright - 0.06) * t * 2.0).max(0.06));
        }
        Some(c)
    };
    let mut out = Vec::with_capacity((size * size * 4) as usize);
    for (y, x) in (0..size).flat_map(|y| (0..size).map(move |x| (y, x))) {
        let (mut sum, mut hits) = ([0.0; 3], 0.0);
        for s in 0..SAMPLES * SAMPLES {
            let at = |pixel: u32, step: u32| pixel as f32 + (step as f32 + 0.5) / SAMPLES as f32;
            if let Some(c) = colour(at(x, s % SAMPLES), at(y, s / SAMPLES), (y * size + x) as usize) {
                (0..3).for_each(|k| sum[k] += c[k]);
                hits += 1.0;
            }
        }
        // half a level of noise, or the slow gradients show steps
        let noise = if large { (52.982_918 * (0.067_110_56 * x as f32 + 0.005_837_15 * y as f32).fract()).fract() - 0.5 } else { 0.0 };
        out.extend(sum.map(|s: f32| if hits > 0.0 { (s / hits + noise).round() as u8 } else { 0 }));
        out.push((hits / (SAMPLES * SAMPLES) as f32 * 255.0).round() as u8);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_edge_of_the_glass_is_sharp_in_every_size() {
        for (size, cut) in SIZES {
            let picture = rgba(size, cut);
            let pixel = |x: u32| {
                let at = ((size / 2 * size + x) * 4) as usize;
                [picture[at], picture[at + 1], picture[at + 2]].map(i32::from)
            };
            let [_, edge, line, left, ..] = cut.map(|v| v as u32);
            // the line, the white tip right beside it, and the yellow light behind the glass
            assert!(pixel(edge - 1).iter().all(|c| *c > 185), "line at {size}: {:?}", pixel(edge - 1));
            let light = pixel(edge - line - 1);
            assert!(light[2] < 130 && light[0] > 200, "glass at {size}: {light:?}");
            // from 48 on the pane throws a shadow there
            let tip = pixel(edge);
            let white = if size < 48 { [237, 238, 240] } else { tip };
            assert!(tip == white && tip[0] > 140 && tip[2] - tip[0] < 5, "tip at {size}: {tip:?}");
            // what is behind the glass has no hard end
            assert!(pixel(left)[0] > pixel(left - 1)[0] + 5, "light at {size}");
        }
    }

    #[test]
    fn the_tile_fills_the_square_but_for_its_corners() {
        for (size, cut) in SIZES {
            let picture = rgba(size, cut);
            let alpha = |x: u32, y: u32| picture[((y * size + x) * 4 + 3) as usize];
            assert_eq!(picture.len(), (size * size * 4) as usize);
            let end = size - 1;
            for (x, y) in [(0, 0), (end, 0), (0, end), (end, end)] {
                assert!(alpha(x, y) < 60, "corner {x},{y} at {size} is {}", alpha(x, y));
            }
            for (x, y) in [(size / 2, 0), (0, size / 2), (end, size / 2), (size / 2, end)] {
                assert_eq!(alpha(x, y), 255, "edge {x},{y} at {size}");
            }
        }
    }
}
