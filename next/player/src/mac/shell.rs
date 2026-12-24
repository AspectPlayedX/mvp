//! What the player asks of macOS: files and pictures on the clipboard, files in the Trash and out of it again, Finder, and links.
//! Any of it may have to wait for a disk or for another program, so call what returns something from a thread of its own, see
//! `on_thread`. The rest is only passed on.

use std::fs::{self, File};
use std::io::{self, Seek};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::channel;
use std::sync::Arc;
use std::time::Duration;

use block2::RcBlock;
use eframe::egui::ColorImage;
use objc2::rc::{autoreleasepool, Retained};
use objc2::runtime::ProtocolObject;
use objc2_app_kit::{NSPasteboard, NSPasteboardTypePNG, NSPasteboardWriting, NSWorkspace};
use objc2_foundation::{
    NSArray, NSBundle, NSData, NSError, NSFeatureUnsupportedError, NSFileManager, NSFileNoSuchFileError, NSFileReadNoPermissionError,
    NSFileReadNoSuchFileError, NSFileWriteNoPermissionError, NSFileWriteOutOfSpaceError, NSFileWriteVolumeReadOnlyError, NSString, NSURL,
};
use objc2_uniform_type_identifiers::{UTType, UTTypeMovie};

use crate::moving::{reason, whole};
pub use crate::moving::{bring_to, home, is_free, move_into, move_to, on_thread, rename, why};
use crate::VIDEO_EXTENSIONS;

/// What the place for deleted files is called here, and what is written on the way there.
pub const BIN: &str = "Trash";
pub const RECYCLE: &str = "Trash";
pub const NOT_RECYCLED: &str = "Not Moved To Trash";

/// The kinds of files the player can be the default for. What they are called differs from one Mac to the next: those the system doesn't
/// know go by the name the first player installed there has for them, or by ours, see scripts/pack-mac.sh. A GIF is a picture.
fn kinds() -> Vec<Retained<UTType>> {
    // SAFETY: the system has it from the start
    let video = unsafe { UTTypeMovie };
    let mut kinds: Vec<Retained<UTType>> = Vec::new();
    for ending in VIDEO_EXTENSIONS.into_iter().filter(|ending| *ending != "gif") {
        let kind = UTType::typeWithFilenameExtension_conformingToType(&NSString::from_str(ending), video);
        // one made up on the spot is nothing that could be asked for again
        kinds.extend(kind.filter(|kind| !kind.isDynamic() && !kinds.contains(kind)));
    }
    kinds
}

/// The user's Movies folder.
pub fn videos() -> Option<PathBuf> {
    home().map(|home| home.join("Movies"))
}

/// Where all programs keep what is their own.
pub fn data() -> Option<PathBuf> {
    home().map(|home| home.join("Library/Application Support"))
}

/// A folder that Finder shows as one thing, such as a program or a library of photos.
pub fn is_package(folder: &Path) -> bool {
    folder.extension().is_some() && autoreleasepool(|_| NSWorkspace::sharedWorkspace().isFilePackageAtPath(&NSString::from_str(&folder.to_string_lossy())))
}

/// Opens a link in the default browser.
pub fn open_link(url: &str) {
    if let Some(url) = Some(url).filter(|url| url.starts_with("https://")).and_then(|url| NSURL::URLWithString(&NSString::from_str(url))) {
        NSWorkspace::sharedWorkspace().openURL(&url);
    }
}

/// Makes the player the default for videos. Only from where it stays: a disk image is gone after the next start.
pub fn become_default() -> Result<(), String> {
    let player = autoreleasepool(|_| {
        let bundle = NSBundle::mainBundle();
        bundle.bundleIdentifier().and_then(|_| bundle.bundleURL().to_file_path())
    });
    // a program that was never moved after it was downloaded runs in a place of the system's own making
    let stays = |player: &PathBuf| !player.starts_with("/Volumes") && !player.components().any(|part| part.as_os_str() == "AppTranslocation");
    let player = player.filter(stays).and_then(NSURL::from_file_path).ok_or("Move MVP To Applications First")?;
    let (tx, answers) = channel();
    let kinds = kinds();
    for kind in &kinds {
        let tx = tx.clone();
        let answer = RcBlock::new(move |error: *mut NSError| {
            // SAFETY: nothing, or what went wrong
            let _ = tx.send(unsafe { error.as_ref() }.map(|error| error.localizedDescription().to_string()));
        });
        NSWorkspace::sharedWorkspace().setDefaultApplicationAtURL_toOpenContentType_completionHandler(&player, kind, Some(&answer));
    }
    for _ in &kinds {
        match answers.recv_timeout(Duration::from_secs(60)) {
            Ok(None) => {}
            Ok(Some(why)) => return Err(why),
            Err(_) => return Err("No Answer From macOS".into()),
        }
    }
    Ok(())
}

/// Shows the file in Finder, selected.
pub fn show_in_folder(file: &Path) {
    let Ok(file) = std::path::absolute(file) else { return };
    let finder = NSWorkspace::sharedWorkspace();
    if let Some(url) = NSURL::from_file_path(&file).filter(|_| file.exists()) {
        finder.activateFileViewerSelectingURLs(&NSArray::from_retained_slice(&[url]));
    } else if let Some(folder) = file.ancestors().skip(1).find(|f| f.is_dir()).and_then(NSURL::from_file_path) {
        finder.openURL(&folder);
    }
}

/// Puts the file itself on the clipboard, as Copy in Finder does, so that pasting in Discord attaches it.
pub fn copy_files(files: &[PathBuf]) -> Result<(), String> {
    put_files(&NSPasteboard::generalPasteboard(), files)
}

fn put_files(clipboard: &NSPasteboard, files: &[PathBuf]) -> Result<(), String> {
    let files = files.iter().map(std::path::absolute).collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())?;
    if !files.iter().all(|file| file.exists()) {
        return Err("File Not Found".into());
    }
    autoreleasepool(|_| {
        let links: Vec<Retained<ProtocolObject<dyn NSPasteboardWriting>>> = files.iter().filter_map(NSURL::from_file_path).map(ProtocolObject::from_retained).collect();
        clipboard.clearContents();
        clipboard.writeObjects(&NSArray::from_retained_slice(&links)).then_some(()).ok_or("Clipboard In Use".into())
    })
}

pub fn copy_image(image: &ColorImage) -> Result<(), String> {
    put_image(&NSPasteboard::generalPasteboard(), image)
}

fn put_image(clipboard: &NSPasteboard, image: &ColorImage) -> Result<(), String> {
    let bytes: Vec<u8> = image.pixels().iter().flat_map(|p| [p.r(), p.g(), p.b()]).collect();
    let mut picture = Vec::new();
    let mut encoder = png::Encoder::new(&mut picture, image.width() as u32, image.height() as u32);
    encoder.set_color(png::ColorType::Rgb);
    // it is there to be pasted, not to be kept
    encoder.set_compression(png::Compression::Fast);
    encoder.write_header().and_then(|mut writer| writer.write_image_data(&bytes)).map_err(|e| e.to_string())?;
    autoreleasepool(|_| {
        clipboard.clearContents();
        // SAFETY: a name that AppKit has from the start
        let kind = unsafe { NSPasteboardTypePNG };
        clipboard.setData_forType(Some(&NSData::with_bytes(&picture)), kind).then_some(()).ok_or("Clipboard In Use".into())
    })
}

/// A file in the Trash.
#[derive(Clone, Debug)]
pub struct Trashed {
    /// where it was
    pub file: PathBuf,
    /// where it is kept now
    data: PathBuf,
    /// see `Held`
    held: Option<Arc<Held>>,
}

/// The Trash is one of the folders that macOS may keep programs out of, even from what they have put there themselves. A file that was
/// open before it went stays within reach all the same, and what is in the Trash stays there as well then. But Finder can't empty the
/// Trash of it meanwhile, so none is held without need, and not many are: there is a limit to how many files a program may have open.
#[derive(Debug)]
struct Held(File);

const MOST_HELD: usize = 48;
static HELD: AtomicUsize = AtomicUsize::new(0);

impl Held {
    fn new(file: File) -> Option<Held> {
        // counted down again when it is dropped
        let held = Held(file);
        (HELD.fetch_add(1, Ordering::Relaxed) < MOST_HELD).then_some(held)
    }

    /// The same file once more. Never over another one.
    fn bring_to(&self, to: &Path) -> io::Result<()> {
        match self.clone_to(to) {
            // exFAT, for one, on which many a disk full of clips is
            Err(why) if why.raw_os_error() == Some(libc::ENOTSUP) => self.copy_to(to),
            done => done,
        }
    }

    /// Without a second copy of what is in it, which not every disk can do.
    fn clone_to(&self, to: &Path) -> io::Result<()> {
        let to = std::ffi::CString::new(to.as_os_str().as_bytes())?;
        // SAFETY: the file is open, and the path ends with a zero and outlives the call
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

impl Drop for Held {
    fn drop(&mut self) {
        HELD.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Moves a file to the Trash, on another disk to the one there. It is never None: unlike Windows nobody offers to delete a file for
/// good.
pub fn trash(file: &Path) -> Result<Option<Trashed>, String> {
    let file = std::path::absolute(file).map_err(|e| e.to_string())?;
    if fs::symlink_metadata(&file).map_err(|e| reason(&e))?.is_dir() {
        // never everything that is in it
        return Err("Not A File".into());
    }
    let open = File::open(&file).ok();
    let data = autoreleasepool(|_| {
        let from = NSURL::from_file_path(&file).ok_or("File Not Found")?;
        let mut to = None;
        NSFileManager::defaultManager().trashItemAtURL_resultingItemURL_error(&from, Some(&mut to)).map_err(|e| refusal(&e))?;
        Ok::<_, String>(to.and_then(|to: Retained<NSURL>| to.to_file_path()))
    })?;
    let data = data.unwrap_or_default();
    let held = open.filter(|_| File::open(&data).is_err()).and_then(Held::new).map(Arc::new);
    Ok(Some(Trashed { file, data, held }))
}

/// In few words.
fn refusal(error: &NSError) -> String {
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

/// Puts a file back from the Trash, but never over another one that has its name by now.
pub fn restore(trashed: &Trashed) -> Result<(), String> {
    let Trashed { file, data, held } = trashed;
    if let Some(folder) = file.parent() {
        let _ = fs::create_dir_all(folder);
    }
    match held {
        Some(held) => held.bring_to(file).map_err(|e| reason(&e)),
        None => move_to(data, file),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::moving::tests::{other_disk, Scratch};
    use objc2_app_kit::NSPasteboardTypeFileURL;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn the_bundle_names_every_kind_of_video_the_system_does_not_know() {
        let script = include_str!("../../../scripts/pack-mac.sh");
        // SAFETY: as in `kinds`
        let video = unsafe { UTTypeMovie };
        for ending in VIDEO_EXTENSIONS.into_iter().filter(|ending| *ending != "gif") {
            let kind = UTType::typeWithFilenameExtension_conformingToType(&NSString::from_str(ending), video);
            assert!(kind.is_some_and(|kind| !kind.isDynamic()) || script.contains(&format!("<string>{ending}</string>")), "{ending}");
        }
        assert!(kinds().len() > 5 && kinds().iter().all(|kind| kind.conformsToType(video)));
    }

    #[test]
    fn a_deleted_file_comes_back_as_it_was() {
        let scratch = Scratch::new("undo");
        let file = scratch.file("first");
        let written = file.metadata().unwrap().modified().unwrap();
        let trashed = trash(&file).unwrap().unwrap();
        assert!(!file.exists());

        // another clip has taken the name since
        fs::write(&file, "second").unwrap();
        assert_eq!(restore(&trashed), Err("File Name Taken".into()));
        assert_eq!(fs::read_to_string(&file).unwrap(), "second");

        // even the folder is gone
        fs::remove_dir_all(&scratch.0).unwrap();
        assert_eq!(restore(&trashed), Ok(()));
        assert_eq!(fs::read_to_string(&file).unwrap(), "first");
        assert_eq!(file.metadata().unwrap().modified().unwrap(), written);
        if trashed.held.is_none() {
            assert!(!trashed.data.exists(), "nothing of it stays in the trash");
            fs::remove_file(&file).unwrap();
            assert_eq!(restore(&trashed), Err("File Not Found".into()));
        }
    }

    #[test]
    fn of_two_files_with_the_same_name_the_right_one_comes_back() {
        let scratch = Scratch::new("twice");
        let [first, second] = ["first", "second"].map(|content| trash(&scratch.file(content)).unwrap().unwrap());
        assert_eq!(first.file, second.file);
        assert_ne!(first.data, second.data);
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
        let held = Held::new(File::open(&file).unwrap()).unwrap();
        let gone = scratch.0.join("gone.mp4");
        fs::rename(&file, &gone).unwrap();
        let trashed = Trashed { file: file.clone(), data: "/nowhere".into(), held: Some(Arc::new(held)) };
        fs::write(&file, "second").unwrap();
        assert_eq!(restore(&trashed), Err("File Name Taken".into()));
        fs::remove_file(&file).unwrap();
        assert_eq!(restore(&trashed), Ok(()));
        let is_back = || assert_eq!((fs::read_to_string(&file).unwrap(), file.metadata().unwrap().modified().unwrap()), ("first".into(), written));
        is_back();

        // the same on a disk that has only whole copies, as often as it is asked to
        let held = trashed.held.unwrap();
        assert_eq!(held.copy_to(&file).unwrap_err().raw_os_error(), Some(libc::EEXIST));
        assert_eq!(fs::read_dir(&scratch.0).unwrap().count(), 2, "no half copies");
        fs::remove_file(&file).unwrap();
        held.copy_to(&file).unwrap();
        is_back();
    }

    #[test]
    fn a_file_on_another_disk_goes_to_the_trash_there() {
        let Some(disk) = other_disk() else { return };
        let scratch = Scratch::on(&disk, "far");
        let file = scratch.file("far");
        let trashed = trash(&file).unwrap().unwrap();
        assert!(trashed.data.starts_with(&disk), "{:?}", trashed.data);
        assert_eq!(restore(&trashed), Ok(()));
        assert_eq!(fs::read_to_string(&file).unwrap(), "far");
    }

    #[test]
    fn a_file_that_cannot_go_says_why() {
        let scratch = Scratch::new("why");
        assert_eq!(trash(&scratch.0.join("gone.mp4")).unwrap_err(), "File Not Found");
        assert_eq!(trash(&scratch.0).unwrap_err(), "Not A File");
        assert_eq!(copy_files(&[scratch.0.join("gone.mp4")]), Err("File Not Found".into()));
        let file = scratch.file("kept");
        fs::set_permissions(&scratch.0, fs::Permissions::from_mode(0o500)).unwrap();
        let answer = trash(&file);
        fs::set_permissions(&scratch.0, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(answer.unwrap_err(), "Access Denied");
        assert!(file.exists());
    }

    /// On a clipboard of its own: what the user has copied stays.
    #[test]
    fn a_copied_file_and_a_copied_picture_can_be_pasted() {
        let (scratch, clipboard) = (Scratch::new("copy"), NSPasteboard::pasteboardWithUniqueName());
        let file = scratch.file("first");
        assert_eq!(put_files(&clipboard, std::slice::from_ref(&file)), Ok(()));
        // SAFETY: names that AppKit has from the start
        let (files, picture) = unsafe { (NSPasteboardTypeFileURL, NSPasteboardTypePNG) };
        let link = clipboard.stringForType(files).and_then(|link| NSURL::URLWithString(&link)).unwrap();
        // the temporary folder has two names
        assert_eq!(link.to_file_path().unwrap().canonicalize().unwrap(), file.canonicalize().unwrap());

        let image = ColorImage::new([3, 2], (0..6).map(|n| eframe::egui::Color32::from_rgb(n * 40, 7, 200)).collect());
        assert_eq!(put_image(&clipboard, &image), Ok(()));
        assert!(clipboard.stringForType(files).is_none(), "the file is no longer there");
        let pasted = clipboard.dataForType(picture).unwrap().to_vec();
        let mut reader = png::Decoder::new(io::Cursor::new(pasted)).read_info().unwrap();
        let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
        reader.next_frame(&mut pixels).unwrap();
        assert_eq!(pixels, image.pixels().iter().flat_map(|p| [p.r(), p.g(), p.b()]).collect::<Vec<u8>>());
    }

    #[test]
    fn a_program_is_no_folder_to_look_into() {
        assert!(is_package(Path::new("/System/Applications/Calculator.app")));
        assert!(!is_package(Path::new("/System/Applications")));
        let scratch = Scratch::new("package");
        let folder = scratch.0.join("Apex 2.0");
        fs::create_dir(&folder).unwrap();
        assert!(!is_package(&folder));
    }
}
