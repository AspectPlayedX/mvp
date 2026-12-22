//! The player's own mark: a play triangle cut in two, and the piece you keep in yellow. build.rs paints the icon of the exe
//! from it. Drawn small by a formula, its upright edges and the gap would blur, so every size has whole pixels of its own.

/// One size of the icon and where the triangle lies in it: left edge, end of the left piece, start of the right one, top, foot.
pub const SIZES: [(u32, [f32; 5]); 8] = [
    (16, [4.0, 7.0, 8.0, 2.0, 14.0]),
    (20, [5.0, 9.0, 10.0, 3.0, 17.0]),
    (24, [6.0, 11.0, 12.0, 3.0, 21.0]),
    (32, [9.0, 15.0, 17.0, 5.0, 27.0]),
    (40, [11.0, 19.0, 21.0, 6.0, 34.0]),
    (48, [13.0, 23.0, 26.0, 8.0, 40.0]),
    (64, [18.0, 31.0, 34.0, 11.0, 53.0]),
    (256, [72.0, 123.0, 137.0, 44.0, 212.0]),
];

const PLATE: [f32; 3] = [23.0, 24.0, 27.0];
const LEFT: [f32; 3] = [237.0, 238.0, 240.0];
const KEPT: [f32; 3] = [248.0, 209.0, 79.0];

/// Points looked at along each side of a pixel.
const SAMPLES: u32 = 8;

/// The picture from the top row down, in RGBA with straight alpha.
pub fn rgba(size: u32, [x0, a, b, top, foot]: [f32; 5]) -> Vec<u8> {
    let half = size as f32 / 2.0;
    let round = size as f32 * 0.22;
    let (middle, tall) = ((top + foot) / 2.0, foot - top);
    // as wide as an equilateral triangle of that height is
    let wide = tall * 0.866_025_4;
    // None outside the rounded plate
    let colour = |x: f32, y: f32| {
        let corner = |v: f32| ((v - half).abs() - half + round).max(0.0);
        if corner(x).hypot(corner(y)) > round {
            return None;
        }
        let triangle = x >= x0 && (y - middle).abs() <= (x0 + wide - x) / wide * tall / 2.0;
        Some(if triangle && x <= a {
            LEFT
        } else if triangle && x >= b {
            KEPT
        } else {
            PLATE
        })
    };
    let mut out = Vec::with_capacity((size * size * 4) as usize);
    for (y, x) in (0..size).flat_map(|y| (0..size).map(move |x| (y, x))) {
        let (mut sum, mut hits) = ([0.0; 3], 0.0);
        for n in 0..SAMPLES * SAMPLES {
            let at = |pixel: u32, step: u32| pixel as f32 + (step as f32 + 0.5) / SAMPLES as f32;
            if let Some(c) = colour(at(x, n % SAMPLES), at(y, n / SAMPLES)) {
                (0..3).for_each(|k| sum[k] += c[k]);
                hits += 1.0;
            }
        }
        out.extend(sum.map(|s: f32| if hits > 0.0 { (s / hits).round() as u8 } else { 0 }));
        out.push((hits / (SAMPLES * SAMPLES) as f32 * 255.0).round() as u8);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upright_edges_and_the_gap_are_sharp_in_every_size() {
        for (size, cut) in SIZES {
            let picture = rgba(size, cut);
            let [x0, a, b, top, foot] = cut;
            // just above the middle, where the triangle is widest
            let row = ((top + foot) / 2.0) as u32 - 1;
            let pixel = |x: f32| {
                let at = ((row * size + x as u32) * 4) as usize;
                picture[at..at + 4].to_vec()
            };
            let solid = |c: [f32; 3]| vec![c[0] as u8, c[1] as u8, c[2] as u8, 255];
            assert_eq!(pixel(x0 - 1.0), solid(PLATE), "left of the mark at {size}");
            assert_eq!(pixel(x0), solid(LEFT), "first column at {size}");
            assert_eq!(pixel(a - 1.0), solid(LEFT), "last column of the left piece at {size}");
            assert_eq!(pixel(a), solid(PLATE), "gap at {size}");
            assert_eq!(pixel(b - 1.0), solid(PLATE), "gap at {size}");
            assert_eq!(pixel(b), solid(KEPT), "first column of the kept piece at {size}");
        }
    }

    #[test]
    fn the_plate_fills_the_square_but_for_its_corners() {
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
