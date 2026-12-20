//! The dialogs: export options, what to do after an export, re-encode, progress and the summary.
//! Each draws itself and reports what the user chose; the player acts on it.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

use eframe::egui::{self, Grid, RichText, TextEdit, Ui};
use recoder::{Canceller, CodecKey, Container, CutOptions, Tools, Tracks, CODECS};

use crate::settings::Settings;
use crate::theme::{self, ERROR, GOOD, MUTED, TEXT, WARN};
use crate::work::{file_name, EncoderInfo, Msg};

const COLUMN: f32 = 170.0;

fn grid(id: &str) -> Grid {
    Grid::new(id).num_columns(2).spacing([24.0, 12.0]).min_col_width(COLUMN)
}

fn codec_combo(ui: &mut Ui, id: &str, codec: &mut CodecKey) {
    let current = codec.codec();
    egui::ComboBox::from_id_salt(id).selected_text(format!("{} - {}", current.name, current.description)).width(270.0).show_ui(ui, |ui| {
        for c in &CODECS {
            ui.selectable_value(codec, c.key, format!("{} - {}", c.name, c.description));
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
}

impl ExportForm {
    pub fn new(source: PathBuf, start: f64, end: f64, tracks: Tracks, settings: &Settings) -> Self {
        let ext = settings.container.extension(&source);
        let name = recoder::cut_file_name(&source, start, end, &ext);
        ExportForm { source, start, end, tracks, name, name_edited: false }
    }

    pub fn folder(&self, settings: &Settings) -> PathBuf {
        settings.export_folder.clone().unwrap_or_else(|| self.source.parent().map(Path::to_path_buf).unwrap_or_default())
    }

    fn apply_container(&mut self, container: Container) {
        let ext = container.extension(&self.source);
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
            Some("Give the file a name")
        } else if name.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|']) {
            Some("A file name can't contain \\ / : * ? \" < > |")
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
    theme::title(ui, "Export options");
    theme::muted(ui, format!(
        "Trimming {} to {} ({}). Nothing is re-encoded, so the quality stays exactly the same.",
        precise_time(form.start),
        precise_time(form.end),
        length_text(form.end - form.start)
    ));
    ui.add_space(6.0);

    grid("export").show(ui, |ui| {
        ui.label("Output container format");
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
        ui.label(format!("Input has {} tracks", form.tracks.total()));
        let kept = form.tracks.kept(&ext);
        let note = if kept < form.tracks.total() {
            "Video and audio are kept. Subtitles and data tracks are only kept in mkv, the others can't hold them without converting."
        } else {
            "Every track is copied as it is."
        };
        ui.label(format!("Keeping {kept} tracks")).on_hover_text(note);
        ui.end_row();

        ui.label("Save output to path");
        ui.horizontal(|ui| {
            let folder = form.folder(settings);
            let full = folder.to_string_lossy().into_owned();
            let shown = shorten_path(&full, 46);
            if ui.link(RichText::new(&shown).color(TEXT)).on_hover_text(format!("{full}\nClick to choose another folder")).clicked() {
                if let Some(picked) = rfd::FileDialog::new().set_directory(&folder).pick_folder() {
                    settings.export_folder = Some(picked);
                }
            }
            if settings.export_folder.is_some() && ui.small_button("×").on_hover_text("Save next to the original again").clicked() {
                settings.export_folder = None;
            }
        });
        ui.end_row();

        ui.label("Output file name");
        let edit = ui.add(TextEdit::singleline(&mut form.name).desired_width(330.0));
        if edit.changed() {
            form.name_edited = true;
        }
        ui.end_row();

        ui.label("Overwrite existing files");
        theme::check(ui, &mut settings.overwrite, "");
        ui.end_row();
    });

    if settings.overwrite {
        ui.label(RichText::new("Existing files will be overwritten without warning!").color(WARN));
    } else {
        theme::muted(ui, "If the name is taken, the new file gets a number added instead.");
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
            }));
        }
        if theme::secondary(ui, "Cancel").clicked() {
            action = Some(ExportAction::Cancel);
        }
    });
    action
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
    theme::title(ui, "Export is done!");
    ui.horizontal(|ui| {
        ui.label(RichText::new(format!("{} · {}", file_name(&form.exported), form.size)).color(GOOD));
        if ui.link("Show in folder").clicked() {
            action = Some(AfterAction::ShowInFolder);
        }
    });
    ui.add_space(4.0);
    ui.label("Do you want to do anything else with the original or the new clip?");
    ui.add_space(2.0);

    theme::check(ui, &mut settings.trash_original, format!("Move the original ({}) to the Recycle Bin", file_name(&form.source)));
    ui.indent("delete", |ui| {
        ui.add_enabled_ui(settings.trash_original, |ui| theme::check(ui, &mut settings.delete_if_trash_fails, "Delete it permanently if the Recycle Bin can't take it"));
    });
    ui.add_space(4.0);
    theme::check(ui, &mut settings.convert_after_export, "Convert the new clip to another video codec (re-encode)");
    ui.indent("convert", |ui| {
        ui.add_enabled_ui(settings.convert_after_export, |ui| {
            codec_combo(ui, "after-codec", &mut settings.codec);
            theme::muted(ui, format!(
                "{}{}. Change these under Re-encode in the right-click menu.",
                recoder::quality_word(settings.quality),
                if settings.hardware { ", graphics card when possible" } else { ", on the processor" }
            ));
        });
    });
    ui.add_space(4.0);
    theme::check(ui, &mut settings.ask_after_export, "Ask this after every export");

    let chosen = settings.trash_original || settings.convert_after_export;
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
            ui.label(format!("About {}", recoder::human_size(*bytes)));
            if form.size > 0 {
                let change = (*bytes as f64 / form.size as f64 - 1.0) * 100.0;
                let text = if change < 0.0 { format!("{:.0}% smaller", -change) } else { format!("{change:.0}% larger") };
                ui.label(RichText::new(text).color(if change < 0.0 { GOOD } else { WARN }));
            }
        }
        Some(Err(reason)) => {
            theme::muted(ui, "Couldn't estimate").on_hover_text(reason);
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
    theme::muted(ui, "Converts the whole video to another codec. Unlike trimming this is not lossless and takes a while. Audio is kept as-is where the format allows.");
    ui.add_space(6.0);

    let codec = settings.codec.codec();
    let listed: &[String] = encoders.map_or(&[], |e| &e.listed);
    let offered = recoder::offered_hardware(codec, listed, cfg!(windows));
    let pool: &[String] = encoders.map_or(&[], |e| &e.usable);
    let encoder = recoder::pick_encoder(codec, settings.hardware && !offered.is_empty(), pool);

    grid("recode").show(ui, |ui| {
        ui.label("Video codec");
        ui.horizontal(|ui| {
            codec_combo(ui, "recode-codec", &mut settings.codec);
            if encoders.is_some() {
                theme::muted(ui, encoder).on_hover_text("The encoder that will be used");
            }
        });
        ui.end_row();

        ui.label("Quality");
        ui.horizontal(|ui| {
            ui.add(egui::Slider::new(&mut settings.quality, 0..=100).show_value(false).trailing_fill(true));
            theme::muted(ui, recoder::quality_word(settings.quality));
        });
        ui.end_row();

        ui.label("Graphics card");
        ui.horizontal(|ui| {
            ui.add_enabled_ui(encoders.is_none() || !offered.is_empty(), |ui| theme::check(ui, &mut settings.hardware, "Use it"));
            match encoders {
                None => {
                    ui.spinner();
                    theme::muted(ui, "Checking what this PC can do…");
                }
                Some(info) => match offered.first() {
                    None => {
                        theme::muted(ui, "Not available for this codec");
                    }
                    Some(best) if info.usable.iter().any(|u| u == best) => {
                        let text = if settings.hardware { format!("Ready ({best})") } else { format!("Available ({best})") };
                        ui.label(RichText::new(text).color(if settings.hardware { GOOD } else { MUTED }));
                    }
                    Some(best) => {
                        let reason = info.reasons.get(*best).cloned().unwrap_or_default();
                        ui.label(RichText::new("Won't start here, the processor will do it").color(ERROR)).on_hover_text(reason);
                    }
                },
            }
        });
        ui.end_row();

        ui.label("Estimated size");
        ui.horizontal(|ui| size_estimate(ui, form, tools, (settings.codec, settings.quality, encoder), encoders.is_some(), now));
        ui.end_row();

        ui.label("Save to");
        egui::ComboBox::from_id_salt("recode-output")
            .selected_text(if settings.replace_original { "Replace the original" } else { "Next to the original" })
            .width(270.0)
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut settings.replace_original, false, "Next to the original");
                ui.selectable_value(&mut settings.replace_original, true, "Replace the original");
            });
        ui.end_row();
    });
    if settings.replace_original {
        ui.label(RichText::new("The original is deleted once the conversion succeeds. If it fails, the original is left alone.").color(WARN));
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
        detail.push(format!("about {} left", recoder::clock(left)));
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
}

pub enum DoneAction {
    Close,
    Play(PathBuf),
    ShowInFolder(PathBuf),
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
    buttons_right(ui, |ui| {
        if theme::primary(ui, "Close", true).clicked() {
            action = Some(DoneAction::Close);
        }
        if let Some(result) = d.result.as_ref().filter(|r| r.exists()) {
            if !d.playing_result && theme::secondary(ui, "Play it").clicked() {
                action = Some(DoneAction::Play(result.clone()));
            }
            if theme::secondary(ui, "Show in folder").clicked() {
                action = Some(DoneAction::ShowInFolder(result.clone()));
            }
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
        let mut form = ExportForm::new(PathBuf::from("C:/v/clip.mp4"), 1.0, 2.5, tracks, &settings);
        assert_eq!(form.name, "clip-00.00.01.000-00.00.02.500.mp4");
        form.apply_container(Container::Mkv);
        assert_eq!(form.name, "clip-00.00.01.000-00.00.02.500.mkv");
        form.name = "my cut.mkv".into();
        form.name_edited = true;
        form.apply_container(Container::Mov);
        assert_eq!(form.name, "my cut.mov");
        form.name = "bad:name.mov".into();
        assert!(form.name_problem().is_some());
    }
}
