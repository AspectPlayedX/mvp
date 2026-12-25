//! A clip as a GIF: it plays wherever a picture is shown, over and over, without sound.
//!
//! It has 256 colours for all of its frames, so those are chosen first, in a pass of its own. Within one graph ffmpeg would
//! keep every frame in memory until it has seen the last one.
//!
//! Measured on recordings and films at 480p: ordered dithering of this strength comes out a fifth to three fifths smaller
//! than ffmpeg's usual one, shows no bands, and doesn't shimmer. New colours for every frame can take three times as much.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::colour::{for_every_screen, Filters};
use crate::errors::{explain, explain_io, DAMAGED};
use crate::ffmpeg::{command, run_until, worker, Tools, PATIENCE};
use crate::fit::sized;
use crate::frames::{parse_frame, stretch, Stretch, GAP};
use crate::job::{run_job, Canceller, QUIET, REPORT, TIMED};
use crate::names::{sweep, unique_path, Kind, Scratch, Work};
use crate::probe::{accept, probe, MediaInfo, Video};

/// Heights offered, tallest first: the number in "480p", which in an upright video is its width.
pub const GIF_HEIGHTS: [u32; 5] = [1080, 720, 480, 360, 240];
/// Frame rates offered, fastest first. A GIF counts in hundredths of a second, and nothing plays one that says 1.
pub const GIF_FPS: [u32; 5] = [30, 25, 20, 15, 10];
/// What it gets when nobody has chosen, unless the clip has less.
const USUAL: (u32, f64) = (480, 20.0);

/// So many frames say which colours there are, however long it is: more of them take long to count and change nothing.
const COLOURED: usize = 48;
/// From so many seconds on, the keyframes alone will do for that if there are half as many, which spares decoding all of it.
const LONG: f64 = 30.0;
const USE: &str = "paletteuse=dither=bayer:bayer_scale=4:diff_mode=rectangle";
/// How much of the work choosing the colours is.
const FIRST_PASS: f64 = 0.25;

/// Choices the person can make. None, or more than the clip has, leaves it to us.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct GifPrefs {
    pub height: Option<u32>,
    pub fps: Option<u32>,
}

impl GifPrefs {
    /// The width, the height and the frames per second that come of it.
    pub fn shape(self, video: &Video) -> (u32, u32, f64) {
        let own = if video.fps > 0.0 { video.fps } else { 30.0 };
        let (size, short) = ((video.width, video.height), video.width.min(video.height));
        let lines = self.height.filter(|h| *h <= short).unwrap_or(USUAL.0);
        let (width, height) = if lines < short { sized(size, lines) } else { size };
        let fps = self.fps.map(f64::from).filter(|f| *f <= own.round()).unwrap_or(USUAL.1);
        (width, height, fps.min(own))
    }
}

#[derive(Clone, Debug, Default)]
pub struct GifOptions {
    pub source: PathBuf,
    /// only from here to there, by the same rule as an exact cut: the frame on screen at the first is the first one
    pub range: Option<(f64, f64)>,
    pub prefs: GifPrefs,
    /// " (2)" is added when that is taken
    pub target: PathBuf,
}

/// Filters to the pictures as they go into it, but for their number of colours.
fn pictures(tools: &Tools, video: &Video, (width, height): (u32, u32)) -> String {
    // an even number of pixels makes them a little off square, and a GIF can only say so in steps that show
    for_every_screen(video, Filters::needed_for(tools, video), width, height, "bgra").join(",") + ",setsar=1"
}

/// So many frames a second, each the one on screen at its moment. ffmpeg would rather take the nearest, and lose the first.
fn paced(fps: f64) -> String {
    format!("fps={fps:.6}:start_time=0:round=up")
}

/// The keyframe before each of these moments, which follow each other. None where a file can be begun anywhere, as a recording
/// of television can.
fn keys_before(tools: &Tools, info: &MediaInfo, moments: &[f64], cancel: &Canceller) -> Result<Vec<Option<f64>>, String> {
    let places = moments.iter().map(|at| format!("{:.6}%+#1", at + info.start)).collect::<Vec<_>>().join(",");
    let mut ask = command(tools.ffprobe()?);
    ask.args(["-v", "error", "-select_streams", "v:0", "-read_intervals", &places, "-show_entries", "packet=pts_time,dts_time,flags", "-of", "csv=p=0"]);
    let ran = run_until(ask.arg(&info.path), PATIENCE, cancel)?;
    let found: Vec<Option<f64>> = ran.text().lines().map(|line| parse_frame(line, info.start).filter(|f| f.key).map(|f| f.at)).collect();
    Ok(moments.iter().enumerate().map(|(i, at)| found.get(i).copied().flatten().filter(|key| key <= at)).collect())
}

/// One GIF being made.
struct Job<'a> {
    info: &'a MediaInfo,
    stretch: Option<Stretch>,
    /// seconds
    length: f64,
    fps: f64,
    pictures: String,
    /// the colours, in a file
    palette: &'a Path,
    /// there are keyframes enough to choose them by
    sparse: bool,
}

impl Job<'_> {
    /// Have ffmpeg read it. `quick`: with the graphics card's help.
    fn read(&self, quick: bool, more: &[&str]) -> Vec<OsString> {
        let mut a: Vec<OsString> = QUIET.map(OsString::from).to_vec();
        a.extend(["-hwaccel", "auto"].iter().filter(|_| quick).chain(more).map(OsString::from));
        match self.stretch {
            Some(s) => a.extend(["-noaccurate_seek", "-ss", &self.info.seek(s.key + GAP), "-t", &format!("{:.6}", s.start - s.key + self.length + 1.0)].map(OsString::from)),
            None => a.extend(self.info.whole().into_iter().map(OsString::from)),
        }
        a.extend(["-i".into(), self.info.path.clone().into()]);
        a
    }

    fn chain(&self, frames: String) -> String {
        self.stretch.map(|s| s.frames()).into_iter().chain([frames, self.pictures.clone()]).collect::<Vec<_>>().join(",")
    }

    fn choosing(&self, quick: bool) -> Vec<OsString> {
        let mut a = self.read(quick, if quick && self.sparse { &["-skip_frame", "nokey"] } else { &[] });
        let apart = format!("select='isnan(prev_selected_t)+gte(t-prev_selected_t,{:.6})'", (self.length / COLOURED as f64).max(1.0 / self.fps));
        a.extend(["-map", "0:V:0", "-vf", &(self.chain(apart) + ",palettegen"), "-frames:v", "1", "-update", "1"].map(OsString::from));
        a.push(self.palette.into());
        a
    }

    fn making(&self, quick: bool, target: &Path) -> Vec<OsString> {
        let mut a = self.read(quick, &[]);
        a.extend(["-i".into(), self.palette.into()]);
        let graph = format!("[0:V:0]{}[pictures];[pictures][1:V:0]{USE}[gif]", self.chain(paced(self.fps)));
        a.extend(["-filter_complex", &graph, "-map", "[gif]", "-c:v", "gif", "-loop", "0"].map(OsString::from));
        // or a name with "%d" in it would get a file for each frame
        a.extend(TIMED.into_iter().chain(["-f", "gif"]).chain(REPORT).map(OsString::from));
        a.push(target.into());
        a
    }
}

/// Makes a GIF of a clip, blocking until done. The original stays as it is.
pub fn gif(tools: &Tools, options: &GifOptions, cancel: &Canceller, on_fraction: &mut dyn FnMut(f64)) -> Result<MediaInfo, String> {
    let ffmpeg = tools.ffmpeg()?;
    let info = probe(tools, &options.source)?;
    let video = info.picture()?;
    let stretch = match options.range {
        Some((from, to)) => Some(stretch(tools, &info, from, to)?),
        None => info.expect_whole().map(|()| None)?,
    };
    let whole = video.length.filter(|l| *l > 0.0).unwrap_or(info.duration);
    let length = stretch.map_or(whole, |s| s.end.min(whole) - s.start);
    if length <= 0.0 {
        return Err(DAMAGED.into());
    }
    let (width, height, fps) = options.prefs.shape(video);
    let scratch = Scratch::new().map_err(|e| explain_io(&e))?;
    let palette = scratch.join("palette.png");
    let from = stretch.map_or(0.0, |s| s.start);
    let sparse = length > LONG && {
        let moments: Vec<f64> = (0..COLOURED).map(|i| from + length * i as f64 / COLOURED as f64).collect();
        let mut keys = keys_before(tools, &info, &moments, cancel)?;
        keys.dedup();
        keys.iter().flatten().count() >= COLOURED / 2
    };
    let job = Job { info: &info, stretch, length, fps, pictures: pictures(tools, video, (width, height)), palette: &palette, sparse };
    sweep(options.target.parent().unwrap_or(Path::new("")));
    let work = Work::on(&options.target, Kind::Recode);
    let mut make = |quick: bool| {
        run_job(worker(ffmpeg).args(job.choosing(quick)), length, cancel, &mut |_| {})?;
        on_fraction(FIRST_PASS);
        run_job(worker(ffmpeg).args(job.making(quick, &work)), length, cancel, &mut |f| on_fraction(FIRST_PASS + f * (1.0 - FIRST_PASS)))
    };
    let mut done = make(true);
    if done.is_err() && !cancel.is_cancelled() {
        // a graphics card can fail on one file while it works in general: the processor does everything
        done = make(false);
    }
    done?;
    let mut made = accept(tools, work, &unique_path(options.target.clone()), false, Some(length))?;
    if let Some(video) = &mut made.video {
        // in hundredths of a second 15 of them look like 16 or 17 to ffprobe
        video.fps = fps;
    }
    Ok(made)
}

/// Frames that follow each other are what a GIF is made of: each only takes what has changed. So its size is measured on so
/// many runs of so many frames. With five of them, four changes, it doesn't matter that every other frame of a recording
/// at 30 or 60 FPS moves twice as far at 20.
const RUNS: usize = 6;
const RUN: usize = 5;
/// From so many seconds on there is likely to be more than one scene, and it takes twice as many runs. Not for pictures larger
/// than this: each run may need a decoder of its own, and theirs take much memory.
const SCENES: f64 = 30.0;
const LARGE: u32 = 1920 * 1088;
/// So many pixels are decoded in a second or so. What has no more than that is read once, from its beginning to its end.
const QUICK: f64 = 0.5e9;
/// What is in front of the first frame and after the last one, without the colours, which ffmpeg counts to the first.
const AROUND: u64 = 20;

/// The frames that are weighed: `length` seconds from `from` on, of which there will be `count` at this rate.
struct Sample<'a> {
    info: &'a MediaInfo,
    from: f64,
    length: f64,
    fps: f64,
    count: usize,
    /// so many runs of them are weighed
    runs: usize,
    pictures: String,
}

impl Sample<'_> {
    /// All of a short one is weighed, and then nothing has to be guessed.
    fn is_all(&self) -> bool {
        self.count <= self.runs * RUN
    }

    /// Reads it from its beginning to its end. `quick`: with the graphics card's help.
    fn once(&self, quick: bool) -> (Vec<OsString>, String) {
        let mut a: Vec<OsString> = ["-hwaccel", "auto"].iter().filter(|_| quick).map(OsString::from).collect();
        a.extend(["-ss", &self.info.seek(self.from), "-t", &format!("{:.6}", self.length), "-i"].map(OsString::from));
        a.push(self.info.path.clone().into());
        let runs = (0..self.runs).map(|i| i * self.count.saturating_sub(RUN) / (self.runs - 1)).map(|n| format!("between(n,{n},{})", n + RUN - 1));
        let wanted = if self.is_all() { "1".into() } else { runs.collect::<Vec<_>>().join("+") };
        (a, format!("[0:V:0]{},select='{wanted}',{}", paced(self.fps), self.pictures))
    }

    /// A moment for each run, evenly spread: as the keyframe before it and how many frames later that is. If more than `most` seconds
    /// had to be decoded for them, they move nearer to their keyframes. None if there are only one or two of those, and reading
    /// all of it isn't too much.
    fn moments(&self, tools: &Tools, most: f64, cancel: &Canceller) -> Result<Option<Vec<(f64, usize)>>, String> {
        let last = self.length - 2.0 * RUN as f64 / self.fps;
        let wanted: Vec<f64> = (0..self.runs).map(|i| self.from + (self.length * (i as f64 + 0.5) / self.runs as f64).min(last)).collect();
        let keys: Vec<f64> = keys_before(tools, self.info, &wanted, cancel)?.into_iter().zip(&wanted).map(|(key, at)| key.unwrap_or(*at)).collect();
        let after = |i: usize| wanted[i] - keys[i];
        if keys.chunk_by(|a, b| a == b).count() < 3 && self.length < 3.0 * most {
            return Ok(None);
        }
        let nearer = (most / (0..self.runs).map(after).sum::<f64>()).min(1.0);
        Ok(Some((0..self.runs).map(|i| (keys[i], (after(i) * nearer * self.fps) as usize)).collect()))
    }

    /// Begins at each of these.
    fn in_places(&self, moments: &[(f64, usize)], quick: bool) -> (Vec<OsString>, String) {
        let (mut a, mut graph, mut order) = (Vec::new(), String::new(), String::new());
        for (i, (key, later)) in moments.iter().enumerate() {
            a.extend(["-hwaccel", "auto"].iter().filter(|_| quick).map(OsString::from));
            a.extend(["-threads", "2", "-noaccurate_seek", "-ss", &self.info.seek(key + GAP), "-i"].map(OsString::from));
            a.push(self.info.path.clone().into());
            graph += &format!("[{i}:V:0]setpts=PTS-STARTPTS,{},trim=start_frame={later}:end_frame={},{}[run{i}];", paced(self.fps), later + RUN, self.pictures);
            order += &format!("[run{i}]");
        }
        (a, format!("{graph}{order}concat=n={}", moments.len()))
    }

    /// The bytes that each of the frames takes.
    fn weigh(&self, ffmpeg: &Path, (read, graph): (Vec<OsString>, String), cancel: &Canceller) -> Result<Vec<u64>, String> {
        // one frame of each run is enough to choose the colours by
        let few = if self.is_all() { String::new() } else { format!("select=not(mod(n\\,{RUN})),") };
        let graph = format!("{graph},setpts=N/{:.6}/TB,split[one][other];[one]{few}palettegen[palette];[other][palette]{USE}[gif]", self.fps);
        let mut ask = command(ffmpeg);
        ask.args(QUIET).args(read).args(["-filter_complex", &graph, "-map", "[gif]", "-c:v", "gif"]).args(TIMED).args(["-f", "framecrc", "-"]);
        let ran = run_until(&mut ask, Duration::from_secs(300), cancel)?;
        let sizes = sizes(&ran.text());
        if ran.code == Some(0) && !sizes.is_empty() { Ok(sizes) } else { Err(explain(&ran.stderr)) }
    }

    /// What all of it takes, going by these.
    fn total(&self, sizes: &[u64]) -> u64 {
        // the first one of a run is a whole picture, as only the very first will be
        let run = if self.is_all() { sizes.len() } else { RUN };
        let changes: Vec<u64> = sizes.iter().enumerate().filter(|(i, _)| i % run != 0).map(|(_, size)| *size).collect();
        let each = changes.iter().sum::<u64>() as f64 / changes.len().max(1) as f64;
        AROUND + sizes[0] + (each * (self.count - 1) as f64).round() as u64
    }
}

/// ffmpeg's list of what it has encoded: "0, 5, 5, 1, 58624, 0xdc46e96f", the fifth being the bytes.
fn sizes(list: &str) -> Vec<u64> {
    list.lines().filter(|line| !line.starts_with('#')).filter_map(|line| line.split(',').nth(4)?.trim().parse().ok()).collect()
}

/// How large the GIF will be, found out by making some of its frames, which takes a second or two. Until it ends or is
/// cancelled, the file can't be moved or deleted.
pub fn estimate_gif(tools: &Tools, info: &MediaInfo, range: Option<(f64, f64)>, prefs: GifPrefs, cancel: &Canceller) -> Result<u64, String> {
    let ffmpeg = tools.ffmpeg()?;
    let video = info.picture()?;
    let whole = video.length.filter(|l| *l > 0.0).map_or_else(|| info.known_length(), Ok)?;
    let (from, to) = range.map_or((0.0, whole), |(from, to)| (from, to.min(whole)));
    let ((width, height, fps), length) = (prefs.shape(video), (to - from).max(0.0));
    let count = ((length * fps).round() as usize).max(1);
    let runs = if length > SCENES && video.width * video.height <= LARGE { 2 * RUNS } else { RUNS };
    let sample = Sample { info, from, length, fps, count, runs, pictures: pictures(tools, video, (width, height)) };
    let most = QUICK / (f64::from(video.width) * f64::from(video.height) * video.fps.max(1.0));
    let long = length > most && count > 2 * runs * RUN;
    let moments = if long { sample.moments(tools, most, cancel)? } else { None };
    let weigh = |quick: bool| sample.weigh(ffmpeg, moments.as_ref().map_or_else(|| sample.once(quick), |moments| sample.in_places(moments, quick)), cancel);
    // as above
    let sizes = weigh(true).or_else(|why| if cancel.is_cancelled() { Err(why) } else { weigh(false) })?;
    Ok(sample.total(&sizes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::probe::Colour;

    fn video(width: u32, height: u32, fps: f64) -> Video {
        let bt709 = || "bt709".to_string();
        Video { width, height, fps, pix_fmt: "yuv420p".into(), colour: Colour { primaries: bt709(), transfer: bt709(), matrix: bt709(), range: "tv".into() }, ..Video::default() }
    }

    #[test]
    fn it_is_as_large_and_as_fast_as_asked_for_but_never_more_than_the_clip() {
        let shape = |video: Video, height, fps| GifPrefs { height, fps }.shape(&video);
        assert_eq!(shape(video(1920, 1080, 60.0), None, None), (854, 480, 20.0));
        assert_eq!(shape(video(1080, 1920, 60.0), None, Some(30)), (480, 854, 30.0));
        assert_eq!(shape(video(1920, 1080, 60.0), Some(1080), Some(10)), (1920, 1080, 10.0));
        // a small one stays as it is, to the pixel
        assert_eq!(shape(video(853, 359, 24.0), None, None), (853, 359, 20.0));
        assert_eq!(shape(video(320, 180, 12.0), Some(240), Some(15)), (320, 180, 12.0));
        assert_eq!(shape(video(320, 180, 0.0), None, None).2, 20.0);
        // nearly 30 is what there is of 30
        assert_eq!(shape(video(1280, 720, 30_000.0 / 1001.0), None, Some(30)), (854, 480, 30_000.0 / 1001.0));
        assert_eq!(shape(video(1280, 720, 30.0), Some(1080), None), (854, 480, 20.0));
    }

    fn words(arguments: Vec<OsString>) -> String {
        arguments.iter().map(|a| a.to_string_lossy()).collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn colours_are_chosen_before_the_frames_are_made() {
        let info = MediaInfo { path: "a.mp4".into(), ..MediaInfo::default() };
        let mut job = Job { info: &info, stretch: None, length: 24.0, fps: 20.0, pictures: "scale=854:480,format=bgra".into(), palette: Path::new("p.png"), sparse: false };
        let first = words(job.choosing(true));
        assert!(first.contains("-hwaccel auto -i a.mp4 -map 0:V:0 -vf select='isnan(prev_selected_t)+gte(t-prev_selected_t,0.500000)',scale=854:480,format=bgra,palettegen "), "{first}");
        let second = words(job.making(true, Path::new("a.gif")));
        assert!(second.contains("-i a.mp4 -i p.png -filter_complex [0:V:0]fps=20.000000:start_time=0:round=up,scale=854:480,format=bgra[pictures];[pictures][1:V:0]paletteuse="), "{second}");
        assert!(second.contains("-loop 0") && second.ends_with("-f gif -progress pipe:1 -nostats a.gif"), "{second}");
        // a part, from the keyframe before it, and never more frames than it will have
        (job.stretch, job.length) = (Some(Stretch { key: 4.0, start: 5.0, end: 6.0 }), 1.0);
        let part = words(job.choosing(false));
        assert!(part.contains("-y -noaccurate_seek -ss 4.000500 -t 3.000000 -i a.mp4"), "{part}");
        assert!(part.contains("-vf trim=start=0.999000:end=1.999000,setpts=PTS-STARTPTS,select=") && part.contains("prev_selected_t,0.050000)"), "{part}");
        // the keyframes will do for a long one that has enough of them, unless that has come to nothing
        job.sparse = true;
        assert!(words(job.choosing(true)).contains("-skip_frame nokey") && !words(job.choosing(false)).contains("nokey") && !words(job.making(true, Path::new("a.gif"))).contains("nokey"));
    }

    #[test]
    fn a_size_is_worked_out_from_what_changes() {
        let info = MediaInfo::default();
        let sample = |count: usize| Sample { info: &info, from: 2.0, length: count as f64 / 20.0, fps: 20.0, count, runs: RUNS, pictures: "null".into() };
        // six runs, each with a whole picture in front
        let runs = [1000, 100, 110, 90, 100].repeat(RUNS);
        assert_eq!(sample(481).total(&runs), AROUND + 1000 + 48_000);
        // of a short one all is known, and the first of a run is one like the others
        assert_eq!(sample(6).total(&[1000, 100, 100, 100, 100, 700]), AROUND + 2100);
        assert_eq!(sample(1).total(&[1000]), AROUND + 1000);
        assert!(sample(6).once(false).1.contains("select='1'"));
        let (read, graph) = sample(105).once(true);
        assert!(graph.contains("select='between(n,0,4)+between(n,20,24)+") && graph.contains("between(n,100,104)'"), "{graph}");
        assert!(words(read).starts_with("-hwaccel auto -ss 2.000000 -t 5.250000 -i"));
        let (read, graph) = sample(480).in_places(&[(2.0, 0), (8.0, 4)], false);
        assert!(words(read).ends_with("-noaccurate_seek -ss 8.000500 -i "));
        assert!(graph.contains("[1:V:0]setpts=PTS-STARTPTS,fps=20.000000:start_time=0:round=up,trim=start_frame=4:end_frame=9,null[run1];") && graph.ends_with("[run0][run1]concat=n=2"), "{graph}");
        assert_eq!(sizes("#software: Lavf\n#sar 0: 1/1\n0,          0,          0,        1,    58624, 0xa707b039\n0,          1,          1,        1,      312, 0x014c0da5, S=1, 1024\n"), [58624, 312]);
    }
}
