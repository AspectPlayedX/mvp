//! Building the ffmpeg command and converting files one after another.

use std::ffi::OsString;
use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::Duration;

use crate::ffmpeg::{command, first_real_error, probe_source, run, SourceInfo, Tools};
use crate::{ext_of, human_size, pick_encoder, quality_value, Codec, CodecKey};

/// Different encoder families spell 'quality' differently.
fn quality_arguments(encoder: &str, value: i32) -> Vec<String> {
    let v = value.to_string();
    let args: Vec<&str> = if encoder.ends_with("_nvenc") {
        vec!["-rc", "vbr", "-cq", &v, "-b:v", "0", "-preset", "p5"]
    } else if encoder.ends_with("_qsv") {
        vec!["-global_quality", &v, "-preset", "medium"]
    } else if encoder.ends_with("_amf") {
        vec!["-rc", "cqp", "-qp_i", &v, "-qp_p", &v, "-quality", "balanced"]
    } else if encoder.ends_with("_vaapi") {
        vec!["-rc_mode", "CQP", "-qp", &v]
    } else if encoder == "libsvtav1" {
        vec!["-crf", &v, "-preset", "6"]
    } else if encoder == "libvpx-vp9" {
        vec!["-crf", &v, "-deadline", "good", "-cpu-used", "2"]
    } else {
        vec!["-crf", &v, "-preset", "medium"]
    };
    args.into_iter().map(String::from).collect()
}

const MP4_LIKE: [&str; 3] = [".mp4", ".mov", ".m4v"];

/// Copy the audio untouched when the container allows it, else re-encode.
fn audio_arguments(info: &SourceInfo, container: &str) -> &'static [&'static str] {
    let codec = info.audio_codec.as_str();
    if codec.is_empty() {
        &["-an"]
    } else if container == ".webm" {
        if ["opus", "vorbis"].contains(&codec) { &["-c:a", "copy"] } else { &["-c:a", "libopus", "-b:a", "160k"] }
    } else if MP4_LIKE.contains(&container) {
        if ["aac", "mp3", "ac3", "eac3", "alac", "flac"].contains(&codec) {
            &["-c:a", "copy"]
        } else {
            &["-c:a", "aac", "-b:a", "192k"]
        }
    } else {
        &["-c:a", "copy"]
    }
}

/// Keep 10-bit video at 10 bits where the target codec can hold it. Forcing everything to 8-bit would quietly degrade
/// a 10-bit recording, which is exactly what a lot of screen and game capture produces these days.
fn pixel_format(info: &SourceInfo, codec: &Codec, encoder: &str) -> [&'static str; 2] {
    let is_ten_bit = info.pix_fmt.contains("10") || info.pix_fmt.contains("12");
    let supports_ten_bit = matches!(codec.key, CodecKey::H265 | CodecKey::Av1 | CodecKey::Vp9);
    if !(is_ten_bit && supports_ten_bit) || encoder.ends_with("_amf") || encoder.ends_with("_vaapi") {
        ["-pix_fmt", "yuv420p"]
    } else if encoder.ends_with("_nvenc") || encoder.ends_with("_qsv") {
        ["-pix_fmt", "p010le"]
    } else {
        ["-pix_fmt", "yuv420p10le"]
    }
}

/// Keep the original container when it can hold the new codec.
fn output_container(codec: &Codec, source: &Path) -> &'static str {
    if codec.key == CodecKey::Vp9 {
        ".webm"
    } else if ext_of(source) == ".mkv" {
        ".mkv"
    } else {
        codec.container
    }
}

fn build_arguments(
    source: &Path,
    target: &Path,
    info: &SourceInfo,
    codec: &Codec,
    encoder: &str,
    slider: u8,
    hardware: bool,
) -> Vec<OsString> {
    let container = ext_of(target);
    let keeps_subtitles = container == ".mkv";
    let is_mp4_like = MP4_LIKE.contains(&container.as_str());
    let mut a: Vec<OsString> = Vec::new();
    let mut push = |items: &[&str]| a.extend(items.iter().map(OsString::from));
    push(&["-hide_banner", "-nostdin", "-y", "-i"]);
    a.push(source.into());
    let mut push = |items: &[&str]| a.extend(items.iter().map(OsString::from));
    push(&["-map", "0:v:0", "-map", "0:a?"]);
    if keeps_subtitles {
        push(&["-map", "0:s?"]);
    }
    push(&["-c:v", encoder]);
    a.extend(quality_arguments(encoder, quality_value(codec, slider, hardware)).into_iter().map(OsString::from));
    let mut push = |items: &[&str]| a.extend(items.iter().map(OsString::from));
    push(codec.extra);
    push(&pixel_format(info, codec, encoder));
    for (flag, value) in &info.colour {
        push(&[*flag, value.as_str()]);
    }
    if codec.key == CodecKey::H265 && is_mp4_like {
        push(&["-tag:v", "hvc1"]);
    }
    push(audio_arguments(info, &container));
    let subtitles: &[&str] = if keeps_subtitles { &["-c:s", "copy"] } else { &["-sn"] };
    push(subtitles);
    if is_mp4_like {
        push(&["-movflags", "+faststart"]);
    }
    push(&["-progress", "pipe:1", "-nostats"]);
    a.push(target.into());
    a
}

pub(crate) fn same_path(a: &Path, b: &Path) -> bool {
    let abs = |p: &Path| std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf());
    if cfg!(windows) {
        abs(a).to_string_lossy().to_lowercase() == abs(b).to_string_lossy().to_lowercase()
    } else {
        abs(a) == abs(b)
    }
}

/// Never silently overwrite something that is already there.
pub(crate) fn unique_path(path: PathBuf) -> PathBuf {
    if !path.exists() {
        return path;
    }
    let stem = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    let suffix = path.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    let parent = path.parent().unwrap_or(Path::new("")).to_path_buf();
    (2..).map(|n| parent.join(format!("{stem} ({n}){suffix}"))).find(|c| !c.exists()).expect("unbounded")
}

pub(crate) fn file_size(path: &Path) -> u64 {
    fs::metadata(path).map_or(0, |m| m.len())
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Started { index: usize, encoder: String },
    Progress { index: usize, fraction: f64 },
    Finished { index: usize, ok: bool, message: String, result: Option<PathBuf> },
}

#[derive(Clone, Debug)]
pub struct ConvertOptions {
    pub sources: Vec<PathBuf>,
    pub codec: CodecKey,
    /// 0-100
    pub slider: u8,
    pub hardware: bool,
    /// usable encoders, from `probe_hardware`
    pub encoders: Vec<String>,
    pub replace_original: bool,
    /// output folder, or None for the same folder as each original
    pub destination: Option<PathBuf>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Summary {
    pub succeeded: usize,
    pub failed: usize,
    pub cancelled: bool,
}

/// Stops a running `convert` from another thread. The file being written is removed; finished files are kept.
#[derive(Clone, Default)]
pub struct Canceller {
    cancelled: Arc<AtomicBool>,
    child: Arc<Mutex<Option<Child>>>,
}

impl Canceller {
    fn child(&self) -> MutexGuard<'_, Option<Child>> {
        self.child.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        if let Some(child) = self.child().as_mut() {
            let _ = child.kill();
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }
}

const PROGRESS_KEYS: [&str; 11] = [
    "frame=", "fps=", "bitrate=", "total_size=", "out_time=", "out_time_us=", "dup_frames=", "drop_frames=", "speed=",
    "progress=", "stream_",
];

/// Lossy per-line reading: a file name in an odd encoding must not stop us draining the pipe.
fn each_line(reader: impl Read, mut f: impl FnMut(&str)) {
    let mut reader = BufReader::new(reader);
    let mut buf = Vec::new();
    while reader.read_until(b'\n', &mut buf).is_ok_and(|n| n > 0) {
        f(String::from_utf8_lossy(&buf).trim());
        buf.clear();
    }
}

fn keep(tail: &Mutex<Vec<String>>, line: &str) {
    if line.is_empty() {
        return;
    }
    let mut tail = tail.lock().unwrap_or_else(|e| e.into_inner());
    tail.push(line.to_string());
    let excess = tail.len().saturating_sub(12);
    tail.drain(..excess);
}

pub(crate) fn run_encode(
    ffmpeg: &Path,
    args: &[OsString],
    total: f64,
    cancel: &Canceller,
    on_fraction: &mut dyn FnMut(f64),
) -> (i32, Vec<String>) {
    let mut child = match command(ffmpeg).args(args).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn() {
        Ok(c) => c,
        Err(e) => return (1, vec![e.to_string()]),
    };
    let (Some(stdout), Some(stderr)) = (child.stdout.take(), child.stderr.take()) else {
        let _ = child.kill();
        return (1, vec!["could not read ffmpeg's output".into()]);
    };
    *cancel.child() = Some(child);
    if cancel.is_cancelled() {
        // cancel() ran before the child was stored
        cancel.cancel();
    }

    let tail = Arc::new(Mutex::new(Vec::new()));
    let err_tail = Arc::clone(&tail);
    let err_thread = thread::spawn(move || each_line(stderr, |line| keep(&err_tail, line)));
    each_line(stdout, |line| {
        if let Some(value) = line.strip_prefix("out_time_ms=") {
            // despite the name, this is in microseconds
            if let Ok(us) = value.parse::<f64>() {
                if total > 0.0 {
                    on_fraction((us / 1_000_000.0 / total).clamp(0.0, 0.999));
                }
            }
        } else if !PROGRESS_KEYS.iter().any(|k| line.starts_with(k)) {
            keep(&tail, line);
        }
    });
    let _ = err_thread.join();

    let status = cancel.child().take().map(|mut c| c.wait());
    let code = match status {
        Some(Ok(s)) => s.code().unwrap_or(1),
        Some(Err(e)) => {
            keep(&tail, &e.to_string());
            1
        }
        None => 1,
    };
    let tail = tail.lock().unwrap_or_else(|e| e.into_inner()).clone();
    (code, tail)
}

fn size_note(before: u64, after: u64) -> String {
    if before > 0 && after > 0 {
        let pct = (after as f64 - before as f64) / before as f64 * 100.0;
        format!("{} ({}{:.0}%)", human_size(after), if pct >= 0.0 { "+" } else { "" }, pct)
    } else if after > 0 {
        human_size(after)
    } else {
        "done".into()
    }
}

/// Converts the files one after another, blocking until done. `on_event` reports progress back to the UI.
pub fn convert(tools: &Tools, options: &ConvertOptions, cancel: &Canceller, mut on_event: impl FnMut(Event)) -> Summary {
    let mut summary = Summary { succeeded: 0, failed: 0, cancelled: false };
    let codec = options.codec.codec();
    let mut encoder = pick_encoder(codec, options.hardware, &options.encoders);

    for (index, source) in options.sources.iter().enumerate() {
        if cancel.is_cancelled() {
            break;
        }
        on_event(Event::Started { index, encoder: encoder.into() });
        let mut fail = |message: String| {
            on_event(Event::Finished { index, ok: false, message, result: None });
        };

        let container = output_container(codec, source);
        let stem = source.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        let source_dir = source.parent().unwrap_or(Path::new("")).to_path_buf();
        let (final_path, working) = if options.replace_original {
            let mut final_path = source_dir.join(format!("{stem}{container}"));
            // a different file that already has the new name is never replaced
            if !same_path(&final_path, source) {
                final_path = unique_path(final_path);
            }
            (final_path, source_dir.join(format!(".{stem}.recode-temp{container}")))
        } else {
            let folder = options.destination.clone().filter(|d| !d.as_os_str().is_empty()).unwrap_or(source_dir);
            let mut final_path = folder.join(format!("{stem}{container}"));
            if same_path(&final_path, source) {
                final_path = folder.join(format!("{stem} (converted){container}"));
            }
            let final_path = unique_path(final_path);
            let final_stem = final_path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
            let working = final_path.with_file_name(format!(".{final_stem}.recode-temp{container}"));
            (final_path, working)
        };

        if let Err(e) = fs::create_dir_all(working.parent().unwrap_or(Path::new(""))) {
            summary.failed += 1;
            fail(format!("cannot write there: {e}"));
            continue;
        }
        let Some(ffmpeg) = &tools.ffmpeg else {
            summary.failed += 1;
            fail("ffmpeg was not found".into());
            continue;
        };

        let before = file_size(source);
        let info = probe_source(tools, source);
        let attempt = |encoder: &str, on_event: &mut dyn FnMut(Event)| {
            let args = build_arguments(source, &working, &info, codec, encoder, options.slider, encoder != codec.software);
            run_encode(ffmpeg, &args, info.duration, cancel, &mut |fraction| on_event(Event::Progress { index, fraction }))
        };

        let (mut code, mut tail) = attempt(encoder, &mut on_event);
        if cancel.is_cancelled() {
            let _ = fs::remove_file(&working);
            break;
        }
        if code != 0 || file_size(&working) == 0 {
            let _ = fs::remove_file(&working);
            // A graphics-card encoder can fail on a particular file even when it works in general.
            // Fall back to the processor and try once more (and stay on the processor for the rest of the run).
            if encoder != codec.software {
                encoder = codec.software;
                on_event(Event::Started { index, encoder: encoder.into() });
                on_event(Event::Progress { index, fraction: 0.0 });
                (code, tail) = attempt(encoder, &mut on_event);
                if cancel.is_cancelled() {
                    let _ = fs::remove_file(&working);
                    break;
                }
            }
            if code != 0 || file_size(&working) == 0 {
                let _ = fs::remove_file(&working);
                summary.failed += 1;
                let mut reason = first_real_error(&tail.join("\n"));
                if reason.is_empty() {
                    reason = tail.iter().rev().find(|l| !l.is_empty()).cloned().unwrap_or(format!("ffmpeg exited with code {code}"));
                }
                on_event(Event::Finished { index, ok: false, message: reason.chars().take(160).collect(), result: None });
                continue;
            }
        }

        let saved = if options.replace_original {
            let mut backup = source.clone().into_os_string();
            backup.push(".recode-old");
            let backup = PathBuf::from(backup);
            fs::rename(source, &backup).and_then(|()| match fs::rename(&working, &final_path) {
                Ok(()) => {
                    let _ = fs::remove_file(&backup);
                    Ok(())
                }
                Err(e) => {
                    // put the original back where it was
                    let _ = fs::rename(&backup, source);
                    Err(e)
                }
            })
        } else {
            fs::rename(&working, &final_path)
        };
        if let Err(e) = saved {
            let _ = fs::remove_file(&working);
            summary.failed += 1;
            on_event(Event::Finished { index, ok: false, message: format!("could not save the file: {e}"), result: None });
            continue;
        }

        summary.succeeded += 1;
        on_event(Event::Progress { index, fraction: 1.0 });
        let message = size_note(before, file_size(&final_path));
        on_event(Event::Finished { index, ok: true, message, result: Some(final_path) });
    }
    summary.cancelled = cancel.is_cancelled();
    summary
}

/// Where to take the size samples, and how long each is: three short stretches spread over the video,
/// or the whole of a short one.
fn sample_plan(duration: f64) -> (Vec<f64>, f64) {
    const LENGTH: f64 = 2.0;
    if duration <= 4.0 * LENGTH {
        return (vec![0.0], duration);
    }
    ([0.2, 0.5, 0.8].into_iter().map(|f| duration * f - LENGTH / 2.0).collect(), LENGTH)
}

/// Bits per second the audio will take in the output.
fn audio_rate(info: &SourceInfo, container: &str) -> f64 {
    match audio_arguments(info, container) {
        ["-an"] => 0.0,
        [.., "-b:a", rate] => rate.trim_end_matches('k').parse::<f64>().unwrap_or(0.0) * 1000.0,
        // shortcut: copied audio whose file states no bitrate (common in mkv) is taken as 128 kb/s; fine for an estimate
        _ => info.audio_bitrate.unwrap_or(128_000.0),
    }
}

static SAMPLE_ID: AtomicU64 = AtomicU64::new(0);

/// Guess the converted file's size by encoding a few seconds with exactly these settings and scaling up.
/// Costs about as much as converting six seconds of the video.
pub fn estimate_size(tools: &Tools, source: &Path, codec: CodecKey, slider: u8, encoder: &str) -> Result<u64, String> {
    let ffmpeg = tools.ffmpeg.as_deref().ok_or("ffmpeg was not found")?;
    let info = probe_source(tools, source);
    if info.duration <= 0.0 {
        return Err("couldn't read the video's length".into());
    }
    let codec = codec.codec();
    let container = output_container(codec, source);
    let id = SAMPLE_ID.fetch_add(1, Ordering::Relaxed);
    let sample = std::env::temp_dir().join(format!("recoder-estimate-{}-{id}{container}", std::process::id()));
    let video_only = SourceInfo { audio_codec: String::new(), ..info.clone() };
    let (starts, length) = sample_plan(info.duration);
    let mut bytes = 0;
    for start in &starts {
        let mut args: Vec<OsString> = ["-ss", &format!("{start:.3}"), "-t", &format!("{length:.3}")].map(OsString::from).to_vec();
        args.extend(build_arguments(source, &sample, &video_only, codec, encoder, slider, encoder != codec.software));
        let ran = run(ffmpeg, &args, Duration::from_secs(300));
        let size = file_size(&sample);
        let _ = fs::remove_file(&sample);
        let ran = ran.map_err(|e| e.to_string())?;
        if ran.code != Some(0) || size == 0 {
            let reason = first_real_error(&ran.stderr);
            return Err(if reason.is_empty() { "the test encode failed".into() } else { reason });
        }
        bytes += size;
    }
    let video_rate = bytes as f64 / (starts.len() as f64 * length);
    Ok(((video_rate + audio_rate(&info, container) / 8.0) * info.duration) as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(audio: &str, pix_fmt: &str) -> SourceInfo {
        SourceInfo { audio_codec: audio.into(), pix_fmt: pix_fmt.into(), ..Default::default() }
    }

    fn args_string(args: &[OsString]) -> String {
        args.iter().map(|a| a.to_string_lossy()).collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn samples_spread_over_long_videos() {
        assert_eq!(sample_plan(5.0), (vec![0.0], 5.0));
        let (starts, length) = sample_plan(100.0);
        assert_eq!((starts, length), (vec![19.0, 49.0, 79.0], 2.0));
    }

    #[test]
    fn audio_rates() {
        let mut copied = info("aac", "yuv420p");
        assert_eq!(audio_rate(&copied, ".mp4"), 128_000.0);
        copied.audio_bitrate = Some(320_000.0);
        assert_eq!(audio_rate(&copied, ".mp4"), 320_000.0);
        assert_eq!(audio_rate(&info("pcm_s16le", "yuv420p"), ".mp4"), 192_000.0);
        assert_eq!(audio_rate(&info("aac", "yuv420p"), ".webm"), 160_000.0);
        assert_eq!(audio_rate(&info("", "yuv420p"), ".mp4"), 0.0);
    }

    #[test]
    fn hevc_to_mp4_with_nvenc() {
        let codec = CodecKey::H265.codec();
        let args = build_arguments(Path::new("in.mov"), Path::new("out.mp4"), &info("pcm_s16le", "yuv420p10le"), codec, "hevc_nvenc", 100, true);
        let s = args_string(&args);
        assert!(s.starts_with("-hide_banner -nostdin -y -i in.mov -map 0:v:0 -map 0:a? -c:v hevc_nvenc -rc vbr -cq 19"));
        assert!(s.contains("-pix_fmt p010le"));
        assert!(s.contains("-tag:v hvc1"));
        assert!(s.contains("-c:a aac -b:a 192k"));
        assert!(s.contains("-sn -movflags +faststart"));
        assert!(s.ends_with("-progress pipe:1 -nostats out.mp4"));
    }

    #[test]
    fn mkv_keeps_subtitles_and_audio() {
        let codec = CodecKey::Av1.codec();
        let s = args_string(&build_arguments(Path::new("in.mkv"), Path::new("out.mkv"), &info("dts", "yuv420p"), codec, "libsvtav1", 0, false));
        assert!(s.contains("-map 0:s?"));
        assert!(s.contains("-crf 45 -preset 6"));
        assert!(s.contains("-pix_fmt yuv420p "));
        assert!(s.contains("-c:a copy -c:s copy"));
        assert!(!s.contains("faststart"));
    }

    #[test]
    fn vp9_goes_to_webm() {
        let codec = CodecKey::Vp9.codec();
        assert_eq!(output_container(codec, Path::new("a.mkv")), ".webm");
        assert_eq!(output_container(CodecKey::H264.codec(), Path::new("a.MKV")), ".mkv");
        assert_eq!(output_container(CodecKey::H264.codec(), Path::new("a.avi")), ".mp4");
        let s = args_string(&build_arguments(Path::new("a.mp4"), Path::new("a.webm"), &info("aac", "yuv420p"), codec, "libvpx-vp9", 50, false));
        assert!(s.contains("-b:v 0 -row-mt 1"));
        assert!(s.contains("-c:a libopus -b:a 160k"));
        assert!(!s.contains(" -an "));
        let silent = args_string(&build_arguments(Path::new("a.mp4"), Path::new("a.webm"), &info("", "yuv420p"), codec, "libvpx-vp9", 50, false));
        assert!(silent.contains("-an"));
    }

    #[test]
    fn eight_bit_targets_stay_eight_bit() {
        assert_eq!(pixel_format(&info("", "yuv420p10le"), CodecKey::H264.codec(), "libx264"), ["-pix_fmt", "yuv420p"]);
        assert_eq!(pixel_format(&info("", "yuv420p10le"), CodecKey::H265.codec(), "libx265"), ["-pix_fmt", "yuv420p10le"]);
        assert_eq!(pixel_format(&info("", "yuv420p10le"), CodecKey::H265.codec(), "hevc_amf"), ["-pix_fmt", "yuv420p"]);
    }

    #[test]
    fn size_notes() {
        assert_eq!(size_note(1000 * 1024, 380 * 1024), "380 kB (-62%)");
        assert_eq!(size_note(1024, 2048), "2 kB (+100%)");
        assert_eq!(size_note(0, 0), "done");
    }

    #[test]
    fn unique_path_never_overwrites() {
        let dir = std::env::temp_dir().join(format!("recoder-unique-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let taken = dir.join("clip.mp4");
        fs::write(&taken, b"x").unwrap();
        fs::write(dir.join("clip (2).mp4"), b"x").unwrap();
        assert_eq!(unique_path(taken), dir.join("clip (3).mp4"));
        assert_eq!(unique_path(dir.join("free.mp4")), dir.join("free.mp4"));
        fs::remove_dir_all(&dir).unwrap();
    }
}
