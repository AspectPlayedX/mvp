//! Looking at a file: one ffprobe call answers everything the dialogs and the jobs ask about it.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::fs::File;
use std::path::{Path, PathBuf};

use crate::errors::{explain, explain_io, explain_reading, DAMAGED};
use crate::ffmpeg::{command, run_until, Tools, PATIENCE};
use crate::job::Canceller;
use crate::names::{file_size, Work};
use crate::{human_size, mp4};

/// What is in a file. Reading it takes about a tenth of a second, so keep it for as long as the file is open.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MediaInfo {
    pub path: PathBuf,
    /// bytes
    pub size: u64,
    /// seconds; 0 when nothing in the file tells
    pub duration: f64,
    /// ffprobe's names for the file type, e.g. "mov,mp4,m4a,3gp,3g2,mj2"
    pub format: String,
    /// the picture; covers and thumbnails don't count
    pub video: Option<Video>,
    /// what language the picture is said to be in: three letters, or empty
    pub language: String,
    /// in the file's order, which is how tracks are counted everywhere here
    pub audio: Vec<Audio>,
    pub subtitles: usize,
    /// the clock at the first frame. Players and marks count from here; ffmpeg's packets don't
    pub(crate) start: f64,
    /// and how long before it ffmpeg begins to count, see `began`
    pub(crate) lead: f64,
    /// data tracks, covers and the like
    pub(crate) others: usize,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Video {
    /// ffmpeg's name, e.g. "hevc"
    pub codec: String,
    /// how the mp4 labels it, e.g. "hvc1"
    pub tag: String,
    /// the picture as it is shown: turned upright, with square pixels
    pub width: u32,
    pub height: u32,
    /// quarter turns the player makes to show it upright, in degrees against the clock: 0, 90, 180 or 270
    pub rotation: u32,
    /// frames per second; 0 when unknown
    pub fps: f64,
    pub pix_fmt: String,
    pub colour: Colour,
    /// seconds, when the file says
    pub(crate) length: Option<f64>,
    /// the same as ffmpeg writes it, e.g. "60000/1001"
    pub(crate) rate: String,
    /// ticks per second of the file's clock
    pub(crate) timescale: u32,
    /// pixels as stored aren't square, so showing them takes scaling
    pub(crate) stretched: bool,
    /// frames are stored in another order than they are shown in
    pub(crate) reordered: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Audio {
    /// ffmpeg's name, e.g. "aac"
    pub codec: String,
    /// what the recorder called it, e.g. "Mic"; often empty
    pub title: String,
    /// three letters, or empty
    pub language: String,
    /// flagged as the one to play when nothing else is chosen
    pub default: bool,
    /// flagged as the language it was made in
    pub original: bool,
    pub channels: u32,
    /// bits per second, when the file says
    pub bitrate: Option<f64>,
    /// seconds, when the file says
    pub(crate) length: Option<f64>,
    /// when it begins, by the file's own clock
    pub(crate) start: Option<f64>,
    /// How loud it is to be in whatever is made of the file: 1 is as recorded, 0 is silence. Not in the file, but set by
    /// `MediaInfo::at_levels`.
    pub(crate) level: f32,
}

impl Default for Audio {
    fn default() -> Audio {
        Audio { codec: String::new(), title: String::new(), language: String::new(), default: false, original: false, channels: 0, bitrate: None, length: None, start: None, level: 1.0 }
    }
}

/// ffmpeg's names for how the numbers stand for colours; empty where the file doesn't say.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Colour {
    pub primaries: String,
    pub transfer: String,
    pub matrix: String,
    pub range: String,
}

impl Colour {
    /// Brighter than an ordinary screen: shown as it is on one, the picture looks washed out.
    pub fn is_hdr(&self) -> bool {
        matches!(self.transfer.as_str(), "smpte2084" | "arib-std-b67")
    }

    /// ffmpeg's flags to label an encode the same way.
    pub(crate) fn flags(&self) -> Vec<String> {
        [("-color_primaries", &self.primaries), ("-color_trc", &self.transfer), ("-colorspace", &self.matrix), ("-color_range", &self.range)]
            .into_iter()
            .filter(|(_, value)| !value.is_empty())
            .flat_map(|(flag, value)| [flag.to_string(), value.clone()])
            .collect()
    }
}

impl Audio {
    /// Louder or quieter takes encoding it anew.
    pub(crate) fn as_recorded(&self) -> bool {
        (self.level - 1.0).abs() < 0.005
    }

    /// ffmpeg knows what it is, and can decode it. iPhones add a track that only Apple's players know.
    pub(crate) fn readable(&self) -> bool {
        !self.codec.is_empty()
    }

    pub(crate) fn kbps(&self) -> Option<u32> {
        self.bitrate.map(|b| (b / 1000.0).ceil() as u32)
    }
}

impl Video {
    /// More than eight bits per colour. Only those take two bytes, so only their names end in a byte order.
    pub(crate) fn ten_bit(&self) -> bool {
        self.pix_fmt.ends_with("le") || self.pix_fmt.ends_with("be")
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tracks {
    pub video: usize,
    pub audio: usize,
    pub subtitle: usize,
    pub other: usize,
}

impl Tracks {
    pub fn total(&self) -> usize {
        self.video + self.audio + self.subtitle + self.other
    }

    /// How many tracks end up in a file with this extension.
    pub fn kept(&self, ext: &str) -> usize {
        self.video + self.audio + if keeps_subtitles(ext) { self.subtitle } else { 0 }
    }
}

/// Subtitles are only carried into Matroska: MP4 and MOV would need them converted, which is no longer lossless.
pub(crate) fn keeps_subtitles(ext: &str) -> bool {
    ext == ".mkv"
}

impl MediaInfo {
    /// The tracks in the file, by kind.
    pub fn tracks(&self) -> Tracks {
        Tracks { video: usize::from(self.video.is_some()), audio: self.audio.len(), subtitle: self.subtitles, other: self.others }
    }

    /// Whether its audio tracks are parts, the game, the microphone, everyone's voice, that recorders keep apart. A film's are
    /// translations and say in which language.
    pub fn is_recording(&self) -> bool {
        self.audio.len() > 1 && self.audio.iter().all(|track| track.language.is_empty())
    }

    /// e.g. "h264, 312.4 MB"
    pub fn describe(&self) -> String {
        let codec = self.video.as_ref().map(|v| v.codec.as_str()).or(self.audio.first().map(|a| a.codec.as_str()));
        format!("{}, {}", codec.unwrap_or("unknown"), human_size(self.size))
    }

    /// With its audio tracks as loud as this in what is made of it, in their order. Those that aren't told stay as they are.
    pub fn at_levels(mut self, levels: &[f32]) -> MediaInfo {
        for (track, level) in self.audio.iter_mut().zip(levels) {
            track.level = if level.is_finite() { level.clamp(0.0, 4.0) } else { 1.0 };
        }
        self
    }

    /// This moment as ffmpeg's -ss wants it.
    pub(crate) fn seek(&self, t: f64) -> String {
        format!("{:.6}", t + self.lead)
    }

    /// What goes in front of -i for a file that is read whole, to have it begin at 0.
    pub(crate) fn whole(&self) -> Vec<String> {
        if self.lead > 0.0 { vec!["-itsoffset".into(), format!("{:.6}", -self.lead)] } else { Vec::new() }
    }

    pub(crate) fn picture(&self) -> Result<&Video, String> {
        self.video.as_ref().ok_or_else(|| "No Picture In This File".to_string())
    }

    /// AVI has no place for when a frame is shown, only for the order they are stored in. Mostly that is the same.
    pub(crate) fn tells_times(&self) -> bool {
        self.format != "avi" || !self.video.as_ref().is_some_and(|v| v.reordered)
    }

    pub(crate) fn known_length(&self) -> Result<f64, String> {
        if self.duration > 0.0 { Ok(self.duration) } else { Err("Unknown Length".into()) }
    }

    /// Refuse the beginning of a file that broke off where all of it is wanted, before minutes go into it.
    pub(crate) fn expect_whole(&self) -> Result<(), String> {
        let broken = self.format.contains("mp4") && mp4::breaks_off(&self.path);
        if broken { Err(DAMAGED.into()) } else { Ok(()) }
    }

    /// How long the picture is by the file's index, or the sound where there is no picture. None for files that have no
    /// index: what is known of their length is a guess, and proves nothing.
    pub(crate) fn indexed_length(&self) -> Option<f64> {
        let indexed = ["mp4", "matroska"].iter().any(|f| self.format.contains(f));
        let sound = || self.audio.iter().filter_map(|a| a.length).max_by(f64::total_cmp);
        self.video.as_ref().map_or_else(sound, |v| v.length).filter(|_| indexed)
    }
}

/// Give a file we have written its name, once it has proved to be what it should: a picture, unless only sound was
/// wanted, at least about `promised` seconds long. A source that breaks off in the middle ends early, and ffmpeg calls
/// that a success.
pub(crate) fn accept(tools: &Tools, work: Work, target: &Path, only_sound: bool, promised: Option<f64>) -> Result<MediaInfo, String> {
    let written = probe(tools, &work)?;
    let length = written.indexed_length().unwrap_or(written.duration);
    let leeway = |promised: f64| 1.0 + (promised / 100.0).min(4.0);
    if length <= 0.0 || (written.video.is_none() && !only_sound) || promised.is_some_and(|promised| length < promised - leeway(promised)) {
        return Err(DAMAGED.into());
    }
    work.keep(target).map_err(|e| explain_io(&e))?;
    Ok(MediaInfo { path: target.to_path_buf(), ..written })
}

/// Everything about one file. The error is a few words for the screen.
pub fn probe(tools: &Tools, path: &Path) -> Result<MediaInfo, String> {
    probe_until(tools, path, &Canceller::default())
}

/// The same for a file that may have to be let go of before that.
pub fn probe_until(tools: &Tools, path: &Path, cancel: &Canceller) -> Result<MediaInfo, String> {
    let entries = "format=format_name,start_time,duration:\
        stream=codec_type,codec_name,codec_tag_string,width,height,sample_aspect_ratio,pix_fmt,time_base,r_frame_rate,avg_frame_rate,start_time,duration,bit_rate,channels,has_b_frames,\
        color_range,color_space,color_transfer,color_primaries:\
        stream_tags=title,name,language,BPS,DURATION:stream_disposition=attached_pic,default,original:stream_side_data=rotation";
    let ffprobe = tools.ffprobe()?;
    let mut ask = command(ffprobe);
    ask.args(["-v", "error", "-show_entries", entries, "-of", "default"].map(OsStr::new)).arg(path);
    let ran = run_until(&mut ask, PATIENCE, cancel)?;
    let info = parse(&ran.text());
    if info.format.is_empty() {
        return Err(File::open(path).map_or_else(|e| explain_reading(&e), |_| explain(&ran.stderr)));
    }
    let info = MediaInfo { path: path.to_path_buf(), size: file_size(path), ..info };
    let told = info.duration > 0.0 || info.video.is_none();
    Ok(if told { info } else { MediaInfo { duration: measure(ffprobe, &info, cancel), ..info } })
}

/// When the first frame is there, given when ffprobe says the file starts. In Matroska, ffmpeg before 7 counts from what the
/// sound's decoder needs to get going, about 20 ms that nobody hears and no player counts.
pub(crate) fn began(format: &str, start_time: f64) -> f64 {
    if format.contains("matroska") { start_time.max(0.0) } else { start_time }
}

/// The length of a recording whose recorder never got to write it down, which a crash does. Looks at every frame, so it
/// can take seconds. 0 when the frames don't carry their times either.
fn measure(ffprobe: &Path, info: &MediaInfo, cancel: &Canceller) -> f64 {
    let mut ask = command(ffprobe);
    ask.args(["-v", "error", "-select_streams", "v:0", "-show_entries", "packet=pts_time,duration_time", "-of", "csv=p=0"]).arg(&info.path);
    let end = |line: &str| {
        let mut parts = line.trim().split(',').map(|part| part.parse::<f64>().ok());
        Some(parts.next()?? + parts.next().flatten().unwrap_or(0.0))
    };
    let ran = run_until(&mut ask, PATIENCE, cancel);
    ran.map_or(0.0, |ran| ran.text().lines().filter_map(end).max_by(f64::total_cmp).map_or(0.0, |end| (end - info.start).max(0.0)))
}

/// The tracks in a file, by kind. Zeros when it can't be read.
pub fn count_tracks(tools: &Tools, path: &Path) -> Tracks {
    probe(tools, path).unwrap_or_default().tracks()
}

/// The first audio track's codec, e.g. "aac"; empty when there is none.
pub fn audio_codec(tools: &Tools, path: &Path) -> String {
    probe(tools, path).unwrap_or_default().audio.first().map_or(String::new(), |a| a.codec.clone())
}

/// e.g. "h264, 312.4 MB"
pub fn describe_file(tools: &Tools, path: &Path) -> String {
    probe(tools, path).unwrap_or(MediaInfo { size: file_size(path), ..MediaInfo::default() }).describe()
}

/// ffprobe's default format: "[STREAM]", one "key=value" per line, "[/STREAM]".
fn parse(text: &str) -> MediaInfo {
    let mut info = MediaInfo::default();
    let mut fields: HashMap<&str, &str> = HashMap::new();
    for line in text.lines().map(str::trim) {
        match line {
            "[STREAM]" | "[FORMAT]" => fields.clear(),
            "[/STREAM]" => add_stream(&mut info, &fields),
            "[/FORMAT]" => {
                info.format = text_of(&fields, "format_name");
                info.duration = number(&fields, "duration").unwrap_or(0.0);
                let start_time = number(&fields, "start_time").unwrap_or(0.0);
                info.start = began(&info.format, start_time);
                info.lead = info.start - start_time;
            }
            _ => fields.extend(line.split_once('=')),
        }
    }
    info
}

fn text_of(fields: &HashMap<&str, &str>, key: &str) -> String {
    fields.get(key).filter(|v| !["unknown", "reserved", "N/A", "und"].contains(*v)).map_or(String::new(), |v| v.trim().to_string())
}

fn number(fields: &HashMap<&str, &str>, key: &str) -> Option<f64> {
    fields.get(key)?.parse().ok().filter(|n: &f64| n.is_finite())
}

/// "60000/1001" or "4:3" as a number.
fn ratio(fields: &HashMap<&str, &str>, key: &str) -> Option<f64> {
    let (n, d) = fields.get(key)?.split_once(['/', ':'])?;
    Some(n.parse::<f64>().ok()? / d.parse::<f64>().ok()?).filter(|r| r.is_finite() && *r > 0.0)
}

/// How long a track is: mp4 counts seconds, Matroska writes "00:01:02.500000000".
fn length(fields: &HashMap<&str, &str>) -> Option<f64> {
    let clock = || fields.get("TAG:DURATION")?.split(':').try_fold(0.0, |all, part| Some(all * 60.0 + part.parse::<f64>().ok()?));
    number(fields, "duration").or_else(clock)
}

fn add_stream(info: &mut MediaInfo, fields: &HashMap<&str, &str>) {
    match fields.get("codec_type").copied() {
        Some("video") if info.video.is_none() && fields.get("DISPOSITION:attached_pic") != Some(&"1") => {
            (info.video, info.language) = (Some(video(fields)), text_of(fields, "TAG:language"));
        }
        Some("audio") => info.audio.push(Audio {
            codec: text_of(fields, "codec_name"),
            title: ["TAG:title", "TAG:name"].map(|key| text_of(fields, key)).into_iter().find(|t| !t.is_empty()).unwrap_or_default(),
            language: text_of(fields, "TAG:language"),
            default: fields.get("DISPOSITION:default") == Some(&"1"),
            original: fields.get("DISPOSITION:original") == Some(&"1"),
            channels: number(fields, "channels").unwrap_or(0.0) as u32,
            bitrate: number(fields, "bit_rate").or(number(fields, "TAG:BPS")),
            length: length(fields),
            start: number(fields, "start_time"),
            ..Audio::default()
        }),
        Some("subtitle") => info.subtitles += 1,
        _ => info.others += 1,
    }
}

fn video(fields: &HashMap<&str, &str>) -> Video {
    let (width, height) = (number(fields, "width").unwrap_or(0.0), number(fields, "height").unwrap_or(0.0));
    let square = ratio(fields, "sample_aspect_ratio").unwrap_or(1.0);
    let shown = ((width * square).round() as u32, height as u32);
    let rotation = (number(fields, "rotation").unwrap_or(0.0) / 90.0).round().rem_euclid(4.0) as u32 * 90;
    let (width, height) = if rotation % 180 == 90 { (shown.1, shown.0) } else { shown };
    // the first is the rate the clock can hold, the second what is really there. They part where frames come unevenly
    let (nominal, average) = (ratio(fields, "r_frame_rate").unwrap_or(0.0), ratio(fields, "avg_frame_rate").unwrap_or(0.0));
    let even = average <= 0.0 || (nominal / average - 1.0).abs() < 0.02;
    Video {
        codec: text_of(fields, "codec_name"),
        tag: text_of(fields, "codec_tag_string"),
        width,
        height,
        rotation,
        fps: if even { nominal } else { average },
        rate: text_of(fields, if even { "r_frame_rate" } else { "avg_frame_rate" }),
        pix_fmt: text_of(fields, "pix_fmt"),
        colour: Colour {
            primaries: text_of(fields, "color_primaries"),
            transfer: text_of(fields, "color_transfer"),
            matrix: text_of(fields, "color_space"),
            range: text_of(fields, "color_range"),
        },
        length: length(fields),
        timescale: fields.get("time_base").and_then(|t| t.split_once('/')).and_then(|(_, d)| d.parse().ok()).unwrap_or(90_000),
        stretched: (square - 1.0).abs() > 0.001,
        reordered: number(fields, "has_b_frames").is_some_and(|n| n > 0.0),
    }
}

/// The file type that holds a copy of this audio as it is: m4a for AAC, mp3 for MP3 and so on.
/// Formats that take one track only become mka when there are several.
pub fn audio_extension(codec: &str, tracks: usize) -> &'static str {
    let single = match codec {
        "aac" | "alac" => return ".m4a",
        "mp3" => ".mp3",
        "opus" => ".opus",
        "vorbis" => ".ogg",
        "flac" => ".flac",
        c if c.starts_with("pcm_") => ".wav",
        _ => return ".mka",
    };
    if tracks > 1 { ".mka" } else { single }
}

#[cfg(test)]
mod tests {
    use super::*;

    const REPLAY: &str = "[STREAM]
codec_name=hevc
codec_type=video
codec_tag_string=hvc1
width=2560
height=1440
sample_aspect_ratio=1:1
pix_fmt=yuv420p10le
color_range=tv
color_space=bt2020nc
color_transfer=smpte2084
color_primaries=unknown
r_frame_rate=60000/1001
avg_frame_rate=60000/1001
time_base=1/60000
duration=12.400000
bit_rate=39178962
DISPOSITION:attached_pic=0
TAG:language=und
[/STREAM]
[STREAM]
codec_name=aac
codec_type=audio
codec_tag_string=mp4a
channels=2
r_frame_rate=0/0
start_time=1.378000
bit_rate=146327
TAG:name=Game
[/STREAM]
[STREAM]
codec_name=opus
codec_type=audio
channels=1
duration=N/A
TAG:DURATION=00:01:02.500000000
TAG:language=eng
TAG:title=Mic = me
[/STREAM]
[STREAM]
codec_name=png
codec_type=video
DISPOSITION:attached_pic=1
[/STREAM]
[STREAM]
codec_type=subtitle
[/STREAM]
[FORMAT]
format_name=mov,mp4,m4a,3gp,3g2,mj2
start_time=1.400000
duration=12.500000
[/FORMAT]
";

    #[test]
    fn one_call_answers_everything() {
        let info = parse(REPLAY);
        assert_eq!((info.duration, info.start, info.whole()), (12.5, 1.4, vec![]));
        // ffmpeg 6 on a recording with AAC in Matroska
        let early = parse("[FORMAT]\nformat_name=matroska,webm\nstart_time=-0.023000\nduration=9.0\n[/FORMAT]\n");
        assert_eq!((early.start, early.seek(1.0).as_str(), early.whole().join(" ").as_str()), (0.0, "1.023000", "-itsoffset -0.023000"));
        assert!(info.format.starts_with("mov,mp4"));
        let video = info.video.as_ref().unwrap();
        assert_eq!((video.codec.as_str(), video.tag.as_str(), video.width, video.height, video.rotation), ("hevc", "hvc1", 2560, 1440, 0));
        assert!((video.fps - 59.94).abs() < 0.01);
        assert_eq!((video.rate.as_str(), video.timescale), ("60000/1001", 60000));
        assert!(video.ten_bit() && video.colour.is_hdr() && !video.stretched);
        assert_eq!(video.colour.flags().join(" "), "-color_trc smpte2084 -colorspace bt2020nc -color_range tv");
        let names: Vec<_> = info.audio.iter().map(|a| (a.codec.as_str(), a.title.as_str(), a.language.as_str(), a.channels, a.bitrate)).collect();
        assert_eq!(names, [("aac", "Game", "", 2, Some(146327.0)), ("opus", "Mic = me", "eng", 1, None)]);
        assert_eq!([info.audio[0].start, info.audio[1].start], [Some(1.378), None]);
        assert_eq!(info.tracks(), Tracks { video: 1, audio: 2, subtitle: 1, other: 1 });
        assert_eq!((info.tracks().total(), info.tracks().kept(".mp4"), info.tracks().kept(".mkv")), (5, 3, 4));
        assert_eq!(info.indexed_length(), Some(12.4));
        assert_eq!(MediaInfo { video: None, ..info.clone() }.indexed_length(), Some(62.5));
        // a recording of television has no index, only a guess
        assert_eq!(MediaInfo { format: "mpegts".into(), ..info }.indexed_length(), None);
    }

    #[test]
    fn parts_of_a_recording_have_no_language() {
        let of = |languages: &[&str]| {
            let audio = languages.iter().map(|language| Audio { language: (*language).into(), ..Audio::default() }).collect();
            MediaInfo { audio, ..MediaInfo::default() }.is_recording()
        };
        assert_eq!([of(&["", "", ""]), of(&["eng", "deu"]), of(&["eng", ""]), of(&[""]), of(&[])], [true, false, false, false, false]);
    }

    fn picture(lines: &str) -> Video {
        parse(&format!("[STREAM]\ncodec_type=video\n{lines}\n[/STREAM]\n")).video.unwrap()
    }

    #[test]
    fn sizes_are_as_shown() {
        let phone = picture("width=1920\nheight=1080\n[SIDE_DATA]\nrotation=-90\n[/SIDE_DATA]");
        assert_eq!((phone.width, phone.height, phone.rotation), (1080, 1920, 270));
        let upside_down = picture("width=1920\nheight=1080\nrotation=-180");
        assert_eq!((upside_down.width, upside_down.height, upside_down.rotation), (1920, 1080, 180));
        let dvd = picture("width=720\nheight=576\nsample_aspect_ratio=64:45");
        assert_eq!((dvd.width, dvd.height, dvd.stretched), (1024, 576, true));
    }

    #[test]
    fn uneven_frames_count_by_their_average() {
        assert_eq!(picture("r_frame_rate=60/1\navg_frame_rate=5990/100").fps, 60.0);
        assert_eq!(picture("r_frame_rate=120/1\navg_frame_rate=57/1").fps, 57.0);
        assert_eq!(picture("r_frame_rate=30/1\navg_frame_rate=0/0").fps, 30.0);
    }

    #[test]
    fn ten_bit_formats() {
        for (name, ten) in [("yuv420p", false), ("yuvj420p", false), ("nv12", false), ("yuv410p", false), ("yuv420p10le", true), ("p010le", true), ("yuv444p12be", true)] {
            let video = Video { pix_fmt: name.into(), ..Video::default() };
            assert_eq!(video.ten_bit(), ten, "{name}");
        }
    }

    #[test]
    fn audio_files_by_codec() {
        assert_eq!([("aac", 2), ("mp3", 1), ("mp3", 2), ("pcm_s16le", 1), ("eac3", 1)].map(|(c, n)| audio_extension(c, n)), [".m4a", ".mp3", ".mka", ".wav", ".mka"]);
    }
}
