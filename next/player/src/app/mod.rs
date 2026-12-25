//! The player itself: the open clip, what the person at the screen is doing with it, and what one frame of the window is
//! made of. What only draws or only decides has a module of its own; here it is put together.

mod browse;
mod clips;
mod dialogs;
mod files;
mod head;
mod jobs;
mod keys;
mod menu;
mod picked;
mod pull;
#[cfg(feature = "robot")]
mod robot;
mod shelf;
mod skim;
mod sound;
mod start;
mod window;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use eframe::egui::{self, Context, CursorIcon, Id, PointerButton, Pos2, Rect, Response, Ui, UiBuilder, Vec2, ViewportCommand};
use recoder::{Canceller, Keyframes, Reel, Tools};

use crate::chosen::{same_file, Before, Shown};
use crate::chrome::{self, Layout, Marks, Press};
use crate::cinema::Cinema;
use crate::clock::{clock, Day, Detail};
use crate::folder::{in_bin, Folder, Sort};
use crate::input::{self, Clicks, Does};
use crate::later::Later;
use crate::library::Library;
use crate::mpv::{self, Kind, Mpv, Started};
use crate::native::{self, Native};
use crate::peek::{For, Peek};
use crate::pick::Picker;
use crate::reel::{self, Preview};
use crate::scan::Scan;
use crate::scene::{Scene, Wants};
use crate::settings::{self, Settings};
use crate::shell::{self, Trashed};
use crate::timeline::{self, Timeline};
use crate::told::{by_file, Caption};
use crate::transport::{Now, Transport};
use crate::trim::Trim;
use crate::update::Updates;
use crate::wake::{Reasons, Up, Wake};
use crate::watched::{self, Watched};
use crate::work::{file_name, Encoders};
use crate::{folder, instance, motion, panels, theme, upload};

pub use sound::Hearing;
pub use window::go_first;

pub const NAME: &str = "MVP";

/// Seconds the controls take to come and to go.
const COME: f32 = 0.12;
const GO: f32 = 0.24;
/// How far one notch of the wheel moves a page, in points.
const NOTCH: f32 = 100.0;
/// The loudness is read this long after the first picture, so that it doesn't slow down the start.
const SCAN_AFTER: Duration = Duration::from_millis(300);
/// And the small pictures of a short clip are made after this long, which nobody who flips through a folder waits for.
const PREVIEW_AFTER: Duration = Duration::from_millis(600);

/// The window comes up with the first picture in it, unless that takes longer than this.
const FIRST_PICTURE: Duration = Duration::from_millis(250);

/// What `main` has set going before there is a window.
pub struct Begun {
    pub file: Option<PathBuf>,
    /// where in the file it goes on
    pub at: f64,
    pub listener: Option<instance::Listener>,
    pub settings: Settings,
    pub watched: Watched,
    /// mpv, with `file` already on its way
    pub mpv: JoinHandle<Result<Started, String>>,
    pub hearing: Hearing,
    pub tools: JoinHandle<Tools>,
}

#[cfg(target_os = "macos")]
impl Begun {
    /// Finder tells of the file once the program runs, which is still before there is a window. Whether it has: mpv doesn't know of it yet.
    fn with_first_file(mut self) -> (Begun, bool) {
        let file = if self.file.is_none() { instance::first_file() } else { None };
        let came = file.is_some();
        if let Some(file) = file {
            self.at = self.watched.place_in(&file);
            self.file = Some(file);
        }
        (self, came)
    }
}

/// The open clip, and what is being found out about it. Replaced as a whole when another one opens, so that no late
/// answer can end up with the wrong clip.
struct Clip {
    path: PathBuf,
    /// it lies in the bin, where its file is called something else
    trashed: Option<Trashed>,
    name: String,
    /// what is said of it in the title strip, for a clip whose folder hasn't been read yet
    said: Later<Caption>,
    /// stops whatever is reading its file
    reading: Canceller,
    /// added by hand
    subtitles: Option<PathBuf>,
    /// that was just now, and nobody knows yet whether they can be read: which ones there were before, and what was chosen
    added: Option<(Option<PathBuf>, Before)>,
    /// what mpv calls the file with them that it was given last
    adding: u64,
    asked: Instant,
    /// its first picture is up since then
    shown: Option<Instant>,
    keyframes: Later<Keyframes>,
    /// what the dialogs want to know about it
    facts: Later<Result<panels::Facts, String>>,
    scan: Option<Scan>,
    /// for the pointer on the timeline
    preview: Option<Preview>,
    /// the audio tracks that are heard, by mpv's numbers; empty until it has opened
    heard: Vec<i64>,
    /// its audio tracks are parts of one recording
    recorded: bool,
    /// what is heard was chosen by hand
    picked: bool,
}

impl Clip {
    fn new(path: &Path, trashed: Option<Trashed>) -> Clip {
        Clip {
            path: path.to_path_buf(),
            name: folder::name(trashed.as_ref().map_or(path, |trashed| &trashed.file)),
            trashed,
            said: Later::default(),
            reading: Canceller::default(),
            subtitles: None,
            added: None,
            adding: 0,
            asked: Instant::now(),
            shown: None,
            keyframes: Later::default(),
            facts: Later::default(),
            scan: None,
            preview: None,
            heard: Vec::new(),
            recorded: false,
            picked: false,
        }
    }

    /// The file as people know it, which is where it was before somebody deleted it.
    fn known(&self) -> &Path {
        self.trashed.as_ref().map_or(&self.path, |trashed| &trashed.file)
    }

    /// Its file is about to be moved or replaced, which it can't be while an ffmpeg or ffprobe has it open.
    fn let_go(&mut self) {
        self.reading.cancel();
        self.reading = Canceller::default();
        (self.keyframes, self.facts, self.scan, self.preview) = (Later::default(), Later::default(), None, None);
    }
}

impl Drop for Clip {
    fn drop(&mut self) {
        self.reading.cancel();
    }
}

/// The window and the pointer in this frame.
#[derive(Clone, Copy)]
struct Facts {
    now: f64,
    window: Rect,
    pointer: Option<Pos2>,
    down: bool,
    /// since the last click on anything, one of this very frame left out: it may belong to a press of this frame
    since_click: f64,
    fullscreen: bool,
    maximised: bool,
    /// it is the window in use
    active: bool,
    /// A menu or a list was open when this frame began. The keys are its own then, and so is the click that closes it.
    menu: bool,
}

pub struct Player {
    native: &'static Native,
    transport: Transport,
    scene: Arc<Scene>,
    /// the small player in some of the dialogs, the audio tracks heard there, and the clip that rests meanwhile
    cinema: Cinema,
    places: sound::Places,
    halted: Option<PathBuf>,
    peek: Peek,
    folder: Folder,
    /// whether there is a clip before this one and one after it, and how often the folder had changed when that was seen
    beside: (u64, PathBuf, [bool; 2]),
    timeline: Timeline,
    /// the pointer is on the timeline or about to be
    near_timeline: bool,
    /// the volume is up without the row
    alone: bool,
    wake: Wake,
    /// when anything was last clicked, before this frame
    clicked: f64,
    /// clicks on the picture, and on the title strip
    clicks: Clicks,
    strip: Clicks,
    place: window::Place,

    clip: Option<Clip>,
    /// why it can't be played
    error: Option<String>,
    trim: Option<Trim>,
    /// the stretch as it was before each change by hand, for Ctrl+Z
    past: Vec<Trim>,
    /// the marks were too close together: said until then
    too_short: f64,
    /// how far playback has got since marking began
    reached: f64,
    /// Ctrl+C is still held: once is enough
    copying: bool,
    /// the stretch mpv is told to repeat, and the lap it is in
    looping: Option<(f64, f64, f64)>,
    /// a marker has just been set: if the playhead is outside the stretch, the loop starts at its beginning
    marked: bool,
    /// an arrow key is held
    glide: Option<keys::Glide>,

    hearing: Hearing,
    tools: Later<Tools>,
    encoders: Encoders,
    settings: Settings,
    saved: Settings,
    changed: Option<Instant>,

    panel: Option<dialogs::Panel>,
    /// which dialog came in last, and when
    came: Option<(&'static str, f64)>,
    /// until when Settings shows how large the menu gets
    sampled: f64,
    /// until when the start screen is shown undimmed behind the settings, because its size, light or a colour is being changed there
    sized: f64,
    /// the keyboard's ring is around something
    ringed: bool,
    /// where the menu was asked for, and whether by a key
    menu_at: (Pos2, bool),
    /// how far it has been pulled away from the middle
    moved: Vec2,
    /// where it was a frame ago
    sheet: Option<Rect>,
    other: dialogs::Other,
    others: dialogs::Others,
    /// the window may close although something is still running
    leaving: bool,
    /// see `go_first`, which `main` has already asked for
    first: bool,
    /// it was the window in use a frame ago
    active: bool,
    jobs: jobs::Jobs,
    last_cut: Option<jobs::LastCut>,
    /// what has been added to be merged
    pieces: Vec<panels::Piece>,
    /// the clip is closed for as long as its file is being replaced
    stopped: Option<jobs::Stopped>,
    toast: Option<jobs::Toast>,
    pill: Option<jobs::Pill>,
    start: start::Start,
    clips: clips::Clips,
    about: menu::About,
    /// another window is in use
    away: bool,
    /// Windows' own dialog for a file or a folder
    picker: Picker<files::Purpose>,
    /// what other threads are finding out or doing
    asked: Vec<files::Asked>,
    /// what was recycled, moved, renamed and replaced since the start, for Ctrl+Z
    deeds: files::Deeds,
    library: Library,
    watched: Watched,
    /// the clip that is being opened goes on where it was left
    resumed: bool,
    /// the clips that are selected in the list that is shown
    picked: picked::Picked,
    /// clips that are being pulled off a list, and where they are in this frame
    pull: Option<pull::Pull>,
    over: Option<pull::Over>,
    /// the folder they are over, and whether they are let go of in this frame after they had left the window
    drop_on: Option<PathBuf>,
    landed: bool,
    /// the open clip is being renamed in the title
    naming: Option<chrome::Naming>,
    /// when the name in the title was last clicked
    named: f64,
    /// Ctrl and an arrow: which way, and when
    jumped: Option<(bool, f64)>,
    /// Ctrl+Z was pressed so many times before the last one was done, or the button of one of them, which is known by when that was
    /// asked for
    undo_next: Vec<Option<Instant>>,
    /// the file held over the window, and what dropping it would do
    held: Option<(Vec<PathBuf>, files::Dropped)>,
    /// clips uploaded from here, oldest first
    shared: Vec<upload::Shared>,
    /// the last change to that list couldn't be written
    uploads_unsaved: bool,
    /// keep the window above others
    on_top: bool,
    /// the window has yet to be shown
    fresh: bool,
    /// mpv's renderer has yet to be made, which can wait until the window is up when there is nothing to play
    bare: bool,

    /// files from later launches; None when one was started without a file
    launches: Receiver<Option<PathBuf>>,
    closing: Arc<AtomicBool>,
    updates: Updates,
    /// the player to start once this one has closed
    next: Option<PathBuf>,
    title: String,
    #[cfg(feature = "robot")]
    robot: Option<robot::Robot>,
}

impl Player {
    pub fn new(cc: &eframe::CreationContext<'_>, begun: Begun) -> Result<Player, String> {
        let ctx = &cc.egui_ctx;
        #[cfg(target_os = "macos")]
        let (begun, came_late) = begun.with_first_file();
        theme::install(ctx);
        ctx.options_mut(|o| {
            // egui's own: Ctrl+Q would close the player, Ctrl and + would blow up its controls
            o.zoom_with_keyboard = false;
            o.quit_shortcuts.clear();
        });
        let started = begun.mpv.join().map_err(|_| "Mpv Stopped While Starting".to_owned())??;
        let mpv = Mpv::new(started, ctx);
        #[cfg(target_os = "macos")]
        if let Some(file) = begun.file.as_ref().filter(|_| came_late) {
            mpv.load(file, begun.at, begun.settings.loop_playback && begun.hearing.added_to(file).is_none());
        }
        let native = Native::attach(native::handle(cc), ctx);
        mpv::set_screen(cc);
        let bare = begun.file.is_none();
        if !bare {
            mpv.attach()?;
        }
        let place = native::Place::parse(&begun.settings.window);
        // one under test stays where it was put, and never comes up in the middle of the main screen
        if !cfg!(feature = "robot") || (place.is_some() && std::env::var_os("MVP_PLACE").is_none()) {
            let clip = if bare { None } else { mpv.first_size() };
            native.open(place, clip.map(|[w, h]| (w.round() as u32, h.round() as u32)));
        }
        mpv.set_look(&begun.settings.subtitles);
        let scene = Scene::new(mpv.renderer());
        let drawn = Arc::clone(&scene);
        let mut tools = Later::default();
        tools.ask(ctx, move || begun.tools.join().unwrap_or_else(|_| recoder::find_tools()));
        let (launched, launches) = mpsc::channel();
        let closing = Arc::new(AtomicBool::new(false));
        if let Some(listener) = begun.listener {
            let (ctx, closing) = (ctx.clone(), Arc::clone(&closing));
            listener.listen(native::handle(cc), move |file| {
                let taken = !closing.load(Ordering::Acquire) && launched.send(file).is_ok();
                ctx.request_repaint();
                taken
            });
        }
        let mut player = Player {
            native,
            transport: Transport::new(mpv, move || drawn.redraw()),
            scene,
            cinema: Cinema::default(),
            places: sound::Places::default(),
            halted: None,
            peek: Peek::new(ctx),
            folder: Folder::default(),
            beside: Default::default(),
            timeline: Timeline::default(),
            near_timeline: false,
            alone: false,
            wake: Wake::default(),
            clicked: f64::NEG_INFINITY,
            clicks: Clicks::default(),
            strip: Clicks::default(),
            place: window::Place::default(),
            clip: None,
            error: None,
            trim: None,
            past: Vec::new(),
            too_short: 0.0,
            reached: 0.0,
            copying: false,
            looping: None,
            marked: false,
            glide: None,
            hearing: begun.hearing,
            tools,
            encoders: Encoders::default(),
            saved: begun.settings.clone(),
            settings: begun.settings,
            changed: None,
            panel: None,
            came: None,
            sampled: 0.0,
            sized: 0.0,
            ringed: false,
            menu_at: (Pos2::ZERO, false),
            moved: Vec2::ZERO,
            sheet: None,
            other: dialogs::Other::default(),
            others: dialogs::Others::default(),
            leaving: false,
            first: true,
            active: true,
            jobs: jobs::Jobs::default(),
            last_cut: None,
            pieces: Vec::new(),
            stopped: None,
            toast: None,
            pill: None,
            start: start::Start::default(),
            clips: clips::Clips::default(),
            about: menu::About::default(),
            away: false,
            picker: Picker::default(),
            asked: Vec::new(),
            deeds: files::Deeds::new(),
            library: Library::load(),
            watched: begun.watched,
            resumed: false,
            picked: picked::Picked::default(),
            pull: None,
            over: None,
            drop_on: None,
            landed: false,
            naming: None,
            named: f64::NEG_INFINITY,
            jumped: None,
            undo_next: Vec::new(),
            held: None,
            shared: settings::load_uploads(),
            uploads_unsaved: false,
            on_top: false,
            fresh: true,
            bare,
            launches,
            closing,
            updates: Updates::default(),
            next: None,
            title: NAME.into(),
            #[cfg(feature = "robot")]
            robot: robot::Robot::from_environment(),
        };
        if let Some(file) = begun.file {
            player.take_up(ctx, &file);
            player.transport.expect(begun.at);
            player.resumed = begun.at > 0.0;
        }
        Ok(player)
    }

    /// Play a file.
    fn open(&mut self, ctx: &Context, path: &Path) {
        self.pick_up(ctx, path, true);
    }

    /// From where it was left when it was last open, or else from its beginning.
    fn pick_up(&mut self, ctx: &Context, path: &Path, play: bool) {
        self.keep_place();
        let at = self.watched.place_in(path);
        self.load(ctx, path, at, play);
        self.resumed = at > 0.0;
    }

    /// The open clip is left, or may be.
    fn keep_place(&mut self) {
        if let Some((clip, at)) = self.clip.as_ref().zip(self.place_now()) {
            self.watched.leave(&clip.path, at);
        }
        self.watched.save();
    }

    /// Once a frame: the place is written down while it plays, too.
    fn follow_place(&mut self, ctx: &Context) {
        let Some((clip, at)) = self.clip.as_ref().zip(self.place_now()) else { return };
        if let Some(wait) = self.watched.follow(&clip.path, at) {
            ctx.request_repaint_after(wait);
        }
    }

    /// Where the open clip would go on the next time. Unknown until its first picture is up: mpv is still on its way there.
    fn place_now(&self) -> Option<f64> {
        let now = self.transport.now();
        // the player that takes over goes on from here, whatever is open
        let now = Now { paused: now.paused || self.next.is_some(), ..now };
        (now.loaded && !self.transport.is_opening()).then(|| watched::place(&now))
    }

    fn load(&mut self, ctx: &Context, path: &Path, start: f64, play: bool) {
        self.take_up(ctx, path);
        // Windows' volume mixer says it as mpv does, which for a clip in the bin would be the name it has there
        let trashed = self.clip.as_ref().and_then(|clip| clip.trashed.as_ref());
        self.transport.mpv.set("force-media-title", &trashed.map_or(String::new(), |trashed| file_name(&trashed.file)));
        // subtitles from a file of their own would show in the first lap only
        self.transport.open(path, start, play, self.settings.loop_playback && self.hearing.added_to(path).is_none());
    }

    /// From here on it is about this file, and no longer about the one before.
    fn take_up(&mut self, ctx: &Context, path: &Path) {
        // the page has read all the notes; one from anywhere else has to be asked for
        let trashed = in_bin(path).then(|| self.trashed(path).cloned().or_else(|| shell::find(path))).flatten();
        // on the page it is spelled one way, whoever has handed it over
        let known = trashed.as_ref().map(|trashed| trashed.data().to_path_buf());
        let path = known.as_deref().unwrap_or(path);
        self.keep_place();
        self.resumed = false;
        self.error = None;
        self.stay_away();
        self.trim = None;
        self.naming = None;
        if self.clip.is_none() {
            // it was chosen on the start screen, which is where Back leads to again
            self.start.cursor = Some(path.to_path_buf());
            self.picked.clear();
        }
        self.past.clear();
        self.timeline.reset();
        self.peek.stop_hover();
        self.peek.row(For::Film, [], [0, 0]);
        self.peek.row(For::Folders, [], [0, 0]);
        if !self.clips.is_open() {
            self.peek.row(For::Clips, [], [0, 0]);
        }
        self.start.rest();
        self.clip = Some(Clip::new(path, trashed));
        self.folder.read(ctx, path);
        if let Some(folder) = path.parent().filter(|p| !p.as_os_str().is_empty() && !in_bin(p)) {
            self.settings.last_folder = folder.to_string_lossy().into_owned();
        }
    }

    /// Open the same clip again at the same place: Loop decides how it is queued in mpv.
    fn reopen(&mut self) {
        let Some(path) = self.clip.as_ref().filter(|_| self.transport.now().loaded).map(|c| c.path.clone()) else { return };
        let now = self.transport.now();
        let at = if now.ended { 0.0 } else { now.position };
        self.open_again();
        // subtitles added by hand would show in the first lap only
        let looped = self.settings.loop_playback && self.clip.as_ref().is_some_and(|c| c.subtitles.is_none());
        self.transport.open(&path, at, !now.paused || now.ended, looped);
        self.transport.mpv.set_speed(now.speed);
    }

    /// The clip is about to be opened once more: it goes on sounding the same, and is asked for from now on.
    fn open_again(&mut self) {
        self.keep_sound();
        if let Some(clip) = &mut self.clip {
            clip.asked = Instant::now();
            (clip.added, clip.adding) = (None, 0);
        }
    }

    /// A clip that was closed for its file to be replaced isn't wanted back.
    fn stay_away(&mut self) {
        if self.stopped.take().is_some() {
            // what was heard of that one was to be heard of it again
            self.hearing.forget();
        }
    }

    /// Nothing is open any more.
    fn close(&mut self) {
        self.keep_place();
        self.stay_away();
        self.error = None;
        self.trim = None;
        self.past.clear();
        self.timeline.reset();
        self.peek.stop_hover();
        self.peek.row(For::Film, [], [0, 0]);
        self.transport.close();
        // the keyboard is at the clip that was open, unless that isn't on the page any more
        let left = |path: &PathBuf| self.folder.is_leaving(path) || (self.start.browse.is_bin() && !in_bin(path));
        let open = self.clip.take().map(|clip| clip.path.clone()).filter(|path| !left(path));
        self.start.cursor = open.or(self.start.cursor.take());
        self.naming = None;
        self.picked.clear();
        self.clips.close();
        self.start.refresh();
    }

    /// The stretch is about to change: Ctrl+Z goes back to it as it is now.
    fn keep_trim(&mut self) {
        self.past.extend(self.trim.filter(|t| t.anchor.is_none()));
    }

    /// Give up the marked stretch.
    fn end_trim(&mut self) {
        self.keep_trim();
        self.trim = None;
    }

    /// Whether there was anything to go back to.
    fn undo_trim(&mut self) -> bool {
        while let Some(trim) = self.past.pop() {
            // a marker was caught and let go again
            if self.trim != Some(trim) {
                self.trim = Some(trim);
                self.marked = true;
                return true;
            }
        }
        false
    }

    /// The same clip is about to be opened again: it is to sound as it does now.
    fn keep_sound(&self) {
        if let Some(clip) = self.clip.as_ref().filter(|c| !c.heard.is_empty()) {
            self.hearing.keep(clip.heard.clone(), self.track_names().len());
        }
    }

    fn current(&self) -> Option<&Path> {
        self.clip.as_ref().filter(|_| self.transport.now().loaded).map(|c| c.path.as_path())
    }

    fn add_subtitles(&mut self, path: &Path) {
        let Some(clip) = &mut self.clip else { return };
        let chosen = self.hearing.added_to(&clip.path);
        let before = self.hearing.add(&clip.path, path);
        let earlier = clip.subtitles.replace(path.to_path_buf());
        // the same once more, with nothing chosen since, and mpv may still be at it: what there was before that counts
        let same = clip.added.take().filter(|_| earlier.as_deref() == Some(path) && chosen.as_deref() == Some(path));
        let mut added = same.or(Some((earlier, before)));
        self.tell("Subtitles Added");
        let now = self.transport.now();
        if self.transport.mpv.looped() {
            self.open_plainly(if now.loaded { now.position } else { self.transport.began() });
        } else if now.loaded {
            self.show_subtitles(true);
        }
        self.clip.iter_mut().for_each(|clip| clip.added = added.take());
    }

    /// The ones added by hand, now or the last time. mpv forgets them whenever the clip is opened again. `anew`: what is in
    /// the file may have changed since it was read.
    fn show_subtitles(&mut self, anew: bool) {
        let Some(clip) = &mut self.clip else { return };
        let seen = self.hearing.added_to(&clip.path);
        if clip.subtitles.is_none() {
            clip.subtitles = self.hearing.to_add(&clip.path, &self.transport.mpv.state().tracks);
        }
        let Some(path) = &clip.subtitles else { return };
        let seen = seen.as_ref() == Some(path);
        // mpv finds those that lie beside the clip by itself
        let of_file = |t: &&mpv::Track| t.kind == Kind::Subtitle && !t.file.is_empty() && same_file(Path::new(&t.file), path);
        let known: Vec<i64> = self.transport.mpv.state().tracks.iter().filter(of_file).map(|t| t.id).collect();
        match known.first() {
            Some(_) if anew => clip.adding = self.transport.mpv.read_subtitles_again(&known, path),
            Some(id) if seen => self.transport.mpv.set("sid", &id.to_string()),
            Some(_) => {}
            None => clip.adding = self.transport.mpv.add_subtitles(path, seen),
        }
    }

    /// There are none in the file: everything is as it would be without it, on screen as well.
    fn no_subtitles(&mut self, number: u64) {
        // an earlier one, or one for another clip, or this one was closed meanwhile: nobody waits for that any more
        let loaded = self.transport.now().loaded;
        let Some(clip) = self.clip.as_mut().filter(|clip| loaded && clip.adding == number) else { return };
        let (earlier, before) = clip.added.take().unzip();
        let Some(file) = std::mem::replace(&mut clip.subtitles, earlier.flatten()) else { return };
        let tracks = self.transport.mpv.state().tracks;
        let seen = tracks.iter().find(|t| t.kind == Kind::Subtitle && t.selected).map(|t| t.id);
        let see = |id: Option<i64>| {
            if id != seen {
                self.transport.mpv.set("sid", &id.map_or("no".into(), |id| id.to_string()));
            }
        };
        match self.hearing.leave_out(&clip.path, &file, before, &tracks) {
            Shown::Off => see(None),
            Shown::Track(id) => see(Some(id)),
            // what mpv chooses by itself as it opens a film: a file beside it before those in it
            Shown::Usual => {
                let first = |is: fn(&mpv::Track) -> bool| tracks.iter().find(|t| t.kind == Kind::Subtitle && is(t)).map(|t| t.id);
                see(seen.or_else(|| first(|t| !t.file.is_empty())).or_else(|| first(|t| t.flags.default)));
            }
            Shown::Add(other) => {
                clip.adding = self.transport.mpv.add_subtitles(&other, true);
                clip.subtitles = Some(other);
            }
        }
        self.regret("Can't Add Subtitles", "Not Readable");
    }

    /// What has happened since the last frame. Also runs while the window is minimised, before every frame otherwise.
    fn listen(&mut self, ctx: &Context) {
        for event in self.transport.listen() {
            match event {
                mpv::Event::Loaded(tracks) => self.loaded(ctx, tracks),
                mpv::Event::NoSubtitles(number) => self.no_subtitles(number),
                mpv::Event::Seeked => {
                    let state = self.transport.mpv.state();
                    let first = self.clip.as_mut().is_some_and(|c| c.shown.replace(c.shown.unwrap_or_else(Instant::now)).is_none());
                    // a recording that broke off: it says how long it is, but there is nothing in it
                    if first && state.ended && !state.pictured {
                        self.transport.close();
                        self.end_trim();
                        self.error = Some("No Readable Video".into());
                    }
                    if std::mem::take(&mut self.resumed) {
                        if state.ended || state.duration > 0.0 && self.transport.began() > state.duration - 0.1 {
                            // it is a shorter clip under the same name by now
                            self.transport.seek(0.0);
                        } else {
                            self.say(format!("From {}", clock(self.transport.began(), Detail::Seconds)), ctx.input(|i| i.time));
                        }
                    }
                }
                // what mpv can't queue as laps, it may still play
                mpv::Event::Failed(_) if self.transport.mpv.looped() => self.open_plainly(self.transport.began()),
                mpv::Event::Failed(why) => {
                    self.error = Some(why);
                    self.end_trim();
                }
            }
        }
        self.folder.go_by_name(self.settings.sort == Sort::Name);
        self.folder.poll();
        self.tools.poll();
        self.answers(ctx);
        if let Some(file) = self.launches.try_iter().flatten().last() {
            (self.panel, self.next) = (None, None);
            self.take_in(ctx, file);
        }
        self.work(ctx);
        self.look_into(ctx);
        for picture in self.peek.arrived().collect::<Vec<_>>() {
            if picture.what == For::Clips && self.clips.is_open() {
                self.clips.take(ctx, picture);
            } else if matches!(picture.what, For::Clips | For::Folders) || self.clip.is_none() {
                self.start.take(ctx, picture);
            } else if self.clip.as_ref().is_some_and(|c| c.path == picture.path) {
                self.timeline.take(ctx, picture);
            }
        }
    }

    fn loaded(&mut self, ctx: &Context, tracks: Vec<i64>) {
        let state = self.transport.mpv.state();
        // the length of such a file is unknown, and a lap of it one second
        if self.transport.mpv.looped() && (state.duration - 1.0).abs() < 1e-6 {
            return self.open_plainly(self.transport.began());
        }
        // one that failed before it may only just have said so
        self.error = None;
        // what can't be queued as laps starts over by mpv's own means, after a moment
        let again = self.settings.loop_playback && !self.transport.mpv.looped();
        self.transport.mpv.set("loop-file", if again { "inf" } else { "no" });
        self.heard(tracks);
        self.show_subtitles(false);
        if let Some(clip) = &self.clip {
            self.watched.note(&clip.path, SystemTime::now());
        }
        ctx.request_repaint();
    }

    /// Not as laps, whatever Loop says.
    fn open_plainly(&mut self, at: f64) {
        let Some(path) = self.clip.as_ref().map(|c| c.path.clone()) else { return };
        let now = self.transport.now();
        self.open_again();
        self.transport.open(&path, at, !now.paused, false);
        self.transport.mpv.set_speed(now.speed);
    }

    /// Find out about the clip what is going to be needed, each thing once and on a thread of its own.
    fn look_into(&mut self, ctx: &Context) {
        self.hear_other();
        let (Some(clip), Some(tools)) = (&mut self.clip, self.tools.get()) else { return };
        clip.keyframes.poll();
        clip.facts.poll();
        let now = self.transport.now();
        if !now.loaded {
            return;
        }
        let mut previewed = self.near_timeline && now.duration <= Reel::LONGEST;
        if let Some(shown) = clip.shown.filter(|_| clip.preview.is_none() && now.duration <= reel::SHORT) {
            match PREVIEW_AFTER.checked_sub(shown.elapsed()) {
                Some(wait) => ctx.request_repaint_after(wait),
                None => previewed = true,
            }
        }
        if self.trim.is_some() || previewed {
            let (tools, path, cancel) = (tools.clone(), clip.path.clone(), clip.reading.clone());
            clip.keyframes.ask(ctx, move || recoder::keyframes(&tools, &path, &cancel));
        }
        // A recording that broke off doesn't say how long it is, and mpv only tells how far it has read. Most are Matroska
        let settled = clip.shown.is_some_and(|at| at.elapsed() >= SCAN_AFTER);
        let doubtful = self.transport.mpv.state().unsure || (settled && folder::is_matroska(&clip.path));
        if self.trim.is_some() || self.panel.is_some() || previewed || doubtful || egui::Popup::is_any_open(ctx) {
            let (tools, path, cancel) = (tools.clone(), clip.path.clone(), clip.reading.clone());
            clip.facts.ask(ctx, move || panels::Facts::read(&tools, &path, &cancel));
        }
        if let Some(Ok(facts)) = clip.facts.get().filter(|_| doubtful) {
            // ffprobe has read all of it by then
            if facts.length() > now.duration + 1.0 {
                // an older mpv makes its laps as long as what it has read of it at first
                if self.transport.mpv.looped() {
                    return self.open_plainly(self.transport.began());
                }
                self.transport.mpv.set_length(facts.length());
                // so far only the sound of what was known of it has been read
                clip.scan = None;
                return ctx.request_repaint();
            }
        }
        if let (None, true, Some(Ok(facts)), Some(keyframes)) = (&clip.preview, previewed && now.duration > 0.0, clip.facts.get(), clip.keyframes.get()) {
            clip.preview = Some(Preview::new(ctx, tools, facts.info(), Some(keyframes), now.duration, Reel::SMALL, 0.0));
        }
        match (&mut clip.scan, clip.shown) {
            (Some(scan), _) => {
                if scan.poll() {
                    self.sound_is_known();
                    self.timeline.rise(ctx);
                }
            }
            // without the ridge only for what it tells about a recording's tracks
            (None, Some(shown)) if self.settings.spectrograph || clip.recorded => {
                if let Some(wait) = SCAN_AFTER.checked_sub(shown.elapsed()) {
                    ctx.request_repaint_after(wait);
                } else if now.duration > 0.0 {
                    let (tools, path) = (tools.clone(), clip.path.clone());
                    let scan = Scan::new(ctx, &tools, &path, self.places_to_scan(), now.duration);
                    if let Some(clip) = &mut self.clip {
                        clip.scan = Some(scan);
                    }
                }
            }
            (None, _) => {}
        }
    }

    /// Where a cut would really start, when that isn't the start marker: a lossless one starts at the keyframe before.
    fn lead_in(&self) -> Option<f64> {
        let trim = self.trim?;
        let keyframes = self.clip.as_ref()?.keyframes.get()?;
        if keyframes.times.is_empty() || (self.settings.exact_cut && keyframes.exact_possible()) {
            return None;
        }
        Some(keyframes.lossless_start(trim.start)).filter(|at| *at < trim.start - 0.01)
    }

    /// Where a mark goes: at the playhead. A looped clip that has started over by itself since marking began was marked up
    /// to its end, not back to its beginning.
    fn mark_at(&mut self, now: &Now) -> f64 {
        let marking = self.trim.is_some_and(|t| t.anchor.is_some());
        if !marking || !self.transport.is_settled() {
            // moved by hand
            self.reached = now.position;
        }
        self.reached = self.reached.max(now.position);
        if now.position < self.reached - 0.3 { now.duration } else { now.position }
    }

    /// Loop while trimming repeats just the stretch, except while something is held, when mpv would jump back under it.
    fn loop_stretch(&mut self, held: bool) {
        let state = self.transport.mpv.state();
        let stretch = self.trim.filter(|t| t.anchor.is_none() && self.settings.loop_playback && !held);
        let want = stretch.map(|t| {
            // Stay in the lap it was set in while the playhead is still about there: a stretch up to the very end
            // touches the next lap for a moment before mpv jumps back.
            let lap = self.looping.filter(|(a, b, _)| (*a, *b) == (t.start, t.end)).map(|(.., lap)| lap);
            let lap = lap.filter(|lap| (*lap..lap + t.end + 0.25).contains(&(state.lap + state.position)));
            (t.start, t.end, lap.unwrap_or(state.lap))
        });
        if want != self.looping {
            let (a, b) = want.map_or(("no".into(), "no".into()), |(a, b, lap)| (format!("{:.3}", lap + a), format!("{:.3}", lap + b)));
            self.transport.mpv.set("ab-loop-a", &a);
            self.transport.mpv.set("ab-loop-b", &b);
            self.looping = want;
        }
        // mpv only turns back at the end of a stretch it was in
        let now = self.transport.now();
        if let Some((a, b, _)) = self.looping.filter(|_| self.marked && !now.paused && !self.transport.is_opening()) {
            self.marked = false;
            if !(a..b - 0.05).contains(&now.position) {
                self.transport.seek(a);
            }
        }
    }

    fn toggle_loop(&mut self) {
        self.settings.loop_playback = !self.settings.loop_playback;
        self.marked = true;
        self.reopen();
    }

    fn facts(&self, ctx: &Context, window: Rect) -> Facts {
        ctx.input(|i| Facts {
            now: i.time,
            window,
            pointer: i.pointer.hover_pos(),
            down: i.pointer.any_down(),
            since_click: i.time - self.clicked,
            fullscreen: i.viewport().fullscreen.unwrap_or(false),
            maximised: i.viewport().maximized.unwrap_or(false),
            active: i.focused,
            menu: false,
        })
    }

    /// The left button on the picture. A click pauses, and starts again; the second press of a double-click goes
    /// fullscreen, and playback doesn't notice.
    fn click_picture(&mut self, ctx: &Context, picture: &Response, f: &Facts) {
        let (pressed, at) = ctx.input(|i| (i.pointer.primary_pressed(), i.pointer.interact_pos()));
        let Some(at) = at else { return };
        if pressed {
            // a quick one is over again by the time it is seen
            let ours = (picture.is_pointer_button_down_on() || picture.clicked()) && !f.menu && self.naming.is_none() && !self.place.is_busy();
            let double = input::double_click(self.native.preferences().double_click);
            if self.clicks.press(f.now, at, ours, f.since_click, double) == Does::Double {
                self.transport.unclick();
                self.toggle_fullscreen(ctx, f);
            }
        }
        // beside the list of clips a click only closes that
        if picture.clicked() && !self.clips.close() && self.clicks.click(f.now, at) == Does::Click {
            self.transport.click(f.now);
        }
    }

    /// Something in the controls was pressed.
    fn press(&mut self, ctx: &Context, press: Press, now: &Now, f: &Facts) {
        match press {
            Press::PlayPause => self.transport.play_pause(),
            Press::Mute => self.transport.toggle_mute(),
            Press::Volume(to) => {
                self.transport.set_volume(to);
                if now.muted {
                    self.transport.toggle_mute();
                }
                self.wake.show_volume(f.now);
            }
            Press::NormalSpeed => self.transport.mpv.set_speed(1.0),
            Press::Fullscreen => self.toggle_fullscreen(ctx, f),
            Press::Minimise => ctx.send_viewport_cmd(ViewportCommand::Minimized(true)),
            Press::Maximise => self.toggle_maximised(ctx, f),
            Press::Close => ctx.send_viewport_cmd(ViewportCommand::Close),
            Press::SetStart => self.mark_start(now, f.now),
            Press::SetEnd => self.mark_end(now, f.now),
            Press::Cancel => {
                if !self.jobs.cancel_cut() {
                    self.end_trim();
                }
            }
            Press::Export => self.export(ctx, now, f.now),
            Press::Copy => self.cut_and_copy(ctx, now, f.now),
            Press::Cut => self.cut(ctx, now, f.now),
            Press::Back => self.close(),
            Press::Clips => {
                self.clips.toggle();
                self.picked.clear();
                let double = input::double_click(self.native.preferences().double_click);
                if f.now - std::mem::replace(&mut self.named, f.now) < double {
                    // the first click has opened the list, and this one has closed it again
                    self.named = f64::NEG_INFINITY;
                    self.start_naming();
                }
            }
        }
    }

    /// The timeline, the controls and the title over the picture. Returns whether something in them is held.
    fn controls(&mut self, ui: &mut Ui, f: &Facts, up: Up, alphas: [f32; 3]) -> bool {
        let ctx = ui.ctx().clone();
        let [_, row, volume] = alphas;
        let mut now = self.transport.now();
        let at = chrome::layout(ui.painter(), f.window, &now);
        let open = motion::fade(&ctx, Id::unique("trim-open"), self.trim.is_some(), 0.20, 0.11);
        let mut press = None;

        if row > 0.0 {
            let floor = Rect::from_min_max(egui::pos2(f.window.left(), f.window.bottom() - chrome::ROW), f.window.max);
            // the row's own ground: a click beside a button is no click on the picture
            ui.interact(floor, Id::unique("row"), input::GROUND);
            let mut part = faded(ui, f.window, row);
            self.timeline(&mut part, f, &at, open);
            now = self.transport.now();
            let trimming = open > 0.5 && self.trim.is_some();
            press = if trimming {
                let trim = self.trim.unwrap_or(Trim::rest_of(0.0, now.duration));
                if f.now < self.too_short {
                    ctx.request_repaint_after(Duration::from_secs_f64(self.too_short - f.now + 0.001));
                }
                let marks = Marks {
                    trim: &trim,
                    lead_in: self.lead_in(),
                    too_short: f.now < self.too_short,
                    cutting: self.jobs.cutting(),
                    can_copy: true,
                };
                theme::lifted(&mut part, "row", |part| chrome::trim_row(part, f.window, &now, &marks))
            } else {
                theme::lifted(&mut part, "row", |part| chrome::row(part, &at, &now))
            };
        }
        // While both go together it is still a part of the row. It gets its pane once the row is gone
        if up.volume {
            self.alone = !up.row && row <= 0.0;
        }
        // the trim row has no room for it
        if volume > 0.0 && self.trim.is_none() {
            let changing = motion::fade(&ctx, Id::unique("volume-number"), self.wake.is_volume_shown(f.now), 0.08, 0.20);
            let mut part = faded(ui, f.window, volume);
            press = if self.alone {
                chrome::volume(&mut part, &at, &now, Some(self.glass()), changing)
            } else {
                theme::lifted(&mut part, "volume", |part| chrome::volume(part, &at, &now, None, changing))
            }.or(press);
        }
        if row > 0.0 && self.trim.is_none() && open <= 0.5 {
            press = theme::lifted(&mut faded(ui, f.window, row), "fullscreen", |part| chrome::fullscreen(part, &at, f.fullscreen)).or(press);
        }
        if let Some(press) = press {
            self.press(&ctx, press, &now, f);
        }
        self.timeline.is_held()
    }

    fn timeline(&mut self, ui: &mut Ui, f: &Facts, at: &Layout, open: f32) {
        let Some(clip) = &self.clip else { return };
        let now = self.transport.now();
        let size = self.transport.mpv.state().size.unwrap_or([16.0, 9.0]);
        let lead_in = self.lead_in();
        let view = timeline::View {
            path: &clip.path,
            now,
            ridge: clip.scan.as_ref().filter(|_| self.settings.spectrograph).and_then(|s| s.ridge.as_ref()),
            trim: self.trim,
            lead_in,
            // a cut that can start on any frame needs no keyframes to snap to
            keyframes: clip.keyframes.get().filter(|k| !(self.settings.exact_cut && k.exact_possible())).map_or(&[], |k| &k.times),
            shape: (size[0] / size[1].max(1.0)).clamp(0.3, 4.0) as f32,
            preview: clip.preview.as_ref(),
        };
        const NEAR: f32 = 60.0;
        self.near_timeline = self.timeline.is_held() || f.pointer.is_some_and(|p| p.y > at.rest.top().min(at.strip.top()) - NEAR);
        let was_held = self.timeline.is_marker_held();
        let does = self.timeline.show(ui, &view, &timeline::Place { rest: at.rest, strip: at.strip, whole: at.whole, open, foot: f.window.bottom() }, &self.peek);
        if !was_held && self.timeline.is_marker_held() {
            self.keep_trim();
        }
        match (does, &mut self.trim) {
            (timeline::Does::Seek(to), _) => {
                self.marked = false;
                self.transport.seek(to);
            }
            (timeline::Does::Start(to), Some(trim)) => {
                trim.set_start(to);
                let to = trim.start;
                self.transport.seek(to);
            }
            (timeline::Does::End(to), Some(trim)) => {
                trim.set_end(to, now.duration);
                let to = trim.end;
                self.transport.seek(to);
            }
            _ => {}
        }
        if was_held && !self.timeline.is_marker_held() {
            self.marked = true;
        }
    }

    /// What is said of the open clip, as in the list of clips.
    fn said(&mut self, ctx: &Context) -> Caption {
        let Some(clip) = &mut self.clip else { return Caption::default() };
        let say = |path: &Path, made| by_file(path, made, Day::of(SystemTime::now()));
        if let Some(entry) = self.folder.entries().iter().find(|e| e.path == clip.path) {
            return say(&clip.path, entry.made);
        }
        let (path, known) = (clip.path.clone(), clip.known().to_path_buf());
        clip.said.ask(ctx, move || say(&known, path.metadata().and_then(|meta| meta.modified()).unwrap_or_else(|_| SystemTime::now())));
        clip.said.poll();
        clip.said.get().cloned().unwrap_or_default()
    }

    fn draw_title(&mut self, ui: &mut Ui, f: &Facts, alpha: f32) {
        let strip = f.window.with_max_y(f.window.top() + chrome::TITLE);
        let mut part = faded(ui, f.window, alpha);
        let place = self.clip.as_ref().and_then(|c| self.folder.place(&c.path)).filter(|(_, of)| *of > 1);
        let said = self.said(ui.ctx());
        // the system draws them on a Mac, beside all that is ours
        let own = !cfg!(target_os = "macos");
        let strip = if own || f.fullscreen { strip } else { chrome::beside_captions(strip) };
        let title = chrome::Title {
            name: self.clip.as_ref().map_or("", |c| c.name.as_str()),
            said: &said,
            place,
            open: self.clip.is_some(),
            renames: !self.clip.as_ref().is_some_and(|c| in_bin(&c.path)),
            // under a dialog they are only there to be read
            live: self.panel.is_none(),
            listing: self.clips.is_open(),
            active: f.active,
            maximised: f.maximised,
            buttons: own && self.has_buttons(f),
            until: self.sheet.filter(|sheet| sheet.top() < strip.bottom()).map_or(f32::INFINITY, |sheet| sheet.left()),
        };
        let naming = self.naming.as_mut();
        let press = if self.clip.is_some() && self.error.is_none() {
            theme::lifted(&mut part, "title", |part| chrome::title(part, strip, &title, naming))
        } else {
            chrome::title(&mut part, strip, &title, naming)
        };
        if let Some(press) = press {
            let now = self.transport.now();
            self.press(&ui.ctx().clone(), press, &now, f);
        }
        match self.naming.as_ref().and_then(|naming| naming.done) {
            Some(keep) => self.end_naming(ui.ctx(), keep),
            None => {}
        }
    }

    /// The name in the title can be typed over.
    fn start_naming(&mut self) {
        // in the bin its name is what its note goes by
        if let Some(clip) = self.clip.as_ref().filter(|c| self.panel.is_none() && !in_bin(&c.path)) {
            self.naming = Some(chrome::Naming::of(&clip.path));
        }
    }

    fn end_naming(&mut self, ctx: &Context, keep: bool) {
        let Some(mut naming) = self.naming.take() else { return };
        let clip = self.clip.as_ref().map(|c| c.path.clone());
        if let Some(old) = clip.filter(|_| keep && naming.form.problem().is_none()) {
            self.rename(ctx, old, naming.form.target());
        }
    }

    /// Write the settings down a second after the last change, not at every step of a slider.
    fn remember(&mut self, ctx: &Context) {
        let volume = self.transport.now().volume.round();
        if self.settings.volume != volume {
            self.settings.volume = volume;
        }
        if self.settings == self.saved {
            self.changed = None;
            return;
        }
        let changed = *self.changed.get_or_insert_with(Instant::now);
        match Duration::from_secs(1).checked_sub(changed.elapsed()) {
            Some(wait) => ctx.request_repaint_after(wait),
            None => self.save_settings(),
        }
    }

    /// Menus and dialogs are see-through, unless whoever sits here needs more contrast than that.
    fn glass(&self) -> bool {
        self.settings.glass && !self.native.preferences().high_contrast
    }

    fn save_uploads(&mut self) {
        self.uploads_unsaved = !settings::save_uploads(&self.shared);
    }

    fn save_settings(&mut self) {
        self.settings.save();
        self.saved = self.settings.clone();
        self.changed = None;
    }
}

/// A part of the window's surface that comes and goes as one.
fn faded(ui: &mut Ui, rect: Rect, alpha: f32) -> Ui {
    let mut part = ui.new_child(UiBuilder::new().max_rect(rect));
    part.set_opacity(alpha);
    part
}

impl eframe::App for Player {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0, 0.0, 0.0, 1.0]
    }

    fn raw_input_hook(&mut self, ctx: &Context, raw: &mut egui::RawInput) {
        #[cfg(feature = "robot")]
        self.play_robot(ctx, raw);
        self.place.release_after_drag(ctx, raw);
        // a player under test has nobody's hand on its edges
        #[cfg(all(target_os = "linux", not(feature = "robot")))]
        self.native.catch_edges(raw);
        #[cfg(target_os = "macos")]
        self.native.complete(raw);
    }

    fn logic(&mut self, ctx: &Context, _frame: &mut eframe::Frame) {
        self.listen(ctx);
        self.follow_place(ctx);
        self.may_close(ctx);
        self.media_buttons(ctx);
        // the preview on the taskbar has it over it
        self.name_window(ctx);
        self.tell_windows(ctx);
    }

    fn ui(&mut self, ui: &mut Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        if std::mem::take(&mut self.fresh) {
            self.transport.mpv.await_picture(FIRST_PICTURE);
            self.scene.redraw();
            ctx.request_repaint();
        } else if std::mem::take(&mut self.bare) {
            if let Err(why) = self.transport.mpv.attach() {
                self.error = Some(why);
            }
        }
        let preferences = self.native.preferences();
        motion::set_reduced(&ctx, !preferences.animations);
        input::set_double_click(&ctx, preferences.double_click);
        // as far as it goes in other programs; three lines are what is usual
        ctx.options_mut(|o| o.input_options.line_scroll_speed = NOTCH * preferences.lines / 3.0);
        theme::set_menu(&ctx, self.settings.menu_size, self.settings.menu_follows, self.settings.menu_icons);
        let shape = self.transport.mpv.state().size.filter(|_| self.clip.is_some());
        self.native.clip_shape(shape.map(|[w, h]| w / h));
        let f = Facts { menu: egui::Popup::is_any_open(&ctx), ..self.facts(&ctx, ui.max_rect()) };
        self.take_drop(&ctx);
        if std::mem::replace(&mut self.away, !f.active) && f.active {
            // back from a game, for one: there may be new clips
            self.look_again(&ctx);
        }
        if !f.menu && self.panel.is_none() {
            self.keys(&ctx, &f);
        }
        #[cfg(target_os = "macos")]
        self.menu_bar(&ctx, &f);
        self.follow_pull(&ctx);

        let picture = ui.interact(f.window, Id::unique("picture"), input::GROUND);
        ui.painter().add(self.scene.video(f.window));
        self.click_picture(&ctx, &picture, &f);

        // who is up
        let now = self.transport.now();
        let idle = self.clip.is_none() || self.error.is_some();
        self.wake.pointer(f.now, f.pointer, now.paused || now.ended);
        self.place.watch(&f, &mut self.wake);
        let on_controls = ["row", "title-strip", "timeline", "whole-clip", "clip-list"].iter().any(|id| ctx.read_response(Id::unique(*id)).is_some_and(|r| r.contains_pointer()));
        // nothing but sound: no picture they could cover
        let blind = self.transport.is_settled() && !self.transport.mpv.state().pictured;
        let busy = on_controls || self.timeline.is_held() || f.menu || self.panel.is_some() || self.naming.is_some() || blind;
        let up = self.wake.up(f.now, Reasons { busy, trimming: self.trim.is_some() });
        let up = if idle { Up { title: true, row: false, volume: false } } else { up };
        if !up.title {
            // Space must not press a button that nobody can see
            ctx.memory_mut(|m| m.focused().into_iter().for_each(|id| m.surrender_focus(id)));
        }
        let alpha = |name: &str, on: bool| motion::fade(&ctx, Id::unique(name), on, COME, GO);
        let alphas = [alpha("title-up", up.title), alpha("row-up", up.row && now.loaded), alpha("volume-up", up.volume && now.loaded)];
        if let Some(wait) = self.wake.next_change(f.now) {
            ctx.request_repaint_after(Duration::from_secs_f64(wait + 0.001));
        }
        let covered = alphas.iter().any(|a| *a > 0.0) || self.panel.is_some() || f.menu || self.has_notices();
        let pressed = f.down && ctx.input(|i| i.pointer.button_down(PointerButton::Primary)) && picture.is_pointer_button_down_on();
        if let Some(gl) = frame.gl() {
            self.transport.rewind(&ctx, gl, &self.scene);
        }
        let (frozen, [still, lent]) = (self.transport.is_frozen(), self.transport.is_covered());
        self.scene.begin(Wants {
            on: true,
            keep: covered || pressed || self.transport.is_opening() || frozen || still || self.stopped.is_some(),
            hold: frozen || still || self.stopped.is_some(),
            lent,
            blank: idle && !self.transport.is_opening(),
            room: idle && !self.transport.is_opening() && self.glass(),
            clear: self.settings.transparency as f32 / 100.0,
            lamp: self.start.lamp.as_ref().map(|(_, picture)| picture.id()),
            ambient: ctx.animate_bool_with_time(Id::unique("ambient"), self.settings.ambient && !idle, 0.4),
            playing: now.loaded && !now.paused && !now.ended,
            video: self.transport.mpv.state().size.map(|s| s.map(|v| v.round() as i32)),
            settled: now.loaded && !self.transport.is_opening(),
        });

        // over the picture
        let height = f.window.height();
        let glass = self.glass();
        theme::set_glass(&ctx, glass);
        // for everybody else the title and the controls lie straight on the picture
        if !idle && alphas[0] > 0.0 && preferences.high_contrast {
            theme::fade(ui.painter(), f.window.with_max_y(f.window.top() + (0.30 * height).clamp(108.0, 190.0)), true, alphas[0]);
        }
        if !idle && alphas[1] > 0.0 && preferences.high_contrast {
            let trimming = motion::fade(&ctx, Id::unique("trim-shade"), self.trim.is_some(), 0.20, 0.11);
            let tall = egui::lerp((0.30 * height).clamp(120.0, 190.0)..=220f32.min(0.7 * height), trimming);
            theme::fade(ui.painter(), f.window.with_min_y(f.window.bottom() - tall), false, alphas[1]);
        }
        let mut held = self.glide.is_some_and(|g| g.moving);
        if blind && now.loaded && !idle {
            let at = egui::pos2(f.window.center().x, f.window.top() + 0.45 * height);
            ui.painter().text(at, egui::Align2::CENTER_CENTER, "Audio Only", theme::text(14.0), theme::T2);
        }
        if idle {
            self.start_screen(ui, &f);
        }
        self.clip_list(ui, &f);
        if !idle && now.loaded {
            held |= self.controls(ui, &f, up, alphas);
        }
        self.dim(ui, &f);
        self.title_strip(ui, &f, alphas[0]);
        #[cfg(target_os = "macos")]
        self.system_buttons(frame, &ctx, &f, alphas[0]);
        self.carry_pull(&ctx, &f);
        self.context_menu(&ctx, &picture, &f);
        self.clip_menu(&ctx, &f);

        if let Some(trim) = self.trim.filter(|t| t.anchor.is_some()) {
            let now = self.transport.now();
            let at = self.mark_at(&now);
            let mut trim = trim;
            trim.follow(at, now.duration);
            self.trim = Some(trim);
        }
        self.loop_stretch(held);
        self.transport.run(&ctx, held);

        self.screen(&ctx, frame);
        self.dialogs(&ctx, &f);
        self.menu_sample(&ctx, &f);
        self.after_screen(&ctx);
        self.notices(&ctx, &f, alphas[0]);
        self.drop_target(&ctx, &f);
        self.clicked = ctx.input(|i| i.time - f64::from(i.pointer.time_since_last_click()));
        // Only while this is the window in use: kept on top of another, the pointer would vanish whenever it rests here.
        if !idle && !up.title && f.active && f.pointer.is_some() && !self.has_offers() {
            ctx.set_cursor_icon(CursorIcon::None);
        }
        self.remember(&ctx);
    }

    fn output_hook(&mut self, ctx: &Context, output: &mut egui::FullOutput) {
        #[cfg(feature = "robot")]
        if let Some(robot) = &mut self.robot {
            robot.read(output);
            robot.look.take().into_iter().for_each(|path| robot::write_look(ctx, output, &path));
        }
        #[cfg(target_os = "linux")]
        self.native.show_edges(output);
        self.scene.glaze(ctx, &mut output.shapes);
    }

    fn on_exit(&mut self, gl: Option<&eframe::glow::Context>) {
        self.closing.store(true, Ordering::Release);
        self.keep_place();
        let open = self.clip.as_ref().map(|clip| clip.path.clone());
        self.transport.mpv.set_paused(true);
        if let Some(place) = self.native.place() {
            self.settings.window = place.to_string();
        }
        self.save_settings();
        self.finish_jobs();
        if self.uploads_unsaved {
            self.save_uploads();
        }
        #[cfg(target_os = "linux")]
        shell::hand_over_clipboard();
        if let Some(player) = self.next.take() {
            // it may have been moved in the last moment
            shell::start_again(&player, open.as_deref().filter(|clip| clip.exists()));
        }
        self.cinema.free();
        self.transport.mpv.free_renderer();
        if let Some(gl) = gl {
            self.scene.destroy(gl);
        }
        // Everything is saved. Quit from the menu never comes back to `main`, and the usual way out would take the graphics
        // driver apart while mpv may still be decoding with it
        #[cfg(target_os = "macos")]
        // SAFETY: it only ends the program
        unsafe {
            libc::_exit(0)
        };
    }
}
