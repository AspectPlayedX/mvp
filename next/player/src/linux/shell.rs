//! What the player asks of the desktop: files and pictures on the clipboard, files in the trash and out of it again, the file
//! manager, and links. Any of it may have to wait for a disk or for another program, so call what returns something from a
//! thread of its own, see `on_thread`. The rest sees to that itself.

use std::ffi::{OsStr, OsString};
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{self, ErrorKind, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, PoisonError};
use std::thread;
use std::time::SystemTime;

use eframe::egui::ColorImage;

use crate::clock;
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

impl Trashed {
    /// Whether the trash still has it.
    pub fn is_there(&self) -> bool {
        self.data.exists()
    }

    /// Out of the trash, which keeps its note about the file.
    fn leave(&self) -> Result<(), String> {
        let _ = self.file.parent().map(fs::create_dir_all);
        move_to(&self.data, &self.file)
    }

    /// And in again, under the same note.
    fn go_back(&self) {
        let _ = move_to(&self.file, &self.data);
    }

    #[cfg(test)]
    pub fn at(file: &Path, data: &Path) -> Trashed {
        Trashed { file: file.to_path_buf(), data: data.to_path_buf() }
    }
}

/// Puts a file back from the trash, but never over another one that has its name by now.
pub fn restore(trashed: &Trashed) -> Result<(), String> {
    restore_all(std::slice::from_ref(trashed))
}

/// The same for several: all of them or none.
pub fn restore_all(all: &[Trashed]) -> Result<(), String> {
    for (i, trashed) in all.iter().enumerate() {
        trashed.leave().inspect_err(|_| all[..i].iter().for_each(Trashed::go_back))?;
    }
    for note in all.iter().filter_map(|trashed| note_about(&trashed.data)) {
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
