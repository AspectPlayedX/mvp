//! The two things the player asks Windows' shell to do: move a file to the Recycle Bin, and show a file in Explorer.

use std::path::Path;

#[cfg(windows)]
mod imp {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;

    #[repr(C)]
    struct FileOp {
        hwnd: *mut c_void,
        func: u32,
        from: *const u16,
        to: *const u16,
        flags: u16,
        any_aborted: i32,
        name_mappings: *mut c_void,
        progress_title: *const u16,
    }

    const FO_DELETE: u32 = 3;
    const FOF_SILENT: u16 = 0x0004;
    const FOF_NOCONFIRMATION: u16 = 0x0010;
    const FOF_ALLOWUNDO: u16 = 0x0040;
    const FOF_NOERRORUI: u16 = 0x0400;

    #[link(name = "shell32", kind = "raw-dylib")]
    extern "system" {
        fn SHFileOperationW(op: *mut FileOp) -> i32;
    }

    pub fn trash(path: &Path) -> Result<(), String> {
        let full = std::path::absolute(path).map_err(|e| e.to_string())?;
        // the shell wants a list of names, each ended by a NUL, the list ended by another
        let from: Vec<u16> = full.as_os_str().encode_wide().chain([0, 0]).collect();
        let mut op = FileOp {
            hwnd: std::ptr::null_mut(),
            func: FO_DELETE,
            from: from.as_ptr(),
            to: std::ptr::null(),
            flags: FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI,
            any_aborted: 0,
            name_mappings: std::ptr::null_mut(),
            progress_title: std::ptr::null(),
        };
        let code = unsafe { SHFileOperationW(&mut op) };
        if code != 0 || op.any_aborted != 0 {
            return Err(format!("Windows refused (code {code:#x}); the file may still be open somewhere"));
        }
        if full.exists() {
            return Err("the file is still there".into());
        }
        Ok(())
    }
}

#[cfg(windows)]
mod clip {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;

    /// The header in front of the file list in a CF_HDROP clipboard entry.
    #[repr(C)]
    struct DropFiles {
        files_offset: u32,
        x: i32,
        y: i32,
        non_client: i32,
        wide: i32,
    }

    const CF_HDROP: u32 = 15;
    const GMEM_MOVEABLE: u32 = 0x0002;
    const SW_SHOWNORMAL: i32 = 1;

    #[link(name = "user32", kind = "raw-dylib")]
    extern "system" {
        fn OpenClipboard(owner: *mut c_void) -> i32;
        fn EmptyClipboard() -> i32;
        fn SetClipboardData(format: u32, data: *mut c_void) -> *mut c_void;
        fn CloseClipboard() -> i32;
    }

    #[link(name = "kernel32", kind = "raw-dylib")]
    extern "system" {
        fn GlobalAlloc(flags: u32, bytes: usize) -> *mut c_void;
        fn GlobalLock(memory: *mut c_void) -> *mut c_void;
        fn GlobalUnlock(memory: *mut c_void) -> i32;
        fn GlobalFree(memory: *mut c_void) -> *mut c_void;
    }

    #[link(name = "shell32", kind = "raw-dylib")]
    extern "system" {
        fn ShellExecuteW(hwnd: *mut c_void, op: *const u16, file: *const u16, params: *const u16, dir: *const u16, show: i32) -> *mut c_void;
    }

    pub fn copy_file(path: &Path) -> Result<(), String> {
        let full = std::path::absolute(path).map_err(|e| e.to_string())?;
        let name: Vec<u16> = full.as_os_str().encode_wide().chain([0, 0]).collect();
        let header = std::mem::size_of::<DropFiles>();
        let bytes = header + name.len() * 2;
        unsafe {
            let memory = GlobalAlloc(GMEM_MOVEABLE, bytes);
            if memory.is_null() {
                return Err("out of memory".into());
            }
            let at = GlobalLock(memory) as *mut u8;
            if at.is_null() {
                GlobalFree(memory);
                return Err("couldn't lock the clipboard memory".into());
            }
            let drop = DropFiles { files_offset: header as u32, x: 0, y: 0, non_client: 0, wide: 1 };
            std::ptr::write_unaligned(at as *mut DropFiles, drop);
            std::ptr::copy_nonoverlapping(name.as_ptr() as *const u8, at.add(header), name.len() * 2);
            GlobalUnlock(memory);
            if OpenClipboard(std::ptr::null_mut()) == 0 {
                GlobalFree(memory);
                return Err("another program is using the clipboard".into());
            }
            EmptyClipboard();
            // once the clipboard takes the memory it owns it; only free it if it didn't
            let taken = !SetClipboardData(CF_HDROP, memory).is_null();
            CloseClipboard();
            if !taken {
                GlobalFree(memory);
                return Err("the clipboard didn't take the file".into());
            }
        }
        Ok(())
    }

    pub fn open(target: &str) {
        let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
        let (op, file) = (wide("open"), wide(target));
        unsafe {
            ShellExecuteW(std::ptr::null_mut(), op.as_ptr(), file.as_ptr(), std::ptr::null(), std::ptr::null(), SW_SHOWNORMAL);
        }
    }
}

/// Put the file itself on the clipboard, as Explorer's Copy does, so Ctrl+V in Discord attaches it.
pub fn copy_file(path: &Path) -> Result<(), String> {
    #[cfg(windows)]
    {
        clip::copy_file(path)
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        Err("copying files is only supported on Windows".into())
    }
}

/// Open a link in the default browser.
pub fn open_link(url: &str) {
    if !url.starts_with("https://") {
        return;
    }
    #[cfg(windows)]
    clip::open(url);
    #[cfg(not(windows))]
    {
        let _ = std::process::Command::new("xdg-open").arg(url).spawn();
    }
}

/// Move a file to the Recycle Bin, so it can be restored.
pub fn trash(path: &Path) -> Result<(), String> {
    #[cfg(windows)]
    {
        imp::trash(path)
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        Err("moving to the trash is only supported on Windows".into())
    }
}

/// Open Explorer with the file selected.
pub fn show_in_folder(path: &Path) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let _ = std::process::Command::new("explorer").raw_arg(format!("/select,\"{}\"", path.display())).spawn();
    }
    #[cfg(not(windows))]
    {
        if let Some(dir) = path.parent() {
            let _ = std::process::Command::new("xdg-open").arg(dir).spawn();
        }
    }
}
