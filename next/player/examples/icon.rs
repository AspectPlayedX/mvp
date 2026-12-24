//! Paints the icon of the Mac's bundle into a folder that `iconutil` makes one file of, see scripts/pack-mac.sh.

#[allow(dead_code)]
#[path = "../src/mark.rs"]
mod mark;

use std::path::{Path, PathBuf};

/// The sides of the pictures, and of the tile in them: an icon there stands free, as wide as all the others.
const SIZES: [(u32, u32); 7] = [(16, 14), (32, 26), (64, 52), (128, 104), (256, 206), (512, 412), (1024, 824)];
/// Those that also go by the name of half their size, for screens with four pixels to a point.
const NAMES: [(u32, &str); 10] = [
    (16, "16x16"),
    (32, "16x16@2x"),
    (32, "32x32"),
    (64, "32x32@2x"),
    (128, "128x128"),
    (256, "128x128@2x"),
    (256, "256x256"),
    (512, "256x256@2x"),
    (512, "512x512"),
    (1024, "512x512@2x"),
];

/// The largest tile there is a drawing of, in this size. What is upright in it stays on whole pixels.
fn cut(size: u32) -> [f32; 6] {
    let (of, large) = mark::SIZES[mark::SIZES.len() - 1];
    let [round, edge, line, left, half, tip] = large.map(|n| n * size as f32 / of as f32);
    [round, edge.round(), line.round().max(1.0), left.round(), half.round(), tip]
}

fn painted(size: u32, tile: u32) -> Vec<u8> {
    let (mark, margin) = (mark::rgba(tile, cut(tile)), (size - tile) / 2);
    let mut picture = vec![0; (size * size * 4) as usize];
    for (y, row) in (margin..).zip(mark.chunks_exact((tile * 4) as usize)) {
        let at = ((y * size + margin) * 4) as usize;
        picture[at..at + row.len()].copy_from_slice(row);
    }
    picture
}

fn save(file: &Path, size: u32, picture: &[u8]) -> Result<(), png::EncodingError> {
    let mut encoder = png::Encoder::new(std::fs::File::create(file)?, size, size);
    encoder.set_color(png::ColorType::Rgba);
    encoder.write_header()?.write_image_data(picture)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let folder = PathBuf::from(std::env::args_os().nth(1).ok_or("icon <folder.iconset>")?);
    std::fs::create_dir_all(&folder)?;
    for (size, tile) in SIZES {
        let picture = painted(size, tile);
        for (_, name) in NAMES.iter().filter(|(of, _)| *of == size) {
            save(&folder.join(format!("icon_{name}.png")), size, &picture)?;
        }
    }
    Ok(())
}
