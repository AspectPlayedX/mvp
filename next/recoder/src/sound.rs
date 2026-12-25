//! Sound for sharing. Recorders keep the game and the microphone on separate tracks, but whoever receives a clip hears
//! only one, so the tracks heard here become one there.

use std::ffi::OsString;

use crate::probe::{Audio, MediaInfo};

/// What the file gets for the tracks someone hears. Tracks are counted from 0.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Sound {
    /// nothing is heard, or there is nothing to hear
    Silent,
    /// one track as it is
    Copy { track: usize, kbps: u32 },
    /// one track or several mixed, as AAC, each as loud as it says
    Encode { tracks: Vec<(usize, f32)>, kbps: u32 },
}

/// Discord, browsers and phones play these inside an mp4.
pub(crate) fn plays_everywhere(track: &Audio) -> bool {
    matches!(track.codec.as_str(), "aac" | "mp3" | "opus")
}

impl Sound {
    /// One track is copied when `as_is` says it can stay, anything else becomes AAC at `kbps`.
    pub fn choose(info: &MediaInfo, heard: &[usize], kbps: u32, as_is: impl Fn(&Audio) -> bool) -> Sound {
        let tracks = voices(info, heard);
        match tracks[..] {
            [] => Sound::Silent,
            [(track, _)] if info.audio[track].as_recorded() && as_is(&info.audio[track]) => Sound::Copy { track, kbps: info.audio[track].kbps().unwrap_or(0) },
            _ => Sound::Encode { tracks, kbps },
        }
    }

    pub fn kbps(&self) -> u32 {
        match self {
            Sound::Silent => 0,
            Sound::Copy { kbps, .. } | Sound::Encode { kbps, .. } => *kbps,
        }
    }

    /// Options that take it from this input of ffmpeg's. An encode begins and ends at these times on the input's clock;
    /// a copy is up to the caller to end.
    pub fn arguments(&self, input: usize, between: (f64, f64), encoder: &str) -> Vec<OsString> {
        let arguments = match self {
            Sound::Silent => vec!["-an".into()],
            Sound::Copy { track, .. } => vec!["-map".into(), format!("{input}:a:{track}"), "-c:a".into(), "copy".into()],
            Sound::Encode { tracks, kbps } => {
                let graph = mix(input, tracks, between, "sound");
                ["-filter_complex", &graph, "-map", "[sound]", "-c:a", encoder, "-b:a", &format!("{kbps}k")].map(String::from).to_vec()
            }
        };
        arguments.into_iter().map(OsString::from).collect()
    }
}

/// Those of the tracks that there are and that can be heard, in order, and how loud. All of them where none of those is there
/// any more: the clip has been made anew since they were chosen, with its sound in fewer tracks.
pub(crate) fn voices(info: &MediaInfo, heard: &[usize]) -> Vec<(usize, f32)> {
    let anew = !heard.is_empty() && heard.iter().all(|track| *track >= info.audio.len());
    let heard = |track: &usize| (anew || heard.contains(track)) && info.audio[*track].readable();
    let tracks = (0..info.audio.len()).filter(heard).map(|track| (track, info.audio[track].level));
    tracks.filter(|(_, level)| *level > 0.0).collect()
}

/// A limiter catches the moments that would be too loud. It stops 1 dB short, since encoding makes peaks a little
/// higher, and it looks 5 ms ahead, which `latency` takes back out.
const LIMITER: &str = "alimiter=limit=0.89:level=0:latency=1";

/// Filters that make a track so many times as loud, each with a comma in front. None for one that is right as it is.
fn volume(level: f32) -> String {
    if (level - 1.0).abs() < 0.005 { String::new() } else { format!(",volume={level:.3}") }
}

/// The same for a track that is by itself, limiter and all.
pub(crate) fn changed(level: f32) -> Option<String> {
    let filter = volume(level);
    let more = if level > 1.0 { format!(",{LIMITER}") } else { String::new() };
    (!filter.is_empty()).then(|| format!("{}{more}", &filter[1..]))
}

/// Every track keeps its own loudness, so a voice is as loud as it was recorded or as someone wants it. Tracks that start
/// late or have holes are filled with silence, or they would slip forward. The result is called `name`.
pub(crate) fn mix(input: usize, tracks: &[(usize, f32)], between: (f64, f64), name: &str) -> String {
    format!("{}[{name}]", together(input, tracks, between, "stereo", name))
}

/// The same from 0 on and exactly this long: what ends early, or isn't there at all by then, goes on in silence. `layout` is
/// ffmpeg's name for the channels it gets.
pub(crate) fn filled(input: usize, tracks: &[(usize, f32)], length: f64, layout: &str, name: &str) -> String {
    // silence that nothing came before has no times of its own
    format!("{},apad,asetpts=N/SR/TB,atrim=end={length:.6}[{name}]", together(input, tracks, (0.0, length), layout, name))
}

/// What both of them begin with. `name` keeps the results on the way there apart from those of others.
fn together(input: usize, tracks: &[(usize, f32)], (begin, end): (f64, f64), layout: &str, name: &str) -> String {
    let first = (begin * 48_000.0).round() as i64;
    let end = if end.is_finite() { format!(",atrim=end={end:.6}") } else { String::new() };
    let several = tracks.len() > 1;
    let mut graph = String::new();
    for (track, level) in tracks {
        graph += &format!("[{input}:a:{track}]aresample=48000:async=1:first_pts={first},aformat=channel_layouts={layout}{end}{}", volume(*level));
        graph += &match several {
            true => format!("[{name}{track}];"),
            false if *level > 1.0 => format!(",{LIMITER}"),
            false => String::new(),
        };
    }
    if several {
        let all: String = tracks.iter().map(|(t, _)| format!("[{name}{t}]")).collect();
        graph += &format!("{all}amix=inputs={}:duration=longest:normalize=0,{LIMITER}", tracks.len());
    }
    graph
}

/// What gives audio track `n` of the result the name of this one. mp4 calls names "name" when read and "title" when written, so
/// they don't come over alone.
pub(crate) fn named(n: usize, track: &Audio) -> Vec<String> {
    if track.title.is_empty() { Vec::new() } else { vec![format!("-metadata:s:a:{n}"), format!("title={}", track.title)] }
}

/// The same for every track, where all of them stay.
pub(crate) fn names(tracks: &[Audio]) -> Vec<String> {
    tracks.iter().enumerate().flat_map(|(n, track)| named(n, track)).collect()
}

/// What sound of so many channels is encoded with where it can't be copied, and at how many kbps.
pub(crate) fn encoder(container: &str, channels: u32) -> (&'static str, u32) {
    match container {
        ".webm" | ".opus" | ".ogg" => ("libopus", 160),
        ".mp3" => ("libmp3lame", 256),
        ".flac" => ("flac", 0),
        ".wav" => ("pcm_s16le", 0),
        // half as much is as good for one channel, and near 192 there are sounds that ffmpeg 9 never gets done with
        _ => ("aac", if channels == 1 { 96 } else { 192 }),
    }
}

/// Options for the tracks that are to be louder or quieter, where every other one is copied. They are encoded by
/// themselves, so a recording keeps its tracks apart. `between` is as in `Sound::arguments`.
pub(crate) fn louder(info: &MediaInfo, container: &str, (begin, end): (f64, f64)) -> Vec<String> {
    let mut a = Vec::new();
    for (i, track) in info.audio.iter().enumerate().filter(|(_, t)| !t.as_recorded()) {
        let (encoder, kbps) = encoder(container, track.channels);
        let mut filters = format!("aresample=48000:async=1:first_pts={}", (begin * 48_000.0).round() as i64);
        if end.is_finite() {
            filters += &format!(",atrim=end={end:.6}");
        }
        filters.extend(changed(track.level).map(|f| format!(",{f}")));
        if encoder == "libopus" {
            // it refuses surround sound in the order that AC-3 has it
            filters += ",aformat=channel_layouts=7.1|5.1|stereo|mono";
        }
        a.extend([format!("-c:a:{i}"), encoder.into(), format!("-filter:a:{i}"), filters]);
        if kbps > 0 {
            a.extend([format!("-b:a:{i}"), format!("{kbps}k")]);
        }
    }
    a
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(tracks: &[(&str, f64)]) -> MediaInfo {
        let audio = tracks.iter().map(|(codec, kbps)| Audio { codec: codec.to_string(), bitrate: Some(kbps * 1000.0), ..Audio::default() }).collect();
        MediaInfo { audio, ..MediaInfo::default() }
    }

    #[test]
    fn one_track_is_copied_when_it_can_be() {
        let replay = info(&[("aac", 146.3), ("ac3", 38.0)]);
        assert_eq!(Sound::choose(&replay, &[0], 128, plays_everywhere), Sound::Copy { track: 0, kbps: 147 });
        assert_eq!(Sound::choose(&replay, &[1], 128, plays_everywhere), Sound::Encode { tracks: vec![(1, 1.0)], kbps: 128 });
    }

    #[test]
    fn several_are_mixed_and_none_is_silence() {
        let replay = info(&[("aac", 146.3), ("aac", 38.0)]);
        assert_eq!(Sound::choose(&replay, &[1, 0, 1, 7], 96, plays_everywhere), Sound::Encode { tracks: vec![(0, 1.0), (1, 1.0)], kbps: 96 });
        assert_eq!(Sound::choose(&replay, &[], 96, plays_everywhere), Sound::Silent);
        assert_eq!(Sound::choose(&replay, &[2, 3], 96, plays_everywhere), Sound::Encode { tracks: vec![(0, 1.0), (1, 1.0)], kbps: 96 }, "it has fewer now");
        assert_eq!(Sound::choose(&info(&[]), &[0], 96, plays_everywhere), Sound::Silent);
        assert_eq!(Sound::choose(&info(&[("aac", 146.3), ("", 38.0)]), &[0, 1], 96, plays_everywhere), Sound::Copy { track: 0, kbps: 147 }, "nobody can read the other one");
        let graph = mix(1, &[(0, 1.0), (2, 1.0)], (1.5, f64::INFINITY), "t");
        assert_eq!(
            graph,
            "[1:a:0]aresample=48000:async=1:first_pts=72000,aformat=channel_layouts=stereo[t0];\
             [1:a:2]aresample=48000:async=1:first_pts=72000,aformat=channel_layouts=stereo[t2];\
             [t0][t2]amix=inputs=2:duration=longest:normalize=0,alimiter=limit=0.89:level=0:latency=1[t]"
        );
        assert_eq!(mix(0, &[(3, 1.0)], (0.0, 2.5), "sound"), "[0:a:3]aresample=48000:async=1:first_pts=0,aformat=channel_layouts=stereo,atrim=end=2.500000[sound]");
    }

    #[test]
    fn a_track_can_be_made_as_long_as_the_picture() {
        assert_eq!(filled(1, &[(2, 1.0)], 2.5, "mono", "a"), "[1:a:2]aresample=48000:async=1:first_pts=0,aformat=channel_layouts=mono,atrim=end=2.500000,apad,asetpts=N/SR/TB,atrim=end=2.500000[a]");
        // one that is silent stays there, and one that is louder keeps within bounds
        assert!(filled(1, &[(0, 0.0)], 2.5, "stereo", "a").ends_with(",volume=0.000,apad,asetpts=N/SR/TB,atrim=end=2.500000[a]"));
        assert!(filled(1, &[(0, 2.0)], 2.5, "stereo", "a").ends_with(",alimiter=limit=0.89:level=0:latency=1,apad,asetpts=N/SR/TB,atrim=end=2.500000[a]"));
        assert!(filled(1, &[(0, 1.0), (1, 1.0)], 2.5, "stereo", "a").contains("[a0][a1]amix=inputs=2:duration=longest:normalize=0,alimiter=limit=0.89:level=0:latency=1,apad,"));
    }

    #[test]
    fn a_name_goes_along() {
        let mut replay = info(&[("aac", 146.3), ("aac", 38.0), ("aac", 38.0)]);
        (replay.audio[0].title, replay.audio[2].title) = ("Game".into(), "Mic = me".into());
        assert_eq!(names(&replay.audio), ["-metadata:s:a:0", "title=Game", "-metadata:s:a:2", "title=Mic = me"]);
        assert_eq!(named(5, &replay.audio[0]), ["-metadata:s:a:5", "title=Game"]);
    }

    #[test]
    fn a_track_can_be_louder_or_quieter() {
        let replay = info(&[("aac", 146.3), ("aac", 38.0)]);
        let with = |levels: &[f32], heard: &[usize]| Sound::choose(&replay.clone().at_levels(levels), heard, 96, plays_everywhere);
        assert_eq!(with(&[1.0, 0.3], &[0]), Sound::Copy { track: 0, kbps: 147 }, "only the one that is heard matters");
        assert_eq!(with(&[1.5, 0.3], &[0, 1]), Sound::Encode { tracks: vec![(0, 1.5), (1, 0.3)], kbps: 96 });
        assert_eq!(with(&[0.5], &[0]), Sound::Encode { tracks: vec![(0, 0.5)], kbps: 96 });
        // one that is silent isn't there, and what is left may be copied again
        assert_eq!(with(&[1.0, 0.0], &[0, 1]), Sound::Copy { track: 0, kbps: 147 });
        assert_eq!(with(&[0.0, 0.0], &[0, 1]), Sound::Silent);
        assert_eq!(with(&[f32::NAN], &[0]), Sound::Copy { track: 0, kbps: 147 });

        assert!(mix(0, &[(0, 2.0)], (0.0, 1.0), "s").ends_with(",atrim=end=1.000000,volume=2.000,alimiter=limit=0.89:level=0:latency=1[s]"));
        assert!(mix(0, &[(0, 0.5)], (0.0, 1.0), "s").ends_with(",volume=0.500[s]"));
        assert!(mix(0, &[(0, 1.0), (1, 0.25)], (0.0, 1.0), "s").contains("atrim=end=1.000000[s0];") && mix(0, &[(0, 1.0), (1, 0.25)], (0.0, 1.0), "s").contains("volume=0.250[s1];"));

        assert!(louder(&replay, ".mp4", (0.0, f64::INFINITY)).is_empty());
        let one = louder(&replay.clone().at_levels(&[1.0, 0.5]), ".mp4", (2.0, 3.0)).join(" ");
        assert_eq!(one, "-c:a:1 aac -filter:a:1 aresample=48000:async=1:first_pts=96000,atrim=end=3.000000,volume=0.500 -b:a:1 192k");
        let mut voice = replay.clone().at_levels(&[1.0, 0.5]);
        voice.audio[1].channels = 1;
        assert!(louder(&voice, ".mp4", (2.0, 3.0)).join(" ").ends_with(" -b:a:1 96k"));
        assert!(louder(&replay.at_levels(&[2.0]), ".flac", (0.0, 1.0)).join(" ").starts_with("-c:a:0 flac -filter:a:0") );
    }
}
