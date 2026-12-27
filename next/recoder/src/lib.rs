//! Recoder: batch re-encoding of whole video files to H.265, H.264, AV1 or VP9.
//! Ported from shujaly's Recoder in their LosslessCut build (itself based on MUG // recoder).
//! No dependencies: ffmpeg and ffprobe do the work, this crate decides how to call them.

mod blur;
mod colour;
mod convert;
mod cut;
mod errors;
mod ffmpeg;
mod fit;
mod frame;
mod frames;
mod gif;
mod job;
mod loud;
mod merge;
mod mp4;
mod names;
mod probe;
mod reel;
mod sound;
mod upscale;

pub use blur::{blur, blurred_frame, BlurConfig, BlurEngine, BlurEvent, BlurOptions, BLOCK_SIZES, SVP_ALGORITHMS, SVP_PRESETS, WEIGHTINGS};
pub use convert::{convert, estimate_size, ConvertOptions, Event, Summary};
pub use cut::{cut, cut_file_name, cut_probed, timestamp, Container, CutOptions};
pub use ffmpeg::{find_tools, list_encoders, probe_hardware, HardwareResult, ToolSource, Tools};
pub use fit::{fit, fit_file_name, plan_fit, probe_fit, Clarity, Encoding, FitAction, FitEvent, FitOptions, FitPlan, FitPrefs, FitSource, Fitted, FIT_FPS, FIT_HEIGHTS};
pub use frame::{grab_frame, grab_small_frame, Picture};
pub use frames::{keyframes, keyframes_near, Keyframes};
pub use gif::{estimate_gif, gif, GifOptions, GifPrefs, GifQuality, GIF_FPS, GIF_HEIGHTS};
pub use job::{Canceller, OnCancel};
pub use loud::{loudness, Loudness, MOST_TRACKS};
pub use merge::{merge, merged, vertical, vertical_frame, MergeOptions, Part, VerticalOptions, MOST_PARTS, VERTICAL};
pub use mp4::mp4_length;
pub use names::{beside, file_name, unique_path, Scratch};
pub use probe::{audio_codec, audio_extension, count_tracks, describe_file, probe, probe_until, Audio, Colour, MediaInfo, Tracks, Video};
pub use reel::{Reel, Way};
pub use upscale::{upscale, upscaled_size, Scaler, UpscaleOptions};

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
        hardware: &["hevc_nvenc", "hevc_qsv", "hevc_amf", "hevc_vaapi", "hevc_videotoolbox"],
        soft_range: (34, 18),
        hard_range: (36, 19),
        container: ".mp4",
        extra: &[],
    },
    Codec {
        key: CodecKey::H264,
        name: "H.264 (AVC)",
        description: "Most Compatible",
        software: "libx264",
        hardware: &["h264_nvenc", "h264_qsv", "h264_amf", "h264_vaapi", "h264_videotoolbox"],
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
    fn sizes_and_times() {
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
