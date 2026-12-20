//! Finding ffmpeg, asking it what it can do, and reading source files.

use std::collections::{BTreeMap, HashMap};
use std::env;
use std::ffi::OsStr;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use crate::{human_size, is_video_path, CODECS};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolSource {
    /// shipped next to our own executable
    Bundled,
    /// installed on the system
    System,
    None,
}

#[derive(Clone, Debug)]
pub struct Tools {
    pub ffmpeg: Option<PathBuf>,
    pub ffprobe: Option<PathBuf>,
    pub source: ToolSource,
}

fn exe(name: &str) -> String {
    if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_string()
    }
}

/// A command that never waits for input and never flashes a console window.
pub(crate) fn command(program: &Path) -> Command {
    let mut c = Command::new(program);
    c.stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    c
}

// Locating ffmpeg

fn search_bin(dir: &Path, exe_name: &str, depth: u32) -> Option<PathBuf> {
    let candidate = dir.join("bin").join(exe_name);
    if candidate.is_file() {
        return Some(candidate);
    }
    if depth == 0 {
        return None;
    }
    fs::read_dir(dir).ok()?.flatten().find_map(|e| search_bin(&e.path(), exe_name, depth - 1))
}

/// The Windows package manager unpacks the real binaries here, and its shortcut folder is not always on the path yet after installing.
fn find_in_winget_packages(packages: &Path, exe_name: &str) -> Option<PathBuf> {
    fs::read_dir(packages)
        .ok()?
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("Gyan.FFmpeg"))
        .find_map(|e| search_bin(&e.path(), exe_name, 2))
}

/// Locate a system-wide ffmpeg/ffprobe on the path, or in the usual Windows install spots.
fn find_system_tool(name: &str) -> Option<PathBuf> {
    let exe_name = exe(name);
    if let Some(paths) = env::var_os("PATH") {
        if let Some(found) = env::split_paths(&paths).map(|d| d.join(&exe_name)).find(|c| c.is_file()) {
            return Some(found);
        }
    }
    if cfg!(windows) {
        let local = env::var_os("LOCALAPPDATA").map_or_else(|| PathBuf::from("C:/"), PathBuf::from);
        let program_files = env::var_os("ProgramFiles").map_or_else(|| PathBuf::from("C:/"), PathBuf::from);
        let guesses = [
            local.join("Microsoft").join("WinGet").join("Links").join(&exe_name),
            program_files.join("ffmpeg").join("bin").join(&exe_name),
            PathBuf::from("C:/ffmpeg/bin").join(&exe_name),
        ];
        if let Some(found) = guesses.into_iter().find(|g| g.is_file()) {
            return Some(found);
        }
        return find_in_winget_packages(&local.join("Microsoft").join("WinGet").join("Packages"), &exe_name);
    }
    None
}

/// An ffmpeg shipped next to our executable is preferred. A system ffmpeg is used only when that is missing.
pub fn find_tools() -> Tools {
    if let Some(dir) = env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf)) {
        let ffmpeg = dir.join(exe("ffmpeg"));
        if ffmpeg.is_file() {
            let ffprobe = dir.join(exe("ffprobe"));
            let ffprobe = if ffprobe.is_file() { Some(ffprobe) } else { find_system_tool("ffprobe") };
            return Tools { ffmpeg: Some(ffmpeg), ffprobe, source: ToolSource::Bundled };
        }
    }
    let ffmpeg = find_system_tool("ffmpeg");
    let source = if ffmpeg.is_some() { ToolSource::System } else { ToolSource::None };
    Tools { ffmpeg, ffprobe: find_system_tool("ffprobe"), source }
}

// Running a short command

pub(crate) struct Ran {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
}

fn drain<R: Read + Send + 'static>(reader: Option<R>) -> thread::JoinHandle<String> {
    thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut r) = reader {
            let _ = r.read_to_end(&mut buf);
        }
        String::from_utf8_lossy(&buf).into_owned()
    })
}

/// Run to completion, killing the process if it outlives `timeout`. Both pipes are drained so it can never block on a full pipe.
pub(crate) fn run<S: AsRef<OsStr>>(program: &Path, args: &[S], timeout: Duration) -> std::io::Result<Ran> {
    let mut child = command(program).args(args).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let out = drain(child.stdout.take());
    let err = drain(child.stderr.take());
    let start = Instant::now();
    let (status, timed_out) = loop {
        if let Some(status) = child.try_wait()? {
            break (Some(status), false);
        }
        if start.elapsed() >= timeout {
            let _ = child.kill();
            let _ = child.wait();
            break (None, true);
        }
        thread::sleep(Duration::from_millis(20));
    };
    Ok(Ran {
        code: status.and_then(|s| s.code()),
        stdout: out.join().unwrap_or_default(),
        stderr: err.join().unwrap_or_default(),
        timed_out,
    })
}

// Asking ffmpeg what it can do

fn parse_encoders(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            let flags = parts.next()?;
            let name = parts.next()?;
            (flags.len() == 6 && flags.chars().all(|c| c.is_ascii_uppercase() || c == '.')).then(|| name.to_string())
        })
        .collect()
}

/// Every encoder this ffmpeg build lists.
pub fn list_encoders(tools: &Tools) -> Vec<String> {
    let Some(ffmpeg) = &tools.ffmpeg else { return Vec::new() };
    match run(ffmpeg, &["-hide_banner", "-nostdin", "-encoders"], Duration::from_secs(30)) {
        Ok(ran) => parse_encoders(&ran.stdout),
        Err(_) => Vec::new(),
    }
}

const NOISE: [&str; 8] = [
    "Nothing was written into output file",
    "Conversion failed",
    "Error opening output file",
    "Error while filtering",
    "Task finished with error code",
    "Terminating thread with return code",
    "Error opening output files",
    "Error initializing output stream",
];

/// Pull the line that explains the failure out of ffmpeg's noise.
/// ffmpeg reports the cause first and then several lines of consequences, so the last line is almost never the useful one.
pub(crate) fn first_real_error(text: &str) -> String {
    let lines: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let Some(best) = lines
        .iter()
        .find(|l| NOISE.iter().all(|n| !l.contains(n)) && !l.starts_with("[out#") && !l.starts_with("[vost#"))
    else {
        return lines.first().map(|l| l.to_string()).unwrap_or_default();
    };
    // Strip the leading component tag, e.g. "[hevc_nvenc @ 0x...] "
    let best = match best.find("] ") {
        Some(i) if best.starts_with('[') => &best[i + 2..],
        _ => best,
    };
    best.trim().to_string()
}

fn truncate(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

/// Listing an encoder is not the same as having the hardware for it. ffmpeg advertises every encoder it was built with,
/// so a machine with no NVIDIA card still lists hevc_nvenc. The only reliable check is to encode a fraction of a second
/// of blank video and see whether it succeeds. Returns ffmpeg's own complaint when it doesn't.
fn encoder_works(tools: &Tools, name: &str) -> Result<(), String> {
    let Some(ffmpeg) = &tools.ffmpeg else { return Err("ffmpeg is not installed".into()) };
    let mut reason = String::new();
    // Some encoders reject very small frames, so a failure at the smaller size is retried larger before it counts.
    for size in ["640x480", "1280x720"] {
        let source = format!("color=c=black:s={size}:r=10:d=0.3");
        let args = [
            "-hide_banner", "-nostdin", "-loglevel", "error", "-f", "lavfi", "-i", source.as_str(), "-c:v", name, "-frames:v", "3",
            "-f", "null", "-",
        ];
        match run(ffmpeg, &args, Duration::from_secs(20)) {
            Ok(ran) if ran.timed_out => reason = "timed out".into(),
            Ok(ran) if ran.code == Some(0) => return Ok(()),
            Ok(ran) => {
                reason = first_real_error(&ran.stderr);
                if reason.is_empty() {
                    reason = format!("exited with code {}", ran.code.unwrap_or(-1));
                }
            }
            Err(e) => reason = e.to_string(),
        }
    }
    Err(truncate(&reason, 200))
}

fn hardware_candidates(listed: &[String]) -> Vec<&'static str> {
    let mut names: Vec<&'static str> = Vec::new();
    for name in CODECS.iter().flat_map(|c| c.hardware.iter().copied()) {
        // vaapi is for Linux only
        if listed.iter().any(|l| l == name) && !names.contains(&name) && !(cfg!(windows) && name.ends_with("_vaapi")) {
            names.push(name);
        }
    }
    names
}

#[derive(Clone, Debug, Default)]
pub struct HardwareResult {
    /// software encoders that are listed, plus the hardware encoders that really run
    pub usable: Vec<String>,
    /// why a hardware encoder would not start, by encoder name
    pub reasons: BTreeMap<String, String>,
}

/// Every software encoder ffmpeg lists, plus the hardware ones that run.
/// Encoders from different vendors are tested at the same time, but the ones belonging to a single vendor are tested
/// one after another. A graphics card allows only a limited number of encode sessions at once, so testing three of its
/// encoders simultaneously can be refused and look like a fault.
pub fn probe_hardware(tools: &Tools, listed: &[String]) -> HardwareResult {
    let mut result = HardwareResult {
        usable: CODECS.iter().map(|c| c.software).filter(|n| listed.iter().any(|l| l == n)).map(String::from).collect(),
        reasons: BTreeMap::new(),
    };
    let mut families: BTreeMap<&'static str, Vec<&'static str>> = BTreeMap::new();
    for name in hardware_candidates(listed) {
        families.entry(&name[name.rfind('_').map_or(0, |i| i + 1)..]).or_default().push(name);
    }
    let outcomes: Vec<(&str, Result<(), String>)> = thread::scope(|s| {
        let handles: Vec<_> = families
            .values()
            .map(|names| s.spawn(move || names.iter().map(|n| (*n, encoder_works(tools, n))).collect::<Vec<_>>()))
            .collect();
        handles.into_iter().flat_map(|h| h.join().unwrap_or_default()).collect()
    });
    for (name, outcome) in outcomes {
        match outcome {
            Ok(()) => result.usable.push(name.to_string()),
            Err(reason) => {
                result.reasons.insert(name.to_string(), reason);
            }
        }
    }
    result
}

// Reading a source file

#[derive(Clone, Debug, Default)]
pub(crate) struct SourceInfo {
    pub duration: f64,
    pub video_codec: String,
    pub audio_codec: String,
    pub pix_fmt: String,
    /// bits per second of the first audio track, when the file says
    pub audio_bitrate: Option<f64>,
    /// ffmpeg flag and value for each colour tag worth carrying across
    pub colour: Vec<(&'static str, String)>,
    pub width: u32,
    pub height: u32,
    /// frames per second, 0 when unknown
    pub fps: f64,
}

fn parse_probe(text: &str) -> SourceInfo {
    let mut info = SourceInfo::default();
    let mut video: Option<HashMap<&str, &str>> = None;
    let mut audio: Option<HashMap<&str, &str>> = None;
    for line in text.lines() {
        let mut parts = line.trim().split('|');
        let section = parts.next().unwrap_or("");
        let fields: HashMap<&str, &str> = parts.filter_map(|p| p.split_once('=')).collect();
        match section {
            "format" => {
                if let Some(d) = fields.get("duration").and_then(|d| d.parse::<f64>().ok()).filter(|d| d.is_finite()) {
                    info.duration = d;
                }
            }
            "stream" => match fields.get("codec_type").copied() {
                Some("video") if video.is_none() => video = Some(fields),
                Some("audio") if audio.is_none() => audio = Some(fields),
                _ => {}
            },
            _ => {}
        }
    }
    let get = |m: &Option<HashMap<&str, &str>>, key: &str| m.as_ref().and_then(|m| m.get(key)).map_or("", |v| *v).to_lowercase();
    info.video_codec = get(&video, "codec_name");
    info.audio_codec = get(&audio, "codec_name");
    info.pix_fmt = get(&video, "pix_fmt");
    info.audio_bitrate = audio.as_ref().and_then(|a| a.get("bit_rate")).and_then(|b| b.parse().ok());
    let number = |key: &str| video.as_ref().and_then(|v| v.get(key)).and_then(|n| n.parse::<u32>().ok()).unwrap_or(0);
    info.width = number("width");
    info.height = number("height");
    info.fps = video
        .as_ref()
        .and_then(|v| v.get("r_frame_rate"))
        .and_then(|r| r.split_once('/'))
        .and_then(|(n, d)| Some(n.parse::<f64>().ok()? / d.parse::<f64>().ok().filter(|d| *d > 0.0)?))
        .unwrap_or(0.0);
    // Carry the colour tags across so wide-gamut footage does not wash out.
    for (entry, flag) in [
        ("color_primaries", "-color_primaries"),
        ("color_transfer", "-color_trc"),
        ("color_space", "-colorspace"),
        ("color_range", "-color_range"),
    ] {
        if let Some(value) = video.as_ref().and_then(|v| v.get(entry)) {
            if !["unknown", "N/A", ""].contains(value) {
                info.colour.push((flag, value.to_string()));
            }
        }
    }
    info
}

pub(crate) fn probe_source(tools: &Tools, path: &Path) -> SourceInfo {
    let Some(ffprobe) = &tools.ffprobe else { return SourceInfo::default() };
    let mut args: Vec<&OsStr> = [
        "-v",
        "error",
        "-show_entries",
        "format=duration:stream=codec_type,codec_name,bit_rate,pix_fmt,width,height,r_frame_rate,color_primaries,color_transfer,color_space,color_range",
        "-of",
        "compact",
    ]
    .map(OsStr::new)
    .to_vec();
    args.push(path.as_os_str());
    match run(ffprobe, &args, Duration::from_secs(30)) {
        Ok(ran) => parse_probe(&ran.stdout),
        Err(_) => SourceInfo::default(),
    }
}

/// e.g. "h264, 312.4 MB"
pub fn describe_file(tools: &Tools, path: &Path) -> String {
    let Ok(meta) = fs::metadata(path) else { return String::new() };
    let info = probe_source(tools, path);
    let codec = if info.video_codec.is_empty() { "unknown" } else { &info.video_codec };
    format!("{codec}, {}", human_size(meta.len()))
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        match entry.file_type() {
            Ok(t) if t.is_dir() => walk(&path, out),
            Ok(t) if t.is_file() && is_video_path(&path) => out.push(path),
            _ => {}
        }
    }
}

/// Files are kept if they look like video; folders are searched recursively for video files.
pub fn expand_paths(paths: &[PathBuf]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for path in paths {
        let Ok(meta) = fs::metadata(path) else { continue };
        if meta.is_dir() {
            let mut found = Vec::new();
            walk(path, &mut found);
            found.sort();
            out.extend(found);
        } else if is_video_path(path) {
            out.push(path.clone());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_encoder_list() {
        let text = " V..... = Video\n ------\n V....D libx264              libx264 H.264\n A....D aac                  AAC\n";
        let found = parse_encoders(text);
        assert!(found.contains(&"libx264".to_string()));
        assert!(found.contains(&"aac".to_string()));
        assert!(!found.iter().any(|f| f == "H.264"));
    }

    #[test]
    fn finds_the_real_error() {
        let text = "[hevc_nvenc @ 000001] No capable devices found\nError initializing output stream 0:0\nConversion failed!\n";
        assert_eq!(first_real_error(text), "No capable devices found");
        assert_eq!(first_real_error("Conversion failed!\n"), "Conversion failed!");
        assert_eq!(first_real_error(""), "");
    }

    #[test]
    fn parses_probe_output() {
        let text = "stream|codec_name=hevc|codec_type=video|pix_fmt=yuv420p10le|width=2560|height=1440|r_frame_rate=60000/1001|color_range=tv|color_space=bt2020nc|color_transfer=smpte2084|color_primaries=unknown\n\
                    stream|codec_name=opus|codec_type=audio|bit_rate=128000\n\
                    format|duration=12.500000\n";
        let info = parse_probe(text);
        assert_eq!(info.duration, 12.5);
        assert_eq!(info.video_codec, "hevc");
        assert_eq!(info.audio_codec, "opus");
        assert_eq!(info.pix_fmt, "yuv420p10le");
        assert_eq!(info.audio_bitrate, Some(128000.0));
        assert_eq!((info.width, info.height), (2560, 1440));
        assert!((info.fps - 59.94).abs() < 0.01);
        assert_eq!(
            info.colour,
            vec![("-color_trc", String::from("smpte2084")), ("-colorspace", "bt2020nc".into()), ("-color_range", "tv".into())]
        );
    }

    #[test]
    fn hardware_grouped_without_duplicates() {
        let listed: Vec<String> = ["hevc_nvenc", "h264_nvenc", "hevc_qsv", "libx264"].map(String::from).to_vec();
        assert_eq!(hardware_candidates(&listed), ["hevc_nvenc", "hevc_qsv", "h264_nvenc"]);
    }
}
