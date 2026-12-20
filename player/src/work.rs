//! Slow jobs, off the UI thread: cutting, re-encoding and moving files to the Recycle Bin.
//! A job is a list of steps run one after another; each re-encode works on whatever the previous step produced.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::Duration;

use eframe::egui;
use recoder::{Canceller, CodecKey, ConvertOptions, CutOptions, Event, Tools};

use crate::shell;
use crate::upload::{self, Host, Shared};

/// What ffmpeg can encode with on this machine. Probing test-encodes on the graphics card, so it is done once,
/// in the background, the first time anything might need it.
#[derive(Debug, Default)]
pub struct EncoderInfo {
    pub listed: Vec<String>,
    pub usable: Vec<String>,
    pub reasons: BTreeMap<String, String>,
}

pub type Encoders = Arc<OnceLock<EncoderInfo>>;

fn probe(tools: &Tools) -> EncoderInfo {
    let listed = recoder::list_encoders(tools);
    let hw = recoder::probe_hardware(tools, &listed);
    EncoderInfo { listed, usable: hw.usable, reasons: hw.reasons }
}

/// Start probing if nobody has yet. Returns at once.
pub fn warm_up(ctx: &egui::Context, tools: &Tools, encoders: &Encoders) {
    if encoders.get().is_some() {
        return;
    }
    let (ctx, tools, encoders) = (ctx.clone(), tools.clone(), Arc::clone(encoders));
    thread::spawn(move || {
        encoders.get_or_init(|| probe(&tools));
        ctx.request_repaint();
    });
}

pub enum Step {
    Cut(CutOptions),
    Convert { codec: CodecKey, quality: u8, hardware: bool, replace: bool },
    Trash { path: PathBuf, delete_if_fails: bool },
    /// shrink under a size Discord plays (skipped when it already fits)
    Fit { target_bytes: u64, prefs: recoder::FitPrefs },
    Upload { host: Host, userhash: Option<String> },
    DeleteUpload { url: String, userhash: String },
}

pub enum Msg {
    /// a new step began
    Stage { title: String, file: String },
    Encoder(String),
    Progress(f64),
    /// a line for the summary when everything is done
    Note(String),
    Failed(String),
    /// a clip went up; the player keeps the list
    Uploaded(Shared),
    /// the job is over; `result` is the file the last successful step produced
    Finished { result: Option<PathBuf> },
}

pub fn file_name(path: &Path) -> String {
    path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned()
}

/// Run the steps in a thread. `input` is the file the first re-encode works on when there is no cut before it.
pub fn spawn(ctx: &egui::Context, tools: &Tools, encoders: &Encoders, input: Option<PathBuf>, steps: Vec<Step>, cancel: &Canceller) -> Receiver<Msg> {
    let (tx, rx) = channel();
    let (ctx, tools, encoders, cancel) = (ctx.clone(), tools.clone(), Arc::clone(encoders), cancel.clone());
    thread::spawn(move || {
        let send = |m: Msg| {
            let _ = tx.send(m);
            ctx.request_repaint();
        };
        let result = run(&tools, &encoders, input, steps, &cancel, &send);
        send(Msg::Finished { result });
    });
    rx
}

fn run(tools: &Tools, encoders: &Encoders, input: Option<PathBuf>, steps: Vec<Step>, cancel: &Canceller, send: &dyn Fn(Msg)) -> Option<PathBuf> {
    let mut current = input;
    for step in steps {
        if cancel.is_cancelled() {
            send(Msg::Failed("Cancelled".into()));
            return current;
        }
        match step {
            Step::Cut(options) => {
                send(Msg::Stage { title: "Exporting".into(), file: file_name(&options.target) });
                match recoder::cut(tools, &options, cancel, |f| send(Msg::Progress(f))) {
                    Ok(path) => current = Some(path),
                    Err(e) => {
                        send(Msg::Failed(e));
                        return current;
                    }
                }
            }
            Step::Convert { codec, quality, hardware, replace } => {
                let Some(source) = current.clone() else { continue };
                let codec_info = codec.codec();
                send(Msg::Stage { title: format!("Converting to {}", codec_info.name), file: file_name(&source) });
                let info = encoders.get_or_init(|| probe(tools));
                let offered = recoder::offered_hardware(codec_info, &info.listed, cfg!(windows));
                let options = ConvertOptions {
                    sources: vec![source.clone()],
                    codec,
                    slider: quality,
                    hardware: hardware && !offered.is_empty(),
                    encoders: info.usable.clone(),
                    replace_original: replace,
                    destination: None,
                };
                let mut outcome = None;
                let summary = recoder::convert(tools, &options, cancel, |event| match event {
                    Event::Started { encoder, .. } => send(Msg::Encoder(encoder)),
                    Event::Progress { fraction, .. } => send(Msg::Progress(fraction)),
                    Event::Finished { ok, message, result, .. } => outcome = Some((ok, message, result)),
                });
                match outcome {
                    Some((true, message, Some(result))) => {
                        send(Msg::Note(format!("Converted to {}: {} · {message}", codec_info.name, file_name(&result))));
                        current = Some(result);
                    }
                    Some((false, message, _)) => {
                        send(Msg::Failed(format!("Converting didn't work: {message}")));
                        return current;
                    }
                    _ => {
                        send(Msg::Failed(if summary.cancelled { "Cancelled".into() } else { "Converting didn't finish".into() }));
                        return current;
                    }
                }
            }
            Step::Fit { target_bytes, prefs } => {
                let Some(source) = current.clone() else { continue };
                send(Msg::Stage { title: format!("Fitting under {} MB", target_bytes / 1_000_000), file: file_name(&source) });
                let info = encoders.get_or_init(|| probe(tools));
                let options = recoder::FitOptions { source, target_bytes, prefs, encoders: info.usable.clone() };
                let fitted = recoder::fit(tools, &options, cancel, |event| match event {
                    recoder::FitEvent::Started { encoder, attempt, .. } => {
                        send(Msg::Encoder(if attempt > 1 { format!("{encoder}, try {attempt}") } else { encoder }));
                        send(Msg::Progress(0.0));
                    }
                    recoder::FitEvent::Progress(f) => send(Msg::Progress(f)),
                });
                match fitted {
                    Ok(f) => {
                        send(Msg::Note(format!("{} · {}", file_name(&f.path), f.note)));
                        current = Some(f.path);
                    }
                    Err(e) => {
                        send(Msg::Failed(e));
                        return current;
                    }
                }
            }
            Step::Upload { host, userhash } => {
                let Some(source) = current.clone() else { continue };
                send(Msg::Stage { title: format!("Uploading to {}", host.name()), file: file_name(&source) });
                match upload::upload(&source, host, userhash.as_deref(), cancel, &mut |f| send(Msg::Progress(f))) {
                    Ok(url) => {
                        let size = std::fs::metadata(&source).map_or(0, |m| m.len());
                        send(Msg::Uploaded(Shared { at: upload::now(), host, url, name: file_name(&source), size }));
                    }
                    Err(e) => {
                        send(Msg::Failed(e));
                        return current;
                    }
                }
            }
            Step::DeleteUpload { url, userhash } => {
                send(Msg::Stage { title: "Taking it down from Catbox".into(), file: url.clone() });
                match upload::delete(&url, &userhash) {
                    Ok(()) => send(Msg::Note(format!("Deleted {url}"))),
                    Err(e) => {
                        send(Msg::Failed(e));
                        return current;
                    }
                }
            }
            Step::Trash { path, delete_if_fails } => {
                send(Msg::Stage { title: "Moving the original to the Recycle Bin".into(), file: file_name(&path) });
                // the player has only just let go of the file; give Windows a moment
                let mut outcome = Err(String::new());
                for _ in 0..20 {
                    outcome = shell::trash(&path);
                    if outcome.is_ok() || !path.exists() {
                        break;
                    }
                    thread::sleep(Duration::from_millis(150));
                }
                match outcome {
                    Ok(()) => send(Msg::Note(format!("Moved {} to the Recycle Bin", file_name(&path)))),
                    Err(_) if delete_if_fails && fs::remove_file(&path).is_ok() => {
                        send(Msg::Note(format!("Deleted {} permanently (the Recycle Bin couldn't take it)", file_name(&path))));
                    }
                    Err(e) => {
                        send(Msg::Failed(format!("Couldn't move {} to the Recycle Bin: {e}", file_name(&path))));
                        return current;
                    }
                }
            }
        }
    }
    current
}
