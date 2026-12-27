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
/// -70 dB: below that it is an open microphone's hiss, or nothing at all
const SILENT: f64 = 1e-7;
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
    /// Those of the tracks, counted from 0, that hold the same sound as one before them, only a little sooner or later: some recorders
    /// record a program twice. Heard together they echo.
    pub repeats: Vec<usize>,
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
    /// how it begins, sample by sample, to look for the same sound at another moment
    sound: Vec<f32>,
}

/// shortcut: only the first two minutes are looked at, which take 30 MB with eight tracks; more if a repeat is ever missed in a long clip.
const LISTENED: usize = 120 * RATE;
/// So many samples are compared at a time, in so many places.
const PIECE: usize = 2048;
const PIECES: usize = 8;
/// The same sound comes at most so many samples sooner or later, a quarter of a second.
const FARTHEST: usize = RATE / 4;
/// It is that far off everywhere, give or take 3 ms. Music fits itself at many distances, but at another one in every place.
const SAME: usize = 24;
/// How alike two pieces are, from 0 to 1, that hold the same sound. Compressed anew they are about 0.7 where it is quiet.
const ALIKE: f64 = 0.6;

/// Several at a time, or it would take ten times as long.
fn product(a: &[f32], b: &[f32]) -> f32 {
    let mut sums = [0.0; 16];
    for (a, b) in a.chunks_exact(16).zip(b.chunks_exact(16)) {
        (0..16).for_each(|i| sums[i] += a[i] * b[i]);
    }
    sums.iter().sum()
}

/// Where `sound` is loudest, in each of several stretches of it.
fn loud_pieces(sound: &[f32]) -> Vec<usize> {
    let stretch = (sound.len() / PIECES).max(PIECE);
    let loudness = |at: &usize| product(&sound[*at..*at + PIECE], &sound[*at..*at + PIECE]);
    let loudest = |from: usize| (from..=(from + stretch).min(sound.len()) - PIECE).step_by(PIECE / 2).max_by(|a, b| loudness(a).total_cmp(&loudness(b)));
    let found = (0..sound.len() / stretch).filter_map(|i| loudest(i * stretch));
    found.filter(|at| loudness(at) > SILENT as f32 * PIECE as f32).collect()
}

/// Recorded at 44.1 kHz and written down as 48 kHz it is that much too fast.
const TOO_FAST: f64 = 48.0 / 44.1;
/// Trimmed since, such a track may be that many samples off, three seconds.
const DRIFTED: usize = 3 * RATE;

/// So many samples from `at` on, played `slower` times as long.
fn slowed(sound: &[f32], at: usize, slower: f64) -> Vec<f32> {
    let sample = |i: usize| {
        let place = i as f64 / slower;
        let (before, share) = (at + place as usize, place.fract() as f32);
        sound[before] * (1.0 - share) + sound.get(before + 1).unwrap_or(&0.0) * share
    };
    (0..PIECE).map(sample).collect()
}

/// Whether what is on `track` is on `before` as well, a little sooner or later, or at another speed.
fn repeats(before: &[f32], track: &[f32]) -> bool {
    let pieces = loud_pieces(track);
    // the loudness of any piece of it is what lies between two of these
    let sums: Vec<f64> = std::iter::once(0.0).chain(before.iter().scan(0.0, |sum, x| { *sum += f64::from(x * x); Some(*sum) })).collect();
    let is_on = |slower: f64, farthest: usize| {
        let nearest = |at: usize| {
            let (piece, there) = (slowed(track, at, slower), (at as f64 * slower) as usize);
            let own = f64::from(product(&piece, &piece));
            let alike = |place: usize| (f64::from(product(&piece, &before[place..place + PIECE])).powi(2) / (own * (sums[place + PIECE] - sums[place])).max(f64::MIN_POSITIVE), place);
            let places = there.saturating_sub(farthest)..=(there + farthest).min(before.len().checked_sub(PIECE)?);
            let (alike, place) = places.map(alike).max_by(|a, b| a.0.total_cmp(&b.0))?;
            (alike > ALIKE * ALIKE).then_some(place + farthest - there)
        };
        let found: Vec<usize> = pieces.iter().filter_map(|at| nearest(*at)).collect();
        let most = found.iter().map(|off| found.iter().filter(|other| other.abs_diff(*off) <= SAME).count()).max().unwrap_or(0);
        most >= 3 && most * 2 >= pieces.len()
    };
    is_on(1.0, FARTHEST) || is_on(TOO_FAST, DRIFTED)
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
            if track.sound.len() < LISTENED {
                track.sound.push(y as f32);
            }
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
        let others: Vec<&Track> = self.tracks[1..].iter().filter(|t| t.own > SILENT * samples).collect();
        // the share of a track found on the first one is 1 if it is mixed into it as it is, and 0 if it is only here
        let shared: f64 = others.iter().map(|t| t.with_first.clamp(0.0, t.own)).sum();
        let all: f64 = others.iter().map(|t| t.own).sum();
        let in_first = (all > 0.0).then(|| (shared / all) as f32);
        let mut again: Vec<usize> = Vec::new();
        for i in 1..self.tracks.len() {
            // a microphone that hears the speakers has them on it as well, but a voice besides: that is much quieter than what it hears
            let as_loud = |before: usize| (0.25..4.0).contains(&(self.tracks[i].own / self.tracks[before].own));
            if (0..i).any(|before| !again.contains(&before) && as_loud(before) && repeats(&self.tracks[before].sound, &self.tracks[i].sound)) {
                again.push(i);
            }
        }
        Loudness { repeats: again, power: self.tracks.into_iter().map(|t| t.power).collect(), in_first }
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
        let Loudness { power, in_first, .. } = measure(sound.clone());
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
    fn finds_the_same_sound_a_little_later() {
        let noise = |seed: u32| {
            let next = move |n: &mut u32| {
                *n = n.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                Some((*n >> 18) as i16 - 8192)
            };
            std::iter::successors(Some(seed), |n| Some(*n)).scan(seed, move |n, _| next(n)).take(9000).collect::<Vec<i16>>()
        };
        let (game, voice) = (noise(1), noise(2).iter().map(|s| s / 3).collect::<Vec<i16>>());
        let late = |by: usize, times: i16| -> Vec<i16> { std::iter::repeat_n(0, by).chain(game.iter().map(|s| s / times)).take(9000).collect() };
        let found = |tracks: &[Vec<i16>]| {
            let mut meter = Meter::new(tracks.len(), 400);
            (0..tracks[0].len()).for_each(|i| meter.add(tracks.iter().map(|t| t[i])));
            meter.finish().repeats
        };
        // 26 ms late; a voice of its own, and silence
        assert_eq!(found(&[game.clone(), late(208, 1), voice.clone(), vec![0; 9000]]), [1]);
        assert_eq!(found(&[late(208, 1), game.clone()]), [1], "or sooner");
        assert!(found(&[game.clone(), late(208, 3)]).is_empty(), "a microphone beside the speakers");
        assert!(found(&[game.clone(), voice, late(4000, 1)]).is_empty(), "half a second is an echo that was meant");
        let fast = |i: usize| game.get((i as f64 * TOO_FAST) as usize + 100).copied().unwrap_or(0);
        assert_eq!(found(&[game.clone(), (0..9000).map(fast).collect()]), [1], "too fast");
        let hum: Vec<i16> = tone(431.0, 9000).collect();
        assert!(found(&[game, hum]).is_empty());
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
