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
    /// one track or several mixed, as AAC
    Encode { tracks: Vec<usize>, kbps: u32 },
}

/// Discord, browsers and phones play these inside an mp4.
pub(crate) fn plays_everywhere(track: &Audio) -> bool {
    matches!(track.codec.as_str(), "aac" | "mp3" | "opus")
}

impl Sound {
    /// One track is copied when `as_is` says it can stay, anything else becomes AAC at `kbps`.
    pub fn choose(info: &MediaInfo, heard: &[usize], kbps: u32, as_is: impl Fn(&Audio) -> bool) -> Sound {
        let mut tracks: Vec<usize> = heard.iter().copied().filter(|t| *t < info.audio.len()).collect();
        tracks.sort_unstable();
        tracks.dedup();
        match tracks[..] {
            [] => Sound::Silent,
            [track] if as_is(&info.audio[track]) => Sound::Copy { track, kbps: info.audio[track].kbps().unwrap_or(0) },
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
                let graph = mix(input, tracks, between);
                ["-filter_complex", &graph, "-map", "[sound]", "-c:a", encoder, "-b:a", &format!("{kbps}k")].map(String::from).to_vec()
            }
        };
        arguments.into_iter().map(OsString::from).collect()
    }
}

/// Every track keeps its own loudness, so a voice is as loud as it was recorded. A limiter catches the moments where that
/// adds up to too much. It stops 1 dB short, since encoding makes peaks a little higher, and it looks 5 ms ahead, which
/// `latency` takes back out. Tracks that start late or have holes are filled with silence, or they would slip forward.
fn mix(input: usize, tracks: &[usize], (begin, end): (f64, f64)) -> String {
    let first = (begin * 48_000.0).round() as i64;
    let end = if end.is_finite() { format!(",atrim=end={end:.6}") } else { String::new() };
    let mut graph = String::new();
    for track in tracks {
        graph += &format!("[{input}:a:{track}]aresample=48000:async=1:first_pts={first},aformat=channel_layouts=stereo{end}");
        graph += &if tracks.len() > 1 { format!("[t{track}];") } else { "[sound]".into() };
    }
    if tracks.len() > 1 {
        let all: String = tracks.iter().map(|t| format!("[t{t}]")).collect();
        graph += &format!("{all}amix=inputs={}:duration=longest:normalize=0,alimiter=limit=0.89:level=0:latency=1[sound]", tracks.len());
    }
    graph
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
        assert_eq!(Sound::choose(&replay, &[1], 128, plays_everywhere), Sound::Encode { tracks: vec![1], kbps: 128 });
    }

    #[test]
    fn several_are_mixed_and_none_is_silence() {
        let replay = info(&[("aac", 146.3), ("aac", 38.0)]);
        assert_eq!(Sound::choose(&replay, &[1, 0, 1, 7], 96, plays_everywhere), Sound::Encode { tracks: vec![0, 1], kbps: 96 });
        assert_eq!(Sound::choose(&replay, &[], 96, plays_everywhere), Sound::Silent);
        assert_eq!(Sound::choose(&info(&[]), &[0], 96, plays_everywhere), Sound::Silent);
        let graph = mix(1, &[0, 2], (1.5, f64::INFINITY));
        assert_eq!(
            graph,
            "[1:a:0]aresample=48000:async=1:first_pts=72000,aformat=channel_layouts=stereo[t0];\
             [1:a:2]aresample=48000:async=1:first_pts=72000,aformat=channel_layouts=stereo[t2];\
             [t0][t2]amix=inputs=2:duration=longest:normalize=0,alimiter=limit=0.89:level=0:latency=1[sound]"
        );
        assert_eq!(mix(0, &[3], (0.0, 2.5)), "[0:a:3]aresample=48000:async=1:first_pts=0,aformat=channel_layouts=stereo,atrim=end=2.500000[sound]");
    }
}
