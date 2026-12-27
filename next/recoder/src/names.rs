//! Names of files: the ones people type, and the ones we give our own work files.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, SystemTime};

use crate::job::is_running;
use crate::{ext_of, is_video_path, VIDEO_SUFFIXES};

/// As long as this is kept, nobody moves, renames or deletes the file: they would slip in between two runs of ffmpeg, and the
/// second one wouldn't find it. On Linux and macOS nothing keeps them from that.
pub fn hold(file: &Path) -> Option<fs::File> {
    let mut open = fs::File::options();
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const READ_AND_WRITE: u32 = 0x1 | 0x2;
        open.share_mode(READ_AND_WRITE);
    }
    open.read(true).open(file).ok()
}

/// Without its extension, in the units the system counts. It allows 255; this leaves room for " (2)" and for what goes
/// around the names of our work files.
const LONGEST: usize = 230;

/// What a letter counts for: Windows goes by UTF-16, others by bytes.
fn units(c: char) -> usize {
    if cfg!(windows) { c.len_utf16() } else { c.len_utf8() }
}

/// The audio types `audio_extension` hands out.
const AUDIO_SUFFIXES: [&str; 7] = [".m4a", ".mp3", ".opus", ".ogg", ".flac", ".wav", ".mka"];

/// A valid file name from what someone typed. The name is theirs, dots and all; the extension (with its dot) is ours.
/// One of a video, a GIF or a sound that they typed themselves gives way to it. Without one of ours, as
/// a folder is, all of it is the name.
pub fn file_name(typed: &str, extension: &str) -> String {
    let typed = typed.trim_end_matches([' ', '.']);
    let theirs = ext_of(Path::new(typed));
    let known = !extension.is_empty() && (is_video_path(Path::new(typed)) || theirs == ".gif" || AUDIO_SUFFIXES.contains(&theirs.as_str()));
    let name = if known { &typed[..typed.len() - theirs.len()] } else { typed };
    format!("{}{extension}", tidy(name))
}

/// The part before the extension, as Windows and the player accept it.
fn tidy(name: &str) -> String {
    let chars: Vec<char> = name.chars().collect();
    let word = |i: Option<usize>| i.and_then(|i| chars.get(i)).is_some_and(|c| c.is_alphanumeric());
    let allowed = |(i, &c): (usize, &char)| match c {
        // "16/12" reads better as "16-12" than as "1612"
        '/' | '\\' | ':' | '|' if word(i.checked_sub(1)) && word(Some(i + 1)) => Some('-'),
        '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => None,
        c => (!c.is_control()).then_some(c),
    };
    let kept: String = chars.iter().enumerate().filter_map(allowed).collect();
    // Windows drops dots and spaces at the end by itself; a dot in front marks one of our unfinished files
    let kept = beginning(kept.trim_start_matches([' ', '.']), LONGEST).trim_end_matches([' ', '.']);
    if kept.is_empty() {
        return "clip".into();
    }
    // devices such as CON can't be file names, whatever follows the first dot
    let device = kept.split('.').next().unwrap_or(kept).trim_end();
    if is_device(device) { format!("{device}_{}", &kept[device.len()..]) } else { kept.to_string() }
}

/// As much of it as so many units hold.
fn beginning(text: &str, mut room: usize) -> &str {
    let mut fits = |c: char| {
        let left = room.checked_sub(units(c));
        room = left.unwrap_or(0);
        left.is_some()
    };
    let end = text.char_indices().find(|(_, c)| !fits(*c)).map_or(text.len(), |(i, _)| i);
    &text[..end]
}

/// The name of a file with something added to it, before the extension. If that gets too long, the name gives way.
pub(crate) fn extended(name: &str, added: &str) -> String {
    let room = LONGEST.saturating_sub(added.chars().map(units).sum());
    format!("{}{added}", beginning(name, room))
}

/// A new video beside a clip, called after it.
pub fn beside(clip: &Path, added: &str) -> PathBuf {
    clip.with_file_name(extended(&clip.file_stem().unwrap_or_default().to_string_lossy(), added) + ".mp4")
}

fn is_device(name: &str) -> bool {
    let name = name.to_uppercase();
    let numbered = |prefix: &str| name.strip_prefix(prefix).is_some_and(|n| n.chars().count() == 1 && n.contains(|c: char| c.is_ascii_digit() || "¹²³".contains(c)));
    ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"].contains(&name.as_str()) || numbered("COM") || numbered("LPT")
}

/// Never silently overwrite something that is already there.
pub fn unique_path(path: PathBuf) -> PathBuf {
    if !path.exists() {
        return path;
    }
    let stem = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    let suffix = path.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    let parent = path.parent().unwrap_or(Path::new("")).to_path_buf();
    (2..).map(|n| parent.join(extended(&stem, &format!(" ({n})")) + &suffix)).find(|c| !c.exists()).expect("unbounded")
}

pub(crate) fn same_path(a: &Path, b: &Path) -> bool {
    let abs = |p: &Path| std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf());
    // neither Windows nor a Mac's disk tells APEX from Apex
    if cfg!(any(windows, target_os = "macos")) {
        abs(a).to_string_lossy().to_lowercase() == abs(b).to_string_lossy().to_lowercase()
    } else {
        abs(a) == abs(b)
    }
}

pub(crate) fn file_size(path: &Path) -> u64 {
    fs::metadata(path).map_or(0, |m| m.len())
}

/// What our work files are for. The name ends in ".{kind}-temp" and an extension: ".clip.cut-temp.mp4".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Cut,
    Fit,
    Recode,
}

impl Kind {
    const ALL: [(Kind, &str); 3] = [(Kind::Cut, "cut-temp"), (Kind::Fit, "fit-temp"), (Kind::Recode, "recode-temp")];

    fn word(self) -> &'static str {
        Kind::ALL.iter().find(|(k, _)| *k == self).map_or("", |(_, w)| w)
    }
}

/// The parts an exact cut is put together from: ".clip.cut-temp-head.mp4".
const PARTS: [&str; 4] = ["-head.mp4", "-copy.mp4", "-tail.mp4", "-list.txt"];
/// And from which the first version of the player did.
const OLD_PARTS: [&str; 2] = ["-head.ts", "-rest.ts"];

/// A file being written. It goes when this is dropped, however the work ended, unless it was kept.
#[derive(Debug)]
pub(crate) struct Work(PathBuf);

impl Work {
    /// The unfinished form of `target`, next to it. The dot in front keeps the player from offering it as a clip.
    pub fn on(target: &Path, kind: Kind) -> Work {
        let stem = target.file_stem().unwrap_or_default().to_string_lossy();
        let name = |n: u32| {
            let more = if n == 1 { String::new() } else { format!(" ({n})") };
            target.with_file_name(format!(".{}{more}.{}{}", beginning(&stem, LONGEST), kind.word(), ext_of(target)))
        };
        // It is made at once, so that another job with the same target takes another. What else can go wrong is for ffmpeg to say.
        let taken = |path: &PathBuf| {
            let made = fs::File::options().write(true).create_new(true).open(path);
            made.is_err_and(|e| e.kind() == std::io::ErrorKind::AlreadyExists)
        };
        Work((1..).map(name).find(|path| !taken(path)).expect("unbounded"))
    }

    /// One of `PARTS`, next to this file.
    pub fn part(&self, part: &str) -> Work {
        debug_assert!(PARTS.contains(&part), "the sweep must know it");
        Work(self.0.with_file_name(format!("{}{part}", self.0.file_stem().unwrap_or_default().to_string_lossy())))
    }

    /// Give the finished file its real name, replacing what has it.
    pub fn keep(self, target: &Path) -> std::io::Result<()> {
        // an error leaves the file to `drop`
        patiently(|| fs::rename(&self.0, target))
    }
}

impl std::ops::Deref for Work {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.0
    }
}

impl Drop for Work {
    fn drop(&mut self) {
        if self.0.exists() {
            let _ = patiently(|| fs::remove_file(&self.0));
        }
    }
}

/// A folder of our own among the temporary files, gone with all that is in it when this is dropped.
#[derive(Debug)]
pub struct Scratch(PathBuf);

const SCRATCH: &str = "mvp-work-";

impl Scratch {
    pub fn new() -> std::io::Result<Scratch> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let temp = std::env::temp_dir();
        sweep_scratch(&temp);
        let folder = temp.join(format!("{SCRATCH}{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        fs::create_dir_all(&folder)?;
        Ok(Scratch(folder))
    }
}

impl std::ops::Deref for Scratch {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = patiently(|| fs::remove_dir_all(&self.0));
    }
}

/// Virus scanners and Explorer open new files for a moment, and Windows refuses to move or remove them meanwhile.
fn patiently(mut act: impl FnMut() -> std::io::Result<()>) -> std::io::Result<()> {
    let mut tries = 0;
    loop {
        match act() {
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied || e.raw_os_error() == Some(32) => {
                tries += 1;
                if tries == 20 {
                    return Err(e);
                }
                thread::sleep(Duration::from_millis(50));
            }
            result => return result,
        }
    }
}

/// Is this exactly a name that `Work` gives? ".clip.cut-temp.mp4" is, "my.cut-temp.mp4" and ".cut-temp.mp4" are not.
fn is_ours(name: &str) -> bool {
    let Some(name) = name.strip_prefix('.') else { return false };
    let whole = |rest: &str| VIDEO_SUFFIXES.contains(&rest) || AUDIO_SUFFIXES.contains(&rest) || rest == ".gif";
    Kind::ALL.iter().any(|(kind, word)| {
        // the last one counts: a clip may be called ".a.cut-temp" itself
        let Some((stem, rest)) = name.rsplit_once(&format!(".{word}")) else { return false };
        !stem.is_empty() && (whole(rest) || (*kind == Kind::Cut && (PARTS.contains(&rest) || OLD_PARTS.contains(&rest))))
    })
}

const STALE: Duration = Duration::from_secs(24 * 60 * 60);

fn is_stale(m: &fs::Metadata) -> bool {
    m.modified().is_ok_and(|t| SystemTime::now().duration_since(t).is_ok_and(|age| age > STALE))
}

/// Remove our own unfinished files that a crash or a power cut left in this folder more than a day ago.
pub(crate) fn sweep(folder: &Path) {
    let Ok(entries) = fs::read_dir(folder) else { return };
    for entry in entries.flatten().filter(|e| is_ours(&e.file_name().to_string_lossy())) {
        if entry.metadata().is_ok_and(|m| m.is_file() && is_stale(&m)) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// The same for `Scratch`: "mvp-work-1234-5" and nothing else. Once process 1234 has ended, its folders are nobody's,
/// however new they are.
fn sweep_scratch(temp: &Path) {
    let maker = |name: &str| {
        let (process, number) = name.strip_prefix(SCRATCH)?.split_once('-')?;
        let digits = |n: &str| !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit());
        if digits(process) && digits(number) { process.parse().ok() } else { None }
    };
    let Ok(entries) = fs::read_dir(temp) else { return };
    for entry in entries.flatten() {
        let Some(process) = maker(&entry.file_name().to_string_lossy()) else { continue };
        if entry.metadata().is_ok_and(|m| m.is_dir() && (is_stale(&m) || !is_running(process))) {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn a_file_that_is_held_stays_where_it_is() {
        let scratch = Scratch::new().unwrap();
        let [here, there] = ["a.mp4", "b.mp4"].map(|name| scratch.join(name));
        fs::write(&here, "x").unwrap();
        let held = hold(&here);
        assert!(held.is_some() && fs::rename(&here, &there).is_err() && fs::remove_file(&here).is_err());
        assert_eq!(fs::read(&here).unwrap(), b"x", "others can read it");
        drop(held);
        fs::rename(&here, &there).unwrap();
        assert!(hold(&here).is_none());
    }
    use std::process::{Command, Stdio};

    /// A folder of its own for one test.
    pub(crate) fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("recoder-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn the_name_is_theirs_and_the_extension_ours() {
        let names = [
            ("ace", "ace.mp4"),
            ("clutch 1.5k", "clutch 1.5k.mp4"),
            ("best.of", "best.of.mp4"),
            ("clip.", "clip.mp4"),
            ("ace.mp4", "ace.mp4"),
            ("ace.MKV", "ace.mp4"),
            ("ace.mp4. ", "ace.mp4"),
            ("  spaced out . . ", "spaced out.mp4"),
            ("16/12 ace: \"wow\"?", "16-12 ace wow.mp4"),
            ("a<b>c|d*", "abc-d.mp4"),
            ("line\nbreak\t", "linebreak.mp4"),
            ("CON", "CON_.mp4"),
            ("con.test", "con_.test.mp4"),
            ("Com1 ", "Com1_.mp4"),
            ("lpt¹.x", "lpt¹_.x.mp4"),
            ("console", "console.mp4"),
            (".hidden", "hidden.mp4"),
            ("", "clip.mp4"),
            ("???", "clip.mp4"),
            (".mp4", "mp4.mp4"),
            ("Prise ñ 日本", "Prise ñ 日本.mp4"),
        ];
        for (typed, name) in names {
            assert_eq!(file_name(typed, ".mp4"), name, "{typed:?}");
        }
        assert_eq!(file_name("talk.mp3", ".m4a"), "talk.m4a");
        assert_eq!([file_name("ace.gif", ".gif"), file_name("ace.GIF", ".mp4")], ["ace.gif", "ace.mp4"]);
        assert_eq!([file_name("Cats.gif", ""), file_name("Old.mp4", "")], ["Cats.gif", "Old.mp4"]);
    }

    #[test]
    fn over_long_names_are_cut_between_characters() {
        let name = file_name(&format!("x{}", "😀".repeat(300)), ".mp4");
        assert_eq!(name.chars().map(units).sum::<usize>(), 233);
        assert!(name.starts_with("x😀😀") && name.ends_with("😀.mp4"));
        // a space that ends up last goes too
        assert_eq!(file_name(&format!("{} tail", "a".repeat(229)), ".mp4"), format!("{}.mp4", "a".repeat(229)));
        assert_eq!(extended("clip", " (converted)"), "clip (converted)");
        assert_eq!(extended(&"é".repeat(251), " (converted)"), format!("{} (converted)", "é".repeat(218 / units('é'))));
    }

    #[test]
    fn every_name_we_give_fits() {
        let dir = folder("longest");
        // as long as a name can be
        let longest = "ü".repeat(251 / units('ü'));
        for name in [longest.clone(), extended(&longest, " (Discord 100 MB)")] {
            let taken = dir.join(name + ".mp4");
            fs::write(&taken, b"x").unwrap();
            for kind in [Kind::Cut, Kind::Fit, Kind::Recode] {
                let target = unique_path(taken.clone());
                fs::write(&target, b"x").unwrap();
                let work = Work::on(&target, kind);
                fs::write(&*work, b"x").unwrap();
                assert!(is_ours(&work.file_name().unwrap().to_string_lossy()));
                if kind == Kind::Cut {
                    PARTS.iter().for_each(|part| fs::write(&*work.part(part), b"x").unwrap());
                }
            }
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn windows_takes_every_name_we_make() {
        let dir = folder("names");
        for typed in ["ace", "clip.", "CON", "aux.b", "a:b?", &"x".repeat(400), "trailing. . ."] {
            let path = dir.join(file_name(typed, ".mp4"));
            fs::write(&path, b"x").unwrap_or_else(|e| panic!("{typed:?}: {e}"));
            let listed = fs::read_dir(&dir).unwrap().flatten().any(|e| e.path() == path);
            assert!(listed, "{typed:?} became another name");
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn unique_path_never_overwrites() {
        let dir = folder("unique");
        let taken = dir.join("clip.mp4");
        fs::write(&taken, b"x").unwrap();
        fs::write(dir.join("clip (2).mp4"), b"x").unwrap();
        assert_eq!(unique_path(taken), dir.join("clip (3).mp4"));
        assert_eq!(unique_path(dir.join("free.mp4")), dir.join("free.mp4"));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn work_files_go_unless_kept() {
        let dir = folder("work");
        let target = dir.join("best.of.mp4");
        let work = Work::on(&target, Kind::Cut);
        assert_eq!(work.file_name().unwrap(), ".best.of.cut-temp.mp4");
        let head = work.part("-head.mp4");
        assert_eq!(head.file_name().unwrap(), ".best.of.cut-temp-head.mp4");
        fs::write(&*work, b"done").unwrap();
        fs::write(&*head, b"part").unwrap();
        drop(head);
        work.keep(&target).unwrap();
        let left: Vec<_> = fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name()).collect();
        assert_eq!(left, ["best.of.mp4"]);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn sweeps_only_our_own_old_files() {
        let dir = folder("sweep");
        let ours = [".clip.cut-temp.mp4", ".a.b.cut-temp-head.mp4", ".x.cut-temp-list.txt", ".clip.fit-temp.mp4", ".clip.recode-temp.webm", ".clip.recode-temp.gif", ".s.cut-temp.m4a", ".old.cut-temp-rest.ts"];
        let theirs = [
            "clip.cut-temp.mp4", ".cut-temp.mp4", ".clip.cut-temp", ".clip.cut-temp.txt", ".clip.cut-temp-notes.txt", ".clip.fit-temp-head.mp4", ".clip.mp4",
            "clip.mp4", "clip.mp4.recode-old", ".clip.cut-temp-head.mp4.bak",
        ];
        let write = |name: &str, age: u64| {
            let file = fs::File::create(dir.join(name)).unwrap();
            file.set_modified(SystemTime::now() - Duration::from_secs(age)).unwrap();
        };
        ours.iter().chain(&theirs).for_each(|name| write(name, 25 * 3600));
        write(".new.cut-temp.mp4", 23 * 3600);
        fs::create_dir(dir.join(".folder.cut-temp.mp4")).unwrap();
        sweep(&dir);
        let left = |name: &&str| dir.join(name).exists();
        assert!(!ours.iter().any(|n| left(n)), "stale work files stay");
        assert!(theirs.iter().all(|n| left(n)), "touched a file that isn't ours");
        assert!(left(&".new.cut-temp.mp4") && left(&".folder.cut-temp.mp4"));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn scratch_folders_go_with_what_is_in_them() {
        let scratch = Scratch::new().unwrap();
        let path = scratch.to_path_buf();
        fs::write(path.join("passes-0.log"), b"x").unwrap();
        drop(scratch);
        assert!(!path.exists());

        let dir = folder("sweep-scratch");
        let mut ended = Command::new(std::env::current_exe().unwrap()).arg("--list").stdout(Stdio::null()).spawn().unwrap();
        ended.wait().unwrap();
        let [left, used] = [ended.id(), std::process::id()].map(|process| format!("{SCRATCH}{process}-0"));
        let others = [used.as_str(), "mvp-work-12", "mvp-work-12-0-mine", "mvp-work-new-0", "mvp-work-+12-0"];
        for name in others.iter().chain([&left.as_str()]) {
            fs::create_dir(dir.join(name)).unwrap();
        }
        sweep_scratch(&dir);
        assert!(others.iter().all(|name| dir.join(name).exists()), "none is a day old");
        assert!(!dir.join(left).exists(), "who made it has ended");
        fs::remove_dir_all(&dir).unwrap();
    }
}
