//! The window as macOS sees it. It has the system's own frame, shadow and corners, but the picture fills all of it: the title bar
//! is see-through, and of what is usually in it only the three buttons are left, which come and go with the title strip. Also here:
//! where the window was last time, keeping the computer awake, and what the user has set for all programs.
//!
//! Nearly all of this may only be asked for on the main thread, which is where the interface runs.

use std::cell::{Cell, RefCell};
use std::ffi::CStr;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, OnceLock, Weak};
use std::time::{Duration, Instant};

use block2::RcBlock;
use eframe::egui::{Context, Event, PointerButton, Pos2, RawInput, Rect};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool, Imp, ProtocolObject, Sel};
use objc2::{ffi, sel, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSApplication, NSEvent, NSEventModifierFlags, NSFloatingWindowLevel, NSMenu, NSMenuItem, NSScreen, NSView, NSWindow, NSWindowButton,
    NSWindowDidExitFullScreenNotification, NSWindowStyleMask, NSWorkspace, NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification,
};
use objc2_foundation::{ns_string, NSActivityOptions, NSNotificationCenter, NSObjectProtocol, NSProcessInfo, NSRect, NSString};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::dpi::{LogicalPosition, LogicalSize};
use winit::window::Window;

use crate::desktop::fit;
pub use crate::desktop::{Awake, MediaButton, MediaButtons, Preferences, Progress, SMALLEST};
use crate::drag::{self, Drags, Files};
use crate::instance;
pub use crate::place::Place;
use crate::place::{inside, Spot};

/// Clips can't be pulled out of the window into another program.
pub const DRAGS_OUT: bool = false;

/// A window that has kept its place for so long isn't on its way to or from filling the screen.
const SETTLED: Duration = Duration::from_millis(500);
/// The place is written down in points, which are the same size on every screen here.
const DPI: u32 = 96;
/// How much is left of the three buttons while they aren't seen. Quite gone, ⌘W and ⌘M couldn't press them either.
const UNSEEN: f64 = 1e-100;
const BUTTONS: [NSWindowButton; 3] = [NSWindowButton::CloseButton, NSWindowButton::MiniaturizeButton, NSWindowButton::ZoomButton];

static WINDOW: OnceLock<Handle> = OnceLock::new();

/// The window itself is eframe's, which ends once nobody else holds on to it.
pub type Handle = Weak<Window>;

pub fn handle(cc: &eframe::CreationContext<'_>) -> Handle {
    cc.winit_window().map(Arc::downgrade).unwrap_or_default()
}

/// None until there is one.
pub fn window() -> Option<Arc<Window>> {
    WINDOW.get()?.upgrade()
}

/// The same as AppKit has it.
pub fn system_window() -> Option<Retained<NSWindow>> {
    content(&*window()?)?.window()
}

fn content(window: &Window) -> Option<Retained<NSView>> {
    let RawWindowHandle::AppKit(handle) = window.window_handle().ok()?.as_raw() else { return None };
    // SAFETY: it is the view of a window that is there, and winit only tells the main thread
    unsafe { Retained::retain(handle.ns_view.as_ptr().cast()) }
}

pub fn is_minimised() -> bool {
    system_window().is_some_and(|window| window.isMiniaturized())
}

/// Off the screen at once, for whatever still has to be done before the process can end.
pub fn hide() {
    if let Some(window) = window() {
        window.set_visible(false);
    }
}

/// The program in front goes first by itself here.
pub fn go_first(_first: bool) {}

/// A file has come from outside.
pub fn come_forward(window: &Window) {
    window.set_minimized(false);
    window.focus_window();
}

pub struct Native {
    window: Handle,
    ctx: Context,
    /// where it was when it last filled neither its screen nor all the desktop leaves free
    normal: Cell<Option<Spot>>,
    /// where it is now, and since when
    now: Cell<Option<(Spot, Instant)>>,
    maximised: Cell<bool>,
    preferences: Rc<Cell<Preferences>>,
    /// what is kept awake, and the note about it that the system has for as long
    awake: RefCell<(Awake, Option<Retained<ProtocolObject<dyn NSObjectProtocol>>>)>,
    /// it is to stay above others, which is forgotten in full screen
    on_top: Rc<Cell<bool>>,
    /// a click with Control goes on as one with the other button
    other_button: Cell<bool>,
    drags: Drags,
}

impl Native {
    /// Once, from the app's constructor, while the window is still hidden. Stays until the process ends.
    pub fn attach(window: Handle, ctx: &Context) -> &'static Native {
        let main = MainThreadMarker::new().expect("the interface runs on the main thread");
        let _ = WINDOW.set(window.clone());
        let native: &'static Native = Box::leak(Box::new(Native {
            window,
            ctx: ctx.clone(),
            normal: Cell::default(),
            now: Cell::default(),
            maximised: Cell::default(),
            preferences: Rc::new(Cell::new(PLAIN)),
            awake: RefCell::default(),
            on_top: Rc::default(),
            other_button: Cell::default(),
            drags: Drags,
        }));
        NSWindow::setAllowsAutomaticWindowTabbing(false, main);
        if let Some(view) = content(&native.window()) {
            keep_from_moving_the_window(&view);
        }
        add_window_menu(main);
        native.follow_full_screen();
        if !cfg!(feature = "robot") {
            native.follow_preferences();
        }
        native
    }

    fn window(&self) -> Arc<Window> {
        self.window.upgrade().expect("asked for only while there is a window")
    }

    pub(crate) fn drags(&self) -> &Drags {
        &self.drags
    }

    pub fn can_stay_on_top(&self) -> bool {
        true
    }

    /// egui has been told as well.
    pub fn stay_on_top(&self, on: bool) {
        self.on_top.set(on);
    }

    /// A window comes back from full screen as an ordinary one.
    fn follow_full_screen(&self) {
        let on_top = Rc::clone(&self.on_top);
        let back = RcBlock::new(move |_| {
            if let Some(window) = system_window().filter(|_| on_top.get()) {
                window.setLevel(NSFloatingWindowLevel);
            }
        });
        // SAFETY: without a queue it is called where it is posted, which is on the main thread
        unsafe { NSNotificationCenter::defaultCenter().addObserverForName_object_queue_usingBlock(Some(NSWindowDidExitFullScreenNotification), None, None, &back) };
    }

    fn follow_preferences(&self) {
        self.preferences.set(read_preferences());
        let (preferences, ctx) = (Rc::clone(&self.preferences), self.ctx.clone());
        let changed = RcBlock::new(move |_| {
            preferences.set(read_preferences());
            ctx.request_repaint();
        });
        let centre = NSWorkspace::sharedWorkspace().notificationCenter();
        // SAFETY: as above
        unsafe { centre.addObserverForName_object_queue_usingBlock(Some(NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification), None, None, &changed) };
    }

    /// Once, after `attach` and before the window is shown: puts it where it was at the end of the last run, inside what the menu bar
    /// and the Dock leave of the screen. With a clip it takes the clip's shape, the area staying the same. `clip` is the size one
    /// sees, in pixels, after rotation. A first time it stands in the middle.
    pub fn open(&self, last: Option<Place>, clip: Option<(u32, u32)>) {
        let now = self.window().inner_size().to_logical::<f64>(self.window().scale_factor());
        let now = Place { spot: Spot { at: None, size: (now.width.round() as i32, now.height.round() as i32) }, dpi: DPI, maximised: false };
        let Place { spot: old, maximised, .. } = last.unwrap_or(now);
        let middle = old.at.map(|(x, y)| (x + old.size.0 / 2, y + old.size.1 / 2));
        let Some((room, scale)) = room(&screens(), middle) else { return };
        let (mut w, mut h) = (f64::from(old.size.0), f64::from(old.size.1));
        if let Some(clip) = clip.filter(|(w, h)| *w > 0 && *h > 0) {
            // by its pixels, of which there may be four to a point
            let [wide, high] = [room[2], room[3]].map(|side| f64::from(side) * scale);
            [w, h] = fit(clip, w * h * scale * scale, SMALLEST.map(|side| f64::from(side) * scale), [wide, high]).map(|side| side / scale);
        }
        let (w, h) = (w.round() as i32, h.round() as i32);
        let (x, y) = middle.unwrap_or((room[0] + room[2] / 2, room[1] + room[3] / 2));
        let [x, y, w, h] = inside([x - w / 2, y - h / 2, w, h], room);
        let window = self.window();
        let _ = window.request_inner_size(LogicalSize::new(w, h));
        window.set_outer_position(LogicalPosition::new(x, y));
        window.set_maximized(maximised);
        self.normal.set(Some(Spot { at: Some((x, y)), size: (w, h) }));
        self.maximised.set(maximised);
    }

    /// Takes note of where the window is, for when it no longer is.
    fn look(&self) {
        let (inner, fullscreen, maximised, minimised) = self.ctx.input(|i| {
            let v = i.viewport();
            (v.inner_rect, v.fullscreen.unwrap_or(false), v.maximized.unwrap_or(false), v.minimized.unwrap_or(false))
        });
        if fullscreen || minimised {
            return self.now.set(None);
        }
        self.maximised.set(maximised);
        let Some(at) = inner.filter(|_| !maximised) else { return self.now.set(None) };
        let [x, y, w, h] = [at.left(), at.top(), at.width(), at.height()].map(|side| side.round() as i32);
        let spot = Spot { at: Some((x, y)), size: (w, h) };
        match self.now.get() {
            Some((known, since)) if known == spot => {
                if since.elapsed() >= SETTLED {
                    self.normal.set(Some(spot));
                }
            }
            _ => self.now.set(Some((spot, Instant::now()))),
        }
    }

    /// Where to open next time. In fullscreen that is where the window was before.
    pub fn place(&self) -> Option<Place> {
        // nothing has happened since
        let settled = self.now.get().filter(|(_, since)| since.elapsed() >= SETTLED).map(|(spot, _)| spot);
        Some(Place { spot: settled.or(self.normal.get())?, dpi: DPI, maximised: self.maximised.get() })
    }

    /// Each frame. The clip's shape is for a hand that resizes the window, which here is the system's.
    pub fn clip_shape(&self, _shape: Option<f64>) {
        self.look();
    }

    /// For the layouts Windows 11 offers there.
    pub fn maximise_button(&self, _at: Option<Rect>) {}

    /// Before each frame: what egui isn't told here. Whether the window fills the screen or is minimised, and that a click with
    /// Control is one with the other button.
    pub fn complete(&self, raw: &mut RawInput) {
        if let Some(window) = system_window() {
            let facts = raw.viewports.entry(raw.viewport_id).or_default();
            (facts.maximized, facts.minimized) = (Some(window.isZoomed()), Some(window.isMiniaturized()));
        }
        for event in &mut raw.events {
            let Event::PointerButton { button: button @ PointerButton::Primary, pressed, modifiers, .. } = event else { continue };
            if *pressed {
                self.other_button.set(modifiers.ctrl);
            }
            if self.other_button.get() {
                *button = PointerButton::Secondary;
                modifiers.ctrl = false;
            }
        }
    }

    /// The window's three buttons, as far as the title strip is there. `covered`: something lies where they are.
    pub fn show_buttons(&self, alpha: f32, covered: bool) {
        let Some(window) = system_window() else { return };
        // there they are in a bar of the system's, which comes when the pointer goes to the top of the screen
        let full = window.styleMask().contains(NSWindowStyleMask::FullScreen);
        let (alpha, hidden) = if full { (1.0, false) } else { (f64::from(alpha).max(UNSEEN), covered) };
        for button in BUTTONS.into_iter().filter_map(|button| window.standardWindowButton(button)) {
            if button.alphaValue() != alpha {
                button.setAlphaValue(alpha);
            }
            if button.isHidden() != hidden {
                button.setHidden(hidden);
            }
        }
    }

    /// The Dock has nothing for it that wouldn't mean drawing the icon.
    pub fn progress(&self, _progress: Progress) {}

    /// Buttons under a window's preview are something of Windows'.
    pub fn show_media_buttons(&self, _buttons: MediaButtons) {}

    pub fn media_button(&self) -> Option<MediaButton> {
        None
    }

    /// Each time the app's logic runs. Lasts until told otherwise, or until the process ends.
    pub fn stay_awake(&self, awake: Awake) {
        let mut held = self.awake.borrow_mut();
        if held.0 == awake {
            return;
        }
        let system = NSProcessInfo::processInfo();
        let (options, why) = match awake {
            Awake::Nothing => (None, ""),
            Awake::Computer => (Some(NSActivityOptions::UserInitiated), "Working"),
            Awake::Screen => (Some(NSActivityOptions::UserInitiated | NSActivityOptions::IdleDisplaySleepDisabled), "Playing"),
        };
        let new = options.map(|options| system.beginActivityWithOptions_reason(options, &NSString::from_str(why)));
        let (_, old) = std::mem::replace(&mut *held, (awake, new));
        if let Some(old) = old {
            // SAFETY: what beginActivity gave, and once
            unsafe { system.endActivity(&old) };
        }
    }

    /// Kept up to date: the interface is drawn again when the user changes one of them.
    pub fn preferences(&self) -> Preferences {
        self.preferences.get()
    }

    pub fn drag_out(&self, _files: &[PathBuf]) {}

    pub fn dragging(&self) -> bool {
        false
    }

    /// The menu every window has: none here.
    pub fn system_menu(&self, _at: Pos2) -> bool {
        false
    }

    /// Each time the app's logic runs: whether there is something to lose when the player is quit.
    pub fn busy(&self, busy: bool) {
        instance::set_busy(busy);
    }

    /// The files another program holds over the window.
    pub fn held(&self) -> Option<Files> {
        drag::held(&self.ctx)
    }

    /// The files just dropped on the window, once.
    pub fn dropped(&self) -> Option<Files> {
        drag::dropped(&self.ctx)
    }
}

/// As a Mac comes. For how long a message stays and how far a notch of the wheel goes there is no setting to ask for.
const PLAIN: Preferences = Preferences { animations: true, message: 5.0, double_click: 0.5, lines: 3.0, high_contrast: false };

fn read_preferences() -> Preferences {
    let system = NSWorkspace::sharedWorkspace();
    Preferences {
        animations: !system.accessibilityDisplayShouldReduceMotion(),
        double_click: NSEvent::doubleClickInterval() as f32,
        high_contrast: system.accessibilityDisplayShouldIncreaseContrast() || system.accessibilityDisplayShouldReduceTransparency(),
        ..PLAIN
    }
}

/// What is pressed where the title bar is would otherwise pull at the window: a button there, or the clip's name.
fn keep_from_moving_the_window(view: &NSView) {
    extern "C-unwind" fn no(_: &AnyObject, _: Sel) -> Bool {
        Bool::NO
    }
    const TYPES: &CStr = if cfg!(target_arch = "aarch64") { c"B@:" } else { c"c@:" };
    let object: &AnyObject = view;
    // SAFETY: what NSView has under this name looks like that, and winit's view leaves it as it is
    unsafe {
        let no = std::mem::transmute::<extern "C-unwind" fn(&AnyObject, Sel) -> Bool, Imp>(no);
        ffi::class_addMethod(std::ptr::from_ref(object.class()).cast_mut(), sel!(mouseDownCanMoveWindow), no, TYPES.as_ptr());
    }
}

/// winit's own has only what is about the program. These are found by their keys more than they are looked at.
fn add_window_menu(main: MainThreadMarker) {
    let app = NSApplication::sharedApplication(main);
    let Some(bar) = app.mainMenu() else { return };
    let menu = NSMenu::initWithTitle(NSMenu::alloc(main), ns_string!("Window"));
    let (command, control) = (NSEventModifierFlags::Command, NSEventModifierFlags::Control);
    let items = [
        ("Minimise", sel!(performMiniaturize:), "m", command),
        ("Zoom", sel!(performZoom:), "", command),
        ("Enter Full Screen", sel!(toggleFullScreen:), "f", command | control),
        ("Close", sel!(performClose:), "w", command),
    ];
    for (name, does, key, held) in items {
        // SAFETY: every window knows these
        let item = unsafe { NSMenuItem::initWithTitle_action_keyEquivalent(NSMenuItem::alloc(main), &NSString::from_str(name), Some(does), &NSString::from_str(key)) };
        item.setKeyEquivalentModifierMask(held);
        menu.addItem(&item);
    }
    let head = NSMenuItem::new(main);
    head.setSubmenu(Some(&menu));
    bar.addItem(&head);
    app.setWindowsMenu(Some(&menu));
}

/// A screen as the rest of the player counts, from the top left corner of the main one: left, top, width and height in points. Then
/// the same of what the menu bar and the Dock leave, and how many pixels a point has.
type Screen = ([i32; 4], [i32; 4], f64);

fn screens() -> Vec<Screen> {
    let Some(main) = MainThreadMarker::new() else { return Vec::new() };
    let all = NSScreen::screens(main);
    // the one with the menu bar comes first
    let height = all.iter().next().map_or(0.0, |first| first.frame().size.height);
    all.iter().map(|screen| (turned(screen.frame(), height), turned(screen.visibleFrame(), height), screen.backingScaleFactor())).collect()
}

/// AppKit counts upwards from the lower left corner of the main screen, which is so high.
fn turned(r: NSRect, height: f64) -> [i32; 4] {
    [r.origin.x, height - r.origin.y - r.size.height, r.size.width, r.size.height].map(|n| n.round() as i32)
}

/// What is free of the screen this point is on, or else of the main one, and that one's scale.
fn room(screens: &[Screen], at: Option<(i32, i32)>) -> Option<([i32; 4], f64)> {
    let has = |r: &[i32; 4], (x, y): (i32, i32)| (r[0]..r[0] + r[2]).contains(&x) && (r[1]..r[1] + r[3]).contains(&y);
    let screen = at.and_then(|at| screens.iter().find(|(all, ..)| has(all, at))).or(screens.first())?;
    Some((screen.1, screen.2))
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{Modifiers, ViewportId};
    use objc2_foundation::{NSPoint, NSSize};

    #[test]
    fn screens_are_counted_from_the_top() {
        let rect = |x: f64, y: f64, w: f64, h: f64| NSRect::new(NSPoint::new(x, y), NSSize::new(w, h));
        // the menu bar takes 25 points at the top, the Dock 80 at the bottom
        assert_eq!(turned(rect(0.0, 80.0, 1440.0, 795.0), 900.0), [0, 25, 1440, 795]);
        // a larger one beside it, whose lower edges are level
        assert_eq!(turned(rect(1440.0, 0.0, 2560.0, 1440.0), 900.0), [1440, -540, 2560, 1440]);
        let screens = [([0, 0, 1440, 900], [0, 25, 1440, 795], 2.0), ([1440, -540, 2560, 1440], [1440, -515, 2560, 1415], 1.0)];
        assert_eq!(room(&screens, Some((2000, -100))), Some(([1440, -515, 2560, 1415], 1.0)));
        assert_eq!(room(&screens, Some((9000, 0))), Some(([0, 25, 1440, 795], 2.0)), "gone: the main one");
        assert_eq!(room(&screens, None), Some(([0, 25, 1440, 795], 2.0)));
        assert_eq!(room(&[], None), None);
    }

    #[test]
    fn a_click_with_control_is_one_with_the_other_button() {
        let native = Native {
            window: Handle::new(),
            ctx: Context::default(),
            normal: Cell::default(),
            now: Cell::default(),
            maximised: Cell::default(),
            preferences: Rc::new(Cell::new(PLAIN)),
            awake: RefCell::default(),
            on_top: Rc::default(),
            other_button: Cell::default(),
            drags: Drags,
        };
        let control = Modifiers { ctrl: true, ..Default::default() };
        let pressed = |button, down, modifiers| {
            let event = Event::PointerButton { pos: Pos2::ZERO, button, pressed: down, modifiers };
            let mut raw = RawInput { events: vec![event], viewport_id: ViewportId::ROOT, ..Default::default() };
            native.complete(&mut raw);
            let Event::PointerButton { button, .. } = raw.events[0] else { panic!() };
            button
        };
        let (left, right) = (PointerButton::Primary, PointerButton::Secondary);
        assert_eq!([pressed(left, true, Modifiers::NONE), pressed(left, false, control)], [left, left], "it is the press that counts");
        assert_eq!([pressed(left, true, control), pressed(left, false, Modifiers::NONE)], [right, right]);
        assert_eq!([pressed(left, true, Modifiers::NONE), pressed(left, false, Modifiers::NONE)], [left, left]);
    }
}
