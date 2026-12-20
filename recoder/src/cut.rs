//! Lossless trimming: copy a stretch of a file without re-encoding it, the way LosslessCut does.
//! The cut snaps to the keyframe at or before the start, so nothing is decoded and the quality is untouched.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::convert::{file_size, run_encode, same_path, unique_path, Canceller};
use crate::ffmpeg::{first_real_error, run, Tools};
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
            Container::Same => format!("Same as input ({})", Self::Same.extension(source).trim_start_matches('.')),
            Container::Mp4 => "mp4 - MP4 (MPEG-4 Part 14)".into(),
            Container::Mkv => "mkv - Matroska".into(),
            Container::Mov => "mov - QuickTime".into(),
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

const MP4_LIKE: [&str; 3] = [".mp4", ".mov", ".m4v"];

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

#[derive(Clone, Debug)]
pub struct CutOptions {
    pub source: PathBuf,
    pub target: PathBuf,
    pub start: f64,
    pub end: f64,
    /// replace a file that already has the target name; otherwise the new file gets " (2)" added
    pub overwrite: bool,
}

fn cut_arguments(source: &Path, target: &Path, start: f64, end: f64) -> Vec<OsString> {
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
    push(&["-avoid_negative_ts", "make_zero", "-map", "0:v?", "-map", "0:a?"]);
    if keeps_subtitles(&ext) {
        push(&["-map", "0:s?"]);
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

/// Copies `start..end` of the source into the target without re-encoding. Blocks until done.
/// Returns the file written, which differs from the target when that existed and `overwrite` is off.
/// When cancelled the partial file is removed and the error is "Cancelled".
pub fn cut(tools: &Tools, options: &CutOptions, cancel: &Canceller, mut on_fraction: impl FnMut(f64)) -> Result<PathBuf, String> {
    let Some(ffmpeg) = &tools.ffmpeg else { return Err("ffmpeg was not found".into()) };
    let length = options.end - options.start;
    if length < 0.05 {
        return Err("The selection is too short".into());
    }
    if same_path(&options.target, &options.source) {
        return Err("That name is the file you're cutting. Pick another name or folder.".into());
    }
    let final_path = if options.overwrite { options.target.clone() } else { unique_path(options.target.clone()) };
    if let Some(dir) = final_path.parent().filter(|d| !d.as_os_str().is_empty()) {
        fs::create_dir_all(dir).map_err(|e| format!("cannot write there: {e}"))?;
    }
    let ext = ext_of(&final_path);
    let stem = final_path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    let working = final_path.with_file_name(format!(".{stem}.cut-temp{ext}"));

    let args = cut_arguments(&options.source, &working, options.start, options.end);
    let (code, tail) = run_encode(ffmpeg, &args, length, cancel, &mut on_fraction);
    if cancel.is_cancelled() {
        let _ = fs::remove_file(&working);
        return Err("Cancelled".into());
    }
    if code != 0 || file_size(&working) == 0 {
        let _ = fs::remove_file(&working);
        let mut reason = first_real_error(&tail.join("\n"));
        if reason.is_empty() {
            reason = format!("ffmpeg exited with code {code}");
        }
        return Err(reason.chars().take(200).collect());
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
        let s = args_string(&cut_arguments(Path::new("in.mp4"), Path::new("out.mp4"), 9.853, 15.9));
        assert!(s.starts_with("-hide_banner -nostdin -y -ss 9.853 -i in.mp4 -t 6.047 -avoid_negative_ts make_zero"));
        assert!(s.contains("-map 0:v? -map 0:a? -c copy -map_metadata 0 -movflags +faststart -ignore_unknown -f mp4"));
        assert!(!s.contains("0:s?"));
        assert!(s.ends_with("-progress pipe:1 -nostats out.mp4"));
    }

    #[test]
    fn matroska_keeps_subtitles_and_no_seek_at_zero() {
        let s = args_string(&cut_arguments(Path::new("in.mkv"), Path::new("out.mkv"), 0.0, 5.0));
        assert!(!s.contains("-ss"));
        assert!(s.contains("-map 0:s?"));
        assert!(s.contains("-f matroska"));
        assert!(!s.contains("faststart"));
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
        assert_eq!(Container::Same.label(src), "Same as input (mov)");
        assert_eq!(Container::Same.extension(Path::new("noext")), ".mp4");
    }
}
