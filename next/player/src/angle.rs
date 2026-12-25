//! What the window is drawn with on Windows. Through the graphics card's own OpenGL, mpv can take over the pictures of NVIDIA's
//! decoder only; those of any other card go out to the processor's memory and back. ANGLE is OpenGL ES made of Direct3D 11, which
//! Windows' own decoder shares its pictures with, whoever made the card. It is two DLLs beside the exe. Without them, or where they
//! don't work, the card's own OpenGL does it.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;

use eframe::glow::{self, HasContext as _};
use glutin::display::{Display, DisplayApiPreference};
use glutin_winit::PREFER_EGL;
use raw_window_handle::{RawDisplayHandle, WindowsDisplayHandle};
use windows::core::HSTRING;
use windows::Win32::System::Diagnostics::Debug::{SetErrorMode, SEM_FAILCRITICALERRORS};
use windows::Win32::System::LibraryLoader::{LoadLibraryExW, LOAD_WITH_ALTERED_SEARCH_PATH};

/// Nothing else draws here.
static LAST: AtomicBool = AtomicBool::new(false);

/// Have it draw, if it is there. Before anything is made that needs the graphics card.
pub fn prefer() {
    let Ok(exe) = std::env::current_exe() else { return };
    if load(exe.parent().unwrap_or(Path::new(""))) {
        PREFER_EGL.store(true, Ordering::Relaxed);
        // Direct3D takes long to wake up, and the window can be made meanwhile. When that asks for a display, it gets this one
        thread::spawn(|| {
            // SAFETY: Windows has only one display to name
            let _ = unsafe { Display::new(RawDisplayHandle::Windows(WindowsDisplayHandle::new()), DisplayApiPreference::Egl) };
        });
    }
}

/// Whoever asks for one of them by its name afterwards gets the one that was loaded here, and none from elsewhere.
fn load(folder: &Path) -> bool {
    // about a file that is damaged Windows would put up a box of its own, and the player would wait for somebody to close it
    unsafe { SetErrorMode(SEM_FAILCRITICALERRORS) };
    // SAFETY: they do nothing when they are loaded
    ["libGLESv2.dll", "libEGL.dll"].iter().all(|name| unsafe { LoadLibraryExW(&HSTRING::from(folder.join(name).as_path()), None, LOAD_WITH_ALTERED_SEARCH_PATH) }.is_ok())
}

pub fn is_on() -> bool {
    PREFER_EGL.load(Ordering::Relaxed)
}

/// Whether this is any good, if it is to draw. Where Direct3D 11 doesn't work it makes do with version 9, or has the processor draw.
pub fn is_fit(gl: &glow::Context) -> bool {
    // SAFETY: eframe has made its context the current one
    let by_card = || LAST.load(Ordering::Relaxed) || !unsafe { gl.get_parameter_string(glow::RENDERER) }.contains("Basic Render");
    !is_on() || gl.version().is_embedded && gl.version().major >= 3 && by_card()
}

/// No more of it. False if it wasn't used anyway.
pub fn give_up() -> bool {
    PREFER_EGL.swap(false, Ordering::Relaxed)
}

/// It again, after it was given up: without a graphics driver nothing else works, and the processor has to do.
pub fn make_do() {
    LAST.store(true, Ordering::Relaxed);
    PREFER_EGL.store(true, Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_left_alone_unless_both_files_are_there_and_whole() {
        let dir = std::env::temp_dir().join(format!("mvp-angle-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(!load(&dir));
        std::fs::write(dir.join("libGLESv2.dll"), "half a download").unwrap();
        std::fs::write(dir.join("libEGL.dll"), "half a download").unwrap();
        assert!(!load(&dir));
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(!give_up());
    }
}
