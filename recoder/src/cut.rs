//! Lossless trimming: copy a stretch of a file without re-encoding it, the way LosslessCut does.
//! A plain cut snaps to the keyframe at or before the start, so nothing is decoded and the quality is untouched.
//! An exact cut ("smart cut") re-encodes only the stretch from the start to the next keyframe and copies the rest.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::convert::{file_size, run_encode, same_path, unique_path, Canceller};
use crate::ffmpeg::{first_real_error, probe_source, run, Tools};
use crate::ext_of;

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
            Container::Same => format!("Same as source ({})", Self::Same.extension(source).trim_start_matches('.')),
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
                if ext.is_empty() { ".mp4".into() } else { ext }
            }
            Container::Mp4 => ".mp4".into(),
            Container::Mkv => ".mkv".into(),
            Container::Mov => ".mov".into(),
        }
    }
}

const MP4_LIKE: [&str; 4] = [".mp4", ".mov", ".m4v", ".m4a"];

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

/// Subtitles are only carried into Matroska: MP4 and MOV would need them converted, which is no longer lossless.
fn keeps_subtitles(ext: &str) -> bool {
    ext == ".mkv"
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tracks {
    pub video: usize,
    pub audio: usize,
    pub subtitle: usize,
    pub other: usize,
}

impl Tracks {
    pub fn total(&self) -> usize {
        self.video + self.audio + self.subtitle + self.other
    }

    /// How many tracks end up in a file with this extension.
    pub fn kept(&self, ext: &str) -> usize {
        self.video + self.audio + if keeps_subtitles(ext) { self.subtitle } else { 0 }
    }
}

fn parse_tracks(text: &str) -> Tracks {
    let mut tracks = Tracks::default();
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        match line.trim_end_matches(',') {
            "video" => tracks.video += 1,
            "audio" => tracks.audio += 1,
            "subtitle" => tracks.subtitle += 1,
            _ => tracks.other += 1,
        }
    }
    tracks
}

/// The tracks in a file, by kind.
pub fn count_tracks(tools: &Tools, path: &Path) -> Tracks {
    let Some(ffprobe) = &tools.ffprobe else { return Tracks::default() };
    let args: Vec<OsString> =
        ["-v", "error", "-show_entries", "stream=codec_type", "-of", "csv=p=0"].map(OsString::from).into_iter().chain([path.into()]).collect();
    match run(ffprobe, &args, Duration::from_secs(30)) {
        Ok(ran) => parse_tracks(&ran.stdout),
        Err(_) => Tracks::default(),
    }
}

/// The file type that holds a copy of this audio as it is: m4a for AAC, mp3 for MP3 and so on.
/// Formats that take one track only become mka when there are several.
pub fn audio_extension(codec: &str, tracks: usize) -> &'static str {
    let single = match codec {
        "aac" | "alac" => return ".m4a",
        "mp3" => ".mp3",
        "opus" => ".opus",
        "vorbis" => ".ogg",
        "flac" => ".flac",
        c if c.starts_with("pcm_") => ".wav",
        _ => return ".mka",
    };
    if tracks > 1 { ".mka" } else { single }
}

/// The codec of the file's first audio track, e.g. "aac"; empty when it has none.
pub fn audio_codec(tools: &Tools, path: &Path) -> String {
    probe_source(tools, path).audio_codec
}

/// e.g. "00.00.09.853", the time format LosslessCut puts in file names.
pub fn timestamp(seconds: f64) -> String {
    let ms = (seconds.max(0.0) * 1000.0).round() as u64;
    format!("{:02}.{:02}.{:02}.{:03}", ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60, ms % 1000)
}

/// LosslessCut's default name for a cut: "clip-00.00.09.853-00.00.15.900.mp4".
pub fn cut_file_name(source: &Path, start: f64, end: f64, ext: &str) -> String {
    let stem = source.file_stem().unwrap_or_default().to_string_lossy();
    format!("{stem}-{}-{}{ext}", timestamp(start), timestamp(end))
}

/// Half a millisecond's slack when comparing times, well under a frame.
const EPS: f64 = 0.0005;

/// Where the keyframes of the first video track are, counted from the start of the file as players count.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Keyframes {
    pub times: Vec<f64>,
    pub codec: String,
}

impl Keyframes {
    /// Smart cut re-encodes the head with the same codec, which is only done for H.264 and H.265.
    pub fn exact_possible(&self) -> bool {
        matches!(self.codec.as_str(), "h264" | "hevc") && !self.times.is_empty()
    }

    /// Where a plain lossless cut from `start` really begins: the keyframe at or before it.
    pub fn lossless_start(&self, start: f64) -> f64 {
        self.times.iter().rev().find(|&&k| k <= start + EPS).copied().unwrap_or(0.0)
    }

    /// The first keyframe at or after `start`.
    fn next(&self, start: f64) -> Option<f64> {
        self.times.iter().find(|&&k| k >= start - EPS).copied()
    }
}

/// ffprobe's csv: "packet,2.000000,K__" for each video packet, plus "stream,h264" and "format,0.000000".
fn parse_keyframes(text: &str) -> Keyframes {
    let mut start_time = 0.0;
    let mut kf = Keyframes::default();
    for line in text.lines() {
        let mut parts = line.trim().split(',');
        match (parts.next(), parts.next(), parts.next()) {
            (Some("packet"), Some(t), Some(flags)) if flags.starts_with('K') => kf.times.extend(t.parse::<f64>().ok()),
            (Some("stream"), Some(codec), _) => kf.codec = codec.to_string(),
            (Some("format"), Some(t), _) => start_time = t.parse().unwrap_or(0.0),
            _ => {}
        }
    }
    kf.times.iter_mut().for_each(|t| *t -= start_time);
    kf.times.sort_by(f64::total_cmp);
    kf.times.dedup_by(|a, b| (*a - *b).abs() < EPS);
    kf
}

/// Reads the keyframe positions without decoding anything; a few seconds even for an hour of video.
pub fn keyframes(tools: &Tools, path: &Path) -> Keyframes {
    let Some(ffprobe) = &tools.ffprobe else { return Keyframes::default() };
    let args: Vec<OsString> = ["-v", "error", "-select_streams", "v:0", "-show_entries", "format=start_time:stream=codec_name:packet=pts_time,flags", "-of", "csv"]
        .map(OsString::from)
        .into_iter()
        .chain([path.into()])
        .collect();
    match run(ffprobe, &args, Duration::from_secs(120)) {
        Ok(ran) => parse_keyframes(&ran.stdout),
        Err(_) => Keyframes::default(),
    }
}

#[derive(Clone, Debug)]
pub struct CutOptions {
    pub source: PathBuf,
    pub target: PathBuf,
    pub start: f64,
    pub end: f64,
    /// replace a file that already has the target name; otherwise the new file gets " (2)" added
    pub overwrite: bool,
    /// start on the very frame asked for, re-encoding up to the next keyframe; otherwise start at the keyframe before
    pub exact: bool,
    /// copy only the sound, into an audio file (see `audio_extension`)
    pub audio_only: bool,
}

fn cut_arguments(source: &Path, target: &Path, start: f64, end: f64, audio_only: bool) -> Vec<OsString> {
    let ext = ext_of(target);
    let mut a: Vec<OsString> = Vec::new();
    let mut push = |items: &[&str]| a.extend(items.iter().map(OsString::from));
    push(&["-hide_banner", "-nostdin", "-y"]);
    if start > 0.0 {
        push(&["-ss", &format!("{start:.3}")]);
    }
    push(&["-i"]);
    a.push(source.into());
    let mut push = |items: &[&str]| a.extend(items.iter().map(OsString::from));
    push(&["-t", &format!("{:.3}", (end - start).max(0.0))]);
    if audio_only {
        // -copypriorss 0: never start before the marker, even if seeking lands on an earlier video keyframe
        push(&["-avoid_negative_ts", "make_zero", "-map", "0:a", "-vn", "-sn", "-dn", "-copypriorss", "0"]);
    } else {
        push(&["-avoid_negative_ts", "make_zero", "-map", "0:v?", "-map", "0:a?"]);
        if keeps_subtitles(&ext) {
            push(&["-map", "0:s?"]);
        }
    }
    push(&["-c", "copy", "-map_metadata", "0"]);
    if MP4_LIKE.contains(&ext.as_str()) {
        push(&["-movflags", "+faststart"]);
    }
    push(&["-ignore_unknown"]);
    if let Some(format) = muxer(&ext) {
        push(&["-f", format]);
    }
    push(&["-progress", "pipe:1", "-nostats"]);
    a.push(target.into());
    a
}

/// Quote a path for ffmpeg's concat list, where a ' ends the quoted text.
fn concat_line(path: &Path) -> String {
    format!("file '{}'\n", path.to_string_lossy().replace('\'', "'\\''"))
}

/// The smart cut's three ffmpeg runs: re-encode `start..key`, copy `key..end`, then join them and add the audio.
/// `key` is None when no keyframe falls inside the stretch, and the whole of it is re-encoded.
fn smart_arguments(source: &Path, target: &Path, temp: [&Path; 3], start: f64, end: f64, key: Option<f64>, info: &crate::ffmpeg::SourceInfo) -> Vec<Vec<OsString>> {
    let [head, rest, list] = temp;
    let os = |items: &[&str]| items.iter().map(OsString::from).collect::<Vec<_>>();
    let head_end = key.unwrap_or(end);
    let mut encode = os(&["-hide_banner", "-nostdin", "-y", "-ss", &format!("{start:.3}"), "-i"]);
    encode.push(source.into());
    // shortcut: the head is a second or two, so the processor encodes it at near-transparent quality rather than matching the source's bitrate
    let video: &[&str] = if info.video_codec == "hevc" {
        &["-c:v", "libx265", "-crf", "16", "-preset", "fast", "-x265-params", "log-level=error"]
    } else {
        &["-c:v", "libx264", "-crf", "15", "-preset", "fast"]
    };
    // stop just short of the keyframe, which the copied part starts with
    encode.extend(os(&["-t", &format!("{:.4}", head_end - start - EPS), "-map", "0:v:0", "-an", "-sn", "-dn"]));
    encode.extend(os(video));
    if !info.pix_fmt.is_empty() {
        encode.extend(os(&["-pix_fmt", &info.pix_fmt]));
    }
    for (flag, value) in &info.colour {
        encode.extend(os(&[flag, value]));
    }
    encode.extend(os(&["-fps_mode", "passthrough", "-f", "mpegts", "-progress", "pipe:1", "-nostats"]));
    encode.push(head.into());

    let mut steps = vec![encode];
    if let Some(key) = key {
        // a hair past the keyframe, so seeking can't round down to the one before
        let mut copy = os(&["-hide_banner", "-nostdin", "-y", "-ss", &format!("{:.4}", key + EPS), "-i"]);
        copy.push(source.into());
        copy.extend(os(&["-t", &format!("{:.3}", end - key), "-map", "0:v:0", "-an", "-sn", "-dn", "-c", "copy", "-f", "mpegts", "-progress", "pipe:1", "-nostats"]));
        copy.push(rest.into());
        steps.push(copy);
    }

    let ext = ext_of(target);
    let mut join = os(&["-hide_banner", "-nostdin", "-y", "-f", "concat", "-safe", "0", "-i"]);
    join.push(list.into());
    join.extend(os(&["-ss", &format!("{start:.3}"), "-t", &format!("{:.3}", end - start), "-i"]));
    join.push(source.into());
    // shortcut: subtitles are left out of exact cuts; they'd need cutting at the same frame, add them if anyone misses them
    // -copypriorss 0: seeking lands on the video keyframe before the start, so drop the audio from there, or it runs ahead of the picture
    join.extend(os(&["-map", "0:v", "-map", "1:a?", "-c", "copy", "-copypriorss", "0", "-map_metadata", "1", "-t", &format!("{:.3}", end - start), "-avoid_negative_ts", "make_zero"]));
    if MP4_LIKE.contains(&ext.as_str()) {
        join.extend(os(&["-movflags", "+faststart"]));
    }
    if let Some(format) = muxer(&ext) {
        join.extend(os(&["-f", format]));
    }
    join.extend(os(&["-progress", "pipe:1", "-nostats"]));
    join.push(target.into());
    steps.push(join);
    steps
}

/// One ffmpeg run that must leave a non-empty `out`. Progress is reported as `from..to` of the whole job.
fn step(ffmpeg: &Path, args: &[OsString], seconds: f64, out: &Path, cancel: &Canceller, on_fraction: &mut dyn FnMut(f64), (from, to): (f64, f64)) -> Result<(), String> {
    let (code, tail) = run_encode(ffmpeg, args, seconds, cancel, &mut |f| on_fraction(from + (to - from) * f));
    if cancel.is_cancelled() {
        return Err("Cancelled".into());
    }
    if code != 0 || file_size(out) == 0 {
        let mut reason = first_real_error(&tail.join("\n"));
        if reason.is_empty() {
            reason = format!("ffmpeg exited with code {code}");
        }
        return Err(reason.chars().take(200).collect());
    }
    Ok(())
}

/// Copies `start..end` of the source into the target without re-encoding. Blocks until done.
/// Returns the file written, which differs from the target when that existed and `overwrite` is off.
/// When cancelled the partial file is removed and the error is "Cancelled".
pub fn cut(tools: &Tools, options: &CutOptions, cancel: &Canceller, mut on_fraction: impl FnMut(f64)) -> Result<PathBuf, String> {
    let Some(ffmpeg) = &tools.ffmpeg else { return Err("ffmpeg was not found".into()) };
    let length = options.end - options.start;
    if length < 0.05 {
        return Err("Selection too short".into());
    }
    if same_path(&options.target, &options.source) {
        return Err("Output would replace the source. Choose another name or folder".into());
    }
    let final_path = if options.overwrite { options.target.clone() } else { unique_path(options.target.clone()) };
    if let Some(dir) = final_path.parent().filter(|d| !d.as_os_str().is_empty()) {
        fs::create_dir_all(dir).map_err(|e| format!("cannot write there: {e}"))?;
    }
    let ext = ext_of(&final_path);
    let stem = final_path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    let working = final_path.with_file_name(format!(".{stem}.cut-temp{ext}"));

    let kf = if options.exact && !options.audio_only { keyframes(tools, &options.source) } else { Keyframes::default() };
    let done = if kf.exact_possible() && kf.lossless_start(options.start) < options.start - EPS {
        let key = kf.next(options.start).filter(|k| *k < options.end - EPS);
        let temp = |part: &str| working.with_file_name(format!(".{stem}.cut-temp-{part}"));
        let (head, rest, list) = (temp("head.ts"), temp("rest.ts"), temp("list.txt"));
        let mut lines = concat_line(&std::path::absolute(&head).unwrap_or(head.clone()));
        if key.is_some() {
            lines += &concat_line(&std::path::absolute(&rest).unwrap_or(rest.clone()));
        }
        let info = probe_source(tools, &options.source);
        let steps = smart_arguments(&options.source, &working, [&head, &rest, &list], options.start, options.end, key, &info);
        let head_seconds = key.unwrap_or(options.end) - options.start;
        // the head is encoded, so it takes far longer per second than copying: weigh it ten times
        let head_share = (head_seconds * 10.0 / (head_seconds * 10.0 + length)).clamp(0.1, 0.9);
        let done = fs::write(&list, lines)
            .map_err(|e| format!("cannot write there: {e}"))
            .and_then(|_| step(ffmpeg, &steps[0], head_seconds, &head, cancel, &mut on_fraction, (0.0, head_share)))
            .and_then(|_| match key {
                Some(key) => step(ffmpeg, &steps[1], options.end - key, &rest, cancel, &mut on_fraction, (head_share, 0.95)),
                None => Ok(()),
            })
            .and_then(|_| step(ffmpeg, steps.last().unwrap(), length, &working, cancel, &mut on_fraction, (0.95, 1.0)));
        for temp in [&head, &rest, &list] {
            let _ = fs::remove_file(temp);
        }
        done
    } else {
        let args = cut_arguments(&options.source, &working, options.start, options.end, options.audio_only);
        step(ffmpeg, &args, length, &working, cancel, &mut on_fraction, (0.0, 1.0))
    };
    if let Err(e) = done {
        let _ = fs::remove_file(&working);
        return Err(e);
    }
    if let Err(e) = fs::rename(&working, &final_path) {
        let _ = fs::remove_file(&working);
        return Err(format!("could not save the file: {e}"));
    }
    Ok(final_path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args_string(args: &[OsString]) -> String {
        args.iter().map(|a| a.to_string_lossy()).collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn names_like_losslesscut() {
        assert_eq!(timestamp(9.853), "00.00.09.853");
        assert_eq!(timestamp(3723.5), "01.02.03.500");
        assert_eq!(timestamp(-1.0), "00.00.00.000");
        let name = cut_file_name(Path::new("C:/v/Replay 2026-12-20 02-55-37.mp4"), 9.853, 15.9, ".mp4");
        assert_eq!(name, "Replay 2026-12-20 02-55-37-00.00.09.853-00.00.15.900.mp4");
    }

    #[test]
    fn cut_copies_from_the_start_point() {
        let s = args_string(&cut_arguments(Path::new("in.mp4"), Path::new("out.mp4"), 9.853, 15.9, false));
        assert!(s.starts_with("-hide_banner -nostdin -y -ss 9.853 -i in.mp4 -t 6.047 -avoid_negative_ts make_zero"));
        assert!(s.contains("-map 0:v? -map 0:a? -c copy -map_metadata 0 -movflags +faststart -ignore_unknown -f mp4"));
        assert!(!s.contains("0:s?"));
        assert!(s.ends_with("-progress pipe:1 -nostats out.mp4"));
    }

    #[test]
    fn matroska_keeps_subtitles_and_no_seek_at_zero() {
        let s = args_string(&cut_arguments(Path::new("in.mkv"), Path::new("out.mkv"), 0.0, 5.0, false));
        assert!(!s.contains("-ss"));
        assert!(s.contains("-map 0:s?"));
        assert!(s.contains("-f matroska"));
        assert!(!s.contains("faststart"));
    }

    #[test]
    fn reads_keyframes() {
        let kf = parse_keyframes("packet,1.533,K__\npacket,1.566,___\npacket,3.533,K_\nstream,h264\nformat,1.533000\n");
        assert_eq!(kf.times, vec![0.0, 2.0]);
        assert!(kf.exact_possible());
        assert_eq!(kf.lossless_start(1.9), 0.0);
        assert_eq!(kf.lossless_start(2.0), 2.0);
        assert_eq!(kf.next(0.5), Some(2.0));
        assert!(!parse_keyframes("stream,vp9\npacket,0,K_\n").exact_possible());
    }

    #[test]
    fn smart_cut_encodes_the_head_and_copies_the_rest() {
        let info = crate::ffmpeg::SourceInfo { video_codec: "h264".into(), pix_fmt: "yuv420p".into(), ..Default::default() };
        let (head, rest, list) = (Path::new("h.ts"), Path::new("r.ts"), Path::new("l.txt"));
        let steps = smart_arguments(Path::new("in.mp4"), Path::new("out.mp4"), [head, rest, list], 3.0, 6.0, Some(4.0), &info);
        let [encode, copy, join] = &steps[..] else { panic!("three steps") };
        let encode = args_string(encode);
        assert!(encode.contains("-ss 3.000 -i in.mp4 -t 0.9995 -map 0:v:0 -an"), "{encode}");
        assert!(encode.contains("-c:v libx264") && encode.contains("-pix_fmt yuv420p") && encode.ends_with("h.ts"));
        assert!(args_string(copy).contains("-ss 4.0005 -i in.mp4 -t 2.000 -map 0:v:0 -an -sn -dn -c copy"));
        let join = args_string(join);
        assert!(join.contains("-f concat -safe 0 -i l.txt -ss 3.000 -t 3.000 -i in.mp4 -map 0:v -map 1:a? -c copy -copypriorss 0"), "{join}");
        assert!(join.ends_with("out.mp4"));
        // no keyframe inside: one encode of the whole stretch, then the join
        assert_eq!(smart_arguments(Path::new("in.mp4"), Path::new("out.mp4"), [head, rest, list], 3.0, 3.5, None, &info).len(), 2);
        assert_eq!(concat_line(Path::new("C:/it's.ts")), "file 'C:/it'\\''s.ts'\n");
    }

    #[test]
    fn audio_only_copies_just_the_sound() {
        let s = args_string(&cut_arguments(Path::new("in.mp4"), Path::new("out.m4a"), 2.0, 5.0, true));
        assert!(s.contains("-map 0:a -vn -sn -dn -copypriorss 0 -c copy"), "{s}");
        assert!(!s.contains("0:v") && s.contains("faststart"));
        assert_eq!(audio_extension("aac", 2), ".m4a");
        assert_eq!(audio_extension("mp3", 1), ".mp3");
        assert_eq!(audio_extension("mp3", 2), ".mka");
        assert_eq!(audio_extension("pcm_s16le", 1), ".wav");
        assert_eq!(audio_extension("eac3", 1), ".mka");
    }

    #[test]
    fn counts_tracks() {
        let t = parse_tracks("video\naudio\naudio\nsubtitle\ndata\n");
        assert_eq!(t, Tracks { video: 1, audio: 2, subtitle: 1, other: 1 });
        assert_eq!(t.total(), 5);
        assert_eq!(t.kept(".mp4"), 3);
        assert_eq!(t.kept(".mkv"), 4);
    }

    #[test]
    fn container_extensions() {
        let src = Path::new("a/clip.MOV");
        assert_eq!(Container::Same.extension(src), ".mov");
        assert_eq!(Container::Mkv.extension(src), ".mkv");
        assert_eq!(Container::Same.label(src), "Same as source (mov)");
        assert_eq!(Container::Same.extension(Path::new("noext")), ".mp4");
    }
}
