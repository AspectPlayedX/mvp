//! The dialogs: export options, what to do after an export, re-encode, progress and the summary.
//! Each draws itself and reports what the user chose; the player acts on it.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

use eframe::egui::{self, Grid, RichText, TextEdit, Ui};
use recoder::{Canceller, CodecKey, Container, CutOptions, Tools, Tracks, CODECS};

use crate::settings::Settings;
use crate::theme::{self, ERROR, GOOD, MUTED, TEXT, WARN};
use crate::upload::{Expiry, Host, Shared};
use crate::work::{file_name, EncoderInfo, Msg};

const COLUMN: f32 = 170.0;

fn grid(id: &str) -> Grid {
    Grid::new(id).num_columns(2).spacing([24.0, 12.0]).min_col_width(COLUMN)
}

pub fn codec_combo(ui: &mut Ui, id: &str, codec: &mut CodecKey) {
    let current = codec.codec();
    egui::ComboBox::from_id_salt(id).selected_text(format!("{} · {}", current.name, current.description)).width(270.0).show_ui(ui, |ui| {
        for c in &CODECS {
            ui.selectable_value(codec, c.key, format!("{} · {}", c.name, c.description));
        }
    });
}

fn buttons_right(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    ui.add_space(6.0);
    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), add);
}

// Export options

pub struct ExportForm {
    pub source: PathBuf,
    pub start: f64,
    pub end: f64,
    pub tracks: Tracks,
    pub name: String,
    /// once the name is typed by hand, changing the format only swaps its extension
    pub name_edited: bool,
    /// export just the sound, copied into `audio_ext`
    pub audio_only: bool,
    /// e.g. ".m4a": what the source's audio fits in as it is
    pub audio_ext: &'static str,
}

impl ExportForm {
    pub fn new(source: PathBuf, start: f64, end: f64, tracks: Tracks, audio_ext: &'static str, settings: &Settings) -> Self {
        let ext = settings.container.extension(&source);
        let name = recoder::cut_file_name(&source, start, end, &ext);
        ExportForm { source, start, end, tracks, name, name_edited: false, audio_only: false, audio_ext }
    }

    fn extension(&self, settings: &Settings) -> String {
        if self.audio_only { self.audio_ext.into() } else { settings.container.extension(&self.source) }
    }

    pub fn folder(&self, settings: &Settings) -> PathBuf {
        settings.export_folder.clone().unwrap_or_else(|| self.source.parent().map(Path::to_path_buf).unwrap_or_default())
    }

    fn apply_container(&mut self, container: Container) {
        self.rename(&container.extension(&self.source));
    }

    /// Give the name a new extension, or the whole default name when it wasn't typed by hand.
    fn rename(&mut self, ext: &str) {
        if self.name_edited {
            let stem = Path::new(&self.name).file_stem().unwrap_or_default().to_string_lossy().into_owned();
            self.name = format!("{stem}{ext}");
        } else {
            self.name = recoder::cut_file_name(&self.source, self.start, self.end, &ext);
        }
    }

    fn name_problem(&self) -> Option<&'static str> {
        let name = self.name.trim();
        if name.is_empty() {
            Some("Name required")
        } else if name.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|']) {
            Some("Invalid characters: \\ / : * ? \" < > |")
        } else {
            None
        }
    }
}

pub enum ExportAction {
    Cancel,
    Export(CutOptions),
}

pub fn export_options(ui: &mut Ui, form: &mut ExportForm, settings: &mut Settings) -> Option<ExportAction> {
    let mut action = None;
    ui.set_width(560.0);
    theme::title(ui, "Export");
    let kind = match (form.audio_only, settings.exact_cut) {
        (true, _) => "audio only, lossless",
        (false, true) => "exact start, rest lossless",
        (false, false) => "lossless",
    };
    theme::muted(ui, format!("{} – {} · {} · {kind}", precise_time(form.start), precise_time(form.end), length_text(form.end - form.start)));
    ui.add_space(6.0);

    grid("export").show(ui, |ui| {
        ui.label("Audio only");
        let has_audio = form.tracks.audio > 0;
        let what = format!("Just the sound, as {}", form.audio_ext.trim_start_matches('.'));
        let toggled = ui.add_enabled_ui(has_audio, |ui| theme::check(ui, &mut form.audio_only, what)).inner.changed();
        if toggled {
            form.rename(&form.extension(settings));
        }
        ui.end_row();

        if form.audio_only {
            ui.label("Tracks");
            ui.label(format!("{} audio of {}", form.tracks.audio, form.tracks.total())).on_hover_text("Copied as they are, without re-encoding");
            ui.end_row();
        } else {
            ui.label("Format");
            let before = settings.container;
            egui::ComboBox::from_id_salt("container").selected_text(settings.container.label(&form.source)).width(270.0).show_ui(ui, |ui| {
                for c in Container::ALL {
                    ui.selectable_value(&mut settings.container, c, c.label(&form.source));
                }
            });
            if settings.container != before {
                form.apply_container(settings.container);
            }
            ui.end_row();

            let ext = settings.container.extension(&form.source);
            ui.label("Tracks");
            let kept = form.tracks.kept(&ext);
            let note = if kept < form.tracks.total() { "Subtitle and data tracks need mkv" } else { "All tracks copied" };
            ui.label(format!("{kept} of {}", form.tracks.total())).on_hover_text(note);
            ui.end_row();
        }

        ui.label("Folder");
        ui.horizontal(|ui| {
            let folder = form.folder(settings);
            let full = folder.to_string_lossy().into_owned();
            let shown = shorten_path(&full, 46);
            if ui.link(RichText::new(&shown).color(TEXT)).on_hover_text(format!("{full}\nClick to change")).clicked() {
                if let Some(picked) = rfd::FileDialog::new().set_directory(&folder).pick_folder() {
                    settings.export_folder = Some(picked);
                }
            }
            if settings.export_folder.is_some() && ui.small_button("×").on_hover_text("Reset to source folder").clicked() {
                settings.export_folder = None;
            }
        });
        ui.end_row();

        ui.label("File name");
        let edit = ui.add(TextEdit::singleline(&mut form.name).desired_width(330.0));
        if edit.changed() {
            form.name_edited = true;
        }
        ui.end_row();

        if !form.audio_only {
            ui.label("Start");
            theme::check(ui, &mut settings.exact_cut, "Exact frame")
                .on_hover_text("Re-encodes the second or so up to the next keyframe; the rest is still copied losslessly. H.264 and H.265 only: other videos start at the keyframe before.");
            ui.end_row();
        }

        ui.label("Overwrite");
        theme::check(ui, &mut settings.overwrite, "");
        ui.end_row();
    });

    if settings.overwrite {
        ui.label(RichText::new("Existing files will be replaced").color(WARN));
    }
    let problem = form.name_problem();
    if let Some(problem) = problem {
        ui.label(RichText::new(problem).color(ERROR));
    }

    buttons_right(ui, |ui| {
        if theme::primary(ui, "Export", problem.is_none()).clicked() {
            action = Some(ExportAction::Export(CutOptions {
                source: form.source.clone(),
                target: form.folder(settings).join(form.name.trim()),
                start: form.start,
                end: form.end,
                overwrite: settings.overwrite,
                exact: settings.exact_cut,
                audio_only: form.audio_only,
            }));
        }
        if theme::secondary(ui, "Cancel").clicked() {
            action = Some(ExportAction::Cancel);
        }
    });
    action
}

/// What Export would save with the settings last used, without asking: Enter while trimming.
pub fn quick_cut(source: &Path, start: f64, end: f64, settings: &Settings) -> CutOptions {
    let ext = settings.container.extension(source);
    let folder = settings.export_folder.clone().unwrap_or_else(|| source.parent().map(Path::to_path_buf).unwrap_or_default());
    CutOptions {
        source: source.to_path_buf(),
        target: folder.join(recoder::cut_file_name(source, start, end, &ext)),
        start,
        end,
        overwrite: settings.overwrite,
        exact: settings.exact_cut,
        audio_only: false,
    }
}

// After an export

pub struct AfterExport {
    pub source: PathBuf,
    pub exported: PathBuf,
    pub size: String,
}

pub enum AfterAction {
    Skip,
    Continue,
    ShowInFolder,
}

pub fn after_export(ui: &mut Ui, form: &AfterExport, settings: &mut Settings) -> Option<AfterAction> {
    let mut action = None;
    ui.set_width(520.0);
    theme::title(ui, "Exported");
    ui.horizontal(|ui| {
        ui.label(RichText::new(format!("{} · {}", file_name(&form.exported), form.size)).color(GOOD));
        if ui.link("Show in folder").clicked() {
            action = Some(AfterAction::ShowInFolder);
        }
    });
    ui.add_space(4.0);
    theme::check(ui, &mut settings.trash_original, format!("Recycle original ({})", file_name(&form.source)));
    ui.indent("delete", |ui| {
        ui.add_enabled_ui(settings.trash_original, |ui| theme::check(ui, &mut settings.delete_if_trash_fails, "Delete permanently if recycling fails"));
    });
    // an audio-only export has no picture to re-encode
    let video = recoder::is_video_path(&form.exported);
    if video {
        ui.add_space(4.0);
        theme::check(ui, &mut settings.convert_after_export, "Re-encode clip");
        ui.indent("convert", |ui| {
            ui.add_enabled_ui(settings.convert_after_export, |ui| {
                codec_combo(ui, "after-codec", &mut settings.codec);
                theme::muted(ui, format!("{} · {}", recoder::quality_word(settings.quality), if settings.hardware { "GPU" } else { "CPU" }));
            });
        });
    }

    let chosen = settings.trash_original || (video && settings.convert_after_export);
    buttons_right(ui, |ui| {
        if theme::primary(ui, "Continue", chosen).clicked() {
            action = Some(AfterAction::Continue);
        }
        if theme::secondary(ui, "Skip").clicked() {
            action = Some(AfterAction::Skip);
        }
    });
    action
}

// Re-encode

pub struct RecodeForm {
    pub source: PathBuf,
    /// e.g. "h264, 312.4 MB"
    pub detail: String,
    /// the original's size in bytes, to compare the estimate with
    pub size: u64,
    pub estimate: SizeEstimate,
}

/// The output size for the current settings, worked out in the background by a short test encode.
#[derive(Default)]
pub struct SizeEstimate {
    key: Option<(CodecKey, u8, &'static str)>,
    changed_at: f64,
    rx: Option<Receiver<Result<u64, String>>>,
    result: Option<Result<u64, String>>,
}

/// Settings must sit still this long before a test encode starts, so dragging the slider doesn't start one per step.
const ESTIMATE_AFTER: f64 = 0.4;

fn size_estimate(ui: &mut Ui, form: &mut RecodeForm, tools: &Tools, key: (CodecKey, u8, &'static str), ready: bool, now: f64) {
    let e = &mut form.estimate;
    if e.key != Some(key) {
        // shortcut: a superseded test encode is left to finish and its answer dropped; cancel it if they ever pile up
        *e = SizeEstimate { key: Some(key), changed_at: now, ..Default::default() };
    }
    if let Some(answer) = e.rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
        e.result = Some(answer);
        e.rx = None;
    }
    if e.result.is_none() && e.rx.is_none() && ready {
        let wait = ESTIMATE_AFTER - (now - e.changed_at);
        if wait > 0.0 {
            ui.ctx().request_repaint_after(Duration::from_secs_f64(wait));
        } else {
            let (tx, rx) = mpsc::channel();
            let (ctx, tools, source) = (ui.ctx().clone(), tools.clone(), form.source.clone());
            std::thread::spawn(move || {
                let _ = tx.send(recoder::estimate_size(&tools, &source, key.0, key.1, key.2));
                ctx.request_repaint();
            });
            e.rx = Some(rx);
        }
    }
    match &e.result {
        None => {
            ui.spinner();
            theme::muted(ui, "Estimating…");
        }
        Some(Ok(bytes)) => {
            ui.label(format!("~{}", recoder::human_size(*bytes)));
            if form.size > 0 {
                let change = (*bytes as f64 / form.size as f64 - 1.0) * 100.0;
                let text = if change < 0.0 { format!("{:.0}% smaller", -change) } else { format!("{change:.0}% larger") };
                ui.label(RichText::new(text).color(if change < 0.0 { GOOD } else { WARN }));
            }
        }
        Some(Err(reason)) => {
            theme::muted(ui, "Unknown").on_hover_text(reason);
        }
    }
}

pub enum RecodeAction {
    Cancel,
    Convert,
}

pub fn recode(ui: &mut Ui, form: &mut RecodeForm, settings: &mut Settings, encoders: Option<&EncoderInfo>, tools: &Tools, now: f64) -> Option<RecodeAction> {
    let mut action = None;
    ui.set_width(560.0);
    theme::title(ui, "Re-encode");
    theme::muted(ui, format!("{} · {}", file_name(&form.source), form.detail));
    ui.add_space(6.0);

    let codec = settings.codec.codec();
    let listed: &[String] = encoders.map_or(&[], |e| &e.listed);
    let offered = recoder::offered_hardware(codec, listed, cfg!(windows));
    let pool: &[String] = encoders.map_or(&[], |e| &e.usable);
    let encoder = recoder::pick_encoder(codec, settings.hardware && !offered.is_empty(), pool);

    grid("recode").show(ui, |ui| {
        ui.label("Codec");
        ui.horizontal(|ui| {
            codec_combo(ui, "recode-codec", &mut settings.codec);
            if encoders.is_some() {
                theme::muted(ui, encoder).on_hover_text("Encoder");
            }
        });
        ui.end_row();

        ui.label("Quality");
        ui.horizontal(|ui| {
            ui.add(egui::Slider::new(&mut settings.quality, 0..=100).show_value(false).trailing_fill(true));
            theme::muted(ui, recoder::quality_word(settings.quality));
        });
        ui.end_row();

        ui.label("Hardware");
        ui.horizontal(|ui| {
            ui.add_enabled_ui(encoders.is_none() || !offered.is_empty(), |ui| theme::check(ui, &mut settings.hardware, "GPU"));
            match encoders {
                None => {
                    ui.spinner();
                    theme::muted(ui, "Detecting…");
                }
                Some(info) => match offered.first() {
                    None => {
                        theme::muted(ui, "Unavailable for this codec");
                    }
                    Some(best) if info.usable.iter().any(|u| u == best) => {
                        let text = if settings.hardware { format!("Ready ({best})") } else { format!("Available ({best})") };
                        ui.label(RichText::new(text).color(if settings.hardware { GOOD } else { MUTED }));
                    }
                    Some(best) => {
                        let reason = info.reasons.get(*best).cloned().unwrap_or_default();
                        ui.label(RichText::new("Unavailable, using CPU").color(ERROR)).on_hover_text(reason);
                    }
                },
            }
        });
        ui.end_row();

        ui.label("Size");
        ui.horizontal(|ui| size_estimate(ui, form, tools, (settings.codec, settings.quality, encoder), encoders.is_some(), now));
        ui.end_row();

        ui.label("Output");
        egui::ComboBox::from_id_salt("recode-output")
            .selected_text(if settings.replace_original { "Replace original" } else { "Next to original" })
            .width(270.0)
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut settings.replace_original, false, "Next to original");
                ui.selectable_value(&mut settings.replace_original, true, "Replace original");
            });
        ui.end_row();
    });
    if settings.replace_original {
        ui.label(RichText::new("Original is deleted after a successful conversion").color(WARN));
    }

    buttons_right(ui, |ui| {
        if theme::primary(ui, "Convert", true).clicked() {
            action = Some(RecodeAction::Convert);
        }
        if theme::secondary(ui, "Cancel").clicked() {
            action = Some(RecodeAction::Cancel);
        }
    });
    action
}

// Progress

/// What to do with the player once a job is over.
pub enum Then {
    /// the cut is done: ask what's next
    AfterCut { source: PathBuf },
    /// show the summary; if playback was stopped so files could be replaced, load something again
    Summary { title: String, reload: Option<Reload> },
    /// a copy made to fit under a size
    Fitted,
    /// an upload: keep it in the list and put its link on the clipboard
    Shared,
    /// a Catbox upload taken down: drop it from the list
    Deleted { url: String },
}

pub struct Reload {
    pub original: PathBuf,
    /// where to continue playing
    pub resume: f64,
    /// play the job's result instead of the original
    pub prefer_result: bool,
}

pub struct Working {
    pub title: String,
    pub file: String,
    pub fraction: Option<f64>,
    pub encoder: String,
    /// when the current step began, for the time-left guess
    pub stage_started: f64,
    pub notes: Vec<String>,
    pub error: Option<String>,
    pub cancel: Canceller,
    pub rx: Receiver<Msg>,
    pub then: Then,
    pub uploaded: Option<Shared>,
}

impl Working {
    pub fn new(rx: Receiver<Msg>, cancel: Canceller, then: Then, now: f64) -> Self {
        Working {
            title: "Starting".into(),
            file: String::new(),
            fraction: None,
            encoder: String::new(),
            stage_started: now,
            notes: Vec::new(),
            error: None,
            cancel,
            rx,
            then,
            uploaded: None,
        }
    }
}

/// Returns true when Cancel was pressed.
pub fn working(ui: &mut Ui, w: &Working, now: f64) -> bool {
    ui.set_width(460.0);
    theme::title(ui, &format!("{}…", w.title));
    theme::muted(ui, &w.file);
    ui.add_space(4.0);
    match w.fraction {
        Some(f) => {
            ui.add(egui::ProgressBar::new(f as f32).desired_height(6.0).fill(TEXT).corner_radius(3));
        }
        None => {
            ui.spinner();
        }
    }
    let mut detail = Vec::new();
    if let Some(f) = w.fraction {
        detail.push(format!("{:.0}%", f * 100.0));
    }
    if !w.encoder.is_empty() {
        detail.push(w.encoder.clone());
    }
    if let Some(left) = recoder::estimate(now - w.stage_started, w.fraction) {
        detail.push(format!("{} left", recoder::clock(left)));
    }
    theme::muted(ui, detail.join(" · "));
    let mut cancel = false;
    buttons_right(ui, |ui| {
        cancel = theme::secondary(ui, "Cancel").clicked();
    });
    cancel
}

// Summary

pub struct Done {
    pub title: String,
    pub notes: Vec<String>,
    pub error: Option<String>,
    pub result: Option<PathBuf>,
    /// the player is already showing the result
    pub playing_result: bool,
    /// a shared clip's link, already on the clipboard
    pub link: Option<String>,
    /// offer to put the result file itself on the clipboard (for dropping into Discord)
    pub copy_file: bool,
}

pub enum DoneAction {
    Close,
    Play(PathBuf),
    ShowInFolder(PathBuf),
    CopyFile(PathBuf),
    CopyLink(String),
    OpenLink(String),
}

pub fn done(ui: &mut Ui, d: &Done) -> Option<DoneAction> {
    let mut action = None;
    ui.set_width(480.0);
    theme::title(ui, &d.title);
    for note in &d.notes {
        ui.label(RichText::new(note).color(GOOD));
    }
    if let Some(error) = &d.error {
        ui.label(RichText::new(error).color(ERROR));
    }
    if let Some(link) = &d.link {
        ui.add_space(4.0);
        egui::Frame::new().fill(egui::Color32::from_gray(14)).corner_radius(6).inner_margin(egui::Margin::symmetric(10, 8)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.add(egui::Label::new(RichText::new(link).monospace().size(14.0).color(TEXT)).selectable(true));
        });
        theme::muted(ui, "Link copied");
    }
    buttons_right(ui, |ui| {
        if theme::primary(ui, "Close", true).clicked() {
            action = Some(DoneAction::Close);
        }
        if let Some(link) = &d.link {
            if theme::secondary(ui, "Open").clicked() {
                action = Some(DoneAction::OpenLink(link.clone()));
            }
            if theme::secondary(ui, "Copy link").clicked() {
                action = Some(DoneAction::CopyLink(link.clone()));
            }
        }
        if let Some(result) = d.result.as_ref().filter(|r| r.exists() && d.copy_file) {
            if theme::secondary(ui, "Copy file").on_hover_text("Copy to clipboard").clicked() {
                action = Some(DoneAction::CopyFile(result.clone()));
            }
        }
        if let Some(result) = d.result.as_ref().filter(|r| r.exists()) {
            if !d.playing_result && theme::secondary(ui, "Play").clicked() {
                action = Some(DoneAction::Play(result.clone()));
            }
            if theme::secondary(ui, "Show in folder").clicked() {
                action = Some(DoneAction::ShowInFolder(result.clone()));
            }
        }
    });
    action
}

// Fit for Discord

/// The sizes offered, with what each is for.
pub const FIT_SIZES: [(u64, &str); 3] = [
    (10, "Free upload limit"),
    (50, "Nitro Basic"),
    (100, "Link embed limit"),
];

pub struct FitForm {
    pub source: PathBuf,
    pub probe: recoder::FitSource,
    /// "Custom" picked for the resolution or frame rate, which shows a number to set
    custom_height: bool,
    custom_fps: bool,
}

impl FitForm {
    pub fn new(source: PathBuf, probe: recoder::FitSource, settings: &Settings) -> Self {
        let custom_height = settings.fit_height.is_some_and(|h| !recoder::FIT_HEIGHTS.contains(&h));
        let custom_fps = settings.fit_fps.is_some_and(|f| !recoder::FIT_FPS.contains(&f));
        FitForm { source, probe, custom_height, custom_fps }
    }

    /// The saved choices this clip can take. A 1440p choice on a 1080p clip is Auto here, and stays saved for the next clip.
    pub fn prefs(&self, settings: &Settings) -> recoder::FitPrefs {
        let height = settings.fit_height.filter(|h| *h <= self.probe.height());
        let fps = settings.fit_fps.filter(|f| (*f as f64) <= self.probe.fps() + 0.5);
        recoder::FitPrefs { height, fps, fast: settings.fit_fast }
    }
}

pub enum FitChoice {
    Cancel,
    Fit,
    /// it already fits: put the original on the clipboard instead
    CopyOriginal,
}

fn clarity_color(c: recoder::Clarity) -> egui::Color32 {
    match c {
        recoder::Clarity::Sharp => GOOD,
        recoder::Clarity::Clear => TEXT,
        recoder::Clarity::Soft => WARN,
        recoder::Clarity::Blurry => ERROR,
    }
}

/// "720p · clear", for the resolution and frame rate lists
fn option_text(plan: &recoder::FitPlan, what: impl Fn(&recoder::Encoding) -> String) -> String {
    match &plan.action {
        recoder::FitAction::Encode(e) => format!("{} · {}", what(e), e.clarity.word()),
        _ => String::new(),
    }
}

fn plan_line(ui: &mut Ui, plan: &recoder::FitPlan, mb: u64) {
    match &plan.action {
        recoder::FitAction::AlreadyFits => {
            ui.label(RichText::new("Already fits").color(GOOD));
        }
        recoder::FitAction::Remux => {
            ui.label(RichText::new("Fits · remux to mp4, lossless").color(GOOD));
        }
        recoder::FitAction::Encode(e) => {
            let hint = match e.clarity {
                recoder::Clarity::Sharp => "Near original",
                recoder::Clarity::Clear => "Good detail",
                recoder::Clarity::Soft => "Detail loss in motion",
                recoder::Clarity::Blurry => "Heavy blur. Trim or lower the resolution",
            };
            ui.label(RichText::new(format!("{} · {}", e.describe(), e.clarity.word())).color(clarity_color(e.clarity))).on_hover_text(hint);
        }
        recoder::FitAction::TooLong { needed_mb } => {
            ui.label(RichText::new(format!("Too long for {mb} MB. Trim or choose {needed_mb} MB+")).color(ERROR));
        }
    }
}

pub fn fit(ui: &mut Ui, form: &mut FitForm, settings: &mut Settings) -> Option<FitChoice> {
    let mut action = None;
    ui.set_width(600.0);
    theme::title(ui, "Fit for Discord");
    theme::muted(ui, format!(
        "{} · {} · {}",
        file_name(&form.source),
        recoder::human_size(form.probe.size()),
        length_text(form.probe.duration())
    ));
    ui.add_space(6.0);

    if !FIT_SIZES.iter().any(|(mb, _)| *mb == settings.fit_mb) {
        settings.fit_mb = FIT_SIZES[0].0;
    }
    let target = settings.fit_mb * 1_000_000;
    let source_height = form.probe.height();
    let source_fps = form.probe.fps();
    let heights: Vec<u32> = recoder::FIT_HEIGHTS.into_iter().filter(|h| *h <= source_height).collect();
    let rates: Vec<u32> = recoder::FIT_FPS.into_iter().filter(|f| (*f as f64) <= source_fps + 0.5).collect();
    let prefs = form.prefs(settings);
    let plan = form.probe.plan(target, prefs);
    let encoding = match &plan.action {
        recoder::FitAction::Encode(e) => Some(*e),
        _ => None,
    };

    grid("fit").show(ui, |ui| {
        ui.label("Size limit");
        ui.vertical(|ui| {
            for (mb, what) in FIT_SIZES {
                ui.horizontal(|ui| {
                    ui.radio_value(&mut settings.fit_mb, mb, format!("{mb} MB"));
                    theme::muted(ui, what);
                });
            }
        });
        ui.end_row();

        if encoding.is_some() {
            ui.label("Resolution");
            ui.horizontal(|ui| {
                let auto = option_text(&form.probe.plan(target, recoder::FitPrefs { height: None, ..prefs }), |e| format!("{}p", e.height));
                let shown = match (form.custom_height, prefs.height) {
                    (true, _) => option_text(&plan, |_| "Custom".into()),
                    (false, None) => format!("Auto ({auto})"),
                    (false, Some(h)) => option_text(&plan, |_| format!("{h}p")),
                };
                let (mut chosen, mut custom) = (prefs.height, form.custom_height);
                egui::ComboBox::from_id_salt("fit-height").selected_text(shown).width(220.0).show_ui(ui, |ui| {
                    if ui.selectable_label(!custom && chosen.is_none(), format!("Auto ({auto})")).clicked() {
                        (chosen, custom) = (None, false);
                    }
                    for h in &heights {
                        let text = option_text(&form.probe.plan(target, recoder::FitPrefs { height: Some(*h), ..prefs }), |_| format!("{h}p"));
                        if ui.selectable_label(!custom && chosen == Some(*h), text).clicked() {
                            (chosen, custom) = (Some(*h), false);
                        }
                    }
                    if ui.selectable_label(custom, "Custom").clicked() {
                        // start from what it would use now
                        (chosen, custom) = (chosen.or(encoding.map(|e| e.height)), true);
                    }
                });
                if custom {
                    let mut h = chosen.unwrap_or(source_height);
                    ui.add(egui::DragValue::new(&mut h).range(144.min(source_height)..=source_height).speed(4).suffix("p"))
                        .on_hover_text("Drag or type a height; the width follows the video's shape");
                    // encoders need even sizes
                    chosen = Some(h - h % 2);
                }
                form.custom_height = custom;
                if chosen != prefs.height {
                    settings.fit_height = chosen;
                }
            });
            ui.end_row();

            ui.label("Frame rate");
            ui.horizontal(|ui| {
                let auto = option_text(&form.probe.plan(target, recoder::FitPrefs { fps: None, ..prefs }), |e| format!("{} fps", e.fps.round()));
                let shown = match (form.custom_fps, prefs.fps) {
                    (true, _) => option_text(&plan, |_| "Custom".into()),
                    (false, None) => format!("Auto ({auto})"),
                    (false, Some(f)) => option_text(&plan, |_| format!("{f} fps")),
                };
                let (mut chosen, mut custom) = (prefs.fps, form.custom_fps);
                egui::ComboBox::from_id_salt("fit-fps").selected_text(shown).width(220.0).show_ui(ui, |ui| {
                    if ui.selectable_label(!custom && chosen.is_none(), format!("Auto ({auto})")).clicked() {
                        (chosen, custom) = (None, false);
                    }
                    for f in &rates {
                        let text = option_text(&form.probe.plan(target, recoder::FitPrefs { fps: Some(*f), ..prefs }), |_| format!("{f} fps"));
                        if ui.selectable_label(!custom && chosen == Some(*f), text).clicked() {
                            (chosen, custom) = (Some(*f), false);
                        }
                    }
                    if ui.selectable_label(custom, "Custom").clicked() {
                        (chosen, custom) = (chosen.or(encoding.map(|e| e.fps.round() as u32)), true);
                    }
                });
                if custom {
                    let most = (source_fps.round() as u32).max(1);
                    let mut f = chosen.unwrap_or(most);
                    ui.add(egui::DragValue::new(&mut f).range(1..=most).speed(0.5).suffix(" fps")).on_hover_text("Drag or type a frame rate");
                    chosen = Some(f);
                }
                form.custom_fps = custom;
                if chosen != prefs.fps {
                    settings.fit_fps = chosen;
                }
            });
            ui.end_row();
        }

        ui.label("Result");
        ui.vertical(|ui| {
            plan_line(ui, &plan, settings.fit_mb);
            // when 1080p didn't make it, say how long a clip can be and still get it
            if let Some(e) = encoding {
                if prefs.height.is_none() && e.height < 1080.min(source_height) {
                    let secs = form.probe.clear_up_to(target, 1080, 24, prefs.fast).floor();
                    if secs >= 3.0 {
                        theme::muted(ui, format!("≤ {secs:.0} s keeps 1080p"));
                    }
                }
            }
        });
        ui.end_row();

        if encoding.is_some() {
            ui.label("Speed");
            ui.vertical(|ui| {
                theme::check(ui, &mut settings.fit_fast, "GPU");
                theme::muted(ui, if settings.fit_fast { "Faster, slightly softer" } else { "CPU: sharpest, slower" });
            });
            ui.end_row();
        }
    });

    buttons_right(ui, |ui| match plan.action {
        recoder::FitAction::AlreadyFits => {
            if theme::primary(ui, "Copy file", true).on_hover_text("Copy to clipboard").clicked() {
                action = Some(FitChoice::CopyOriginal);
            }
            if theme::secondary(ui, "Cancel").clicked() {
                action = Some(FitChoice::Cancel);
            }
        }
        _ => {
            let possible = !matches!(plan.action, recoder::FitAction::TooLong { .. });
            if theme::primary(ui, "Fit", possible).clicked() {
                action = Some(FitChoice::Fit);
            }
            if theme::secondary(ui, "Cancel").clicked() {
                action = Some(FitChoice::Cancel);
            }
        }
    });
    action
}

// Share

/// Discord shows a player for linked videos up to about this size, and a plain link above it.
pub const EMBED_BYTES: u64 = 100_000_000;

pub struct ShareForm {
    pub source: PathBuf,
    pub probe: recoder::FitSource,
}

pub enum ShareChoice {
    Cancel,
    Upload,
}

pub fn share(ui: &mut Ui, form: &ShareForm, settings: &mut Settings) -> Option<ShareChoice> {
    let mut action = None;
    ui.set_width(560.0);
    theme::title(ui, "Share");
    theme::muted(ui, format!("{} · {}", file_name(&form.source), recoder::human_size(form.probe.size())));
    ui.add_space(6.0);

    let plan = form.probe.plan(EMBED_BYTES, recoder::FitPrefs { fast: settings.fit_fast, ..Default::default() });
    let needs_fitting = !matches!(plan.action, recoder::FitAction::AlreadyFits);
    let expiry = match settings.share_host {
        Host::Litterbox(e) => e,
        Host::Catbox => Expiry::Day,
    };
    grid("share").show(ui, |ui| {
        ui.label("Host");
        ui.vertical(|ui| {
            ui.horizontal(|ui| {
                ui.radio_value(&mut settings.share_host, Host::Catbox, "Catbox");
                theme::muted(ui, "permanent · 200 MB max");
            });
            ui.horizontal(|ui| {
                let litter = matches!(settings.share_host, Host::Litterbox(_));
                if ui.radio(litter, "Litterbox").clicked() && !litter {
                    settings.share_host = Host::Litterbox(expiry);
                }
                theme::muted(ui, "expires after");
                ui.add_enabled_ui(litter, |ui| {
                    let mut chosen = expiry;
                    egui::ComboBox::from_id_salt("expiry").selected_text(chosen.label()).width(90.0).show_ui(ui, |ui| {
                        for e in Expiry::ALL {
                            ui.selectable_value(&mut chosen, e, e.label());
                        }
                    });
                    if litter && chosen != expiry {
                        settings.share_host = Host::Litterbox(chosen);
                    }
                });
                theme::muted(ui, "1 GB max");
            });
        });
        ui.end_row();

        ui.label("Embed");
        ui.vertical(|ui| {
            ui.add_enabled_ui(needs_fitting, |ui| theme::check(ui, &mut settings.share_fit_first, "Shrink under 100 MB"));
            if needs_fitting && settings.share_fit_first {
                plan_line(ui, &plan, EMBED_BYTES / 1_000_000);
            } else if !needs_fitting {
                theme::muted(ui, "Not needed");
            }
        });
        ui.end_row();

        if settings.share_host == Host::Catbox {
            ui.label("Userhash");
            ui.vertical(|ui| {
                ui.add(TextEdit::singleline(&mut settings.catbox_userhash).password(true).desired_width(260.0).hint_text("optional"));
                theme::muted(ui, "Enables deleting uploads");
            });
            ui.end_row();
        }
    });
    settings.catbox_userhash.retain(|c| c.is_ascii_alphanumeric());

    let fitting = needs_fitting && settings.share_fit_first;
    let too_long = fitting && matches!(plan.action, recoder::FitAction::TooLong { .. });
    let sent_size = if fitting && matches!(plan.action, recoder::FitAction::Encode(_)) { EMBED_BYTES.min(form.probe.size()) } else { form.probe.size() };
    let too_big = sent_size > settings.share_host.max_bytes();
    if too_big {
        ui.label(RichText::new(format!("Over the {} limit ({})", settings.share_host.name(), recoder::human_size(settings.share_host.max_bytes()))).color(ERROR));
    } else if !fitting && form.probe.size() > EMBED_BYTES {
        ui.label(RichText::new("Over 100 MB: Discord shows a link, not a player").color(WARN));
    } else if !fitting && !form.probe.plays_everywhere() {
        ui.label(RichText::new("Not H.264 mp4: may not play in Discord").color(WARN));
    }
    theme::muted(ui, "Public link");

    buttons_right(ui, |ui| {
        if theme::primary(ui, "Upload", !too_big && !too_long).clicked() {
            action = Some(ShareChoice::Upload);
        }
        if theme::secondary(ui, "Cancel").clicked() {
            action = Some(ShareChoice::Cancel);
        }
    });
    action
}

// What was shared

pub enum SharedChoice {
    Close,
    Copy(String),
    Open(String),
    Delete(String),
    Forget(String),
}

fn ago(seconds: i64) -> String {
    let s = seconds.max(0);
    match s {
        0..=59 => "just now".into(),
        60..=3599 => format!("{} min ago", s / 60),
        3600..=86_399 => format!("{} h ago", s / 3600),
        _ => format!("{} days ago", s / 86_400),
    }
}

fn left(seconds: i64) -> String {
    match seconds {
        ..=0 => "expired".into(),
        1..=3599 => format!("expires in {} min", (seconds + 59) / 60),
        _ => format!("expires in {} h", (seconds + 3599) / 3600),
    }
}

pub fn shared(ui: &mut Ui, list: &[Shared], userhash: &str, now: u64) -> Option<SharedChoice> {
    let mut action = None;
    ui.set_width(600.0);
    theme::title(ui, "Uploads");
    if list.is_empty() {
        theme::muted(ui, "No uploads");
    }
    egui::ScrollArea::vertical().max_height(360.0).show(ui, |ui| {
        for item in list.iter().rev() {
            let expires = item.expires_in(now);
            let gone = expires.is_some_and(|s| s <= 0);
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(RichText::new(&item.name).color(if gone { MUTED } else { TEXT }));
                    let mut info = vec![item.host.name().to_string(), ago(now as i64 - item.at as i64), recoder::human_size(item.size)];
                    if let Some(s) = expires {
                        info.push(left(s));
                    }
                    theme::muted(ui, info.join(" · ")).on_hover_text(&item.url);
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let can_delete = item.host == Host::Catbox && !userhash.is_empty();
                    if can_delete {
                        if ui.button("Delete").on_hover_text("Delete from Catbox").clicked() {
                            action = Some(SharedChoice::Delete(item.url.clone()));
                        }
                    } else if ui.button("Forget").on_hover_text("Remove from list; stays online").clicked() {
                        action = Some(SharedChoice::Forget(item.url.clone()));
                    }
                    if !gone {
                        if ui.button("Open").clicked() {
                            action = Some(SharedChoice::Open(item.url.clone()));
                        }
                        if ui.button("Copy link").clicked() {
                            action = Some(SharedChoice::Copy(item.url.clone()));
                        }
                    }
                });
            });
            ui.separator();
        }
    });
    buttons_right(ui, |ui| {
        if theme::primary(ui, "Close", true).clicked() {
            action = Some(SharedChoice::Close);
        }
    });
    action
}

/// Keep the start (the drive) and the end (the folders that matter) of a long path: "C:\\Users\\…\\Videos\\clips".
pub fn shorten_path(path: &str, max: usize) -> String {
    let chars: Vec<char> = path.chars().collect();
    if chars.len() <= max {
        return path.to_string();
    }
    let head: String = chars[..9.min(max / 4)].iter().collect();
    let tail: String = chars[chars.len() - (max - head.chars().count() - 1)..].iter().collect();
    format!("{head}…{tail}")
}

// Times

/// "0:09.853", or "1:02:03.500" past an hour.
pub fn precise_time(seconds: f64) -> String {
    let ms = (seconds.max(0.0) * 1000.0).round() as u64;
    let (h, m, s, frac) = (ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60, ms % 1000);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}.{frac:03}")
    } else {
        format!("{m}:{s:02}.{frac:03}")
    }
}

/// "6.0 s", "1 min 05 s"
pub fn length_text(seconds: f64) -> String {
    let seconds = seconds.max(0.0);
    if seconds < 60.0 {
        format!("{seconds:.1} s")
    } else {
        let s = seconds.round() as u64;
        format!("{} min {:02} s", s / 60, s % 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times() {
        assert_eq!(precise_time(9.8534), "0:09.853");
        assert_eq!(precise_time(3723.5), "1:02:03.500");
        assert_eq!(length_text(6.047), "6.0 s");
        assert_eq!(length_text(65.2), "1 min 05 s");
    }

    #[test]
    fn relative_times() {
        assert_eq!(ago(30), "just now");
        assert_eq!(ago(7200), "2 h ago");
        assert_eq!(ago(3 * 86_400), "3 days ago");
        assert_eq!(left(-5), "expired");
        assert_eq!(left(61), "expires in 2 min");
        assert_eq!(left(3 * 3600), "expires in 3 h");
    }

    #[test]
    fn shortens_long_paths() {
        assert_eq!(shorten_path("C:\\Videos", 46), "C:\\Videos");
        let long = "C:\\Users\\someone\\AppData\\Local\\Temp\\claude\\s\\0123\\scratchpad\\trytrim";
        let short = shorten_path(long, 46);
        assert_eq!(short.chars().count(), 46);
        assert!(short.starts_with("C:\\Users") && short.ends_with("scratchpad\\trytrim") && short.contains('…'));
    }

    #[test]
    fn export_names_follow_the_format() {
        let settings = Settings::default();
        let tracks = Tracks { video: 1, audio: 1, ..Tracks::default() };
        let mut form = ExportForm::new(PathBuf::from("C:/v/clip.mp4"), 1.0, 2.5, tracks, ".m4a", &settings);
        assert_eq!(form.name, "clip-00.00.01.000-00.00.02.500.mp4");
        form.apply_container(Container::Mkv);
        assert_eq!(form.name, "clip-00.00.01.000-00.00.02.500.mkv");
        form.name = "my cut.mkv".into();
        form.name_edited = true;
        form.apply_container(Container::Mov);
        assert_eq!(form.name, "my cut.mov");
        form.audio_only = true;
        form.rename(&form.extension(&settings));
        assert_eq!(form.name, "my cut.m4a");
        form.name = "bad:name.mov".into();
        assert!(form.name_problem().is_some());
    }
}
