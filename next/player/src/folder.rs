//! The clips that lie next to the one being played, from the oldest to the newest; or by their names, where those tell an
//! order.

use std::cmp::{Ordering, Reverse};
use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver};
use std::thread;
use std::time::SystemTime;

use eframe::egui::Context;

use crate::folder_art::CARDS;
use crate::library::Hidden;
use crate::shell::BIN;
use crate::VIDEO_EXTENSIONS;

#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub path: PathBuf,
    pub made: SystemTime,
    /// a clip that took the place of its original has the original's date
    pub size: u64,
}

/// Is this a video by its name? A dot in front marks a file that is still being written.
pub fn is_video(path: &Path) -> bool {
    let known = |e: &str| VIDEO_EXTENSIONS.iter().any(|v| v.eq_ignore_ascii_case(e));
    path.extension().and_then(|e| e.to_str()).is_some_and(known) && !path.file_name().is_some_and(|n| n.to_string_lossy().starts_with('.'))
}

/// Whether a deleted file is a video by more than its name: what is listed of the bin may be deleted for good, and other files have some
/// of these endings, too. `was`: what it was called, `data`: where it is now.
pub fn is_clip(was: &Path, data: &Path) -> bool {
    let ends = |all: &[&str]| was.extension().is_some_and(|ending| all.iter().any(|e| ending.eq_ignore_ascii_case(e)));
    // many of the first are pictures, and most of the others the source of a program
    is_video(was) && (!ends(&["gif"]) || is_moving(data)) && (!ends(&["ts", "mts", "m2ts"]) || is_stream(data))
}

/// Whether there is more than one picture in a GIF. One that would have to be downloaded first isn't looked into.
fn is_moving(file: &Path) -> bool {
    is_here(file) && File::open(file).is_ok_and(|file| has_second_picture(BufReader::new(file)).unwrap_or(false))
}

/// Goes through its blocks, which say how long they are. That it is to play over and over is written in some stills, too, and not in all
/// that move.
fn has_second_picture(mut gif: impl Read) -> std::io::Result<bool> {
    fn take<const N: usize>(gif: &mut impl Read) -> std::io::Result<[u8; N]> {
        let mut bytes = [0; N];
        gif.read_exact(&mut bytes).map(|()| bytes)
    }
    fn skip(gif: &mut impl Read, length: u64) -> std::io::Result<()> {
        std::io::copy(&mut gif.take(length), &mut std::io::sink()).map(drop)
    }
    // three bytes for each of the colours, if there are any
    let colours = |about: u8| if about & 0x80 == 0 { 0 } else { 3 << ((about & 7) + 1) };
    let head: [u8; 13] = take(&mut gif)?;
    if !head.starts_with(b"GIF8") {
        return Ok(false);
    }
    skip(&mut gif, colours(head[10]))?;
    let mut first = true;
    loop {
        match take(&mut gif)? {
            // a picture: its place, its colours, and how its data is written
            [0x2C] if first => {
                let about: [u8; 9] = take(&mut gif)?;
                skip(&mut gif, colours(about[8]) + 1)?;
                first = false;
            }
            [0x2C] => return Ok(true),
            // something else, and what it is
            [0x21] => skip(&mut gif, 1)?,
            _ => return Ok(false),
        }
        // both go on in pieces, until there is one without a length
        while let [length @ 1..=255] = take(&mut gif)? {
            skip(&mut gif, length.into())?;
        }
    }
}

/// Whether an MPEG transport stream is in it. That comes in packets of 188 bytes, or of 192 where the time stands before each, and every
/// packet begins with the same byte. One that is too short to tell, or would have to be downloaded first, is none.
fn is_stream(file: &Path) -> bool {
    const PACKETS: usize = 5;
    let mut start = Vec::new();
    let read = is_here(file) && File::open(file).and_then(|file| file.take(192 * PACKETS as u64).read_to_end(&mut start)).is_ok();
    read && [(0, 188), (4, 192)].iter().any(|(first, length)| (0..PACKETS).all(|n| start.get(first + n * length) == Some(&0x47)))
}

/// Whether all of it is on this computer, and not only online: reading that would bring it here.
fn is_here(file: &Path) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(file) else { return false };
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, FILE_ATTRIBUTE_RECALL_ON_OPEN};
        meta.file_attributes() & (FILE_ATTRIBUTE_OFFLINE | FILE_ATTRIBUTE_RECALL_ON_OPEN | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS).0 == 0
    }
    #[cfg(target_os = "macos")]
    {
        use std::os::macos::fs::MetadataExt;
        const SF_DATALESS: u32 = 0x4000_0000;
        meta.st_flags() & SF_DATALESS == 0
    }
    #[cfg(target_os = "linux")]
    {
        meta.is_file()
    }
}

/// Whether it lies in the system's bin, or is that. By its path alone, so that it can be asked anywhere and in every frame.
pub fn in_bin(path: &Path) -> bool {
    let mut names = path.iter().map(OsStr::to_string_lossy).peekable();
    while let Some(name) = names.next() {
        let is_number = |name: &str| !name.is_empty() && name.bytes().all(|b| b.is_ascii_digit());
        let found = if cfg!(windows) {
            // capitals differ from disk to disk
            name.eq_ignore_ascii_case("$Recycle.Bin")
        } else if cfg!(target_os = "macos") {
            name == ".Trash" || name == ".Trashes"
        } else {
            // the one at home, and those of other disks: each user's own, or one for all with a folder for each
            let next = names.peek().map(|next| next.as_ref()).unwrap_or_default();
            name.strip_prefix(".Trash-").is_some_and(is_number) || (name == "Trash" && next == "files") || (name == ".Trash" && is_number(next))
        };
        if found {
            return true;
        }
    }
    false
}

/// Stands for all that is in the bin, on whatever disk: the page of it goes by this. Never to be opened.
pub fn bin() -> &'static Path {
    Path::new(if cfg!(windows) { "$Recycle.Bin" } else if cfg!(target_os = "macos") { ".Trash" } else { "Trash/files" })
}

/// What to call a clip: its file's name, without the part that says what kind of file it is.
pub fn name(path: &Path) -> String {
    let name = if is_video(path) || can_play(path) { path.file_stem() } else { path.file_name() };
    name.unwrap_or(path.as_os_str()).to_string_lossy().into_owned()
}

/// Is it worth trying? Also sound alone, which plays over a black picture, and videos that Windows isn't told about.
pub fn can_play(path: &Path) -> bool {
    const MORE: [&str; 15] = ["mp3", "m4a", "aac", "wav", "flac", "ogg", "opus", "wma", "mka", "ac3", "dts", "asf", "f4v", "m2v", "mxf"];
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or_default();
    is_video(path) || MORE.iter().any(|m| m.eq_ignore_ascii_case(ext))
}

/// What most recorders write, as it can be played even when they break off. It then doesn't say how long it is.
pub fn is_matroska(path: &Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case("mkv") || e.eq_ignore_ascii_case("webm"))
}

/// The first video of a folder, in the order in which they are gone through.
pub fn first_in(dir: &Path) -> Option<PathBuf> {
    let videos = videos_in(dir);
    let named = are_numbered(&videos);
    videos.into_iter().min_by(|a, b| next_to(named, a, b)).map(|e| e.path)
}

/// Whether all of them begin the same, as the episodes of a series do. Going by the dates of those would mix them up, and
/// going by names that are nothing but letters and numbers would lead anywhere.
fn are_numbered(videos: &[Entry]) -> bool {
    let name = |e: &Entry| e.path.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
    let mut names = videos.iter().map(name);
    let Some(first) = names.next() else { return false };
    let shared = names.fold(first.chars().count(), |most, name| first.chars().zip(name.chars()).take_while(|(a, b)| a == b).count().min(most));
    videos.len() > 1 && shared >= 4
}

fn next_to(named: bool, a: &Entry, b: &Entry) -> Ordering {
    let names = || by_name(&a.path, &b.path);
    if named { names() } else { a.made.cmp(&b.made).then_with(names) }
}

/// None in the bin, whose files have names of their own there: they have a page to themselves.
fn videos_in(dir: &Path) -> Vec<Entry> {
    if in_bin(dir) {
        return Vec::new();
    }
    let Ok(read) = std::fs::read_dir(dir) else { return Vec::new() };
    let entry = |e: std::fs::DirEntry| {
        let path = e.path();
        let meta = e.metadata().ok().filter(|m| m.is_file() && is_video(&path))?;
        Some(Entry { path, made: meta.modified().ok()?, size: meta.len() })
    };
    read.flatten().filter_map(entry).collect()
}

/// "Clip 9" comes before "Clip 10".
#[cfg(windows)]
pub fn by_name(a: &Path, b: &Path) -> Ordering {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "shlwapi", kind = "raw-dylib")]
    extern "system" {
        fn StrCmpLogicalW(a: *const u16, b: *const u16) -> i32;
    }
    let wide = |p: &Path| p.file_name().unwrap_or_default().encode_wide().chain([0]).collect::<Vec<u16>>();
    let (a, b) = (wide(a), wide(b));
    // SAFETY: both are zero-terminated and outlive the call
    unsafe { StrCmpLogicalW(a.as_ptr(), b.as_ptr()) }.cmp(&0)
}

/// "Clip 9" comes before "Clip 10". Where only capitals or zeros in front differ, those decide.
#[cfg(not(windows))]
pub fn by_name(a: &Path, b: &Path) -> Ordering {
    let text = |p: &Path| p.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let (a, b) = (text(a), text(b));
    in_order(&a.to_lowercase(), &b.to_lowercase()).then_with(|| a.cmp(&b))
}

/// Numbers by their value, all else letter by letter, and signs before both.
#[cfg_attr(windows, allow(dead_code))]
fn in_order(a: &str, b: &str) -> Ordering {
    let number = |s: &str| s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    let (mut a, mut b) = (a, b);
    loop {
        let (x, y) = match (a.chars().next(), b.chars().next()) {
            (Some(x), Some(y)) => (x, y),
            (x, y) => return x.is_some().cmp(&y.is_some()),
        };
        if x.is_ascii_digit() && y.is_ascii_digit() {
            let ((m, rest_a), (n, rest_b)) = (a.split_at(number(a)), b.split_at(number(b)));
            // of any length: without the zeros in front the longer one is larger
            let (m, n) = (m.trim_start_matches('0'), n.trim_start_matches('0'));
            match m.len().cmp(&n.len()).then_with(|| m.cmp(n)) {
                Ordering::Equal => (a, b) = (rest_a, rest_b),
                order => return order,
            }
        } else {
            let place = |c: char| (c.is_alphanumeric(), c);
            match place(x).cmp(&place(y)) {
                Ordering::Equal => (a, b) = (&a[x.len_utf8()..], &b[y.len_utf8()..]),
                order => return order,
            }
        }
    }
}

/// Paths that are the same for the system are the same here: Windows and macOS don't tell capitals from small letters, Linux does.
pub fn spelled(path: &Path) -> String {
    let text = path.to_string_lossy();
    if cfg!(any(windows, target_os = "macos")) { text.to_lowercase() } else { text.into_owned() }
}

/// The same for the whole way to it, wherever it was given from.
pub fn whole(path: &Path) -> String {
    spelled(&std::path::absolute(path).unwrap_or(path.to_path_buf()))
}

/// Several files, for asking of many others whether they are among them: there can be thousands of both, and comparing each with each
/// takes seconds.
#[derive(Debug, Default)]
pub struct Paths(HashSet<String>);

impl Paths {
    pub fn of<'a>(files: impl IntoIterator<Item = &'a Path>) -> Paths {
        Paths(files.into_iter().map(whole).collect())
    }

    pub fn has(&self, file: &Path) -> bool {
        !self.0.is_empty() && self.0.contains(&whole(file))
    }
}

/// Reads folders on a thread: one on a sleeping disk or a network drive can take seconds.
#[derive(Default)]
pub struct Folder {
    dir: PathBuf,
    entries: Vec<Entry>,
    reading: Option<Receiver<Vec<Entry>>>,
    /// on their way to the Recycle Bin: whoever reads the folder now still finds them, but nobody wants them
    leaving: HashSet<PathBuf>,
    /// Clips that were in it and aren't any more: whoever goes on from one of them goes on from its place.
    gone: Vec<Entry>,
    /// they are listed by name, whatever they are called
    by_name: bool,
    /// their names tell the order
    numbered: bool,
    /// how often the list has changed
    changes: u64,
}

impl Folder {
    /// Whether to go through it by name even if the names don't tell an order.
    pub fn go_by_name(&mut self, on: bool) {
        if std::mem::replace(&mut self.by_name, on) != on {
            self.sort();
        }
    }

    pub fn is_by_name(&self) -> bool {
        self.by_name || self.numbered
    }

    /// Another number each time anything about the list has changed.
    pub fn changes(&self) -> u64 {
        self.changes
    }

    fn sort(&mut self) {
        self.changes += 1;
        self.numbered = are_numbered(&self.entries);
        let named = self.is_by_name();
        self.entries.sort_by(|a, b| next_to(named, a, b));
    }

    /// Read the folder that holds `path` again; what is known about it stays until then.
    pub fn read(&mut self, ctx: &Context, path: &Path) {
        let Some(dir) = path.parent().map(Path::to_path_buf) else { return };
        if dir != self.dir {
            self.changes += 1;
            self.entries.clear();
            self.gone.clear();
            self.dir.clone_from(&dir);
        }
        let (tx, rx) = channel();
        let ctx = ctx.clone();
        let read = move || {
            let _ = tx.send(videos_in(&dir));
            ctx.request_repaint();
        };
        let _ = thread::Builder::new().name("folder".into()).spawn(read);
        self.reading = Some(rx);
    }

    pub fn poll(&mut self) {
        if let Some(mut entries) = self.reading.as_ref().and_then(|r| r.try_recv().ok()) {
            entries.retain(|e| !self.is_leaving(&e.path));
            let old = std::mem::replace(&mut self.entries, entries);
            self.gone.extend(old);
            self.gone.retain(|e| !self.entries.iter().any(|new| new.path == e.path));
            self.reading = None;
            self.sort();
        }
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// Which one `path` is, counted from 1, and how many there are.
    pub fn place(&self, path: &Path) -> Option<(usize, usize)> {
        self.entries.iter().position(|e| e.path == path).map(|i| (i + 1, self.entries.len()))
    }

    /// The clip `by` places on, if there is one. From a file that is no longer there, where it would have been.
    pub fn beside(&self, path: &Path, by: isize) -> Option<&Path> {
        let to = match self.entries.iter().position(|e| e.path == path) {
            Some(i) => i.checked_add_signed(by)?,
            None => {
                let unknown = || Entry { path: path.to_path_buf(), made: SystemTime::now(), size: 0 };
                let was = self.gone.iter().rfind(|e| e.path == path).cloned().unwrap_or_else(unknown);
                let named = self.is_by_name();
                let next = self.entries.iter().position(|e| next_to(named, e, &was).is_gt()).unwrap_or(self.entries.len());
                next.checked_add_signed(if by > 0 { by - 1 } else { by })?
            }
        };
        self.entries.get(to).map(|e| e.path.as_path())
    }

    /// They are being recycled, and not offered any more.
    pub fn leaves(&mut self, files: &[PathBuf]) {
        self.changes += 1;
        self.leaving.extend(files.iter().cloned());
        self.gone.extend(self.entries.extract_if(.., |e| self.leaving.contains(&e.path)));
    }

    /// They have gone, or stay after all: from the next reading on, what is found there counts.
    pub fn has_left<'a>(&mut self, files: impl IntoIterator<Item = &'a PathBuf>) {
        for file in files {
            self.leaving.remove(file);
        }
    }

    pub fn is_leaving(&self, path: &Path) -> bool {
        self.leaving.contains(path)
    }

    pub fn leaving(&self) -> HashSet<PathBuf> {
        self.leaving.clone()
    }
}

/// What a directory holds: its folders in Explorer's order, and its clips, newest first.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Listing {
    pub folders: Vec<PathBuf>,
    pub clips: Vec<Entry>,
}

/// A folder's name, or "D:" for a whole drive.
pub fn dir_name(dir: &Path) -> String {
    if in_bin(dir) {
        return BIN.into();
    }
    let whole = || if cfg!(windows) { dir.to_string_lossy().trim_end_matches('\\').to_owned() } else { dir.to_string_lossy().into_owned() };
    dir.file_name().map_or_else(whole, |name| name.to_string_lossy().into_owned())
}

pub fn list(dir: &Path) -> Result<Listing, &'static str> {
    if let Err(e) = std::fs::read_dir(dir) {
        return Err(match e.kind() {
            std::io::ErrorKind::NotFound => "Directory Not Found",
            std::io::ErrorKind::PermissionDenied => "No Access",
            _ => "Can't Read This Directory",
        });
    }
    let (mut folders, mut clips) = (folders_in(dir), videos_in(dir));
    folders.sort_by(|a, b| by_name(a, b));
    clips.sort_by(|a, b| b.made.cmp(&a.made).then_with(|| by_name(&a.path, &b.path)));
    Ok(Listing { folders, clips })
}

#[cfg(windows)]
fn is_hidden(_: &Path, meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const HIDDEN_OR_SYSTEM: u32 = 0x2 | 0x4;
    meta.file_attributes() & HIDDEN_OR_SYSTEM != 0
}

/// Not only by its name, as the user's own Library is. And what is a folder only on the disk is none in Finder either.
#[cfg(target_os = "macos")]
fn is_hidden(path: &Path, meta: &std::fs::Metadata) -> bool {
    use std::os::darwin::fs::MetadataExt;
    meta.st_flags() & libc::UF_HIDDEN != 0 || crate::shell::is_package(path)
}

/// Only its name says so.
#[cfg(target_os = "linux")]
fn is_hidden(_: &Path, _: &std::fs::Metadata) -> bool {
    false
}

/// The folders in a folder, without those that the system's own file manager hides as well.
fn folders_in(dir: &Path) -> Vec<PathBuf> {
    let Ok(read) = std::fs::read_dir(dir) else { return Vec::new() };
    let folder = |e: std::fs::DirEntry| {
        let meta = e.metadata().ok()?;
        // a link to a folder is one as well
        let is_folder = meta.is_dir() || (meta.is_symlink() && e.path().is_dir());
        let shown = is_folder && !e.file_name().to_string_lossy().starts_with('.') && !is_hidden(&e.path(), &meta);
        shown.then(|| e.path())
    };
    read.flatten().filter_map(folder).collect()
}

/// What lies right in a folder.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Inside {
    pub clips: usize,
    pub folders: usize,
    /// those of them that are seen in it, the newest first
    pub newest: Vec<PathBuf>,
    /// when each of those was made
    pub made: Vec<SystemTime>,
}

pub fn inside(dir: &Path, hidden: &Hidden) -> Inside {
    let mut clips = videos_in(dir);
    clips.sort_by_key(|e| Reverse(e.made));
    let folders = folders_in(dir).iter().filter(|dir| !hidden.is(dir)).count();
    let (count, (newest, made)) = (clips.len(), clips.into_iter().take(CARDS).map(|e| (e.path, e.made)).unzip());
    Inside { clips: count, folders, newest, made }
}

/// The newest video of one folder, apart from those that are `leaving`.
pub fn newest_in(dir: &Path, leaving: &HashSet<PathBuf>) -> Option<PathBuf> {
    videos_in(dir).into_iter().filter(|e| !leaving.contains(&e.path)).max_by_key(|e| e.made).map(|e| e.path)
}

/// Every video in a folder and in those in it, so many folders deep. What is hidden is left out.
fn walk(dir: &Path, deep: u32, hidden: &Hidden, found: &mut Vec<Entry>) {
    found.extend(videos_in(dir));
    if deep > 0 {
        ways_on(dir, hidden).iter().for_each(|dir| walk(dir, deep - 1, hidden, found));
    }
}

/// The folders in it that are looked through for more. The bin isn't: there is nothing to be found in it, and it can be large.
fn ways_on(dir: &Path, hidden: &Hidden) -> Vec<PathBuf> {
    let Ok(read) = std::fs::read_dir(dir) else { return Vec::new() };
    // a link could lead anywhere, or round in a circle
    let is_folder = |e: &std::fs::DirEntry| e.file_type().is_ok_and(|t| t.is_dir() && !t.is_symlink()) && !e.file_name().to_string_lossy().starts_with('.');
    read.flatten().filter(is_folder).take(200).map(|e| e.path()).filter(|dir| !hidden.is(dir) && !in_bin(dir)).collect()
}

/// All there is in this folder, for a search.
pub fn all_under(dir: &Path, hidden: &Hidden) -> Vec<Entry> {
    let mut found = Vec::new();
    walk(dir, 6, hidden, &mut found);
    found
}

/// These files, as far as they are there, newest first.
pub fn of(files: &[PathBuf]) -> Vec<Entry> {
    let entry = |path: &PathBuf| {
        let meta = std::fs::metadata(path).ok().filter(|m| m.is_file())?;
        Some(Entry { path: path.clone(), made: meta.modified().ok()?, size: meta.len() })
    };
    let mut found: Vec<Entry> = files.iter().filter_map(entry).collect();
    found.sort_by(|a, b| b.made.cmp(&a.made).then_with(|| by_name(&a.path, &b.path)));
    found
}

/// What the clips of a directory can be sorted by.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Sort {
    #[default]
    Date,
    Name,
    Size,
    Length,
}

impl Sort {
    pub const ALL: [(Sort, &str); 4] = [(Sort::Date, "Date"), (Sort::Name, "Name"), (Sort::Size, "Size"), (Sort::Length, "Length")];

    pub fn name(self) -> &'static str {
        Sort::ALL.iter().find(|(sort, _)| *sort == self).map_or("", |(_, name)| name)
    }
}

/// Newest, largest and longest first, and names from A to Z; or `back`, the other way round. A clip whose length isn't known
/// comes last either way.
pub fn sort(clips: &mut [Entry], by: Sort, back: bool, lengths: &HashMap<PathBuf, f64>) {
    let turned = |order: Ordering| if back { order.reverse() } else { order };
    clips.sort_by(|a, b| {
        let first = match by {
            Sort::Name => turned(by_name(&a.path, &b.path)),
            Sort::Date => turned(b.made.cmp(&a.made)),
            Sort::Size => turned(b.size.cmp(&a.size)),
            Sort::Length => match (lengths.get(&a.path), lengths.get(&b.path)) {
                (Some(a), Some(b)) => turned(b.total_cmp(a)),
                (a, b) => Reverse(a.is_some()).cmp(&Reverse(b.is_some())),
            },
        };
        first.then_with(|| by_name(&a.path, &b.path))
    });
}

/// Whether every word that was typed is in the name, wherever.
pub fn matches(path: &Path, typed: &str) -> bool {
    let name = path.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
    typed.to_lowercase().split_whitespace().all(|word| name.contains(word))
}

/// The newest videos under `dirs`, looking two folders deep: recorders like to make one folder per game.
pub fn newest_under(dirs: &[PathBuf], count: usize, hidden: &Hidden) -> Vec<Entry> {
    let mut found = Vec::new();
    for dir in dirs.iter().filter(|dir| !hidden.covers(dir)) {
        walk(dir, 2, hidden, &mut found);
    }
    // of one that was found twice, spelled in two ways, the first one stays
    found.sort_by(|a, b| b.made.cmp(&a.made).then_with(|| spelled(&a.path).cmp(&spelled(&b.path))));
    found.dedup_by(|a, b| spelled(&a.path) == spelled(&b.path));
    found.truncate(count);
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop::native_path;
    use std::fs::File;
    use std::time::{Duration, Instant};

    fn place(name: &str, files: &[(&str, u64)]) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("mvp-folder-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for (file, age) in files {
            let path = dir.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            File::create(&path).unwrap().set_modified(SystemTime::now() - Duration::from_secs(*age)).unwrap();
        }
        dir
    }

    fn read(folder: &mut Folder, path: &Path) {
        folder.read(&Context::default(), path);
        let since = Instant::now();
        while folder.reading.is_some() && since.elapsed() < Duration::from_secs(5) {
            folder.poll();
        }
    }

    fn numbers(dir: &Path, hidden: &Hidden) -> [usize; 2] {
        let inside = inside(dir, hidden);
        assert_eq!(inside.newest.len(), inside.clips.min(CARDS));
        [inside.clips, inside.folders]
    }

    #[test]
    fn the_clip_before_is_the_one_made_before() {
        let dir = place("before", &[("0f3a.mp4", 40), ("c91b.mp4", 30), ("4d7e.mp4", 20), ("a002.mp4", 10)]);
        let at = |name: &str| dir.join(name);
        let mut folder = Folder::default();
        read(&mut folder, &at("4d7e.mp4"));
        assert_eq!(folder.place(&at("4d7e.mp4")), Some((3, 4)));
        assert_eq!(folder.beside(&at("4d7e.mp4"), -1), Some(at("c91b.mp4").as_path()));
        // the same once it is on its way out, and once it has gone
        folder.leaves(&[at("4d7e.mp4")]);
        assert_eq!([-1, 1].map(|by| folder.beside(&at("4d7e.mp4"), by)), [Some(at("c91b.mp4").as_path()), Some(at("a002.mp4").as_path())]);
        std::fs::remove_file(at("4d7e.mp4")).unwrap();
        folder.has_left(&[at("4d7e.mp4")]);
        read(&mut folder, &at("c91b.mp4"));
        assert_eq!([-1, 1].map(|by| folder.beside(&at("4d7e.mp4"), by)), [Some(at("c91b.mp4").as_path()), Some(at("a002.mp4").as_path())]);
        // one that nobody has seen here is taken for the newest
        assert_eq!(folder.beside(&at("new.mp4"), -1), Some(at("a002.mp4").as_path()));
        // listed by name, it is the name before
        folder.go_by_name(true);
        assert_eq!(folder.beside(&at("c91b.mp4"), -1), Some(at("a002.mp4").as_path()));
        assert_eq!(first_in(&dir), Some(at("0f3a.mp4")));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn walks_a_series_by_its_names() {
        let dir = place("walk", &[("Clip 10.mp4", 5), ("Clip 9.MP4", 1), ("clip 1.mkv", 9), (".Clip 2.cut-temp.mp4", 0), ("notes.txt", 0), ("more/Clip 3.mp4", 0)]);
        let mut folder = Folder::default();
        read(&mut folder, &dir.join("Clip 9.MP4"));
        assert_eq!(folder.place(&dir.join("Clip 9.MP4")), Some((2, 3)));
        assert_eq!(folder.beside(&dir.join("Clip 9.MP4"), 1), Some(dir.join("Clip 10.mp4").as_path()));
        assert_eq!(folder.beside(&dir.join("Clip 9.MP4"), -1), Some(dir.join("clip 1.mkv").as_path()));
        assert_eq!(folder.beside(&dir.join("clip 1.mkv"), -1), None);
        assert_eq!(folder.beside(&dir.join("Clip 10.mp4"), 1), None);
        assert_eq!(newest_in(&dir, &folder.leaving()), Some(dir.join("Clip 9.MP4")));
        // on its way to the bin: its neighbours on both sides are still found
        let nine = dir.join("Clip 9.MP4");
        folder.leaves(std::slice::from_ref(&nine));
        assert_eq!(folder.place(&nine), None);
        assert_eq!(folder.beside(&nine, 1), Some(dir.join("Clip 10.mp4").as_path()));
        assert_eq!(folder.beside(&nine, -1), Some(dir.join("clip 1.mkv").as_path()));
        // and it doesn't come back because the folder was read before it had gone
        read(&mut folder, &dir.join("Clip 10.mp4"));
        assert_eq!((folder.place(&nine), folder.place(&dir.join("Clip 10.mp4"))), (None, Some((2, 2))));
        assert_eq!(newest_in(&dir, &folder.leaving()), Some(dir.join("Clip 10.mp4")));
        // it stays after all
        folder.has_left([&nine]);
        read(&mut folder, &dir.join("Clip 10.mp4"));
        assert_eq!(folder.place(&nine), Some((2, 3)));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_directory_shows_its_folders_and_then_its_newest_clips() {
        let dir = place("list", &[("Game 10/a.mp4", 5), ("Game 9/b.mp4", 1), ("Game 9/c.mkv", 1), ("Game 9/Old/d.mkv", 1), (".thumbs/e.mp4", 1), ("old.mp4", 90), ("new.MKV", 2), ("notes.txt", 0)]);
        let listing = list(&dir).unwrap();
        let names = |paths: Vec<&PathBuf>| paths.iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect::<Vec<_>>();
        assert_eq!(names(listing.folders.iter().collect()), ["Game 9", "Game 10"]);
        assert_eq!(names(listing.clips.iter().map(|e| &e.path).collect()), ["new.MKV", "old.mp4"]);
        assert_eq!(["Game 9", "Game 10", "nowhere"].map(|name| numbers(&dir.join(name), &Hidden::default())), [[2, 1], [1, 0], [0, 0]]);
        assert_eq!(list(&dir.join("nowhere")), Err("Directory Not Found"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn finds_the_newest_clips_of_every_game() {
        let dir = place("new", &[("Apex/a.mp4", 30), ("Apex/b.mp4", 10), ("Valorant/Clips/c.mkv", 20), ("Valorant/Clips/Old/d.mkv", 1), ("e.webm", 40)]);
        let names = |count| newest_under(&[dir.clone(), dir.join("Apex")], count, &Hidden::default()).iter().map(|e| e.path.file_name().unwrap().to_string_lossy().into_owned()).collect::<Vec<_>>();
        assert_eq!(names(9), ["b.mp4", "c.mkv", "a.mp4", "e.webm"]);
        assert_eq!(names(2), ["b.mp4", "c.mkv"]);
        assert!(newest_under(&[dir.join("nowhere")], 9, &Hidden::default()).is_empty());
        // the system knows a folder by either name, and what is in it is there once
        if cfg!(windows) {
            let small = PathBuf::from(dir.to_string_lossy().to_lowercase());
            let found = newest_under(&[small.clone(), dir.clone()], 9, &Hidden::default());
            assert!(found.len() == 4 && found.iter().all(|e| e.path.starts_with(&small)), "{found:?}");
        }
        // however many recordings lie loose beside the folders of the games
        for n in 0..220 {
            File::create(dir.join(format!("2026-12-{n:03}.txt"))).unwrap();
        }
        assert_eq!(names(2), ["b.mp4", "c.mkv"]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn told(entries: &[Entry]) -> Vec<String> {
        entries.iter().map(|e| name(&e.path)).collect()
    }

    #[test]
    fn what_is_in_a_hidden_folder_is_nowhere() {
        let dir = place("hidden", &[("Apex/a.mp4", 1), ("Apex/Old/b.mp4", 2), ("Tarkov/c.mp4", 3), ("d.mp4", 4)]);
        let mut library = crate::library::Library::default();
        library.hide(&dir.join(if cfg!(target_os = "linux") { "Apex" } else { "APEX" }), true);
        let under = |dir: &Path, hidden: &Hidden| {
            let mut names = told(&all_under(dir, hidden));
            names.sort();
            names
        };
        assert_eq!(under(&dir, &Hidden::default()), ["a", "b", "c", "d"]);
        assert_eq!(under(&dir, library.hidden()), ["c", "d"]);
        assert_eq!(told(&newest_under(&[dir.clone()], 9, library.hidden())), ["c", "d"]);
        // whoever goes into it by hand sees what is there
        assert_eq!(under(&dir.join("Apex"), library.hidden()), ["a", "b"]);
        assert_eq!(numbers(&dir, library.hidden()), [1, 1]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_clip_in_the_bin_is_one_by_what_is_in_it() {
        let dir = std::env::temp_dir().join(format!("mvp-stream-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let data = dir.join("data");
        let stream = |first: usize, length: usize, count: usize| (0..first + length * count).map(|i| if i >= first && (i - first).is_multiple_of(length) { 0x47 } else { 0xFF }).collect::<Vec<u8>>();
        let is = |name: &str, content: &[u8]| {
            std::fs::write(&data, content).unwrap();
            is_clip(Path::new(name), &data)
        };
        for name in ["a.ts", "a.MTS", "a.m2ts"] {
            assert!(is(name, &stream(0, 188, 9)) && is(name, &stream(4, 192, 9)), "{name}");
            // of the last packet only the beginning is there, or not even that
            assert!(is(name, &stream(0, 188, 9)[..4 * 188 + 1]) && !is(name, &stream(0, 188, 9)[..4 * 188]), "{name}");
            let text = "Go on: export const answer = 42;\n".repeat(90);
            for other in [text.as_bytes(), b"G", b"", &stream(1, 188, 9), &stream(0, 187, 9)] {
                assert!(!is(name, other), "{name}");
            }
        }
        // four colours for all of it, a mark in front of them that looks like a picture's, and what else there may be
        let head = [b"GIF89a\x2C\0\x2C\0\x81\0\0".as_slice(), &[0x2C; 12]].concat();
        let (over, note) = (b"\x21\xFF\x0BNETSCAPE2.0\x03\x01\0\0\0".as_slice(), [b"\x21\xFE\xFF".as_slice(), &[0x2C; 255], b"\x02,,\0"].concat());
        let (plain, own) = (b"\x2C\0\0\0\0\x01\0\x01\0\0\x02\x02\x2C\x01\0".as_slice(), [b"\x2C\0\0\0\0\x01\0\x01\0\x80\x2C\x2C\x2C\x2C\x2C\x2C\x02\x01\x2C\0".as_slice()].concat());
        let gif = |parts: &[&[u8]]| [&[&head[..]][..], parts, &[&b"\x3B"[..]]].concat().concat();
        for name in ["a.gif", "a.GIF"] {
            for moving in [&[over, plain, plain][..], &[plain, plain], &[&note, over, &own, &note, plain], &[&own, &own]] {
                assert!(is(name, &gif(moving)), "{name}");
            }
            for still in [&[over, plain][..], &[plain], &[&note, &own, &note], &[]] {
                assert!(!is(name, &gif(still)), "{name}");
            }
            let whole = gif(&[over, plain, plain]);
            for other in [&whole[..whole.len() - 16], &whole[1..], b"GIF89a", b"", &stream(0, 188, 9)] {
                assert!(!is(name, other), "{name}");
            }
        }
        // the others go by their names, as everywhere
        assert!(is("a.mp4", b"") && is("a.MKV", b"text"));
        for name in ["a.txt", "a", ".a.mp4"] {
            assert!(!is(name, &stream(0, 188, 9)) && !is(name, &gif(&[plain, plain])), "{name}");
        }
        assert!(!is_clip(Path::new("a.ts"), &dir) && !is_clip(Path::new("a.ts"), &dir.join("gone")));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn a_file_that_is_only_online_is_not_looked_into() {
        use std::os::windows::fs::OpenOptionsExt;
        use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_OFFLINE;
        let file = std::env::temp_dir().join(format!("mvp-online-{}", std::process::id()));
        let stream = [0x47; 188 * 5];
        for (attributes, clip) in [(0, true), (FILE_ATTRIBUTE_OFFLINE.0, false)] {
            let _ = std::fs::remove_file(&file);
            let mut made = std::fs::OpenOptions::new().write(true).create_new(true).attributes(attributes).open(&file).unwrap();
            std::io::Write::write_all(&mut made, &stream).unwrap();
            drop(made);
            assert_eq!(is_clip(Path::new("a.ts"), &file), clip);
        }
        std::fs::remove_file(&file).unwrap();
    }

    /// As the system has it on a disk of its own.
    const DISK_BIN: &str = if cfg!(windows) { "$RECYCLE.BIN/S-1-5-21" } else if cfg!(target_os = "macos") { ".Trashes/501" } else { ".Trash-1000/files" };

    #[test]
    fn the_bin_is_known_by_its_path() {
        let mut all = vec![bin().to_path_buf(), bin().join("a.mp4"), Path::new("clips").join(DISK_BIN).join("$RABC123.mp4")];
        if cfg!(windows) {
            all.extend(["C:\\$Recycle.Bin\\S-1-5-21\\$RABC123.mp4", "D:\\$RECYCLE.BIN", "\\\\?\\C:\\$Recycle.Bin\\S-1-5-21\\$RABC123\\a.mp4"].map(PathBuf::from));
        }
        for path in &all {
            assert!(in_bin(path), "{path:?}");
        }
        for path in ["C:\\Clips\\Recycle Bin\\a.mp4", "C:\\Clips\\Trash\\a.mp4", "C:\\Clips\\$RABC123.mp4", "C:\\Clips\\.Trash.mp4", "C:\\"] {
            assert!(!in_bin(&native_path(path)), "{path}");
        }
        assert_eq!((dir_name(bin()), in_bin(Path::new(""))), (BIN.into(), false));
    }

    #[test]
    fn a_file_is_among_others_in_whatever_letters_it_was_given() {
        let files = Paths::of([native_path("D:\\$RECYCLE.BIN\\S-1-5-21\\$RABC123.mp4"), "here.mp4".into()].iter().map(PathBuf::as_path));
        assert!(files.has(&native_path("D:\\$RECYCLE.BIN\\S-1-5-21\\$RABC123.mp4")) && files.has(&std::path::absolute("here.mp4").unwrap()));
        assert_eq!(files.has(&native_path("D:\\$Recycle.Bin\\S-1-5-21\\$rabc123.mp4")), !cfg!(target_os = "linux"));
        assert!(!files.has(&native_path("D:\\$RECYCLE.BIN\\S-1-5-21")) && !Paths::default().has(Path::new("here.mp4")));
    }

    #[test]
    fn a_whole_drive_does_not_list_what_was_deleted_from_it() {
        let [data, note] = ["$RABC123.mp4", "$IABC123.mp4"].map(|name| format!("{DISK_BIN}/{name}"));
        let within = format!("{DISK_BIN}/$RXYZ987/b.mp4");
        let dir = place("drive", &[(&data, 1), (&note, 1), (&within, 1), ("Apex/a.mp4", 5)]);
        assert_eq!(told(&newest_under(std::slice::from_ref(&dir), 9, &Hidden::default())), ["a"]);
        assert_eq!(told(&all_under(&dir, &Hidden::default())), ["a"]);
        assert_eq!(ways_on(&dir, &Hidden::default()), [dir.join("Apex")], "nobody even looks into it");
        let bin = dir.join(DISK_BIN);
        assert_eq!((first_in(&bin), newest_in(&bin, &HashSet::new()), inside(&bin, &Hidden::default()).clips), (None, None, 0));
        let mut folder = Folder::default();
        read(&mut folder, &dir.join(&data));
        assert_eq!((folder.place(&dir.join(&data)), folder.beside(&dir.join(&data), 1), folder.beside(&dir.join(&data), -1)), (None, None, None));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn favourites_that_are_gone_are_left_out() {
        let dir = place("stars", &[("a.mp4", 5), ("b.mp4", 1)]);
        assert_eq!(told(&of(&["a.mp4", "b.mp4", "gone.mp4"].map(|name| dir.join(name)))), ["b", "a"]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn clips_are_sorted_by_whatever_is_chosen() {
        let made = |minutes| SystemTime::now() - Duration::from_secs(60 * minutes);
        let mut clips = [("Clip 10", 1, 50), ("clip 9", 3, 70), ("Ace", 2, 60)].map(|(name, minutes, size): (&str, i32, u64)| Entry { path: native_path("C:\\").join(format!("{name}.mp4")), made: made(minutes as u64), size });
        let lengths = HashMap::from([(native_path("C:\\Ace.mp4"), 9.0), (native_path("C:\\clip 9.mp4"), 30.0)]);
        let mut by = |by, back| {
            sort(&mut clips, by, back, &lengths);
            told(&clips)
        };
        assert_eq!(by(Sort::Name, false), ["Ace", "clip 9", "Clip 10"]);
        assert_eq!(by(Sort::Name, true), ["Clip 10", "clip 9", "Ace"]);
        assert_eq!(by(Sort::Date, false), ["Clip 10", "Ace", "clip 9"]);
        assert_eq!(by(Sort::Size, false), ["clip 9", "Ace", "Clip 10"]);
        // one whose length isn't known comes last, whichever way round
        assert_eq!([by(Sort::Length, false), by(Sort::Length, true)], [["clip 9", "Ace", "Clip 10"], ["Ace", "clip 9", "Clip 10"]]);
    }

    #[test]
    fn a_search_goes_by_every_word() {
        let clip = &native_path("C:\\Clips\\Replay 2026-12-20 Apex ACE.mp4");
        assert!(["", "ace", "apex 12-20", "  replay  "].iter().all(|typed| matches(clip, typed)));
        assert!(!["clips", "ace valorant", "mp5"].iter().any(|typed| matches(clip, typed)));
    }
}
