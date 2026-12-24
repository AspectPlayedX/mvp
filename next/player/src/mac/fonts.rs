//! The fonts of the system. Its own typeface is one file that can be of any weight and is drawn differently for small letters and
//! for large ones, as Windows' is.

use std::ffi::c_void;
use std::path::Path;

use eframe::egui::{FontData, FontTweak};
use eframe::epaint::text::VariationCoords;
use objc2::rc::Retained;
use objc2_foundation::{NSArray, NSString};

use crate::capitals::rise;

const FONTS: &str = "/System/Library/Fonts/";

/// Text, strong text and titles.
pub type Faces = [FontData; 3];

pub fn faces() -> Option<Faces> {
    // its small letters begin at 17 points, and are what it uses for all below that
    let own = read("SFNS.ttf").map(|font| [(400.0, 17.0), (600.0, 17.0), (600.0, 18.0)].map(|(weight, size)| placed(font.clone(), 0, &[(b"wght", weight), (b"opsz", size)])));
    // the one before that has a file for all its weights, one after the other: regular, bold
    own.or_else(|| read("HelveticaNeue.ttc").map(|font| [0, 1, 1].map(|index| placed(font.clone(), index, &[]))))
}

/// None also for one that egui couldn't draw: some of Apple's have their outlines in a form that only Apple knows.
fn read(name: &str) -> Option<FontData> {
    let bytes = std::fs::read(Path::new(FONTS).join(name)).ok()?;
    has_outlines(&bytes).then(|| FontData::from_owned(bytes))
}

/// Copies share the bytes.
fn placed(mut font: FontData, index: u32, axes: &[(&[u8; 4], f32)]) -> FontData {
    font.index = index;
    let y_offset_factor = rise((*font.font).as_ref(), index).unwrap_or(0.0);
    font.tweak(FontTweak { y_offset_factor, coords: VariationCoords::new(axes.iter().map(|(axis, value)| (*axis, *value))), ..Default::default() })
}

/// Looks for one of the two kinds that everybody knows, in the first font of the file.
fn has_outlines(font: &[u8]) -> bool {
    let number = |at: usize, long: usize| font.get(at..at + long).map(|bytes| bytes.iter().fold(0, |n, b| n << 8 | usize::from(*b)));
    let start = if font.starts_with(b"ttcf") { number(12, 4) } else { Some(0) };
    let tables = start.and_then(|start| Some((start, number(start + 4, 2)?)));
    tables.is_some_and(|(start, count)| (0..count).any(|i| matches!(font.get(start + 12 + 16 * i..start + 16 + 16 * i), Some(b"glyf" | b"CFF " | b"CFF2"))))
}

/// All there are to choose from, by their names.
pub fn families() -> Vec<String> {
    #[link(name = "CoreText", kind = "framework")]
    extern "C" {
        fn CTFontManagerCopyAvailableFontFamilyNames() -> *mut c_void;
    }
    // SAFETY: a list of names that is ours to let go of, and AppKit's own kind of list as well
    let list: Option<Retained<NSArray<NSString>>> = unsafe { Retained::from_raw(CTFontManagerCopyAvailableFontFamilyNames().cast()) };
    // those with a dot are the system's own, which no program is to ask for
    let mut all: Vec<String> = list.iter().flat_map(|list| list.iter()).map(|name| name.to_string()).filter(|name| !name.starts_with('.')).collect();
    all.sort_by_cached_key(|name| name.to_lowercase());
    all.dedup();
    all
}

/// For a script the interface's font doesn't have. The last one has something of nearly all of them.
pub fn with_letter(letter: char) -> Option<(String, FontData)> {
    let own = match letter as u32 {
        0x0590..=0x05FF | 0xFB1D..=0xFB4F => "ArialHB.ttc",
        0x0600..=0x06FF | 0x0750..=0x077F | 0xFB50..=0xFDFF | 0xFE70..=0xFEFF => "GeezaPro.ttc",
        0x0900..=0x097F => "Kohinoor.ttc",
        0x0E00..=0x0E7F => "Thonburi.ttc",
        0x1100..=0x11FF | 0x3130..=0x318F | 0xAC00..=0xD7AF => "AppleSDGothicNeo.ttc",
        0x3040..=0x30FF => "ヒラギノ角ゴシック W3.ttc",
        0x2E80..=0x303F | 0x3400..=0x9FFF | 0xF900..=0xFAFF | 0xFF00..=0xFFEF => "Hiragino Sans GB.ttc",
        _ => EVERYTHING,
    };
    [own, EVERYTHING].into_iter().find_map(|name| Some((name.to_owned(), read(name)?)))
}

const EVERYTHING: &str = "Supplemental/Arial Unicode.ttf";

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{self, Context, FontFamily, FontId};

    #[test]
    fn the_system_s_own_typeface_is_there_and_stands_in_the_middle() {
        for font in faces().expect("one of the two") {
            assert!(has_outlines((*font.font).as_ref()));
            assert!((-0.2..0.1).contains(&font.tweak.y_offset_factor), "{}", font.tweak.y_offset_factor);
        }
        assert!(!has_outlines(b"no font") && !has_outlines(b""));
        // not the way out
        assert!(read("SFNS.ttf").is_some(), "its outlines have become Apple's own");
    }

    #[test]
    fn there_are_fonts_and_each_is_listed_once() {
        let names = families();
        assert!(names.iter().any(|name| name == "Helvetica Neue"), "{names:?}");
        assert!(!names.iter().any(|name| name.starts_with('.')));
        assert!(names.windows(2).all(|two| two[0] != two[1]));
    }

    /// The keys as they are called here, and the names of clips from all over the world.
    #[test]
    fn nothing_that_is_written_here_is_a_hollow_box() {
        let ctx = Context::default();
        crate::theme::install(&ctx);
        ctx.run_ui(egui::RawInput::default(), |_| {}).textures_delta.clear();
        for text in ["⌘⇧⌥⌃⌫←→↑↓ ×·–", "Ünïcode Ελλάδα Привет", "日本語 クリップ", "中文视频", "한국어", "עברית", "العربية", "ไทย", "हिन्दी"] {
            for family in [FontFamily::Proportional, FontFamily::Name("strong".into())] {
                let missing: String = text.chars().filter(|c| !ctx.fonts_mut(|fonts| fonts.has_glyph(&FontId::new(13.0, family.clone()), *c))).collect();
                assert_eq!(missing, "", "{text} in {family:?}");
            }
        }
    }
}
