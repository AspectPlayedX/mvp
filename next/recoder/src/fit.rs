//! Fitting a clip under a size limit, for Discord: H.264 + AAC in an mp4 that every phone and browser plays.
//!
//! The size and the length fix the bitrate; what's left to choose is how to spend it. Spread over too many pixels or
//! frames, every frame turns to mush and you can't tell what's happening. So the plan keeps the bits per pixel per
//! frame above what stays clear, and gives up resolution and frame rate, in that order of preference, to stay there.
//!
//! The thresholds were measured with VMAF on a dark, busy game replay at 1.63 Mbps (a 44 s clip in 10 MB):
//! 1080p30 scored 54, 720p30 63, 720p24 67, 720p20 71; the graphics card at 720p30 scored 60 against x264's 63, and
//! light denoising changed nothing. So: x264 in two passes at a slow preset, and frames before pixels below 720p.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use crate::colour::{for_every_screen, Filters};
use crate::cut::copy_heard;
use crate::errors::explain_io;
use crate::ffmpeg::{worker, Tools};
use crate::frames::{stretch, Stretch, GAP};
use crate::job::{run_job, Canceller, CANCELLED, QUIET, REPORT, TIMED};
use crate::names::{extended, file_size, sweep, unique_path, Kind, Scratch, Work};
use crate::probe::{accept, probe, MediaInfo, Video};
use crate::sound::{self, Sound};
use crate::{ext_of, pick_encoder, CodecKey};

/// Room left for the mp4's own bookkeeping. x264's two passes land within a percent or so; a graphics card in one
/// pass wanders more.
const HEADROOM: f64 = 0.97;
const HEADROOM_FAST: f64 = 0.95;
/// Below this the picture is mush, so say so instead of producing it.
const MIN_VIDEO_KBPS: u32 = 200;
const ATTEMPTS: usize = 3;
/// Bits per pixel per frame that keep busy footage readable.
const CLEAR_BPP: f64 = 0.07;

/// How readable the result will be, from its bits per pixel per frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Clarity {
    Blurry,
    Soft,
    Clear,
    Sharp,
}

impl Clarity {
    fn of(bpp: f64) -> Clarity {
        if bpp >= 0.11 {
            Clarity::Sharp
        } else if bpp >= CLEAR_BPP {
            Clarity::Clear
        } else if bpp >= 0.04 {
            Clarity::Soft
        } else {
            Clarity::Blurry
        }
    }

    pub fn word(self) -> &'static str {
        match self {
            Clarity::Sharp => "Sharp",
            Clarity::Clear => "Clear",
            Clarity::Soft => "Soft",
            Clarity::Blurry => "Blurry",
        }
    }
}

/// Choices the person can make; None leaves it to the plan.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FitPrefs {
    pub height: Option<u32>,
    pub fps: Option<u32>,
    /// the graphics card: several times faster, a little softer
    pub fast: bool,
}

/// Heights offered, tallest first: the number in "1080p", which in an upright video is its width.
pub const FIT_HEIGHTS: [u32; 7] = [1440, 1080, 900, 720, 540, 480, 360];
/// Frame rates offered, fastest first. 20 is choppy, so only on request.
pub const FIT_FPS: [u32; 4] = [60, 30, 24, 20];

/// What the plan tries, best first: 1080p as long as it stays clear even at 24 fps, then 720p, giving up frames
/// before pixels below that. 20 fps is choppy and only used when asked for.
const PREFERENCE: [(u32, u32); 13] = [
    (1440, 60),
    (1080, 60),
    (1440, 30),
    (1080, 30),
    (1080, 24),
    (720, 60),
    (900, 30),
    (720, 30),
    (720, 24),
    (540, 30),
    (540, 24),
    (480, 24),
    (360, 24),
];

/// What `fit` will do with a file, worked out before anything is encoded so the dialog can show it.
#[derive(Clone, Debug, PartialEq)]
pub struct FitPlan {
    pub duration: f64,
    pub source_size: u64,
    pub source_height: u32,
    pub action: FitAction,
}

#[derive(Clone, Debug, PartialEq)]
pub enum FitAction {
    /// already small enough and already playable everywhere: nothing to do
    AlreadyFits,
    /// small enough and the right codec: the picture is copied, only the container or the sound changes
    Remux,
    Encode(Encoding),
    /// cannot be made to fit without becoming unwatchable
    TooLong { needed_mb: u64 },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Encoding {
    pub video_kbps: u32,
    pub audio_kbps: u32,
    /// the picture written
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    /// whether the picture is scaled / the frame rate lowered on the way
    pub scale: bool,
    pub change_fps: bool,
    pub clarity: Clarity,
    pub fast: bool,
}

impl Encoding {
    /// e.g. "720p · 24 FPS · 1.7 Mbps"
    pub fn describe(&self) -> String {
        let rate = if self.video_kbps >= 1000 { format!("{:.1} Mbps", self.video_kbps as f64 / 1000.0) } else { format!("{} kbps", self.video_kbps) };
        format!("{}p · {} FPS · {rate}", self.width.min(self.height), self.fps.round())
    }

    fn preset(&self) -> &'static str {
        // slower presets matter most when bits are scarce, and cost the most time when they're not
        match self.video_kbps {
            ..4000 => "slower",
            4000..10000 => "slow",
            _ => "medium",
        }
    }
}

/// Discord plays H.264, HEVC and AV1, but not in every form, and shows HDR too pale.
fn picture_plays(video: &Video) -> bool {
    let eight = matches!(video.pix_fmt.as_str(), "yuv420p" | "yuvj420p");
    let ten = matches!(video.pix_fmt.as_str(), "yuv420p10le" | "p010le");
    match video.codec.as_str() {
        "h264" => eight && !video.colour.is_hdr(),
        "hevc" | "av1" => (eight || ten) && !video.colour.is_hdr(),
        _ => false,
    }
}

fn container_plays(info: &MediaInfo, video: &Video) -> bool {
    // Apple devices refuse HEVC under its other label
    let label = video.codec != "hevc" || video.tag == "hvc1";
    label && info.format.contains("mp4") && [".mp4", ".m4v"].contains(&ext_of(&info.path).as_str())
}

fn even(x: f64) -> u32 {
    ((x / 2.0).round() as u32 * 2).max(2)
}

/// The source's shape as it is shown, with sensible guesses where ffprobe said nothing.
fn shape(info: &MediaInfo) -> (u32, u32, f64) {
    let (w, h, fps) = info.video.as_ref().map_or((0, 0, 0.0), |v| (v.width, v.height, v.fps));
    let h = if h > 0 { h } else { 1080 };
    let w = if w > 0 { w } else { even(h as f64 * 16.0 / 9.0) };
    (w, h, if fps > 0.0 { fps } else { 30.0 })
}

fn bpp(kbps: u32, w: u32, h: u32, fps: f64) -> f64 {
    kbps as f64 * 1000.0 / (w as f64 * h as f64 * fps)
}

/// The picture at this many lines, never larger than the source. An upright picture counts by its width.
fn sized((w, h): (u32, u32), lines: u32) -> (u32, u32) {
    let scale = lines.min(w.min(h)) as f64 / w.min(h) as f64;
    (even(w as f64 * scale), even(h as f64 * scale))
}

/// Pick the picture size and frame rate for a bitrate: the first in order of preference that stays clear, or the
/// last one tried if none does. Choices the person made are kept.
fn choose(kbps: u32, info: &MediaInfo, prefs: FitPrefs) -> (u32, u32, f64) {
    let (sw, sh, sfps) = shape(info);
    let rate_for = |f: u32| -> f64 { if (f as f64) < sfps - 0.5 { f as f64 } else { sfps.min(f as f64) } };
    let pairs: Vec<(u32, u32)> = match (prefs.height, prefs.fps) {
        (None, None) => PREFERENCE.to_vec(),
        (Some(h), None) => [60, 30, 24].map(|f| (h, f)).to_vec(),
        (None, Some(f)) => FIT_HEIGHTS.map(|h| (h, f)).to_vec(),
        (Some(h), Some(f)) => vec![(h, f)],
    };
    let mut candidates: Vec<(u32, u32, f64)> = Vec::new();
    for (lines, f) in pairs {
        let (w, h) = sized((sw, sh), lines);
        let c = (w, h, rate_for(f));
        if !candidates.contains(&c) {
            candidates.push(c);
        }
    }
    candidates.iter().copied().find(|&(w, h, f)| bpp(kbps, w, h, f) >= CLEAR_BPP).unwrap_or(*candidates.last().expect("never empty"))
}

fn audio_for(total_kbps: u32) -> u32 {
    match total_kbps {
        5000.. => 128,
        2500.. => 96,
        _ => 64,
    }
}

/// A file looked at once, to plan several sizes from (the dialog shows every choice).
#[derive(Clone, Debug)]
pub struct FitSource {
    info: MediaInfo,
    /// the audio tracks someone hears, counted from 0
    heard: Vec<usize>,
    /// seconds and bytes of the part wanted
    duration: f64,
    size: u64,
    whole: bool,
}

pub fn probe_fit(tools: &Tools, source: &Path) -> FitSource {
    let unknown = || MediaInfo { path: source.to_path_buf(), size: file_size(source), ..MediaInfo::default() };
    FitSource::new(&probe(tools, source).unwrap_or_else(|_| unknown()))
}

/// Look at the file and decide. Cheap: one ffprobe call.
pub fn plan_fit(tools: &Tools, source: &Path, target_bytes: u64) -> FitPlan {
    probe_fit(tools, source).plan(target_bytes, FitPrefs::default())
}

impl FitSource {
    /// The whole file, with the first audio track heard.
    pub fn new(info: &MediaInfo) -> FitSource {
        FitSource { heard: vec![0], duration: info.duration, size: info.size, whole: true, info: info.clone() }
    }

    /// The audio tracks that go in, counted from 0: one is kept as it is where possible, several are mixed into one,
    /// none makes it silent. Others are left out, so what is sent sounds like what was heard.
    pub fn hearing(self, tracks: &[usize]) -> FitSource {
        FitSource { heard: tracks.to_vec(), ..self }
    }

    /// Only a part of the file, this long.
    pub fn stretch(self, seconds: f64) -> FitSource {
        let share = if self.info.duration > 0.0 { (seconds / self.info.duration).min(1.0) } else { 1.0 };
        FitSource { duration: seconds, size: (self.info.size as f64 * share) as u64, whole: false, ..self }
    }

    /// Such a part once it has been cut out into a file of its own.
    pub fn cut_out(self, seconds: f64) -> FitSource {
        FitSource { whole: true, ..self.stretch(seconds) }
    }

    pub fn plan(&self, target_bytes: u64, prefs: FitPrefs) -> FitPlan {
        let action = self.keep(target_bytes, prefs).unwrap_or_else(|| match self.encode(target_bytes, prefs) {
            Ok((encoding, _)) => FitAction::Encode(encoding),
            Err(needed_mb) => FitAction::TooLong { needed_mb },
        });
        FitPlan { duration: self.duration, source_size: self.size, source_height: self.height(), action }
    }

    /// What to do when the picture can stay as it is.
    fn keep(&self, target_bytes: u64, prefs: FitPrefs) -> Option<FitAction> {
        let Some(video) = &self.info.video else {
            // a sound file goes as it is or not at all
            return (self.size <= target_bytes && !self.info.audio.is_empty()).then_some(FitAction::AlreadyFits);
        };
        let smaller = prefs.height.is_some_and(|h| h < self.height()) || prefs.fps.is_some_and(|f| (f as f64) < self.fps() - 0.5);
        if self.size > target_bytes || smaller || !picture_plays(video) || !self.info.tells_times() {
            return None;
        }
        let sound = self.sound_as_is();
        let as_is = matches!(sound, Sound::Silent) == self.info.audio.is_empty() && !matches!(sound, Sound::Encode { .. }) && self.info.audio.len() <= 1;
        let nothing_to_do = self.whole && as_is && container_plays(&self.info, video);
        Some(if nothing_to_do { FitAction::AlreadyFits } else { FitAction::Remux })
    }

    /// The sound for a copied picture.
    fn sound_as_is(&self) -> Sound {
        Sound::choose(&self.info, &self.heard, 160, sound::plays_everywhere)
    }

    /// The sound for a bitrate: a hundredth more than planned costs the picture nothing, and copying it loses nothing.
    fn sound_within(&self, total_kbps: u32) -> Sound {
        let kbps = audio_for(total_kbps);
        Sound::choose(&self.info, &self.heard, kbps, |t| sound::plays_everywhere(t) && t.kbps().is_some_and(|k| k <= kbps + total_kbps / 100))
    }

    /// How to encode it, or the megabytes it would take.
    fn encode(&self, target_bytes: u64, prefs: FitPrefs) -> Result<(Encoding, Sound), u64> {
        let duration = self.duration.max(0.1);
        let headroom = if prefs.fast { HEADROOM_FAST } else { HEADROOM };
        let total_kbps = (target_bytes as f64 * 8.0 * headroom / 1000.0 / duration) as u32;
        let sound = self.sound_within(total_kbps);
        let audio_kbps = sound.kbps();
        let mut video_kbps = total_kbps.saturating_sub(audio_kbps);
        if video_kbps < MIN_VIDEO_KBPS {
            let needed = (MIN_VIDEO_KBPS + audio_kbps) as f64 * 1000.0 / 8.0 * duration / headroom;
            return Err((needed / 1_000_000.0).ceil() as u64);
        }
        // a small source doesn't get better by spending more on it: H.264 needs about half again what HEVC or AV1 do
        let source_kbps = (self.size as f64 * 8.0 / 1000.0 / duration) as u32;
        if source_kbps > 0 {
            video_kbps = video_kbps.min(source_kbps.saturating_mul(3) / 2).max(MIN_VIDEO_KBPS);
        }
        let (sw, sh, sfps) = shape(&self.info);
        let (width, height, fps) = choose(video_kbps, &self.info, prefs);
        let encoding = Encoding {
            video_kbps,
            audio_kbps,
            width,
            height,
            fps,
            scale: height != sh || width != sw,
            change_fps: (fps - sfps).abs() > 0.5,
            clarity: Clarity::of(bpp(video_kbps, width, height, fps)),
            fast: prefs.fast,
        };
        Ok((encoding, sound))
    }

    /// whether Discord can play it as it is, before thinking about size
    pub fn plays_everywhere(&self) -> bool {
        self.info.video.as_ref().is_some_and(|v| picture_plays(v) && container_plays(&self.info, v)) && self.info.audio.iter().all(sound::plays_everywhere)
    }

    pub fn size(&self) -> u64 {
        self.size
    }

    pub fn duration(&self) -> f64 {
        self.duration
    }

    /// The number in "1080p": the shorter side.
    pub fn height(&self) -> u32 {
        let (w, h, _) = shape(&self.info);
        w.min(h)
    }

    pub fn fps(&self) -> f64 {
        shape(&self.info).2
    }

    /// The longest clip that stays clear at this height and frame rate within the size, in seconds.
    pub fn clear_up_to(&self, target_bytes: u64, height: u32, fps: u32, fast: bool) -> f64 {
        let (sw, sh, sfps) = shape(&self.info);
        let (w, h) = sized((sw, sh), height);
        let video = CLEAR_BPP * w as f64 * h as f64 * sfps.min(fps as f64) / 1000.0;
        let total = video + self.sound_within(video as u32).kbps() as f64;
        let headroom = if fast { HEADROOM_FAST } else { HEADROOM };
        target_bytes as f64 * 8.0 * headroom / 1000.0 / total
    }
}

#[derive(Clone, Debug, Default)]
pub struct FitOptions {
    pub source: PathBuf,
    /// only from here to there, by the same rule as an exact cut: the frame on screen at the first is the first one
    pub range: Option<(f64, f64)>,
    pub target_bytes: u64,
    pub prefs: FitPrefs,
    /// audio tracks, see `FitSource::hearing`
    pub heard: Vec<usize>,
    /// how loud each is to be, see `MediaInfo::at_levels`
    pub levels: Vec<f32>,
    /// where to write it, with " (2)" added when that is taken; otherwise next to the source under `fit_file_name`
    pub target: Option<PathBuf>,
    /// encoders known to work here, from `probe_hardware`
    pub encoders: Vec<String>,
}

pub enum FitEvent {
    Started { encoder: String, attempt: usize, encoding: Encoding },
    Progress(f64),
}

#[derive(Clone, Debug)]
pub struct Fitted {
    /// the file that fits, looked at after it was written
    pub info: MediaInfo,
    /// it is the source itself, which fit already
    pub unchanged: bool,
}

/// "clip.mkv", 20 MB -> "clip (Discord 20 MB).mp4"
pub fn fit_file_name(source: &Path, target_bytes: u64) -> String {
    let stem = source.file_stem().unwrap_or_default().to_string_lossy();
    extended(&stem, &format!(" (Discord {} MB)", target_bytes / 1_000_000)) + ".mp4"
}

/// Two seconds, or a twenty-fifth of the clip: what a graphics card may borrow from later frames. It has one go at the
/// file, and what it borrowed at the end is never paid back.
fn buffer_kbits(e: &Encoding, duration: f64) -> u32 {
    (e.video_kbps as f64 * (duration / 25.0).clamp(0.5, 2.0)) as u32
}

fn video_arguments(encoder: &str, e: &Encoding, duration: f64, pass: Option<(u8, &Path)>) -> Vec<String> {
    let v = format!("{}k", e.video_kbps);
    let mut a: Vec<String> = vec!["-c:v".into(), encoder.into()];
    if encoder == "libx264" {
        // two passes plan the whole file and can borrow between scenes
        let (max, buf) = (format!("{}k", e.video_kbps * 3 / 2), format!("{}k", e.video_kbps * 2));
        a.extend(["-preset", e.preset(), "-x264-params", "aq-mode=3", "-b:v", &v, "-maxrate", &max, "-bufsize", &buf].map(String::from));
    } else {
        // graphics cards see one frame at a time, so they get a hard ceiling at the average or they blow straight
        // through the size on busy footage
        let more: &[&str] = if encoder.ends_with("_nvenc") {
            &["-preset", "p6", "-tune", "hq", "-rc", "vbr", "-multipass", "fullres", "-spatial-aq", "1"]
        } else if encoder.ends_with("_qsv") {
            &["-preset", "medium"]
        } else if encoder.ends_with("_amf") {
            &["-rc", "vbr_peak", "-quality", "quality"]
        } else {
            &[]
        };
        a.extend(more.iter().map(|s| s.to_string()));
        a.extend(["-b:v", &v, "-maxrate", &v, "-bufsize", &format!("{}k", buffer_kbits(e, duration))].map(String::from));
    }
    if let Some((n, log)) = pass {
        a.extend(["-pass".into(), n.to_string(), "-passlogfile".into(), log.to_string_lossy().into_owned()]);
    }
    a.extend(["-profile:v", "high"].map(String::from));
    a
}

/// 30 from a recording at 59.94 is really half of that, or a frame would be shown twice every half minute.
fn exact_rate(source: f64, wanted: f64) -> f64 {
    let even = source / (source / wanted).round();
    if (even / wanted - 1.0).abs() < 0.01 { even } else { wanted }
}

/// One encode, whichever pass or encoder it is.
struct Job<'a> {
    info: &'a MediaInfo,
    video: &'a Video,
    filters: Filters,
    stretch: Option<Stretch>,
    duration: f64,
    sound: &'a Sound,
    /// use the graphics card for decoding too, to spare the processor
    gpu: bool,
}

impl Job<'_> {
    fn filters(&self, e: &Encoding) -> String {
        let mut chain = Vec::new();
        if let Some(s) = self.stretch {
            // the clock starts where reading does, half a gap after the keyframe
            let at = |t: f64| t - s.key - 2.0 * GAP;
            let end = if s.end.is_finite() { format!(":end={:.6}", at(s.end)) } else { String::new() };
            chain.push(format!("trim=start={:.6}{end},setpts=PTS-STARTPTS", at(s.start)));
        }
        if e.change_fps {
            // before anything that costs time per frame
            chain.push(format!("fps={:.6}", exact_rate(self.video.fps, e.fps)));
        }
        chain.extend(for_every_screen(self.video, self.filters, e.width, e.height, "yuv420p"));
        chain.join(",")
    }

    fn arguments(&self, target: &Path, encoder: &str, e: &Encoding, pass: Option<(u8, &Path)>) -> Vec<OsString> {
        let first_pass = matches!(pass, Some((1, _)));
        let source = || OsString::from(&self.info.path);
        let mut a: Vec<OsString> = QUIET.map(OsString::from).to_vec();
        let mut push = |items: &[&str]| a.extend(items.iter().map(OsString::from));
        if self.gpu {
            push(&["-hwaccel", "auto"]);
        }
        if let Some(s) = self.stretch {
            push(&["-noaccurate_seek", "-ss", &self.info.seek(s.key + GAP)]);
        } else {
            a.extend(self.info.whole().into_iter().map(OsString::from));
        }
        let mut push = |items: &[&str]| a.extend(items.iter().map(OsString::from));
        push(&["-i"]);
        a.push(source());
        let mut from = 0;
        if let Some(s) = self.stretch.filter(|_| !first_pass && *self.sound != Sound::Silent) {
            // the sound is read by itself, since it doesn't begin at a keyframe
            a.extend(["-ss", &self.info.seek(s.start), "-t", &format!("{:.6}", self.duration), "-i"].map(OsString::from));
            a.push(source());
            from = 1;
        }
        let mut push = |items: &[&str]| a.extend(items.iter().map(OsString::from));
        push(&["-map", "0:V:0", "-sn", "-dn", "-map_metadata", "-1", "-map_chapters", "-1", "-vf", &self.filters(e)]);
        push(&TIMED);
        a.extend(video_arguments(encoder, e, self.duration, pass).into_iter().map(OsString::from));
        if first_pass {
            a.extend(["-an", "-f", "null"].map(OsString::from));
        } else {
            // that input ends by itself
            a.extend(self.sound.arguments(from, (0.0, f64::INFINITY), "aac"));
            a.extend(["-movflags", "+faststart", "-f", "mp4"].map(OsString::from));
        }
        a.extend(REPORT.map(OsString::from));
        a.push(if first_pass { "-".into() } else { target.into() });
        a
    }
}

/// Make a copy of `source` no bigger than `target_bytes` that plays everywhere. Blocks until done.
/// When the source fits already it is returned as it is. The error is a few words for the screen, "Cancelled" when
/// cancelled; nothing is left behind then.
pub fn fit(tools: &Tools, options: &FitOptions, cancel: &Canceller, mut on_event: impl FnMut(FitEvent)) -> Result<Fitted, String> {
    let ffmpeg = tools.ffmpeg()?;
    let info = probe(tools, &options.source)?.at_levels(&options.levels);
    info.known_length()?;
    match options.range {
        Some(_) => info.picture().map(|_| ())?,
        None => info.expect_whole()?,
    }
    let stretch = options.range.map(|(from, to)| stretch(tools, &info, from, to)).transpose()?;
    let mut source = FitSource::new(&info).hearing(&options.heard);
    if let Some(s) = stretch {
        source = source.stretch(s.end.min(info.duration) - s.start);
    }
    let action = source.plan(options.target_bytes, options.prefs).action;
    if action == FitAction::AlreadyFits {
        return Ok(Fitted { info, unchanged: true });
    }
    let megabytes = options.target_bytes / 1_000_000;
    if let FitAction::TooLong { needed_mb } = action {
        return Err(format!("Too Long For {megabytes} MB, Needs {needed_mb} MB"));
    }
    let video = info.picture()?;

    let target = options.target.clone().unwrap_or_else(|| options.source.with_file_name(fit_file_name(&options.source, options.target_bytes)));
    let target = unique_path(target);
    if let Some(folder) = target.parent().filter(|d| !d.as_os_str().is_empty()) {
        fs::create_dir_all(folder).map_err(|e| explain_io(&e))?;
        sweep(folder);
    }
    let work = Work::on(&target, Kind::Fit);
    let promised = info.indexed_length().map(|length| stretch.map_or(length, |s| s.end.min(length) - s.start));
    let finish = |work: Work| accept(tools, work, &unique_path(target.clone()), false, promised).map(|info| Fitted { info, unchanged: false });

    if action == FitAction::Remux && stretch.is_none_or(|s| s.start - s.key < GAP) {
        let copied = copy_heard(tools, &info, &work, stretch, &source.sound_as_is(), cancel, &mut |f| on_event(FitEvent::Progress(f)));
        if cancel.is_cancelled() {
            return Err(CANCELLED.into());
        }
        // a stretch can hold more than its share of the file, and some old formats can't be copied: then it is encoded
        if copied.is_ok() && file_size(&work) <= options.target_bytes {
            return finish(work);
        }
    }

    let (mut encoding, sound) = source.encode(options.target_bytes, options.prefs).map_err(|mb| format!("Too Long For {megabytes} MB, Needs {mb} MB"))?;
    let scratch = Scratch::new().map_err(|e| explain_io(&e))?;
    let log = scratch.join("passes");
    let log = log.as_path();
    let filters = Filters::needed_for(tools, video);
    let mut job = Job { info: &info, video, filters, stretch, duration: source.duration, sound: &sound, gpu: true };
    let mut encoder = pick_encoder(CodecKey::H264.codec(), options.prefs.fast, &options.encoders);
    let mut attempt = 1;
    while attempt <= ATTEMPTS {
        on_event(FitEvent::Started { encoder: encoder.to_string(), attempt, encoding });
        // the first pass only looks, in about a third of the second one's time
        let passes: &[(Option<(u8, &Path)>, f64, f64)] = if encoder == "libx264" { &[(Some((1, log)), 0.0, 0.25), (Some((2, log)), 0.25, 0.75)] } else { &[(None, 0.0, 1.0)] };
        let done = passes.iter().try_for_each(|(pass, before, share)| {
            let mut report = |f: f64| on_event(FitEvent::Progress(before + f * share));
            run_job(worker(ffmpeg).args(job.arguments(&work, encoder, &encoding, *pass)), job.duration, cancel, &mut report)
        });
        if let Err(reason) = done {
            if cancel.is_cancelled() || !job.gpu {
                return Err(reason);
            }
            // a graphics card can fail on one file while it works in general: the processor does everything
            job.gpu = false;
            encoder = "libx264";
            continue;
        }
        let size = file_size(&work);
        if size <= options.target_bytes {
            return finish(work);
        }
        attempt += 1;
        // A graphics card that overshoots by a lot has hit the floor of what it can do with this picture, and
        // guessing lower only lands far under. x264's two passes hit the size reliably: let it do the same job.
        if encoder != "libx264" && size as f64 > options.target_bytes as f64 * 1.15 {
            encoder = "libx264";
            continue;
        }
        // came out too big: shrink the video's share by how far over it went, with a little extra
        let audio_bytes = encoding.audio_kbps as f64 * 1000.0 / 8.0 * job.duration;
        let over = (options.target_bytes as f64 * HEADROOM - audio_bytes) / (size as f64 - audio_bytes);
        let video_kbps = (encoding.video_kbps as f64 * over.clamp(0.3, 0.97)) as u32;
        if video_kbps < MIN_VIDEO_KBPS {
            break;
        }
        // same picture, a little fewer bits: it was planned for this size and only just missed
        encoding = Encoding { video_kbps, clarity: Clarity::of(bpp(video_kbps, encoding.width, encoding.height, encoding.fps)), ..encoding };
    }
    Err(format!("Can't Get It Under {megabytes} MB"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::probe::{Audio, Colour};

    fn info(codec: &str, audio: &str, height: u32, fps: f64, duration: f64, size: u64, ext: &str) -> MediaInfo {
        let bt709 = || "bt709".to_string();
        let video = Video {
            codec: codec.into(),
            tag: if codec == "hevc" { "hvc1".into() } else { String::new() },
            pix_fmt: "yuv420p".into(),
            height,
            width: height * 16 / 9,
            fps,
            colour: Colour { primaries: bt709(), transfer: bt709(), matrix: bt709(), range: "tv".into() },
            ..Video::default()
        };
        let format = if ext == ".mkv" { "matroska,webm" } else { "mov,mp4,m4a,3gp,3g2,mj2" };
        MediaInfo {
            path: format!("C:/v/clip{ext}").into(),
            size,
            duration,
            format: format.into(),
            video: Some(video),
            audio: (!audio.is_empty()).then(|| Audio { codec: audio.into(), ..Audio::default() }).into_iter().collect(),
            ..MediaInfo::default()
        }
    }

    const MB: u64 = 1_000_000;

    fn plan(i: &MediaInfo, target: u64) -> FitPlan {
        FitSource::new(i).plan(target, FitPrefs::default())
    }

    fn encoding(p: FitPlan) -> Encoding {
        match p.action {
            FitAction::Encode(e) => e,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn small_clips_that_play_in_discord_are_left_alone() {
        for codec in ["h264", "hevc", "av1"] {
            let mp4 = info(codec, "aac", 1080, 60.0, 10.0, 8 * MB, ".mp4");
            assert_eq!(plan(&mp4, 10 * MB).action, FitAction::AlreadyFits, "{codec}");
            assert_eq!(plan(&info(codec, "aac", 1080, 60.0, 10.0, 8 * MB, ".mkv"), 10 * MB).action, FitAction::Remux, "{codec}");
            // unless a smaller picture was asked for
            let asked = FitPrefs { height: Some(720), ..FitPrefs::default() };
            assert!(matches!(FitSource::new(&mp4).plan(10 * MB, asked).action, FitAction::Encode(_)), "{codec}");
        }
        assert!(matches!(plan(&info("vp9", "opus", 1080, 60.0, 10.0, 8 * MB, ".webm"), 10 * MB).action, FitAction::Encode(_)));
    }

    #[test]
    fn what_would_not_play_as_it_is() {
        let with = |change: fn(&mut Video)| {
            let mut i = info("hevc", "aac", 1080, 60.0, 10.0, 8 * MB, ".mp4");
            change(i.video.as_mut().unwrap());
            plan(&i, 10 * MB).action
        };
        // Apple devices need the other label, which takes no encoding
        assert_eq!(with(|v| v.tag = "hev1".into()), FitAction::Remux);
        assert_eq!(with(|v| v.pix_fmt = "yuv420p10le".into()), FitAction::AlreadyFits);
        assert!(matches!(with(|v| v.colour.transfer = "smpte2084".into()), FitAction::Encode(_)), "HDR has to be toned down");
        assert!(matches!(with(|v| v.pix_fmt = "yuv444p".into()), FitAction::Encode(_)));
        assert!(matches!(with(|v| (v.codec, v.pix_fmt) = ("h264".into(), "yuv420p10le".into())), FitAction::Encode(_)));
        // an old recorder's AVI only needs another container, unless nobody knows when its frames are shown
        let mut avi = MediaInfo { format: "avi".into(), ..info("h264", "mp3", 1080, 60.0, 10.0, 8 * MB, ".avi") };
        assert_eq!(plan(&avi, 10 * MB).action, FitAction::Remux);
        avi.video.as_mut().unwrap().reordered = true;
        assert!(matches!(plan(&avi, 10 * MB).action, FitAction::Encode(_)));
    }

    #[test]
    fn what_is_heard_is_what_is_sent() {
        let mut replay = info("h264", "aac", 1080, 60.0, 10.0, 8 * MB, ".mp4");
        replay.audio.push(replay.audio[0].clone());
        let action = |heard: &[usize]| FitSource::new(&replay).hearing(heard).plan(10 * MB, FitPrefs::default()).action;
        // two tracks, one or both or none of them heard: the file itself won't do, the picture will
        for heard in [&[0][..], &[1], &[0, 1], &[]] {
            assert_eq!(action(heard), FitAction::Remux, "{heard:?}");
        }
        let source = FitSource::new(&replay).hearing(&[0, 1]);
        assert_eq!(source.encode(5 * MB, FitPrefs::default()).unwrap().1, Sound::Encode { tracks: vec![(0, 1.0), (1, 1.0)], kbps: 96 });
        // only sound: nothing to encode, whatever was asked for
        let song = MediaInfo { video: None, ..replay.clone() };
        assert_eq!(FitSource::new(&song).plan(10 * MB, FitPrefs { height: Some(720), ..FitPrefs::default() }).action, FitAction::AlreadyFits);
        // a file with one track, or none, that can stay
        assert_eq!(plan(&info("h264", "", 1080, 60.0, 10.0, 8 * MB, ".mp4"), 10 * MB).action, FitAction::AlreadyFits);
        assert_eq!(plan(&info("h264", "ac3", 1080, 60.0, 10.0, 8 * MB, ".mp4"), 10 * MB).action, FitAction::Remux);
        assert_eq!(FitSource::new(&info("h264", "aac", 1080, 60.0, 10.0, 8 * MB, ".mp4")).hearing(&[]).plan(10 * MB, FitPrefs::default()).action, FitAction::Remux);
    }

    #[test]
    fn a_long_clip_in_ten_megabytes_gives_up_frames_before_it_blurs() {
        // the replay this was tuned on: 44 s of 1440p120 into 10 MB leaves 1.7 Mbps
        let e = encoding(plan(&info("av1", "aac", 1440, 120.0, 44.0, 357 * MB, ".mp4"), 10 * MB));
        assert_eq!(e.audio_kbps, 64);
        assert_eq!(e.video_kbps, 1699);
        assert_eq!((e.width, e.height, e.fps), (1280, 720, 24.0));
        assert!(e.scale && e.change_fps);
        assert_eq!(e.clarity, Clarity::Clear);
        assert_eq!(e.describe(), "720p · 24 FPS · 1.7 Mbps");
    }

    #[test]
    fn a_short_clip_in_ten_megabytes_keeps_1080p() {
        let e = encoding(plan(&info("h264", "aac", 1080, 60.0, 15.0, 90 * MB, ".mp4"), 10 * MB));
        assert_eq!((e.height, e.fps), (1080, 30.0));
        let e = encoding(plan(&info("h264", "aac", 1080, 60.0, 19.0, 90 * MB, ".mp4"), 10 * MB));
        assert_eq!((e.height, e.fps), (1080, 24.0));
        assert!(!e.scale);
    }

    #[test]
    fn a_hundred_megabytes_keeps_the_picture() {
        let e = encoding(plan(&info("h264", "aac", 1080, 60.0, 40.0, 250 * MB, ".mp4"), 100 * MB));
        assert_eq!(e.audio_kbps, 128);
        assert_eq!((e.height, e.fps), (1080, 60.0));
        assert!(!e.scale && !e.change_fps);
        assert_eq!(e.clarity, Clarity::Sharp);
        // a 120 fps recording comes down to 60, at full size
        let e = encoding(plan(&info("av1", "aac", 1440, 120.0, 44.0, 357 * MB, ".mp4"), 100 * MB));
        assert_eq!((e.width, e.height, e.fps), (2560, 1440, 60.0));
        assert!(!e.scale && e.change_fps);
    }

    #[test]
    fn choices_are_kept_and_judged() {
        let source = FitSource::new(&info("av1", "aac", 1440, 120.0, 44.0, 357 * MB, ".mp4"));
        // 1080p asked for: the best frame rate for it, honestly labelled
        let e = encoding(source.plan(10 * MB, FitPrefs { height: Some(1080), ..FitPrefs::default() }));
        assert_eq!((e.width, e.height, e.fps), (1920, 1080, 24.0));
        assert_eq!(e.clarity, Clarity::Blurry);
        // 60 fps asked for: the tallest picture that stays clear at 60, or the smallest
        let e = encoding(source.plan(10 * MB, FitPrefs { fps: Some(60), ..FitPrefs::default() }));
        assert_eq!((e.height, e.fps), (360, 60.0));
        // both: exactly that
        let e = encoding(source.plan(10 * MB, FitPrefs { height: Some(540), fps: Some(20), fast: false }));
        assert_eq!((e.width, e.height, e.fps), (960, 540, 20.0));
        // a 720p source is never scaled up
        let small = FitSource::new(&info("hevc", "aac", 720, 30.0, 44.0, 50 * MB, ".mp4"));
        let e = encoding(small.plan(10 * MB, FitPrefs { height: Some(1080), ..FitPrefs::default() }));
        assert_eq!((e.height, e.scale), (720, false));
    }

    #[test]
    fn an_upright_video_gets_the_same_picture_turned() {
        let mut phone = info("h264", "aac", 1080, 60.0, 15.0, 90 * MB, ".mp4");
        let wide = encoding(plan(&phone, 10 * MB));
        let video = phone.video.as_mut().unwrap();
        (video.width, video.height) = (video.height, video.width);
        let tall = encoding(plan(&phone, 10 * MB));
        assert_eq!((tall.width, tall.height, tall.fps), (wide.height, wide.width, wide.fps));
        assert_eq!(tall.describe(), wide.describe());
        assert_eq!(FitSource::new(&phone).height(), 1080);
        let e = encoding(FitSource::new(&phone).plan(10 * MB, FitPrefs { height: Some(720), ..FitPrefs::default() }));
        assert_eq!((e.width, e.height), (720, 1280));
    }

    #[test]
    fn odd_sizes_become_even() {
        let mut odd = info("h264", "aac", 1080, 60.0, 15.0, 90 * MB, ".mp4");
        let video = odd.video.as_mut().unwrap();
        (video.width, video.height) = (1279, 719);
        let e = encoding(plan(&odd, 50 * MB));
        assert_eq!((e.width % 2, e.height % 2, e.scale), (0, 0, true));
    }

    #[test]
    fn how_long_stays_clear() {
        let source = |seconds| FitSource::new(&info("av1", "aac", 1440, 120.0, seconds, 357 * MB, ".mp4"));
        let secs = source(44.0).clear_up_to(10 * MB, 1080, 30, false);
        assert!((17.0..18.0).contains(&secs), "{secs}");
        // and a clip that long really does plan 1080p30
        let e = encoding(source(secs - 0.2).plan(10 * MB, FitPrefs::default()));
        assert_eq!((e.height, e.fps), (1080, 30.0));
        // as does that much of a longer one
        let e = encoding(source(44.0).stretch(secs - 0.2).plan(10 * MB, FitPrefs::default()));
        assert_eq!((e.height, e.fps), (1080, 30.0));
    }

    #[test]
    fn a_stretch_counts_by_its_share() {
        let source = FitSource::new(&info("h264", "aac", 1080, 60.0, 40.0, 40 * MB, ".mp4")).stretch(8.0);
        assert_eq!((source.duration(), source.size()), (8.0, 8 * MB));
        // small enough, but it has to be cut out
        assert_eq!(source.plan(10 * MB, FitPrefs::default()).action, FitAction::Remux);
        assert!(matches!(source.plan(5 * MB, FitPrefs::default()).action, FitAction::Encode(_)));
    }

    #[test]
    fn never_spends_more_than_the_source_needs() {
        // a 20 MB HDR clip squeezed under 100 MB should not balloon to 100 MB
        let mut hdr = info("hevc", "aac", 1080, 60.0, 40.0, 20 * MB, ".mp4");
        hdr.video.as_mut().unwrap().colour.transfer = "smpte2084".into();
        assert_eq!(encoding(plan(&hdr, 100 * MB)).video_kbps, 6000);
    }

    #[test]
    fn refuses_what_cannot_be_watched() {
        let p = plan(&info("h264", "aac", 1080, 60.0, 600.0, 900 * MB, ".mp4"), 10 * MB);
        assert!(matches!(p.action, FitAction::TooLong { needed_mb: 21 }), "{p:?}");
    }

    #[test]
    fn half_of_an_odd_rate_is_exactly_half() {
        let ntsc = 60_000.0 / 1001.0;
        assert_eq!(exact_rate(ntsc, 30.0), ntsc / 2.0);
        assert_eq!(exact_rate(60.0, 30.0), 30.0);
        assert_eq!(exact_rate(60.0, 24.0), 24.0);
        assert_eq!(exact_rate(ntsc * 2.0, 24.0), ntsc * 2.0 / 5.0);
    }

    fn words(arguments: Vec<OsString>) -> String {
        arguments.iter().map(|a| a.to_string_lossy()).collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn two_pass_arguments() {
        let info = info("hevc", "aac", 1080, 60.0, 40.0, 90 * MB, ".mp4");
        let e = Encoding {
            video_kbps: 2000,
            audio_kbps: 96,
            width: 1280,
            height: 720,
            fps: 30.0,
            scale: true,
            change_fps: true,
            clarity: Clarity::Clear,
            fast: false,
        };
        let sound = Sound::Encode { tracks: vec![(0, 1.0)], kbps: 96 };
        let mut job = Job { info: &info, video: info.video.as_ref().unwrap(), filters: Filters::default(), stretch: None, duration: 40.0, sound: &sound, gpu: true };
        let (log, out) = (Path::new("C:/t/log"), Path::new("out.mp4"));
        let first = words(job.arguments(out, "libx264", &e, Some((1, log))));
        assert!(first.contains("-hwaccel auto -i C:/v/clip.mp4"), "{first}");
        assert!(first.contains("-pass 1") && first.contains("-an"), "{first}");
        assert!(first.contains("-vf fps=30.000000,scale=1280:720:flags=lanczos"), "{first}");
        assert!(first.contains("-preset slower"), "{first}");
        assert!(!first.contains("out.mp4") && !first.contains("0:a"), "{first}");
        let second = words(job.arguments(out, "libx264", &e, Some((2, log))));
        assert!(second.contains("-c:a aac -b:a 96k") && second.contains("+faststart") && second.ends_with("out.mp4"), "{second}");
        // a stretch: the picture from the keyframe before, the sound from the mark
        job.stretch = Some(Stretch { key: 4.0, start: 5.0, end: 9.0 });
        (job.duration, job.gpu) = (4.0, false);
        let part = words(job.arguments(out, "h264_nvenc", &e, None));
        assert!(part.contains("-noaccurate_seek -ss 4.000500 -i C:/v/clip.mp4 -ss 5.000000 -t 4.000000 -i C:/v/clip.mp4"), "{part}");
        assert!(part.contains("-vf trim=start=0.999000:end=4.999000,setpts=PTS-STARTPTS,fps="), "{part}");
        assert!(part.contains("[1:a:0]") && part.contains("-maxrate 2000k -bufsize 1000k"), "{part}");
    }

    #[test]
    fn names() {
        assert_eq!(fit_file_name(Path::new("C:/v/clip.mkv"), 10 * MB), "clip (Discord 10 MB).mp4");
    }
}
