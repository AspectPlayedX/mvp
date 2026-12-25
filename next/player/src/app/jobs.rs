//! What runs beside the player, and how the player answers. Cutting, fitting and uploading go on in a strip at the top
//! while the clip stays usable; what a key has done is said in a pill; what has become of something, in a toast.

mod back;

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, TryRecvError};
use std::time::{Duration, Instant};

use eframe::egui::epaint::RectShape;
use eframe::egui::{self, pos2, vec2, Align2, Area, Color32, Context, CursorIcon, Id, LayerId, Order, Pos2, Rect, Sense, TextureHandle, Ui};
use recoder::{BlurConfig, Canceller, CutOptions, Part};

use super::picked::clips;
use super::sound::Heard;
use super::files::{Deeds, RESTORE_FIRST};
use super::{files, Facts, Player};
use crate::chosen::same_file;
use crate::clock::{clock, length, Detail};
use crate::features::Feature;
use crate::folder::{in_bin, Paths};
use crate::input::GROUND;
use crate::library::rebased;
use crate::native::{self, Progress};
use crate::panels::Render;
use crate::theme::{self, Fill, Pane, T1, T2};
use crate::transport::Now;
use crate::trim::Trim;
use crate::upload::Shared;
use crate::work::{self, Back, Made, Msg, Step, Swap};
use crate::{icons, motion, panels, shell};

pub use back::Replaced;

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

/// What moves files may come up where another button was a moment ago, and doesn't take a click meant for that.
const LANDED: Duration = Duration::from_millis(500);

/// The picture in the strip is a small one, and changes this seldom.
const GLANCE: Duration = Duration::from_millis(250);

const CUT_FAILED: &str = "Cut Failed";
const FIT_FAILED: &str = "Fit Failed";
const LATER: &str = "Original Still Needed · Replaced Later";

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
    Gif,
    /// What came out has taken the place of the clip it was made of, and is opened if that one was.
    Replace,
    /// The same with what was made before.
    Exchange,
    /// These are taken back.
    Undo(Vec<Replaced>),
}

/// Something to be done, once it is its turn.
#[derive(Clone)]
pub struct Errand {
    input: Option<PathBuf>,
    steps: Vec<Step>,
    then: Then,
    /// for whoever has asked and wants to know how it is getting on
    ticket: u64,
    /// when that was. Several that were asked for together have this in common, and are taken back together
    asked: Instant,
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

    /// The clips something is made of, each of them once, and whether it begins somewhere else than the first one does.
    fn sources(&self) -> (Vec<PathBuf>, bool) {
        let from = |part: &Part| part.range.is_some();
        match self.steps.first() {
            Some(Step::Cut(cut)) => (vec![cut.source.clone()], true),
            Some(Step::Vertical { part, .. }) => (vec![part.source.clone()], from(part)),
            Some(Step::Gif(gif)) => (vec![gif.source.clone()], gif.range.is_some()),
            Some(Step::Merge { parts, .. }) => {
                let mut clips: Vec<PathBuf> = Vec::new();
                for part in parts {
                    if !clips.iter().any(|clip| same_file(clip, &part.source)) {
                        clips.push(part.source.clone());
                    }
                }
                (clips, parts.first().is_some_and(from))
            }
            _ => (self.input.iter().cloned().collect(), false),
        }
    }

    /// Whether a cut is what was asked for, and not just the first step of something else.
    fn is_cut(&self) -> bool {
        matches!(self.then, Then::Cut { .. } | Then::Replace) && matches!(self.steps.first(), Some(Step::Cut(_)))
    }

    /// Whether files only change places.
    fn is_exchange(&self) -> bool {
        matches!(self.then, Then::Exchange | Then::Undo(_))
    }

    /// What is to change places.
    fn swaps(&self) -> &[Swap] {
        let swaps = |step| if let &Step::Exchange(ref swaps) = step { Some(&swaps[..]) } else { None };
        self.steps.iter().find_map(swaps).unwrap_or_default()
    }

    /// Whether what it makes takes the place of a clip in the end.
    fn replaces(&self) -> bool {
        self.steps.iter().any(|step| matches!(step, Step::Replace { .. }))
    }

    /// Whether it needs this file as it is.
    fn reads(&self, file: &Path) -> bool {
        let is = |source: &Path| same_file(source, file);
        self.input.as_deref().is_some_and(is)
            || self.steps.iter().any(|step| match step {
                Step::Cut(cut) => is(&cut.source),
                Step::Merge { parts, .. } => parts.iter().any(|part| is(&part.source)),
                Step::Vertical { part, .. } => is(&part.source),
                Step::Gif(gif) => is(&gif.source),
                _ => false,
            })
    }

    /// The files that aren't there any more, or are something else, once it is over.
    fn moves(&self) -> Vec<&Path> {
        let all = self.steps.iter().flat_map(|step| match step {
            Step::Replace { original, .. } => vec![original.as_path()],
            Step::Exchange(swaps) => swaps.iter().flat_map(|swap| swap.originals.iter().chain([&swap.made.file])).map(PathBuf::as_path).collect(),
            Step::GoBack(all) => all.iter().flat_map(|back| back.places().chain(back.binned().map(|(data, _)| data))).collect(),
            _ => Vec::new(),
        });
        all.collect()
    }

    /// Whether this is one of those.
    fn takes(&self, file: &Path) -> bool {
        self.moves().iter().any(|moved| same_file(moved, file))
    }

    /// Whether one of the two takes a file away that the other has to do with.
    fn disturbs(&self, other: &Errand) -> bool {
        self.moves().iter().any(|file| other.reads(file) || other.takes(file)) || other.moves().iter().any(|file| self.reads(file))
    }

    fn parts(&mut self) -> impl Iterator<Item = &mut Part> {
        self.steps.iter_mut().flat_map(|step| match step {
            Step::Merge { parts, .. } => &mut parts[..],
            Step::Vertical { part, .. } => std::slice::from_mut(part),
            _ => &mut [],
        })
    }

    /// Every file it is about.
    fn files(&mut self) -> Vec<&mut PathBuf> {
        let mut files: Vec<&mut PathBuf> = self.input.iter_mut().collect();
        for step in &mut self.steps {
            match step {
                Step::Cut(cut) => files.push(&mut cut.source),
                Step::Merge { parts, .. } => files.extend(parts.iter_mut().map(|part| &mut part.source)),
                Step::Vertical { part, .. } => files.push(&mut part.source),
                Step::Gif(gif) => files.push(&mut gif.source),
                Step::Replace { original, .. } => files.push(original),
                Step::Exchange(swaps) => files.extend(swaps.iter_mut().flat_map(files_of)),
                _ => {}
            }
        }
        if let Then::Cut { source, .. } = &mut self.then {
            files.push(source);
        }
        files
    }

    /// Whether it encodes, which can take minutes.
    fn is_long(&self) -> bool {
        !self.is_cut() && !self.is_exchange() || self.steps.iter().any(|step| matches!(step, Step::Fit { .. }))
    }
}

fn files_of(swap: &mut Swap) -> impl Iterator<Item = &mut PathBuf> {
    swap.originals.iter_mut().chain([&mut swap.made.file])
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
    /// that was granted: whoever comes now has to wait until it is over
    moving: bool,
    /// what has its place, what that was called before, how to go back, and whether the player has heard of it yet
    replaced: Vec<(Swap, PathBuf, Option<Box<Back>>)>,
    settled: usize,
    /// the same the other way round: which have gone back, and where to; and which have not, why, and whether to try again
    returned: Vec<(usize, Option<PathBuf>)>,
    stays: Vec<(usize, String, bool)>,
    /// originals that had to stay, and why
    kept: Vec<(PathBuf, String)>,
    over: bool,
}

impl Job {
    fn new(rx: Receiver<Msg>, cancel: Canceller, errand: Errand) -> Job {
        let (title, now) = (String::new(), Instant::now());
        let (replaced, returned, stays, kept) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        Job { rx, cancel, errand, title, file: String::new(), since: now, began: now, share: None, look: None, watched: false, doubted: false, error: None, made: None, uploaded: None, let_go: None, moving: false, replaced, settled: 0, returned, stays, kept, over: false }
    }

    /// Take in what the worker has said. No `ctx`: nobody is looking any more.
    fn poll(&mut self, ctx: Option<&Context>) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                Msg::Stage { title, file } => {
                    // putting the file in its place is no work of its own, and begins where the bar is full
                    self.share = self.share.filter(|_| self.errand.replaces()).map(|_| 1.0);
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
                Msg::Replaced { swap, was, back } => self.replaced.push((swap, was, back)),
                Msg::Kept { file, why } => self.kept.push((file, why)),
                Msg::Returned { which, to } => self.returned.push((which, to)),
                Msg::Stays { which, why, again } => self.stays.push((which, why, again)),
                Msg::Finished => self.over = true,
            }
        }
    }

    /// What has gone back since the last call, and where to.
    fn newly_returned(&mut self) -> Vec<(Replaced, Option<PathBuf>)> {
        let Then::Undo(all) = &self.errand.then else { return Vec::new() };
        let new = self.returned[self.settled..].iter().map(|(which, to)| (all[*which].clone(), to.clone())).collect();
        self.settled = self.returned.len();
        new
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
    /// each takes the place of what it was made of
    Replace(Vec<Swap>),
    Retry(Errand),
    /// what was asked for then
    Undo(Instant),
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
#[derive(Clone)]
pub struct Stopped {
    file: PathBuf,
    at: f64,
    playing: bool,
    trim: Option<Trim>,
}

/// A job that is over, until it is closed or has been seen.
struct Done {
    title: String,
    facts: String,
    /// the first one is what is most likely wanted
    buttons: Vec<(&'static str, Do)>,
    /// can be dragged out of the window, into a chat for example
    file: Option<PathBuf>,
    failed: bool,
    /// somebody has looked at the window since
    seen: bool,
    since: Instant,
}

/// Whether that puts a file in the place of another one.
fn replaces(what: &Do) -> bool {
    matches!(what, Do::Replace(_))
}

/// Whether it moves files, the other way round too.
fn moves(what: &Do) -> bool {
    replaces(what) || matches!(what, Do::Undo(_))
}

/// Whether one of them puts a file in the place of another one.
fn can_replace(buttons: &[(&'static str, Do)]) -> bool {
    buttons.iter().any(|(_, what)| replaces(what))
}

/// Whether there is more to do with the files after that, and so the buttons stay.
fn leaves_more(buttons: &[(&'static str, Do)], what: &Do) -> bool {
    matches!(what, Do::Copy(..)) || matches!(what, Do::CopyAll(_) | Do::Show(_)) && buttons.iter().any(|(_, what)| moves(what))
}

fn only_what_can_be_undone(buttons: &mut Vec<(&'static str, Do)>, deeds: &Deeds) {
    buttons.retain(|(_, what)| !matches!(what, Do::Undo(when) if !deeds.has(*when)));
}

/// Whoever plays what was made is likely to want it in the original's place after that: only Play has done its work then.
fn play_first(buttons: &mut Vec<(&'static str, Do)>, what: &Do) -> bool {
    let more = matches!(what, Do::Play(_)) && can_replace(buttons);
    if more {
        buttons.retain(|(_, what)| !matches!(what, Do::Play(_)));
    }
    more
}

/// The button that puts all of these in their places.
fn replace_button(swaps: Vec<Swap>) -> (&'static str, Do) {
    let clips: usize = swaps.iter().map(|swap| swap.originals.len()).sum();
    (if clips > 1 { panels::REPLACE_ALL } else { panels::REPLACE }, Do::Replace(swaps))
}

/// "Original Replaced", or "2 Of 3 Originals Replaced".
fn how_many(count: usize, of: usize) -> String {
    match (count, of) {
        (_, 1) => "Original Replaced".into(),
        _ if count == of => format!("{of} Originals Replaced"),
        _ => format!("{count} Of {of} Originals Replaced"),
    }
}

/// For which clip something didn't work, and why: some reasons name it themselves, though maybe with a capital by now.
fn whose(file: &Path, why: &str) -> String {
    if why.to_lowercase().starts_with(&work::file_name(file).to_lowercase()) { why.to_owned() } else { format!("{}: {why}", crate::folder::name(file)) }
}

/// Several clips that were asked for together.
#[derive(Default)]
struct Batch {
    asked: Option<Instant>,
    of: usize,
    made: Vec<Made>,
    /// those of them that could still take the place of their clip
    swaps: Vec<Swap>,
    /// how many have done so, and how many didn't have to be made
    replaced: usize,
    unchanged: usize,
}

impl Batch {
    /// Whether this is about one of them.
    fn has(&self, swap: &Swap) -> bool {
        self.made.iter().any(|made| made.file == swap.made.file)
    }

    /// It was one of them, and that has been taken back.
    fn lose(&mut self, file: &Path) {
        if let Some(place) = self.made.iter().position(|made| made.file == file) {
            self.made.remove(place);
            self.of -= 1;
            self.replaced = self.replaced.saturating_sub(1);
        }
    }

    /// What there is to say about them now that all are done, but for those that wait among these to be put in their places.
    fn says<'a>(&self, jobs: impl Iterator<Item = &'a Errand>) -> (String, String) {
        let late = jobs.flat_map(Errand::swaps).filter(|swap| self.has(swap)).count();
        let (of, count) = (self.of, self.made.len());
        let mut facts = recoder::human_size(self.made.iter().map(|made| made.size).sum());
        let title = match self.replaced {
            0 if count == of => format!("{} Fitted", clips(of)),
            0 => format!("{count} Of {of} Clips Fitted"),
            replaced => {
                if self.unchanged > 0 {
                    facts += &format!(" · {} Already {}", self.unchanged, if self.unchanged == 1 { "Fits" } else { "Fit" });
                }
                how_many(replaced, of - self.unchanged - late)
            }
        };
        if late > 0 {
            facts += &format!(" · {late} Replaced Later");
        }
        (title, facts)
    }
}

impl Done {
    /// Whether its button plays what came out of it.
    fn plays(&self) -> bool {
        matches!(self.buttons.first(), Some((_, Do::Play(_))))
    }
}

#[derive(Default)]
pub struct Jobs {
    /// Cuts take no turns, nor do files that change places: they are quick, and something else may take minutes.
    cut: Option<Job>,
    long: Option<Job>,
    waiting: VecDeque<Errand>,
    /// the last one given out
    ticket: u64,
    /// the ticket of the one that has just ended, and how that went; None: it was called off
    ended: Option<(u64, Option<Result<String, String>>)>,
    /// what puts the last blur in the place of its clip, that one's ticket, and what there is to say about it
    exchange: Option<(u64, String, Do)>,
    batch: Batch,
    done: Option<Done>,
    /// what is to be said once the word that is up has gone, the last of them first
    aside: Vec<(String, Vec<(&'static str, Do)>)>,
    /// the last one came to nothing, wherever that has been said
    failed: bool,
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
        let does = match job.title.as_str() {
            "Fitting" => "Fitting",
            _ if matches!(job.errand.then, Then::Undo(_)) => "Undoing",
            _ if job.errand.is_exchange() => "Replacing",
            _ => "Cutting",
        };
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
        let Some((_, went)) = self.ended.as_ref().filter(|(ended, _)| *ended == ticket) else {
            // something else has ended since
            return self.exchange.as_ref().filter(|(of, ..)| *of == ticket).map(|(_, facts, _)| Render::Done(facts));
        };
        Some(match went.as_ref()? {
            Ok(facts) => Render::Done(facts),
            Err(why) => Render::Failed(why),
        })
    }

    /// What a finished blur can still be used for.
    pub fn exchange_of(&self, ticket: u64) -> Option<Do> {
        self.exchange.as_ref().filter(|(of, ..)| *of == ticket).map(|(.., what)| what.clone())
    }

    /// The render of this file, or of that part of it, that is under way or waits for its turn.
    pub fn blurring(&self, file: &Path, part: Option<&CutOptions>) -> Option<(u64, BlurConfig)> {
        let all = self.long.iter().map(|job| &job.errand).chain(&self.waiting);
        all.filter_map(|errand| Some((errand.ticket, errand.blurs(file, part)?.clone()))).next()
    }

    /// What only reads a clip was asked for while that was as it is now, and has its turn before whatever replaces it. Files
    /// change places as soon as nobody needs them any more.
    fn queue(&mut self, errand: Errand) {
        let place = if errand.is_exchange() {
            self.waiting.iter().rposition(|other| errand.disturbs(other)).map_or(0, |last| last + 1)
        } else {
            let first = self.waiting.iter().position(|other| errand.moves().is_empty() && errand.disturbs(other));
            first.unwrap_or(self.waiting.len())
        };
        self.waiting.insert(place, errand);
    }

    /// The next one, if it can begin.
    fn next(&mut self) -> Option<Errand> {
        let moving = self.cut.as_ref().filter(|job| job.moving || job.errand.is_exchange() || self.waiting.front().is_some_and(Errand::is_exchange));
        let waits = moving.is_some_and(|job| self.waiting.front().is_some_and(|next| job.errand.disturbs(next)));
        if self.long.is_some() || waits { None } else { self.waiting.pop_front() }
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

    fn moving(&self) -> impl Iterator<Item = &Job> {
        [&self.cut, &self.long].into_iter().flatten().filter(|job| job.moving || job.errand.is_exchange())
    }

    /// Files are changing places, or about to.
    pub fn is_replacing(&self) -> bool {
        self.moving().next().is_some()
    }

    /// Whether one of these does, or lies in one of these folders.
    pub fn is_moving(&self, files: &[PathBuf]) -> bool {
        let is = |place: &&Path| files.iter().any(|file| rebased(place, file, file).is_some());
        self.moving().filter(|job| !job.over).any(|job| job.errand.moves().iter().any(is))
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
        !self.failed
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
    /// since when its buttons are where they are
    landed: Instant,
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

/// What didn't work. `step` is what it was at.
fn failure(errand: &Errand, step: &str) -> &'static str {
    match (&errand.then, step) {
        (Then::Share, _) => "Upload Failed",
        (_, "Cutting") => CUT_FAILED,
        (_, "Fitting") => FIT_FAILED,
        (_, "Re-encoding") => "Re-encode Failed",
        (_, "Blurring") => "Blur Failed",
        (_, "Upscaling") => "Upscale Failed",
        (_, "Merging") => "Merge Failed",
        (_, "Cropping") => "Crop Failed",
        (_, "Exporting GIF") => "GIF Failed",
        _ => "Replace Failed",
    }
}

/// As many of the facts in it as there is room for: rather one fewer than half of one.
fn what_fits(text: &str, room: f32, wide: impl Fn(&str) -> f32) -> &str {
    let mut text = text;
    while let Some((less, _)) = text.rsplit_once(" · ").filter(|_| wide(text) > room) {
        text = less;
    }
    text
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
        let before = self.toast.replace(Toast { text, actions, since, left: Duration::from_secs_f64(seconds * patience), seen: now, landed: now });
        // what offers to replace a file isn't lost to a word about something else
        self.jobs.aside.extend(before.filter(|toast| can_replace(&toast.actions)).map(|toast| (toast.text, toast.actions)));
    }

    /// What was said last has been answered. An offer to replace a file hasn't.
    pub(super) fn hush(&mut self) {
        self.toast.take_if(|toast| !can_replace(&toast.actions));
    }

    /// Whether there is anything here to point at.
    pub(super) fn has_offers(&self) -> bool {
        self.toast.is_some() || self.jobs.alpha > 0.0
    }

    /// Whether anything here is on screen.
    pub(super) fn has_notices(&self) -> bool {
        self.has_offers() || self.pill.is_some()
    }

    /// These offers aren't made any more.
    pub(super) fn withdraw(&mut self, which: impl Fn(&Do) -> bool) {
        let made = |buttons: &[(&'static str, Do)]| buttons.iter().any(|(_, what)| which(what));
        self.jobs.done.take_if(|done| made(&done.buttons));
        self.toast.take_if(|toast| made(&toast.actions));
        self.jobs.aside.retain(|(_, actions)| !made(actions));
    }

    /// Nothing offers to take back what can't be any more. Whatever else was offered along with that still is.
    pub(super) fn withdraw_undone(&mut self) {
        let toasts = self.toast.iter_mut().map(|toast| &mut toast.actions).chain(self.jobs.aside.iter_mut().map(|(_, actions)| actions));
        let all = self.jobs.done.iter_mut().map(|done| &mut done.buttons).chain(toasts);
        all.for_each(|buttons| only_what_can_be_undone(buttons, &self.deeds));
    }

    /// The same kind of thing for several clips, one after the other. They are told of together.
    pub(super) fn run_all(&mut self, ctx: &Context, all: Vec<(PathBuf, Step)>, replace: bool) {
        if !self.is_batch_running() {
            self.jobs.batch = Batch::default();
        }
        let asked = *self.jobs.batch.asked.get_or_insert_with(Instant::now);
        self.jobs.batch.of += all.len();
        for (file, step) in all {
            let place = replace.then(|| Step::Replace { original: file.clone(), part: false });
            let errand = self.errand(Some(file), [step].into_iter().chain(place).collect(), Then::FitAll, asked);
            self.take_on(ctx, errand);
        }
    }

    fn is_batch_running(&self) -> bool {
        let ours = |errand: &Errand| matches!(errand.then, Then::FitAll);
        self.jobs.waiting.iter().any(ours) || self.jobs.long.as_ref().is_some_and(|job| ours(&job.errand))
    }

    /// The ticket is for `Jobs::render_of`.
    pub(super) fn run(&mut self, ctx: &Context, input: Option<PathBuf>, steps: Vec<Step>, then: Then) -> u64 {
        let errand = self.errand(input, steps, then, Instant::now());
        let ticket = errand.ticket;
        self.take_on(ctx, errand);
        ticket
    }

    fn errand(&mut self, input: Option<PathBuf>, steps: Vec<Step>, then: Then, asked: Instant) -> Errand {
        self.jobs.ticket += 1;
        Errand { input, steps, then, ticket: self.jobs.ticket, asked }
    }

    /// Each takes the place of what it was made of.
    fn exchange(&mut self, ctx: &Context, swaps: Vec<Swap>, asked: Instant) {
        // whatever offers the same: by now it has been done
        let ours = |other: &Swap| swaps.iter().any(|swap| swap.made.file == other.made.file);
        let same = |what: &Do| matches!(what, Do::Replace(others) if others.iter().any(ours));
        self.jobs.exchange.take_if(|(.., what)| same(what));
        self.withdraw(same);
        let errand = self.errand(None, vec![Step::Exchange(swaps)], Then::Exchange, asked);
        self.take_on(ctx, errand);
    }

    fn take_on(&mut self, ctx: &Context, mut errand: Errand) {
        if errand.files().iter().any(|file| in_bin(file)) {
            // whatever is made there has no note about it, and nobody would find it
            return self.tell(RESTORE_FIRST);
        }
        self.jobs.failed = false;
        let all = self.jobs.long.iter().map(|job| &job.errand).chain(&self.jobs.waiting);
        let needed = errand.is_exchange() && all.into_iter().any(|other| errand.disturbs(other));
        if (errand.is_cut() || errand.is_exchange()) && self.jobs.cut.is_none() && !needed {
            // a second try
            self.jobs.done.take_if(|done| done.buttons.is_empty() && [CUT_FAILED, FIT_FAILED].contains(&done.title.as_str()));
            self.jobs.cut = self.start_job(ctx, errand);
            return;
        }
        if needed {
            self.tell(LATER);
        }
        self.jobs.queue(errand);
        if self.jobs.long.is_none() {
            self.jobs.done = None;
            self.start_next(ctx);
        }
    }

    fn start_next(&mut self, ctx: &Context) {
        if let Some(errand) = self.jobs.next() {
            self.jobs.long = self.start_job(ctx, errand);
        }
    }

    fn start_job(&mut self, ctx: &Context, mut errand: Errand) -> Option<Job> {
        let tools = self.tools.get()?;
        let cancel = Canceller::default();
        // as loud as they are by now: what has replaced a clip meanwhile was made that way
        errand.parts().for_each(|part| part.levels = self.hearing.levels(&part.source));
        let cut = errand.steps.first().and_then(|step| if let Step::Cut(cut) = step { Some(&cut.source) } else { None });
        let levels = errand.input.as_ref().or(cut).map(|clip| self.hearing.levels(clip)).unwrap_or_default();
        let input = work::Input { file: errand.input.clone(), levels };
        let rx = work::spawn(ctx, tools, &self.encoders, input, errand.steps.clone(), &cancel);
        Some(Job::new(rx, cancel, errand))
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
            Do::Replace(swaps) => self.exchange(ctx, swaps, Instant::now()),
            Do::Retry(errand) => self.take_on(ctx, Errand { asked: Instant::now(), ..errand }),
            Do::Undo(when) => self.undo(ctx, Some(when)),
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
            let (asked, returned) = (job.let_go.take().filter(|_| !job.over), job.newly_returned());
            let (new, when) = (job.replaced.get(job.settled..).unwrap_or_default().to_vec(), job.errand.asked);
            job.settled = job.settled.max(job.replaced.len());
            new.into_iter().for_each(|(swap, was, back)| self.follow(ctx, &swap, &was, back, when));
            returned.into_iter().for_each(|(replaced, to)| self.returned(ctx, &replaced, to.as_deref()));
            if let Some((file, closed)) = asked {
                self.make_way(cut, file, closed);
                continue;
            }
            let slot = if cut { &mut self.jobs.cut } else { &mut self.jobs.long };
            let Some(job) = slot else { continue };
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
            self.start_next(ctx);
            self.finish(ctx, job);
            if !self.undo_next.is_empty() {
                ctx.request_repaint();
            }
        }
    }

    /// A job is about to replace this file. Whoever needs it as it is comes first: a cut is over in a moment, and after whatever
    /// takes longer there is another turn.
    fn make_way(&mut self, cut: bool, file: PathBuf, closed: Sender<()>) {
        let jobs = &mut self.jobs;
        let (job, other) = if cut { (&mut jobs.cut, &jobs.long) } else { (&mut jobs.long, &jobs.cut) };
        let Some(job) = job else { return };
        let read = other.as_ref().is_some_and(|other| other.errand.reads(&file));
        if read && !cut {
            job.let_go = Some((file, closed));
            return;
        }
        let next = |errand: &Errand| errand.reads(&file) && !errand.takes(&file);
        if !job.errand.is_exchange() && (read || jobs.waiting.iter().any(next)) {
            let _ = closed.send(());
            return;
        }
        job.moving = true;
        self.let_go(file, closed);
    }

    /// Something has taken the place of its originals, and is the first of them to whoever knows that one. `was`: what it was
    /// called itself.
    fn follow(&mut self, ctx: &Context, swap: &Swap, was: &Path, back: Option<Box<Back>>, when: Instant) {
        let before = back.map(|back| self.before(*back, swap.part));
        self.settle(swap, was);
        before.into_iter().for_each(|replaced| self.after(when, replaced));
        self.read_again(ctx, &swap.originals.iter().chain([&swap.made.file]).cloned().collect::<Vec<_>>());
        let Some(stopped) = self.stopped.as_ref().map(|stopped| stopped.file.clone()) else { return };
        let from_start = match swap.originals.iter().position(|original| *original == stopped) {
            Some(place) => place > 0 || swap.part,
            None if stopped == was => false,
            None => return,
        };
        if swap.originals.len() > 1 && stopped != was {
            // which of its tracks were heard says nothing about those of all of them
            self.hearing.forget();
        }
        self.come_back(ctx, &stopped, Some(&swap.made.file), true, from_start);
    }

    fn settle(&mut self, swap: &Swap, was: &Path) {
        let Some((original, others)) = swap.originals.split_first() else { return };
        let there = &swap.made.file;
        self.hearing.replaced(original, was, others.is_empty().then_some(&swap.made.levels));
        self.panel.take_if(|panel| panel.ends_with(original, swap.part));
        if swap.part {
            self.watched.leave(original, 0.0);
        }
        let gone = Paths::of(others.iter().map(PathBuf::as_path).chain([was]).filter(|gone| !same_file(gone, there)));
        self.start.gone(&gone);
        self.clips.gone(&gone);
        // in another format it has another ending, and is the same clip to whoever knows it. So is what it was until now
        for old in [original, was].into_iter().filter(|old| old != there) {
            self.relocated(old, there);
        }
        let starred: Vec<_> = others.iter().filter(|file| self.library.is_starred(file)).collect();
        if !starred.is_empty() {
            starred.into_iter().for_each(|file| self.library.star(file, false));
            self.library.star(there, true);
            self.keep_library();
        }
        // there is another picture under the same name now
        for file in [original, there] {
            self.start.forget(file);
            self.clips.forget(file);
        }
    }

    /// `file` is about to go to the Recycle Bin, and something else to take its name: nobody here may have it open then.
    pub(super) fn let_go(&mut self, file: PathBuf, closed: Sender<()>) {
        let now = self.transport.now();
        // one that is only being opened as well: it would have another name by the time it is
        let opening = self.transport.is_opening();
        if (now.loaded || opening) && self.clip.as_ref().is_some_and(|c| same_file(&c.path, &file)) {
            let at = if opening { self.transport.began() } else { now.position };
            self.stopped = Some(Stopped { file: file.clone(), at, playing: !now.paused && !now.ended, trim: self.trim });
            self.keep_sound();
            self.transport.close();
        }
        if let Some(clip) = self.clip.as_mut().filter(|c| same_file(&c.path, &file)) {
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
        if replaced {
            // there is another picture under the same name now
            self.start.forget(original);
            self.clips.forget(original);
        }
        let Some(was) = self.stopped.take() else { return self.look_again(ctx) };
        let old = Some(was.file.as_path()).filter(|path| !replaced && path.exists());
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
        if matches!(job.errand.then, Then::Undo(_)) {
            return self.undone(ctx, job);
        }
        let undo = self.deeds.has(job.errand.asked).then_some(("Undo", Do::Undo(job.errand.asked)));
        if (job.moving || job.errand.is_exchange()) && undo.is_none() {
            self.call_off_undo();
        }
        let Job { errand, cancel, title, error, made, uploaded, replaced: swapped, kept, .. } = job;
        let why = sentence(error.as_deref().unwrap_or("Unexpected Error"));
        let went = match (&made, &error) {
            (_, Some(_)) if cancel.is_cancelled() => None,
            (Some(made), None) => Some(Ok(facts(made))),
            _ => Some(Err(why.clone())),
        };
        self.jobs.ended = Some((errand.ticket, went));
        // a link that has come back counts, even when Cancel was pressed in the same moment
        if let Some(shared) = uploaded {
            ctx.copy_text(shared.url.clone());
            self.done("Link Copied", shared.url.clone(), vec![("Open", Do::OpenLink(shared.url.clone()))], None);
            return self.keep_upload(shared);
        }
        // one of several that had to wait for its turn, while others of them are still being made
        let late = errand.swaps().iter().any(|swap| self.jobs.batch.has(swap));
        if let Some(stopped) = self.stopped.as_ref().map(|stopped| stopped.file.clone()).filter(|file| errand.takes(file)) {
            // nothing has taken its place
            self.come_back(ctx, &stopped, made.as_ref().map(|made| made.file.as_path()), false, false);
        }
        let batch = matches!(errand.then, Then::FitAll);
        if error.is_some() && cancel.is_cancelled() {
            // in the word of the button that was pressed
            self.tell(if matches!(errand.then, Then::Blur) { "Stopped" } else { "Cancelled" });
            return if batch { self.batch_over() };
        }
        // also when it failed: what it has made may be there all the same
        self.look_again(ctx);
        let made = match (made, error) {
            (Some(made), None) => made,
            _ if batch => {
                let says = whose(errand.input.as_deref().unwrap_or(Path::new("")), &why);
                self.offer(format!("{} · {says}", failure(&errand, &title)), Vec::new());
                return self.batch_over();
            }
            _ => return self.failed(&title, &why, errand),
        };
        let (originals, part) = errand.sources();
        let swap = Swap { made: made.clone(), originals, part, meant: errand.replaces() };
        if errand.replaces() && swapped.is_empty() && !made.unchanged {
            // something else needs the original first
            self.exchange(ctx, vec![swap], errand.asked);
            if batch {
                self.jobs.batch.made.push(made);
                self.batch_over();
            }
            return;
        }
        let has_gone = |swap: &&Swap| swapped.iter().any(|(done, ..)| done.made.file == swap.made.file);
        let left: Vec<_> = errand.swaps().iter().filter(|swap| !has_gone(swap)).cloned().collect();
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
            Then::Fit | Then::Replace if made.unchanged => {
                let copy = Do::Copy(made.file.clone(), Heard::default());
                self.done("Already Fits", facts(&made), vec![("Copy", copy)], Some(made.file));
            }
            Then::FitAll => {
                let batch = &mut self.jobs.batch;
                batch.unchanged += usize::from(made.unchanged);
                batch.replaced += swapped.len();
                if swapped.is_empty() && !made.unchanged {
                    batch.swaps.push(swap);
                }
                batch.made.push(made);
                self.batch_over();
            }
            then @ (Then::Fit | Then::Recode | Then::Blur | Then::Upscale | Then::Merge | Then::Vertical) => {
                let play = ("Play", Do::Play(made.file.clone()));
                let (title, first) = match then {
                    Then::Fit => ("Fitted", ("Copy", Do::Copy(made.file.clone(), Heard::default()))),
                    Then::Recode => ("Re-encoded", (shell::SHOW, Do::Show(made.file.clone()))),
                    Then::Blur => ("Blurred", play),
                    Then::Upscale => ("Upscaled", play),
                    Then::Merge => ("Merged", play),
                    _ => ("Cropped", play),
                };
                let says = if matches!(then, Then::Recode) { change(made.size, was) } else { facts(&made) };
                let replace = replace_button(vec![swap]);
                if matches!(then, Then::Blur) {
                    self.jobs.exchange = Some((errand.ticket, says.clone(), replace.1.clone()));
                }
                self.done(title, says, vec![first, replace], Some(made.file));
            }
            // nothing that could take the clip's place
            Then::Gif => {
                let buttons = vec![("Play", Do::Play(made.file.clone())), ("Copy", Do::Copy(made.file.clone(), Heard::default()))];
                self.done("GIF Exported", facts(&made), buttons, Some(made.file));
            }
            // told of together with the others
            Then::Exchange if late => self.jobs.batch.replaced += swapped.len(),
            Then::Replace | Then::Exchange => {
                let (gone, size) = swapped.iter().fold((0, 0), |(gone, size), (swap, ..)| (gone + swap.originals.len(), size + swap.made.size));
                let title = how_many(gone, gone + kept.len());
                let says = kept.first().map_or_else(|| recoder::human_size(size), |(file, why)| whose(file, why));
                let mut buttons: Vec<_> = (!left.is_empty()).then(|| ("Retry", Do::Replace(left))).into_iter().collect();
                if errand.steps.iter().any(|step| matches!(step, Step::Fit { .. })) {
                    buttons.push(("Copy", Do::Copy(made.file.clone(), Heard::default())));
                }
                buttons.extend(undo);
                if self.jobs.done.as_ref().is_some_and(|done| can_replace(&done.buttons)) {
                    // something else waits there for the same
                    return self.offer(format!("{title} · {says}"), buttons);
                }
                self.done(&title, says, buttons, None);
            }
            // it would have ended with a link, and that has been seen to
            Then::Share | Then::Undo(_) => {}
        }
    }

    /// Say so once all of them are done.
    fn batch_over(&mut self) {
        if self.is_batch_running() {
            return;
        }
        let batch = std::mem::take(&mut self.jobs.batch);
        if batch.made.is_empty() {
            return;
        }
        let running = [&self.jobs.cut, &self.jobs.long].into_iter().flatten().map(|job| &job.errand);
        let (title, facts) = batch.says(running.chain(&self.jobs.waiting));
        let Batch { asked, made, swaps, .. } = batch;
        let copy = ("Copy", Do::CopyAll(made.into_iter().map(|made| made.file).collect()));
        let undo = asked.filter(|when| self.deeds.has(*when)).map(|when| ("Undo", Do::Undo(when)));
        self.done(&title, facts, [copy].into_iter().chain((!swaps.is_empty()).then(|| replace_button(swaps))).chain(undo).collect(), None);
    }

    fn done(&mut self, title: &str, facts: String, buttons: Vec<(&'static str, Do)>, file: Option<PathBuf>) {
        self.jobs.failed = false;
        if self.jobs.long.is_some() {
            // the strip belongs to the next one already
            let text = format!("{title} · {facts}");
            if buttons.is_empty() && self.toast.as_ref().is_some_and(|toast| can_replace(&toast.actions)) {
                return self.jobs.aside.push((text, buttons));
            }
            return self.offer(text, buttons);
        }
        self.jobs.done = Some(Done { title: title.into(), facts, buttons, file, failed: false, seen: false, since: Instant::now() });
    }

    /// A file has another name now, and what is offered is still about it.
    pub(super) fn offers_follow(&mut self, old: &Path, new: &Path) {
        let done = self.jobs.done.iter_mut().flat_map(|done| done.buttons.iter_mut().map(|(_, what)| what));
        let toasts = self.toast.iter_mut().map(|toast| &mut toast.actions).chain(self.jobs.aside.iter_mut().map(|(_, actions)| actions));
        let toasts = toasts.flatten().map(|(_, what)| what).chain(self.jobs.exchange.iter_mut().map(|(.., what)| what));
        let offered = done.chain(toasts).flat_map(|what| match what {
            Do::Replace(swaps) => swaps.iter_mut().flat_map(files_of).collect(),
            Do::Play(file) | Do::Show(file) | Do::Copy(file, _) | Do::Fit(file, _) => vec![file],
            Do::Finish { source, cut } => vec![source, cut],
            Do::CopyAll(files) => files.iter_mut().collect(),
            Do::Retry(errand) => errand.files(),
            _ => Vec::new(),
        });
        // so is what waits for its turn, or is told of once there is more of it
        let running = [&mut self.jobs.long, &mut self.jobs.cut].into_iter().flatten().map(|job| &mut job.errand);
        let asked = running.chain(&mut self.jobs.waiting).flat_map(Errand::files);
        let batch = self.jobs.batch.made.iter_mut().map(|made| &mut made.file).chain(self.jobs.batch.swaps.iter_mut().flat_map(files_of));
        for file in offered.chain(asked).chain(batch) {
            rebased(file, old, new).into_iter().for_each(|there| *file = there);
        }
        if let Some(file) = self.jobs.done.as_mut().and_then(|done| done.file.as_mut()) {
            rebased(file, old, new).into_iter().for_each(|there| *file = there);
        }
    }

    /// `step` is what it was at.
    fn failed(&mut self, step: &str, why: &str, errand: Errand) {
        let title = failure(&errand, step);
        // a cut is still marked, and one key away; whatever was to be replaced is to be looked at first
        let again = !errand.is_cut() && !matches!(errand.then, Then::Replace) && !why.starts_with(work::RECYCLED);
        let undo = self.deeds.has(errand.asked).then_some(("Undo", Do::Undo(errand.asked)));
        let retry: Vec<_> = again.then_some(("Retry", Do::Retry(errand))).into_iter().chain(undo).collect();
        // said where the longer jobs say it, until it is closed, unless one of those is there now or something waits there
        let kept = self.jobs.done.as_ref().is_some_and(|done| can_replace(&done.buttons));
        self.jobs.failed = true;
        if self.jobs.long.is_some() || kept {
            return self.offer(format!("{title}: {why}"), retry);
        }
        self.done(title, why.to_owned(), retry, None);
        self.jobs.failed = true;
        self.jobs.done.iter_mut().for_each(|done| done.failed = true);
    }

    /// The player is closing. A cut may finish, which takes a second or two, and so may whatever Windows was asked for;
    /// a longer job was given up by whoever closes the player all the same, and gets a moment to clean up. So does the download of
    /// an update; one that is being put in place is waited for.
    pub(super) fn finish_jobs(&mut self) {
        self.updates.give_up();
        let (mut cut, mut long) = (self.jobs.cut.take(), self.jobs.long.take());
        if cut.is_none() && long.is_none() && self.asked.is_empty() && !self.updates.is_at_work() {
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
        while running(&mut cut, 120) | running(&mut long, 3) | self.is_waiting(began) | (self.updates.is_at_work() && began.elapsed() < Duration::from_secs(120)) {
            std::thread::sleep(Duration::from_millis(5));
        }
        // what took the place of a clip under another name is that clip the next time too
        for job in [&mut cut, &mut long].into_iter().flatten() {
            job.replaced.get(job.settled..).unwrap_or_default().iter().for_each(|(swap, was, _)| self.settle(swap, was));
            job.newly_returned().iter().for_each(|(replaced, to)| self.settle_back(replaced, to.as_deref()));
        }
        self.watched.save();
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
        // the start screen has its folders up there, and nothing at its foot
        let up = self.clip.is_none();
        let mut pile = Pile { edge: if up { f.window.bottom() - 16.0 } else { f.window.top() + TOP }, up };
        self.strip_of_jobs(ctx, f, title, &mut pile);
        self.draw_toast(ctx, f, &mut pile);
        self.draw_pill(ctx, f, &mut pile);
    }

    /// Over a dialog, which some of it answers, but under the menu: that one needs its place for as long as it is open.
    fn order(&self, f: &Facts) -> Order {
        if f.menu && self.panel.is_none() { Order::Middle } else { Order::Tooltip }
    }

    fn strip_of_jobs(&mut self, ctx: &Context, f: &Facts, title: f32, pile: &mut Pile) {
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
        let size = vec2(wide.min(f.window.width() - 32.0), 48.0);
        let rect = Rect::from_min_size(pos2((f.window.center().x - size.x / 2.0).round(), pile.add(size.y)), size);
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
        let (mut right, mut left) = (rect.right() - 10.0, rect.left() + 14.0);
        let mut place = |wide: f32| {
            let at = Rect::from_min_max(pos2(right - wide, rect.top() + 10.0), pos2(right, rect.top() + 38.0));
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
            let place = Rect::from_min_size(rect.min + vec2(10.0, 6.0), vec2(64.0, 36.0));
            ui.painter().add(RectShape::filled(place, 4.0, Color32::WHITE).with_texture(look.id(), theme::crop(look.resolution_vec2(), place.size())));
            left = place.right() + 10.0;
        }
        let line = |y: f32| Rect::from_min_max(pos2(left, rect.top() + y), pos2(right - 2.0, rect.top() + y + 18.0));
        let title = if stopping { "Cancelling" } else if job.doubted { "Stop Blur?" } else { job.title.as_str() };
        theme::fading_text(ui.painter(), line(6.0), title, theme::strong(13.0), T1);
        let facts = job.progress() + &self.jobs.behind();
        theme::figures(ui.painter(), pos2(line(24.0).left(), line(24.0).center().y), &facts, &theme::text(12.0), T2);
        if !job.file.is_empty() {
            theme::tip(ui.interact(line(6.0).union(line(24.0)), Id::unique("job-file"), Sense::hover()), &job.file, "");
        }
        // along the pane's lower edge, from corner to corner
        let track = Rect::from_min_max(pos2(rect.left() + 11.0, rect.bottom() - 3.0), pos2(rect.right() - 11.0, rect.bottom() - 1.0));
        ui.painter().rect_filled(track, 1.0, theme::veil(16.0));
        let share = job.share.unwrap_or(0.0).clamp(0.0, 1.0) as f32;
        if share > 0.0 {
            ui.painter().rect_filled(track.with_max_x(track.left() + track.width() * share), 1.0, T1);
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
        let button: f32 = done.buttons.iter().map(|(name, _)| (wide(name, theme::strong(13.0)) + 28.0).max(56.0).ceil() + 4.0).sum();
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
        // with several buttons and little room, what it says comes before the rest
        let tight = done.buttons.len() > 1 && rect.width() < self.done_width(ui.ctx());
        let small = |what: &Do| tight && matches!(what, Do::Show(_));
        let wide = |name, what| if small(what) { 28.0 } else { theme::button_width(ui, name, 56.0) };
        let mut next: Vec<_> = done.buttons.iter().map(|(name, what)| (place(wide(name, what), 4.0), *name, what)).collect();
        // beside Play, the way to where the file is
        let shows = done.plays();
        let play = done.file.as_deref().filter(|_| shows).or(self.playable(done)).filter(|_| !tight).map(|file| (place(28.0, 4.0), file));
        right -= 6.0;
        let (mut over, mut chosen) = (false, None);
        let folder = |ui: &mut Ui, at| theme::tip(theme::icon_button(ui, at, Id::unique("job-folder"), shell::SHOW, icons::folder), shell::SHOW, "").clicked();
        if let Some((at, file)) = play {
            if shows {
                if folder(ui, at) {
                    chosen = Some(Do::Show(file.to_owned()));
                }
            } else if theme::tip(theme::icon_button(ui, at, Id::unique("job-play"), "Play", icons::play), "Play", "").clicked() {
                chosen = Some(Do::Play(file.to_owned()));
            }
        }
        while let Some((at, name, what)) = next.pop() {
            let fill = if next.is_empty() { Fill::Light } else { Fill::Quiet };
            let clicked = if small(what) { folder(ui, at) } else { theme::button_at(ui, at, Id::unique(("job-next", name)), name, fill, true).clicked() };
            if clicked && !(moves(what) && done.since.elapsed() < LANDED) {
                chosen = Some(what.clone());
            }
        }
        over |= theme::icon_button(ui, close, Id::unique("job-close"), "Close", icons::close).clicked();
        let mut left = rect.left() + 14.0;
        if let Some(file) = done.file.as_ref().filter(|_| native::DRAGS_OUT && !tight) {
            if drag_file(ui, "job-file-out", pos2(left + 9.0, rect.center().y)) {
                self.native.drag_out(std::slice::from_ref(file));
            }
            left += 28.0;
        }
        let line = |y: f32| Rect::from_min_max(pos2(left, rect.top() + y), pos2(right, rect.top() + y + 18.0));
        theme::fading_text(ui.painter(), line(6.0), &done.title, theme::strong(13.0), T1);
        let wide = |text: &str| ui.painter().layout_no_wrap(text.to_owned(), theme::text(12.0), T2).size().x;
        theme::fading_text(ui.painter(), line(24.0), what_fits(&done.facts, right - left, wide), theme::text(12.0), T2);
        let words = Rect::from_min_max(pos2(left, rect.top()), pos2(right, rect.bottom()));
        if !done.facts.is_empty() {
            theme::tip(ui.interact(words, Id::unique("job-facts"), Sense::hover()), &done.facts, "");
        }
        if let Some(what) = chosen {
            let mut stays = false;
            if let Some(done) = self.jobs.done.as_mut() {
                stays = leaves_more(&done.buttons, &what);
                if play_first(&mut done.buttons, &what) {
                    // the other button is where Play was
                    (stays, done.since) = (true, Instant::now());
                }
            }
            over |= !stays;
            let ctx = ui.ctx().clone();
            self.act(&ctx, what);
        }
        if over {
            self.jobs.done = None;
        }
    }

    fn draw_toast(&mut self, ctx: &Context, f: &Facts, pile: &mut Pile) {
        if let Some((text, actions)) = self.jobs.aside.pop_if(|_| self.toast.is_none()) {
            self.offer(text, actions);
        }
        let (ghost, glass, order) = (Id::unique("toast-ghost"), self.glass(), self.order(f));
        let Some(toast) = &mut self.toast else { return motion::ghost(ctx, ghost, None, 0.11) };
        // a window at rest draws once a second: whatever came between was no time to read in
        let passed = toast.seen.elapsed().min(Duration::from_secs(1));
        toast.seen = Instant::now();

        // measured first: it hangs from its middle
        let font = theme::text(13.0);
        let p = ctx.layer_painter(LayerId::background());
        let wide = |text: &str| p.layout_no_wrap(text.to_owned(), font.clone(), T1).size().x;
        let actions: Vec<f32> = toast.actions.iter().map(|(name, what)| p.layout_no_wrap((*name).to_owned(), word_font(what), T1).size().x + 16.0).collect();
        let file = toast.actions.iter().find_map(|(_, what)| if let Do::Copy(path, _) = what { Some(path.clone()) } else { None }).filter(|_| native::DRAGS_OUT);
        let before = if file.is_some() { 26.0 } else { 0.0 };
        let after: f32 = if actions.is_empty() { 14.0 } else { actions.iter().sum::<f32>() + 22.0 };
        let most = f.window.width() - 32.0;
        let text = if actions.is_empty() { toast.text.as_str() } else { what_fits(&toast.text, most - 14.0 - before - after, wide) };
        let words = wide(text);
        let width = (14.0 + before + words + after).min(most).ceil();
        // it may answer something done in a dialog, and so mustn't lie on that
        let top = if self.panel.is_some() { f.window.bottom() - 44.0 } else { pile.add(36.0) };
        let rect = Rect::from_min_size(pos2((f.window.center().x - width / 2.0).round(), top), vec2(width, 36.0));
        let hovered = f.pointer.is_some_and(|at| rect.contains(at));
        if !hovered {
            let slower = if f.active || toast.actions.is_empty() { 1 } else { PATIENT };
            toast.left = toast.left.saturating_sub(passed / slower);
        }
        if toast.left.is_zero() {
            self.toast = None;
            if !self.jobs.aside.is_empty() {
                ctx.request_repaint();
            }
            return motion::ghost(ctx, ghost, None, 0.11);
        }
        ctx.request_repaint_after(toast.left.min(Duration::from_secs(1)));

        let come = (toast.since.elapsed().as_secs_f32() / 0.16).min(1.0);
        let come = 1.0 - (1.0 - come).powi(3);
        let drop = if motion::reduced(ctx) { 0.0 } else { 6.0 * if pile.up { 1.0 - come } else { come - 1.0 } };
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
            let shown = theme::fading_text(ui.painter(), room.expand2(vec2(0.5, 0.0)), text, font, T1);
            if shown < words || text.len() < toast.text.len() {
                theme::tip(ui.interact(room, Id::unique("toast-text"), Sense::hover()), &toast.text, "");
            }
            let mut x = rect.right() - after + 12.0;
            for (i, ((name, what), width)) in toast.actions.iter().zip(&actions).enumerate() {
                let button = Rect::from_min_size(pos2(x + 2.0, rect.top() + 4.0), vec2(width - 1.0, 28.0));
                x += width;
                if word_button(ui, button, name, what, i == 0) && !(moves(what) && toast.landed.elapsed() < LANDED) {
                    chosen = Some(what.clone());
                }
            }
        });
        motion::ghost(ctx, ghost, Some(layer), 0.11);
        if let Some(what) = chosen {
            // it has done its work, unless there is more to do with the file
            if let Some(mut toast) = self.toast.take() {
                if leaves_more(&toast.actions, &what) {
                    self.toast = Some(toast);
                } else if play_first(&mut toast.actions, &what) {
                    // for as long as it was up at first, but without coming in once more
                    self.offer(toast.text, toast.actions);
                    self.toast.iter_mut().for_each(|new| new.since = toast.since);
                }
            }
            self.act(ctx, what);
        }
    }

    fn draw_pill(&mut self, ctx: &Context, f: &Facts, pile: &mut Pile) {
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
        let rect = Rect::from_min_size(pos2((f.window.center().x - size.x / 2.0).round(), pile.add(size.y)), size);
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

/// What floats in the middle, one below the other from under the title, or one over the other from the foot of the window.
struct Pile {
    edge: f32,
    up: bool,
}

impl Pile {
    /// The upper side of the next one.
    fn add(&mut self, tall: f32) -> f32 {
        let top = if self.up { self.edge - tall } else { self.edge };
        self.edge = if self.up { top - 8.0 } else { top + tall + 8.0 };
        top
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

#[cfg(test)]
mod tests {
    use super::super::dialogs::in_place;
    use super::*;
    use crate::desktop::native_path;
    use recoder::{CodecKey, GifOptions};
    use std::sync::mpsc::channel;

    fn errand(clip: Option<&str>, step: Step, then: Then) -> Errand {
        Errand { input: clip.map(PathBuf::from), steps: vec![step], then, ticket: 0, asked: Instant::now() }
    }

    fn recode(clip: &str, replace: bool) -> Errand {
        let step = Step::Convert { codec: CodecKey::H264, quality: 50, hardware: false };
        let (steps, then) = in_place(replace, Path::new(clip), step, Then::Recode);
        Errand { input: Some(clip.into()), steps, then, ticket: 0, asked: Instant::now() }
    }

    fn part(clip: &str, range: Option<(f64, f64)>) -> Part {
        Part { source: clip.into(), range, heard: vec![0], levels: Vec::new() }
    }

    fn merge(parts: Vec<Part>) -> Errand {
        errand(None, Step::Merge { parts, apart: true, target: "merged.mp4".into(), hardware: false }, Then::Merge)
    }

    /// `made` for these.
    fn exchange(originals: &[&str], made: &str) -> Errand {
        let made = Made { file: made.into(), ..Made::default() };
        errand(None, Step::Exchange(vec![Swap { made, originals: originals.iter().map(PathBuf::from).collect(), part: false, meant: false }]), Then::Exchange)
    }

    fn job(errand: Errand) -> Option<Job> {
        Some(Job::new(channel().1, Canceller::default(), errand))
    }

    /// The way back for that.
    fn undo(original: &str, made: &str) -> Errand {
        let back = Back::of(Path::new(original), Path::new(made), &[Path::new(original)]);
        errand(None, Step::GoBack(vec![back]), Then::Undo(Vec::new()))
    }

    /// In a few letters what waits, in its order.
    fn waiting(jobs: &Jobs) -> Vec<String> {
        let says = |errand: &Errand| {
            let file = errand.input.clone().or(errand.moves().last().map(PathBuf::from)).unwrap_or_default();
            format!("{}{}", if errand.moves().is_empty() { "" } else { "!" }, file.display())
        };
        jobs.waiting.iter().map(says).collect()
    }

    #[test]
    fn a_fact_is_left_out_before_it_is_cut() {
        let fits = |room: f32| what_fits("Re-encoded · 294 kB · 34% Smaller", room, |text| text.chars().count() as f32);
        assert_eq!([fits(33.0), fits(32.0), fits(19.0), fits(5.0)], ["Re-encoded · 294 kB · 34% Smaller", "Re-encoded · 294 kB", "Re-encoded · 294 kB", "Re-encoded"]);
    }

    #[test]
    fn a_clip_is_only_replaced_once_nobody_needs_it_any_more() {
        let mut jobs = Jobs::default();
        [recode("a", true), recode("b", false), recode("a", true)].into_iter().for_each(|errand| jobs.queue(errand));
        // asked for while it was still the one it is now
        jobs.queue(recode("a", false));
        assert_eq!(waiting(&jobs), ["a", "!a", "b", "!a"]);
        // two files that change places wait for whoever has to do with either
        jobs.queue(exchange(&["b"], "b - Blur"));
        jobs.queue(exchange(&["c"], "c - Blur"));
        assert_eq!(waiting(&jobs), ["!c - Blur", "a", "!a", "b", "!b - Blur", "!a"]);
        jobs.queue(exchange(&["d"], "a"));
        assert_eq!(waiting(&jobs).last().unwrap(), "!a", "what was made is a clip as well");
        assert!(merge(vec![part("x", None), part("b", None)]).disturbs(&exchange(&["b"], "b - Blur")));
        assert!(!recode("a", false).disturbs(&recode("a", false)), "any number can read it");
    }

    #[test]
    fn what_comes_next_waits_for_files_that_are_changing_places() {
        let mut jobs = Jobs { cut: job(exchange(&["a"], "a - Blur")), ..Jobs::default() };
        jobs.queue(recode("a", false));
        assert!(jobs.next().is_none());
        jobs.cut = job(exchange(&["b"], "b - Blur"));
        assert!(jobs.next().is_some() && jobs.waiting.is_empty());
        // one that hasn't come to that yet is made to wait itself
        let cut = Step::Cut(panels::quick_cut(Path::new("a"), 1.0, 2.0, &crate::settings::Settings::default()));
        let steps = vec![cut, Step::Replace { original: "a".into(), part: true }];
        jobs.cut = job(Errand { input: None, steps, then: Then::Replace, ticket: 0, asked: Instant::now() });
        jobs.queue(recode("a", false));
        jobs.cut.iter_mut().for_each(|job| job.moving = true);
        assert!(jobs.next().is_none());
        jobs.cut.iter_mut().for_each(|job| job.moving = false);
        assert!(jobs.next().is_some());
        // while something is under way nothing else begins
        jobs.long = job(recode("c", false));
        jobs.queue(recode("d", false));
        assert!(jobs.next().is_none());
    }

    #[test]
    fn nothing_begins_with_a_clip_that_is_on_its_way_back() {
        let mut jobs = Jobs { cut: job(undo("a", "a - Blur")), ..Jobs::default() };
        assert!(jobs.is_replacing() && !jobs.cut.as_ref().unwrap().errand.is_long());
        let moving = |file: &str| jobs.is_moving(&[file.into()]);
        assert_eq!([moving("a"), moving("a - Blur"), moving("b")], [true, true, false]);
        assert!(moving("bin"), "nor with the original in the bin");
        for next in [recode("a", false), recode("a - Blur", false), merge(vec![part("b", None), part("a", None)])] {
            jobs.queue(next);
            assert!(jobs.next().is_none());
            jobs.waiting.clear();
        }
        jobs.queue(recode("b", true));
        assert!(jobs.next().is_some());
        // nor is it taken back while something needs it as it is
        assert!(undo("a", "a - Blur").disturbs(&recode("a", false)) && !undo("a", "a - Blur").disturbs(&recode("b", true)));
        // what lies in a folder goes along with that
        let [clip, made, folder, other] = ["D:\\Clips\\a.mp4", "D:\\Clips\\b.mp4", "D:\\Clips", "D:\\Clip"].map(native_path);
        let mut jobs = Jobs { cut: job(undo(clip.to_str().unwrap(), made.to_str().unwrap())), ..Jobs::default() };
        assert!(jobs.is_moving(&[folder]) && !jobs.is_moving(&[other]));
        jobs.cut = job(recode("a", true));
        assert!(!jobs.is_replacing(), "it is only being made");
        jobs.cut.iter_mut().for_each(|job| job.moving = true);
        assert!(jobs.is_replacing());
    }

    #[test]
    fn what_was_made_goes_by_the_clips_it_is_made_of() {
        let named = |names: &[&str]| names.iter().map(PathBuf::from).collect::<Vec<_>>();
        assert_eq!(recode("a", false).sources(), (named(&["a"]), false));
        let twice = vec![part("a", None), part("b", Some((1.0, 2.0))), part("a", Some((0.0, 1.0)))];
        assert_eq!(merge(twice).sources(), (named(&["a", "b"]), false));
        assert_eq!(merge(vec![part("b", Some((1.0, 2.0))), part("b", None)]).sources(), (named(&["b"]), true));
        let mut gif = errand(None, Step::Gif(GifOptions { source: "a".into(), range: Some((1.0, 2.0)), ..Default::default() }), Then::Gif);
        assert_eq!((gif.sources(), gif.reads(Path::new("a")), gif.is_long(), gif.files().len()), ((named(&["a"]), true), true, true, 1));
        let swap = |originals: &[&str]| exchange(originals, "made").swaps().to_vec();
        assert_eq!(replace_button(swap(&["a"])).0, panels::REPLACE);
        assert_eq!(replace_button(swap(&["a", "b"])).0, panels::REPLACE_ALL);
        assert_eq!(replace_button([swap(&["a"]), swap(&["b"])].concat()).0, panels::REPLACE_ALL);
        assert_eq!([whose(Path::new("a.mp4"), "A.mp4 Not Found"), whose(Path::new("a.mp4"), "No Access")], ["A.mp4 Not Found", "a: No Access"]);
        assert_eq!([how_many(1, 1), how_many(3, 3), how_many(2, 3)], ["Original Replaced", "3 Originals Replaced", "2 Of 3 Originals Replaced"]);
    }

    #[test]
    fn a_clip_is_the_same_in_other_letters_where_the_system_says_so() {
        let twice = merge(vec![part("C:\\Clips\\a.mp4", None), part("c:\\clips\\A.mp4", None)]);
        let swap = exchange(&["C:\\CLIPS\\a.mp4"], "b.mp4");
        let known = (twice.sources().0.len(), twice.disturbs(&swap), swap.takes(Path::new("c:\\clips\\a.mp4")));
        assert_eq!(known, if cfg!(target_os = "linux") { (2, false, false) } else { (1, true, true) });
    }

    #[test]
    fn several_clips_are_told_of_as_they_are_by_then() {
        let made = |name: &str| Made { file: name.into(), size: 1 << 20, ..Made::default() };
        let batch = |replaced, unchanged| Batch { of: 3, made: ["a", "b", "c"].map(made).to_vec(), replaced, unchanged, ..Batch::default() };
        let says = |batch: Batch, late: &[&str]| {
            let late: Vec<_> = late.iter().map(|name| exchange(&["clip"], name)).collect();
            batch.says(late.iter())
        };
        let both = |title: &str, facts: &str| (title.to_owned(), facts.to_owned());
        assert_eq!(says(batch(0, 0), &[]), both("3 Clips Fitted", "3.0 MB"));
        assert_eq!(says(batch(3, 0), &["x"]), both("3 Originals Replaced", "3.0 MB"));
        assert_eq!(says(batch(2, 0), &[]), both("2 Of 3 Originals Replaced", "3.0 MB"));
        assert_eq!(says(batch(2, 0), &["b"]), both("2 Originals Replaced", "3.0 MB · 1 Replaced Later"));
        assert_eq!(says(batch(1, 1), &["b"]), both("Original Replaced", "3.0 MB · 1 Already Fits · 1 Replaced Later"));
        assert_eq!(says(batch(0, 0), &["a", "b", "c"]), both("3 Clips Fitted", "3.0 MB · 3 Replaced Later"));
        // one was taken back while the others were still being made
        let mut two = batch(3, 0);
        two.lose(Path::new("b"));
        two.lose(Path::new("x"));
        assert_eq!(says(two, &[]), both("2 Originals Replaced", "2.0 MB"));
    }

    #[test]
    fn what_can_still_replace_a_clip_stays() {
        let copy = || ("Copy", Do::CopyAll(vec!["a".into(), "b".into()]));
        let replace = || replace_button(exchange(&["a"], "made").swaps().to_vec());
        let show = Do::Show("made".into());
        assert!(leaves_more(&[copy(), replace()], &copy().1) && leaves_more(&[replace()], &show));
        assert!(!leaves_more(&[copy()], &copy().1) && !leaves_more(&[copy()], &show));
        assert!(!leaves_more(&[copy(), replace()], &replace().1));
        // and so does what takes that back
        let undo = || ("Undo", Do::Undo(Instant::now()));
        assert!(leaves_more(&[copy(), undo()], &copy().1) && !leaves_more(&[copy(), undo()], &undo().1));
    }

    #[test]
    fn nothing_offers_to_undo_what_cannot_be_undone_any_more() {
        let mut deeds = Deeds::new();
        let (gone, there) = (Instant::now(), Instant::now() + Duration::from_millis(5));
        deeds.keep(there, super::super::files::Deed::Shifted(Vec::new()));
        let mut buttons = vec![("Copy", Do::CopyAll(Vec::new())), ("Undo", Do::Undo(gone)), ("Undo", Do::Undo(there))];
        only_what_can_be_undone(&mut buttons, &deeds);
        assert!(matches!(buttons[..], [("Copy", _), (_, Do::Undo(when))] if when == there));
    }
}
