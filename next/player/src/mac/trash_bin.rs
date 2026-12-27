use std::collections::HashMap;
use std::ffi::{CStr, CString, OsStr};
use std::fs::{self, File};
use std::io::{self, ErrorKind, Seek};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use objc2::rc::{autoreleasepool, Retained};
use objc2_app_kit::NSWorkspace;
use objc2_foundation::{
    NSDate, NSError, NSFeatureUnsupportedError, NSFileManager, NSFileNoSuchFileError, NSFileReadNoPermissionError, NSFileReadNoSuchFileError,
    NSFileWriteNoPermissionError, NSFileWriteOutOfSpaceError, NSFileWriteVolumeReadOnlyError, NSURLAddedToDirectoryDateKey, NSURL,
};

use crate::desktop::{may_touch, Closed, Made, NO_DRIVE};
use crate::folder::{in_bin, is_clip};
use crate::moving::{home, move_to, reason, whole};
use crate::settings;

#[derive(Clone, Debug)]
pub struct Trashed {
    /// Only its name in the Trash where nobody knows its folder.
    pub file: PathBuf,
    in_trash: PathBuf,
    still_open: Option<Arc<OpenFile>>,
    pub when: SystemTime,
    pub made: SystemTime,
    pub size: u64,
}

#[derive(Debug)]
struct OpenFile(File);

const MOST_OPEN_FILES: usize = 48;
static OPEN_FILES: AtomicUsize = AtomicUsize::new(0);

impl OpenFile {
    fn new(file: File) -> Option<OpenFile> {
        let still_open = OpenFile(file);
        (OPEN_FILES.fetch_add(1, Ordering::Relaxed) < MOST_OPEN_FILES).then_some(still_open)
    }

    fn bring_to(&self, to: &Path) -> io::Result<()> {
        match self.clone_to(to) {
            Err(why) if why.raw_os_error() == Some(libc::ENOTSUP) => self.copy_to(to),
            done => done,
        }
    }

    fn clone_to(&self, to: &Path) -> io::Result<()> {
        let to = CString::new(to.as_os_str().as_bytes())?;
        if unsafe { libc::fclonefileat(self.0.as_raw_fd(), libc::AT_FDCWD, to.as_ptr(), 0) } == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
    }

    fn copy_to(&self, to: &Path) -> io::Result<()> {
        whole(to, |half| {
            let mut file = &self.0;
            file.rewind()?;
            io::copy(&mut file, &mut File::create_new(half)?)?;
            file.metadata()
        })
    }
}

impl Drop for OpenFile {
    fn drop(&mut self) {
        OPEN_FILES.fetch_sub(1, Ordering::Relaxed);
    }
}

pub fn trash(file: &Path) -> Result<Option<Trashed>, String> {
    let file = std::path::absolute(file).map_err(|e| e.to_string())?;
    let meta = fs::symlink_metadata(&file).map_err(|e| reason(&e))?;
    if meta.is_dir() {
        return Err("Not A File".into());
    }
    if in_bin(&file) {
        return Err("Already Deleted".into());
    }
    let open = File::open(&file).ok();
    let in_trash = autoreleasepool(|_| {
        let from = NSURL::from_file_path(&file).ok_or("File Not Found")?;
        let mut to = None;
        NSFileManager::defaultManager().trashItemAtURL_resultingItemURL_error(&from, Some(&mut to)).map_err(|e| short_reason(&e))?;
        Ok::<_, String>(to.and_then(|to: Retained<NSURL>| to.to_file_path()))
    })?;
    let in_trash = in_trash.unwrap_or_default();
    let is_out_of_reach = File::open(&in_trash).is_err();
    let still_open = open.filter(|_| is_out_of_reach).and_then(OpenFile::new).map(Arc::new);
    let now = SystemTime::now();
    remember(&in_trash, &file, now);
    Ok(Some(Trashed { file, in_trash, still_open, when: now, made: meta.modified().unwrap_or(now), size: meta.len() }))
}

fn short_reason(error: &NSError) -> String {
    #[allow(non_upper_case_globals)]
    match error.code() {
        NSFileNoSuchFileError | NSFileReadNoSuchFileError => "File Not Found".into(),
        NSFileReadNoPermissionError | NSFileWriteNoPermissionError => "No Access".into(),
        NSFileWriteVolumeReadOnlyError => "Read-Only Drive".into(),
        NSFileWriteOutOfSpaceError => "Disk Full".into(),
        NSFeatureUnsupportedError => "No Trash On This Drive".into(),
        _ => error.localizedDescription().to_string(),
    }
}

impl Trashed {
    pub fn data(&self) -> &Path {
        &self.in_trash
    }

    pub fn is_there(&self) -> bool {
        self.still_open.is_some() || self.in_trash.exists()
    }

    /// Whether somebody else has taken it out of the Trash, or emptied that. One whose drive isn't there is in it still.
    pub fn is_gone(&self) -> bool {
        self.still_open.is_none() && !self.in_trash.try_exists().unwrap_or(true) && !self.is_away()
    }

    fn is_away(&self) -> bool {
        self.in_trash.starts_with("/Volumes") && !local_volumes().iter().any(|volume| self.in_trash.starts_with(volume))
    }

    /// Its folder may have to be made again.
    fn leave(&self, made: &mut Made) -> Result<(), String> {
        let folder = self.file.parent().map_or(Ok(()), |dir| made.folder(dir, reason));
        let left = folder.and_then(|()| match &self.still_open {
            Some(still_open) => still_open.bring_to(&self.file).map_err(|e| reason(&e)),
            None => move_to(&self.in_trash, &self.file),
        });
        left.map_err(|why| if self.still_open.is_none() && self.is_away() { NO_DRIVE.into() } else { why })
    }

    /// Of one that is still open only a copy has left, and nobody can tell whether the Trash still has the file itself.
    fn go_back(&self) {
        let _ = match &self.still_open {
            Some(_) => trash(&self.file).map(drop),
            None => move_to(&self.file, &self.in_trash).map(|()| remember(&self.in_trash, &self.file, SystemTime::now())),
        };
    }

    #[cfg(test)]
    pub fn at(file: &Path, in_trash: &Path) -> Trashed {
        let (when, made) = (SystemTime::UNIX_EPOCH, SystemTime::UNIX_EPOCH);
        Trashed { file: file.to_path_buf(), in_trash: in_trash.to_path_buf(), still_open: None, when, made, size: 0 }
    }
}

pub fn restore(trashed: &Trashed) -> Result<(), String> {
    restore_all(std::slice::from_ref(trashed))
}

/// All of them or none.
pub fn restore_all(all: &[Trashed]) -> Result<(), String> {
    if !all.iter().all(|trashed| trashed.file.is_absolute()) {
        return Err("Folder Unknown".into());
    }
    let mut made = Made::default();
    for (i, trashed) in all.iter().enumerate() {
        if let Err(why) = trashed.leave(&mut made) {
            all[..i].iter().for_each(Trashed::go_back);
            made.take_back();
            return Err(why);
        }
    }
    Ok(())
}

/// Where clips were that this player has moved to the Trash: a line each, the last one first. What it is called there, where it was, and
/// when that was, in seconds since 1970, with tabs between them. The first lines ever written don't say when.
const REMEMBERED: &str = "recycled.txt";
const MOST_REMEMBERED: usize = 1000;
static WRITING: Mutex<()> = Mutex::new(());

#[derive(Clone, Debug, PartialEq)]
struct Origin {
    was: PathBuf,
    when: Option<SystemTime>,
}

impl Origin {
    /// Whether it is about the file that lies there since `moved`. Another one that came later may have got the same name, once the
    /// first was gone.
    fn is_of(&self, moved: Option<SystemTime>) -> bool {
        /// full seconds are written down, and some disks count in twos
        const ABOUT: Duration = Duration::from_secs(2);
        self.when.zip(moved).is_none_or(|(when, moved)| moved <= when + ABOUT)
    }
}

/// Of several lines about the same name the last one counts, which comes first.
fn read_remembered(text: &str) -> HashMap<PathBuf, Origin> {
    let mut origins = HashMap::new();
    for line in text.lines() {
        let mut parts = line.split('\t');
        let (Some(there), Some(was)) = (parts.next(), parts.next().map(PathBuf::from).filter(|was| was.is_absolute())) else { continue };
        let when = parts.next().and_then(|when| UNIX_EPOCH.checked_add(Duration::from_secs(when.parse().ok()?)));
        origins.entry(there.into()).or_insert(Origin { was, when });
    }
    origins
}

/// The same text with another line, and without what it said about that name before. None: such a path can't be written in a line.
fn with_line(before: &str, there: &Path, was: &Path, when: SystemTime) -> Option<String> {
    let there = there.display().to_string();
    let line = format!("{there}\t{}\t{}", was.display(), when.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs());
    let others = before.lines().filter(|line| line.split('\t').next() != Some(&there));
    let text = std::iter::once(line.as_str()).chain(others).take(MOST_REMEMBERED).map(|line| format!("{line}\n")).collect();
    (line.matches(char::is_control).count() == 2).then_some(text)
}

fn remembered() -> HashMap<PathBuf, Origin> {
    let text = settings::folder().and_then(|dir| settings::read(&dir.join(REMEMBERED)).ok().flatten());
    text.map(|text| read_remembered(&text)).unwrap_or_default()
}

fn remember(there: &Path, was: &Path, when: SystemTime) {
    let Some(file) = settings::folder().map(|dir| dir.join(REMEMBERED)).filter(|_| there.is_absolute() && !cfg!(test)) else { return };
    let _writing = WRITING.lock().unwrap_or_else(PoisonError::into_inner);
    let Ok(before) = settings::read(&file) else { return };
    if let Some(text) = with_line(&before.unwrap_or_default(), there, was, when) {
        let _ = settings::replace(&file, &text);
    }
}

fn moved_there(file: &Path) -> Option<SystemTime> {
    autoreleasepool(|_| {
        let mut value = None;
        unsafe { NSURL::from_file_path(file)?.getResourceValue_forKey_error(&mut value, NSURLAddedToDirectoryDateKey) }.ok()?;
        let since = value?.downcast::<NSDate>().ok()?.timeIntervalSince1970();
        Duration::try_from_secs_f64(since).ok().map(|since| SystemTime::UNIX_EPOCH + since)
    })
}

fn local_volumes() -> Vec<PathBuf> {
    let count = unsafe { libc::getfsstat(std::ptr::null_mut(), 0, libc::MNT_NOWAIT) }.max(0) as usize;
    let mut list: Vec<libc::statfs> = Vec::with_capacity(count + 8);
    unsafe {
        let written = libc::getfsstat(list.as_mut_ptr(), (list.capacity() * size_of::<libc::statfs>()) as i32, libc::MNT_NOWAIT);
        list.set_len((written.max(0) as usize).min(list.capacity()));
    }
    let is_local = |volume: &&libc::statfs| volume.f_flags & libc::MNT_LOCAL as u32 != 0;
    let path = |volume: &libc::statfs| PathBuf::from(OsStr::from_bytes(unsafe { CStr::from_ptr(volume.f_mntonname.as_ptr()) }.to_bytes()));
    list.iter().filter(is_local).map(path).filter(|path| path.starts_with("/Volumes")).collect()
}

/// The Trash at home, which may be a link, and the user's own of every other disk, where one could lead to files that nobody has deleted.
fn trashes() -> Vec<PathBuf> {
    let user = unsafe { libc::getuid() }.to_string();
    let is_real = |dir: &Path| fs::symlink_metadata(dir).is_ok_and(|meta| meta.is_dir());
    let others = local_volumes().into_iter().map(|disk| disk.join(".Trashes").join(&user)).filter(|trash| trash.ancestors().take(2).all(is_real));
    home().map(|home| home.join(".Trash")).into_iter().chain(others).collect()
}

/// Whether it lies in the Trash itself, and not in a folder there: that was deleted as a whole.
fn is_in_trash(file: &Path) -> bool {
    let is_own = |trash: &Path| trashes().iter().any(|own| own == trash) || cfg!(test) && trash.ends_with(".Trash");
    in_bin(file) && file.parent().is_some_and(is_own)
}

fn look_at(in_trash: &Path, origins: &HashMap<PathBuf, Origin>) -> Option<Trashed> {
    let meta = fs::symlink_metadata(in_trash).ok().filter(fs::Metadata::is_file)?;
    let moved = moved_there(in_trash);
    let was = origins.get(in_trash).filter(|origin| origin.is_of(moved)).map(|origin| origin.was.clone());
    let file = was.or_else(|| in_trash.file_name().map(PathBuf::from)).filter(|file| !in_bin(file) && may_touch(file) && is_clip(file, in_trash))?;
    let made = meta.modified().ok()?;
    Some(Trashed { file, in_trash: in_trash.to_path_buf(), still_open: None, when: moved.unwrap_or(made), made, size: meta.len() })
}

fn videos_in(trash: &Path, origins: &HashMap<PathBuf, Origin>) -> Result<Vec<Trashed>, Closed> {
    match fs::read_dir(trash) {
        Ok(read) => Ok(read.flatten().filter_map(|e| look_at(&e.path(), origins)).collect()),
        Err(why) if why.kind() == ErrorKind::NotFound => Ok(Vec::new()),
        Err(_) => Err(Closed),
    }
}

/// macOS doesn't let a program look into the Trash that hasn't been given Full Disk Access. Whoever may look into this one may look into
/// those of other disks as well, and isn't asked about each of them.
pub fn list() -> Result<Vec<Trashed>, Closed> {
    if cfg!(feature = "robot") && std::env::var_os("MVP_BIN").is_none() {
        return Ok(Vec::new());
    }
    let origins = remembered();
    let own = home().ok_or(Closed)?.join(".Trash");
    let mut found = videos_in(&own, &origins)?;
    for trash in trashes().into_iter().filter(|trash| *trash != own) {
        found.extend(videos_in(&trash, &origins).unwrap_or_default());
    }
    found.sort_by_key(|trashed| std::cmp::Reverse(trashed.when));
    Ok(found)
}

pub fn find(in_trash: &Path) -> Option<Trashed> {
    is_in_trash(in_trash).then(|| look_at(in_trash, &remembered())).flatten()
}

/// Deletes this very file for good, and not another one that has its name in the Trash since.
pub fn purge(trashed: &Trashed) -> Result<(), String> {
    let Trashed { file, in_trash, .. } = trashed;
    if trashed.is_away() {
        return Err(NO_DRIVE.into());
    }
    match fs::symlink_metadata(in_trash) {
        Err(why) if why.kind() == ErrorKind::NotFound => return Ok(()),
        Ok(meta) if meta.is_file() && (meta.len(), meta.modified().ok()) == (trashed.size, Some(trashed.made)) && is_in_trash(in_trash) && may_touch(file) && is_clip(file, in_trash) => {}
        _ => return Err("File Not Found".into()),
    }
    fs::remove_file(in_trash).map_err(|e| reason(&e))
}

/// In Finder, where the player may not look into it.
pub fn open_bin() {
    if let Some(trash) = home().and_then(|home| NSURL::from_file_path(home.join(".Trash"))) {
        NSWorkspace::sharedWorkspace().openURL(&trash);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::moving::tests::{other_disk, Scratch};
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn a_deleted_file_comes_back_as_it_was() {
        let scratch = Scratch::new("undo");
        let file = scratch.file("first");
        let written = file.metadata().unwrap().modified().unwrap();
        let trashed = trash(&file).unwrap().unwrap();
        assert!(!file.exists());

        fs::write(&file, "second").unwrap();
        assert_eq!(restore(&trashed), Err("File Name Taken".into()));
        assert_eq!(fs::read_to_string(&file).unwrap(), "second");

        fs::remove_dir_all(&scratch.0).unwrap();
        assert_eq!(restore(&trashed), Ok(()));
        assert_eq!(fs::read_to_string(&file).unwrap(), "first");
        assert_eq!(file.metadata().unwrap().modified().unwrap(), written);
        if trashed.still_open.is_none() {
            assert!(!trashed.in_trash.exists(), "nothing of it stays in the trash");
            fs::remove_file(&file).unwrap();
            assert_eq!(restore(&trashed), Err("File Not Found".into()));
        }
    }

    #[test]
    fn of_two_files_with_the_same_name_the_right_one_comes_back() {
        let scratch = Scratch::new("twice");
        let [first, second] = ["first", "second"].map(|content| trash(&scratch.file(content)).unwrap().unwrap());
        assert_eq!(first.file, second.file);
        assert_ne!(first.in_trash, second.in_trash);
        assert_eq!(restore(&first), Ok(()));
        assert_eq!(fs::read_to_string(&first.file).unwrap(), "first");
        assert_eq!(restore(&second), Err("File Name Taken".into()));
        fs::remove_file(&first.file).unwrap();
        assert_eq!(restore(&second), Ok(()));
        assert_eq!(fs::read_to_string(&second.file).unwrap(), "second");
    }

    #[test]
    fn a_file_out_of_reach_comes_back_through_what_was_kept_open() {
        let scratch = Scratch::new("held");
        let file = scratch.file("first");
        let written = file.metadata().unwrap().modified().unwrap();
        let still_open = OpenFile::new(File::open(&file).unwrap()).unwrap();
        let gone = scratch.0.join("gone.mp4");
        fs::rename(&file, &gone).unwrap();
        let trashed = Trashed { still_open: Some(Arc::new(still_open)), ..Trashed::at(&file, Path::new("/nowhere")) };
        fs::write(&file, "second").unwrap();
        assert_eq!(restore(&trashed), Err("File Name Taken".into()));
        fs::remove_file(&file).unwrap();
        assert_eq!(restore(&trashed), Ok(()));
        let is_back = || assert_eq!((fs::read_to_string(&file).unwrap(), file.metadata().unwrap().modified().unwrap()), ("first".into(), written));
        is_back();

        let still_open = trashed.still_open.unwrap();
        assert_eq!(still_open.copy_to(&file).unwrap_err().raw_os_error(), Some(libc::EEXIST));
        assert_eq!(fs::read_dir(&scratch.0).unwrap().count(), 2, "no half copies");
        fs::remove_file(&file).unwrap();
        still_open.copy_to(&file).unwrap();
        is_back();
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
    fn only_whole_lines_say_where_a_clip_was() {
        let text = "/Users/me/.Trash/a.mp4\t/Users/me/Movies/a.mp4\n/Users/me/.Trash/b.mp4\n/Users/me/.Trash/c.mp4\tc.mp4\n\n";
        let known = Origin { was: "/Users/me/Movies/a.mp4".into(), when: None };
        assert_eq!(read_remembered(text).into_iter().collect::<Vec<_>>(), [("/Users/me/.Trash/a.mp4".into(), known)]);
    }

    #[test]
    fn the_last_line_about_a_name_counts() {
        let (there, at) = (Path::new("/Users/me/.Trash/a.mp4"), |seconds| UNIX_EPOCH + Duration::from_secs(seconds));
        // as it was written before lines said when, and one that somebody has broken
        let old = "/Users/me/.Trash/a.mp4\t/Users/me/New/a.mp4\n/Users/me/.Trash/a.mp4\t/Users/me/Old/a.mp4\n/Users/me/.Trash/b.mp4\t/Users/me/b.mp4\tsoon\n";
        let read = |text: &str, there: &Path| read_remembered(text).get(there).map(|origin| (origin.was.display().to_string(), origin.when));
        assert_eq!(read(old, there), Some(("/Users/me/New/a.mp4".into(), None)));
        let text = with_line(old, there, Path::new("/Users/me/Newest/a.mp4"), at(1_766_707_200) + Duration::from_millis(900)).unwrap();
        assert_eq!(text, "/Users/me/.Trash/a.mp4\t/Users/me/Newest/a.mp4\t1766707200\n/Users/me/.Trash/b.mp4\t/Users/me/b.mp4\tsoon\n");
        assert_eq!(read(&text, there), Some(("/Users/me/Newest/a.mp4".into(), Some(at(1_766_707_200)))));
        assert_eq!(read(&text, Path::new("/Users/me/.Trash/b.mp4")), Some(("/Users/me/b.mp4".into(), None)));
        assert_eq!(with_line("", there, Path::new("/Users/me/a\tb.mp4"), at(0)), None);
    }

    #[test]
    fn a_file_that_got_the_name_later_was_somewhere_else() {
        let at = |millis| Some(UNIX_EPOCH + Duration::from_millis(millis));
        let origin = |when| Origin { was: "/Users/me/Movies/a.mp4".into(), when };
        assert!(origin(at(5000)).is_of(at(4990)) && origin(at(5000)).is_of(at(5900)), "a moment before, in full seconds");
        assert!(!origin(at(5000)).is_of(at(7001)));
        // nobody can tell
        assert!(origin(None).is_of(at(7001)) && origin(at(5000)).is_of(None));
    }

    #[test]
    fn what_lies_in_the_trash_is_known_by_what_was_written_down() {
        let scratch = Scratch::new("listed");
        let trash = scratch.0.join(".Trash");
        fs::create_dir_all(trash.join("folder.mp4")).unwrap();
        for name in ["a 2.mp4", "b.mp4", "c.txt"] {
            fs::write(trash.join(name), name).unwrap();
        }
        let known = scratch.0.join("a.mp4");
        let origins = |when| HashMap::from([(trash.join("a 2.mp4"), Origin { was: known.clone(), when })]);
        let found = videos_in(&trash, &origins(Some(SystemTime::now()))).unwrap();
        // nobody knows where the other one is from, so this could be anybody's
        assert_eq!(found.iter().map(|t| (&t.file, t.size)).collect::<Vec<_>>(), [(&known, 7)]);
        assert!(found[0].when.elapsed().is_ok_and(|ago| ago < Duration::from_secs(60)));
        // nor where one is from that has got the name since
        if moved_there(&trash.join("a 2.mp4")).is_some() {
            assert_eq!(videos_in(&trash, &origins(Some(UNIX_EPOCH))).unwrap().len(), 0);
        }

        let other = Trashed { size: 8, ..found[0].clone() };
        assert_eq!(purge(&other), Err("File Not Found".into()));
        assert_eq!((purge(&found[0]), purge(&found[0])), (Ok(()), Ok(())));
        assert!(!trash.join("a 2.mp4").exists() && trash.join("b.mp4").exists());

        assert_eq!(videos_in(&scratch.0.join("nowhere"), &HashMap::new()).unwrap().len(), 0);
        fs::set_permissions(&trash, fs::Permissions::from_mode(0o000)).unwrap();
        let closed = videos_in(&trash, &HashMap::new()).unwrap_err();
        fs::set_permissions(&trash, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(closed, Closed);
    }

    #[test]
    fn what_only_ends_like_a_video_or_lies_deeper_is_no_clip() {
        let scratch = Scratch::new("source");
        let trash = scratch.0.join(".Trash");
        fs::create_dir_all(trash.join("folder")).unwrap();
        let mut was = HashMap::new();
        for name in ["index.ts", "logo.gif", "folder/a.mp4", "b.mp4"] {
            fs::write(trash.join(name), "export const answer = 42;\n").unwrap();
            was.insert(trash.join(name), Origin { was: scratch.0.join(name), when: Some(SystemTime::now()) });
        }
        let found = videos_in(&trash, &was).unwrap();
        assert_eq!(found.iter().map(|t| t.file.clone()).collect::<Vec<_>>(), [scratch.0.join("b.mp4")]);
        for name in ["index.ts", "logo.gif", "folder/a.mp4"] {
            let (data, meta) = (trash.join(name), trash.join(name).metadata().unwrap());
            let trashed = Trashed { made: meta.modified().unwrap(), size: meta.len(), ..Trashed::at(&scratch.0.join(name), &data) };
            assert_eq!((purge(&trashed), data.exists()), (Err("File Not Found".into()), true), "{name}");
        }
    }

    #[test]
    fn a_disk_that_is_gone_has_deleted_nothing() {
        let trashed = Trashed::at(Path::new("/Volumes/nowhere/a.mp4"), Path::new("/Volumes/nowhere/.Trashes/501/a.mp4"));
        assert_eq!((purge(&trashed), trashed.is_gone()), (Err(NO_DRIVE.into()), false));
    }

    #[test]
    fn a_clip_from_an_unknown_folder_stays() {
        assert_eq!(restore(&Trashed::at(Path::new("a.mp4"), Path::new("/nowhere/a.mp4"))), Err("Folder Unknown".into()));
    }

    #[test]
    fn a_file_on_another_disk_goes_to_the_trash_there() {
        let Some(disk) = other_disk() else { return };
        let scratch = Scratch::on(&disk, "far");
        let file = scratch.file("far");
        let trashed = trash(&file).unwrap().unwrap();
        assert!(trashed.in_trash.starts_with(&disk), "{:?}", trashed.in_trash);
        assert_eq!(restore(&trashed), Ok(()));
        assert_eq!(fs::read_to_string(&file).unwrap(), "far");
    }

    #[test]
    fn a_file_that_cannot_go_says_why() {
        let scratch = Scratch::new("why");
        assert_eq!(trash(&scratch.0.join("gone.mp4")).unwrap_err(), "File Not Found");
        assert_eq!(trash(&scratch.0).unwrap_err(), "Not A File");
        let file = scratch.file("kept");
        fs::set_permissions(&scratch.0, fs::Permissions::from_mode(0o500)).unwrap();
        let answer = trash(&file);
        fs::set_permissions(&scratch.0, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(answer.unwrap_err(), "No Access");
        assert!(file.exists());
    }
}
