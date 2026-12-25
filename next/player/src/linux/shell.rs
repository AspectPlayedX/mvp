//! What the player asks of the desktop: files and pictures on the clipboard, files in the trash and out of it again, the file
//! manager, and links. Any of it may have to wait for a disk or for another program, so call what returns something from a
//! thread of its own, see `on_thread`. The rest sees to that itself.

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, PoisonError};
use std::thread;
use std::time::{Duration, SystemTime};

use eframe::egui::ColorImage;

use crate::clock;
use crate::desktop::{may_touch, Closed, Made, NO_DRIVE};
use crate::folder::{in_bin, is_clip};
use crate::moving::{reason, rename_only};
pub use crate::moving::{bring_to, home, is_free, move_into, move_to, on_thread, rename, why};

/// What the place for deleted files is called here, and what is written on the way there.
pub const BIN: &str = "Trash";
pub const RECYCLE: &str = "Trash";
pub const NOT_RECYCLED: &str = "Not Moved To Trash";
pub const SHOW: &str = "Show In Folder";
/// How the file for this system ends in a release, see `update`.
pub const DOWNLOAD: &str = "linux-x86_64.tar.gz";

/// The file that tells the desktop about the player, see scripts/install.sh.
const ENTRY: &str = "mvp.desktop";
/// What it can be the default for.
const TYPES: [&str; 14] = [
    "video/mp4", "video/x-matroska", "video/quicktime", "video/x-msvideo", "video/vnd.avi", "video/webm", "video/x-m4v", "video/x-ms-wmv", "video/x-flv", "video/mpeg",
    "video/mp2t", "video/3gpp", "video/ogg", "video/x-ogm+ogg",
];

/// A folder of the user's own: where the variable says, or else in the usual place.
pub fn own_folder(variable: &str, usual: &str) -> Option<PathBuf> {
    let told = std::env::var_os(variable).map(PathBuf::from).filter(|dir| dir.is_absolute());
    told.or_else(|| Some(home()?.join(usual)))
}

/// The user's Videos folder, wherever they have moved it.
pub fn videos() -> Option<PathBuf> {
    let usual = || home().map(|home| home.join("Videos"));
    // a player under test must not find the clips of whoever sits here
    if cfg!(any(test, feature = "robot")) {
        return usual();
    }
    let list = own_folder("XDG_CONFIG_HOME", ".config").and_then(|dir| fs::read_to_string(dir.join("user-dirs.dirs")).ok());
    list.and_then(|list| named_folder(&list, "XDG_VIDEOS_DIR", &home()?)).or_else(usual)
}

/// Reads `XDG_VIDEOS_DIR="$HOME/Videos"`. A folder that was turned off points to the home folder itself.
fn named_folder(list: &str, name: &str, home: &Path) -> Option<PathBuf> {
    let line = list.lines().find_map(|line| line.trim().strip_prefix(name)?.trim_start().strip_prefix('='))?;
    let path = line.trim().trim_matches('"').replace("\\\"", "\"");
    let folder = match path.strip_prefix("$HOME") {
        Some(rest) => home.join(rest.trim_start_matches('/')),
        None => PathBuf::from(&path),
    };
    (folder.is_absolute() && folder != home).then_some(folder)
}

/// This player, if scripts/install.sh has put it here.
pub fn installed() -> Option<PathBuf> {
    let player = home()?.join(".local/bin/mvp");
    let is_this = std::env::current_exe().ok()? == player.canonicalize().ok()?;
    (cfg!(target_arch = "x86_64") && is_this).then_some(player)
}

/// The script in the download does it, and says what the new version needs and isn't there: with how to get it, a line later.
pub fn install(download: &Path, _: &Path) -> Result<(), String> {
    let folder = download.parent().ok_or("Not A File")?;
    let run = |what: &mut Command| {
        let ran = what.env("LC_ALL", "C").stdin(Stdio::null()).output().map_err(|e| why(&e))?;
        let said = String::from_utf8_lossy(&ran.stderr);
        // tar has words of its own for it
        if !ran.status.success() && ["No space left on device", "Wrote only"].iter().any(|full| said.contains(full)) {
            return Err("Disk Full".into());
        }
        let said = said.lines().map(str::trim).filter(|line| !line.is_empty()).take(3).collect::<Vec<_>>().join(" · ");
        if ran.status.success() { Ok(()) } else { Err(if said.is_empty() { "The Installer Stopped".into() } else { said }) }
    };
    run(Command::new("tar").arg("-xzf").arg(download).arg("--strip-components=1").arg("-C").arg(folder))?;
    run(Command::new("sh").arg(folder.join("install.sh")))
}

pub fn start_again(player: &Path, clip: Option<&Path>) {
    let _ = Command::new(player).args(clip).spawn();
}

/// Opens a link in the default browser.
pub fn open_link(url: &str) {
    if url.starts_with("https://") {
        open(OsString::from(url));
    }
}

/// Makes the player the default for videos. Only once it is installed: until then the desktop doesn't know it.
pub fn become_default() -> Result<(), String> {
    let folders = [own_folder("XDG_DATA_HOME", ".local/share"), Some("/usr/local/share".into()), Some("/usr/share".into())];
    if !folders.into_iter().flatten().any(|dir| dir.join("applications").join(ENTRY).is_file()) {
        return Err("Run install.sh First".into());
    }
    let done = Command::new("xdg-mime").args(["default", ENTRY]).args(TYPES).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
    match done {
        Ok(status) if status.success() => Ok(()),
        Ok(_) => Err("Refused By The Desktop".into()),
        Err(e) if e.kind() == ErrorKind::NotFound => Err("xdg-utils Not Installed".into()),
        Err(e) => Err(why(&e)),
    }
}

/// With whatever the desktop has for it. Some of these end only when that does.
fn open(what: OsString) {
    let _ = thread::Builder::new().spawn(move || {
        let _ = Command::new("xdg-open").arg(what).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
    });
}

/// Shows the file in the file manager, selected.
pub fn show_in_folder(file: &Path) {
    let Ok(file) = std::path::absolute(file) else { return };
    let _ = thread::Builder::new().spawn(move || {
        let shown = file.exists() && ask_file_manager(&file).is_ok();
        if let Some(folder) = file.ancestors().skip(1).find(|f| f.is_dir()).filter(|_| !shown) {
            open(folder.into());
        }
    });
}

fn ask_file_manager(file: &Path) -> zbus::Result<()> {
    const NAME: &str = "org.freedesktop.FileManager1";
    let bus = zbus::blocking::Connection::session()?;
    bus.call_method(Some(NAME), "/org/freedesktop/FileManager1", Some(NAME), "ShowItems", &(vec![link_to(file)], "")).map(drop)
}

/// file:///home/me/Clip%20%231.mp4
fn link_to(file: &Path) -> String {
    format!("file://{}", escaped(file.as_os_str()))
}

/// A path the way links and the trash spell it: all but the plainest letters by their number.
fn escaped(path: &OsStr) -> String {
    let letter = |b: &u8| match b {
        b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'/' | b'-' | b'.' | b'_' | b'~' => char::from(*b).to_string(),
        other => format!("%{other:02X}"),
    };
    path.as_bytes().iter().map(letter).collect()
}

/// Whoever fills the clipboard here has to stay and answer for it.
static CLIPBOARD: Mutex<Option<arboard::Clipboard>> = Mutex::new(None);

fn fill_clipboard(fill: impl FnOnce(&mut arboard::Clipboard) -> Result<(), arboard::Error>) -> Result<(), String> {
    let mut held = CLIPBOARD.lock().unwrap_or_else(PoisonError::into_inner);
    if held.is_none() {
        *held = Some(arboard::Clipboard::new().map_err(|_| "No Clipboard")?);
    }
    let done = held.as_mut().map_or(Ok(()), fill);
    done.map_err(|e| match e {
        arboard::Error::ClipboardOccupied => "Clipboard In Use".into(),
        other => other.to_string(),
    })
}

/// The player is about to end: what it has put there goes to the desktop's own clipboard, where there is one.
pub fn hand_over_clipboard() {
    CLIPBOARD.lock().unwrap_or_else(PoisonError::into_inner).take();
}

/// Puts the file itself on the clipboard, as Copy in a file manager does, so that pasting in Discord attaches it.
pub fn copy_files(files: &[PathBuf]) -> Result<(), String> {
    let files = files.iter().map(std::path::absolute).collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())?;
    if !files.iter().all(|file| file.exists()) {
        return Err("File Not Found".into());
    }
    fill_clipboard(|clipboard| clipboard.set().file_list(&files))
}

pub fn copy_image(image: &ColorImage) -> Result<(), String> {
    let bytes: Vec<u8> = image.pixels().iter().flat_map(|p| [p.r(), p.g(), p.b(), 255]).collect();
    let picture = arboard::ImageData { width: image.width(), height: image.height(), bytes: bytes.into() };
    fill_clipboard(|clipboard| clipboard.set_image(picture))
}

/// A file in the trash.
#[derive(Clone, Debug, PartialEq)]
pub struct Trashed {
    /// where it was
    pub file: PathBuf,
    /// where it is kept now
    data: PathBuf,
    /// when it was deleted, and when it was made
    pub when: SystemTime,
    pub made: SystemTime,
    pub size: u64,
}

/// Moves a file to the trash, the way every desktop does it (freedesktop.org's specification, 1.0): the one in the user's home,
/// or for a file on another disk the one there. It is never None: unlike Windows nobody offers to delete a file for good.
pub fn trash(file: &Path) -> Result<Option<Trashed>, String> {
    let file = std::path::absolute(file).map_err(|e| e.to_string())?;
    let meta = fs::symlink_metadata(&file).map_err(|e| reason(&e))?;
    if meta.is_dir() {
        // never everything that is in it
        return Err("Not A File".into());
    }
    if in_bin(&file) {
        // it would lose the note about it
        return Err("Already Deleted".into());
    }
    let made = meta.modified().unwrap_or_else(|_| SystemTime::now());
    let own = own_folder("XDG_DATA_HOME", ".local/share").map(|dir| dir.join("Trash"));
    let failed = match own.as_ref().map(|bin| put_in(bin, &file, file.as_os_str())) {
        Some(Ok((data, when))) => return Ok(Some(Trashed { file, data, when, made, size: meta.len() })),
        Some(Err(e)) if e.raw_os_error() != Some(libc::EXDEV) => return Err(reason(&e)),
        _ => "No Trash On This Drive",
    };
    // the folder may be reached by another way than its disk
    let real = file.parent().and_then(|dir| dir.canonicalize().ok()).zip(file.file_name()).map_or(file.clone(), |(dir, name)| dir.join(name));
    let Some(top) = top_of(&real, meta.dev()) else { return Err(failed.into()) };
    let within = real.strip_prefix(&top).unwrap_or(&real).as_os_str().to_owned();
    let (data, when) = trash_on(&top).and_then(|bin| put_in(&bin, &file, &within)).map_err(|_| failed)?;
    Ok(Some(Trashed { file, data, when, made, size: meta.len() }))
}

/// The highest folder that is still on this disk.
fn top_of(file: &Path, disk: u64) -> Option<PathBuf> {
    let on_it = |dir: &&Path| fs::metadata(dir).is_ok_and(|m| m.dev() == disk);
    file.ancestors().skip(1).take_while(on_it).last().map(Path::to_path_buf)
}

/// One that all users share, if whoever looks after the computer has set it up, or else one of our own.
fn trash_on(top: &Path) -> io::Result<PathBuf> {
    let user = unsafe { libc::getuid() };
    let shared = top.join(".Trash");
    let is_safe = fs::symlink_metadata(&shared).is_ok_and(|m| m.is_dir() && m.mode() & libc::S_ISVTX != 0);
    if is_safe {
        let ours = shared.join(user.to_string());
        if make_private(&ours).is_ok() {
            return Ok(ours);
        }
    }
    let ours = top.join(format!(".Trash-{user}"));
    make_private(&ours).map(|()| ours)
}

fn make_private(dir: &Path) -> io::Result<()> {
    DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    // somebody else may have put a link there
    if fs::symlink_metadata(dir)?.is_dir() { Ok(()) } else { Err(ErrorKind::NotADirectory.into()) }
}

/// Into this trash: first the note that says where the file was, which takes the name for it, then the file. Returns where that is now
/// and when the note says it was deleted.
fn put_in(bin: &Path, file: &Path, was: &OsStr) -> io::Result<(PathBuf, SystemTime)> {
    let (files, notes) = (bin.join("files"), bin.join("info"));
    make_private(&files)?;
    make_private(&notes)?;
    let name = Path::new(file.file_name().ok_or(ErrorKind::InvalidInput)?);
    let mut tries = 1;
    let (note, data, mut written) = loop {
        let kept = kept_name(name, tries);
        let (note, data) = (notes.join(with_end(&kept, ".trashinfo")), files.join(&kept));
        match OpenOptions::new().write(true).create_new(true).open(&note) {
            // a file without a note is none of ours, and keeps its name
            Ok(_) if fs::symlink_metadata(&data).is_ok() => fs::remove_file(&note)?,
            Ok(written) => break (note, data, written),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
        tries += 1;
    };
    let now = SystemTime::now();
    let at = clock::local(now);
    let date = format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}", at.tm_year + 1900, at.tm_mon + 1, at.tm_mday, at.tm_hour, at.tm_min, at.tm_sec);
    let text = format!("[Trash Info]\nPath={}\nDeletionDate={date}\n", escaped(was));
    let done = written.write_all(text.as_bytes()).and_then(|()| rename_only(file, &data));
    if let Err(e) = done {
        let _ = fs::remove_file(&note);
        return Err(e);
    }
    Ok((data, moment(date.as_bytes()).unwrap_or(now)))
}

/// "clip.mp4", "clip.2.mp4" and so on, short enough for the note's name as well.
fn kept_name(name: &Path, tries: u32) -> OsString {
    let end = name.extension().map(|ext| with_end(OsStr::new("."), &ext.to_string_lossy())).unwrap_or_default();
    let number = if tries > 1 { format!(".{tries}") } else { String::new() };
    let stem = name.file_stem().unwrap_or_default().as_bytes();
    let room = 255 - ".trashinfo".len() - number.len() - end.len().min(100);
    let mut kept = stem[..stem.len().min(room)].to_vec();
    kept.extend(number.as_bytes());
    kept.extend(end.as_bytes().iter().take(100));
    OsString::from_vec(kept)
}

fn with_end(name: &OsStr, end: &str) -> OsString {
    let mut name = name.to_owned();
    name.push(end);
    name
}

impl Trashed {
    /// What to play and to take pictures from. This is also what tells two of them apart that had the same name.
    pub fn data(&self) -> &Path {
        &self.data
    }

    /// Whether the trash still has it.
    pub fn is_there(&self) -> bool {
        self.data.exists()
    }

    /// Whether somebody else has taken it out of the trash, or emptied that. One whose disk isn't there is in it still.
    pub fn is_gone(&self) -> bool {
        !self.data.try_exists().unwrap_or(true) && !self.is_away()
    }

    /// Whether the disk isn't there that has this trash.
    fn is_away(&self) -> bool {
        let Some(trash) = self.data.ancestors().nth(2).filter(|trash| in_bin(&self.data) && !trash.join("files").is_dir()) else { return false };
        if trash.ends_with("Trash") {
            // the one at home may be a link to another disk
            return trash.is_symlink() && !trash.is_dir();
        }
        let is_on = |top: &PathBuf| trash.strip_prefix(top).is_ok_and(|rest| rest.iter().next().is_some_and(|first| first.as_bytes().starts_with(b".Trash")));
        !mounted_disks(&fs::read("/proc/self/mountinfo").unwrap_or_default()).iter().any(is_on)
    }

    /// Out of the trash, which keeps its note about the file. Its folder may have to be made again.
    fn leave(&self, made: &mut Made) -> Result<(), String> {
        let folder = self.file.parent().map_or(Ok(()), |dir| made.folder(dir, reason));
        folder.and_then(|()| move_to(&self.data, &self.file)).map_err(|why| if self.is_away() { NO_DRIVE.into() } else { why })
    }

    /// And in again, under the same note.
    fn go_back(&self) {
        let _ = move_to(&self.file, &self.data);
    }

    #[cfg(test)]
    pub fn at(file: &Path, data: &Path) -> Trashed {
        let (when, made) = (SystemTime::UNIX_EPOCH, SystemTime::UNIX_EPOCH);
        Trashed { file: file.to_path_buf(), data: data.to_path_buf(), when, made, size: 0 }
    }
}

/// Puts a file back from the trash, but never over another one that has its name by now.
pub fn restore(trashed: &Trashed) -> Result<(), String> {
    restore_all(std::slice::from_ref(trashed))
}

/// The same for several: all of them or none.
pub fn restore_all(all: &[Trashed]) -> Result<(), String> {
    let mut made = Made::default();
    for (i, trashed) in all.iter().enumerate() {
        if let Err(why) = trashed.leave(&mut made) {
            all[..i].iter().for_each(Trashed::go_back);
            made.take_back();
            return Err(why);
        }
    }
    for note in all.iter().filter_map(|trashed| note_about(&trashed.data)) {
        let _ = fs::remove_file(note);
    }
    Ok(())
}

fn note_about(data: &Path) -> Option<PathBuf> {
    Some(data.parent()?.parent()?.join("info").join(with_end(data.file_name()?, ".trashinfo")))
}

/// One trash, and the folder it is for: a path in it that doesn't begin with "/" goes on from there.
struct Bin {
    dir: PathBuf,
    top: PathBuf,
    /// the one at home takes files from anywhere
    at_home: bool,
}

/// What is a disk in this computer or plugged into it, or memory. Nothing else is even looked at: whoever asks a server that is gone
/// waits for minutes.
const DISKS: [&str; 18] = [
    "ext2", "ext3", "ext4", "btrfs", "xfs", "f2fs", "zfs", "bcachefs", "jfs", "reiserfs", "nilfs2", "vfat", "exfat", "ntfs", "ntfs3", "fuseblk", "hfsplus", "tmpfs",
];

/// The disks among everything that is mounted, from what the system tells about itself, so that no disk is asked.
/// "36 35 98:0 / /media/me/My\040Disk rw,noatime shared:1 - ext4 /dev/sdb1 rw"
fn mounted_disks(list: &[u8]) -> Vec<PathBuf> {
    let disk = |line: &[u8]| {
        let mut words = line.split(|b| *b == b' ');
        let at = words.nth(4)?;
        let kind = words.skip_while(|word| *word != b"-").nth(1)?;
        DISKS.iter().any(|disk| disk.as_bytes() == kind).then(|| from_octal(at).into())
    };
    list.split(|b| *b == b'\n').filter_map(disk).collect()
}

/// A space is "\040" there.
fn from_octal(text: &[u8]) -> OsString {
    let mut path = Vec::new();
    let mut rest = text;
    while let Some((letter, after)) = rest.split_first() {
        let number = |digits: &[u8]| digits.iter().try_fold(0_u32, |n, b| Some(n * 8 + char::from(*b).to_digit(8)?)).and_then(|n| u8::try_from(n).ok());
        let told = after.get(..3).filter(|_| *letter == b'\\').and_then(number);
        path.push(told.unwrap_or(*letter));
        rest = if told.is_some() { &after[3..] } else { after };
    }
    OsString::from_vec(path)
}

/// Every trash of the user's own, each once however many ways lead to it. None is made here.
fn bins() -> Vec<Bin> {
    bins_with(own_folder("XDG_DATA_HOME", ".local/share"))
}

/// `home`: the folder that has the one at home in it.
fn bins_with(home: Option<PathBuf>) -> Vec<Bin> {
    let user = unsafe { libc::getuid() }.to_string();
    let home = home.map(|top| Bin { dir: top.join("Trash"), top, at_home: true });
    let on_disk = |top: PathBuf| {
        let shared = top.join(".Trash");
        let is_safe = fs::symlink_metadata(&shared).is_ok_and(|m| m.is_dir() && m.mode() & libc::S_ISVTX != 0);
        let dirs = [is_safe.then(|| shared.join(&user)), Some(top.join(format!(".Trash-{user}")))];
        dirs.into_iter().flatten().map(move |dir| Bin { dir, top: top.clone(), at_home: false })
    };
    let mut seen = HashSet::new();
    // Somebody else may have put a link there, to files that nobody has deleted. Only the one at home may be one itself: whoever has
    // little room there keeps it on another disk
    let is_real = |dir: &Path| fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir());
    let mut is_new = |bin: &Bin| {
        let is_own = (bin.at_home || is_real(&bin.dir)) && ["files", "info"].iter().all(|part| is_real(&bin.dir.join(part)));
        is_own && fs::metadata(&bin.dir).is_ok_and(|m| seen.insert((m.dev(), m.ino())))
    };
    let disks = mounted_disks(&fs::read("/proc/self/mountinfo").unwrap_or_default());
    home.into_iter().chain(disks.into_iter().flat_map(on_disk)).filter(|bin| is_new(bin)).collect()
}

/// What `escaped` has written, or another program.
fn unescaped(text: &[u8]) -> Option<OsString> {
    let mut path = Vec::new();
    let mut letters = text.iter();
    while let Some(letter) = letters.next() {
        let mut digit = || char::from(*letters.next()?).to_digit(16);
        path.push(if *letter == b'%' { (digit()? * 16 + digit()?) as u8 } else { *letter });
    }
    (!path.contains(&0)).then(|| OsString::from_vec(path))
}

/// "2026-12-22T10:00:00", by the clock on the wall.
fn moment(date: &[u8]) -> Option<SystemTime> {
    let date = std::str::from_utf8(date).ok()?;
    let number = |from: usize, to: usize, within: std::ops::RangeInclusive<i32>| date.get(from..to)?.parse().ok().filter(|n| within.contains(n));
    // SAFETY: numbers and a pointer nobody looks at, which may all be zero
    let mut then: libc::tm = unsafe { std::mem::zeroed() };
    (then.tm_year, then.tm_mon, then.tm_mday) = (number(0, 4, 1970..=9999)? - 1900, number(5, 7, 1..=12)? - 1, number(8, 10, 1..=31)?);
    (then.tm_hour, then.tm_min, then.tm_sec) = (number(11, 13, 0..=23)?, number(14, 16, 0..=59)?, number(17, 19, 0..=60)?);
    // whether it was summer time is for the system to say
    then.tm_isdst = -1;
    let seconds = unsafe { libc::mktime(&mut then) };
    u64::try_from(seconds).ok().map(|seconds| SystemTime::UNIX_EPOCH + Duration::from_secs(seconds))
}

/// Where the file was and when it was deleted, if that can be read.
fn read_note(note: &[u8]) -> Option<(PathBuf, Option<SystemTime>)> {
    let mut lines = note.split(|b| *b == b'\n').map(<[u8]>::trim_ascii);
    lines.next().filter(|line| *line == b"[Trash Info]")?;
    // of a line that is there twice the first one counts
    let lines: Vec<&[u8]> = lines.collect();
    let value = |key: &[u8]| lines.iter().find_map(|line| line.strip_prefix(key));
    Some((unescaped(value(b"Path=")?)?.into(), value(b"DeletionDate=").and_then(moment)))
}

/// Where that is from the top of this trash's disk. Nothing leads out of there again.
fn placed(was: &Path, bin: &Bin) -> Option<PathBuf> {
    let file = bin.top.join(was);
    let plain = file.components().all(|part| matches!(part, Component::RootDir | Component::Normal(_)));
    (plain && (bin.at_home || file.starts_with(&bin.top))).then_some(file)
}

impl Bin {
    /// What lies there and what its note says of it, if both go together.
    fn look_at(&self, data: &Path) -> Option<Trashed> {
        /// more than the longest path takes
        const MOST: u64 = 70_000;
        if data.parent() != Some(&self.dir.join("files")) {
            return None;
        }
        let meta = fs::symlink_metadata(data).ok().filter(fs::Metadata::is_file)?;
        let note = note_about(data)?;
        let mut text = Vec::new();
        fs::File::open(&note).ok()?.take(MOST).read_to_end(&mut text).ok()?;
        let (was, when) = read_note(&text)?;
        // What it is called in the trash says nothing: some write "clip.mp4_1" there. One that is said to have been in the trash would go
        // back to where nobody finds it
        let file = placed(&was, self).filter(|file| !in_bin(file) && may_touch(file) && is_clip(file, data))?;
        let when = when.or_else(|| fs::metadata(&note).and_then(|m| m.modified()).ok())?;
        Some(Trashed { file, data: data.to_path_buf(), when, made: meta.modified().ok()?, size: meta.len() })
    }

    fn videos(&self) -> Vec<Trashed> {
        let read = fs::read_dir(self.dir.join("files")).into_iter().flatten().flatten();
        read.filter_map(|e| self.look_at(&e.path())).collect()
    }
}

/// Every video in the trash of all disks, the one that was deleted last first. Asks the disks, so not on the window's own thread.
pub fn list() -> Result<Vec<Trashed>, Closed> {
    Ok(videos_in(&bins()))
}

fn videos_in(bins: &[Bin]) -> Vec<Trashed> {
    let mut found: Vec<Trashed> = bins.iter().flat_map(Bin::videos).collect();
    found.sort_by_key(|trashed| std::cmp::Reverse(trashed.when));
    found
}

/// The one that lies there, if it is a video that was deleted.
pub fn find(data: &Path) -> Option<Trashed> {
    find_in(&bins(), data)
}

fn find_in(bins: &[Bin], data: &Path) -> Option<Trashed> {
    bins.iter().find_map(|bin| bin.look_at(data))
}

/// Deletes it for good: this very file, and not another one that has its name in the trash since. The file goes first: a note without
/// one is seen by nobody, a file without its note by everybody.
pub fn purge(trashed: &Trashed) -> Result<(), String> {
    purge_in(&bins(), trashed)
}

fn purge_in(bins: &[Bin], trashed: &Trashed) -> Result<(), String> {
    if trashed.is_gone() {
        return Ok(());
    }
    if find_in(bins, &trashed.data).as_ref() != Some(trashed) {
        return Err(if trashed.is_away() { NO_DRIVE } else { "File Not Found" }.into());
    }
    fs::remove_file(&trashed.data).map_err(|e| reason(&e))?;
    if let Some(note) = note_about(&trashed.data) {
        let _ = fs::remove_file(note);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::moving::tests::{other_disk, Scratch};
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn the_installer_registers_every_type_the_player_becomes_the_default_for() {
        let installer = include_str!("../../../scripts/install.sh");
        assert!(installer.contains(&format!("types='{};'", TYPES.join(";"))));
        assert!(installer.contains(&format!("applications/{ENTRY}")));
    }

    #[test]
    fn a_deleted_file_comes_back_as_it_was() {
        let scratch = Scratch::new("undo");
        let file = scratch.file("first");
        let written = file.metadata().unwrap().modified().unwrap();
        let trashed = trash(&file).unwrap().unwrap();
        let note = note_about(&trashed.data).unwrap();
        assert!(!file.exists() && trashed.data.exists());
        let says = fs::read_to_string(&note).unwrap();
        let lines: Vec<&str> = says.lines().collect();
        assert_eq!(lines[0], "[Trash Info]");
        assert!(lines[1].starts_with("Path=/") && lines[1].ends_with("/Clip%20%231%20%E6%97%A5%E6%9C%AC.mp4"), "{}", lines[1]);
        assert!(lines[2].starts_with("DeletionDate=20") && lines[2].len() == "DeletionDate=2026-12-22T10:00:00".len(), "{}", lines[2]);

        // another clip has taken the name since
        fs::write(&file, "second").unwrap();
        assert_eq!(restore(&trashed), Err("File Name Taken".into()));
        assert_eq!(fs::read_to_string(&file).unwrap(), "second");

        // even the folder is gone
        fs::remove_dir_all(&scratch.0).unwrap();
        assert_eq!(restore(&trashed), Ok(()));
        assert_eq!(fs::read_to_string(&file).unwrap(), "first");
        assert_eq!(file.metadata().unwrap().modified().unwrap(), written);
        assert!(!trashed.data.exists() && !note.exists(), "nothing of it stays in the trash");
        assert_eq!(restore(&trashed), Err("File Not Found".into()));
    }

    #[test]
    fn of_two_files_with_the_same_name_the_right_one_comes_back() {
        let scratch = Scratch::new("twice");
        let [first, second] = ["first", "second"].map(|content| trash(&scratch.file(content)).unwrap().unwrap());
        assert_eq!(first.file, second.file);
        assert_eq!(restore(&first), Ok(()));
        assert_eq!(fs::read_to_string(&first.file).unwrap(), "first");
        assert_eq!(restore(&second), Err("File Name Taken".into()));
        fs::remove_file(&first.file).unwrap();
        assert_eq!(restore(&second), Ok(()));
        assert_eq!(fs::read_to_string(&second.file).unwrap(), "second");
    }

    #[test]
    fn several_come_back_together_or_not_at_all() {
        let scratch = Scratch::new("together");
        let all = ["one", "two", "three"].map(|name| {
            let file = scratch.0.join(format!("{name}.mp4"));
            fs::write(&file, name).unwrap();
            trash(&file).unwrap().unwrap()
        });
        // the last of them can't: the trash has the others again as if nothing had been
        fs::write(&all[2].file, "another").unwrap();
        assert_eq!(restore_all(&all), Err("File Name Taken".into()));
        assert!(all.iter().all(Trashed::is_there) && !all[0].file.exists() && !all[1].file.exists());
        assert_eq!(fs::read_to_string(&all[2].file).unwrap(), "another");
        fs::remove_file(&all[2].file).unwrap();
        assert_eq!(restore_all(&all), Ok(()));
        assert_eq!(all.each_ref().map(|trashed| fs::read_to_string(&trashed.file).unwrap()), ["one", "two", "three"]);
    }

    #[test]
    fn a_file_on_another_disk_goes_to_the_trash_there() {
        let Some(disk) = other_disk() else { return };
        let scratch = Scratch::on(&disk, "far");
        let file = scratch.file("far");
        let trashed = trash(&file).unwrap().unwrap();
        assert!(trashed.data.starts_with(&disk), "{:?}", trashed.data);
        let note = fs::read_to_string(note_about(&trashed.data).unwrap()).unwrap();
        assert!(note.contains("\nPath=mvp%20far"), "from the top of the disk, wherever that is put: {note}");
        assert_eq!(restore(&trashed), Ok(()));
        assert_eq!(fs::read_to_string(&file).unwrap(), "far");
    }

    #[test]
    fn a_file_that_cannot_go_says_why() {
        let scratch = Scratch::new("why");
        assert_eq!(trash(&scratch.0.join("gone.mp4")), Err("File Not Found".into()));
        assert_eq!(trash(&scratch.0), Err("Not A File".into()));
        assert_eq!(copy_files(&[scratch.0.join("gone.mp4")]), Err("File Not Found".into()));
        let file = scratch.file("kept");
        fs::set_permissions(&scratch.0, fs::Permissions::from_mode(0o500)).unwrap();
        let answer = trash(&file);
        fs::set_permissions(&scratch.0, fs::Permissions::from_mode(0o700)).unwrap();
        // root may do anything
        if unsafe { libc::getuid() } != 0 {
            assert_eq!(answer, Err("Access Denied".into()));
            assert!(file.exists());
        }
    }

    #[test]
    fn the_disks_are_told_from_everything_else_that_is_mounted() {
        let list = b"36 35 98:0 / / rw,noatime shared:1 - ext4 /dev/sda2 rw\n40 36 0:50 / /mnt/nas rw - nfs4 server:/clips rw\n41 36 0:51 / /mnt/c rw - 9p C:\\134 rw\n42 36 8:17 / /media/me/My\\040Disk\\1341 rw,nosuid shared:3 master:1 - fuseblk /dev/sdb1 rw\n43 36 0:52 / /run/user/1000/doc rw - fuse.portal portal rw\n\n";
        assert_eq!(mounted_disks(list), [PathBuf::from("/"), "/media/me/My Disk\\1".into()]);
    }

    #[test]
    fn a_note_is_read_as_any_desktop_writes_it() {
        let day = moment(b"2026-12-22T10:00:00");
        assert!(day.is_some());
        let read = |text: &str| read_note(text.as_bytes());
        assert_eq!(read("[Trash Info]\nPath=/home/me/Clip%20%231%20%E6%97%A5.mp4\nDeletionDate=2026-12-22T10:00:00\n"), Some(("/home/me/Clip #1 日.mp4".into(), day)));
        assert_eq!(read("[Trash Info]\r\nDeletionDate=2026-12-22T10:00:00\r\nX=1\r\nPath=a.mp4\r\nPath=b.mp4\r\n"), Some(("a.mp4".into(), day)));
        assert_eq!(read("[Trash Info]\nPath=a.mp4\nDeletionDate=20261222T10:00\n"), Some(("a.mp4".into(), None)));
        for broken in ["", "Path=a.mp4", "[Trash Info]\n", "[Trash Info]\nPath=a%2", "[Trash Info]\nPath=a%zz.mp4", "[Trash Info]\nPath=a%00.mp4"] {
            assert_eq!(read(broken), None, "{broken}");
        }
        assert_eq!([moment(b"2026-13-01T00:00:00"), moment(b"2026-12-01"), moment(b"yesterday, at noon..")], [None; 3]);
    }

    #[test]
    fn a_note_cannot_lead_out_of_its_disk() {
        let bin = |at_home| Bin { dir: "/media/disk/.Trash-1000".into(), top: "/media/disk".into(), at_home };
        assert_eq!(placed(Path::new("Clips/a.mp4"), &bin(false)), Some("/media/disk/Clips/a.mp4".into()));
        assert_eq!(placed(Path::new("/media/disk/a.mp4"), &bin(false)), Some("/media/disk/a.mp4".into()));
        for out in ["../a.mp4", "Clips/../../a.mp4", "/home/me/.config/autostart/a.mp4"] {
            assert_eq!(placed(Path::new(out), &bin(false)), None, "{out}");
        }
        assert_eq!(placed(Path::new("/home/me/a.mp4"), &bin(true)), Some("/home/me/a.mp4".into()));
        assert_eq!(placed(Path::new("/home/me/../a.mp4"), &bin(true)), None);
    }

    /// In a home of its own, so that no other trash is touched.
    #[test]
    fn only_what_was_listed_is_deleted() {
        let scratch = Scratch::new("trash");
        let home = &scratch.0;
        let (files, info) = (home.join("Trash/files"), home.join("Trash/info"));
        [&files, &info].into_iter().for_each(|dir| fs::create_dir_all(dir).unwrap());
        let bins = || bins_with(Some(home.clone())).into_iter().take(1).collect::<Vec<_>>();
        let list = || videos_in(&bins());
        let purge = |trashed: &Trashed| purge_in(&bins(), trashed);
        let put = |name: &str, note: &str| {
            fs::write(files.join(name), name).unwrap();
            if !note.is_empty() {
                fs::write(info.join(format!("{name}.trashinfo")), format!("[Trash Info]\nPath=/clips/mvp%20trash%20{}/{note}\nDeletionDate=2026-12-22T10:00:00\n", std::process::id())).unwrap();
            }
        };
        put("a.mp4", "a.mp4");
        put("a.mp4_1", "a.mp4");
        put("notes.txt", "notes.txt");
        put("lone.mp4", "");
        put("x.mp4", "x.sh");
        fs::create_dir(files.join("folder.mp4")).unwrap();
        std::os::unix::fs::symlink("/etc/hostname", files.join("link.mp4")).unwrap();
        // somebody else's, which a test never gets to see
        fs::write(files.join("other.mp4"), "x").unwrap();
        fs::write(info.join("other.mp4.trashinfo"), "[Trash Info]\nPath=/clips/other.mp4\nDeletionDate=2026-12-22T10:00:00\n").unwrap();
        let found = list();
        assert_eq!(found.len(), 2, "{found:?}");
        assert!(found.iter().all(|t| t.file.ends_with("a.mp4") && t.size > 0 && find_in(&bins(), &t.data).as_ref() == Some(t)));
        // what lies anywhere else is no clip in the trash, whatever is said of it
        let outside = scratch.file("kept");
        assert!(purge(&Trashed { data: outside.clone(), ..found[0].clone() }).is_err() && outside.exists());
        // emptied meanwhile, and another one has the name
        put("a.mp4", "other.mp4");
        assert_eq!(found.iter().map(purge).filter(Result::is_ok).count(), 1);
        let mut left: Vec<_> = fs::read_dir(&files).unwrap().flatten().map(|e| e.file_name().into_string().unwrap()).collect();
        left.sort();
        assert_eq!(left, ["a.mp4", "folder.mp4", "link.mp4", "lone.mp4", "notes.txt", "other.mp4", "x.mp4"]);
        assert_eq!(fs::read_dir(&info).unwrap().count(), 4);
    }

    #[test]
    fn what_was_deleted_is_listed_with_its_name_and_its_day() {
        let scratch = Scratch::new("listed");
        let two = ["first", "second"].map(|content| trash(&scratch.file(content)).unwrap().unwrap());
        let listed = |trashed: &Trashed| list().unwrap().into_iter().find(|t| t.data == trashed.data);
        assert!(two.iter().all(|trashed| listed(trashed).as_ref() == Some(trashed)));
        assert!(list().unwrap().iter().all(|t| may_touch(&t.file)), "nobody else's are seen");
        assert_eq!(trash(&two[0].data), Err("Already Deleted".into()));
        assert_eq!(purge(&two[0]), Ok(()));
        assert_eq!(purge(&two[0]), Ok(()), "what is gone already is no failure");
        assert_eq!((listed(&two[0]), two[1].is_there()), (None, true));
        assert_eq!(restore(&two[1]), Ok(()));
        assert_eq!(fs::read_to_string(&two[1].file).unwrap(), "second");
    }

    #[test]
    fn a_text_whose_name_ends_like_a_video_is_no_clip() {
        let scratch = Scratch::new("source");
        for name in ["index.ts", "vite.config.mts"] {
            let file = scratch.0.join(name);
            fs::write(&file, "export const answer = 42;\n").unwrap();
            let trashed = trash(&file).unwrap().unwrap();
            let there = list().unwrap().into_iter().find(|t| t.data == trashed.data);
            restore(&trashed).unwrap();
            assert_eq!(there, None, "{name} would go for good with the clips");
        }
    }

    #[test]
    fn a_trash_whose_files_are_a_link_is_none() {
        let scratch = Scratch::new("link");
        let (living, home) = (scratch.0.join("Videos"), scratch.0.join("home"));
        fs::create_dir_all(&living).unwrap();
        fs::write(living.join("a.mp4"), "living").unwrap();
        fs::create_dir_all(home.join("Trash/info")).unwrap();
        std::os::unix::fs::symlink(&living, home.join("Trash/files")).unwrap();
        let path = escaped(scratch.0.join("a.mp4").as_os_str());
        fs::write(home.join("Trash/info/a.mp4.trashinfo"), format!("[Trash Info]\nPath={path}\nDeletionDate=2026-12-22T10:00:00\n")).unwrap();
        let bins = bins_with(Some(home));
        videos_in(&bins).iter().for_each(|trashed| _ = purge_in(&bins, trashed));
        assert!(living.join("a.mp4").exists(), "nobody has deleted it");
    }

    #[test]
    fn the_trash_at_home_may_lie_on_another_disk() {
        let scratch = Scratch::new("moved");
        let (home, large) = (scratch.0.join("home"), scratch.0.join("large"));
        fs::create_dir_all(&home).unwrap();
        ["files", "info"].iter().for_each(|part| fs::create_dir_all(large.join(part)).unwrap());
        std::os::unix::fs::symlink(&large, home.join("Trash")).unwrap();
        fs::write(large.join("files/a.mp4"), "deleted").unwrap();
        let path = escaped(scratch.0.join("a.mp4").as_os_str());
        fs::write(large.join("info/a.mp4.trashinfo"), format!("[Trash Info]\nPath={path}\nDeletionDate=2026-12-22T10:00:00\n")).unwrap();
        let bins = bins_with(Some(home)).into_iter().take(1).collect::<Vec<_>>();
        let found = videos_in(&bins);
        assert_eq!(found.iter().map(|t| t.file.clone()).collect::<Vec<_>>(), [scratch.0.join("a.mp4")]);
        assert_eq!((purge_in(&bins, &found[0]), large.join("files/a.mp4").exists()), (Ok(()), false));
    }

    #[test]
    fn a_disk_that_is_gone_has_deleted_nothing() {
        let trashed = Trashed::at(Path::new("/media/me/nowhere/a.mp4"), Path::new("/media/me/nowhere/.Trash-1000/files/a.mp4"));
        assert!(purge(&trashed).is_err(), "it comes back with the disk");
        assert_eq!((purge(&trashed), restore(&trashed), trashed.is_gone()), (Err(NO_DRIVE.into()), Err(NO_DRIVE.into()), false));
    }

    #[test]
    fn a_folder_that_was_made_for_nothing_goes_again() {
        let scratch = Scratch::new("for nothing");
        let folder = scratch.0.join("Best");
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("a.mp4"), "a").unwrap();
        let trashed = trash(&folder.join("a.mp4")).unwrap().unwrap();
        fs::remove_dir(&folder).unwrap();
        assert_eq!(purge(&trashed), Ok(()));
        assert_eq!((restore(&trashed), folder.exists()), (Err("File Not Found".into()), false));
        // a file has its name now
        fs::write(&folder, "x").unwrap();
        assert_eq!(restore(&trashed), Err("Folder Name Taken".into()));
    }

    #[test]
    fn long_names_fit_into_the_trash() {
        let name = format!("{}.mp4", "a".repeat(251));
        for tries in [1, 2, 12] {
            let kept = kept_name(Path::new(&name), tries);
            assert!(kept.len() + ".trashinfo".len() <= 255 && kept.to_string_lossy().ends_with(".mp4"));
        }
        assert_eq!(kept_name(Path::new("clip.mp4"), 2), "clip.2.mp4");
        assert_eq!(kept_name(Path::new("clip"), 1), "clip");
        let scratch = Scratch::new("long");
        let file = scratch.0.join(&name);
        fs::write(&file, "long").unwrap();
        let trashed = trash(&file).unwrap().unwrap();
        assert_eq!(restore(&trashed), Ok(()));
        assert!(file.exists());
    }

    #[test]
    fn the_videos_folder_is_where_the_desktop_has_it() {
        let home = Path::new("/home/me");
        let list = "# comment\nXDG_DESKTOP_DIR=\"$HOME/Desktop\"\nXDG_VIDEOS_DIR=\"$HOME/Vidéos\"\n";
        assert_eq!(named_folder(list, "XDG_VIDEOS_DIR", home), Some("/home/me/Vidéos".into()));
        assert_eq!(named_folder("XDG_VIDEOS_DIR=\"/mnt/clips\"", "XDG_VIDEOS_DIR", home), Some("/mnt/clips".into()));
        assert_eq!(named_folder("XDG_VIDEOS_DIR=\"$HOME/\"", "XDG_VIDEOS_DIR", home), None, "turned off");
        assert_eq!(named_folder("", "XDG_VIDEOS_DIR", home), None);
    }
}
