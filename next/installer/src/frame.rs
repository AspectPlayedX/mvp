//! What Windows does with a window that has no frame, where it needs to be told: the round corners, and how large it is when it is
//! maximised.

use eframe::CreationContext;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_WINDOW_CORNER_PREFERENCE};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromRect, MONITORINFO, MONITOR_DEFAULTTONEAREST};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SHAppBarMessage, SetWindowSubclass};
use windows::Win32::UI::Shell::{ABE_BOTTOM, ABE_LEFT, ABE_RIGHT, ABE_TOP, ABM_GETAUTOHIDEBAREX, APPBARDATA};
use windows::Win32::UI::WindowsAndMessaging::{IsZoomed, NCCALCSIZE_PARAMS, WM_NCCALCSIZE, WM_NCDESTROY};

pub fn dress(cc: &CreationContext<'_>) {
    let Ok(RawWindowHandle::Win32(handle)) = cc.window_handle().map(|h| h.as_raw()) else { return };
    let window = HWND(handle.hwnd.get() as _);
    // Windows 11 rounds the corners of ordinary windows by itself, but not of one without a frame. Windows 10 ignores it
    let round = 2u32;
    unsafe {
        let _ = DwmSetWindowAttribute(window, DWMWA_WINDOW_CORNER_PREFERENCE, (&raw const round).cast(), 4);
        let _ = SetWindowSubclass(window, Some(on_message), 1, 0);
    }
}

unsafe extern "system" fn on_message(window: HWND, message: u32, w: WPARAM, l: LPARAM, _: usize, _: usize) -> LRESULT {
    let done = unsafe { DefSubclassProc(window, message, w, l) };
    if message == WM_NCCALCSIZE && w.0 != 0 && unsafe { IsZoomed(window) }.as_bool() {
        // SAFETY: with this message lparam points to these, to be changed. winit has just put the whole of the work area into the first
        let r = unsafe { &mut (*(l.0 as *mut NCCALCSIZE_PARAMS)).rgrc[0] };
        *r = short_of_bars(*r, hidden_bars(r));
    }
    if message == WM_NCDESTROY {
        let _ = unsafe { RemoveWindowSubclass(window, Some(on_message), 1) };
    }
    done
}

/// At which edges of the screen a taskbar hides itself: left, top, right, bottom.
fn hidden_bars(window: &RECT) -> [bool; 4] {
    let mut screen = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    let _ = unsafe { GetMonitorInfoW(MonitorFromRect(window, MONITOR_DEFAULTTONEAREST), &mut screen) };
    [ABE_LEFT, ABE_TOP, ABE_RIGHT, ABE_BOTTOM].map(|edge| {
        let mut bar = APPBARDATA { cbSize: size_of::<APPBARDATA>() as u32, uEdge: edge, rc: screen.rcMonitor, ..Default::default() };
        unsafe { SHAppBarMessage(ABM_GETAUTOHIDEBAREX, &mut bar) != 0 }
    })
}

/// It comes back when the pointer reaches its edge of the screen, but not if a window covers the last pixels there.
fn short_of_bars(r: RECT, hidden: [bool; 4]) -> RECT {
    let [left, top, right, bottom] = hidden.map(|hidden| if hidden { 2 } else { 0 });
    RECT { left: r.left + left, top: r.top + top, right: r.right - right, bottom: r.bottom - bottom }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hidden_taskbar_keeps_its_edge_of_the_screen() {
        let screen = RECT { left: 2560, top: 0, right: 5120, bottom: 1440 };
        assert_eq!(short_of_bars(screen, [false; 4]), screen);
        assert_eq!(short_of_bars(screen, [false, false, false, true]), RECT { bottom: 1438, ..screen });
        assert_eq!(short_of_bars(screen, [true, true, true, false]), RECT { left: 2562, top: 2, right: 5118, bottom: 1440 });
    }
}
