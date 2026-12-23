//! Slow jobs, off the UI thread: cutting, fitting, blurring, upscaling, re-encoding, uploading, replacing.
//! A job is a list of steps run one after another; each works on what the one before it has made. It says what it is
//! doing in messages, needs nothing from the window but to be let at a file that is open, and stops at once when told to.

use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
#[cfg(windows)]
use std::os::windows::fs::FileTimesExt;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use eframe::egui::Context;
use recoder::{
    BlurConfig, BlurEngine, BlurEvent, BlurOptions, Canceller, CodecKey, ConvertOptions, CutOptions, Event, FitEvent, FitOptions, FitPrefs, MediaInfo, MergeOptions, Part,
    Picture, Scaler, Scratch, Tools, UpscaleOptions, VerticalOptions,
};

use crate::shell;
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
    /// The whole file in another codec, beside the original or, with `replace`, instead of it (see `Replace`).
    /// `heard`: audio tracks to mix into one, counted from 0; None keeps every track.
    Convert { codec: CodecKey, quality: u8, hardware: bool, heard: Option<Vec<usize>>, replace: bool },
    /// Shrink under a size Discord plays; a file that fits already stays as it is. `heard`: the audio tracks that go
    /// in, mixed into one. Right before an `Upload` the result is only made to be sent and goes away again.
    Fit { target_bytes: u64, prefs: FitPrefs, heard: Vec<usize> },
    /// Motion blur, in a new file beside the original.
    /// `rife_card`: the graphics card for RIFE, if it isn't the one chosen in Blur.
    Blur { config: Box<BlurConfig>, rife_card: Option<i32> },
    /// A larger picture, in a new file beside the original. `shader` is for `Scaler::Fsrcnnx`.
    Upscale { scaler: Scaler, lines: u32, codec: CodecKey, hardware: bool, shader: Option<PathBuf> },
    /// Several clips, or stretches of them, one after another in one video.
    Merge { parts: Vec<Part>, target: PathBuf, hardware: bool },
    /// An upright video of a piece of the picture. `at`: where that is, 0-1.
    Vertical { part: Part, at: f64, target: PathBuf, hardware: bool },
    Upload { host: Host, userhash: Option<String> },
    /// The original goes to the Recycle Bin, and what the step before has made next to it gets its name.
    Replace { original: PathBuf },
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
}

impl Made {
    fn of(info: MediaInfo) -> Made {
        let (width, height, fps) = info.video.as_ref().map_or((0, 0, 0.0), |v| (v.width, v.height, v.fps));
        Made { file: info.path, size: info.size, length: info.duration, width, height, fps, unchanged: false }
    }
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
    /// waits for that or for being cancelled. If nobody has it open, drop it right away.
    LetGo { file: PathBuf, closed: Sender<()> },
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
    spawn_with(World { recycle, upload: upload::upload }, ctx, tools, encoders, input, steps, cancel)
}

/// Whatever reaches beyond the files of a job. Tests have a world of their own.
struct World {
    recycle: fn(&Path) -> Result<(), String>,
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
        let mut job = Job { world, tools: &tools, encoders: &encoders, cancel: &cancel, send: &send, file, levels, made: None, stretch: None, aside: None, parcel: None };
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
const NO_SCRATCH: &str = "Temporary Folder Not Writable";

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
                Step::Convert { codec, quality, hardware, heard, replace } => {
                    let source = self.source()?;
                    self.convert(source.clone(), codec, quality, hardware, heard)?;
                    if replace {
                        self.replace(&source)?;
                    }
                }
                Step::Fit { target_bytes, prefs, heard } => {
                    let to_be_sent = matches!(steps.peek(), Some(Step::Upload { .. }));
                    self.fit(target_bytes, prefs, heard, to_be_sent)?;
                }
                Step::Merge { parts, target, hardware } => {
                    self.begin("Merging", file_name(&target))?;
                    let encoders = if hardware { self.usable_encoders()? } else { Vec::new() };
                    let options = MergeOptions { parts, target, hardware, encoders };
                    let made = recoder::merge(self.tools, &options, self.cancel, &mut |share| self.progress(share))?;
                    self.finish(Made::of(made));
                }
                Step::Vertical { part, at, target, hardware } => {
                    self.begin("Cropping", file_name(&target))?;
                    let encoders = if hardware { self.usable_encoders()? } else { Vec::new() };
                    let options = VerticalOptions { part, at, target, hardware, encoders };
                    let made = recoder::vertical(self.tools, &options, self.cancel, &mut |share| self.progress(share))?;
                    self.finish(Made::of(made));
                }
                Step::Upload { host, userhash } => {
                    if !self.levels.is_empty() {
                        self.as_loud_as_wanted()?;
                    }
                    self.upload(host, userhash.as_deref())?;
                }
                Step::Replace { original } => self.replace(&original)?,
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
        self.finish(Made::of(made));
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
        self.finish(Made::of(made));
        Ok(())
    }

    fn upscale(&mut self, scaler: Scaler, lines: u32, codec: CodecKey, hardware: bool, shader: Option<PathBuf>) -> Result<(), String> {
        let source = self.source()?;
        self.begin("Upscaling", file_name(&source))?;
        let encoders = if hardware { self.usable_encoders()? } else { Vec::new() };
        let levels = std::mem::take(&mut self.levels);
        let options = UpscaleOptions { source, scaler, lines, codec, hardware, encoders, shader, destination: self.destination(), levels };
        let made = recoder::upscale(self.tools, &options, self.cancel, &mut |share| self.progress(share))?;
        self.finish(Made::of(made));
        Ok(())
    }

    fn convert(&mut self, source: PathBuf, codec: CodecKey, quality: u8, hardware: bool, heard: Option<Vec<usize>>) -> Result<(), String> {
        self.begin("Re-encoding", file_name(&source))?;
        let encoders = if hardware { self.usable_encoders()? } else { Vec::new() };
        let levels = std::mem::take(&mut self.levels);
        let options = ConvertOptions { sources: vec![source], codec, slider: quality, hardware, encoders, heard, destination: self.destination(), levels };
        let mut result = Err(CANCELLED.into());
        recoder::convert(self.tools, &options, self.cancel, |event| match event {
            Event::Started { .. } => self.progress(0.0),
            Event::Progress { fraction, .. } => self.progress(fraction),
            Event::Finished { result: finished, .. } => result = finished,
        });
        self.finish(Made::of(result?));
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
            _ => self.finish(Made { unchanged: fitted.unchanged, ..Made::of(fitted.info) }),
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

    /// Whatever goes wrong here, both files are still there.
    fn replace(&mut self, original: &Path) -> Result<(), String> {
        let made = self.made.take().filter(|made| !made.unchanged && made.file != original).ok_or("No File")?;
        if let Err(why) = self.begin("Replacing Original", file_name(original)).and_then(|()| self.let_go(original)) {
            // cancelled: it was only made to take the original's place
            let _ = fs::remove_file(&made.file);
            self.file = None;
            return Err(why);
        }
        // From here on it takes a moment, and stopping half-way would help nobody
        let recorded = fs::metadata(original).ok();
        if original.exists() {
            patiently(|| (self.world.recycle)(original)).map_err(|why| match why.as_str() {
                // Windows had no bin for it and asked
                CANCELLED => "Both Files Kept".into(),
                _ => format!("{why}. Both Files Kept"),
            })?;
        }
        // a clip in another format keeps its own extension
        let name = original.with_extension(made.file.extension().unwrap_or_default());
        if name.exists() {
            // it has that name already, or some other clip does
            keep_date(&made.file, recorded);
            self.finish(made);
            return Ok(());
        }
        let rename = || fs::rename(&made.file, &name).map_err(|e| if e.kind() == ErrorKind::NotFound { "File Not Found" } else { IN_USE }.into());
        patiently(rename).map_err(|_| format!("Original Recycled. New File Is {}", file_name(&made.file)))?;
        keep_date(&name, recorded);
        self.finish(Made { file: name, ..made });
        Ok(())
    }

    /// Ask the player to close this file, and wait until it has. A question that nobody takes up is answered too.
    fn let_go(&self, file: &Path) -> Result<(), String> {
        let (closed, answer) = channel();
        (self.send)(Msg::LetGo { file: file.to_path_buf(), closed });
        while answer.recv_timeout(Duration::from_millis(20)) == Err(RecvTimeoutError::Timeout) {
            if self.cancel.is_cancelled() {
                return Err(CANCELLED.into());
            }
        }
        Ok(())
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
    #[cfg(windows)]
    if let Ok(at) = was.created() {
        times = times.set_created(at);
    }
    let _ = fs::File::options().write(true).open(file).and_then(|file| file.set_times(times));
}

/// Move a file to the Recycle Bin.
fn recycle(file: &Path) -> Result<(), String> {
    shell::trash(file).map(drop)
}

/// Virus scanners and Explorer look into files for a moment, and whoever has just closed one may not be done with it.
fn patiently(mut act: impl FnMut() -> Result<(), String>) -> Result<(), String> {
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
    fn to_bin(file: &Path) -> Result<(), String> {
        let bin = file.with_file_name("bin");
        fs::create_dir_all(&bin).unwrap();
        fs::rename(file, bin.join(file.file_name().unwrap())).map_err(|e| e.to_string())
    }

    const LINK: &str = "https://files.catbox.moe/abc123.mp4";
    const WORLD: World = World { recycle: to_bin, upload: |_, _, _, _, _| Ok(LINK.into()) };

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
        uploaded: Option<Shared>,
    }

    impl Room {
        fn new(name: &str) -> Option<Room> {
            let tools = tools()?;
            let folder = std::env::temp_dir().join(format!("mvp-next-job-{name}-{}", std::process::id()));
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

    fn recode(replace: bool) -> Step {
        Step::Convert { codec: CodecKey::H265, quality: 30, hardware: false, heard: None, replace }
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
        let steps = vec![Step::Cut(room.cut("cut.mp4")), recode(false)];
        let heard = room.run_at(&[0.5, 1.0], WORLD, steps, &Canceller::default(), |_| {});
        let made = &heard.made.last().unwrap().file;
        near(loudness(&room.tools, made, 0), was - 6.0);
        near(loudness(&room.tools, made, 1), was);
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
        let part = |range| Part { source: room.clip.clone(), range, heard: vec![0], levels: Vec::new() };
        let merge = Step::Merge { parts: vec![part(None), part(Some((0.5, 1.5)))], target: room.folder.join("both.mp4"), hardware: false };
        let heard = room.run(WORLD, vec![merge], &Canceller::default(), |_| {});
        assert_eq!(heard.said, ["Merging: both.mp4", "made both.mp4", "finished"]);
        assert!((heard.made[0].length - 4.0).abs() < 0.1, "{:?}", heard.made[0]);
        let crop = Step::Vertical { part: part(Some((1.0, 2.0))), at: 0.5, target: room.folder.join("tall.mp4"), hardware: false };
        let heard = room.run(WORLD, vec![crop], &Canceller::default(), |_| {});
        assert_eq!(heard.said, ["Cropping: tall.mp4", "made tall.mp4", "finished"]);
        assert_eq!((heard.made[0].width, heard.made[0].height), (1080, 1920));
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
        let heard = room.run(WORLD, vec![recode(true)], &Canceller::default(), |msg| {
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
    fn a_cut_can_take_the_originals_place_in_its_own_format() {
        let Some(room) = Room::new("cut-replace") else { return };
        let steps = |target| vec![Step::Cut(room.cut(target)), Step::Replace { original: room.clip.clone() }];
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
    fn both_files_are_kept_when_the_original_cannot_go() {
        let Some(room) = Room::new("kept") else { return };
        let stuck = World { recycle: |_| Err("Access Denied".into()), ..WORLD };
        let heard = room.run(stuck, vec![recode(true)], &Canceller::default(), |_| {});
        assert_eq!(heard.said[4..], ["failed: Access Denied. Both Files Kept", "finished"]);
        assert_eq!(room.files(), ["clip (converted).mp4", "clip.mp4"]);
        // Windows asked whether to delete it for good, and the answer was no
        let asked = World { recycle: |_| Err("Cancelled".into()), ..WORLD };
        let heard = room.run(asked, vec![recode(true)], &Canceller::default(), |_| {});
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
            let heard = room.run(WORLD, vec![recode(true)], &cancel, |msg| {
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
        assert_eq!(room.run(WORLD, vec![recode(true)], &cancel, |_| {}).said, ["failed: Cancelled", "finished"]);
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

        let heard = room.run(WORLD, vec![Step::Cut(room.cut("ace.mp4")), recode(false)], &Canceller::default(), |_| {});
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
        let heard = room.run(broken, vec![recode(true)], &Canceller::default(), |_| {});
        assert_eq!(heard.said[4..], ["failed: Unexpected Error", "finished"]);
        // nothing to work on is an error too, not silence
        let rx = spawn_with(WORLD, &Context::default(), &room.tools, &Encoders::default(), Input::default(), vec![recode(false)], &Canceller::default());
        assert!(matches!(&rx.iter().collect::<Vec<_>>()[..], [Msg::Failed(why), Msg::Finished] if why == "No File"));
    }
}
