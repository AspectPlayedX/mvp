//! Small pictures of a whole clip, evenly spaced and quickly made, for whoever moves along its timeline. The graphics card
//! decodes the clip: half a minute takes it about a second. Where it can't, there are none.

use std::io::Read;
use std::ops::Range;
use std::path::PathBuf;
use std::process::Stdio;

use crate::ffmpeg::{command, Tools};
use crate::frames::Keyframes;
use crate::job::{spawn, Canceller, CANCELLED};
use crate::probe::{Colour, MediaInfo};

/// Pictures of one clip, and their distance in seconds at the least.
const MOST: f64 = 300.0;
const CLOSEST: f64 = 0.1;
/// A seek to this long after a keyframe lands on that one, although the frames after it may be stored before it.
const PAST: f64 = 0.14;
/// Where the keyframes aren't known, a part is this many seconds, or this many pictures where they are further apart.
const PART: f64 = 4.0;
const FEWEST: f64 = 5.0;

/// Which pictures there are to be of a clip.
#[derive(Clone, Debug, PartialEq)]
pub struct Reel {
    path: PathBuf,
    /// milliseconds between two of them
    each: u32,
    count: usize,
    /// width and height, both even
    size: [u32; 2],
    /// quarter turns to show it upright, in degrees against the clock
    rotation: u32,
    /// the pictures that are decoded from one keyframe, and when that is
    parts: Vec<(f64, Range<usize>)>,
    /// they really begin at keyframes; or else ffmpeg looks for the one before by itself, and what it decodes on the way is lost
    keyed: bool,
    colour: Colour,
    /// its larger side is more than a thousand pixels
    high: bool,
    /// more than eight bits per colour
    deep: bool,
    /// as in `MediaInfo`
    lead: f64,
}

/// How the graphics card is asked, best first.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Way {
    Cuda,
    /// every other card's: Direct3D, VA-API on Linux, or Apple's own
    System,
}

impl Way {
    /// No Mac has a card of NVIDIA's.
    pub const ALL: &'static [Way] = if cfg!(target_os = "macos") { &[Way::System] } else { &[Way::Cuda, Way::System] };

    fn device(self) -> [&'static str; 4] {
        match self {
            Way::Cuda => ["-hwaccel", "cuda", "-hwaccel_output_format", "cuda"],
            Way::System if cfg!(windows) => ["-hwaccel", "d3d11va", "-hwaccel_output_format", "d3d11"],
            Way::System if cfg!(target_os = "macos") => ["-hwaccel", "videotoolbox", "-hwaccel_output_format", "videotoolbox_vld"],
            Way::System => ["-hwaccel", "vaapi", "-hwaccel_output_format", "vaapi"],
        }
    }
}

impl Reel {
    /// Longer clips aren't worth the time it takes: a step of the pointer passes more than lies between two keyframes.
    pub const LONGEST: f64 = 900.0;
    /// What the pictures fit in, over a timeline,
    pub const SMALL: [f64; 2] = [320.0, 240.0];
    /// and in the place of a clip's own picture.
    pub const LARGE: [f64; 2] = [480.0, 360.0];

    /// None where the ordinary way serves as well: a very long clip, one with a keyframe at every step, one without a
    /// picture. The colours of HDR would come out wrong. Looking for the keyframes takes reading all of the file: whoever is
    /// in a hurry does without.
    pub fn plan(info: &MediaInfo, keyframes: Option<&Keyframes>, duration: f64, fit: [f64; 2]) -> Option<Reel> {
        let video = info.video.as_ref().filter(|v| v.width >= 16 && v.height >= 16 && !v.colour.is_hdr())?;
        if !(1.0..=Reel::LONGEST).contains(&duration) || keyframes.is_some_and(|keyframes| keyframes.times.first().is_none_or(|first| *first > 1.0)) {
            return None;
        }
        let each = ((duration / MOST).max(CLOSEST) * 1000.0).ceil() as u32;
        let step = f64::from(each) / 1000.0;
        let apart = PART.max(FEWEST * step);
        let times = keyframes.map_or_else(|| (0..(duration / apart).ceil() as usize).map(|n| n as f64 * apart).collect(), |keyframes| keyframes.times.clone());
        let count = (duration / step).ceil() as usize;
        let first_after = |t: f64| ((t / step - 1e-6).ceil().max(0.0) as usize).min(count);
        let mut parts: Vec<(f64, Range<usize>)> = Vec::new();
        for (i, key) in times.iter().enumerate().filter(|(_, key)| **key < duration) {
            let from = if parts.is_empty() { 0 } else { first_after(*key) };
            let to = times.get(i + 1).map_or(count, |next| first_after(*next));
            if to > from {
                parts.push((*key, from..to));
            }
        }
        // a picture for every keyframe is what one gets without this
        if keyframes.is_some() && parts.len() * 3 > count * 2 {
            return None;
        }
        let shape = f64::from(video.width) / f64::from(video.height);
        let w = fit[0].min(fit[1] * shape);
        let even = |n: f64| ((n / 2.0).round() as u32 * 2).max(16);
        let size = [even(w), even(w / shape)];
        Some(Reel { path: info.path.clone(), each, count, size, rotation: video.rotation, parts, keyed: keyframes.is_some(), colour: video.colour.clone(), high: video.height.max(video.width) > 1024, deep: video.ten_bit(), lead: info.lead })
    }

    pub fn path(&self) -> &std::path::Path {
        &self.path
    }

    pub fn count(&self) -> usize {
        self.count
    }

    pub fn size(&self) -> [u32; 2] {
        self.size
    }

    /// Bytes of a picture: its brightness in full, then its colours at half the size, side by side (NV12).
    pub fn bytes(&self) -> usize {
        self.size[0] as usize * self.size[1] as usize * 3 / 2
    }

    /// The picture on screen at this moment.
    pub fn at(&self, time: f64) -> usize {
        ((time * 1000.0 / f64::from(self.each) + 0.5).max(0.0) as usize).min(self.count - 1)
    }

    pub fn time(&self, picture: usize) -> f64 {
        picture as f64 * f64::from(self.each) / 1000.0
    }

    /// How many parts it is read in, each from a keyframe on.
    pub fn parts(&self) -> usize {
        self.parts.len()
    }

    /// The pictures of these parts.
    pub fn pictures(&self, parts: Range<usize>) -> Range<usize> {
        self.parts[parts.start].1.start..self.parts[parts.end - 1].1.end
    }

    pub fn part_of(&self, picture: usize) -> usize {
        self.parts.partition_point(|(_, pictures)| pictures.end <= picture).min(self.parts.len() - 1)
    }

    fn arguments(&self, parts: Range<usize>, way: Way) -> Vec<String> {
        let (key, pictures) = (self.parts[parts.start].0, self.pictures(parts.clone()));
        // where keyframes are close together, not on to the next one
        let next = self.parts.get(parts.start + 1).map_or(f64::INFINITY, |p| p.0);
        let seek = if self.keyed { key + PAST.min((next - key) / 2.0) } else { self.time(pictures.start) };
        // From a keyframe that is late, its first picture stands for the moments before it.
        let begin = self.time(pictures.start) - seek;
        let [w, h] = if self.rotation % 180 == 90 { [self.size[1], self.size[0]] } else { self.size };
        let turn = match self.rotation {
            90 => ",transpose=cclock",
            180 => ",hflip,vflip",
            270 => ",transpose=clock",
            _ => "",
        };
        // Only the frames wanted leave the graphics card. They are shrunk outside it: for its own scaler NVIDIA's driver
        // compiles a program, which takes many seconds the first time.
        let stored = if self.deep { "p010le" } else { "nv12" };
        let filter = format!("fps=1000/{}:start_time={begin:.6},hwdownload,format={stored},scale={w}:{h}:flags=fast_bilinear,format=nv12{turn}", self.each);
        let mut arguments: Vec<String> = ["-hide_banner", "-nostdin", "-loglevel", "error", "-noautorotate"].map(String::from).to_vec();
        arguments.extend(self.keyed.then(|| "-noaccurate_seek".into()));
        arguments.extend(way.device().map(String::from));
        arguments.extend(["-ss".into(), format!("{:.6}", seek + self.lead), "-i".into(), self.path.to_string_lossy().into_owned()]);
        arguments.extend(["-map", "0:v:0", "-vf", &filter, "-frames:v", &pictures.len().to_string(), "-fps_mode", "passthrough", "-f", "rawvideo", "pipe:1"].map(String::from));
        arguments
    }

    /// Make the pictures of these parts, each given to `got` as soon as it is there.
    pub fn read(&self, tools: &Tools, parts: Range<usize>, way: Way, cancel: &Canceller, mut got: impl FnMut(usize, &[u8])) -> Result<(), String> {
        let mut ffmpeg = command(tools.ffmpeg()?);
        ffmpeg.args(self.arguments(parts.clone(), way));
        let mut child = spawn(ffmpeg.stdout(Stdio::piped()).stderr(Stdio::null())).map_err(|e| e.to_string())?;
        let pipe = child.stdout.take();
        cancel.watch(child);
        let mut buffer = vec![0; self.bytes()];
        let mut left = self.pictures(parts);
        if let Some(mut pipe) = pipe {
            while !left.is_empty() && pipe.read_exact(&mut buffer).is_ok() {
                got(left.start, &buffer);
                left.start += 1;
            }
        }
        let code = cancel.finish();
        if cancel.is_cancelled() {
            return Err(CANCELLED.into());
        }
        // the last ones may be missing: a clip can claim to be longer than its picture
        if code == Some(0) { Ok(()) } else { Err("No Pictures".into()) }
    }

    /// A picture as red, green and blue, in rows from the top.
    pub fn colours(&self, picture: &[u8]) -> Vec<[u8; 3]> {
        let [w, h] = self.size.map(|n| n as usize);
        let (light, tint) = picture.split_at(w * h);
        // how much of the two tints goes into red, green and blue
        let unknown = !matches!(self.colour.matrix.as_str(), "bt709" | "smpte170m" | "bt470bg" | "bt2020nc" | "bt2020c");
        let [kr, kb] = match self.colour.matrix.as_str() {
            "bt2020nc" | "bt2020c" => [0.2627, 0.0593],
            "bt709" => [0.2126, 0.0722],
            _ if unknown && self.high => [0.2126, 0.0722],
            _ => [0.299, 0.114],
        };
        let full = self.colour.range == "pc";
        let (black, bright, strong) = if full { (0.0, 1.0, 1.0) } else { (16.0, 255.0 / 219.0, 255.0 / 224.0) };
        let kg = 1.0 - kr - kb;
        let fixed = |x: f64| (x * 65536.0).round() as i32;
        let bright = fixed(bright);
        let [red, blue] = [kr, kb].map(|k| fixed(2.0 * (1.0 - k) * strong));
        let [green_u, green_v] = [kb, kr].map(|k| fixed(2.0 * (1.0 - k) * k / kg * strong));
        let whole = |x: i32| ((x + 32768) >> 16).clamp(0, 255) as u8;
        let mut out = Vec::with_capacity(w * h);
        for (y, row) in light.chunks_exact(w).enumerate() {
            let tints = &tint[(y / 2) * w..][..w];
            for (x, light) in row.iter().enumerate() {
                let [u, v] = [tints[x & !1], tints[x | 1]].map(|t| i32::from(t) - 128);
                let light = (i32::from(*light) - black as i32) * bright;
                out.push([whole(light + red * v), whole(light - green_u * u - green_v * v), whole(light + blue * u)]);
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::probe::Video;

    fn clip(width: u32, height: u32, rotation: u32) -> MediaInfo {
        MediaInfo { path: "a.mp4".into(), video: Some(Video { width, height, rotation, ..Video::default() }), ..MediaInfo::default() }
    }

    fn keys(times: &[f64]) -> Keyframes {
        Keyframes { times: times.to_vec(), codec: "h264".into() }
    }

    #[test]
    fn every_picture_belongs_to_the_keyframe_before_it() {
        let reel = Reel::plan(&clip(2560, 1440, 0), Some(&keys(&[0.0, 2.0, 4.05, 6.0])), 7.94, Reel::SMALL).unwrap();
        assert_eq!((reel.each, reel.count(), reel.size()), (100, 80, [320, 180]));
        assert_eq!(reel.parts, [(0.0, 0..20), (2.0, 20..41), (4.05, 41..60), (6.0, 60..80)]);
        for picture in 0..reel.count() {
            assert!(reel.parts[reel.part_of(picture)].1.contains(&picture));
            assert_eq!(reel.at(reel.time(picture)), picture);
        }
        assert_eq!(reel.pictures(1..3), 20..60);
        assert_eq!((reel.at(-1.0), reel.at(99.0)), (0, 79));
    }

    #[test]
    fn a_keyframe_that_starts_late_or_ends_nothing_is_no_hole() {
        // a recording that starts a little late, and keyframes at a cut of the scene, closer than the pictures
        let reel = Reel::plan(&clip(1920, 1080, 0), Some(&keys(&[0.03, 2.0, 2.02, 4.0, 60.0])), 40.0, Reel::SMALL).unwrap();
        assert_eq!(reel.each, 134);
        assert_eq!(reel.parts[0].1.start, 0);
        assert!(reel.parts.windows(2).all(|p| p[0].1.end == p[1].1.start));
        assert_eq!(reel.parts.last().unwrap().1.end, reel.count());
    }

    #[test]
    fn without_keyframes_it_is_read_in_even_parts() {
        let reel = |duration| Reel::plan(&clip(2560, 1440, 0), None, duration, Reel::LARGE).unwrap();
        let short = reel(10.0);
        assert_eq!(short.parts, [(0.0, 0..40), (4.0, 40..80), (8.0, 80..100)]);
        // ffmpeg finds its way to that moment by itself
        let arguments = short.arguments(1..3, Way::Cuda);
        assert!(!arguments.iter().any(|a| a == "-noaccurate_seek"));
        assert!(arguments.windows(2).any(|a| a == ["-ss", "4.000000"]) && arguments.windows(2).any(|a| a == ["-frames:v", "60"]));
        assert!(arguments.iter().any(|a| a.starts_with("fps=1000/100:start_time=0.000000")));
        // the pictures of a long one are seconds apart
        let long = reel(900.0);
        assert_eq!((long.each, long.parts(), long.pictures(0..1)), (3000, 60, 0..5));
        assert_eq!(long.pictures(0..60), 0..300);
    }

    #[test]
    fn upright_and_never_too_large() {
        let size = |w, h| Reel::plan(&clip(w, h, 0), Some(&keys(&[0.0, 5.0])), 10.0, Reel::SMALL).unwrap().size();
        assert_eq!(size(1080, 1920), [136, 240]);
        assert_eq!(size(3440, 1440), [320, 134]);
        assert_eq!(size(1440, 1080), [320, 240]);
        assert_eq!(Reel::plan(&clip(2560, 1440, 0), Some(&keys(&[0.0, 5.0])), 10.0, Reel::LARGE).unwrap().size(), [480, 270]);
        let turned = Reel::plan(&clip(1080, 1920, 90), Some(&keys(&[0.0, 5.0])), 10.0, Reel::SMALL).unwrap();
        let filter = turned.arguments(0..1, Way::Cuda).into_iter().find(|a| a.starts_with("fps")).unwrap();
        // shrunk as it lies in the file, then turned
        assert!(filter.contains("scale=240:136") && filter.ends_with("transpose=cclock"), "{filter}");
    }

    #[test]
    fn none_where_they_would_be_no_gain() {
        let plan = |times: &[f64], duration| Reel::plan(&clip(1920, 1080, 0), Some(&keys(times)), duration, Reel::SMALL);
        assert!(plan(&[0.0, 2.0], 3600.0).is_none());
        assert!(plan(&[], 30.0).is_none());
        let every: Vec<f64> = (0..300).map(|n| f64::from(n) / 10.0).collect();
        assert!(plan(&every, 30.0).is_none());
        let mut hdr = clip(1920, 1080, 0);
        hdr.video.as_mut().unwrap().colour.transfer = "smpte2084".into();
        assert!(Reel::plan(&hdr, Some(&keys(&[0.0])), 30.0, Reel::SMALL).is_none());
    }

    #[test]
    fn colours_come_out_as_they_went_in() {
        let reel = Reel::plan(&clip(1920, 1080, 0), Some(&keys(&[0.0])), 10.0, Reel::SMALL).unwrap();
        let [w, h] = reel.size().map(|n| n as usize);
        // limited range, bt709: white, black, and a full red
        for ([y, u, v], wanted) in [([235, 128, 128], [255, 255, 255]), ([16, 128, 128], [0, 0, 0]), ([63, 102, 240], [255, 0, 0])] {
            let mut picture = vec![y; w * h];
            picture.extend([u, v].repeat(w * h / 4));
            let colours = reel.colours(&picture);
            assert_eq!(colours.len(), w * h);
            assert!(colours[w + 1].iter().zip(wanted).all(|(a, b)| a.abs_diff(b) <= 2), "{:?} {wanted:?}", colours[w + 1]);
        }
    }
}
