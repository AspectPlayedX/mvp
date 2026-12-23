//! What runs beside the player, and how the player answers. Cutting, fitting and uploading go on in a strip at the top
//! while the clip stays usable; what a key has done is said in a pill; what has become of something, in a toast.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, TryRecvError};
use std::time::{Duration, Instant};

use eframe::egui::epaint::RectShape;
use eframe::egui::{self, pos2, vec2, Align2, Area, Color32, Context, CursorIcon, Id, LayerId, Order, Pos2, Rect, Sense, TextureHandle, Ui};
use recoder::{BlurConfig, Canceller, CutOptions};

use super::picked::clips;
use super::sound::Heard;
use super::{files, Facts, Player};
use crate::clock::{clock, length, Detail};
use crate::features::Feature;
use crate::input::GROUND;
use crate::native::{self, Progress};
use crate::panels::Render;
use crate::theme::{self, Fill, Pane, T1, T2};
use crate::transport::Now;
use crate::trim::Trim;
use crate::upload::Shared;
use crate::work::{self, Made, Msg, Step};
use crate::{icons, motion, panels, shell};

/// Where everything here hangs, from the top of the window.
const TOP: f32 = 48.0;
/// A cut is mostly done before anyone could read that it is running.
const QUIET: Duration = Duration::from_millis(250);
/// And once that is said, it stays for as long as it takes to read.
const READ: Duration = Duration::from_millis(400);
/// The strip is up for so long after something new, and with the title from then on.
const FRESH: Duration = Duration::from_secs(5);
/// What offers something waits for whoever is in another window, but not for ever: its time runs so many times slower.
const PATIENT: u32 = 8;

/// The picture in the strip is a small one, and changes this seldom.
const GLANCE: Duration = Duration::from_millis(250);

const SHOW_IN_FOLDER: &str = "Show In Folder";
const CUT_FAILED: &str = "Cut Failed";
const FIT_FAILED: &str = "Fit Failed";

/// What the player does once a job is over.
#[derive(Clone)]
pub enum Then {
    /// A stretch was cut out of `source`. `copy`: it goes to the clipboard, and no more is said about it.
    Cut { source: PathBuf, trim: Trim, copy: bool, heard: Heard },
    Fit,
    /// one of several that were asked for together
    FitAll,
    Share,
    Recode,
    Blur,
    Upscale,
    Merge,
    Vertical,
    /// What came out has taken the place of this file, and is opened if that one was.
    Replace(PathBuf),
}

/// Something to be done, once it is its turn.
#[derive(Clone)]
pub struct Errand {
    input: Option<PathBuf>,
    steps: Vec<Step>,
    then: Then,
    /// for whoever has asked and wants to know how it is getting on
    ticket: u64,
}

impl Errand {
    /// Blurs this file, or that part of it: with what settings.
    fn blurs(&self, file: &Path, part: Option<&CutOptions>) -> Option<&BlurConfig> {
        let of = match (self.steps.first(), part) {
            (Some(Step::Cut(cut)), Some(part)) => (&cut.source, cut.start, cut.end) == (&part.source, part.start, part.end),
            (_, None) => self.input.as_deref() == Some(file),
            _ => false,
        };
        let config = |step| if let &Step::Blur { ref config, .. } = step { Some(&**config) } else { None };
        self.steps.iter().find_map(config).filter(|_| of)
    }

    /// Which clip it blurs, and which part of it if not all, for the dialog that shows it.
    fn blurred(&self) -> Option<(PathBuf, Option<CutOptions>)> {
        if !matches!(self.then, Then::Blur) {
            return None;
        }
        match self.steps.first() {
            Some(Step::Cut(cut)) => Some((cut.source.clone(), Some(cut.clone()))),
            _ => Some((self.input.clone()?, None)),
        }
    }

    /// Whether a cut is what was asked for, and not just the first step of something else.
    fn is_cut(&self) -> bool {
        matches!(self.then, Then::Cut { .. } | Then::Replace(_)) && matches!(self.steps.first(), Some(Step::Cut(_)))
    }

    /// Whether it encodes, which can take minutes.
    fn is_long(&self) -> bool {
        !self.is_cut() || self.steps.iter().any(|step| matches!(step, Step::Fit { .. }))
    }
}

struct Job {
    rx: Receiver<Msg>,
    cancel: Canceller,
    errand: Errand,
    title: String,
    /// the name of what it is working on
    file: String,
    /// when the step under way began
    since: Instant,
    began: Instant,
    share: Option<f64>,
    /// what it is making, as far as that shows by now, and since when that is there
    look: Option<(TextureHandle, Instant)>,
    /// somebody is watching it being made, in the dialog that has asked for it
    watched: bool,
    /// Cancel was pressed, and whether that was meant is yet to be said
    doubted: bool,
    error: Option<String>,
    made: Option<Made>,
    uploaded: Option<Shared>,
    /// it wants to replace this file, and waits until nobody has it open
    let_go: Option<(PathBuf, Sender<()>)>,
    over: bool,
}

impl Job {
    /// Take in what the worker has said. No `ctx`: nobody is looking any more.
    fn poll(&mut self, ctx: Option<&Context>) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                Msg::Stage { title, file } => {
                    // putting the file in its place is no work of its own, and begins where the bar is full
                    self.share = self.share.filter(|_| matches!(self.errand.then, Then::Replace(_))).map(|_| 1.0);
                    (self.title, self.file, self.since) = (title, file, Instant::now());
                }
                Msg::Progress(share) => self.share = Some(share),
                Msg::Picture(picture) => {
                    let Some(ctx) = ctx else { continue };
                    if !self.watched && self.look.as_ref().is_some_and(|(_, since)| since.elapsed() < GLANCE) {
                        continue;
                    }
                    self.look = Some((panels::texture(ctx, &picture), Instant::now()));
                }
                Msg::Made(made) => self.made = Some(made),
                Msg::Failed(why) => self.error = Some(why),
                Msg::Uploaded(shared) => self.uploaded = Some(shared),
                Msg::LetGo { file, closed } => self.let_go = Some((file, closed)),
                Msg::Finished => self.over = true,
            }
        }
    }

    /// "42% · 0:18 left"
    fn progress(&self) -> String {
        let Some(share) = self.share else { return "Starting".into() };
        let mut text = format!("{:.0}%", share * 100.0);
        let ran = self.since.elapsed().as_secs_f64();
        if ran > 2.0 && (0.03..0.999).contains(&share) {
            text += &format!(" · {} Left", clock(ran / share - ran, Detail::Seconds));
        }
        text
    }
}

/// What a button in a toast or in the finished strip does.
#[derive(Clone)]
pub enum Do {
    Play(PathBuf),
    Copy(PathBuf, Heard),
    OpenLink(String),
    Fit(PathBuf, Heard),
    Show(PathBuf),
    /// everything else that can be done with a cut
    Finish { source: PathBuf, cut: PathBuf },
    Retry(Errand),
    Undo,
    /// show this folder again
    Unhide(PathBuf),
    CopyAll(Vec<PathBuf>),
    /// what has been added to be merged
    Merge,
    /// take an upload off the list
    Forget(String),
}

/// The clip that was cut last.
pub struct LastCut {
    pub file: PathBuf,
    pub source: PathBuf,
    pub heard: Heard,
}

/// Where the open clip was when it had to be closed, because its file was about to be replaced.
pub struct Stopped {
    at: f64,
    playing: bool,
    trim: Option<Trim>,
}

/// A job that is over, until it is closed or has been seen.
struct Done {
    title: String,
    facts: String,
    button: Option<(&'static str, Do)>,
    /// can be dragged out of the window, into a chat for example
    file: Option<PathBuf>,
    failed: bool,
    /// somebody has looked at the window since
    seen: bool,
    since: Instant,
}

impl Done {
    /// Whether its button plays what came out of it.
    fn plays(&self) -> bool {
        matches!(self.button, Some((_, Do::Play(_))))
    }
}

#[derive(Default)]
pub struct Jobs {
    /// Cuts take no turns: they are quick, and something else may take minutes.
    cut: Option<Job>,
    long: Option<Job>,
    waiting: VecDeque<Errand>,
    /// the last one given out
    ticket: u64,
    /// the ticket of the one that has just ended, and how that went; None: it was called off
    ended: Option<(u64, Option<Result<String, String>>)>,
    /// of several that were asked for together, those that are done, and how many were asked for
    batch: (Vec<Made>, usize),
    done: Option<Done>,
    /// how much of the strip is to be seen, 0-1
    alpha: f32,
}

impl Jobs {
    pub fn is_running(&self) -> bool {
        self.cut.is_some() || self.long.is_some()
    }

    /// What a cut is doing and how far it is, once it has taken long enough to say so.
    pub fn cutting(&self) -> Option<(&'static str, f32)> {
        let job = self.cut.as_ref().filter(|job| job.began.elapsed() > QUIET)?;
        let does = if job.title == "Fitting" { "Fitting" } else { "Cutting" };
        Some((does, job.share.unwrap_or(0.0) as f32))
    }

    /// How what `run` gave this ticket for is getting on, for the dialog that has asked for it.
    pub fn render_of(&self, ticket: u64) -> Option<Render<'_>> {
        if let Some(job) = self.long.as_ref().filter(|job| job.errand.ticket == ticket) {
            let (share, stopping) = (job.share.map(|share| share as f32), job.cancel.is_cancelled());
            return Some(Render::Running { says: job.progress(), share, stopping, picture: job.look.as_ref().map(|(look, _)| look) });
        }
        if self.waiting.iter().any(|errand| errand.ticket == ticket) {
            return Some(Render::Waiting);
        }
        let (_, went) = self.ended.as_ref().filter(|(ended, _)| *ended == ticket)?;
        Some(match went.as_ref()? {
            Ok(facts) => Render::Done(facts),
            Err(why) => Render::Failed(why),
        })
    }

    /// The render of this file, or of that part of it, that is under way or waits for its turn.
    pub fn blurring(&self, file: &Path, part: Option<&CutOptions>) -> Option<(u64, BlurConfig)> {
        let all = self.long.iter().map(|job| &job.errand).chain(&self.waiting);
        all.filter_map(|errand| Some((errand.ticket, errand.blurs(file, part)?.clone()))).next()
    }

    pub fn stop(&mut self, ticket: u64) {
        self.waiting.retain(|errand| errand.ticket != ticket);
        if let Some(job) = self.long.as_ref().filter(|job| job.errand.ticket == ticket) {
            job.cancel.cancel();
        }
    }

    pub fn is_cutting(&self) -> bool {
        self.cut.is_some()
    }

    pub fn cancel_cut(&mut self) -> bool {
        self.cut.as_ref().map(|job| job.cancel.cancel()).is_some()
    }

    /// What would be lost if the player closed now: "Fitting · 42% · 0:18 left · 2 waiting".
    pub fn long(&self) -> Option<String> {
        let job = self.long.as_ref().or(self.cut.as_ref().filter(|job| job.errand.is_long()))?;
        Some(format!("{} · {}{}", job.title, job.progress(), self.behind()))
    }

    /// " · 2 waiting"
    fn behind(&self) -> String {
        if self.waiting.is_empty() { String::new() } else { format!(" · {} Waiting", self.waiting.len()) }
    }

    /// The last one came to a good end, as far as anything has been said about it.
    pub fn went_well(&self) -> bool {
        self.done.as_ref().is_none_or(|done| !done.failed)
    }

    /// The window is in use: whatever is over has been seen, and is from now on.
    pub fn seen(&mut self) {
        if let Some(done) = self.done.as_mut().filter(|done| !done.seen) {
            (done.seen, done.since) = (true, Instant::now());
        }
    }

    /// For the button on the taskbar.
    pub fn progress(&self) -> Progress {
        let job = self.long.as_ref().or(self.cut.as_ref().filter(|job| job.began.elapsed() > QUIET));
        match (job, &self.done) {
            (Some(job), _) => job.share.map_or(Progress::Busy, |share| Progress::Part(share as f32)),
            (None, Some(done)) if !done.seen => if done.failed { Progress::Failed } else { Progress::Part(1.0) },
            _ => Progress::None,
        }
    }

    #[cfg(feature = "robot")]
    pub(super) fn says(&self) -> String {
        let done = self.done.as_ref().map(|done| format!("{}: {}", done.title, done.facts));
        self.long().or(self.cut.as_ref().map(|job| format!("{} · {}", job.title, job.progress()))).or(done).unwrap_or_default()
    }

    /// The one for the strip: what takes long, or a cut that nobody can see in the trim row.
    fn on_strip(&self, trimming: bool) -> Option<&Job> {
        self.long.as_ref().or(self.cut.as_ref().filter(|job| !trimming && job.began.elapsed() > QUIET))
    }
}

pub struct Toast {
    text: String,
    actions: Vec<(&'static str, Do)>,
    since: Instant,
    /// how long it stays; stands still while the pointer is on it
    left: Duration,
    seen: Instant,
}

/// The answer to a key: what has changed, for a moment.
pub struct Pill {
    /// None: the moment the picture is from, which is only known once it is there
    text: Option<String>,
    until: f64,
}

impl Toast {
    #[cfg(feature = "robot")]
    pub(super) fn text(&self) -> &str {
        &self.text
    }
}

/// "19.3 MB · 1080p · 60 fps"
fn facts(made: &Made) -> String {
    let mut text = recoder::human_size(made.size);
    let lines = made.width.min(made.height);
    if lines > 0 {
        text += &format!(" · {lines}p · {:.0} FPS", made.fps);
    }
    text
}

/// "84.2 MB · 43% smaller"
fn change(size: u64, was: u64) -> String {
    let text = recoder::human_size(size);
    match ((size as f64 / was.max(1) as f64 - 1.0) * 100.0).round() as i64 {
        _ if was == 0 => text,
        0 => text + " · Same Size",
        n @ 1.. => format!("{text} · {n}% Larger"),
        n => format!("{text} · {}% Smaller", -n),
    }
}

/// Whoever says why may do so in lower case. The names of programs stay as they are.
pub fn sentence(why: &str) -> String {
    if why.starts_with("ffmpeg") || why.starts_with("ffprobe") {
        return why.to_owned();
    }
    let mut rest = why.chars();
    rest.next().map(|first| first.to_uppercase().chain(rest).collect()).unwrap_or_default()
}

impl Player {
    pub(super) fn say(&mut self, text: String, now: f64) {
        let seconds = if text.chars().count() <= 6 { 0.9 } else { 1.5 };
        self.pill = Some(Pill { text: Some(text), until: now + seconds });
    }

    /// After a step: the moment of the very frame.
    pub(super) fn show_time(&mut self, now: f64) {
        self.pill = Some(Pill { text: None, until: now + 0.9 });
    }

    /// Say what has happened.
    pub(super) fn tell(&mut self, text: impl Into<String>) {
        self.toast(text.into(), Vec::new(), 4.0);
    }

    /// Say what has not, and why, which takes longer to read.
    pub(super) fn regret(&mut self, what: &str, why: &str) {
        self.toast(format!("{what}: {why}"), Vec::new(), 8.0);
    }

    /// Say it, and offer what is likely to come next.
    pub(super) fn offer(&mut self, text: impl Into<String>, actions: Vec<(&'static str, Do)>) {
        self.toast(text.into(), actions, 8.0);
    }

    fn toast(&mut self, text: String, actions: Vec<(&'static str, Do)>, seconds: f64) {
        let now = Instant::now();
        // the same again: it stays up, rather than coming in once more
        let since = self.toast.as_ref().filter(|t| t.text == text).map_or(now, |t| t.since);
        // longer for somebody who has asked Windows for more time to read
        let patience = f64::from(self.native.preferences().message / 5.0).clamp(1.0, 60.0);
        self.toast = Some(Toast { text, actions, since, left: Duration::from_secs_f64(seconds * patience), seen: now });
    }

    /// Whether there is anything here to point at.
    pub(super) fn has_offers(&self) -> bool {
        self.toast.is_some() || self.jobs.alpha > 0.0
    }

    /// Whether anything here is on screen.
    pub(super) fn has_notices(&self) -> bool {
        self.has_offers() || self.pill.is_some()
    }

    /// The same kind of thing for several clips, one after the other. They are told of together.
    pub(super) fn run_all(&mut self, ctx: &Context, all: Vec<(PathBuf, Step)>) {
        if !self.is_batch_running() {
            self.jobs.batch = (Vec::new(), 0);
        }
        self.jobs.batch.1 += all.len();
        for (file, step) in all {
            self.run(ctx, Some(file), vec![step], Then::FitAll);
        }
    }

    fn is_batch_running(&self) -> bool {
        let ours = |errand: &Errand| matches!(errand.then, Then::FitAll);
        self.jobs.waiting.iter().any(ours) || self.jobs.long.as_ref().is_some_and(|job| ours(&job.errand))
    }

    /// The ticket is for `Jobs::render_of`.
    pub(super) fn run(&mut self, ctx: &Context, input: Option<PathBuf>, steps: Vec<Step>, then: Then) -> u64 {
        self.jobs.ticket += 1;
        let ticket = self.jobs.ticket;
        self.take_on(ctx, Errand { input, steps, then, ticket });
        ticket
    }

    fn take_on(&mut self, ctx: &Context, errand: Errand) {
        if errand.is_cut() && self.jobs.cut.is_none() {
            // a second try
            self.jobs.done.take_if(|done| done.button.is_none() && [CUT_FAILED, FIT_FAILED].contains(&done.title.as_str()));
            self.jobs.cut = self.start_job(ctx, errand);
        } else if self.jobs.long.is_some() {
            self.jobs.waiting.push_back(errand);
        } else {
            self.jobs.done = None;
            self.jobs.long = self.start_job(ctx, errand);
        }
    }

    fn start_job(&mut self, ctx: &Context, errand: Errand) -> Option<Job> {
        let tools = self.tools.get()?;
        let cancel = Canceller::default();
        let cut = errand.steps.first().and_then(|step| if let Step::Cut(cut) = step { Some(&cut.source) } else { None });
        let levels = errand.input.as_ref().or(cut).map(|clip| self.hearing.levels(clip)).unwrap_or_default();
        let input = work::Input { file: errand.input.clone(), levels };
        let rx = work::spawn(ctx, tools, &self.encoders, input, errand.steps.clone(), &cancel);
        let (title, now) = (String::new(), Instant::now());
        Some(Job { rx, cancel, errand, title, file: String::new(), since: now, began: now, share: None, look: None, watched: false, doubted: false, error: None, made: None, uploaded: None, let_go: None, over: false })
    }

    // What the keys, the buttons and the dialogs ask for

    /// Enter: cut the stretch right away, with the settings last used.
    pub(super) fn cut(&mut self, ctx: &Context, now: &Now, at: f64) {
        self.quick_cut(ctx, now, at, false);
    }

    /// Ctrl+C while trimming: the stretch as a file on the clipboard, small enough to post.
    pub(super) fn cut_and_copy(&mut self, ctx: &Context, now: &Now, at: f64) {
        self.quick_cut(ctx, now, at, true);
    }

    fn quick_cut(&mut self, ctx: &Context, now: &Now, at: f64, copy: bool) {
        if self.jobs.cut.is_some() || !self.close_trim(now, at) {
            return;
        }
        let (Some(trim), Some(source)) = (self.trim, self.current().map(Path::to_path_buf)) else { return };
        let mut cut = panels::quick_cut(&source, trim.start, trim.end, &self.settings);
        cut.keyframes = self.keyframes_of(&source);
        let (mut steps, heard) = (vec![Step::Cut(cut)], self.heard_now());
        if copy && self.settings.features.has(Feature::Fit) {
            // a resolution chosen for some other clip would shrink this one even where it is small enough
            let prefs = recoder::FitPrefs { fast: self.settings.fit_fast, ..Default::default() };
            steps.push(Step::Fit { target_bytes: self.settings.fit_mb * 1_000_000, prefs, heard: heard.places.clone() });
        }
        self.run(ctx, None, steps, Then::Cut { source, trim, copy, heard });
    }

    pub(super) fn act(&mut self, ctx: &Context, what: Do) {
        match what {
            Do::Play(path) => self.open(ctx, &path),
            Do::Copy(path, heard) => self.copy_file(ctx, path, heard),
            // a player under test keeps to its own window
            Do::OpenLink(_) | Do::Show(_) if cfg!(feature = "robot") => self.tell("Opened"),
            Do::OpenLink(url) => shell::open_link(&url),
            Do::Fit(path, heard) => self.open_fit_for(ctx, path, heard),
            Do::Show(path) => shell::show_in_folder(&path),
            Do::Finish { source, cut } => self.open_after(ctx, source, cut),
            Do::Retry(errand) => self.take_on(ctx, errand),
            Do::Undo => self.undo(ctx),
            Do::Unhide(dir) => self.hide(ctx, &dir, false),
            Do::CopyAll(files) => self.copy_files(ctx, files),
            Do::Merge => self.show_merge(ctx),
            Do::Forget(url) => self.forget_upload(&url),
        }
    }

    // While they run

    /// Look after the jobs. Also runs while the window is minimised.
    pub(super) fn work(&mut self, ctx: &Context) {
        let ticket = self.panel.as_ref().and_then(super::dialogs::Panel::ticket);
        self.jobs.long.iter_mut().for_each(|job| job.watched = ticket == Some(job.errand.ticket));
        for cut in [true, false] {
            let slot = if cut { &mut self.jobs.cut } else { &mut self.jobs.long };
            let Some(job) = slot else { continue };
            job.poll(Some(ctx));
            if let Some((file, closed)) = job.let_go.take() {
                self.let_go(file, closed);
                continue;
            }
            if !job.over {
                continue;
            }
            // not gone in the blink in which it appeared
            let shown = job.began.elapsed().saturating_sub(QUIET);
            if cut && !shown.is_zero() && shown < READ {
                ctx.request_repaint_after(READ - shown);
                continue;
            }
            let Some(job) = slot.take() else { continue };
            if matches!(job.errand.then, Then::FitAll) && job.cancel.is_cancelled() {
                // whoever cancels one of them doesn't want the others either
                self.jobs.waiting.retain(|errand| !matches!(errand.then, Then::FitAll));
            }
            // the next one first: what there is to say about this one goes by whether the strip is taken
            if let Some(errand) = (!cut).then(|| self.jobs.waiting.pop_front()).flatten() {
                self.jobs.long = self.start_job(ctx, errand);
            }
            self.finish(ctx, job);
        }
    }

    /// `file` is about to go to the Recycle Bin, and something else to take its name: nobody here may have it open then.
    pub(super) fn let_go(&mut self, file: PathBuf, closed: Sender<()>) {
        let now = self.transport.now();
        if now.loaded && self.clip.as_ref().is_some_and(|c| c.path == file) {
            self.stopped = Some(Stopped { at: now.position, playing: !now.paused && !now.ended, trim: self.trim });
            self.keep_sound();
            self.transport.close();
        }
        if let Some(clip) = self.clip.as_mut().filter(|c| c.path == file) {
            clip.let_go();
        }
        self.peek.let_go();
        self.clips.ask_again();
        self.start.ask_again();
        std::thread::spawn(move || {
            files::wait_until_free(&file);
            drop(closed);
        });
    }

    /// The clip had to be closed for its file to be replaced. On with what is there now.
    pub(super) fn come_back(&mut self, ctx: &Context, original: &Path, made: Option<&Path>, replaced: bool, from_start: bool) {
        let Some(was) = self.stopped.take() else { return self.look_again(ctx) };
        let old = Some(original).filter(|path| !replaced && path.exists());
        match old.or(made.filter(|path| path.exists())) {
            Some(path) => {
                self.load(ctx, path, if replaced && from_start { 0.0 } else { was.at }, was.playing);
                // in what was cut out the marks mean nothing, in a clip that was only re-encoded they do
                self.trim = was.trim.filter(|_| !(replaced && from_start));
            }
            None => self.close(),
        }
    }

    /// Something may have come into the folder, or left it.
    pub(super) fn look_again(&mut self, ctx: &Context) {
        match &self.clip {
            Some(clip) => self.folder.read(ctx, &clip.path),
            None => self.start.refresh(),
        }
        if self.clips.is_open() {
            self.clips.refresh();
        }
    }

    fn finish(&mut self, ctx: &Context, job: Job) {
        let Job { errand, cancel, title, error, made, uploaded, .. } = job;
        let went = match (&made, &error) {
            (_, Some(_)) if cancel.is_cancelled() => None,
            (Some(made), None) => Some(Ok(facts(made))),
            (_, why) => Some(Err(sentence(why.as_deref().unwrap_or("Unexpected Error")))),
        };
        self.jobs.ended = Some((errand.ticket, went));
        // a link that has come back counts, even when Cancel was pressed in the same moment
        if let Some(shared) = uploaded {
            ctx.copy_text(shared.url.clone());
            self.done("Link Copied", shared.url.clone(), Some(("Open", Do::OpenLink(shared.url.clone()))), None);
            return self.keep_upload(shared);
        }
        if let Then::Replace(original) = &errand.then {
            if error.is_none() {
                // it is as loud as it was to be by itself now
                self.hearing.set_levels(original, Vec::new());
            }
            self.come_back(ctx, original, made.as_ref().map(|m| m.file.as_path()), error.is_none(), errand.is_cut());
        }
        let batch = matches!(errand.then, Then::FitAll);
        if error.is_some() && cancel.is_cancelled() {
            // in the word of the button that was pressed
            self.tell(if matches!(errand.then, Then::Blur) { "Stopped" } else { "Cancelled" });
            return if batch { self.batch_over() };
        }
        let made = match (made, error) {
            (Some(made), None) => made,
            (_, why) if batch => {
                let name = errand.input.as_deref().map(crate::folder::name).unwrap_or_default();
                self.regret(&format!("{FIT_FAILED} · {name}"), &sentence(&why.unwrap_or_else(|| "Unexpected Error".into())));
                return self.batch_over();
            }
            (_, why) => return self.failed(&title, &sentence(&why.unwrap_or_else(|| "Unexpected Error".into())), errand),
        };
        self.look_again(ctx);
        let was = errand.input.and_then(|input| std::fs::metadata(input).ok()).map_or(0, |m| m.len());
        match errand.then {
            Then::Cut { source, trim, copy, heard } => {
                if self.trim == Some(trim) {
                    self.end_trim();
                }
                // what was shrunk to be copied has one track, with everything in it
                let heard = if copy && self.settings.features.has(Feature::Fit) { Heard::default() } else { heard };
                self.last_cut = Some(LastCut { file: made.file.clone(), source: source.clone(), heard: heard.clone() });
                if copy {
                    return self.copy_file(ctx, made.file, heard);
                }
                let long = if made.length > 0.0 { made.length } else { trim.length() };
                let text = format!("Saved {} · {}", length(long), recoder::human_size(made.size));
                let mut actions = vec![("Copy", Do::Copy(made.file.clone(), heard.clone()))];
                if made.size > self.settings.fit_mb * 1_000_000 && self.settings.features.has(Feature::Fit) {
                    actions.insert(0, ("Fit", Do::Fit(made.file.clone(), heard)));
                }
                actions.push(("Finish", Do::Finish { source, cut: made.file }));
                self.offer(text, actions);
            }
            Then::Fit => {
                let copy = Do::Copy(made.file.clone(), Heard::default());
                self.done(if made.unchanged { "Already Fits" } else { "Fitted" }, facts(&made), Some(("Copy", copy)), Some(made.file));
            }
            Then::FitAll => {
                self.jobs.batch.0.push(made);
                self.batch_over();
            }
            Then::Recode => self.done("Re-encoded", change(made.size, was), Some((SHOW_IN_FOLDER, Do::Show(made.file.clone()))), Some(made.file)),
            then @ (Then::Blur | Then::Upscale | Then::Merge | Then::Vertical) => {
                let title = match then {
                    Then::Blur => "Blurred",
                    Then::Upscale => "Upscaled",
                    Then::Merge => "Merged",
                    _ => "Cropped",
                };
                self.done(title, facts(&made), Some(("Play", Do::Play(made.file.clone()))), Some(made.file));
            }
            Then::Replace(_) => self.done("Original Replaced", recoder::human_size(made.size), None, None),
            // it would have ended with a link
            Then::Share => {}
        }
    }

    /// Say so once all of them are done.
    fn batch_over(&mut self) {
        if self.is_batch_running() {
            return;
        }
        let (made, of) = std::mem::take(&mut self.jobs.batch);
        if made.is_empty() {
            return;
        }
        let title = if made.len() == of { format!("{} Fitted", clips(of)) } else { format!("{} Of {of} Clips Fitted", made.len()) };
        let size = recoder::human_size(made.iter().map(|made| made.size).sum());
        self.done(&title, size, Some(("Copy", Do::CopyAll(made.into_iter().map(|made| made.file).collect()))), None);
    }

    fn done(&mut self, title: &str, facts: String, button: Option<(&'static str, Do)>, file: Option<PathBuf>) {
        if self.jobs.long.is_some() {
            // the strip belongs to the next one already
            return self.offer(format!("{title} · {facts}"), button.into_iter().collect());
        }
        self.jobs.done = Some(Done { title: title.into(), facts, button, file, failed: false, seen: false, since: Instant::now() });
    }

    /// `step` is what it was at.
    fn failed(&mut self, step: &str, why: &str, errand: Errand) {
        let title = match (&errand.then, step) {
            (Then::Share, _) => "Upload Failed",
            (_, "Cutting") => CUT_FAILED,
            (_, "Fitting") => FIT_FAILED,
            (_, "Re-encoding") => "Re-encode Failed",
            (_, "Blurring") => "Blur Failed",
            (_, "Upscaling") => "Upscale Failed",
            (_, "Merging") => "Merge Failed",
            (_, "Cropping") => "Crop Failed",
            _ => "Replace Failed",
        };
        // a cut is still marked, and one key away; whatever was to be replaced is to be looked at first
        let again = !errand.is_cut() && !matches!(errand.then, Then::Replace(_));
        let retry = again.then_some(("Retry", Do::Retry(errand)));
        // said where the longer jobs say it, until it is closed, unless one of those is there now
        if self.jobs.long.is_some() {
            return self.offer(format!("{title}: {why}"), retry.into_iter().collect());
        }
        self.done(title, why.to_owned(), retry, None);
        self.jobs.done.iter_mut().for_each(|done| done.failed = true);
    }

    /// The player is closing. A cut may finish, which takes a second or two, and so may whatever Windows was asked for;
    /// a longer job was given up by whoever closes the player all the same, and gets a moment to clean up.
    pub(super) fn finish_jobs(&mut self) {
        let (mut cut, mut long) = (self.jobs.cut.take(), self.jobs.long.take());
        if cut.is_none() && long.is_none() && self.asked.is_empty() {
            return;
        }
        native::hide();
        // one of them may be about to replace the clip
        self.transport.close();
        self.clip = None;
        self.peek.let_go();
        for job in long.iter().chain(cut.iter().filter(|job| job.errand.is_long())) {
            job.cancel.cancel();
        }
        let began = Instant::now();
        let running = |job: &mut Option<Job>, most: u64| {
            job.as_mut().is_some_and(|job| {
                job.poll(None);
                job.let_go = None;
                !job.over && began.elapsed() < Duration::from_secs(most)
            })
        };
        // each is polled, whatever the others are at
        while running(&mut cut, 120) | running(&mut long, 3) | self.is_waiting(began) {
            std::thread::sleep(Duration::from_millis(5));
        }
        let copied = cut.filter(|job| job.error.is_none() && matches!(job.errand.then, Then::Cut { copy: true, .. })).and_then(|job| job.made);
        if let Some(made) = copied {
            let _ = files::clipboard(|| shell::copy_files(&[made.file]));
        }
        if let Some(link) = long.and_then(|job| job.uploaded) {
            self.keep_upload(link);
        }
    }

    fn is_waiting(&mut self, since: Instant) -> bool {
        self.asked.retain(|asked| matches!(asked.rx.try_recv(), Err(TryRecvError::Empty)));
        !self.asked.is_empty() && since.elapsed() < Duration::from_secs(5)
    }

    fn keep_upload(&mut self, shared: Shared) {
        self.shared.push(shared);
        self.save_uploads();
    }

    // On screen, from the top down

    pub(super) fn notices(&mut self, ctx: &Context, f: &Facts, title: f32) {
        let mut top = f.window.top() + TOP;
        self.strip_of_jobs(ctx, f, title, &mut top);
        self.draw_toast(ctx, f, &mut top);
        self.draw_pill(ctx, f, top);
    }

    /// Over a dialog, which some of it answers, but under the menu: that one needs its place for as long as it is open.
    fn order(&self, f: &Facts) -> Order {
        if f.menu && self.panel.is_none() { Order::Middle } else { Order::Tooltip }
    }

    fn strip_of_jobs(&mut self, ctx: &Context, f: &Facts, title: f32, top: &mut f32) {
        let fresh = |since: Instant| FRESH.checked_sub(since.elapsed());
        let running = self.jobs.on_strip(self.trim.is_some()).map(|job| if job.doubted { Some(FRESH) } else { fresh(job.began) });
        // what is over counts from the moment somebody can see it
        let left = running.or(self.jobs.done.as_ref().map(|done| if done.seen { fresh(done.since) } else { Some(FRESH) }));
        let Some(left) = left else {
            self.jobs.alpha = 0.0;
            return motion::ghost(ctx, Id::unique("strip-ghost"), None, 0.11);
        };
        if let Some(left) = left {
            ctx.request_repaint_after(left);
        }
        // after a while it only shows with the title: the picture is what matters. A dialog is not to be covered
        let up = self.panel.is_none() && (left.is_some() || title > 0.0);
        let alpha = motion::fade(ctx, Id::unique("strip-up"), up, 0.16, 0.24);
        self.jobs.alpha = alpha;
        if alpha <= 0.0 {
            return;
        }
        let blurs = self.jobs.on_strip(self.trim.is_some()).is_some_and(|job| matches!(job.errand.then, Then::Blur));
        let wide = if blurs { 384.0 } else if running.is_some() { 320.0 } else { self.done_width(ctx) };
        let size = vec2(wide.min(f.window.width() - 32.0), if running.is_some() { 64.0 } else { 48.0 });
        let rect = Rect::from_min_size(pos2((f.window.center().x - size.x / 2.0).round(), *top), size);
        *top = rect.bottom() + 8.0;
        let glass = self.glass();
        let layer = float(ctx, self.order(f), "strip", rect, alpha, glass, 10, |ui| {
            if running.is_some() {
                self.draw_running(ui, rect);
            } else {
                self.draw_done(ui, rect);
            }
        });
        motion::ghost(ctx, Id::unique("strip-ghost"), Some(layer), 0.11);
    }

    fn draw_running(&mut self, ui: &mut Ui, rect: Rect) {
        let Some(job) = self.jobs.on_strip(self.trim.is_some()) else { return };
        let (stopping, blurred) = (job.cancel.is_cancelled(), job.errand.blurred());
        let (mut right, mut left) = (rect.right() - 14.0, rect.left() + 14.0);
        let mut place = |wide: f32| {
            let at = Rect::from_min_max(pos2(right - wide, rect.top() + 13.0), pos2(right, rect.top() + 41.0));
            right = at.left() - 8.0;
            at
        };
        let (mut show, mut doubted) = (false, None);
        if job.doubted && !stopping {
            let (stop, keep) = (place(64.0), place(theme::button_width(ui, "Keep Going", 64.0)));
            if theme::button_at(ui, keep, Id::unique("job-keep"), "Keep Going", Fill::Light, true).clicked() {
                doubted = Some(false);
            }
            if theme::button_at(ui, stop, Id::unique("job-stop"), "Stop", Fill::Quiet, true).clicked() {
                job.cancel.cancel();
            }
        } else {
            let (cancel, shown) = (place(64.0), blurred.is_some().then(|| place(64.0)));
            if let Some(at) = shown {
                show = theme::button_at(ui, at, Id::unique("job-show"), "Show", Fill::Light, !stopping).clicked();
            }
            if theme::button_at(ui, cancel, Id::unique("job-cancel"), "Cancel", Fill::Quiet, !stopping).clicked() {
                // minutes of work, and right beside another button
                match blurred {
                    Some(_) => doubted = Some(true),
                    None => job.cancel.cancel(),
                }
            }
        }
        if let Some((look, _)) = &job.look {
            // what comes out of it, while it does
            let place = Rect::from_min_size(rect.min + vec2(10.0, 9.0), vec2(64.0, 36.0));
            ui.painter().add(RectShape::filled(place, 4.0, Color32::WHITE).with_texture(look.id(), theme::crop(look.resolution_vec2(), place.size())));
            left = place.right() + 10.0;
        }
        let line = |y: f32| Rect::from_min_max(pos2(left, rect.top() + y), pos2(right - 2.0, rect.top() + y + 18.0));
        let title = if stopping { "Cancelling" } else if job.doubted { "Stop Blur?" } else { job.title.as_str() };
        theme::fading_text(ui.painter(), line(9.0), title, theme::strong(13.0), T1);
        let facts = job.progress() + &self.jobs.behind();
        theme::figures(ui.painter(), pos2(line(28.0).left(), line(28.0).center().y), &facts, &theme::text(12.0), T2);
        if !job.file.is_empty() {
            theme::tip(ui.interact(line(9.0).union(line(28.0)), Id::unique("job-file"), Sense::hover()), &job.file, "");
        }
        let track = Rect::from_min_max(pos2(rect.left() + 14.0, rect.bottom() - 11.0), pos2(rect.right() - 14.0, rect.bottom() - 8.0));
        ui.painter().rect_filled(track, 1.5, theme::veil(16.0));
        let share = job.share.unwrap_or(0.0).clamp(0.0, 1.0) as f32;
        if share > 0.0 {
            ui.painter().rect_filled(track.with_max_x(track.left() + track.width() * share), 1.5, T1);
        }
        ui.ctx().request_repaint_after(Duration::from_millis(250));
        let ctx = ui.ctx().clone();
        if let (Some(doubted), Some(job)) = (doubted, &mut self.jobs.long) {
            job.doubted = doubted;
            ctx.request_repaint();
        }
        if let Some((file, part)) = blurred.filter(|_| show) {
            self.show_blur(&ctx, file, part);
        }
    }

    /// What came out of it, unless that is what is playing.
    fn playable<'a>(&self, done: &'a Done) -> Option<&'a Path> {
        done.file.as_deref().filter(|file| self.current() != Some(*file))
    }

    /// Room for all it says, and at least as wide as while it ran.
    fn done_width(&self, ctx: &Context) -> f32 {
        let Some(done) = &self.jobs.done else { return 0.0 };
        let p = ctx.layer_painter(LayerId::background());
        let wide = |text: &str, font| p.layout_no_wrap(text.to_owned(), font, T1).size().x;
        let words = wide(&done.title, theme::strong(13.0)).max(wide(&done.facts, theme::text(12.0)));
        let button = done.button.as_ref().map_or(0.0, |(name, _)| (wide(name, theme::strong(13.0)) + 28.0).max(56.0).ceil() + 4.0);
        let icons = if done.plays() || self.playable(done).is_some() { 64.0 } else { 32.0 };
        (14.0 + if done.file.is_some() { 28.0 } else { 0.0 } + words.min(240.0) + 6.0 + button + icons + 8.0).ceil().max(320.0)
    }

    fn draw_done(&mut self, ui: &mut Ui, rect: Rect) {
        let Some(done) = &self.jobs.done else { return };
        // from the right, but drawn from the left: Tab goes the same way
        let mut right = rect.right() - 8.0;
        let mut place = |width: f32, gap: f32| {
            let at = Rect::from_min_max(pos2(right - width, rect.center().y - 14.0), pos2(right, rect.center().y + 14.0));
            right = at.left() - gap;
            at
        };
        let close = place(28.0, 4.0);
        let next = done.button.as_ref().map(|(name, what)| (place(theme::button_width(ui, name, 56.0), 4.0), *name, what));
        // beside Play, the way to where the file is
        let shows = done.plays();
        let play = done.file.as_deref().filter(|_| shows).or(self.playable(done)).map(|file| (place(28.0, 4.0), file));
        right -= 6.0;
        let (mut over, mut chosen) = (false, None);
        if let Some((at, file)) = play {
            if shows {
                if theme::tip(theme::icon_button(ui, at, Id::unique("job-folder"), SHOW_IN_FOLDER, icons::folder), SHOW_IN_FOLDER, "").clicked() {
                    chosen = Some(Do::Show(file.to_owned()));
                }
            } else if theme::tip(theme::icon_button(ui, at, Id::unique("job-play"), "Play", icons::play), "Play", "").clicked() {
                chosen = Some(Do::Play(file.to_owned()));
            }
        }
        if let Some((at, name, what)) = next {
            if theme::button_at(ui, at, Id::unique("job-next"), name, Fill::Light, true).clicked() {
                chosen = Some(what.clone());
            }
        }
        over |= theme::icon_button(ui, close, Id::unique("job-close"), "Close", icons::close).clicked();
        let mut left = rect.left() + 14.0;
        if let Some(file) = done.file.as_ref().filter(|_| native::DRAGS_OUT) {
            if drag_file(ui, "job-file-out", pos2(left + 9.0, rect.center().y)) {
                self.native.drag_out(std::slice::from_ref(file));
            }
            left += 28.0;
        }
        let line = |y: f32| Rect::from_min_max(pos2(left, rect.top() + y), pos2(right, rect.top() + y + 18.0));
        theme::fading_text(ui.painter(), line(6.0), &done.title, theme::strong(13.0), T1);
        theme::fading_text(ui.painter(), line(24.0), &done.facts, theme::text(12.0), T2);
        let words = Rect::from_min_max(pos2(left, rect.top()), pos2(right, rect.bottom()));
        if !done.facts.is_empty() {
            theme::tip(ui.interact(words, Id::unique("job-facts"), Sense::hover()), &done.facts, "");
        }
        if let Some(what) = chosen {
            over |= !matches!(what, Do::Copy(..) | Do::Show(_));
            let ctx = ui.ctx().clone();
            self.act(&ctx, what);
        }
        if over {
            self.jobs.done = None;
        }
    }

    fn draw_toast(&mut self, ctx: &Context, f: &Facts, top: &mut f32) {
        let (ghost, glass, order) = (Id::unique("toast-ghost"), self.glass(), self.order(f));
        let Some(toast) = &mut self.toast else { return motion::ghost(ctx, ghost, None, 0.11) };
        // a window at rest draws once a second: whatever came between was no time to read in
        let passed = toast.seen.elapsed().min(Duration::from_secs(1));
        toast.seen = Instant::now();

        // measured first: it hangs from its middle
        let font = theme::text(13.0);
        let p = ctx.layer_painter(LayerId::background());
        let words = p.layout_no_wrap(toast.text.clone(), font.clone(), T1).size().x;
        let actions: Vec<f32> = toast.actions.iter().map(|(name, what)| p.layout_no_wrap((*name).to_owned(), word_font(what), T1).size().x + 16.0).collect();
        let file = toast.actions.iter().find_map(|(_, what)| if let Do::Copy(path, _) = what { Some(path.clone()) } else { None }).filter(|_| native::DRAGS_OUT);
        let before = if file.is_some() { 26.0 } else { 0.0 };
        let after: f32 = if actions.is_empty() { 14.0 } else { actions.iter().sum::<f32>() + 22.0 };
        let width = (14.0 + before + words + after).min(f.window.width() - 32.0).ceil();
        let mut rect = Rect::from_min_size(pos2((f.window.center().x - width / 2.0).round(), *top), vec2(width, 36.0));
        if self.panel.is_some() {
            // it answers something done in the dialog, and so mustn't lie on it
            rect = rect.translate(vec2(0.0, f.window.bottom() - 44.0 - rect.top()));
        } else {
            *top = rect.bottom() + 8.0;
        }
        let hovered = f.pointer.is_some_and(|at| rect.contains(at));
        if !hovered {
            let slower = if f.active || toast.actions.is_empty() { 1 } else { PATIENT };
            toast.left = toast.left.saturating_sub(passed / slower);
        }
        if toast.left.is_zero() {
            self.toast = None;
            return motion::ghost(ctx, ghost, None, 0.11);
        }
        ctx.request_repaint_after(toast.left.min(Duration::from_secs(1)));

        let come = (toast.since.elapsed().as_secs_f32() / 0.16).min(1.0);
        let come = 1.0 - (1.0 - come).powi(3);
        let drop = if motion::reduced(ctx) { 0.0 } else { 6.0 * (come - 1.0) };
        if come < 1.0 {
            ctx.request_repaint();
        }
        let mut chosen = None;
        let (toast, native) = (&*toast, self.native);
        let layer = float(ctx, order, "toast", rect.translate(vec2(0.0, drop)), come, glass, 10, |ui| {
            let rect = rect.translate(vec2(0.0, drop));
            let mut left = rect.left() + 14.0;
            if let Some(file) = &file {
                if drag_file(ui, "toast-file-out", pos2(left + 8.0, rect.center().y)) {
                    native.drag_out(std::slice::from_ref(file));
                }
                left += before;
            }
            let room = Rect::from_min_max(pos2(left, rect.top()), pos2(rect.right() - after, rect.bottom()));
            let shown = theme::fading_text(ui.painter(), room.expand2(vec2(0.5, 0.0)), &toast.text, font, T1);
            if shown < words {
                theme::tip(ui.interact(room, Id::unique("toast-text"), Sense::hover()), &toast.text, "");
            }
            let mut x = rect.right() - after + 12.0;
            for (i, ((name, what), width)) in toast.actions.iter().zip(&actions).enumerate() {
                let button = Rect::from_min_size(pos2(x + 2.0, rect.top() + 4.0), vec2(width - 1.0, 28.0));
                x += width;
                if word_button(ui, button, name, what, i == 0) {
                    chosen = Some(what.clone());
                }
            }
        });
        motion::ghost(ctx, ghost, Some(layer), 0.11);
        if let Some(what) = chosen {
            // it has done its work, unless there is more to do with the file
            if !matches!(what, Do::Copy(..)) {
                self.toast = None;
            }
            self.act(ctx, what);
        }
    }

    fn draw_pill(&mut self, ctx: &Context, f: &Facts, top: f32) {
        let ghost = Id::unique("pill-ghost");
        let opened = self.clip.as_ref().filter(|_| self.transport.is_opening()).map(|c| c.asked);
        let opening = opened.is_some_and(|since| since.elapsed() > files::SOON);
        let slow = self.asked.iter().find(|asked| asked.since.elapsed() > files::SOON).map(|asked| asked.what);
        // asked for in every frame: one that comes sooner, for the mouse say, makes egui forget about it
        if let Some(wait) = self.asked.iter().map(|asked| asked.since).chain(opened).filter_map(|since| files::SOON.checked_sub(since.elapsed())).min() {
            ctx.request_repaint_after(wait + Duration::from_millis(1));
        }
        if self.pill.as_ref().is_some_and(|pill| pill.until <= f.now) {
            self.pill = None;
        }
        let text = match &self.pill {
            Some(pill) => pill.text.clone().unwrap_or_else(|| clock(self.transport.now().position, Detail::Exact)),
            None if opening => "Opening".to_owned(),
            None => match slow {
                Some(what) => what.to_owned(),
                None => return motion::ghost(ctx, ghost, None, 0.20),
            },
        };
        if let Some(pill) = &self.pill {
            ctx.request_repaint_after(Duration::from_secs_f64((pill.until - f.now).max(0.0) + 0.001));
        }
        let font = theme::text(13.0);
        let width = theme::figures_width(&ctx.layer_painter(LayerId::background()), &text, &font);
        let size = vec2((width + 28.0).ceil().min(f.window.width() - 32.0), 30.0);
        let rect = Rect::from_min_size(pos2((f.window.center().x - size.x / 2.0).round(), top), size);
        let layer = float(ctx, self.order(f), "pill", rect, 1.0, self.glass(), 15, |ui| {
            if width + 28.0 <= rect.width() + 1.0 {
                theme::figures(ui.painter(), pos2(rect.center().x - width / 2.0, rect.center().y), &text, &font, T1);
            } else {
                theme::fading_text(ui.painter(), rect.shrink2(vec2(14.0, 0.0)), &text, font, T1);
            }
        });
        motion::ghost(ctx, ghost, Some(layer), 0.20);
    }
}

/// A raised pane at `rect`, over the picture and its controls.
fn float(ctx: &Context, order: Order, name: &str, rect: Rect, alpha: f32, glass: bool, radius: u8, add: impl FnOnce(&mut Ui)) -> LayerId {
    let area = Area::new(Id::unique(name)).order(order).fixed_pos(rect.min).constrain(false).sense(Sense::hover());
    let shown = area.show(ctx, |ui| {
        ui.set_opacity(alpha);
        ui.allocate_rect(rect, GROUND);
        // its edge is drawn around what it is given
        ui.painter().add(theme::pane(glass, Pane::Raised).corner_radius(radius).paint(rect.shrink(1.0)));
        add(ui);
    });
    shown.response.layer_id
}

fn word_font(what: &Do) -> egui::FontId {
    if matches!(what, Do::Finish { .. }) { theme::text(13.0) } else { theme::strong(13.0) }
}

/// A word that does something, with the room of a button. The first of them looks like one.
fn word_button(ui: &mut Ui, rect: Rect, name: &str, what: &Do, first: bool) -> bool {
    let response = ui.interact(rect, Id::unique(("toast", name)), Sense::click());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, name));
    let [rest, over, down] = if first { [10.0, 18.0, 24.0] } else { [0.0, 12.0, 18.0] };
    ui.painter().rect_filled(rect, 6.0, theme::veiled(ui, &response, rest, over, down));
    let color = if matches!(what, Do::Finish { .. }) && !response.hovered() { T2 } else { T1 };
    ui.painter().text(rect.center(), Align2::CENTER_CENTER, name, word_font(what), color);
    theme::focus_ring(ui, &response, rect, 6.0);
    response.clicked()
}

/// The file itself, to drag into a chat or a folder. Says when it is pulled.
fn drag_file(ui: &mut Ui, name: &str, center: Pos2) -> bool {
    let rect = Rect::from_center_size(center, vec2(24.0, 28.0));
    let response = ui.interact(rect, Id::unique(name), GROUND).on_hover_cursor(CursorIcon::Grab);
    let color = if response.hovered() { T1 } else { T2 };
    icons::file(ui.painter(), center, color);
    theme::tip(response, "Drag File", "").drag_started()
}
