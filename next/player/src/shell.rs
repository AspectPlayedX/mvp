//! What the player asks of Windows' shell: files and pictures on the clipboard, files in the Recycle Bin and out of it again,
//! Explorer, and links. Any of it may have to wait for a disk or for another program, so call what returns something from a
//! thread of its own, see `on_thread`. The rest sees to that itself.

use std::cell::RefCell;
use std::ffi::{c_void, OsStr, OsString};
use std::io::{ErrorKind, Read};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::FileTimesExt;
use std::path::{Component, Path, PathBuf, Prefix};
use std::process::Command;
use std::rc::Rc;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::thread;
use std::time::{Duration, SystemTime};

use eframe::egui::{ColorImage, Context};
use windows::core::{implement, w, Ref, Result as Answer, HRESULT, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, GlobalFree, LocalFree, E_ABORT, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, ERROR_DISK_FULL, ERROR_FILE_NOT_FOUND, ERROR_NOT_SAME_DEVICE, ERROR_PATH_NOT_FOUND,
    ERROR_SHARING_VIOLATION, HANDLE, HGLOBAL, HLOCAL, HWND,
};
use windows::Win32::Graphics::Gdi::{BITMAPV5HEADER, BI_BITFIELDS, LCS_GM_IMAGES};
use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows::Win32::Security::{GetTokenInformation, TokenUser, TOKEN_QUERY, TOKEN_USER};
use windows::Win32::Storage::FileSystem::{
    FindFirstVolumeW, FindNextVolumeW, FindVolumeClose, GetDriveTypeW, GetVolumePathNamesForVolumeNameW, MoveFileExW, MOVEFILE_COPY_ALLOWED, MOVEFILE_WRITE_THROUGH,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
};
use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatW, SetClipboardData};
use windows::Win32::System::Diagnostics::Debug::{SetThreadErrorMode, SEM_FAILCRITICALERRORS, THREAD_ERROR_MODE};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Ole::{CF_DIBV5, CF_HDROP};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::Win32::UI::Shell::{
    FileOperation, IFileOperation, IFileOperationProgressSink, IFileOperationProgressSink_Impl, ILCreateFromPathW, ILFree, IShellItem,
    SHCreateItemFromParsingName, SHGetKnownFolderPath, SHOpenFolderAndSelectItems, ShellExecuteExW, COPYENGINE_E_ACCESS_DENIED_SRC, COPYENGINE_E_PATH_NOT_FOUND_SRC,
    COPYENGINE_E_SHARING_VIOLATION_SRC, FOFX_RECYCLEONDELETE, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FOF_WANTNUKEWARNING, SEE_MASK_FLAG_NO_UI, TSF_DELETE_RECYCLE_IF_POSSIBLE,
    SEE_MASK_NOASYNC, FOLDERID_Videos, KF_FLAG_DEFAULT, SHELLEXECUTEINFOW, SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

use crate::desktop::{may_touch, Closed, Made, NO_DRIVE};
use crate::folder::{in_bin, is_clip, is_video, spelled};
use crate::library::rebased;

/// What the place for deleted files is called here, and what is written on the way there.
pub const BIN: &str = "Recycle Bin";
pub const RECYCLE: &str = "Recycle";
pub const NOT_RECYCLED: &str = "Recycle Failed";
pub const SHOW: &str = "Show In Folder";
/// How the file for this system ends in a release, see `update`.
pub const DOWNLOAD: &str = "mvp-setup.exe";

/// The player's window, which anything that Windows has to ask belongs to.
static WINDOW: AtomicIsize = AtomicIsize::new(0);

pub fn set_window(window: HWND) {
    WINDOW.store(window.0 as isize, Ordering::Relaxed);
}

/// Null until there is one.
pub fn window() -> HWND {
    HWND(WINDOW.load(Ordering::Relaxed) as *mut c_void)
}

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

/// The user's Videos folder, wherever they have moved it.
pub fn videos() -> Option<PathBuf> {
    let known = || {
        // SAFETY: the text is ours to free, and nobody else has it
        unsafe {
            let text = SHGetKnownFolderPath(&FOLDERID_Videos, KF_FLAG_DEFAULT, None).ok()?;
            let path = OsString::from_wide(text.as_wide());
            CoTaskMemFree(Some(text.0 as *const c_void));
            Some(PathBuf::from(path))
        }
    };
    let usual = || std::env::var_os("USERPROFILE").map(|home| PathBuf::from(home).join("Videos"));
    // a player under test must not find the clips of whoever sits here
    if cfg!(any(test, feature = "robot")) { usual() } else { known().or_else(usual) }
}

/// Another name in the same folder. Never takes the place of what has that name already.
pub fn rename(old: &Path, new: &Path) -> Result<(), String> {
    // the same file, when only capitals change
    let same = old.to_string_lossy().to_lowercase() == new.to_string_lossy().to_lowercase();
    if !same && new.exists() {
        return Err("Name Taken".into());
    }
    std::fs::rename(old, new).map_err(|e| why(&e))
}

/// In few words.
pub fn why(error: &std::io::Error) -> String {
    match error.raw_os_error() {
        Some(32) => "File In Use".into(),
        Some(5) => "No Access".into(),
        Some(183) => "Name Taken".into(),
        _ if error.kind() == ErrorKind::StorageFull => "Disk Full".into(),
        _ => error.to_string(),
    }
}

/// Moves a file into a folder, which may be on another disk. A number is added to its name where that is taken. Returns where it is
/// from then on.
pub fn move_into(file: &Path, dir: &Path) -> Result<PathBuf, String> {
    let to = recoder::unique_path(dir.join(file.file_name().ok_or("Not A File")?));
    move_to(file, &to).map(|()| to)
}

/// Whether everybody who has this file open lets it be moved.
pub fn is_free(file: &Path) -> bool {
    use std::os::windows::fs::OpenOptionsExt;
    const DELETE: u32 = 0x1_0000;
    const IN_USE: i32 = 32;
    !std::fs::OpenOptions::new().access_mode(DELETE).open(file).is_err_and(|e| e.raw_os_error() == Some(IN_USE))
}

/// Never over another file. On another disk it is whole before it gets its name, and only then does the original go.
pub fn move_to(from: &Path, to: &Path) -> Result<(), String> {
    if bring_to(from, to)? {
        // both are there, which is better than neither
        return std::fs::remove_file(from).map_err(|_| "Copied, Original In Use".into());
    }
    Ok(())
}

/// The same, but on another disk the original stays. Returns whether it did.
pub fn bring_to(from: &Path, to: &Path) -> Result<bool, String> {
    let within = |from: &Path, to: &Path| unsafe { MoveFileExW(&HSTRING::from(from), &HSTRING::from(to), MOVEFILE_WRITE_THROUGH) };
    let Err(refused) = within(from, to) else { return Ok(false) };
    if refused.code() != ERROR_NOT_SAME_DEVICE.to_hresult() {
        return Err(reason(refused.code()));
    }
    // the dot in front keeps the player from offering it meanwhile
    let half = to.with_file_name(format!(".{}.{}.moving", to.file_name().unwrap_or_default().to_string_lossy(), std::process::id()));
    let copied = std::fs::copy(from, &half).and_then(|_| {
        let was = std::fs::metadata(from)?;
        let times = std::fs::FileTimes::new().set_modified(was.modified()?).set_created(was.created()?);
        let copy = std::fs::File::options().write(true).open(&half)?;
        copy.set_times(times).and_then(|()| copy.sync_all())
    });
    let there = copied.map_err(|e| why(&e)).and_then(|()| within(&half, to).map_err(|e| reason(e.code())));
    if let Err(why) = there {
        let _ = std::fs::remove_file(&half);
        return Err(why);
    }
    Ok(true)
}

/// COM on this thread, for as long as it is held.
struct Apartment(bool);

impl Apartment {
    fn enter() -> Apartment {
        Apartment(unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) }.is_ok())
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

/// Opens a link in the default browser.
pub fn open_link(url: &str) {
    if url.starts_with("https://") {
        run(HSTRING::from(url));
    }
}

/// This player, if the setup program has put it here.
pub fn installed() -> Option<PathBuf> {
    let folder = PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("Programs").join("mvp");
    let me = std::env::current_exe().ok()?;
    (me.parent()?.canonicalize().ok()? == folder.canonicalize().ok()? && folder.join("uninstall.exe").is_file()).then_some(me)
}

/// The setup program does it, without its window. What runs can't be overwritten but renamed, see scripts/install.ps1.
pub fn install(setup: &Path, _: &Path) -> Result<(), String> {
    let ran = Command::new(setup).arg("--update").output().map_err(|e| why(&e))?;
    let said = String::from_utf8_lossy(&ran.stderr);
    if ran.status.success() { Ok(()) } else { Err(said.lines().next().unwrap_or("Setup Failed").into()) }
}

pub fn start_again(player: &Path, clip: Option<&Path>) {
    let _ = Command::new(player).args(clip).spawn();
}

/// An update puts aside what the player is using (see scripts/install.ps1). It goes once this one, the next, has been up for a while:
/// the other one may still be closing.
pub fn clear_old() {
    let _ = thread::Builder::new().spawn(|| {
        thread::sleep(Duration::from_secs(10));
        if let Some(folder) = installed().as_deref().and_then(Path::parent) {
            clear_old_in(folder);
        }
    });
}

/// All of it, or nothing while a player still runs from there: its files can't be written to. "mvp.exe.639021234567890123.old"
fn clear_old_in(folder: &Path) {
    let is_old = |file: &PathBuf| {
        let number = file.file_stem().and_then(|name| Path::new(name).extension()).and_then(OsStr::to_str);
        file.extension().is_some_and(|ending| ending == "old") && number.is_some_and(|number| number.bytes().all(|b| b.is_ascii_digit()))
    };
    let files: Vec<PathBuf> = std::fs::read_dir(folder).into_iter().flatten().flatten().map(|entry| entry.path()).collect();
    // while there are new ones that don't have their name yet, an update is at work, and may have to go back to these
    if files.iter().any(|file| file.extension().is_some_and(|ending| ending == "new")) {
        return;
    }
    let old: Vec<PathBuf> = files.into_iter().filter(is_old).collect();
    // a disk may let go of the name of a program that runs
    if old.iter().all(|file| std::fs::OpenOptions::new().write(true).open(file).is_ok()) {
        old.iter().for_each(|file| drop(std::fs::remove_file(file)));
    }
}

/// Windows' page for choosing default apps: only the user can pick one there. The name is the one install.ps1 registers.
pub fn open_default_apps() {
    run(HSTRING::from("ms-settings:defaultapps?registeredAppUser=mvp"));
}

fn run(target: HSTRING) {
    let _ = thread::Builder::new().spawn(move || {
        let _com = Apartment::enter();
        let mut what = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            // this thread ends right after, so nothing may be left for later
            fMask: SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
            lpFile: PCWSTR(target.as_ptr()),
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };
        let _ = unsafe { ShellExecuteExW(&mut what) };
    });
}

/// Shows the file in Explorer, selected, in the window that already has its folder if there is one.
pub fn show_in_folder(file: &Path) {
    let Ok(file) = std::path::absolute(file) else { return };
    let _ = thread::Builder::new().spawn(move || {
        let _com = Apartment::enter();
        let id = unsafe { ILCreateFromPathW(&HSTRING::from(file.as_path())) };
        if !id.is_null() {
            unsafe {
                let _ = SHOpenFolderAndSelectItems(id, None, 0);
                ILFree(Some(id));
            }
        } else if let Some(folder) = file.ancestors().skip(1).find(|f| f.is_dir()) {
            run(HSTRING::from(folder));
        }
    });
}

/// Puts the file itself on the clipboard, as Copy in Explorer does, so that pasting in Discord attaches it.
pub fn copy_files(files: &[PathBuf]) -> Result<(), String> {
    let files = files.iter().map(std::path::absolute).collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())?;
    if !files.iter().all(|file| file.exists()) {
        return Err("File Not Found".into());
    }
    fill_clipboard(&[(CF_HDROP.0 as u32, file_list(&files))])
}

/// Puts a picture on the clipboard: as PNG for the programs that know it, and as a bitmap for the rest.
pub fn copy_image(image: &ColorImage) -> Result<(), String> {
    let png = unsafe { RegisterClipboardFormatW(w!("PNG")) };
    fill_clipboard(&[(png, as_png(image)?), (CF_DIBV5.0 as u32, as_bitmap(image))])
}

/// A list of files, the way Explorer writes it: where the names start, a point and a flag that nobody uses, and that the names
/// are in UTF-16. Each name ends with a zero, and the list with another.
fn file_list(files: &[PathBuf]) -> Vec<u8> {
    let head = [20_u32, 0, 0, 0, 1].into_iter().flat_map(u32::to_le_bytes);
    let names = files.iter().flat_map(|file| file.as_os_str().encode_wide().chain([0]));
    head.chain(names.chain([0]).flat_map(u16::to_le_bytes)).collect()
}

fn as_png(image: &ColorImage) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, image.width() as u32, image.height() as u32);
    encoder.set_color(png::ColorType::Rgb);
    // a third of the time for a fifth more bytes, which only go as far as the next program
    encoder.set_compression(png::Compression::Fast);
    let pixels: Vec<u8> = image.pixels().iter().flat_map(|p| [p.r(), p.g(), p.b()]).collect();
    encoder.write_header().and_then(|mut w| w.write_image_data(&pixels)).map_err(|e| e.to_string())?;
    Ok(out)
}

/// Rows go from the bottom up. Word can't paste them the other way round.
fn as_bitmap(image: &ColorImage) -> Vec<u8> {
    let head = BITMAPV5HEADER {
        bV5Size: size_of::<BITMAPV5HEADER>() as u32,
        bV5Width: image.width() as i32,
        bV5Height: image.height() as i32,
        bV5Planes: 1,
        bV5BitCount: 32,
        bV5Compression: BI_BITFIELDS,
        bV5SizeImage: (image.pixels().len() * 4) as u32,
        bV5RedMask: 0x00FF_0000,
        bV5GreenMask: 0x0000_FF00,
        bV5BlueMask: 0x0000_00FF,
        bV5AlphaMask: 0xFF00_0000,
        // "sRGB"
        bV5CSType: 0x7352_4742,
        bV5Intent: LCS_GM_IMAGES as u32,
        ..Default::default()
    };
    // SAFETY: numbers without gaps between them
    let mut out = unsafe { std::slice::from_raw_parts((&raw const head).cast::<u8>(), size_of_val(&head)) }.to_vec();
    out.reserve(image.pixels().len() * 4);
    for row in image.pixels().chunks(image.width().max(1)).rev() {
        out.extend(row.iter().flat_map(|p| [p.b(), p.g(), p.r(), 255]));
    }
    out
}

/// Replaces what is on the clipboard with the same thing in several forms, the best one first.
fn fill_clipboard(forms: &[(u32, Vec<u8>)]) -> Result<(), String> {
    // In nobody's name, as egui does it for text: whoever copies next, another program too, waits up to five seconds for an
    // answer from the window named here, and that of a player that is closing gives none. Microsoft's manual has it that this
    // can be refused. Then in the window's.
    fill_clipboard_for(None, forms).or_else(|why| if window().is_invalid() { Err(why) } else { fill_clipboard_for(Some(window()), forms) })
}

fn fill_clipboard_for(owner: Option<HWND>, forms: &[(u32, Vec<u8>)]) -> Result<(), String> {
    // everything is ready before the clipboard is taken, because meanwhile nobody else can use it
    let forms: Vec<(u32, Memory)> = forms.iter().map(|(format, bytes)| Some((*format, Memory::with(bytes)?))).collect::<Option<_>>().ok_or("Out Of Memory")?;
    let _open = Clipboard::open(owner)?;
    unsafe { EmptyClipboard() }.map_err(|e| reason(e.code()))?;
    for (format, memory) in forms {
        unsafe { SetClipboardData(format, Some(HANDLE(memory.0 .0))) }.map_err(|e| reason(e.code()))?;
        // from here on it belongs to the clipboard
        std::mem::forget(memory);
    }
    Ok(())
}

/// Memory in the form the clipboard wants.
struct Memory(HGLOBAL);

impl Memory {
    fn with(bytes: &[u8]) -> Option<Memory> {
        unsafe {
            let memory = Memory(GlobalAlloc(GMEM_MOVEABLE, bytes.len()).ok()?);
            let at = GlobalLock(memory.0).cast::<u8>();
            if at.is_null() {
                return None;
            }
            at.copy_from_nonoverlapping(bytes.as_ptr(), bytes.len());
            let _ = GlobalUnlock(memory.0);
            Some(memory)
        }
    }
}

impl Drop for Memory {
    fn drop(&mut self) {
        let _ = unsafe { GlobalFree(Some(self.0)) };
    }
}

/// The clipboard, ours until this is dropped.
struct Clipboard;

impl Clipboard {
    fn open(owner: Option<HWND>) -> Result<Clipboard, String> {
        let open = || unsafe { OpenClipboard(owner) }.is_ok();
        patiently(open).then_some(Clipboard).ok_or("Clipboard In Use".into())
    }
}

/// Whatever else looks at the clipboard has it open for a moment, right after every change.
fn patiently(mut attempt: impl FnMut() -> bool) -> bool {
    (0..10).any(|i| {
        thread::sleep(Duration::from_millis(if i == 0 { 0 } else { 15 }));
        attempt()
    })
}

impl Drop for Clipboard {
    fn drop(&mut self) {
        let _ = unsafe { CloseClipboard() };
    }
}

/// A file in the Recycle Bin.
#[derive(Clone, Debug, PartialEq)]
pub struct Trashed {
    /// where it was
    pub file: PathBuf,
    /// where Windows keeps it now
    data: PathBuf,
    /// when it was deleted, and when it was made
    pub when: SystemTime,
    pub made: SystemTime,
    pub size: u64,
}

/// Moves a file to the Recycle Bin. Where there is none, on a network drive for example, Windows asks whether to delete the file
/// for good; it is None if that is what happened. One whose path is too long for the bin stays. Nothing else may have the file open.
pub fn trash(file: &Path) -> Result<Option<Trashed>, String> {
    let file = std::path::absolute(file).map_err(|e| e.to_string())?;
    if file.is_dir() {
        // never everything that is in it
        return Err("Not A File".into());
    }
    if in_bin(&file) {
        // it would lose the note about it, or be deleted for good
        return Err("Already Deleted".into());
    }
    let _com = Apartment::enter();
    let seen = Rc::default();
    let long = file.as_os_str().encode_wide().count() >= 260;
    let deleted = unsafe { delete(&file, Witness { seen: Rc::clone(&seen), long }) }.map_err(|e| e.code()).and_then(|()| seen.take().unwrap_or(Ok(None)));
    if long && file.exists() && !matches!(deleted, Err(COPYENGINE_E_SHARING_VIOLATION_SRC)) {
        return Err("Path Too Long To Recycle".into());
    }
    let data = deleted.map_err(reason)?;
    if file.exists() {
        return Err("Cancelled".into());
    }
    // spelled the way the page of the bin has it
    let data = data.map(|data| find(&data).map_or(data, |there| there.data));
    Ok(data.map(|data| {
        let note = note_about(&data).and_then(|note| read_note(&std::fs::read(note).ok()?));
        let (now, meta) = (SystemTime::now(), data.metadata().ok());
        let made = meta.as_ref().and_then(|meta| meta.modified().ok()).unwrap_or(now);
        Trashed { file, data, when: note.map_or(now, |note| note.when), made, size: meta.map_or(0, |meta| meta.len()) }
    }))
}

unsafe fn delete(file: &Path, witness: Witness) -> Answer<()> {
    let job: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_INPROC_SERVER)?;
    job.SetOperationFlags(FOFX_RECYCLEONDELETE | FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI | FOF_WANTNUKEWARNING)?;
    if !window().is_invalid() {
        job.SetOwnerWindow(window())?;
    }
    let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(file), None)?;
    job.DeleteItem(&item, &IFileOperationProgressSink::from(witness))?;
    job.PerformOperations()
}

impl Trashed {
    /// What to play and to take pictures from. It has a name of its own there, "$Rxyz.mp4", so this is also what tells two of them apart.
    pub fn data(&self) -> &Path {
        &self.data
    }

    /// Whether the bin still has it.
    pub fn is_there(&self) -> bool {
        self.data.exists()
    }

    /// Whether somebody else has taken it out of the bin, or emptied that. One whose drive isn't there is in it still.
    pub fn is_gone(&self) -> bool {
        !self.data.try_exists().unwrap_or(true) && !self.is_away()
    }

    /// Whether the drive isn't there that has this bin, or the folder on a server.
    fn is_away(&self) -> bool {
        let _quiet = Quiet::new();
        let Some(top) = self.data.ancestors().find(|dir| !in_bin(dir)).filter(|_| in_bin(&self.data)) else { return false };
        // a drive that has no letter but a folder leaves that behind
        let is_drive = || top.parent().is_none() || is_far(top) || disks().iter().flatten().any(|root| spelled(root) == spelled(&top.join("")));
        !(top.is_dir() && is_drive())
    }

    /// Out of the bin, which keeps its note about the file. Its folder may have to be made again.
    fn leave(&self, made: &mut Made) -> Result<(), String> {
        let folder = self.file.parent().map_or(Ok(()), |dir| made.folder(dir, reason_of));
        let left = folder.and_then(|()| {
            let (from, to) = (HSTRING::from(self.data.as_path()), HSTRING::from(self.place().as_path()));
            unsafe { MoveFileExW(&from, &to, MOVEFILE_COPY_ALLOWED) }.map_err(|e| reason(e.code()))
        });
        left.map_err(|why| if self.is_away() { NO_DRIVE.into() } else { why })
    }

    /// And in again, under the same note.
    fn go_back(&self) {
        patiently(|| unsafe { MoveFileExW(&HSTRING::from(self.place().as_path()), &HSTRING::from(self.data.as_path()), MOVEFILE_COPY_ALLOWED) }.is_ok());
    }

    /// Where it was, spelled the one way that Windows takes for more than 260 characters.
    fn place(&self) -> PathBuf {
        let folder = self.file.parent().and_then(|folder| folder.canonicalize().ok());
        folder.zip(self.file.file_name()).map_or_else(|| self.file.clone(), |(folder, name)| folder.join(name))
    }

    #[cfg(test)]
    pub fn at(file: &Path, data: &Path) -> Trashed {
        let (when, made) = (SystemTime::UNIX_EPOCH, SystemTime::UNIX_EPOCH);
        Trashed { file: file.to_path_buf(), data: data.to_path_buf(), when, made, size: 0 }
    }
}

/// Puts a file back from the Recycle Bin, but never over another one that has its name by now.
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
        let _ = std::fs::remove_file(note);
    }
    bin_changed();
    Ok(())
}

/// Next to "$Rxyz.mp4" the bin has a note called "$Ixyz.mp4", which says what the file was and where.
fn note_about(data: &Path) -> Option<PathBuf> {
    let name = data.file_name()?.to_str()?.strip_prefix("$R")?;
    Some(data.with_file_name(format!("$I{name}")))
}

/// The user's own part of one disk's bin.
struct Bin {
    dir: PathBuf,
    /// The ways to that disk: whatever is in the bin was somewhere under one of them.
    roots: Vec<PathBuf>,
    /// it lies on a server
    far: bool,
}

/// Each user's part of a bin goes by this number.
fn own_number() -> Option<String> {
    // SAFETY: the room holds the longest number there is, and the text is ours to free
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).ok()?;
        let (mut room, mut length) = ([0_u64; 16], 0);
        let read = GetTokenInformation(token, TokenUser, Some(room.as_mut_ptr().cast()), size_of_val(&room) as u32, &mut length);
        let _ = CloseHandle(token);
        read.ok()?;
        let user = &*room.as_ptr().cast::<TOKEN_USER>();
        let mut text = PWSTR::null();
        ConvertSidToStringSidW(user.User.Sid, &mut text).ok()?;
        let number = text.to_string().ok();
        let _ = LocalFree(Some(HLOCAL(text.0.cast())));
        number
    }
}

/// Every disk that is in this computer or plugged into it, by all the paths that lead to it. Drives of a network aren't among them, so
/// none of those is waited for.
fn disks() -> Vec<Vec<PathBuf>> {
    const REMOVABLE: u32 = 2;
    const FIXED: u32 = 3;
    let mut found = Vec::new();
    let mut name = [0_u16; 64];
    unsafe {
        let Ok(search) = FindFirstVolumeW(&mut name) else { return found };
        loop {
            let disk = HSTRING::from_wide(&name[..name.iter().position(|c| *c == 0).unwrap_or(0)]);
            if [REMOVABLE, FIXED].contains(&GetDriveTypeW(&disk)) {
                let (mut paths, mut length) = (vec![0_u16; 4096], 0);
                if GetVolumePathNamesForVolumeNameW(&disk, Some(&mut paths), &mut length).is_ok() {
                    let paths: Vec<PathBuf> = paths.split(|c| *c == 0).take_while(|path| !path.is_empty()).map(|path| OsString::from_wide(path).into()).collect();
                    found.extend((!paths.is_empty()).then_some(paths));
                }
            }
            if FindNextVolumeW(search, &mut name).is_err() {
                break;
            }
        }
        let _ = FindVolumeClose(search);
    }
    found
}

/// The same with its last name as that is on the disk, whatever letters somebody else has written it in. A link has the name of what it
/// leads to there, which isn't meant.
fn as_on_disk(path: &Path) -> PathBuf {
    let same = |real: &Path| Some(path.with_file_name(real.file_name()?)).filter(|real| spelled(real) == spelled(path));
    path.canonicalize().ok().and_then(|real| same(&real)).unwrap_or_else(|| path.to_path_buf())
}

fn bins() -> Vec<Bin> {
    let Some(number) = own_number() else { return Vec::new() };
    let within = |top: &Path| top.join("$Recycle.Bin").join(&number);
    let near = disks().into_iter().map(|roots| Bin { dir: within(&roots[0]), roots, far: false });
    // a Videos folder that was moved to a server has a bin of its own in it
    let far = videos().filter(|dir| is_far(dir)).map(|dir| Bin { dir: within(&dir), roots: vec![dir], far: true });
    near.chain(far).collect()
}

/// Whether it lies on a server, which isn't asked.
fn is_far(path: &Path) -> bool {
    const REMOTE: u32 = 4;
    match path.components().next() {
        Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_)) => unsafe { GetDriveTypeW(&HSTRING::from(path.components().take(2).collect::<PathBuf>().as_path())) == REMOTE },
        _ => true,
    }
}

/// What a note in the bin says.
#[derive(Debug, PartialEq)]
struct Note {
    file: PathBuf,
    when: SystemTime,
}

/// Which kind it is, the file's size, when it was deleted, and since Windows 10 how many letters the path has; then the path in UTF-16,
/// with a zero at its end. Before that there was always room for 260 letters.
fn read_note(bytes: &[u8]) -> Option<Note> {
    let number = |at: usize| Some(u64::from_le_bytes(bytes.get(at..at + 8)?.try_into().ok()?));
    let path = match number(0)? {
        1 => bytes.get(24..)?,
        2 => {
            let letters = u32::from_le_bytes(bytes.get(24..28)?.try_into().ok()?) as usize;
            bytes.get(28..)?.get(..letters.checked_mul(2)?)?
        }
        _ => return None,
    };
    let letters: Vec<u16> = path.as_chunks::<2>().0.iter().map(|two| u16::from_le_bytes(*two)).take_while(|letter| *letter != 0).collect();
    Some(Note { file: OsString::from_wide(&letters).into(), when: moment(number(16)?)? })
}

/// Windows counts tenths of a microsecond from the year 1601.
fn moment(since_1601: u64) -> Option<SystemTime> {
    let since = since_1601.checked_sub(116_444_736_000_000_000)?;
    SystemTime::UNIX_EPOCH.checked_add(Duration::new(since / 10_000_000, (since % 10_000_000) as u32 * 100))
}

/// Whether a path is one that Explorer would write, "C:\folder\clip.mp4" or "\\server\share\clip.mp4": no way back up, no device, no
/// stream of another file, nothing that Windows reads otherwise than it is written.
fn is_plain(path: &Path) -> bool {
    let mut parts = path.components();
    let disk = matches!(parts.next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_) | Prefix::UNC(..)));
    let is_name = |name: &str| !name.ends_with(['.', ' ']) && !name.contains(|c: char| c.is_control() || "<>:\"/|?*".contains(c));
    // half a letter may be in a name, but nothing else that may not be in one goes by beside it
    let named = |part: Component| matches!(part, Component::Normal(name) if is_name(&name.to_string_lossy()));
    disk && parts.next() == Some(Component::RootDir) && parts.clone().next().is_some() && parts.all(named)
}

/// Where a file that lies in this disk's bin was. What never was on the disk has no place there: it had another letter then.
fn on_this_disk(was: &Path, roots: &[PathBuf]) -> Option<PathBuf> {
    let is_within = |path: &Path, dir: &Path| rebased(path, dir, dir).is_some();
    if roots.iter().any(|root| is_within(was, root)) {
        return Some(was.to_path_buf());
    }
    let has_letter = |path: &Path| matches!(path.components().next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_)));
    if !has_letter(was) {
        return None;
    }
    // a folder elsewhere may lead to this disk
    let real = was.ancestors().skip(1).filter(|_| !is_far(was)).find_map(|dir| dir.canonicalize().ok());
    if real.is_some_and(|real| roots.iter().any(|root| root.canonicalize().is_ok_and(|root| is_within(&real, &root)))) {
        return Some(was.to_path_buf());
    }
    let root = roots.iter().find(|root| has_letter(root) && root.parent().is_none())?;
    Some(root.join(was.components().skip(2).collect::<PathBuf>()))
}

impl Bin {
    /// It is called "$Recycle.Bin" on one disk and "$RECYCLE.BIN" on another. Asks the disk.
    fn named_by_disk(self) -> Bin {
        let dir = self.dir.parent().zip(self.dir.file_name()).map(|(bin, number)| as_on_disk(bin).join(number));
        Bin { dir: dir.unwrap_or_default(), ..self }
    }

    /// Whether these are two folders and no links that lead elsewhere.
    fn is_there(&self) -> bool {
        self.dir.ancestors().take(2).all(|dir| std::fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir()))
    }

    /// What lies there and what its note says of it, if both go together. A folder that was deleted as a whole is none of ours, nor is
    /// anything in it. One that is said to have been in the bin would go back to where nobody finds it.
    fn look_at(&self, data: &Path) -> Option<Trashed> {
        /// more than the longest path takes
        const MOST: u64 = 70_000;
        if data.parent() != Some(&self.dir) || !is_video(data) {
            return None;
        }
        let meta = std::fs::symlink_metadata(data).ok().filter(|m| m.is_file())?;
        let mut bytes = Vec::new();
        std::fs::File::open(note_about(data)?).ok()?.take(MOST).read_to_end(&mut bytes).ok()?;
        let note = read_note(&bytes).filter(|note| is_plain(&note.file) && is_video(&note.file))?;
        let ending = |path: &Path| path.extension().map(|e| e.to_string_lossy().to_lowercase());
        if ending(&note.file) != ending(data) {
            return None;
        }
        let file = on_this_disk(&note.file, &self.roots).filter(|file| !in_bin(file) && may_touch(file) && is_clip(file, data))?;
        Some(Trashed { file, data: data.to_path_buf(), when: note.when, made: meta.modified().ok()?, size: meta.len() })
    }

    fn videos(&self) -> Vec<Trashed> {
        let read = self.is_there().then(|| std::fs::read_dir(&self.dir).ok()).flatten();
        read.into_iter().flatten().flatten().filter_map(|e| self.look_at(&e.path())).collect()
    }
}

/// While it is held nobody is asked to put a disk into an empty drive.
struct Quiet(THREAD_ERROR_MODE);
impl Quiet {
    fn new() -> Quiet {
        let mut before = THREAD_ERROR_MODE::default();
        let _ = unsafe { SetThreadErrorMode(SEM_FAILCRITICALERRORS, Some(&mut before)) };
        Quiet(before)
    }
}
impl Drop for Quiet {
    fn drop(&mut self) {
        let _ = unsafe { SetThreadErrorMode(self.0, None) };
    }
}

/// Every video in the bins of all disks, the one that was deleted last first. Asks the disks, so not on the window's own thread.
pub fn list() -> Result<Vec<Trashed>, Closed> {
    /// a server that is gone isn't waited for any longer
    const PATIENCE: Duration = Duration::from_secs(3);
    let _quiet = Quiet::new();
    let look = |bin: Bin| {
        if !bin.far {
            return bin.named_by_disk().videos();
        }
        let (tx, answer) = channel();
        let _ = thread::Builder::new().spawn(move || tx.send(bin.named_by_disk().videos()));
        answer.recv_timeout(PATIENCE).unwrap_or_default()
    };
    let mut found: Vec<Trashed> = bins().into_iter().flat_map(look).collect();
    found.sort_by_key(|trashed| std::cmp::Reverse(trashed.when));
    Ok(found)
}

/// The one that lies there, if it is a video that was deleted. It is spelled as `list` does it, however it is asked for.
pub fn find(data: &Path) -> Option<Trashed> {
    find_in(bins(), data)
}

fn find_in(bins: Vec<Bin>, data: &Path) -> Option<Trashed> {
    let dir = spelled(data.parent()?);
    let bin = bins.into_iter().find(|bin| spelled(&bin.dir) == dir)?.named_by_disk();
    let data = as_on_disk(&bin.dir.join(data.file_name()?));
    bin.is_there().then(|| bin.look_at(&data)).flatten()
}

/// Deletes it for good: this very file, and not another one that has its name in the bin since. The file goes first, so that one that
/// can't still has its note. Nobody may have it open.
pub fn purge(trashed: &Trashed) -> Result<(), String> {
    let _quiet = Quiet::new();
    let data = &trashed.data;
    if trashed.is_gone() {
        return Ok(());
    }
    let because = |why: String| if trashed.is_away() { NO_DRIVE.into() } else { why };
    let known = |t: &Trashed| (t.data.clone(), spelled(&t.file), t.when, t.made, t.size);
    if find(data).is_none_or(|now| known(&now) != known(trashed)) {
        return Err(because("File Not Found".into()));
    }
    let gone = std::fs::remove_file(data).or_else(|why| {
        // a disk that isn't NTFS keeps what can only be read
        let mut may = std::fs::metadata(data)?.permissions();
        if !may.readonly() || why.kind() != ErrorKind::PermissionDenied {
            return Err(why);
        }
        let before = may.clone();
        #[allow(clippy::permissions_set_readonly_false)]
        may.set_readonly(false);
        std::fs::set_permissions(data, may)?;
        std::fs::remove_file(data).inspect_err(|_| _ = std::fs::set_permissions(data, before))
    });
    gone.map_err(|e| because(reason_of(&e)))?;
    if let Some(note) = note_about(data) {
        let _ = std::fs::remove_file(note);
    }
    bin_changed();
    Ok(())
}

/// The bin on the desktop looks full or empty as it was before until it is told. An open window of it sees for itself.
fn bin_changed() {
    #[link(name = "shell32", kind = "raw-dylib")]
    extern "system" {
        fn SHUpdateRecycleBinIcon();
    }
    let _com = Apartment::enter();
    unsafe { SHUpdateRecycleBinIcon() };
}

/// In the fewest words, for the screen.
fn reason(code: HRESULT) -> String {
    let is = |list: &[HRESULT]| list.contains(&code);
    if is(&[COPYENGINE_E_SHARING_VIOLATION_SRC, ERROR_SHARING_VIOLATION.to_hresult()]) {
        "File In Use".into()
    } else if is(&[COPYENGINE_E_ACCESS_DENIED_SRC, ERROR_ACCESS_DENIED.to_hresult()]) {
        "No Access".into()
    } else if is(&[COPYENGINE_E_PATH_NOT_FOUND_SRC, ERROR_FILE_NOT_FOUND.to_hresult(), ERROR_PATH_NOT_FOUND.to_hresult()]) {
        "File Not Found".into()
    } else if is(&[ERROR_ALREADY_EXISTS.to_hresult()]) {
        "File Name Taken".into()
    } else if is(&[ERROR_DISK_FULL.to_hresult()]) {
        "Disk Full".into()
    } else {
        format!("Windows Error {:#010x}", code.0)
    }
}

fn reason_of(error: &std::io::Error) -> String {
    reason(HRESULT::from_win32(error.raw_os_error().unwrap_or_default() as u32))
}

/// Is told how the deletion went, and what the file is called inside the bin.
#[implement(IFileOperationProgressSink)]
struct Witness {
    seen: Rc<RefCell<Option<Result<Option<PathBuf>, HRESULT>>>>,
    /// Its path has more than 260 characters. Where Windows is set up for those, its bin still isn't, and it deletes such a file
    /// for good without asking.
    long: bool,
}

impl IFileOperationProgressSink_Impl for Witness_Impl {
    fn PostDeleteItem(&self, _: u32, _: Ref<IShellItem>, code: HRESULT, item: Ref<IShellItem>) -> Answer<()> {
        let path = |item: &IShellItem| unsafe {
            let name = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
            let path = PathBuf::from(OsString::from_wide(name.as_wide()));
            CoTaskMemFree(Some(name.0.cast()));
            Some(path)
        };
        self.seen.replace(Some(if code.is_ok() { Ok(item.as_ref().and_then(path)) } else { Err(code) }));
        Ok(())
    }

    fn StartOperations(&self) -> Answer<()> {
        Ok(())
    }
    fn FinishOperations(&self, _: HRESULT) -> Answer<()> {
        Ok(())
    }
    fn PreRenameItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR) -> Answer<()> {
        Ok(())
    }
    fn PostRenameItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR, _: HRESULT, _: Ref<IShellItem>) -> Answer<()> {
        Ok(())
    }
    fn PreMoveItem(&self, _: u32, _: Ref<IShellItem>, _: Ref<IShellItem>, _: &PCWSTR) -> Answer<()> {
        Ok(())
    }
    fn PostMoveItem(&self, _: u32, _: Ref<IShellItem>, _: Ref<IShellItem>, _: &PCWSTR, _: HRESULT, _: Ref<IShellItem>) -> Answer<()> {
        Ok(())
    }
    fn PreCopyItem(&self, _: u32, _: Ref<IShellItem>, _: Ref<IShellItem>, _: &PCWSTR) -> Answer<()> {
        Ok(())
    }
    fn PostCopyItem(&self, _: u32, _: Ref<IShellItem>, _: Ref<IShellItem>, _: &PCWSTR, _: HRESULT, _: Ref<IShellItem>) -> Answer<()> {
        Ok(())
    }
    fn PreDeleteItem(&self, flags: u32, _: Ref<IShellItem>) -> Answer<()> {
        let recycles = flags & TSF_DELETE_RECYCLE_IF_POSSIBLE.0 as u32 != 0;
        if self.long && !recycles { Err(E_ABORT.into()) } else { Ok(()) }
    }
    fn PreNewItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR) -> Answer<()> {
        Ok(())
    }
    fn PostNewItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR, _: &PCWSTR, _: u32, _: HRESULT, _: Ref<IShellItem>) -> Answer<()> {
        Ok(())
    }
    fn UpdateProgress(&self, _: u32, _: u32) -> Answer<()> {
        Ok(())
    }
    fn ResetTimer(&self) -> Answer<()> {
        Ok(())
    }
    fn PauseTimer(&self) -> Answer<()> {
        Ok(())
    }
    fn ResumeTimer(&self) -> Answer<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::Color32;
    use std::os::windows::fs::OpenOptionsExt;
    use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};

    /// A folder of our own, gone at the end of the test.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(test: &str) -> Scratch {
            let folder = std::env::temp_dir().join(format!("mvp {test} {}", std::process::id()));
            std::fs::create_dir_all(&folder).unwrap();
            Scratch(folder)
        }

        fn file(&self, content: &str) -> PathBuf {
            let file = self.0.join("Clip #1 日本.mp4");
            std::fs::write(&file, content).unwrap();
            file
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn what_an_update_put_aside_goes_once_nobody_runs_from_it() {
        use std::os::windows::process::CommandExt;
        let scratch = Scratch::new("aside");
        let there = || std::fs::read_dir(&scratch.0).unwrap().count();
        for name in ["mvp.exe", "libmpv-2.dll.639021234567890123.old", "mine.old", "mine.v2.old"] {
            std::fs::write(scratch.0.join(name), "x").unwrap();
        }
        let old = scratch.0.join("mvp.exe.639021234567890123.old");
        std::fs::copy(r"C:\Windows\System32\PING.EXE", scratch.0.join("runs.exe")).unwrap();
        // CREATE_NO_WINDOW
        let mut running = Command::new(scratch.0.join("runs.exe")).args(["-n", "60", "127.0.0.1"]).stdout(std::process::Stdio::null()).creation_flags(0x0800_0000).spawn().unwrap();
        std::fs::rename(scratch.0.join("runs.exe"), &old).unwrap();
        clear_old_in(&scratch.0);
        assert_eq!((there(), old.exists()), (5, true));
        running.kill().unwrap();
        running.wait().unwrap();
        let new = scratch.0.join("swscale-9.dll.new");
        std::fs::write(&new, "x").unwrap();
        clear_old_in(&scratch.0);
        assert!(old.exists(), "an update is at work");
        std::fs::remove_file(&new).unwrap();
        let since = std::time::Instant::now();
        while old.exists() && since.elapsed() < Duration::from_secs(10) {
            clear_old_in(&scratch.0);
            thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(there(), 3, "the player itself, and what isn't an update's");
        assert_eq!(why(&std::io::Error::from_raw_os_error(112)), "Disk Full");
    }

    #[test]
    fn a_deleted_file_comes_back_as_it_was() {
        let scratch = Scratch::new("undo");
        let file = scratch.file("first");
        let written = file.metadata().unwrap().modified().unwrap();
        let trashed = trash(&file).unwrap().expect("this drive has a Recycle Bin");
        let note = note_about(&trashed.data).unwrap();
        assert!(!file.exists() && trashed.data.exists() && note.exists());

        // a virus scanner looks at what has just moved
        let open = std::fs::OpenOptions::new().read(true).share_mode(1).open(&trashed.data).unwrap();
        assert_eq!(restore(&trashed), Err("File In Use".into()));
        drop(open);

        // another clip has taken the name since
        std::fs::write(&file, "second").unwrap();
        assert_eq!(restore(&trashed), Err("File Name Taken".into()));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "second");

        // even the folder is gone
        std::fs::remove_dir_all(&scratch.0).unwrap();
        assert_eq!(restore(&trashed), Ok(()));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "first");
        assert_eq!(file.metadata().unwrap().modified().unwrap(), written);
        assert!(!trashed.data.exists() && !note.exists(), "nothing of it stays in the bin");
        assert_eq!(restore(&trashed), Err("File Not Found".into()));
    }

    #[test]
    fn of_two_files_with_the_same_name_the_right_one_comes_back() {
        let scratch = Scratch::new("twice");
        let [first, second] = ["first", "second"].map(|content| trash(&scratch.file(content)).unwrap().unwrap());
        assert_eq!(first.file, second.file);
        assert_eq!(restore(&first), Ok(()));
        assert_eq!(std::fs::read_to_string(&first.file).unwrap(), "first");
        assert_eq!(restore(&second), Err("File Name Taken".into()));
        std::fs::remove_file(&first.file).unwrap();
        assert_eq!(restore(&second), Ok(()));
        assert_eq!(std::fs::read_to_string(&second.file).unwrap(), "second");
    }

    #[test]
    fn several_come_back_together_or_not_at_all() {
        let scratch = Scratch::new("together");
        let all = ["one", "two", "three"].map(|name| {
            let file = scratch.0.join(format!("{name}.mp4"));
            std::fs::write(&file, name).unwrap();
            trash(&file).unwrap().unwrap()
        });
        let notes = all.each_ref().map(|trashed| note_about(&trashed.data).unwrap());
        // the last of them can't: the bin has the others again as if nothing had been
        std::fs::write(&all[2].file, "another").unwrap();
        assert_eq!(restore_all(&all), Err("File Name Taken".into()));
        assert!(all.iter().all(Trashed::is_there) && notes.iter().all(|note| note.exists()));
        assert!(!all[0].file.exists() && !all[1].file.exists());
        assert_eq!(std::fs::read_to_string(&all[2].file).unwrap(), "another");
        std::fs::remove_file(&all[2].file).unwrap();
        assert_eq!(restore_all(&all), Ok(()));
        assert_eq!(all.each_ref().map(|trashed| std::fs::read_to_string(&trashed.file).unwrap()), ["one", "two", "three"]);
        assert!(!all.iter().any(Trashed::is_there) && !notes.iter().any(|note| note.exists()));
    }

    #[test]
    fn a_path_beyond_260_characters_comes_back_or_stays() {
        let scratch = Scratch::new("long");
        let folder = (0..6).fold(scratch.0.clone(), |folder, i| folder.join(format!("{}{i}", "deeper ".repeat(7))));
        std::fs::create_dir_all(&folder).unwrap();
        let file = folder.join("clip.mp4");
        assert!(file.as_os_str().len() > 300);
        std::fs::write(&file, "far away").unwrap();
        // it depends on how Windows is set up whether the bin takes it, but it is never gone for good
        match trash(&file) {
            Ok(trashed) => {
                assert!(!file.exists());
                assert_eq!(restore(&trashed.expect("in the bin")), Ok(()));
            }
            Err(why) => assert_eq!(why, "Path Too Long To Recycle"),
        }
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "far away");
    }

    #[test]
    fn a_file_that_cannot_go_says_why() {
        let scratch = Scratch::new("in use");
        let file = scratch.file("open");
        // open for reading only, as another program would have it
        let open = std::fs::OpenOptions::new().read(true).share_mode(1).open(&file).unwrap();
        assert_eq!(trash(&file), Err("File In Use".into()));
        assert!(file.exists());
        drop(open);
        assert_eq!(trash(&scratch.0.join("gone.mp4")), Err("File Not Found".into()));
        assert_eq!(trash(&scratch.0), Err("Not A File".into()));
        assert_eq!(copy_files(&[scratch.0.join("gone.mp4")]), Err("File Not Found".into()));
    }

    #[test]
    fn a_clip_that_is_moved_never_takes_the_place_of_another() {
        let scratch = Scratch::new("move");
        let file = scratch.file("first");
        let dir = scratch.0.join("Best");
        std::fs::create_dir(&dir).unwrap();
        let written = file.metadata().unwrap().modified().unwrap();
        let there = move_into(&file, &dir).unwrap();
        assert_eq!((there.clone(), file.exists()), (dir.join(file.file_name().unwrap()), false));
        assert_eq!(there.metadata().unwrap().modified().unwrap(), written);
        // another one of that name gets a number
        let second = scratch.file("second");
        let numbered = move_into(&second, &dir).unwrap();
        assert_ne!(numbered, there);
        assert_eq!([&there, &numbered].map(|file| std::fs::read_to_string(file).unwrap()), ["first", "second"]);
        // and back, as long as nobody has taken the place
        assert_eq!(move_to(&there, &file), Ok(()));
        assert_eq!(move_to(&numbered, &file), Err("File Name Taken".into()));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "first");
        assert_eq!(move_into(&scratch.0.join("gone.mp4"), &dir), Err("File Not Found".into()));
    }

    fn note(kind: u64, path: &str) -> Vec<u8> {
        let letters: Vec<u16> = path.encode_utf16().chain([0]).collect();
        let mut bytes = [kind, 22, 134_113_536_000_000_000].map(u64::to_le_bytes).concat();
        if kind == 2 {
            bytes.extend((letters.len() as u32).to_le_bytes());
        }
        bytes.extend(letters.iter().flat_map(|letter| letter.to_le_bytes()));
        if kind == 1 {
            bytes.resize(544, 0);
        }
        bytes
    }

    #[test]
    fn a_note_says_the_same_in_both_kinds() {
        let file = "C:\\Clips\\Clip #1 日本.mp4";
        let read = read_note(&note(2, file)).unwrap();
        assert_eq!(read.file, Path::new(file));
        assert_eq!(read_note(&note(1, file)), Some(read));
    }

    #[test]
    fn a_broken_note_says_nothing() {
        let whole = note(2, "C:\\a.mp4");
        assert!((0..whole.len()).all(|end| read_note(&whole[..end]).is_none()));
        for kind in [0, 3, u64::MAX] {
            assert_eq!(read_note(&note(kind, "C:\\a.mp4")), None);
        }
        // a length beyond the end, one that doesn't fit, and dates that aren't any
        for (at, bytes) in [(24, [0xFF; 4]), (24, [0, 0, 0, 0x80])] {
            let mut wrong = whole.clone();
            wrong[at..at + 4].copy_from_slice(&bytes);
            assert_eq!(read_note(&wrong), None);
        }
        for date in [0, 1, u64::MAX] {
            let mut wrong = whole.clone();
            wrong[16..24].copy_from_slice(&u64::to_le_bytes(date));
            assert_eq!(read_note(&wrong), None, "{date}");
        }
    }

    #[test]
    fn only_a_path_that_is_what_it_says_is_taken() {
        for good in ["C:\\a.mp4", "d:\\Clips\\Clip 1.2 (日本).MKV", "\\\\server\\share\\Videos\\a.mp4"] {
            assert!(is_plain(Path::new(good)), "{good}");
        }
        for bad in [
            "", "a.mp4", "\\a.mp4", "C:a.mp4", "C:\\", "C:\\Clips\\..\\a.mp4", "\\\\?\\C:\\a.mp4", "\\\\.\\C:\\a.mp4", "\\\\?\\UNC\\server\\share\\a.mp4", "\\\\.\\pipe\\a.mp4", "C:\\Clips.\\a.mp4",
            "C:\\Clips \\a.mp4", "C:\\a.txt:b.mp4", "C:\\a\u{1}.mp4", "C:\\a?.mp4", "\\\\server\\share\\",
        ] {
            assert!(!is_plain(Path::new(bad)), "{bad}");
        }
    }

    #[test]
    fn a_file_comes_back_to_the_disk_it_lies_on() {
        let roots = |all: &[&str]| all.iter().map(PathBuf::from).collect::<Vec<_>>();
        let back = |was: &str, all: &[&str]| on_this_disk(Path::new(was), &roots(all)).map(|p| p.to_string_lossy().into_owned());
        assert_eq!(back("C:\\Clips\\a.mp4", &["c:\\"]), Some("C:\\Clips\\a.mp4".into()));
        assert_eq!(back("C:\\Mounted\\Disk\\a.mp4", &["C:\\Mounted\\Disk\\"]), Some("C:\\Mounted\\Disk\\a.mp4".into()));
        assert_eq!(back("E:\\Clips\\a.mp4", &["C:\\Mounted\\Disk\\", "F:\\"]), Some("F:\\Clips\\a.mp4".into()), "it had another letter");
        assert_eq!(back("C:\\Users\\a.mp4", &["C:\\Mounted\\Disk\\"]), None);
        assert_eq!(back("\\\\server\\share\\a.mp4", &["D:\\"]), None);
    }
    /// The one that lies there, as the page has it.
    fn listed(trashed: &Trashed) -> Option<Trashed> {
        list().unwrap().into_iter().find(|t| t.data == trashed.data)
    }

    fn is_whole(trashed: &Trashed) -> [bool; 2] {
        [trashed.data.exists(), note_about(&trashed.data).unwrap().exists()]
    }

    #[test]
    fn what_was_deleted_is_listed_with_its_name_and_its_day() {
        let scratch = Scratch::new("listed");
        let two = ["first", "the second"].map(|content| trash(&scratch.file(content)).unwrap().unwrap());
        for trashed in &two {
            let there = listed(trashed).expect("it is in the bin");
            assert_eq!((there.when, there.made, there.size), (trashed.when, trashed.made, trashed.size));
            assert_eq!(there.file.file_name(), trashed.file.file_name());
            assert!(there.when.elapsed().is_ok_and(|ago| ago < Duration::from_secs(60)));
            assert_eq!(find(&there.data), Some(there));
        }
        assert!(list().unwrap().iter().all(|t| may_touch(&t.file)), "nobody else's are seen");
        for trashed in &two {
            restore(trashed).unwrap();
            assert_eq!((listed(trashed), find(&trashed.data)), (None, None));
            std::fs::remove_file(&trashed.file).unwrap();
        }
    }

    /// The same path as somebody else may write it.
    fn in_other_letters(path: &Path) -> PathBuf {
        let text = path.to_str().unwrap();
        let bin = text.find("\\$R").unwrap() + 1..text.find("\\S-1-").unwrap();
        [text.replace(&text[bin.clone()], &text[bin.clone()].to_uppercase()), text.to_lowercase()].into_iter().find(|other| other != text).unwrap().into()
    }

    #[test]
    fn a_clip_in_the_bin_is_known_in_whatever_letters_it_is_asked_for() {
        let scratch = Scratch::new("letters");
        let there = listed(&trash(&scratch.file("kept")).unwrap().unwrap()).unwrap();
        for other in [in_other_letters(&there.data), there.data.to_str().unwrap().to_lowercase().into()] {
            assert!(other != there.data && other.exists());
            assert_eq!(find(&other).as_ref(), Some(&there), "and is then spelled as on the page");
            // but only what is on the page goes for good
            assert!(purge(&Trashed { data: other, ..there.clone() }).is_err());
        }
        assert_eq!((is_whole(&there), purge(&there)), ([true; 2], Ok(())));
    }

    #[test]
    fn a_bin_is_called_what_it_is_called_on_its_disk() {
        for name in ["$RECYCLE.BIN", "$Recycle.Bin"] {
            let scratch = Scratch::new("other disk");
            let dir = scratch.0.join(name).join("S-1-5-21");
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("$RAAAAAA.mp4"), "far").unwrap();
            std::fs::write(dir.join("$IAAAAAA.mp4"), note(2, scratch.0.join("Clip.mp4").to_str().unwrap())).unwrap();
            let bin = || Bin { dir: scratch.0.join("$Recycle.Bin").join("S-1-5-21"), roots: vec![scratch.0.clone()], far: false };
            let all = bin().named_by_disk().videos();
            assert_eq!(all.iter().map(|t| t.data.to_str().unwrap()).collect::<Vec<_>>(), [dir.join("$RAAAAAA.mp4").to_str().unwrap()]);
            for other in ["$Recycle.Bin", "$RECYCLE.BIN", "$recycle.bin"] {
                let found = find_in(vec![bin()], &scratch.0.join(other).join("s-1-5-21").join("$raaaaaa.MP4"));
                assert_eq!(found.as_ref(), all.first(), "{name} as {other}");
            }
        }
        let nowhere = Path::new("C:\\Nowhere\\$Recycle.Bin");
        assert_eq!(as_on_disk(nowhere), nowhere);
    }

    #[test]
    fn only_the_clip_that_is_meant_goes_for_good() {
        let scratch = Scratch::new("purge");
        let [first, second] = ["first", "second"].map(|content| listed(&trash(&scratch.file(content)).unwrap().unwrap()).unwrap());
        assert_eq!(purge(&first), Ok(()));
        assert_eq!((is_whole(&first), is_whole(&second)), ([false; 2], [true; 2]));
        assert_eq!(purge(&first), Ok(()), "what is gone already is no failure");
        // another file, or another day, or another place: something else has that name in the bin since
        let others = [
            Trashed { size: second.size + 1, ..second.clone() },
            Trashed { when: second.when + Duration::from_secs(1), ..second.clone() },
            Trashed { made: second.made + Duration::from_secs(1), ..second.clone() },
            Trashed { file: scratch.0.join("other.mp4"), ..second.clone() },
        ];
        for other in &others {
            assert_eq!(purge(other), Err("File Not Found".into()), "{other:?}");
        }
        assert_eq!(is_whole(&second), [true; 2]);
        assert_eq!(restore(&second), Ok(()));
        assert_eq!(std::fs::read_to_string(&second.file).unwrap(), "second");
    }

    #[test]
    fn nothing_outside_the_bin_is_deleted() {
        let scratch = Scratch::new("outside");
        let file = scratch.file("kept");
        let meta = file.metadata().unwrap();
        let claim = |data: &Path| Trashed { file: file.clone(), data: data.to_path_buf(), when: SystemTime::now(), made: meta.modified().unwrap(), size: meta.len() };
        assert!(purge(&claim(&file)).is_err());
        // not even with a note, or in a folder that looks like one
        let odd = scratch.0.join("$Recycle.Bin").join(own_number().unwrap());
        std::fs::create_dir_all(&odd).unwrap();
        for dir in [&scratch.0, &odd] {
            let data = dir.join("$RAAAAAA.mp4");
            std::fs::copy(&file, &data).unwrap();
            std::fs::write(note_about(&data).unwrap(), note(2, &file.to_string_lossy())).unwrap();
            assert!(purge(&claim(&data)).is_err() && data.exists() && find(&data).is_none());
        }
        assert_eq!(trash(&odd.join("$RAAAAAA.mp4")), Err("Already Deleted".into()));
        assert!(file.exists());
    }

    #[test]
    fn a_file_without_its_note_is_left_alone() {
        let scratch = Scratch::new("orphan");
        let trashed = listed(&trash(&scratch.file("alone")).unwrap().unwrap()).unwrap();
        let (note, kept) = (note_about(&trashed.data).unwrap(), scratch.0.join("note"));
        std::fs::rename(&note, &kept).unwrap();
        assert_eq!((listed(&trashed), purge(&trashed)), (None, Err("File Not Found".into())));
        assert!(trashed.data.exists());
        std::fs::rename(&kept, &note).unwrap();
        assert_eq!(purge(&trashed), Ok(()));
        assert_eq!(is_whole(&trashed), [false; 2]);
    }

    #[test]
    fn a_clip_in_use_stays_in_the_bin() {
        let scratch = Scratch::new("held");
        let trashed = listed(&trash(&scratch.file("open")).unwrap().unwrap()).unwrap();
        let open = std::fs::OpenOptions::new().read(true).share_mode(1).open(&trashed.data).unwrap();
        assert_eq!(purge(&trashed), Err("File In Use".into()));
        assert_eq!((is_whole(&trashed), listed(&trashed).as_ref()), ([true; 2], Some(&trashed)));
        drop(open);
        assert_eq!(purge(&trashed), Ok(()));
        assert_eq!(is_whole(&trashed), [false; 2]);
    }

    #[test]
    fn a_clip_that_can_only_be_read_goes_as_well() {
        let scratch = Scratch::new("read-only");
        let file = scratch.file("fixed");
        let mut may = file.metadata().unwrap().permissions();
        may.set_readonly(true);
        std::fs::set_permissions(&file, may).unwrap();
        let trashed = listed(&trash(&file).unwrap().unwrap()).unwrap();
        assert_eq!(purge(&trashed), Ok(()));
        assert_eq!(is_whole(&trashed), [false; 2]);
    }

    #[test]
    fn a_text_whose_name_ends_like_a_video_is_no_clip() {
        let scratch = Scratch::new("source");
        for name in ["index.ts", "vite.config.mts"] {
            let file = scratch.0.join(name);
            std::fs::write(&file, "export const answer = 42;\n").unwrap();
            let trashed = trash(&file).unwrap().unwrap();
            let there = listed(&trashed);
            restore(&trashed).unwrap();
            assert_eq!(there, None, "{name} would go for good with the clips");
        }
    }

    #[test]
    fn a_picture_that_moves_comes_back_but_is_no_clip_in_the_bin() {
        let scratch = Scratch::new("picture");
        let file = scratch.0.join("logo.gif");
        std::fs::write(&file, "GIF89a").unwrap();
        let trashed = trash(&file).unwrap().unwrap();
        assert_eq!((listed(&trashed), purge(&trashed)), (None, Err("File Not Found".into())));
        assert_eq!(is_whole(&trashed), [true; 2]);
        assert_eq!((restore(&trashed), file.exists()), (Ok(()), true));
    }

    #[test]
    fn a_recording_goes_for_good_but_not_what_is_in_its_place_since() {
        let scratch = Scratch::new("stream");
        let stream: Vec<u8> = (0..188 * 8).map(|i| if i % 188 == 0 { 0x47 } else { 0xFF }).collect();
        let [first, second] = ["clip.ts", "clip.MTS"].map(|name| {
            let file = scratch.0.join(name);
            std::fs::write(&file, &stream).unwrap();
            listed(&trash(&file).unwrap().unwrap()).unwrap_or_else(|| panic!("{name} is a clip"))
        });
        assert_eq!((purge(&first), is_whole(&first)), (Ok(()), [false; 2]));
        // as long and as old as the clip was when it was asked about
        std::fs::write(&second.data, "G".repeat(188) + &"x".repeat(188 * 7)).unwrap();
        std::fs::File::options().write(true).open(&second.data).unwrap().set_modified(second.made).unwrap();
        assert_eq!((listed(&second), purge(&second)), (None, Err("File Not Found".into())));
        assert_eq!(is_whole(&second), [true; 2]);
        restore(&second).unwrap();
    }

    #[test]
    fn a_disk_that_is_gone_has_deleted_nothing() {
        let is_gone = |disk: &String| unsafe { GetDriveTypeW(&HSTRING::from(disk.as_str())) } == 1;
        let disk = ('A'..='Z').rev().map(|letter| format!("{letter}:\\")).find(is_gone).unwrap();
        let data = Path::new(&disk).join("$Recycle.Bin").join(own_number().unwrap()).join("$RAAAAAA.mp4");
        let trashed = Trashed::at(&Path::new(&disk).join("a.mp4"), &data);
        assert!(purge(&trashed).is_err(), "it comes back with the disk");
        assert_eq!((purge(&trashed), restore(&trashed), trashed.is_gone()), (Err(NO_DRIVE.into()), Err(NO_DRIVE.into()), false));
        // this one is there, so somebody else has taken it out
        let data = Path::new("C:\\$RECYCLE.BIN").join(own_number().unwrap()).join("$RMVPTEST.mp4");
        let trashed = Trashed::at(&std::env::temp_dir().join("a.mp4"), &data);
        assert_eq!((purge(&trashed), restore(&trashed), trashed.is_gone()), (Ok(()), Err("File Not Found".into()), true));
    }

    #[test]
    fn a_note_that_leads_into_the_bin_says_nothing() {
        let scratch = Scratch::new("within");
        let trashed = listed(&trash(&scratch.file("kept")).unwrap().unwrap()).unwrap();
        let about = note_about(&trashed.data).unwrap();
        let says = std::fs::read(&about).unwrap();
        let own = scratch.0.file_name().unwrap().to_str().unwrap();
        std::fs::write(&about, note(2, &format!("C:\\$RECYCLE.BIN\\{own}\\a.mp4"))).unwrap();
        let found = (listed(&trashed), find(&trashed.data));
        std::fs::write(&about, says).unwrap();
        assert_eq!((found, restore(&trashed)), ((None, None), Ok(())));
    }

    #[test]
    fn half_a_letter_in_a_name_hides_nothing_else_that_is_in_it() {
        let name = |rest: &str| OsString::from_wide(&[0xD800].into_iter().chain(rest.encode_utf16()).collect::<Vec<u16>>());
        assert!(!is_plain(&Path::new("C:\\").join(name(":b.mp4"))) && !is_plain(&Path::new("C:\\").join(name("?")).join("a.mp4")));
        // Windows lets a file be called that
        let scratch = Scratch::new("half");
        let file = scratch.0.join(name(" a.mp4"));
        std::fs::write(&file, "half").unwrap();
        let trashed = trash(&file).unwrap().unwrap();
        let there = listed(&trashed);
        assert_eq!((restore(&trashed), file.exists()), (Ok(()), true));
        assert_eq!(there.map(|there| there.file.file_name().map(ToOwned::to_owned)), Some(file.file_name().map(ToOwned::to_owned)));
    }

    #[test]
    fn a_folder_that_was_made_for_nothing_goes_again() {
        let scratch = Scratch::new("for nothing");
        let all = ["Best\\Old\\a.mp4", "Kept\\b.mp4", "New\\c.mp4"].map(|name| {
            let file = scratch.0.join(name);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(&file, name).unwrap();
            trash(&file).unwrap().unwrap()
        });
        let there = || ["Best", "Kept", "New"].map(|name| scratch.0.join(name).exists());
        ["Best\\Old", "Best", "New"].iter().for_each(|dir| std::fs::remove_dir(scratch.0.join(dir)).unwrap());
        let open = std::fs::OpenOptions::new().read(true).share_mode(1).open(&all[2].data).unwrap();
        assert_eq!((restore(&all[2]), there()), (Err("File In Use".into()), [false, true, false]));
        assert_eq!((restore_all(&all), there()), (Err("File In Use".into()), [false, true, false]), "nor those of the others");
        assert!(all.iter().all(Trashed::is_there));
        drop(open);
        assert_eq!((restore_all(&all), there()), (Ok(()), [true; 3]));
        assert!(all.iter().all(|trashed| trashed.file.exists()));
    }

    #[test]
    fn a_folder_that_cannot_be_made_again_is_what_is_said() {
        let scratch = Scratch::new("in the way");
        let folder = scratch.0.join("Best");
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join("a.mp4"), "a").unwrap();
        let trashed = trash(&folder.join("a.mp4")).unwrap().unwrap();
        std::fs::remove_dir(&folder).unwrap();
        std::fs::write(&folder, "a file has its name now").unwrap();
        let restored = restore(&trashed);
        let is_there = trashed.is_there();
        std::fs::remove_file(&folder).unwrap();
        restore(&trashed).unwrap();
        assert!(is_there && restored != Err("File Not Found".into()), "the file is where it was");
        assert_eq!(restored, Err("Folder Name Taken".into()));
    }

    #[test]
    fn a_folder_in_the_bin_is_no_clip() {
        let scratch = Scratch::new("folder");
        let folder = scratch.0.join("x.mp4");
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join("in it.mp4"), "in it").unwrap();
        let seen = Rc::default();
        let _com = Apartment::enter();
        unsafe { delete(&folder, Witness { seen: Rc::clone(&seen), long: false }) }.unwrap();
        let data = seen.take().unwrap().unwrap().expect("this drive has a Recycle Bin");
        let trashed = Trashed { data: data.clone(), ..Trashed::at(&folder, &data) };
        assert_eq!((listed(&trashed), find(&data), find(&data.join("in it.mp4"))), (None, None, None));
        assert!(purge(&trashed).is_err() && data.join("in it.mp4").exists());
        assert_eq!(restore(&trashed), Ok(()));
        assert!(folder.join("in it.mp4").exists());
    }

    #[test]
    fn windows_finds_the_file_in_the_list() {
        let file = Path::new("C:\\Clips\\Clip #1 日本.mp4");
        let list = Memory::with(&file_list(&[file.to_path_buf(), "D:\\b.mkv".into()])).unwrap();
        let list = HDROP(list.0 .0);
        assert_eq!(unsafe { DragQueryFileW(list, u32::MAX, None) }, 2);
        let mut name = [0; 260];
        let length = unsafe { DragQueryFileW(list, 0, Some(&mut name)) } as usize;
        assert_eq!(OsString::from_wide(&name[..length]), file.as_os_str());
    }

    /// Two rows of three, every pixel different.
    fn picture() -> ColorImage {
        ColorImage::new([3, 2], (0..6).map(|i| Color32::from_rgb(10 * i, 100 + i, 255 - i)).collect())
    }

    #[test]
    fn a_copied_picture_keeps_every_pixel() {
        let image = picture();
        let png = as_png(&image).unwrap();
        let mut reader = png::Decoder::new(std::io::Cursor::new(png)).read_info().unwrap();
        let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
        reader.next_frame(&mut pixels).unwrap();
        assert_eq!(ColorImage::from_rgb([3, 2], &pixels).pixels(), image.pixels());

        // what Windows makes of the bitmap
        use windows::Win32::Graphics::Gdi::{CreateCompatibleDC, CreateDIBitmap, DeleteDC, GetDC, GetPixel, ReleaseDC, SelectObject, CBM_INIT, DIB_RGB_COLORS};
        let bitmap = as_bitmap(&image);
        assert_eq!(bitmap.len(), 124 + 6 * 4);
        unsafe {
            let (screen, head) = (GetDC(None), bitmap.as_ptr());
            let made = CreateDIBitmap(screen, Some(head.cast()), CBM_INIT as u32, Some(head.add(124).cast()), Some(head.cast()), DIB_RGB_COLORS);
            let dc = CreateCompatibleDC(Some(screen));
            SelectObject(dc, made.into());
            for (i, pixel) in image.pixels().iter().enumerate() {
                let seen = GetPixel(dc, i as i32 % 3, i as i32 / 3).0.to_le_bytes();
                assert_eq!([seen[0], seen[1], seen[2]], [pixel.r(), pixel.g(), pixel.b()]);
            }
            let _ = DeleteDC(dc);
            ReleaseDC(None, screen);
        }
    }

    #[test]
    fn a_clipboard_in_use_is_waited_for() {
        let mut tries = 0;
        let mut free_after = |n| {
            tries = 0;
            let done = patiently(|| {
                tries += 1;
                tries > n
            });
            (done, tries)
        };
        assert_eq!(free_after(0), (true, 1));
        assert_eq!(free_after(3), (true, 4));
        assert_eq!(free_after(100), (false, 10), "but not for ever");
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
