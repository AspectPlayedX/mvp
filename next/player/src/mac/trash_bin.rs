use std::ffi::CString;
use std::fs::{self, File};
use std::io::{self, Seek};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use objc2::rc::{autoreleasepool, Retained};
use objc2_foundation::{
    NSError, NSFeatureUnsupportedError, NSFileManager, NSFileNoSuchFileError, NSFileReadNoPermissionError, NSFileReadNoSuchFileError,
    NSFileWriteNoPermissionError, NSFileWriteOutOfSpaceError, NSFileWriteVolumeReadOnlyError, NSURL,
};

use crate::moving::{move_to, reason, whole};

#[derive(Clone, Debug)]
pub struct Trashed {
    pub file: PathBuf,
    in_trash: PathBuf,
    still_open: Option<Arc<OpenFile>>,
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
    if fs::symlink_metadata(&file).map_err(|e| reason(&e))?.is_dir() {
        return Err("Not A File".into());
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
    Ok(Some(Trashed { file, in_trash, still_open }))
}

fn short_reason(error: &NSError) -> String {
    #[allow(non_upper_case_globals)]
    match error.code() {
        NSFileNoSuchFileError | NSFileReadNoSuchFileError => "File Not Found".into(),
        NSFileReadNoPermissionError | NSFileWriteNoPermissionError => "Access Denied".into(),
        NSFileWriteVolumeReadOnlyError => "Read-Only Drive".into(),
        NSFileWriteOutOfSpaceError => "Disk Full".into(),
        NSFeatureUnsupportedError => "No Trash On This Drive".into(),
        _ => error.localizedDescription().to_string(),
    }
}

impl Trashed {
    pub fn is_there(&self) -> bool {
        self.still_open.is_some() || self.in_trash.exists()
    }

    fn leave(&self) -> Result<(), String> {
        let _ = self.file.parent().map(fs::create_dir_all);
        match &self.still_open {
            Some(still_open) => still_open.bring_to(&self.file).map_err(|e| reason(&e)),
            None => move_to(&self.in_trash, &self.file),
        }
    }

    /// Of one that is still open only a copy has left, and nobody can tell whether the Trash still has the file itself.
    fn go_back(&self) {
        let _ = match &self.still_open {
            Some(_) => trash(&self.file).map(drop),
            None => move_to(&self.file, &self.in_trash),
        };
    }

    #[cfg(test)]
    pub fn at(file: &Path, in_trash: &Path) -> Trashed {
        Trashed { file: file.to_path_buf(), in_trash: in_trash.to_path_buf(), still_open: None }
    }
}

pub fn restore(trashed: &Trashed) -> Result<(), String> {
    restore_all(std::slice::from_ref(trashed))
}

/// All of them or none.
pub fn restore_all(all: &[Trashed]) -> Result<(), String> {
    for (i, trashed) in all.iter().enumerate() {
        trashed.leave().inspect_err(|_| all[..i].iter().for_each(Trashed::go_back))?;
    }
    Ok(())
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
        let trashed = Trashed { file: file.clone(), in_trash: "/nowhere".into(), still_open: Some(Arc::new(still_open)) };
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
        assert_eq!(answer.unwrap_err(), "Access Denied");
        assert!(file.exists());
    }
}
