//! Finding ffmpeg and asking it what it can do.

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{mpsc, Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use crate::errors::cause;
use crate::job::{spawn, CANCELLED};
use crate::{Canceller, CODECS};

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

impl Tools {
    pub(crate) fn ffmpeg(&self) -> Result<&Path, String> {
        self.ffmpeg.as_deref().ok_or_else(|| "FFmpeg Not Found".into())
    }

    pub(crate) fn ffprobe(&self) -> Result<&Path, String> {
        self.ffprobe.as_deref().ok_or_else(|| "FFprobe Not Found".into())
    }
}

fn exe(name: &str) -> String {
    if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_string()
    }
}

fn hidden(program: &Path, gives_way: bool) -> Command {
    let mut c = Command::new(program);
    c.stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x4000;
        c.creation_flags(CREATE_NO_WINDOW | if gives_way { BELOW_NORMAL_PRIORITY_CLASS } else { 0 });
    }
    #[cfg(not(windows))]
    if gives_way {
        crate::job::give_way(&mut c);
    }
    c
}

/// A command that never waits for input and never flashes a console window. For what someone waits a second or two for:
/// at a lower priority a busy PC would let it starve.
pub(crate) fn command(program: &Path) -> Command {
    hidden(program, false)
}

/// The same for encodes, which take minutes and every processor core: a game running beside them must keep its frames.
pub(crate) fn worker(program: &Path) -> Command {
    hidden(program, true)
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

/// Where Homebrew, on Apple's processors and on Intel's, and MacPorts put programs. What Finder starts has only the
/// system's own folders on its path.
const ON_A_MAC: [&str; 3] = ["/opt/homebrew/bin", "/usr/local/bin", "/opt/local/bin"];

/// Locate a system-wide ffmpeg/ffprobe on the path, or in the usual install spots of Windows and the Mac.
pub(crate) fn find_system_tool(name: &str) -> Option<PathBuf> {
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
    if cfg!(target_os = "macos") {
        return ON_A_MAC.iter().map(|dir| Path::new(dir).join(&exe_name)).find(|path| path.is_file());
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

/// Long enough for what takes a tenth of a second, even on a PC that is busy with other things. What takes longer hangs.
pub(crate) const PATIENCE: Duration = Duration::from_secs(60);

pub(crate) struct Ran {
    pub code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: String,
}

impl Ran {
    /// What it printed, where that is text.
    pub fn text(&self) -> std::borrow::Cow<'_, str> {
        String::from_utf8_lossy(&self.stdout)
    }
}

/// Run to completion and return what it printed, or kill it after `timeout`. Both pipes are drained, so it can never
/// block on a full one.
pub(crate) fn run(command: &mut Command, timeout: Duration) -> Result<Ran, String> {
    run_until(command, timeout, &Canceller::default())
}

/// The same for what may no longer be wanted before it is done. While it runs, the file it reads can't be moved.
pub(crate) fn run_until(command: &mut Command, timeout: Duration, cancel: &Canceller) -> Result<Ran, String> {
    let mut child = spawn(command.stdout(Stdio::piped()).stderr(Stdio::piped())).map_err(|e| crate::errors::explain(&e.to_string()))?;
    let (mut stdout, mut stderr) = (child.stdout.take(), child.stderr.take());
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut all = Vec::new();
        let _ = stdout.as_mut().map(|r| r.read_to_end(&mut all));
        let _ = tx.send(all);
    });
    let errors = thread::spawn(move || {
        let mut all = Vec::new();
        let _ = stderr.as_mut().map(|r| r.read_to_end(&mut all));
        String::from_utf8_lossy(&all).into_owned()
    });
    let child = Arc::new(Mutex::new(child));
    let stop = cancel.on_cancel({
        let child = Arc::clone(&child);
        move || drop(child.lock().unwrap_or_else(PoisonError::into_inner).kill())
    });
    // it closes the pipe when it ends, so there is nothing to poll
    let stdout = rx.recv_timeout(timeout);
    drop(stop);
    let mut child = child.lock().unwrap_or_else(PoisonError::into_inner);
    let Ok(stdout) = stdout else {
        let _ = child.kill();
        let _ = child.wait();
        return Err("FFmpeg Took Too Long".into());
    };
    if cancel.is_cancelled() {
        let _ = child.wait();
        return Err(CANCELLED.into());
    }
    let code = child.wait().ok().and_then(|s| s.code());
    Ok(Ran { code, stdout, stderr: errors.join().unwrap_or_default() })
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
    run(command(ffmpeg).args(["-hide_banner", "-nostdin", "-encoders"]), PATIENCE).map_or(Vec::new(), |ran| parse_encoders(&ran.text()))
}

fn truncate(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

/// Listing an encoder is not the same as having the hardware for it. ffmpeg advertises every encoder it was built with,
/// so a machine with no NVIDIA card still lists hevc_nvenc. The only reliable check is to encode a fraction of a second
/// of blank video and see whether it succeeds. Returns ffmpeg's own complaint when it doesn't.
fn encoder_works(tools: &Tools, name: &str, until: Instant) -> Result<(), String> {
    let Some(ffmpeg) = &tools.ffmpeg else { return Err("FFmpeg Is Not Installed".into()) };
    let mut reason = String::new();
    // Some encoders reject very small frames, so a failure at the smaller size is retried larger before it counts.
    for size in ["640x480", "1280x720"] {
        let source = format!("color=c=black:s={size}:r=10:d=0.3");
        let args = [
            "-hide_banner", "-nostdin", "-loglevel", "error", "-f", "lavfi", "-i", source.as_str(), "-c:v", name, "-frames:v", "3",
            "-f", "null", "-",
        ];
        match run(command(ffmpeg).args(args), until.saturating_duration_since(Instant::now())) {
            Ok(ran) if ran.code == Some(0) => return Ok(()),
            Ok(ran) => reason = cause(&ran.stderr),
            Err(e) => reason = e,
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
    // for all of a vendor's encoders: when its driver hangs, it does so for each
    let until = Instant::now() + PATIENCE;
    let outcomes: Vec<(&str, Result<(), String>)> = thread::scope(|s| {
        let handles: Vec<_> = families
            .values()
            .map(|names| s.spawn(move || names.iter().map(|n| (*n, encoder_works(tools, n, until))).collect::<Vec<_>>()))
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
    fn hardware_grouped_without_duplicates() {
        let listed: Vec<String> = ["hevc_nvenc", "h264_nvenc", "hevc_qsv", "libx264"].map(String::from).to_vec();
        assert_eq!(hardware_candidates(&listed), ["hevc_nvenc", "hevc_qsv", "h264_nvenc"]);
    }
}
