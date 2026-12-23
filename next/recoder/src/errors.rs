//! Saying what went wrong in a few words. ffmpeg prints the cause first and then several lines of consequences, all of
//! it full of tags, addresses and paths; the screen has room for one short line.

use std::io::{Error, ErrorKind};

/// Lines that only repeat that something failed.
const NOISE: [&str; 14] = [
    "Nothing was written into output file",
    "Conversion failed",
    "Error opening output file",
    "Error opening input file",
    "Error while filtering",
    "Error while opening encoder",
    "Error sending frames to consumers",
    "Error selecting an encoder",
    "Error initializing output stream",
    "Task finished with error",
    "Terminating thread with",
    "Could not open encoder before EOF",
    "Could not write header",
    "To ignore this, add a trailing",
];

/// What ffmpeg says, and what the screen says. The first that is found anywhere wins.
const KNOWN: [(&str, &str); 26] = [
    ("No space left on device", "Disk Full"),
    ("Error opening input: Permission denied", "Can't Read File"),
    ("Permission denied", "No Write Access"),
    ("Access is denied", "No Write Access"),
    ("Error opening input: No such file", "File Not Found"),
    ("No such file or directory", "Folder Not Found"),
    ("moov atom not found", DAMAGED),
    ("Error opening input: Invalid data", DAMAGED),
    ("Invalid data found when processing input", DAMAGED),
    ("Output file does not contain any stream", "Nothing To Save In This File"),
    ("matches no streams", "No Such Track In This File"),
    ("supported for WebM", "This Format Can't Hold These Tracks"),
    ("not currently supported in container", "This Format Can't Hold These Tracks"),
    ("Unable to choose an output format", "Unknown File Type"),
    ("Unknown encoder", "This FFmpeg Lacks The Encoder"),
    ("No such filter", "This FFmpeg Lacks A Filter"),
    ("No capable devices found", "Graphics Card Encoder Unavailable"),
    ("OpenEncodeSessionEx failed", "Graphics Card Encoder Busy"),
    ("Cannot load nv", "Graphics Card Encoder Unavailable"),
    ("DLL amfrt64.dll failed to open", "Graphics Card Encoder Unavailable"),
    ("Error creating a MFX session", "Graphics Card Encoder Unavailable"),
    ("Cannot allocate memory", "Out Of Memory"),
    ("out of memory", "Out Of Memory"),
    ("The system cannot find the file specified", "FFmpeg Not Found"),
    ("The system cannot find the path specified", "Folder Not Found"),
    ("Error reading trailer", DAMAGED),
];

pub(crate) const DAMAGED: &str = "File Is Damaged Or Incomplete";

/// Longer than this doesn't fit where errors are shown.
const LONGEST: usize = 90;

/// A few words for the screen from everything ffmpeg printed.
pub(crate) fn explain(text: &str) -> String {
    if let Some((_, words)) = KNOWN.iter().find(|(said, _)| text.contains(said)) {
        return words.to_string();
    }
    let line = cause(text);
    // "C:\clips\a.mp4: Invalid argument": what is wrong follows the path
    let line = match line.rsplit_once(": ") {
        Some((before, after)) if before.contains(['/', '\\']) && !after.is_empty() => after,
        _ => &line,
    };
    let line = line.trim_end_matches('.');
    if line.is_empty() {
        return "FFmpeg Stopped Unexpectedly".into();
    }
    shorten(line, LONGEST)
}

/// The line that names the cause, as ffmpeg put it, without its tags.
pub(crate) fn cause(text: &str) -> String {
    let mut lines = text.lines().map(untagged).filter(|l| !l.is_empty());
    let first = lines.clone().next().unwrap_or_default();
    lines.find(|l| !NOISE.iter().any(|n| l.starts_with(n))).unwrap_or(first).to_string()
}

/// "[hevc_nvenc @ 0x1f2] [enc:hevc_nvenc @ 0x3] No capable devices found" without the brackets. SVT-AV1 introduces itself
/// at length, whatever ffmpeg was told to print; only its complaints count.
fn untagged(line: &str) -> &str {
    let mut line = line.trim();
    while let Some((_, rest)) = line.strip_prefix('[').and_then(|l| l.split_once("] ")) {
        line = rest.trim_start();
    }
    match line.strip_prefix("Svt[").and_then(|l| l.split_once("]:")) {
        Some(("error" | "fatal", complaint)) => complaint.trim_start(),
        Some(_) => "",
        None => line,
    }
}

/// Cut at a word, never in the middle of one.
pub(crate) fn shorten(text: &str, longest: usize) -> String {
    if text.chars().count() <= longest {
        return text.to_string();
    }
    let cut: String = text.chars().take(longest).collect();
    cut.rsplit_once(' ').map_or(cut.as_str(), |(whole, _)| whole).trim_end_matches([',', ';', ':']).to_string()
}

const SHARING_VIOLATION: i32 = 32;

fn in_use(error: &Error) -> bool {
    if cfg!(windows) { error.raw_os_error() == Some(SHARING_VIOLATION) } else { matches!(error.kind(), ErrorKind::ResourceBusy | ErrorKind::ExecutableFileBusy) }
}

/// The same for what the system says about a file that is to be read. ffmpeg's words for that also stand for folders.
pub(crate) fn explain_reading(error: &Error) -> String {
    match error.kind() {
        _ if in_use(error) => "File In Use".into(),
        ErrorKind::PermissionDenied => "No Access".into(),
        ErrorKind::NotFound => "File Not Found".into(),
        _ => "Can't Read File".into(),
    }
}

/// And when something is saved.
pub(crate) fn explain_io(error: &Error) -> String {
    match error.kind() {
        _ if in_use(error) => "File In Use".into(),
        ErrorKind::PermissionDenied | ErrorKind::ReadOnlyFilesystem => "No Write Access".into(),
        ErrorKind::StorageFull | ErrorKind::QuotaExceeded => "Disk Full".into(),
        ErrorKind::NotFound => "Folder Not Found".into(),
        _ => "Can't Save File".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // what ffmpeg 9.1 and 8.1 really print with -loglevel error
    const NO_DEVICE: &str = "[h264_nvenc @ 000002894efc5f80] No capable devices found
[vost#0:0/h264_nvenc @ 000002894d27e980] [enc:h264_nvenc @ 000002894d1db700] Error while opening encoder - maybe incorrect parameters such as bit_rate, rate, width or height.
[vf#0:0 @ 000002894d2b1a80] Error sending frames to consumers: Generic error in an external library
[vf#0:0 @ 000002894d2b1a80] Task finished with error code: -542398533 (Generic error in an external library)
[out#0/null @ 000002894d1f41c0] Nothing was written into output file, because at least one of its streams received no packets.";

    #[test]
    fn says_the_cause_in_a_few_words() {
        let said = [
            (NO_DEVICE, "Graphics Card Encoder Unavailable"),
            ("[in#0 @ 01] moov atom not found\n[in#0 @ 02] Error opening input: Invalid data found when processing input", DAMAGED),
            ("[in#0 @ 01] Error opening input: No such file or directory\nError opening input file C:/a b/x.mp4.", "File Not Found"),
            ("[out#0/mp4 @ 01] Error opening output C:/x/y.mp4: Permission denied\nError opening output file C:/x/y.mp4.", "No Write Access"),
            ("[out#0/mp4 @ 01] Error opening output nofolder/x.mp4: No such file or directory", "Folder Not Found"),
            ("[mp4 @ 01] Error writing trailer: No space left on device", "Disk Full"),
            ("[webm @ 01] Only VP8 or VP9 or AV1 video and Vorbis or Opus audio and WebVTT subtitles are supported for WebM.", "This Format Can't Hold These Tracks"),
            ("", "FFmpeg Stopped Unexpectedly"),
        ];
        for (text, words) in said {
            assert_eq!(explain(text), words, "{text}");
        }
    }

    #[test]
    fn unknown_causes_lose_tags_and_paths_and_stay_short() {
        assert_eq!(explain("[libx264 @ 0x1] height not divisible by 2 (1x1)\n[vost#0:0 @ 0x2] Error while opening encoder - maybe"), "height not divisible by 2 (1x1)");
        assert_eq!(explain("C:\\Users\\me\\clip.mp4: Invalid argument"), "Invalid argument");
        let long = explain(&"words and more ".repeat(20));
        assert!(long.len() <= LONGEST && long.ends_with("more"), "{long}");
        // consequences alone are better than nothing
        assert_eq!(explain("Conversion failed!\n"), "Conversion failed!");
    }

    #[test]
    fn tells_reading_from_saving() {
        // not found, access denied, in use, a disk that fails
        let said = if cfg!(windows) { [2, 5, 32, 1117] } else { [2, 13, 16, 5] }.map(Error::from_raw_os_error);
        assert_eq!(said.each_ref().map(explain_reading), ["File Not Found", "No Access", "File In Use", "Can't Read File"]);
        assert_eq!(said.each_ref().map(explain_io), ["Folder Not Found", "No Write Access", "File In Use", "Can't Save File"]);
    }

    #[test]
    fn the_banner_never_explains_anything() {
        // the old player showed the first line there was; with only errors printed it is the cause
        assert_eq!(cause(NO_DEVICE), "No capable devices found");
        let banner = "Svt[info]: -------------------------------------------\nSvt[info]: SVT [version]:\tSVT-AV1 Encoder Lib v4.3.0\nSvt[warn]: TPL is disabled for aq_mode 0\n";
        let failed = "Svt[error]: Log2Tile rows/cols must be [0 - 6] \n[libsvtav1 @ 01] Error setting encoder parameters: bad parameter (0x80001005)";
        assert_eq!(explain(&format!("{banner}{failed}")), "Log2Tile rows/cols must be [0 - 6]");
        assert_eq!(explain(banner), "FFmpeg Stopped Unexpectedly");
    }
}
