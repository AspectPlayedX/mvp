//! Runs the real thing on small clips it makes itself. Uses RECODER_TEST_FFMPEG_DIR (a folder with ffmpeg and ffprobe) if
//! set, else whatever `find_tools` finds. Skips, with a note, when there is no ffmpeg.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use recoder::{
    blur, blurred_frame, convert, count_tracks, cut, cut_file_name, estimate_gif, find_tools, fit, gif, grab_frame, keyframes, keyframes_near, list_encoders, merge, plan_fit, probe, probe_hardware, upscale, vertical, BlurConfig, BlurEngine, BlurEvent, BlurOptions, Canceller, CodecKey, ConvertOptions,
    CutOptions, Event, FitAction, FitEvent, FitOptions, FitPrefs, GifOptions, GifPrefs, GifQuality, Keyframes, MediaInfo, MergeOptions, Part, Reel, Scaler, ToolSource, Tools, UpscaleOptions, VerticalOptions, Way,
};

const DAMAGED: &str = "File Is Damaged Or Incomplete";

fn tools() -> Option<Tools> {
    let tools = match std::env::var_os("RECODER_TEST_FFMPEG_DIR") {
        Some(dir) => {
            let dir = PathBuf::from(dir);
            let exe = |n: &str| dir.join(if cfg!(windows) { format!("{n}.exe") } else { n.to_string() });
            Tools { ffmpeg: Some(exe("ffmpeg")), ffprobe: Some(exe("ffprobe")), source: ToolSource::System }
        }
        None => find_tools(),
    };
    if tools.ffmpeg.is_none() {
        eprintln!("skipped: no ffmpeg found");
    }
    tools.ffmpeg.is_some().then_some(tools)
}

/// A folder of its own for one test, gone again at the end.
struct Room {
    folder: PathBuf,
    tools: Tools,
}

impl Drop for Room {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.folder);
    }
}

/// A test picture that carries its own frame number: ten bars at the top, white for 1 and black for 0.
fn numbered(rate: &str, seconds: u32) -> String {
    let bars = format!("color=black:s=320x40:r={rate}:d={seconds},format=gray,geq=lum='if(bitand(N,pow(2,floor(X/32))),235,16)'");
    format!("testsrc2=s=320x180:r={rate}:d={seconds}[picture];{bars}[bars];[picture][bars]overlay")
}

impl Room {
    fn new(name: &str) -> Option<Room> {
        let tools = tools()?;
        let folder = std::env::temp_dir().join(format!("recoder-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();
        Some(Room { folder, tools })
    }

    fn ffmpeg(&self) -> Command {
        let mut ffmpeg = Command::new(self.tools.ffmpeg.as_ref().unwrap());
        ffmpeg.args(["-hide_banner", "-loglevel", "error", "-y"]);
        ffmpeg
    }

    /// Make a clip from ffmpeg's own pictures and sounds, which are given as `inputs`.
    fn make(&self, name: &str, inputs: &[&str], arguments: &[&str]) -> PathBuf {
        let path = self.folder.join(name);
        let mut ffmpeg = self.ffmpeg();
        for input in inputs {
            ffmpeg.args(["-f", "lavfi", "-i", input]);
        }
        for n in 0..inputs.len() {
            ffmpeg.args(["-map", &n.to_string()]);
        }
        let made = ffmpeg.args(arguments).arg(&path).output().unwrap();
        assert!(made.status.success(), "{}", String::from_utf8_lossy(&made.stderr));
        path
    }

    fn files(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(&self.folder).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        names
    }

    fn probe(&self, path: &Path) -> MediaInfo {
        probe(&self.tools, path).unwrap()
    }

    /// Every frame, upright, at this size. The file must decode without a complaint.
    fn pictures(&self, path: &Path, (width, height): (usize, usize), format: &str, bytes: usize) -> Vec<Vec<u8>> {
        let size = format!("scale={width}:{height}:flags=area");
        let out = self.ffmpeg().arg("-i").arg(path).args(["-map", "0:V:0", "-enc_time_base", "demux", "-fps_mode", "passthrough", "-vf", &size, "-f", "rawvideo", "-pix_fmt", format, "-"]).output().unwrap();
        assert!(out.stderr.is_empty(), "{}: {}", path.display(), String::from_utf8_lossy(&out.stderr));
        out.stdout.chunks_exact(width * height * bytes).map(<[u8]>::to_vec).collect()
    }

    /// The same in grey, by the colours seen: stored brightness depends on how a clip mixes them.
    fn frames(&self, path: &Path, size: (usize, usize)) -> Vec<Vec<u8>> {
        let grey = |p: &[u8]| ((u32::from(p[0]) * 3 + u32::from(p[1]) * 6 + u32::from(p[2])) / 10) as u8;
        self.pictures(path, size, "rgb24", 3).iter().map(|picture| picture.chunks_exact(3).map(grey).collect()).collect()
    }

    /// The numbers its frames carry.
    fn numbers(&self, path: &Path) -> Vec<u32> {
        self.frames(path, (320, 180)).iter().map(|frame| number(|x| frame[320 * 20 + x])).collect()
    }

    /// The left side of one audio track as it is heard, from the moment the picture starts, at 48 kHz.
    fn sound(&self, path: &Path, track: usize) -> Vec<f32> {
        let map = format!("0:a:{track}");
        let out = self.ffmpeg().arg("-i").arg(path).args(["-map", &map, "-af", "aresample=48000:async=1:first_pts=0,pan=mono|c0=c0", "-f", "f32le", "-"]).output().unwrap();
        assert!(out.stderr.is_empty(), "{}: {}", path.display(), String::from_utf8_lossy(&out.stderr));
        out.stdout.chunks_exact(4).map(|b| f32::from_le_bytes(b.try_into().unwrap())).collect()
    }

    fn cut(&self, source: &Path, target: &str, (start, end): (f64, f64), exact: bool) -> Result<PathBuf, String> {
        let (source, target) = (source.to_path_buf(), self.folder.join(target));
        let options = CutOptions { source, target, start, end, overwrite: true, exact, audio_only: false, keyframes: None, levels: Vec::new() };
        cut(&self.tools, &options, &Canceller::default(), |_| {})
    }

    /// Fit it on the processor, with the first track heard.
    fn fit(&self, source: &Path, target_bytes: u64) -> FitOptions {
        FitOptions { source: source.to_path_buf(), target_bytes, heard: vec![0], ..FitOptions::default() }
    }

    fn fitted(&self, options: &FitOptions) -> MediaInfo {
        fit(&self.tools, options, &Canceller::default(), |_| {}).unwrap().info
    }

    /// Beside the clip, under its name.
    fn gif(&self, source: &Path, range: Option<(f64, f64)>, height: Option<u32>, fps: Option<u32>) -> MediaInfo {
        gif(&self.tools, &animated(source, range, height, fps), &Canceller::default(), &mut |_| {}).unwrap()
    }

    /// How long each frame of it is shown, in hundredths of a second.
    fn delays(&self, path: &Path) -> Vec<u32> {
        let out = Command::new(self.tools.ffprobe.as_ref().unwrap()).args(["-v", "error", "-show_entries", "packet=duration_time", "-of", "csv=p=0"]).arg(path).output().unwrap();
        String::from_utf8_lossy(&out.stdout).lines().map(|line| (line.trim().parse::<f64>().unwrap() * 100.0).round() as u32).collect()
    }

    fn converted(&self, source: &Path, codec: CodecKey, heard: Option<Vec<usize>>) -> Result<MediaInfo, String> {
        let mut result = Err("nothing came".into());
        convert(&self.tools, &recode(source, codec, heard), &Canceller::default(), |event| {
            if let Event::Finished { result: finished, .. } = event {
                result = finished;
            }
        });
        result
    }
}

fn recode(source: &Path, codec: CodecKey, heard: Option<Vec<usize>>) -> ConvertOptions {
    ConvertOptions { sources: vec![source.to_path_buf()], codec, slider: 50, hardware: false, encoders: vec![], heard, levels: Vec::new(), destination: None }
}

fn animated(source: &Path, range: Option<(f64, f64)>, height: Option<u32>, fps: Option<u32>) -> GifOptions {
    GifOptions { source: source.to_path_buf(), range, prefs: GifPrefs { height, fps, ..GifPrefs::default() }, target: source.with_extension("gif") }
}

/// How far apart two pictures are on average.
fn apart(a: &[u8], b: &[u8]) -> f64 {
    a.iter().zip(b).map(|(a, b)| f64::from(a.abs_diff(*b))).sum::<f64>() / a.len() as f64
}

fn number(grey: impl Fn(usize) -> u8) -> u32 {
    (0..10).map(|bit| u32::from(grey(bit * 32 + 16) > 126) << bit).sum()
}

/// How loud this tone is.
fn tone(sound: &[f32], hertz: f32) -> f32 {
    let (mut sin, mut cos) = (0.0, 0.0);
    for (i, sample) in sound.iter().enumerate() {
        let at = i as f32 % 48_000.0 / 48_000.0 * hertz * std::f32::consts::TAU;
        sin += sample * at.sin();
        cos += sample * at.cos();
    }
    2.0 * f32::hypot(sin, cos) / sound.len() as f32
}

/// H.264 with a keyframe every `gop` frames and frames stored out of order in between.
fn h264(gop: &str) -> Vec<&str> {
    vec!["-c:v", "libx264", "-preset", "fast", "-pix_fmt", "yuv420p", "-g", gop, "-keyint_min", gop, "-sc_threshold", "0", "-bf", "3", "-c:a", "aac"]
}

#[test]
fn a_clip_is_re_encoded_beside_the_original() {
    let Some(room) = Room::new("convert") else { return };
    let listed = list_encoders(&room.tools);
    assert!(listed.iter().any(|e| e == "libx264"), "this ffmpeg has no libx264");
    let hw = probe_hardware(&room.tools, &listed);
    eprintln!("usable encoders: {:?}", hw.usable);
    eprintln!("refused: {:?}", hw.reasons);

    let source = room.make("sample clip.avi", &["testsrc=d=2:s=320x240:r=15", "sine=d=2"], &["-c:v", "mpeg4", "-c:a", "mp2"]);
    let options = ConvertOptions { hardware: true, encoders: hw.usable.clone(), ..recode(&source, CodecKey::H264, None) };
    let mut events = Vec::new();
    let summary = convert(&room.tools, &options, &Canceller::default(), |e| events.push(e));
    assert_eq!((summary.succeeded, summary.failed, summary.cancelled), (1, 0, false), "{events:?}");
    let Some(Event::Finished { result: Ok(made), .. }) = events.last() else { panic!("{events:?}") };
    assert_eq!(made.path, room.folder.join("sample clip.mp4"));
    assert!(events.iter().any(|e| matches!(e, Event::Progress { fraction, .. } if *fraction > 0.0 && *fraction < 1.0)));
    let video = made.video.as_ref().unwrap();
    assert_eq!((video.codec.as_str(), video.width, video.height, video.fps, made.audio.len()), ("h264", 320, 240, 15.0, 1));
    assert_eq!(made.size, fs::metadata(&made.path).unwrap().len());

    let encoder = recoder::pick_encoder(CodecKey::H264.codec(), true, &hw.usable);
    let guess = recoder::estimate_size(&room.tools, &source, CodecKey::H264, 50, encoder, &Canceller::default()).unwrap() as f64;
    assert!((0.5..2.0).contains(&(guess / made.size as f64)), "estimate {guess} is far from {}", made.size);

    // a second run must not overwrite the first result
    assert_eq!(convert(&room.tools, &options, &Canceller::default(), |_| {}).succeeded, 1);
    assert_eq!(room.files(), ["sample clip (2).mp4", "sample clip.avi", "sample clip.mp4"]);
}

#[test]
fn a_plain_cut_copies_from_the_keyframe_before_the_mark() {
    let Some(room) = Room::new("cut") else { return };
    let source = room.make("long clip.mp4", &[&numbered("25", 6), "sine=d=6"], &h264("25"));
    let tracks = count_tracks(&room.tools, &source);
    assert_eq!((tracks.video, tracks.audio, tracks.kept(".mp4")), (1, 1, 2));

    let target = room.folder.join(cut_file_name(&source, 2.4, 4.0, ".mp4"));
    let kf = keyframes(&room.tools, &source, &Canceller::default());
    let options = CutOptions { source: source.clone(), target: target.clone(), start: 2.4, end: 4.0, overwrite: false, exact: false, audio_only: false, keyframes: Some(kf), levels: Vec::new() };
    let mut fractions = Vec::new();
    let out = cut(&room.tools, &options, &Canceller::default(), |f| fractions.push(f)).unwrap();
    assert_eq!(out, room.folder.join("long clip-00.00.02.400-00.00.04.000.mp4"));
    assert_eq!(room.numbers(&out), (50..100).collect::<Vec<_>>());
    assert!(room.frames(&out, (320, 180))[..] == room.frames(&source, (320, 180))[50..100], "must not re-encode");

    // without overwrite a second cut gets its own name; with it, the first is replaced
    assert_eq!(cut(&room.tools, &options, &Canceller::default(), |_| {}).unwrap(), room.folder.join("long clip-00.00.02.400-00.00.04.000 (2).mp4"));
    let again = CutOptions { overwrite: true, ..options.clone() };
    assert_eq!(cut(&room.tools, &again, &Canceller::default(), |_| {}).unwrap(), target);

    // audio only: just the sound, copied into an m4a, from the mark itself
    assert_eq!((recoder::audio_codec(&room.tools, &source), recoder::audio_extension("aac", 1)), ("aac".to_string(), ".m4a"));
    let sound = CutOptions { target: room.folder.join("sound.m4a"), audio_only: true, ..options.clone() };
    let sound = room.probe(&cut(&room.tools, &sound, &Canceller::default(), |_| {}).unwrap());
    assert!(sound.video.is_none() && sound.audio.len() == 1 && (sound.duration - 1.6).abs() < 0.05, "{sound:?}");
    // and in a file that is nothing but sound, there are no keyframes to go by
    let part = room.probe(&room.cut(&sound.path, "part.m4a", (0.5, 1.2), true).unwrap());
    assert!((part.duration - 0.7).abs() < 0.05, "{part:?}");
    let silent = room.make("silent.mp4", &[&numbered("25", 1)], &h264("25"));
    let sound = CutOptions { source: silent, audio_only: true, start: 0.2, end: 0.8, ..options.clone() };
    assert_eq!(cut(&room.tools, &sound, &Canceller::default(), |_| {}).unwrap_err(), "No Sound In This File");

    // the source itself is never a valid target
    let onto_source = CutOptions { target: source.clone(), overwrite: true, ..options };
    assert!(cut(&room.tools, &onto_source, &Canceller::default(), |_| {}).is_err());
    assert_eq!(room.probe(&source).size, fs::metadata(&source).unwrap().len());
}

/// Reading a whole film for its keyframes takes a while, so a cut that comes earlier than that looks only around its marks.
#[test]
fn the_keyframes_near_the_marks_are_enough() {
    let Some(room) = Room::new("near") else { return };
    // one every ten seconds, and one every second
    for (gop, ext) in [("250", "mp4"), ("250", "mkv"), ("25", "ts")] {
        let source = room.make(&format!("every {gop}.{ext}"), &["testsrc2=s=128x72:r=25:d=22"], &["-c:v", "libx264", "-preset", "ultrafast", "-g", gop]);
        let (info, all) = (room.probe(&source), keyframes(&room.tools, &source, &Canceller::default()));
        for (start, end) in [(0.0, 0.5), (1.0, 21.9), (3.2, 6.4), (10.0, 10.2)] {
            let near = keyframes_near(&room.tools, &info, start, end).unwrap();
            let what_counts = |k: &Keyframes| (k.lossless_start(start), k.lossless_start(end), k.times.iter().copied().find(|t| *t > start && *t < end));
            assert_eq!(what_counts(&near), what_counts(&all), "{gop} {ext} {start}..{end}: {near:?}");
            assert!(near.exact_possible());
        }
    }
}

/// Films have chapters, and some recorders set them too. A part of one is as long as it is, not as the chapters say.
#[test]
fn chapters_do_not_make_a_cut_longer() {
    let Some(room) = Room::new("chapters") else { return };
    let list = room.folder.join("chapters.txt");
    let chapter = |from: u32| format!("[CHAPTER]\nTIMEBASE=1/1\nSTART={from}\nEND={}\ntitle=From {from}\n", from + 2);
    fs::write(&list, format!(";FFMETADATA1\n{}{}{}", chapter(0), chapter(2), chapter(4))).unwrap();
    let plain = room.make("plain.mp4", &[&numbered("30", 6), "sine=d=6"], &h264("30"));
    for ext in ["mp4", "mkv"] {
        let source = room.folder.join(format!("film.{ext}"));
        let made = room.ffmpeg().arg("-i").arg(&plain).arg("-i").arg(&list).args(["-map_chapters", "1", "-c", "copy"]).arg(&source).status().unwrap();
        assert!(made.success());
        for exact in [true, false] {
            let part = room.probe(&room.cut(&source, &format!("part.{ext}"), (3.0 + 7.0 / 30.0, 5.0), exact).unwrap());
            let length = if exact { 53.0 / 30.0 } else { 2.0 };
            assert!((part.duration - length).abs() < 0.05, "{ext} exact {exact}: says {} s", part.duration);
        }
        let shared = room.fitted(&room.fit(&source, 5_000_000));
        assert!((shared.duration - 6.0).abs() < 0.05, "{ext}: says {} s", shared.duration);
    }
}

/// The picture begins and ends on the very frames marked, only what has to be is encoded again, and the sound stays with
/// it. In both formats, for both ways of storing frames out of order, with keyframes that frames before them lean on.
#[test]
fn an_exact_cut_holds_the_frames_marked_and_no_others() {
    let Some(room) = Room::new("exact") else { return };
    const RATE: f64 = 60_000.0 / 1001.0;
    let x265 = ["-c:v", "libx265", "-preset", "ultrafast", "-pix_fmt", "yuv420p", "-x265-params", "log-level=error:keyint=60:min-keyint=60:scenecut=0:bframes=3:open-gop=1", "-c:a", "aac"];
    let svt = ["-c:v", "libsvtav1", "-preset", "10", "-crf", "24", "-pix_fmt", "yuv420p", "-g", "60", "-c:a", "aac"];
    // a beep two and a half seconds in
    let beep = "aevalsrc='if(between(t,2.5,2.6),0.5*sin(2*PI*1000*t),0)':d=5";
    for (codec, arguments) in [("h264", h264("60")), ("hevc", x265.to_vec()), ("av1", svt.to_vec())] {
        for ext in ["mp4", "mkv"] {
            let source = room.make(&format!("{codec}.{ext}"), &[&numbered("60000/1001", 5), beep], &arguments);
            let whole = room.frames(&source, (320, 180));
            // from the middle, and from the frame right before a keyframe, which once failed
            for (from, to) in [(67, 203), (119, 190)] {
                let out = room.cut(&source, &format!("part.{ext}"), (f64::from(from) / RATE, f64::from(to) / RATE), true).unwrap();
                let context = format!("{codec} {ext} {from}..{to}");
                let numbers = room.numbers(&out);
                assert_eq!(numbers, (from..to).collect::<Vec<_>>(), "{context}");
                // from the keyframe at 120 on the frames are the source's own; Matroska can't hide what the last ones need
                let same = if ext == "mp4" { 120..to } else { 120..180 };
                let part = room.frames(&out, (320, 180));
                assert!(same.clone().all(|n| part[(n - from) as usize] == whole[n as usize]), "{context}: {same:?} should be copies");

                let sound = room.sound(&out, 0);
                let begins = sound.iter().position(|s| s.abs() > 0.1).unwrap() as f64 / 48_000.0;
                assert!((begins - (2.5 - f64::from(from) / RATE)).abs() < 0.005, "{context}: the beep comes at {begins}");
                let length = f64::from(to - from) / RATE;
                assert!((sound.len() as f64 / 48_000.0 - length).abs() < 0.05, "{context}: {} samples of sound", sound.len());
                let info = room.probe(&out);
                assert!((info.duration - length).abs() < 0.05, "{context}: says it is {} s long", info.duration);
                assert_eq!(info.video.unwrap().tag, label(codec, ext), "{context}");
            }
        }
    }
}

/// Recorders spend more on some frames than on others. An encoder that smooths over several of them would take that away
/// from the marked one.
#[test]
fn a_cut_begins_as_sharp_as_the_marked_frame() {
    let Some(room) = Room::new("sharp") else { return };
    let grainy = "testsrc2=s=320x180:r=30:d=4,noise=alls=15:allf=t:enable='eq(mod(n,6),0)'";
    let encoders: [(&str, &[&str]); 3] = [
        ("h264", &["-c:v", "libx264", "-preset", "veryfast", "-bf", "0"]),
        ("hevc", &["-c:v", "libx265", "-preset", "superfast", "-x265-params", "log-level=error:bframes=0"]),
        ("av1", &["-c:v", "libsvtav1", "-preset", "10", "-svtav1-params", "enable-tf=0"]),
    ];
    for (codec, encoder) in encoders {
        let source = room.make(&format!("{codec}.mkv"), &[grainy], &[encoder, &["-crf", "10", "-g", "60", "-pix_fmt", "yuv420p"]].concat());
        let part = room.cut(&source, "part.mkv", (66.0 / 30.0, 110.0 / 30.0), true).unwrap();
        let (whole, part) = (room.frames(&source, (320, 180)), room.frames(&part, (320, 180)));
        let [marked, next] = [66, 67].map(|n| apart(&part[0], &whole[n]));
        assert!(marked < 1.3 && next > 5.0, "{codec}: {marked:.2} from the marked frame, {next:.2} from the next");
    }
}

/// Recordings of television have no index, so seeking in them can land anywhere, and their clock starts where it likes.
#[test]
fn a_recording_without_an_index_is_cut_as_exactly() {
    let Some(room) = Room::new("stream") else { return };
    let source = room.make("stream.ts", &[&numbered("30", 6), "sine=d=6"], &h264("60"));
    // the sound comes a little earlier than the picture
    let first = keyframes(&room.tools, &source, &Canceller::default()).times[0];
    for (from, to) in [(20, 75), (70, 170)] {
        let part = room.cut(&source, "part.mp4", (first + f64::from(from) / 30.0, first + f64::from(to) / 30.0), true).unwrap();
        assert_eq!(room.numbers(&part), (from..to).collect::<Vec<_>>());
    }
}

/// AVI only holds the order in which frames are stored. Copied as it is into another format, such a clip plays them in
/// that order, back and forth.
#[test]
fn a_clip_that_does_not_tell_when_frames_are_shown_plays_in_order() {
    let Some(room) = Room::new("avi") else { return };
    // every player shows such a clip one or two frames late, since it can only go by when they are decoded
    let (first, last) = (57..=60, 97..=100);
    for (codec, encoder) in [("h264", ["libx264", "-crf"]), ("mpeg4", ["mpeg4", "-q:v"])] {
        let arguments = ["-c:v", encoder[0], encoder[1], "5", "-g", "50", "-bf", "2", "-pix_fmt", "yuv420p", "-c:a", "libmp3lame"];
        let source = room.make(&format!("{codec}.avi"), &[&numbered("25", 6), "sine=d=6"], &arguments);
        let check = |file: &Path| {
            let numbers = room.numbers(file);
            let in_order = numbers.windows(2).all(|pair| pair[1] == pair[0] + 1);
            assert!(in_order && first.contains(&numbers[0]) && last.contains(numbers.last().unwrap()), "{codec} {}: {numbers:?}", file.display());
        };
        for (target, exact) in [("plain.mp4", false), ("exact.mp4", true), ("plain.mkv", false)] {
            check(&room.cut(&source, target, (2.4, 4.0), exact).unwrap());
        }
        // back into an AVI it can be copied, from the keyframe before the mark to a few frames after the other
        let same = room.probe(&room.cut(&source, "same.avi", (2.4, 4.0), false).unwrap());
        assert!(same.video.unwrap().codec == codec && (2.0..2.4).contains(&same.duration), "{codec}: {} s", same.duration);
        let whole = room.fitted(&room.fit(&source, 20_000_000));
        assert_eq!(room.numbers(&whole.path), (0..150).collect::<Vec<_>>(), "{codec}");
        check(&room.fitted(&FitOptions { range: Some((2.4, 4.0)), ..room.fit(&source, 20_000_000) }).path);
        let still = grab_frame(&room.tools, &room.probe(&source), 3.0).unwrap();
        let shown = number(|x| still.rgba[(320 * 20 + x) * 4]);
        assert!((73..=75).contains(&shown), "{codec}: {shown}");
    }
}

/// The label a picture must have. Apple devices refuse HEVC under its other one; Matroska has none.
fn label(codec: &str, ext: &str) -> &'static str {
    match (codec, ext) {
        ("h264", "mp4") => "avc1",
        ("hevc", "mp4") => "hvc1",
        ("av1", "mp4") => "av01",
        _ => "[0][0][0][0]",
    }
}

/// Phones store the picture sideways and say so.
#[test]
fn clips_from_phones_come_out_upright_everywhere() {
    let Some(room) = Room::new("upright") else { return };
    let sideways = room.make("sideways.mp4", &["testsrc2=s=640x360:r=30:d=3", "sine=d=3"], &h264("30"));
    let source = room.folder.join("phone.mp4");
    assert!(room.ffmpeg().args(["-display_rotation:v:0", "90", "-i"]).arg(&sideways).args(["-c", "copy"]).arg(&source).status().unwrap().success());
    let info = room.probe(&source);
    let video = info.video.as_ref().unwrap();
    assert_eq!((video.width, video.height, video.rotation.rem_euclid(180)), (360, 640, 90));

    let small = (36, 64);
    let whole = room.frames(&source, small);
    let alike = |path: &Path, first: usize, count: usize, name: &str| {
        let frames = room.frames(path, small);
        assert_eq!(frames.len(), count, "{name}");
        for (i, (made, own)) in frames.iter().zip(&whole[first..]).enumerate() {
            assert!(apart(made, own) < 8.0, "{name}: frame {i} is turned");
        }
    };
    // the encoded beginning and the copied rest have to agree
    let part = room.cut(&source, "part.mp4", (0.5, 2.0), true).unwrap();
    alike(&part, 15, 45, "cut");
    let fitted = room.fitted(&FitOptions { prefs: FitPrefs { height: Some(180), ..FitPrefs::default() }, ..room.fit(&source, 2_000_000) });
    alike(&fitted.path, 0, 90, "fit");
    let recoded = room.converted(&source, CodecKey::H265, None).unwrap();
    alike(&recoded.path, 0, 90, "re-encode");
    // twenty of thirty frames a second, and a part of them
    let turned = room.gif(&source, Some((1.0, 2.0)), Some(240), None);
    let frames = room.frames(&turned.path, small);
    assert!(frames.len() == 20 && apart(&frames[0], &whole[30]) < 8.0 && apart(&frames[10], &whole[45]) < 8.0, "the GIF is turned");
    for (made, size) in [(fitted, (180, 320)), (recoded, (360, 640)), (turned, (240, 426))] {
        let video = made.video.unwrap();
        assert_eq!(((video.width, video.height), video.rotation), (size, 0));
    }
    let picture = grab_frame(&room.tools, &info, 1.0).unwrap();
    assert_eq!((picture.width, picture.height), (360, 640));
    let far = apart(&picture.rgba, &room.pictures(&source, (360, 640), "rgba", 4)[30]);
    assert!(far < 8.0, "the still is turned: {far}");
}

/// The small pictures of a whole clip, by every way there is on this computer, with its keyframes known and without.
fn reeled(room: &Room, source: &Path) -> Vec<(String, Reel, Vec<Vec<u8>>)> {
    let (info, keys) = (room.probe(source), keyframes(&room.tools, source, &Canceller::default()));
    let mut by_way = Vec::new();
    for (way, keys) in Way::ALL.iter().flat_map(|way| [(*way, Some(&keys)), (*way, None)]) {
        let reel = Reel::plan(&info, keys, info.duration, Reel::SMALL).unwrap();
        let mut pictures: Vec<Vec<u8>> = vec![Vec::new(); reel.count()];
        // in two goes, as the player does
        let half = reel.parts().div_ceil(2);
        let read = [0..half, half..reel.parts()].into_iter().filter(|parts| !parts.is_empty()).try_for_each(|parts| reel.read(&room.tools, parts, way, &Canceller::default(), |i, picture| pictures[i] = picture.to_vec()));
        let way = format!("{way:?}{}", if keys.is_some() { "" } else { " without keyframes" });
        match read {
            Ok(()) => by_way.push((way, reel, pictures)),
            Err(why) => eprintln!("skipped {way}: {why}"),
        }
    }
    by_way
}

#[test]
fn small_pictures_show_the_moment_they_stand_for() {
    let Some(room) = Room::new("reel") else { return };
    // a keyframe every 40 frames, and one clip that starts late on its own clock
    let source = room.make("clip.mp4", &[&numbered("60", 9)], &h264("40"));
    let late = room.folder.join("late.mkv");
    assert!(room.ffmpeg().args(["-itsoffset", "1.4", "-i"]).arg(&source).args(["-c", "copy", "-copyts"]).arg(&late).status().unwrap().success());
    for source in [source, late] {
        for (way, reel, pictures) in reeled(&room, &source) {
            assert_eq!(reel.size(), [320, 180], "{way:?}");
            // the one that starts late says it is longer than it is
            assert!(pictures.len() >= 90 && pictures[..90].iter().all(|p| p.len() == reel.bytes()), "{way:?} {}", source.display());
            for (i, picture) in pictures[..90].iter().enumerate() {
                let (shown, wanted) = (number(|x| picture[320 * 20 + x]), (reel.time(i) * 60.0).round() as u32);
                assert!(shown.abs_diff(wanted) <= 2, "{way:?} {}: picture {i} is frame {shown} instead of {wanted}", source.display());
            }
        }
    }
}

#[test]
fn small_pictures_stand_upright() {
    let Some(room) = Room::new("reel-upright") else { return };
    let sideways = room.make("sideways.mp4", &["testsrc2=s=640x360:r=30:d=3"], &h264("30"));
    for degrees in ["90", "180", "270"] {
        let source = room.folder.join(format!("phone{degrees}.mp4"));
        assert!(room.ffmpeg().args(["-display_rotation:v:0", degrees, "-i"]).arg(&sideways).args(["-c", "copy"]).arg(&source).status().unwrap().success());
        for (way, reel, pictures) in reeled(&room, &source) {
            let [w, h] = reel.size().map(|n| n as usize);
            // they are brightness as it is stored
            let whole = room.pictures(&source, (w, h), "gray", 1);
            let far = apart(&pictures[10][..w * h], &whole[30]);
            assert!(far < 12.0, "{way:?} {degrees}: {far}");
        }
    }
}

/// White as HDR writes it is a middling grey for everybody who doesn't know.
#[test]
fn hdr_is_as_bright_as_it_was_meant() {
    let Some(room) = Room::new("hdr") else { return };
    let white = "color=black:s=320x180:r=30:d=2,format=yuv420p10le,geq=lum=572:cb=512:cr=512,\
        setparams=range=tv:color_primaries=bt2020:color_trc=smpte2084:colorspace=bt2020nc";
    let source = room.make("hdr.mp4", &[white], &["-c:v", "libx265", "-preset", "ultrafast", "-x265-params", "log-level=error"]);
    let info = room.probe(&source);
    assert!(info.video.as_ref().unwrap().colour.is_hdr(), "{info:?}");
    let sdr = |made: &MediaInfo, name: &str| {
        let video = made.video.as_ref().unwrap();
        let c = &video.colour;
        assert_eq!([&c.primaries, &c.transfer, &c.matrix, &c.range, &video.pix_fmt], ["bt709", "bt709", "bt709", "tv", "yuv420p"], "{name}");
        let brightness = room.frames(&made.path, (32, 18))[20][300];
        assert!(brightness > 200, "{name}: white has become {brightness}");
    };
    sdr(&room.fitted(&room.fit(&source, 1_000_000)), "fit");
    sdr(&room.converted(&source, CodecKey::H264, None).unwrap(), "H.264");
    // the newer codecs keep it, labels and all
    let kept = room.converted(&source, CodecKey::H265, None).unwrap().video.unwrap();
    assert_eq!((kept.colour, kept.pix_fmt.as_str()), (info.video.as_ref().unwrap().colour.clone(), "yuv420p10le"));
    let still = grab_frame(&room.tools, &info, 1.0).unwrap();
    assert!(still.rgba[..3].iter().all(|c| *c > 200), "{:?}", &still.rgba[..4]);
    let brightness = room.frames(&room.gif(&source, None, None, None).path, (32, 18))[20][300];
    assert!(brightness > 200, "GIF: white has become {brightness}");
}

#[test]
fn what_is_heard_is_what_arrives() {
    let Some(room) = Room::new("heard") else { return };
    // two tracks that are loud by themselves
    let (game, voice) = ("sine=440:d=3,volume=7", "sine=3000:d=3,volume=7");
    let source = room.make("tracks.mp4", &[&numbered("30", 3), game, voice], &h264("30"));
    let tones = |made: &MediaInfo| {
        assert_eq!(made.audio.len(), 1);
        let sound = room.sound(&made.path, 0);
        let loudest = sound.iter().fold(0.0_f32, |most, s| most.max(s.abs()));
        assert!(loudest <= 1.0, "it clips at {loudest}");
        (tone(&sound, 440.0) > 0.2, tone(&sound, 3000.0) > 0.2)
    };
    // small enough as it is, so the picture is copied; and once more where all is encoded
    for prefs in [FitPrefs::default(), FitPrefs { height: Some(90), ..FitPrefs::default() }] {
        for (heard, want) in [(vec![0, 1], (true, true)), (vec![0], (true, false)), (vec![1], (false, true))] {
            let made = room.fitted(&FitOptions { heard: heard.clone(), prefs, ..room.fit(&source, 5_000_000) });
            assert_eq!(tones(&made), want, "{heard:?} {prefs:?}");
            assert_eq!(room.numbers(&made.path).len(), 90);
        }
        assert!(room.fitted(&FitOptions { heard: vec![], prefs, ..room.fit(&source, 5_000_000) }).audio.is_empty());
    }
    assert_eq!(tones(&room.converted(&source, CodecKey::H264, Some(vec![0, 1])).unwrap()), (true, true));
    // not asked, it keeps every track
    assert_eq!(room.converted(&source, CodecKey::H264, None).unwrap().audio.len(), 2);
    assert_eq!(room.probe(&room.cut(&source, "part.mp4", (0.5, 2.0), true).unwrap()).audio.len(), 2);
}

/// Of a longer film only the stretch that was marked, in one go: the same frames as a cut has, and its sound.
#[test]
fn a_stretch_is_fitted_straight_from_the_source() {
    let Some(room) = Room::new("stretch") else { return };
    let beep = "aevalsrc='if(between(t,2.5,2.6),0.5*sin(2*PI*1000*t),0)':d=5";
    let source = room.make("film.mkv", &[&numbered("30", 5), beep, beep], &h264("30"));
    // from between two keyframes it is encoded, from a keyframe it is copied; one track is copied, two are mixed
    for (from, heard, limit) in [(37, vec![0], 300_000), (60, vec![0], 5_000_000), (60, vec![0, 1], 5_000_000)] {
        let made = room.fitted(&FitOptions { range: Some((f64::from(from) / 30.0, 100.0 / 30.0)), heard: heard.clone(), ..room.fit(&source, limit) });
        assert_eq!(room.numbers(&made.path), (from..100).collect::<Vec<_>>(), "{from} {heard:?}");
        assert!(made.size <= limit);
        let sound = room.sound(&made.path, 0);
        let begins = sound.iter().position(|s| s.abs() > 0.1).unwrap() as f64 / 48_000.0;
        assert!((begins - (2.5 - f64::from(from) / 30.0)).abs() < 0.005, "{from} {heard:?}: the beep comes at {begins}");
        let length = f64::from(100 - from) / 30.0;
        assert!((sound.len() as f64 / 48_000.0 - length).abs() < 0.06, "{from} {heard:?}: {} samples of sound", sound.len());
        assert!((made.duration - length).abs() < 0.06, "{from} {heard:?}: {} s", made.duration);
    }
}

/// A noisy 1080p60 clip far too big for 1.5 MB comes out just under it, as H.264 that plays everywhere; on the processor
/// (two passes) and, when there is one, on the graphics card.
#[test]
fn a_big_clip_comes_out_just_under_the_size() {
    let Some(room) = Room::new("fit") else { return };
    // noise is the worst case for an encoder, so the source is huge for its length
    let noise = "testsrc2=d=4:s=1920x1080:r=60,noise=alls=40:allf=t";
    let source = room.make("big clip.mkv", &[noise, "sine=d=4"], &["-c:v", "libx264", "-crf", "12", "-preset", "ultrafast", "-pix_fmt", "yuv420p", "-c:a", "aac"]);
    let limit = 1_500_000;
    assert!(fs::metadata(&source).unwrap().len() > limit * 3);
    assert!(matches!(plan_fit(&room.tools, &source, limit).action, FitAction::Encode(_)));

    let hw = probe_hardware(&room.tools, &list_encoders(&room.tools));
    let mut runs = vec![false];
    if hw.usable.iter().any(|e| e.starts_with("h264_")) {
        runs.push(true);
    }
    for hardware in runs {
        let prefs = FitPrefs { fast: hardware, ..FitPrefs::default() };
        let options = FitOptions { prefs, encoders: hw.usable.clone(), ..room.fit(&source, limit) };
        let mut progressed = false;
        let fitted = fit(&room.tools, &options, &Canceller::default(), |e| match e {
            FitEvent::Progress(f) => progressed |= f > 0.0,
            FitEvent::Started { encoder, attempt, encoding } => eprintln!("  attempt {attempt} with {encoder}: {}", encoding.describe()),
        });
        let made = fitted.unwrap_or_else(|e| panic!("hardware={hardware}: {e}")).info;
        let share = made.size as f64 / limit as f64;
        eprintln!("hardware={hardware}: {:.1} % of the limit", share * 100.0);
        assert!((if hardware { 0.6 } else { 0.85 }..=1.0).contains(&share), "hardware={hardware}: {share}");
        assert!(progressed);
        assert_eq!(made.video.as_ref().unwrap().codec, "h264");
        // and once it fits, asking again changes nothing
        let again = fit(&room.tools, &room.fit(&made.path, limit), &Canceller::default(), |_| {}).unwrap();
        assert!(again.unchanged && again.info.path == made.path);
        fs::remove_file(&made.path).unwrap();
    }
    assert_eq!(room.files(), ["big clip.mkv"], "temporary files left behind");
}

/// Discord plays HEVC, but Apple devices only under the right label.
#[test]
fn a_small_clip_is_only_repacked() {
    let Some(room) = Room::new("repack") else { return };
    let x265 = ["-c:v", "libx265", "-preset", "ultrafast", "-pix_fmt", "yuv420p", "-x265-params", "log-level=error", "-c:a", "aac"];
    let source = room.make("recording.mkv", &[&numbered("30", 2), "sine=d=2"], &x265);
    let made = room.fitted(&room.fit(&source, 5_000_000));
    assert_eq!(made.path, room.folder.join("recording (Discord 5 MB).mp4"));
    let video = made.video.as_ref().unwrap();
    assert_eq!((video.codec.as_str(), video.tag.as_str()), ("hevc", "hvc1"));
    assert!(room.frames(&made.path, (320, 180)) == room.frames(&source, (320, 180)), "must not re-encode");
    assert_eq!(plan_fit(&room.tools, &made.path, 5_000_000).action, FitAction::AlreadyFits);
}

#[test]
fn a_still_is_the_frame_on_screen() {
    let Some(room) = Room::new("still") else { return };
    for (name, arguments) in [("still.mp4", h264("45")), ("still.mkv", h264("45"))] {
        let source = room.make(name, &[&numbered("60000/1001", 3)], &arguments);
        let info = room.probe(&source);
        // on a frame, between two, on a keyframe, the first and the last, and past the end
        for (at, want) in [(50.0, 50), (77.5, 77), (90.0, 90), (0.0, 0), (179.0, 179), (500.0, 179)] {
            let picture = grab_frame(&room.tools, &info, at * 1001.0 / 60_000.0).unwrap();
            assert_eq!((picture.width, picture.height, picture.rgba.len()), (320, 180, 320 * 180 * 4));
            assert_eq!(number(|x| picture.rgba[(320 * 20 + x) * 4 + 1]), want, "{name} at frame {at}");
        }
    }
}

fn larger(source: &Path, scaler: Scaler, codec: CodecKey) -> UpscaleOptions {
    let (source, encoders) = (source.to_path_buf(), Vec::new());
    UpscaleOptions { source, scaler, lines: 360, codec, hardware: false, encoders, shader: None, levels: Vec::new(), destination: None }
}

#[test]
fn every_scaler_makes_the_same_picture_larger() {
    let Some(room) = Room::new("upscale") else { return };
    let source = room.make("a clip.mp4", &[&numbered("30", 1), "sine=f=440:d=1", "sine=f=880:d=1"], &h264("30"));
    let numbers = room.numbers(&source);
    // mpv's own form for these; it only passes the picture on
    let shader = room.folder.join("some folder").join("FSRCNNX.glsl");
    fs::create_dir_all(shader.parent().unwrap()).unwrap();
    fs::write(&shader, "//!HOOK LUMA\n//!BIND HOOKED\n//!DESC nothing\nvec4 hook() {\n    return HOOKED_tex(HOOKED_pos);\n}\n").unwrap();
    // a computer may lack it, but MVP.app has its own, which has to work
    let brings_vulkan = room.tools.ffmpeg.as_ref().unwrap().ancestors().nth(2).is_some_and(|contents| contents.join("Frameworks/libvulkan.1.dylib").is_file());
    for (n, scaler) in Scaler::ALL.into_iter().enumerate() {
        let codec = if n % 2 == 0 { CodecKey::H264 } else { CodecKey::H265 };
        let options = UpscaleOptions { shader: Some(shader.clone()), ..larger(&source, scaler, codec) };
        let done = upscale(&room.tools, &options, &Canceller::default(), &mut |_| {});
        if scaler == Scaler::Fsrcnnx && done.is_err() && !brings_vulkan {
            eprintln!("skipped: no Vulkan, {done:?}");
            continue;
        }
        let made = done.unwrap_or_else(|why| panic!("{scaler:?}: {why}"));
        let video = made.video.clone().unwrap();
        assert_eq!((video.width, video.height, made.audio.len()), (640, 360, 2), "{scaler:?}");
        assert_eq!(room.numbers(&made.path), numbers, "{scaler:?}");
        // as bright as it was: none of them may take one range for the other
        let (before, after) = (&room.frames(&source, (320, 180))[10], &room.frames(&made.path, (320, 180))[10]);
        assert!(apart(before, after) < 6.0, "{scaler:?} is {} off", apart(before, after));
        assert_eq!(made.path.file_stem().unwrap(), if n == 0 { "a clip - Upscaled".into() } else { format!("a clip - Upscaled ({})", n + 1) }.as_str());
    }
    // what is as large already, or lacks its shader, is left alone
    let options = larger(&source, Scaler::Point, CodecKey::H264);
    let why = |options: UpscaleOptions| upscale(&room.tools, &options, &Canceller::default(), &mut |_| {}).unwrap_err();
    assert_eq!(why(UpscaleOptions { lines: 180, ..options.clone() }), "Already 180p");
    assert_eq!(why(UpscaleOptions { scaler: Scaler::Fsrcnnx, ..options }), "FSRCNNX Shader Not Found");
    assert!(room.files().iter().all(|name| !name.contains("-temp")));
}

#[test]
fn a_gif_has_the_frames_of_the_clip_and_goes_on_for_ever() {
    let Some(room) = Room::new("gif") else { return };
    let source = room.make("a clip.mp4", &[&numbered("60", 3), "sine=d=3"], &h264("50"));
    let mut fractions = Vec::new();
    let made = gif(&room.tools, &animated(&source, None, None, None), &Canceller::default(), &mut |f| fractions.push(f)).unwrap();
    let video = made.video.clone().unwrap();
    assert_eq!((made.path.as_path(), video.codec.as_str(), video.width, video.height, video.fps, made.audio.len()), (room.folder.join("a clip.gif").as_path(), "gif", 320, 180, 20.0, 0));
    assert_eq!(room.numbers(&made.path), (0..180).step_by(3).collect::<Vec<_>>(), "every third one");
    assert!((made.duration - 3.0).abs() < 0.011 && room.delays(&made.path) == [5; 60], "{}", made.duration);
    assert!(fractions.is_sorted() && fractions.iter().all(|f| (0.0..1.0).contains(f)) && fractions.len() > 1, "{fractions:?}");
    let bytes = fs::read(&made.path).unwrap();
    assert!(bytes.starts_with(b"GIF89a") && bytes.windows(16).any(|w| w == b"NETSCAPE2.0\x03\x01\0\0\0"), "without end");
    // the colours are those of the clip
    let (before, after) = (&room.pictures(&source, (320, 180), "rgb24", 3)[90], &room.pictures(&made.path, (320, 180), "rgb24", 3)[30]);
    assert!(apart(before, after) < 6.0, "{} off", apart(before, after));

    // a part of it, slower, and nothing is written over
    let part = room.gif(&source, Some((1.0, 2.0)), None, Some(10));
    assert_eq!((part.path.file_name().unwrap().to_str(), room.delays(&part.path)), (Some("a clip (2).gif"), vec![10; 10]));
    assert_eq!(room.numbers(&part.path), (60..120).step_by(6).collect::<Vec<_>>());
    // rates that don't go into a hundredth of a second are right on the whole, and no frame is too short to be shown
    for (fps, frames) in [(15, 45), (25, 75), (30, 90)] {
        let made = room.gif(&source, None, None, Some(fps));
        let delays = room.delays(&made.path);
        assert!(delays.len() == frames && delays.iter().all(|d| *d >= 3) && delays.iter().sum::<u32>().abs_diff(300) <= 1, "{fps}: {delays:?}");
        assert_eq!(made.video.unwrap().fps, f64::from(fps));
    }
    assert!(room.files().iter().all(|name| !name.contains("-temp")), "{:?}", room.files());
}

#[test]
fn a_gif_can_be_made_of_a_single_frame_and_of_any_size() {
    let Some(room) = Room::new("gif-odd") else { return };
    let one = room.make("one.mp4", &["testsrc2=s=1280x720:r=60"], &["-frames:v", "1", "-c:v", "libx264", "-pix_fmt", "yuv420p"]);
    let made = room.gif(&one, None, None, None);
    assert_eq!((made.video.unwrap().width, room.delays(&made.path).len()), (854, 1));
    assert_eq!(estimate_gif(&room.tools, &room.probe(&one), None, GifPrefs::default(), &Canceller::default(), &mut |_| {}).unwrap(), made.size);
    // an odd number of pixels each way stays, and pixels that aren't square become so
    let odd = room.make("odd.mkv", &["testsrc=s=321x181:r=30:d=1"], &["-c:v", "libx264", "-pix_fmt", "yuv444p"]);
    let tall = room.make("tall.mkv", &["testsrc2=s=360x240:r=30:d=1,setsar=2"], &["-c:v", "libx264", "-pix_fmt", "yuv420p"]);
    for (source, size) in [(odd, (321, 181)), (tall, (720, 240))] {
        let video = room.gif(&source, None, None, None).video.unwrap();
        assert_eq!((video.width, video.height), size, "{}", source.display());
    }
    // a folder that isn't there is made
    let into = |folder: &str| GifOptions { target: room.folder.join(folder).join("one.gif"), ..animated(&one, None, None, None) };
    assert!(gif(&room.tools, &into("new/one"), &Canceller::default(), &mut |_| {}).unwrap().path.ends_with("new/one/one.gif"));
    // where nothing can be written, nobody has to wait for the first pass to hear of it
    let mut begun = false;
    let refused = gif(&room.tools, &into("one.mp4"), &Canceller::default(), &mut |_| begun = true).unwrap_err();
    assert!(!refused.is_empty() && !begun, "{refused}");
    // a GIF of a GIF
    let again = room.gif(&room.folder.join("odd.gif"), None, None, Some(10));
    assert_eq!((again.path.file_name().unwrap().to_str(), room.delays(&again.path).len()), (Some("odd (2).gif"), 10));
}

/// Those of a long clip are chosen by its keyframes, unless it has hardly any.
#[test]
fn a_long_gif_has_the_colours_of_all_of_it() {
    let Some(room) = Room::new("gif-long") else { return };
    let turns = "color=red:s=160x90:r=10:d=17[a];color=blue:s=160x90:r=10:d=17[b];[a][b]concat";
    for gop in ["10", "9999"] {
        let source = room.make(&format!("every {gop}.mp4"), &[turns], &["-c:v", "libx264", "-preset", "ultrafast", "-pix_fmt", "yuv420p", "-g", gop, "-sc_threshold", "0"]);
        let pictures = room.pictures(&room.gif(&source, None, None, None).path, (16, 9), "rgb24", 3);
        let near = |picture: &[u8], colour: [u8; 3]| picture[..3].iter().zip(colour).all(|(a, b)| a.abs_diff(b) < 12);
        assert!(pictures.len() == 340 && near(&pictures[0], [255, 0, 0]) && near(&pictures[339], [0, 0, 255]), "{gop}: {:?} {:?}", &pictures[0][..3], &pictures[339][..3]);
    }
}

#[test]
fn the_size_of_a_gif_is_known_before_it_is_made() {
    let Some(room) = Room::new("gif-size") else { return };
    // something that moves over something that stands still, with keyframes that are far apart
    let source = room.make("clip.mp4", &["testsrc2=s=640x360:r=30:d=10,noise=alls=6:allf=t"], &h264("90"));
    let info = room.probe(&source);
    for (range, height, fps, within) in [(None, None, None, 0.15), (Some((1.0, 9.0)), Some(240), Some(15), 0.15), (Some((2.0, 7.0)), None, Some(10), 0.15), (Some((3.0, 4.0)), Some(240), None, 0.03)] {
        let guess = estimate_gif(&room.tools, &info, range, GifPrefs { height, fps, ..GifPrefs::default() }, &Canceller::default(), &mut |_| {}).unwrap() as f64;
        let made = room.gif(&source, range, height, fps);
        let off = guess / made.size as f64 - 1.0;
        eprintln!("{range:?} {height:?} {fps:?}: {:.1} kB, {:+.1}%", guess / 1000.0, off * 100.0);
        assert!(off.abs() < within, "{range:?} {height:?} {fps:?}: {guess} is far from {}", made.size);
    }
    // fewer colours weigh less, and finer ones more
    let sizes = [GifQuality::Low, GifQuality::Medium, GifQuality::High].map(|quality| {
        let prefs = GifPrefs { quality, height: Some(240), fps: None };
        let guess = estimate_gif(&room.tools, &info, Some((1.0, 6.0)), prefs, &Canceller::default(), &mut |_| {}).unwrap() as f64;
        let made = gif(&room.tools, &GifOptions { prefs, ..animated(&source, Some((1.0, 6.0)), None, None) }, &Canceller::default(), &mut |_| {}).unwrap().size;
        eprintln!("{quality:?}: {:.1} kB, {:+.1}%", guess / 1000.0, (guess / made as f64 - 1.0) * 100.0);
        assert!((guess / made as f64 - 1.0).abs() < 0.15, "{quality:?}: {guess} is far from {made}");
        made
    });
    assert!(sizes[0] < sizes[1] && sizes[1] < sizes[2], "{sizes:?}");
    // more pixels than are read in one go, and half of it stands still: with many keyframes to begin at, and with hardly any
    for gop in ["60", "500"] {
        let still = "testsrc2=s=1280x720:r=60:d=12,loop=loop=360:size=1:start=0";
        let large = room.make("large.mp4", &[still], &["-t", "12", "-c:v", "libx264", "-preset", "ultrafast", "-pix_fmt", "yuv420p", "-g", gop, "-sc_threshold", "0"]);
        let guess = estimate_gif(&room.tools, &room.probe(&large), None, GifPrefs::default(), &Canceller::default(), &mut |_| {}).unwrap() as f64;
        let made = room.gif(&large, None, None, None).size as f64;
        eprintln!("a keyframe every {gop}: {:.1} kB, {:+.1}%", guess / 1000.0, (guess / made - 1.0) * 100.0);
        assert!((guess / made - 1.0).abs() < 0.15, "a keyframe every {gop}: {guess} is far from {made}");
    }
}

#[test]
fn a_gif_of_a_screen_on_which_little_happens_is_weighed_right_too() {
    let Some(room) = Room::new("gif-screen") else { return };
    // still but for a second and a half, which most of the runs miss
    let screen = "testsrc2=s=1280x720:r=60:d=1.5,tpad=start_mode=clone:start_duration=6.2:stop_mode=clone:stop_duration=4.3";
    let source = room.make("screen.mp4", &[screen], &["-c:v", "libx264", "-preset", "ultrafast", "-pix_fmt", "yuv420p", "-g", "120"]);
    let mut rough = Vec::new();
    let guess = estimate_gif(&room.tools, &room.probe(&source), None, GifPrefs::default(), &Canceller::default(), &mut |size| rough.push(size)).unwrap() as f64;
    let made = room.gif(&source, None, None, None).size as f64;
    eprintln!("{rough:?}, then {guess} of {made}: {:+.1}%", (guess / made - 1.0) * 100.0);
    assert!(rough.len() == 1 && (guess / made - 1.0).abs() < 0.15, "{rough:?}, then {guess} of {made}");
}

/// Weighs and makes a GIF of real clips, to compare the two by hand: RECODER_GIF_SAMPLES="path|from|to;path". Skipped without it.
#[test]
fn weighs_real_samples() {
    let (Some(room), Ok(samples)) = (Room::new("gif-samples"), std::env::var("RECODER_GIF_SAMPLES")) else {
        eprintln!("skipped: set RECODER_GIF_SAMPLES to clips");
        return;
    };
    for sample in samples.split(';') {
        let mut parts = sample.split('|');
        let source = PathBuf::from(parts.next().unwrap());
        let range = parts.next().zip(parts.next()).map(|(from, to)| (from.parse().unwrap(), to.parse().unwrap()));
        for quality in [GifQuality::Low, GifQuality::Medium, GifQuality::High] {
            let (info, prefs, began) = (room.probe(&source), GifPrefs { quality, ..GifPrefs::default() }, Instant::now());
            let guess = estimate_gif(&room.tools, &info, range, prefs, &Canceller::default(), &mut |_| {}).unwrap();
            let (guessed, began) = (began.elapsed(), Instant::now());
            let options = GifOptions { prefs, target: room.folder.join("sample.gif"), ..animated(&source, range, None, None) };
            let made = gif(&room.tools, &options, &Canceller::default(), &mut |_| {}).unwrap();
            eprintln!("{} {range:?} {quality:?}: {:.1} MB guessed in {guessed:.1?}, {:.1} MB made in {:.1?}, {:+.1}%", source.file_name().unwrap().to_string_lossy(), guess as f64 / 1e6, made.size as f64 / 1e6, began.elapsed(), (guess as f64 / made.size as f64 - 1.0) * 100.0);
        }
    }
}

/// Blur isn't part of the player: where it isn't installed there is nothing to try.
fn engine() -> Option<BlurEngine> {
    let engine = BlurEngine::find();
    if engine.is_none() {
        eprintln!("skipped: Blur isn't installed");
    }
    engine
}

fn blurry(source: &Path, config: BlurConfig) -> BlurOptions {
    BlurOptions { source: source.to_path_buf(), config, destination: None, encoders: Vec::new(), levels: Vec::new() }
}

#[test]
fn a_clip_is_blurred_with_its_sound() {
    let (Some(room), Some(engine)) = (Room::new("blur"), engine()) else { return };
    let source = room.make("Schnée 'n' ice.mp4", &["testsrc2=s=320x180:r=60:d=2", "sine=f=440:d=2", "sine=f=880:d=2"], &h264("60"));
    let config = BlurConfig { interpolated_fps: "5x".into(), quality: 20, ..BlurConfig::default() };
    let (mut fractions, mut pictures, cancel) = (Vec::new(), Vec::new(), Canceller::default());
    let made = blur(&room.tools, &engine, &blurry(&source, config.clone()), &cancel, &mut |event| match event {
        BlurEvent::Progress(done) => fractions.push(done),
        BlurEvent::Picture(picture) => pictures.push(picture),
    });
    let made = made.unwrap();
    let video = made.video.clone().unwrap();
    assert_eq!((video.codec.as_str(), video.width, video.height, video.fps.round(), made.audio.len()), ("h264", 320, 180, 60.0, 2));
    assert!((made.duration - 2.0).abs() < 0.1, "{}", made.duration);
    assert_eq!(made.path.file_name().unwrap(), "Schnée 'n' ice - blur.mp4");
    assert!(fractions.is_sorted() && fractions.iter().all(|f| (0.0..1.0).contains(f)));
    assert!(!pictures.is_empty() && pictures.iter().all(|p| (p.width, p.height, p.rgba.len()) == (320, 180, 320 * 180 * 4)), "{} pictures", pictures.len());
    let sharp = room.frames(&source, (320, 180));
    let soft = room.frames(&made.path, (320, 180));
    assert!(apart(&sharp[60], &soft[60]) > 0.5, "nothing was blurred");

    // half as fast, at 30 frames a second, in another container
    let slow = BlurConfig { timescale: true, output_timescale: 0.5, output_fps: 30, detailed_names: true, advanced: true, container: "mkv".into(), preview: false, ..config.clone() };
    let slowed = blur(&room.tools, &engine, &blurry(&source, slow), &cancel, &mut |_| {}).unwrap();
    assert!((slowed.duration - 4.0).abs() < 0.2, "{}", slowed.duration);
    assert_eq!((slowed.video.unwrap().fps.round(), slowed.path.file_name().unwrap().to_str()), (30.0, Some("Schnée 'n' ice - blur ~ 30fps (5x, 1).mkv")));

    // one picture of it, at the size asked for
    let look = |at| blurred_frame(&room.tools, &engine, &config, &source, at, 90, &cancel).unwrap();
    let (early, late) = (look(0.5), look(99.0));
    assert_eq!((early.width, early.height, early.rgba.len()), (160, 90, 160 * 90 * 4));
    assert!(early != late);

    // what it can't do it says, and leaves nothing behind
    let wrong = |config: BlurConfig| blur(&room.tools, &engine, &blurry(&source, config), &cancel, &mut |_| {}).unwrap_err();
    assert_eq!(wrong(BlurConfig { interpolated_fps: "fast".into(), ..config.clone() }), "Interpolated FPS Isn't A Number");
    let nonsense = BlurConfig { advanced: true, manual_svp: true, super_string: "?".into(), smooth_string: "{}".into(), ..config.clone() };
    eprintln!("a wrong manual string: {}", wrong(nonsense));
    let nonsense = BlurConfig { advanced: true, custom_ffmpeg: "-c:v no_such_encoder".into(), ..config };
    assert_eq!(wrong(nonsense), "This FFmpeg Lacks The Encoder");
    assert_eq!(room.files().len(), 3, "{:?}", room.files());
}

#[test]
fn a_frame_shows_what_the_settings_will_make_of_it() {
    let (Some(room), Some(engine)) = (Room::new("blur-look"), engine()) else { return };
    let cards = engine.rife_cards();
    assert!(cards.iter().all(|(number, name)| *number >= 0 && !name.is_empty()), "{cards:?}");
    let source = room.make("clip.mp4", &["testsrc2=s=640x360:r=60:d=2"], &h264("60"));
    // both ways to make frames in between; RIFE only where a card for it was found
    for method in ["svp", "rife"].into_iter().take(1 + usize::from(!cards.is_empty())) {
        let config = BlurConfig { interpolated_fps: "2x".into(), method: method.into(), ..BlurConfig::default() };
        let look = recoder::blurred_frame(&room.tools, &engine, &config, &source, 1.0, 180, &Canceller::default()).unwrap();
        assert_eq!((look.width, look.height, look.rgba.len()), (320, 180, 320 * 180 * 4), "{method}");
        assert!(look.rgba.chunks(4).any(|p| p[0] > 200) && look.rgba.chunks(4).any(|p| p[2] < 50), "{method}: a picture");
    }
    assert_eq!(room.files(), ["clip.mp4"]);
}

/// A copy that was cut without re-encoding begins at a keyframe, and hides what comes before the cut.
#[test]
fn a_blur_leaves_out_what_the_clip_hides() {
    let (Some(room), Some(engine)) = (Room::new("blur-hidden"), engine()) else { return };
    let whole = room.make("whole.mp4", &[&numbered("30", 4), "sine=d=4"], &h264("30"));
    let clip = room.folder.join("clip.mp4");
    let cut = room.ffmpeg().args(["-ss", "1.5", "-i"]).arg(&whole).args(["-c", "copy"]).arg(&clip).output().unwrap();
    assert!(cut.status.success(), "{}", String::from_utf8_lossy(&cut.stderr));
    assert_eq!(room.numbers(&clip), (45..120).collect::<Vec<_>>());

    let plain = BlurConfig { blur: false, interpolate: false, deduplicate: false, filters: false, ..BlurConfig::default() };
    let look = blurred_frame(&room.tools, &engine, &plain, &clip, 0.51, 180, &Canceller::default()).unwrap();
    assert_eq!(number(|x| look.rgba[(320 * 20 + x) * 4]), 60);
    let made = blur(&room.tools, &engine, &blurry(&clip, plain.clone()), &Canceller::default(), &mut |_| {}).unwrap();
    assert_eq!(room.numbers(&made.path), (45..120).collect::<Vec<_>>());

    // half as fast, everything lasts twice as long, what is hidden too
    let slow = BlurConfig { timescale: true, output_timescale: 0.5, ..plain };
    let made = blur(&room.tools, &engine, &blurry(&clip, slow), &Canceller::default(), &mut |_| {}).unwrap();
    assert_eq!(room.numbers(&made.path), (45..120).collect::<Vec<_>>());
}

#[test]
fn a_blur_stops_at_once() {
    let (Some(room), Some(engine)) = (Room::new("blur-stop"), engine()) else { return };
    let source = room.make("clip.mp4", &["testsrc2=s=1280x720:r=60:d=30"], &h264("60"));
    let cancel = Canceller::default();
    let stop = cancel.clone();
    let mut since = None;
    let result = blur(&room.tools, &engine, &blurry(&source, BlurConfig::default()), &cancel, &mut |event| {
        if matches!(event, BlurEvent::Progress(done) if done > 0.0) && since.is_none() {
            since = Some(Instant::now());
            stop.cancel();
        }
    });
    assert_eq!(result.unwrap_err(), "Cancelled");
    assert!(since.unwrap().elapsed() < Duration::from_secs(3), "{:?}", since.unwrap().elapsed());
    assert_eq!(room.files(), ["clip.mp4"]);
}

#[test]
fn stopping_takes_a_moment_and_leaves_nothing_behind() {
    let Some(room) = Room::new("stop") else { return };
    let noise = "testsrc2=d=6:s=1920x1080:r=60,noise=alls=40:allf=t";
    let source = room.make("clip.mp4", &[noise, "sine=d=6"], &["-c:v", "libx264", "-preset", "ultrafast", "-crf", "18", "-pix_fmt", "yuv420p", "-g", "300", "-c:a", "aac"]);
    let before = fs::metadata(&source).unwrap().len();
    let target = room.folder.join("part.mp4");
    let part = CutOptions { source: source.clone(), target, start: 0.5, end: 5.5, overwrite: true, exact: true, audio_only: false, keyframes: None, levels: Vec::new() };
    type Job<'a> = (&'a str, Box<dyn Fn(&Canceller, &mut dyn FnMut()) -> String + 'a>);
    let jobs: [Job; 4] = [
        ("GIF", Box::new(|cancel, stop| gif(&room.tools, &animated(&source, None, None, None), cancel, &mut |f| if f > 0.3 { stop() }).unwrap_err())),
        ("cut", Box::new(|cancel, stop| cut(&room.tools, &part, cancel, |f| if f > 0.12 { stop() }).unwrap_err())),
        ("fit", Box::new(|cancel, stop| fit(&room.tools, &room.fit(&source, 3_000_000), cancel, |e| if matches!(e, FitEvent::Progress(f) if f > 0.3) { stop() }).unwrap_err())),
        ("re-encode", Box::new(|cancel, stop| {
            let summary = convert(&room.tools, &recode(&source, CodecKey::H265, None), cancel, |e| if matches!(e, Event::Progress { fraction, .. } if fraction > 0.0) { stop() });
            assert_eq!((summary.succeeded, summary.failed), (0, 0));
            if summary.cancelled { "Cancelled".into() } else { "went on".into() }
        })),
    ];
    for (name, job) in jobs {
        let (cancel, mut stopped) = (Canceller::default(), None);
        let why = job(&cancel, &mut || {
            // in the middle of an encode, for the fit its second one
            if stopped.is_none() {
                assert!(room.files().len() > 1, "{name} has nothing on the way yet");
                stopped = Some(Instant::now());
                cancel.cancel();
            }
        });
        assert_eq!(why, "Cancelled", "{name}");
        // a tenth of a second, unless other programs want every core; finishing would take longest of all
        assert!(stopped.unwrap().elapsed() < Duration::from_secs(8), "{name} went on for {:?}", stopped.unwrap().elapsed());
        assert_eq!(room.files(), ["clip.mp4"], "{name}");
        // and before it has begun
        assert_eq!(job(&cancel, &mut || {}), "Cancelled", "{name}");
    }
    assert_eq!(fs::metadata(&source).unwrap().len(), before);
}

/// While it is estimated, Windows refuses to rename or delete the clip.
#[test]
fn an_estimate_lets_go_of_the_clip_when_nobody_wants_it_any_more() {
    let Some(room) = Room::new("estimate") else { return };
    let source = room.make("clip.mp4", &["testsrc2=d=6:s=1920x1080:r=60,noise=alls=40:allf=t"], &["-c:v", "libx264", "-preset", "ultrafast"]);
    let cancel = Canceller::default();
    let began = Instant::now();
    let stopping = std::thread::spawn({
        let cancel = cancel.clone();
        move || {
            std::thread::sleep(Duration::from_millis(700));
            cancel.cancel();
            Instant::now()
        }
    });
    assert_eq!(recoder::estimate_size(&room.tools, &source, CodecKey::H265, 100, "libx265", &cancel).unwrap_err(), "Cancelled");
    assert_eq!(estimate_gif(&room.tools, &room.probe(&source), None, GifPrefs::default(), &cancel, &mut |_| {}).unwrap_err(), "Cancelled", "it doesn't even begin");
    assert!(stopping.join().unwrap().elapsed() < Duration::from_secs(8), "went on until {:?}", began.elapsed());
    fs::rename(&source, room.folder.join("other name.mp4")).unwrap();
}

/// The index of a recording that broke off, or was only half downloaded, promises more than there is.
#[test]
fn a_file_that_breaks_off_is_never_passed_off_as_whole() {
    for name in ["broken.mp4", "broken.mkv"] {
        let Some(room) = Room::new("broken") else { return };
        let mut arguments = h264("30");
        arguments.extend(if name.ends_with("mp4") { &["-movflags", "+faststart"][..] } else { &[] });
        let source = room.make(name, &[&numbered("30", 10), "sine=d=10"], &arguments);
        let bytes = fs::read(&source).unwrap();
        fs::write(&source, &bytes[..bytes.len() * 6 / 10]).unwrap();
        assert!((room.probe(&source).duration - 10.0).abs() < 0.1, "{name} still promises ten seconds");

        assert_eq!(room.converted(&source, CodecKey::H264, None).unwrap_err(), DAMAGED, "{name}");
        // copied, and encoded
        for height in [None, Some(90)] {
            let options = FitOptions { prefs: FitPrefs { height, ..FitPrefs::default() }, ..room.fit(&source, 5_000_000) };
            assert_eq!(fit(&room.tools, &options, &Canceller::default(), |_| {}).unwrap_err(), DAMAGED, "{name} {height:?}");
        }
        for (exact, range) in [(true, (3.5, 9.5)), (false, (3.5, 9.5)), (true, (8.0, 9.5)), (false, (8.0, 9.5))] {
            assert_eq!(room.cut(&source, "part.mp4", range, exact).unwrap_err(), DAMAGED, "{name} {range:?} {exact}");
        }
        assert_eq!(room.files(), [name]);
        // the part that is there can still be saved
        let part = room.cut(&source, "part.mp4", (1.5, 4.0), true).unwrap();
        assert_eq!(room.numbers(&part), (45..120).collect::<Vec<_>>(), "{name}");
    }
}

#[test]
fn a_file_that_cannot_be_read_says_why() {
    let Some(room) = Room::new("unreadable") else { return };
    let clip = room.make("clip.mp4", &[&numbered("30", 1)], &h264("30"));
    let text = room.folder.join("text.mp4");
    fs::write(&text, "not a clip").unwrap();
    let why = |path: &Path| probe(&room.tools, path).unwrap_err();
    assert_eq!(why(&text), DAMAGED);
    assert_eq!(why(&room.folder.join("gone.mp4")), "File Not Found");
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // a recorder that lets nobody else in
        let recorder = fs::OpenOptions::new().read(true).write(true).share_mode(0).open(&clip).unwrap();
        assert_eq!(why(&clip), "File In Use");
        assert_eq!(room.cut(&clip, "part.mp4", (0.2, 0.8), true).unwrap_err(), "File In Use");
        drop(recorder);
    }
    assert!(probe(&room.tools, &clip).is_ok());
}

/// A recorder that crashes leaves a Matroska file without its length and without an index.
#[test]
fn a_recording_that_was_never_finished_is_as_good_as_any() {
    let Some(room) = Room::new("unfinished") else { return };
    let whole = room.make("whole.mkv", &[&numbered("30", 5), "sine=d=5"], &h264("30"));
    // into a pipe, where nothing can be filled in at the end
    let live = room.ffmpeg().arg("-i").arg(&whole).args(["-c", "copy", "-copyts", "-f", "matroska", "-"]).output().unwrap();
    let source = room.folder.join("recording.mkv");
    fs::write(&source, live.stdout).unwrap();
    assert!((room.probe(&source).duration - 5.0).abs() < 0.05);
    let part = room.cut(&source, "part.mp4", (37.0 / 30.0, 100.0 / 30.0), true).unwrap();
    assert_eq!(room.numbers(&part), (37..100).collect::<Vec<_>>());
    assert_eq!(room.numbers(&room.fitted(&room.fit(&source, 300_000)).path), (0..150).collect::<Vec<_>>());
}

#[test]
fn any_name_and_any_folder_will_do() {
    let Some(room) = Room::new("names") else { return };
    let made = room.make("plain.mp4", &[&numbered("30", 3), "sine=d=3"], &h264("30"));
    // longer than Windows used to allow, with everything in it that means something to ffmpeg or a shell
    let folder = (0..5).fold(room.folder.clone(), |folder, n| folder.join(format!("{n} {}", "long folder name ".repeat(3).trim_end())));
    fs::create_dir_all(&folder).unwrap();
    let source = folder.join("50% off – Ünïcode 🎮 & 'quotes' #1;[x]=%d,100%.mp4");
    assert!(source.as_os_str().len() > 260);
    fs::rename(made, &source).unwrap();
    let name = source.file_stem().unwrap().to_string_lossy().into_owned();
    let options = CutOptions { source: source.clone(), target: folder.join(format!("{name} 2.mp4")), start: 0.5, end: 2.0, overwrite: false, exact: true, audio_only: false, keyframes: None, levels: Vec::new() };
    let part = cut(&room.tools, &options, &Canceller::default(), |_| {}).unwrap();
    assert_eq!(room.numbers(&part), (15..60).collect::<Vec<_>>());
    let small = FitOptions { prefs: FitPrefs { height: Some(90), ..FitPrefs::default() }, ..room.fit(&source, 5_000_000) };
    assert_eq!(room.numbers(&room.fitted(&small).path).len(), 90);
    assert_eq!(room.numbers(&room.converted(&source, CodecKey::H264, None).unwrap().path).len(), 90);
    assert_eq!(room.numbers(&room.gif(&source, None, None, None).path).len(), 60);
    assert!(grab_frame(&room.tools, &room.probe(&source), 1.0).is_ok());
    let left = fs::read_dir(&folder).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().starts_with('.')).count();
    assert_eq!(left, 0, "work files left behind");
}

/// Fits a real clip, for tuning by hand: RECODER_FIT_SAMPLE=path [RECODER_FIT_MB=10]. Skipped without it.
#[test]
fn fits_a_real_sample() {
    let (Some(tools), Some(sample)) = (tools(), std::env::var_os("RECODER_FIT_SAMPLE")) else {
        eprintln!("skipped: set RECODER_FIT_SAMPLE to a clip");
        return;
    };
    let mb: u64 = std::env::var("RECODER_FIT_MB").ok().and_then(|m| m.parse().ok()).unwrap_or(10);
    let source = PathBuf::from(sample);
    let plan = plan_fit(&tools, &source, mb * 1_000_000);
    eprintln!("plan: {plan:?}");
    let encoders = probe_hardware(&tools, &list_encoders(&tools)).usable;
    let options = FitOptions { source, target_bytes: mb * 1_000_000, heard: vec![0], encoders, ..FitOptions::default() };
    let started = Instant::now();
    let fitted = fit(&tools, &options, &Canceller::default(), |e| {
        if let FitEvent::Started { encoder, attempt, encoding } = e {
            eprintln!("attempt {attempt} with {encoder}: {}", encoding.describe());
        }
    })
    .unwrap();
    eprintln!("{} -> {} bytes in {:.0?}", fitted.info.path.display(), fitted.info.size, started.elapsed());
    assert!(fitted.info.size <= mb * 1_000_000);
}

/// Two tones on tracks of their own, as recorders keep the game and the microphone.
fn two_tones(room: &Room, name: &str, rate: &str, seconds: u32) -> PathBuf {
    let tone = |hertz: u32| format!("sine=frequency={hertz}:sample_rate=48000:duration={seconds}");
    room.make(name, &[&numbered(rate, seconds), &tone(440), &tone(1000)], &[&h264("30")[..], &["-c:a", "aac", "-b:a", "128k", "-ac", "2"]].concat())
}

#[test]
fn parts_follow_each_other_to_the_frame() {
    let Some(room) = Room::new("merge") else { return };
    let first = two_tones(&room, "first.mp4", "30", 3);
    let tall = room.make("tall.mp4", &["testsrc2=s=180x320:r=15:d=2"], &h264("30"));
    let last = room.make("last.mkv", &[&numbered("30", 4), "sine=frequency=2000:sample_rate=44100:duration=4"], &[&h264("30")[..], &["-c:a", "libopus"]].concat());
    let part = |source: &Path, range, heard: &[usize]| Part { source: source.to_path_buf(), range, heard: heard.to_vec(), levels: vec![] };
    let parts = vec![part(&first, Some((1.5, 2.5)), &[0, 1]), part(&tall, None, &[]), part(&last, Some((0.5, 1.5)), &[0]), part(&first, None, &[1])];
    let options = MergeOptions { parts, apart: false, target: room.folder.join("all.mp4"), hardware: false, encoders: vec![] };
    let mut told = Vec::new();
    let made = merge(&room.tools, &options, &Canceller::default(), &mut |share| told.push(share)).unwrap();
    assert!((made.duration - 7.0).abs() < 0.06, "{}", made.duration);
    let video = made.video.as_ref().unwrap();
    assert_eq!((video.width, video.height, video.fps, made.audio.len()), (320, 180, 30.0, 1));
    assert!(told.windows(2).all(|w| w[0] <= w[1]) && told.last().is_some_and(|share| *share > 0.9), "{told:?}");

    let numbers = room.numbers(&made.path);
    assert_eq!(numbers.len(), 210);
    assert_eq!(numbers[..30], (45..75).collect::<Vec<_>>());
    assert_eq!(numbers[90..120], (15..45).collect::<Vec<_>>());
    assert_eq!(numbers[120..], (0..90).collect::<Vec<_>>());
    // one that stands upright has black beside it
    let upright = &room.frames(&made.path, (320, 180))[60];
    assert!(upright[320 * 90 + 20] < 24 && upright[320 * 90 + 300] < 24 && upright[320 * 90 + 140..320 * 90 + 180].iter().any(|p| *p > 60));

    let sound = room.sound(&made.path, 0);
    let at = |from: f32, hertz: f32| tone(&sound[(from * 48_000.0) as usize..((from + 0.8) * 48_000.0) as usize], hertz);
    assert!(at(0.1, 440.0) > 0.05 && at(0.1, 1000.0) > 0.05 && at(0.1, 2000.0) < 0.01);
    assert!([440.0, 1000.0, 2000.0].iter().all(|hertz| at(1.6, *hertz) < 0.01));
    assert!(at(3.1, 2000.0) > 0.05 && at(3.1, 440.0) < 0.01);
    assert!(at(4.6, 1000.0) > 0.05 && at(4.6, 440.0) < 0.01);

    let why = |parts: Vec<Part>| merge(&room.tools, &MergeOptions { parts, ..options.clone() }, &Canceller::default(), &mut |_| {}).unwrap_err();
    assert_eq!(why(vec![part(&first, None, &[0])]), "Nothing To Merge");
    assert_eq!(why(vec![part(&first, None, &[0]); 25]), "24 clips at most");
    let stopped = Canceller::default();
    stopped.cancel();
    assert_eq!(merge(&room.tools, &options, &stopped, &mut |_| {}).unwrap_err(), "Cancelled");
    assert_eq!(room.files(), ["all.mp4", "first.mp4", "last.mkv", "tall.mp4"]);
}

#[test]
fn an_upright_piece_is_cut_where_it_was_put() {
    let Some(room) = Room::new("vertical") else { return };
    // red on the left, green in the middle, blue on the right
    let flag = "color=red:s=214x360:r=30:d=2[r];color=lime:s=212x360:r=30:d=2[g];color=blue:s=214x360:r=30:d=2[b];[r][g][b]hstack=3";
    let source = room.make("flag.mp4", &[flag, "sine=frequency=440:sample_rate=48000:duration=2"], &[&h264("30")[..], &["-c:a", "aac"]].concat());
    let colour = |at: f64| {
        let part = Part { source: source.clone(), range: Some((0.5, 1.5)), heard: vec![0], levels: vec![] };
        let options = VerticalOptions { part, apart: true, at, target: room.folder.join("up.mp4"), hardware: false, encoders: vec![] };
        let made = vertical(&room.tools, &options, &Canceller::default(), &mut |_| {}).unwrap();
        let video = made.video.as_ref().unwrap();
        assert_eq!((video.width, video.height, video.fps, made.audio.len()), (1080, 1920, 30.0, 1));
        assert!((made.duration - 1.0).abs() < 0.06, "{}", made.duration);
        let picture = room.pictures(&made.path, (9, 16), "rgb24", 3).swap_remove(10);
        let middle = &picture[(9 * 8 + 4) * 3..][..3];
        (0..3).max_by_key(|i| middle[*i]).unwrap()
    };
    assert_eq!([colour(0.0), colour(0.5), colour(1.0)], [0, 1, 2]);
    let tall = room.make("tall.mp4", &["testsrc2=s=180x320:r=15:d=1"], &h264("30"));
    let options = VerticalOptions { part: Part { source: tall, ..Part::default() }, apart: true, at: 0.5, target: room.folder.join("up.mp4"), hardware: false, encoders: vec![] };
    assert_eq!(vertical(&room.tools, &options, &Canceller::default(), &mut |_| {}).unwrap_err(), "Already Vertical");
}

/// Moving pictures with their numbers, and tracks of these names and sounds.
fn recording(room: &Room, name: &str, seconds: u32, tracks: &[(&str, &str)]) -> PathBuf {
    let picture = numbered("30", seconds);
    let inputs: Vec<&str> = [picture.as_str()].into_iter().chain(tracks.iter().map(|(_, sound)| *sound)).collect();
    let names: Vec<String> = tracks.iter().enumerate().flat_map(|(i, (name, _))| [format!("-metadata:s:a:{i}"), format!("title={name}")]).collect();
    room.make(name, &inputs, &h264("30").into_iter().chain(["-b:a", "128k"]).chain(names.iter().map(String::as_str)).collect::<Vec<_>>())
}

const GAME: &str = "sine=440:d=4:r=48000,volume=4";
const MIC: &str = "sine=1000:d=4:r=48000,volume=4";

/// Which of the two tones is heard in so much of a track, from here to there in seconds.
fn tones(sound: &[f32], from: f32, to: f32) -> [bool; 2] {
    let some = &sound[(from * 48_000.0) as usize..(to * 48_000.0) as usize];
    [440.0, 1000.0].map(|hertz| {
        let loud = tone(some, hertz);
        assert!(!(0.004..0.1).contains(&loud), "{hertz} at {from}..{to} is neither there nor gone: {loud}");
        loud > 0.1
    })
}

fn titles(info: &MediaInfo) -> Vec<&str> {
    info.audio.iter().map(|track| track.title.as_str()).collect()
}

/// What tracks of these names are called in an mp4: ffmpeg 6 writes them there but doesn't read them.
fn in_mp4<'a>(room: &Room, names: [&'a str; 2]) -> [&'a str; 2] {
    let trial = room.make("trial.mp4", &["sine=d=0.1"], &["-c:a", "aac", "-metadata:s:a:0", "title=Game"]);
    if titles(&room.probe(&trial)) == ["Game"] { names } else { ["", ""] }
}

const BOTH: [bool; 2] = [true, true];
const ONLY_GAME: [bool; 2] = [true, false];
const ONLY_MIC: [bool; 2] = [false, true];
const NEITHER: [bool; 2] = [false, false];

/// The same clip with this track of it beginning so much later.
fn late(room: &Room, source: &Path, name: &str, track: usize, by: &str) -> PathBuf {
    let target = room.folder.join(name);
    let mut ffmpeg = room.ffmpeg();
    ffmpeg.arg("-i").arg(source).args(["-itsoffset", by, "-i"]).arg(source).args(["-map", "0:v"]);
    for i in 0..2 {
        ffmpeg.args(["-map", &format!("{}:a:{i}", usize::from(i == track))]);
    }
    let names = ["-metadata:s:a:0", "title=Game", "-metadata:s:a:1", "title=Mic", "-t", "4", "-c", "copy"];
    assert!(ffmpeg.args(names).arg(&target).status().unwrap().success());
    target
}

#[test]
fn merged_recordings_keep_their_tracks_apart() {
    let Some(room) = Room::new("apart") else { return };
    let names = in_mp4(&room, ["Game", "Mic"]);
    let both = recording(&room, "both.mp4", 4, &[("Game", GAME), ("Mic", MIC)]);
    let one = recording(&room, "one.mkv", 2, &[("Game", "sine=440:d=2:r=44100,volume=4")]);
    // the microphone comes 1.5 seconds late
    let late = late(&room, &both, "late.mp4", 1, "1.5");
    // the last one's microphone is over long before the picture
    let short = recording(&room, "short.mp4", 2, &[("Game", "sine=440:d=2:r=48000,volume=4"), ("Mic", "sine=1000:d=0.5:r=48000,volume=4")]);
    let part = |source: &Path, range, heard: &[usize]| Part { source: source.to_path_buf(), range, heard: heard.to_vec(), levels: vec![] };
    // what isn't heard stays as well
    let parts = vec![part(&both, Some((0.5, 1.5)), &[0]), part(&one, None, &[0]), part(&late, None, &[0, 1]), part(&late, Some((0.2, 1.2)), &[0, 1]), part(&short, None, &[1])];
    let options = MergeOptions { parts, apart: true, target: room.folder.join("all.mp4"), hardware: false, encoders: vec![] };
    let made = merge(&room.tools, &options, &Canceller::default(), &mut |_| {}).unwrap();
    assert_eq!(titles(&made), names);
    let numbers = room.numbers(&made.path);
    assert_eq!(numbers, (15..45).chain(0..60).chain(0..120).chain(6..36).chain(0..60).collect::<Vec<_>>());
    let (game, mic) = (room.sound(&made.path, 0), room.sound(&made.path, 1));
    for sound in [&game, &mic] {
        // the last packet of AAC is as long as every other one
        assert!((480_000..480_000 + 1024).contains(&sound.len()), "{} samples", sound.len());
    }
    // up to a fiftieth of a second at every seam: 1, 3, 7 and 8 seconds in
    for (from, to, its_game, its_mic) in [
        (0.02, 0.98, ONLY_GAME, ONLY_MIC),
        (1.02, 2.98, ONLY_GAME, NEITHER),
        (3.02, 4.48, ONLY_GAME, NEITHER),
        (4.52, 6.98, ONLY_GAME, ONLY_MIC),
        (7.02, 7.98, ONLY_GAME, NEITHER),
        (8.02, 8.48, ONLY_GAME, ONLY_MIC),
        (8.52, 9.98, ONLY_GAME, NEITHER),
    ] {
        assert_eq!((tones(&game, from, to), tones(&mic, from, to)), (its_game, its_mic), "{from}..{to}");
    }

    // one track with what is heard, if that is wanted
    let mixed = merge(&room.tools, &MergeOptions { apart: false, ..options.clone() }, &Canceller::default(), &mut |_| {}).unwrap();
    let sound = room.sound(&mixed.path, 0);
    assert_eq!(titles(&mixed), [""]);
    assert_eq!([tones(&sound, 0.1, 0.9), tones(&sound, 4.6, 6.9), tones(&sound, 8.1, 8.4), tones(&sound, 8.6, 9.9)], [ONLY_GAME, BOTH, ONLY_MIC, NEITHER]);
    // and none where nothing is
    let parts = options.parts.iter().map(|part| Part { heard: vec![], ..part.clone() }).collect();
    assert!(merge(&room.tools, &MergeOptions { parts, ..options }, &Canceller::default(), &mut |_| {}).unwrap().audio.is_empty());
}

#[test]
fn names_levels_and_flags_go_along_when_clips_are_merged() {
    let Some(room) = Room::new("lined-up") else { return };
    let names = in_mp4(&room, ["Game", "Mic"]);
    let first = recording(&room, "first.mkv", 4, &[("Game", GAME), ("Mic", MIC)]);
    let other = recording(&room, "other.mkv", 4, &[("Mic", MIC), ("Game", GAME)]);
    let part = |source: &Path, levels: &[f32]| Part { source: source.to_path_buf(), range: Some((1.0, 2.0)), heard: vec![0, 1], levels: levels.to_vec() };
    let all = |parts: Vec<Part>| {
        let options = MergeOptions { parts, apart: true, target: room.folder.join("all.mp4"), hardware: false, encoders: vec![] };
        merge(&room.tools, &options, &Canceller::default(), &mut |_| {}).unwrap()
    };
    // the names are the same, the order isn't
    let made = all(vec![part(&first, &[1.0, 0.5]), part(&other, &[0.0, 1.0])]);
    assert_eq!((titles(&made), made.audio.iter().map(|track| track.default).collect::<Vec<_>>()), (names.to_vec(), vec![true, false]));
    let (game, mic) = (room.sound(&made.path, 0), room.sound(&made.path, 1));
    assert_eq!((tones(&game, 0.02, 1.98), tones(&mic, 0.02, 0.98), tones(&mic, 1.02, 1.98)), (ONLY_GAME, ONLY_MIC, NEITHER));
    let loud = |sound: &[f32], hertz| tone(&sound[9_600..38_400], hertz);
    assert!((loud(&mic, 1000.0) / loud(&game, 440.0) - 0.5).abs() < 0.05, "{} {}", loud(&mic, 1000.0), loud(&game, 440.0));

    // other names: by their places then
    let named = recording(&room, "named.mkv", 4, &[("Voice", MIC), ("Desktop", GAME)]);
    let made = all(vec![part(&first, &[]), part(&named, &[])]);
    assert_eq!((titles(&made), tones(&room.sound(&made.path, 0), 1.02, 1.98)), (names.to_vec(), ONLY_MIC));
}

/// Recorders make clips with a track for everyone who has spoken, and a command for ffmpeg can only be so long.
#[test]
fn many_clips_with_many_tracks_become_one() {
    let Some(room) = Room::new("many") else { return };
    let picture = "testsrc2=s=64x36:r=30:d=1";
    let tone = |i: usize| format!("sine={}:d=1:r=48000,volume=4", 300 + 100 * i);
    let sounds: Vec<String> = (0..8).map(tone).collect();
    let inputs: Vec<&str> = [picture].into_iter().chain(sounds.iter().map(String::as_str)).collect();
    let source = room.make("a clip with everyone on a track of their own.mp4", &inputs, &h264("30"));
    let parts = vec![Part { source, range: Some((0.2, 0.4)), heard: vec![0], levels: vec![] }; 24];
    let options = MergeOptions { parts, apart: true, target: room.folder.join("all.mp4"), hardware: false, encoders: vec![] };
    let made = merge(&room.tools, &options, &Canceller::default(), &mut |_| {}).unwrap();
    assert_eq!((made.audio.len(), (made.duration * 10.0).round()), (8, 48.0));
    for i in [0, 3, 7] {
        let sound = room.sound(&made.path, i);
        let [own, next] = [i, i ^ 1].map(|n| self::tone(&sound[4_800..220_800], 300.0 + 100.0 * n as f32));
        assert!(own > 0.1 && next < 0.01, "{i}: {own} {next}");
    }
}

#[test]
fn an_upright_recording_keeps_its_tracks_apart() {
    let Some(room) = Room::new("upright-tracks") else { return };
    let names = in_mp4(&room, ["Game", "Mic"]);
    // each beeps by itself: 2.5 and 3 seconds in
    let beep = |hertz: u32, at: f32| format!("aevalsrc='if(between(t,{at},{at}+0.2),0.5*sin(2*PI*{hertz}*t),0)':d=4:s=48000");
    let both = recording(&room, "both.mp4", 4, &[("Game", &beep(440, 2.5)), ("Mic", &beep(1000, 3.0))]);
    let mkv = recording(&room, "both.mkv", 4, &[("Game", &beep(440, 2.5)), ("Mic", &beep(1000, 3.0))]);
    let late = late(&room, &both, "late.mp4", 1, "0.5");
    let crop = |source: &Path, range, heard: &[usize], levels: &[f32]| {
        let part = Part { source: source.to_path_buf(), range, heard: heard.to_vec(), levels: levels.to_vec() };
        let options = VerticalOptions { part, apart: true, at: 0.5, target: room.folder.join("up.mp4"), hardware: false, encoders: vec![] };
        vertical(&room.tools, &options, &Canceller::default(), &mut |_| {}).unwrap()
    };
    // what a track is made of, packet by packet
    let packets = |file: &Path, track: usize| room.ffmpeg().arg("-i").arg(file).args(["-map", &format!("0:a:{track}"), "-c", "copy", "-f", "adts", "-"]).output().unwrap().stdout;
    type Case<'a> = (&'a str, &'a Path, Option<(f64, f64)>, &'a [f32], [f64; 2], [bool; 2]);
    let cases: [Case; 6] = [
        ("as it is", &both, None, &[], [2.5, 3.0], [true, true]),
        ("from Matroska", &mkv, None, &[], [2.5, 3.0], [true, true]),
        ("one of them quieter", &both, None, &[1.0, 0.5], [2.5, 3.0], [true, false]),
        ("one of them louder", &both, None, &[1.5, 1.0], [2.5, 3.0], [false, true]),
        ("one of them late", &late, None, &[], [2.5, 3.5], [true, false]),
        ("a part of it", &both, Some((1.1, 3.8)), &[], [1.4, 1.9], [false, false]),
    ];
    for (name, source, range, levels, at, copied) in cases {
        let made = crop(source, range, &[0], levels);
        let length = range.map_or(4.0, |(from, to)| to - from);
        assert_eq!((titles(&made), made.audio[0].default, made.audio[1].default), (names.to_vec(), true, false), "{name}");
        for track in 0..2 {
            let sound = room.sound(&made.path, track);
            let begins = sound.iter().position(|s| s.abs() > 0.1).unwrap() as f64 / 48_000.0;
            assert!((begins - at[track]).abs() < 0.003, "{name}: track {track} beeps at {begins}");
            assert!((sound.len() as f64 / 48_000.0 - length).abs() < 0.03, "{name}: {} samples", sound.len());
            let other = tone(&sound, [1000.0, 440.0][track]);
            assert!(other < 0.001, "{name}: the other one is on track {track} as well, {other}");
            assert_eq!(packets(&made.path, track) == packets(source, track), copied[track], "{name}: track {track}");
        }
    }
    // a silent one stays there, and without anything to hear there is no sound
    let made = crop(&both, None, &[0], &[1.0, 0.0]);
    assert!(made.audio.len() == 2 && room.sound(&made.path, 1).iter().all(|s| s.abs() < 0.001));
    assert!(crop(&both, None, &[], &[]).audio.is_empty());

    // a film's are translations: only the one that is heard goes in
    let languages = ["-metadata:s:a:0", "language=eng", "-metadata:s:a:1", "language=deu"];
    let film = room.make("film.mkv", &[&numbered("30", 4), GAME, MIC], &[&h264("30")[..], &languages].concat());
    let made = crop(&film, None, &[1], &[]);
    assert_eq!((made.audio.len(), tones(&room.sound(&made.path, 0), 0.1, 3.9)), (1, ONLY_MIC));
}

/// iPhones add a track that only Apple's players know. It can't go along, and mustn't keep the others from it.
#[test]
fn a_track_that_nobody_can_read_is_left_out() {
    let Some(room) = Room::new("unknown") else { return };
    let both = recording(&room, "both.mp4", 2, &[("Game", GAME), ("Mic", MIC)]);
    let mut bytes = fs::read(&both).unwrap();
    // what the file says about its last track: another name for the codec, and for what goes with it
    let sample = bytes.windows(4).rposition(|four| four == b"mp4a").unwrap();
    let more = sample + bytes[sample..].windows(4).position(|four| four == b"esds").unwrap();
    bytes[sample..sample + 4].copy_from_slice(b"odd1");
    bytes[more..more + 4].copy_from_slice(b"odd2");
    let odd = room.folder.join("odd.mp4");
    fs::write(&odd, bytes).unwrap();
    assert_eq!(room.probe(&odd).audio.iter().map(|track| track.codec.as_str()).collect::<Vec<_>>(), ["aac", ""]);

    let part = |source: &Path, heard: &[usize]| Part { source: source.to_path_buf(), range: None, heard: heard.to_vec(), levels: vec![] };
    for (apart, heard) in [(true, &[0][..]), (true, &[0, 1]), (false, &[0, 1])] {
        let options = VerticalOptions { part: part(&odd, heard), apart, at: 0.5, target: room.folder.join("up.mp4"), hardware: false, encoders: vec![] };
        let made = vertical(&room.tools, &options, &Canceller::default(), &mut |_| {}).unwrap();
        assert_eq!((made.audio.len(), tones(&room.sound(&made.path, 0), 0.02, 1.9)), (1, ONLY_GAME), "{apart} {heard:?}");
    }
    let options = MergeOptions { parts: vec![part(&odd, &[0]), part(&both, &[0])], apart: true, target: room.folder.join("all.mp4"), hardware: false, encoders: vec![] };
    let made = merge(&room.tools, &options, &Canceller::default(), &mut |_| {}).unwrap();
    let mic = room.sound(&made.path, 1);
    assert_eq!((tones(&room.sound(&made.path, 0), 0.02, 3.9), tones(&mic, 0.02, 1.98), tones(&mic, 2.02, 3.9)), (ONLY_GAME, NEITHER, ONLY_MIC));
}

/// Whatever takes the place of a clip has all of its tracks, and they are called what they were.
#[test]
fn tracks_keep_their_names_in_whatever_is_made() {
    let Some(room) = Room::new("track-names") else { return };
    let names = in_mp4(&room, ["Game", "Mic = me"]);
    let source = recording(&room, "clip.mp4", 4, &[("Game", GAME), ("Mic = me", MIC)]);
    let recording = room.folder.join("clip.mkv");
    assert!(room.ffmpeg().arg("-i").arg(&source).args(["-map", "0", "-c", "copy", "-metadata:s:a:0", "title=Game", "-metadata:s:a:1", "title=Mic = me"]).arg(&recording).status().unwrap().success());
    // out of an mp4 that ffmpeg doesn't read the names of they can't go anywhere
    let check = |from: &Path, made: &MediaInfo, what: &str| {
        let all = [from, &made.path].iter().all(|file| file.extension().is_some_and(|ext| ext != "mp4"));
        assert_eq!(titles(made), if all { ["Game", "Mic = me"] } else { names }, "{what}");
        let [game, mic] = [0, 1].map(|track| tones(&room.sound(&made.path, track), 0.2, 1.2));
        assert_eq!([game, mic], [ONLY_GAME, ONLY_MIC], "{what}");
    };
    for source in [&source, &recording] {
        for codec in [CodecKey::H264, CodecKey::Vp9] {
            check(source, &room.converted(source, codec, None).unwrap(), "re-encoded");
        }
        check(source, &upscale(&room.tools, &larger(source, Scaler::Point, CodecKey::H264), &Canceller::default(), &mut |_| {}).unwrap(), "upscaled");
        for (target, exact) in [("cut.mp4", true), ("cut.mp4", false), ("cut.mkv", true)] {
            check(source, &room.probe(&room.cut(source, target, (1.1, 3.0), exact).unwrap()), "cut");
        }
        if let Some(engine) = engine() {
            for custom_ffmpeg in ["", "-c:v libx264 -c:a copy"] {
                let config = BlurConfig { advanced: true, custom_ffmpeg: custom_ffmpeg.into(), ..BlurConfig::default() };
                check(source, &blur(&room.tools, &engine, &blurry(source, config), &Canceller::default(), &mut |_| {}).unwrap(), "blurred");
            }
            let silent = BlurConfig { advanced: true, custom_ffmpeg: "-c:v libx264 -an".into(), ..BlurConfig::default() };
            assert!(blur(&room.tools, &engine, &blurry(source, silent), &Canceller::default(), &mut |_| {}).unwrap().audio.is_empty());
        }
    }
}

#[test]
fn a_track_is_as_loud_as_wanted_in_whatever_is_made() {
    let Some(room) = Room::new("levels") else { return };
    let source = two_tones(&room, "clip.mp4", "30", 4);
    // the microphone at a quarter, and the game as it was
    let levels = vec![1.0, 0.25];
    let loud = |path: &Path, track: usize, hertz: f32| tone(&room.sound(path, track)[9_600..48_000], hertz);
    let (game, microphone) = (loud(&source, 0, 440.0), loud(&source, 1, 1000.0));
    let near = |a: f32, b: f32| (a / b - 1.0).abs() < 0.08;
    let options = |name: &str, exact: bool| CutOptions {
        source: source.clone(),
        target: room.folder.join(name),
        start: 1.1,
        end: 3.0,
        overwrite: true,
        exact,
        audio_only: false,
        keyframes: None,
        levels: levels.clone(),
    };
    for (name, exact) in [("plain.mp4", false), ("exact.mp4", true), ("plain.mkv", false), ("exact.mkv", true)] {
        let made = cut(&room.tools, &options(name, exact), &Canceller::default(), |_| {}).unwrap();
        let info = room.probe(&made);
        assert_eq!(info.audio.len(), 2, "{name}: they stay apart");
        assert!(near(loud(&made, 0, 440.0), game), "{name}: {} {game}", loud(&made, 0, 440.0));
        assert!(near(loud(&made, 1, 1000.0) * 4.0, microphone), "{name}: {} {microphone}", loud(&made, 1, 1000.0));
        // and the picture is the very same
        let numbers = room.numbers(&made);
        assert_eq!(numbers[0], if exact { 33 } else { 30 }, "{name}");
        assert_eq!(room.sound(&made, 0).len().abs_diff(room.sound(&made, 1).len()) / 4800, 0, "{name}: both as long");
    }
    let sound = CutOptions { target: room.folder.join("sound.m4a"), audio_only: true, ..options("", false) };
    let made = cut(&room.tools, &sound, &Canceller::default(), |_| {}).unwrap();
    assert!(near(loud(&made, 0, 440.0), game) && near(loud(&made, 1, 1000.0) * 4.0, microphone));

    let mut both = room.fit(&source, 1_000_000);
    (both.heard, both.levels) = (vec![0, 1], levels.clone());
    let made = room.fitted(&both).path;
    assert!(near(loud(&made, 0, 440.0), game) && near(loud(&made, 0, 1000.0) * 4.0, microphone));
    // one that is silent is left out, and the other one copied
    both.levels = vec![1.0, 0.0];
    both.target_bytes = 50_000_000;
    let made = room.fitted(&both).path;
    assert!(near(loud(&made, 0, 440.0), game) && loud(&made, 0, 1000.0) < 0.001);

    let made = upscale(&room.tools, &UpscaleOptions { levels: levels.clone(), ..larger(&source, Scaler::Point, CodecKey::H264) }, &Canceller::default(), &mut |_| {}).unwrap().path;
    assert!(near(loud(&made, 0, 440.0), game) && near(loud(&made, 1, 1000.0) * 4.0, microphone));

    let mut result = Err("nothing came".into());
    convert(&room.tools, &ConvertOptions { levels: vec![0.5, 1.0], ..recode(&source, CodecKey::H264, None) }, &Canceller::default(), |event| {
        if let Event::Finished { result: finished, .. } = event {
            result = finished;
        }
    });
    let made = result.unwrap().path;
    assert!(near(loud(&made, 0, 440.0) * 2.0, game) && near(loud(&made, 1, 1000.0), microphone));

    if let Some(engine) = engine() {
        let options = BlurOptions { levels, ..blurry(&source, BlurConfig::default()) };
        let made = blur(&room.tools, &engine, &options, &Canceller::default(), &mut |_| {}).unwrap().path;
        assert!(near(loud(&made, 0, 440.0), game) && near(loud(&made, 1, 1000.0) * 4.0, microphone));
    }
}
