use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::channel;
use std::time::Duration;

use block2::RcBlock;
use eframe::egui::ColorImage;
use objc2::rc::{autoreleasepool, Retained};
use objc2::runtime::ProtocolObject;
use objc2_app_kit::{NSPasteboard, NSPasteboardTypePNG, NSPasteboardWriting, NSWorkspace};
use objc2_foundation::{NSArray, NSBundle, NSData, NSError, NSOperatingSystemVersion, NSProcessInfo, NSString, NSURL};
use objc2_uniform_type_identifiers::{UTType, UTTypeMovie};

mod trash_bin;

pub use crate::moving::{bring_to, home, is_free, move_into, move_to, on_thread, rename, why};
use crate::VIDEO_EXTENSIONS;
pub use trash_bin::{find, list, open_bin, purge, restore, restore_all, trash, Trashed};

pub const BIN: &str = "Trash";
pub const RECYCLE: &str = "Trash";
pub const NOT_RECYCLED: &str = "Not Moved To Trash";
pub const SHOW: &str = "Show In Finder";
pub const DOWNLOAD: &str = "macos-arm64.dmg";

fn is_a_video(ending: &str) -> bool {
    ending != "gif"
}

fn video_types() -> Vec<Retained<UTType>> {
    let video = unsafe { UTTypeMovie };
    let mut video_types: Vec<Retained<UTType>> = Vec::new();
    for ending in VIDEO_EXTENSIONS.into_iter().filter(|ending| is_a_video(ending)) {
        let kind = UTType::typeWithFilenameExtension_conformingToType(&NSString::from_str(ending), video);
        let known_to_the_system = |kind: &Retained<UTType>| !kind.isDynamic();
        video_types.extend(kind.filter(|kind| known_to_the_system(kind) && !video_types.contains(kind)));
    }
    video_types
}

pub fn videos() -> Option<PathBuf> {
    home().map(|home| home.join("Movies"))
}

pub fn data() -> Option<PathBuf> {
    home().map(|home| home.join("Library/Application Support"))
}

pub fn is_package(folder: &Path) -> bool {
    folder.extension().is_some() && autoreleasepool(|_| NSWorkspace::sharedWorkspace().isFilePackageAtPath(&NSString::from_str(&folder.to_string_lossy())))
}

pub fn open_link(url: &str) {
    if let Some(url) = Some(url).filter(|url| url.starts_with("https://")).and_then(|url| NSURL::URLWithString(&NSString::from_str(url))) {
        NSWorkspace::sharedWorkspace().openURL(&url);
    }
}

fn own_bundle() -> Option<PathBuf> {
    autoreleasepool(|_| {
        let bundle = NSBundle::mainBundle();
        bundle.bundleIdentifier().and_then(|_| bundle.bundleURL().to_file_path())
    })
}

fn is_installed(bundle: &Path) -> bool {
    let on_disk_image = bundle.starts_with("/Volumes");
    let moved_by_gatekeeper = bundle.components().any(|part| part.as_os_str() == "AppTranslocation");
    !on_disk_image && !moved_by_gatekeeper
}

pub fn installed() -> Option<PathBuf> {
    own_bundle().filter(|bundle| is_installed(bundle))
}

pub fn install(disk_image: &Path, player: &Path) -> Result<(), String> {
    let volume = disk_image.with_extension("volume");
    fs::create_dir(&volume).map_err(|e| why(&e))?;
    let attach = ["attach", "-nobrowse", "-readonly", "-noautoopen", "-mountpoint"];
    run(Command::new("/usr/bin/hdiutil").args(attach).arg(&volume).arg(disk_image), "Can't Open Download")?;
    let done = replace_bundle(&volume.join("MVP.app"), player);
    let _ = run(Command::new("/usr/bin/hdiutil").args(["detach", "-force"]).arg(&volume), "");
    done
}

/// Detaches the disk image in the folder of an update that was cut off, or that can't be removed.
pub fn let_go(folder: &Path) {
    for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
        if entry.path().extension().is_some_and(|ending| ending == "volume") {
            let _ = run(Command::new("/usr/bin/hdiutil").args(["detach", "-force"]).arg(entry.path()), "");
        }
    }
}

/// Copies of the app that such an update has left beside it.
pub fn clear_beside(player: &Path) {
    let is_ours = |name: &str| {
        let number = name.strip_prefix(".MVP-").and_then(|rest| rest.strip_suffix(".new").or_else(|| rest.strip_suffix(".old")));
        number.is_some_and(|number| !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()))
    };
    for entry in player.parent().filter(|_| player.exists()).and_then(|folder| fs::read_dir(folder).ok()).into_iter().flatten().flatten() {
        if entry.file_name().to_str().is_some_and(is_ours) {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

/// Whether macOS will start it here. It wouldn't say why not, and the player that was there before would be gone by then.
fn runs_here(app: &Path) -> Result<(), String> {
    let needed = autoreleasepool(|_| {
        let app = NSURL::from_file_path(app)?;
        let needed = NSBundle::bundleWithURL(&app)?.objectForInfoDictionaryKey(&NSString::from_str("LSMinimumSystemVersion"))?;
        needed.downcast::<NSString>().ok().map(|needed| needed.to_string())
    });
    match needed {
        Some(needed) if !NSProcessInfo::processInfo().isOperatingSystemAtLeastVersion(version(&needed)) => Err(format!("Needs macOS {needed}")),
        _ => Ok(()),
    }
}

fn version(text: &str) -> NSOperatingSystemVersion {
    let mut numbers = text.split('.').map(|number| number.parse().unwrap_or(0)).chain([0, 0]);
    let mut next = || numbers.next().unwrap_or(0);
    NSOperatingSystemVersion { majorVersion: next(), minorVersion: next(), patchVersion: next() }
}

fn replace_bundle(new: &Path, player: &Path) -> Result<(), String> {
    let beside = |ending: &str| player.with_file_name(format!(".MVP-{}.{ending}", std::process::id()));
    let (copy, old) = (beside("new"), beside("old"));
    let done = run(Command::new("/usr/bin/ditto").arg(new).arg(&copy), "Can't Write To The Folder Of MVP")
        .and_then(|()| run(Command::new("/usr/bin/codesign").args(["--verify", "--deep", "--strict", "-R=identifier \"com.mvp.player\""]).arg(&copy), "Download Is Damaged"))
        .and_then(|()| runs_here(&copy))
        .and_then(|()| fs::rename(player, &old).map_err(|e| why(&e)))
        .and_then(|()| {
            fs::rename(&copy, player).map_err(|e| {
                let _ = fs::rename(&old, player);
                why(&e)
            })
        });
    let _ = fs::remove_dir_all(&copy);
    if done.is_ok() {
        let _ = fs::remove_dir_all(&old);
    }
    done
}

fn run(command: &mut Command, otherwise: &str) -> Result<(), String> {
    let ran = command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
    if ran.is_ok_and(|status| status.success()) { Ok(()) } else { Err(otherwise.into()) }
}

pub fn start_again(player: &Path, clip: Option<&Path>) {
    let clip = clip.into_iter().flat_map(|clip| [OsStr::new("--args"), clip.as_os_str()]);
    let _ = run(Command::new("/usr/bin/open").arg("-n").arg(player).args(clip), "");
}

pub fn become_default() -> Result<(), String> {
    let player = installed().and_then(NSURL::from_file_path).ok_or("Move MVP To Applications First")?;
    let (tx, answers) = channel();
    let video_types = video_types();
    for kind in &video_types {
        let tx = tx.clone();
        let answer = RcBlock::new(move |error: *mut NSError| {
            let _ = tx.send(unsafe { error.as_ref() }.map(|error| error.localizedDescription().to_string()));
        });
        NSWorkspace::sharedWorkspace().setDefaultApplicationAtURL_toOpenContentType_completionHandler(&player, kind, Some(&answer));
    }
    for _ in &video_types {
        match answers.recv_timeout(Duration::from_secs(60)) {
            Ok(None) => {}
            Ok(Some(why)) => return Err(why),
            Err(_) => return Err("No Answer From macOS".into()),
        }
    }
    Ok(())
}

pub fn show_in_folder(file: &Path) {
    let Ok(file) = std::path::absolute(file) else { return };
    let finder = NSWorkspace::sharedWorkspace();
    if let Some(url) = NSURL::from_file_path(&file).filter(|_| file.exists()) {
        finder.activateFileViewerSelectingURLs(&NSArray::from_retained_slice(&[url]));
    } else if let Some(folder) = file.ancestors().skip(1).find(|f| f.is_dir()).and_then(NSURL::from_file_path) {
        finder.openURL(&folder);
    }
}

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
    encoder.set_compression(png::Compression::Fast);
    encoder.write_header().and_then(|mut writer| writer.write_image_data(&bytes)).map_err(|e| e.to_string())?;
    autoreleasepool(|_| {
        clipboard.clearContents();
        let kind = unsafe { NSPasteboardTypePNG };
        clipboard.setData_forType(Some(&NSData::with_bytes(&picture)), kind).then_some(()).ok_or("Clipboard In Use".into())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::moving::tests::Scratch;
    use objc2_app_kit::NSPasteboardTypeFileURL;
    use std::io;

    #[test]
    fn the_bundle_names_every_kind_of_video_the_system_does_not_know() {
        let script = include_str!("../../../scripts/pack-mac.sh");
        let video = unsafe { UTTypeMovie };
        for ending in VIDEO_EXTENSIONS.into_iter().filter(|ending| is_a_video(ending)) {
            let kind = UTType::typeWithFilenameExtension_conformingToType(&NSString::from_str(ending), video);
            assert!(kind.is_some_and(|kind| !kind.isDynamic()) || script.contains(&format!("<string>{ending}</string>")), "{ending}");
        }
        assert!(video_types().len() > 5 && video_types().iter().all(|kind| kind.conformsToType(video)));
    }

    #[test]
    fn a_damaged_update_leaves_the_player_as_it_was() {
        let scratch = Scratch::new("update");
        let (new, player) = (scratch.0.join("new.app"), scratch.0.join("MVP.app"));
        for (bundle, text) in [(&new, "new"), (&player, "old")] {
            fs::create_dir(bundle).unwrap();
            fs::write(bundle.join("file"), text).unwrap();
        }
        assert_eq!(replace_bundle(&new, &player), Err("Download Is Damaged".into()));
        assert_eq!(fs::read_to_string(player.join("file")).unwrap(), "old");
        assert_eq!(fs::read_dir(&scratch.0).unwrap().count(), 2);
    }

    #[test]
    fn an_app_for_a_newer_system_is_told_apart() {
        let scratch = Scratch::new("needs");
        let needs = |version: &str| {
            let app = scratch.0.join(format!("{version}.app"));
            fs::create_dir_all(app.join("Contents")).unwrap();
            let list = format!("<plist version=\"1.0\"><dict><key>LSMinimumSystemVersion</key><string>{version}</string></dict></plist>");
            fs::write(app.join("Contents/Info.plist"), list).unwrap();
            runs_here(&app)
        };
        assert_eq!((needs("11.0"), needs("999.1")), (Ok(()), Err("Needs macOS 999.1".into())));
        assert_eq!(runs_here(&scratch.0), Ok(()), "it doesn't say");
        assert_eq!([version("15"), version("15.2.1")].map(|v| [v.majorVersion, v.minorVersion, v.patchVersion]), [[15, 0, 0], [15, 2, 1]]);
    }

    #[test]
    fn a_file_that_is_gone_cannot_be_copied() {
        let scratch = Scratch::new("why");
        assert_eq!(copy_files(&[scratch.0.join("gone.mp4")]), Err("File Not Found".into()));
    }

    #[test]
    fn a_copied_file_and_a_copied_picture_can_be_pasted() {
        let (scratch, clipboard) = (Scratch::new("copy"), NSPasteboard::pasteboardWithUniqueName());
        let file = scratch.file("first");
        assert_eq!(put_files(&clipboard, std::slice::from_ref(&file)), Ok(()));
        let (files, picture) = unsafe { (NSPasteboardTypeFileURL, NSPasteboardTypePNG) };
        let link = clipboard.stringForType(files).and_then(|link| NSURL::URLWithString(&link)).unwrap();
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
