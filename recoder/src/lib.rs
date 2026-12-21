//! Recoder: batch re-encoding of whole video files to H.265, H.264, AV1 or VP9.
//! Ported from shujaly's Recoder in their LosslessCut build (itself based on MUG // recoder).
//! No dependencies: ffmpeg and ffprobe do the work, this crate decides how to call them.

mod convert;
mod cut;
mod ffmpeg;
mod fit;

pub use convert::{convert, estimate_size, Canceller, ConvertOptions, Event, Summary};
pub use fit::{fit, fit_file_name, plan_fit, probe_fit, Clarity, Encoding, FitPrefs, FitSource, FIT_FPS, FIT_HEIGHTS, FitAction, FitEvent, FitOptions, FitPlan, Fitted};
pub use cut::{audio_codec, audio_extension, count_tracks, cut, cut_file_name, keyframes, timestamp, Container, CutOptions, Keyframes, Tracks};
pub use ffmpeg::{
    describe_file, expand_paths, find_tools, list_encoders, probe_hardware, HardwareResult, ToolSource, Tools,
};

use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CodecKey {
    H265,
    H264,
    Av1,
    Vp9,
}

#[derive(Debug)]
pub struct Codec {
    pub key: CodecKey,
    /// short name shown in the codec list
    pub name: &'static str,
    pub description: &'static str,
    pub software: &'static str,
    /// graphics-card encoders, most preferred first
    pub hardware: &'static [&'static str],
    /// encoder quality value at slider 0 and at slider 100
    pub soft_range: (i32, i32),
    pub hard_range: (i32, i32),
    /// preferred output extension
    pub container: &'static str,
    /// always-on encoder arguments
    pub extra: &'static [&'static str],
}

pub static CODECS: [Codec; 4] = [
    Codec {
        key: CodecKey::H265,
        name: "H.265 (HEVC)",
        description: "Efficient",
        software: "libx265",
        hardware: &["hevc_nvenc", "hevc_qsv", "hevc_amf", "hevc_vaapi"],
        soft_range: (34, 18),
        hard_range: (36, 19),
        container: ".mp4",
        extra: &[],
    },
    Codec {
        key: CodecKey::H264,
        name: "H.264 (AVC)",
        description: "Most compatible",
        software: "libx264",
        hardware: &["h264_nvenc", "h264_qsv", "h264_amf", "h264_vaapi"],
        soft_range: (30, 16),
        hard_range: (32, 17),
        container: ".mp4",
        extra: &[],
    },
    Codec {
        key: CodecKey::Av1,
        name: "AV1",
        description: "Smallest, slowest",
        software: "libsvtav1",
        hardware: &["av1_nvenc", "av1_qsv", "av1_amf"],
        soft_range: (45, 24),
        hard_range: (45, 24),
        container: ".mp4",
        extra: &[],
    },
    Codec {
        key: CodecKey::Vp9,
        name: "VP9",
        description: "Web",
        software: "libvpx-vp9",
        hardware: &["vp9_qsv"],
        soft_range: (42, 24),
        hard_range: (42, 24),
        container: ".webm",
        extra: &["-b:v", "0", "-row-mt", "1"],
    },
];

impl CodecKey {
    pub fn codec(self) -> &'static Codec {
        CODECS.iter().find(|c| c.key == self).expect("every key has a codec")
    }
}

pub const VIDEO_SUFFIXES: [&str; 16] = [
    ".mp4", ".mkv", ".mov", ".avi", ".webm", ".m4v", ".wmv", ".flv", ".mpg", ".mpeg", ".ts", ".m2ts", ".mts", ".3gp",
    ".ogv", ".vob",
];

/// Lowercased extension with its dot, e.g. ".mkv", or "" when there is none.
pub(crate) fn ext_of(path: &Path) -> String {
    path.extension().map(|e| format!(".{}", e.to_string_lossy().to_lowercase())).unwrap_or_default()
}

pub fn is_video_path(path: &Path) -> bool {
    VIDEO_SUFFIXES.contains(&ext_of(path).as_str())
}

pub fn quality_word(value: u8) -> &'static str {
    const WORDS: [(u8, &str); 5] = [
        (0, "Much smaller file"),
        (25, "Smaller file"),
        (45, "Balanced"),
        (65, "High quality"),
        (85, "Very high quality"),
    ];
    WORDS.iter().rev().find(|(threshold, _)| value >= *threshold).map_or(WORDS[0].1, |w| w.1)
}

/// Graphics-card encoders this ffmpeg build lists for a codec (vaapi is Linux only).
pub fn offered_hardware(codec: &Codec, listed: &[String], is_windows: bool) -> Vec<&'static str> {
    codec
        .hardware
        .iter()
        .copied()
        .filter(|name| listed.iter().any(|l| l == name) && !(is_windows && name.ends_with("_vaapi")))
        .collect()
}

/// Choose the best encoder available for this codec.
pub fn pick_encoder(codec: &Codec, use_hardware: bool, encoders: &[String]) -> &'static str {
    if use_hardware {
        if let Some(found) = codec.hardware.iter().find(|c| encoders.iter().any(|e| e == *c)) {
            return found;
        }
    }
    codec.software
}

/// Map the 0-100 slider onto the encoder's own quality scale.
pub fn quality_value(codec: &Codec, slider: u8, hardware: bool) -> i32 {
    let (low, high) = if hardware { codec.hard_range } else { codec.soft_range };
    (low as f64 + (high - low) as f64 * (slider.min(100) as f64 / 100.0)).round() as i32
}

pub fn human_size(size: u64) -> String {
    let s = size as f64;
    if size >= 1 << 30 {
        format!("{:.2} GB", s / (1u64 << 30) as f64)
    } else if size >= 1 << 20 {
        format!("{:.1} MB", s / (1u64 << 20) as f64)
    } else {
        format!("{:.0} kB", s / 1024.0)
    }
}

/// Seconds remaining, or None while the guess would still be noise.
pub fn estimate(spent: f64, fraction: Option<f64>) -> Option<f64> {
    let fraction = fraction.filter(|f| *f >= 0.05)?;
    if spent < 2.0 {
        return None;
    }
    let remaining = spent / fraction - spent;
    (remaining >= 2.0).then_some(remaining)
}

pub fn clock(seconds: f64) -> String {
    let s = seconds.max(0.0).floor() as u64;
    if s >= 3600 {
        format!("{}h {}m", s / 3600, (s % 3600) / 60)
    } else if s >= 60 {
        format!("{}m {:02}s", s / 60, s % 60)
    } else {
        format!("{s}s")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slider_maps_onto_encoder_scale() {
        let h265 = CodecKey::H265.codec();
        assert_eq!(quality_value(h265, 0, false), 34);
        assert_eq!(quality_value(h265, 100, false), 18);
        assert_eq!(quality_value(h265, 50, false), 26);
        assert_eq!(quality_value(h265, 100, true), 19);
    }

    #[test]
    fn picks_hardware_only_when_usable() {
        let h264 = CodecKey::H264.codec();
        let usable = vec!["libx264".to_string(), "h264_qsv".to_string()];
        assert_eq!(pick_encoder(h264, true, &usable), "h264_qsv");
        assert_eq!(pick_encoder(h264, false, &usable), "libx264");
        assert_eq!(pick_encoder(h264, true, &[]), "libx264");
    }

    #[test]
    fn vaapi_hidden_on_windows() {
        let listed = vec!["hevc_vaapi".to_string(), "hevc_nvenc".to_string()];
        assert_eq!(offered_hardware(CodecKey::H265.codec(), &listed, true), ["hevc_nvenc"]);
        assert_eq!(offered_hardware(CodecKey::H265.codec(), &listed, false), ["hevc_nvenc", "hevc_vaapi"]);
    }

    #[test]
    fn words_and_formatting() {
        assert_eq!(quality_word(0), "Much smaller file");
        assert_eq!(quality_word(64), "Balanced");
        assert_eq!(quality_word(100), "Very high quality");
        assert_eq!(human_size(2048), "2 kB");
        assert_eq!(human_size(5 * 1024 * 1024), "5.0 MB");
        assert_eq!(human_size(3 << 30), "3.00 GB");
        assert_eq!(clock(59.9), "59s");
        assert_eq!(clock(65.0), "1m 05s");
        assert_eq!(clock(3720.0), "1h 2m");
        assert_eq!(estimate(10.0, Some(0.5)), Some(10.0));
        assert_eq!(estimate(1.0, Some(0.5)), None);
        assert_eq!(estimate(10.0, Some(0.01)), None);
    }

    #[test]
    fn recognises_video_files() {
        assert!(is_video_path(Path::new("C:/a/clip.MKV")));
        assert!(!is_video_path(Path::new("C:/a/notes.txt")));
        assert!(!is_video_path(Path::new("C:/a/noext")));
    }
}
