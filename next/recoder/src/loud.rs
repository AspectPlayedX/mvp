//! How loud a file is from moment to moment, for drawing its sound along a timeline.

use std::ffi::OsString;
use std::io::Read;
use std::path::Path;
use std::process::Stdio;

use crate::convert::Canceller;
use crate::ffmpeg::{command, Tools};

/// Plenty for loudness: what matters is below 4 kHz, and it keeps an hour of sound to a second or two of work.
const RATE: usize = 8000;

/// ffmpeg's names for this many channels side by side, which here are tracks.
const LAYOUTS: [(&str, &[&str]); 7] = [
    ("stereo", &["FL", "FR"]),
    ("3.0", &["FL", "FR", "FC"]),
    ("4.0", &["FL", "FR", "FC", "BC"]),
    ("5.0", &["FL", "FR", "FC", "BL", "BR"]),
    ("5.1", &["FL", "FR", "FC", "LFE", "BL", "BR"]),
    ("6.1", &["FL", "FR", "FC", "LFE", "BC", "SL", "SR"]),
    ("7.1", &["FL", "FR", "FC", "LFE", "BL", "BR", "SL", "SR"]),
];
/// How many tracks can be read in one go.
pub const MOST_TRACKS: usize = 8;

/// What a file's audio tracks hold.
#[derive(Debug, Default, PartialEq)]
pub struct Loudness {
    /// For each track asked for: one mean square, 0 to 1, per step.
    pub power: Vec<Vec<f32>>,
    /// How much of the other tracks' sound is also on the first, from 0 to 1. Near 1, the first one is the whole mix, and
    /// playing the others with it would double everything. None if the others are silent, or there are none.
    pub in_first: Option<f32>,
}

/// Decode audio tracks (counted from 0) and measure them, `step` seconds at a time. Blocks until done or cancelled.
pub fn loudness(tools: &Tools, source: &Path, tracks: &[usize], duration: f64, step: f64, cancel: &Canceller) -> Result<Loudness, String> {
    let Some(ffmpeg) = &tools.ffmpeg else { return Err("FFmpeg Not Found".into()) };
    let tracks = &tracks[..tracks.len().min(MOST_TRACKS)];
    if tracks.is_empty() {
        return Ok(Loudness::default());
    }
    let args = arguments(source, tracks, duration);
    // One thread for a moment. At a lower priority it would wait for as long as a game or a build keeps the PC busy.
    let mut child = command(ffmpeg).args(args).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().map_err(|e| e.to_string())?;
    let Some(mut sound) = child.stdout.take() else { return Err("FFmpeg Gave No Output".into()) };
    cancel.watch(child);

    let mut meter = Meter::new(tracks.len(), ((step * RATE as f64).round() as usize).max(1));
    let whole = 2 * tracks.len();
    let mut bytes = vec![0; 1 << 16];
    let mut kept = 0; // what was left over from the read before
    while !cancel.is_cancelled() {
        let Ok(n) = sound.read(&mut bytes[kept..]) else { break };
        if n == 0 {
            break;
        }
        let have = kept + n;
        kept = have % whole;
        for moment in bytes[..have - kept].chunks_exact(whole) {
            meter.add(moment.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])));
        }
        bytes.copy_within(have - kept..have, 0);
    }
    drop(sound);
    cancel.finish();
    if cancel.is_cancelled() {
        return Err("Cancelled".into());
    }
    Ok(meter.finish())
}

fn arguments(source: &Path, tracks: &[usize], duration: f64) -> Vec<OsString> {
    // -vn before the input: the picture isn't even taken out of the file
    let mut a: Vec<OsString> = ["-v", "quiet", "-nostdin", "-threads", "1", "-vn", "-sn", "-dn", "-i"].map(OsString::from).to_vec();
    a.push(source.into());
    // one that starts late or ends early keeps its place beside the others
    let one = |t: &usize| format!("[0:a:{t}]aresample={RATE}:async=1:first_pts=0,aformat=channel_layouts=mono,apad");
    let graph = match tracks {
        [track] => format!("{}[a]", one(track)),
        several => {
            let (layout, places) = LAYOUTS[several.len() - 2];
            let parts: String = several.iter().enumerate().map(|(i, t)| format!("{}[t{i}];", one(t))).collect();
            let inputs: String = (0..several.len()).map(|i| format!("[t{i}]")).collect();
            let map: Vec<String> = places.iter().enumerate().map(|(i, place)| format!("{i}.0-{place}")).collect();
            format!("{parts}{inputs}join=inputs={}:channel_layout={layout}:map={}[a]", several.len(), map.join("|"))
        }
    };
    let rest = ["-filter_complex", &graph, "-map", "[a]", "-t", &format!("{duration:.3}"), "-f", "s16le", "pipe:1"];
    a.extend(rest.map(OsString::from));
    a
}

/// One track's sound so far.
#[derive(Default)]
struct Track {
    sum: f64,
    /// the sample before, as it came in and as it went out of the filter
    last: (f64, f64),
    power: Vec<f32>,
    /// all of it, by itself and against the first track
    own: f64,
    with_first: f64,
}

/// Adds up samples into one mean square per step, and finds out how much of each track is on the first.
struct Meter {
    size: usize,
    count: usize,
    tracks: Vec<Track>,
}

impl Meter {
    fn new(tracks: usize, size: usize) -> Meter {
        Meter { size, count: 0, tracks: (0..tracks).map(|_| Track::default()).collect() }
    }

    /// One sample of every track.
    fn add(&mut self, samples: impl Iterator<Item = i16>) {
        // A rumble under everything is loud without anything happening, so what lies below 120 Hz counts for less.
        const KEEP: f64 = 0.910;
        let mut first = None;
        for (track, sample) in self.tracks.iter_mut().zip(samples) {
            let x = f64::from(sample) / 32768.0;
            let y = KEEP * (track.last.1 + x - track.last.0);
            track.last = (x, y);
            track.sum += y * y;
            track.own += y * y;
            track.with_first += y * *first.get_or_insert(y);
        }
        self.count += 1;
        if self.count == self.size {
            self.step();
        }
    }

    fn step(&mut self) {
        for track in &mut self.tracks {
            track.power.push((track.sum / self.count as f64) as f32);
            track.sum = 0.0;
        }
        self.count = 0;
    }

    fn finish(mut self) -> Loudness {
        // the end cuts the last step short; almost nothing left over says nothing
        if self.count * 4 >= self.size {
            self.step();
        }
        let samples = (self.tracks[0].power.len() * self.size) as f64;
        // -70 dB: below that it is an open microphone's hiss, or nothing at all
        let others: Vec<&Track> = self.tracks[1..].iter().filter(|t| t.own > 1e-7 * samples).collect();
        // the share of a track found on the first one is 1 if it is mixed into it as it is, and 0 if it is only here
        let shared: f64 = others.iter().map(|t| t.with_first.clamp(0.0, t.own)).sum();
        let all: f64 = others.iter().map(|t| t.own).sum();
        let in_first = (all > 0.0).then(|| (shared / all) as f32);
        Loudness { power: self.tracks.into_iter().map(|t| t.power).collect(), in_first }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn tone(hz: f64, n: usize) -> impl Iterator<Item = i16> {
        (0..n).map(move |i| ((i as f64 * std::f64::consts::TAU * hz / RATE as f64).sin() * 16384.0) as i16)
    }

    #[test]
    fn one_mean_square_per_step() {
        let measure = |sound: Vec<i16>| {
            let mut meter = Meter::new(1, 400);
            sound.into_iter().for_each(|s| meter.add([s].into_iter()));
            meter.finish()
        };
        let sound: Vec<i16> = tone(0.0, 400).chain(tone(1000.0, 400)).chain(tone(20.0, 800)).chain(tone(1000.0, 100)).collect();
        let Loudness { power, in_first } = measure(sound.clone());
        let out = &power[0];
        assert_eq!((out.len(), in_first), (5, None));
        assert!(out[0] == 0.0 && (0.10..0.13).contains(&out[1]), "{out:?}");
        assert!(out[3] < 0.005, "a rumble as loud as the tone hardly counts: {out:?}");
        assert!(out[4] > 0.1);
        assert_eq!(measure(sound[..1690].to_vec()).power[0].len(), 4, "almost nothing left over says nothing");
    }

    #[test]
    fn tells_a_mix_from_a_part() {
        let measure = |tracks: &[Vec<i16>]| {
            let mut meter = Meter::new(tracks.len(), 400);
            (0..tracks[0].len()).for_each(|i| meter.add(tracks.iter().map(|t| t[i])));
            meter.finish().in_first
        };
        let (game, voice, silence): (Vec<i16>, Vec<i16>, _) = (tone(700.0, 8000).collect(), tone(431.0, 8000).map(|s| s / 4).collect(), vec![0; 8000]);
        let mix: Vec<i16> = game.iter().zip(&voice).map(|(a, b)| a + b).collect();
        assert!(measure(&[mix.clone(), game.clone(), voice.clone()]).unwrap() > 0.95);
        // the same on every track, as OBS records unless told otherwise
        assert!(measure(&[mix.clone(), mix.clone()]).unwrap() > 0.99);
        assert!(measure(&[game.clone(), voice.clone()]).unwrap() < 0.05);
        assert!(measure(&[voice.clone(), game.clone(), silence.clone()]).unwrap() < 0.05);
        assert_eq!(measure(&[mix, silence]), None);
    }

    #[test]
    fn reads_every_track_in_one_go() {
        let args = |tracks: &[usize]| arguments(Path::new("in.mp4"), tracks, 12.5).iter().map(|a| a.to_string_lossy().into_owned()).collect::<Vec<_>>().join(" ");
        assert!(args(&[1]).contains("-i in.mp4 -filter_complex [0:a:1]aresample=8000:async=1:first_pts=0,aformat=channel_layouts=mono,apad[a] -map [a] -t 12.500"));
        assert!(args(&[0, 2]).contains("[t0];[0:a:2]") && args(&[0, 2]).contains("[t0][t1]join=inputs=2:channel_layout=stereo:map=0.0-FL|1.0-FR[a]"));
        assert!(LAYOUTS.iter().enumerate().all(|(i, (_, places))| places.len() == i + 2) && LAYOUTS.len() + 1 == MOST_TRACKS);
    }

    fn tools() -> Option<(Tools, PathBuf)> {
        let dir = PathBuf::from(std::env::var_os("RECODER_TEST_FFMPEG_DIR")?);
        let exe = |name: &str| Some(dir.join(format!("{name}{}", std::env::consts::EXE_SUFFIX))).filter(|p| p.is_file());
        let tools = Tools { ffmpeg: exe("ffmpeg"), ffprobe: exe("ffprobe"), source: crate::ToolSource::System };
        let temp = std::env::temp_dir().join(format!("recoder-loud-{}", std::process::id()));
        std::fs::create_dir_all(&temp).ok()?;
        tools.ffmpeg.is_some().then_some((tools, temp))
    }

    /// Two seconds of silence, then two of a tone, on the first track; a tone all along on the second.
    #[test]
    fn hears_a_real_file() {
        let Some((tools, temp)) = tools() else { return };
        let file = temp.join("tone.mkv");
        let tone = "sine=frequency=440:sample_rate=48000:duration=4";
        let status = command(tools.ffmpeg.as_ref().unwrap())
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", tone, "-filter_complex"])
            .arg("[0:a]asplit[a][b];[a]volume=0:enable='lt(t,2)'[quiet]")
            .args(["-map", "[quiet]", "-map", "[b]", "-c:a", "flac"])
            .arg(&file)
            .status()
            .unwrap();
        assert!(status.success());
        let hear = |tracks: &[usize]| loudness(&tools, &file, tracks, 4.0, 0.05, &Canceller::default()).unwrap();
        let alone = hear(&[0]);
        let first = &alone.power[0];
        assert!((79..=81).contains(&first.len()), "{} steps", first.len());
        assert!(first[..38].iter().all(|s| *s < 1e-6) && first[42..79].iter().all(|s| *s > 1e-4), "{first:?}");
        assert!(hear(&[1]).power[0][..79].iter().all(|s| *s > 1e-4));
        // both in one go, each in its place, and half of the second is on the first
        let both = hear(&[0, 1]);
        assert!(both.power.len() == 2 && both.power[0][..38].iter().all(|s| *s < 1e-6) && both.power[1][..38].iter().all(|s| *s > 1e-4));
        assert!((0.4..0.6).contains(&both.in_first.unwrap()), "{:?}", both.in_first);
        assert_eq!(hear(&[1, 1, 1, 1, 1, 1, 1, 1]).in_first.map(|share| share.round()), Some(1.0));
        // stopped, it says so and lets go of the file
        let cancel = Canceller::default();
        cancel.cancel();
        assert_eq!(loudness(&tools, &file, &[0], 4.0, 0.05, &cancel), Err("Cancelled".into()));
        std::fs::remove_dir_all(&temp).unwrap();
    }
}
