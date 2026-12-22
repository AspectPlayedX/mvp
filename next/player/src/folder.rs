//! The clips that lie next to the one being played, in the order Explorer shows them.

use std::cmp::Ordering;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver};
use std::thread;
use std::time::SystemTime;

use eframe::egui::Context;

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

/// The first video of a folder, as Explorer would list them.
pub fn first_in(dir: &Path) -> Option<PathBuf> {
    videos_in(dir).into_iter().map(|e| e.path).min_by(|a, b| by_name(a, b))
}

fn videos_in(dir: &Path) -> Vec<Entry> {
    let Ok(read) = std::fs::read_dir(dir) else { return Vec::new() };
    let entry = |e: std::fs::DirEntry| {
        let path = e.path();
        let meta = e.metadata().ok().filter(|m| m.is_file() && is_video(&path))?;
        Some(Entry { path, made: meta.modified().ok()?, size: meta.len() })
    };
    read.flatten().filter_map(entry).collect()
}

/// "Clip 9" comes before "Clip 10".
fn by_name(a: &Path, b: &Path) -> Ordering {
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

/// Reads folders on a thread: one on a sleeping disk or a network drive can take seconds.
#[derive(Default)]
pub struct Folder {
    dir: PathBuf,
    entries: Vec<Entry>,
    reading: Option<Receiver<Vec<Entry>>>,
    /// on their way to the Recycle Bin: whoever reads the folder now still finds them, but nobody wants them
    leaving: Vec<PathBuf>,
}

impl Folder {
    /// Read the folder that holds `path` again; what is known about it stays until then.
    pub fn read(&mut self, ctx: &Context, path: &Path) {
        let Some(dir) = path.parent().map(Path::to_path_buf) else { return };
        if dir != self.dir {
            self.entries.clear();
            self.dir.clone_from(&dir);
        }
        let (tx, rx) = channel();
        let ctx = ctx.clone();
        let read = move || {
            let mut entries = videos_in(&dir);
            entries.sort_by(|a, b| by_name(&a.path, &b.path));
            let _ = tx.send(entries);
            ctx.request_repaint();
        };
        let _ = thread::Builder::new().name("folder".into()).spawn(read);
        self.reading = Some(rx);
    }

    pub fn poll(&mut self) {
        if let Some(mut entries) = self.reading.as_ref().and_then(|r| r.try_recv().ok()) {
            entries.retain(|e| !self.is_leaving(&e.path));
            self.entries = entries;
            self.reading = None;
        }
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
                let next = self.entries.iter().position(|e| by_name(&e.path, path).is_gt()).unwrap_or(self.entries.len());
                next.checked_add_signed(if by > 0 { by - 1 } else { by })?
            }
        };
        self.entries.get(to).map(|e| e.path.as_path())
    }

    /// It is being recycled, and not offered any more.
    pub fn leaves(&mut self, path: &Path) {
        self.entries.retain(|e| e.path != path);
        self.leaving.push(path.to_path_buf());
    }

    /// It has gone, or stays after all: from the next reading on, what is found there counts.
    pub fn has_left(&mut self, path: &Path) {
        self.leaving.retain(|p| p != path);
    }

    pub fn is_leaving(&self, path: &Path) -> bool {
        self.leaving.iter().any(|p| p == path)
    }

    pub fn leaving(&self) -> Vec<PathBuf> {
        self.leaving.clone()
    }
}

/// The newest video of one folder, apart from those that are `leaving`.
pub fn newest_in(dir: &Path, leaving: &[PathBuf]) -> Option<PathBuf> {
    videos_in(dir).into_iter().filter(|e| !leaving.contains(&e.path)).max_by_key(|e| e.made).map(|e| e.path)
}

/// The newest videos under `dirs`, looking two folders deep: recorders like to make one folder per game.
pub fn newest_under(dirs: &[PathBuf], count: usize) -> Vec<Entry> {
    fn walk(dir: &Path, deep: u32, found: &mut Vec<Entry>) {
        found.extend(videos_in(dir));
        if deep == 0 {
            return;
        }
        let Ok(read) = std::fs::read_dir(dir) else { return };
        // a link could lead anywhere, or round in a circle
        let is_folder = |e: &std::fs::DirEntry| e.file_type().is_ok_and(|t| t.is_dir() && !t.is_symlink()) && !e.file_name().to_string_lossy().starts_with('.');
        for e in read.flatten().filter(is_folder).take(200) {
            walk(&e.path(), deep - 1, found);
        }
    }
    let mut found = Vec::new();
    for dir in dirs {
        walk(dir, 2, &mut found);
    }
    found.sort_by(|a, b| b.made.cmp(&a.made).then_with(|| a.path.cmp(&b.path)));
    found.dedup_by(|a, b| a.path == b.path);
    found.truncate(count);
    found
}

#[cfg(test)]
mod tests {
    use super::*;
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

    #[test]
    fn walks_the_folder_in_explorers_order() {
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
        folder.leaves(&nine);
        assert_eq!(folder.place(&nine), None);
        assert_eq!(folder.beside(&nine, 1), Some(dir.join("Clip 10.mp4").as_path()));
        assert_eq!(folder.beside(&nine, -1), Some(dir.join("clip 1.mkv").as_path()));
        // and it doesn't come back because the folder was read before it had gone
        read(&mut folder, &dir.join("Clip 10.mp4"));
        assert_eq!((folder.place(&nine), folder.place(&dir.join("Clip 10.mp4"))), (None, Some((2, 2))));
        assert_eq!(newest_in(&dir, &folder.leaving()), Some(dir.join("Clip 10.mp4")));
        // it stays after all
        folder.has_left(&nine);
        read(&mut folder, &dir.join("Clip 10.mp4"));
        assert_eq!(folder.place(&nine), Some((2, 3)));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn finds_the_newest_clips_of_every_game() {
        let dir = place("new", &[("Apex/a.mp4", 30), ("Apex/b.mp4", 10), ("Valorant/Clips/c.mkv", 20), ("Valorant/Clips/Old/d.mkv", 1), ("e.webm", 40)]);
        let names = |count| newest_under(&[dir.clone(), dir.join("Apex")], count).iter().map(|e| e.path.file_name().unwrap().to_string_lossy().into_owned()).collect::<Vec<_>>();
        assert_eq!(names(9), ["b.mp4", "c.mkv", "a.mp4", "e.webm"]);
        assert_eq!(names(2), ["b.mp4", "c.mkv"]);
        assert!(newest_under(&[dir.join("nowhere")], 9).is_empty());
        // however many recordings lie loose beside the folders of the games
        for n in 0..220 {
            File::create(dir.join(format!("2026-12-{n:03}.txt"))).unwrap();
        }
        assert_eq!(names(2), ["b.mp4", "c.mkv"]);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
