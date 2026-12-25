//! What the player asks of Windows' shell: files and pictures on the clipboard, files in the Recycle Bin and out of it again,
//! Explorer, and links. Any of it may have to wait for a disk or for another program, so call what returns something from a
//! thread of its own, see `on_thread`. The rest sees to that itself.

use std::cell::RefCell;
use std::ffi::{c_void, OsStr, OsString};
use std::io::ErrorKind;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::FileTimesExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::thread;
use std::time::Duration;

use eframe::egui::{ColorImage, Context};
use windows::core::{implement, w, Ref, Result as Answer, HRESULT, HSTRING, PCWSTR};
use windows::Win32::Foundation::{
    GlobalFree, E_ABORT, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, ERROR_DISK_FULL, ERROR_FILE_NOT_FOUND, ERROR_NOT_SAME_DEVICE, ERROR_PATH_NOT_FOUND, ERROR_SHARING_VIOLATION, HANDLE,
    HGLOBAL, HWND,
};
use windows::Win32::Graphics::Gdi::{BITMAPV5HEADER, BI_BITFIELDS, LCS_GM_IMAGES};
use windows::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_COPY_ALLOWED, MOVEFILE_WRITE_THROUGH};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
};
use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatW, SetClipboardData};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Ole::{CF_DIBV5, CF_HDROP};
use windows::Win32::UI::Shell::{
    FileOperation, IFileOperation, IFileOperationProgressSink, IFileOperationProgressSink_Impl, ILCreateFromPathW, ILFree, IShellItem,
    SHCreateItemFromParsingName, SHGetKnownFolderPath, SHOpenFolderAndSelectItems, ShellExecuteExW, COPYENGINE_E_ACCESS_DENIED_SRC, COPYENGINE_E_PATH_NOT_FOUND_SRC,
    COPYENGINE_E_SHARING_VIOLATION_SRC, FOFX_RECYCLEONDELETE, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FOF_WANTNUKEWARNING, SEE_MASK_FLAG_NO_UI, TSF_DELETE_RECYCLE_IF_POSSIBLE,
    SEE_MASK_NOASYNC, FOLDERID_Videos, KF_FLAG_DEFAULT, SHELLEXECUTEINFOW, SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

/// What the place for deleted files is called here, and what is written on the way there.
pub const BIN: &str = "Recycle Bin";
pub const RECYCLE: &str = "Recycle";
pub const NOT_RECYCLED: &str = "Recycling Failed";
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
        return Err("The Name Is Taken".into());
    }
    std::fs::rename(old, new).map_err(|e| why(&e))
}

/// In few words.
pub fn why(error: &std::io::Error) -> String {
    match error.raw_os_error() {
        Some(32) => "The File Is In Use".into(),
        Some(5) => "No Access".into(),
        Some(183) => "The Name Is Taken".into(),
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
    if ran.status.success() { Ok(()) } else { Err(said.lines().next().unwrap_or("The Setup Stopped").into()) }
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
    let old: Vec<PathBuf> = std::fs::read_dir(folder).into_iter().flatten().flatten().map(|entry| entry.path()).filter(is_old).collect();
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
}

/// Moves a file to the Recycle Bin. Where there is none, on a network drive for example, Windows asks whether to delete the file
/// for good; it is None if that is what happened. One whose path is too long for the bin stays. Nothing else may have the file open.
pub fn trash(file: &Path) -> Result<Option<Trashed>, String> {
    let file = std::path::absolute(file).map_err(|e| e.to_string())?;
    if file.is_dir() {
        // never everything that is in it
        return Err("Not A File".into());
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
    Ok(data.map(|data| Trashed { file, data }))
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
    /// Whether the bin still has it.
    pub fn is_there(&self) -> bool {
        self.data.exists()
    }

    /// Out of the bin, which keeps its note about the file.
    fn leave(&self) -> Result<(), String> {
        let _ = self.file.parent().map(std::fs::create_dir_all);
        unsafe { MoveFileExW(&HSTRING::from(self.data.as_path()), &HSTRING::from(self.place().as_path()), MOVEFILE_COPY_ALLOWED) }.map_err(|e| reason(e.code()))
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
        Trashed { file: file.to_path_buf(), data: data.to_path_buf() }
    }
}

/// Puts a file back from the Recycle Bin, but never over another one that has its name by now.
pub fn restore(trashed: &Trashed) -> Result<(), String> {
    restore_all(std::slice::from_ref(trashed))
}

/// The same for several: all of them or none.
pub fn restore_all(all: &[Trashed]) -> Result<(), String> {
    for (i, trashed) in all.iter().enumerate() {
        trashed.leave().inspect_err(|_| all[..i].iter().for_each(Trashed::go_back))?;
    }
    for note in all.iter().filter_map(|trashed| note_about(&trashed.data)) {
        let _ = std::fs::remove_file(note);
    }
    Ok(())
}

/// Next to "$Rxyz.mp4" the bin has a note called "$Ixyz.mp4", which says what the file was and where.
fn note_about(data: &Path) -> Option<PathBuf> {
    let name = data.file_name()?.to_str()?.strip_prefix("$R")?;
    Some(data.with_file_name(format!("$I{name}")))
}

/// In the fewest words, for the screen.
fn reason(code: HRESULT) -> String {
    let is = |list: &[HRESULT]| list.contains(&code);
    if is(&[COPYENGINE_E_SHARING_VIOLATION_SRC, ERROR_SHARING_VIOLATION.to_hresult()]) {
        "File In Use".into()
    } else if is(&[COPYENGINE_E_ACCESS_DENIED_SRC, ERROR_ACCESS_DENIED.to_hresult()]) {
        "Access Denied".into()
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
