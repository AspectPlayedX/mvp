//! The fonts of the system, found the way all of its programs do: through fontconfig. Its own tools are asked, because they are
//! where fonts are, and the few dozen milliseconds are spent before there is a window.

use std::process::{Command, Stdio};
use std::sync::{Mutex, PoisonError};
use std::thread::{self, JoinHandle};

use eframe::egui::{FontData, FontTweak};
use eframe::epaint::text::VariationCoords;

/// The first of these that is there. The interface was drawn for one with their proportions.
const FAMILIES: [&str; 10] =
    ["Inter", "Inter Variable", "Adwaita Sans", "Noto Sans", "Cantarell", "Ubuntu Sans", "Ubuntu", "Open Sans", "DejaVu Sans", "Liberation Sans"];

/// fontconfig's own numbers for how heavy a font is.
const REGULAR: f32 = 80.0;
const STRONG: f32 = 180.0;

/// Text, strong text and titles.
pub type Faces = [FontData; 3];

static ON_THE_WAY: Mutex<Option<JoinHandle<Option<Faces>>>> = Mutex::new(None);

/// To be ready by the time there is a window.
pub fn look_ahead() {
    *ON_THE_WAY.lock().unwrap_or_else(PoisonError::into_inner) = thread::Builder::new().name("fonts".into()).spawn(find).ok();
}

pub fn faces() -> Option<Faces> {
    let begun = ON_THE_WAY.lock().unwrap_or_else(PoisonError::into_inner).take();
    begun.map_or_else(find, |begun| begun.join().ok().flatten())
}

fn ask(tool: &str, form: &str, pattern: &str) -> Option<String> {
    let answer = Command::new(tool).args(["-f", form, pattern]).stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
    Some(String::from_utf8_lossy(&answer.stdout).into_owned())
}

/// All there are to choose from, by their names.
pub fn families() -> Vec<String> {
    let list = ask("fc-list", "%{family[0]}\n", ":scalable=true").unwrap_or_default();
    let mut all: Vec<String> = list.lines().filter(|name| !name.is_empty()).map(str::to_owned).collect();
    all.sort_by_cached_key(|name| name.to_lowercase());
    all.dedup();
    all
}

/// One font as fontconfig describes it.
#[derive(Clone, Debug, PartialEq)]
struct Entry {
    families: Vec<String>,
    file: String,
    index: u32,
    /// from the lightest to the heaviest it can be
    weight: (f32, f32),
}

fn read_entry(line: &str) -> Option<Entry> {
    let mut parts = line.split('\t');
    let mut next = || parts.next();
    let families = next()?.split(',').map(str::to_owned).collect();
    let (file, index, weight, slant, width) = (next()?.to_owned(), next()?.parse::<u32>().ok()?, next()?, next()?, next()?);
    // "80", or "[0 210]" for one that can be anything in between
    let range = |text: &str| {
        let mut ends = text.trim_matches(['[', ']']).split_whitespace().filter_map(|n| n.parse::<f32>().ok());
        let low = ends.next()?;
        Some((low, ends.next().unwrap_or(low)))
    };
    let (weight, slant, width) = (range(weight)?, range(slant)?, range(width)?);
    let upright = slant.0 <= 0.0 && (width.0..=width.1).contains(&100.0);
    // the high half stands for one of the finished forms of a font that has many: the font itself is listed as well
    (upright && index < 0x1_0000).then_some(Entry { families, file, index, weight })
}

fn find() -> Option<Faces> {
    let list = ask("fc-list", "%{family}\t%{file}\t%{index}\t%{weight}\t%{slant}\t%{width}\n", ":outline=true")?;
    let all: Vec<Entry> = list.lines().filter_map(read_entry).collect();
    FAMILIES.iter().find_map(|family| {
        let [regular, strong] = choose(&all, family)?;
        let coords = |entry: &Entry, weight: f32, size: f32| match entry.weight {
            (low, high) if low < high => VariationCoords::new([(b"wght", weight), (b"opsz", size)]),
            _ => VariationCoords::default(),
        };
        let face = |entry: &Entry, weight, size| {
            let bytes = std::fs::read(&entry.file).ok()?;
            let y_offset_factor = rise(&bytes, entry.index).unwrap_or(0.0);
            let mut font = FontData::from_owned(bytes);
            font.index = entry.index;
            Some(font.tweak(FontTweak { y_offset_factor, coords: coords(entry, weight, size), ..Default::default() }))
        };
        Some([face(&regular, 400.0, 14.0)?, face(&strong, 600.0, 14.0)?, face(&strong, 600.0, 18.0)?])
    })
}

/// A regular one and the nearest to a strong one.
fn choose(all: &[Entry], family: &str) -> Option<[Entry; 2]> {
    let of_it = || all.iter().filter(|e| e.families.iter().any(|f| f == family));
    if let Some(any) = of_it().find(|e| e.weight.0 <= REGULAR && e.weight.1 >= STRONG) {
        return Some([any.clone(), any.clone()]);
    }
    let near = |weight: f32| of_it().min_by(|a, b| (a.weight.0 - weight).abs().total_cmp(&(b.weight.0 - weight).abs()));
    let regular = near(REGULAR).filter(|e| e.weight.0 == REGULAR)?;
    Some([regular.clone(), near(STRONG)?.clone()])
}

/// egui centres a line by its ascent and descent, which leaves capitals too high or too low by this much, in heights of the font.
fn rise(font: &[u8], index: u32) -> Option<f32> {
    let u16_at = |at: usize| Some(u16::from_be_bytes(font.get(at..at + 2)?.try_into().ok()?));
    let u32_at = |at: usize| Some(u32::from_be_bytes(font.get(at..at + 4)?.try_into().ok()?) as usize);
    let i16_at = |at: usize| u16_at(at).map(|n| f32::from(n as i16));
    let start = if font.starts_with(b"ttcf") { u32_at(12 + 4 * index as usize)? } else { 0 };
    let table = |name: &[u8; 4]| {
        let mut entries = (0..usize::from(u16_at(start + 4)?)).map(|i| start + 12 + 16 * i);
        entries.find(|at| font.get(*at..at + 4) == Some(name)).and_then(|at| u32_at(at + 8))
    };
    let (head, hhea, os2) = (table(b"head")?, table(b"hhea")?, table(b"OS/2")?);
    let em = f32::from(u16_at(head + 18)?);
    let capitals = if u16_at(os2)? >= 2 { i16_at(os2 + 88)? } else { 0.7 * em };
    const USE_TYPO: u16 = 1 << 7;
    let at = if u16_at(os2 + 62)? & USE_TYPO != 0 { os2 + 68 } else { hhea + 4 };
    let (ascent, descent) = (i16_at(at)?, i16_at(at + 2)?);
    (em > 0.0).then(|| (capitals - ascent - descent) / 2.0 / em)
}

/// For a script the interface's font doesn't have: whatever the system would write this letter with.
pub fn with_letter(letter: char) -> Option<(String, FontData)> {
    let found = ask("fc-match", "%{file}\t%{index}", &format!("sans-serif:outline=true:charset={:x}", letter as u32))?;
    let (file, index) = found.split_once('\t')?;
    let mut font = FontData::from_owned(std::fs::read(file).ok()?);
    font.index = index.parse::<u32>().ok()? & 0xFFFF;
    Some((file.to_owned(), font))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_right_fonts_are_taken_from_the_list() {
        let list = "Noto Sans\t/f/NotoSans-Bold.ttf\t0\t200\t0\t100\n\
            Noto Sans\t/f/NotoSans-Regular.ttf\t0\t80\t0\t100\n\
            Noto Sans\t/f/NotoSans-Italic.ttf\t0\t80\t100\t100\n\
            Noto Sans\t/f/NotoSans-Condensed.ttf\t0\t80\t0\t75\n\
            Inter,Inter Display\t/f/Inter.ttc\t2\t[0 210]\t0\t100\n\
            Inter\t/f/Inter.ttc\t65538\t80\t0\t100\n\
            nonsense";
        let all: Vec<Entry> = list.lines().filter_map(read_entry).collect();
        assert_eq!(all.len(), 3, "neither slanted nor narrow ones, nor those that are inside another");
        let [regular, strong] = choose(&all, "Noto Sans").unwrap();
        assert_eq!((regular.file.as_str(), strong.file.as_str()), ("/f/NotoSans-Regular.ttf", "/f/NotoSans-Bold.ttf"));
        let [regular, strong] = choose(&all, "Inter").unwrap();
        assert_eq!((regular.index, regular.weight, regular == strong), (2, (0.0, 210.0), true));
        assert!(choose(&all, "Cantarell").is_none());
    }

    #[test]
    fn capitals_end_up_in_the_middle() {
        // what fontconfig finds here, if it is installed
        for font in find().into_iter().flatten() {
            let up = rise((*font.font).as_ref(), font.index).unwrap();
            assert!((-0.2..0.1).contains(&up), "{up}");
        }
        assert_eq!(rise(b"no font", 0), None);
    }
}
