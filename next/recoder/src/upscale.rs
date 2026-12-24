//! Making a clip larger before it is uploaded: YouTube gives 4K more bits than 1080p, whatever is in it. Filters and
//! encoder arguments are those of Couleur Tweak Tips' upscaler (https://ctt.cx/video/ffmpeg/upscaling).

use std::path::{Path, PathBuf};

use crate::convert::audio_arguments;
use crate::ffmpeg::{worker, Tools};
use crate::job::{run_job, Canceller, QUIET, REPORT, TIMED};
use crate::names::{extended, sweep, unique_path, Kind, Work};
use crate::probe::{accept, probe, MediaInfo, Video};
use crate::{pick_encoder, CodecKey};

/// How new pixels are made up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scaler {
    Point,
    Lanczos,
    Spline36,
    Bicubic,
    Bilinear,
    Hqx,
    Xbr,
    /// a neural network, as a shader that has to be got first
    Fsrcnnx,
}

impl Scaler {
    pub const ALL: [Scaler; 8] =
        [Scaler::Point, Scaler::Lanczos, Scaler::Spline36, Scaler::Bicubic, Scaler::Bilinear, Scaler::Hqx, Scaler::Xbr, Scaler::Fsrcnnx];

    pub fn name(self) -> &'static str {
        match self {
            Scaler::Point => "Point",
            Scaler::Lanczos => "Lanczos",
            Scaler::Spline36 => "Spline36",
            Scaler::Bicubic => "Bicubic",
            Scaler::Bilinear => "Bilinear",
            Scaler::Hqx => "HQX",
            Scaler::Xbr => "XBR",
            Scaler::Fsrcnnx => "FSRCNNX",
        }
    }
}

#[derive(Clone, Debug)]
pub struct UpscaleOptions {
    pub source: PathBuf,
    pub scaler: Scaler,
    /// the shorter side of the result: 2160 for 4K, whichever way up the picture is
    pub lines: u32,
    /// H.264 or H.265
    pub codec: CodecKey,
    pub hardware: bool,
    /// usable encoders, from `probe_hardware`
    pub encoders: Vec<String>,
    /// `Scaler::Fsrcnnx` can't do without it
    pub shader: Option<PathBuf>,
    /// how loud each audio track is to be, see `MediaInfo::at_levels`
    pub levels: Vec<f32>,
    /// None: next to the source
    pub destination: Option<PathBuf>,
}

/// The size a picture gets, with an even number of pixels each way. None where it isn't any larger.
pub fn upscaled_size(width: u32, height: u32, lines: u32) -> Option<(u32, u32)> {
    let short = width.min(height);
    if short == 0 || lines <= short {
        return None;
    }
    let grown = |side: u32| ((f64::from(side) * f64::from(lines) / f64::from(short) / 2.0).round() as u32 * 2).max(2);
    Some((grown(width), grown(height)))
}

/// The encoder's arguments: hardly any loss, since YouTube encodes it all over again.
fn encoding(encoder: &str) -> Vec<&'static str> {
    match encoder {
        "h264_nvenc" | "hevc_nvenc" => vec!["-preset", "p7", "-rc", "vbr", "-b:v", "250M", "-cq", "18"],
        "h264_amf" => vec!["-quality", "quality", "-qp_i", "12", "-qp_p", "12", "-qp_b", "12"],
        "hevc_amf" => vec!["-quality", "quality", "-qp_i", "16", "-qp_p", "18", "-qp_b", "20"],
        "h264_qsv" => vec!["-preset", "veryslow", "-global_quality:v", "15"],
        "hevc_qsv" => vec!["-preset", "veryslow", "-global_quality:v", "18"],
        "h264_videotoolbox" | "hevc_videotoolbox" => vec!["-q:v", "80"],
        "libx265" => vec!["-preset", "slow", "-x265-params", "log-level=error:aq-mode=3", "-crf", "18"],
        _ => vec!["-preset", "slower", "-x264-params", "aq-mode=3", "-crf", "15"],
    }
}

/// The filters from the picture as it is to the one wanted. H.264 stays at 8 bits: hardly anything plays it with 10.
fn filters(options: &UpscaleOptions, video: &Video, (width, height): (u32, u32), encoder: &str) -> String {
    let deep = video.ten_bit() && options.codec != CodecKey::H264;
    let format = match (deep, encoder.starts_with("lib")) {
        (false, _) => "yuv420p",
        (true, true) => "yuv420p10le",
        (true, false) => "p010le",
    };
    let zscale = |name: &str| format!("zscale={width}:{height}:f={name},format={format}");
    // these make it so many times as large, and the rest is ordinary scaling
    let times = |name: &str| {
        let factor = options.lines.div_ceil(video.width.min(video.height).max(1)).clamp(2, 4);
        format!("{name}={factor},scale={width}:{height}:flags=lanczos:out_color_matrix=bt709:out_range=tv,format=yuv420p")
    };
    match options.scaler {
        Scaler::Point => zscale("point"),
        Scaler::Lanczos => zscale("lanczos"),
        Scaler::Spline36 => zscale("spline36"),
        Scaler::Bicubic => zscale("bicubic"),
        Scaler::Bilinear => zscale("bilinear"),
        Scaler::Hqx => times("hqx"),
        Scaler::Xbr => times("xbr"),
        Scaler::Fsrcnnx => {
            let shader = options.shader.as_deref().and_then(Path::file_name).unwrap_or_default().to_string_lossy();
            // it moves the picture to the card and back by itself; between hwupload and hwdownload ffmpeg 6 mixes frames up
            format!("format=yuv420p,libplacebo=w={width}:h={height}:custom_shader_path={shader}:format=yuv420p,format=yuv420p")
        }
    }
}

/// Makes a larger copy of a file, blocking until done. The original stays as it is.
pub fn upscale(tools: &Tools, options: &UpscaleOptions, cancel: &Canceller, on_fraction: &mut dyn FnMut(f64)) -> Result<MediaInfo, String> {
    let ffmpeg = tools.ffmpeg()?;
    let info = probe(tools, &options.source)?.at_levels(&options.levels);
    info.expect_whole()?;
    let video = info.picture()?;
    let size = upscaled_size(video.width, video.height, options.lines).ok_or_else(|| format!("Already {}p", video.width.min(video.height)))?;
    let shader = options.shader.as_deref().filter(|path| path.is_file());
    if options.scaler == Scaler::Fsrcnnx && shader.is_none() {
        return Err("FSRCNNX Shader Not Found".into());
    }
    let folder = options.destination.as_deref().or(options.source.parent()).unwrap_or(Path::new(""));
    let stem = options.source.file_stem().unwrap_or_default().to_string_lossy();
    let target = folder.join(extended(&stem, " - Upscaled") + ".mp4");
    sweep(folder);
    let work = Work::on(&target, Kind::Recode);
    let codec = options.codec.codec();

    let mut render = |encoder: &str| {
        let whole = |path: &Path| std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
        let mut run = worker(ffmpeg);
        run.args(QUIET);
        if options.scaler == Scaler::Fsrcnnx {
            run.args(["-init_hw_device", "vulkan"]);
            // in MVP.app ffmpeg has Vulkan beside it, but asks macOS for it by name alone, which doesn't look there
            if let Some(libraries) = ffmpeg.parent().and_then(Path::parent).map(|contents| contents.join("Frameworks")).filter(|dir| cfg!(target_os = "macos") && dir.is_dir()) {
                run.env("DYLD_LIBRARY_PATH", libraries);
            }
            if let Some(folder) = shader.and_then(Path::parent).filter(|f| !f.as_os_str().is_empty()) {
                // the filter can't be told a whole path without its colon being taken for something else
                run.current_dir(whole(folder));
            }
        }
        run.args(info.whole()).arg("-i").arg(whole(&info.path)).args(["-map", "0:V:0", "-vf", &filters(options, video, size, encoder), "-c:v", encoder]);
        run.args(TIMED).args(encoding(encoder));
        if matches!(options.scaler, Scaler::Hqx | Scaler::Xbr) {
            run.args(["-colorspace", "bt709"]);
        }
        run.args(audio_arguments(&info, ".mp4")).arg("-sn");
        if options.codec == CodecKey::H265 {
            // the label Apple devices ask for
            run.args(["-tag:v", "hvc1"]);
        }
        run.args(["-movflags", "+faststart"]).args(REPORT).arg(whole(&work));
        run_job(&mut run, info.duration, cancel, on_fraction)
    };
    let encoder = pick_encoder(codec, options.hardware, &options.encoders);
    let mut done = render(&encoder);
    if done.is_err() && !cancel.is_cancelled() && encoder != codec.software {
        // a graphics card may not take pictures as large as that
        done = render(codec.software);
    }
    done?;
    accept(tools, work, &unique_path(target), false, info.indexed_length())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shorter_side_gets_the_lines() {
        assert_eq!(upscaled_size(1920, 1080, 2160), Some((3840, 2160)));
        assert_eq!(upscaled_size(1080, 1920, 2160), Some((2160, 3840)));
        assert_eq!(upscaled_size(3440, 1440, 2160), Some((5160, 2160)));
        assert_eq!(upscaled_size(1366, 768, 2160), Some((3842, 2160)));
        assert_eq!(upscaled_size(3840, 2160, 2160), None);
        assert_eq!(upscaled_size(0, 0, 2160), None);
    }

    #[test]
    fn filters_make_the_size_and_a_format_the_encoder_takes() {
        let video = |height: u32, pix_fmt: &str| Video { width: height * 16 / 9, height, pix_fmt: pix_fmt.into(), ..Video::default() };
        let of = |scaler, codec, video: &Video, encoder: &str| {
            let options = UpscaleOptions {
                source: "a.mp4".into(),
                scaler,
                lines: 2160,
                codec,
                hardware: true,
                encoders: Vec::new(),
                shader: Some("C:/some folder/FSRCNNX.glsl".into()),
                levels: Vec::new(),
                destination: None,
            };
            filters(&options, video, (3840, 2160), encoder)
        };
        let (plain, deep) = (video(1080, "yuv420p"), video(1080, "yuv420p10le"));
        assert_eq!(of(Scaler::Point, CodecKey::H264, &deep, "h264_nvenc"), "zscale=3840:2160:f=point,format=yuv420p");
        assert!(of(Scaler::Lanczos, CodecKey::H265, &deep, "hevc_nvenc").ends_with("format=p010le"));
        assert!(of(Scaler::Lanczos, CodecKey::H265, &deep, "libx265").ends_with("format=yuv420p10le"));
        assert!(of(Scaler::Hqx, CodecKey::H264, &plain, "libx264").starts_with("hqx=2,scale=3840:2160"));
        assert!(of(Scaler::Xbr, CodecKey::H264, &video(1440, ""), "libx264").starts_with("xbr=2,"));
        assert!(of(Scaler::Xbr, CodecKey::H264, &video(480, ""), "libx264").starts_with("xbr=4,"));
        assert!(of(Scaler::Fsrcnnx, CodecKey::H264, &plain, "libx264").contains("custom_shader_path=FSRCNNX.glsl:"));
    }
}
