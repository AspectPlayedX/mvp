//! What ffmpeg can't be asked about mp4 files: two small repairs to ones we have just written, which change bytes in place
//! so that nothing in the file moves, and whether one breaks off.

use std::fs::{File, OpenOptions};
use std::io::{Error, ErrorKind, Read, Result, Seek, SeekFrom, Write};
use std::ops::Range;
use std::path::Path;

fn broken() -> Error {
    Error::new(ErrorKind::InvalidData, "not the mp4 it should be")
}

fn open(path: &Path) -> Result<File> {
    OpenOptions::new().read(true).write(true).open(path)
}

/// The boxes a file consists of: kind, and where the content lies. The last may end after the file does.
fn boxes_of_file(file: &mut File) -> Result<Vec<([u8; 4], Range<u64>)>> {
    let length = file.metadata()?.len();
    let mut found = Vec::new();
    let mut at = 0;
    while at + 8 <= length {
        file.seek(SeekFrom::Start(at))?;
        let mut head = [0; 16];
        file.read_exact(&mut head[..8])?;
        let (size, body) = match u32::from_be_bytes(head[..4].try_into().unwrap()) {
            // to the end of the file
            0 => (length - at, 8),
            // too big for 32 bits
            1 => {
                file.read_exact(&mut head[8..])?;
                (u64::from_be_bytes(head[8..].try_into().unwrap()), 16)
            }
            size => (u64::from(size), 8),
        };
        if size < body {
            break;
        }
        found.push((head[4..8].try_into().unwrap(), at + body..at + size));
        at += size;
    }
    Ok(found)
}

/// The content of the first box of this kind.
fn find_in_file(file: &mut File, kind: &[u8; 4]) -> Result<Range<u64>> {
    boxes_of_file(file)?.into_iter().find(|(k, _)| k == kind).map(|(_, body)| body).ok_or_else(broken)
}

/// Is this only the beginning of an mp4? Its index can come first and promise all of the clip.
pub(crate) fn breaks_off(path: &Path) -> bool {
    let ends = |mut file: File| Ok::<_, Error>((boxes_of_file(&mut file)?.last().map_or(0, |(_, body)| body.end), file.metadata()?.len()));
    File::open(path).and_then(ends).is_ok_and(|(promised, length)| promised > length)
}

/// How many seconds an mp4 says it lasts, read straight from its index: some fifty times as fast as ffprobe. None for any
/// other file, and for one that doesn't say.
pub fn mp4_length(path: &Path) -> Option<f64> {
    let mut file = File::open(path).ok()?;
    let index = find_in_file(&mut file, b"moov").ok()?;
    // what is asked for comes first in it
    let mut data = vec![0; (index.end - index.start).min(512) as usize];
    file.seek(SeekFrom::Start(index.start)).ok()?;
    file.read_exact(&mut data).ok()?;
    let header = find(&data, &(0..data.len()), &[b"mvhd"]).filter(|body| body.len() >= 32)?;
    let (at, bytes) = length_field(&data, &header, 16);
    let (scale, length) = (read(&data, at - 4, 4), read(&data, at, bytes));
    let unknown = length == u64::MAX >> (64 - 8 * bytes);
    (scale > 0 && length > 0 && !unknown).then(|| length as f64 / scale as f64)
}

/// The boxes directly inside this stretch of `data`: kind and content.
fn boxes(data: &[u8], within: Range<usize>) -> Vec<([u8; 4], Range<usize>)> {
    let mut found = Vec::new();
    let mut at = within.start;
    while at + 8 <= within.end {
        let size = read(data, at, 4) as usize;
        if size < 8 || at + size > within.end {
            break;
        }
        found.push((data[at + 4..at + 8].try_into().unwrap(), at + 8..at + size));
        at += size;
    }
    found
}

fn find(data: &[u8], within: &Range<usize>, path: &[&[u8; 4]]) -> Option<Range<usize>> {
    path.iter().try_fold(within.clone(), |within, kind| boxes(data, within).into_iter().find(|(k, _)| k == *kind).map(|(_, body)| body))
}

fn read(data: &[u8], at: usize, bytes: usize) -> u64 {
    data[at..at + bytes].iter().fold(0, |n, b| n << 8 | u64::from(*b))
}

fn write(data: &mut [u8], at: usize, bytes: usize, value: u64) {
    data[at..at + bytes].copy_from_slice(&value.to_be_bytes()[8 - bytes..]);
}

/// Where a header keeps its length, and in how many bytes. `before` is what comes before it in a version 0 header, where
/// the two dates take 4 bytes each instead of 8.
fn length_field(data: &[u8], body: &Range<usize>, before: usize) -> (usize, usize) {
    if data[body.start] == 1 { (body.start + before + 8, 8) } else { (body.start + before, 4) }
}

/// Stop showing the picture after this long. Frames stored beyond it stay in the file, because ones before it are
/// decoded from them.
pub(crate) fn end_picture_at(path: &Path, seconds: f64) -> Result<()> {
    let mut file = open(path)?;
    let place = find_in_file(&mut file, b"moov")?;
    let mut moov = vec![0; (place.end - place.start) as usize];
    file.seek(SeekFrom::Start(place.start))?;
    file.read_exact(&mut moov)?;
    end_picture(&mut moov, seconds).ok_or_else(broken)?;
    file.seek(SeekFrom::Start(place.start))?;
    file.write_all(&moov)
}

fn end_picture(moov: &mut [u8], seconds: f64) -> Option<()> {
    let all = 0..moov.len();
    let header = find(moov, &all, &[b"mvhd"])?;
    let (movie_length, wide) = length_field(moov, &header, 16);
    // down, or the first frame that isn't wanted would still get its millisecond
    let wanted = (seconds * read(moov, movie_length - 4, 4) as f64 + 0.001).floor() as u64;
    let mut longest = 0;
    for (_, track) in boxes(moov, all).into_iter().filter(|(kind, _)| kind == b"trak") {
        let (track_length, bytes) = length_field(moov, &find(moov, &track, &[b"tkhd"])?, 20);
        let handler = find(moov, &track, &[b"mdia", b"hdlr"])?;
        if &moov[handler.start + 8..handler.start + 12] == b"vide" {
            let edits = find(moov, &track, &[b"edts", b"elst"])?;
            let (count, bytes_each) = (read(moov, edits.start + 4, 4) as usize, if moov[edits.start] == 1 { 8 } else { 4 });
            // the last one shows the picture; one before it can only be a wait
            let entry = |i: usize| edits.start + 8 + i * (2 * bytes_each + 4);
            let last = entry(count.checked_sub(1)?);
            let shown = read(moov, last, bytes_each).min(wanted);
            write(moov, last, bytes_each, shown);
            let total = (0..count).map(|i| read(moov, entry(i), bytes_each)).sum();
            write(moov, track_length, bytes, total);
        }
        longest = longest.max(read(moov, track_length, bytes));
    }
    write(moov, movie_length, wide, longest);
    Some(())
}

/// Can decoding begin at the first picture in this file, whatever came before it in a joined stream?
/// HEVC has a mark for exactly that, which is set here when it is missing: a keyframe of an open GOP becomes a "broken
/// link", so decoders start counting anew instead of ordering it among the frames of the encoded part.
/// H.264 has no such mark, so there only a true restart (IDR) will do.
pub(crate) fn start_afresh(path: &Path, codec: &str) -> Result<bool> {
    if !matches!(codec, "h264" | "hevc") {
        return Ok(true);
    }
    let mut file = open(path)?;
    let place = find_in_file(&mut file, b"mdat")?;
    let mut at = place.start;
    let mut afresh = false;
    while at + 6 <= place.end {
        file.seek(SeekFrom::Start(at))?;
        let mut head = [0; 5];
        file.read_exact(&mut head)?;
        let length = u64::from(u32::from_be_bytes(head[..4].try_into().unwrap()));
        match (codec, if codec == "h264" { head[4] & 0x1f } else { head[4] >> 1 & 0x3f }) {
            ("h264", 5) => return Ok(true),
            ("h264", 1..=4) => return Ok(false),
            ("hevc", CLEAN_RANDOM_ACCESS) => {
                file.seek(SeekFrom::Start(at + 4))?;
                file.write_all(&[head[4] & 0x81 | BROKEN_LINK << 1])?;
                // one picture can come in several slices
                afresh = true;
            }
            ("hevc", 16..=20) => return Ok(true),
            ("hevc", 0..=31) => return Ok(afresh),
            // settings and remarks before the picture
            _ => {}
        }
        at += 4 + length;
    }
    Ok(afresh)
}

const CLEAN_RANDOM_ACCESS: u8 = 21;
/// BLA_N_LP: nothing stored after it is shown before it. Those frames were dropped.
const BROKEN_LINK: u8 = 18;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::names::tests::folder;

    fn boxed(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        [&(body.len() as u32 + 8).to_be_bytes()[..], kind, body].concat()
    }

    fn numbers(numbers: &[u32]) -> Vec<u8> {
        numbers.iter().flat_map(|n| n.to_be_bytes()).collect()
    }

    fn track(handler: &[u8; 4], length: u32, edits: &[[u32; 3]]) -> Vec<u8> {
        let tkhd = boxed(b"tkhd", &numbers(&[0, 1, 2, 3, 4, length, 9]));
        let elst = boxed(b"elst", &[numbers(&[0, edits.len() as u32]), numbers(&edits.concat())].concat());
        let hdlr = boxed(b"hdlr", &[&numbers(&[0, 0]), &handler[..], &numbers(&[0])].concat());
        boxed(b"trak", &[tkhd, boxed(b"edts", &elst), boxed(b"mdia", &hdlr)].concat())
    }

    #[test]
    fn shortens_the_picture_and_leaves_the_sound() {
        let mvhd = boxed(b"mvhd", &numbers(&[0, 1, 2, 1000, 1050, 7]));
        let mut moov = [mvhd, track(b"vide", 1050, &[[1050, 512, 0x10000]]), track(b"soun", 1003, &[[1003, 0, 0x10000]])].concat();
        end_picture(&mut moov, 1.0).unwrap();
        let expected = [
            boxed(b"mvhd", &numbers(&[0, 1, 2, 1000, 1003, 7])),
            track(b"vide", 1000, &[[1000, 512, 0x10000]]),
            track(b"soun", 1003, &[[1003, 0, 0x10000]]),
        ];
        assert_eq!(moov, expected.concat());
        // rounds down, never makes it longer, and counts a wait before the picture
        let mut moov = [boxed(b"mvhd", &numbers(&[0, 1, 2, 1000, 9, 7])), track(b"vide", 9, &[[20, u32::MAX, 0], [5000, 0, 0]])].concat();
        end_picture(&mut moov, 2.0166667).unwrap();
        assert_eq!(moov, [boxed(b"mvhd", &numbers(&[0, 1, 2, 1000, 2036, 7])), track(b"vide", 2036, &[[20, u32::MAX, 0], [2016, 0, 0]])].concat());
    }

    #[test]
    fn the_length_is_read_from_the_index() {
        let dir = folder("length");
        let path = dir.join("x.mp4");
        let file = |mvhd: &[u8]| [boxed(b"ftyp", b"isom"), boxed(b"mdat", &[7; 99]), boxed(b"moov", &boxed(b"mvhd", mvhd))].concat();
        let tail = [0u8; 80];
        let old = [numbers(&[0, 1, 2, 1000, 90_500]), tail.to_vec()].concat();
        // the other version has room for longer ones
        let new = [numbers(&[1 << 24, 0, 1, 0, 2, 600, 0, 5400]), tail.to_vec()].concat();
        let broken = [numbers(&[0, 1, 2, 1000, u32::MAX]), tail.to_vec()].concat();
        for (header, length) in [(old, Some(90.5)), (new, Some(9.0)), (broken, None)] {
            std::fs::write(&path, file(&header)).unwrap();
            assert_eq!(mp4_length(&path), length);
        }
        std::fs::write(&path, b"RIFF, or anything else").unwrap();
        assert_eq!(mp4_length(&path), None);
        assert_eq!(mp4_length(&dir.join("gone.mp4")), None);
    }

    #[test]
    fn damaged_files_are_refused() {
        assert!(end_picture(&mut [0; 40], 1.0).is_none());
        let dir = folder("mp4");
        let path = dir.join("x.mp4");
        std::fs::write(&path, [boxed(b"ftyp", b"isom"), vec![0, 0, 0, 3, 1, 2, 3, 4]].concat()).unwrap();
        assert!(end_picture_at(&path, 1.0).is_err());
        assert!(start_afresh(&path, "h264").is_err());
        assert!(!breaks_off(&path));
        let whole = [boxed(b"ftyp", b"isom"), boxed(b"moov", &[1; 20]), boxed(b"mdat", &[2; 50])].concat();
        for (length, broken) in [(whole.len(), false), (whole.len() - 1, true), (48, true), (40, false)] {
            std::fs::write(&path, &whole[..length]).unwrap();
            assert_eq!(breaks_off(&path), broken, "{length} of {}", whole.len());
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn open_gop_keyframes_become_broken_links() {
        let dir = folder("afresh");
        let path = dir.join("x.mp4");
        let nal = |first: u8, length: usize| [&(length as u32).to_be_bytes()[..], &[first], &vec![1; length - 1][..]].concat();
        let write = |nals: &[Vec<u8>]| std::fs::write(&path, [boxed(b"ftyp", b"isom"), boxed(b"mdat", &nals.concat())].concat()).unwrap();
        let types = || std::fs::read(&path).unwrap();
        // settings (32), a keyframe in two slices (21), an ordinary frame (1), another keyframe
        write(&[nal(32 << 1, 9), nal(21 << 1, 50), nal(21 << 1 | 1, 7), nal(1 << 1, 30), nal(21 << 1, 8)]);
        let before = types();
        assert!(start_afresh(&path, "hevc").unwrap());
        let changed: Vec<(u8, u8)> = before.iter().zip(&types()).filter(|(a, b)| a != b).map(|(a, b)| (*a, *b)).collect();
        assert_eq!(changed, [(42, 36), (43, 37)]);
        write(&[nal(19 << 1, 9)]);
        assert!(start_afresh(&path, "hevc").unwrap());
        write(&[nal(1 << 1, 9)]);
        assert!(!start_afresh(&path, "hevc").unwrap());
        // H.264: 7 settings, 5 a true restart, 1 a keyframe that isn't one
        write(&[nal(0x67, 9), nal(0x65, 9)]);
        assert!(start_afresh(&path, "h264").unwrap());
        write(&[nal(0x67, 9), nal(0x61, 9)]);
        assert!(!start_afresh(&path, "h264").unwrap());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
