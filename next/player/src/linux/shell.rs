//! What the player asks of the desktop: files and pictures on the clipboard, files in the trash and out of it again, the file
//! manager, and links. Any of it may have to wait for a disk or for another program, so call what returns something from a
//! thread of its own, see `on_thread`. The rest sees to that itself.

use std::ffi::{CString, OsStr, OsString};
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, ErrorKind, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Mutex, PoisonError};
use std::thread;
use std::time::SystemTime;

use eframe::egui::{ColorImage, Context};

use crate::clock;

/// What the place for deleted files is called here, and what is written on the way there.
pub const BIN: &str = "Trash";
pub const RECYCLE: &str = "Trash";
pub const NOT_RECYCLED: &str = "Not Moved To Trash";

/// The file that tells the desktop about the player, see scripts/install.sh.
const ENTRY: &str = "mvp.desktop";
/// What it can be the default for.
const TYPES: [&str; 14] = [
    "video/mp4", "video/x-matroska", "video/quicktime", "video/x-msvideo", "video/vnd.avi", "video/webm", "video/x-m4v", "video/x-ms-wmv", "video/x-flv", "video/mpeg",
    "video/mp2t", "video/3gpp", "video/ogg", "video/x-ogm+ogg",
];

/// Does `work` on a thread of its own. The frame after it is done finds the answer in the receiver.
pub fn on_thread<T: Send + 'static>(ctx: &Context, work: impl FnOnce() -> T + Send + 'static) -> Receiver<T> {
    let (tx, answer) = channel();
    let ctx = ctx.clone();
    // without a thread the receiver is cut off, just as when `work` breaks
    let _ = thread::Builder::new().spawn(move || {
        let _ = tx.send(work());
        ctx.request_repaint();
    });
    answer
}

pub fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from).filter(|home| home.is_absolute())
}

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

/// Another name in the same folder. Never takes the place of what has that name already.
pub fn rename(old: &Path, new: &Path) -> Result<(), String> {
    rename_only(old, new).map_err(|e| why(&e))
}

fn rename_only(old: &Path, new: &Path) -> io::Result<()> {
    let text = |path: &Path| CString::new(path.as_os_str().as_bytes()).map_err(|_| io::Error::from(ErrorKind::InvalidInput));
    let (from, to) = (text(old)?, text(new)?);
    // SAFETY: both end with a zero and outlive the call
    if unsafe { libc::renameat2(libc::AT_FDCWD, from.as_ptr(), libc::AT_FDCWD, to.as_ptr(), libc::RENAME_NOREPLACE) } == 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    match error.raw_os_error() {
        // the same file under its own name, on a disk that takes capitals for small letters
        Some(libc::EEXIST) if is_same(old, new) && lower(old) == lower(new) => fs::rename(old, new),
        // a disk that can't look and rename in one step
        Some(libc::EINVAL | libc::ENOSYS | libc::EOPNOTSUPP) if fs::symlink_metadata(new).is_err() => fs::rename(old, new),
        Some(libc::EINVAL | libc::ENOSYS | libc::EOPNOTSUPP) => Err(io::Error::from_raw_os_error(libc::EEXIST)),
        _ => Err(error),
    }
}

fn lower(path: &Path) -> String {
    path.to_string_lossy().to_lowercase()
}

fn is_same(a: &Path, b: &Path) -> bool {
    let id = |path: &Path| fs::symlink_metadata(path).ok().map(|m| (m.dev(), m.ino()));
    id(a).is_some() && id(a) == id(b)
}

/// In few words.
pub fn why(error: &io::Error) -> String {
    match error.raw_os_error() {
        Some(libc::EBUSY | libc::ETXTBSY) => "The File Is In Use".into(),
        Some(libc::EACCES | libc::EPERM) => "No Access".into(),
        Some(libc::EROFS) => "Read-Only Drive".into(),
        Some(libc::ENOSPC | libc::EDQUOT) => "Disk Full".into(),
        Some(libc::EEXIST | libc::ENOTEMPTY) => "The Name Is Taken".into(),
        Some(libc::ENAMETOOLONG) => "Name Too Long".into(),
        _ => error.to_string(),
    }
}

/// The same for a file that was to go somewhere else.
fn reason(error: &io::Error) -> String {
    match error.raw_os_error() {
        Some(libc::EACCES | libc::EPERM) => "Access Denied".into(),
        Some(libc::EEXIST | libc::ENOTEMPTY) => "File Name Taken".into(),
        Some(libc::ENOENT | libc::ENOTDIR) => "File Not Found".into(),
        Some(libc::EBUSY | libc::ETXTBSY) => "File In Use".into(),
        _ => why(error),
    }
}

/// Moves a file into a folder, which may be on another disk. A number is added to its name where that is taken. Returns where it is
/// from then on.
pub fn move_into(file: &Path, dir: &Path) -> Result<PathBuf, String> {
    let to = recoder::unique_path(dir.join(file.file_name().ok_or("Not A File")?));
    move_to(file, &to).map(|()| to)
}

/// Here a file can be moved at any time: whoever has it open keeps it.
pub fn is_free(_file: &Path) -> bool {
    true
}

/// Never over another file. On another disk it is whole before it gets its name, and only then does the original go.
pub fn move_to(from: &Path, to: &Path) -> Result<(), String> {
    if bring_to(from, to)? {
        // both are there, which is better than neither
        return fs::remove_file(from).map_err(|_| "Copied, Original Kept".into());
    }
    Ok(())
}

/// The same, but on another disk the original stays. Returns whether it did.
pub fn bring_to(from: &Path, to: &Path) -> Result<bool, String> {
    let Err(why) = rename_only(from, to) else { return Ok(false) };
    if why.raw_os_error() != Some(libc::EXDEV) {
        return Err(reason(&why));
    }
    // the dot in front keeps the player from offering it meanwhile
    let half = to.with_file_name(half_name(to.file_name().unwrap_or_default()));
    let copied = fs::copy(from, &half).and_then(|_| {
        let times = fs::FileTimes::new().set_modified(fs::metadata(from)?.modified()?);
        // a copy of a file that can only be read can only be read as well, but whoever owns it may still date it
        let copy = File::open(&half)?;
        copy.set_times(times).and_then(|()| copy.sync_all())
    });
    if let Err(why) = copied.and_then(|()| rename_only(&half, to)) {
        let _ = fs::remove_file(&half);
        return Err(reason(&why));
    }
    Ok(true)
}

/// Not longer than names can be, whatever the file's own is.
fn half_name(name: &OsStr) -> OsString {
    let mut half = b".".to_vec();
    half.extend(name.as_bytes().iter().take(200));
    half.extend(format!(".{}.moving", std::process::id()).into_bytes());
    OsString::from_vec(half)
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
    let own = own_folder("XDG_DATA_HOME", ".local/share").map(|dir| dir.join("Trash"));
    let failed = match own.as_ref().map(|bin| put_in(bin, &file, file.as_os_str())) {
        Some(Ok(data)) => return Ok(Some(Trashed { file, data })),
        Some(Err(e)) if e.raw_os_error() != Some(libc::EXDEV) => return Err(reason(&e)),
        _ => "No Trash On This Drive",
    };
    // the folder may be reached by another way than its disk
    let real = file.parent().and_then(|dir| dir.canonicalize().ok()).zip(file.file_name()).map_or(file.clone(), |(dir, name)| dir.join(name));
    let Some(top) = top_of(&real, meta.dev()) else { return Err(failed.into()) };
    let within = real.strip_prefix(&top).unwrap_or(&real).as_os_str().to_owned();
    let data = trash_on(&top).and_then(|bin| put_in(&bin, &file, &within)).map_err(|_| failed)?;
    Ok(Some(Trashed { file, data }))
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

/// Into this trash: first the note that says where the file was, which takes the name for it, then the file.
fn put_in(bin: &Path, file: &Path, was: &OsStr) -> io::Result<PathBuf> {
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
    let at = clock::local(SystemTime::now());
    let date = format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}", at.tm_year + 1900, at.tm_mon + 1, at.tm_mday, at.tm_hour, at.tm_min, at.tm_sec);
    let text = format!("[Trash Info]\nPath={}\nDeletionDate={date}\n", escaped(was));
    let done = written.write_all(text.as_bytes()).and_then(|()| rename_only(file, &data));
    if let Err(e) = done {
        let _ = fs::remove_file(&note);
        return Err(e);
    }
    Ok(data)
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

/// Puts a file back from the trash, but never over another one that has its name by now.
pub fn restore(trashed: &Trashed) -> Result<(), String> {
    let Trashed { file, data } = trashed;
    if let Some(folder) = file.parent() {
        let _ = fs::create_dir_all(folder);
    }
    move_to(data, file)?;
    if let Some(note) = note_about(data) {
        let _ = fs::remove_file(note);
    }
    Ok(())
}

fn note_about(data: &Path) -> Option<PathBuf> {
    Some(data.parent()?.parent()?.join("info").join(with_end(data.file_name()?, ".trashinfo")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::time::Duration;

    #[test]
    fn the_installer_registers_every_type_the_player_becomes_the_default_for() {
        let installer = include_str!("../../../scripts/install.sh");
        assert!(installer.contains(&format!("types='{};'", TYPES.join(";"))));
        assert!(installer.contains(&format!("applications/{ENTRY}")));
    }

    /// A folder of our own, gone at the end of the test.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(test: &str) -> Scratch {
            Scratch::on(&std::env::temp_dir(), test)
        }

        fn on(disk: &Path, test: &str) -> Scratch {
            let folder = disk.join(format!("mvp {test} {}", std::process::id()));
            fs::create_dir_all(&folder).unwrap();
            Scratch(folder)
        }

        fn file(&self, content: &str) -> PathBuf {
            let file = self.0.join("Clip #1 日本.mp4");
            fs::write(&file, content).unwrap();
            file
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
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

    /// Memory that looks like a disk of its own, there on every Linux.
    fn other_disk() -> Option<&'static Path> {
        let disk = |path: &Path| path.metadata().ok().map(|m| m.dev());
        let there = Path::new("/dev/shm");
        (disk(there).is_some() && disk(there) != disk(&home()?)).then_some(there)
    }

    #[test]
    fn a_file_on_another_disk_goes_to_the_trash_there() {
        let Some(disk) = other_disk() else { return };
        let scratch = Scratch::on(disk, "far");
        let file = scratch.file("far");
        let trashed = trash(&file).unwrap().unwrap();
        assert!(trashed.data.starts_with(disk), "{:?}", trashed.data);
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
    fn a_clip_that_is_moved_never_takes_the_place_of_another() {
        let scratch = Scratch::new("move");
        let elsewhere = other_disk().map(|disk| Scratch::on(disk, "move"));
        for dir in [Some(scratch.0.join("Best")), elsewhere.as_ref().map(|s| s.0.clone())].into_iter().flatten() {
            let file = scratch.file("first");
            fs::create_dir_all(&dir).unwrap();
            let written = file.metadata().unwrap().modified().unwrap();
            let there = move_into(&file, &dir).unwrap();
            assert_eq!((there.clone(), file.exists()), (dir.join(file.file_name().unwrap()), false));
            assert_eq!(there.metadata().unwrap().modified().unwrap(), written);
            // another one of that name gets a number
            let second = scratch.file("second");
            let numbered = move_into(&second, &dir).unwrap();
            assert_ne!(numbered, there);
            assert_eq!([&there, &numbered].map(|file| fs::read_to_string(file).unwrap()), ["first", "second"]);
            // and back, as long as nobody has taken the place
            assert_eq!(move_to(&there, &file), Ok(()));
            assert_eq!(move_to(&numbered, &file), Err("File Name Taken".into()));
            assert_eq!(fs::read_to_string(&file).unwrap(), "first");
            assert_eq!(move_into(&scratch.0.join("gone.mp4"), &dir), Err("File Not Found".into()));
            assert_eq!(fs::read_dir(&dir).unwrap().count(), 1, "no half copies");
        }
    }

    #[test]
    fn a_new_name_never_takes_the_place_of_another() {
        let scratch = Scratch::new("rename");
        let file = scratch.file("first");
        let (small, other) = (scratch.0.join("clip #1 日本.mp4"), scratch.0.join("other.mp4"));
        fs::write(&other, "other").unwrap();
        assert_eq!(rename(&file, &other), Err("The Name Is Taken".into()));
        assert_eq!(rename(&file, &small), Ok(()));
        assert_eq!(fs::read_to_string(&small).unwrap(), "first");
        assert_eq!(fs::read_to_string(&other).unwrap(), "other");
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

    #[test]
    fn work_elsewhere_answers_and_wakes_the_interface() {
        let ctx = Context::default();
        let (woke, woken) = channel();
        ctx.set_request_repaint_callback(move |_| woke.send(()).unwrap());
        assert_eq!(on_thread(&ctx, || 7).recv(), Ok(7));
        assert_eq!(woken.recv_timeout(Duration::from_secs(60)), Ok(()));
    }
}
