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
use objc2::{ffi, sel, MainThreadMarker};
use objc2_app_kit::{
    NSEvent, NSFloatingWindowLevel, NSView, NSWindow, NSWindowButton, NSWindowDidExitFullScreenNotification,
    NSWindowStyleMask, NSWorkspace, NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification,
};
use objc2_foundation::{NSActivityOptions, NSNotificationCenter, NSObjectProtocol, NSProcessInfo, NSString};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::dpi::{LogicalPosition, LogicalSize};
use winit::window::Window;

mod dock;
mod media;
mod menu_bar;
mod screens;

use crate::desktop::fit;
pub use crate::desktop::{Awake, MediaButton, MediaButtons, Preferences, Progress, SMALLEST};
use crate::drag::{self, Drags, Files};
use crate::instance;
pub use crate::place::Place;
use crate::place::{inside, Spot};
use dock::Dock;
use media::Media;
pub use media::NowPlaying;
use menu_bar::MenuBar;
pub use menu_bar::{MenuChoice, MenuState};
use screens::{screens, usable_area};

pub const DRAGS_OUT: bool = true;

const PLACE_SETTLES_AFTER: Duration = Duration::from_millis(500);
const DPI: u32 = 96;
const INVISIBLE_BUT_STILL_PRESSABLE: f64 = 1e-100;
const WINDOW_BUTTONS: [NSWindowButton; 3] = [NSWindowButton::CloseButton, NSWindowButton::MiniaturizeButton, NSWindowButton::ZoomButton];

static WINDOW: OnceLock<Handle> = OnceLock::new();

pub type Handle = Weak<Window>;

pub fn handle(cc: &eframe::CreationContext<'_>) -> Handle {
    cc.winit_window().map(Arc::downgrade).unwrap_or_default()
}

pub fn window() -> Option<Arc<Window>> {
    WINDOW.get()?.upgrade()
}

pub fn system_window() -> Option<Retained<NSWindow>> {
    content_view(&*window()?)?.window()
}

fn content_view(window: &Window) -> Option<Retained<NSView>> {
    let RawWindowHandle::AppKit(handle) = window.window_handle().ok()?.as_raw() else { return None };
    unsafe { Retained::retain(handle.ns_view.as_ptr().cast()) }
}

pub fn is_minimised() -> bool {
    system_window().is_some_and(|window| window.isMiniaturized())
}

pub fn hide() {
    if let Some(window) = window() {
        window.set_visible(false);
    }
}

pub fn go_first(_first: bool) {}

pub fn come_forward(window: &Window) {
    window.set_minimized(false);
    window.focus_window();
}

pub struct Native {
    window: Handle,
    ctx: Context,
    restored_spot: Cell<Option<Spot>>,
    current_spot: Cell<Option<(Spot, Instant)>>,
    maximised: Cell<bool>,
    preferences: Rc<Cell<Preferences>>,
    awake: RefCell<(Awake, Option<Retained<ProtocolObject<dyn NSObjectProtocol>>>)>,
    on_top: Rc<Cell<bool>>,
    control_click: Cell<bool>,
    drags: Drags,
    dock: Dock,
    media: Rc<Media>,
    menu_bar: Option<MenuBar>,
}

impl Native {
    pub fn attach(window: Handle, ctx: &Context) -> &'static Native {
        let main = MainThreadMarker::new().expect("the interface runs on the main thread");
        let _ = WINDOW.set(window.clone());
        let media = Rc::new(Media::default());
        let native: &'static Native = Box::leak(Box::new(Native {
            window,
            ctx: ctx.clone(),
            restored_spot: Cell::default(),
            current_spot: Cell::default(),
            maximised: Cell::default(),
            preferences: Rc::new(Cell::new(DEFAULT_PREFERENCES)),
            awake: RefCell::default(),
            on_top: Rc::default(),
            control_click: Cell::default(),
            drags: Drags::default(),
            dock: Dock::default(),
            menu_bar: MenuBar::install(main, Rc::clone(&media), ctx),
            media,
        }));
        NSWindow::setAllowsAutomaticWindowTabbing(false, main);
        if let Some(view) = content_view(&native.window()) {
            stop_clicks_from_dragging_the_window(&view);
        }
        native.keep_on_top_after_full_screen();
        if !cfg!(feature = "robot") {
            native.watch_preferences();
            native.media.listen(ctx);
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

    pub fn stay_on_top(&self, on: bool) {
        self.on_top.set(on);
    }

    fn keep_on_top_after_full_screen(&self) {
        let on_top = Rc::clone(&self.on_top);
        let back = RcBlock::new(move |_| {
            if let Some(window) = system_window().filter(|_| on_top.get()) {
                window.setLevel(NSFloatingWindowLevel);
            }
        });
        unsafe { NSNotificationCenter::defaultCenter().addObserverForName_object_queue_usingBlock(Some(NSWindowDidExitFullScreenNotification), None, None, &back) };
    }

    fn watch_preferences(&self) {
        self.preferences.set(read_preferences());
        let (preferences, ctx) = (Rc::clone(&self.preferences), self.ctx.clone());
        let changed = RcBlock::new(move |_| {
            preferences.set(read_preferences());
            ctx.request_repaint();
        });
        let centre = NSWorkspace::sharedWorkspace().notificationCenter();
        unsafe { centre.addObserverForName_object_queue_usingBlock(Some(NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification), None, None, &changed) };
    }

    pub fn open(&self, last: Option<Place>, clip: Option<(u32, u32)>) {
        let window = self.window();
        let Place { spot: old, maximised, .. } = last.unwrap_or_else(|| {
            let size = window.inner_size().to_logical::<f64>(window.scale_factor());
            Place { spot: Spot { at: None, size: (size.width.round() as i32, size.height.round() as i32) }, dpi: DPI, maximised: false }
        });
        let old_middle = old.at.map(|(x, y)| (x + old.size.0 / 2, y + old.size.1 / 2));
        let Some((usable, scale)) = usable_area(&screens(), old_middle) else { return };
        let (w, h) = match clip.filter(|(w, h)| *w > 0 && *h > 0) {
            Some(clip) => size_shaped_like(clip, old.size, usable, scale),
            None => old.size,
        };
        let (x, y) = old_middle.unwrap_or((usable[0] + usable[2] / 2, usable[1] + usable[3] / 2));
        let [x, y, w, h] = inside([x - w / 2, y - h / 2, w, h], usable);
        let _ = window.request_inner_size(LogicalSize::new(w, h));
        window.set_outer_position(LogicalPosition::new(x, y));
        window.set_maximized(maximised);
        self.restored_spot.set(Some(Spot { at: Some((x, y)), size: (w, h) }));
        self.maximised.set(maximised);
    }

    fn remember_place(&self) {
        let (inner, fullscreen, maximised, minimised) = self.ctx.input(|i| {
            let v = i.viewport();
            (v.inner_rect, v.fullscreen.unwrap_or(false), v.maximized.unwrap_or(false), v.minimized.unwrap_or(false))
        });
        if fullscreen || minimised {
            return self.current_spot.set(None);
        }
        self.maximised.set(maximised);
        let Some(at) = inner.filter(|_| !maximised) else { return self.current_spot.set(None) };
        let [x, y, w, h] = [at.left(), at.top(), at.width(), at.height()].map(|side| side.round() as i32);
        let spot = Spot { at: Some((x, y)), size: (w, h) };
        match self.current_spot.get() {
            Some((known, since)) if known == spot => {
                if since.elapsed() >= PLACE_SETTLES_AFTER {
                    self.restored_spot.set(Some(spot));
                }
            }
            _ => self.current_spot.set(Some((spot, Instant::now()))),
        }
    }

    pub fn place(&self) -> Option<Place> {
        let settled = self.current_spot.get().filter(|(_, since)| since.elapsed() >= PLACE_SETTLES_AFTER).map(|(spot, _)| spot);
        Some(Place { spot: settled.or(self.restored_spot.get())?, dpi: DPI, maximised: self.maximised.get() })
    }

    pub fn clip_shape(&self, _shape: Option<f64>) {
        self.remember_place();
    }

    pub fn maximise_button(&self, _at: Option<Rect>) {}

    pub fn complete(&self, raw: &mut RawInput) {
        self.drags.complete(raw);
        if let Some(window) = system_window() {
            let facts = raw.viewports.entry(raw.viewport_id).or_default();
            (facts.maximized, facts.minimized) = (Some(window.isZoomed()), Some(window.isMiniaturized()));
        }
        for event in &mut raw.events {
            let Event::PointerButton { button: button @ PointerButton::Primary, pressed, modifiers, .. } = event else { continue };
            if *pressed {
                self.control_click.set(modifiers.ctrl);
            }
            if self.control_click.get() {
                *button = PointerButton::Secondary;
                modifiers.ctrl = false;
            }
        }
    }

    pub fn show_buttons(&self, alpha: f32, covered: bool) {
        let Some(window) = system_window() else { return };
        let system_shows_them = window.styleMask().contains(NSWindowStyleMask::FullScreen);
        let (alpha, hidden) = if system_shows_them { (1.0, false) } else { (f64::from(alpha).max(INVISIBLE_BUT_STILL_PRESSABLE), covered) };
        for button in WINDOW_BUTTONS.into_iter().filter_map(|button| window.standardWindowButton(button)) {
            if button.alphaValue() != alpha {
                button.setAlphaValue(alpha);
            }
            if button.isHidden() != hidden {
                button.setHidden(hidden);
            }
        }
    }

    pub fn progress(&self, progress: Progress) {
        self.dock.show(progress);
    }

    pub fn show_media_buttons(&self, buttons: MediaButtons) {
        self.media.allow(buttons);
    }

    pub fn media_button(&self) -> Option<MediaButton> {
        self.media.pressed()
    }

    pub fn now_playing(&self, now: Option<NowPlaying>) {
        if !cfg!(feature = "robot") {
            self.media.tell(now);
        }
    }

    pub fn show_menu(&self, state: MenuState) {
        if let Some(menu_bar) = &self.menu_bar {
            menu_bar.show(state);
        }
    }

    pub fn menu_choice(&self) -> Option<MenuChoice> {
        self.menu_bar.as_ref()?.chosen()
    }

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
            unsafe { system.endActivity(&old) };
        }
    }

    pub fn preferences(&self) -> Preferences {
        self.preferences.get()
    }

    pub fn drag_out(&self, files: &[PathBuf]) {
        if let Some(view) = content_view(&self.window()) {
            self.drags.out(view, &self.ctx, files);
        }
    }

    pub fn dragging(&self) -> bool {
        self.drags.dragging()
    }

    pub fn system_menu(&self, _at: Pos2) -> bool {
        false
    }

    pub fn busy(&self, busy: bool) {
        instance::set_busy(busy);
    }

    pub fn held(&self) -> Option<Files> {
        drag::held(&self.ctx)
    }

    pub fn dropped(&self) -> Option<Files> {
        drag::dropped(&self.ctx)
    }
}

fn size_shaped_like(clip_pixels: (u32, u32), points: (i32, i32), usable: [i32; 4], scale: f64) -> (i32, i32) {
    let to_pixels = |points: i32| f64::from(points) * scale;
    let area = to_pixels(points.0) * to_pixels(points.1);
    let smallest = SMALLEST.map(|side| f64::from(side) * scale);
    let [w, h] = fit(clip_pixels, area, smallest, [to_pixels(usable[2]), to_pixels(usable[3])]).map(|pixels| (pixels / scale).round() as i32);
    (w, h)
}

const DEFAULT_PREFERENCES: Preferences = Preferences { animations: true, message: 5.0, double_click: 0.5, lines: 3.0, high_contrast: false };

fn read_preferences() -> Preferences {
    let system = NSWorkspace::sharedWorkspace();
    Preferences {
        animations: !system.accessibilityDisplayShouldReduceMotion(),
        double_click: NSEvent::doubleClickInterval() as f32,
        high_contrast: system.accessibilityDisplayShouldIncreaseContrast() || system.accessibilityDisplayShouldReduceTransparency(),
        ..DEFAULT_PREFERENCES
    }
}

fn stop_clicks_from_dragging_the_window(view: &NSView) {
    extern "C-unwind" fn never(_: &AnyObject, _: Sel) -> Bool {
        Bool::NO
    }
    const TYPES: &CStr = if cfg!(target_arch = "aarch64") { c"B@:" } else { c"c@:" };
    let object: &AnyObject = view;
    unsafe {
        let never = std::mem::transmute::<extern "C-unwind" fn(&AnyObject, Sel) -> Bool, Imp>(never);
        ffi::class_addMethod(std::ptr::from_ref(object.class()).cast_mut(), sel!(mouseDownCanMoveWindow), never, TYPES.as_ptr());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{Modifiers, ViewportId};

    #[test]
    fn a_click_with_control_is_one_with_the_other_button() {
        let native = Native {
            window: Handle::new(),
            ctx: Context::default(),
            restored_spot: Cell::default(),
            current_spot: Cell::default(),
            maximised: Cell::default(),
            preferences: Rc::new(Cell::new(DEFAULT_PREFERENCES)),
            awake: RefCell::default(),
            on_top: Rc::default(),
            control_click: Cell::default(),
            drags: Drags::default(),
            dock: Dock::default(),
            media: Rc::default(),
            menu_bar: None,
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
