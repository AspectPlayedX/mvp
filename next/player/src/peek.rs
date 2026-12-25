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
use crate::mpv::get_string;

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

/// How a question to mpv ends.
#[derive(Clone, Copy, Debug, PartialEq)]
enum End {
    /// mpv is where it was sent, and has a picture of that
    There,
    /// it took too long: it is worth another try
    Late,
    /// there won't be any
    Nothing,
}

/// What mpv has said to the last question. It does one thing after the other and tells of each, also of a file that was given
/// up on meanwhile. So nothing counts until it has taken this very question, and then begun with it.
struct Answer {
    /// mpv takes the question by saying its number
    number: u64,
    asked: Instant,
    /// a file is opened for it, rather than another spot gone to in the one that is open
    opens: bool,
    taken: bool,
    begun: bool,
    /// a frame has come, and it isn't the one before once more
    new: bool,
    end: Option<End>,
}

impl Answer {
    fn hear(&mut self, event: c_int, number: u64, error: c_int) {
        let begins = if self.opens { ffi::EVENT_START_FILE } else { ffi::EVENT_SEEK };
        match event {
            ffi::EVENT_COMMAND_REPLY if number == self.number && error < 0 => self.end = Some(End::Nothing),
            ffi::EVENT_COMMAND_REPLY if number == self.number => self.taken = true,
            _ if event == begins => self.begun |= self.taken,
            ffi::EVENT_PLAYBACK_RESTART if self.begun => self.end = Some(End::There),
            // the end of the file before is announced too, ahead of the new one's start
            ffi::EVENT_END_FILE if self.begun => self.end = Some(End::Nothing),
            ffi::EVENT_SHUTDOWN => self.end = Some(End::Nothing),
            _ => {}
        }
    }
}

/// The second mpv. Pictures are drawn by its software renderer into plain memory, already scaled down.
struct Camera {
    handle: *mut Handle,
    render: *mut RenderContext,
    open: Option<PathBuf>,
    /// how many questions there have been
    asked: u64,
    /// what takes longer is given up on
    patience: Duration,
    /// several threads decode it
    many: bool,
    /// the graphics card decodes the open file, or is to from the next picture on
    card: bool,
    slow: bool,
    pixels: Vec<u32>,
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
        let mut camera = Camera { handle, render: ptr::null_mut(), open: None, asked: 0, patience: PATIENCE, many: false, card: false, slow: false, pixels: Vec::new(), late: false };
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
            // the software renderer can't turn one that was filmed upright, and crashes: `picture` does it
            ("vf", "format:rotate=0"),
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

    fn close_file(&mut self) {
        if self.open.take().is_some() {
            ffi::with_args(&["stop"], |args| unsafe { ffi::mpv_command(self.handle, args) });
        }
    }

    /// A picture, together with what mpv says about it. `more`: there will be more pictures of the same file. For a single one,
    /// threads only cost time and memory.
    fn shoot(&mut self, question: &Question, exact: bool, more: bool) -> Option<Shot> {
        let mut answer = self.ask(question, exact, more);
        let end = loop {
            self.attend(&mut answer);
            if let Some(end) = answer.end {
                break end;
            }
        };
        self.late = end == End::Late;
        if end != End::There {
            // mpv may stay at a file that it can't show anything of
            self.close_file();
            return None;
        }
        // opening the file is slow either way
        self.slow |= !answer.opens && answer.asked.elapsed() > SLOW[exact as usize];
        self.picture(question)
    }

    fn ask(&mut self, question: &Question, exact: bool, more: bool) -> Answer {
        // mpv has no frame past the last one; a hair before the end there always is one
        let at = question.at.max(0.0);
        self.asked += 1;
        let (number, asked) = (self.asked, Instant::now());
        let another = self.open.as_deref() != Some(&question.path) || (more && !self.many);
        let opens = another || self.slow && !self.card;
        let send = |args| unsafe { ffi::mpv_command_async(self.handle, number, args) };
        if opens {
            (self.card, self.slow, self.many) = (!another, false, more);
            let (seek, decoder) = (if exact { "yes" } else { "no" }, if self.card { "auto-copy-safe" } else { "no" });
            let options = format!("start={at:.3},hr-seek={seek},hwdec={decoder},vd-lavc-threads={}", if more { 4 } else { 1 });
            ffi::load(&question.path.to_string_lossy(), &options, send);
            self.open = Some(question.path.clone());
        } else {
            ffi::with_args(&["seek", &format!("{at:.3}"), if exact { "absolute+exact" } else { "absolute+keyframes" }], send);
        }
        Answer { number, asked, opens, taken: false, begun: false, new: false, end: None }
    }

    /// Take in the next thing mpv says, which is returned, and a frame if it has one.
    fn attend(&mut self, answer: &mut Answer) -> c_int {
        let left = self.patience.saturating_sub(answer.asked.elapsed());
        let event = unsafe { &*ffi::mpv_wait_event(self.handle, left.as_secs_f64().min(0.25)) };
        if event.event_id == ffi::EVENT_NONE && left.is_zero() {
            answer.end = Some(End::Late);
        } else {
            answer.hear(event.event_id, event.reply_userdata, event.error);
        }
        let id = event.event_id;
        answer.new |= self.take_frame();
        // Without a new one either nobody was there when it came, and mpv has it, or there is none from here to the end of the
        // file, as where a recording broke off. Then mpv still has the one before, which may be of another file.
        if answer.end == Some(End::There) && !answer.new && get_string(self.handle, "eof-reached").as_deref() == Some("yes") {
            answer.end = Some(End::Nothing);
        }
        id
    }

    /// Take the next frame out of mpv's way: it waits for that, and says it is done only then. Nothing is drawn yet. Ahead of
    /// a new file's first frame comes the last one of the file before once more, and one that nobody takes within 200 ms, as on
    /// a busy PC, isn't offered again: what was drawn here last could be of another file. Returns whether it isn't the one
    /// before.
    fn take_frame(&self) -> bool {
        let mut info = ffi::FrameInfo::default();
        unsafe { ffi::mpv_render_context_get_info(self.render, RenderParam::new(ffi::RENDER_PARAM_NEXT_FRAME_INFO, &raw mut info)) };
        if info.flags & ffi::FRAME_PRESENT == 0 {
            return false;
        }
        let (skip, no_wait): (c_int, c_int) = (1, 0);
        let mut params = [
            RenderParam::new(ffi::RENDER_PARAM_SKIP_RENDERING, &raw const skip),
            RenderParam::new(ffi::RENDER_PARAM_BLOCK_FOR_TARGET_TIME, &raw const no_wait),
            RenderParam::END,
        ];
        unsafe { ffi::mpv_render_context_render(self.render, params.as_mut_ptr()) };
        info.flags & ffi::FRAME_REDRAW == 0
    }

    /// The frame mpv is at, and what it says about that. Only once it is there: until then either may still be of the file
    /// before, and while a frame waits to be taken mpv doesn't answer.
    fn picture(&mut self, question: &Question) -> Option<Shot> {
        let number = |name| unsafe { ffi::get_f64(self.handle, name) };
        let shape = number("dwidth")? / number("dheight")?;
        let (at, duration) = (number("time-pos").unwrap_or(question.at), number("duration").unwrap_or(0.0));
        // how far it has to be turned clockwise
        let quarters = number("video-params/rotate").map_or(0, |degrees| degrees as u32 / 90 % 4);
        let on_its_side = quarters % 2 == 1;
        let [w, h] = fit_shape(if on_its_side { 1.0 / shape } else { shape }, question.fit);
        let size = if on_its_side { [h, w] } else { [w, h] };
        if !self.draw(size) {
            return None;
        }
        let pixels = self.pixels.iter().map(|p| {
            let [r, g, b, _] = p.to_le_bytes();
            Color32::from_rgb(r, g, b)
        });
        Some(Shot { at, duration, image: turned(ColorImage::new(size, pixels.collect()), quarters) })
    }

    /// Draw mpv's current frame.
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
        unsafe { ffi::mpv_render_context_render(self.render, params.as_mut_ptr()) >= 0 }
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

/// A picture turned clockwise by so many quarters.
fn turned(image: ColorImage, quarters: u32) -> ColorImage {
    (0..quarters).fold(image, |image, _| {
        let [w, h] = image.resolution();
        let pixels = (0..w * h).map(|i| image.pixels()[(h - 1 - i % h) * w + i / h]);
        ColorImage::new([h, w], pixels.collect())
    })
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

    /// What mpv says, each with the number of the question and how it went.
    fn heard(opens: bool, said: &[(c_int, u64, c_int)]) -> Option<End> {
        let mut answer = Answer { number: 7, asked: Instant::now(), opens, taken: false, begun: false, new: false, end: None };
        for (i, (event, number, error)) in said.iter().enumerate() {
            assert_eq!(answer.end, None, "already before the {i}th");
            answer.hear(*event, *number, *error);
        }
        answer.end
    }

    #[test]
    fn nothing_counts_before_mpv_has_begun_with_the_question() {
        use ffi::{EVENT_COMMAND_REPLY as REPLY, EVENT_END_FILE as END, EVENT_FILE_LOADED as LOADED, EVENT_PLAYBACK_RESTART as DONE, EVENT_SEEK as SEEK, EVENT_START_FILE as START};
        let say = |event| (event, 0, 0);
        // the file before was given up on while it was being opened, and everything about it is still to come
        let before = [(REPLY, 6, 0), say(START), say(LOADED), say(SEEK), say(DONE), say(END), (REPLY, 6, -1)];
        let with = |more: &[(c_int, u64, c_int)]| [&before[..], more].concat();
        assert_eq!(heard(true, &before), None);
        assert_eq!(heard(true, &with(&[(REPLY, 7, 0), say(DONE), say(END)])), None, "it is still about the one before");
        assert_eq!(heard(true, &with(&[(REPLY, 7, 0), say(END), say(START), say(LOADED), say(SEEK)])), None);
        assert_eq!(heard(true, &with(&[(REPLY, 7, 0), say(END), say(START), say(LOADED), say(SEEK), say(DONE)])), Some(End::There));
        // one that can't be opened, and one that mpv won't even try
        assert_eq!(heard(true, &with(&[(REPLY, 7, 0), say(START), say(END)])), Some(End::Nothing));
        assert_eq!(heard(true, &with(&[(REPLY, 7, -1)])), Some(End::Nothing));
        // a jump, while the one before it is still under way
        assert_eq!(heard(false, &[(REPLY, 6, 0), say(SEEK), say(DONE), (REPLY, 7, 0), say(DONE)]), None);
        assert_eq!(heard(false, &[(REPLY, 6, 0), say(SEEK), (REPLY, 7, 0), say(DONE), say(SEEK), say(DONE)]), Some(End::There));
    }

    /// Clips that can be told apart, gone again at the end.
    struct Clips {
        folder: PathBuf,
        ffmpeg: PathBuf,
    }

    impl Clips {
        /// None without ffmpeg: what needs it isn't tested then.
        fn new(name: &str) -> Option<Clips> {
            let ffmpeg = match std::env::var_os("RECODER_TEST_FFMPEG_DIR").map(PathBuf::from) {
                Some(dir) => dir.join(format!("ffmpeg{}", std::env::consts::EXE_SUFFIX)),
                None => recoder::find_tools().ffmpeg?,
            };
            let folder = std::env::temp_dir().join(format!("mvp-peek-{name}-{}", std::process::id()));
            std::fs::create_dir_all(&folder).unwrap();
            Some(Clips { folder, ffmpeg })
        }

        /// A clip with a second of each of these colours, and no more than its first frame to jump to.
        fn make(&self, colours: &[&str]) -> PathBuf {
            let file = self.folder.join(format!("{}.mp4", colours.join("-")));
            let mut ffmpeg = std::process::Command::new(&self.ffmpeg);
            ffmpeg.args(["-v", "error"]);
            for colour in colours {
                ffmpeg.args(["-f", "lavfi", "-i", &format!("color={colour}:s=1280x720:r=30:d=1")]);
            }
            ffmpeg.args(["-filter_complex", &format!("concat=n={}", colours.len()), "-c:v", "libx264", "-preset", "ultrafast", "-pix_fmt", "yuv420p", "-g", "300"]);
            assert!(ffmpeg.arg(&file).status().unwrap().success());
            file
        }

        /// Whatever else ffmpeg can make.
        fn write(&self, options: &[&str], name: &str) -> PathBuf {
            let file = self.folder.join(name);
            assert!(std::process::Command::new(&self.ffmpeg).args(["-v", "error"]).args(options).arg(&file).status().unwrap().success());
            file
        }
    }

    impl Drop for Clips {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.folder);
        }
    }

    /// The colour of a picture, when it is said to be from and how long the clip is said to be, both in tenths of a second.
    fn told(shot: Option<Shot>) -> Option<(&'static str, i32, i32)> {
        let Shot { at, duration, image } = shot?;
        let middle = image.pixels()[image.pixels().len() / 2 + image.width() / 2];
        let colour = match [middle.r(), middle.g(), middle.b()].map(|part| part > 128) {
            [true, false, false] => "red",
            [false, true, false] => "lime",
            [false, false, true] => "blue",
            _ => "none of them",
        };
        Some((colour, (at * 10.0).round() as i32, (duration * 10.0).round() as i32))
    }

    /// Long enough for mpv to be done with whatever it was asked, though nobody takes its frames.
    const AWAY: Duration = Duration::from_millis(700);

    #[test]
    fn a_clip_never_gets_the_picture_of_the_one_before() {
        let Some(clips) = Clips::new("clips") else { return };
        let [red, lime, blue] = [["red"; 4].as_slice(), &["lime"; 5], &["blue"; 6]].map(|colours| clips.make(colours));
        let broken = clips.folder.join("broken.mp4");
        std::fs::write(&broken, "nothing of the kind").unwrap();
        let ask = |path: &Path| Question { path: path.to_path_buf(), at: 3.0, fit: [160, 320], exact: false };
        let (is_red, is_lime, is_blue) = (Some(("red", 0, 40)), Some(("lime", 0, 50)), Some(("blue", 0, 60)));
        let mut camera = Camera::new().unwrap();
        let began = Instant::now();
        assert_eq!(told(camera.shoot(&ask(&red), false, false)), is_red);
        let usual = began.elapsed();

        // the PC is so busy that nobody takes the next one's frame in time
        let mut answer = camera.ask(&ask(&lime), false, false);
        while answer.end.is_none() {
            if camera.attend(&mut answer) == ffi::EVENT_FILE_LOADED {
                thread::sleep(AWAY);
            }
        }
        assert_eq!(answer.end, Some(End::There));
        assert_eq!(told(camera.picture(&ask(&lime))), is_lime, "after an absence");
        assert_eq!(told(camera.shoot(&ask(&blue), false, false)), is_blue);

        // given up on, or let go of, with all that mpv says about it still to come
        for (before, close) in [(&red, true), (&red, false), (&broken, true)] {
            camera.ask(&ask(before), false, false);
            thread::sleep(AWAY);
            if close {
                camera.close_file();
            }
            assert_eq!(told(camera.shoot(&ask(&lime), false, false)), is_lime, "after {before:?}, closed: {close}");
            assert_eq!(told(camera.shoot(&ask(&blue), false, false)), is_blue);
        }
        assert_eq!((told(camera.shoot(&ask(&broken), false, false)), camera.late), (None, false));
        // and one that opens, but has nothing to show from there to its end: mpv finds no keyframe in it that late
        let over = clips.write(&["-i", lime.to_str().unwrap(), "-c", "copy"], "over.ts");
        for exact in [false, true] {
            assert_eq!(told(camera.shoot(&ask(&red), false, false)), is_red);
            assert_eq!((told(camera.shoot(&ask(&over), exact, false)), camera.late), (None, false), "exact: {exact}");
        }
        assert_eq!(told(camera.shoot(&Question { at: 0.0, ..ask(&over) }, false, false)), is_lime);

        // given up on at any moment, from the very first to the one where it is there after all
        for part in 0..40 {
            camera.patience = usual * part / 20;
            let first = told(camera.shoot(&ask(&red), false, false));
            assert!(first == is_red || first.is_none() && camera.late, "{first:?}");
            camera.patience = PATIENCE;
            assert_eq!(told(camera.shoot(&ask(&lime), false, false)), is_lime, "after {part}/20 of the time");
        }
    }

    #[test]
    fn a_clip_filmed_upright_is_shown_upright() {
        let numbered = |size: [usize; 2]| ColorImage::new(size, (0..size[0] * size[1]).map(|i| Color32::from_gray(i as u8)).collect());
        let told = |image: ColorImage| (image.resolution(), image.pixels().iter().map(|pixel| pixel.r()).collect::<Vec<_>>());
        for (quarters, size, pixels) in [(0, [3, 2], [0, 1, 2, 3, 4, 5]), (1, [2, 3], [3, 0, 4, 1, 5, 2]), (2, [3, 2], [5, 4, 3, 2, 1, 0]), (3, [2, 3], [2, 5, 1, 4, 0, 3])] {
            assert_eq!(told(turned(numbered([3, 2]), quarters)), (size, pixels.to_vec()), "{quarters}");
        }
        let Some(clips) = Clips::new("upright") else { return };
        let halves = "color=red:s=640x720:r=30:d=1[left];color=lime:s=640x720:r=30:d=1[right];[left][right]hstack";
        let clip = clips.write(&["-f", "lavfi", "-i", halves, "-c:v", "libx264", "-preset", "ultrafast", "-pix_fmt", "yuv420p"], "lying.mp4");
        let mut camera = Camera::new().unwrap();
        // ffmpeg turns them the other way round; whether the first and the last pixel are red
        for (back, size, red) in [("0", [160, 90], [true, false]), ("90", [160, 284], [false, true]), ("180", [160, 90], [false, true]), ("270", [160, 284], [true, false])] {
            let file = clips.write(&["-display_rotation", back, "-i", clip.to_str().unwrap(), "-c", "copy"], &format!("{back}.mp4"));
            let Shot { image, .. } = camera.shoot(&Question { path: file, at: 0.0, fit: [160, 320], exact: false }, false, false).unwrap();
            let ends = [image.pixels()[0], image.pixels()[image.pixels().len() - 1]];
            assert_eq!((image.resolution(), ends.map(|pixel| pixel.r() > pixel.g())), (size, red), "{back}");
        }
    }

    #[test]
    fn a_moment_never_gets_the_picture_of_another() {
        let Some(clips) = Clips::new("moments") else { return };
        let clip = clips.make(&["red", "lime", "blue"]);
        let ask = |at| Question { path: clip.clone(), at, fit: [160, 90], exact: true };
        let (is_red, is_lime, is_blue) = (Some(("red", 5, 30)), Some(("lime", 15, 30)), Some(("blue", 25, 30)));
        let mut camera = Camera::new().unwrap();
        assert_eq!(told(camera.shoot(&ask(0.5), true, true)), is_red);
        let began = Instant::now();
        assert_eq!(told(camera.shoot(&ask(2.5), true, true)), is_blue);
        let usual = began.elapsed();
        // the PC is so busy that nobody takes its frame in time
        let mut answer = camera.ask(&ask(1.5), true, true);
        while answer.end.is_none() {
            if camera.attend(&mut answer) == ffi::EVENT_SEEK {
                thread::sleep(AWAY);
            }
        }
        assert_eq!(told(camera.picture(&ask(1.5))), is_lime, "after an absence");
        // nobody listens to where the first jump gets to, either
        camera.ask(&ask(1.5), true, true);
        thread::sleep(AWAY);
        assert_eq!(told(camera.shoot(&ask(0.5), true, true)), is_red);
        // the next one overtakes it
        camera.ask(&ask(2.5), true, true);
        assert_eq!(told(camera.shoot(&ask(1.5), true, true)), is_lime);
        // given up on at any moment, and let go of now and then
        for part in 0..40 {
            camera.patience = usual * part / 20;
            let first = told(camera.shoot(&ask(2.5), true, true));
            assert!(first == is_blue || first.is_none() && camera.late, "{first:?}");
            camera.patience = PATIENCE;
            if part % 4 == 0 {
                camera.close_file();
            }
            assert_eq!(told(camera.shoot(&ask(0.5), true, true)), is_red, "after {part}/20 of the time");
            assert_eq!(told(camera.shoot(&ask(1.5), true, true)), is_lime);
        }
    }
}
