//! Slow jobs, off the UI thread: cutting, fitting, blurring, upscaling, re-encoding, uploading, replacing.
//! A job is a list of steps run one after another; each works on what the one before it has made. It says what it is
//! doing in messages, needs nothing from the window but to be let at a file that is open, and stops at once when told to.

use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
#[cfg(target_os = "macos")]
use std::os::darwin::fs::FileTimesExt;
#[cfg(windows)]
use std::os::windows::fs::FileTimesExt;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use eframe::egui::Context;
use recoder::{
    BlurConfig, BlurEngine, BlurEvent, BlurOptions, Canceller, CodecKey, ConvertOptions, CutOptions, Event, FitEvent, FitOptions, FitPrefs, GifOptions, MediaInfo, MergeOptions,
    Part, Picture, Scaler, Scratch, Tools, UpscaleOptions, VerticalOptions,
};

use crate::chosen::same_file;
use crate::desktop::NO_DRIVE;
use crate::folder::Paths;
use crate::library::rebased;
use crate::shell::{self, Trashed};
use crate::upload::{self, Host, Shared};

/// What ffmpeg can encode with on this machine. Probing test-encodes on the graphics card, so it is done once,
/// in the background, the first time anything might need it.
#[derive(Debug, Default)]
pub struct EncoderInfo {
    pub usable: Vec<String>,
    /// why the graphics card's others won't, by name
    pub reasons: BTreeMap<String, String>,
}

pub type Encoders = Arc<OnceLock<EncoderInfo>>;

fn probe(tools: &Tools) -> EncoderInfo {
    let found = recoder::probe_hardware(tools, &recoder::list_encoders(tools));
    EncoderInfo { usable: found.usable, reasons: found.reasons }
}

/// Start probing if nobody has yet. Returns at once.
pub fn warm_up(ctx: &Context, tools: &Tools, encoders: &Encoders) {
    if encoders.get().is_some() {
        return;
    }
    let (ctx, tools, encoders) = (ctx.clone(), tools.clone(), Arc::clone(encoders));
    thread::spawn(move || {
        encoders.get_or_init(|| probe(&tools));
        ctx.request_repaint();
    });
}

#[derive(Clone)]
pub enum Step {
    /// Right before a `Fit` no file is written for it: the stretch is encoded straight from the source, once. Before
    /// any other step but `Replace` it is only made for that one and goes away again; what comes of it lies where the cut
    /// would have.
    Cut(CutOptions),
    /// The whole file in another codec, beside the original, with every track.
    Convert { codec: CodecKey, quality: u8, hardware: bool },
    /// Shrink under a size Discord plays; a file that fits already stays as it is. `heard`: the audio tracks that go
    /// in, mixed into one. Right before an `Upload` the result is only made to be sent and goes away again.
    Fit { target_bytes: u64, prefs: FitPrefs, heard: Vec<usize> },
    /// Motion blur, in a new file beside the original.
    /// `rife_card`: the graphics card for RIFE, if it isn't the one chosen in Blur.
    Blur { config: Box<BlurConfig>, rife_card: Option<i32> },
    /// A larger picture, in a new file beside the original. `shader` is for `Scaler::Fsrcnnx`.
    Upscale { scaler: Scaler, lines: u32, codec: CodecKey, hardware: bool, shader: Option<PathBuf> },
    /// Several clips, or stretches of them, one after another in one video. `apart`: see `MergeOptions`.
    Merge { parts: Vec<Part>, apart: bool, target: PathBuf, hardware: bool },
    /// An upright video of a piece of the picture. `at`: where that is, 0-1.
    Vertical { part: Part, apart: bool, at: f64, target: PathBuf, hardware: bool },
    /// A GIF of a clip or a stretch of one, without its sound.
    Gif(GifOptions),
    Upload { host: Host, userhash: Option<String> },
    /// The original goes to the Recycle Bin, and what the step before has made next to it gets its name. A clip that fits
    /// already stays where it is. `part`: see `Swap`.
    Replace { original: PathBuf, part: bool },
    /// The same with what was made some time ago to be a file of its own, and stays one if nothing comes of it.
    Exchange(Vec<Swap>),
    /// What has taken the place of its originals leaves it, and they come back from the Recycle Bin.
    GoBack(Vec<Back>),
}

/// What a step has made, for the interface to put into words.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Made {
    pub file: PathBuf,
    /// bytes
    pub size: u64,
    /// seconds
    pub length: f64,
    /// the picture as it is shown; 0 when there is only sound
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    /// nothing had to be done: this is the clip itself, which fits already
    pub unchanged: bool,
    /// How loud each of its audio tracks was to be, 1 being as recorded: it is that loud by itself now. All are 1 where the
    /// clip's tracks have become one.
    pub levels: Vec<f32>,
}

impl Made {
    fn of(info: MediaInfo, levels: &[f32]) -> Made {
        let tracks = info.audio.len();
        let levels = if levels.len() == tracks { levels.to_vec() } else { vec![1.0; tracks] };
        let (width, height, fps) = info.video.as_ref().map_or((0, 0, 0.0), |v| (v.width, v.height, v.fps));
        Made { file: info.path, size: info.size, length: info.duration, width, height, fps, unchanged: false, levels }
    }
}

/// Something that is to take the place of what it was made of, or has done so.
#[derive(Clone, Debug, PartialEq)]
pub struct Swap {
    pub made: Made,
    /// It gets the name of the first one. A merged video is made of several, and all of them go.
    pub originals: Vec<PathBuf>,
    /// it begins somewhere else than the first one does
    pub part: bool,
    /// it was made for nothing else, though it may have had to wait for that
    pub meant: bool,
}

/// What it takes to undo such a swap.
#[derive(Clone, Debug)]
pub struct Back {
    /// where the new file is, and where it was until then
    pub there: PathBuf,
    pub was: PathBuf,
    /// it was a file of its own, and not only made to take the place
    own: bool,
    /// Its dates from before it got those of the original.
    dated: Option<fs::Metadata>,
    /// What it is known by. Anything else under its name is somebody else's.
    left: Option<(u64, SystemTime)>,
    /// The originals in the bin. The first one comes last: its place is the one that has to be free by then.
    binned: Vec<Trashed>,
}

impl Back {
    #[cfg(test)]
    pub fn of(there: &Path, was: &Path, originals: &[&Path]) -> Back {
        let binned = originals.iter().rev().map(|file| Trashed::at(file, Path::new("bin"))).collect();
        Back { there: there.to_path_buf(), was: was.to_path_buf(), own: true, dated: None, left: None, binned }
    }

    /// Where the originals were, the first one first.
    pub fn originals(&self) -> impl Iterator<Item = &Path> {
        self.binned.iter().rev().map(|trashed| trashed.file.as_path())
    }

    /// Whether the new file was there, under a name of its own.
    pub fn was_at(&self, file: &Path) -> bool {
        self.own && self.was == file
    }

    /// The originals in the bin, the first one first.
    pub fn in_bin(&self) -> impl Iterator<Item = &Trashed> {
        self.binned.iter().rev()
    }

    /// Where each of them lies in the bin, as far as the system tells, and where it was.
    pub fn binned(&self) -> impl Iterator<Item = (&Path, &Path)> {
        self.binned.iter().rev().map(|trashed| (trashed.data(), trashed.file.as_path())).filter(|(data, _)| !data.as_os_str().is_empty())
    }

    /// Whether an original is among these files in the bin.
    pub fn needs(&self, binned: &Paths) -> bool {
        self.binned.iter().any(|trashed| binned.has(trashed.data()))
    }

    /// Every place it has to do with.
    pub fn places(&self) -> impl Iterator<Item = &Path> {
        [self.there.as_path(), &self.was].into_iter().chain(self.originals())
    }

    /// The new file, or a folder with any of them in it, is somewhere else now. The originals would have gone along.
    pub fn follow(&mut self, old: &Path, new: &Path) {
        let there = self.there.clone();
        let files = self.binned.iter_mut().map(|trashed| &mut trashed.file).chain([&mut self.there, &mut self.was]);
        // any other file that has one of their names by now is none of these
        for file in files.filter(|file| **file == there || !same_file(file, old)) {
            rebased(file, old, new).into_iter().for_each(|place| *file = place);
        }
    }
}

/// Size and date of a file.
fn stamp(file: &Path) -> Option<(u64, SystemTime)> {
    fs::metadata(file).ok().and_then(|meta| Some((meta.len(), meta.modified().ok()?)))
}

/// Not every disk keeps a date to the second.
fn is_same(a: (u64, SystemTime), b: (u64, SystemTime)) -> bool {
    let apart = a.1.duration_since(b.1).unwrap_or_else(|earlier| earlier.duration());
    a.0 == b.0 && apart <= Duration::from_secs(2)
}

pub enum Msg {
    /// a new step began, with this file
    Stage { title: String, file: String },
    Progress(f64),
    /// what is being made looks like this by now
    Picture(Picture),
    /// a step is done
    Made(Made),
    /// a clip went up; the player keeps the list. It counts even if the job was cancelled in the same moment
    Uploaded(Shared),
    /// The original is about to go to the Recycle Bin. Whoever has `file` open closes it, then drops `closed`: the job
    /// waits for that or for being cancelled. If nobody has it open, drop it right away. Send something instead, and the
    /// original stays: something else still needs it as it is.
    LetGo { file: PathBuf, closed: Sender<()> },
    /// It has its place, and these originals are in the Recycle Bin. `was`: what the new file was called until then. `back` is
    /// None where one of them was deleted for good, because Windows has no bin for it and asked.
    Replaced { swap: Swap, was: PathBuf, back: Option<Box<Back>> },
    /// This original stays although others go, and why.
    Kept { file: PathBuf, why: String },
    /// Of those that were to go back, this one has: its originals are in their places. `to`: where the new file is now, if it
    /// isn't in the Recycle Bin.
    Returned { which: usize, to: Option<PathBuf> },
    /// This one hasn't: everything about it is as it was. `again`: another try may go better.
    Stays { which: usize, why: String, again: bool },
    /// Why the job ends early, in a few words; "Cancelled" when it was. Comes once at most, and nothing but `Finished`
    /// comes after it.
    Failed(String),
    /// The job is over, however it went: always the last message.
    Finished,
}

pub fn file_name(path: &Path) -> String {
    path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned()
}

/// What a job begins with.
#[derive(Default)]
pub struct Input {
    /// what the first step works on, unless that is a cut, which knows its source, or takes several
    pub file: Option<PathBuf>,
    /// how loud each of its audio tracks is to be, see `MediaInfo::at_levels`; empty where all stay as they are
    pub levels: Vec<f32>,
}

/// Run the steps in a thread.
pub fn spawn(ctx: &Context, tools: &Tools, encoders: &Encoders, input: Input, steps: Vec<Step>, cancel: &Canceller) -> Receiver<Msg> {
    spawn_with(World { recycle: shell::trash, restore: shell::restore_all, bring: shell::bring_to, upload: upload::upload }, ctx, tools, encoders, input, steps, cancel)
}

/// Whatever reaches beyond the files of a job. Tests have a world of their own.
struct World {
    /// see `shell::trash`
    recycle: fn(&Path) -> Result<Option<Trashed>, String>,
    /// all of them or none
    restore: fn(&[Trashed]) -> Result<(), String>,
    /// see `shell::bring_to`
    bring: fn(&Path, &Path) -> Result<bool, String>,
    upload: fn(&Path, Host, Option<&str>, &Canceller, &mut dyn FnMut(f64)) -> Result<String, String>,
}

fn spawn_with(world: World, ctx: &Context, tools: &Tools, encoders: &Encoders, input: Input, steps: Vec<Step>, cancel: &Canceller) -> Receiver<Msg> {
    let (tx, rx) = channel();
    let (ctx, tools, encoders, cancel) = (ctx.clone(), tools.clone(), Arc::clone(encoders), cancel.clone());
    thread::spawn(move || {
        let send = |m: Msg| {
            let _ = tx.send(m);
            ctx.request_repaint();
        };
        let Input { file, levels } = input;
        let mut job = Job { world, tools: &tools, encoders: &encoders, cancel: &cancel, send: &send, file, loud: levels.clone(), levels, made: None, stretch: None, aside: None, parcel: None };
        // whatever happens in there, the player hears that it is over
        let done = catch_unwind(AssertUnwindSafe(|| job.run(steps))).unwrap_or_else(|_| Err("Unexpected Error".into()));
        if let Err(why) = done {
            send(Msg::Failed(why));
        }
        send(Msg::Finished);
    });
    rx
}

const CANCELLED: &str = "Cancelled";
const IN_USE: &str = "File In Use";
/// How it begins when the original is gone and nothing has taken its place: trying again would be of no use.
pub const RECYCLED: &str = "Original Recycled";
const NO_SCRATCH: &str = "Temporary Folder Not Writable";

/// Why something isn't undone, and whether another try may go better.
struct Stays {
    why: String,
    again: bool,
}

impl From<String> for Stays {
    fn from(why: String) -> Stays {
        Stays { why, again: true }
    }
}

impl From<&str> for Stays {
    fn from(why: &str) -> Stays {
        why.to_owned().into()
    }
}

struct Job<'a> {
    world: World,
    tools: &'a Tools,
    encoders: &'a Encoders,
    cancel: &'a Canceller,
    send: &'a dyn Fn(Msg),
    /// what the next step works on
    file: Option<PathBuf>,
    /// for the first step that makes something: whatever it makes is as loud as it should be
    levels: Vec<f32>,
    /// the same for as long as the job runs, see `Made::levels`
    loud: Vec<f32>,
    /// the same file if this job has made it: only such a one may take an original's place, or be removed
    made: Option<Made>,
    /// a cut that is left to the fit after it
    stretch: Option<CutOptions>,
    /// a cut that is only made for the step after it
    aside: Option<Aside>,
    /// what goes up instead of the file itself
    parcel: Option<Parcel>,
}

/// A stretch in a file of its own, for a step that wants a whole one. It goes away with its folder.
struct Aside {
    /// where the result goes
    beside: PathBuf,
    /// the clip it is from
    source: PathBuf,
    _folder: Scratch,
}

/// A file that is only made to be sent. It goes away with its folder.
struct Parcel {
    file: PathBuf,
    /// the clip's own
    name: String,
    _folder: Scratch,
}

impl Job<'_> {
    fn run(&mut self, steps: Vec<Step>) -> Result<(), String> {
        let mut steps = steps.into_iter().peekable();
        while let Some(step) = steps.next() {
            match step {
                Step::Cut(options) if matches!(steps.peek(), Some(Step::Fit { .. })) && has_picture(self.tools, &options) => self.stretch = Some(options),
                Step::Cut(options) if matches!(steps.peek(), Some(Step::Convert { .. } | Step::Blur { .. } | Step::Upscale { .. } | Step::Upload { .. })) => self.cut_aside("Cutting", options)?,
                Step::Cut(options) => self.cut(options)?,
                Step::Blur { config, rife_card } => self.blur(*config, rife_card)?,
                Step::Upscale { scaler, lines, codec, hardware, shader } => self.upscale(scaler, lines, codec, hardware, shader)?,
                Step::Convert { codec, quality, hardware } => self.convert(codec, quality, hardware)?,
                Step::Fit { target_bytes, prefs, heard } => {
                    let to_be_sent = matches!(steps.peek(), Some(Step::Upload { .. }));
                    self.fit(target_bytes, prefs, heard, to_be_sent)?;
                }
                Step::Merge { parts, apart, target, hardware } => {
                    self.begin("Merging", file_name(&target))?;
                    let encoders = if hardware { self.usable_encoders()? } else { Vec::new() };
                    self.loud = parts.first().map(|part| part.levels.clone()).unwrap_or_default();
                    let options = MergeOptions { parts, apart, target, hardware, encoders };
                    let made = recoder::merge(self.tools, &options, self.cancel, &mut |share| self.progress(share))?;
                    self.finish(Made::of(made, &self.loud));
                }
                Step::Vertical { part, apart, at, target, hardware } => {
                    self.begin("Cropping", file_name(&target))?;
                    let encoders = if hardware { self.usable_encoders()? } else { Vec::new() };
                    self.loud.clone_from(&part.levels);
                    let options = VerticalOptions { part, apart, at, target, hardware, encoders };
                    let made = recoder::vertical(self.tools, &options, self.cancel, &mut |share| self.progress(share))?;
                    self.finish(Made::of(made, &self.loud));
                }
                Step::Gif(options) => {
                    self.begin("Exporting GIF", file_name(&options.target))?;
                    let made = recoder::gif(self.tools, &options, self.cancel, &mut |share| self.progress(share))?;
                    self.finish(Made::of(made, &[]));
                }
                Step::Upload { host, userhash } => {
                    if !self.levels.is_empty() {
                        self.as_loud_as_wanted()?;
                    }
                    self.upload(host, userhash.as_deref())?;
                }
                Step::Replace { original, part } => self.take_place(original, part)?,
                Step::Exchange(swaps) => self.exchange(swaps)?,
                Step::GoBack(all) => self.go_back(&all)?,
            }
        }
        Ok(())
    }

    fn source(&self) -> Result<PathBuf, String> {
        self.file.clone().ok_or_else(|| "No File".into())
    }

    fn begin(&self, title: &str, file: String) -> Result<(), String> {
        if self.cancel.is_cancelled() {
            return Err(CANCELLED.into());
        }
        (self.send)(Msg::Stage { title: title.into(), file });
        Ok(())
    }

    fn progress(&self, share: f64) {
        (self.send)(Msg::Progress(share));
    }

    fn finish(&mut self, made: Made) {
        self.file = Some(made.file.clone());
        (self.send)(Msg::Made(made.clone()));
        self.made = Some(made);
    }

    /// The encoders that work here. Finding out takes seconds, and may be under way already.
    fn usable_encoders(&self) -> Result<Vec<String>, String> {
        let (tools, encoders) = (self.tools.clone(), Arc::clone(self.encoders));
        let probing = thread::spawn(move || {
            encoders.get_or_init(|| probe(&tools));
        });
        while !probing.is_finished() {
            if self.cancel.is_cancelled() {
                return Err(CANCELLED.into());
            }
            thread::sleep(Duration::from_millis(10));
        }
        Ok(self.encoders.get().map_or(Vec::new(), |info| info.usable.clone()))
    }

    fn cut(&mut self, mut options: CutOptions) -> Result<(), String> {
        self.begin("Cutting", file_name(&options.target))?;
        options.levels = std::mem::take(&mut self.levels);
        let made = recoder::cut_probed(self.tools, &options, self.cancel, |share| self.progress(share))?;
        self.finish(Made::of(made, &self.loud));
        Ok(())
    }

    fn cut_aside(&mut self, title: &str, mut options: CutOptions) -> Result<(), String> {
        let folder = Scratch::new().map_err(|_| NO_SCRATCH)?;
        let beside = options.target.parent().map(Path::to_path_buf).unwrap_or_default();
        options.target = folder.join(file_name(&options.target));
        options.levels = std::mem::take(&mut self.levels);
        self.begin(title, file_name(&options.target))?;
        let cut = recoder::cut_probed(self.tools, &options, self.cancel, |share| self.progress(share))?;
        self.file = Some(cut.path);
        self.aside = Some(Aside { beside, source: options.source, _folder: folder });
        Ok(())
    }

    /// The whole clip, only to be sent: its picture is copied, its sound is as loud as somebody has set it.
    fn as_loud_as_wanted(&mut self) -> Result<(), String> {
        let source = self.source()?;
        let info = recoder::probe(self.tools, &source)?;
        if info.duration <= 0.0 {
            return Err("Length Unknown".into());
        }
        let (target, end) = (source.clone(), info.duration);
        self.cut_aside("Preparing", CutOptions { source, target, start: 0.0, end, exact: false, overwrite: false, audio_only: false, keyframes: None, levels: Vec::new() })
    }

    /// Where the result goes if that isn't beside what is worked on.
    fn destination(&self) -> Option<PathBuf> {
        self.aside.as_ref().map(|aside| aside.beside.clone())
    }

    fn blur(&mut self, config: BlurConfig, rife_card: Option<i32>) -> Result<(), String> {
        let source = self.source()?;
        self.begin("Blurring", file_name(&source))?;
        let engine = BlurEngine::find().ok_or("Blur Isn't Installed")?.on_card(rife_card);
        let encoders = if config.gpu_encoding { self.usable_encoders()? } else { Vec::new() };
        let dated = config.copy_dates.then(|| fs::metadata(self.aside.as_ref().map_or(&source, |aside| &aside.source)).ok()).flatten();
        let levels = std::mem::take(&mut self.levels);
        let options = BlurOptions { source, config, destination: self.destination(), encoders, levels };
        let made = recoder::blur(self.tools, &engine, &options, self.cancel, &mut |event| match event {
            BlurEvent::Progress(share) => self.progress(share),
            BlurEvent::Picture(picture) => (self.send)(Msg::Picture(picture)),
        })?;
        keep_date(&made.path, dated);
        self.finish(Made::of(made, &self.loud));
        Ok(())
    }

    fn upscale(&mut self, scaler: Scaler, lines: u32, codec: CodecKey, hardware: bool, shader: Option<PathBuf>) -> Result<(), String> {
        let source = self.source()?;
        self.begin("Upscaling", file_name(&source))?;
        let encoders = if hardware { self.usable_encoders()? } else { Vec::new() };
        let levels = std::mem::take(&mut self.levels);
        let options = UpscaleOptions { source, scaler, lines, codec, hardware, encoders, shader, destination: self.destination(), levels };
        let made = recoder::upscale(self.tools, &options, self.cancel, &mut |share| self.progress(share))?;
        self.finish(Made::of(made, &self.loud));
        Ok(())
    }

    fn convert(&mut self, codec: CodecKey, quality: u8, hardware: bool) -> Result<(), String> {
        let source = self.source()?;
        self.begin("Re-encoding", file_name(&source))?;
        let encoders = if hardware { self.usable_encoders()? } else { Vec::new() };
        let levels = std::mem::take(&mut self.levels);
        let options = ConvertOptions { sources: vec![source], codec, slider: quality, hardware, encoders, heard: None, destination: self.destination(), levels };
        let mut result = Err(CANCELLED.into());
        recoder::convert(self.tools, &options, self.cancel, |event| match event {
            Event::Started { .. } => self.progress(0.0),
            Event::Progress { fraction, .. } => self.progress(fraction),
            Event::Finished { result: finished, .. } => result = finished,
        });
        self.finish(Made::of(result?, &self.loud));
        Ok(())
    }

    fn fit(&mut self, target_bytes: u64, prefs: FitPrefs, heard: Vec<usize>, to_be_sent: bool) -> Result<(), String> {
        let stretch = self.stretch.take();
        let name = stretch.as_ref().map_or_else(|| self.source().map(|file| file_name(&file)), |cut| Ok(file_name(&cut.target)))?;
        self.begin("Fitting", name.clone())?;
        let mut options = FitOptions { target_bytes, prefs, heard, levels: std::mem::take(&mut self.levels), ..FitOptions::default() };
        match stretch {
            Some(cut) => {
                let near = || recoder::probe(self.tools, &cut.source).and_then(|info| recoder::keyframes_near(self.tools, &info, cut.start, cut.end));
                let from_key = || cut.keyframes.filter(|k| !k.times.is_empty()).map_or_else(near, Ok).map(|k| k.lossless_start(cut.start));
                options.range = Some((if cut.exact { cut.start } else { from_key()? }, cut.end));
                options.source = cut.source;
                options.target = Some(cut.target.with_file_name(recoder::fit_file_name(&cut.target, target_bytes)));
            }
            None => options.source = self.source()?,
        }
        let folder = to_be_sent.then(Scratch::new).transpose().map_err(|_| NO_SCRATCH)?;
        if let Some(folder) = &folder {
            options.target = Some(folder.join("clip.mp4"));
        }
        if prefs.fast {
            options.encoders = self.usable_encoders()?;
        }
        let fitted = recoder::fit(self.tools, &options, self.cancel, |event| match event {
            FitEvent::Started { .. } => self.progress(0.0),
            FitEvent::Progress(share) => self.progress(share),
        })?;
        match folder {
            Some(folder) if !fitted.unchanged => self.parcel = Some(Parcel { file: fitted.info.path, name, _folder: folder }),
            _ => self.finish(Made { unchanged: fitted.unchanged, ..Made::of(fitted.info, &self.loud) }),
        }
        Ok(())
    }

    fn upload(&mut self, host: Host, userhash: Option<&str>) -> Result<(), String> {
        let parcel = self.parcel.take();
        let (file, name) = match &parcel {
            Some(parcel) => (parcel.file.clone(), parcel.name.clone()),
            None => self.source().map(|file| (file.clone(), file_name(&file)))?,
        };
        self.begin("Uploading", name.clone())?;
        let size = fs::metadata(&file).map_or(0, |m| m.len());
        let url = (self.world.upload)(&file, host, userhash, self.cancel, &mut |share| self.progress(share))?;
        (self.send)(Msg::Uploaded(Shared { at: upload::now(), host, url, name, size }));
        Ok(())
    }

    /// For what this job has made.
    fn take_place(&mut self, original: PathBuf, part: bool) -> Result<(), String> {
        let made = self.made.take().ok_or("No File")?;
        // it fits already: this is the original
        if made.unchanged { Ok(()) } else { self.replace(Swap { made, originals: vec![original], part, meant: true }, false) }
    }

    /// Of several, one that has to stay as it is doesn't keep the others from their places.
    fn exchange(&mut self, swaps: Vec<Swap>) -> Result<(), String> {
        let (alone, mut any, mut failed) = (swaps.len() == 1, false, Ok(()));
        for swap in swaps {
            let original = swap.originals.first().cloned().unwrap_or_default();
            match self.replace(swap, true) {
                Err(why) if alone || why == CANCELLED => return Err(why),
                Err(why) => {
                    (self.send)(Msg::Kept { file: original, why: why.clone() });
                    failed = failed.and(Err(why));
                }
                Ok(()) => any = true,
            }
        }
        if any { Ok(()) } else { failed }
    }

    /// Whatever goes wrong here, every file is still there, an original in the Recycle Bin at worst. `own`: what was made is a
    /// file of its own.
    fn replace(&mut self, swap: Swap, own: bool) -> Result<(), String> {
        let Swap { mut made, mut originals, part, meant } = swap;
        // once one of them was gone, somebody may have given it that name: it doesn't go with them
        let original = originals.first().filter(|original| !same_file(original, &made.file)).cloned().ok_or("Original Not Found")?;
        originals.retain(|file| !same_file(file, &made.file));
        let several = originals.len() > 1;
        let kept = if several { "All Files Kept" } else { "Both Files Kept" };
        let begun = self.begin(if several { "Replacing Originals" } else { "Replacing Original" }, file_name(&original));
        // somebody may be watching what was made by now
        let open = originals.iter().chain(own.then_some(&made.file));
        match begun.and_then(|()| open.map(|file| self.let_go(file)).collect::<Result<Vec<_>, _>>()) {
            Ok(gone) if gone.contains(&false) => return Ok(()),
            Ok(_) => {}
            Err(why) => {
                if !own {
                    // cancelled: it was only made to take the original's place
                    let _ = fs::remove_file(&made.file);
                    self.file = None;
                }
                return Err(why);
            }
        }
        // either may have been moved or deleted since. What else went into it is gone already then
        let missing = |file: &Path| (!file.is_file()).then(|| format!("{} Not Found", file_name(file)));
        if let Some(why) = missing(&original).or_else(|| missing(&made.file)) {
            return Err(why);
        }
        originals.retain(|file| *file == original || file.exists());
        if own && !shell::is_free(&made.file) {
            return Err(format!("{IN_USE} · {kept}"));
        }
        // all of them or none, as far as that can be known
        if let Some(held) = originals.iter().find(|file| several && !shell::is_free(file)) {
            return Err(format!("{} In Use · {kept}", file_name(held)));
        }
        // Windows gives a file the date of the one that had its name a moment ago, so its own is only known until it moves
        let dated = fs::metadata(&made.file).ok();
        // the Clip Folder may be on another disk: beside the original all that is left to do is give it that one's name
        let (lay, mut copied) = (made.file.clone(), false);
        if own && lay.parent() != original.parent() {
            let beside = recoder::unique_path(original.with_file_name(file_name(&lay)));
            copied = (self.world.bring)(&lay, &beside).map_err(|why| format!("{why} · {kept}"))?;
            made.file = beside;
        }
        let go_back = |file: &Path| {
            if copied {
                let _ = fs::remove_file(file);
            } else if file != lay {
                let _ = shell::move_to(file, &lay);
            }
        };
        // copying it may have taken a while
        let called_off = self.cancel.is_cancelled().then(|| CANCELLED.to_owned());
        if let Some(why) = called_off.or_else(|| missing(&original)).filter(|_| copied) {
            go_back(&made.file);
            return Err(why);
        }
        // From here on it takes a moment, and stopping half-way would help nobody
        let recorded = fs::metadata(&original).ok();
        let first = patiently(|| (self.world.recycle)(&original)).map_err(|why| {
            go_back(&made.file);
            match why.as_str() {
                // Windows had no bin for it and asked
                CANCELLED => kept.into(),
                _ => format!("{why} · {kept}"),
            }
        })?;
        let mut binned = vec![first];
        originals.retain(|file| *file == original || self.goes_as_well(file, &mut binned));
        // a clip in another format keeps its own extension
        let name = original.with_extension(made.file.extension().unwrap_or_default());
        let mut done = Ok(());
        // it has that name already, or some other clip does
        if !name.exists() {
            let rename = || fs::rename(&made.file, &name).map_err(|e| if e.kind() == ErrorKind::NotFound { "File Not Found" } else { IN_USE }.into());
            match patiently(rename) {
                Ok(()) => made.file = name,
                Err(_) => done = Err(format!("{RECYCLED} · New File Is {}", file_name(&made.file))),
            }
        }
        keep_date(&made.file, recorded);
        if copied {
            let _ = fs::remove_file(&lay);
        }
        made.unchanged = false;
        let binned: Option<Vec<Trashed>> = binned.into_iter().rev().collect();
        let back = binned.map(|binned| Box::new(Back { there: made.file.clone(), was: lay.clone(), own: !meant, dated, left: stamp(&made.file), binned }));
        (self.send)(Msg::Replaced { swap: Swap { made: made.clone(), originals, part, meant }, was: lay, back });
        if done.is_ok() {
            self.finish(made);
        }
        done
    }

    /// Another clip that a merged video was made of. By now that has nearly got its place: this one goes, or it stays.
    fn goes_as_well(&self, file: &Path, binned: &mut Vec<Option<Trashed>>) -> bool {
        let gone = patiently(|| (self.world.recycle)(file)).map(|trashed| binned.push(trashed));
        if let Err(why) = &gone {
            let why = if why == CANCELLED { "Kept".into() } else { why.clone() };
            (self.send)(Msg::Kept { file: file.to_path_buf(), why });
        }
        gone.is_ok()
    }

    /// What was replaced in one go, the last of it first. One that has to stay as it is doesn't keep the others from going back.
    fn go_back(&self, all: &[Back]) -> Result<(), String> {
        for (which, back) in all.iter().enumerate().rev() {
            match self.give_way(back) {
                Ok(to) => (self.send)(Msg::Returned { which, to }),
                Err(Stays { why, .. }) if why == CANCELLED => return Err(why),
                Err(Stays { why, again }) => (self.send)(Msg::Stays { which, why, again }),
            }
        }
        Ok(())
    }

    /// The new file leaves the place of its originals, and they come back. Nothing is deleted or recycled before they are there, and
    /// until then every step can be taken back, so whatever goes wrong, all is as it was. Returns where the new file is from then
    /// on, if it isn't in the bin.
    fn give_way(&self, back: &Back) -> Result<Option<PathBuf>, Stays> {
        let Back { there, was, own, dated, left, binned } = back;
        self.begin("Undoing", file_name(there))?;
        if !self.let_go(there)? {
            return Err(IN_USE.into());
        }
        let never = |why: String| Stays { why, again: false };
        if binned.iter().any(Trashed::is_gone) {
            return Err(never(format!("Not In {}", shell::BIN)));
        }
        if !binned.iter().all(Trashed::is_there) {
            return Err(NO_DRIVE.into());
        }
        // it may have been deleted since, which leaves only the originals to see to
        let is_there = there.exists();
        if is_there && !left.zip(stamp(there)).is_some_and(|(left, now)| is_same(left, now)) {
            return Err(never(format!("{} Has Changed", file_name(there))));
        }
        if back.originals().any(|file| file.exists() && !same_file(file, there)) {
            return Err("File Name Taken".into());
        }
        if !shell::is_free(there) {
            return Err(IN_USE.into());
        }
        // Out of the way, but no further than one rename from where it was. A copy on another disk is whole before that
        let (mut aside, mut copy) = (there.clone(), None);
        let put_back = |aside: &Path, copy: &Option<PathBuf>| {
            if aside != there {
                let _ = patiently(|| shell::move_to(aside, there));
            }
            copy.iter().for_each(|copy| _ = fs::remove_file(copy));
        };
        if is_there && *own && !same_file(there, was) {
            let _ = was.parent().map(fs::create_dir_all);
            let home = recoder::unique_path(was.clone());
            if patiently(|| (self.world.bring)(there, &home))? { copy = Some(home) } else { aside = home }
            if self.cancel.is_cancelled() {
                put_back(&aside, &copy);
                return Err(CANCELLED.into());
            }
        }
        if is_there && aside == *there && !same_file(there, was) {
            let beside = recoder::unique_path(there.with_file_name(file_name(was)));
            patiently(|| shell::move_to(there, &beside)).inspect_err(|_| put_back(there, &copy))?;
            aside = beside;
        }
        // somebody may be watching an original in the bin, and goes on from its place in a moment
        let freed = back.binned().try_for_each(|(data, _)| if self.let_go(data)? { Ok(()) } else { Err(IN_USE.to_owned()) });
        freed.and_then(|()| patiently(|| (self.world.restore)(binned))).inspect_err(|_| put_back(&aside, &copy))?;
        if !is_there {
            return Ok(None);
        }
        if *own {
            if copy.is_some() {
                let _ = fs::remove_file(&aside);
            }
            let home = copy.unwrap_or(aside);
            keep_date(&home, dated.clone());
            return Ok(Some(home));
        }
        // the originals don't go again because of this one: it stays beside them then
        let recycled = patiently(|| (self.world.recycle)(&aside));
        Ok(recycled.is_err().then_some(aside))
    }

    /// Ask the player to close this file, and wait until it has, or the job is called off. A question that nobody takes up is
    /// answered too. False: it is still needed.
    fn let_go(&self, file: &Path) -> Result<bool, String> {
        let (closed, answer) = channel();
        (self.send)(Msg::LetGo { file: file.to_path_buf(), closed });
        loop {
            let answered = answer.recv_timeout(Duration::from_millis(20));
            if self.cancel.is_cancelled() {
                return Err(CANCELLED.into());
            }
            if answered != Err(RecvTimeoutError::Timeout) {
                return Ok(answered.is_err());
            }
        }
    }
}

/// Whether there is anything to encode in what will be cut out. Sound is small as it is.
fn has_picture(tools: &Tools, cut: &CutOptions) -> bool {
    !cut.audio_only && recoder::probe(tools, &cut.source).is_ok_and(|info| info.video.is_some())
}

/// A clip is as old as the moment it shows, whatever has been done to its file: that is what clips are sorted by.
fn keep_date(file: &Path, original: Option<fs::Metadata>) {
    let Some(was) = original else { return };
    let mut times = fs::FileTimes::new();
    if let Ok(at) = was.modified() {
        times = times.set_modified(at);
    }
    #[cfg(not(target_os = "linux"))]
    if let Ok(at) = was.created() {
        times = times.set_created(at);
    }
    let _ = fs::File::options().write(true).open(file).and_then(|file| file.set_times(times));
}

/// Virus scanners and Explorer look into files for a moment, and whoever has just closed one may not be done with it.
fn patiently<T>(mut act: impl FnMut() -> Result<T, String>) -> Result<T, String> {
    let until = Instant::now() + Duration::from_secs(3);
    loop {
        match act() {
            Err(why) if why == IN_USE && Instant::now() < until => thread::sleep(Duration::from_millis(100)),
            result => return result,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env::consts::EXE_SUFFIX;
    use std::process::Command;
    use std::sync::Mutex;

    /// None without ffmpeg: what needs it isn't tested then.
    fn tools() -> Option<Tools> {
        let tools = match std::env::var_os("RECODER_TEST_FFMPEG_DIR").map(PathBuf::from) {
            Some(dir) => Tools { ffmpeg: Some(dir.join(format!("ffmpeg{EXE_SUFFIX}"))), ffprobe: Some(dir.join(format!("ffprobe{EXE_SUFFIX}"))), source: recoder::ToolSource::System },
            None => recoder::find_tools(),
        };
        (tools.ffmpeg.is_some() && tools.ffprobe.is_some()).then_some(tools)
    }

    /// The bin is a folder next to the clips.
    fn to_bin(file: &Path) -> Result<Option<Trashed>, String> {
        let bin = file.with_file_name("bin");
        fs::create_dir_all(&bin).unwrap();
        let data = recoder::unique_path(bin.join(file.file_name().unwrap()));
        fs::rename(file, &data).map(|()| Some(Trashed::at(file, &data))).map_err(|e| e.to_string())
    }

    const LINK: &str = "https://files.catbox.moe/abc123.mp4";
    const WORLD: World = World { recycle: to_bin, restore: shell::restore_all, bring: shell::bring_to, upload: |_, _, _, _, _| Ok(LINK.into()) };

    /// A folder with three seconds of a test picture and two tracks of sound, gone again at the end.
    struct Room {
        folder: PathBuf,
        clip: PathBuf,
        tools: Tools,
    }

    /// What came out of a job.
    #[derive(Default)]
    struct Heard {
        /// everything but progress, in words
        said: Vec<String>,
        made: Vec<Made>,
        replaced: Vec<Swap>,
        /// what it takes to undo that
        back: Vec<Back>,
        uploaded: Option<Shared>,
    }

    impl Room {
        fn new(name: &str) -> Option<Room> {
            let tools = tools()?;
            let folder = std::env::temp_dir().join(format!("mvp-job-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&folder);
            fs::create_dir_all(&folder).unwrap();
            let clip = folder.join("clip.mp4");
            let mut ffmpeg = Command::new(tools.ffmpeg.as_ref().unwrap());
            ffmpeg.args(["-v", "error", "-f", "lavfi", "-i", "testsrc2=s=640x360:r=30:d=3", "-f", "lavfi", "-i", "sine=d=3", "-map", "0:v", "-map", "1:a", "-map", "1:a"]);
            ffmpeg.args(["-c:v", "libx264", "-preset", "ultrafast", "-crf", "10", "-pix_fmt", "yuv420p", "-g", "30", "-c:a", "aac"]);
            assert!(ffmpeg.arg(&clip).status().unwrap().success());
            Some(Room { folder, clip, tools })
        }

        fn files(&self) -> Vec<String> {
            let mut names: Vec<String> = fs::read_dir(&self.folder).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
            names.sort();
            names
        }

        /// The clip re-encoded, in its own place.
        fn recoded(&self) -> Vec<Step> {
            vec![recode(), Step::Replace { original: self.clip.clone(), part: false }]
        }

        fn cut(&self, name: &str) -> CutOptions {
            let (source, target) = (self.clip.clone(), self.folder.join(name));
            CutOptions { source, target, start: 0.5, end: 2.0, overwrite: false, exact: true, audio_only: false, keyframes: None, levels: Vec::new() }
        }

        /// The clip through all the steps, to the last message. `player` sees each one first.
        fn run(&self, world: World, steps: Vec<Step>, cancel: &Canceller, player: impl FnMut(&Msg)) -> Heard {
            self.run_at(&[], world, steps, cancel, player)
        }

        /// The same with its audio tracks as loud as this.
        fn run_at(&self, levels: &[f32], world: World, steps: Vec<Step>, cancel: &Canceller, mut player: impl FnMut(&Msg)) -> Heard {
            let input = Input { file: Some(self.clip.clone()), levels: levels.to_vec() };
            let rx = spawn_with(world, &Context::default(), &self.tools, &Encoders::default(), input, steps, cancel);
            let mut heard = Heard::default();
            for msg in rx {
                player(&msg);
                heard.said.extend(match msg {
                    Msg::Stage { title, file } => Some(format!("{title}: {file}")),
                    Msg::Progress(_) | Msg::Picture(_) => None,
                    Msg::Made(made) => {
                        heard.made.push(made.clone());
                        Some(format!("made {}", file_name(&made.file)))
                    }
                    Msg::Uploaded(shared) => {
                        heard.uploaded = Some(shared);
                        Some("uploaded".into())
                    }
                    Msg::LetGo { file, .. } => Some(format!("let go of {}", file_name(&file))),
                    Msg::Replaced { swap, back, .. } => {
                        heard.replaced.push(swap);
                        heard.back.extend(back.map(|back| *back));
                        None
                    }
                    Msg::Returned { which, to } => Some(format!("{which} is back{}", to.map_or_else(String::new, |to| format!(", {}", file_name(&to))))),
                    Msg::Stays { which, why, again } => Some(format!("{which} stays: {why}{}", if again { ", try again" } else { "" })),
                    Msg::Kept { file, why } => Some(format!("kept {}: {why}", file_name(&file))),
                    Msg::Failed(why) => Some(format!("failed: {why}")),
                    Msg::Finished => Some("finished".into()),
                });
            }
            heard
        }
    }

    impl Drop for Room {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.folder);
        }
    }

    fn recode() -> Step {
        Step::Convert { codec: CodecKey::H265, quality: 30, hardware: false }
    }

    fn swap(made: &Path, originals: &[&Path]) -> Swap {
        Swap { made: Made { file: made.to_path_buf(), ..Made::default() }, originals: originals.iter().map(|file| file.to_path_buf()).collect(), part: false, meant: false }
    }

    fn fit(target_bytes: u64) -> Step {
        Step::Fit { target_bytes, prefs: FitPrefs::default(), heard: vec![0] }
    }

    /// How loud a track of a file is, in dB.
    fn loudness(tools: &Tools, file: &Path, track: usize) -> f64 {
        let mut ffmpeg = Command::new(tools.ffmpeg.as_ref().unwrap());
        let out = ffmpeg.args(["-hide_banner", "-i"]).arg(file).args(["-map", &format!("0:a:{track}"), "-af", "volumedetect", "-f", "null", "-"]).output().unwrap();
        let said = String::from_utf8_lossy(&out.stderr).into_owned();
        said.split("mean_volume: ").nth(1).and_then(|rest| rest.split(' ').next()?.parse().ok()).unwrap_or_else(|| panic!("{said}"))
    }

    #[test]
    fn a_track_that_was_turned_down_is_quieter_in_whatever_comes_first() {
        static SENT: Mutex<Option<(f64, f64, f64)>> = Mutex::new(None);
        let Some(room) = Room::new("levels") else { return };
        let was = loudness(&room.tools, &room.clip, 0);
        let near = |is: f64, wanted: f64| assert!((is - wanted).abs() < 0.7, "{is} instead of {wanted}");
        // cut out, and then again: it isn't turned down twice
        let steps = vec![Step::Cut(room.cut("cut.mp4")), recode()];
        let heard = room.run_at(&[0.5, 1.0], WORLD, steps, &Canceller::default(), |_| {});
        let made = &heard.made.last().unwrap().file;
        near(loudness(&room.tools, made, 0), was - 6.0);
        near(loudness(&room.tools, made, 1), was);
        assert_eq!(heard.made.last().unwrap().levels, [0.5, 1.0]);
        // a file that would go up as it is
        let world = World {
            upload: |file, _, _, _, _| {
                let tools = tools().unwrap();
                *SENT.lock().unwrap() = Some((loudness(&tools, file, 0), loudness(&tools, file, 1), recoder::probe(&tools, file)?.duration));
                Ok(LINK.into())
            },
            ..WORLD
        };
        let heard = room.run_at(&[1.0, 0.5], world, vec![Step::Upload { host: Host::Catbox, userhash: None }], &Canceller::default(), |_| {});
        assert_eq!(heard.said, ["Preparing: clip.mp4", "Uploading: clip.mp4", "uploaded", "finished"]);
        let (first, second, long) = SENT.lock().unwrap().unwrap();
        near(first, was);
        near(second, was - 6.0);
        assert!((long - 3.0).abs() < 0.1, "{long}");
    }

    #[test]
    fn clips_become_one_and_pieces_upright() {
        let Some(room) = Room::new("merge") else { return };
        let part = |range| Part { source: room.clip.clone(), range, heard: vec![0], levels: vec![0.5, 1.0] };
        for (apart, levels) in [(true, vec![0.5, 1.0]), (false, vec![1.0])] {
            let merge = Step::Merge { parts: vec![part(None), part(Some((0.5, 1.5)))], apart, target: room.folder.join("both.mp4"), hardware: false };
            let heard = room.run(WORLD, vec![merge], &Canceller::default(), |_| {});
            let made = &heard.made[0];
            assert_eq!(heard.said, ["Merging: both.mp4".into(), format!("made {}", file_name(&made.file)), "finished".into()]);
            assert!((made.length - 4.0).abs() < 0.1, "{made:?}");
            assert_eq!((&made.levels, recoder::probe(&room.tools, &made.file).unwrap().audio.len()), (&levels, levels.len()), "a level for each track it has");
            let crop = Step::Vertical { part: part(Some((1.0, 2.0))), apart, at: 0.5, target: room.folder.join("tall.mp4"), hardware: false };
            let heard = room.run(WORLD, vec![crop], &Canceller::default(), |_| {});
            let made = &heard.made[0];
            assert_eq!(heard.said, ["Cropping: tall.mp4".into(), format!("made {}", file_name(&made.file)), "finished".into()]);
            assert_eq!((made.width, made.height, &made.levels), (1080, 1920, &levels));
        }
    }

    #[test]
    fn a_gif_is_made_beside_the_clip_and_nothing_is_left_of_one_that_is_called_off() {
        let Some(room) = Room::new("gif") else { return };
        let step = |range| Step::Gif(GifOptions { source: room.clip.clone(), range, prefs: Default::default(), target: room.clip.with_extension("gif") });
        let heard = room.run(WORLD, vec![step(None)], &Canceller::default(), |_| {});
        assert_eq!(heard.said, ["Exporting GIF: clip.gif", "made clip.gif", "finished"]);
        let made = &heard.made[0];
        assert_eq!((made.width, made.height, made.fps, made.levels.len()), (640, 360, 20.0, 0));
        assert!((made.length - 3.0).abs() < 0.02, "{made:?}");
        let heard = room.run(WORLD, vec![step(Some((1.0, 2.0)))], &Canceller::default(), |_| {});
        assert!((heard.made[0].length - 1.0).abs() < 0.02, "{:?}", heard.said);
        let cancel = Canceller::default();
        let heard = room.run(WORLD, vec![step(None)], &cancel, |msg| if matches!(msg, Msg::Progress(_)) { cancel.cancel() });
        assert_eq!(heard.said, ["Exporting GIF: clip.gif", "failed: Cancelled", "finished"]);
        assert_eq!(room.files(), ["clip (2).gif", "clip.gif", "clip.mp4"]);
    }

    #[test]
    fn a_cut_tells_what_it_has_made() {
        let Some(room) = Room::new("cut") else { return };
        let heard = room.run(WORLD, vec![Step::Cut(room.cut("ace.mp4"))], &Canceller::default(), |_| {});
        assert_eq!(heard.said, ["Cutting: ace.mp4", "made ace.mp4", "finished"]);
        let made = &heard.made[0];
        assert_eq!((made.width, made.height, made.fps, made.unchanged), (640, 360, 30.0, false));
        assert!((made.length - 1.5).abs() < 0.05, "{made:?}");
        assert_eq!(made.size, fs::metadata(&made.file).unwrap().len());
        // only the sound: there is no picture to tell about
        let sound = CutOptions { audio_only: true, ..room.cut("ace.m4a") };
        let made = room.run(WORLD, vec![Step::Cut(sound)], &Canceller::default(), |_| {}).made.remove(0);
        assert_eq!((made.width, made.height, made.fps), (0, 0, 0.0));
        assert!((made.length - 1.5).abs() < 0.05, "{made:?}");
    }

    #[test]
    fn an_original_is_replaced_once_the_player_has_let_go_of_it() {
        let Some(room) = Room::new("replace") else { return };
        let original = fs::read(&room.clip).unwrap();
        // a clip from a month ago
        let recorded = std::time::SystemTime::now() - Duration::from_secs(30 * 24 * 3600);
        fs::File::options().write(true).open(&room.clip).and_then(|clip| clip.set_modified(recorded)).unwrap();
        let heard = room.run(WORLD, room.recoded(), &Canceller::default(), |msg| {
            if let Msg::LetGo { file, .. } = msg {
                // everything that takes long is done by now, and the player still has its clip
                assert_eq!(file, &room.clip);
                thread::sleep(Duration::from_millis(200));
                assert_eq!(room.files(), ["clip (converted).mp4", "clip.mp4"]);
            }
        });
        let said = ["Re-encoding: clip.mp4", "made clip (converted).mp4", "Replacing Original: clip.mp4", "let go of clip.mp4", "made clip.mp4", "finished"];
        assert_eq!(heard.said, said);
        assert_eq!(room.files(), ["bin", "clip.mp4"]);
        assert_eq!(fs::read(room.folder.join("bin/clip.mp4")).unwrap(), original);
        let made = &heard.made[1];
        assert_eq!((made.size, made.file.as_path()), (fs::metadata(&room.clip).unwrap().len(), room.clip.as_path()));
        assert_eq!(recoder::probe(&room.tools, &room.clip).unwrap().audio.len(), 2, "every track is kept");
        let age = fs::metadata(&room.clip).unwrap().modified().unwrap().duration_since(recorded).unwrap_or_default();
        assert!(age < Duration::from_secs(2), "it is as old as it was, not {age:?} younger");
    }

    #[test]
    fn what_is_made_of_a_clip_that_is_called_something_else_by_then_stays_beside_it() {
        let Some(room) = Room::new("renamed") else { return };
        let ace = room.folder.join("ace.mp4");
        // the rename has waited for the encoder to be done with the file
        let heard = room.run(WORLD, room.recoded(), &Canceller::default(), |msg| {
            if matches!(msg, Msg::LetGo { .. }) {
                fs::rename(&room.clip, &ace).unwrap();
            }
        });
        assert_eq!(heard.said[4..], ["failed: clip.mp4 Not Found", "finished"]);
        assert_eq!(room.files(), ["ace.mp4", "clip (converted).mp4"]);
    }

    #[test]
    fn a_cut_can_take_the_originals_place_in_its_own_format() {
        let Some(room) = Room::new("cut-replace") else { return };
        let steps = |target| vec![Step::Cut(room.cut(target)), Step::Replace { original: room.clip.clone(), part: true }];
        let heard = room.run(WORLD, steps("part.mkv"), &Canceller::default(), |_| {});
        assert_eq!(file_name(&heard.made.last().unwrap().file), "clip.mkv");
        assert_eq!(room.files(), ["bin", "clip.mkv"]);
        // where that name belongs to another clip, the new one keeps the one it was made under
        fs::rename(room.folder.join("bin/clip.mp4"), &room.clip).unwrap();
        let heard = room.run(WORLD, steps("part.mkv"), &Canceller::default(), |_| {});
        assert_eq!(file_name(&heard.made.last().unwrap().file), "part.mkv");
        assert_eq!(room.files(), ["bin", "clip.mkv", "part.mkv"]);
    }

    #[test]
    fn what_was_made_before_can_take_the_originals_place_and_stays_otherwise() {
        let Some(room) = Room::new("later") else { return };
        let blurred = room.folder.join("clip - Blur.mp4");
        fs::write(&blurred, "blurred").unwrap();
        let steps = || vec![Step::Exchange(vec![swap(&blurred, &[&room.clip])])];
        // called off, and let go of in the same moment: both are as they were
        let cancel = Canceller::default();
        let heard = room.run(WORLD, steps(), &cancel, |msg| {
            if matches!(msg, Msg::LetGo { .. }) {
                cancel.cancel();
            }
        });
        assert_eq!(heard.said, ["Replacing Original: clip.mp4", "let go of clip.mp4", "failed: Cancelled", "finished"]);
        assert_eq!(room.files(), ["clip - Blur.mp4", "clip.mp4"]);
        let heard = room.run(WORLD, steps(), &Canceller::default(), |_| {});
        let said = ["Replacing Original: clip.mp4", "let go of clip.mp4", "let go of clip - Blur.mp4", "made clip.mp4", "finished"];
        assert_eq!(heard.said, said);
        assert_eq!(room.files(), ["bin", "clip.mp4"]);
        assert_eq!(fs::read(&room.clip).unwrap(), b"blurred");
        // it has been deleted since: the original stays where it is
        let heard = room.run(WORLD, steps(), &Canceller::default(), |_| {});
        assert_eq!(heard.said[3..], ["failed: clip - Blur.mp4 Not Found", "finished"]);
        assert_eq!(fs::read(&room.clip).unwrap(), b"blurred");
    }

    #[test]
    fn what_was_made_elsewhere_comes_beside_the_original_first() {
        let Some(room) = Room::new("elsewhere") else { return };
        let clips = room.folder.join("clips");
        fs::create_dir_all(&clips).unwrap();
        let blurred = clips.join("clip - Blur.mkv");
        fs::write(&blurred, "blurred").unwrap();
        // some other file has that name there
        fs::write(room.folder.join("clip - Blur.mkv"), "other").unwrap();
        let steps = || vec![Step::Exchange(vec![swap(&blurred, &[&room.clip])])];
        // the original can't go: the new one is back where it was, for another try
        let stuck = World { recycle: |_| Err("No Access".into()), ..WORLD };
        let heard = room.run(stuck, steps(), &Canceller::default(), |_| {});
        assert_eq!(heard.said[3], "failed: No Access · Both Files Kept");
        assert_eq!((room.files(), blurred.exists()), (vec!["clip - Blur.mkv".into(), "clip.mp4".into(), "clips".into()], true));
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            // somebody has it open and doesn't let go: the original isn't touched
            let held = fs::OpenOptions::new().read(true).share_mode(3).open(&blurred).unwrap();
            let heard = room.run(WORLD, steps(), &Canceller::default(), |_| {});
            assert_eq!(heard.said[3], "failed: File In Use · Both Files Kept");
            drop(held);
        }
        let heard = room.run(WORLD, steps(), &Canceller::default(), |_| {});
        assert_eq!(heard.said[3], "made clip.mkv");
        assert_eq!((room.files(), blurred.exists()), (vec!["bin".into(), "clip - Blur.mkv".into(), "clip.mkv".into(), "clips".into()], false));
        assert_eq!(fs::read(room.folder.join("clip.mkv")).unwrap(), b"blurred");
        assert_eq!(fs::read(room.folder.join("clip - Blur.mkv")).unwrap(), b"other");
    }

    #[test]
    fn what_was_made_on_another_disk_stays_there_until_it_has_its_place() {
        let Some(room) = Room::new("disk") else { return };
        let clips = room.folder.join("clips");
        fs::create_dir_all(&clips).unwrap();
        let blurred = clips.join("clip - Blur.mp4");
        fs::write(&blurred, "blurred").unwrap();
        let original = fs::read(&room.clip).unwrap();
        let steps = || vec![Step::Exchange(vec![swap(&blurred, &[&room.clip])])];
        let untouched = |what: &str| {
            assert_eq!((room.files(), fs::read(&blurred).unwrap()), (vec!["clip.mp4".into(), "clips".into()], b"blurred".to_vec()), "{what}");
            assert!(fs::read(&room.clip).unwrap() == original, "{what}");
        };
        fn copy(from: &Path, to: &Path) -> Result<bool, String> {
            fs::copy(from, to).map(|_| true).map_err(|e| e.to_string())
        }
        // called off while it is copied
        static CALLED_OFF: OnceLock<Canceller> = OnceLock::new();
        let slow = World {
            bring: |from, to| {
                CALLED_OFF.wait().cancel();
                copy(from, to)
            },
            ..WORLD
        };
        let heard = room.run(slow, steps(), CALLED_OFF.get_or_init(Canceller::default), |_| {});
        assert_eq!(heard.said[3..], ["failed: Cancelled", "finished"]);
        untouched("called off");
        let stuck = World { bring: copy, recycle: |_| Err("No Access".into()), ..WORLD };
        room.run(stuck, steps(), &Canceller::default(), |_| {});
        untouched("the original can't go");
        // the original gets another name meanwhile
        let renamed = World {
            bring: |from, to| {
                fs::rename(to.with_file_name("clip.mp4"), to.with_file_name("ace.mp4")).unwrap();
                copy(from, to)
            },
            ..WORLD
        };
        let heard = room.run(renamed, steps(), &Canceller::default(), |_| {});
        assert_eq!((&heard.said[3..], room.files()), (&["failed: clip.mp4 Not Found".to_owned(), "finished".into()][..], vec!["ace.mp4".into(), "clips".into()]));
        fs::rename(room.folder.join("ace.mp4"), &room.clip).unwrap();
        untouched("another name");
        let heard = room.run(World { bring: copy, ..WORLD }, steps(), &Canceller::default(), |_| {});
        assert_eq!((heard.said[3].as_str(), room.files(), blurred.exists()), ("made clip.mp4", vec!["bin".into(), "clip.mp4".into(), "clips".into()], false));
        assert_eq!(fs::read(&room.clip).unwrap(), b"blurred");
        // in the other format there is a clip of that name already: it keeps its own, and there is still only one of it
        let other = clips.join("clip - Blur.mkv");
        fs::write(&other, "again").unwrap();
        fs::write(room.folder.join("clip.mkv"), "somebody's").unwrap();
        let steps = vec![Step::Exchange(vec![swap(&other, &[&room.clip])])];
        let heard = room.run(World { bring: copy, ..WORLD }, steps, &Canceller::default(), |_| {});
        assert_eq!((heard.said[3].as_str(), other.exists()), ("made clip - Blur.mkv", false));
        assert_eq!(room.files(), ["bin", "clip - Blur.mkv", "clip.mkv", "clips"]);
        assert_eq!(fs::read(room.folder.join("clip.mkv")).unwrap(), b"somebody's");
    }

    #[test]
    fn whatever_is_made_of_a_clip_can_take_its_place_at_once() {
        let Some(room) = Room::new("at-once") else { return };
        let upscale = || Step::Upscale { scaler: recoder::Scaler::Point, lines: 720, codec: CodecKey::H264, hardware: false, shader: None };
        let part = Part { source: room.clip.clone(), range: None, heard: vec![0], levels: Vec::new() };
        let crop = Step::Vertical { part, apart: true, at: 0.5, target: room.folder.join("clip - Vertical.mp4"), hardware: false };
        let replace = || Step::Replace { original: room.clip.clone(), part: false };
        let original = fs::read(&room.clip).unwrap();
        for (step, size) in [(upscale(), (1280, 720)), (fit(1_000_000), (640, 360)), (crop, (1080, 1920))] {
            let was = fs::metadata(&room.clip).unwrap().modified().unwrap();
            let heard = room.run(WORLD, vec![step, replace()], &Canceller::default(), |_| {});
            assert_eq!(room.files(), ["bin", "clip.mp4"], "{:?}", heard.said);
            let made = heard.made.last().unwrap();
            assert_eq!((made.file.as_path(), (made.width, made.height)), (room.clip.as_path(), size));
            assert_eq!(heard.replaced, [Swap { made: made.clone(), originals: vec![room.clip.clone()], part: false, meant: true }]);
            assert!(fs::read(room.folder.join("bin/clip.mp4")).unwrap() == original && fs::read(&room.clip).unwrap() != original);
            assert_eq!(fs::metadata(&room.clip).unwrap().modified().unwrap(), was);
            fs::rename(room.folder.join("bin/clip.mp4"), &room.clip).unwrap();
        }
        // one that fits already is what comes out, and nothing takes its place
        let silent = room.folder.join("small.mp4");
        let mut ffmpeg = Command::new(room.tools.ffmpeg.as_ref().unwrap());
        assert!(ffmpeg.args(["-v", "error", "-i"]).arg(&room.clip).args(["-map", "0:v", "-map", "0:a:0", "-c", "copy"]).arg(&silent).status().unwrap().success());
        let small = Room { clip: silent.clone(), folder: room.folder.join("small"), tools: room.tools.clone() };
        let steps = vec![fit(100_000_000), Step::Replace { original: silent.clone(), part: false }];
        let heard = small.run(WORLD, steps, &Canceller::default(), |_| {});
        assert_eq!(heard.said, ["Fitting: small.mp4", "made small.mp4", "finished"]);
        assert!(heard.made[0].unchanged && heard.replaced.is_empty() && silent.exists());
        // something else still needs the clip: both are there, and no more is done about it
        let heard = room.run(WORLD, vec![upscale(), replace()], &Canceller::default(), |msg| {
            if let Msg::LetGo { closed, .. } = msg {
                closed.send(()).unwrap();
            }
        });
        assert_eq!(heard.said, ["Upscaling: clip.mp4", "made clip - Upscaled.mp4", "Replacing Original: clip.mp4", "let go of clip.mp4", "finished"]);
        assert!(heard.replaced.is_empty() && fs::read(&room.clip).unwrap() == original && heard.made[0].file.exists());
    }

    /// `merged.mp4` in the folder of a second clip, and three that it was made of.
    fn merged(room: &Room) -> (PathBuf, [PathBuf; 3]) {
        let elsewhere = room.folder.join("clips");
        fs::create_dir_all(&elsewhere).unwrap();
        let (made, all) = (elsewhere.join("merged.mp4"), [room.folder.join("one.mkv"), elsewhere.join("two.mp4"), room.folder.join("three.mp4")]);
        for file in all.iter().chain([&made]) {
            fs::write(file, file_name(file)).unwrap();
        }
        (made, all)
    }

    #[test]
    fn a_merged_video_takes_the_place_of_the_first_and_all_of_them_go() {
        let Some(room) = Room::new("gather") else { return };
        let (made, [one, two, three]) = merged(&room);
        let steps = || vec![Step::Exchange(vec![swap(&made, &[&one, &two, &three])])];
        let heard = room.run(WORLD, steps(), &Canceller::default(), |msg| {
            if matches!(msg, Msg::LetGo { .. }) {
                assert!([&made, &one, &two, &three].iter().all(|file| file.exists()), "nothing has moved yet");
            }
        });
        let asked = ["let go of one.mkv", "let go of two.mp4", "let go of three.mp4", "let go of merged.mp4"];
        assert_eq!(heard.said[0], "Replacing Originals: one.mkv");
        assert_eq!((&heard.said[1..5], &heard.said[5..]), (&asked.map(String::from)[..], &["made one.mp4".to_owned(), "finished".into()][..]));
        assert_eq!(room.files(), ["bin", "clip.mp4", "clips", "one.mp4"]);
        assert_eq!(fs::read(room.folder.join("one.mp4")).unwrap(), b"merged.mp4");
        assert!(["bin/one.mkv", "clips/bin/two.mp4", "bin/three.mp4"].iter().all(|file| room.folder.join(file).exists()));
        assert_eq!(heard.replaced[0].originals, [one.clone(), two.clone(), three.clone()]);
        // one that is gone by then is no reason to keep the rest
        fs::remove_dir_all(room.folder.join("bin")).unwrap();
        fs::remove_file(room.folder.join("one.mp4")).unwrap();
        let (made, [one, two, three]) = merged(&room);
        fs::remove_file(&two).unwrap();
        let heard = room.run(WORLD, vec![Step::Exchange(vec![swap(&made, &[&one, &two, &three])])], &Canceller::default(), |_| {});
        assert_eq!(heard.replaced[0].originals, [one, three]);
    }

    #[test]
    fn nothing_is_lost_when_one_of_several_has_to_stay() {
        let Some(room) = Room::new("stays") else { return };
        let (made, [one, two, three]) = merged(&room);
        let steps = || vec![Step::Exchange(vec![swap(&made, &[&one, &two, &three])])];
        let all = [&made, &one, &two, &three];
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            // somebody has it open: none of them is touched
            let held = fs::OpenOptions::new().read(true).share_mode(3).open(&two).unwrap();
            let heard = room.run(WORLD, steps(), &Canceller::default(), |_| {});
            assert_eq!(heard.said[5..], ["failed: two.mp4 In Use · All Files Kept", "finished"]);
            assert!(all.iter().all(|file| fs::read(file).unwrap() == file_name(file).as_bytes()));
            drop(held);
        }
        // the first can't go, and so the others don't either
        let stuck = World { recycle: |file| if file_name(file) == "one.mkv" { Err("No Access".into()) } else { to_bin(file) }, ..WORLD };
        let heard = room.run(stuck, steps(), &Canceller::default(), |_| {});
        assert_eq!(heard.said[5..], ["failed: No Access · All Files Kept", "finished"]);
        assert!(all.iter().all(|file| file.exists()));
        // another one can't, which only shows once the first has gone: it is said which
        let stuck = World { recycle: |file| if file_name(file) == "two.mp4" { Err("No Access".into()) } else { to_bin(file) }, ..WORLD };
        let heard = room.run(stuck, steps(), &Canceller::default(), |_| {});
        assert_eq!(heard.said[5..], ["kept two.mp4: No Access", "made one.mp4", "finished"]);
        assert_eq!((heard.replaced[0].originals.clone(), two.exists(), three.exists()), (vec![one, three.clone()], true, false));
        assert_eq!(fs::read(room.folder.join("one.mp4")).unwrap(), b"merged.mp4");
    }

    #[test]
    fn what_was_made_does_not_go_with_a_clip_whose_name_it_has() {
        let Some(room) = Room::new("name") else { return };
        let (made, [one, two, three]) = merged(&room);
        // the third one was deleted, and somebody called the merged video that
        fs::rename(&made, &three).unwrap();
        let heard = room.run(WORLD, vec![Step::Exchange(vec![swap(&three, &[&one, &two, &three])])], &Canceller::default(), |_| {});
        assert_eq!(heard.replaced[0].originals, [one, two]);
        assert_eq!((fs::read(room.folder.join("one.mp4")).unwrap(), three.exists()), (b"merged.mp4".to_vec(), false));
        // the only one: this has its place already
        let same = if cfg!(windows) { room.folder.join("CLIP.mp4") } else { room.clip.clone() };
        let heard = room.run(WORLD, vec![Step::Exchange(vec![swap(&same, &[&room.clip])])], &Canceller::default(), |_| {});
        assert_eq!((heard.said, room.clip.exists()), (vec!["failed: Original Not Found".into(), "finished".into()], true));
    }

    #[test]
    fn of_several_each_takes_its_own_place() {
        let Some(room) = Room::new("each") else { return };
        let files = ["a", "b", "c"].map(|name| (room.folder.join(format!("{name} - Fit.mp4")), room.folder.join(format!("{name}.mkv"))));
        let write = || files.iter().for_each(|(made, original)| [made, original].iter().for_each(|file| fs::write(file, file_name(file)).unwrap()));
        let steps = || vec![Step::Exchange(files.iter().map(|(made, original)| swap(made, &[original])).collect())];
        write();
        let stuck = World { recycle: |file| if file_name(file) == "b.mkv" { Err("No Access".into()) } else { to_bin(file) }, ..WORLD };
        let heard = room.run(stuck, steps(), &Canceller::default(), |_| {});
        assert!(heard.said.contains(&"kept b.mkv: No Access · Both Files Kept".into()), "{:?}", heard.said);
        assert_eq!((heard.replaced.len(), heard.said.last().unwrap().as_str()), (2, "finished"));
        assert_eq!(room.files(), ["a.mp4", "b - Fit.mp4", "b.mkv", "bin", "c.mp4", "clip.mp4"]);
        assert_eq!(fs::read(room.folder.join("c.mp4")).unwrap(), b"c - Fit.mp4");
        // where none of them could, that is a failure like any other
        write();
        let heard = room.run(World { recycle: |_| Err("No Access".into()), ..WORLD }, steps(), &Canceller::default(), |_| {});
        assert_eq!(heard.said[heard.said.len() - 2..], ["failed: No Access · Both Files Kept", "finished"]);
    }

    /// Everything in the room: names, contents and dates, both of them where there are two.
    fn all_of(folder: &Path) -> Vec<(PathBuf, Vec<u8>, [Option<SystemTime>; 2])> {
        let mut all = Vec::new();
        for file in fs::read_dir(folder).unwrap().flatten().map(|entry| entry.path()) {
            if file.is_dir() {
                all.extend(all_of(&file));
            } else {
                let meta = fs::metadata(&file).unwrap();
                let made = meta.created().ok().filter(|_| !cfg!(target_os = "linux"));
                all.push((file.clone(), fs::read(&file).unwrap(), [meta.modified().ok(), made]));
            }
        }
        all.sort();
        all
    }

    /// Takes these back, and returns what was said after the player had let go of the files.
    fn undo(room: &Room, world: World, back: &[Back]) -> Vec<String> {
        let mut said = room.run(world, vec![Step::GoBack(back.to_vec())], &Canceller::default(), |_| {}).said;
        assert_eq!(said.pop().unwrap(), "finished");
        said.retain(|said| !said.starts_with("Undoing: ") && !said.starts_with("let go of "));
        said
    }

    /// `made` in the place of these, and how to undo that.
    fn exchanged(room: &Room, world: World, made: &Path, originals: &[&Path]) -> Back {
        let mut heard = room.run(world, vec![Step::Exchange(vec![swap(made, originals)])], &Canceller::default(), |_| {});
        heard.back.pop().unwrap_or_else(|| panic!("{:?}", heard.said))
    }

    #[test]
    fn a_replaced_original_comes_back_as_it_was() {
        let Some(room) = Room::new("undo") else { return };
        let before = all_of(&room.folder);
        let first = room.run(WORLD, room.recoded(), &Canceller::default(), |_| {}).back.remove(0);
        let once = all_of(&room.folder);
        // twice in a row: the second is made of the first
        let second = room.run(WORLD, room.recoded(), &Canceller::default(), |_| {}).back.remove(0);
        assert_eq!(room.files(), ["bin", "clip.mp4"]);
        let again = fs::read(&room.clip).unwrap();
        // not that one yet: what is in its place now is something else
        let said = undo(&room, WORLD, std::slice::from_ref(&first));
        assert!(said == ["0 stays: clip.mp4 Has Changed"] && fs::read(&room.clip).unwrap() == again, "{said:?}");
        let said = undo(&room, WORLD, &[second]);
        assert_eq!((said, room.files()), (vec!["0 is back".into()], vec!["bin".into(), "clip.mp4".into()]));
        assert!(all_of(&room.folder).iter().filter(|(file, ..)| *file != room.folder.join("bin/clip (converted).mp4")).eq(&once));
        // what was only made to take the place is in the bin, under the name it was made with
        assert!(fs::read(room.folder.join("bin/clip (converted).mp4")).unwrap() == again);
        assert_eq!(undo(&room, WORLD, &[first]), ["0 is back"]);
        assert_eq!(all_of(&room.folder).into_iter().filter(|(file, ..)| *file == room.clip).collect::<Vec<_>>(), before);
        assert_eq!(all_of(&room.folder).len(), 3, "and nothing of it is lost");
    }

    #[test]
    fn an_original_that_is_watched_in_the_bin_is_let_go_of_before_it_comes_back() {
        let Some(room) = Room::new("watched") else { return };
        let (made, [one, two, three]) = merged(&room);
        let back = exchanged(&room, WORLD, &made, &[&one, &two, &three]);
        let binned: Vec<(PathBuf, PathBuf)> = back.binned().map(|(data, file)| (data.into(), file.into())).collect();
        assert!(binned.iter().map(|(_, file)| file).eq([&one, &two, &three]) && binned.iter().all(|(data, _)| data.exists()));
        let asked = |back: &Back| {
            let mut asked = Vec::new();
            room.run(WORLD, vec![Step::GoBack(vec![back.clone()])], &Canceller::default(), |msg| {
                if let Msg::LetGo { file, .. } = msg {
                    asked.push((file.clone(), file.exists(), one.exists()));
                }
            });
            asked
        };
        // where nothing comes back, nobody who watches it is disturbed
        let kept = fs::read(&back.there).unwrap();
        fs::write(&back.there, "another").unwrap();
        assert_eq!(asked(&back), [(back.there.clone(), true, false)]);
        fs::write(&back.there, kept).unwrap();
        fs::File::options().write(true).open(&back.there).unwrap().set_modified(back.left.unwrap().1).unwrap();
        assert!(asked(&back).into_iter().eq([&back.there].into_iter().chain(binned.iter().map(|(data, _)| data)).map(|file| (file.clone(), true, false))));
        assert!(binned.iter().all(|(data, file)| file.exists() && !data.exists()));
    }

    #[test]
    fn what_had_a_place_of_its_own_goes_back_there() {
        let Some(room) = Room::new("own") else { return };
        let elsewhere = room.folder.join("clips");
        fs::create_dir_all(&elsewhere).unwrap();
        // beside the original and in another folder, in the same format and in another
        for blurred in [room.folder.join("clip - Blur.mp4"), room.folder.join("clip - Blur.mkv"), elsewhere.join("clip - Blur.mkv")] {
            fs::write(&blurred, "blurred").unwrap();
            let before = all_of(&room.folder);
            let back = exchanged(&room, WORLD, &blurred, &[&room.clip]);
            assert_eq!(back.there, room.clip.with_extension(blurred.extension().unwrap()));
            assert!(!blurred.exists());
            assert_eq!(undo(&room, WORLD, std::slice::from_ref(&back)), [format!("0 is back, {}", file_name(&blurred))]);
            assert!(all_of(&room.folder) == before, "names, contents and dates");
            // its name is somebody else's by now, or its folder is gone
            let back = exchanged(&room, WORLD, &blurred, &[&room.clip]);
            fs::write(&blurred, "another").unwrap();
            let numbered = recoder::unique_path(blurred.clone());
            assert_eq!(undo(&room, WORLD, std::slice::from_ref(&back)), [format!("0 is back, {}", file_name(&numbered))]);
            assert_eq!([&blurred, &numbered].map(|file| fs::read(file).unwrap()), [b"another".to_vec(), b"blurred".to_vec()]);
            [&blurred, &numbered].into_iter().for_each(|file| fs::remove_file(file).unwrap());
        }
        let blurred = elsewhere.join("clip - Blur.mp4");
        fs::write(&blurred, "blurred").unwrap();
        let back = exchanged(&room, WORLD, &blurred, &[&room.clip]);
        fs::remove_dir(&elsewhere).unwrap();
        assert_eq!(undo(&room, WORLD, &[back]), ["0 is back, clip - Blur.mp4"]);
        assert_eq!(fs::read(&blurred).unwrap(), b"blurred");
        // one that never got the name, because another clip has it
        let kept = room.folder.join("clip - Blur.mkv");
        [&kept, &room.folder.join("clip.mkv")].into_iter().for_each(|file| fs::write(file, file_name(file)).unwrap());
        let before = all_of(&room.folder);
        let back = exchanged(&room, WORLD, &kept, &[&room.clip]);
        assert_eq!(back.there, kept);
        assert_eq!(undo(&room, WORLD, &[back]), ["0 is back, clip - Blur.mkv"]);
        assert!(all_of(&room.folder) == before);
    }

    #[test]
    fn what_had_to_wait_for_its_place_goes_to_the_bin_all_the_same() {
        let Some(room) = Room::new("waited") else { return };
        let made = room.folder.join("clip (converted).mp4");
        fs::write(&made, "recoded").unwrap();
        // something else still needed the original when it was done, and so it lay beside that for a while
        let swap = Swap { meant: true, ..swap(&made, &[&room.clip]) };
        let back = room.run(WORLD, vec![Step::Exchange(vec![swap])], &Canceller::default(), |_| {}).back;
        assert_eq!(undo(&room, WORLD, &back), ["0 is back"]);
        assert_eq!(room.files(), ["bin", "clip.mp4"]);
        assert_eq!(fs::read(room.folder.join("bin/clip (converted).mp4")).unwrap(), b"recoded");
    }

    #[test]
    fn all_clips_that_a_video_was_merged_of_come_back() {
        let Some(room) = Room::new("apart") else { return };
        let (made, [one, two, three]) = merged(&room);
        let before = all_of(&room.folder);
        let back = exchanged(&room, WORLD, &made, &[&one, &two, &three]);
        assert!(back.originals().eq([&one, &two, &three]), "the first one first");
        // the name of one of them is taken: all is as it was, and not only that one
        let replaced = all_of(&room.folder);
        fs::write(&three, "another").unwrap();
        assert_eq!(undo(&room, WORLD, std::slice::from_ref(&back)), ["0 stays: File Name Taken, try again"]);
        assert_eq!(fs::read(&three).unwrap(), b"another");
        fs::remove_file(&three).unwrap();
        assert!(all_of(&room.folder) == replaced);
        assert_eq!(undo(&room, WORLD, &[back]), ["0 is back, merged.mp4"]);
        assert!(all_of(&room.folder) == before);
    }

    #[test]
    fn nothing_is_lost_when_an_undo_fails_half_way() {
        let Some(room) = Room::new("half-way") else { return };
        fn copy(from: &Path, to: &Path) -> Result<bool, String> {
            fs::copy(from, to).map(|_| true).map_err(|e| e.to_string())
        }
        fn full(_: &[Trashed]) -> Result<(), String> {
            Err("Disk Full".into())
        }
        let clips = room.folder.join("clips");
        fs::create_dir_all(&clips).unwrap();
        let blurred = clips.join("clip - Blur.mp4");
        fs::write(&blurred, "blurred").unwrap();
        let own = exchanged(&room, WORLD, &blurred, &[&room.clip]);
        let as_it_was = |back: &Back, world: World, says: &str| {
            let before = all_of(&room.folder);
            assert_eq!(undo(&room, world, std::slice::from_ref(back)), [says]);
            assert!(all_of(&room.folder) == before, "{says}");
        };
        // the original can't come back: neither where the new file was moved out of its way, nor where it was copied to another disk
        as_it_was(&own, World { restore: full, ..WORLD }, "0 stays: Disk Full, try again");
        as_it_was(&own, World { restore: full, bring: copy, ..WORLD }, "0 stays: Disk Full, try again");
        // that disk has no room for it
        as_it_was(&own, World { bring: |_, _| Err("Disk Full".into()), ..WORLD }, "0 stays: Disk Full, try again");
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            let held = fs::OpenOptions::new().read(true).share_mode(3).open(&room.clip).unwrap();
            as_it_was(&own, WORLD, "0 stays: File In Use, try again");
            drop(held);
        }
        // called off while it is copied
        static CALLED_OFF: OnceLock<Canceller> = OnceLock::new();
        let slow = World {
            bring: |from, to| {
                CALLED_OFF.wait().cancel();
                copy(from, to)
            },
            ..WORLD
        };
        let before = all_of(&room.folder);
        let heard = room.run(slow, vec![Step::GoBack(vec![own.clone()])], CALLED_OFF.get_or_init(Canceller::default), |_| {});
        assert_eq!(heard.said[2..], ["failed: Cancelled", "finished"]);
        assert!(all_of(&room.folder) == before);
        // and at last
        assert_eq!(undo(&room, World { bring: copy, ..WORLD }, &[own]), ["0 is back, clip - Blur.mp4"]);
        assert_eq!((room.files(), fs::read(&blurred).unwrap()), (vec!["bin".into(), "clip.mp4".into(), "clips".into()], b"blurred".to_vec()));

        // one that was only made to take the place: it stays beside the original when it can't go to the bin
        let original = fs::read(&room.clip).unwrap();
        let made = room.run(WORLD, room.recoded(), &Canceller::default(), |_| {}).back.remove(0);
        as_it_was(&made, World { restore: full, ..WORLD }, "0 stays: Disk Full, try again");
        let new = fs::read(&room.clip).unwrap();
        for (refusal, stuck) in [("no bin", World { recycle: |_| Err("Cancelled".into()), ..WORLD }), ("no right", World { recycle: |_| Err("No Access".into()), ..WORLD })] {
            assert_eq!(undo(&room, stuck, std::slice::from_ref(&made)), ["0 is back, clip (converted).mp4"], "{refusal}");
            let beside = room.folder.join("clip (converted).mp4");
            assert!(fs::read(&room.clip).unwrap() == original && fs::read(&beside).unwrap() == new, "{refusal}");
            // once more
            to_bin(&room.clip).unwrap();
            fs::rename(&beside, &room.clip).unwrap();
        }
    }

    #[test]
    fn what_can_never_be_undone_says_so_and_touches_nothing() {
        let Some(room) = Room::new("never") else { return };
        let blurred = room.folder.join("clip - Blur.mp4");
        fs::write(&blurred, "blurred").unwrap();
        // Windows had no bin for it, asked, and was told to go on
        let nuked = World { recycle: |file| fs::remove_file(file).map(|()| None).map_err(|e| e.to_string()), ..WORLD };
        let spare = room.folder.join("spare.mp4");
        fs::copy(&room.clip, &spare).unwrap();
        let heard = room.run(nuked, vec![Step::Exchange(vec![swap(&blurred, &[&spare])])], &Canceller::default(), |_| {});
        assert_eq!((heard.replaced.len(), heard.back.len()), (1, 0));
        fs::rename(&spare, &blurred).unwrap();
        // somebody has put something else in its place, or worked on it
        let back = exchanged(&room, WORLD, &blurred, &[&room.clip]);
        let ours = room.folder.join("ours.mp4");
        fs::rename(&room.clip, &ours).unwrap();
        fs::write(&room.clip, "somebody's").unwrap();
        assert_eq!(undo(&room, WORLD, std::slice::from_ref(&back)), ["0 stays: clip.mp4 Has Changed"]);
        assert_eq!(fs::read(&room.clip).unwrap(), b"somebody's");
        // it is gone altogether: the original comes back all the same
        fs::remove_file(&room.clip).unwrap();
        assert_eq!(undo(&room, WORLD, &[back]), ["0 is back"]);
        assert_eq!(room.files(), ["bin", "clip.mp4", "ours.mp4"]);
        // the bin was emptied
        fs::rename(&ours, &blurred).unwrap();
        let back = exchanged(&room, WORLD, &blurred, &[&room.clip]);
        fs::remove_dir_all(room.folder.join("bin")).unwrap();
        assert_eq!(undo(&room, WORLD, &[back]), [format!("0 stays: Not In {}", shell::BIN)]);
        assert_eq!((room.files(), fs::read(&room.clip).unwrap()), (vec!["clip.mp4".into()], b"blurred".to_vec()));
    }

    #[cfg(windows)]
    #[test]
    fn an_original_on_a_drive_that_is_gone_can_be_waited_for() {
        let Some(room) = Room::new("no-drive") else { return };
        let blurred = room.folder.join("clip - Blur.mp4");
        fs::write(&blurred, "blurred").unwrap();
        let mut back = exchanged(&room, WORLD, &blurred, &[&room.clip]);
        let there = back.binned.clone();
        let drive = ('A'..='Z').rev().map(|letter| PathBuf::from(format!("{letter}:\\"))).find(|drive| !drive.exists()).unwrap();
        back.binned = vec![Trashed::at(&room.clip, &drive.join("$RECYCLE.BIN\\S-1-5-21\\$RABC123.mp4"))];
        let before = all_of(&room.folder);
        assert_eq!(undo(&room, WORLD, std::slice::from_ref(&back)), ["0 stays: Drive Not Found, try again"]);
        assert!(all_of(&room.folder) == before);
        back.binned = there;
        assert_eq!(undo(&room, WORLD, &[back]), ["0 is back, clip - Blur.mp4"]);
    }

    #[test]
    fn of_several_each_goes_back_to_its_own_place() {
        let Some(room) = Room::new("each-back") else { return };
        let files = ["a", "b", "c"].map(|name| (room.folder.join(format!("{name} - Fit.mp4")), room.folder.join(format!("{name}.mkv"))));
        files.iter().for_each(|(made, original)| [made, original].iter().for_each(|file| fs::write(file, file_name(file)).unwrap()));
        let before = all_of(&room.folder);
        let steps = vec![Step::Exchange(files.iter().map(|(made, original)| swap(made, &[original])).collect())];
        let back = room.run(WORLD, steps, &Canceller::default(), |_| {}).back;
        assert_eq!(back.len(), 3);
        // one that has to stay doesn't keep the others
        fs::write(&files[1].1, "another").unwrap();
        assert_eq!(undo(&room, WORLD, &back), ["2 is back, c - Fit.mp4", "1 stays: File Name Taken, try again", "0 is back, a - Fit.mp4"]);
        assert_eq!(room.files(), ["a - Fit.mp4", "a.mkv", "b.mkv", "b.mp4", "bin", "c - Fit.mp4", "c.mkv", "clip.mp4"]);
        fs::remove_file(&files[1].1).unwrap();
        assert_eq!(undo(&room, WORLD, &back[1..2]), ["0 is back, b - Fit.mp4"]);
        assert!(all_of(&room.folder) == before);
    }

    #[test]
    fn the_way_back_goes_along_when_files_are_moved() {
        let Some(room) = Room::new("along") else { return };
        let blurred = room.folder.join("clip - Blur.mp4");
        fs::write(&blurred, "blurred").unwrap();
        let mut back = exchanged(&room, WORLD, &blurred, &[&room.clip]);
        let as_before = back.clone();
        // the clip gets another name: its original would have it too
        let ace = room.folder.join("ace.mp4");
        fs::rename(&room.clip, &ace).unwrap();
        back.follow(&room.clip, &ace);
        assert!(back.there == ace && back.originals().eq([&ace]) && back.was == blurred);
        // another file under the name it had once has nothing to do with it
        back.follow(&blurred, &room.folder.join("other.mp4"));
        back.follow(&room.clip, &room.folder.join("other.mp4"));
        assert!(back.there == ace && back.was == blurred);
        assert_eq!(undo(&room, WORLD, std::slice::from_ref(&back)), ["0 is back, clip - Blur.mp4"]);
        assert_eq!((room.files(), fs::read(&blurred).unwrap()), (vec!["ace.mp4".into(), "bin".into(), "clip - Blur.mp4".into()], b"blurred".to_vec()));
        // and there and back again
        back.follow(&ace, &room.clip);
        assert!(back.places().eq(as_before.places()));
        let best = room.folder.join("Best");
        back.follow(&room.folder, &best);
        assert!(back.places().all(|place| place.parent() == Some(&best)));
    }

    #[test]
    fn both_files_are_kept_when_the_original_cannot_go() {
        let Some(room) = Room::new("kept") else { return };
        let stuck = World { recycle: |_| Err("No Access".into()), ..WORLD };
        let heard = room.run(stuck, room.recoded(), &Canceller::default(), |_| {});
        assert_eq!(heard.said[4..], ["failed: No Access · Both Files Kept", "finished"]);
        assert_eq!(room.files(), ["clip (converted).mp4", "clip.mp4"]);
        // Windows asked whether to delete it for good, and the answer was no
        let asked = World { recycle: |_| Err("Cancelled".into()), ..WORLD };
        let heard = room.run(asked, room.recoded(), &Canceller::default(), |_| {});
        assert_eq!(heard.said[4], "failed: Both Files Kept");
    }

    #[test]
    fn cancelling_leaves_everything_as_it_was() {
        let Some(room) = Room::new("cancel") else { return };
        let original = fs::read(&room.clip).unwrap();
        type When = fn(&Msg) -> bool;
        let moments: [(&str, When); 3] = [
            ("as it begins", |msg| matches!(msg, Msg::Stage { .. })),
            ("while it encodes", |msg| matches!(msg, Msg::Progress(_))),
            ("while the player has the file", |msg| matches!(msg, Msg::LetGo { .. })),
        ];
        for (name, when) in moments {
            let (cancel, mut kept) = (Canceller::default(), None);
            let heard = room.run(WORLD, room.recoded(), &cancel, |msg| {
                if when(msg) {
                    if let Msg::LetGo { closed, .. } = msg {
                        // never answered
                        kept = Some(closed.clone());
                    }
                    thread::sleep(Duration::from_millis(100));
                    cancel.cancel();
                }
            });
            assert_eq!(heard.said.iter().filter(|said| said.starts_with("failed")).collect::<Vec<_>>(), ["failed: Cancelled"], "{name}");
            assert!(heard.said.last().unwrap().starts_with("finished"), "{name}");
            assert_eq!(room.files(), ["clip.mp4"], "{name}");
        }
        assert_eq!(fs::read(&room.clip).unwrap(), original);
        // before it begins
        let cancel = Canceller::default();
        cancel.cancel();
        assert_eq!(room.run(WORLD, room.recoded(), &cancel, |_| {}).said, ["failed: Cancelled", "finished"]);
    }

    #[test]
    fn a_cut_that_is_to_fit_is_made_in_one_go() {
        let Some(room) = Room::new("cut-fit") else { return };
        let heard = room.run(WORLD, vec![Step::Cut(room.cut("ace.mp4")), fit(5_000_000)], &Canceller::default(), |_| {});
        assert_eq!(heard.said, ["Fitting: ace.mp4", "made ace (Discord 5 MB).mp4", "finished"]);
        assert_eq!(room.files(), ["ace (Discord 5 MB).mp4", "clip.mp4"]);
        let made = &heard.made[0];
        assert!((made.length - 1.5).abs() < 0.05 && !made.unchanged, "{made:?}");
        // of the sound alone there is nothing to encode
        let sound = CutOptions { audio_only: true, ..room.cut("ace.m4a") };
        let heard = room.run(WORLD, vec![Step::Cut(sound), fit(5_000_000)], &Canceller::default(), |_| {});
        assert_eq!(heard.said, ["Cutting: ace.m4a", "made ace.m4a", "Fitting: ace.m4a", "made ace.m4a", "finished"]);
        assert!(heard.made[1].unchanged);
        // nor in a video that has none
        let mut ffmpeg = Command::new(room.tools.ffmpeg.as_ref().unwrap());
        assert!(ffmpeg.args(["-v", "error", "-i"]).arg(&room.clip).args(["-vn", "-c", "copy"]).arg(room.folder.join("blind.mp4")).status().unwrap().success());
        let blind = CutOptions { source: room.folder.join("blind.mp4"), ..room.cut("sound.mp4") };
        let heard = room.run(WORLD, vec![Step::Cut(blind), fit(5_000_000)], &Canceller::default(), |_| {});
        assert_eq!(heard.said.last().unwrap(), "finished", "{:?}", heard.said);
        assert!(!heard.said.iter().any(|said| said.starts_with("failed")), "{:?}", heard.said);
        // a file that fits already is what comes out
        let heard = room.run(WORLD, vec![fit(100_000_000)], &Canceller::default(), |_| {});
        assert!(heard.said.iter().any(|said| said.contains("clip (Discord 100 MB)")), "its second track is left out: {:?}", heard.said);
        let small = heard.made[0].file.clone();
        let again = Room { clip: small, folder: room.folder.join("again"), tools: room.tools.clone() };
        let heard = again.run(WORLD, vec![fit(100_000_000)], &Canceller::default(), |_| {});
        assert!(heard.made[0].unchanged && heard.made[0].file == again.clip);
    }

    #[test]
    fn what_is_made_of_a_part_lands_beside_the_clip_and_the_part_itself_does_not_stay() {
        let Some(room) = Room::new("part") else { return };
        let upscale = || Step::Upscale { scaler: recoder::Scaler::Point, lines: 720, codec: CodecKey::H264, hardware: false, shader: None };
        let heard = room.run(WORLD, vec![Step::Cut(room.cut("ace.mp4")), upscale()], &Canceller::default(), |_| {});
        assert_eq!(room.files(), ["ace - Upscaled.mp4", "clip.mp4"], "{:?}", heard.said);
        let made = heard.made.last().unwrap();
        assert_eq!((made.width, made.height), (1280, 720));
        assert!((made.length - 1.5).abs() < 0.05, "{made:?}");
        // all of it, for comparison
        let heard = room.run(WORLD, vec![upscale()], &Canceller::default(), |_| {});
        assert!((heard.made[0].length - 3.0).abs() < 0.05, "{:?}", heard.made);
        fs::remove_file(&heard.made[0].file).unwrap();

        let heard = room.run(WORLD, vec![Step::Cut(room.cut("ace.mp4")), recode()], &Canceller::default(), |_| {});
        assert_eq!(room.files(), ["ace - Upscaled.mp4", "ace.mp4", "clip.mp4"], "{:?}", heard.said);
        assert!((heard.made.last().unwrap().length - 1.5).abs() < 0.05);
    }

    #[test]
    fn a_part_is_blurred_where_blur_is_installed() {
        if recoder::BlurEngine::find().is_none() {
            return;
        }
        let Some(room) = Room::new("blur") else { return };
        let config = recoder::BlurConfig { interpolated_fps: "2x".into(), output_fps: 30, ..Default::default() };
        let blur = |config: &recoder::BlurConfig| Step::Blur { config: Box::new(config.clone()), rife_card: None };
        let mut pictures = 0;
        let heard = room.run(WORLD, vec![Step::Cut(room.cut("ace.mp4")), blur(&config)], &Canceller::default(), |msg| {
            pictures += usize::from(matches!(msg, Msg::Picture(_)));
        });
        assert_eq!(room.files(), ["ace - blur.mp4", "clip.mp4"], "{:?}", heard.said);
        let made = heard.made.last().unwrap();
        assert!((made.length - 1.5).abs() < 0.1 && made.fps == 30.0 && pictures > 0, "{made:?}, {pictures} pictures");
        // called off while it renders: nothing is left of it
        let cancel = Canceller::default();
        let heard = room.run(WORLD, vec![Step::Cut(room.cut("two.mp4")), blur(&config)], &cancel, |msg| {
            if matches!(msg, Msg::Stage { title, .. } if title.starts_with("Blur")) {
                cancel.cancel();
            }
        });
        assert!(heard.said.contains(&"failed: Cancelled".to_owned()), "{:?}", heard.said);
        assert_eq!(room.files(), ["ace - blur.mp4", "clip.mp4"]);
    }

    #[test]
    fn what_is_shrunk_to_be_sent_does_not_stay() {
        static SENT: Mutex<Option<PathBuf>> = Mutex::new(None);
        let Some(room) = Room::new("send") else { return };
        let world = World {
            upload: |file, _, _, _, on_fraction| {
                assert!(file.exists());
                *SENT.lock().unwrap() = Some(file.to_path_buf());
                on_fraction(0.5);
                Ok(LINK.into())
            },
            ..WORLD
        };
        let steps = vec![fit(5_000_000), Step::Upload { host: Host::Catbox, userhash: None }];
        let heard = room.run(world, steps, &Canceller::default(), |_| {});
        assert_eq!(heard.said, ["Fitting: clip.mp4", "Uploading: clip.mp4", "uploaded", "finished"]);
        let shared = heard.uploaded.unwrap();
        assert_eq!((shared.name.as_str(), shared.url.as_str()), ("clip.mp4", LINK));
        assert!(shared.size > 0);
        let sent = SENT.lock().unwrap().take().unwrap();
        assert!(!sent.exists() && !sent.parent().unwrap().exists());
        assert_eq!(room.files(), ["clip.mp4"]);
    }

    #[test]
    fn the_player_hears_of_the_end_whatever_happens() {
        let Some(room) = Room::new("panic") else { return };
        let broken = World { recycle: |_| panic!("on purpose"), ..WORLD };
        let heard = room.run(broken, room.recoded(), &Canceller::default(), |_| {});
        assert_eq!(heard.said[4..], ["failed: Unexpected Error", "finished"]);
        // nothing to work on is an error too, not silence
        let rx = spawn_with(WORLD, &Context::default(), &room.tools, &Encoders::default(), Input::default(), vec![recode()], &Canceller::default());
        assert!(matches!(&rx.iter().collect::<Vec<_>>()[..], [Msg::Failed(why), Msg::Finished] if why == "No File"));
    }
}
