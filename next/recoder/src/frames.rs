//! Where the frames are: the keyframes of a whole file, and every frame around a mark. Nothing is decoded for it.
//!
//! A mark is a time, and times come rounded: by the file (Matroska counts milliseconds), by whoever typed them, by
//! printing them for ffmpeg. So nothing here compares times for being equal. The frame meant is looked up in the file,
//! and ffmpeg is told to split in the gap before it.

use std::path::Path;
use std::time::Duration;

use crate::ffmpeg::{command, run, run_until, Tools, PATIENCE};
use crate::job::Canceller;
use crate::probe::{began, MediaInfo};

/// How far a mark may be off the frame it means.
const SLACK: f64 = 0.001;
/// Splitting this far before a frame is after the frame before it, up to a thousand frames a second.
pub(crate) const GAP: f64 = 0.0005;
pub(crate) const NO_FRAME: &str = "No Frame There";
/// Anything shorter is a slip of the hand, not a clip.
pub(crate) const SHORTEST: f64 = 0.05;

/// Where the keyframes of the first video track are, counted from the start of the file as players count.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Keyframes {
    pub times: Vec<f64>,
    pub codec: String,
}

impl Keyframes {
    /// An exact cut re-encodes the start with the same codec, which is only done for these.
    pub fn exact_possible(&self) -> bool {
        matches!(self.codec.as_str(), "h264" | "hevc" | "av1") && !self.times.is_empty()
    }

    /// Where a plain lossless cut from `start` really begins: the keyframe at or before it.
    pub fn lossless_start(&self, start: f64) -> f64 {
        self.times.iter().rev().find(|&&k| k <= start + SLACK).copied().unwrap_or(0.0)
    }

    /// The first keyframe at or after `start`.
    pub(crate) fn next(&self, start: f64) -> Option<f64> {
        self.times.iter().find(|&&k| k >= start - SLACK).copied()
    }

    /// In order, and each only once.
    fn tidy(&mut self) {
        self.times.sort_by(f64::total_cmp);
        self.times.dedup_by(|a, b| (*a - *b).abs() < GAP);
    }
}

/// Reads the keyframe positions without decoding anything; a few seconds for a long film, so on a thread.
pub fn keyframes(tools: &Tools, path: &Path, cancel: &Canceller) -> Keyframes {
    let Ok(ffprobe) = tools.ffprobe() else { return Keyframes::default() };
    let entries = "format=format_name,start_time:stream=codec_name:packet=pts_time,dts_time,flags";
    let mut ask = command(ffprobe);
    ask.args(["-v", "error", "-select_streams", "v:0", "-show_entries", entries, "-of", "csv"]).arg(path);
    run_until(&mut ask, Duration::from_secs(120), cancel).map_or(Keyframes::default(), |ran| parse_keyframes(&ran.text()))
}

/// ffprobe's csv: "packet,2.000000,1.966667,K__" for each video packet, plus "stream,h264" and
/// "format,avi,0.000000".
fn parse_keyframes(text: &str) -> Keyframes {
    let mut start_time = 0.0;
    let mut kf = Keyframes::default();
    for line in text.lines() {
        let parts: Vec<&str> = line.trim().split(',').collect();
        match parts[..] {
            // some old formats only say when a frame is decoded
            ["packet", shown, decoded, flags, ..] if flags.starts_with('K') && !flags.contains('C') => kf.times.extend(shown.parse().or(decoded.parse::<f64>())),
            ["stream", codec, ..] => kf.codec = codec.to_string(),
            ["format", .., t] => start_time = began(line, t.parse().unwrap_or(0.0)),
            _ => {}
        }
    }
    kf.times.iter_mut().for_each(|t| *t -= start_time);
    kf.tidy();
    kf
}

/// A frame as the file stores it, with times counted like the marks.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Frame {
    /// when it is shown; where the file doesn't tell, when it is decoded
    pub at: f64,
    /// earlier than it is shown where frames are stored out of order
    pub decoded: f64,
    pub key: bool,
    /// false for frames the file itself hides, before or after an edit
    pub shown: bool,
}

/// A run of frames in the order they are decoded.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Frames {
    pub list: Vec<Frame>,
    /// nothing comes after the last one
    pub to_the_end: bool,
    /// the file tells when each is shown
    pub timed: bool,
}

/// Every frame from a keyframe shown at or before `from` to a good second past `to`; from the first one where a file has
/// none before. Seeking goes by when frames are decoded, so it can land on a keyframe that is shown after `from`, and in
/// a file without an index it lands anywhere. Then reading starts further back.
pub(crate) fn frames_around(tools: &Tools, info: &MediaInfo, from: f64, to: f64) -> Result<Frames, String> {
    let too_late = |found: &Result<Frames, String>| match found {
        Ok(frames) => frames.list[0].at > from + SLACK,
        Err(why) => why == NO_FRAME,
    };
    for back in [0.0, 2.0, 10.0] {
        let found = read_frames(tools, info, from - back, to);
        if from <= back || !too_late(&found) {
            return found;
        }
    }
    read_frames(tools, info, 0.0, to)
}

/// Every frame from the first keyframe found after seeking to `from`. What comes before that can't be decoded.
fn read_frames(tools: &Tools, info: &MediaInfo, from: f64, to: f64) -> Result<Frames, String> {
    // stored order and shown order can be up to 16 frames apart
    let margin = 1.0_f64.max(info.video.as_ref().filter(|v| v.fps > 0.0).map_or(0.0, |v| 20.0 / v.fps));
    let clock = |t: f64| t + info.start;
    let until = to + margin;
    let interval = if from <= 0.0 { format!("%{:.6}", clock(until)) } else { format!("{:.6}%{:.6}", clock(from), clock(until)) };
    let mut ask = command(tools.ffprobe()?);
    ask.args(["-v", "error", "-select_streams", "v:0", "-read_intervals", &interval, "-show_entries", "packet=pts_time,dts_time,flags", "-of", "csv=p=0"]);
    let ran = run(ask.arg(&info.path), PATIENCE)?;
    let list: Vec<Frame> = ran.text().lines().filter_map(|line| parse_frame(line, info.start)).skip_while(|f| !f.key).collect();
    if list.is_empty() {
        return Err(NO_FRAME.into());
    }
    let to_the_end = info.duration > 0.0 && until >= info.duration && !list.iter().any(|f| f.at >= until);
    Ok(Frames { list, to_the_end, timed: info.tells_times() })
}

/// The keyframes that matter to a cut from `start` to `end`: the one before it, the first one after its start, and the
/// last. For when those of the whole file aren't known yet, since looking here is as quick in a film as in a clip.
pub fn keyframes_near(tools: &Tools, info: &MediaInfo, start: f64, end: f64) -> Result<Keyframes, String> {
    let mut found = frames_around(tools, info, start, start)?;
    let key = found.key_before(start);
    let next = |frames: &Frames| frames.list.iter().any(|f| f.key && f.at > start + SLACK);
    // most encoders set one every few seconds, some none at all
    let mut seen = start + 1.0;
    for ahead in [4.0, 20.0, f64::INFINITY] {
        if next(&found) || seen >= end {
            break;
        }
        seen = end.min(start + ahead);
        found = frames_around(tools, info, key, seen)?;
    }
    found.list.extend(frames_around(tools, info, end, end)?.list);
    let mut keys = Keyframes { times: found.list.iter().filter(|f| f.key).map(|f| f.at).collect(), codec: info.picture()?.codec.clone() };
    keys.tidy();
    Ok(keys)
}

/// What two marks mean in this file.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Stretch {
    /// the keyframe to decode from
    pub key: f64,
    /// the first frame wanted
    pub start: f64,
    /// the first one not wanted; infinite when the file ends before
    pub end: f64,
}

impl Stretch {
    /// Filters that let only its own frames through, from 0 on, where reading begins half a gap after the keyframe.
    pub fn frames(&self) -> String {
        let at = |t: f64| t - self.key - 2.0 * GAP;
        let end = if self.end.is_finite() { format!(":end={:.6}", at(self.end)) } else { String::new() };
        format!("trim=start={:.6}{end},setpts=PTS-STARTPTS", at(self.start))
    }
}

pub(crate) fn stretch(tools: &Tools, info: &MediaInfo, start: f64, end: f64) -> Result<Stretch, String> {
    if end - start < SHORTEST {
        return Err("Selection Too Short".into());
    }
    let around = frames_around(tools, info, start, start)?;
    let first = around.on_screen(start).ok_or(NO_FRAME)?;
    let end = frames_around(tools, info, end, end)?.first_after(end).unwrap_or(f64::INFINITY);
    Ok(Stretch { key: around.key_before(first.at), start: first.at, end })
}

/// "2.000000,1.966667,K__". One that is only there in part, where a file breaks off, doesn't count.
pub(crate) fn parse_frame(line: &str, start: f64) -> Option<Frame> {
    let mut parts = line.trim().split(',');
    let (shown, decoded) = (parts.next()?.parse(), parts.next()?.parse());
    let flags = parts.next().filter(|flags| !flags.contains('C'))?;
    let (at, decoded): (f64, f64) = (shown.clone().or(decoded.clone()).ok()?, decoded.or(shown).ok()?);
    Some(Frame { at: at - start, decoded: decoded - start, key: flags.starts_with('K'), shown: !flags.contains('D') })
}

impl Frames {
    /// The keyframe that this frame is decoded from.
    pub fn key_before(&self, at: f64) -> f64 {
        self.list.iter().filter(|f| f.key && f.at <= at + SLACK).map(|f| f.at).max_by(f64::total_cmp).unwrap_or(0.0)
    }

    /// The frame on screen at this moment: the last one shown by then.
    pub fn on_screen(&self, time: f64) -> Option<Frame> {
        let first = self.list.iter().filter(|f| f.shown).min_by(|a, b| a.at.total_cmp(&b.at));
        self.list.iter().filter(|f| f.shown && f.at <= time + SLACK).max_by(|a, b| a.at.total_cmp(&b.at)).or(first).copied()
    }

    /// The first frame that is no longer wanted when showing ends at this moment, or None when every frame is.
    pub fn first_after(&self, time: f64) -> Option<f64> {
        self.list.iter().filter(|f| f.shown && f.at >= time - SLACK).map(|f| f.at).min_by(f64::total_cmp)
    }

    /// The moments where the stored order can be split: everything stored before is shown before, everything after
    /// after. Between them frames depend on ones stored earlier but shown later. The last is infinite at the file's end.
    pub fn clean_splits(&self) -> Vec<f64> {
        let mut earliest_after = vec![f64::INFINITY; self.list.len() + 1];
        for (i, frame) in self.list.iter().enumerate().rev() {
            earliest_after[i] = earliest_after[i + 1].min(frame.at);
        }
        // no frame is shown before it is decoded, so whatever wasn't read comes after this
        let known = if self.to_the_end { f64::INFINITY } else { self.list.last().map_or(0.0, |f| f.decoded) };
        let mut latest_before = f64::NEG_INFINITY;
        let mut splits = Vec::new();
        for (i, &after) in earliest_after.iter().enumerate() {
            if latest_before < after && after <= known {
                splits.push(after);
            }
            latest_before = latest_before.max(self.list.get(i).map_or(latest_before, |f| f.at));
        }
        splits
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Frames 1/10 s apart, given in stored order by their number; a negative number is a keyframe.
    fn stored(order: &[i32], to_the_end: bool) -> Frames {
        let frame = |(i, n): (usize, &i32)| Frame { at: f64::from(n.abs()) / 10.0, decoded: i as f64 / 10.0, key: *n < 0, shown: true };
        Frames { list: order.iter().enumerate().map(frame).collect(), to_the_end, timed: true }
    }

    #[test]
    fn reads_keyframes() {
        let kf = parse_keyframes("packet,1.533,1.5,K__\npacket,1.566,1.5,___\npacket,N/A,3.533,K_\nstream,h264\nformat,1.533000\n");
        assert_eq!(kf.times, vec![0.0, 2.0]);
        assert!(kf.exact_possible());
        assert_eq!(kf.lossless_start(1.9), 0.0);
        assert_eq!(kf.lossless_start(2.0), 2.0);
        // a mark rounded down to milliseconds still means the keyframe
        assert_eq!(Keyframes { times: vec![0.0, 2.033333], ..kf.clone() }.lossless_start(2.033), 2.033333);
        assert_eq!(kf.next(0.5), Some(2.0));
        assert!(!parse_keyframes("stream,vp9\npacket,0,0,K_\n").exact_possible());
    }

    #[test]
    fn reads_frames_with_the_hidden_ones() {
        let frame = parse_frame("2.400000,2.366667,K_D", 1.4).unwrap();
        assert!((frame.at - 1.0).abs() < 1e-9 && frame.key && !frame.shown);
        assert_eq!(parse_frame("N/A,2.4,___", 1.4), parse_frame("2.4,N/A,___", 1.4));
        assert!(parse_frame("N/A,N/A,___", 0.0).is_none());
        assert!(parse_frame("2.4,2.4,__C", 0.0).is_none());
    }

    #[test]
    fn a_mark_means_the_frame_on_screen() {
        let frames = stored(&[-1, 5, 3, 2, 4], false);
        for (time, frame) in [(0.3, 0.3), (0.2996, 0.3), (0.3004, 0.3), (0.35, 0.3), (0.0, 0.1), (9.0, 0.5)] {
            assert_eq!(frames.on_screen(time).unwrap().at, frame, "at {time}");
        }
        assert_eq!(frames.first_after(0.3), Some(0.3));
        assert_eq!(frames.first_after(0.301), Some(0.3));
        assert_eq!(frames.first_after(0.35), Some(0.4));
        assert_eq!(frames.first_after(0.7), None);
    }

    #[test]
    fn splits_only_where_no_frame_reaches_across() {
        // P-frames 1 4 7 with the ones between stored after them
        assert_eq!(stored(&[-1, 4, 2, 3, 7, 5, 6], false).clean_splits(), [0.1, 0.2, 0.5]);
        // the end of the file is a split too
        assert_eq!(stored(&[-1, 2, 3], true).clean_splits(), [0.1, 0.2, 0.3, f64::INFINITY]);
        // an open GOP: 5 and 6 are stored after the keyframe 7 they lean on
        assert_eq!(stored(&[-1, 4, 2, 3, -7, 5, 6, 8], true).clean_splits(), [0.1, 0.2, 0.5, 0.8, f64::INFINITY]);
        // reading stopped at 7, so 5 and 6 may still follow
        assert_eq!(stored(&[-1, 4, 2, 3, 7], false).clean_splits(), [0.1, 0.2]);
    }
}
