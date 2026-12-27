//! A clip as a GIF: it plays wherever a picture is shown, over and over, without sound.
//!
//! It has no more than 256 colours for all of its frames, so those are chosen first, in a pass of its own. Within one graph ffmpeg would
//! keep every frame in memory until it has seen the last one.
//!
//! Measured on recordings and films at 480p: ordered dithering of this strength comes out a fifth to three fifths smaller
//! than ffmpeg's usual one, shows next to no bands, and doesn't shimmer. The usual one is some 2 dB closer to the clip. With 64
//! colours it takes 0.55 to 0.66 times as much, and some of the clip's colours are lost. New ones for every frame can take three
//! times as much.

use std::ffi::OsString;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::colour::{for_every_screen, Filters};
use crate::errors::{explain, explain_io, DAMAGED};
use crate::ffmpeg::{command, run_until, worker, Tools, PATIENCE};
use crate::fit::sized;
use crate::frames::{parse_frame, stretch, Stretch, GAP};
use crate::job::{run_job, Canceller, QUIET, REPORT, TIMED};
use crate::names::{hold, sweep, unique_path, Kind, Scratch, Work};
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
/// How much of the work choosing the colours is: all of the clip is decoded for it, or only the keyframes.
const FIRST_PASS: f64 = 0.25;
const BY_KEYFRAMES: f64 = 0.05;

/// How near its colours come to the clip's, and what they may weigh.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum GifQuality {
    /// few colours
    Low,
    /// all that there can be, in a pattern that is the same in every frame
    #[default]
    Medium,
    /// the same number, mixed as finely as it goes
    High,
}

impl GifQuality {
    /// How the colours are chosen: so many of them.
    fn colours(self) -> &'static str {
        match self {
            GifQuality::Low => "palettegen=max_colors=64",
            GifQuality::Medium | GifQuality::High => "palettegen",
        }
    }

    /// How the ones in between are made of them.
    fn mixed(self) -> &'static str {
        match self {
            GifQuality::Low | GifQuality::Medium => "paletteuse=dither=bayer:bayer_scale=4:diff_mode=rectangle",
            GifQuality::High => "paletteuse=dither=sierra2_4a:diff_mode=rectangle",
        }
    }
}

/// Choices the person can make. None, or more than the clip has, leaves it to us.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct GifPrefs {
    pub quality: GifQuality,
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
fn pictures(filters: Filters, video: &Video, (width, height): (u32, u32)) -> String {
    // an even number of pixels makes them a little off square, and a GIF can only say so in steps that show
    for_every_screen(video, filters, width, height, "bgra").join(",") + ",setsar=1"
}

/// So many frames a second, each the one on screen at its moment. ffmpeg would rather take the nearest, and lose the first.
fn paced(fps: f64) -> String {
    format!("fps={fps:.6}:start_time=0:round=up")
}

/// Counts the colours and chooses the best. In steps of two, with black and white among them, because a noisy picture has so
/// many that counting each takes several times as long, and nobody sees the difference.
fn choose(quality: GifQuality) -> String {
    let step = "'bitand(val,254)+gt(val,127)'";
    format!("lutrgb=r={step}:g={step}:b={step},{}", quality.colours())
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
    quality: GifQuality,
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
        a.extend(["-map", "0:V:0", "-vf", &(self.chain(apart) + "," + &choose(self.quality)), "-frames:v", "1", "-update", "1"].map(OsString::from));
        a.push(self.palette.into());
        a
    }

    fn making(&self, quick: bool, target: &Path) -> Vec<OsString> {
        let mut a = self.read(quick, &[]);
        a.extend(["-i".into(), self.palette.into()]);
        let graph = format!("[0:V:0]{}[pictures];[pictures][1:V:0]{}[gif]", self.chain(paced(self.fps)), self.quality.mixed());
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
    let _held = hold(&options.source);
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
    let pictures = pictures(Filters::needed_for(tools, video), video, (width, height));
    let job = Job { info: &info, stretch, length, fps, quality: options.prefs.quality, pictures, palette: &palette, sparse };
    if let Some(folder) = options.target.parent().filter(|d| !d.as_os_str().is_empty()) {
        fs::create_dir_all(folder).map_err(|e| explain_io(&e))?;
        sweep(folder);
    }
    let work = Work::on(&options.target, Kind::Recode);
    // a folder that takes no files is told of at once, not after the first pass
    File::create(&*work).map_err(|e| explain_io(&e))?;
    let first = if sparse { BY_KEYFRAMES } else { FIRST_PASS };
    let mut make = |quick: bool| {
        run_job(worker(ffmpeg).args(job.choosing(quick)), length, cancel, &mut |_| {})?;
        on_fraction(first);
        run_job(worker(ffmpeg).args(job.making(quick, &work)), length, cancel, &mut |f| on_fraction(first + f * (1.0 - first)))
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

/// Frames that follow each other are what a GIF is made of: each only takes what has changed. So its size is measured on
/// runs of so many frames. With five of them, four changes, it doesn't matter that every other frame of a recording at 30
/// or 60 FPS moves twice as far at 20.
const RUN: usize = 5;
/// So many runs, or twice as many where that costs little.
const RUNS: usize = 6;
/// From so many seconds on there is likely to be more than one scene, and it takes twice as many. Not for pictures larger
/// than this: each run may need a decoder of its own, and theirs take much memory.
const SCENES: f64 = 30.0;
const LARGE: u32 = 1920 * 1088;
/// So many pixels are decoded in a second or so, or in much less with a graphics card's help. What has no more than that is
/// read from its beginning to its end.
const QUICK: f64 = 0.5e9;
/// And so is what has up to so many times more, if the runs say that they can't speak for the rest.
const PATIENT: f64 = 15.0;
/// Where all of it is read, a copy of all of it is made as well, this high. Its frames wait in memory until the colours are
/// chosen, so there is an end to how many there may be: this is about 70 MB.
const COPY: u32 = 90;
const COPIED: usize = 1200;
/// So far off the runs may be. They are on films and games, but not on a screen on which something happens now and then.
const OFF: f64 = 0.15;
/// What is in front of the first frame and after the last one, without the colours, which ffmpeg counts to the first.
const AROUND: u64 = 20;

/// The frames that are weighed: `length` seconds from `from` on, of which there will be `count` at this rate.
struct Sample<'a> {
    info: &'a MediaInfo,
    from: f64,
    length: f64,
    fps: f64,
    count: usize,
    quality: GifQuality,
    pictures: String,
    /// the same for the small copy
    copy: String,
}

/// What ffmpeg is asked to read, and what to do with it.
type Asked = (Vec<OsString>, String);

impl Sample<'_> {
    /// All of a short one is weighed, and then nothing has to be guessed.
    fn is_all(&self) -> bool {
        self.count <= 2 * RUNS * RUN
    }

    /// Where the runs begin that are taken from all of it.
    fn places(&self) -> impl Iterator<Item = usize> + '_ {
        (0..2 * RUNS).map(|i| i * (self.count - RUN) / (2 * RUNS - 1))
    }

    /// Reads it from its beginning to its end. `quick`: with the graphics card's help.
    fn once(&self, quick: bool) -> Asked {
        let mut a: Vec<OsString> = ["-hwaccel", "auto"].iter().filter(|_| quick).map(OsString::from).collect();
        a.extend(["-ss", &self.info.seek(self.from), "-t", &format!("{:.6}", self.length), "-i"].map(OsString::from));
        a.push(self.info.path.clone().into());
        let (paced, pictures) = (paced(self.fps), &self.pictures);
        if self.is_all() {
            return (a, format!("[0:V:0]{paced},{pictures}"));
        }
        let wanted = self.places().map(|n| format!("between(n,{n},{})", n + RUN - 1)).collect::<Vec<_>>().join("+");
        (a, format!("[0:V:0]{paced},split[all][some];[all]{}[copy];[some]select='{wanted}',{pictures}", self.copy))
    }

    /// A moment for each of so many runs, evenly spread: as the keyframe before it and how many frames later that is. If more than
    /// `most` seconds had to be decoded for them, they move nearer to their keyframes. None if there are only one or two of
    /// those, and reading all of it isn't too much.
    fn moments(&self, tools: &Tools, runs: usize, most: f64, cancel: &Canceller) -> Result<Option<Vec<(f64, usize)>>, String> {
        let last = self.length - 2.0 * RUN as f64 / self.fps;
        let wanted: Vec<f64> = (0..runs).map(|i| self.from + (self.length * (i as f64 + 0.5) / runs as f64).min(last)).collect();
        let keys: Vec<f64> = keys_before(tools, self.info, &wanted, cancel)?.into_iter().zip(&wanted).map(|(key, at)| key.unwrap_or(*at)).collect();
        let after = |i: usize| wanted[i] - keys[i];
        if keys.chunk_by(|a, b| a == b).count() < 3 && self.length < 3.0 * most && self.count <= COPIED {
            return Ok(None);
        }
        let nearer = (most / (0..runs).map(after).sum::<f64>()).min(1.0);
        Ok(Some((0..runs).map(|i| (keys[i], (after(i) * nearer * self.fps) as usize)).collect()))
    }

    /// Begins at each of these.
    fn in_places(&self, moments: &[(f64, usize)], quick: bool) -> Asked {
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

    /// The bytes that each of the frames takes, and each of the copy's if there is one.
    fn weigh(&self, ffmpeg: &Path, asked: &dyn Fn(bool) -> Asked, cancel: &Canceller) -> Result<[Vec<u64>; 2], String> {
        let mixed = self.quality.mixed();
        let weigh = |quick: bool| {
            let (read, graph) = asked(quick);
            let copied = graph.contains("[copy]");
            // one frame of each run is enough to choose the colours by
            let few = if self.is_all() { String::new() } else { format!("select=not(mod(n\\,{RUN})),") };
            let (shared, copy) = if copied { (",split[palette][same]", format!(";[copy][same]{mixed}[small]")) } else { ("[palette]", String::new()) };
            let graph = format!("{graph},setpts=N/{:.6}/TB,split[one][other];[one]{few}{}{shared};[other][palette]{mixed}[gif]{copy}", self.fps, choose(self.quality));
            let mut ask = command(ffmpeg);
            ask.args(QUIET).args(read).args(["-filter_complex", &graph, "-map", "[gif]"]).args(["-map", "[small]"].iter().filter(|_| copied));
            ask.args(["-c:v", "gif"]).args(TIMED).args(["-f", "framecrc", "-"]);
            let ran = run_until(&mut ask, Duration::from_secs(300), cancel)?;
            let sizes = sizes(&ran.text());
            if ran.code == Some(0) && !sizes[0].is_empty() { Ok(sizes) } else { Err(explain(&ran.stderr)) }
        };
        // as above
        weigh(true).or_else(|why| if cancel.is_cancelled() { Err(why) } else { weigh(false) })
    }

    /// What all of it takes, going by these.
    fn total(&self, [sizes, copy]: &[Vec<u64>; 2]) -> u64 {
        if self.is_all() {
            return AROUND + sizes.iter().sum::<u64>();
        }
        // the first one of a run is a whole picture, as only the very first will be
        let changes = sizes.chunks(RUN).flat_map(|run| &run[1..]);
        let (many, changes) = (changes.clone().count().max(1), changes.sum::<u64>());
        if copy.is_empty() {
            return AROUND + sizes[0] + (changes as f64 / many as f64 * (self.count - 1) as f64).round() as u64;
        }
        // the copy tells how much of what happens the runs have seen
        let seen = |n: usize| copy.get(n).copied().unwrap_or(0);
        let seen = seen(0) + self.places().flat_map(|n| n + 1..n + RUN).map(seen).sum::<u64>();
        let rest = copy.iter().sum::<u64>() as f64 / seen.max(1) as f64;
        AROUND + ((sizes[0] + changes) as f64 * rest).round() as u64
    }

    /// Whether other runs could well have come to another size: what these saw differs too much, or is so little that a single new
    /// picture somewhere between them would count.
    fn is_doubtful(&self, sizes: &[u64]) -> bool {
        let runs: Vec<f64> = sizes.chunks(RUN).map(|run| run[1..].iter().sum::<u64>() as f64).collect();
        let (many, sum) = (runs.len() as f64, runs.iter().sum::<f64>());
        let spread = (runs.iter().map(|run| (run - sum / many).powi(2)).sum::<f64>() * many / (many - 1.0).max(1.0)).sqrt();
        spread > OFF * sum || sizes[0] as f64 > OFF * sum / (many * (RUN - 1) as f64) * self.count as f64
    }
}

/// ffmpeg's list of what it has encoded: "0, 5, 5, 1, 58624, 0xdc46e96f", the first being which of the two it is of and the
/// fifth the bytes.
fn sizes(list: &str) -> [Vec<u64>; 2] {
    ["0", "1"].map(|which| {
        let of = list.lines().map(|line| line.split(',').map(str::trim).collect::<Vec<_>>()).filter(|parts| parts[0] == which);
        of.filter_map(|parts| parts.get(4)?.parse().ok()).collect()
    })
}

/// How large the GIF will be, found out by making some of its frames, which takes a second or two. Where they turn out to say little
/// about the others, as on a screen on which something happens now and then, `rough` hears of that size, and all of the clip is
/// looked at, which can take several times as long. Until it ends or is cancelled, the file can't be moved or deleted.
pub fn estimate_gif(tools: &Tools, info: &MediaInfo, range: Option<(f64, f64)>, prefs: GifPrefs, cancel: &Canceller, rough: &mut dyn FnMut(u64)) -> Result<u64, String> {
    let ffmpeg = tools.ffmpeg()?;
    let video = info.picture()?;
    let whole = video.length.filter(|l| *l > 0.0).map_or_else(|| info.known_length(), Ok)?;
    let (from, to) = range.map_or((0.0, whole), |(from, to)| (from, to.min(whole)));
    let ((width, height, fps), length) = (prefs.shape(video), (to - from).max(0.0));
    let filters = Filters::needed_for(tools, video);
    let [pictures, copy] = [(width, height), sized((width, height), COPY)].map(|size| pictures(filters, video, size));
    let sample = Sample { info, from, length, fps, count: ((length * fps).round() as usize).max(1), quality: prefs.quality, pictures, copy };
    let most = QUICK / (f64::from(video.width) * f64::from(video.height) * video.fps.max(1.0));
    let runs = if length > SCENES && video.width * video.height <= LARGE { 2 * RUNS } else { RUNS };
    let long = (length > most || sample.count > COPIED) && !sample.is_all();
    if let Some(moments) = if long { sample.moments(tools, runs, most, cancel)? } else { None } {
        let weighed = sample.weigh(ffmpeg, &|quick| sample.in_places(&moments, quick), cancel)?;
        let size = sample.total(&weighed);
        if !sample.is_doubtful(&weighed[0]) || length > PATIENT * most || sample.count > COPIED {
            return Ok(size);
        }
        rough(size);
    }
    Ok(sample.total(&sample.weigh(ffmpeg, &|quick| sample.once(quick), cancel)?))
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
        let shape = |video: Video, height, fps| GifPrefs { height, fps, ..Default::default() }.shape(&video);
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
        let mut job = Job { info: &info, stretch: None, length: 24.0, fps: 20.0, quality: GifQuality::Medium, pictures: "scale=854:480,format=bgra".into(), palette: Path::new("p.png"), sparse: false };
        let first = words(job.choosing(true));
        assert!(first.contains("-hwaccel auto -i a.mp4 -map 0:V:0 -vf select='isnan(prev_selected_t)+gte(t-prev_selected_t,0.500000)',scale=854:480,format=bgra,lutrgb=r='bitand(val,254)+gt(val,127)':g=") && first.contains(",palettegen "), "{first}");
        let second = words(job.making(true, Path::new("a.gif")));
        assert!(second.contains("-i a.mp4 -i p.png -filter_complex [0:V:0]fps=20.000000:start_time=0:round=up,scale=854:480,format=bgra[pictures];[pictures][1:V:0]paletteuse="), "{second}");
        assert!(second.contains("-loop 0") && second.ends_with("-f gif -progress pipe:1 -nostats a.gif"), "{second}");
        // fewer of them, or as many and mixed more finely
        for (quality, colours, mixed) in [(GifQuality::Low, ",palettegen=max_colors=64 ", "=dither=bayer:"), (GifQuality::High, ",palettegen ", "=dither=sierra2_4a:")] {
            job.quality = quality;
            assert!(words(job.choosing(true)).contains(colours) && words(job.making(true, Path::new("a.gif"))).contains(mixed), "{quality:?}");
        }
        // a part, from the keyframe before it, and never more frames than it will have
        (job.stretch, job.length) = (Some(Stretch { key: 4.0, start: 5.0, end: 6.0 }), 1.0);
        let part = words(job.choosing(false));
        assert!(part.contains("-y -noaccurate_seek -ss 4.000500 -t 3.000000 -i a.mp4"), "{part}");
        assert!(part.contains("-vf trim=start=0.999000:end=1.999000,setpts=PTS-STARTPTS,select=") && part.contains("prev_selected_t,0.050000)"), "{part}");
        // the keyframes will do for a long one that has enough of them, unless that has come to nothing
        job.sparse = true;
        assert!(words(job.choosing(true)).contains("-skip_frame nokey") && !words(job.choosing(false)).contains("nokey") && !words(job.making(true, Path::new("a.gif"))).contains("nokey"));
    }

    fn sample(info: &MediaInfo, count: usize) -> Sample<'_> {
        Sample { info, from: 2.0, length: count as f64 / 20.0, fps: 20.0, count, quality: GifQuality::Low, pictures: "large".into(), copy: "small".into() }
    }

    #[test]
    fn a_size_is_worked_out_from_what_changes() {
        let info = MediaInfo::default();
        let sample = |count| sample(&info, count);
        // six runs, each with a whole picture in front
        let runs = [1000, 100, 110, 90, 100].repeat(RUNS);
        assert_eq!(sample(481).total(&[runs, vec![]]), AROUND + 1000 + 48_000);
        // of a short one all is known, and the first of a run is one like the others
        assert_eq!(sample(6).total(&[vec![1000, 100, 100, 100, 100, 700], vec![]]), AROUND + 2100);
        assert_eq!(sample(1).total(&[vec![1000], vec![]]), AROUND + 1000);
        // nothing moves but somewhere between the runs, and only the copy has seen it
        let mut copy = vec![1; 500];
        (copy[0], copy[12]) = (100, 100);
        let runs = [1000, 10, 10, 10, 10].repeat(2 * RUNS);
        assert_eq!(sample(500).total(&[runs, copy]), AROUND + (1480.0_f64 * 698.0 / 148.0).round() as u64);
    }

    #[test]
    fn runs_that_differ_or_say_nothing_are_not_believed() {
        let info = MediaInfo::default();
        let doubtful = |count, runs: [u64; RUNS]| sample(&info, count).is_doubtful(&runs.map(|change| [1000, change, change, change, change]).concat());
        assert!(!doubtful(200, [100, 120, 90, 110, 100, 80]));
        assert!(doubtful(200, [100, 0, 0, 110, 100, 0]));
        // as good as nothing happens in any of them. In the course of an hour, one new picture wouldn't count
        assert!(doubtful(200, [1; RUNS]) && !doubtful(72_000, [1; RUNS]));
    }

    #[test]
    fn all_of_it_is_read_with_a_small_copy_or_only_some_places() {
        let info = MediaInfo::default();
        let sample = |count| sample(&info, count);
        assert_eq!(sample(60).once(false).1, format!("[0:V:0]{},large", paced(20.0)));
        let (read, graph) = sample(115).once(true);
        assert!(graph.contains(",split[all][some];[all]small[copy];[some]select='between(n,0,4)+between(n,10,14)+") && graph.ends_with("+between(n,110,114)',large"), "{graph}");
        assert!(words(read).starts_with("-hwaccel auto -ss 2.000000 -t 5.750000 -i"));
        let (read, graph) = sample(480).in_places(&[(2.0, 0), (8.0, 4)], false);
        assert!(words(read).ends_with("-noaccurate_seek -ss 8.000500 -i "));
        assert!(graph.contains("[1:V:0]setpts=PTS-STARTPTS,fps=20.000000:start_time=0:round=up,trim=start_frame=4:end_frame=9,large[run1];") && graph.ends_with("[run0][run1]concat=n=2"), "{graph}");
        let list = "#software: Lavf\n#sar 0: 1/1\n0,          0,          0,        1,    58624, 0xa707b039\n1,          0,          0,        1,      900, 0xa707b039\n0,          1,          1,        1,      312, 0x014c0da5, S=1, 1024\n";
        assert_eq!(sizes(list), [vec![58624, 312], vec![900]]);
    }
}
