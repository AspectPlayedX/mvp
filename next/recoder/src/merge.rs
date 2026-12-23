//! Making one video out of parts: clips, or stretches of clips, one after another; and an upright one out of a piece of
//! the picture. Parts differ in size, frame rate, colours and sound, so everything is encoded, once and with hardly any
//! loss, instead of only working for clips that happen to match.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::colour::{for_every_screen, Filters};
use crate::convert::quality_arguments;
use crate::errors::DAMAGED;
use crate::ffmpeg::{worker, Tools};
use crate::frames::{stretch, Stretch, GAP};
use crate::job::{run_job, Canceller, QUIET, REPORT, TIMED};
use crate::names::{sweep, unique_path, Kind, Work};
use crate::probe::{accept, probe, MediaInfo, Video};
use crate::sound::{mix, voices};
use crate::{pick_encoder, quality_value, CodecKey};

/// Every part is read twice, for its picture and for its sound, all at once.
pub const MOST_PARTS: usize = 24;
/// From so many on, each gets less of the machine to itself.
const MANY: usize = 5;
/// The size of an upright video: what TikTok, Shorts and Reels ask for.
pub const VERTICAL: (u32, u32) = (1080, 1920);
/// And they show no more frames per second than this.
const VERTICAL_FPS: f64 = 60.0;
/// On the scale of 0 to 100 that re-encoding has.
const QUALITY: u8 = 85;

/// A clip, or a stretch of one.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Part {
    pub source: PathBuf,
    /// only from here to there, by the same rule as an exact cut: the frame on screen at the first is the first one
    pub range: Option<(f64, f64)>,
    /// audio tracks, counted from 0 and mixed into one
    pub heard: Vec<usize>,
    /// how loud each track is to be, see `MediaInfo::at_levels`
    pub levels: Vec<f32>,
}

#[derive(Clone, Debug)]
pub struct MergeOptions {
    /// in the order they are shown in
    pub parts: Vec<Part>,
    /// " (2)" is added when that is taken
    pub target: PathBuf,
    pub hardware: bool,
    /// usable encoders, from `probe_hardware`
    pub encoders: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct VerticalOptions {
    pub part: Part,
    /// where the frame sits, from 0, the left or the top, to 1
    pub at: f64,
    pub target: PathBuf,
    pub hardware: bool,
    pub encoders: Vec<String>,
}

/// How much of a picture's width and height a 9:16 frame takes, as large as it goes. None for one of that shape already.
pub fn vertical_frame(width: u32, height: u32) -> Option<(f64, f64)> {
    let shape = f64::from(VERTICAL.0) / f64::from(VERTICAL.1);
    let own = f64::from(width) / f64::from(height.max(1));
    if width == 0 || height == 0 || (own / shape - 1.0).abs() < 0.01 {
        return None;
    }
    Some(if own > shape { (shape / own, 1.0) } else { (1.0, own / shape) })
}

/// A part that has been looked at.
struct Ready {
    info: MediaInfo,
    stretch: Option<Stretch>,
    /// seconds
    length: f64,
    voices: Vec<(usize, f32)>,
    filters: Filters,
}

impl Ready {
    fn of(tools: &Tools, part: &Part) -> Result<Ready, String> {
        let info = probe(tools, &part.source)?.at_levels(&part.levels);
        let video = info.picture()?;
        let whole = video.length.filter(|l| *l > 0.0).unwrap_or(info.duration);
        let stretch = match part.range {
            Some((from, to)) => Some(stretch(tools, &info, from, to)?),
            None => info.expect_whole().map(|()| None)?,
        };
        let length = stretch.map_or(whole, |s| s.end.min(whole) - s.start);
        if length <= 0.0 {
            return Err(DAMAGED.into());
        }
        Ok(Ready { stretch, length, voices: voices(&info, &part.heard), filters: Filters::needed_for(tools, video), info })
    }

    fn video(&self) -> &Video {
        self.info.video.as_ref().expect("checked when it was looked at")
    }

    /// Have ffmpeg read it: the picture, then the sound by itself, since that doesn't begin at a keyframe.
    fn read(&self, run: &mut Command, gpu: bool, few: bool) {
        if gpu {
            run.args(["-hwaccel", "auto"]);
        } else if few {
            run.args(["-threads", "2"]);
        }
        if let Some(s) = self.stretch {
            run.args(["-noaccurate_seek", "-ss", &self.info.seek(s.key + GAP), "-t", &format!("{:.6}", s.start - s.key + self.length + 1.0)]);
        } else {
            run.args(self.info.whole());
        }
        run.arg("-i").arg(&self.info.path);
        if let Some(s) = self.stretch {
            run.args(["-ss", &self.info.seek(s.start)]);
        } else {
            run.args(self.info.whole());
        }
        run.args(["-t", &format!("{:.6}", self.length), "-i"]).arg(&self.info.path);
    }

    /// The frames that are wanted, from 0 on and at this rate.
    fn frames(&self, rate: &str) -> Vec<String> {
        let mut chain = Vec::new();
        if let Some(s) = self.stretch {
            // the clock starts where reading does, half a gap after the keyframe
            let at = |t: f64| t - s.key - 2.0 * GAP;
            let end = if s.end.is_finite() { format!(":end={:.6}", at(s.end)) } else { String::new() };
            chain.push(format!("trim=start={:.6}{end},setpts=PTS-STARTPTS", at(s.start)));
        }
        // one that begins a little late would let the sound run ahead
        chain.push(format!("fps={rate}:start_time=0"));
        chain
    }
}

/// Frames per second as ffmpeg takes it.
fn rate(video: &Video) -> String {
    if video.rate.is_empty() || video.rate.ends_with("/0") || video.fps <= 0.0 { "60".into() } else { video.rate.clone() }
}

/// The largest picture there is, which no other part has to be made smaller for, and the most frames per second.
fn canvas(videos: &[&Video]) -> ((u32, u32), String) {
    let area = |v: &Video| u64::from(v.width) * u64::from(v.height);
    // the first of several that are as good
    let most = |by: &dyn Fn(&Video) -> f64| videos.iter().rev().max_by(|a, b| by(a).total_cmp(&by(b))).copied();
    let size = most(&|v| area(v) as f64).map_or((2, 2), |v| (v.width & !1, v.height & !1));
    (size, most(&|v| v.fps).map_or("60".into(), rate))
}

/// As large as it can be within, with an even number of pixels each way.
fn within((width, height): (u32, u32), (wide, high): (u32, u32)) -> (u32, u32) {
    let scale = (f64::from(wide) / f64::from(width.max(1))).min(f64::from(high) / f64::from(height.max(1)));
    let even = |side: u32, most: u32| ((f64::from(side) * scale / 2.0).round() as u32 * 2).clamp(2, most.max(2));
    (even(width, wide), even(height, high))
}

/// What becomes of all parts, as one graph: `[picture]`, and `[sound]` if anything is heard.
fn graph(parts: &[Ready], size: (u32, u32), rate: &str) -> (String, bool) {
    let heard = parts.iter().any(|p| !p.voices.is_empty());
    let mut all = Vec::new();
    let mut order = String::new();
    for (i, part) in parts.iter().enumerate() {
        let video = part.video();
        let inner = within((video.width, video.height), size);
        let mut chain = part.frames(rate);
        chain.extend(for_every_screen(video, part.filters, inner.0, inner.1, "yuv420p"));
        if inner != size {
            chain.push(format!("pad={}:{}:(ow-iw)/2:(oh-ih)/2", size.0, size.1));
        }
        chain.push("setsar=1".into());
        all.push(format!("[{}:V:0]{}[v{i}]", 2 * i, chain.join(",")));
        order += &format!("[v{i}]");
        if heard {
            all.push(match part.voices.as_slice() {
                [] => format!("anullsrc=r=48000:cl=stereo,atrim=end={:.6}[a{i}]", part.length),
                voices => mix(2 * i + 1, voices, (0.0, part.length), &format!("a{i}")),
            });
            order += &format!("[a{i}]");
        }
    }
    all.push(format!("{order}concat=n={}:v=1:a={}[picture]{}", parts.len(), u8::from(heard), if heard { "[sound]" } else { "" }));
    (all.join(";"), heard)
}

/// One part, or rather a piece of its picture.
fn vertical_graph(part: &Ready, at: f64) -> Result<(String, bool), String> {
    let video = part.video();
    let (wide, high) = vertical_frame(video.width, video.height).ok_or("Already Vertical")?;
    let rate = if video.fps > VERTICAL_FPS + 0.5 { "60".into() } else { rate(video) };
    let mut chain = part.frames(&rate);
    let at = if at.is_finite() { at.clamp(0.0, 1.0) } else { 0.5 };
    chain.push(format!("crop=trunc(iw*{wide:.6}/2)*2:trunc(ih*{high:.6}/2)*2:(iw-ow)*{at:.6}:(ih-oh)*{at:.6}"));
    let (width, height) = VERTICAL;
    // of no size it could have already, so it is scaled in any case: a crop may be a pixel or two off
    let piece = Video { width: 0, ..video.clone() };
    chain.extend(for_every_screen(&piece, part.filters, width, height, "yuv420p"));
    chain.push("setsar=1".into());
    let picture = format!("[0:V:0]{}[picture]", chain.join(","));
    Ok(match part.voices.as_slice() {
        [] => (picture, false),
        voices => (format!("{picture};{}", mix(1, voices, (0.0, part.length), "sound")), true),
    })
}

/// Encodes what a graph makes of the parts, and gives it its name.
fn render(tools: &Tools, parts: &[Ready], (graph, heard): (String, bool), target: &Path, hardware: Option<&[String]>, cancel: &Canceller, on_fraction: &mut dyn FnMut(f64)) -> Result<MediaInfo, String> {
    let ffmpeg = tools.ffmpeg()?;
    let codec = CodecKey::H264.codec();
    let length: f64 = parts.iter().map(|p| p.length).sum();
    sweep(target.parent().unwrap_or(Path::new("")));
    let work = Work::on(target, Kind::Recode);
    let mut encode = |encoder: &str, gpu: bool| {
        let mut run = worker(ffmpeg);
        run.args(QUIET);
        parts.iter().for_each(|part| part.read(&mut run, gpu && parts.len() < MANY, parts.len() >= MANY));
        run.args(["-filter_complex", &graph, "-map", "[picture]", "-c:v", encoder]).args(TIMED);
        run.args(quality_arguments(encoder, quality_value(codec, QUALITY, encoder != codec.software)));
        if heard {
            run.args(["-map", "[sound]", "-c:a", "aac", "-b:a", "192k"]);
        }
        let last: [OsString; 6] = ["-map_metadata", "-1", "-map_chapters", "-1", "-movflags", "+faststart"].map(OsString::from);
        run.args(last).args(REPORT).arg(&*work);
        run_job(&mut run, length, cancel, on_fraction)
    };
    let encoder = pick_encoder(codec, hardware.is_some(), hardware.unwrap_or_default());
    let mut done = encode(encoder, true);
    if done.is_err() && !cancel.is_cancelled() {
        // a graphics card can fail on one file while it works in general: the processor does everything
        done = encode(codec.software, false);
    }
    done?;
    accept(tools, work, &unique_path(target.to_path_buf()), false, Some(length))
}

/// How large and at how many frames per second these come out as one, and whether some of them get black bars. None for
/// one without a picture.
pub fn merged(clips: &[&MediaInfo]) -> Option<(u32, u32, f64, bool)> {
    let videos: Vec<&Video> = clips.iter().map(|info| info.video.as_ref()).collect::<Option<_>>()?;
    let ((width, height), _) = canvas(&videos);
    let fps = videos.iter().map(|v| v.fps).fold(0.0, f64::max);
    let barred = videos.iter().any(|v| within((v.width, v.height), (width, height)) != (width, height));
    Some((width, height, fps, barred))
}

/// Puts the parts one after another in a new video, blocking until done. It is as large as the largest of them, and
/// smaller ones are made as large as fits.
pub fn merge(tools: &Tools, options: &MergeOptions, cancel: &Canceller, on_fraction: &mut dyn FnMut(f64)) -> Result<MediaInfo, String> {
    match options.parts.len() {
        0 | 1 => return Err("Nothing To Merge".into()),
        n if n > MOST_PARTS => return Err(format!("{MOST_PARTS} clips at most")),
        _ => {}
    }
    let mut parts = Vec::new();
    for part in &options.parts {
        if cancel.is_cancelled() {
            return Err(crate::job::CANCELLED.into());
        }
        parts.push(Ready::of(tools, part)?);
    }
    let (size, rate) = canvas(&parts.iter().map(Ready::video).collect::<Vec<_>>());
    let graph = graph(&parts, size, &rate);
    render(tools, &parts, graph, &options.target, options.hardware.then_some(&options.encoders), cancel, on_fraction)
}

/// Makes an upright video of a 9:16 piece of the picture, blocking until done. The original stays as it is.
pub fn vertical(tools: &Tools, options: &VerticalOptions, cancel: &Canceller, on_fraction: &mut dyn FnMut(f64)) -> Result<MediaInfo, String> {
    let part = Ready::of(tools, &options.part)?;
    let graph = vertical_graph(&part, options.at)?;
    render(tools, &[part], graph, &options.target, options.hardware.then_some(&options.encoders), cancel, on_fraction)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::probe::{Audio, Colour};

    fn ready(width: u32, height: u32, fps: f64, voices: &[(usize, f32)], stretch: Option<Stretch>) -> Ready {
        let bt709 = || "bt709".to_string();
        let colour = Colour { primaries: bt709(), transfer: bt709(), matrix: bt709(), range: "tv".into() };
        let video = Video { width, height, fps, rate: format!("{fps:.0}/1"), pix_fmt: "yuv420p".into(), colour, ..Video::default() };
        let info = MediaInfo { video: Some(video), audio: vec![Audio::default(); 2], duration: 5.0, ..MediaInfo::default() };
        Ready { info, stretch, length: stretch.map_or(5.0, |s| s.end - s.start), voices: voices.to_vec(), filters: Filters::default() }
    }

    #[test]
    fn a_frame_is_as_large_as_it_goes() {
        let (wide, high) = vertical_frame(2560, 1440).unwrap();
        assert!((wide * 2560.0 - 810.0).abs() < 0.01 && high == 1.0);
        // one that is taller still loses some of its height
        let (wide, high) = vertical_frame(1080, 2400).unwrap();
        assert!(wide == 1.0 && (high * 2400.0 - 1920.0).abs() < 0.01);
        assert_eq!((vertical_frame(1080, 1920), vertical_frame(608, 1080), vertical_frame(0, 0)), (None, None, None));
    }

    #[test]
    fn the_largest_part_sets_the_size_and_the_fastest_the_rate() {
        let parts = [ready(1920, 1080, 30.0, &[], None), ready(2560, 1440, 60.0, &[], None), ready(1080, 1920, 144.0, &[], None)];
        let videos: Vec<&Video> = parts.iter().map(Ready::video).collect();
        assert_eq!(canvas(&videos), ((2560, 1440), "144/1".into()));
        assert_eq!(canvas(&videos[..1]), ((1920, 1080), "30/1".into()));
        assert_eq!(within((1080, 1920), (2560, 1440)), (810, 1440));
        assert_eq!(within((1920, 1080), (2560, 1440)), (2560, 1440));
        let infos: Vec<&MediaInfo> = parts.iter().map(|p| &p.info).collect();
        assert_eq!(merged(&infos), Some((2560, 1440, 144.0, true)));
        assert_eq!(merged(&infos[..2]), Some((2560, 1440, 60.0, false)));
        assert_eq!(merged(&[infos[0], &MediaInfo::default()]), None);
    }

    #[test]
    fn parts_are_brought_to_one_form() {
        let marked = Stretch { key: 1.0, start: 1.5, end: 3.5 };
        let (graph, heard) = graph(&[ready(2560, 1440, 60.0, &[(0, 1.0), (1, 0.5)], None), ready(1080, 1920, 30.0, &[], Some(marked))], (2560, 1440), "60/1");
        assert!(heard);
        let steps: Vec<&str> = graph.split(';').collect();
        assert_eq!(steps[0], "[0:V:0]fps=60/1:start_time=0,format=yuv420p,setsar=1[v0]");
        assert!(steps[1].starts_with("[1:a:0]") && steps[1].ends_with("atrim=end=5.000000[a00]") && steps[2].ends_with("volume=0.500[a01]"), "{graph}");
        assert!(steps[4].starts_with("[2:V:0]trim=start=0.49") && steps[4].contains("setpts=PTS-STARTPTS,fps=60/1") && steps[4].contains("scale=810:1440") && steps[4].ends_with("pad=2560:1440:(ow-iw)/2:(oh-ih)/2,setsar=1[v1]"), "{graph}");
        // a part without sound is as long as its picture
        assert_eq!(steps[5], "anullsrc=r=48000:cl=stereo,atrim=end=2.000000[a1]");
        assert_eq!(steps[6], "[v0][a0][v1][a1]concat=n=2:v=1:a=1[picture][sound]");
    }

    #[test]
    fn silence_stays_silent() {
        let (graph, heard) = graph(&[ready(640, 360, 30.0, &[], None), ready(640, 360, 30.0, &[], None)], (640, 360), "30/1");
        assert!(!heard && graph.ends_with("[v0][v1]concat=n=2:v=1:a=0[picture]"), "{graph}");
    }

    #[test]
    fn an_upright_piece() {
        let (graph, heard) = vertical_graph(&ready(2560, 1440, 144.0, &[(0, 1.0)], None), 0.25).unwrap();
        assert!(heard && graph.starts_with("[0:V:0]fps=60:start_time=0,crop=trunc(iw*0.316406/2)*2:trunc(ih*1.000000/2)*2:(iw-ow)*0.250000:(ih-oh)*0.250000,scale=1080:1920"), "{graph}");
        assert!(vertical_graph(&ready(1080, 1920, 30.0, &[], None), 0.5).is_err());
        assert!(vertical_graph(&ready(3413, 1920, 30.0, &[], None), 0.5).unwrap().0.contains("scale=1080:1920"));
    }
}
