//! Runs the real thing. Uses RECODER_TEST_FFMPEG_DIR (a folder with ffmpeg and ffprobe) if set, else whatever
//! `find_tools` finds. Skips, with a note, when there is no ffmpeg.

use std::fs;
use std::path::PathBuf;
use std::process::Command;

use recoder::{convert, find_tools, list_encoders, probe_hardware, Canceller, CodecKey, ConvertOptions, Event, ToolSource, Tools};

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
