//! Runs the real thing. Uses RECODER_TEST_FFMPEG_DIR (a folder with ffmpeg and ffprobe) if set, else whatever
//! `find_tools` finds. Skips, with a note, when there is no ffmpeg.

use std::fs;
use std::path::PathBuf;
use std::process::Command;

use recoder::{
    convert, count_tracks, cut, cut_file_name, find_tools, fit, plan_fit, FitAction, FitOptions, list_encoders, probe_hardware, Canceller, CodecKey, ConvertOptions,
    CutOptions, Event, ToolSource, Tools,
};

fn tools() -> Option<Tools> {
    let tools = match std::env::var_os("RECODER_TEST_FFMPEG_DIR") {
        Some(dir) => {
            let dir = PathBuf::from(dir);
            let exe = |n: &str| dir.join(if cfg!(windows) { format!("{n}.exe") } else { n.to_string() });
            Tools { ffmpeg: Some(exe("ffmpeg")), ffprobe: Some(exe("ffprobe")), source: ToolSource::System }
        }
        None => find_tools(),
    };
    tools.ffmpeg.is_some().then_some(tools)
}

#[test]
fn converts_a_clip_end_to_end() {
    let Some(tools) = tools() else {
        eprintln!("skipped: no ffmpeg found");
        return;
    };
    let listed = list_encoders(&tools);
    assert!(listed.iter().any(|e| e == "libx264"), "this ffmpeg has no libx264");

    let hw = probe_hardware(&tools, &listed);
    eprintln!("usable encoders: {:?}", hw.usable);
    eprintln!("refused: {:?}", hw.reasons);

    let dir = std::env::temp_dir().join(format!("recoder-e2e-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let source = dir.join("sample clip.avi");
    let made = Command::new(tools.ffmpeg.as_ref().unwrap())
        .args(["-hide_banner", "-loglevel", "error", "-y", "-f", "lavfi", "-i", "testsrc=d=2:s=320x240:r=15"])
        .args(["-f", "lavfi", "-i", "sine=d=2", "-c:v", "mpeg4", "-c:a", "mp2"])
        .arg(&source)
        .status()
        .unwrap();
    assert!(made.success());

    let options = ConvertOptions {
        sources: vec![source.clone()],
        codec: CodecKey::H264,
        slider: 50,
        hardware: true,
        encoders: hw.usable.clone(),
        replace_original: false,
        destination: None,
    };
    let mut events = Vec::new();
    let summary = convert(&tools, &options, &Canceller::default(), |e| events.push(e));
    eprintln!("events: {events:?}");

    assert_eq!(summary.succeeded, 1, "{events:?}");
    let Some(Event::Finished { ok: true, result: Some(out), .. }) = events.last() else { panic!("{events:?}") };
    assert_eq!(out, &dir.join("sample clip.mp4"));
    let encoder = recoder::pick_encoder(CodecKey::H264.codec(), true, &hw.usable);
    let guess = recoder::estimate_size(&tools, &source, CodecKey::H264, 50, encoder).unwrap() as f64;
    let actual = fs::metadata(out).unwrap().len() as f64;
    eprintln!("estimated {guess} bytes, converted {actual} bytes");
    assert!((0.5..2.0).contains(&(guess / actual)), "estimate {guess} is far from {actual}");
    assert!(fs::metadata(out).unwrap().len() > 0);
    assert!(source.exists(), "original must be kept");
    assert!(events.iter().any(|e| matches!(e, Event::Progress { fraction, .. } if *fraction > 0.0 && *fraction < 1.0)));
    assert_eq!(recoder::describe_file(&tools, out).split(',').next(), Some("h264"));

    // a second run must not overwrite the first result
    let summary = convert(&tools, &options, &Canceller::default(), |_| {});
    assert_eq!(summary.succeeded, 1);
    assert!(dir.join("sample clip (2).mp4").exists());

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn cuts_a_clip_losslessly() {
    let Some(tools) = tools() else {
        eprintln!("skipped: no ffmpeg found");
        return;
    };
    let dir = std::env::temp_dir().join(format!("recoder-cut-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let source = dir.join("long clip.mp4");
    // a keyframe every second, so the cut lands close to where it was asked for
    let made = Command::new(tools.ffmpeg.as_ref().unwrap())
        .args(["-hide_banner", "-loglevel", "error", "-y", "-f", "lavfi", "-i", "testsrc=d=6:s=320x240:r=25"])
        .args(["-f", "lavfi", "-i", "sine=d=6", "-c:v", "libx264", "-g", "25", "-c:a", "aac"])
        .arg(&source)
        .status()
        .unwrap();
    assert!(made.success());

    let tracks = count_tracks(&tools, &source);
    assert_eq!((tracks.video, tracks.audio, tracks.kept(".mp4")), (1, 1, 2));

    let target = dir.join(cut_file_name(&source, 2.0, 4.0, ".mp4"));
    let options = CutOptions { source: source.clone(), target: target.clone(), start: 2.0, end: 4.0, overwrite: false, exact: false, audio_only: false };
    let mut fractions = Vec::new();
    let out = cut(&tools, &options, &Canceller::default(), |f| fractions.push(f)).unwrap();
    assert_eq!(out, dir.join("long clip-00.00.02.000-00.00.04.000.mp4"));
    let length: f64 = String::from_utf8(
        Command::new(tools.ffprobe.as_ref().unwrap())
            .args(["-v", "error", "-show_entries", "format=duration", "-of", "csv=p=0"])
            .arg(&out)
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap()
    .trim()
    .parse()
    .unwrap();
    assert!((length - 2.0).abs() < 0.2, "cut is {length}s long");
    assert_eq!(recoder::describe_file(&tools, &out).split(',').next(), Some("h264"), "must not re-encode");

    // without overwrite a second cut gets its own name; with it, the first is replaced
    assert_eq!(cut(&tools, &options, &Canceller::default(), |_| {}).unwrap(), dir.join("long clip-00.00.02.000-00.00.04.000 (2).mp4"));
    let again = CutOptions { overwrite: true, ..options.clone() };
    assert_eq!(cut(&tools, &again, &Canceller::default(), |_| {}).unwrap(), target);

    // audio only: just the sound, copied into an m4a of the same length
    assert_eq!((recoder::audio_codec(&tools, &source), recoder::audio_extension("aac", 1)), ("aac".to_string(), ".m4a"));
    let sound = CutOptions { target: dir.join("sound.m4a"), audio_only: true, ..options.clone() };
    let sound = cut(&tools, &sound, &Canceller::default(), |_| {}).unwrap();
    let kept = count_tracks(&tools, &sound);
    assert_eq!((kept.video, kept.audio), (0, 1));
    let probe = Command::new(tools.ffprobe.as_ref().unwrap()).args(["-v", "error", "-show_entries", "format=duration", "-of", "csv=p=0"]).arg(&sound).output().unwrap();
    let seconds: f64 = String::from_utf8(probe.stdout).unwrap().trim().parse().unwrap();
    assert!((seconds - 2.0).abs() < 0.05, "audio is {seconds}s");

    // the source itself is never a valid target
    let onto_source = CutOptions { target: source.clone(), overwrite: true, ..options };
    assert!(cut(&tools, &onto_source, &Canceller::default(), |_| {}).is_err());
    assert!(source.exists());

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn cancel_before_start_converts_nothing() {
    let Some(tools) = tools() else { return };
    let cancel = Canceller::default();
    cancel.cancel();
    let options = ConvertOptions {
        sources: vec![PathBuf::from("does-not-matter.mp4")],
        codec: CodecKey::H264,
        slider: 50,
        hardware: false,
        encoders: vec![],
        replace_original: false,
        destination: None,
    };
    let summary = convert(&tools, &options, &cancel, |_| {});
    assert_eq!((summary.succeeded, summary.failed, summary.cancelled), (0, 0, true));
}

/// A noisy 1080p60 clip far too big for 1.5 MB comes out under it, as H.264 that plays everywhere; on the processor
/// (two passes) and, when there is one, on the graphics card.
#[test]
fn fits_a_clip_under_a_size() {
    let Some(tools) = tools() else {
        eprintln!("skipped: no ffmpeg found");
        return;
    };
    let dir = std::env::temp_dir().join(format!("recoder-fit-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let source = dir.join("big clip.mkv");
    // noise is the worst case for an encoder, so the source is huge for its length
    let made = Command::new(tools.ffmpeg.as_ref().unwrap())
        .args(["-hide_banner", "-loglevel", "error", "-y", "-f", "lavfi", "-i", "testsrc2=d=4:s=1920x1080:r=60,noise=alls=40:allf=t"])
        .args(["-f", "lavfi", "-i", "sine=d=4", "-c:v", "libx264", "-crf", "12", "-preset", "ultrafast", "-c:a", "aac"])
        .arg(&source)
        .status()
        .unwrap();
    assert!(made.success());
    let limit = 1_500_000;
    assert!(fs::metadata(&source).unwrap().len() > limit * 3);
    assert!(matches!(plan_fit(&tools, &source, limit).action, FitAction::Encode(_)));

    let listed = list_encoders(&tools);
    let hw = probe_hardware(&tools, &listed);
    let mut runs = vec![false];
    if hw.usable.iter().any(|e| e.starts_with("h264_")) {
        runs.push(true);
    }
    for hardware in runs {
        let prefs = recoder::FitPrefs { fast: hardware, ..Default::default() };
        let options = FitOptions { source: source.clone(), target_bytes: limit, prefs, encoders: hw.usable.clone() };
        let mut progressed = false;
        let fitted = fit(&tools, &options, &Canceller::default(), |e| {
            match e {
                recoder::FitEvent::Progress(f) => progressed |= f > 0.0,
                recoder::FitEvent::Started { encoder, attempt, encoding } => eprintln!("  attempt {attempt} with {encoder}: {encoding:?}"),
            }
        })
        .unwrap_or_else(|e| panic!("hardware={hardware}: {e}"));
        eprintln!("hardware={hardware}: {} -> {}", fitted.path.display(), fitted.note);
        assert!(fitted.size <= limit, "{} bytes is over {limit}", fitted.size);
        assert!(fitted.size > limit / 3, "{} bytes wastes most of the room", fitted.size);
        assert!(progressed);
        let described = recoder::describe_file(&tools, &fitted.path);
        assert!(described.starts_with("h264"), "{described}");
        // and once it fits, asking again changes nothing
        assert_eq!(plan_fit(&tools, &fitted.path, limit).action, FitAction::AlreadyFits);
        fs::remove_file(&fitted.path).unwrap();
    }
    let leftovers: Vec<_> = fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name()).collect();
    assert_eq!(leftovers.len(), 1, "temporary files left behind: {leftovers:?}");
    fs::remove_dir_all(&dir).unwrap();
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
    let listed = list_encoders(&tools);
    let options = FitOptions { source, target_bytes: mb * 1_000_000, prefs: Default::default(), encoders: probe_hardware(&tools, &listed).usable };
    let started = std::time::Instant::now();
    let fitted = fit(&tools, &options, &Canceller::default(), |e| {
        if let recoder::FitEvent::Started { encoder, attempt, encoding } = e {
            eprintln!("attempt {attempt} with {encoder}: {}", encoding.describe());
        }
    })
    .unwrap();
    eprintln!("{} -> {} in {:.0?}", fitted.path.display(), fitted.note, started.elapsed());
    assert!(fitted.size <= mb * 1_000_000);
}

/// The md5 of every decoded video frame, in order.
fn frame_hashes(tools: &Tools, path: &std::path::Path) -> Vec<String> {
    let out = Command::new(tools.ffmpeg.as_ref().unwrap()).args(["-v", "error", "-i"]).arg(path).args(["-map", "0:v", "-f", "framemd5", "-"]).output().unwrap();
    String::from_utf8(out.stdout).unwrap().lines().filter(|l| !l.starts_with('#')).filter_map(|l| l.rsplit(',').next()).map(|h| h.trim().to_string()).collect()
}

#[test]
fn cuts_exactly_with_smart_cut() {
    let Some(tools) = tools() else { return };
    let dir = std::env::temp_dir().join(format!("recoder-smart-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    for (codec, name) in [("libx264", "h264"), ("libx265", "hevc")] {
        let source = dir.join(format!("{name} source.mp4"));
        // keyframes every 2 s at 30 fps, so a cut from 3.0 s has to re-encode 3.0–4.0
        let made = Command::new(tools.ffmpeg.as_ref().unwrap())
            .args(["-hide_banner", "-loglevel", "error", "-y", "-f", "lavfi", "-i", "testsrc2=d=8:s=320x240:r=30", "-f", "lavfi", "-i", "sine=d=8"])
            .args(["-c:v", codec, "-g", "60", "-keyint_min", "60", "-sc_threshold", "0", "-x265-params", "log-level=error:scenecut=0", "-c:a", "aac"])
            .arg(&source)
            .status()
            .unwrap();
        assert!(made.success());
        let kf = recoder::keyframes(&tools, &source);
        assert_eq!((kf.codec.as_str(), kf.lossless_start(3.0)), (name, 2.0), "{:?}", kf.times);

        let options = CutOptions { source: source.clone(), target: dir.join(format!("{name} exact.mp4")), start: 3.0, end: 6.0, overwrite: true, exact: true, audio_only: false };
        let out = cut(&tools, &options, &Canceller::default(), |_| {}).unwrap();
        let cut_frames = frame_hashes(&tools, &out);
        let source_frames = frame_hashes(&tools, &source);
        assert!((89..=92).contains(&cut_frames.len()), "{name}: {} frames, want 90", cut_frames.len());
        // the copied part, from the keyframe at 4.0 s, is the source's frames untouched
        assert_eq!(cut_frames[30..90], source_frames[120..180], "{name}: copied frames differ");
        let decode = Command::new(tools.ffmpeg.as_ref().unwrap()).args(["-v", "error", "-i"]).arg(&out).args(["-f", "null", "-"]).output().unwrap();
        assert!(decode.stderr.is_empty(), "{name}: {}", String::from_utf8_lossy(&decode.stderr));
        assert_eq!(count_tracks(&tools, &out).audio, 1, "{name}: audio kept");
        // audio and picture start together (within one audio frame), and the audio is as long as the clip
        let probe = Command::new(tools.ffprobe.as_ref().unwrap()).args(["-v", "error", "-show_entries", "stream=start_time,duration", "-of", "csv=p=0"]).arg(&out).output().unwrap();
        let times: Vec<f64> = String::from_utf8(probe.stdout).unwrap().split([',', '\n', '\r']).filter_map(|t| t.trim().parse().ok()).collect();
        let [video_start, _, audio_start, audio_length] = times[..] else { panic!("{name}: {times:?}") };
        assert!((audio_start - video_start).abs() < 0.03, "{name}: audio starts {audio_start}, video {video_start}");
        assert!((audio_length - 3.0).abs() < 0.05, "{name}: audio is {audio_length}s");
    }
    fs::remove_dir_all(&dir).unwrap();
}
