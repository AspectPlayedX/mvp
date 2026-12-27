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
    /// playing the others with it would double everything. None if the others are silent or too quiet to tell, or there are none.
    pub in_first: Option<f32>,
    /// Those of the tracks, counted from 0, that hold the same sound as one before them and nothing else, only a little sooner or later:
    /// some recorders record a program twice. Heard together they echo.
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
    /// how loud all of it is, one mean square for every `MOMENT`, and the sum for the one that isn't over
    moments: Vec<f32>,
    moment: f64,
}

/// shortcut: samples are kept of the first two minutes only, which take 30 MB with eight tracks. Of the rest it is known how loud it is:
/// a voice that only begins after them is missed if the game is steady and about as loud.
const LISTENED: usize = 120 * RATE;
/// So many samples are compared at a time, in so many places.
const PIECE: usize = 2048;
const PIECES: usize = 8;
/// The same sound comes at most so many samples sooner or later, a quarter of a second.
const FARTHEST: usize = RATE / 4;
/// It is that far off everywhere, give or take 3 ms. Music fits itself at many distances, but at another one in every place.
const SAME: f64 = 24.0;
/// How alike two pieces are, from 0 to 1, that hold the same sound. Compressed anew they are about 0.7 where it is quiet.
const ALIKE: f64 = 0.6;

/// So many samples are a moment, 25 ms.
const MOMENT: usize = RATE / 40;
/// So many moments are compared at a time, with a few more around them on the other track: the two may drift apart in a long recording.
const MOMENTS: usize = 10;
const AROUND: f64 = 4.0;
/// A repeat is never so many times louder than what it repeats, but a voice in a quiet moment of the game is.
const LOUDER: f64 = 4.0;
/// What is quieter than the track is on average by so much, 15 dB, doesn't count.
const FAINT: f64 = 32.0;
/// In so many places it may still be chance.
const CHANCE: usize = 1;

/// The same sound as at one place of a track on another one: how many samples later it is there, and how loud, 1 being as loud as here.
#[derive(Clone, Copy)]
struct Match {
    at: usize,
    later: f64,
    power: f64,
}

/// Whether `track` is louder at times than it could be with nothing but `before` on it. Of both, how loud every moment is. A voice is
/// found that way in all of a clip, but only where the game is quiet.
fn is_louder(before: &[f32], track: &[f32], slower: f64, on: Match) -> bool {
    let sum = |moments: &[f32]| moments.iter().map(|power| f64::from(*power)).sum::<f64>();
    let audible = sum(track) / track.len() as f64 * MOMENTS as f64 / FAINT;
    let there = |moment: usize| moment as f64 * slower + on.later / MOMENT as f64;
    let is_more = |(i, now): (usize, &[f32])| {
        let (from, to) = (there(i * MOMENTS).floor() - AROUND, there((i + 1) * MOMENTS).ceil() + AROUND);
        // Past either end of the other one there is nothing to compare it with: one that is too fast runs seconds beyond it. One that
        // has only fallen silent by then is 0 there, and what comes after that is more.
        let other = (from >= 0.0).then(|| before.get(from as usize..to as usize)).flatten();
        let now = sum(now);
        now > audible && other.is_some_and(|other| now > LOUDER * on.power * sum(other))
    };
    track.chunks_exact(MOMENTS).enumerate().filter(|piece| is_more(*piece)).count() > CHANCE
}

/// What may be left of a piece, from 0 to 1, when the other track is taken out of it. A codec at a low rate leaves up to 0.15; a voice
/// 10 dB below a steady game more than this in many places.
const LEFT: f64 = 0.2;
/// So many places on either side are mixed to come as close to a piece as they can. That makes up for a part of a sample, and for a
/// changed tone.
const REACH: usize = 8;

/// How much of `piece` is left, from 0 to 1, when all that is also on `other` is taken out of it. That one has `REACH` samples more at
/// either end.
fn left_over(piece: &[f32], other: &[f32]) -> f64 {
    let sounds: Vec<&[f32]> = (0..=2 * REACH).map(|i| &other[i..i + PIECE]).chain([piece]).collect();
    let mut like: Vec<Vec<f64>> = sounds.iter().map(|a| sounds.iter().map(|b| f64::from(product(a, b))).collect()).collect();
    let last = sounds.len() - 1;
    let own = like[last][last];
    // each of the others is taken out of all that come after it, the piece being the last; a little more of each keeps that steady
    (0..last).for_each(|i| like[i][i] *= 1.0001);
    for i in 0..last {
        let this = like[i].clone();
        if this[i] > f64::from(f32::EPSILON) {
            for row in &mut like[i + 1..] {
                let share = row[i] / this[i];
                row.iter_mut().zip(&this).for_each(|(value, taken)| *value -= share * taken);
            }
        }
    }
    (like[last][last] / own).clamp(0.0, 1.0)
}

/// Whether more than `before` is on `track`, sample by sample: a voice shows that way however steady the game is.
fn is_more(before: &[f32], track: &[f32], slower: f64, on: Match) -> bool {
    let power = |sound: &[f32]| f64::from(product(sound, sound));
    let audible = track.chunks_exact(PIECE).map(power).sum::<f64>() / (track.len() / PIECE) as f64 / FAINT;
    // each piece begins in the middle of the one before, so that a single word fills one, too
    let (step, near) = (PIECE as f64 / slower / 2.0, SAME as usize);
    let has_more = |i: usize, later: &mut f64| {
        let at = (i as f64 * step) as usize;
        let from = at as f64 * slower + *later - SAME - REACH as f64;
        let piece = slowed(track, at, slower);
        // past either end of the other one there is nothing to compare it with
        let there = (from >= 0.0).then(|| before.get(from as usize..from as usize + PIECE + 2 * (near + REACH))).flatten();
        let Some(there) = there.filter(|_| power(&piece) > audible) else { return false };
        let alike = |off: usize| {
            let other = &there[off + REACH..][..PIECE];
            f64::from(product(&piece, other)).powi(2) / power(other).max(f64::MIN_POSITIVE)
        };
        let off = (0..=2 * near).max_by(|a, b| alike(*a).total_cmp(&alike(*b))).unwrap_or(near);
        let left = left_over(&piece, &there[off..][..PIECE + 2 * REACH]);
        if left < LEFT / 2.0 {
            // two devices don't keep the same time to the last sample
            *later += (off as f64 - SAME).clamp(-1.0, 1.0);
        }
        // where it falls silent and the other one goes on there is less on it, not more
        let falls_silent = |(now, other): (&[f32], &[f32])| {
            let meant = on.power * power(other);
            power(now) < 0.01 * meant && 10.0 * meant > audible
        };
        left > LEFT && !piece.chunks_exact(MOMENT).zip(there[off + REACH..].chunks_exact(MOMENT)).any(falls_silent)
    };
    // from where they are known to be alike to either end
    let places = ((track.len() as f64 / step) as usize).saturating_sub(1);
    let start = ((on.at as f64 / step) as usize).min(places);
    let (mut onwards, mut back) = (on.later, on.later);
    let after = (start..places).filter(|i| has_more(*i, &mut onwards)).count();
    after + (0..start).rev().filter(|i| has_more(*i, &mut back)).count() > CHANCE
}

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

/// A piece from `at` on, played `slower` times as long.
fn slowed(sound: &[f32], at: usize, slower: f64) -> Vec<f32> {
    use std::f64::consts::PI;
    if slower == 1.0 {
        return sound[at..at + PIECE].to_vec();
    }
    // Between two samples it is what all those around say it is. A straight line from one to the other would be too rough.
    const SIDE: isize = 8;
    let sample = |i: usize| {
        let place = i as f64 / slower;
        let (before, share) = (at as isize + place as isize, place.fract());
        let weight = |k: isize| {
            let off = PI * (share - k as f64);
            if off.abs() < 1e-9 { 1.0 } else { off.sin() / off * (0.5 + 0.5 * (off / SIDE as f64).cos()) }
        };
        let around = (1 - SIDE..=SIDE).filter_map(|k| Some(weight(k) * f64::from(*sound.get(usize::try_from(before + k).ok()?)?)));
        around.sum::<f64>() as f32
    };
    (0..PIECE).map(sample).collect()
}

/// Whether what is on `track` is on `before` as well, a little sooner or later, or at another speed, and nothing besides.
fn repeats(before: &Track, track: &Track) -> bool {
    let (sound, pieces) = (&before.sound, loud_pieces(&track.sound));
    // the loudness of any piece of it is what lies between two of these
    let sums: Vec<f64> = std::iter::once(0.0).chain(sound.iter().scan(0.0, |sum, x| { *sum += f64::from(x * x); Some(*sum) })).collect();
    let is_on = |slower: f64, farthest: usize| {
        let nearest = |at: usize| {
            let (piece, there) = (slowed(&track.sound, at, slower), (at as f64 * slower) as usize);
            let own = f64::from(product(&piece, &piece));
            let alike = |place: usize| {
                let other = sums[place + PIECE] - sums[place];
                // nothing is like silence
                let is_there = other > SILENT * PIECE as f64;
                (if is_there { f64::from(product(&piece, &sound[place..place + PIECE])).powi(2) / (own * other) } else { 0.0 }, place)
            };
            let places = there.saturating_sub(farthest)..=(there + farthest).min(sound.len().checked_sub(PIECE)?);
            let (alike, place) = places.map(alike).max_by(|a, b| a.0.total_cmp(&b.0))?;
            let power = alike * own / (sums[place + PIECE] - sums[place]);
            (alike > ALIKE * ALIKE).then_some(Match { at, later: place as f64 - there as f64, power })
        };
        let found: Vec<Match> = pieces.iter().filter_map(|at| nearest(*at)).collect();
        let with = |on: &Match| found.iter().copied().filter(|other| (other.later - on.later).abs() <= SAME).collect::<Vec<_>>();
        let mut same = found.iter().map(with).max_by_key(Vec::len).unwrap_or_default();
        same.sort_by(|a, b| a.power.total_cmp(&b.power));
        let is_same = |on: Match| !is_louder(&before.moments, &track.moments, slower, on) && !is_more(sound, &track.sound, slower, on);
        same.len() >= 3 && same.len() * 2 >= pieces.len() && is_same(same[same.len() / 2])
    };
    is_on(1.0, FARTHEST) || is_on(TOO_FAST, DRIFTED)
}

/// Adds up samples into one mean square per step, and finds out how much of each track is on the first.
struct Meter {
    size: usize,
    count: usize,
    /// samples of each track so far
    heard: usize,
    tracks: Vec<Track>,
}

impl Meter {
    fn new(tracks: usize, size: usize) -> Meter {
        Meter { size, count: 0, heard: 0, tracks: (0..tracks).map(|_| Track::default()).collect() }
    }

    /// One sample of every track.
    fn add(&mut self, samples: impl Iterator<Item = i16>) {
        // A rumble under everything is loud without anything happening, so what lies below 120 Hz counts for less.
        const KEEP: f64 = 0.910;
        let (mut first, several) = (None, self.tracks.len() > 1);
        for (track, sample) in self.tracks.iter_mut().zip(samples) {
            let x = f64::from(sample) / 32768.0;
            let y = KEEP * (track.last.1 + x - track.last.0);
            track.last = (x, y);
            if several && track.sound.len() < LISTENED {
                track.sound.push(y as f32);
            }
            track.moment += y * y;
            track.sum += y * y;
            track.own += y * y;
            track.with_first += y * *first.get_or_insert(y);
        }
        self.count += 1;
        if self.count == self.size {
            self.step();
        }
        self.heard += 1;
        if several && self.heard.is_multiple_of(MOMENT) {
            self.tracks.iter_mut().for_each(|track| track.moments.push((std::mem::take(&mut track.moment) / MOMENT as f64) as f32));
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
        let mut again: Vec<usize> = Vec::new();
        for i in 1..self.tracks.len() {
            // a microphone that hears the speakers has them on it as well: mostly that is much quieter than what it hears
            let as_loud = |before: usize| (0.25..4.0).contains(&(self.tracks[i].own / self.tracks[before].own));
            if (0..i).any(|before| !again.contains(&before) && as_loud(before) && repeats(&self.tracks[before], &self.tracks[i])) {
                again.push(i);
            }
        }
        let is_heard = |i: usize| self.tracks[i].own > SILENT * samples;
        // Against a first one that is much louder, an open microphone's hiss is on it or not by chance, the more so in a short clip
        let is_told = |i: usize| self.tracks[i].own * samples > 64.0 * self.tracks[0].own;
        // One that is on the first twice says nothing about the rest. If there is no rest, the first is all there is.
        let rest: Vec<usize> = (1..self.tracks.len()).filter(|i| !again.contains(i)).collect();
        let others: Vec<usize> = if again.is_empty() || rest.is_empty() {
            (1..self.tracks.len()).filter(|i| is_heard(*i)).collect()
        } else {
            rest.into_iter().filter(|i| is_heard(*i) && is_told(*i)).collect()
        };
        // the share of a track found on the first one is 1 if it is mixed into it as it is, and 0 if it is only here
        let shared: f64 = others.iter().map(|i| self.tracks[*i].with_first.clamp(0.0, self.tracks[*i].own)).sum();
        let all: f64 = others.iter().map(|i| self.tracks[*i].own).sum();
        let in_first = (all > 0.0).then(|| (shared / all) as f32);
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
        let read = |tracks: &[Vec<i16>]| {
            let mut meter = Meter::new(tracks.len(), 400);
            (0..tracks[0].len()).for_each(|i| meter.add(tracks.iter().map(|t| t[i])));
            meter.finish()
        };
        let found = |tracks: &[Vec<i16>]| read(tracks).repeats;
        // 26 ms late; a voice of its own, and silence
        assert_eq!(found(&[game.clone(), late(208, 1), voice.clone(), vec![0; 9000]]), [1]);
        assert_eq!(found(&[late(208, 1), game.clone()]), [1], "or sooner");
        let twice = read(&[game.clone(), game.clone(), voice.clone()]);
        assert!(twice.repeats == [1] && twice.in_first.unwrap() < 0.05, "the first is on it twice, and still not the whole mix");
        assert!(read(&[game.clone(), game.clone()]).in_first.unwrap() > 0.99);
        assert!(found(&[game.clone(), late(208, 3)]).is_empty(), "a microphone beside the speakers");
        assert!(found(&[game.clone(), voice.clone(), late(4000, 1)]).is_empty(), "half a second is an echo that was meant");
        let deep: Vec<i16> = game.windows(8).map(|w| w.iter().map(|s| s / 4).sum()).collect();
        let fast = |i: usize| {
            let (place, share) = ((i as f64 * TOO_FAST) as usize + 100, (i as f64 * TOO_FAST).fract());
            let at = |place: usize| f64::from(deep.get(place).copied().unwrap_or(0));
            (at(place) * (1.0 - share) + at(place + 1) * share) as i16
        };
        let fast: Vec<i16> = (0..deep.len()).map(fast).collect();
        assert_eq!(found(&[deep.clone(), fast.clone()]), [1], "too fast");
        let talks = fast.iter().enumerate().map(|(i, s)| if i / 5000 == 0 { s + voice[i] } else { *s }).collect();
        assert!(found(&[deep, talks]).is_empty(), "with a voice at that speed");
        let hum: Vec<i16> = tone(431.0, 9000).collect();
        assert!(found(&[game, hum]).is_empty());

        // a game that is loud and then quiet, and someone who talks all along
        let fades = |i: usize, s: i16| if i < 10_000 { s } else { s / 100 };
        let game: Vec<i16> = noise(3).into_iter().cycle().take(20_000).enumerate().map(|(i, s)| fades(i, s)).collect();
        let talk: Vec<i16> = noise(4).into_iter().cycle().take(20_000).map(|s| s / 3).collect();
        let late = |i: usize| i.checked_sub(208).map_or(0, |i| game[i]);
        assert_eq!(found(&[game.clone(), (0..20_000).map(late).collect()]), [1]);
        let with_talk = |i: usize| late(i) + talk[i];
        assert!(found(&[game.clone(), (0..20_000).map(with_talk).collect()]).is_empty(), "the voice is only there");

        // a game that never gets quiet, half a sample later at this rate, and someone who says something now and then
        let game: Vec<i16> = noise(5).into_iter().cycle().take(40_000).collect();
        let half = |i: usize| if i < 209 { 0 } else { game[i - 208] / 2 + game[i - 209] / 2 };
        assert_eq!(found(&[game.clone(), (0..40_000).map(half).collect()]), [1]);
        let says = |i: usize, share: i16| if i / 8000 == 2 { talk[i % 20_000] * 2 / share } else { 0 };
        assert!(found(&[game.clone(), (0..40_000).map(|i| half(i) + says(i, 1)).collect()]).is_empty(), "a remark of a second");
        assert_eq!(found(&[game.clone(), (0..40_000).map(|i| half(i) + says(i, 40)).collect()]), [1], "as good as nothing");

        // muted for half a second, which leaves less and not more
        let muted = |i: usize| if (17_300..21_300).contains(&i) { 0 } else { half(i) };
        assert_eq!(found(&[game.clone(), (0..40_000).map(muted).collect()]), [1]);
        // another device, whose clock is one second in 40 minutes slow
        let long: Vec<i16> = noise(8).iter().cycle().take(100_007).collect::<Vec<_>>().windows(8).map(|w| w.iter().map(|s| *s / 4).sum()).collect();
        let slow = |i: usize| {
            let place = i as f64 * (1.0 - 1.0 / 2400.0) - 208.0;
            let at = |place: usize| f64::from(long[place]);
            if place < 0.0 { 0 } else { (at(place as usize) * (1.0 - place.fract()) + at(place as usize + 1) * place.fract()) as i16 }
        };
        assert_eq!(found(&[long.clone(), (0..100_000).map(slow).collect()]), [1]);

        // shots, and exact silence between them
        let shots = |i: usize, s: i16| if i % 6000 < 1500 { s } else { 0 };
        let shots: Vec<i16> = noise(6).into_iter().cycle().take(40_000).enumerate().map(|(i, s)| shots(i, s)).collect();
        assert_eq!(found(&[shots.clone(), (0..40_000_usize).map(|i| i.checked_sub(208).map_or(0, |i| shots[i])).collect()]), [1]);

        // what little a silent microphone hears says nothing about whether the first is the mix
        let hiss: Vec<i16> = noise(7).iter().map(|s| s / 1000).collect();
        let game = noise(1);
        assert_eq!(read(&[game.clone(), game.clone(), hiss]).in_first, None);
    }

    #[test]
    fn a_track_that_is_louder_at_times_has_more_on_it() {
        // two minutes, half a second loud and one and a half quiet
        let game: Vec<f32> = (0..4800).map(|i| if i % 80 < 20 { 0.01 } else { 0.0001 }).collect();
        let half = Match { at: 0, later: 208.0, power: 0.5 };
        let on = |more: &dyn Fn(usize) -> f32| -> Vec<f32> { game.iter().enumerate().map(|(i, power)| power * 0.5 + more(i)).collect() };
        assert!(!is_louder(&game, &on(&|_| 0.0), 1.0, half));
        assert!(is_louder(&game, &on(&|_| 0.0005), 1.0, half), "all along, much quieter than the game");
        assert!(is_louder(&game, &on(&|i| if i > 4000 { 0.002 } else { 0.0 }), 1.0, half), "only towards the end");
        assert!(!is_louder(&game, &on(&|i| if i / 10 == 7 { 0.02 } else { 0.0 }), 1.0, half), "a click is nothing");
        let gated: Vec<f32> = game.iter().map(|power| if *power < 0.001 { 0.0 } else { *power }).collect();
        let hiss: Vec<f32> = gated.iter().map(|power| power * 0.5 + 0.00002).collect();
        assert!(!is_louder(&gated, &hiss, 1.0, half), "nor is a hiss, even beside silence");
        let fast: Vec<f32> = (0..4800).map(|i| game.get((f64::from(i) * TOO_FAST) as usize + 430).copied().unwrap_or(0.0)).collect();
        assert!(!is_louder(&game, &fast, TOO_FAST, Match { at: 0, later: 430.0 * MOMENT as f64, power: 1.0 }));
        let beyond: Vec<f32> = (0..4800).map(|i| game[(f64::from(i) * TOO_FAST) as usize % 80]).collect();
        assert!(!is_louder(&game, &beyond, TOO_FAST, Match { at: 0, later: 0.0, power: 1.0 }), "the first is over by then");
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
