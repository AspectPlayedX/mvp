//! Trimming: copy a stretch of a file without re-encoding it, the way LosslessCut does.
//! A plain cut begins at the keyframe at or before the start, so nothing is decoded and the quality is untouched.
//! An exact cut begins on the very frame marked: it re-encodes only from there to the next keyframe and copies the rest.
//!
//! Encoders store frames out of order, and that decides how both ends are cut. Behind a keyframe can lie frames that
//! are shown before it and need the ones that were cut away; the encoded part covers those, so they are dropped. At the
//! end a wanted frame can need one that is shown later. In mp4 that one is copied too and hidden by the edit list, which
//! every player follows closely enough; other formats have no such list, so there an exact cut re-encodes the last few.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::thread;

use crate::errors::{explain_io, DAMAGED};
use crate::ext_of;
use crate::ffmpeg::{command, Tools};
use crate::frames::{frames_around, keyframes_near, Frames, Keyframes, Stretch, GAP, NO_FRAME, SHORTEST};
use crate::job::{run_job, Canceller, CANCELLED, QUIET, REPORT};
use crate::mp4;
use crate::names::{extended, same_path, sweep, unique_path, Kind, Work};
use crate::probe::{accept, keeps_subtitles, probe, Audio, MediaInfo, Video};
use crate::sound::{self, Sound};

/// The output format offered on the export page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Container {
    Same,
    Mp4,
    Mkv,
    Mov,
}

impl Container {
    pub const ALL: [Container; 4] = [Container::Same, Container::Mp4, Container::Mkv, Container::Mov];

    pub fn label(self, source: &Path) -> String {
        match self {
            Container::Same => format!("Same As Source ({})", Self::Same.extension(source).trim_start_matches('.')),
            Container::Mp4 => "mp4".into(),
            Container::Mkv => "mkv".into(),
            Container::Mov => "mov".into(),
        }
    }

    /// The extension the output gets, with its dot.
    pub fn extension(self, source: &Path) -> String {
        match self {
            Container::Same => {
                let ext = ext_of(source);
                if ext.len() < 2 { ".mp4".into() } else { ext }
            }
            Container::Mp4 => ".mp4".into(),
            Container::Mkv => ".mkv".into(),
            Container::Mov => ".mov".into(),
        }
    }
}

pub(crate) const MP4_LIKE: [&str; 4] = [".mp4", ".mov", ".m4v", ".m4a"];

/// ffmpeg's name for the muxer, where the extension alone could be ambiguous.
fn muxer(ext: &str) -> Option<&'static str> {
    match ext {
        ".mp4" | ".m4v" => Some("mp4"),
        ".mov" => Some("mov"),
        ".mkv" => Some("matroska"),
        ".webm" => Some("webm"),
        _ => None,
    }
}

/// e.g. "00.00.09.853", the time format LosslessCut puts in file names.
pub fn timestamp(seconds: f64) -> String {
    let ms = (seconds.max(0.0) * 1000.0).round() as u64;
    format!("{:02}.{:02}.{:02}.{:03}", ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60, ms % 1000)
}

/// LosslessCut's default name for a cut: "clip-00.00.09.853-00.00.15.900.mp4".
pub fn cut_file_name(source: &Path, start: f64, end: f64, ext: &str) -> String {
    let stem = source.file_stem().unwrap_or_default().to_string_lossy();
    extended(&stem, &format!("-{}-{}", timestamp(start), timestamp(end))) + ext
}

#[derive(Clone, Debug)]
pub struct CutOptions {
    pub source: PathBuf,
    pub target: PathBuf,
    /// the first frame wanted: the one on screen at this time
    pub start: f64,
    /// where showing ends: the frame that begins here is no longer in the result
    pub end: f64,
    /// replace a file that already has the target name; otherwise the new file gets " (2)" added
    pub overwrite: bool,
    /// start on the very frame marked, re-encoding up to the next keyframe; otherwise start at the keyframe before
    pub exact: bool,
    /// copy only the sound, into an audio file (see `audio_extension`); without a picture there is nothing else to copy
    pub audio_only: bool,
    /// the source's keyframes when they are known already; it saves looking for the ones that matter
    pub keyframes: Option<Keyframes>,
    /// How loud each audio track is to be, see `MediaInfo::at_levels`. Those that change are encoded, the others copied.
    pub levels: Vec<f32>,
}

/// Where a cut really begins and ends. All times are those of frames, counted like the marks.
#[derive(Clone, Debug, PartialEq)]
struct Plan {
    /// the first frame of the result
    start: f64,
    /// what can be copied: from this keyframe up to, not including, this frame
    copy: Option<(f64, f64)>,
    /// the first frame that isn't wanted; infinite when the file ends before
    end: f64,
    /// how long before it is shown the keyframe is decoded
    lead: f64,
}

impl Plan {
    fn needs_encoding(&self) -> bool {
        self.copy.is_none_or(|(from, to)| from > self.start + GAP || to < self.end - GAP)
    }
}

/// Cut from the keyframe before the mark. The end is moved past frames that the last wanted one needs.
fn plain_plan(kf: &Keyframes, options: &CutOptions, around_end: Option<&Frames>) -> Plan {
    let start = kf.lossless_start(options.start);
    let end = around_end.map_or(options.end, |f| f.first_after(options.end).unwrap_or(f64::INFINITY));
    let copied_to = around_end.map_or(end, |f| split_after(f, end));
    Plan { start, copy: Some((start, copied_to)), end, lead: 0.0 }
}

/// The first clean split at or after `end`. Where frames don't tell when they are shown every split looks clean, so a few
/// more are taken: hardly an encoder makes a frame lean on one further ahead.
fn split_after(frames: &Frames, end: f64) -> f64 {
    let enough = if frames.timed { 1 } else { 4 };
    frames.clean_splits().into_iter().filter(|s| *s >= end - GAP).take(enough).last().unwrap_or(end)
}

/// Start on the marked frame. `hides_frames` says whether the target can hold frames it doesn't show.
fn exact_plan(kf: &Keyframes, options: &CutOptions, around_start: &Frames, around_end: &Frames, hides_frames: bool) -> Option<Plan> {
    let start = around_start.on_screen(options.start)?.at;
    let end = around_end.first_after(options.end).unwrap_or(f64::INFINITY);
    let key = kf.next(start).filter(|_| around_start.timed).and_then(|k| around_start.list.iter().find(|f| f.key && (f.at - k).abs() < GAP));
    let copied_to = if hides_frames { split_after(around_end, end) } else { around_end.clean_splits().into_iter().rev().find(|s| *s <= end + GAP).unwrap_or(0.0) };
    // a part of one frame isn't worth a seam
    let copy = key.filter(|k| k.at + 0.02 < end && k.at + 0.02 < copied_to).map(|k| (k.at, copied_to));
    Some(Plan { start, copy, end, lead: key.map_or(0.0, |k| (k.at - k.decoded).max(0.0)) })
}

fn os(items: &[&str]) -> Vec<OsString> {
    items.iter().map(OsString::from).collect()
}

/// A bitstream filter that keeps only packets between two times on the file's own clock. Seeking alone is not enough: it
/// lands where the format allows, which can be a keyframe too early.
fn only(from: f64, to: f64) -> String {
    let early = from.is_finite().then(|| format!("lt(pts*tb,{:.6})", from - GAP));
    let late = to.is_finite().then(|| format!("gte(pts*tb,{:.6})", to - GAP));
    match [early, late].into_iter().flatten().collect::<Vec<_>>().join("+") {
        nothing if nothing.is_empty() => "null".into(),
        outside => format!("noise=drop='not(eq(pts,nopts))*gt({outside},0)'"),
    }
}

/// Read a stretch that begins with this keyframe, keeping the file's own clock. More than the stretch may arrive.
fn read(info: &MediaInfo, key: f64, to: f64) -> Vec<OsString> {
    let mut a = os(&["-copyts"]);
    if key > 0.0 {
        // a hair past it, so seeking can't round down to the one before
        a.extend(os(&["-ss", &info.seek(key + GAP)]));
    }
    if to.is_finite() {
        // and on past the end, for frames that are stored late
        a.extend(os(&["-t", &format!("{:.6}", to - key + 1.0)]));
    }
    a.push("-i".into());
    a.push(info.path.clone().into());
    a
}

/// What the finished file needs, whatever was put in it.
fn output(info: &MediaInfo, target: &Path) -> Vec<OsString> {
    let ext = ext_of(target);
    let mut a = Vec::new();
    if MP4_LIKE.contains(&ext.as_str()) {
        // Apple only plays HEVC under this label
        if info.video.as_ref().is_some_and(|v| v.codec == "hevc") && ext != ".m4a" {
            a.extend(os(&["-tag:v", "hvc1"]));
        }
        a.extend(os(&["-movflags", "+faststart"]));
    }
    if let Some(format) = muxer(&ext) {
        a.extend(os(&["-f", format]));
    }
    a.extend(os(&REPORT));
    a.push(target.into());
    a
}

/// The names of audio tracks. mp4 calls them "name" when read and "title" when written, so they don't come over alone.
fn names(tracks: &[Audio]) -> Vec<OsString> {
    let named = tracks.iter().enumerate().filter(|(_, t)| !t.title.is_empty());
    named.flat_map(|(i, t)| [format!("-metadata:s:a:{i}"), format!("title={}", t.title)]).map(OsString::from).collect()
}

/// What a copy keeps of its source.
pub(crate) enum Keep<'a> {
    /// every track the format holds
    Everything,
    /// no picture
    AllSound,
    /// the picture and what is heard with it
    Heard(&'a Sound),
}

/// A lossless copy of a stretch, in one run of ffmpeg.
fn copy_arguments(info: &MediaInfo, target: &Path, plan: &Plan, keep: &Keep) -> Vec<OsString> {
    let clock = |t: f64| t + info.start;
    let copied_to = plan.copy.map_or(plan.end, |(_, to)| to);
    let picture = only(clock(plan.start), clock(copied_to));
    // AAC begins with a little silence before the first moment, which decoders need
    let sound = only(if plan.start > 0.0 { clock(plan.start) } else { f64::NEG_INFINITY }, clock(plan.end));
    let mut a = os(&QUIET);
    if !info.tells_times() {
        a.extend(os(&["-fflags", "+genpts"]));
    }
    a.extend(read(info, plan.start, copied_to));
    // V, not v: a cover isn't a picture track
    let every_track = |a: &mut Vec<OsString>| {
        // one that is encoded ends by itself
        let copied = info.audio.iter().enumerate().filter(|(_, t)| t.as_recorded());
        a.extend(copied.flat_map(|(i, _)| [format!("-bsf:a:{i}"), sound.clone()]).map(OsString::from));
        a.extend(sound::louder(info, &ext_of(target), (clock(plan.start), clock(plan.end))).into_iter().map(OsString::from));
    };
    match keep {
        Keep::Everything => {
            a.extend(os(&["-map", "0:V?", "-map", "0:a?", "-c", "copy", "-bsf:v", &picture]));
            every_track(&mut a);
            if keeps_subtitles(&ext_of(target)) {
                a.extend(os(&["-map", "0:s?", "-bsf:s", &sound]));
            }
        }
        Keep::AllSound => {
            a.extend(os(&["-map", "0:a", "-c", "copy"]));
            every_track(&mut a);
        }
        Keep::Heard(heard) => {
            a.extend(os(&["-map", "0:V:0", "-c:v", "copy", "-bsf:v", &picture]));
            a.extend(heard.arguments(0, (clock(plan.start), clock(plan.end)), "aac"));
            if matches!(heard, Sound::Copy { .. }) {
                a.extend(os(&["-bsf:a", &sound]));
            }
        }
    }
    a.extend(os(&["-map_metadata", "0", "-ignore_unknown", "-output_ts_offset", &format!("{:.6}", -clock(plan.start))]));
    if plan.start > 0.0 || plan.end.is_finite() {
        // they would keep the times they had, and make an mp4 say that it is as long as the film was
        a.extend(os(&["-map_chapters", "-1"]));
    }
    if !matches!(keep, Keep::Heard(_)) {
        a.extend(names(&info.audio));
    }
    a.extend(output(info, target));
    a
}

/// The encoder that continues this codec, or H.264 for an old one. The parts are a second or two long, so they are kept
/// near transparent and quick instead of matching the source's bitrate. Without B-frames, so stored order is shown order,
/// and without what weighs several frames against each other: it takes from the first ones, which are what was marked.
fn encoder(video: &Video) -> Vec<OsString> {
    let mut a = os(match video.codec.as_str() {
        "hevc" => &["-c:v", "libx265", "-preset", "superfast", "-crf", "14", "-x265-params", "log-level=error:bframes=0:cutree=0"],
        "av1" => &["-c:v", "libsvtav1", "-preset", "9", "-crf", "18", "-svtav1-params", "enable-tf=0"],
        _ => &["-c:v", "libx264", "-preset", "veryfast", "-crf", "14", "-bf", "0", "-mbtree", "0"],
    });
    if !video.pix_fmt.is_empty() {
        a.extend(os(&["-pix_fmt", &video.pix_fmt]));
    }
    a.extend(video.colour.flags().iter().map(OsString::from));
    a
}

/// Encode `from..to` of the picture as it is stored, not turned upright: it has to match what is copied. `key` is the
/// keyframe shown at or before it. Seeking to `from` itself could land on the next keyframe, when that one is stored
/// before frames that are shown before it.
fn encode_arguments(info: &MediaInfo, video: &Video, target: &Path, key: f64, (from, to): (f64, f64), filter: &str) -> Vec<OsString> {
    let clock = |t: f64| t + info.start - GAP;
    let end = if to.is_finite() { format!(":end={:.6}", clock(to)) } else { String::new() };
    let mut a = os(&QUIET);
    // What isn't wanted is taken out below. ffmpeg's own way would drop the keyframe itself, and it counts a length from
    // wherever seeking landed, so the end isn't told here either
    a.extend(os(&["-noautorotate", "-noaccurate_seek"]));
    a.extend(read(info, key, f64::INFINITY));
    a.extend(os(&["-map", "0:v:0", "-map_metadata", "-1", "-map_chapters", "-1", "-vf", &format!("trim=start={:.6}{end}", clock(from))]));
    a.extend(encoder(video));
    a.extend(os(&["-enc_time_base", "demux", "-fps_mode", "passthrough", "-bsf:v", filter]));
    a.extend(part(video, target));
    a
}

/// Parts are mp4 with the source's own clock, which keeps every frame's time to the tick.
fn part(video: &Video, target: &Path) -> Vec<OsString> {
    let mut a = os(&["-video_track_timescale", &video.timescale.to_string(), "-f", "mp4"]);
    if video.codec == "hevc" {
        // under the usual label the settings in front of the keyframes would be taken out again
        a.extend(os(&["-tag:v", "hev1"]));
    }
    a.extend(os(&REPORT));
    a.push(target.into());
    a
}

fn copy_part_arguments(info: &MediaInfo, video: &Video, target: &Path, (from, to): (f64, f64)) -> Vec<OsString> {
    let clock = |t: f64| t + info.start;
    let mut a = os(&QUIET);
    a.extend(read(info, from, to));
    // the decoder's settings go in front of every keyframe, since the ones in the header will be the encoded part's
    let settings = match video.codec.as_str() {
        "h264" => "h264_mp4toannexb,",
        "hevc" => "hevc_mp4toannexb,",
        _ => "",
    };
    a.extend(os(&["-map", "0:v:0", "-c", "copy", "-map_metadata", "-1", "-map_chapters", "-1", "-bsf:v", &format!("{settings}{}", only(clock(from), clock(to)))]));
    a.extend(part(video, target));
    a
}

/// One line per part for ffmpeg's concat reader. With its length given, the next part starts on the right tick.
fn concat_list(parts: &[(&Path, f64)]) -> String {
    let mut list = String::from("ffconcat version 1.0\n");
    for (path, length) in parts {
        let path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
        // a ' ends the quoted text
        list += &format!("file '{}'\n", path.to_string_lossy().replace('\'', "'\\''"));
        if length.is_finite() {
            list += &format!("duration {length:.6}\n");
        }
    }
    list
}

/// Put the parts together and add everything else from the source.
fn join_arguments(info: &MediaInfo, video: &Video, target: &Path, list: &Path, plan: &Plan) -> Vec<OsString> {
    let mut a = os(&QUIET);
    if video.rotation != 0 {
        // the parts say which way is up, but not every ffmpeg reads that through a list
        a.extend(os(&["-display_rotation:v:0", &video.rotation.to_string()]));
    }
    a.extend(os(&["-f", "concat", "-safe", "0", "-i"]));
    a.push(list.into());
    if plan.start > 0.0 {
        a.extend(os(&["-ss", &info.seek(plan.start)]));
    } else {
        a.extend(info.whole().into_iter().map(OsString::from));
    }
    if plan.end.is_finite() {
        a.extend(os(&["-t", &format!("{:.6}", plan.end - plan.start)]));
    }
    a.push("-i".into());
    a.push(info.path.clone().into());
    a.extend(os(&["-map", "0:v:0", "-map", "1:a?"]));
    if keeps_subtitles(&ext_of(target)) {
        a.extend(os(&["-map", "1:s?"]));
    }
    // -copypriorss 0: seeking lands on the video keyframe before the start, so drop the sound from there, or it runs
    // ahead of the picture
    a.extend(os(&["-c", "copy", "-copypriorss", "0", "-map_metadata", "1", "-map_chapters", "-1"]));
    a.extend(sound::louder(info, &ext_of(target), (0.0, plan.end - plan.start)).into_iter().map(OsString::from));
    if video.fps > 0.0 {
        // only a label here; else the first part's goes in, which for a single frame is a guess
        a.extend(os(&["-r:v", &video.rate]));
    }
    a.extend(names(&info.audio));
    a.extend(output(info, target));
    a
}

/// Copy a stretch that begins on a keyframe, or the whole file, into an mp4 with only what is heard.
pub(crate) fn copy_heard(tools: &Tools, info: &MediaInfo, target: &Path, stretch: Option<Stretch>, sound: &Sound, cancel: &Canceller, on_fraction: &mut dyn FnMut(f64)) -> Result<(), String> {
    let (start, end) = stretch.map_or((0.0, f64::INFINITY), |s| (s.start, s.end));
    let copied_to = if end.is_finite() { split_after(&frames_around(tools, info, end, end)?, end) } else { end };
    let plan = Plan { start, copy: Some((start, copied_to)), end, lead: 0.0 };
    run_job(command(tools.ffmpeg()?).args(copy_arguments(info, target, &plan, &Keep::Heard(sound))), end.min(info.duration) - start, cancel, on_fraction)?;
    if end.is_finite() {
        mp4::end_picture_at(target, end - start).map_err(|e| explain_io(&e))?;
    }
    Ok(())
}

/// Copies `start..end` of the source into the target, re-encoding only what an exact start needs. Blocks until done.
/// Returns the file written, which differs from the target when that existed and `overwrite` is off.
/// The error is a few words for the screen, "Cancelled" when cancelled; nothing is left behind then.
pub fn cut(tools: &Tools, options: &CutOptions, cancel: &Canceller, on_fraction: impl FnMut(f64)) -> Result<PathBuf, String> {
    cut_probed(tools, options, cancel, on_fraction).map(|written| written.path)
}

/// The same, with what is in the file written.
pub fn cut_probed(tools: &Tools, options: &CutOptions, cancel: &Canceller, mut on_fraction: impl FnMut(f64)) -> Result<MediaInfo, String> {
    let ffmpeg = tools.ffmpeg()?;
    if options.end - options.start < SHORTEST {
        return Err("Selection Too Short".into());
    }
    if same_path(&options.target, &options.source) {
        return Err("Same Name As The Source".into());
    }
    let target = if options.overwrite { options.target.clone() } else { unique_path(options.target.clone()) };
    if let Some(dir) = target.parent().filter(|d| !d.as_os_str().is_empty()) {
        fs::create_dir_all(dir).map_err(|e| explain_io(&e))?;
        sweep(dir);
    }
    let info = probe(tools, &options.source)?.at_levels(&options.levels);
    info.known_length()?;
    let only_sound = options.audio_only || info.video.is_none();
    if only_sound && info.audio.is_empty() {
        return Err("No Sound In This File".into());
    }
    let work = Work::on(&target, Kind::Cut);
    let hides_frames = MP4_LIKE.contains(&ext_of(&target).as_str());

    let plan = if only_sound {
        let plan = Plan { start: options.start, copy: None, end: options.end, lead: 0.0 };
        run_job(command(ffmpeg).args(copy_arguments(&info, &work, &plan, &Keep::AllSound)), options.end - options.start, cancel, &mut on_fraction)?;
        plan
    } else {
        let known = options.keyframes.clone().filter(|k| !k.times.is_empty());
        let near = || keyframes_near(tools, &info, options.start, options.end);
        let kf = known.map_or_else(near, Ok).map_err(|why| if why == NO_FRAME { DAMAGED.into() } else { why })?;
        // Copied out of an AVI that doesn't tell when its frames are shown, they would play in the order they are stored in
        let exact = if info.tells_times() || ext_of(&target) == ".avi" { options.exact && kf.exact_possible() } else { true };
        let next_key = kf.next(options.start).unwrap_or(options.end).min(options.end);
        // both at once: somebody is waiting
        let (around_start, around_end) = thread::scope(|s| {
            let start = exact.then(|| s.spawn(|| frames_around(tools, &info, kf.lossless_start(options.start), next_key)));
            let end = frames_around(tools, &info, kf.lossless_start(options.end), options.end);
            (start.map(|start| start.join().expect("reading never panics")), end)
        });
        let exact = match (&info.video, around_start, &around_end) {
            (Some(video), Some(around_start), Ok(around_end)) => {
                exact_plan(&kf, options, &around_start?, around_end, hides_frames).filter(Plan::needs_encoding).map(|plan| (video, plan))
            }
            _ => None,
        };
        let plan = match exact {
            Some((video, plan)) => join(ffmpeg, &info, video, &kf, plan, &work, cancel, &mut on_fraction)?,
            // asked for, or the mark is on a keyframe already
            None => {
                let plan = plain_plan(&kf, options, around_end.as_ref().ok());
                let length = plan.end.min(info.duration.max(options.end)) - plan.start;
                run_job(command(ffmpeg).args(copy_arguments(&info, &work, &plan, &Keep::Everything)), length, cancel, &mut on_fraction)?;
                plan
            }
        };
        if hides_frames && plan.end.is_finite() {
            mp4::end_picture_at(&work, plan.end - plan.start).map_err(|e| explain_io(&e))?;
        }
        plan
    };
    if cancel.is_cancelled() {
        return Err(CANCELLED.into());
    }
    let source = if only_sound { MediaInfo { video: None, ..info } } else { info };
    let promised = source.indexed_length().map(|length| plan.end.min(length) - plan.start);
    // its name may have been taken since
    let target = if options.overwrite { target } else { unique_path(target) };
    accept(tools, work, &target, only_sound, promised)
}

/// The exact cut: encode what can't be copied, and join. Returns the plan that was carried out.
fn join(ffmpeg: &Path, info: &MediaInfo, video: &Video, kf: &Keyframes, mut plan: Plan, work: &Work, cancel: &Canceller, on_fraction: &mut dyn FnMut(f64)) -> Result<Plan, String> {
    let [head, copied, tail, list] = ["-head.mp4", "-copy.mp4", "-tail.mp4", "-list.txt"].map(|p| work.part(p));
    let end = plan.end.min(info.duration.max(plan.start));
    if let Some((from, to)) = plan.copy {
        run_job(command(ffmpeg).args(copy_part_arguments(info, video, &copied, (from, to))), to.min(end) - from, cancel, &mut |f| on_fraction(f * 0.1))?;
        // a seam needs a keyframe that starts afresh; without one all is encoded
        if from > plan.start + GAP && !mp4::start_afresh(&copied, &video.codec).map_err(|e| explain_io(&e))? {
            plan.copy = None;
        }
    }
    let (from, to) = plan.copy.unwrap_or((plan.end, plan.end));
    // Decoding times must keep rising across the first seam, and the copied part begins to decode before it is shown
    let lead = format!("setts=dts=DTS-{:.6}/TB", plan.lead);
    let pieces = [(&head, plan.start, from, Some(lead.as_str())), (&copied, from, to, None), (&tail, to, plan.end, Some("dump_extra"))];
    let pieces: Vec<_> = pieces.into_iter().filter(|(_, from, to, _)| to - from > GAP).collect();
    let encoded: f64 = pieces.iter().filter(|p| p.3.is_some()).map(|(_, from, to, _)| to.min(end) - from).sum();
    let mut spent = 0.0;
    for (target, from, to, filter) in &pieces {
        let Some(filter) = filter else { continue };
        let seconds = to.min(end) - from;
        let arguments = encode_arguments(info, video, target, kf.lossless_start(*from), (*from, *to), filter);
        run_job(command(ffmpeg).args(arguments), seconds, cancel, &mut |f| on_fraction(0.1 + 0.8 * (spent + seconds * f) / encoded))?;
        spent += seconds;
    }
    let parts: Vec<(&Path, f64)> = pieces.iter().map(|(path, from, to, _)| (&***path, to - from)).collect();
    fs::write(&*list, concat_list(&parts)).map_err(|e| explain_io(&e))?;
    run_job(command(ffmpeg).args(join_arguments(info, video, work, &list, &plan)), end - plan.start, cancel, &mut |f| on_fraction(0.9 + 0.1 * f))?;
    Ok(plan)
}
