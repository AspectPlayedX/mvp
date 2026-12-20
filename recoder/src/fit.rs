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
use std::time::{SystemTime, UNIX_EPOCH};

use crate::convert::{file_size, run_encode, unique_path, Canceller};
use crate::ffmpeg::{first_real_error, probe_source, SourceInfo, Tools};
use crate::{ext_of, human_size, pick_encoder, CodecKey};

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
            Clarity::Sharp => "sharp",
            Clarity::Clear => "clear",
            Clarity::Soft => "soft",
            Clarity::Blurry => "blurry",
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

/// Heights offered, tallest first.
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
    /// small enough and the right codecs, only the container needs changing (lossless)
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
    /// e.g. "720p · 24 fps · 1.7 Mbps"
    pub fn describe(&self) -> String {
        let rate = if self.video_kbps >= 1000 { format!("{:.1} Mbps", self.video_kbps as f64 / 1000.0) } else { format!("{} kbps", self.video_kbps) };
        format!("{}p · {} fps · {rate}", self.height, self.fps.round())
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

fn playable_everywhere(info: &SourceInfo, ext: &str) -> (bool, bool) {
    let codecs = info.video_codec == "h264" && info.pix_fmt == "yuv420p" && ["aac", "mp3", ""].contains(&info.audio_codec.as_str());
    (codecs, codecs && [".mp4", ".m4v"].contains(&ext))
}

fn even(x: f64) -> u32 {
    ((x / 2.0).round() as u32 * 2).max(2)
}

/// The source's shape, with sensible guesses where ffprobe said nothing.
fn shape(info: &SourceInfo) -> (u32, u32, f64) {
    let h = if info.height > 0 { info.height } else { 1080 };
    let w = if info.width > 0 { info.width } else { even(h as f64 * 16.0 / 9.0) };
    let fps = if info.fps > 0.0 { info.fps } else { 30.0 };
    (w, h, fps)
}

fn bpp(kbps: u32, w: u32, h: u32, fps: f64) -> f64 {
    kbps as f64 * 1000.0 / (w as f64 * h as f64 * fps)
}

/// Pick the picture size and frame rate for a bitrate: the first in order of preference that stays clear, or the
/// last one tried if none does. Choices the person made are kept.
fn choose(kbps: u32, info: &SourceInfo, prefs: FitPrefs) -> (u32, u32, f64) {
    let (sw, sh, sfps) = shape(info);
    let size_for = |h: u32| -> (u32, u32) {
        let h = h.min(sh);
        (if h == sh { sw } else { even(sw as f64 * h as f64 / sh as f64) }, h)
    };
    let rate_for = |f: u32| -> f64 { if (f as f64) < sfps - 0.5 { f as f64 } else { sfps.min(f as f64) } };
    let pairs: Vec<(u32, u32)> = match (prefs.height, prefs.fps) {
        (None, None) => PREFERENCE.to_vec(),
        (Some(h), None) => [60, 30, 24].map(|f| (h, f)).to_vec(),
        (None, Some(f)) => FIT_HEIGHTS.map(|h| (h, f)).to_vec(),
        (Some(h), Some(f)) => vec![(h, f)],
    };
    let mut candidates: Vec<(u32, u32, f64)> = Vec::new();
    for (h, f) in pairs {
        let (w, h) = size_for(h);
        let c = (w, h, rate_for(f));
        if !candidates.contains(&c) {
            candidates.push(c);
        }
    }
    candidates.iter().copied().find(|&(w, h, f)| bpp(kbps, w, h, f) >= CLEAR_BPP).unwrap_or(*candidates.last().expect("never empty"))
}

fn audio_for(info: &SourceInfo, total_kbps: u32) -> u32 {
    match (info.audio_codec.is_empty(), total_kbps) {
        (true, _) => 0,
        (false, 5000..) => 128,
        (false, 2500..) => 96,
        _ => 64,
    }
}

pub(crate) fn plan_for(info: &SourceInfo, source_size: u64, ext: &str, target_bytes: u64, prefs: FitPrefs) -> FitPlan {
    let base = FitPlan { duration: info.duration, source_size, source_height: info.height, action: FitAction::AlreadyFits };
    let (codecs_ok, container_ok) = playable_everywhere(info, ext);
    let (sw, sh, sfps) = shape(info);
    let asked_smaller = prefs.height.is_some_and(|h| h < sh) || prefs.fps.is_some_and(|f| (f as f64) < sfps - 0.5);
    if source_size <= target_bytes && codecs_ok && !asked_smaller {
        let action = if container_ok { FitAction::AlreadyFits } else { FitAction::Remux };
        return FitPlan { action, ..base };
    }
    let duration = info.duration.max(0.1);
    let headroom = if prefs.fast { HEADROOM_FAST } else { HEADROOM };
    let total_kbps = (target_bytes as f64 * 8.0 * headroom / 1000.0 / duration) as u32;
    let audio_kbps = audio_for(info, total_kbps);
    let mut video_kbps = total_kbps.saturating_sub(audio_kbps);
    if video_kbps < MIN_VIDEO_KBPS {
        let needed = (MIN_VIDEO_KBPS + audio_kbps) as f64 * 1000.0 / 8.0 * duration / headroom;
        return FitPlan { action: FitAction::TooLong { needed_mb: (needed / 1_000_000.0).ceil() as u64 }, ..base };
    }
    // a small source doesn't get better by spending more on it: H.264 needs about half again what HEVC or AV1 do
    let source_kbps = (source_size as f64 * 8.0 / 1000.0 / duration) as u32;
    if source_kbps > 0 {
        video_kbps = video_kbps.min(source_kbps.saturating_mul(3) / 2).max(MIN_VIDEO_KBPS);
    }
    let (width, height, fps) = choose(video_kbps, info, prefs);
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
    FitPlan { action: FitAction::Encode(encoding), ..base }
}

/// Look at the file and decide. Cheap: one ffprobe call.
pub fn plan_fit(tools: &Tools, source: &Path, target_bytes: u64) -> FitPlan {
    probe_fit(tools, source).plan(target_bytes, FitPrefs::default())
}

/// A file looked at once, to plan several sizes from (the dialog shows every choice).
#[derive(Clone, Debug)]
pub struct FitSource {
    info: SourceInfo,
    size: u64,
    ext: String,
}

pub fn probe_fit(tools: &Tools, source: &Path) -> FitSource {
    FitSource { info: probe_source(tools, source), size: file_size(source), ext: ext_of(source) }
}

impl FitSource {
    pub fn plan(&self, target_bytes: u64, prefs: FitPrefs) -> FitPlan {
        plan_for(&self.info, self.size, &self.ext, target_bytes, prefs)
    }

    /// whether Discord can play it as it is, before thinking about size
    pub fn plays_everywhere(&self) -> bool {
        playable_everywhere(&self.info, &self.ext).1
    }

    pub fn size(&self) -> u64 {
        self.size
    }

    pub fn duration(&self) -> f64 {
        self.info.duration
    }

    pub fn height(&self) -> u32 {
        shape(&self.info).1
    }

    pub fn fps(&self) -> f64 {
        shape(&self.info).2
    }

    /// The longest clip that stays clear at this height and frame rate within the size, in seconds.
    pub fn clear_up_to(&self, target_bytes: u64, height: u32, fps: u32, fast: bool) -> f64 {
        let (sw, sh, sfps) = shape(&self.info);
        let h = height.min(sh);
        let w = even(sw as f64 * h as f64 / sh as f64);
        let video = CLEAR_BPP * w as f64 * h as f64 * sfps.min(fps as f64) / 1000.0;
        let total = video + audio_for(&self.info, video as u32) as f64;
        let headroom = if fast { HEADROOM_FAST } else { HEADROOM };
        target_bytes as f64 * 8.0 * headroom / 1000.0 / total
    }
}

pub struct FitOptions {
    pub source: PathBuf,
    pub target_bytes: u64,
    pub prefs: FitPrefs,
    /// encoders known to work here, from `probe_hardware`
    pub encoders: Vec<String>,
}

pub enum FitEvent {
    Started { encoder: String, attempt: usize, encoding: Encoding },
    Progress(f64),
}

#[derive(Debug)]
pub struct Fitted {
    /// the original when it already fit
    pub path: PathBuf,
    pub size: u64,
    /// e.g. "9.6 MB · 720p · 30 fps · 2.1 Mbps"
    pub note: String,
}

fn rate(kbps: u32) -> String {
    format!("{kbps}k")
}

fn video_arguments(encoder: &str, e: &Encoding, pass: Option<(u8, &Path)>) -> Vec<String> {
    // x264 with two passes plans the whole file and can borrow between scenes; graphics cards see one frame at a
    // time, so they get a hard ceiling at the average or they blow straight through the size on busy footage
    let hardware = encoder != "libx264";
    let peak = if hardware { e.video_kbps } else { e.video_kbps * 3 / 2 };
    let (v, max, buf) = (rate(e.video_kbps), rate(peak), rate(e.video_kbps * 2));
    let mut a: Vec<String> = vec!["-c:v".into(), encoder.into()];
    let more: Vec<&str> = if encoder.ends_with("_nvenc") {
        vec!["-preset", "p6", "-tune", "hq", "-rc", "vbr", "-multipass", "fullres", "-spatial-aq", "1", "-b:v", &v, "-maxrate", &max, "-bufsize", &buf]
    } else if encoder.ends_with("_qsv") {
        vec!["-preset", "medium", "-b:v", &v, "-maxrate", &max, "-bufsize", &buf]
    } else if encoder.ends_with("_amf") {
        vec!["-rc", "vbr_peak", "-quality", "quality", "-b:v", &v, "-maxrate", &max, "-bufsize", &buf]
    } else {
        vec!["-preset", e.preset(), "-x264-params", "aq-mode=3", "-b:v", &v, "-maxrate", &max, "-bufsize", &buf]
    };
    a.extend(more.into_iter().map(String::from));
    if let Some((n, log)) = pass {
        a.extend(["-pass".into(), n.to_string(), "-passlogfile".into(), log.to_string_lossy().into_owned()]);
    }
    a.extend(["-profile:v", "high", "-pix_fmt", "yuv420p"].map(String::from));
    let mut filters = Vec::new();
    if e.scale {
        filters.push(format!("scale={}:{}:flags=lanczos", e.width, e.height));
    }
    if e.change_fps {
        filters.push(format!("fps={}", e.fps.round()));
    }
    if !filters.is_empty() {
        a.extend(["-vf".into(), filters.join(",")]);
    }
    a
}

fn arguments(source: &Path, target: &Path, encoder: &str, e: &Encoding, pass: Option<(u8, &Path)>) -> Vec<OsString> {
    let first_pass = matches!(pass, Some((1, _)));
    let mut a: Vec<OsString> = ["-hide_banner", "-nostdin", "-y", "-i"].map(OsString::from).to_vec();
    a.push(source.into());
    // one picture and one sound track: Discord plays only the first audio track anyway
    a.extend(["-map", "0:v:0", "-map", "0:a:0?", "-sn", "-dn", "-map_metadata", "-1"].map(OsString::from));
    a.extend(video_arguments(encoder, e, pass).into_iter().map(OsString::from));
    if first_pass || e.audio_kbps == 0 {
        a.push("-an".into());
    } else {
        a.extend(["-c:a", "aac", "-b:a", &rate(e.audio_kbps)].map(OsString::from));
    }
    a.extend(["-progress", "pipe:1", "-nostats"].map(OsString::from));
    if first_pass {
        a.extend(["-f", "null", if cfg!(windows) { "NUL" } else { "/dev/null" }].map(OsString::from));
    } else {
        a.extend(["-movflags", "+faststart", "-f", "mp4"].map(OsString::from));
        a.push(target.into());
    }
    a
}

fn remux_arguments(source: &Path, target: &Path) -> Vec<OsString> {
    let mut a: Vec<OsString> = ["-hide_banner", "-nostdin", "-y", "-i"].map(OsString::from).to_vec();
    a.push(source.into());
    a.extend(
        ["-map", "0:v:0", "-map", "0:a:0?", "-c", "copy", "-movflags", "+faststart", "-progress", "pipe:1", "-nostats", "-f", "mp4"]
            .map(OsString::from),
    );
    a.push(target.into());
    a
}

/// "clip.mkv", 10 MB -> "clip (Discord 10 MB).mp4"
pub fn fit_file_name(source: &Path, target_bytes: u64) -> String {
    let stem = source.file_stem().unwrap_or_default().to_string_lossy();
    format!("{stem} (Discord {} MB).mp4", target_bytes / 1_000_000)
}

fn failure(code: i32, tail: &[String]) -> String {
    let reason = first_real_error(&tail.join("\n"));
    if reason.is_empty() { format!("ffmpeg exited with code {code}") } else { reason.chars().take(200).collect() }
}

struct PassLog(PathBuf);

impl Drop for PassLog {
    fn drop(&mut self) {
        let (Some(dir), Some(prefix)) = (self.0.parent(), self.0.file_name()) else { return };
        let prefix = prefix.to_string_lossy().into_owned();
        for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
            if entry.file_name().to_string_lossy().starts_with(&prefix) {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
}

/// Make a copy of `source` no bigger than `target_bytes` that plays everywhere, next to the original.
/// Blocks until done. When the source already fits it is returned as it is.
pub fn fit(tools: &Tools, options: &FitOptions, cancel: &Canceller, mut on_event: impl FnMut(FitEvent)) -> Result<Fitted, String> {
    let Some(ffmpeg) = &tools.ffmpeg else { return Err("ffmpeg was not found".into()) };
    let source = &options.source;
    let info = probe_source(tools, source);
    let plan = plan_for(&info, file_size(source), &ext_of(source), options.target_bytes, options.prefs);
    let mut encoding = match plan.action {
        FitAction::AlreadyFits => {
            let note = format!("{} · already fits, nothing was changed", human_size(plan.source_size));
            return Ok(Fitted { path: source.clone(), size: plan.source_size, note });
        }
        FitAction::TooLong { needed_mb } => {
            return Err(format!(
                "{:.0} seconds is too long for {} MB, it would be unwatchable. Trim it first, or pick {needed_mb} MB or more.",
                plan.duration,
                options.target_bytes / 1_000_000
            ))
        }
        FitAction::Remux => None,
        FitAction::Encode(e) => Some(e),
    };

    let final_path = unique_path(source.with_file_name(fit_file_name(source, options.target_bytes)));
    let stem = final_path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    let working = final_path.with_file_name(format!(".{stem}.fit-temp.mp4"));
    let give_up = |reason: String| {
        let _ = fs::remove_file(&working);
        Err(reason)
    };

    let Some(_) = encoding else {
        let (code, tail) = run_encode(ffmpeg, &remux_arguments(source, &working), plan.duration, cancel, &mut |f| on_event(FitEvent::Progress(f)));
        if cancel.is_cancelled() {
            return give_up("Cancelled".into());
        }
        if code != 0 || file_size(&working) == 0 {
            return give_up(failure(code, &tail));
        }
        fs::rename(&working, &final_path).map_err(|e| format!("could not save the file: {e}"))?;
        let size = file_size(&final_path);
        return Ok(Fitted { path: final_path, size, note: format!("{} · repackaged as mp4, not re-encoded", human_size(size)) });
    };

    let mut encoder = pick_encoder(CodecKey::H264.codec(), options.prefs.fast, &options.encoders);
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let log = PassLog(std::env::temp_dir().join(format!("mpv-fit-{}-{nanos}", std::process::id())));

    for attempt in 1..=ATTEMPTS {
        let Some(e) = encoding else { break };
        on_event(FitEvent::Started { encoder: encoder.to_string(), attempt, encoding: e });
        let two_pass = encoder == "libx264";
        let passes: &[Option<(u8, &Path)>] = if two_pass { &[Some((1, &log.0)), Some((2, &log.0))] } else { &[None] };
        for (i, pass) in passes.iter().enumerate() {
            let share = 1.0 / passes.len() as f64;
            let mut report = |f: f64| on_event(FitEvent::Progress((i as f64 + f) * share));
            let (code, tail) = run_encode(ffmpeg, &arguments(source, &working, encoder, &e, *pass), plan.duration, cancel, &mut report);
            if cancel.is_cancelled() {
                return give_up("Cancelled".into());
            }
            if code != 0 {
                return give_up(failure(code, &tail));
            }
        }
        let size = file_size(&working);
        if size == 0 {
            return give_up("ffmpeg wrote nothing".into());
        }
        if size <= options.target_bytes {
            fs::rename(&working, &final_path).map_err(|e| format!("could not save the file: {e}"))?;
            let note = format!("{} · {}", human_size(size), e.describe());
            return Ok(Fitted { path: final_path, size, note });
        }
        // A graphics card that overshoots by a lot has hit the floor of what it can do with this picture, and
        // guessing lower only lands far under. x264's two passes hit the size reliably: let it do the same job.
        if encoder != "libx264" && size as f64 > options.target_bytes as f64 * 1.15 {
            encoder = "libx264";
            continue;
        }
        // came out too big: shrink the video's share by how far over it went, with a little extra
        let audio_bytes = e.audio_kbps as f64 * 1000.0 / 8.0 * plan.duration;
        let over = (options.target_bytes as f64 * HEADROOM - audio_bytes) / (size as f64 - audio_bytes);
        let video_kbps = (e.video_kbps as f64 * over.clamp(0.3, 0.97)) as u32;
        // same picture, a little fewer bits: it was planned for this size and only just missed
        let clarity = Clarity::of(bpp(video_kbps, e.width, e.height, e.fps));
        encoding = (video_kbps >= MIN_VIDEO_KBPS).then_some(Encoding { video_kbps, clarity, ..e });
    }
    give_up(format!("Couldn't get it under {} MB. Trim it, or pick a bigger size.", options.target_bytes / 1_000_000))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(codec: &str, audio: &str, height: u32, fps: f64, duration: f64) -> SourceInfo {
        SourceInfo {
            duration,
            video_codec: codec.into(),
            audio_codec: audio.into(),
            pix_fmt: "yuv420p".into(),
            height,
            width: height * 16 / 9,
            fps,
            ..SourceInfo::default()
        }
    }

    const MB: u64 = 1_000_000;

    fn plan(i: &SourceInfo, size: u64, ext: &str, target: u64) -> FitPlan {
        plan_for(i, size, ext, target, FitPrefs::default())
    }

    fn encoding(p: FitPlan) -> Encoding {
        match p.action {
            FitAction::Encode(e) => e,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn small_h264_mp4_is_left_alone() {
        let plan_ = plan(&info("h264", "aac", 1080, 60.0, 10.0), 8 * MB, ".mp4", 10 * MB);
        assert_eq!(plan_.action, FitAction::AlreadyFits);
        let plan_ = plan(&info("h264", "aac", 1080, 60.0, 10.0), 8 * MB, ".mkv", 10 * MB);
        assert_eq!(plan_.action, FitAction::Remux);
        // unless a smaller picture was asked for
        let asked = FitPrefs { height: Some(720), ..FitPrefs::default() };
        assert!(matches!(plan_for(&info("h264", "aac", 1080, 60.0, 10.0), 8 * MB, ".mp4", 10 * MB, asked).action, FitAction::Encode(_)));
    }

    #[test]
    fn small_hevc_still_gets_converted() {
        assert!(matches!(plan(&info("hevc", "aac", 1080, 60.0, 10.0), 8 * MB, ".mp4", 10 * MB).action, FitAction::Encode(_)));
    }

    #[test]
    fn a_long_clip_in_ten_megabytes_gives_up_frames_before_it_blurs() {
        // the replay this was tuned on: 44 s of 1440p120 into 10 MB leaves 1.7 Mbps
        let e = encoding(plan(&info("av1", "aac", 1440, 120.0, 44.0), 357 * MB, ".mp4", 10 * MB));
        assert_eq!(e.audio_kbps, 64);
        assert_eq!(e.video_kbps, 1699);
        assert_eq!((e.width, e.height, e.fps), (1280, 720, 24.0));
        assert!(e.scale && e.change_fps);
        assert_eq!(e.clarity, Clarity::Clear);
        assert_eq!(e.describe(), "720p · 24 fps · 1.7 Mbps");
    }

    #[test]
    fn a_short_clip_in_ten_megabytes_keeps_1080p() {
        let e = encoding(plan(&info("h264", "aac", 1080, 60.0, 15.0), 90 * MB, ".mp4", 10 * MB));
        assert_eq!((e.height, e.fps), (1080, 30.0));
        let e = encoding(plan(&info("h264", "aac", 1080, 60.0, 19.0), 90 * MB, ".mp4", 10 * MB));
        assert_eq!((e.height, e.fps), (1080, 24.0));
        assert!(!e.scale);
    }

    #[test]
    fn a_hundred_megabytes_keeps_the_picture() {
        let e = encoding(plan(&info("h264", "aac", 1080, 60.0, 40.0), 250 * MB, ".mp4", 100 * MB));
        assert_eq!(e.audio_kbps, 128);
        assert_eq!((e.height, e.fps), (1080, 60.0));
        assert!(!e.scale && !e.change_fps);
        assert_eq!(e.clarity, Clarity::Sharp);
        // a 120 fps recording comes down to 60, at full size
        let e = encoding(plan(&info("av1", "aac", 1440, 120.0, 44.0), 357 * MB, ".mp4", 100 * MB));
        assert_eq!((e.width, e.height, e.fps), (2560, 1440, 60.0));
        assert!(!e.scale && e.change_fps);
    }

    #[test]
    fn choices_are_kept_and_judged() {
        let source = info("av1", "aac", 1440, 120.0, 44.0);
        // 1080p asked for: the best frame rate for it, honestly labelled
        let e = encoding(plan_for(&source, 357 * MB, ".mp4", 10 * MB, FitPrefs { height: Some(1080), ..FitPrefs::default() }));
        assert_eq!((e.width, e.height, e.fps), (1920, 1080, 24.0));
        assert_eq!(e.clarity, Clarity::Blurry);
        // 60 fps asked for: the tallest picture that stays clear at 60, or the smallest
        let e = encoding(plan_for(&source, 357 * MB, ".mp4", 10 * MB, FitPrefs { fps: Some(60), ..FitPrefs::default() }));
        assert_eq!((e.height, e.fps), (360, 60.0));
        // both: exactly that
        let e = encoding(plan_for(&source, 357 * MB, ".mp4", 10 * MB, FitPrefs { height: Some(540), fps: Some(20), fast: false }));
        assert_eq!((e.width, e.height, e.fps), (960, 540, 20.0));
        // a 720p source is never scaled up
        let e = encoding(plan_for(&info("hevc", "aac", 720, 30.0, 44.0), 50 * MB, ".mp4", 10 * MB, FitPrefs { height: Some(1080), ..FitPrefs::default() }));
        assert_eq!((e.height, e.scale), (720, false));
    }

    #[test]
    fn how_long_stays_clear() {
        let source = FitSource { info: info("av1", "aac", 1440, 120.0, 44.0), size: 357 * MB, ext: ".mp4".into() };
        let secs = source.clear_up_to(10 * MB, 1080, 30, false);
        assert!((17.0..18.0).contains(&secs), "{secs}");
        // and a clip that long really does plan 1080p30
        let short = FitSource { info: info("av1", "aac", 1440, 120.0, secs - 0.2), ..source.clone() };
        let e = encoding(short.plan(10 * MB, FitPrefs::default()));
        assert_eq!((e.height, e.fps), (1080, 30.0));
    }

    #[test]
    fn never_spends_more_than_the_source_needs() {
        // a 20 MB HEVC clip squeezed under 100 MB should not balloon to 100 MB
        assert_eq!(encoding(plan(&info("hevc", "aac", 1080, 60.0, 40.0), 20 * MB, ".mp4", 100 * MB)).video_kbps, 6000);
    }

    #[test]
    fn refuses_what_cannot_be_watched() {
        let p = plan(&info("h264", "aac", 1080, 60.0, 600.0), 900 * MB, ".mp4", 10 * MB);
        assert!(matches!(p.action, FitAction::TooLong { needed_mb: 21 }), "{p:?}");
    }

    #[test]
    fn two_pass_arguments() {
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
        let log = Path::new("C:/t/log");
        let first: Vec<String> = arguments(Path::new("in.mkv"), Path::new("out.mp4"), "libx264", &e, Some((1, log)))
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let first = first.join(" ");
        assert!(first.contains("-pass 1"), "{first}");
        assert!(first.contains("-an"));
        assert!(first.contains("-vf scale=1280:720:flags=lanczos,fps=30"), "{first}");
        assert!(first.contains("-preset slower"), "{first}");
        assert!(!first.contains("out.mp4"));
        let second: Vec<String> = arguments(Path::new("in.mkv"), Path::new("out.mp4"), "libx264", &e, Some((2, log)))
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let second = second.join(" ");
        assert!(second.contains("-c:a aac -b:a 96k") && second.contains("+faststart") && second.ends_with("out.mp4"), "{second}");
    }

    #[test]
    fn names() {
        assert_eq!(fit_file_name(Path::new("C:/v/clip.mkv"), 10 * MB), "clip (Discord 10 MB).mp4");
    }
}
