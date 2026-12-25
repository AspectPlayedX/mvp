//! Making one video out of parts: clips, or stretches of clips, one after another; and an upright one out of a piece of
//! the picture. Parts differ in size, frame rate, colours and sound, so everything is encoded, once and with hardly any
//! loss, instead of only working for clips that happen to match.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::colour::{for_every_screen, Filters};
use crate::convert::quality_arguments;
use crate::errors::{explain_io, DAMAGED};
use crate::ffmpeg::{command, run, worker, Tools, PATIENCE};
use crate::frames::{stretch, Stretch, GAP};
use crate::job::{run_job, Canceller, QUIET, REPORT, TIMED};
use crate::names::{sweep, unique_path, Kind, Scratch, Work};
use crate::probe::{accept, probe, Audio, MediaInfo, Video};
use crate::sound::{filled, named, voices};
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
/// Windows takes a command of 32,767 characters and no more, and the names of the clips need some of them. Many tracks of many
/// clips make a graph longer than that.
const LONG: usize = 12_000;

/// A clip, or a stretch of one.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Part {
    pub source: PathBuf,
    /// only from here to there, by the same rule as an exact cut: the frame on screen at the first is the first one
    pub range: Option<(f64, f64)>,
    /// the audio tracks that are heard, counted from 0
    pub heard: Vec<usize>,
    /// how loud each track is to be, see `MediaInfo::at_levels`
    pub levels: Vec<f32>,
}

#[derive(Clone, Debug)]
pub struct MergeOptions {
    /// in the order they are shown in
    pub parts: Vec<Part>,
    /// The audio tracks of a recording stay tracks of their own, those that aren't heard as well. Otherwise what is heard becomes
    /// one, and so it does with a film's in any case.
    pub apart: bool,
    /// " (2)" is added when that is taken
    pub target: PathBuf,
    pub hardware: bool,
    /// usable encoders, from `probe_hardware`
    pub encoders: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct VerticalOptions {
    pub part: Part,
    /// as for `MergeOptions`
    pub apart: bool,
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
    /// What goes into each audio track of the result, and how loud. Nothing where nothing is heard.
    tracks: Vec<Vec<(usize, f32)>>,
    /// each of them is one of its own, and stays what it was
    apart: bool,
    filters: Filters,
}

/// See `Ready::tracks`.
fn tracks_of(info: &MediaInfo, heard: &[usize], apart: bool) -> Vec<Vec<(usize, f32)>> {
    match voices(info, heard) {
        heard if heard.is_empty() => Vec::new(),
        _ if apart => info.audio.iter().enumerate().filter(|(_, track)| track.readable()).map(|(i, track)| vec![(i, track.level)]).collect(),
        heard => vec![heard],
    }
}

impl Ready {
    fn of(tools: &Tools, part: &Part, apart: bool) -> Result<Ready, String> {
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
        // a film's tracks are the same in other languages, and one by itself has nothing to be mixed with
        let apart = apart && (info.is_recording() || info.audio.len() == 1);
        Ok(Ready { stretch, length, tracks: tracks_of(&info, &part.heard, apart), apart, filters: Filters::needed_for(tools, video), info })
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

    /// This one of its tracks, if it is there by itself.
    fn track(&self, n: usize) -> Option<(usize, &Audio)> {
        self.tracks.get(n).filter(|_| self.apart).map(|voices| (voices[0].0, &self.info.audio[voices[0].0]))
    }

    /// What the names of its tracks say, in their order.
    fn names(&self) -> Vec<String> {
        (0..self.tracks.len()).map(|n| self.track(n).map_or(String::new(), |(_, track)| track.title.clone())).collect()
    }

    /// Whether a track can go into the result as it is: all of the clip does, and it is there from the first moment to the last.
    /// One that begins late or ends early needs silence, and to be encoded for that.
    fn keeps(&self, track: &Audio) -> bool {
        let covers = |(start, length): (f64, f64)| start.abs() < 0.03 && start + length > self.length - 0.1;
        let there = track.start.map(|start| start - self.info.start).zip(track.length);
        self.stretch.is_none() && self.info.indexed_length().is_some() && track.codec == "aac" && track.as_recorded() && there.is_some_and(covers)
    }

    /// What the result has from it in this audio track: `input` is where its sound is read, `name` what the graph calls it then.
    fn sound(&self, input: usize, n: usize, lane: &Lane, name: &str) -> String {
        match self.tracks.get(n) {
            Some(voices) => filled(input, voices, self.length, lane.layout(), name),
            None => format!("anullsrc=r=48000:cl={},atrim=end={:.6}[{name}]", lane.layout(), self.length),
        }
    }
}

/// An audio track of the result.
#[derive(Clone, Debug, PartialEq)]
struct Lane {
    channels: u32,
    /// the part, and its track, that it goes on from: it is called the same. None for what is mixed
    like: Option<(usize, usize)>,
    /// it is that track, untouched
    copied: bool,
}

impl Lane {
    fn layout(&self) -> &'static str {
        match self.channels {
            1 => "mono",
            6 => "5.1",
            8 => "7.1",
            _ => "stereo",
        }
    }

    /// Options for it as number `n` of the result. Nothing comes along by itself from a graph.
    fn arguments(&self, parts: &[Ready], n: usize) -> Vec<String> {
        let like = self.like.map(|(part, track)| (2 * part + 1, track, &parts[part].info.audio[track]));
        let mut a = match like.filter(|_| self.copied) {
            Some((input, track, _)) => vec!["-map".into(), format!("{input}:a:{track}"), format!("-c:a:{n}"), "copy".into()],
            None => vec!["-map".into(), format!("[sound{n}]"), format!("-c:a:{n}"), "aac".into(), format!("-b:a:{n}"), format!("{}k", 96 * self.channels)],
        };
        if let Some((input, track, audio)) = like {
            a.extend([format!("-map_metadata:s:a:{n}"), format!("{input}:s:a:{track}")]);
            a.extend(named(n, audio));
            a.extend([format!("-disposition:a:{n}"), if audio.default { "default" } else { "0" }.into()]);
        }
        a
    }
}

/// The audio tracks there will be, as many as the part has that has most of them. That one says what they are called, or
/// another one with as many if it has no names for them.
fn lanes(parts: &[Ready]) -> Vec<Lane> {
    let count = parts.iter().map(|part| part.tracks.len()).max().unwrap_or(0);
    let has_all = |part: &Ready| part.apart && part.tracks.len() == count;
    let named = parts.iter().position(|part| has_all(part) && part.names().iter().any(|name| !name.is_empty()));
    let model = named.or_else(|| parts.iter().position(has_all));
    let lane = |n: usize| {
        let mut channels = parts.iter().filter(|part| part.tracks.len() > n).map(|part| part.track(n).map_or(2, |(_, track)| track.channels));
        let first = channels.next().filter(|first| [1, 6, 8].contains(first) && channels.all(|other| other == *first));
        let like = model.and_then(|part| Some((part, parts[part].track(n)?.0)));
        Lane { channels: first.unwrap_or(2), like, copied: false }
    };
    (0..count).map(lane).collect()
}

/// The first track of one part belongs to the first one of the next, and so on. But where all parts have tracks of the same names
/// in another order, the names say which belong together.
fn line_up(parts: &mut [Ready]) {
    let mut parts: Vec<&mut Ready> = parts.iter_mut().filter(|part| !part.tracks.is_empty()).collect();
    let order = parts.first().map(|first| first.names()).unwrap_or_default();
    let distinct = order.iter().enumerate().all(|(n, name)| !name.is_empty() && !order[..n].contains(name));
    let alike = |names: Vec<String>| names.len() == order.len() && order.iter().all(|name| names.contains(name));
    if !distinct || !parts.iter().all(|part| alike(part.names())) {
        return;
    }
    for part in &mut parts {
        let names = part.names();
        let places = order.iter().filter_map(|name| names.iter().position(|own| own == name));
        part.tracks = places.map(|place| part.tracks[place].clone()).collect();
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

/// What becomes of all parts, as one graph: `[picture]`, and `[sound0]` and so on for the audio tracks.
fn graph(parts: &[Ready], lanes: &[Lane], size: (u32, u32), rate: &str) -> String {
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
        for (n, lane) in lanes.iter().enumerate() {
            all.push(part.sound(2 * i + 1, n, lane, &format!("a{i}_{n}")));
            order += &format!("[a{i}_{n}]");
        }
    }
    let sounds: String = (0..lanes.len()).map(|n| format!("[sound{n}]")).collect();
    all.push(format!("{order}concat=n={}:v=1:a={}[picture]{sounds}", parts.len(), lanes.len()));
    all.join(";")
}

/// One part, or rather a piece of its picture.
fn vertical_graph(part: &Ready, lanes: &[Lane], at: f64) -> Result<String, String> {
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
    let sounds = lanes.iter().enumerate().filter(|(_, lane)| !lane.copied).map(|(n, lane)| part.sound(1, n, lane, &format!("sound{n}")));
    Ok([format!("[0:V:0]{}[picture]", chain.join(","))].into_iter().chain(sounds).collect::<Vec<_>>().join(";"))
}

/// What the option is called that takes a graph from a file. ffmpeg 7 has given it another name, and later ones have forgotten
/// the one before.
fn from_file(ffmpeg: &Path) -> &'static str {
    let said = run(command(ffmpeg).arg("-version"), PATIENCE).map_or(String::new(), |ran| ran.text().into_owned());
    let filters = said.lines().find_map(|line| line.strip_prefix("libavfilter")?.split('.').next()?.trim().parse::<u32>().ok());
    if filters.is_some_and(|version| version < 10) { "-filter_complex_script" } else { "-/filter_complex" }
}

/// Encodes what a graph makes of the parts, and gives it its name.
fn render(tools: &Tools, parts: &[Ready], (graph, lanes): (String, &[Lane]), target: &Path, hardware: Option<&[String]>, cancel: &Canceller, on_fraction: &mut dyn FnMut(f64)) -> Result<MediaInfo, String> {
    let ffmpeg = tools.ffmpeg()?;
    let codec = CodecKey::H264.codec();
    let length: f64 = parts.iter().map(|p| p.length).sum();
    sweep(target.parent().unwrap_or(Path::new("")));
    let work = Work::on(target, Kind::Recode);
    let scratch = (graph.len() > LONG).then(Scratch::new).transpose().map_err(|e| explain_io(&e))?;
    let graph: [OsString; 2] = match &scratch {
        Some(folder) => {
            let file = folder.join("graph.txt");
            fs::write(&file, graph).map_err(|e| explain_io(&e))?;
            [from_file(ffmpeg).into(), file.into()]
        }
        None => ["-filter_complex".into(), graph.into()],
    };
    let mut encode = |encoder: &str, gpu: bool| {
        let mut run = worker(ffmpeg);
        run.args(QUIET);
        parts.iter().for_each(|part| part.read(&mut run, gpu && parts.len() < MANY, parts.len() >= MANY));
        run.args(&graph).args(["-map", "[picture]", "-c:v", encoder]).args(TIMED);
        run.args(quality_arguments(encoder, quality_value(codec, QUALITY, encoder != codec.software)));
        run.args(lanes.iter().enumerate().flat_map(|(n, lane)| lane.arguments(parts, n)));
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
        parts.push(Ready::of(tools, part, options.apart)?);
    }
    line_up(&mut parts);
    let lanes = lanes(&parts);
    let (size, rate) = canvas(&parts.iter().map(Ready::video).collect::<Vec<_>>());
    let graph = graph(&parts, &lanes, size, &rate);
    render(tools, &parts, (graph, &lanes), &options.target, options.hardware.then_some(&options.encoders), cancel, on_fraction)
}

/// Makes an upright video of a 9:16 piece of the picture, blocking until done. The original stays as it is.
pub fn vertical(tools: &Tools, options: &VerticalOptions, cancel: &Canceller, on_fraction: &mut dyn FnMut(f64)) -> Result<MediaInfo, String> {
    let part = [Ready::of(tools, &options.part, options.apart)?];
    let mut lanes = lanes(&part);
    for (n, lane) in lanes.iter_mut().enumerate() {
        lane.copied = part[0].track(n).is_some_and(|(_, track)| part[0].keeps(track));
    }
    let graph = vertical_graph(&part[0], &lanes, options.at)?;
    render(tools, &part, (graph, &lanes), &options.target, options.hardware.then_some(&options.encoders), cancel, on_fraction)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::probe::{Audio, Colour};

    /// With two tracks, of which these are mixed.
    fn ready(width: u32, height: u32, fps: f64, voices: &[(usize, f32)], stretch: Option<Stretch>) -> Ready {
        let bt709 = || "bt709".to_string();
        let colour = Colour { primaries: bt709(), transfer: bt709(), matrix: bt709(), range: "tv".into() };
        let video = Video { width, height, fps, rate: format!("{fps:.0}/1"), pix_fmt: "yuv420p".into(), colour, ..Video::default() };
        let info = MediaInfo { video: Some(video), audio: vec![Audio { codec: "aac".into(), channels: 2, ..Audio::default() }; 2], duration: 5.0, ..MediaInfo::default() };
        let tracks = if voices.is_empty() { Vec::new() } else { vec![voices.to_vec()] };
        Ready { info, stretch, length: stretch.map_or(5.0, |s| s.end - s.start), tracks, apart: false, filters: Filters::default() }
    }

    /// With tracks of these names that stay apart.
    fn recorded(names: &[&str]) -> Ready {
        let mut part = ready(640, 360, 30.0, &[], None);
        part.info.audio = names.iter().map(|name| Audio { title: (*name).into(), ..part.info.audio[0].clone() }).collect();
        (part.tracks, part.apart) = (tracks_of(&part.info, &[0], true), true);
        part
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
        let parts = [ready(2560, 1440, 60.0, &[(0, 1.0), (1, 0.5)], None), ready(1080, 1920, 30.0, &[], Some(marked))];
        let lanes = lanes(&parts);
        assert_eq!(lanes, [Lane { channels: 2, like: None, copied: false }]);
        assert_eq!(lanes[0].arguments(&parts, 0).join(" "), "-map [sound0] -c:a:0 aac -b:a:0 192k");
        let graph = graph(&parts, &lanes, (2560, 1440), "60/1");
        let steps: Vec<&str> = graph.split(';').collect();
        assert_eq!(steps[0], "[0:V:0]fps=60/1:start_time=0,format=yuv420p,setsar=1[v0]");
        assert!(steps[1].starts_with("[1:a:0]") && steps[1].ends_with("atrim=end=5.000000[a0_00]") && steps[2].ends_with("volume=0.500[a0_01]") && steps[3].ends_with(",apad,asetpts=N/SR/TB,atrim=end=5.000000[a0_0]"), "{graph}");
        assert!(steps[4].starts_with("[2:V:0]trim=start=0.49") && steps[4].contains("setpts=PTS-STARTPTS,fps=60/1") && steps[4].contains("scale=810:1440") && steps[4].ends_with("pad=2560:1440:(ow-iw)/2:(oh-ih)/2,setsar=1[v1]"), "{graph}");
        // a part without sound is as long as its picture
        assert_eq!(steps[5], "anullsrc=r=48000:cl=stereo,atrim=end=2.000000[a1_0]");
        assert_eq!(steps[6], "[v0][a0_0][v1][a1_0]concat=n=2:v=1:a=1[picture][sound0]");
    }

    #[test]
    fn silence_stays_silent() {
        let parts = [ready(640, 360, 30.0, &[], None), ready(640, 360, 30.0, &[], None)];
        let graph = graph(&parts, &lanes(&parts), (640, 360), "30/1");
        assert!(lanes(&parts).is_empty() && graph.ends_with("[v0][v1]concat=n=2:v=1:a=0[picture]"), "{graph}");
    }

    #[test]
    fn an_upright_piece() {
        let part = [ready(2560, 1440, 144.0, &[(0, 1.0)], None)];
        let graph = vertical_graph(&part[0], &lanes(&part), 0.25).unwrap();
        assert!(graph.ends_with(",apad,asetpts=N/SR/TB,atrim=end=5.000000[sound0]") && graph.starts_with("[0:V:0]fps=60:start_time=0,crop=trunc(iw*0.316406/2)*2:trunc(ih*1.000000/2)*2:(iw-ow)*0.250000:(ih-oh)*0.250000,scale=1080:1920"), "{graph}");
        assert!(vertical_graph(&ready(1080, 1920, 30.0, &[], None), &[], 0.5).is_err());
        assert!(vertical_graph(&ready(3413, 1920, 30.0, &[], None), &[], 0.5).unwrap().contains("scale=1080:1920"));
    }

    #[test]
    fn a_recording_keeps_its_tracks_and_a_film_only_the_one_that_is_heard() {
        let mut info = recorded(&["Game", "Mic"]).info.at_levels(&[1.0, 0.0]);
        assert_eq!(tracks_of(&info, &[0], true), [[(0, 1.0)], [(1, 0.0)]], "what isn't heard stays, and so does what is silent");
        assert_eq!((tracks_of(&info, &[], true), tracks_of(&info, &[1], true)), (vec![], vec![]), "nothing is heard");
        info = info.at_levels(&[1.0, 0.5]);
        assert_eq!(tracks_of(&info, &[0, 1], false), [[(0, 1.0), (1, 0.5)]]);
    }

    #[test]
    fn tracks_go_on_side_by_side() {
        let mut parts = vec![recorded(&[""]), recorded(&["Game", "Mic"]), ready(640, 360, 30.0, &[], None)];
        parts[1].info.audio[0].default = true;
        parts[1].info.audio[1].channels = 1;
        let lanes = lanes(&parts);
        // they are called as in the part that has all of them, and one channel stays one
        assert_eq!(lanes, [Lane { channels: 2, like: Some((1, 0)), copied: false }, Lane { channels: 1, like: Some((1, 1)), copied: false }]);
        assert_eq!(lanes[0].arguments(&parts, 0).join(" "), "-map [sound0] -c:a:0 aac -b:a:0 192k -map_metadata:s:a:0 3:s:a:0 -metadata:s:a:0 title=Game -disposition:a:0 default");
        assert_eq!(lanes[1].arguments(&parts, 1).join(" "), "-map [sound1] -c:a:1 aac -b:a:1 96k -map_metadata:s:a:1 3:s:a:1 -metadata:s:a:1 title=Mic -disposition:a:1 0");
        let graph = graph(&parts, &lanes, (640, 360), "30/1");
        let steps: Vec<&str> = graph.split(';').collect();
        assert!(steps[1].starts_with("[1:a:0]") && steps[1].ends_with("[a0_0]") && steps[2] == "anullsrc=r=48000:cl=mono,atrim=end=5.000000[a0_1]", "{graph}");
        assert!(steps[4].starts_with("[3:a:0]") && steps[5].starts_with("[3:a:1]") && steps[5].contains("channel_layouts=mono"), "{graph}");
        assert!(steps[7].starts_with("anullsrc=r=48000:cl=stereo") && steps[8].starts_with("anullsrc=r=48000:cl=mono"), "{graph}");
        assert_eq!(steps[9], "[v0][a0_0][a0_1][v1][a1_0][a1_1][v2][a2_0][a2_1]concat=n=3:v=1:a=2[picture][sound0][sound1]");
        // what has been made of a clip may have lost the names that another one still has
        let model = |parts: &[Ready]| super::lanes(parts)[0].like;
        assert_eq!(model(&[recorded(&["", ""]), recorded(&["Game"]), recorded(&["Game", "Mic"])]), Some((2, 0)));
        assert_eq!(model(&[recorded(&["", ""]), recorded(&["", ""])]), Some((0, 0)));
    }

    #[test]
    fn names_say_which_tracks_belong_together() {
        let order = |parts: &[&[&str]]| {
            let mut parts: Vec<Ready> = parts.iter().map(|names| recorded(names)).collect();
            line_up(&mut parts);
            parts.iter().map(|part| part.tracks.iter().map(|voices| voices[0].0).collect()).collect::<Vec<Vec<usize>>>()
        };
        assert_eq!(order(&[&["Game", "Mic", "Chat"], &["Chat", "Game", "Mic"], &[]]), [vec![0, 1, 2], vec![1, 2, 0], vec![]]);
        for others in [&["Mic", "Game"][..], &["Mic"], &["Mic", "Mic", "Game"]] {
            assert!(order(&[&["Game", "Mic", "Chat"], others])[1].is_sorted(), "{others:?}: other names");
        }
        assert_eq!(order(&[&["", ""], &["", ""]])[1], [0, 1]);
        assert_eq!(order(&[&["Game", "Game"], &["Game", "Game"]])[1], [0, 1], "of the same name twice");
    }

    #[test]
    fn a_track_is_only_copied_where_it_covers_the_picture() {
        let part = |change: &dyn Fn(&mut Ready)| {
            let mut part = recorded(&["Game"]);
            part.info.format = "mov,mp4,m4a,3gp,3g2,mj2".into();
            part.info.video.as_mut().unwrap().length = Some(5.0);
            let track = &mut part.info.audio[0];
            (track.codec, track.start, track.length) = ("aac".into(), Some(0.0), Some(4.98));
            change(&mut part);
            part.keeps(&part.info.audio[0])
        };
        assert!(part(&|_| {}));
        assert!(!part(&|p| p.info.audio[0].codec = "pcm_s16le".into()));
        assert!(!part(&|p| p.info.audio[0].level = 0.5));
        assert!(!part(&|p| p.info.audio[0].start = Some(0.5)), "it begins late");
        assert!(!part(&|p| p.info.audio[0].length = Some(4.0)) && !part(&|p| p.info.audio[0].length = None), "it ends early, or may do");
        assert!(!part(&|p| p.info.format = "mpegts".into()) && !part(&|p| p.stretch = Some(Stretch { key: 0.0, start: 0.0, end: 5.0 })));
        let part = [recorded(&["Game", "Mic"])];
        let lanes = [Lane { channels: 2, like: Some((0, 0)), copied: true }, Lane { channels: 2, like: Some((0, 1)), copied: false }];
        assert!(lanes[0].arguments(&part, 0).join(" ").starts_with("-map 1:a:0 -c:a:0 copy -map_metadata:s:a:0 1:s:a:0 "));
        let graph = vertical_graph(&part[0], &lanes, 0.5).unwrap();
        assert!(!graph.contains("[1:a:0]") && graph.contains("[1:a:1]") && graph.ends_with("[sound1]"), "{graph}");
    }
}
