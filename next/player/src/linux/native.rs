//! The window as a Linux desktop sees it. Nothing here gives it a frame, so the outermost points of the picture are there to be
//! pulled at. Also here: where the window was last time, keeping the computer awake, and what the user has set for all programs.
//!
//! X11 lets a program say where its window goes, keep it above others, bring it forward and take files dropped on it. winit has
//! none of that for Wayland, and there behaves like a guest: see `choose_display`.

use std::cell::{Cell, OnceCell};
use std::fmt;
use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};
use std::time::{Duration, Instant};

use eframe::egui::{self, Context, CursorIcon, Event, FullOutput, PointerButton, Pos2, RawInput, Rect, ResizeDirection, ViewportCommand};
use winit::dpi::{PhysicalPosition, PhysicalSize};
use winit::platform::x11::EventLoopBuilderExtX11;
use winit::window::{UserAttentionType, Window};

use crate::bus::{self, Wish};
use crate::desktop::fit;
pub use crate::desktop::{Awake, MediaButton, MediaButtons, Preferences, Progress, SMALLEST};
use crate::drag::{self, Drags, Files};
use crate::{outputs, x};

/// Clips can't be pulled out of the window into another program.
pub const DRAGS_OUT: bool = false;

/// How far into the picture its edges can be caught, and its corners along them, in points.
const GRIP: f32 = 5.0;
const CORNER: f32 = 14.0;
/// A window that has kept its place for so long isn't on its way to or from filling the screen.
const SETTLED: Duration = Duration::from_millis(500);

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

pub fn is_minimised() -> bool {
    window().and_then(|window| window.is_minimized()).unwrap_or(false)
}

/// Off the screen at once, for whatever still has to be done before the process can end.
pub fn hide() {
    if let Some(window) = window() {
        window.set_visible(false);
    }
}

/// Only the administrator may put a program before others here.
pub fn go_first(_first: bool) {}

/// Another launch has handed its file over. From any thread.
pub fn come_forward(window: &Window) {
    match x::X::of(window) {
        Some(x) => x.come_forward(),
        // all that Wayland leaves to a program itself
        None => window.request_user_attention(Some(UserAttentionType::Informational)),
    }
}

/// Which of the two to draw on, before there is a window. On a Wayland desktop that is X as well, because there more of the player
/// works, unless the desktop enlarges its windows: it may do that to a finished picture on X, and a clip would lose its sharpness.
/// MVP_WAYLAND=1 or 0 has the last word.
pub fn choose_display(options: &mut eframe::NativeOptions) {
    let told = std::env::var("MVP_WAYLAND").ok().map(|told| told != "0");
    let on_x = match told {
        Some(wayland) => !wayland,
        None => !outputs::are_enlarged(),
    };
    if on_x && x::is_there() {
        options.event_loop_builder = Some(Box::new(|builder| {
            builder.with_x11();
        }));
    }
}

/// The picture on the desktop, in pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Spot {
    /// nobody knows on Wayland
    at: Option<(i32, i32)>,
    size: (i32, i32),
}

/// Where the window opens next time: the picture in pixels of the whole desktop, the scale of the screen it was on, and whether
/// it was maximised. Written out it is one line for the settings file, "640 336 1280 720 96 maximised", with "- -" for a place that
/// isn't known.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Place {
    spot: Spot,
    dpi: u32,
    maximised: bool,
}

impl fmt::Display for Place {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self.spot.at {
            Some((x, y)) => write!(f, "{x} {y}")?,
            None => f.write_str("- -")?,
        }
        write!(f, " {} {} {}", self.spot.size.0, self.spot.size.1, self.dpi)?;
        f.write_str(if self.maximised { " maximised" } else { "" })
    }
}

impl Place {
    /// None if the line makes no sense.
    pub fn parse(line: &str) -> Option<Place> {
        let mut words = line.split_whitespace();
        let mut corner = || {
            let word = words.next()?;
            if word == "-" { Some(None) } else { word.parse().ok().filter(|n| (-100_000..=100_000).contains(n)).map(Some) }
        };
        let (x, y): (Option<i32>, Option<i32>) = (corner()?, corner()?);
        let mut number = |sane: std::ops::RangeInclusive<i32>| words.next()?.parse().ok().filter(|n| sane.contains(n));
        let size = (number(1..=32_000)?, number(1..=32_000)?);
        let dpi = number(48..=960)? as u32;
        Some(Place { spot: Spot { at: x.zip(y), size }, dpi, maximised: words.next() == Some("maximised") })
    }
}

pub struct Native {
    window: Handle,
    ctx: Context,
    /// None on Wayland
    x: Option<x::X>,
    /// where it was when it last filled neither its screen nor all the desktop leaves free
    normal: Cell<Option<Spot>>,
    /// where it is now, and since when
    now: Cell<Option<(Spot, Instant)>>,
    maximised: Cell<bool>,
    /// the button went down on an edge, and its release is nobody's business either
    #[cfg_attr(feature = "robot", allow(dead_code))]
    caught: Cell<bool>,
    preferences: Arc<Mutex<Preferences>>,
    awake: Cell<Awake>,
    progress: Cell<Progress>,
    bus: OnceCell<Sender<Wish>>,
    drags: Drags,
}

impl Native {
    /// Once, from the app's constructor, while the window is still hidden. Stays until the process ends.
    pub fn attach(window: Handle, ctx: &Context) -> &'static Native {
        let _ = WINDOW.set(window.clone());
        let preferences = Arc::new(Mutex::new(Preferences { animations: true, message: 5.0, double_click: 0.4, lines: 3.0, high_contrast: false }));
        if !cfg!(feature = "robot") {
            bus::follow_preferences(ctx, Arc::clone(&preferences));
        }
        Box::leak(Box::new(Native {
            x: window.upgrade().and_then(|window| x::X::of(&window)),
            window,
            ctx: ctx.clone(),
            normal: Cell::default(),
            now: Cell::default(),
            maximised: Cell::default(),
            caught: Cell::default(),
            preferences,
            awake: Cell::default(),
            progress: Cell::new(Progress::None),
            bus: OnceCell::new(),
            drags: Drags,
        }))
    }

    fn window(&self) -> Arc<Window> {
        self.window.upgrade().expect("asked for only while there is a window")
    }

    pub(crate) fn drags(&self) -> &Drags {
        &self.drags
    }

    /// Wayland leaves that to the user.
    pub fn can_stay_on_top(&self) -> bool {
        self.x.is_some()
    }

    /// Once, after `attach` and before the window is shown: puts it where it was at the end of the last run, inside what panels leave
    /// of the screen. With a clip it takes the clip's shape, the area staying the same. `clip` is the size one sees, in pixels, after
    /// rotation. A first time the window manager finds a place for it.
    pub fn open(&self, last: Option<Place>, clip: Option<(u32, u32)>) {
        let now = self.window().inner_size();
        let dpi = self.dpi();
        let now = Place { spot: Spot { at: None, size: (now.width as i32, now.height as i32) }, dpi, maximised: false };
        let Place { spot: old, dpi: old_dpi, maximised } = last.unwrap_or(now);
        let scale = f64::from(dpi) / f64::from(old_dpi);
        let (mut w, mut h) = (f64::from(old.size.0) * scale, f64::from(old.size.1) * scale);
        let middle = old.at.map(|(x, y)| (x + old.size.0 / 2, y + old.size.1 / 2));
        let room = self.room(middle);
        if let (Some(clip), Some([.., wide, high])) = (clip.filter(|(w, h)| *w > 0 && *h > 0), room) {
            let least = SMALLEST.map(|side| f64::from(side) * f64::from(dpi) / 96.0);
            [w, h] = fit(clip, w * h, least, [f64::from(wide), f64::from(high)]);
        }
        let (w, h) = (w.round() as i32, h.round() as i32);
        let new = match (middle, room) {
            (Some((x, y)), Some(room)) => inside([x - w / 2, y - h / 2, w, h], room),
            (None, Some(room)) => [0, 0, w.min(room[2]), h.min(room[3])],
            _ => [0, 0, w, h],
        };
        let spot = Spot { at: middle.map(|_| (new[0], new[1])), size: (new[2], new[3]) };
        let _ = self.window().request_inner_size(PhysicalSize::new(spot.size.0, spot.size.1));
        if let Some((x, y)) = spot.at {
            self.window().set_outer_position(PhysicalPosition::new(x, y));
        }
        match &self.x {
            Some(x) => _ = x.arrive(spot.at, maximised),
            None => self.window().set_maximized(maximised),
        }
        self.normal.set(Some(spot));
        self.maximised.set(maximised);
    }

    fn dpi(&self) -> u32 {
        ((self.window().scale_factor() * 96.0).round() as u32).clamp(48, 960)
    }

    /// The screen this point is on, or else the main one: left, top, width and height of what panels leave of it.
    fn room(&self, at: Option<(i32, i32)>) -> Option<[i32; 4]> {
        let screens: Vec<[i32; 4]> = self.window().available_monitors().map(|m| [m.position().x, m.position().y, m.size().width as i32, m.size().height as i32]).collect();
        let has = |r: &&[i32; 4], (x, y): (i32, i32)| (r[0]..r[0] + r[2]).contains(&x) && (r[1]..r[1] + r[3]).contains(&y);
        let main = self.window().primary_monitor().map(|m| (m.position().x, m.position().y));
        let screen = *at.and_then(|at| screens.iter().find(|r| has(r, at))).or_else(|| main.and_then(|main| screens.iter().find(|r| has(r, main)))).or(screens.first())?;
        // some window managers have one area for all screens, and some tell nothing
        let free = self.x.as_ref().and_then(x::X::work_area).and_then(|area| overlap(screen, area));
        Some(free.filter(|r| r[2] > screen[2] / 2 && r[3] > screen[3] / 2).unwrap_or(screen))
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
        if maximised {
            return self.now.set(None);
        }
        let scale = self.ctx.pixels_per_point();
        let size = self.window().inner_size();
        let spot = Spot { at: inner.map(|r| ((r.min.x * scale).round() as i32, (r.min.y * scale).round() as i32)), size: (size.width as i32, size.height as i32) };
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
        Some(Place { spot: settled.or(self.normal.get())?, dpi: self.dpi(), maximised: self.maximised.get() })
    }

    /// Each frame. The clip's shape is for a hand that resizes the window, which here is the window manager's.
    pub fn clip_shape(&self, _shape: Option<f64>) {
        self.look();
    }

    /// For the layouts Windows 11 offers there.
    pub fn maximise_button(&self, _at: Option<Rect>) {}

    /// Which edge or corner of the window this point is on.
    fn edge(&self, at: Pos2) -> Option<ResizeDirection> {
        let (window, fills) = self.ctx.input(|i| (i.content_rect(), i.viewport().fullscreen.unwrap_or(false) || i.viewport().maximized.unwrap_or(false)));
        if fills { None } else { edge_of(window, at) }
    }

    /// Before each frame: a press on the edge of the window pulls at that, and nothing in the picture hears of it.
    #[cfg_attr(feature = "robot", allow(dead_code))]
    pub fn catch_edges(&self, raw: &mut RawInput) {
        let mut pulled = None;
        raw.events.retain(|event| {
            let Event::PointerButton { pos, button: PointerButton::Primary, pressed, .. } = event else { return true };
            if *pressed {
                pulled = self.edge(*pos);
                self.caught.set(pulled.is_some());
                pulled.is_none()
            } else {
                !self.caught.replace(false)
            }
        });
        if let Some(edge) = pulled {
            self.ctx.send_viewport_cmd(ViewportCommand::BeginResize(edge));
        }
    }

    /// After each frame.
    pub fn show_edges(&self, output: &mut FullOutput) {
        let (at, down) = self.ctx.input(|i| (i.pointer.hover_pos(), i.pointer.any_down()));
        if let Some(edge) = at.filter(|_| !down).and_then(|at| self.edge(at)) {
            output.platform_output.cursor_icon = match edge {
                ResizeDirection::North => CursorIcon::ResizeNorth,
                ResizeDirection::South => CursorIcon::ResizeSouth,
                ResizeDirection::East => CursorIcon::ResizeEast,
                ResizeDirection::West => CursorIcon::ResizeWest,
                ResizeDirection::NorthEast => CursorIcon::ResizeNorthEast,
                ResizeDirection::SouthEast => CursorIcon::ResizeSouthEast,
                ResizeDirection::NorthWest => CursorIcon::ResizeNorthWest,
                ResizeDirection::SouthWest => CursorIcon::ResizeSouthWest,
            };
        }
    }

    fn wish(&self, wish: Wish) {
        // a player under test keeps to itself
        if !cfg!(feature = "robot") {
            let _ = self.bus.get_or_init(bus::listen).send(wish);
        }
    }

    /// Each time the app's logic runs, also while the window is minimised.
    pub fn progress(&self, progress: Progress) {
        let now = match progress {
            // by whole percents
            Progress::Part(part) => Progress::Part((part * 100.0).round() / 100.0),
            other => other,
        };
        if self.progress.replace(now) != now {
            self.wish(Wish::Progress(now));
        }
    }

    /// Buttons under a window's preview are something of Windows'.
    pub fn show_media_buttons(&self, _buttons: MediaButtons) {}

    pub fn media_button(&self) -> Option<MediaButton> {
        None
    }

    /// Each time the app's logic runs. Lasts until told otherwise, or until the process ends.
    pub fn stay_awake(&self, awake: Awake) {
        let was = self.awake.replace(awake);
        if was == awake {
            return;
        }
        if let Some(x) = self.x.as_ref().filter(|_| (was == Awake::Screen) != (awake == Awake::Screen)) {
            x.keep_screen_on(awake == Awake::Screen);
        }
        self.wish(Wish::Awake(awake));
    }

    /// Kept up to date: the interface is drawn again when the user changes one of them.
    pub fn preferences(&self) -> Preferences {
        *self.preferences.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn drag_out(&self, _files: &[PathBuf]) {}

    pub fn dragging(&self) -> bool {
        false
    }

    /// The menu every window has, at this point of the picture. False where there is none.
    pub fn system_menu(&self, at: Pos2) -> bool {
        let scale = self.ctx.pixels_per_point();
        match &self.x {
            Some(x) => x.open_menu(),
            None => {
                self.window().show_window_menu(PhysicalPosition::new(at.x * scale, at.y * scale));
                true
            }
        }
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

/// The player's icon, which Windows takes from the exe.
pub fn icon() -> egui::IconData {
    const SIZE: u32 = 64;
    let place = crate::mark::SIZES.iter().find(|(size, _)| *size == SIZE).map_or([0.0; 6], |(_, place)| *place);
    egui::IconData { rgba: crate::mark::rgba(SIZE, place), width: SIZE, height: SIZE }
}

fn edge_of(window: Rect, at: Pos2) -> Option<ResizeDirection> {
    if !window.contains(at) || window.shrink(GRIP).contains(at) {
        return None;
    }
    let (left, right) = (at.x - window.left() < CORNER, window.right() - at.x < CORNER);
    let (top, bottom) = (at.y - window.top() < CORNER, window.bottom() - at.y < CORNER);
    Some(match (left, right, top, bottom) {
        (true, _, true, _) => ResizeDirection::NorthWest,
        (_, true, true, _) => ResizeDirection::NorthEast,
        (true, _, _, true) => ResizeDirection::SouthWest,
        (_, true, _, true) => ResizeDirection::SouthEast,
        (true, ..) => ResizeDirection::West,
        (_, true, ..) => ResizeDirection::East,
        (_, _, true, _) => ResizeDirection::North,
        _ => ResizeDirection::South,
    })
}

/// Left, top, width and height of what both have.
fn overlap(a: [i32; 4], b: [i32; 4]) -> Option<[i32; 4]> {
    let (x, y) = (a[0].max(b[0]), a[1].max(b[1]));
    let (w, h) = ((a[0] + a[2]).min(b[0] + b[2]) - x, (a[1] + a[3]).min(b[1] + b[3]) - y);
    (w > 0 && h > 0).then_some([x, y, w, h])
}

/// `r` moved so far that it lies within `room`, and cut to it where it is too large.
fn inside([x, y, w, h]: [i32; 4], room: [i32; 4]) -> [i32; 4] {
    let (w, h) = (w.min(room[2]), h.min(room[3]));
    [x.clamp(room[0], room[0] + room[2] - w), y.clamp(room[1], room[1] + room[3] - h), w, h]
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use eframe::egui::{pos2, vec2};

    #[test]
    fn the_place_survives_being_written_down() {
        for line in ["640 336 1280 720 96", "-1900 40 960 540 144 maximised", "- - 1280 720 192"] {
            assert_eq!(Place::parse(line).unwrap().to_string(), line);
        }
        for line in ["", "640 336 1280", "640 336 0 720 96", "640 336 1280 720 5", "a b c d e"] {
            assert_eq!(Place::parse(line), None, "{line}");
        }
    }

    #[test]
    fn a_window_from_a_screen_that_is_gone_moves_onto_one_that_is_there() {
        let room = [0, 0, 2560, 1392];
        assert_eq!(inside([2700, 300, 1280, 720], room), [1280, 300, 1280, 720]);
        assert_eq!(inside([-300, 1300, 1280, 720], room), [0, 672, 1280, 720]);
        assert_eq!(inside([100, 100, 3000, 2000], room), room);
        assert_eq!(inside([100, 100, 1280, 720], room), [100, 100, 1280, 720]);
        assert_eq!(overlap([0, 0, 2560, 1440], [0, 32, 4480, 1408]), Some([0, 32, 2560, 1408]));
        assert_eq!(overlap([2560, 0, 1920, 1080], [0, 0, 2560, 1440]), None);
    }

    #[test]
    fn the_edges_can_be_caught_and_nothing_else() {
        let window = Rect::from_min_size(Pos2::ZERO, vec2(960.0, 540.0));
        let edge = |x, y| edge_of(window, pos2(x, y));
        assert_eq!(edge(480.0, 270.0), None);
        assert_eq!(edge(480.0, 6.0), None);
        assert_eq!(edge(480.0, 2.0), Some(ResizeDirection::North));
        assert_eq!(edge(958.0, 270.0), Some(ResizeDirection::East));
        assert_eq!(edge(10.0, 2.0), Some(ResizeDirection::NorthWest));
        assert_eq!(edge(2.0, 530.0), Some(ResizeDirection::SouthWest));
        assert_eq!(edge(950.0, 538.0), Some(ResizeDirection::SouthEast));
        assert_eq!(edge(10.0, 10.0), None, "beside the corner the picture begins");
        assert_eq!(edge(-3.0, 270.0), None);
    }
}
