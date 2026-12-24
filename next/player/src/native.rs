//! The window as Windows sees it. winit leaves drawing the frame to us and then gets it wrong, so a window procedure of our own
//! runs in front of winit's: it gives the window invisible borders to pull at, outside the picture, a fullscreen that covers the
//! whole screen, snap layouts on the maximise button, and the clip's shape while resizing. Also here: where the window was last
//! time, its menu, its taskbar button and the buttons under its preview there, keeping the computer awake, and what the user has set in Windows.
//!
//! All of it belongs to the thread of the window. Almost every call made here runs the window procedure again before it returns,
//! so nothing may stay borrowed across one. Windows checks the window handle itself: a call that fails changes nothing.

use std::cell::{Cell, OnceCell};
use std::ffi::c_void;
use std::fmt;
use std::path::PathBuf;

use eframe::egui::{Context, Pos2, Rect, ViewportCommand};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_COLOR_NONE, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_DONOTROUND, DWMWCP_ROUND, DWMWINDOWATTRIBUTE,
};
use windows::Win32::Graphics::Gdi::{
    ClientToScreen, ExcludeClipRect, GetMonitorInfoW, GetSysColor, GetWindowDC, InvalidateRect, MonitorFromRect, PatBlt, ReleaseDC, ScreenToClient, BLACKNESS,
    COLOR_WINDOW, MONITORINFO, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTONULL,
};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
use windows::Win32::System::Threading::{GetCurrentProcess, SetPriorityClass, ABOVE_NORMAL_PRIORITY_CLASS, NORMAL_PRIORITY_CLASS};
use windows::Win32::System::Power::{SetThreadExecutionState, ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED};
use windows::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForMonitor, GetDpiForWindow, GetSystemMetricsForDpi, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetCapture, GetDoubleClickTime, TrackMouseEvent, TME_LEAVE, TME_NONCLIENT, TRACKMOUSEEVENT};
use windows::Win32::UI::Shell::{
    DefSubclassProc, ITaskbarList3, RemoveWindowSubclass, SHAppBarMessage, SetWindowSubclass, TaskbarList, ABE_BOTTOM, ABE_LEFT, ABE_RIGHT, ABE_TOP,
    ABM_GETAUTOHIDEBAREX, ABM_GETSTATE, ABS_AUTOHIDE, APPBARDATA, TBPFLAG, TBPF_ERROR, TBPF_INDETERMINATE, TBPF_NOPROGRESS, TBPF_NORMAL,
    THBF_DISABLED, THBF_ENABLED, THBN_CLICKED, THB_FLAGS, THB_ICON, THB_TOOLTIP, THUMBBUTTON,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::desktop::fit;
pub use crate::desktop::{Awake, MediaButton, MediaButtons, Preferences, Progress, SMALLEST};
use crate::drag::{self, Drags, Files};
use crate::shell;

/// Clips can be pulled out of the window into another program.
pub const DRAGS_OUT: bool = true;

/// How near the picture must come to the clip's shape to snap to it while the window is resized by hand.
const MAGNET: f64 = 0.03;
/// The strip along the top edge that resizes, in points. The other edges have borders outside the picture for that.
const GRIP: i32 = 6;
/// The part of the title strip, in points from the top, that a window pulled out of fullscreen may be held by.
const HANDLE: i32 = 30;
/// #26272B, the way Windows writes it: 0x00BBGGRR.
const BORDER: u32 = 0x002B_2726;

/// To ourselves: start dragging a file out of the window.
const WM_DRAG_OUT: u32 = WM_APP + 0x21;
/// To ourselves: open the window's menu.
const WM_OPEN_MENU: u32 = WM_APP + 0x22;

const STAY: SET_WINDOW_POS_FLAGS = SET_WINDOW_POS_FLAGS(SWP_NOZORDER.0 | SWP_NOACTIVATE.0);

pub type Handle = isize;

pub fn handle(cc: &eframe::CreationContext<'_>) -> Handle {
    match cc.window_handle().map(|h| h.as_raw()) {
        Ok(RawWindowHandle::Win32(w)) => w.hwnd.get(),
        _ => 0,
    }
}

pub fn is_minimised() -> bool {
    unsafe { IsIconic(shell::window()) }.as_bool()
}

/// Off the screen at once, for whatever still has to be done before the process can end.
pub fn hide() {
    let _ = unsafe { ShowWindow(shell::window(), SW_HIDE) };
}

/// Before other programs that keep the processor busy, or among them.
pub fn go_first(first: bool) {
    let class = if first { ABOVE_NORMAL_PRIORITY_CLASS } else { NORMAL_PRIORITY_CLASS };
    let _ = unsafe { SetPriorityClass(GetCurrentProcess(), class) };
}

impl Preferences {
    fn read() -> Preferences {
        // one that can't be read keeps Windows' own default
        let (mut animations, mut message, mut lines) = (1_i32, 5_u32, 3_u32);
        let mut contrast = HIGHCONTRASTW { cbSize: size_of::<HIGHCONTRASTW>() as u32, ..Default::default() };
        let ask = |what, size: u32, answer: *mut c_void| unsafe {
            let _ = SystemParametersInfoW(what, size, Some(answer), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
        };
        ask(SPI_GETCLIENTAREAANIMATION, 0, (&raw mut animations).cast());
        ask(SPI_GETMESSAGEDURATION, 0, (&raw mut message).cast());
        ask(SPI_GETWHEELSCROLLLINES, 0, (&raw mut lines).cast());
        ask(SPI_GETHIGHCONTRAST, contrast.cbSize, (&raw mut contrast).cast());
        Preferences {
            animations: animations != 0,
            message: message as f32,
            double_click: unsafe { GetDoubleClickTime() } as f32 / 1000.0,
            // a whole page at a time is the largest number there is
            lines: lines.min(9) as f32,
            high_contrast: contrast.dwFlags.contains(HCF_HIGHCONTRASTON),
        }
    }
}

/// Where the window opens next time: the picture in pixels of the whole desktop, the scale of the screen it was on, and whether
/// it was maximised. Written out it is one line for the settings file, "640 336 1280 720 96 maximised".
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Place {
    picture: RECT,
    dpi: u32,
    maximised: bool,
}

impl fmt::Display for Place {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let r = &self.picture;
        write!(f, "{} {} {} {} {}", r.left, r.top, wide(r), high(r), self.dpi)?;
        f.write_str(if self.maximised { " maximised" } else { "" })
    }
}

impl Place {
    /// None if the line makes no sense.
    pub fn parse(line: &str) -> Option<Place> {
        let mut words = line.split_whitespace();
        let mut number = |sane: std::ops::RangeInclusive<i32>| words.next()?.parse().ok().filter(|n| sane.contains(n));
        let (left, top) = (number(-100_000..=100_000)?, number(-100_000..=100_000)?);
        let (w, h) = (number(1..=32_000)?, number(1..=32_000)?);
        let dpi = number(96..=960)? as u32;
        Some(Place { picture: sized(left, top, w, h), dpi, maximised: words.next() == Some("maximised") })
    }
}

/// The buttons under the window's preview, as far as Windows has them.
#[derive(Clone, Copy, Default, PartialEq)]
enum Bar {
    /// the window has no button on the taskbar yet
    #[default]
    Missing,
    /// a new one, without any under its preview
    Empty,
    /// they are there, and from now on can only be changed
    Full,
}

/// What is drawn on them: an outline each, or two, in a square of 16 with its middle at 0. Straight sides are on whole pixels.
const PLAY: Sign = &[&[(-4.0, -6.0), (6.0, 0.0), (-4.0, 6.0)]];
const PAUSE: Sign = &[&[(-4.0, -5.0), (-1.0, -5.0), (-1.0, 5.0), (-4.0, 5.0)], &[(1.0, -5.0), (4.0, -5.0), (4.0, 5.0), (1.0, 5.0)]];
const PREVIOUS: Sign = &[&[(-5.0, -5.0), (-3.0, -5.0), (-3.0, 5.0), (-5.0, 5.0)], &[(5.0, -5.0), (5.0, 5.0), (-3.0, 0.0)]];
const NEXT: Sign = &[&[(3.0, -5.0), (5.0, -5.0), (5.0, 5.0), (3.0, 5.0)], &[(-5.0, -5.0), (3.0, 0.0), (-5.0, 5.0)]];
const SIGNS: [Sign; 4] = [PREVIOUS, PLAY, PAUSE, NEXT];

type Sign = &'static [&'static [(f32, f32)]];

/// How much of each pixel it covers, 0 to 255, from the top row down.
fn cover(sign: Sign, size: i32) -> Vec<u8> {
    const SAMPLES: i32 = 8;
    let within = |shape: &[(f32, f32)], (x, y): (f32, f32)| {
        let sides = shape.iter().zip(shape.iter().cycle().skip(1));
        sides.filter(|((ax, ay), (bx, by))| (*ay > y) != (*by > y) && x < (bx - ax) * (y - ay) / (by - ay) + ax).count() % 2 == 1
    };
    let at = |pixel: i32, step: i32| ((pixel as f32 + (step as f32 + 0.5) / SAMPLES as f32) / size as f32 - 0.5) * 16.0;
    let pixel = |i: i32| {
        let hits = (0..SAMPLES * SAMPLES).filter(|s| sign.iter().any(|shape| within(shape, (at(i % size, s % SAMPLES), at(i / size, s / SAMPLES))))).count();
        (hits * 255 / (SAMPLES * SAMPLES) as usize) as u8
    };
    (0..size * size).map(pixel).collect()
}

/// `light`: it stands on a light ground.
fn sign_icon(sign: Sign, size: i32, light: bool) -> Option<HICON> {
    let ink = if light { 0x1B } else { 0xFF };
    let colours: Vec<u8> = cover(sign, size).into_iter().flat_map(|alpha| [ink, ink, ink, alpha]).collect();
    // nothing is cut out: how much shows is in the colours. Its rows are whole pairs of bytes
    let mask = vec![0_u8; ((size + 15) / 16 * 2 * size) as usize];
    unsafe { CreateIcon(None, size, size, 1, 32, mask.as_ptr(), colours.as_ptr()) }.ok()
}

/// Whether the taskbar is a light one, and with it what comes up over it.
fn light_taskbar() -> bool {
    if Preferences::read().high_contrast {
        // a contrast theme has its own colours for it, whatever is set for the others: its green tells light from dark
        return (unsafe { GetSysColor(COLOR_WINDOW) } >> 8) & 0xFF > 127;
    }
    let (mut light, mut size) = (0_u32, size_of::<u32>() as u32);
    let key = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");
    let read = unsafe { RegGetValueW(HKEY_CURRENT_USER, key, w!("SystemUsesLightTheme"), RRF_RT_REG_DWORD, None, Some((&raw mut light).cast()), Some(&mut size)) };
    read.is_ok() && light != 0
}

pub struct Native {
    window: HWND,
    ctx: Context,
    /// the maximise button in pixels of the picture; empty while it isn't there
    button: Cell<RECT>,
    /// the pointer is over that button
    on_button: Cell<bool>,
    /// width over height of the clip; 0 without one
    shape: Cell<f64>,
    /// where the window was when fullscreen began
    before: Cell<Option<Place>>,
    /// the window itself at that time, unless it was maximised
    outline_before: Cell<Option<RECT>>,
    /// the window was fullscreen when the left button last went down
    pressed_in_fullscreen: Cell<bool>,
    /// the picture a hidden window was given on a screen whose scale it hasn't been told of yet
    arriving: Cell<Option<RECT>>,
    icons: Cell<[HICON; 2]>,
    preferences: Cell<Preferences>,
    awake: Cell<Awake>,
    taskbar: OnceCell<ITaskbarList3>,
    /// Windows sends this message when the window gets a taskbar button, again after Explorer has been restarted
    button_made: u32,
    progress: Cell<(TBPFLAG, u64)>,
    bar: Cell<Bar>,
    media: Cell<MediaButtons>,
    /// they have to be shown anew, though nothing about them has changed
    stale: Cell<bool>,
    /// `SIGNS`, and the size and the ground they were drawn for
    signs: Cell<((i32, bool), [HICON; 4])>,
    /// which of the buttons were pressed since the player last asked
    pressed: Cell<Vec<MediaButton>>,
    drags: Drags,
}

impl Native {
    /// Once, from the app's constructor, while the window is still hidden. Stays until the process ends.
    pub fn attach(window: Handle, ctx: &Context) -> &'static Native {
        let window = HWND(window as *mut c_void);
        shell::set_window(window);
        let native: &'static Native = Box::leak(Box::new(Native {
            window,
            ctx: ctx.clone(),
            button: Cell::default(),
            on_button: Cell::default(),
            shape: Cell::default(),
            before: Cell::default(),
            outline_before: Cell::default(),
            pressed_in_fullscreen: Cell::default(),
            arriving: Cell::default(),
            icons: Cell::default(),
            preferences: Cell::new(Preferences::read()),
            awake: Cell::default(),
            taskbar: OnceCell::new(),
            button_made: unsafe { RegisterWindowMessageW(w!("TaskbarButtonCreated")) },
            progress: Cell::new((TBPF_NOPROGRESS, 0)),
            bar: Cell::default(),
            media: Cell::default(),
            stale: Cell::default(),
            signs: Cell::default(),
            pressed: Cell::default(),
            drags: Drags::default(),
        }));
        let size = picture(window);
        unsafe {
            let _ = SetWindowSubclass(window, Some(on_message), 1, native as *const Native as usize);
            // to a player that runs as administrator the taskbar could say neither that it is there nor what was pressed
            for message in [native.button_made, WM_COMMAND] {
                let _ = ChangeWindowMessageFilterEx(window, message, MSGFLT_ALLOW, None);
            }
            let _ = SetWindowPos(window, None, 0, 0, 0, 0, STAY | SWP_NOMOVE | SWP_NOSIZE | SWP_FRAMECHANGED);
        }
        if windowed(window) {
            // the borders have just taken their share of the picture
            put(window, size);
        }
        attribute(window, DWMWA_USE_IMMERSIVE_DARK_MODE, 1);
        native.dress(fullscreen(window));
        native.wear_icons();
        drag::accept(native);
        native
    }

    pub(crate) fn window(&self) -> HWND {
        self.window
    }

    pub(crate) fn ctx(&self) -> &Context {
        &self.ctx
    }

    pub(crate) fn drags(&self) -> &Drags {
        &self.drags
    }

    /// Once, after `attach` and before the window is shown: puts it where it was at the end of the last run, or in the middle of
    /// the screen, inside the work area. With a clip it takes the clip's shape, the area staying the same. `clip` is the size one
    /// sees, in pixels, after rotation.
    pub fn open(&self, last: Option<Place>, clip: Option<(u32, u32)>) {
        let now = Place { picture: picture(self.window), dpi: unsafe { GetDpiForWindow(self.window) }.max(96), maximised: false };
        let Place { picture: old, dpi: old_dpi, maximised } = last.unwrap_or(now);
        let (room, dpi) = (screen(&old).rcWork, dpi_at(&old));
        let scale = dpi as f64 / old_dpi as f64;
        let (mut w, mut h) = (wide(&old) as f64 * scale, high(&old) as f64 * scale);
        if let Some(clip) = clip.filter(|(w, h)| *w > 0 && *h > 0) {
            let least = SMALLEST.map(|side| side as f64 * dpi as f64 / 96.0);
            [w, h] = fit(clip, w * h, least, [wide(&room) as f64, high(&room) as f64]);
        }
        let (w, h) = (w.round() as i32, h.round() as i32);
        let around = if last.is_some() { old } else { room };
        let new = sized(around.left + (wide(&around) - w) / 2, around.top + (high(&around) - h) / 2, w, h);
        let new = inside(new, room);
        put(self.window, new);
        if unsafe { GetDpiForWindow(self.window) } != dpi {
            self.arriving.set(Some(new));
        }
        if maximised {
            // Done by hand, because ShowWindow would show it before there is anything to see, and use up the one chance to become
            // the active window. Windows takes down where it goes back to when it is asked.
            placement(self.window);
            unsafe { SetWindowLongW(self.window, GWL_STYLE, GetWindowLongW(self.window, GWL_STYLE) | WS_MAXIMIZE.0 as i32) };
            move_to(self.window, filling(self.window, &new));
        }
    }

    /// Where to open next time. In fullscreen that is where the window was before.
    pub fn place(&self) -> Option<Place> {
        if fullscreen(self.window) {
            self.before.get()
        } else {
            placement(self.window)
        }
    }

    /// Width over height of the clip as one sees it, or None without a clip. While the window is resized by hand it snaps to that.
    pub fn clip_shape(&self, shape: Option<f64>) {
        self.shape.set(shape.filter(|s| s.is_finite() && *s > 0.0).unwrap_or(0.0));
    }

    /// Each frame: where the maximise button is drawn, or None while it isn't there or the window is fullscreen. Windows 11 then
    /// offers its snap layouts there. Otherwise it stays an ordinary button for egui.
    pub fn maximise_button(&self, at: Option<Rect>) {
        let scale = self.ctx.pixels_per_point();
        let pixels = |v: f32| (v * scale).round() as i32;
        let button = |r: Rect| RECT { left: pixels(r.left()), top: pixels(r.top()), right: pixels(r.right()), bottom: pixels(r.bottom()) };
        self.button.set(at.map_or(RECT::default(), button));
    }

    /// Each time the app's logic runs, also while the window is minimised.
    pub fn progress(&self, progress: Progress) {
        let now = match progress {
            Progress::None => (TBPF_NOPROGRESS, 0),
            Progress::Busy => (TBPF_INDETERMINATE, 0),
            Progress::Part(part) => (TBPF_NORMAL, (part.clamp(0.0, 1.0) * 100.0).round() as u64),
            Progress::Failed => (TBPF_ERROR, 100),
        };
        if self.progress.replace(now) != now {
            self.show_progress();
        }
    }

    fn taskbar(&self) -> Option<ITaskbarList3> {
        self.taskbar.get().cloned().or_else(|| {
            let made: ITaskbarList3 = unsafe { CoCreateInstance(&TaskbarList, None, CLSCTX_INPROC_SERVER) }.ok()?;
            // fails while there is no taskbar, so it is tried again next time
            unsafe { made.HrInit() }.ok()?;
            let _ = self.taskbar.set(made.clone());
            Some(made)
        })
    }

    fn show_progress(&self) {
        let (Some(taskbar), (state, percent)) = (self.taskbar(), self.progress.get()) else { return };
        unsafe {
            let _ = taskbar.SetProgressState(self.window, state);
            if state == TBPF_NORMAL || state == TBPF_ERROR {
                let _ = taskbar.SetProgressValue(self.window, percent, 100);
            }
        }
    }

    /// Each time the app's logic runs, also while the window is minimised: the buttons under its preview on the taskbar.
    pub fn show_media_buttons(&self, buttons: MediaButtons) {
        let changed = self.media.replace(buttons) != buttons;
        if (changed || self.stale.get()) && self.bar.get() != Bar::Missing {
            self.stale.set(false);
            self.fill_bar(buttons);
        }
    }

    fn fill_bar(&self, buttons: MediaButtons) {
        let Some(taskbar) = self.taskbar() else { return };
        let look = (unsafe { GetSystemMetricsForDpi(SM_CXSMICON, GetDpiForWindow(self.window)) }.clamp(16, 256), light_taskbar());
        let (was, mut signs) = self.signs.get();
        let old = (was != look).then_some(signs);
        if old.is_some() {
            signs = SIGNS.map(|sign| sign_icon(sign, look.0, look.1).unwrap_or_default());
            self.signs.set((look, signs));
        }
        let [previous, play, pause, next] = signs;
        let middle = if buttons.playing { (pause, "Pause") } else { (play, "Play") };
        let all = [
            (MediaButton::Previous, (previous, "Previous"), buttons.previous),
            (MediaButton::PlayPause, middle, buttons.play),
            (MediaButton::Next, (next, "Next"), buttons.next),
        ];
        let all = all.map(|(button, (icon, name), usable)| {
            let mut made = THUMBBUTTON {
                dwMask: THB_ICON | THB_TOOLTIP | THB_FLAGS,
                iId: button as u32 + 1,
                hIcon: icon,
                dwFlags: if usable { THBF_ENABLED } else { THBF_DISABLED },
                ..Default::default()
            };
            made.szTip.iter_mut().zip(name.encode_utf16()).for_each(|(to, letter)| *to = letter);
            made
        });
        // they can be added only once to each button on the taskbar
        if self.bar.get() == Bar::Full {
            let _ = unsafe { taskbar.ThumbBarUpdateButtons(self.window, &all) };
        } else if unsafe { taskbar.ThumbBarAddButtons(self.window, &all) }.is_ok() {
            self.bar.set(Bar::Full);
        }
        for icon in old.into_iter().flatten() {
            let _ = unsafe { DestroyIcon(icon) };
        }
    }

    /// The buttons that were pressed there, one after the other.
    pub fn media_button(&self) -> Option<MediaButton> {
        let mut pressed = self.pressed.take();
        let first = (!pressed.is_empty()).then(|| pressed.remove(0));
        self.pressed.set(pressed);
        first
    }

    /// Each time the app's logic runs. Lasts until told otherwise, or until the process ends.
    pub fn stay_awake(&self, awake: Awake) {
        if self.awake.replace(awake) != awake {
            let state = match awake {
                Awake::Nothing => ES_CONTINUOUS,
                Awake::Computer => ES_CONTINUOUS | ES_SYSTEM_REQUIRED,
                Awake::Screen => ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED,
            };
            unsafe { SetThreadExecutionState(state) };
        }
    }

    /// Kept up to date: the interface is drawn again when the user changes one of them.
    pub fn preferences(&self) -> Preferences {
        self.preferences.get()
    }

    /// When something egui draws for files is pulled. They can then be dropped on any other program, which gets copies. The
    /// picture goes on moving meanwhile, because the drag starts from a message of its own and not in the middle of a frame.
    pub fn drag_out(&self, files: &[PathBuf]) {
        if self.drags.pull(files) {
            let _ = unsafe { PostMessageW(Some(self.window), WM_DRAG_OUT, WPARAM(0), LPARAM(0)) };
        }
    }

    pub fn can_stay_on_top(&self) -> bool {
        true
    }

    /// The menu every title bar has, at this point of the picture. Like a drag it starts from a message of its own, so the picture
    /// goes on moving until something is chosen. False where there is none, which here there always is.
    pub fn system_menu(&self, at: Pos2) -> bool {
        let scale = self.ctx.pixels_per_point();
        let mut p = POINT { x: (at.x * scale).round() as i32, y: (at.y * scale).round() as i32 };
        unsafe {
            let _ = ClientToScreen(self.window, &mut p);
            let _ = PostMessageW(Some(self.window), WM_OPEN_MENU, WPARAM(0), packed(p));
        }
        true
    }

    /// Whether our own file is under the pointer right now.
    pub fn dragging(&self) -> bool {
        self.drags.dragging()
    }

    /// The files another program holds over the window.
    pub fn held(&self) -> Option<Files> {
        self.drags.held()
    }

    /// The files just dropped on the window, once.
    pub fn dropped(&self) -> Option<Files> {
        self.drags.dropped()
    }

    /// Round corners and a hairline darker than the picture mostly is, but neither in fullscreen. Windows 10 has no such choice.
    fn dress(&self, fullscreen: bool) {
        let (corners, border) = if fullscreen { (DWMWCP_DONOTROUND, DWMWA_COLOR_NONE) } else { (DWMWCP_ROUND, BORDER) };
        attribute(self.window, DWMWA_WINDOW_CORNER_PREFERENCE, corners.0 as u32);
        attribute(self.window, DWMWA_BORDER_COLOR, border);
    }

    /// The icon of the exe, in the sizes this screen asks for.
    fn wear_icons(&self) {
        let dpi = unsafe { GetDpiForWindow(self.window) };
        let icon = |metric| unsafe {
            let size = GetSystemMetricsForDpi(metric, dpi);
            let module = GetModuleHandleW(None).ok()?;
            // resource 1, see build.rs
            let icon = LoadImageW(Some(module.into()), PCWSTR(1 as *const u16), IMAGE_ICON, size, size, LR_DEFAULTCOLOR).ok()?;
            Some(HICON(icon.0))
        };
        let (Some(small), Some(big)) = (icon(SM_CXSMICON), icon(SM_CXICON)) else { return };
        for (which, icon) in [(ICON_SMALL, small), (ICON_BIG, big)] {
            unsafe { SendMessageW(self.window, WM_SETICON, Some(WPARAM(which as usize)), Some(LPARAM(icon.0 as isize))) };
        }
        for old in self.icons.replace([small, big]) {
            let _ = unsafe { DestroyIcon(old) };
        }
    }

    /// What lies at a point of the picture, where that isn't simply the picture.
    fn hit(&self, p: POINT) -> Option<u32> {
        let r = self.button.get();
        if (r.left..r.right).contains(&p.x) && (r.top..r.bottom).contains(&p.y) {
            return Some(HTMAXBUTTON);
        }
        let grip = GRIP * unsafe { GetDpiForWindow(self.window) } as i32 / 96;
        if p.y >= grip || !windowed(self.window) {
            return None;
        }
        let end = wide(&picture(self.window)) - 2 * grip;
        Some(if p.x < 2 * grip {
            HTTOPLEFT
        } else if p.x < end {
            HTTOP
        } else {
            HTTOPRIGHT
        })
    }

    /// For Windows the maximise button is no longer part of the picture. winit gets its mouse messages as if it still were, so
    /// that egui can treat it like any other button. None if the message is about something else.
    fn button_message(&self, message: u32, w: WPARAM, l: LPARAM) -> Option<LRESULT> {
        match message {
            WM_NCMOUSEMOVE | WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK | WM_NCLBUTTONUP if w.0 as u32 == HTMAXBUTTON => {
                self.on_button.set(true);
                let in_picture = match message {
                    WM_NCMOUSEMOVE => WM_MOUSEMOVE,
                    WM_NCLBUTTONUP => WM_LBUTTONUP,
                    _ => WM_LBUTTONDOWN,
                };
                let at = to_picture(self.window, unpacked(l));
                // or Windows wouldn't say when the pointer leaves
                let mut leaving =
                    TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE | TME_NONCLIENT, hwndTrack: self.window, dwHoverTime: 0 };
                unsafe {
                    DefSubclassProc(self.window, in_picture, WPARAM(0), packed(at));
                    let _ = TrackMouseEvent(&mut leaving);
                }
                // Windows offers its layouts once it knows of the pointer, but of a press it would draw a button of its own
                (message != WM_NCMOUSEMOVE).then_some(LRESULT(0))
            }
            // winit asks to be told when the pointer leaves the picture, and by Windows' reckoning it just did
            WM_MOUSELEAVE if self.on_button.get() => Some(LRESULT(0)),
            // while the button is held down the pointer is winit's, wherever it goes
            WM_NCMOUSEMOVE | WM_NCMOUSELEAVE | WM_MOUSEMOVE if self.on_button.get() && unsafe { GetCapture() } != self.window => {
                self.on_button.set(false);
                unsafe { DefSubclassProc(self.window, WM_MOUSELEAVE, WPARAM(0), LPARAM(0)) };
                None
            }
            _ => None,
        }
    }
}

unsafe extern "system" fn on_message(window: HWND, message: u32, w: WPARAM, l: LPARAM, _: usize, native: usize) -> LRESULT {
    // SAFETY: attach leaks it, so it is there for as long as the window
    let native: &'static Native = unsafe { &*(native as *const Native) };
    let pass_on = || unsafe { DefSubclassProc(window, message, w, l) };
    if let Some(done) = native.button_message(message, w, l) {
        return done;
    }
    match message {
        WM_NCCALCSIZE => return lay_out(window, w, l),
        WM_NCPAINT if unsafe { IsZoomed(window) }.as_bool() && !fullscreen(window) => {
            let done = pass_on();
            black_out_gap(window);
            return done;
        }
        WM_NCHITTEST => {
            let hit = pass_on();
            let ours = (hit.0 as u32 == HTCLIENT).then(|| native.hit(to_picture(window, unpacked(l)))).flatten();
            return ours.map_or(hit, |code| LRESULT(code as isize));
        }
        WM_SIZING if native.shape.get() > 0.0 => {
            // SAFETY: Windows passes the rectangle the window is about to take, to be changed
            let r = unsafe { &mut *(l.0 as *mut RECT) };
            if let Some(snapped) = magnet(w.0 as u32, *r, native.shape.get(), frame(window)).filter(|r| is_allowed(window, r)) {
                *r = snapped;
                return LRESULT(1);
            }
        }
        WM_GETMINMAXINFO => {
            let done = pass_on();
            // winit thinks there is no frame, and gives the smallest picture as the smallest window
            let least = unsafe { &mut (*(l.0 as *mut MINMAXINFO)).ptMinTrackSize };
            let (side, foot) = frame(window);
            (least.x, least.y) = (least.x + 2 * side, least.y + foot);
            return done;
        }
        // A minimised window is about to come back. winit notices when the taskbar does that, but not when another launch of the
        // player does, and then never gets it into fullscreen again. Not left to WM_SIZE, which Windows now and then forgets to send
        // when it minimises a window
        WM_QUERYOPEN => native.ctx.send_viewport_cmd(ViewportCommand::Minimized(false)),
        WM_STYLECHANGING if w.0 as i32 == GWL_STYLE.0 => {
            // SAFETY: what lparam points to with this message
            let STYLESTRUCT { styleOld: old, styleNew: new } = unsafe { *(l.0 as *const STYLESTRUCT) };
            if titled(old) && !titled(new) {
                // winit does this before it moves the window over the whole screen, so the old place can still be read
                native.before.set(placement(window));
                native.outline_before.set(windowed(window).then(|| outline(window)));
            }
            if titled(old) != titled(new) {
                native.dress(!titled(new));
            }
        }
        WM_WINDOWPOSCHANGING => {
            // SAFETY: Windows passes what it is about to do with the window, to be changed
            let to = unsafe { &mut *(l.0 as *mut WINDOWPOS) };
            let moves = !to.flags.contains(SWP_NOMOVE) && !to.flags.contains(SWP_NOSIZE);
            if moves && native.outline_before.get().is_some() && !fullscreen(window) {
                // back from fullscreen: one that was snapped to a side of the screen would go to where it was before that
                if let Some(r) = native.outline_before.take().filter(on_a_screen) {
                    (to.x, to.y, to.cx, to.cy) = (r.left, r.top, wide(&r), high(&r));
                }
            }
        }
        WM_STYLECHANGED if w.0 as i32 == GWL_STYLE.0 => {
            let done = pass_on();
            // SAFETY: as above
            let STYLESTRUCT { styleOld: old, styleNew: new } = unsafe { *(l.0 as *const STYLESTRUCT) };
            if titled(new) && !titled(old) && unsafe { IsZoomed(window) }.as_bool() {
                // back from fullscreen to maximised winit moves nothing, and a window as large as the screen would cover the taskbar
                move_to(window, filling(window, &outline(window)));
            }
            return done;
        }
        WM_LBUTTONDOWN => native.pressed_in_fullscreen.set(fullscreen(window)),
        // The title strip was pulled in fullscreen, and the window is back where it was before. Any other is under the pointer
        // already, or close behind a quick one
        WM_NCLBUTTONDOWN if w.0 as u32 == HTCAPTION && native.pressed_in_fullscreen.get() && windowed(window) => bring_to_pointer(window),
        WM_DPICHANGED => {
            // SAFETY: Windows passes the rectangle that suits the new scale
            let wanted = unsafe { *(l.0 as *const RECT) };
            let done = pass_on();
            // winit has just set a size as if there were no frame
            if let Some(r) = native.arriving.take().filter(|_| windowed(window)) {
                put(window, r);
            } else if fullscreen(window) {
                move_to(window, screen(&wanted).rcMonitor);
            } else if unsafe { IsZoomed(window) }.as_bool() {
                move_to(window, filling(window, &wanted));
            } else if !unsafe { IsIconic(window) }.as_bool() {
                move_to(window, wanted);
            }
            native.wear_icons();
            native.stale.set(true);
            return done;
        }
        WM_SETTINGCHANGE | WM_SYSCOLORCHANGE => {
            let done = pass_on();
            let now = Preferences::read();
            // the taskbar may be a light one now, or a dark one
            let ((_, light), _) = native.signs.get();
            let other = native.bar.get() == Bar::Full && light != light_taskbar();
            native.stale.set(other || native.stale.get());
            if native.preferences.replace(now) != now || other {
                native.ctx.request_repaint();
            }
            return done;
        }
        WM_COMMAND if (w.0 >> 16) as u32 == THBN_CLICKED => {
            let button = [MediaButton::Previous, MediaButton::PlayPause, MediaButton::Next].into_iter().find(|b| *b as usize + 1 == w.0 & 0xFFFF);
            let mut pressed = native.pressed.take();
            pressed.extend(button);
            native.pressed.set(pressed);
            native.ctx.request_repaint();
            return LRESULT(0);
        }
        WM_DRAG_OUT => {
            drag::out(native);
            return LRESULT(0);
        }
        WM_OPEN_MENU => {
            open_menu(window, unpacked(l));
            return LRESULT(0);
        }
        // Behind an open menu, whoever opened it, the kind of paint message winit asks for never comes, but the ordinary kind does.
        // This one comes whenever all that was waiting has been dealt with, so also after every wish for a frame
        WM_ENTERIDLE if w.0 as u32 == MSGF_MENU => paint_soon(window),
        WM_EXITMENULOOP => paint_soon(window),
        WM_NCDESTROY => {
            let _ = unsafe { RemoveWindowSubclass(window, Some(on_message), 1) };
        }
        _ if message == native.button_made => {
            native.bar.set(Bar::Empty);
            native.stale.set(true);
            native.ctx.request_repaint();
            if native.progress.get().0 != TBPF_NOPROGRESS {
                native.show_progress();
            }
        }
        _ => {}
    }
    pass_on()
}

/// Answers how much of the window is picture: all of it when it covers the screen, the work area when it is maximised, otherwise
/// everything but Windows' own borders at the sides and below. Those can't be seen, but they can be pulled.
fn lay_out(window: HWND, w: WPARAM, l: LPARAM) -> LRESULT {
    if unsafe { IsIconic(window) }.as_bool() {
        return unsafe { DefWindowProcW(window, WM_NCCALCSIZE, w, l) };
    }
    // SAFETY: whichever of its two forms this message has, it points to the rectangle of the window, to be changed
    let r = unsafe { &mut *(l.0 as *mut RECT) };
    let whole = screen(r).rcMonitor;
    let maximised = unsafe { IsZoomed(window) }.as_bool();
    // winit changes the style first and moves the window after. Seen this way the picture changes once and not twice, and egui
    // doesn't draw a frame in between.
    *r = if *r == whole || maximised && fullscreen(window) {
        whole
    } else if maximised {
        work_area(r)
    } else {
        let (side, foot) = frame(window);
        RECT { left: r.left + side, top: r.top, right: r.right - side, bottom: r.bottom - foot }
    };
    LRESULT(0)
}

/// Where a maximised picture goes: up to the taskbar, and a hair short of one that hides itself.
fn work_area(window: &RECT) -> RECT {
    let MONITORINFO { rcMonitor, rcWork, .. } = screen(window);
    let mut bar = APPBARDATA { cbSize: size_of::<APPBARDATA>() as u32, rc: rcMonitor, ..Default::default() };
    if unsafe { SHAppBarMessage(ABM_GETSTATE, &mut bar) } as u32 & ABS_AUTOHIDE == 0 {
        return rcWork;
    }
    short_of_bars(rcWork, |edge| {
        bar.uEdge = edge;
        unsafe { SHAppBarMessage(ABM_GETAUTOHIDEBAREX, &mut bar) != 0 }
    })
}

/// A hidden taskbar comes back when the pointer reaches its edge of the screen, but not if a window covers the last pixels there.
fn short_of_bars(r: RECT, mut hidden: impl FnMut(u32) -> bool) -> RECT {
    let mut gap = |edge| if hidden(edge) { 2 } else { 0 };
    RECT { left: r.left + gap(ABE_LEFT), top: r.top + gap(ABE_TOP), right: r.right - gap(ABE_RIGHT), bottom: r.bottom - gap(ABE_BOTTOM) }
}

/// Nobody draws the hair that a maximised picture leaves free: what was there in fullscreen would stay on the screen.
fn black_out_gap(window: HWND) {
    let (r, seen) = (outline(window), picture(window));
    unsafe {
        let dc = GetWindowDC(Some(window));
        // counted from the corner of the window
        ExcludeClipRect(dc, seen.left - r.left, seen.top - r.top, seen.right - r.left, seen.bottom - r.top);
        let _ = PatBlt(dc, 0, 0, wide(&r), high(&r), BLACKNESS);
        ReleaseDC(Some(window), dc);
    }
}

fn paint_soon(window: HWND) {
    let _ = unsafe { InvalidateRect(Some(window), None, false) };
}

/// Windows opens this menu by itself only from a title bar of its own, and only then sees to it that it offers what makes sense.
fn open_menu(window: HWND, at: POINT) {
    let (menu, maximised) = unsafe { (GetSystemMenu(window, false), IsZoomed(window).as_bool()) };
    for (entry, usable) in [(SC_RESTORE, maximised), (SC_MOVE, !maximised), (SC_SIZE, !maximised), (SC_MAXIMIZE, !maximised)] {
        let _ = unsafe { EnableMenuItem(menu, entry, if usable { MF_ENABLED } else { MF_GRAYED }) };
    }
    let _ = unsafe { SetMenuDefaultItem(menu, SC_CLOSE, 0) };
    let chosen = unsafe { TrackPopupMenuEx(menu, (TPM_RETURNCMD | TPM_RIGHTBUTTON).0, at.x, at.y, window, None) };
    if chosen.as_bool() {
        let _ = unsafe { PostMessageW(Some(window), WM_SYSCOMMAND, WPARAM(chosen.0 as usize), LPARAM(0)) };
    }
}

/// While an edge or corner is pulled: once the picture comes near the clip's shape, the edge in hand moves to where it is exact.
/// `r` is the window, `side` and `foot` what its frame adds.
fn magnet(edge: u32, r: RECT, shape: f64, (side, foot): (i32, i32)) -> Option<RECT> {
    let (w, h) = ((wide(&r) - 2 * side) as f64, (high(&r) - foot) as f64);
    if w <= 0.0 || h <= 0.0 || (w / h / shape - 1.0).abs() > MAGNET {
        return None;
    }
    let (w, h) = match edge {
        WMSZ_LEFT | WMSZ_RIGHT => (h * shape, h),
        WMSZ_TOP | WMSZ_BOTTOM => (w, w / shape),
        // the nearest corner that has the shape
        _ => {
            let h = (w * shape + h) / (shape * shape + 1.0);
            (h * shape, h)
        }
    };
    let (w, h) = (w.round() as i32 + 2 * side, h.round() as i32 + foot);
    let mut new = r;
    if matches!(edge, WMSZ_LEFT | WMSZ_TOPLEFT | WMSZ_BOTTOMLEFT) {
        new.left = r.right - w;
    } else {
        new.right = r.left + w;
    }
    if matches!(edge, WMSZ_TOP | WMSZ_TOPLEFT | WMSZ_TOPRIGHT) {
        new.top = r.bottom - h;
    } else {
        new.bottom = r.top + h;
    }
    Some(new)
}

/// Whether the window may be as small as `r`. Windows would enlarge it again, and move the edge across from the hand.
fn is_allowed(window: HWND, r: &RECT) -> bool {
    let mut limits = MINMAXINFO::default();
    unsafe { SendMessageW(window, WM_GETMINMAXINFO, None, Some(LPARAM(&raw mut limits as isize))) };
    wide(r) >= limits.ptMinTrackSize.x && high(r) >= limits.ptMinTrackSize.y
}

/// `r` moved so far that it lies within `room`, and cut to it where it is too large.
fn inside(r: RECT, room: RECT) -> RECT {
    let (w, h) = (wide(&r).min(wide(&room)), high(&r).min(high(&room)));
    sized(r.left.clamp(room.left, room.right - w), r.top.clamp(room.top, room.bottom - h), w, h)
}

fn bring_to_pointer(window: HWND) {
    let mut pointer = POINT::default();
    if unsafe { GetCursorPos(&mut pointer) }.is_ok() {
        let handle = HANDLE * unsafe { GetDpiForWindow(window) } as i32 / 96;
        let at = RECT { left: pointer.x, top: pointer.y, right: pointer.x + 1, bottom: pointer.y + 1 };
        if let Some(new) = under(pointer, outline(window), screen(&at).rcMonitor, handle) {
            move_to(window, new);
        }
    }
}

/// Where a window goes so that the pointer holds it as far across as it was on the `screen`, and at its title strip. None if the
/// pointer is on the window anyway.
fn under(pointer: POINT, r: RECT, screen: RECT, handle: i32) -> Option<RECT> {
    if (r.left..r.right).contains(&pointer.x) && (r.top..r.bottom).contains(&pointer.y) {
        return None;
    }
    let across = (pointer.x - screen.left) as i64 * wide(&r) as i64 / wide(&screen).max(1) as i64;
    let down = (pointer.y - screen.top).clamp(0, handle);
    Some(sized(pointer.x - across as i32, pointer.y - down, wide(&r), high(&r)))
}

fn wide(r: &RECT) -> i32 {
    r.right - r.left
}

fn high(r: &RECT) -> i32 {
    r.bottom - r.top
}

fn sized(left: i32, top: i32, wide: i32, high: i32) -> RECT {
    RECT { left, top, right: left + wide, bottom: top + high }
}

/// x and y as a mouse message carries them; negative on a screen to the left of the main one or above it.
fn unpacked(l: LPARAM) -> POINT {
    POINT { x: l.0 as i16 as i32, y: (l.0 >> 16) as i16 as i32 }
}

pub(crate) fn packed(p: POINT) -> LPARAM {
    LPARAM(((p.y as u16 as u32) << 16 | p.x as u16 as u32) as isize)
}

/// From the desktop to the picture.
pub(crate) fn to_picture(window: HWND, mut p: POINT) -> POINT {
    let _ = unsafe { ScreenToClient(window, &mut p) };
    p
}

fn attribute(window: HWND, which: DWMWINDOWATTRIBUTE, value: u32) {
    let _ = unsafe { DwmSetWindowAttribute(window, which, (&raw const value).cast(), size_of::<u32>() as u32) };
}

fn titled(style: u32) -> bool {
    style & WS_CAPTION.0 == WS_CAPTION.0
}

/// winit takes the title out of the window's style for as long as it is fullscreen.
fn fullscreen(window: HWND) -> bool {
    !titled(unsafe { GetWindowLongW(window, GWL_STYLE) } as u32)
}

/// Neither fullscreen nor maximised nor minimised.
fn windowed(window: HWND) -> bool {
    !fullscreen(window) && !unsafe { IsZoomed(window) }.as_bool() && !unsafe { IsIconic(window) }.as_bool()
}

/// The window with its invisible borders.
fn outline(window: HWND) -> RECT {
    let mut r = RECT::default();
    let _ = unsafe { GetWindowRect(window, &mut r) };
    r
}

/// The part of the window we draw, on the desktop.
fn picture(window: HWND) -> RECT {
    let (mut r, mut corner) = (RECT::default(), POINT::default());
    unsafe {
        let _ = GetClientRect(window, &mut r);
        let _ = ClientToScreen(window, &mut corner);
    }
    sized(corner.x, corner.y, r.right, r.bottom)
}

/// How wide Windows' invisible borders are: at either side, and below.
fn frame(window: HWND) -> (i32, i32) {
    let mut r = RECT::default();
    let _ = unsafe { AdjustWindowRectExForDpi(&mut r, WS_CAPTION | WS_THICKFRAME, false, WINDOW_EX_STYLE(0), GetDpiForWindow(window)) };
    (r.right, r.bottom)
}

/// Where Windows puts a window that it maximises, on the screen that has most of `on`: all of its frame lies outside.
fn filling(window: HWND, on: &RECT) -> RECT {
    let ((side, foot), room) = (frame(window), screen(on).rcWork);
    RECT { left: room.left - side, top: room.top - foot, right: room.right + side, bottom: room.bottom + foot }
}

fn move_to(window: HWND, r: RECT) {
    let _ = unsafe { SetWindowPos(window, None, r.left, r.top, wide(&r), high(&r), STAY) };
}

/// Makes `r` the picture of a window that is neither maximised nor fullscreen.
fn put(window: HWND, r: RECT) {
    // a screen with another scale changes the size on arrival; the second time the window is already there
    for _ in 0..2 {
        let (side, foot) = frame(window);
        let new = RECT { left: r.left - side, top: r.top, right: r.right + side, bottom: r.bottom + foot };
        if outline(window) != new {
            move_to(window, new);
        }
    }
}

/// The place of a window that isn't fullscreen. For a maximised or minimised one, where it goes when restored.
fn placement(window: HWND) -> Option<Place> {
    let mut p = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
    unsafe { GetWindowPlacement(window, &mut p) }.ok()?;
    let r = p.rcNormalPosition;
    // counted from the corner of the work area rather than of the screen
    let MONITORINFO { rcMonitor: whole, rcWork: work, .. } = screen(&r);
    let (x, y) = (work.left - whole.left, work.top - whole.top);
    let (side, foot) = frame(window);
    let shown = SHOW_WINDOW_CMD(p.showCmd as i32);
    Some(Place {
        picture: RECT { left: r.left + x + side, top: r.top + y, right: r.right + x - side, bottom: r.bottom + y - foot },
        dpi: unsafe { GetDpiForWindow(window) }.max(96),
        maximised: shown == SW_SHOWMAXIMIZED || shown == SW_SHOWMINIMIZED && p.flags.contains(WPF_RESTORETOMAXIMIZED),
    })
}

/// The screen that has most of `r`, or the nearest one.
fn screen(r: &RECT) -> MONITORINFO {
    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    let _ = unsafe { GetMonitorInfoW(MonitorFromRect(r, MONITOR_DEFAULTTONEAREST), &mut info) };
    info
}

fn on_a_screen(r: &RECT) -> bool {
    !unsafe { MonitorFromRect(r, MONITOR_DEFAULTTONULL) }.is_invalid()
}

/// Pixels per inch of that screen: 96 is 100 %.
fn dpi_at(r: &RECT) -> u32 {
    let (mut x, mut y) = (96, 96);
    let _ = unsafe { GetDpiForMonitor(MonitorFromRect(r, MONITOR_DEFAULTTONEAREST), MDT_EFFECTIVE_DPI, &mut x, &mut y) };
    x.max(96)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::sync::OnceLock;
    use std::thread;
    use windows::core::HSTRING;
    use windows::Win32::Graphics::Gdi::{RedrawWindow, RDW_INTERNALPAINT};
    use windows::Win32::System::Ole::RevokeDragDrop;
    use windows::Win32::UI::Input::KeyboardAndMouse::{VIRTUAL_KEY, VK_DOWN, VK_ESCAPE, VK_RETURN, VK_UP};

    const SCREEN: RECT = RECT { left: 0, top: 0, right: 2560, bottom: 1440 };
    /// what the taskbar leaves of it
    const ROOM: RECT = RECT { left: 0, top: 0, right: 2560, bottom: 1392 };
    const WIDE: f64 = 16.0 / 9.0;

    #[test]
    fn a_window_from_a_screen_that_is_gone_moves_onto_one_that_is_there() {
        assert_eq!(inside(sized(2700, 300, 1280, 720), ROOM), sized(1280, 300, 1280, 720));
        assert_eq!(inside(sized(-300, 1300, 1280, 720), ROOM), sized(0, 672, 1280, 720));
        assert_eq!(inside(sized(100, 100, 3000, 2000), ROOM), ROOM);
        assert_eq!(inside(sized(100, 100, 1280, 720), ROOM), sized(100, 100, 1280, 720));
    }

    #[test]
    fn the_edge_in_hand_snaps_to_the_shape_of_the_clip() {
        let pull = |edge, w, h| magnet(edge, sized(100, 100, w + 16, h + 8), WIDE, (8, 8));
        // the picture is 1290 x 720, ten too wide
        assert_eq!(pull(WMSZ_RIGHT, 1290, 720), Some(sized(100, 100, 1296, 728)));
        assert_eq!(pull(WMSZ_LEFT, 1290, 720), Some(sized(110, 100, 1296, 728)));
        assert_eq!(pull(WMSZ_BOTTOM, 1290, 720), Some(sized(100, 100, 1306, 734)));
        assert_eq!(pull(WMSZ_TOP, 1290, 720), Some(sized(100, 94, 1306, 734)));
        assert_eq!(pull(WMSZ_RIGHT, 1330, 720), None, "too far from it");
        assert_eq!(pull(WMSZ_RIGHT, -20, 720), None);
        for edge in [WMSZ_TOPLEFT, WMSZ_TOPRIGHT, WMSZ_BOTTOMLEFT, WMSZ_BOTTOMRIGHT] {
            let (old, new) = (sized(100, 100, 1306, 728), pull(edge, 1290, 720).unwrap());
            assert!(((wide(&new) - 16) as f64 / (high(&new) - 8) as f64 / WIDE - 1.0).abs() < 0.001);
            assert_eq!(new.left == old.left, matches!(edge, WMSZ_TOPRIGHT | WMSZ_BOTTOMRIGHT), "the corner across stays where it is");
            assert_eq!(new.top == old.top, matches!(edge, WMSZ_BOTTOMLEFT | WMSZ_BOTTOMRIGHT));
        }
    }

    #[test]
    fn a_hidden_taskbar_can_still_be_reached() {
        assert_eq!(short_of_bars(SCREEN, |edge| edge == ABE_BOTTOM), RECT { bottom: 1438, ..SCREEN });
        assert_eq!(short_of_bars(SCREEN, |edge| edge == ABE_LEFT), RECT { left: 2, ..SCREEN });
        assert_eq!(short_of_bars(SCREEN, |_| false), SCREEN);
    }

    #[test]
    fn a_window_pulled_out_of_fullscreen_hangs_at_the_pointer() {
        let window = sized(600, 300, 1000, 500);
        let at = |x, y| under(POINT { x, y }, window, SCREEN, 30);
        assert_eq!(at(1280, 12), Some(sized(780, 0, 1000, 500)), "held in the middle, as far down as before");
        assert_eq!(at(2559, 12), Some(sized(1560, 0, 1000, 500)));
        assert_eq!(at(1280, 1000), Some(sized(780, 970, 1000, 500)), "at its title strip");
        assert_eq!(at(700, 400), None, "the pointer is on it already");
    }

    #[test]
    fn only_a_press_in_fullscreen_can_pull_the_window_out_of_it() {
        with_window(|window, native| {
            let pressed = || {
                unsafe { SendMessageW(window, WM_LBUTTONDOWN, None, None) };
                native.pressed_in_fullscreen.get()
            };
            assert!(!pressed());
            enter_fullscreen(window);
            assert!(pressed());
            style(window, WS_OVERLAPPEDWINDOW, WINDOW_STYLE(0));
            assert!(native.pressed_in_fullscreen.get(), "still held while the window goes back");
            assert!(!pressed());
        });
    }

    #[test]
    fn a_place_survives_the_settings_file() {
        let place = Place { picture: sized(-1920, 40, 1280, 720), dpi: 144, maximised: false };
        for place in [place, Place { maximised: true, ..place }] {
            assert_eq!(Place::parse(&place.to_string()), Some(place));
        }
        assert_eq!(place.to_string(), "-1920 40 1280 720 144");
        for line in ["", "1 2 3", "0 0 0 720 96", "0 0 1280 -720 96", "0 0 1280 720 0", "a b c d e", "0 0 1280 720 99999999999"] {
            assert_eq!(Place::parse(line), None, "{line}");
        }
    }

    #[test]
    fn mouse_messages_reach_screens_left_of_the_main_one() {
        for p in [POINT { x: 5, y: 7 }, POINT { x: -1920, y: -8 }, POINT { x: 5119, y: 1439 }] {
            assert_eq!(unpacked(packed(p)), p);
        }
        assert_eq!(unpacked(LPARAM(0x0007_0005)), POINT { x: 5, y: 7 });
    }

    #[link(name = "user32", kind = "raw-dylib")]
    extern "system" {
        fn CreateDesktopW(name: PCWSTR, device: PCWSTR, mode: *const c_void, flags: u32, access: u32, security: *const c_void) -> *mut c_void;
        fn SetThreadDesktop(desktop: *mut c_void) -> i32;
    }

    #[link(name = "kernel32", kind = "raw-dylib")]
    extern "system" {
        fn GetCurrentThreadId() -> u32;
    }

    /// Runs a test with a window of the kind winit makes, on a desktop of its own that never gets to the screen.
    pub(crate) fn with_window(test: fn(HWND, &'static Native)) {
        static DESKTOP: OnceLock<isize> = OnceLock::new();
        let desktop = *DESKTOP.get_or_init(|| {
            const ALL: u32 = 0x1000_0000;
            let name = HSTRING::from(format!("mvp-test-{}", std::process::id()));
            unsafe { CreateDesktopW(PCWSTR(name.as_ptr()), PCWSTR::null(), std::ptr::null(), 0, ALL, std::ptr::null()) as isize }
        });
        thread::spawn(move || {
            assert_ne!(unsafe { SetThreadDesktop(desktop as *mut c_void) }, 0, "no desktop to test on");
            run(test);
        })
        .join()
        .unwrap();
    }

    /// The same on the ordinary desktop, for what depends on the taskbar. Such a window must stay hidden.
    fn with_hidden_window(test: fn(HWND, &'static Native)) {
        thread::spawn(move || run(test)).join().unwrap();
    }

    fn run(test: fn(HWND, &'static Native)) {
        let r = sized(300, 200, 1000, 600);
        unsafe {
            let window =
                CreateWindowExW(WS_EX_APPWINDOW, w!("STATIC"), w!("Test"), WS_OVERLAPPEDWINDOW, r.left, r.top, wide(&r), high(&r), None, None, None, None).unwrap();
            // winit leaves the whole window to the picture, and so does this
            let _ = SetWindowSubclass(window, Some(like_winit), 2, 0);
            let hook = SetWindowsHookExW(WH_CBT, Some(on_activation), None, GetCurrentThreadId()).unwrap();
            let _ = SetWindowPos(window, None, 0, 0, 0, 0, STAY | SWP_NOMOVE | SWP_NOSIZE | SWP_FRAMECHANGED);
            assert_eq!(picture(window), r);
            test(window, Native::attach(window.0 as isize, &Context::default()));
            // winit does this too
            let _ = RevokeDragDrop(window);
            DestroyWindow(window).unwrap();
            let _ = UnhookWindowsHookEx(hook);
        }
    }

    thread_local! {
        /// the mouse messages that got as far as winit
        static MOUSE: RefCell<Vec<(u32, POINT)>> = const { RefCell::new(Vec::new()) };
        /// how often a window of this test was about to become the active one
        static ACTIVATED: Cell<u32> = const { Cell::new(0) };
        /// a menu is open
        static IN_MENU: Cell<bool> = const { Cell::new(false) };
        /// for each frame, whether that was so
        static PAINTED: RefCell<Vec<bool>> = const { RefCell::new(Vec::new()) };
    }

    /// Somebody asks winit for a frame.
    const WM_WANT_FRAME: u32 = WM_APP;

    fn deliver_messages() {
        let mut message = MSG::default();
        while unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE) }.as_bool() {
            unsafe { DispatchMessageW(&message) };
        }
    }

    unsafe extern "system" fn like_winit(window: HWND, message: u32, w: WPARAM, l: LPARAM, _: usize, _: usize) -> LRESULT {
        match message {
            WM_NCCALCSIZE => return LRESULT(0),
            // STATIC would let everything through
            WM_NCHITTEST => return LRESULT(HTCLIENT as isize),
            WM_GETMINMAXINFO => {
                unsafe { (*(l.0 as *mut MINMAXINFO)).ptMinTrackSize = POINT { x: SMALLEST[0] as i32, y: SMALLEST[1] as i32 } };
                return LRESULT(0);
            }
            WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_MOUSELEAVE => MOUSE.with_borrow_mut(|heard| heard.push((message, unpacked(l)))),
            WM_WANT_FRAME => _ = unsafe { RedrawWindow(Some(window), None, None, RDW_INTERNALPAINT) },
            WM_ENTERMENULOOP | WM_EXITMENULOOP => IN_MENU.set(message == WM_ENTERMENULOOP),
            WM_PAINT | WM_TIMER => {
                if message == WM_PAINT {
                    PAINTED.with_borrow_mut(|painted| painted.push(IN_MENU.get()));
                }
                if IN_MENU.get() {
                    let _ = unsafe { PostMessageW(Some(window), WM_KEYDOWN, WPARAM(VK_ESCAPE.0 as usize), LPARAM(0)) };
                }
            }
            _ => {}
        }
        unsafe { DefSubclassProc(window, message, w, l) }
    }

    /// Counts, and refuses: whoever is at work here keeps the keyboard.
    unsafe extern "system" fn on_activation(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
        if code == HCBT_ACTIVATE as i32 || code == HCBT_SETFOCUS as i32 {
            ACTIVATED.set(ACTIVATED.get() + 1);
            return LRESULT(1);
        }
        unsafe { CallNextHookEx(None, code, w, l) }
    }

    fn style(window: HWND, add: WINDOW_STYLE, remove: WINDOW_STYLE) {
        unsafe { SetWindowLongW(window, GWL_STYLE, ((GetWindowLongW(window, GWL_STYLE) as u32 | add.0) & !remove.0) as i32) };
        let _ = unsafe { SetWindowPos(window, None, 0, 0, 0, 0, STAY | SWP_NOMOVE | SWP_NOSIZE | SWP_FRAMECHANGED) };
    }

    fn enter_fullscreen(window: HWND) {
        style(window, WINDOW_STYLE(0), WS_OVERLAPPEDWINDOW);
        move_to(window, screen(&outline(window)).rcMonitor);
    }

    fn leave_fullscreen(window: HWND, back: &WINDOWPLACEMENT) {
        style(window, WS_OVERLAPPEDWINDOW, WINDOW_STYLE(0));
        unsafe { SetWindowPlacement(window, back) }.unwrap();
    }

    #[test]
    fn the_picture_fills_the_window_the_work_area_or_the_screen() {
        with_window(|window, native| {
            let (side, foot) = frame(window);
            assert!(side > 0 && foot > 0);
            let first = picture(window);
            assert_eq!(first, sized(300, 200, 1000, 600), "the size asked for is that of the picture");
            assert_eq!(outline(window), RECT { left: 300 - side, top: 200, right: 1300 + side, bottom: 800 + foot }, "with borders to pull at outside");
            let MONITORINFO { rcMonitor: all, rcWork: work, .. } = screen(&first);
            for maximised in [false, true] {
                if maximised {
                    let _ = unsafe { ShowWindow(window, SW_MAXIMIZE) };
                    assert_eq!(picture(window), work_area(&outline(window)));
                    assert_eq!(wide(&picture(window)), wide(&work));
                }
                let place = native.place().unwrap();
                assert_eq!((place.picture, place.maximised), (first, maximised));
                let mut back = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
                unsafe { GetWindowPlacement(window, &mut back) }.unwrap();
                let before = picture(window);
                enter_fullscreen(window);
                assert_eq!((outline(window), picture(window)), (all, all), "nothing but the picture, from maximised: {maximised}");
                assert_eq!(native.place(), Some(place), "where to go back to");
                leave_fullscreen(window, &back);
                assert_eq!((picture(window), native.place()), (before, Some(place)));
            }
            let _ = unsafe { ShowWindow(window, SW_MINIMIZE) };
            assert!(native.place().unwrap().maximised, "minimised, but it comes back maximised");
            let _ = unsafe { ShowWindow(window, SW_RESTORE) };
            let _ = unsafe { ShowWindow(window, SW_RESTORE) };
            assert_eq!(picture(window), first);
        });
    }

    #[test]
    fn a_maximised_picture_leaves_the_taskbar_free_and_a_fullscreen_one_does_not() {
        with_hidden_window(|window, _| {
            let MONITORINFO { rcMonitor: all, rcWork: work, .. } = screen(&outline(window));
            let (side, foot) = frame(window);
            // what Windows makes of a window it maximises, by hand, because it would also show it
            style(window, WS_MAXIMIZE, WINDOW_STYLE(0));
            let maximised = RECT { left: work.left - side, top: work.top - foot, right: work.right + side, bottom: work.bottom + foot };
            move_to(window, maximised);
            assert_eq!(picture(window), work_area(&maximised));
            assert!(high(&picture(window)) <= high(&work));
            enter_fullscreen(window);
            assert_eq!((outline(window), picture(window)), (all, all));
            style(window, WS_OVERLAPPEDWINDOW, WINDOW_STYLE(0));
            assert_eq!((outline(window), picture(window)), (maximised, work_area(&maximised)), "winit leaves it as large as the screen");
        });
    }

    #[test]
    fn going_fullscreen_and_back_changes_the_picture_once() {
        with_window(|window, _| {
            let first = picture(window);
            let place = placement(window);
            style(window, WINDOW_STYLE(0), WS_OVERLAPPEDWINDOW);
            assert_eq!(picture(window), first, "winit hasn't moved the window yet");
            let all = screen(&first).rcMonitor;
            move_to(window, all);
            style(window, WS_OVERLAPPEDWINDOW, WINDOW_STYLE(0));
            assert_eq!(picture(window), all, "nor back");
            put(window, first);
            assert_eq!((picture(window), placement(window)), (first, place));
        });
    }

    #[test]
    fn a_window_at_the_side_of_the_screen_comes_back_to_it() {
        with_window(|window, _| {
            // Windows remembers where a snapped window was before, and that is where winit sends it
            let mut long_ago = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
            unsafe { GetWindowPlacement(window, &mut long_ago) }.unwrap();
            let floating = outline(window);
            let all = screen(&floating).rcMonitor;
            let half = RECT { right: all.left + wide(&all) / 2, ..all };
            move_to(window, half);
            for _ in 0..2 {
                enter_fullscreen(window);
                assert_eq!(picture(window), all);
                leave_fullscreen(window, &long_ago);
                assert_eq!(outline(window), half);
            }
            move_to(window, floating);
            assert_eq!(outline(window), floating, "from then on it goes where it is told");
        });
    }

    #[test]
    fn winit_learns_that_the_window_is_back() {
        with_window(|window, native| {
            let told = || {
                let mut frame = native.ctx.run_ui(Default::default(), |_| {});
                frame.textures_delta.clear();
                frame.viewport_output.into_iter().any(|(_, viewport)| viewport.commands.contains(&ViewportCommand::Minimized(false)))
            };
            for command in [SW_RESTORE, SW_SHOWNOACTIVATE, SW_MAXIMIZE] {
                let _ = unsafe { ShowWindow(window, SW_MINIMIZE) };
                assert!(unsafe { IsIconic(window) }.as_bool() && !told());
                let _ = unsafe { ShowWindow(window, command) };
                assert!(!unsafe { IsIconic(window) }.as_bool() && told() && !told(), "{command:?}: back, and winit told once");
            }
        });
    }

    #[test]
    fn the_screen_stays_on_only_while_a_clip_plays() {
        with_window(|_, native| {
            // what holds until now is the answer to the next request
            let holds = || unsafe { SetThreadExecutionState(ES_CONTINUOUS) };
            native.stay_awake(Awake::Screen);
            assert_eq!(holds(), ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED);
            native.stay_awake(Awake::Screen);
            assert_eq!(holds(), ES_CONTINUOUS, "nothing is asked for twice");
            native.stay_awake(Awake::Computer);
            native.stay_awake(Awake::Nothing);
            assert_eq!(holds(), ES_CONTINUOUS);
        });
    }

    #[test]
    fn progress_without_a_taskbar_button_does_no_harm() {
        with_hidden_window(|window, native| {
            for progress in [Progress::Busy, Progress::Part(0.5), Progress::Part(f32::NAN), Progress::Failed, Progress::None] {
                native.progress(progress);
            }
            assert!(native.taskbar.get().is_some());
            native.progress(Progress::Part(2.0));
            assert_eq!(native.progress.get(), (TBPF_NORMAL, 100));
            unsafe { SendMessageW(window, native.button_made, None, None) };
        });
    }

    #[test]
    fn the_buttons_under_the_preview_say_when_they_are_pressed() {
        with_hidden_window(|window, native| {
            let playing = MediaButtons { previous: false, play: true, next: true, playing: true };
            native.show_media_buttons(playing);
            assert!(native.bar.get() == Bar::Missing && native.signs.get().0 .0 == 0, "there is nothing to put them under yet");
            unsafe { SendMessageW(window, native.button_made, None, None) };
            native.show_media_buttons(playing);
            assert!(!native.stale.get() && native.signs.get().1.iter().all(|icon| !icon.is_invalid()));
            assert_eq!(native.media_button(), None);
            for button in [3, 2, 7, 1] {
                unsafe { SendMessageW(window, WM_COMMAND, Some(WPARAM((THBN_CLICKED as usize) << 16 | button)), None) };
            }
            let pressed: Vec<MediaButton> = std::iter::from_fn(|| native.media_button()).collect();
            assert_eq!(pressed, [MediaButton::Next, MediaButton::PlayPause, MediaButton::Previous]);
        });
    }

    #[test]
    fn the_signs_on_them_are_sharp_at_their_own_size() {
        let pause = cover(PAUSE, 16);
        assert_eq!(pause.iter().filter(|alpha| **alpha == 255).count(), 2 * 3 * 10);
        assert!(pause.iter().all(|alpha| [0, 255].contains(alpha)));
        let (previous, next) = (cover(PREVIOUS, 24), cover(NEXT, 24));
        let lit = |sign: &[u8]| sign.iter().map(|alpha| u32::from(*alpha)).sum::<u32>();
        assert!(lit(&previous) > 0 && lit(&previous).abs_diff(lit(&next)) < 2000, "one is the other in a mirror");
    }

    #[test]
    fn a_change_of_settings_is_noticed() {
        with_window(|window, native| {
            let now = Preferences::read();
            assert!(now.message >= 1.0 && now.double_click >= 0.1);
            native.preferences.set(Preferences { animations: !now.animations, ..now });
            unsafe { SendMessageW(window, WM_SETTINGCHANGE, None, None) };
            assert_eq!(native.preferences(), now);
        });
    }

    #[test]
    fn a_window_opens_where_it_was() {
        with_window(|window, native| {
            let dpi = unsafe { GetDpiForWindow(window) };
            let room = screen(&picture(window)).rcWork;
            let old = Place { picture: sized(room.left + 80, room.top + 60, 1280, 700), dpi, maximised: false };
            native.open(Some(old), None);
            assert_eq!(native.place(), Some(old));
            native.open(Some(old), Some((2560, 1440)));
            assert_eq!(native.place().unwrap().picture, sized(room.left + 80, room.top + 50, 1280, 720), "in the clip's shape around the same middle");
            native.open(Some(Place { maximised: true, ..old }), None);
            assert_eq!((native.place(), picture(window)), (Some(Place { maximised: true, ..old }), work_area(&room)));
            assert!(!unsafe { IsWindowVisible(window) }.as_bool(), "the first frame shows it, not this");
            assert_eq!(ACTIVATED.get(), 0, "nor does it take the keyboard before that");
            // what winit does then
            let _ = unsafe { ShowWindow(window, SW_SHOW) };
            let _ = unsafe { ShowWindow(window, SW_MAXIMIZE) };
            assert_eq!((picture(window), ACTIVATED.get()), (work_area(&room), 1));
            let _ = unsafe { ShowWindow(window, SW_RESTORE) };
            assert_eq!((native.place(), picture(window)), (Some(old), old.picture));
        });
    }

    #[test]
    fn a_window_that_learns_its_scale_late_keeps_the_size_it_was_given() {
        with_window(|window, native| {
            // Windows makes no window larger than the screen, whichever that is here
            let (given, other) = (picture(window), sized(300, 200, 900, 560));
            native.arriving.set(Some(given));
            let scale = || unsafe { SendMessageW(window, WM_DPICHANGED, Some(WPARAM(96 << 16 | 96)), Some(LPARAM(&raw const other as isize))) };
            scale();
            assert_eq!(picture(window), given);
            scale();
            assert_eq!(outline(window), other, "but only once");
        });
    }

    #[test]
    fn another_scale_leaves_a_window_that_fills_the_screen_filling_it() {
        with_window(|window, _| {
            let all = screen(&picture(window)).rcMonitor;
            let scale = || {
                let wanted = sized(all.left + 200, all.top + 100, 1500, 900);
                unsafe { SendMessageW(window, WM_DPICHANGED, Some(WPARAM(144 << 16 | 144)), Some(LPARAM(&raw const wanted as isize))) };
            };
            let _ = unsafe { ShowWindow(window, SW_MAXIMIZE) };
            let maximised = (outline(window), picture(window));
            scale();
            assert_eq!((outline(window), picture(window)), maximised);
            enter_fullscreen(window);
            scale();
            assert_eq!((outline(window), picture(window)), (all, all));
        });
    }

    #[test]
    fn the_first_window_opens_in_the_middle() {
        with_window(|window, native| {
            let room = screen(&picture(window)).rcWork;
            native.open(None, None);
            let new = picture(window);
            assert_eq!((wide(&new), high(&new)), (1000, 600));
            assert!((new.left + new.right - room.left - room.right).abs() < 2 && (new.top + new.bottom - room.top - room.bottom).abs() < 2);
        });
    }

    #[test]
    fn edges_and_the_maximise_button_belong_to_windows() {
        with_window(|window, native| {
            let hit = |x, y| {
                let at = picture(window);
                unsafe { SendMessageW(window, WM_NCHITTEST, None, Some(packed(POINT { x: at.left + x, y: at.top + y }))) }.0 as u32
            };
            native.maximise_button(Some(Rect::from_min_max([900.0, 0.0].into(), [940.0, 40.0].into())));
            assert_eq!([hit(3, 3), hit(500, 3), hit(995, 3)], [HTTOPLEFT, HTTOP, HTTOPRIGHT]);
            assert_eq!([hit(500, 6), hit(3, 300), hit(995, 595)], [HTCLIENT; 3]);
            assert_eq!([hit(920, 20), hit(900, 0), hit(940, 20)], [HTMAXBUTTON, HTMAXBUTTON, HTCLIENT]);
            native.maximise_button(None);
            assert_eq!(hit(920, 20), HTCLIENT);
            enter_fullscreen(window);
            assert_eq!(hit(500, 3), HTCLIENT, "there is nothing to pull at in fullscreen");
        });
    }

    #[test]
    fn the_maximise_button_is_still_one_for_egui() {
        with_window(|window, native| {
            native.maximise_button(Some(Rect::from_min_max([900.0, 0.0].into(), [940.0, 40.0].into())));
            let corner = picture(window);
            let on_screen = packed(POINT { x: corner.left + 920, y: corner.top + 20 });
            let say = |message, code: u32, at| unsafe { SendMessageW(window, message, Some(WPARAM(code as usize)), Some(at)) };
            let heard = || MOUSE.take().into_iter().map(|(message, at)| (message, at.x, at.y)).collect::<Vec<_>>();
            say(WM_NCMOUSEMOVE, HTMAXBUTTON, on_screen);
            say(WM_NCLBUTTONDOWN, HTMAXBUTTON, on_screen);
            say(WM_NCLBUTTONUP, HTMAXBUTTON, on_screen);
            assert_eq!(heard(), [(WM_MOUSEMOVE, 920, 20), (WM_LBUTTONDOWN, 920, 20), (WM_LBUTTONUP, 920, 20)]);
            // the picture ends where the button begins, but nobody left
            say(WM_MOUSELEAVE, 0, LPARAM(0));
            assert_eq!(heard(), []);
            say(WM_NCMOUSELEAVE, 0, LPARAM(0));
            assert_eq!(heard(), [(WM_MOUSELEAVE, 0, 0)]);
            // from the button straight into the picture
            say(WM_NCMOUSEMOVE, HTMAXBUTTON, on_screen);
            say(WM_MOUSEMOVE, 0, packed(POINT { x: 500, y: 300 }));
            assert_eq!(heard(), [(WM_MOUSEMOVE, 920, 20), (WM_MOUSELEAVE, 0, 0), (WM_MOUSEMOVE, 500, 300)]);
            // the frame is none of egui's business
            say(WM_NCMOUSEMOVE, HTTOP, on_screen);
            assert_eq!(heard(), []);
        });
    }

    #[test]
    fn a_clip_goes_on_playing_behind_a_menu() {
        with_window(|window, native| {
            let _ = unsafe { ShowWindow(window, SW_SHOWNOACTIVATE) };
            deliver_messages();
            PAINTED.take();
            native.system_menu([100.0, 20.0].into());
            unsafe {
                PostMessageW(Some(window), WM_WANT_FRAME, WPARAM(0), LPARAM(0)).unwrap();
                // so that it doesn't stay open if nothing is painted
                SetTimer(Some(window), 1, 2000, None);
            }
            deliver_messages();
            let painted = PAINTED.take();
            assert!(painted.contains(&true), "with the menu open");
            assert_eq!(painted.last(), Some(&false), "and when it has closed");
        });
    }

    #[test]
    fn the_window_menu_offers_what_makes_sense_and_does_it() {
        with_window(|window, native| {
            let choose = |keys: &[VIRTUAL_KEY]| {
                native.system_menu([100.0, 20.0].into());
                for key in keys {
                    unsafe { PostMessageW(Some(window), WM_KEYDOWN, WPARAM(key.0 as usize), LPARAM(0)) }.unwrap();
                }
                deliver_messages();
                let menu = unsafe { GetSystemMenu(window, false) };
                [SC_RESTORE, SC_MOVE, SC_SIZE, SC_MINIMIZE, SC_MAXIMIZE, SC_CLOSE].map(|entry| unsafe { GetMenuState(menu, entry, MF_BYCOMMAND) } & MF_GRAYED.0 == 0)
            };
            let first = picture(window);
            // from the bottom up, past "Close"
            assert_eq!(choose(&[VK_UP, VK_UP, VK_RETURN]), [false, true, true, true, true, true]);
            assert!(unsafe { IsZoomed(window) }.as_bool(), "maximised");
            assert_eq!(choose(&[VK_ESCAPE]), [true, false, false, true, false, true]);
            assert!(unsafe { IsZoomed(window) }.as_bool(), "nothing was chosen");
            choose(&[VK_DOWN, VK_RETURN]);
            assert_eq!(picture(window), first, "restored");
        });
    }

    #[test]
    fn a_window_held_at_its_edge_snaps_only_with_a_clip() {
        with_window(|window, native| {
            let (side, foot) = frame(window);
            let pull = || {
                let mut r = sized(0, 0, 1290 + 2 * side, 720 + foot);
                let done = unsafe { SendMessageW(window, WM_SIZING, Some(WPARAM(WMSZ_RIGHT as usize)), Some(LPARAM(&raw mut r as isize))) };
                (done.0, wide(&r) - 2 * side)
            };
            assert_eq!(pull().1, 1290);
            native.clip_shape(Some(WIDE));
            assert_eq!(pull(), (1, 1280));
            native.clip_shape(Some(f64::NAN));
            assert_eq!(pull().1, 1290);
        });
    }

    #[test]
    fn at_its_smallest_a_window_stays_where_it_is() {
        with_window(|window, native| {
            put(window, sized(300, 200, 10, 10));
            let smallest = outline(window);
            assert_eq!(picture(window), sized(300, 200, 360, 220));
            // the picture would have to be eight pixels narrower
            native.clip_shape(Some(1.6));
            let mut r = smallest;
            unsafe { SendMessageW(window, WM_SIZING, Some(WPARAM(WMSZ_LEFT as usize)), Some(LPARAM(&raw mut r as isize))) };
            move_to(window, r);
            assert_eq!(outline(window), smallest);
        });
    }

    #[test]
    fn another_scale_takes_the_rectangle_windows_asks_for() {
        with_window(|window, _| {
            let wanted = sized(400, 100, 1516, 912);
            unsafe { SendMessageW(window, WM_DPICHANGED, Some(WPARAM(144 << 16 | 144)), Some(LPARAM(&raw const wanted as isize))) };
            assert_eq!(outline(window), wanted);
        });
    }

    #[test]
    fn the_exe_carries_the_icon_in_every_size() {
        use windows::Win32::Graphics::Gdi::{GetDC, GetDIBits, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS};
        for (size, cut) in crate::mark::SIZES {
            let mut pixels = vec![0_u8; (size * size * 4) as usize];
            unsafe {
                let module = GetModuleHandleW(None).unwrap();
                let side = size as i32;
                let icon = LoadImageW(Some(module.into()), PCWSTR(1 as *const u16), IMAGE_ICON, side, side, LR_DEFAULTCOLOR).unwrap();
                let mut parts = ICONINFO::default();
                GetIconInfo(HICON(icon.0), &mut parts).unwrap();
                let head = BITMAPINFOHEADER { biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: side, biHeight: -side, biPlanes: 1, biBitCount: 32, ..Default::default() };
                let mut form = BITMAPINFO { bmiHeader: head, ..Default::default() };
                assert_eq!(GetDIBits(GetDC(None), parts.hbmColor, 0, size, Some(pixels.as_mut_ptr().cast()), &mut form, DIB_RGB_COLORS), side);
            }
            for pixel in pixels.chunks_mut(4) {
                pixel.swap(0, 2);
            }
            assert!(pixels == crate::mark::rgba(size, cut), "{size}");
        }
    }
}
