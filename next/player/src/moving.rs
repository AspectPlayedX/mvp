//! Files on their way to another name or another folder, and work that has to wait for them: what Linux and the Mac do alike,
//! for their `shell`.

use std::ffi::{CString, OsStr, OsString};
use std::fs::{self, File};
use std::io::{self, ErrorKind};
#[cfg(target_os = "macos")]
use std::os::darwin::fs::FileTimesExt;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver};
use std::thread;

use eframe::egui::Context;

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

/// The other player may have another working folder, so files go by their full path. Anything else (a link) goes as is.
pub fn full_path(file: &Path) -> PathBuf {
    if file.exists() {
        std::path::absolute(file).unwrap_or_else(|_| file.to_path_buf())
    } else {
        file.to_path_buf()
    }
}

/// Another name in the same folder. Never takes the place of what has that name already.
pub fn rename(old: &Path, new: &Path) -> Result<(), String> {
    rename_only(old, new).map_err(|e| why(&e))
}

pub fn rename_only(old: &Path, new: &Path) -> io::Result<()> {
    let text = |path: &Path| CString::new(path.as_os_str().as_bytes()).map_err(|_| io::Error::from(ErrorKind::InvalidInput));
    let (from, to) = (text(old)?, text(new)?);
    // SAFETY: both end with a zero and outlive the call
    #[cfg(target_os = "linux")]
    let done = unsafe { libc::renameat2(libc::AT_FDCWD, from.as_ptr(), libc::AT_FDCWD, to.as_ptr(), libc::RENAME_NOREPLACE) };
    #[cfg(target_os = "macos")]
    let done = unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_EXCL) };
    if done == 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    match error.raw_os_error() {
        // the same file under its own name, on a disk that takes capitals for small letters
        Some(libc::EEXIST) if is_same(old, new) && lower(old) == lower(new) => fs::rename(old, new),
        // a disk that can't look and rename in one step
        Some(libc::EINVAL | libc::ENOSYS | NOT_HERE) if fs::symlink_metadata(new).is_err() => fs::rename(old, new),
        Some(libc::EINVAL | libc::ENOSYS | NOT_HERE) => Err(io::Error::from_raw_os_error(libc::EEXIST)),
        _ => Err(error),
    }
}

/// What a disk says to something it can't do: elsewhere one number has both names.
const NOT_HERE: i32 = if cfg!(target_os = "macos") { libc::ENOTSUP } else { libc::EOPNOTSUPP };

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
pub fn reason(error: &io::Error) -> String {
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
    whole(to, |half| fs::copy(from, half).and_then(|_| fs::metadata(from))).map_err(|why| reason(&why))?;
    Ok(true)
}

/// Has `copy` make a file under another name, and tell what it is a copy of. It gets its own name once it is whole and dated as that
/// one, or else it goes again.
pub fn whole(to: &Path, copy: impl FnOnce(&Path) -> io::Result<fs::Metadata>) -> io::Result<()> {
    // the dot in front keeps the player from offering it meanwhile
    let half = to.with_file_name(half_name(to.file_name().unwrap_or_default()));
    let copied = copy(&half).and_then(|was| {
        let times = fs::FileTimes::new().set_modified(was.modified()?);
        #[cfg(target_os = "macos")]
        let times = was.created().map_or(times, |at| times.set_created(at));
        // a copy of a file that can only be read can only be read as well, but whoever owns it may still date it
        let copy = File::open(&half)?;
        copy.set_times(times).and_then(|()| copy.sync_all())
    });
    copied.and_then(|()| rename_only(&half, to)).inspect_err(|_| _ = fs::remove_file(&half))
}

/// Not longer than names can be, whatever the file's own is.
fn half_name(name: &OsStr) -> OsString {
    let mut half = b".".to_vec();
    half.extend(name.as_bytes().iter().take(200));
    half.extend(format!(".{}.moving", std::process::id()).into_bytes());
    OsString::from_vec(half)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::time::Duration;

    /// A folder of our own, gone at the end of the test.
    pub(crate) struct Scratch(pub PathBuf);

    impl Scratch {
        pub fn new(test: &str) -> Scratch {
            Scratch::on(&std::env::temp_dir(), test)
        }

        pub fn on(disk: &Path, test: &str) -> Scratch {
            let folder = disk.join(format!("mvp {test} {}", std::process::id()));
            fs::create_dir_all(&folder).unwrap();
            Scratch(folder)
        }

        pub fn file(&self, content: &str) -> PathBuf {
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

    /// Memory that looks like a disk of its own, there on every Linux. A Mac has to be told of one.
    pub(crate) fn other_disk() -> Option<PathBuf> {
        let disk = |path: &Path| path.metadata().ok().map(|m| m.dev());
        let there = std::env::var_os("MVP_TEST_DISK").map_or("/dev/shm".into(), PathBuf::from);
        (disk(&there).is_some() && disk(&there) != disk(&home()?)).then_some(there)
    }

    #[test]
    fn a_clip_that_is_moved_never_takes_the_place_of_another() {
        let scratch = Scratch::new("move");
        let elsewhere = other_disk().map(|disk| Scratch::on(&disk, "move"));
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
    fn work_elsewhere_answers_and_wakes_the_interface() {
        let ctx = Context::default();
        let (woke, woken) = channel();
        ctx.set_request_repaint_callback(move |_| woke.send(()).unwrap());
        assert_eq!(on_thread(&ctx, || 7).recv(), Ok(7));
        assert_eq!(woken.recv_timeout(Duration::from_secs(60)), Ok(()));
    }
}
