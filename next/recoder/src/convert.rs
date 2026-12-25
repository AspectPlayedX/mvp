//! Re-encoding whole files, one after another.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::colour::{for_every_screen, Filters};
use crate::cut::MP4_LIKE;
use crate::errors::{explain, explain_io};
use crate::ffmpeg::{command, run_until, worker, Tools};
pub(crate) use crate::job::Canceller;
use crate::job::{run_job, QUIET, REPORT, TIMED};
use crate::names::{extended, file_size, same_path, sweep, unique_path, Kind, Scratch, Work};
use crate::probe::{accept, keeps_subtitles, probe, probe_until, Audio, MediaInfo, Video};
use crate::sound::{self, Sound};
use crate::{ext_of, pick_encoder, quality_value, Codec, CodecKey};

/// Our quality values are on the scale of the software encoder, which most graphics cards share. Two families count AV1
/// and VP9 differently, and Apple's counts the other way round.
pub(crate) fn on_scale_of(encoder: &str, value: i32) -> i32 {
    match encoder {
        // 0-255 instead of 0-63
        "av1_amf" => (value * 4).min(255),
        // 1-51 for every codec
        "av1_qsv" | "vp9_qsv" => (value * 51 + 31) / 63,
        // 1-100, and more is better
        "h264_videotoolbox" | "hevc_videotoolbox" => (110 - value * 9 / 4).clamp(1, 100),
        _ => value,
    }
}

/// Different encoder families spell 'quality' differently.
pub(crate) fn quality_arguments(encoder: &str, value: i32) -> Vec<String> {
    let v = on_scale_of(encoder, value).to_string();
    let args: Vec<&str> = if encoder.ends_with("_nvenc") {
        vec!["-rc", "vbr", "-cq", &v, "-b:v", "0", "-preset", "p5"]
    } else if encoder.ends_with("_qsv") {
        vec!["-global_quality", &v, "-preset", "medium"]
    } else if encoder.ends_with("_amf") {
        vec!["-rc", "cqp", "-qp_i", &v, "-qp_p", &v, "-quality", "balanced"]
    } else if encoder.ends_with("_vaapi") {
        vec!["-rc_mode", "CQP", "-qp", &v]
    } else if encoder.ends_with("_videotoolbox") {
        vec!["-q:v", &v]
    } else if encoder == "libsvtav1" {
        vec!["-crf", &v, "-preset", "6"]
    } else if encoder == "libvpx-vp9" {
        vec!["-crf", &v, "-deadline", "good", "-cpu-used", "2"]
    } else {
        vec!["-crf", &v, "-preset", "medium"]
    };
    args.into_iter().map(String::from).collect()
}

/// Can this file type hold the track as it is?
fn holds(container: &str, track: &Audio) -> bool {
    match container {
        ".webm" => ["opus", "vorbis"].contains(&track.codec.as_str()),
        c if MP4_LIKE.contains(&c) => ["aac", "mp3", "ac3", "eac3", "alac", "flac", "opus"].contains(&track.codec.as_str()),
        _ => true,
    }
}

/// Every track, untouched when the container allows it and re-encoded when not.
pub(crate) fn audio_arguments(info: &MediaInfo, container: &str) -> Vec<String> {
    if info.audio.is_empty() {
        return vec!["-an".into()];
    }
    let mut a: Vec<String> = ["-map", "0:a", "-c:a", "copy"].map(String::from).to_vec();
    a.extend(sound::louder(info, container, (0.0, f64::INFINITY)));
    for (i, track) in info.audio.iter().enumerate().filter(|(_, t)| t.as_recorded() && !holds(container, t)) {
        let (encoder, kbps) = sound::encoder(container, track.channels);
        a.extend([format!("-c:a:{i}"), encoder.into(), format!("-b:a:{i}"), format!("{kbps}k")]);
        if encoder == "libopus" {
            // it refuses surround sound in the order that AC-3 has it
            a.extend([format!("-filter:a:{i}"), "aformat=channel_layouts=7.1|5.1|stereo|mono".into()]);
        }
    }
    a.extend(sound::names(&info.audio));
    a
}

/// Bits per second the audio will take in the output.
fn audio_rate(info: &MediaInfo, container: &str) -> f64 {
    let encoded = |t: &Audio| f64::from(sound::encoder(container, t.channels).1) * 1000.0;
    // shortcut: copied audio whose file states no bitrate (common in mkv) is taken as 128 kb/s; fine for an estimate
    info.audio.iter().map(|t| if t.as_recorded() && holds(container, t) { t.bitrate.unwrap_or(128_000.0) } else { encoded(t) }).sum()
}

/// Keep 10-bit video at 10 bits where the target codec can hold it. Forcing everything to 8-bit would quietly degrade
/// a 10-bit recording, which is exactly what a lot of screen and game capture produces these days.
fn pixel_format(video: &Video, codec: &Codec, encoder: &str) -> &'static str {
    let supports_ten_bit = matches!(codec.key, CodecKey::H265 | CodecKey::Av1 | CodecKey::Vp9);
    if !(video.ten_bit() && supports_ten_bit) {
        "yuv420p"
    } else if encoder == codec.software {
        "yuv420p10le"
    } else {
        "p010le"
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

/// How one file is re-encoded, whichever encoder ends up doing it.
struct Recipe<'a> {
    info: &'a MediaInfo,
    video: &'a Video,
    codec: &'static Codec,
    slider: u8,
    filters: Filters,
}

impl<'a> Recipe<'a> {
    fn new(tools: &Tools, info: &'a MediaInfo, codec: &'static Codec, slider: u8) -> Result<Recipe<'a>, String> {
        let video = info.picture()?;
        // H.264 can't say in a way players understand that it is HDR
        let filters = if codec.key == CodecKey::H264 { Filters::needed_for(tools, video) } else { Filters::default() };
        Ok(Recipe { info, video, codec, slider, filters })
    }

    /// The picture's own options. ffmpeg turns it upright by itself, and labels the colours as the source did.
    fn picture(&self, encoder: &str) -> Vec<String> {
        let v = self.video;
        let mut a: Vec<String> = ["-map", "0:V:0", "-c:v", encoder].map(String::from).to_vec();
        a.extend(quality_arguments(encoder, quality_value(self.codec, self.slider, encoder != self.codec.software)));
        a.extend(self.codec.extra.iter().map(|s| s.to_string()));
        if self.codec.key == CodecKey::H264 && v.colour.is_hdr() {
            let (even_width, even_height) = (v.width & !1, v.height & !1);
            a.extend(["-vf".into(), for_every_screen(v, self.filters, even_width, even_height, "yuv420p").join(",")]);
        } else {
            if v.width % 2 == 1 || v.height % 2 == 1 {
                // these codecs count in pairs of pixels
                a.extend(["-vf", "crop=trunc(iw/2)*2:trunc(ih/2)*2"].map(String::from));
            }
            a.extend(["-pix_fmt", pixel_format(v, self.codec, encoder)].map(String::from));
        }
        a.extend(TIMED.map(String::from));
        a
    }

    fn arguments(&self, target: &Path, encoder: &str, heard: Option<&[usize]>) -> Vec<OsString> {
        let container = ext_of(target);
        let is_mp4_like = MP4_LIKE.contains(&container.as_str());
        let mut a: Vec<OsString> = QUIET.map(OsString::from).to_vec();
        if encoder != self.codec.software {
            // the graphics card reads the source too, to spare the processor
            a.extend(["-hwaccel", "auto"].map(OsString::from));
        }
        a.extend(self.info.whole().into_iter().map(OsString::from));
        a.push("-i".into());
        a.push(self.info.path.clone().into());
        a.extend(self.picture(encoder).into_iter().map(OsString::from));
        match heard {
            Some(tracks) => {
                let (encoder, kbps) = sound::encoder(&container, 2);
                a.extend(Sound::choose(self.info, tracks, kbps, |t| holds(&container, t)).arguments(0, (0.0, f64::INFINITY), encoder));
            }
            None => a.extend(audio_arguments(self.info, &container).into_iter().map(OsString::from)),
        }
        let mut push = |items: &[&str]| a.extend(items.iter().map(OsString::from));
        push(if keeps_subtitles(&container) { &["-map", "0:s?", "-c:s", "copy"] } else { &["-sn"] });
        if self.codec.key == CodecKey::H265 && is_mp4_like {
            // the label Apple devices ask for
            push(&["-tag:v", "hvc1"]);
        }
        if is_mp4_like {
            push(&["-movflags", "+faststart"]);
        }
        push(&REPORT);
        a.push(target.into());
        a
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Started { index: usize, encoder: String },
    Progress { index: usize, fraction: f64 },
    /// what was written, looked at afterwards, or a few words about what went wrong
    Finished { index: usize, result: Result<MediaInfo, String> },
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
    /// audio tracks to hear in the result, counted from 0 and mixed into one; None keeps every track
    pub heard: Option<Vec<usize>>,
    /// how loud each track is to be, see `MediaInfo::at_levels`
    pub levels: Vec<f32>,
    /// output folder, or None for the same folder as each original
    pub destination: Option<PathBuf>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Summary {
    pub succeeded: usize,
    pub failed: usize,
    pub cancelled: bool,
}

/// Converts the files one after another, blocking until done. `on_event` reports progress back to the UI.
/// The originals are never touched; giving a result its original's name is up to the caller, who has a Recycle Bin.
pub fn convert(tools: &Tools, options: &ConvertOptions, cancel: &Canceller, mut on_event: impl FnMut(Event)) -> Summary {
    let mut summary = Summary { succeeded: 0, failed: 0, cancelled: false };
    let mut encoder = pick_encoder(options.codec.codec(), options.hardware, &options.encoders);
    for (index, source) in options.sources.iter().enumerate() {
        if cancel.is_cancelled() {
            break;
        }
        let result = convert_one(tools, options, source, &mut encoder, cancel, &mut |encoder, fraction| {
            on_event(match encoder {
                Some(encoder) => Event::Started { index, encoder: encoder.into() },
                None => Event::Progress { index, fraction },
            });
        });
        if cancel.is_cancelled() && result.is_err() {
            break;
        }
        if result.is_ok() {
            summary.succeeded += 1;
        } else {
            summary.failed += 1;
        }
        on_event(Event::Finished { index, result });
    }
    summary.cancelled = cancel.is_cancelled();
    summary
}

/// Where the result goes: under the original's name when that is free, else with something added.
fn target_for(source: &Path, codec: &Codec, destination: Option<&Path>) -> PathBuf {
    let container = output_container(codec, source);
    let stem = source.file_stem().unwrap_or_default().to_string_lossy();
    let folder = destination.filter(|d| !d.as_os_str().is_empty()).or(source.parent()).unwrap_or(Path::new(""));
    let target = folder.join(format!("{stem}{container}"));
    unique_path(if same_path(&target, source) { folder.join(extended(&stem, " (converted)") + container) } else { target })
}

type Report<'a> = &'a mut dyn FnMut(Option<&str>, f64);

/// `encoder` changes when the graphics card fails, and stays so for the files after this one.
fn convert_one(tools: &Tools, options: &ConvertOptions, source: &Path, encoder: &mut &'static str, cancel: &Canceller, report: Report) -> Result<MediaInfo, String> {
    let codec = options.codec.codec();
    let ffmpeg = tools.ffmpeg()?;
    let info = probe(tools, source)?.at_levels(&options.levels);
    info.expect_whole()?;
    let recipe = Recipe::new(tools, &info, codec, options.slider)?;
    let target = target_for(source, codec, options.destination.as_deref());
    if let Some(folder) = target.parent().filter(|d| !d.as_os_str().is_empty()) {
        fs::create_dir_all(folder).map_err(|e| explain_io(&e))?;
        sweep(folder);
    }
    let work = Work::on(&target, Kind::Recode);
    let mut encode = |encoder: &str| {
        report(Some(encoder), 0.0);
        run_job(worker(ffmpeg).args(recipe.arguments(&work, encoder, options.heard.as_deref())), info.duration, cancel, &mut |f| report(None, f))
    };
    let mut done = encode(encoder);
    if done.is_err() && !cancel.is_cancelled() && *encoder != codec.software {
        // A graphics-card encoder can fail on a particular file even when it works in general.
        *encoder = codec.software;
        done = encode(encoder);
    }
    done?;
    // its name may have been taken since
    accept(tools, work, &unique_path(target), false, info.indexed_length())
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

/// Guess the converted file's size by encoding a few seconds with exactly these settings and scaling up.
/// Costs about as much as converting six seconds of the video. Until it ends or is cancelled, the file can't be moved or
/// deleted.
pub fn estimate_size(tools: &Tools, source: &Path, codec: CodecKey, slider: u8, encoder: &str, cancel: &Canceller) -> Result<u64, String> {
    let ffmpeg = tools.ffmpeg()?;
    let info = probe_until(tools, source, cancel)?;
    let duration = info.known_length()?;
    let recipe = Recipe::new(tools, &info, codec.codec(), slider)?;
    let container = output_container(codec.codec(), source);
    let scratch = Scratch::new().map_err(|e| explain_io(&e))?;
    let sample = scratch.join(format!("sample{container}"));
    let (starts, length) = sample_plan(duration);
    let mut bytes = 0;
    for start in &starts {
        let mut args = QUIET.map(OsString::from).to_vec();
        args.extend(["-ss", &format!("{start:.3}"), "-t", &format!("{length:.3}"), "-i"].map(OsString::from));
        args.push(source.into());
        args.extend(recipe.picture(encoder).into_iter().map(OsString::from));
        args.extend(["-an".into(), "-sn".into(), sample.clone().into()]);
        let ran = run_until(command(ffmpeg).args(&args), Duration::from_secs(300), cancel)?;
        if ran.code != Some(0) {
            return Err(explain(&ran.stderr));
        }
        bytes += file_size(&sample);
    }
    let video_rate = bytes as f64 / (starts.len() as f64 * length);
    Ok(((video_rate + audio_rate(&info, container) / 8.0) * duration) as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(path: &str, audio: &[&str], pix_fmt: &str) -> MediaInfo {
        MediaInfo {
            path: path.into(),
            video: Some(Video { width: 1920, height: 1080, pix_fmt: pix_fmt.into(), ..Video::default() }),
            audio: audio.iter().map(|codec| Audio { codec: codec.to_string(), ..Audio::default() }).collect(),
            ..MediaInfo::default()
        }
    }

    fn arguments(info: &MediaInfo, target: &str, codec: CodecKey, encoder: &str, slider: u8, heard: Option<&[usize]>) -> String {
        let recipe = Recipe { info, video: info.video.as_ref().unwrap(), codec: codec.codec(), slider, filters: Filters::default() };
        recipe.arguments(Path::new(target), encoder, heard).iter().map(|a| a.to_string_lossy()).collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn quality_is_on_each_encoders_own_scale() {
        let av1 = CodecKey::Av1.codec();
        let at = |encoder: &str, slider: u8| quality_arguments(encoder, quality_value(av1, slider, true)).join(" ");
        // the scales as `ffmpeg -h encoder=` gives them: nvenc 0-63, amf 0-255, and 1-51 for all of qsv
        assert!(at("av1_nvenc", 0).contains("-cq 45 ") && at("av1_nvenc", 100).contains("-cq 24 "));
        assert!(at("av1_amf", 0).contains("-qp_i 180 -qp_p 180") && at("av1_amf", 100).contains("-qp_i 96 -qp_p 96"));
        assert!(at("av1_qsv", 0).contains("-global_quality 36 ") && at("av1_qsv", 100).contains("-global_quality 19 "));
        assert_eq!((on_scale_of("hevc_amf", 36), on_scale_of("h264_qsv", 17), on_scale_of("vp9_qsv", 42)), (36, 17, 34));
        // videotoolbox 1-100, the other way round
        assert_eq!((on_scale_of("hevc_videotoolbox", 36), on_scale_of("hevc_videotoolbox", 19), on_scale_of("h264_videotoolbox", 17)), (29, 68, 72));
        assert_eq!(quality_arguments("h264_videotoolbox", 32).join(" "), "-q:v 38");
    }

    #[test]
    fn samples_spread_over_long_videos() {
        assert_eq!(sample_plan(5.0), (vec![0.0], 5.0));
        let (starts, length) = sample_plan(100.0);
        assert_eq!((starts, length), (vec![19.0, 49.0, 79.0], 2.0));
    }

    #[test]
    fn audio_rates() {
        let mut copied = info("in.mp4", &["aac"], "yuv420p");
        assert_eq!(audio_rate(&copied, ".mp4"), 128_000.0);
        copied.audio[0].bitrate = Some(320_000.0);
        assert_eq!(audio_rate(&copied, ".mp4"), 320_000.0);
        assert_eq!(audio_rate(&info("in.mov", &["pcm_s16le", "aac"], "yuv420p"), ".mp4"), 192_000.0 + 128_000.0);
        assert_eq!(audio_rate(&info("in.mp4", &["aac"], "yuv420p"), ".webm"), 160_000.0);
        assert_eq!(audio_rate(&info("in.mp4", &[], "yuv420p"), ".mp4"), 0.0);
    }

    #[test]
    fn hevc_to_mp4_with_nvenc() {
        let s = arguments(&info("in.mov", &["pcm_s16le"], "yuv420p10le"), "out.mp4", CodecKey::H265, "hevc_nvenc", 100, None);
        assert!(s.starts_with("-hide_banner -nostdin -loglevel error -y -hwaccel auto -i in.mov -map 0:V:0 -c:v hevc_nvenc -rc vbr -cq 19"), "{s}");
        assert!(s.contains("-pix_fmt p010le"));
        assert!(s.contains("-tag:v hvc1"));
        assert!(s.contains("-map 0:a -c:a copy -c:a:0 aac -b:a:0 192k"));
        assert!(s.contains("-sn -tag:v hvc1 -movflags +faststart"));
        assert!(s.ends_with("-progress pipe:1 -nostats out.mp4"));
    }

    #[test]
    fn mkv_keeps_subtitles_and_audio() {
        let s = arguments(&info("in.mkv", &["dts"], "yuv420p"), "out.mkv", CodecKey::Av1, "libsvtav1", 0, None);
        assert!(s.contains("-map 0:s?"));
        assert!(s.contains("-crf 45 -preset 6"));
        assert!(s.contains("-pix_fmt yuv420p "));
        assert!(s.contains("-map 0:a -c:a copy -map 0:s? -c:s copy"), "{s}");
        assert!(!s.contains("faststart") && !s.contains("hwaccel"));
    }

    #[test]
    fn each_track_is_copied_or_not_by_itself() {
        let s = arguments(&info("in.mkv", &["aac", "vorbis"], "yuv420p"), "out.mp4", CodecKey::H264, "libx264", 50, None);
        assert!(s.contains("-c:a copy -c:a:1 aac -b:a:1 192k") && !s.contains("-c:a:0"), "{s}");
    }

    #[test]
    fn only_what_is_heard_when_asked() {
        let two = info("in.mkv", &["aac", "opus"], "yuv420p");
        let mixed = arguments(&two, "out.mp4", CodecKey::H264, "libx264", 50, Some(&[0, 1]));
        assert!(mixed.contains("amix=inputs=2") && mixed.contains("-map [sound] -c:a aac -b:a 192k") && !mixed.contains("0:a -c:a"), "{mixed}");
        let one = arguments(&two, "out.webm", CodecKey::Vp9, "libvpx-vp9", 50, Some(&[1]));
        assert!(one.contains("-map 0:a:1 -c:a copy"), "{one}");
        let other = arguments(&two, "out.webm", CodecKey::Vp9, "libvpx-vp9", 50, Some(&[0]));
        assert!(other.contains("-map [sound] -c:a libopus -b:a 160k"), "{other}");
    }

    #[test]
    fn vp9_goes_to_webm() {
        let codec = CodecKey::Vp9.codec();
        assert_eq!(output_container(codec, Path::new("a.mkv")), ".webm");
        assert_eq!(output_container(CodecKey::H264.codec(), Path::new("a.MKV")), ".mkv");
        assert_eq!(output_container(CodecKey::H264.codec(), Path::new("a.avi")), ".mp4");
        let s = arguments(&info("a.mp4", &["aac"], "yuv420p"), "a.webm", CodecKey::Vp9, "libvpx-vp9", 50, None);
        assert!(s.contains("-b:v 0 -row-mt 1"));
        assert!(s.contains("-c:a:0 libopus -b:a:0 160k"));
        assert!(!s.contains(" -an "));
        let silent = arguments(&info("a.mp4", &[], "yuv420p"), "a.webm", CodecKey::Vp9, "libvpx-vp9", 50, None);
        assert!(silent.contains("-an"));
    }

    #[test]
    fn eight_bit_targets_stay_eight_bit() {
        let ten = Video { pix_fmt: "yuv420p10le".into(), ..Video::default() };
        assert_eq!(pixel_format(&ten, CodecKey::H264.codec(), "libx264"), "yuv420p");
        assert_eq!(pixel_format(&ten, CodecKey::H265.codec(), "libx265"), "yuv420p10le");
        assert_eq!(pixel_format(&ten, CodecKey::H265.codec(), "hevc_amf"), "p010le");
        assert_eq!(pixel_format(&Video { pix_fmt: "yuv420p".into(), ..Video::default() }, CodecKey::H265.codec(), "libx265"), "yuv420p");
    }

    #[test]
    fn odd_sizes_lose_a_line() {
        let mut odd = info("in.mp4", &[], "yuv420p");
        odd.video.as_mut().unwrap().height = 719;
        assert!(arguments(&odd, "out.mp4", CodecKey::H264, "libx264", 50, None).contains("-vf crop=trunc(iw/2)*2:trunc(ih/2)*2 -pix_fmt yuv420p"));
    }

    #[test]
    fn hdr_is_toned_down_only_for_h264() {
        let mut hdr = info("in.mp4", &[], "yuv420p10le");
        hdr.video.as_mut().unwrap().colour.transfer = "smpte2084".into();
        let recipe = |codec: CodecKey| Recipe { info: &hdr, video: hdr.video.as_ref().unwrap(), codec: codec.codec(), slider: 50, filters: Filters::ALL };
        assert!(recipe(CodecKey::H264).picture("libx264").join(" ").contains("tonemap"));
        let hevc = recipe(CodecKey::H265).picture("libx265").join(" ");
        assert!(!hevc.contains("tonemap") && hevc.contains("yuv420p10le"), "{hevc}");
    }
}
