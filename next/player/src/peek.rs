//! Small pictures of any moment of any clip: above the pointer on the timeline, along the filmstrip while trimming, on the
//! start screen and in the list of clips. They come from a second, silent libmpv on a thread of its own. It starts with the
//! first question and closes when nobody has asked for a while, so someone who only watches never pays for it.
//!
//! A replay's keyframes are seconds apart, but mpv jumps to one in some 15 ms, and takes 50 to 150 ms to decode on to the
//! very frame. So a question is answered twice: at once with the keyframe before, then with the exact frame.

use std::collections::{HashMap, VecDeque};
use std::ffi::{c_int, c_void};
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use eframe::egui::{Color32, ColorImage, Context};

use crate::ffi::{self, Handle, RenderContext, RenderParam};

/// The second mpv closes after this long without a question.
const LINGER: Duration = Duration::from_secs(12);
/// The pointer must rest this long before the exact frame is worked out: while it moves, keyframes keep up.
const REST: Duration = Duration::from_millis(60);
/// Getting the graphics card to decode takes up to a second, most of all when the computer is busy, and pays off only where
/// the processor is slow. So every file begins on the processor, until a picture has taken this long: a keyframe, or the
/// very frame.
const SLOW: [Duration; 2] = [Duration::from_millis(60), Duration::from_millis(200)];
/// A file or a jump that takes longer than this is given up on.
const PATIENCE: Duration = Duration::from_secs(4);
/// How often a clip that took longer than that is tried again: the PC may only be busy, with a game for example.
const TRIES: u32 = 3;
/// A clip that was written to so lately may not be finished yet.
const FRESH: Duration = Duration::from_secs(20);

/// What a picture is for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum For {
    Pointer,
    Film,
    Clips,
    Folders,
}

/// One small picture.
pub struct Picture {
    pub path: PathBuf,
    /// what was asked for, in seconds
    pub asked: f64,
    /// whether it is the very frame asked for, rather than the keyframe before
    pub exact: bool,
    pub what: For,
    /// how long the clip is, 0 when unknown
    pub duration: f64,
    /// without a pixel where none could be made of a clip or a folder
    pub image: ColorImage,
    /// none could be made, but somebody was writing the file just now, or it only took too long: it is worth another try
    pub unfinished: bool,
    /// how wide it was asked for, in pixels
    pub wide: u32,
}

impl Picture {
    pub fn is_none(&self) -> bool {
        self.image.resolution() == [0, 0]
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Question {
    path: PathBuf,
    at: f64,
    /// longest width and height in pixels; the picture keeps the clip's shape
    fit: [u32; 2],
    exact: bool,
}

#[derive(Default)]
struct Asked {
    /// under the pointer: only the latest counts, and it goes first
    hover: Option<Question>,
    hover_since: Option<Instant>,
    /// the one before, if its very frame is up: a pointer that rests asks again with every frame of the window
    answered: Option<Question>,
    /// everything else, in order: the filmstrip's, then those of clips, then the small ones of folders
    film: VecDeque<Question>,
    clips: VecDeque<Question>,
    folders: VecDeque<Question>,
    /// the worker must drop its file now, because it is about to be moved, replaced or deleted
    let_go: bool,
    /// the worker thread is alive and will look at this again
    running: bool,
    quit: bool,
}

impl Asked {
    fn queue(&mut self, what: For) -> &mut VecDeque<Question> {
        match what {
            For::Film => &mut self.film,
            For::Folders => &mut self.folders,
            _ => &mut self.clips,
        }
    }

    fn is_empty(&self) -> bool {
        self.hover.is_none() && self.film.is_empty() && self.clips.is_empty() && self.folders.is_empty()
    }

    fn next_in_row(&mut self) -> Option<(Question, For)> {
        [For::Film, For::Clips, For::Folders].into_iter().find_map(|what| Some((self.queue(what).pop_front()?, what)))
    }
}

#[derive(Default)]
struct Desk {
    asked: Mutex<Asked>,
    changed: Condvar,
}

impl Desk {
    fn lock(&self) -> MutexGuard<'_, Asked> {
        // a panic in the worker must not take the player with it
        self.asked.lock().unwrap_or_else(|e| e.into_inner())
    }
}

pub struct Peek {
    desk: Arc<Desk>,
    ctx: Context,
    tx: Sender<Picture>,
    pictures: Receiver<Picture>,
}

impl Peek {
    pub fn new(ctx: &Context) -> Peek {
        let (tx, pictures) = mpsc::channel();
        Peek { desk: Arc::default(), ctx: ctx.clone(), tx, pictures }
    }

    /// The picture under the pointer. Replaces the last such question if that one is still waiting.
    pub fn hover(&self, path: &Path, at: f64, fit: [u32; 2]) {
        let question = Some(Question { path: path.to_path_buf(), at, fit, exact: true });
        {
            let asked = self.desk.lock();
            if asked.hover == question || (asked.hover.is_none() && asked.answered == question) {
                return;
            }
        }
        self.ask(|asked| (asked.hover, asked.hover_since, asked.answered) = (question, Some(Instant::now()), None));
    }

    pub fn stop_hover(&self) {
        let mut asked = self.desk.lock();
        (asked.hover, asked.hover_since, asked.answered) = (None, None, None);
    }

    /// Pictures for the filmstrip or a list of clips, one after another: of which clip, from when, and whether it has to be
    /// the exact frame. Replaces what was still waiting there.
    pub fn row(&self, what: For, wanted: impl IntoIterator<Item = (PathBuf, f64, bool)>, fit: [u32; 2]) {
        let queue: VecDeque<Question> = wanted.into_iter().map(|(path, at, exact)| Question { path, at, fit, exact }).collect();
        if queue.is_empty() {
            self.desk.lock().queue(what).clear();
        } else {
            self.ask(|asked| *asked.queue(what) = queue);
        }
    }

    /// Forget every question and close the file, which takes a moment.
    pub fn let_go(&self) {
        let mut asked = self.desk.lock();
        (asked.hover, asked.hover_since, asked.answered) = (None, None, None);
        asked.film.clear();
        asked.clips.clear();
        asked.folders.clear();
        asked.let_go = true;
        self.desk.changed.notify_all();
    }

    /// Everything that has arrived since the last call.
    pub fn arrived(&self) -> impl Iterator<Item = Picture> + '_ {
        self.pictures.try_iter()
    }

    fn ask(&self, change: impl FnOnce(&mut Asked)) {
        let mut asked = self.desk.lock();
        // a file that has to be let go of still is, before this is answered
        change(&mut asked);
        if !asked.running {
            asked.running = true;
            let (desk, tx, ctx) = (Arc::clone(&self.desk), self.tx.clone(), self.ctx.clone());
            let started = thread::Builder::new().name("pictures".into()).spawn(move || work(&desk, &tx, &ctx));
            if started.is_err() {
                asked.running = false;
            }
        }
        self.desk.changed.notify_all();
    }
}

impl Drop for Peek {
    fn drop(&mut self) {
        self.desk.lock().quit = true;
        self.desk.changed.notify_all();
    }
}

/// What the worker does next.
enum Task {
    Answer { question: Question, exact: bool, what: For },
    LetGo,
    Close,
}

fn next_task(desk: &Desk, half_done: &Option<Question>) -> Task {
    let mut asked = desk.lock();
    let idle_since = Instant::now();
    loop {
        if asked.quit {
            return Task::Close;
        }
        if asked.let_go {
            asked.let_go = false;
            return Task::LetGo;
        }
        let mut wait = LINGER.saturating_sub(idle_since.elapsed());
        if let Some(question) = asked.hover.clone() {
            if half_done.as_ref() != Some(&question) {
                return Task::Answer { question, exact: false, what: For::Pointer };
            }
            // the keyframe is up; the exact frame follows once the pointer rests
            let rested = asked.hover_since.map_or(REST, |t| t.elapsed());
            if rested >= REST {
                (asked.answered, asked.hover_since) = (asked.hover.take(), None);
                return Task::Answer { question, exact: true, what: For::Pointer };
            }
            wait = REST - rested;
        } else if let Some((question, what)) = asked.next_in_row() {
            let exact = question.exact;
            return Task::Answer { question, exact, what };
        } else if wait.is_zero() {
            return Task::Close;
        }
        asked = desk.changed.wait_timeout(asked, wait).unwrap_or_else(|e| e.into_inner()).0;
    }
}

fn work(desk: &Desk, tx: &Sender<Picture>, ctx: &Context) {
    let mut camera: Option<Camera> = None;
    let mut half_done = None;
    let mut late: HashMap<PathBuf, u32> = HashMap::new();
    loop {
        match next_task(desk, &half_done) {
            Task::Answer { question, exact, what } => {
                if camera.is_none() {
                    camera = Camera::new();
                }
                if let Some(camera) = &mut camera {
                    let shot = camera.shoot(&question, exact, matches!(what, For::Pointer | For::Film));
                    // of the others it is said as well that there won't be one
                    let none = || Shot { at: question.at, duration: 0.0, image: ColorImage::default() };
                    if let Some(Shot { at, duration, image }) = shot.or_else(|| matches!(what, For::Clips | For::Folders).then(none)) {
                        // a jump to a keyframe can land right on the frame asked for
                        let exact = exact || (at - question.at).abs() < 0.01;
                        let written = || question.path.metadata().and_then(|m| m.modified()).is_ok_and(|then| then.elapsed().is_ok_and(|ago| ago < FRESH));
                        let nothing = image.resolution() == [0, 0];
                        let again = nothing && camera.late && {
                            let times = late.entry(question.path.clone()).or_default();
                            *times += 1;
                            *times <= TRIES
                        };
                        let unfinished = nothing && (again || written());
                        let _ = tx.send(Picture { path: question.path.clone(), asked: question.at, exact, what, duration, image, unfinished, wide: question.fit[0] });
                        ctx.request_repaint();
                    }
                }
                if what == For::Pointer {
                    half_done = (!exact).then_some(question);
                }
            }
            Task::LetGo => {
                if let Some(camera) = &mut camera {
                    camera.close_file();
                }
                half_done = None;
            }
            Task::Close => {
                drop(camera.take());
                let mut asked = desk.lock();
                // a question may have come in while mpv was shutting down
                if asked.quit || asked.is_empty() {
                    asked.running = false;
                    return;
                }
                half_done = None;
            }
        }
    }
}

struct Shot {
    /// where it is really from
    at: f64,
    duration: f64,
    image: ColorImage,
}

/// The second mpv. Pictures are drawn by its software renderer into plain memory, already scaled down.
struct Camera {
    handle: *mut Handle,
    render: *mut RenderContext,
    open: Option<PathBuf>,
    /// several threads decode it
    many: bool,
    /// the graphics card decodes the open file, or is to from the next picture on
    card: bool,
    slow: bool,
    /// the clip's shape, width over height
    shape: f64,
    pixels: Vec<u32>,
    /// the size `pixels` was last drawn at
    drawn: [usize; 2],
    /// the last picture didn't come in time
    late: bool,
}

/// mpv has something to draw. Called from its threads, where only this is allowed.
extern "C" fn wake(handle: *mut c_void) {
    unsafe { ffi::mpv_wakeup(handle.cast()) }
}

impl Camera {
    fn new() -> Option<Camera> {
        let handle = unsafe { ffi::mpv_create() };
        if handle.is_null() {
            return None;
        }
        let mut camera = Camera { handle, render: ptr::null_mut(), open: None, many: false, card: false, slow: false, shape: 16.0 / 9.0, pixels: Vec::new(), drawn: [0, 0], late: false };
        for (name, value) in [
            ("vo", "libmpv"),
            ("audio", "no"),
            ("ao", "null"),
            ("sub", "no"),
            ("osd-level", "0"),
            ("pause", "yes"),
            ("keep-open", "always"),
            ("idle", "yes"),
            // small and quick rather than perfect: nobody sees the difference at this size
            ("vd-lavc-skiploopfilter", "all"),
            ("vd-lavc-fast", "yes"),
            ("sws-fast", "yes"),
            ("demuxer-readahead-secs", "0"),
            ("demuxer-max-bytes", "1MiB"),
            ("cache", "no"),
            ("audio-file-auto", "no"),
            ("sub-auto", "no"),
            ("cover-art-auto", "no"),
            ("load-scripts", "no"),
            ("ytdl", "no"),
            // a picture is due the moment it is decoded
            ("video-timing-offset", "0"),
        ] {
            // one that this build doesn't know only makes it slower
            unsafe { ffi::mpv_set_option_string(handle, ffi::cstr(name).as_ptr(), ffi::cstr(value).as_ptr()) };
        }
        let mut params = [RenderParam::new(ffi::RENDER_PARAM_API_TYPE, c"sw".as_ptr()), RenderParam::END];
        unsafe {
            if ffi::mpv_initialize(handle) < 0 || ffi::mpv_render_context_create(&mut camera.render, handle, params.as_mut_ptr()) < 0 {
                return None;
            }
            ffi::mpv_render_context_set_update_callback(camera.render, wake, handle.cast());
        }
        Some(camera)
    }

    fn command(&self, args: &[&str]) {
        ffi::with_args(args, |args| unsafe { ffi::mpv_command_async(self.handle, 0, args) });
    }

    fn close_file(&mut self) {
        if self.open.take().is_some() {
            ffi::with_args(&["stop"], |args| unsafe { ffi::mpv_command(self.handle, args) });
        }
    }

    /// `more`: there will be more pictures of the same file. For a single one, threads only cost time and memory.
    fn shoot(&mut self, question: &Question, exact: bool, more: bool) -> Option<Shot> {
        // mpv has no frame past the last one; a hair before the end there always is one
        let at = question.at.max(0.0);
        let began = Instant::now();
        let another = self.open.as_deref() != Some(&question.path) || (more && !self.many);
        let fresh = another || self.slow && !self.card;
        if fresh {
            self.open = Some(question.path.clone());
            (self.card, self.slow, self.many) = (!another, false, more);
            let (seek, decoder) = (if exact { "yes" } else { "no" }, if self.card { "auto-copy-safe" } else { "no" });
            let options = format!("start={at:.3},hr-seek={seek},hwdec={decoder},vd-lavc-threads={}", if more { 4 } else { 1 });
            ffi::load(&question.path.to_string_lossy(), &options, |args| unsafe { ffi::mpv_command_async(self.handle, 0, args) });
        } else {
            self.command(&["seek", &format!("{at:.3}"), if exact { "absolute+exact" } else { "absolute+keyframes" }]);
        }
        if !self.wait(fresh, question.fit) {
            // mpv may stay at a file that it can't show anything of
            self.close_file();
            return None;
        }
        // opening the file is slow either way
        self.slow |= !fresh && began.elapsed() > SLOW[exact as usize];
        // Only now is it safe to ask mpv for values: while a frame waits to be drawn, mpv waits for this thread.
        let shape = unsafe { Some((ffi::get_f64(self.handle, "dwidth")?, ffi::get_f64(self.handle, "dheight")?)) };
        if let Some((w, h)) = shape.filter(|(w, h)| *w > 0.0 && *h > 0.0) {
            self.shape = w / h;
        }
        let size = fit_shape(self.shape, question.fit);
        if self.drawn != size && !self.draw(size) {
            return None;
        }
        let number = |name| unsafe { ffi::get_f64(self.handle, name) };
        let (position, duration) = (number("time-pos").unwrap_or(at), number("duration").unwrap_or(0.0));
        let pixels = self.pixels[..size[0] * size[1]].iter().map(|p| {
            let [r, g, b, _] = p.to_le_bytes();
            Color32::from_rgb(r, g, b)
        });
        Some(Shot { at: position, duration, image: ColorImage::new(size, pixels.collect()) })
    }

    /// Draw whatever mpv has to draw until the jump is done. mpv only calls it done once its frame has been drawn.
    fn wait(&mut self, fresh: bool, fit: [u32; 2]) -> bool {
        let began = Instant::now();
        let mut loaded = !fresh;
        (self.drawn, self.late) = ([0, 0], false);
        while began.elapsed() < PATIENCE {
            let event = unsafe { &*ffi::mpv_wait_event(self.handle, 0.25) };
            let id = event.event_id;
            match id {
                ffi::EVENT_START_FILE => loaded = false,
                ffi::EVENT_FILE_LOADED => loaded = true,
                // the end of the file before is announced too, ahead of the new one's start
                ffi::EVENT_END_FILE if !event.data.is_null() => {
                    if unsafe { (*(event.data as *const ffi::RawEndFile)).reason } == ffi::END_FILE_REASON_ERROR {
                        return false;
                    }
                }
                ffi::EVENT_SHUTDOWN => return false,
                ffi::EVENT_COMMAND_REPLY if event.error < 0 => return false,
                _ => {}
            }
            if unsafe { ffi::mpv_render_context_update(self.render) } & ffi::RENDER_UPDATE_FRAME != 0 {
                // the clip before is the best guess for this one's shape; a wrong guess is drawn again afterwards
                self.draw(fit_shape(self.shape, fit));
            }
            if id == ffi::EVENT_PLAYBACK_RESTART && loaded {
                return self.drawn != [0, 0];
            }
        }
        self.late = true;
        false
    }

    /// Draw mpv's current frame. No other call to mpv may come before this one while it has a frame waiting.
    fn draw(&mut self, size: [usize; 2]) -> bool {
        self.pixels.resize(size[0] * size[1], 0);
        let dimensions = size.map(|n| n as c_int);
        let (stride, no_wait) = (size[0] * 4, 0 as c_int);
        let mut params = [
            RenderParam::new(ffi::RENDER_PARAM_SW_SIZE, dimensions.as_ptr()),
            RenderParam::new(ffi::RENDER_PARAM_SW_FORMAT, c"rgb0".as_ptr()),
            RenderParam::new(ffi::RENDER_PARAM_SW_STRIDE, &raw const stride),
            RenderParam::new(ffi::RENDER_PARAM_SW_POINTER, self.pixels.as_mut_ptr()),
            RenderParam::new(ffi::RENDER_PARAM_BLOCK_FOR_TARGET_TIME, &raw const no_wait),
            RenderParam::END,
        ];
        let done = unsafe { ffi::mpv_render_context_render(self.render, params.as_mut_ptr()) } >= 0;
        self.drawn = if done { size } else { [0, 0] };
        done
    }
}

impl Drop for Camera {
    fn drop(&mut self) {
        unsafe {
            // the renderer must go before the core it was made from
            if !self.render.is_null() {
                ffi::mpv_render_context_free(self.render);
            }
            ffi::mpv_terminate_destroy(self.handle);
        }
    }
}

/// The largest size of this shape that fits; the row length stays a multiple of 16 pixels, which the scaler likes.
fn fit_shape(shape: f64, fit: [u32; 2]) -> [usize; 2] {
    let (most_w, most_h) = (fit[0].max(16) as f64, fit[1].max(16) as f64);
    let shape = if shape.is_finite() { shape.clamp(0.05, 20.0) } else { 16.0 / 9.0 };
    let w = most_w.min(most_h * shape);
    let w = ((w / 16.0).round().max(1.0) * 16.0).min((most_w / 16.0).floor().max(1.0) * 16.0);
    [w as usize, (w / shape).round().clamp(2.0, most_h.max(2.0)) as usize]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_keep_the_clips_shape() {
        assert_eq!(fit_shape(16.0 / 9.0, [256, 144]), [256, 144]);
        assert_eq!(fit_shape(9.0 / 16.0, [256, 144]), [80, 142]);
        let [w, h] = fit_shape(21.0 / 9.0, [256, 144]);
        assert!(w == 256 && (h as f64 - 256.0 * 9.0 / 21.0).abs() <= 1.0);
        // nonsense from a broken file must not end up as a zero or giant buffer
        for shape in [0.0, f64::NAN, f64::INFINITY, 1e9] {
            let [w, h] = fit_shape(shape, [256, 144]);
            assert!((16..=256).contains(&w) && (2..=144).contains(&h), "{shape}: {w}x{h}");
        }
    }

    #[test]
    fn hover_goes_first_and_is_answered_twice() {
        let desk = Desk::default();
        let question = |at| Question { path: "a.mp4".into(), at, fit: [256, 144], exact: true };
        {
            let mut asked = desk.lock();
            asked.clips.push_back(question(2.0));
            asked.film.push_back(question(1.0));
            asked.hover = Some(question(5.0));
            asked.hover_since = Some(Instant::now());
        }
        let Task::Answer { question: first, exact: false, what: For::Pointer } = next_task(&desk, &None) else { panic!("the keyframe first") };
        assert_eq!(first.at, 5.0);
        // then, once the pointer has rested, the very frame
        let Task::Answer { exact: true, what: For::Pointer, .. } = next_task(&desk, &Some(first)) else { panic!("the exact frame next") };
        for (at, row) in [(1.0, For::Film), (2.0, For::Clips)] {
            let Task::Answer { question, what, .. } = next_task(&desk, &None) else { panic!("the rows last") };
            assert_eq!((question.at, what), (at, row));
        }
        desk.lock().quit = true;
        assert!(matches!(next_task(&desk, &None), Task::Close));
    }

    #[test]
    fn a_pointer_that_rests_asks_once() {
        // no worker: it is in this test's hands
        let peek = Peek::new(&Context::default());
        peek.desk.lock().running = true;
        let ask = |at| peek.hover(Path::new("a.mp4"), at, [256, 144]);
        ask(5.0);
        let Task::Answer { question, exact: false, .. } = next_task(&peek.desk, &None) else { panic!("the keyframe first") };
        ask(5.0);
        let Task::Answer { exact: true, .. } = next_task(&peek.desk, &Some(question)) else { panic!("the exact frame next") };
        // in every frame of the window, for as long as it is there
        ask(5.0);
        assert!(peek.desk.lock().hover.is_none());
        ask(6.0);
        assert_eq!(peek.desk.lock().hover.as_ref().map(|q| q.at), Some(6.0));
        // gone and back again: its picture was dropped meanwhile
        peek.stop_hover();
        ask(6.0);
        assert!(peek.desk.lock().hover.is_some());
    }

    #[test]
    fn a_file_is_let_go_of_whatever_is_asked_next() {
        let peek = Peek::new(&Context::default());
        peek.desk.lock().running = true;
        peek.let_go();
        peek.hover(Path::new("b.mp4"), 5.0, [256, 144]);
        assert!(matches!(next_task(&peek.desk, &None), Task::LetGo));
        assert!(matches!(next_task(&peek.desk, &None), Task::Answer { exact: false, .. }));
    }
}
