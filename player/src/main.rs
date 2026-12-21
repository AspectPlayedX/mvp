//! The player window: video only, with a title strip and a one-row control bar that fade in on mouse movement.
//! Right-click for lossless trimming and re-encoding.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod instance;
mod mpv;
mod panels;
mod settings;
mod settings_app;
mod shell;
mod theme;
mod upload;
mod work;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::time::Duration;

use eframe::egui::{
    self, Align2, Color32, CursorIcon, FontId, Id, Key, Pos2, Rect, ResizeDirection, Response, Sense, Shape, Stroke,
    StrokeKind, Ui, Vec2, ViewportCommand,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use recoder::{Canceller, Tools};

use panels::{
    AfterAction, AfterExport, Done, DoneAction, ExportAction, ExportForm, FitChoice, FitForm, RecodeAction, RecodeForm, Reload, ShareChoice,
    ShareForm, SharedChoice, Then, Working,
};
use settings::Settings;
use work::{Encoders, Msg, Step};

/// Seconds without input before the controls fade out during playback.
const HIDE_AFTER: f64 = 1.5;
/// Width of the invisible resize border around the borderless window.
const EDGE: f32 = 6.0;
const TOP_BAR: f32 = 36.0;
/// The shortest stretch that can be trimmed.
const MIN_TRIM: f64 = 0.1;

fn main() -> eframe::Result {
    if std::env::args_os().nth(1).is_some_and(|a| a == "--settings") {
        return settings_app::run();
    }
    let file = std::env::args_os().nth(1).map(PathBuf::from);
    let listener = match instance::start(file.as_deref()) {
        instance::Launch::First(listener) => Some(listener),
        instance::Launch::HandedOver => return Ok(()),
        instance::Launch::Alone => None,
    };
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Mvp")
            .with_inner_size([960.0, 540.0])
            .with_min_inner_size([360.0, 220.0])
            .with_decorations(false)
            .with_drag_and_drop(true),
        ..Default::default()
    };
    eframe::run_native("Mvp", options, Box::new(|cc| Ok(Box::new(Player::new(cc, file, listener)?))))
}

/// The stretch picked for a lossless trim, in seconds.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Trim {
    start: f64,
    end: f64,
    /// Where T was pressed, while waiting for the second T: until then the stretch runs from here to the playhead.
    anchor: Option<f64>,
}

impl Trim {
    /// T pressed: mark from here, and follow the playhead until T is pressed again.
    fn marking(at: f64, duration: f64) -> Trim {
        let mut trim = Trim { start: at, end: at, anchor: Some(at) };
        trim.follow(at, duration);
        trim
    }

    /// While marking, the stretch is whatever lies between the first mark and the playhead, either way round.
    fn follow(&mut self, position: f64, duration: f64) {
        let Some(anchor) = self.anchor else { return };
        let (a, b) = if position < anchor { (position, anchor) } else { (anchor, position) };
        self.end = b.max(a + MIN_TRIM).min(duration);
        self.start = a.min(self.end - MIN_TRIM).max(0.0);
    }

    /// The second T: the stretch from the first mark to here. False when the two are too close to cut.
    fn finish(&mut self, position: f64, duration: f64) -> bool {
        let Some(anchor) = self.anchor else { return true };
        if (position - anchor).abs() < MIN_TRIM {
            return false;
        }
        self.follow(position, duration);
        self.anchor = None;
        true
    }

    fn set_start(&mut self, position: f64) {
        self.anchor = None;
        self.start = position.min(self.end - MIN_TRIM).max(0.0);
    }

    fn set_end(&mut self, position: f64, duration: f64) {
        self.anchor = None;
        self.end = position.max(self.start + MIN_TRIM).min(duration);
    }
}

enum Panel {
    Export(ExportForm),
    Working(Working),
    AfterExport(AfterExport),
    Recode(RecodeForm),
    Done(Done),
    Fit(FitForm),
    Share(ShareForm),
    Shared,
}

struct Toast {
    text: String,
    path: Option<PathBuf>,
    until: f64,
}

/// What a dialog asked for this frame.
enum Chosen {
    Export(ExportAction),
    After(AfterAction),
    Recode(RecodeAction),
    Done(DoneAction),
    Fit(FitChoice),
    Share(ShareChoice),
    Shared(SharedChoice),
    CancelJob,
}

enum MenuChoice {
    Trim,
    Recode,
    Fit,
    Share,
    SharedList,
    Open,
}

struct Player {
    mpv: mpv::Mpv,
    title: String,
    loaded: bool,
    error: Option<String>,
    last_activity: f64,
    last_pointer: Option<Pos2>,
    over_controls: bool,
    /// seek-bar position while it is being dragged, 0-1
    scrub: Option<f64>,
    /// whether the pointer moved since pressing the seek bar, so release needs an exact seek of its own
    scrub_moved: bool,
    /// keep the window above other windows (right-click menu)
    on_top: bool,
    /// how far the dialogs have been dragged from the centre
    panel_offset: Vec2,
    /// where a drag on the seek bar or a trim marker wants the picture; sent once mpv finishes the seek before
    pending_seek: Option<f64>,
    /// keyframes of the open file, read in the background once trimming starts
    keyframes: Option<recoder::Keyframes>,
    keyframes_rx: Option<Receiver<recoder::Keyframes>>,
    /// the stretch mpv is told to repeat (Loop while trimming)
    ab_loop: Option<(f64, f64)>,
    /// when the video was clicked once: it pauses only if no second click makes it a double-click
    pending_click: Option<f64>,
    /// the window's size when last neither fullscreen nor maximized, to put it back under the pointer
    windowed_size: Vec2,
    /// whether leaving fullscreen goes back to maximized
    was_maximized: bool,

    tools: Tools,
    encoders: Encoders,
    settings: Settings,
    saved_settings: Settings,
    /// when the settings file was last written, to pick up changes made in mvp Settings
    settings_seen: Option<std::time::SystemTime>,
    settings_checked: f64,
    trim: Option<Trim>,
    panel: Option<Panel>,
    toast: Option<Toast>,
    /// clips uploaded from here, oldest first
    shared: Vec<upload::Shared>,

    /// files from later launches; None when one was started without a file
    launches: Receiver<Option<PathBuf>>,
    /// a file that came in while a job was running, opened once its dialogs are closed
    next_file: Option<PathBuf>,
    closing: Arc<AtomicBool>,
}

impl Player {
    fn new(cc: &eframe::CreationContext<'_>, file: Option<PathBuf>, listener: Option<instance::Listener>) -> Result<Self, String> {
        let (launched, launches) = mpsc::channel();
        let closing = Arc::new(AtomicBool::new(false));
        let settings = Settings::load();
        theme::apply(&cc.egui_ctx, settings.glass);
        let mut player = Player {
            mpv: mpv::Mpv::new(&cc.egui_ctx)?,
            title: "Mvp".into(),
            loaded: false,
            error: None,
            last_activity: 0.0,
            last_pointer: None,
            over_controls: false,
            scrub: None,
            scrub_moved: false,
            on_top: false,
            panel_offset: Vec2::ZERO,
            pending_seek: None,
            keyframes: None,
            keyframes_rx: None,
            ab_loop: None,
            pending_click: None,
            windowed_size: Vec2::new(960.0, 540.0),
            was_maximized: false,
            tools: recoder::find_tools(),
            encoders: Encoders::default(),
            saved_settings: settings.clone(),
            settings_seen: Settings::modified(),
            settings_checked: 0.0,
            settings,
            trim: None,
            panel: None,
            toast: None,
            shared: upload::load_history(),
            launches,
            next_file: None,
            closing: Arc::clone(&closing),
        };
        if let Some(listener) = listener {
            let window = match cc.window_handle().map(|h| h.as_raw()) {
                Ok(RawWindowHandle::Win32(w)) => w.hwnd.get(),
                _ => 0,
            };
            let ctx = cc.egui_ctx.clone();
            listener.listen(window, move |file| {
                let taken = !closing.load(Ordering::Acquire) && launched.send(file).is_ok();
                ctx.request_repaint();
                taken
            });
        }
        player.apply_loop();
        if let Some(file) = file {
            player.open(&file);
        }
        Ok(player)
    }

    /// Loop on: mpv starts the file over at its end instead of stopping on the last frame.
    fn apply_loop(&self) {
        self.mpv.command(&["set", "loop-file", if self.settings.loop_playback { "inf" } else { "no" }]);
    }

    fn open(&mut self, path: &Path) {
        self.load(path, None, true);
    }

    /// Open the file a later launch was given. A running job may be about to replace what's playing, so then it waits.
    fn take_launches(&mut self, ctx: &egui::Context) {
        if let Some(file) = self.launches.try_iter().flatten().last() {
            self.next_file = Some(file);
            if let Some(Panel::Working(_)) = self.panel {
                let now = ctx.input(|i| i.time);
                self.toast("Opens when finished".into(), None, now);
            } else {
                self.panel = None;
            }
        }
        if self.panel.is_none() {
            if let Some(file) = self.next_file.take() {
                self.open(&file);
            }
        }
    }

    fn load(&mut self, path: &Path, start: Option<f64>, play: bool) {
        self.error = None;
        self.trim = None;
        self.keyframes = None;
        self.keyframes_rx = None;
        let path = path.to_string_lossy();
        match start.filter(|s| *s > 0.0) {
            Some(s) => self.mpv.command(&["loadfile", &path, "replace", "-1", &format!("start={s:.3}")]),
            None => self.mpv.command(&["loadfile", &path]),
        }
        self.mpv.set_flag("pause", !play);
    }

    /// The file being played, if any.
    fn current_path(&self) -> Option<PathBuf> {
        self.mpv.get_string("path").filter(|_| self.loaded).map(PathBuf::from)
    }

    fn open_dialog(&mut self) {
        let video: Vec<&str> = recoder::VIDEO_SUFFIXES.iter().map(|s| &s[1..]).collect();
        if let Some(path) = rfd::FileDialog::new().add_filter("Videos", &video).add_filter("All files", &["*"]).pick_file() {
            self.open(&path);
        }
    }

    /// From the menu: everything from the playhead to the end, ready to adjust with the mouse.
    fn start_trim(&mut self, ctx: &egui::Context, position: f64, duration: f64) {
        if !self.loaded || duration <= MIN_TRIM {
            return;
        }
        let start = if position > 0.5 && position < duration - 1.0 { position } else { 0.0 };
        self.trim = Some(Trim { start, end: duration, anchor: None });
        work::warm_up(ctx, &self.tools, &self.encoders);
        self.read_keyframes(ctx);
    }

    /// Where the open file's keyframes are, so the trim strip can say where a lossless cut really starts.
    fn read_keyframes(&mut self, ctx: &egui::Context) {
        let Some(path) = self.current_path().filter(|_| self.keyframes.is_none() && self.keyframes_rx.is_none()) else { return };
        let (tx, rx) = mpsc::channel();
        let (tools, ctx) = (self.tools.clone(), ctx.clone());
        std::thread::spawn(move || {
            let _ = tx.send(recoder::keyframes(&tools, &path));
            ctx.request_repaint();
        });
        self.keyframes_rx = Some(rx);
    }

    /// Loop while trimming repeats just the stretch, except while something is dragged, when mpv would jump back mid-drag.
    fn sync_ab_loop(&mut self, ctx: &egui::Context) {
        let want = self
            .trim
            .filter(|t| t.anchor.is_none() && self.settings.loop_playback && ctx.dragged_id().is_none())
            .map(|t| (t.start, t.end));
        if want != self.ab_loop {
            let (a, b) = want.map_or(("no".into(), "no".into()), |(a, b)| (format!("{a:.3}"), format!("{b:.3}")));
            self.mpv.command(&["set", "ab-loop-a", &a]);
            self.mpv.command(&["set", "ab-loop-b", &b]);
            self.ab_loop = want;
        }
    }

    /// Where the cut will really start, when that isn't the start marker: plain cuts start at the keyframe before.
    fn real_cut_start(&self, trim: &Trim) -> Option<f64> {
        let kf = self.keyframes.as_ref()?;
        if self.settings.exact_cut && kf.exact_possible() {
            return None;
        }
        Some(kf.lossless_start(trim.start)).filter(|s| *s < trim.start - 0.01)
    }

    /// T: mark the start here; the second T marks the end.
    fn start_marking(&mut self, ctx: &egui::Context, position: f64, duration: f64) {
        if !self.loaded || duration <= MIN_TRIM {
            return;
        }
        let at = if position < 0.5 { 0.0 } else { position };
        self.trim = Some(Trim::marking(at, duration));
        work::warm_up(ctx, &self.tools, &self.encoders);
        self.read_keyframes(ctx);
    }

    /// Enter: cut the stretch right away with the export settings last used, no dialog.
    fn quick_cut(&mut self, ctx: &egui::Context, position: f64, now: f64) {
        let (Some(trim), Some(source)) = (self.trim, self.current_path()) else { return };
        let options = panels::quick_cut(&source, trim.start, trim.end, &self.settings);
        self.act(ctx, Chosen::Export(ExportAction::Export(options)), position, now);
    }

    fn open_export(&mut self) {
        let (Some(trim), Some(source)) = (self.trim, self.current_path()) else { return };
        let tracks = recoder::count_tracks(&self.tools, &source);
        let audio_ext = recoder::audio_extension(&recoder::audio_codec(&self.tools, &source), tracks.audio);
        self.panel = Some(Panel::Export(ExportForm::new(source, trim.start, trim.end, tracks, audio_ext, &self.settings)));
    }

    fn open_recode(&mut self, ctx: &egui::Context) {
        let Some(source) = self.current_path() else { return };
        work::warm_up(ctx, &self.tools, &self.encoders);
        let detail = recoder::describe_file(&self.tools, &source);
        let size = std::fs::metadata(&source).map_or(0, |m| m.len());
        self.panel = Some(Panel::Recode(RecodeForm { source, detail, size, estimate: Default::default() }));
    }

    fn open_fit(&mut self, ctx: &egui::Context) {
        let Some(source) = self.current_path() else { return };
        work::warm_up(ctx, &self.tools, &self.encoders);
        let probe = recoder::probe_fit(&self.tools, &source);
        self.panel = Some(Panel::Fit(FitForm::new(source, probe, &self.settings)));
    }

    fn open_share(&mut self, ctx: &egui::Context) {
        let Some(source) = self.current_path() else { return };
        work::warm_up(ctx, &self.tools, &self.encoders);
        let probe = recoder::probe_fit(&self.tools, &source);
        self.panel = Some(Panel::Share(ShareForm { source, probe }));
    }

    fn copy_file(&mut self, path: &Path, now: f64) {
        match shell::copy_file(path) {
            Ok(()) => self.toast(format!("Copied {}", work::file_name(path)), None, now),
            Err(e) => self.toast(format!("Copy failed: {e}"), None, now),
        }
    }

    fn copy_link(&mut self, ctx: &egui::Context, url: String, now: f64) {
        ctx.copy_text(url);
        self.toast("Link copied".into(), None, now);
    }

    fn run_job(&mut self, ctx: &egui::Context, input: Option<PathBuf>, steps: Vec<Step>, then: Then, now: f64) {
        let cancel = Canceller::default();
        let rx = work::spawn(ctx, &self.tools, &self.encoders, input, steps, &cancel);
        self.panel = Some(Panel::Working(Working::new(rx, cancel, then, now)));
    }

    /// Stop playing `path` if it is what's open, so it can be replaced or moved. Returns where it was playing.
    fn let_go_of(&mut self, path: &Path, position: f64) -> Option<f64> {
        let open = self.current_path()?;
        if !same_file(&open, path) {
            return None;
        }
        self.mpv.command(&["stop"]);
        self.loaded = false;
        Some(position)
    }

    fn poll_job(&mut self, ctx: &egui::Context, now: f64) {
        let Some(Panel::Working(w)) = &mut self.panel else { return };
        let mut finished = None;
        while let Ok(msg) = w.rx.try_recv() {
            match msg {
                Msg::Stage { title, file } => {
                    w.title = title;
                    w.file = file;
                    w.fraction = None;
                    w.encoder.clear();
                    w.stage_started = now;
                }
                Msg::Encoder(e) => w.encoder = e,
                Msg::Progress(f) => w.fraction = Some(f),
                Msg::Note(n) => w.notes.push(n),
                Msg::Failed(e) => w.error = Some(e),
                Msg::Uploaded(shared) => w.uploaded = Some(shared),
                Msg::Finished { result } => finished = Some(result),
            }
        }
        if let Some(result) = finished {
            if let Some(Panel::Working(w)) = self.panel.take() {
                self.finish_job(ctx, w, result, now);
            }
        }
    }

    fn finish_job(&mut self, ctx: &egui::Context, w: Working, result: Option<PathBuf>, now: f64) {
        let cancelled = w.error.as_deref() == Some("Cancelled");
        let done = |title: &str, w: Working, result: Option<PathBuf>| Done {
            title: title.into(),
            notes: w.notes,
            error: w.error,
            result,
            playing_result: false,
            link: None,
            copy_file: false,
        };
        match w.then {
            _ if cancelled && w.notes.is_empty() && !matches!(w.then, Then::Summary { .. }) => self.toast("Cancelled".into(), None, now),
            Then::Fitted => {
                let title = if w.error.is_some() { "Fit failed" } else { "Fitted" };
                let ok = w.error.is_none();
                self.panel = Some(Panel::Done(Done { copy_file: ok, ..done(title, w, result.filter(|_| ok)) }));
            }
            Then::Shared => match w.uploaded.clone() {
                Some(shared) => {
                    ctx.copy_text(shared.url.clone());
                    let link = Some(shared.url.clone());
                    self.shared.push(shared);
                    upload::save_history(&self.shared);
                    self.panel = Some(Panel::Done(Done { link, ..done("Shared", w, None) }));
                }
                None => self.panel = Some(Panel::Done(done("Upload failed", w, None))),
            },
            Then::Deleted { ref url } => {
                if w.error.is_none() {
                    let url = url.clone();
                    self.shared.retain(|s| s.url != url);
                    upload::save_history(&self.shared);
                    self.toast("Deleted from Catbox".into(), None, now);
                    self.panel = Some(Panel::Shared);
                } else {
                    self.panel = Some(Panel::Done(done("Delete failed", w, None)));
                }
            }
            Then::AfterCut { source } => match result.filter(|_| w.error.is_none()) {
                Some(exported) => {
                    let size = std::fs::metadata(&exported).map(|m| recoder::human_size(m.len())).unwrap_or_default();
                    self.panel = Some(Panel::AfterExport(AfterExport { source, exported, size }));
                }
                None if cancelled => self.toast("Export cancelled".into(), None, now),
                None => {
                    self.panel = Some(Panel::Done(Done {
                        title: "Export failed".into(),
                        notes: w.notes,
                        error: w.error,
                        result: None,
                        playing_result: false,
                        link: None,
                        copy_file: false,
                    }))
                }
            },
            Then::Summary { title, reload } => {
                let mut playing_result = false;
                if let Some(reload) = reload {
                    let result_ok = result.as_ref().is_some_and(|r| r.exists());
                    let target = if reload.prefer_result && result_ok {
                        result.clone()
                    } else if reload.original.exists() {
                        Some(reload.original.clone())
                    } else {
                        result.clone().filter(|_| result_ok)
                    };
                    if let Some(target) = target {
                        playing_result = result.as_ref().is_some_and(|r| same_file(r, &target));
                        let resume = if playing_result && !same_file(&target, &reload.original) { None } else { Some(reload.resume) };
                        self.load(&target, resume, false);
                    }
                }
                if cancelled && w.notes.is_empty() {
                    self.toast("Cancelled".into(), None, now);
                    return;
                }
                let title = match (&w.error, w.notes.is_empty()) {
                    (None, _) => title,
                    (Some(_), true) => "Failed".into(),
                    (Some(_), false) => "Completed with errors".into(),
                };
                self.panel = Some(Panel::Done(Done { title, notes: w.notes, error: w.error, result, playing_result, link: None, copy_file: false }));
            }
        }
    }

    fn toast(&mut self, text: String, path: Option<PathBuf>, now: f64) {
        self.toast = Some(Toast { text, path, until: now + 5.0 });
    }

    fn act(&mut self, ctx: &egui::Context, chosen: Chosen, position: f64, now: f64) {
        match chosen {
            Chosen::Export(ExportAction::Cancel) | Chosen::After(AfterAction::Skip) | Chosen::Done(DoneAction::Close) => self.panel = None,
            Chosen::Export(ExportAction::Export(options)) => {
                self.trim = None;
                let source = options.source.clone();
                self.run_job(ctx, None, vec![Step::Cut(options)], Then::AfterCut { source }, now);
            }
            Chosen::After(AfterAction::ShowInFolder) => {
                if let Some(Panel::AfterExport(a)) = &self.panel {
                    shell::show_in_folder(&a.exported);
                }
            }
            Chosen::After(AfterAction::Continue) => {
                let Some(Panel::AfterExport(a)) = self.panel.take() else { return };
                let s = &self.settings;
                let mut steps = Vec::new();
                if s.convert_after_export && recoder::is_video_path(&a.exported) {
                    steps.push(Step::Convert { codec: s.codec, quality: s.quality, hardware: s.hardware, replace: true });
                }
                let mut reload = None;
                if s.trash_original {
                    steps.push(Step::Trash { path: a.source.clone(), delete_if_fails: s.delete_if_trash_fails });
                    if self.let_go_of(&a.source, position).is_some() {
                        // the original is going away: play the new clip from its start
                        reload = Some(Reload { original: a.source.clone(), resume: 0.0, prefer_result: true });
                    }
                }
                self.run_job(ctx, Some(a.exported), steps, Then::Summary { title: "Done".into(), reload }, now);
            }
            Chosen::Recode(RecodeAction::Cancel) => self.panel = None,
            Chosen::Recode(RecodeAction::Convert) => {
                let Some(Panel::Recode(form)) = self.panel.take() else { return };
                let s = &self.settings;
                let step = Step::Convert { codec: s.codec, quality: s.quality, hardware: s.hardware, replace: s.replace_original };
                let reload = if s.replace_original {
                    self.let_go_of(&form.source, position).map(|resume| Reload { original: form.source.clone(), resume, prefer_result: true })
                } else {
                    None
                };
                self.run_job(ctx, Some(form.source), vec![step], Then::Summary { title: "Re-encoded".into(), reload }, now);
            }
            Chosen::Done(DoneAction::Play(path)) => {
                self.panel = None;
                self.open(&path);
            }
            Chosen::Done(DoneAction::ShowInFolder(path)) => shell::show_in_folder(&path),
            Chosen::Done(DoneAction::CopyFile(path)) => self.copy_file(&path, now),
            Chosen::Done(DoneAction::CopyLink(url)) => self.copy_link(ctx, url, now),
            Chosen::Done(DoneAction::OpenLink(url)) => shell::open_link(&url),
            Chosen::Fit(FitChoice::Cancel) | Chosen::Share(ShareChoice::Cancel) | Chosen::Shared(SharedChoice::Close) => self.panel = None,
            Chosen::Fit(FitChoice::CopyOriginal) => {
                if let Some(Panel::Fit(form)) = self.panel.take() {
                    self.copy_file(&form.source, now);
                }
            }
            Chosen::Fit(FitChoice::Fit) => {
                let Some(Panel::Fit(form)) = self.panel.take() else { return };
                let step = Step::Fit { target_bytes: self.settings.fit_mb * 1_000_000, prefs: form.prefs(&self.settings) };
                self.run_job(ctx, Some(form.source), vec![step], Then::Fitted, now);
            }
            Chosen::Share(ShareChoice::Upload) => {
                let Some(Panel::Share(form)) = self.panel.take() else { return };
                let s = &self.settings;
                let mut steps = Vec::new();
                let prefs = recoder::FitPrefs { fast: s.fit_fast, ..Default::default() };
                let needs_fitting = !matches!(form.probe.plan(panels::EMBED_BYTES, prefs).action, recoder::FitAction::AlreadyFits);
                if needs_fitting && s.share_fit_first {
                    steps.push(Step::Fit { target_bytes: panels::EMBED_BYTES, prefs });
                }
                let userhash = (s.share_host == upload::Host::Catbox && !s.catbox_userhash.is_empty()).then(|| s.catbox_userhash.clone());
                steps.push(Step::Upload { host: s.share_host, userhash });
                self.run_job(ctx, Some(form.source), steps, Then::Shared, now);
            }
            Chosen::Shared(SharedChoice::Copy(url)) => self.copy_link(ctx, url, now),
            Chosen::Shared(SharedChoice::Open(url)) => shell::open_link(&url),
            Chosen::Shared(SharedChoice::Forget(url)) => {
                self.shared.retain(|s| s.url != url);
                upload::save_history(&self.shared);
            }
            Chosen::Shared(SharedChoice::Delete(url)) => {
                let step = Step::DeleteUpload { url: url.clone(), userhash: self.settings.catbox_userhash.clone() };
                self.run_job(ctx, None, vec![step], Then::Deleted { url }, now);
            }
            Chosen::CancelJob => {
                if let Some(Panel::Working(w)) = &mut self.panel {
                    w.cancel.cancel();
                    w.title = "Stopping".into();
                }
            }
        }
    }

    /// Draw the open dialog, if any, and report what was chosen.
    fn draw_panel(&mut self, ctx: &egui::Context, now: f64) -> Option<Chosen> {
        let Player { panel, settings, encoders, tools, shared, panel_offset, .. } = self;
        let panel = panel.as_mut()?;
        // each kind of dialog keeps its own size; sharing one id would carry the last dialog's height over
        let kind = match panel {
            Panel::Export(_) => "export",
            Panel::Working(_) => "working",
            Panel::AfterExport(_) => "after-export",
            Panel::Recode(_) => "recode",
            Panel::Done(_) => "done",
            Panel::Fit(_) => "fit",
            Panel::Share(_) => "share",
            Panel::Shared => "shared",
        };
        let seconds = upload::now();
        // dialogs sit centred, shifted by however far they've been dragged (egui's modal can't be moved on its own)
        let id = Id::unique(("panel", kind));
        let area = egui::Modal::default_area(id).anchor(Align2::CENTER_CENTER, *panel_offset);
        let modal = egui::Modal::new(id).area(area).frame(theme::panel_frame(ctx)).backdrop_color(Color32::from_black_alpha(130));
        let mut dragged = Vec2::ZERO;
        let shown = modal.show(ctx, |ui| {
            // sensed before the dialog's own widgets, so only a drag on an empty spot or on text moves it
            let scope = ui.scope_builder(egui::UiBuilder::new().sense(Sense::drag()), |ui| match panel {
                Panel::Export(form) => panels::export_options(ui, form, settings).map(Chosen::Export),
                Panel::AfterExport(form) => panels::after_export(ui, form, settings).map(Chosen::After),
                Panel::Recode(form) => panels::recode(ui, form, settings, encoders.get(), tools, now).map(Chosen::Recode),
                Panel::Working(w) => panels::working(ui, w, now).then_some(Chosen::CancelJob),
                Panel::Done(d) => panels::done(ui, d).map(Chosen::Done),
                Panel::Fit(form) => panels::fit(ui, form, settings).map(Chosen::Fit),
                Panel::Share(form) => panels::share(ui, form, settings).map(Chosen::Share),
                Panel::Shared => panels::shared(ui, shared, &settings.catbox_userhash, seconds).map(Chosen::Shared),
            });
            if scope.response.dragged() {
                dragged = scope.response.drag_delta();
            }
            scope.inner
        });
        if dragged != Vec2::ZERO {
            // keep at least part of it on screen
            let room = ctx.content_rect().size() / 2.0 - Vec2::splat(80.0);
            *panel_offset = (*panel_offset + dragged).clamp(-room.max(Vec2::ZERO), room.max(Vec2::ZERO));
        }
        if let Panel::Working(_) = panel {
            ctx.request_repaint_after(Duration::from_millis(500));
        }
        let should_close = shown.should_close();
        shown.inner.or_else(|| {
            should_close.then(|| match panel {
                Panel::Export(_) => Some(Chosen::Export(ExportAction::Cancel)),
                Panel::AfterExport(_) => Some(Chosen::After(AfterAction::Skip)),
                Panel::Recode(_) => Some(Chosen::Recode(RecodeAction::Cancel)),
                Panel::Done(_) => Some(Chosen::Done(DoneAction::Close)),
                Panel::Fit(_) => Some(Chosen::Fit(FitChoice::Cancel)),
                Panel::Share(_) => Some(Chosen::Share(ShareChoice::Cancel)),
                Panel::Shared => Some(Chosen::Shared(SharedChoice::Close)),
                // a running job is only stopped by its Cancel button
                Panel::Working(_) => None,
            })?
        })
    }

    fn draw_toast(&mut self, ctx: &egui::Context, now: f64) {
        let Some(toast) = &self.toast else { return };
        if now >= toast.until {
            self.toast = None;
            return;
        }
        ctx.request_repaint_after(Duration::from_secs_f64(toast.until - now));
        let mut show = None;
        let glass = self.settings.glass;
        egui::Area::new(Id::unique("toast")).order(egui::Order::Tooltip).anchor(Align2::CENTER_TOP, [0.0, TOP_BAR + 12.0]).show(ctx, |ui| {
            egui::Frame::new().fill(theme::strip_fill(glass, 1.0)).corner_radius(10).inner_margin(egui::Margin::symmetric(14, 8)).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(&toast.text);
                    if let Some(path) = &toast.path {
                        if ui.link("Show in folder").clicked() {
                            show = Some(path.clone());
                        }
                    }
                });
            });
        });
        if let Some(path) = show {
            shell::show_in_folder(&path);
        }
    }

    /// Play or pause; at the end, play it again from the start.
    fn play_pause(&self, p: &Playback) {
        if !self.loaded {
            return;
        }
        if p.ended {
            self.mpv.command(&["seek", "0", "absolute+exact"]);
            self.mpv.set_flag("pause", false);
        } else {
            self.mpv.set_flag("pause", !p.paused);
        }
    }

    /// Leave fullscreen or maximized and carry on as an ordinary drag, with the window put back under the pointer
    /// at the same place across it, like dragging a maximized window's title bar in Windows.
    fn drag_out(&self, ctx: &egui::Context, rect: Rect, grab: Pos2, fullscreen: bool) {
        let Some(screen) = ctx.input(|i| i.viewport().inner_rect) else { return };
        let cursor = screen.min + grab.to_vec2();
        if fullscreen {
            ctx.send_viewport_cmd(ViewportCommand::Fullscreen(false));
        }
        if self.was_maximized {
            // Maximized (or back to it): Windows' own title-bar drag restores it under the pointer as it moves.
            // Restoring it first played the restore animation toward its old spot, then jumped to the pointer.
            ctx.send_viewport_cmd(ViewportCommand::StartDrag);
            return;
        }
        let size = self.windowed_size;
        let across = ((grab.x - rect.left()) / rect.width().max(1.0)).clamp(0.0, 1.0);
        let down = (grab.y - rect.top()).clamp(4.0, TOP_BAR - 4.0);
        ctx.send_viewport_cmd(ViewportCommand::OuterPosition(Pos2::new(cursor.x - across * size.x, cursor.y - down)));
        ctx.send_viewport_cmd(ViewportCommand::StartDrag);
    }

    fn shortcuts(&mut self, ctx: &egui::Context, p: &Playback, now: f64) {
        let pressed = |key| ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, key));
        if pressed(Key::Space) || pressed(Key::K) {
            self.play_pause(p);
        }
        if pressed(Key::ArrowRight) {
            self.mpv.command(&["seek", "5"]);
        }
        if pressed(Key::ArrowLeft) {
            self.mpv.command(&["seek", "-5"]);
        }
        if pressed(Key::ArrowUp) {
            self.mpv.set_f64("volume", (p.volume + 5.0).min(100.0));
        }
        if pressed(Key::ArrowDown) {
            self.mpv.set_f64("volume", (p.volume - 5.0).max(0.0));
        }
        if pressed(Key::M) {
            self.mpv.set_flag("mute", !p.muted);
        }
        // Enter cuts while trimming, and toggles fullscreen otherwise
        if pressed(Key::F) || (self.trim.is_none() && pressed(Key::Enter)) {
            ctx.send_viewport_cmd(ViewportCommand::Fullscreen(!p.fullscreen));
        }
        if pressed(Key::Escape) {
            if p.fullscreen {
                ctx.send_viewport_cmd(ViewportCommand::Fullscreen(false));
            } else {
                self.trim = None;
            }
        }
        if let Some(mut trim) = self.trim {
            // T marks the start, T again marks the end, and from then on T starts over from here.
            // I and O do the same as in LosslessCut.
            let mut too_short = false;
            if pressed(Key::T) {
                if trim.anchor.is_some() {
                    too_short = !trim.finish(p.position, p.duration);
                } else {
                    trim = Trim::marking(p.position, p.duration);
                }
            }
            if pressed(Key::I) {
                if trim.anchor.is_some() {
                    trim = Trim::marking(p.position, p.duration);
                } else {
                    trim.set_start(p.position);
                }
            }
            if pressed(Key::O) {
                if trim.anchor.is_some() {
                    too_short = !trim.finish(p.position, p.duration);
                } else {
                    trim.set_end(p.position, p.duration);
                }
            }
            let cut = pressed(Key::Enter);
            let options = pressed(Key::E);
            if (cut || options) && !too_short {
                // the end not marked yet: it is here
                too_short = !trim.finish(p.position, p.duration);
            }
            self.trim = Some(trim);
            if too_short {
                self.toast("Selection too short".into(), None, now);
            } else if cut {
                self.quick_cut(ctx, p.position, now);
            } else if options {
                self.open_export();
            }
        } else {
            if pressed(Key::O) {
                self.open_dialog();
            }
            if pressed(Key::T) {
                self.start_marking(ctx, p.position, p.duration);
            }
        }
    }
}

impl eframe::App for Player {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0, 0.0, 0.0, 1.0]
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.closing.store(true, Ordering::Release);
        self.mpv.free_renderer();
        if let Some(Panel::Working(w)) = &self.panel {
            w.cancel.cancel();
        }
    }

    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        for event in self.mpv.events() {
            match event {
                mpv::Event::FileLoaded => {
                    self.loaded = true;
                    self.error = None;
                }
                mpv::Event::Failed(message) => {
                    self.loaded = false;
                    self.error = Some(message);
                }
            }
        }
        if self.panel.is_none() {
            if let Some(path) = ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).find(|p| !p.as_os_str().is_empty())) {
                self.open(&path);
            }
        }

        self.take_launches(&ctx);

        let title = self.mpv.get_string("media-title").filter(|_| self.loaded).unwrap_or_else(|| "Mvp".into());
        if title != self.title {
            ctx.send_viewport_cmd(ViewportCommand::Title(title.clone()));
            self.title = title;
        }

        let (fullscreen, maximized) =
            ctx.input(|i| (i.viewport().fullscreen.unwrap_or(false), i.viewport().maximized.unwrap_or(false)));
        if !fullscreen {
            self.was_maximized = maximized;
            if !maximized {
                if let Some(outer) = ctx.input(|i| i.viewport().outer_rect) {
                    self.windowed_size = outer.size();
                }
            }
        }
        let p = Playback {
            paused: self.mpv.get_flag("pause"),
            ended: self.loaded && self.mpv.get_flag("eof-reached"),
            position: self.mpv.get_f64("time-pos").unwrap_or(0.0),
            duration: self.mpv.get_f64("duration").unwrap_or(0.0),
            volume: self.mpv.get_f64("volume").unwrap_or(100.0),
            muted: self.mpv.get_flag("mute"),
            fullscreen,
        };
        let now = ctx.input(|i| i.time);

        self.poll_job(&ctx, now);
        if let Some(kf) = self.keyframes_rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.keyframes = Some(kf);
            self.keyframes_rx = None;
        }
        self.sync_ab_loop(&ctx);
        // dragging: one exact seek at a time, always to the latest spot, so the picture shows the very frame under
        // the pointer and never falls behind a queue of seeks (keyframe seeks showed whole seconds off on replays)
        if let Some(t) = self.pending_seek {
            if self.mpv.get_flag("seeking") {
                ctx.request_repaint_after(Duration::from_millis(15));
            } else {
                self.mpv.command(&["seek", &format!("{t:.3}"), "absolute+exact"]);
                self.pending_seek = None;
            }
        }
        // while a dialog is open, keys belong to it (typing a file name must not pause the video)
        if self.panel.is_none() {
            self.shortcuts(&ctx, &p, now);
            let wheel: f32 = ctx.input(|i| i.raw.events.iter().filter_map(|e| match e { egui::Event::MouseWheel { delta, .. } => Some(delta.y), _ => None }).sum());
            if wheel != 0.0 {
                self.mpv.set_f64("volume", (p.volume + 5.0 * wheel.signum() as f64).clamp(0.0, 100.0));
                self.last_activity = now;
            }
        }
        if !self.loaded {
            self.trim = None;
        }
        if let Some(trim) = &mut self.trim {
            trim.follow(p.position, p.duration);
        }

        let pointer = ctx.input(|i| i.pointer.hover_pos());
        let input_seen = ctx.input(|i| i.pointer.any_down() || !i.keys_down.is_empty());
        if pointer != self.last_pointer || input_seen {
            self.last_activity = now;
            self.last_pointer = pointer;
        }

        let rect = ui.max_rect();

        // the video, drawn by mpv straight into the window's framebuffer
        let renderer = self.mpv.renderer();
        ui.painter().add(egui::PaintCallback {
            rect,
            callback: Arc::new(egui_glow::CallbackFn::new(move |info, _painter| {
                let [w, h] = info.screen_size_px;
                renderer.draw(w as i32, h as i32);
            })),
        });

        let idle_for = now - self.last_activity;
        let busy = self.trim.is_some() || self.panel.is_some();
        let visible = !self.loaded || p.paused || busy || self.scrub.is_some() || self.over_controls || idle_for < HIDE_AFTER;
        let alpha = ctx.animate_bool_with_time(Id::unique("chrome"), visible, 0.18);
        if visible && self.loaded && !p.paused && !busy {
            ctx.request_repaint_after(Duration::from_secs_f64((HIDE_AFTER - idle_for).max(0.05)));
        }

        // the whole window: drag to move, double-click for fullscreen, click to pause, right-click for the menu
        let background = ui.interact(rect, Id::unique("video"), Sense::click_and_drag());
        let resize = if fullscreen || maximized || !visible { None } else { pointer.and_then(|at| edge_at(rect, at)) };
        if let Some(direction) = resize {
            ctx.set_cursor_icon(resize_cursor(direction));
            if ctx.input(|i| i.pointer.primary_pressed()) {
                ctx.send_viewport_cmd(ViewportCommand::BeginResize(direction));
            }
        } else if background.drag_started() {
            let grab = ctx.input(|i| i.pointer.press_origin()).unwrap_or(rect.center());
            let on_top_bar = grab.y < rect.top() + TOP_BAR;
            if maximized || (fullscreen && on_top_bar) {
                self.drag_out(&ctx, rect, grab, fullscreen);
            } else if !fullscreen {
                ctx.send_viewport_cmd(ViewportCommand::StartDrag);
            }
        }
        // a click pauses only once it's clear no second click is coming: a double-click is for fullscreen alone
        if background.double_clicked() {
            self.pending_click = None;
            ctx.send_viewport_cmd(ViewportCommand::Fullscreen(!fullscreen));
        } else if background.clicked() && self.loaded {
            self.pending_click = Some(now);
        }
        if let Some(at) = self.pending_click {
            let wait = ctx.options(|o| o.input_options.max_double_click_delay) + 0.02;
            if now - at < wait || ctx.input(|i| i.pointer.primary_down()) {
                ctx.request_repaint_after(Duration::from_secs_f64((wait - (now - at)).max(0.01)));
            } else {
                self.pending_click = None;
                self.play_pause(&p);
            }
        }
        self.context_menu(&ctx, &background, &p);

        if !self.loaded && self.panel.is_none() {
            let painter = ui.painter();
            painter.text(rect.center(), Align2::CENTER_CENTER, "Drop a video or press O", FontId::proportional(16.0), Color32::from_gray(150));
            if let Some(error) = &self.error {
                let at = rect.center() + Vec2::new(0.0, 26.0);
                painter.text(at, Align2::CENTER_CENTER, format!("Playback failed: {error}"), FontId::proportional(13.0), theme::ERROR);
            }
        }

        if let Some(chosen) = self.draw_panel(&ctx, now) {
            self.act(&ctx, chosen, p.position, now);
        }
        self.draw_toast(&ctx, now);
        if self.settings != self.saved_settings {
            self.settings.save();
            self.saved_settings = self.settings.clone();
            self.settings_seen = Settings::modified();
        } else if now - self.settings_checked > 0.5 {
            self.settings_checked = now;
            if Settings::modified() != self.settings_seen {
                // changed in mvp Settings
                self.settings = Settings::load();
                self.saved_settings = self.settings.clone();
                self.settings_seen = Settings::modified();
                theme::apply(&ctx, self.settings.glass);
                self.apply_loop();
            }
        }

        if alpha <= 0.0 {
            // Hide the pointer only while the player is the window in use. Kept on top of another app, it would
            // vanish every time it came to rest over the video.
            if ctx.input(|i| i.focused) {
                ctx.set_cursor_icon(CursorIcon::None);
            }
            self.over_controls = false;
            return;
        }

        let top = Rect::from_min_size(rect.min, Vec2::new(rect.width(), TOP_BAR));
        let bottom = Rect::from_min_max(Pos2::new(rect.left() + 8.0, rect.bottom() - 44.0), Pos2::new(rect.right() - 8.0, rect.bottom()));
        let strip = Rect::from_min_max(Pos2::new(bottom.left() + 4.0, bottom.top() - 46.0), Pos2::new(bottom.right() - 4.0, bottom.top() - 4.0));
        self.over_controls = pointer.is_some_and(|at| top.contains(at) || bottom.contains(at) || (self.trim.is_some() && strip.contains(at)));

        self.top_bar(ui, top, alpha, maximized, fullscreen);
        self.control_bar(ui, bottom, alpha, &p);
        if self.trim.is_some() {
            self.trim_strip(ui, strip, alpha, &p);
        }
    }
}

struct Playback {
    paused: bool,
    /// played to the end and stopped on the last frame
    ended: bool,
    position: f64,
    duration: f64,
    volume: f64,
    muted: bool,
    fullscreen: bool,
}

impl Player {
    fn context_menu(&mut self, ctx: &egui::Context, background: &Response, p: &Playback) {
        let loaded = self.loaded;
        let mut choice = None;
        let on_top = &mut self.on_top;
        let loop_label = if self.trim.is_some() { "Loop selection" } else { "Loop" };
        let looping = &mut self.settings.loop_playback;
        let mut level_changed = false;
        let mut loop_changed = false;
        background.context_menu(|ui| {
            theme::menu_spacing(ui);
            if ui.add_enabled(loaded, theme::menu_item("Trim…").shortcut_text("T")).on_hover_text("Lossless cut").clicked() {
                choice = Some(MenuChoice::Trim);
            }
            if ui.add_enabled(loaded, theme::menu_item("Re-encode…")).on_hover_text("H.265, H.264, AV1, VP9").clicked() {
                choice = Some(MenuChoice::Recode);
            }
            theme::menu_separator(ui);
            if ui.add_enabled(loaded, theme::menu_item("Fit for Discord…")).on_hover_text("H.264 under 10, 50 or 100 MB").clicked() {
                choice = Some(MenuChoice::Fit);
            }
            if ui.add_enabled(loaded, theme::menu_item("Share…")).on_hover_text("Upload to Catbox or Litterbox").clicked() {
                choice = Some(MenuChoice::Share);
            }
            if ui.add(theme::menu_item("Uploads…")).clicked() {
                choice = Some(MenuChoice::SharedList);
            }
            theme::menu_separator(ui);
            if ui.add(theme::menu_item("Open…").shortcut_text("O")).clicked() {
                choice = Some(MenuChoice::Open);
            }
            loop_changed = theme::menu_check(ui, looping, loop_label).changed();
            level_changed = theme::menu_check(ui, on_top, "Always on top").changed();
        });
        if level_changed {
            let level = if self.on_top { egui::WindowLevel::AlwaysOnTop } else { egui::WindowLevel::Normal };
            ctx.send_viewport_cmd(ViewportCommand::WindowLevel(level));
        }
        if loop_changed {
            self.apply_loop();
        }
        match choice {
            Some(MenuChoice::Trim) => self.start_trim(ctx, p.position, p.duration),
            Some(MenuChoice::Recode) => self.open_recode(ctx),
            Some(MenuChoice::Fit) => self.open_fit(ctx),
            Some(MenuChoice::Share) => self.open_share(ctx),
            Some(MenuChoice::SharedList) => self.panel = Some(Panel::Shared),
            Some(MenuChoice::Open) => self.open_dialog(),
            None => {}
        }
    }

    /// The strip above the controls while trimming: the start and end, the length, and Export.
    fn trim_strip(&mut self, ui: &mut Ui, strip: Rect, alpha: f32, p: &Playback) {
        let Some(mut trim) = self.trim else { return };
        ui.painter().rect_filled(strip, 10.0, theme::strip_fill(self.settings.glass, alpha));
        let mut child = ui.new_child(
            egui::UiBuilder::new().max_rect(strip.shrink2(Vec2::new(12.0, 6.0))).layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        child.set_opacity(alpha);
        let mut export = false;
        let mut cancel = false;
        let mut cut = false;
        let marking = trim.anchor.is_some();
        child.label(egui::RichText::new("Trim").strong().color(theme::TEXT));
        child.add_space(4.0);
        if child.button(format!("Start  {}", panels::precise_time(trim.start))).on_hover_text("Set to playhead (I)").clicked() {
            trim.set_start(p.position);
        }
        if child.button(format!("End  {}", panels::precise_time(trim.end))).on_hover_text("Set to playhead (O)").clicked() {
            trim.set_end(p.position, p.duration);
        }
        if marking {
            theme::muted(&mut child, "T to set end");
        } else {
            theme::muted(&mut child, panels::length_text(trim.end - trim.start));
            if let Some(real) = self.real_cut_start(&trim) {
                child.label(egui::RichText::new(format!("Starts at {}", panels::precise_time(real))).color(theme::WARN)).on_hover_text(
                    "A lossless cut can only start on a keyframe, so it begins here. Turn on Exact frame under Export… to start on the marker (H.264 and H.265).",
                );
            }
        }
        child.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            cut = theme::primary(ui, "Cut", true).on_hover_text("Enter").clicked();
            export = theme::secondary(ui, "Export…").on_hover_text("E").clicked();
            cancel = theme::secondary(ui, "Cancel").on_hover_text("Esc").clicked();
        });
        if (cut || export) && !trim.finish(p.position, p.duration) {
            // the end was never marked and the playhead is still on the start
            cut = false;
            export = false;
        }
        self.trim = Some(trim);
        if cancel {
            self.trim = None;
        } else if cut {
            let now = ui.input(|i| i.time);
            self.quick_cut(&ui.ctx().clone(), p.position, now);
        } else if export {
            self.open_export();
        }
    }

    fn top_bar(&mut self, ui: &mut Ui, top: Rect, alpha: f32, maximized: bool, fullscreen: bool) {
        let ctx = ui.ctx().clone();
        let fg = foreground(alpha);
        scrim(ui.painter(), Rect::from_min_size(top.min, Vec2::new(top.width(), 72.0)), 0.55 * alpha, 0.0);

        let button = Vec2::new(44.0, TOP_BAR);
        let close = Rect::from_min_size(Pos2::new(top.right() - button.x, top.top()), button);
        let max = close.translate(Vec2::new(-button.x, 0.0));
        let min = max.translate(Vec2::new(-button.x, 0.0));

        let title_area = Rect::from_min_max(top.min + Vec2::new(14.0, 0.0), Pos2::new(min.left() - 8.0, top.bottom()));
        shadow_text(&ui.painter().with_clip_rect(title_area), title_area.left_center(), Align2::LEFT_CENTER, &self.title, FontId::proportional(13.0), fg);

        if fullscreen {
            return;
        }
        let close_response = ui.interact(close, Id::unique("close"), Sense::click());
        if close_response.hovered() {
            ui.painter().rect_filled(close, 0.0, Color32::from_rgb(196, 43, 28).gamma_multiply(alpha));
        }
        label(&close_response, "Close");
        let c = close.center();
        let s = 5.0;
        let stroke = Stroke::new(1.2, fg);
        ui.painter().line_segment([c - Vec2::splat(s), c + Vec2::splat(s)], stroke);
        ui.painter().line_segment([c + Vec2::new(-s, s), c + Vec2::new(s, -s)], stroke);
        if close_response.clicked() {
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }

        let max_label = if maximized { "Restore" } else { "Maximize" };
        if icon_button(ui, max, "maximize", max_label, alpha, 0.0).clicked() {
            ctx.send_viewport_cmd(ViewportCommand::Maximized(!maximized));
        }
        let box_rect = Rect::from_center_size(max.center(), Vec2::splat(9.0));
        if maximized {
            let back = box_rect.translate(Vec2::new(2.0, -2.0));
            ui.painter().line_segment([back.left_top(), back.right_top()], stroke);
            ui.painter().line_segment([back.right_top(), back.right_bottom()], stroke);
            ui.painter().rect_stroke(box_rect.translate(Vec2::new(-1.0, 1.0)), 0.0, stroke, StrokeKind::Inside);
        } else {
            ui.painter().rect_stroke(box_rect, 0.0, stroke, StrokeKind::Inside);
        }

        if icon_button(ui, min, "minimize", "Minimize", alpha, 0.0).clicked() {
            ctx.send_viewport_cmd(ViewportCommand::Minimized(true));
        }
        let m = min.center();
        ui.painter().line_segment([m - Vec2::new(5.0, 0.0), m + Vec2::new(5.0, 0.0)], stroke);
    }

    fn control_bar(&mut self, ui: &mut Ui, area: Rect, alpha: f32, p: &Playback) {
        let ctx = ui.ctx().clone();
        let fg = foreground(alpha);
        let painter = ui.painter().clone();
        // no box: a soft fade from the video into shadow keeps white text readable on bright frames
        scrim(&painter, Rect::from_min_max(Pos2::new(area.left(), area.bottom() - 96.0), area.max), 0.0, 0.6 * alpha);

        let y = area.bottom() - 22.0;
        let size = Vec2::splat(28.0);
        let stroke = Stroke::new(1.5, fg);

        // play / pause
        let play = Rect::from_center_size(Pos2::new(area.left() + 22.0, y), size);
        let play_label = if p.ended {
            "Replay (Space)"
        } else if p.paused {
            "Play (Space)"
        } else {
            "Pause (Space)"
        };
        if icon_button(ui, play, "play", play_label, alpha, 6.0).clicked() {
            self.play_pause(p);
        }
        let c = play.center();
        if p.paused {
            painter.add(Shape::convex_polygon(vec![c + Vec2::new(-4.0, -7.0), c + Vec2::new(7.0, 0.0), c + Vec2::new(-4.0, 7.0)], fg, Stroke::NONE));
        } else {
            painter.rect_filled(Rect::from_center_size(c - Vec2::new(3.5, 0.0), Vec2::new(3.0, 12.0)), 1.0, fg);
            painter.rect_filled(Rect::from_center_size(c + Vec2::new(3.5, 0.0), Vec2::new(3.0, 12.0)), 1.0, fg);
        }

        // time, in a slot sized for its widest digits so the seek bar does not twitch as numbers change
        let time = format!("{} / {}", fmt_time(p.position), fmt_time(p.duration));
        let font = FontId::proportional(12.5);
        let widest: String = time.chars().map(|ch| if ch.is_ascii_digit() { '0' } else { ch }).collect();
        let slot = painter.layout_no_wrap(widest, font.clone(), fg).size().x;
        shadow_text(&painter, Pos2::new(play.right() + 6.0, y), Align2::LEFT_CENTER, time, font, fg);

        // right side, from the edge inwards: fullscreen, volume slider, mute
        let full = Rect::from_center_size(Pos2::new(area.right() - 22.0, y), size);
        let full_label = if p.fullscreen { "Exit fullscreen (F)" } else { "Fullscreen (F)" };
        if icon_button(ui, full, "fullscreen", full_label, alpha, 6.0).clicked() {
            ctx.send_viewport_cmd(ViewportCommand::Fullscreen(!p.fullscreen));
        }
        let f = Rect::from_center_size(full.center(), Vec2::splat(12.0));
        for (corner, dx, dy) in [(f.left_top(), 1.0, 1.0), (f.right_top(), -1.0, 1.0), (f.left_bottom(), 1.0, -1.0), (f.right_bottom(), -1.0, -1.0)] {
            painter.line_segment([corner, corner + Vec2::new(4.0 * dx, 0.0)], stroke);
            painter.line_segment([corner, corner + Vec2::new(0.0, 4.0 * dy)], stroke);
        }

        let slider = Rect::from_min_max(Pos2::new(full.left() - 62.0, y - 1.5), Pos2::new(full.left() - 8.0, y + 1.5));
        let volume_response = ui.interact(slider.expand2(Vec2::new(4.0, 10.0)), Id::unique("volume"), Sense::click_and_drag());
        if volume_response.is_pointer_button_down_on() {
            if let Some(at) = volume_response.interact_pointer_pos() {
                let v = ((at.x - slider.left()) / slider.width()).clamp(0.0, 1.0) as f64 * 100.0;
                self.mpv.set_f64("volume", v.round());
                if p.muted {
                    self.mpv.set_flag("mute", false);
                }
            }
        }
        volume_response.widget_info(|| egui::WidgetInfo::slider(true, p.volume, "Volume"));
        let level = if p.muted { 0.0 } else { (p.volume / 100.0) as f32 };
        painter.rect_filled(slider, 1.5, Color32::from_white_alpha((70.0 * alpha) as u8));
        painter.rect_filled(Rect::from_min_max(slider.min, Pos2::new(slider.left() + slider.width() * level, slider.bottom())), 1.5, fg);

        let speaker = Rect::from_center_size(Pos2::new(slider.left() - 18.0, y), size);
        let mute_label = if p.muted { "Unmute (M)" } else { "Mute (M)" };
        if icon_button(ui, speaker, "mute", mute_label, alpha, 6.0).clicked() {
            self.mpv.set_flag("mute", !p.muted);
        }
        // speaker: a small box and cone, then curved waves (one or two by level), or a cross when muted
        let s = speaker.center() - Vec2::new(4.0, 0.0);
        painter.add(Shape::convex_polygon(
            vec![s + Vec2::new(-4.5, -2.5), s + Vec2::new(-1.5, -2.5), s + Vec2::new(2.5, -6.0), s + Vec2::new(2.5, 6.0), s + Vec2::new(-1.5, 2.5), s + Vec2::new(-4.5, 2.5)],
            fg,
            Stroke::NONE,
        ));
        if p.muted || p.volume <= 0.0 {
            painter.line_segment([s + Vec2::new(6.0, -3.0), s + Vec2::new(11.0, 3.0)], stroke);
            painter.line_segment([s + Vec2::new(6.0, 3.0), s + Vec2::new(11.0, -3.0)], stroke);
        } else {
            let waves = if p.volume > 50.0 { 2 } else { 1 };
            for radius in [4.5, 8.0].into_iter().take(waves) {
                painter.add(Shape::line(arc(s + Vec2::new(2.5, 0.0), radius, 0.8), stroke));
            }
        }

        // seek bar fills the space between the time and the volume
        let track = Rect::from_min_max(Pos2::new(play.right() + 6.0 + slot + 14.0, y - 1.5), Pos2::new(speaker.left() - 12.0, y + 1.5));
        if track.width() < 40.0 {
            return;
        }
        let seek = ui.interact(track.expand2(Vec2::new(6.0, 10.0)), Id::unique("seek"), Sense::click_and_drag());
        let fraction_at = |x: f32| f64::from(((x - track.left()) / track.width()).clamp(0.0, 1.0));
        if p.duration > 0.0 {
            if seek.is_pointer_button_down_on() {
                if let Some(at) = seek.interact_pointer_pos() {
                    let f = fraction_at(at.x);
                    if self.scrub.is_none() {
                        // seek on press, not release: a click lands one exact seek with no wait for the button to come up
                        self.mpv.command(&["seek", &(f * 100.0).to_string(), "absolute-percent+exact"]);
                        self.scrub = Some(f);
                        self.scrub_moved = false;
                    } else if self.scrub != Some(f) {
                        self.pending_seek = Some(f * p.duration);
                        ctx.request_repaint();
                        self.scrub = Some(f);
                        self.scrub_moved = true;
                    }
                }
            } else if let Some(f) = self.scrub.take() {
                if self.scrub_moved {
                    self.pending_seek = Some(f * p.duration);
                }
            } else if let Some(at) = seek.interact_pointer_pos().filter(|_| seek.clicked()) {
                // press and release landed in the same frame, so the press branch never ran
                self.mpv.command(&["seek", &(fraction_at(at.x) * 100.0).to_string(), "absolute-percent+exact"]);
            }
        }
        let shown = self.scrub.unwrap_or(if p.duration > 0.0 { p.position / p.duration } else { 0.0 }).clamp(0.0, 1.0);
        seek.widget_info(|| egui::WidgetInfo::slider(true, shown * 100.0, "Seek"));
        let active = seek.hovered() || self.scrub.is_some();
        let bar = if active { track.expand2(Vec2::new(0.0, 1.0)) } else { track };
        painter.rect_filled(bar, 2.0, Color32::from_white_alpha((70.0 * alpha) as u8));
        let x_of = |seconds: f64| bar.left() + bar.width() * (seconds / p.duration.max(f64::EPSILON)).clamp(0.0, 1.0) as f32;
        let filled_x = bar.left() + bar.width() * shown as f32;
        if let Some(trim) = self.trim {
            // while trimming, the kept stretch is what stands out; the playhead is a thin line
            let (xs, xe) = (x_of(trim.start), x_of(trim.end));
            painter.rect_filled(Rect::from_min_max(Pos2::new(xs, bar.top() - 2.0), Pos2::new(xe, bar.bottom() + 2.0)), 2.0, fg.gamma_multiply(0.55));
            if let Some(real) = self.real_cut_start(&trim) {
                // the bit a lossless cut adds before the marker
                let xr = x_of(real);
                painter.rect_filled(Rect::from_min_max(Pos2::new(xr, bar.top() - 2.0), Pos2::new(xs, bar.bottom() + 2.0)), 2.0, theme::WARN.gamma_multiply(0.45 * alpha));
            }
            painter.rect_filled(Rect::from_center_size(Pos2::new(filled_x, bar.center().y), Vec2::new(2.0, 14.0)), 1.0, fg);
        } else {
            painter.rect_filled(Rect::from_min_max(bar.min, Pos2::new(filled_x, bar.bottom())), 2.0, fg);
            if active {
                painter.circle_filled(Pos2::new(filled_x, bar.center().y), 5.5, fg);
            }
        }
        if active {
            if let (Some(hover), true) = (seek.hover_pos(), p.duration > 0.0) {
                let at = Pos2::new(hover.x.clamp(track.left() + 16.0, track.right() - 16.0), track.top() - 14.0);
                shadow_text(&painter, at, Align2::CENTER_CENTER, fmt_time(fraction_at(hover.x) * p.duration), FontId::proportional(12.0), fg);
            }
        }
        if self.trim.is_some() && p.duration > 0.0 {
            self.trim_handles(ui, bar, alpha, p, &fraction_at);
        }
    }

    /// The start and end markers on the seek bar. Dragging one shows the frame under it.
    fn trim_handles(&mut self, ui: &mut Ui, bar: Rect, alpha: f32, p: &Playback, fraction_at: &dyn Fn(f32) -> f64) {
        let Some(mut trim) = self.trim else { return };
        let fg = foreground(alpha);
        for (is_start, id) in [(true, "trim-start"), (false, "trim-end")] {
            let seconds = if is_start { trim.start } else { trim.end };
            let x = bar.left() + bar.width() * (seconds / p.duration).clamp(0.0, 1.0) as f32;
            let handle = ui.interact(Rect::from_center_size(Pos2::new(x, bar.center().y), Vec2::new(14.0, 26.0)), Id::unique(id), Sense::drag());
            if handle.hovered() || handle.dragged() {
                ctx_cursor(ui, CursorIcon::ResizeHorizontal);
            }
            if let Some(at) = handle.interact_pointer_pos().filter(|_| handle.dragged()) {
                let t = fraction_at(at.x) * p.duration;
                if is_start {
                    trim.set_start(t);
                } else {
                    trim.set_end(t, p.duration);
                }
                let now = if is_start { trim.start } else { trim.end };
                if now != seconds {
                    self.pending_seek = Some(now);
                    ui.ctx().request_repaint();
                }
            }
            if handle.drag_stopped() {
                let now = if is_start { trim.start } else { trim.end };
                self.pending_seek = Some(now);
            }
            let label_text = if is_start { "Trim start" } else { "Trim end" };
            handle.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Slider, true, label_text));
            let grow = if handle.hovered() || handle.dragged() { 1.0 } else { 0.0 };
            ui.painter().rect_filled(Rect::from_center_size(Pos2::new(x, bar.center().y), Vec2::new(4.0 + grow, 18.0 + 2.0 * grow)), 2.0, fg);
        }
        self.trim = Some(trim);
    }
}

fn ctx_cursor(ui: &Ui, icon: CursorIcon) {
    ui.ctx().set_cursor_icon(icon);
}

fn same_file(a: &Path, b: &Path) -> bool {
    let abs = |p: &Path| std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf()).to_string_lossy().to_lowercase();
    abs(a) == abs(b)
}

/// Points along a circular arc opening to the right, `half_angle` radians either side of horizontal.
fn arc(center: Pos2, radius: f32, half_angle: f32) -> Vec<Pos2> {
    (0..=8).map(|i| half_angle * (i as f32 / 4.0 - 1.0)).map(|a| center + radius * Vec2::new(a.cos(), a.sin())).collect()
}

/// A vertical fade to black, for legibility over video without a hard-edged box.
fn scrim(painter: &egui::Painter, rect: Rect, top_alpha: f32, bottom_alpha: f32) {
    let shade = |a: f32| Color32::from_black_alpha((a.clamp(0.0, 1.0) * 255.0) as u8);
    let mut mesh = egui::Mesh::default();
    mesh.colored_vertex(rect.left_top(), shade(top_alpha));
    mesh.colored_vertex(rect.right_top(), shade(top_alpha));
    mesh.colored_vertex(rect.left_bottom(), shade(bottom_alpha));
    mesh.colored_vertex(rect.right_bottom(), shade(bottom_alpha));
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(2, 1, 3);
    painter.add(Shape::mesh(mesh));
}

/// Text with a 1px drop shadow so it stays legible on any frame.
fn shadow_text(painter: &egui::Painter, at: Pos2, align: Align2, text: impl ToString, font: FontId, fg: Color32) {
    let text = text.to_string();
    let shadow = Color32::from_black_alpha(fg.a() / 2);
    painter.text(at + Vec2::new(0.0, 1.0), align, &text, font.clone(), shadow);
    painter.text(at, align, text, font, fg);
}

fn foreground(alpha: f32) -> Color32 {
    theme::TEXT.gamma_multiply(alpha)
}

fn label(response: &Response, text: &str) {
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, text));
}

/// A clickable area with a hover highlight, a tooltip and a screen-reader label. The caller paints the icon.
fn icon_button(ui: &Ui, rect: Rect, id: &str, text: &str, alpha: f32, rounding: f32) -> Response {
    let response = ui.interact(rect, Id::unique(id), Sense::click());
    if response.hovered() {
        ui.painter().rect_filled(rect, rounding, Color32::from_white_alpha((30.0 * alpha) as u8));
    }
    label(&response, text);
    response.on_hover_text(text)
}

fn fmt_time(seconds: f64) -> String {
    let s = seconds.max(0.0) as u64;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s % 3600 / 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

fn edge_at(window: Rect, p: Pos2) -> Option<ResizeDirection> {
    use ResizeDirection::*;
    let left = p.x - window.left() < EDGE;
    let right = window.right() - p.x < EDGE;
    let top = p.y - window.top() < EDGE;
    let bottom = window.bottom() - p.y < EDGE;
    Some(match (left, right, top, bottom) {
        (true, _, true, _) => NorthWest,
        (_, true, true, _) => NorthEast,
        (true, _, _, true) => SouthWest,
        (_, true, _, true) => SouthEast,
        (true, ..) => West,
        (_, true, ..) => East,
        (_, _, true, _) => North,
        (_, _, _, true) => South,
        _ => return None,
    })
}

fn resize_cursor(direction: ResizeDirection) -> CursorIcon {
    use ResizeDirection::*;
    match direction {
        North | South => CursorIcon::ResizeVertical,
        East | West => CursorIcon::ResizeHorizontal,
        NorthWest | SouthEast => CursorIcon::ResizeNwSe,
        NorthEast | SouthWest => CursorIcon::ResizeNeSw,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_times() {
        assert_eq!(fmt_time(0.0), "0:00");
        assert_eq!(fmt_time(252.9), "4:12");
        assert_eq!(fmt_time(3723.0), "1:02:03");
        assert_eq!(fmt_time(-3.0), "0:00");
    }

    #[test]
    fn finds_resize_edges() {
        let w = Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 450.0));
        assert_eq!(edge_at(w, Pos2::new(400.0, 200.0)), None);
        assert_eq!(edge_at(w, Pos2::new(2.0, 200.0)), Some(ResizeDirection::West));
        assert_eq!(edge_at(w, Pos2::new(798.0, 448.0)), Some(ResizeDirection::SouthEast));
        assert_eq!(edge_at(w, Pos2::new(400.0, 1.0)), Some(ResizeDirection::North));
        assert_eq!(edge_at(w, Pos2::new(1.0, 1.0)), Some(ResizeDirection::NorthWest));
    }

    #[test]
    fn same_file_ignores_case_and_relative_parts() {
        assert!(same_file(Path::new("C:/Videos/Clip.mp4"), Path::new("c:/videos/clip.MP4")));
        assert!(!same_file(Path::new("C:/Videos/a.mp4"), Path::new("C:/Videos/b.mp4")));
    }

    #[test]
    fn t_marks_the_start_then_the_end() {
        // first T at 10 s: the stretch follows the playhead while the video plays
        let mut trim = Trim::marking(10.0, 60.0);
        trim.follow(14.5, 60.0);
        assert_eq!((trim.start, trim.end, trim.anchor), (10.0, 14.5, Some(10.0)));
        // second T at 17 s: done
        assert!(trim.finish(17.0, 60.0));
        assert_eq!((trim.start, trim.end, trim.anchor), (10.0, 17.0, None));
        // once done, the playhead no longer moves it
        trim.follow(30.0, 60.0);
        assert_eq!((trim.start, trim.end), (10.0, 17.0));
    }

    #[test]
    fn marking_backwards_works_too() {
        let mut trim = Trim::marking(20.0, 60.0);
        trim.follow(12.0, 60.0);
        assert_eq!((trim.start, trim.end), (12.0, 20.0));
        assert!(trim.finish(5.0, 60.0));
        assert_eq!((trim.start, trim.end), (5.0, 20.0));
    }

    #[test]
    fn marking_the_same_spot_twice_is_refused() {
        let mut trim = Trim::marking(20.0, 60.0);
        assert!(!trim.finish(20.05, 60.0));
        assert_eq!(trim.anchor, Some(20.0));
        // and it stays a valid stretch meanwhile, even at the very end of the clip
        let mut trim = Trim::marking(60.0, 60.0);
        trim.follow(60.0, 60.0);
        assert!(trim.end - trim.start >= MIN_TRIM - 1e-9 && trim.end <= 60.0, "{trim:?}");
    }

    #[test]
    fn moving_a_mark_by_hand_stops_following() {
        let mut trim = Trim::marking(10.0, 60.0);
        trim.set_end(25.0, 60.0);
        trim.follow(40.0, 60.0);
        assert_eq!((trim.start, trim.end, trim.anchor), (10.0, 25.0, None));
    }
}
