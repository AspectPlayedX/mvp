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
