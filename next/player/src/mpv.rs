//! The player's mpv.
//!
//! The window's thread draws mpv's frames, and mpv waits up to 200 ms for each drawing. If that thread asked mpv
//! anything in the meantime, both would sit still until the 200 ms are over. So it only sends commands, never waits for
//! one, and reads the state that a thread of its own keeps up to date from what mpv reports.

use std::cell::Cell;
use std::ffi::{c_char, c_int, c_void, CStr};
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use eframe::egui;

use crate::subtitles::Look;
use crate::ffi::{self, cstr, with_args, Handle, OpenGlFbo, OpenGlInitParams, RenderContext, RenderParam};

/// How many times over a looped clip is queued.
const LAPS: usize = 1000;

/// Marks the reply to a seek, to hear about one mpv refused.
const SEEK_REPLY: u64 = 1;
/// From here on they are about subtitles that were added, each with a number of its own.
const ADD_REPLY: u64 = 2;

mod system {
    use super::*;
    use eframe::glow::HasContext;
    #[cfg(target_os = "linux")]
    use raw_window_handle::{HasDisplayHandle, RawDisplayHandle};

    type Lookup = dyn Fn(&CStr) -> *const c_void + Send + Sync;

    struct Screen {
        /// what eframe looks OpenGL's functions up with
        lookup: Option<Arc<Lookup>>,
        /// the line to the X server or the Wayland desktop, and which of them it is
        #[cfg(target_os = "linux")]
        line: usize,
        #[cfg(target_os = "linux")]
        kind: c_int,
        /// there is no graphics card, as in a virtual machine: the processor draws
        slow: bool,
    }

    static SCREEN: OnceLock<Screen> = OnceLock::new();

    /// Once, before the renderer is made.
    pub fn set_screen(cc: &eframe::CreationContext<'_>) {
        #[cfg(target_os = "linux")]
        let (kind, line) = match cc.display_handle().map(|h| h.as_raw()) {
            Ok(RawDisplayHandle::Xlib(x)) => (ffi::RENDER_PARAM_X11_DISPLAY, x.display.map_or(0, |d| d.as_ptr() as usize)),
            Ok(RawDisplayHandle::Wayland(w)) => (ffi::RENDER_PARAM_WL_DISPLAY, w.display.as_ptr() as usize),
            _ => (0, 0),
        };
        // SAFETY: eframe has made its context the current one
        let slow = cc.gl.as_ref().is_some_and(|gl| {
            let name = unsafe { gl.get_parameter_string(eframe::glow::RENDERER) };
            ["llvmpipe", "softpipe", "swrast", "SWR", "Apple Software Renderer"].iter().any(|slow| name.contains(slow))
        });
        let _ = SCREEN.set(Screen {
            lookup: cc.get_proc_address.clone(),
            #[cfg(target_os = "linux")]
            line,
            #[cfg(target_os = "linux")]
            kind,
            slow,
        });
    }

    /// Mesa's processor renderer draws nothing at all at random when mpv scales in its better ways, and is ten times quicker
    /// without them.
    pub fn is_slow() -> bool {
        SCREEN.get().is_some_and(|screen| screen.slow)
    }

    pub extern "C" fn get_proc_address(_ctx: *mut c_void, name: *const c_char) -> *mut c_void {
        let lookup = SCREEN.get().and_then(|screen| screen.lookup.as_ref());
        // SAFETY: mpv asks by names that end with a zero
        lookup.map_or(ptr::null_mut(), |lookup| lookup(unsafe { CStr::from_ptr(name) }).cast_mut())
    }

    /// Without this Intel's and AMD's decoders can't pass their pictures on inside the graphics card. Where a Wayland desktop
    /// shares no memory they can't either, and the library that tries to (libva) breaks down over it.
    #[cfg(target_os = "linux")]
    pub fn screen() -> Option<RenderParam> {
        let usable = |screen: &&Screen| screen.line != 0 && (screen.kind != ffi::RENDER_PARAM_WL_DISPLAY || crate::outputs::share_memory());
        let screen = SCREEN.get().filter(usable)?;
        Some(RenderParam { kind: screen.kind, data: screen.line as *mut c_void })
    }

    /// Windows' decoder and the Mac's need none.
    #[cfg(not(target_os = "linux"))]
    pub fn screen() -> Option<RenderParam> {
        None
    }

    #[cfg(target_os = "linux")]
    pub fn cuda_init() -> *mut c_void {
        unsafe {
            let library = libc::dlopen(c"libcuda.so.1".as_ptr(), libc::RTLD_LAZY);
            if library.is_null() { library } else { libc::dlsym(library, c"cuInit".as_ptr()) }
        }
    }

    #[cfg(windows)]
    pub fn cuda_init() -> *mut c_void {
        use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExA, LOAD_LIBRARY_SEARCH_SYSTEM32};
        unsafe {
            let library = LoadLibraryExA(windows::core::s!("nvcuda.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32);
            let init = library.ok().and_then(|library| GetProcAddress(library, windows::core::s!("cuInit")));
            init.map_or(ptr::null_mut(), |init| init as *mut c_void)
        }
    }
}

pub use system::set_screen;

/// NVIDIA's decoder takes some 30 ms to wake up, once per process. mpv would do that on the window's thread, just before the
/// first picture. Without such a card nothing happens.
#[cfg(not(target_os = "macos"))]
fn wake_decoder() {
    // it isn't this one that decodes then
    #[cfg(windows)]
    if crate::angle::is_on() {
        return;
    }
    let init = system::cuda_init();
    if !init.is_null() {
        // SAFETY: that is what it looks like in NVIDIA's manual
        let init: extern "system" fn(u32) -> c_int = unsafe { std::mem::transmute(init) };
        init(0);
    }
}

/// Draw the window once more, from any thread. Asked for without any delay, egui draws it twice over: for a video that is
/// twice the work, at every frame.
fn refresh(ctx: &egui::Context) {
    ctx.request_repaint_after(Duration::from_nanos(1));
}

/// mpv has a frame to draw. Called from its threads, where nothing else is allowed.
extern "C" fn new_frame(ctx: *mut c_void) {
    refresh(unsafe { &*(ctx as *const egui::Context) })
}

pub enum Event {
    /// a file has been opened, with these audio tracks to be heard
    Loaded(Vec<i64>),
    /// playback stopped because the file could not be played
    Failed(String),
    /// a jump is done and its picture is up, or mpv refused it
    Seeked,
    /// the file that was to be added has no subtitles that mpv can read: the number `Mpv::add_subtitles` gave it
    NoSubtitles(u64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Audio,
    Subtitle,
}

/// An audio or subtitle track of the open file.
#[derive(Clone, Debug, PartialEq)]
pub struct Track {
    pub kind: Kind,
    /// mpv's number for it, counted per kind from 1
    pub id: i64,
    pub title: String,
    pub language: String,
    pub selected: bool,
    pub flags: Flags,
    /// the file it comes from, if that isn't the clip's own
    pub file: String,
}

/// What a file says about one of its tracks.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Flags {
    /// to be played when nothing else is chosen
    pub default: bool,
    /// in the language it was made in
    pub original: bool,
    /// in the language that the picture is said to be in
    pub of_picture: bool,
}

/// Playback as mpv last reported it, in the clip's own time however often it has looped.
#[derive(Clone, Debug)]
pub struct State {
    pub paused: bool,
    /// played to the end and stopped on the last frame
    pub ended: bool,
    pub muted: bool,
    pub position: f64,
    pub duration: f64,
    /// A recording that broke off doesn't say how long it is. The duration is then only what mpv has read so far, or 0.
    pub unsure: bool,
    pub volume: f64,
    pub speed: f64,
    /// where the current lap of a looped clip starts on mpv's clock
    pub lap: f64,
    /// the picture's size as meant to be seen, once known
    pub size: Option<[f64; 2]>,
    /// A picture of this file has come up. mpv itself goes down when it is to step back in a file without any, such as
    /// a recording that broke off.
    pub pictured: bool,
    /// frames per second, 0 when unknown
    pub fps: f64,
    pub tracks: Arc<[Track]>,
}

/// A value that is set here and reported back by mpv. What was set last counts until mpv has seen to it, which takes a while
/// when the machine is busy: its reports from before then would undo a pause, or pull back a volume that is being dragged.
struct Echo<T> {
    reported: T,
    set: T,
    /// how often it was set without an answer from mpv yet
    open: u32,
}

impl<T: Copy> Echo<T> {
    fn new(value: T) -> Echo<T> {
        Echo { reported: value, set: value, open: 0 }
    }

    fn set(&mut self, value: T) {
        self.set = value;
        self.open += 1;
    }

    /// mpv has done what was asked of it, or refused to.
    fn answered(&mut self, done: bool) {
        self.open = self.open.saturating_sub(1);
        if done && self.open == 0 {
            self.reported = self.set;
        }
    }

    fn get(&self) -> T {
        if self.open > 0 { self.set } else { self.reported }
    }
}

struct Reported {
    paused: Echo<bool>,
    muted: Echo<bool>,
    volume: Echo<f64>,
    speed: Echo<f64>,
    ended: bool,
    /// on mpv's clock, which runs on through the laps of a looped clip
    time: f64,
    total: f64,
    /// the first total told of this file
    first: f64,
    /// see `set_length`
    length: f64,
    size: [f64; 2],
    pictured: bool,
    fps: f64,
    tracks: Arc<[Track]>,
    path: PathBuf,
    /// the open file is queued as laps (see `load`)
    looped: bool,
    /// no file is open any more
    idle: bool,
    /// the audio tracks chosen for the file that is being opened, empty when the choice was left to mpv
    heard: Vec<i64>,
    /// the subtitles that are on screen, if they are text
    words: String,
    /// what mpv was last told about the sound (see `mix`)
    mixed: [(&'static str, String); 3],
    /// there is a window to show pictures in
    window: bool,
}

impl Default for Reported {
    fn default() -> Self {
        Reported {
            paused: Echo::new(false),
            muted: Echo::new(false),
            volume: Echo::new(100.0),
            speed: Echo::new(1.0),
            ended: false,
            time: 0.0,
            total: 0.0,
            first: 0.0,
            length: 0.0,
            size: [0.0; 2],
            pictured: false,
            fps: 0.0,
            tracks: Arc::default(),
            words: String::new(),
            path: PathBuf::new(),
            looped: false,
            idle: true,
            heard: Vec::new(),
            mixed: mix(&[]),
            window: false,
        }
    }
}

#[derive(Default)]
struct Board {
    reported: Mutex<Reported>,
    changed: Condvar,
}

impl Board {
    fn lock(&self) -> MutexGuard<'_, Reported> {
        self.reported.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Where a looped clip is: the start of the current lap, the position within it and the clip's length.
fn within_lap(position: f64, total: f64) -> (f64, f64, f64) {
    let length = total / LAPS as f64;
    if length <= 0.0 {
        return (0.0, position, length);
    }
    // a hair forward, so rounding can't leave the first frame of a lap at the end of the one before
    let lap = (position / length + 1e-6).floor() * length;
    (lap, (position - lap).max(0.0), length)
}

/// Files with subtitles that mpv can read.
pub const SUBTITLES: [&str; 11] = ["srt", "ass", "ssa", "vtt", "sub", "idx", "sup", "smi", "lrc", "scc", "mks"];

pub fn are_subtitles(path: &Path) -> bool {
    path.extension().is_some_and(|ext| SUBTITLES.contains(&ext.to_string_lossy().to_lowercase().as_str()))
}

/// Subtitles mpv loads by itself, such as Film.srt or Film.en.srt. It only looks for them next to a plain file.
fn has_subtitles_beside(path: &Path) -> bool {
    let (Some(folder), Some(stem)) = (path.parent(), path.file_stem()) else { return false };
    let stem = stem.to_string_lossy().to_lowercase();
    std::fs::read_dir(folder).into_iter().flatten().flatten().any(|entry| {
        let name = entry.file_name().to_string_lossy().to_lowercase();
        let rest = name.strip_prefix(&stem).filter(|rest| rest.starts_with('.'));
        rest.and_then(|rest| rest.rsplit_once('.')).is_some_and(|(_, ext)| SUBTITLES.contains(&ext))
    })
}

/// Whether this can be queued as laps. The window doesn't wait long for a disk that sleeps, or a server that is gone: the
/// clip is opened as it is then.
fn can_be_queued(path: &Path) -> bool {
    let (tx, answer) = mpsc::channel();
    let path = path.to_path_buf();
    let look = move || {
        let _ = tx.send(path.is_file() && !has_subtitles_beside(&path));
    };
    thread::Builder::new().name("look beside".into()).spawn(look).is_ok() && answer.recv_timeout(Duration::from_millis(250)).unwrap_or(false)
}

/// A player under test makes no sound, and can be told more, as in MVP_MPV="vd-lavc-threads=2;cache=no".
pub fn for_tests() -> Vec<(String, String)> {
    if !cfg!(feature = "robot") {
        return Vec::new();
    }
    let more = std::env::var("MVP_MPV").unwrap_or_default();
    [("ao", "null")].into_iter().chain(more.split(';').filter_map(|option| option.split_once('='))).map(|(name, value)| (name.into(), value.into())).collect()
}

/// mpv's OpenGL renderer, shared with egui's paint callback. Freed once, on exit, while the GL context is current.
pub struct Renderer(AtomicPtr<RenderContext>);

/// Frames of video drawn so far, for the tests.
#[cfg(feature = "robot")]
pub static DRAWN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

impl Renderer {
    /// Whether there is a new frame to draw. Asking takes the question back, so draw when this says so.
    pub fn has_new_frame(&self) -> bool {
        let ctx = self.0.load(Ordering::Acquire);
        !ctx.is_null() && unsafe { ffi::mpv_render_context_update(ctx) } & ffi::RENDER_UPDATE_FRAME != 0
    }

    /// Whether the picture after the last one that was drawn is there. When the same one is offered once more, that is
    /// taken out of the way: mpv waits up to 200 ms for somebody to have it.
    fn has_next_picture(&self) -> bool {
        let ctx = self.0.load(Ordering::Acquire);
        let mut info = ffi::FrameInfo::default();
        let param = RenderParam::new(ffi::RENDER_PARAM_NEXT_FRAME_INFO, &raw mut info);
        if ctx.is_null() || unsafe { ffi::mpv_render_context_get_info(ctx, param) } < 0 || info.flags & ffi::FRAME_PRESENT == 0 {
            return false;
        }
        let again = info.flags & (ffi::FRAME_REDRAW | ffi::FRAME_REPEAT) != 0;
        if again {
            self.skip();
        }
        !again
    }

    /// Draw the current video frame over a whole framebuffer. `flip` puts the first row at the bottom, as windows want.
    pub fn draw(&self, framebuffer: i32, [width, height]: [i32; 2], flip: bool) {
        let ctx = self.0.load(Ordering::Acquire);
        if ctx.is_null() {
            return;
        }
        let fbo = OpenGlFbo { fbo: framebuffer, w: width, h: height, internal_format: 0 };
        let flip = c_int::from(flip);
        let block: c_int = 0; // never stall the window's thread waiting for a frame's display time
        let mut params = [
            RenderParam::new(ffi::RENDER_PARAM_OPENGL_FBO, &raw const fbo),
            RenderParam::new(ffi::RENDER_PARAM_FLIP_Y, &raw const flip),
            RenderParam::new(ffi::RENDER_PARAM_BLOCK_FOR_TARGET_TIME, &raw const block),
            RenderParam::END,
        ];
        unsafe { ffi::mpv_render_context_render(ctx, params.as_mut_ptr()) };
        #[cfg(feature = "robot")]
        DRAWN.fetch_add(1, Ordering::Relaxed);
    }

    /// Take the next frame without drawing it, for a picture that stands still while mpv plays on.
    pub fn skip(&self) {
        let ctx = self.0.load(Ordering::Acquire);
        if ctx.is_null() {
            return;
        }
        let (skip, block): (c_int, c_int) = (1, 0);
        let mut params = [
            RenderParam::new(ffi::RENDER_PARAM_SKIP_RENDERING, &raw const skip),
            RenderParam::new(ffi::RENDER_PARAM_BLOCK_FOR_TARGET_TIME, &raw const block),
            RenderParam::END,
        ];
        unsafe { ffi::mpv_render_context_render(ctx, params.as_mut_ptr()) };
    }

    fn free(&self) {
        let ctx = self.0.swap(ptr::null_mut(), Ordering::AcqRel);
        if !ctx.is_null() {
            unsafe { ffi::mpv_render_context_free(ctx) }
        }
    }
}

// SAFETY: the render context is only used on the GUI thread (paint callback and on_exit); mpv allows that.
unsafe impl Send for Renderer {}
unsafe impl Sync for Renderer {}

/// mpv's handle, for the listening thread. mpv allows calls from any thread.
#[derive(Clone, Copy)]
struct Shared(*mut Handle);
unsafe impl Send for Shared {}

/// An audio track that is heard, by mpv's number, and how loud: 1 is as it was recorded.
pub type Voice = (i64, f32);

/// What is to be heard and seen of a file as it is opened.
#[derive(Debug, Default, PartialEq)]
pub struct Tracks {
    /// none to leave it to mpv, which goes by language
    pub heard: Vec<Voice>,
    /// mpv's number, or its words for what it is to do about subtitles
    pub subtitles: String,
}

impl From<Vec<Voice>> for Tracks {
    fn from(heard: Vec<Voice>) -> Tracks {
        Tracks { heard, subtitles: "auto".into() }
    }
}

/// Says which tracks of a file those are.
pub type Choose = Box<dyn Fn(&Path, &[Track]) -> Tracks + Send>;

/// mpv set up and running, but not yet able to show anything: that takes the window's GL context.
/// Starting it is slow enough (its DLL is large) to be worth doing while the window is still being made.
pub struct Started {
    handle: Shared,
    board: Arc<Board>,
    events: Receiver<Event>,
    /// the window to wake up, once there is one
    ctx: Arc<OnceLock<egui::Context>>,
    leaving: Arc<AtomicBool>,
    listener: Option<JoinHandle<()>>,
    /// it has other names for some of how subtitles look
    older: bool,
}

impl Started {
    /// `first` is opened right away, from where it is to begin, looped or not, up to the point where its pictures need a window.
    pub fn new(options: &[(&str, &str)], choose: Choose, first: Option<(PathBuf, f64, bool)>) -> Result<Started, String> {
        let handle = unsafe { ffi::mpv_create() };
        if handle.is_null() {
            return Err("Could Not Create Mpv".into());
        }
        let (tx, events) = mpsc::channel();
        let mut started =
            Started { handle: Shared(handle), board: Arc::default(), events, ctx: Arc::default(), leaving: Arc::default(), listener: None, older: false };
        for (name, value) in [
            ("vo", "libmpv"),
            ("hwdec", "auto-safe"),
            ("keep-open", "yes"),
            // at the end mpv stops by itself; pausing on top of that would keep a clip still after jumping back into it
            ("keep-open-pause", "no"),
            ("idle", "yes"),
            ("input-default-bindings", "no"),
            ("osd-level", "0"),
            // frames are handed over when they are due; the default is 50 ms early, for players that then wait
            ("video-timing-offset", "0"),
        ] {
            ffi::check(unsafe { ffi::mpv_set_option_string(handle, cstr(name).as_ptr(), cstr(value).as_ptr()) }, name)?;
        }
        for (name, value) in options {
            unsafe { ffi::mpv_set_option_string(handle, cstr(name).as_ptr(), cstr(value).as_ptr()) };
        }
        ffi::check(unsafe { ffi::mpv_initialize(handle) }, "initialize")?;
        ffi::check(unsafe { ffi::mpv_hook_add(handle, 0, c"on_preloaded".as_ptr(), 0) }, "hook")?;
        started.older = get_string(handle, "option-info/sub-border-style/name").is_none();
        let (shared, board, leaving, ctx) = (Shared(handle), Arc::clone(&started.board), Arc::clone(&started.leaving), Arc::clone(&started.ctx));
        let listener = thread::Builder::new().name("mpv events".into()).spawn(move || listen(shared, &board, &leaving, &tx, &ctx, &choose));
        started.listener = Some(listener.map_err(|e| e.to_string())?);
        if let Some((path, start, looped)) = first {
            load(handle, &started.board, &path, start, looped);
        }
        #[cfg(not(target_os = "macos"))]
        let _ = thread::Builder::new().name("wake decoder".into()).spawn(wake_decoder);
        Ok(started)
    }
}

impl Drop for Started {
    fn drop(&mut self) {
        {
            // under the lock, so that the listener can't miss it between looking and going to sleep
            let _board = self.board.lock();
            self.leaving.store(true, Ordering::Release);
            self.board.changed.notify_all();
        }
        unsafe { ffi::mpv_wakeup(self.handle.0) };
        if let Some(listener) = self.listener.take() {
            let _ = listener.join();
        }
        unsafe { ffi::mpv_terminate_destroy(self.handle.0) };
    }
}

pub struct Mpv {
    renderer: Arc<Renderer>,
    changes: Cell<u32>,
    /// what the next file with subtitles is known by
    next: Cell<u64>,
    core: Started,
}

impl Mpv {
    pub fn new(core: Started, ctx: &egui::Context) -> Mpv {
        core.ctx.get_or_init(|| ctx.clone());
        Mpv { renderer: Arc::new(Renderer(AtomicPtr::new(ptr::null_mut()))), changes: Cell::new(0), next: Cell::new(ADD_REPLY), core }
    }

    /// Have the pictures drawn in this window, once. It takes a tenth of a second, most of it for the graphics card's
    /// decoder. Must be called with the GL context current.
    pub fn attach(&self) -> Result<(), String> {
        if !self.renderer.0.load(Ordering::Acquire).is_null() {
            return Ok(());
        }
        if system::is_slow() {
            self.set("gpu-dumb-mode", "yes");
        }
        // the way ANGLE shares pictures; to try all the others as well would take more than a tenth of a second
        #[cfg(windows)]
        if crate::angle::is_on() {
            unsafe { ffi::mpv_set_option_string(self.handle(), c"gpu-hwdec-interop".as_ptr(), c"d3d11-egl".as_ptr()) };
        }
        let init = OpenGlInitParams { get_proc_address: system::get_proc_address, get_proc_address_ctx: ptr::null_mut() };
        let mut params = [
            RenderParam::new(ffi::RENDER_PARAM_API_TYPE, c"opengl".as_ptr()),
            RenderParam::new(ffi::RENDER_PARAM_OPENGL_INIT_PARAMS, &raw const init),
            system::screen().unwrap_or(RenderParam::END),
            RenderParam::END,
        ];
        let mut render = ptr::null_mut();
        ffi::check(unsafe { ffi::mpv_render_context_create(&mut render, self.handle(), params.as_mut_ptr()) }, "OpenGL renderer")?;
        self.renderer.0.store(render, Ordering::Release);
        // it stays where it is for as long as `core` lives, and the renderer goes before that
        if let Some(ctx) = self.core.ctx.get() {
            unsafe { ffi::mpv_render_context_set_update_callback(render, new_frame, ptr::from_ref(ctx) as *mut c_void) };
        }
        self.core.board.lock().window = true;
        self.core.board.changed.notify_all();
        Ok(())
    }

    /// Goes up with everything that may make its pictures look different.
    pub fn changes(&self) -> u32 {
        self.changes.get()
    }

    /// Wait until the frame after the one at `before` is there to be drawn, and tell where that is. None if it takes longer.
    pub fn await_next(&self, before: f64, most: Duration) -> Option<f64> {
        let until = Instant::now() + most;
        loop {
            let at = self.state().position;
            if (at - before).abs() > 1e-6 && self.renderer.has_next_picture() {
                return Some(at);
            }
            if Instant::now() >= until {
                return None;
            }
            thread::sleep(Duration::from_micros(200));
        }
    }

    /// Whether a frame that hasn't been drawn yet is there, or gets there in this time.
    pub fn await_fresh(&self, most: Duration) -> bool {
        let until = Instant::now() + most;
        while !self.renderer.has_next_picture() {
            if Instant::now() >= until {
                return false;
            }
            thread::sleep(Duration::from_micros(500));
        }
        true
    }

    pub fn renderer(&self) -> Arc<Renderer> {
        Arc::clone(&self.renderer)
    }

    /// Free the renderer. Call while the GL context is current (eframe's on_exit).
    pub fn free_renderer(&self) {
        self.renderer.free();
    }

    /// Have mpv do something, in the order asked, without waiting for it.
    pub fn command(&self, args: &[&str]) {
        self.changes.set(self.changes.get().wrapping_add(1));
        command(self.handle(), 0, args);
    }

    /// Subtitles from a file of their own, seen at once if they are chosen. Returns what `Event::NoSubtitles` calls it.
    pub fn add_subtitles(&self, file: &Path, chosen: bool) -> u64 {
        self.changes.set(self.changes.get().wrapping_add(1));
        let number = self.next.replace(self.next.get() + 1);
        command(self.handle(), number, &["sub-add", &file.to_string_lossy(), if chosen { "select" } else { "auto" }]);
        number
    }

    /// The same for a file whose subtitles are these tracks already. mpv could read them again in one go, but wouldn't say
    /// that they are chosen.
    pub fn read_subtitles_again(&self, ids: &[i64], file: &Path) -> u64 {
        ids.iter().for_each(|id| self.command(&["sub-remove", &id.to_string()]));
        self.add_subtitles(file, true)
    }

    fn handle(&self) -> *mut Handle {
        self.core.handle.0
    }

    pub fn set(&self, name: &str, value: &str) {
        self.command(&["set", name, value]);
    }

    /// What the subtitles say just now. Nothing where they are pictures, or off.
    pub fn words(&self) -> String {
        self.core.board.lock().words.clone()
    }

    /// Have subtitles look like this from now on.
    pub fn set_look(&self, look: &Look) {
        look.options(self.core.older).iter().for_each(|(name, value)| self.set(name, value));
    }

    /// Play `path` from `start` seconds. `Event::Seeked` follows when its picture is up.
    pub fn load(&self, path: &Path, start: f64, looped: bool) {
        load(self.handle(), &self.core.board, path, start, looped);
    }

    /// Have these audio tracks heard, several of them mixed together. Other tracks take a jump to where the clip is; only
    /// other levels take a few milliseconds of sound.
    pub fn hear(&self, voices: &[Voice]) {
        let new = mix(voices);
        let old = std::mem::replace(&mut self.core.board.lock().mixed, new.clone());
        for (name, value) in new {
            if !old.contains(&(name, value.clone())) {
                self.set(name, &value);
            }
        }
    }

    /// The tracks that are heard get louder or quieter, without a gap and as often as wanted. The next jump would undo it:
    /// `hear` has to follow once the levels stand.
    pub fn tune(&self, voices: &[Voice]) {
        if voices.len() > MIXED {
            return;
        }
        let filtered = self.core.board.lock().mixed.iter().any(|(name, value)| *name == "af" && !value.is_empty());
        if !filtered {
            return self.hear(voices);
        }
        for (id, level) in voices {
            self.command(&["af-command", "levels", "volume", &format!("{level:.3}"), &format!("volume@t{id}")]);
        }
        self.command(&["af-command", "levels", "limit", ceiling(voices), "alimiter@top"]);
    }

    /// Wait for the first picture, for a window that is not to come up black. No longer than `most`, and not for a file that
    /// won't open.
    pub fn await_picture(&self, most: Duration) {
        let until = Instant::now() + most;
        while !self.renderer.has_new_frame() && !self.core.board.lock().idle && Instant::now() < until {
            thread::sleep(Duration::from_millis(1));
        }
    }

    /// The size of the first file's picture, as soon as it is known. Waits for it, but not for long.
    pub fn first_size(&self) -> Option<[f64; 2]> {
        let r = self.core.board.lock();
        let (r, _) = self.core.board.changed.wait_timeout_while(r, Duration::from_millis(150), |r| !r.idle && r.size[0] <= 0.0).ok()?;
        Some(r.size).filter(|[w, h]| *w > 0.0 && *h > 0.0)
    }

    /// Whether the open file is queued as laps (see `load`).
    pub fn looped(&self) -> bool {
        self.core.board.lock().looped
    }

    /// One frame on, from a standstill. Silent: a frame's worth of sound is a click.
    pub fn next_frame(&self) {
        let step = |args: &[&str]| with_args(args, |args| unsafe { ffi::mpv_command_async(self.handle(), 0, args) });
        // an older mpv can't be told any of that
        if step(&["frame-step", "1", "mute"]) < 0 {
            step(&["frame-step"]);
        }
    }

    /// One frame back, which mpv does as a jump: `Event::Seeked` follows.
    pub fn previous_frame(&self) {
        command(self.handle(), SEEK_REPLY, &["frame-back-step"]);
    }

    /// Close the file, which takes mpv some milliseconds.
    pub fn close(&self) {
        self.command(&["stop"]);
    }

    /// Go to the exact frame at `seconds`. `Event::Seeked` follows when its picture is up.
    pub fn seek(&self, seconds: f64) {
        let state = self.state();
        let seconds = if self.looped() {
            // the very end is already the next lap's first frame
            let last = if state.fps > 0.0 { 1.0 / state.fps } else { 0.05 };
            state.lap + seconds.min(state.duration - last).max(0.0)
        } else {
            seconds
        };
        command(self.handle(), SEEK_REPLY, &["seek", &format!("{seconds:.3}"), "absolute+exact"]);
    }

    pub fn state(&self) -> State {
        let r = self.core.board.lock();
        let (lap, position, duration) = if r.looped { within_lap(r.time, r.total) } else { (0.0, r.time, r.total.max(r.length)) };
        State {
            paused: r.paused.get(),
            ended: r.ended,
            muted: r.muted.get(),
            position,
            duration,
            // a frame or two come to light in others as well
            unsure: !r.looped && r.length <= 0.0 && (r.total <= 0.0 || r.total > r.first + 1.0),
            volume: r.volume.get(),
            speed: r.speed.get(),
            lap,
            size: Some(r.size).filter(|[w, h]| *w > 0.0 && *h > 0.0),
            pictured: r.pictured,
            fps: r.fps,
            tracks: Arc::clone(&r.tracks),
        }
    }

    /// How long the open file is, where mpv doesn't know.
    pub fn set_length(&self, seconds: f64) {
        self.core.board.lock().length = seconds;
    }

    pub fn set_volume(&self, volume: f64) {
        self.core.board.lock().volume.set(volume);
        self.set_number("volume", volume);
    }

    pub fn set_speed(&self, speed: f64) {
        self.core.board.lock().speed.set(speed);
        self.set_number("speed", speed);
    }

    pub fn set_muted(&self, muted: bool) {
        self.core.board.lock().muted.set(muted);
        self.set_flag("mute", muted);
    }

    pub fn set_paused(&self, paused: bool) {
        self.core.board.lock().paused.set(paused);
        self.set_flag("pause", paused);
    }

    fn set_number(&self, name: &str, mut value: f64) {
        self.set_property(name, ffi::FORMAT_DOUBLE, (&raw mut value).cast());
    }

    fn set_flag(&self, name: &str, value: bool) {
        let mut v = c_int::from(value);
        self.set_property(name, ffi::FORMAT_FLAG, (&raw mut v).cast());
    }

    /// One of the properties that are watched. mpv copies the value, and answers with the number of the property.
    fn set_property(&self, name: &str, format: c_int, value: *mut c_void) {
        let id = WATCHED.iter().position(|(watched, _)| *watched == name).unwrap_or_default() as u64;
        if unsafe { ffi::mpv_set_property_async(self.handle(), id, cstr(name).as_ptr(), format, value) } < 0 {
            answered(&mut self.core.board.lock(), name, false);
        }
    }

    /// What has happened since the last call.
    pub fn events(&self) -> impl Iterator<Item = Event> + '_ {
        self.core.events.try_iter()
    }
}

impl Drop for Mpv {
    fn drop(&mut self) {
        // before the core it was made from
        self.renderer.free();
    }
}

/// Have mpv do something, in the order asked, without waiting for it.
fn command(handle: *mut Handle, reply: u64, args: &[&str]) {
    with_args(args, |args| unsafe { ffi::mpv_command_async(handle, reply, args) });
}

/// Looped, the clip is queued many times over as one long timeline: mpv then gets each lap ready during the one before.
/// Its own loop-file only starts on the next lap once the last is over, a pause of 0.2 to 0.4 s.
fn load(handle: *mut Handle, board: &Board, path: &Path, start: f64, looped: bool) {
    let looped = looped && can_be_queued(path);
    {
        let mut r = board.lock();
        (r.looped, r.idle, r.time, r.total, r.first, r.length, r.ended) = (looped, false, 0.0, 0.0, 0.0, 0.0, false);
        r.path = path.to_path_buf();
    }
    let url = if looped {
        let full = std::path::absolute(path).unwrap_or(path.to_path_buf());
        let full = full.to_string_lossy();
        format!("edl://{}", vec![format!("%{}%{full}", full.len()); LAPS].join(";"))
    } else {
        path.to_string_lossy().into_owned()
    };
    if start > 0.0 {
        ffi::load(&url, &format!("start={start:.3}"), |args| unsafe { ffi::mpv_command_async(handle, 0, args) });
    } else {
        command(handle, 0, &["loadfile", &url]);
    }
}

/// As many tracks can be mixed by `af` below: the widest layout there is a name for has 16 channels.
const MIXED: usize = 8;

/// What is made louder must not crackle, here or in what is exported.
fn ceiling(voices: &[Voice]) -> &'static str {
    if voices.iter().any(|(_, level)| *level > 1.005) { "0.89" } else { "1" }
}

/// What to set in mpv for these tracks to be heard. An empty mix comes first: one that names a track the file lacks would
/// keep it from playing.
///
/// mpv opens a mix anew with every change to it, and reads the film again from the keyframe before. So the mix has no levels
/// in it: it brings the tracks along side by side, as the channels of one sound, and a filter behind it, which can be told of
/// other levels while it runs, makes them into what is heard.
fn mix(voices: &[Voice]) -> [(&'static str, String); 3] {
    let filter = |graph: String| ("af", format!("@levels:lavfi=graph=%{}%{graph}", graph.len()));
    let tamed = format!("alimiter@top=limit={}:level=0:latency=1", ceiling(voices));
    let each = |one: &dyn Fn(usize, i64, f32) -> String| voices.iter().enumerate().map(|(i, (id, level))| one(i, *id, *level)).collect::<String>();
    let count = voices.len();
    match voices {
        [] => [("lavfi-complex", String::new()), ("aid", "auto".into()), ("af", String::new())],
        [(one, level)] => {
            let as_it_is = (level - 1.0).abs() < 0.005;
            let levels = if as_it_is { ("af", String::new()) } else { filter(format!("volume@t{one}={level:.3},{tamed}")) };
            [("lavfi-complex", String::new()), ("aid", one.to_string()), levels]
        }
        _ if count > MIXED => {
            let (set, inputs) = (each(&|_, id, level| format!("[aid{id}]volume={level:.3}[v{id}];")), each(&|_, id, _| format!("[v{id}]")));
            [("aid", "auto".into()), ("lavfi-complex", format!("{set}{inputs}amix=inputs={count}:normalize=0,{tamed}[ao]")), ("af", String::new())]
        }
        _ => {
            let wide = ["quad", "5.1", "7.1"].get(count - 2).unwrap_or(&"hexadecagonal");
            let beside = each(&|i, id, _| format!("[aid{id}]aformat=channel_layouts=stereo,pan={wide}|c{}=c0|c{}=c1[w{i}];", 2 * i, 2 * i + 1));
            let (split, wides) = (each(&|i, _, _| format!("[s{i}]")), each(&|i, _, _| format!("[w{i}]")));
            let apart = each(&|i, id, level| format!("[s{i}]pan=stereo|c0=c{}|c1=c{},volume@t{id}={level:.3}[v{i}];", 2 * i, 2 * i + 1));
            let heard = each(&|i, _, _| format!("[v{i}]"));
            [
                ("aid", "auto".into()),
                ("lavfi-complex", format!("{beside}{wides}amix=inputs={count}:normalize=0[ao]")),
                filter(format!("asplit={count}{split};{apart}{heard}amix=inputs={count}:normalize=0,{tamed}")),
            ]
        }
    }
}

/// What to be told about, and how mpv should send it.
const WATCHED: [(&str, c_int); 12] = [
    ("time-pos", ffi::FORMAT_DOUBLE),
    ("duration", ffi::FORMAT_DOUBLE),
    ("pause", ffi::FORMAT_FLAG),
    ("eof-reached", ffi::FORMAT_FLAG),
    ("mute", ffi::FORMAT_FLAG),
    ("volume", ffi::FORMAT_DOUBLE),
    ("speed", ffi::FORMAT_DOUBLE),
    ("dwidth", ffi::FORMAT_DOUBLE),
    ("dheight", ffi::FORMAT_DOUBLE),
    ("idle-active", ffi::FORMAT_FLAG),
    ("sid", ffi::FORMAT_STRING),
    ("sub-text", ffi::FORMAT_STRING),
];

/// The listening thread: takes down everything mpv reports, and wakes the window for what it should show at once.
fn listen(mpv: Shared, board: &Board, leaving: &AtomicBool, tx: &Sender<Event>, ctx: &OnceLock<egui::Context>, choose: &Choose) {
    let handle = mpv.0;
    for (i, (name, format)) in WATCHED.iter().enumerate() {
        unsafe { ffi::mpv_observe_property(handle, i as u64, cstr(name).as_ptr(), *format) };
    }
    let refresh = || {
        if let Some(ctx) = ctx.get() {
            refresh(ctx);
        }
    };
    let send = |event| {
        let _ = tx.send(event);
        refresh();
    };
    let mut named = Named::default();
    let has_ended = || get_string(handle, "eof-reached").as_deref() == Some("yes");
    // An older mpv doesn't always say so when a clip has come to its end: its sound may do that a moment after the last picture.
    // So near the end it is asked, this many times more.
    let mut ask = 0;
    let near_end = |r: &Reported| !r.ended && !r.looped && r.time + 3.0 > r.total;
    loop {
        let event = unsafe { &*ffi::mpv_wait_event(handle, if ask > 0 { 0.04 } else { -1.0 }) };
        if leaving.load(Ordering::Acquire) {
            return;
        }
        match event.event_id {
            ffi::EVENT_NONE => {
                ask = (ask - 1).max(0);
                if has_ended() {
                    board.lock().ended = true;
                    refresh();
                }
                if board.lock().ended {
                    ask = 0;
                }
            }
            ffi::EVENT_SHUTDOWN => return,
            ffi::EVENT_HOOK if !event.data.is_null() => {
                get_ready(handle, board, leaving, choose, &mut named);
                let hook = unsafe { &*(event.data as *const ffi::RawHook) };
                unsafe { ffi::mpv_hook_continue(handle, hook.id) };
            }
            ffi::EVENT_START_FILE => board.lock().pictured = false,
            ffi::EVENT_FILE_LOADED => {
                let tracks = named.tracks(handle, board);
                let number = |name| unsafe { ffi::get_f64(handle, name) }.unwrap_or(0.0);
                let (time, total, fps) = (number("time-pos"), number("duration"), number("container-fps"));
                let selected = tracks.iter().find(|t| t.kind == Kind::Audio && t.selected).map(|t| t.id);
                let heard = {
                    let mut r = board.lock();
                    (r.tracks, r.time, r.total, r.first, r.fps, r.idle) = (tracks.into(), time, total, total, fps, false);
                    if r.heard.is_empty() { selected.into_iter().collect() } else { r.heard.clone() }
                };
                send(Event::Loaded(heard));
            }
            ffi::EVENT_PLAYBACK_RESTART => {
                // mpv's own reports of these follow this event, and the playhead would hop back to where it was before
                let time = unsafe { ffi::get_f64(handle, "time-pos") };
                let ended = has_ended();
                let pictured = unsafe { ffi::get_f64(handle, "dwidth") }.is_some();
                {
                    let mut r = board.lock();
                    r.time = time.unwrap_or(r.time);
                    r.ended = ended;
                    r.pictured |= pictured;
                    ask = if near_end(&r) { 8 } else { 0 };
                }
                send(Event::Seeked);
            }
            ffi::EVENT_SET_PROPERTY_REPLY => {
                answered(&mut board.lock(), WATCHED[event.reply_userdata as usize % WATCHED.len()].0, event.error >= 0);
                if event.error < 0 {
                    refresh();
                }
            }
            ffi::EVENT_COMMAND_REPLY if event.reply_userdata == SEEK_REPLY && event.error < 0 => send(Event::Seeked),
            ffi::EVENT_COMMAND_REPLY if event.reply_userdata >= ADD_REPLY => {
                // those that aren't chosen are there without a word from mpv, and so are those that were read again
                let tracks = named.tracks(handle, board);
                board.lock().tracks = tracks.into();
                if event.error < 0 { send(Event::NoSubtitles(event.reply_userdata)) } else { refresh() }
            }
            ffi::EVENT_END_FILE if !event.data.is_null() => {
                let end = unsafe { &*(event.data as *const ffi::RawEndFile) };
                if end.reason == ffi::END_FILE_REASON_ERROR {
                    let path = board.lock().path.clone();
                    // to mpv this is just "loading failed"
                    let gone = std::fs::metadata(path).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
                    send(Event::Failed(if gone { "File Moved Or Deleted".into() } else { why(end.error) }));
                }
            }
            ffi::EVENT_PROPERTY_CHANGE if !event.data.is_null() => {
                let property = unsafe { &*(event.data as *const ffi::RawProperty) };
                let name = WATCHED[event.reply_userdata as usize % WATCHED.len()].0;
                let unlisted = |id: i64| !board.lock().tracks.iter().any(|t| (t.kind, t.id) == (Kind::Subtitle, id));
                if name == "sid" && track_id(property).is_some_and(unlisted) {
                    // added by hand since the file was opened
                    let tracks = named.tracks(handle, board);
                    board.lock().tracks = tracks.into();
                }
                if note(&mut board.lock(), name, property) {
                    refresh();
                }
                if name == "pause" && near_end(&board.lock()) {
                    ask = 8;
                }
                board.changed.notify_all();
            }
            _ => {}
        }
    }
}

/// A file has been opened and nothing of it decoded yet: the moment to choose its tracks. Chosen any later, mpv
/// starts over with them, and the clip stutters at its beginning.
fn get_ready(handle: *mut Handle, board: &Board, leaving: &AtomicBool, choose: &Choose, named: &mut Named) {
    let tracks = named.tracks(handle, board);
    let path = board.lock().path.clone();
    let Tracks { heard, subtitles } = choose(&path, &tracks);
    let mixed = mix(&heard);
    for (name, value) in mixed.iter().cloned().chain([("sid", subtitles)]) {
        unsafe { ffi::mpv_set_property_string(handle, cstr(name).as_ptr(), cstr(&value).as_ptr()) };
    }
    let size = size(handle);
    // The decoder writes rather more than the picture, and mpv turns it as if that were all picture: as ANGLE hands it over, a clip
    // filmed upright would be off its place, with a strip of nothing beside it. What is copied has only the picture in it.
    #[cfg(windows)]
    if crate::angle::is_on() && size.is_some_and(|(_, turned)| turned) {
        unsafe { ffi::mpv_set_property_string(handle, c"file-local-options/hwdec".as_ptr(), c"auto-copy-safe".as_ptr()) };
    }
    let mut r = board.lock();
    r.mixed = mixed;
    (r.tracks, r.heard) = (tracks.into(), heard.into_iter().map(|(id, _)| id).collect());
    r.size = size.map_or(r.size, |(size, _)| size);
    board.changed.notify_all();
    // the first file is opened before there is a window to show it in
    let _ = board.changed.wait_timeout_while(r, Duration::from_secs(30), |r| !r.window && !leaving.load(Ordering::Acquire));
}

/// The tracks of the file last asked for. A clip queued as laps has lost their names, which say who is heard on them, and
/// their flags.
#[derive(Default)]
struct Named(PathBuf, Vec<Track>);

impl Named {
    fn tracks(&mut self, handle: *mut Handle, board: &Board) -> Vec<Track> {
        let mut tracks = tracks(handle);
        let (path, looped) = {
            let r = board.lock();
            (r.path.clone(), r.looped)
        };
        if !looped {
            *self = Named(path, tracks.clone());
        } else if tracks.len() > 1 {
            if self.0 != path {
                *self = Named(path.clone(), tracks_of(&path).unwrap_or_default());
            }
            for track in &mut tracks {
                if let Some(named) = self.1.iter().find(|t| (t.kind, t.id) == (track.kind, track.id)) {
                    (track.title, track.language, track.flags) = (named.title.clone(), named.language.clone(), named.flags);
                }
            }
        }
        tracks
    }
}

/// The tracks of a file, looked up by an mpv of its own that never gets to play it. A matter of some 20 ms.
fn tracks_of(path: &Path) -> Option<Vec<Track>> {
    let handle = unsafe { ffi::mpv_create() };
    if handle.is_null() {
        return None;
    }
    let mut found = None;
    for (name, value) in [("vid", "no"), ("aid", "no"), ("sid", "no"), ("vo", "null"), ("ao", "null"), ("idle", "yes")] {
        unsafe { ffi::mpv_set_option_string(handle, cstr(name).as_ptr(), cstr(value).as_ptr()) };
    }
    if unsafe { ffi::mpv_initialize(handle) } >= 0 && unsafe { ffi::mpv_hook_add(handle, 0, c"on_preloaded".as_ptr(), 0) } >= 0 {
        command(handle, 0, &["loadfile", &path.to_string_lossy()]);
        let until = Instant::now() + Duration::from_secs(1);
        while let Some(left) = until.checked_duration_since(Instant::now()) {
            match unsafe { (*ffi::mpv_wait_event(handle, left.as_secs_f64())).event_id } {
                ffi::EVENT_HOOK => {
                    found = Some(tracks(handle));
                    break;
                }
                ffi::EVENT_END_FILE => break,
                _ => {}
            }
        }
    }
    unsafe { ffi::mpv_terminate_destroy(handle) };
    found
}

/// The size its pictures are meant to be seen in, going by the file alone, and whether they are turned for that.
fn size(handle: *mut Handle) -> Option<([f64; 2], bool)> {
    let count = unsafe { ffi::get_f64(handle, "track-list/count") }? as usize;
    let i = (0..count.min(64)).find(|i| get_string(handle, &format!("track-list/{i}/type")).as_deref() == Some("video"))?;
    let number = |what: &str| unsafe { ffi::get_f64(handle, &format!("track-list/{i}/{what}")) }.filter(|v| *v > 0.0);
    let (w, h) = (number("demux-w")? * number("demux-par").unwrap_or(1.0), number("demux-h")?);
    let turned = number("demux-rotation");
    let on_its_side = turned.is_some_and(|by| by as i64 % 180 == 90);
    Some((if on_its_side { [h, w] } else { [w, h] }, turned.is_some()))
}

/// Why a file doesn't play, for whoever has opened it: mpv's own words are for people who know mpv.
fn why(error: c_int) -> String {
    match error {
        ffi::ERROR_LOADING_FAILED => "Can't Read File".into(),
        ffi::ERROR_NOTHING_TO_PLAY => "No Video Or Audio".into(),
        ffi::ERROR_UNKNOWN_FORMAT => "Format Not Supported".into(),
        _ => ffi::error_text(error),
    }
}

/// Take down one changed value. Returns whether the window should show it now rather than with the next video frame.
fn note(r: &mut Reported, name: &str, property: &ffi::RawProperty) -> bool {
    // no value: there is none at the moment, for example the position with no file open
    let number = || (property.format == ffi::FORMAT_DOUBLE).then(|| unsafe { *(property.data as *const f64) }).filter(|v| v.is_finite());
    let flag = || property.format == ffi::FORMAT_FLAG && unsafe { *(property.data as *const c_int) } != 0;
    match name {
        "time-pos" => {
            if let Some(time) = number() {
                r.time = time;
            }
            // a clip with no picture has no frames to show it with
            return r.size[0] <= 0.0;
        }
        "duration" => {
            r.total = number().unwrap_or(0.0);
            if r.first <= 0.0 {
                r.first = r.total;
            }
        }
        "pause" => r.paused.reported = flag(),
        "eof-reached" => r.ended = flag(),
        "mute" => r.muted.reported = flag(),
        "volume" => r.volume.reported = number().unwrap_or(100.0),
        "speed" => r.speed.reported = number().unwrap_or(1.0),
        "dwidth" => r.size[0] = number().unwrap_or(0.0),
        "dheight" => r.size[1] = number().unwrap_or(0.0),
        "idle-active" => r.idle = flag(),
        "sid" => {
            let id = track_id(property);
            let chosen = |t: &Track| Track { selected: Some(t.id) == id, ..t.clone() };
            r.tracks = r.tracks.iter().map(|t| if t.kind == Kind::Subtitle { chosen(t) } else { t.clone() }).collect();
        }
        "sub-text" => {
            r.words = text_of(property).unwrap_or_default();
            // they are in the next video frame anyway
            return false;
        }
        _ => {}
    }
    true
}

fn text_of(property: &ffi::RawProperty) -> Option<String> {
    let text = (property.format == ffi::FORMAT_STRING).then(|| unsafe { *(property.data as *const *const c_char) })?;
    (!text.is_null()).then(|| unsafe { CStr::from_ptr(text) }.to_string_lossy().into_owned())
}

/// The track chosen, if any is.
fn track_id(property: &ffi::RawProperty) -> Option<i64> {
    text_of(property)?.parse().ok()
}

/// mpv has set this property, or refused to.
fn answered(r: &mut Reported, name: &str, done: bool) {
    match name {
        "pause" => r.paused.answered(done),
        "mute" => r.muted.answered(done),
        "volume" => r.volume.answered(done),
        "speed" => r.speed.answered(done),
        _ => {}
    }
}

/// The open file's audio and subtitle tracks. Only for the listening thread: it waits for mpv.
fn tracks(handle: *mut Handle) -> Vec<Track> {
    let count = unsafe { ffi::get_f64(handle, "track-list/count") }.unwrap_or(0.0) as usize;
    let text = |i: usize, what: &str| get_string(handle, &format!("track-list/{i}/{what}")).unwrap_or_default();
    let language = |i: usize| Some(text(i, "lang")).filter(|l| l != "und").unwrap_or_default();
    let of_picture = (0..count.min(64)).find(|i| text(*i, "type") == "video").map(language).unwrap_or_default();
    (0..count.min(64))
        .filter_map(|i| {
            let kind = match text(i, "type").as_str() {
                "audio" => Kind::Audio,
                "sub" => Kind::Subtitle,
                _ => return None,
            };
            // recorders write MP4 files, where a track's name is another field than the title mpv looks for
            let title = Some(text(i, "title")).filter(|t| !t.is_empty()).unwrap_or_else(|| text(i, "metadata/by-key/name"));
            let language = language(i);
            let of_picture = !language.is_empty() && language == of_picture;
            let flags = Flags { default: text(i, "default") == "yes", original: text(i, "original") == "yes", of_picture };
            Some(Track { kind, id: text(i, "id").parse().ok()?, title, language, selected: text(i, "selected") == "yes", flags, file: text(i, "external-filename") })
        })
        .collect()
}

pub fn get_string(handle: *mut Handle, name: &str) -> Option<String> {
    let mut v: *mut c_char = ptr::null_mut();
    let r = unsafe { ffi::mpv_get_property(handle, cstr(name).as_ptr(), ffi::FORMAT_STRING, (&raw mut v).cast()) };
    if r < 0 || v.is_null() {
        return None;
    }
    let s = unsafe { CStr::from_ptr(v).to_string_lossy().into_owned() };
    unsafe { ffi::mpv_free(v.cast()) };
    Some(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subtitles_beside_a_film_are_found_in_any_language() {
        let dir = std::env::temp_dir().join(format!("mvp-subs-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for name in ["Film.mkv", "Film.en.SRT", "Filmed.mkv", "Clip.mp4", "Clip.txt"] {
            std::fs::write(dir.join(name), "").unwrap();
        }
        assert!(has_subtitles_beside(&dir.join("Film.mkv")));
        assert!(!has_subtitles_beside(&dir.join("Filmed.mkv")));
        assert!(!has_subtitles_beside(&dir.join("Clip.mp4")));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_loop_keeps_the_names_of_its_tracks() {
        // needs libmpv and a clip of a recorder; without them there is nothing to look at
        let Some(clip) = std::env::var_os("MVP_TEST_CLIP").map(PathBuf::from) else { return };
        let since = Instant::now();
        let tracks = tracks_of(&clip).unwrap();
        println!("{:?} in {:?}", tracks.iter().map(|t| &t.title).collect::<Vec<_>>(), since.elapsed());
        assert!(tracks.iter().any(|t| t.kind == Kind::Audio && !t.title.is_empty()));
        assert!(tracks_of(Path::new("no such file.mp4")).is_none());
    }

    #[test]
    fn a_pause_stands_however_long_mpv_takes_to_answer() {
        let Some(clip) = std::env::var_os("MVP_TEST_CLIP").map(PathBuf::from) else { return };
        // nothing is heard from mpv for as long as the tracks are being chosen
        let choose: Choose = Box::new(|_, _| {
            thread::sleep(Duration::from_millis(700));
            Vec::new().into()
        });
        let mpv = Mpv::new(Started::new(&[("ao", "null"), ("vid", "no")], choose, None).unwrap(), &egui::Context::default());
        mpv.core.board.lock().window = true;
        mpv.load(&clip, 0.0, false);
        thread::sleep(Duration::from_millis(100));
        mpv.set_paused(true);
        let began = Instant::now();
        while began.elapsed() < Duration::from_millis(900) {
            assert!(mpv.state().paused, "playing again after {:?}", began.elapsed());
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(mpv.core.board.lock().paused.open, 0, "answered by now");
    }

    #[test]
    fn mpv_takes_every_mix() {
        let one = |voices: &[Voice]| mix(voices).map(|(_, value)| value);
        assert_eq!(one(&[]), ["", "auto", ""]);
        assert_eq!(one(&[(2, 1.0)]), ["", "2", ""]);
        assert_eq!(one(&[(2, 0.4)]), ["", "2", "@levels:lavfi=graph=%54%volume@t2=0.400,alimiter@top=limit=1:level=0:latency=1"]);
        assert!(one(&[(2, 1.4)])[2].contains("limit=0.89"));
        // other levels, the same mix: that is what spares the picture
        let [before, after] = [one(&[(1, 1.0), (2, 0.0)]), one(&[(1, 0.3), (2, 1.0)])];
        assert_eq!(before[..2], after[..2]);
        assert!(before[2] != after[2] && before[2].contains("volume@t2=0.000"), "{before:?}");
        let Some(clip) = std::env::var_os("MVP_TEST_CLIP").map(PathBuf::from) else { return };
        // it opens with one of them, and goes on with the others
        let choose: Choose = Box::new(|_, _| vec![(1, 1.5)].into());
        let mpv = Mpv::new(Started::new(&[("ao", "null"), ("vid", "no")], choose, None).unwrap(), &egui::Context::default());
        mpv.core.board.lock().window = true;
        mpv.load(&clip, 0.0, false);
        let plays_on = |what: &str| {
            let (since, from) = (Instant::now(), mpv.state().position);
            while mpv.state().position < from + 0.15 {
                assert!(since.elapsed() < Duration::from_secs(10), "{what}");
                thread::sleep(Duration::from_millis(10));
            }
            // the sound as it comes out of the mix: what mpv can't make of a graph, it plays without
            assert!(get_string(mpv.handle(), "audio-out-params/format").is_some(), "{what}: silent");
        };
        plays_on("one louder");
        for voices in [vec![(1, 0.4)], vec![(1, 1.0)], vec![(1, 2.0), (2, 0.5)], vec![(1, 1.0), (2, 1.0)], vec![(2, 0.0)]] {
            mpv.hear(&voices);
            thread::sleep(Duration::from_millis(150));
            let set = mix(&voices).into_iter().find(|(name, _)| *name == "lavfi-complex").unwrap().1;
            assert_eq!(get_string(mpv.handle(), "lavfi-complex").unwrap_or_default(), set);
            plays_on(&format!("{voices:?}"));
            // louder and quieter while it plays, and then for good
            let other: Vec<Voice> = voices.iter().map(|(id, level)| (*id, level * 0.5 + 0.1)).collect();
            mpv.tune(&other);
            plays_on(&format!("{voices:?} on the way to {other:?}"));
            mpv.hear(&other);
            thread::sleep(Duration::from_millis(100));
            assert_eq!(get_string(mpv.handle(), "lavfi-complex").unwrap_or_default(), set, "the mix stays as it is");
            plays_on(&format!("{other:?}"));
        }
    }

    #[test]
    fn subtitles_added_by_hand_are_listed() {
        let Some(clip) = std::env::var_os("MVP_TEST_CLIP").map(PathBuf::from) else { return };
        let file = std::env::temp_dir().join(format!("mvp-added-{}.srt", std::process::id()));
        std::fs::write(&file, "1\n00:00:00,000 --> 00:00:09,000\nHello\n").unwrap();
        let options = [("ao", "null"), ("vid", "no"), ("pause", "yes")];
        let mpv = Mpv::new(Started::new(&options, Box::new(|_, _| Vec::new().into()), None).unwrap(), &egui::Context::default());
        mpv.core.board.lock().window = true;
        mpv.load(&clip, 0.0, false);
        let until = |what: &str, there: &dyn Fn() -> bool| {
            let began = Instant::now();
            while !there() {
                assert!(began.elapsed() < Duration::from_secs(20), "{what}");
                thread::sleep(Duration::from_millis(10));
            }
        };
        until("the clip opens", &|| mpv.events().any(|e| matches!(e, Event::Loaded(_))));
        let audio = mpv.state().tracks.len();
        mpv.add_subtitles(&file, true);
        until("they are there, and chosen", &|| mpv.state().tracks.iter().any(|t| t.kind == Kind::Subtitle && t.selected));
        assert_eq!(mpv.state().tracks.len(), audio + 1);
        std::fs::write(&file, "1\n00:00:00,000 --> 00:00:09,000\nHello again\n").unwrap();
        mpv.read_subtitles_again(&[1], &file);
        until("they have been read again", &|| mpv.words() == "Hello again");
        // whatever mpv says about it last
        thread::sleep(Duration::from_millis(300));
        let chosen = || mpv.state().tracks.iter().filter(|t| t.kind == Kind::Subtitle).map(|t| t.selected).collect::<Vec<_>>();
        assert_eq!(chosen(), [true]);
        mpv.add_subtitles(&file, false);
        until("others are there as well, but not chosen", &|| chosen() == [true, false]);
        mpv.set("sid", "no");
        until("they can be switched off", &|| mpv.state().tracks.iter().all(|t| t.kind == Kind::Audio || !t.selected));
        std::fs::write(&file, "nothing of the kind").unwrap();
        let number = mpv.add_subtitles(&file, true);
        until("there are none in it", &|| mpv.events().any(|e| matches!(e, Event::NoSubtitles(which) if which == number)));
        assert_eq!(mpv.state().tracks.len(), audio + 2);
        std::fs::remove_file(file).unwrap();
    }

    #[test]
    fn a_clip_filmed_upright_is_known_to_be_turned() {
        let Some(clip) = std::env::var_os("MVP_TEST_CLIP").map(PathBuf::from) else { return };
        let Some(tools) = std::env::var_os("RECODER_TEST_FFMPEG_DIR").map(PathBuf::from) else { return };
        let file = std::env::temp_dir().join(format!("mvp-turned-{}.mp4", std::process::id()));
        let mut ffmpeg = std::process::Command::new(tools.join(format!("ffmpeg{}", std::env::consts::EXE_SUFFIX)));
        ffmpeg.args(["-v", "error", "-y", "-display_rotation", "270", "-t", "1", "-i"]).arg(&clip).args(["-map", "0", "-c", "copy"]).arg(&file);
        assert!(ffmpeg.status().unwrap().success());
        let options = [("ao", "null"), ("vid", "no"), ("pause", "yes")];
        let mpv = Mpv::new(Started::new(&options, Box::new(|_, _| Vec::new().into()), None).unwrap(), &egui::Context::default());
        mpv.core.board.lock().window = true;
        let [as_it_is, upright, looped] = [(&clip, false), (&file, false), (&file, true)].map(|(path, looped)| {
            mpv.load(path, 0.0, looped);
            let began = Instant::now();
            while !mpv.events().any(|e| matches!(e, Event::Loaded(_))) {
                assert!(began.elapsed() < Duration::from_secs(20), "{} opens", path.display());
                thread::sleep(Duration::from_millis(10));
            }
            size(mpv.handle()).unwrap()
        });
        let ([w, h], turned) = as_it_is;
        assert!(!turned);
        assert_eq!(upright, ([h, w], true));
        assert_eq!(looped, upright, "queued as laps");
        std::fs::remove_file(file).unwrap();
    }

    #[test]
    fn laps_count_from_zero() {
        let total = 4.0 * LAPS as f64;
        assert_eq!(within_lap(0.0, total), (0.0, 0.0, 4.0));
        assert_eq!(within_lap(3.5, total), (0.0, 3.5, 4.0));
        let (lap, position, _) = within_lap(9.0, total);
        assert_eq!((lap, position), (8.0, 1.0));
        // a lap's first frame, reported a rounding error early
        assert_eq!(within_lap(7.999_999_9, total).1, 0.0);
        assert_eq!(within_lap(0.0, 0.0), (0.0, 0.0, 0.0));
    }

    #[test]
    fn what_was_set_counts_until_mpv_has_seen_to_it() {
        let mut volume = Echo::new(100.0);
        volume.set(70.0);
        volume.set(40.0);
        assert_eq!(volume.get(), 40.0);
        volume.answered(true);
        // mpv's report of an earlier step of the same drag
        volume.reported = 70.0;
        assert_eq!(volume.get(), 40.0);
        volume.answered(true);
        assert_eq!(volume.get(), 40.0, "no going back in between, until mpv reports it");
        volume.reported = 55.0;
        assert_eq!(volume.get(), 55.0, "from here on mpv's word counts");
        // refused: it is what it was
        volume.set(20.0);
        volume.answered(false);
        assert_eq!(volume.get(), 55.0);
    }
}
