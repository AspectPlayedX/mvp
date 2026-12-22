//! The dialogs: which one is open, how it comes and goes, and what the player does with an answer. What is in them is
//! drawn by `panels`.

use std::path::{Path, PathBuf};

use eframe::egui::emath::TSTransform;
use eframe::egui::{vec2, Align2, Color32, Context, CursorIcon, Id, Key, Modal, Rect, Sense, Stroke, StrokeKind, Ui, Vec2, ViewportCommand};
use recoder::{BlurEngine, Canceller, CutOptions, Keyframes, Tools};

use super::jobs::{Do, Then};
use super::sound::Heard;
use super::start::MOMENT;
use super::{Clip, Facts, Player};
use crate::input::fresh;
use crate::later::Later;
use crate::panels::{
    self, AfterAction, AfterExport, BlurAction, BlurForm, ExportAction, ExportForm, FitChoice, FitForm, Known, RecodeAction, RecodeForm, RenameForm, SettingsAction,
    ShareChoice, ShareForm, SharedChoice, Sheet, UpscaleAction, UpscaleForm, Width, EMBED_BYTES,
};
use crate::presets::Presets;
use crate::transport::Now;
use crate::trim::Trim;
use crate::work::{self, Step};
use crate::{motion, shader, shell, theme, upload};

/// The part of a dialog it can be moved by, if that is wanted: down to below its title.
const HANDLE: f32 = 56.0;
const GET_BLUR: &str = "https://github.com/f0e/blur/releases/latest";

pub enum Panel {
    Export(ExportForm, PathBuf),
    After(AfterExport),
    Recode(RecodeForm, PathBuf),
    Fit(FitForm, PathBuf),
    Share(ShareForm, PathBuf),
    Blur(Box<BlurForm>, PathBuf),
    Upscale(UpscaleForm, PathBuf),
    Uploads,
    Settings,
    Shortcuts,
    Rename(RenameForm, PathBuf),
    /// the window was to close while something was running
    Leaving,
}

impl Panel {
    pub(super) fn name(&self) -> &'static str {
        match self {
            Panel::Export(..) => "export",
            Panel::After(_) => "after",
            Panel::Recode(..) => "recode",
            Panel::Fit(..) => "fit",
            Panel::Share(..) => "share",
            Panel::Blur(..) => "blur",
            Panel::Upscale(..) => "upscale",
            Panel::Uploads => "uploads",
            Panel::Settings => "settings",
            Panel::Shortcuts => "shortcuts",
            Panel::Rename(..) => "rename",
            Panel::Leaving => "leaving",
        }
    }

    /// The marked stretch, if it is about that and not about the whole clip.
    fn part(&self) -> Option<&CutOptions> {
        match self {
            Panel::Recode(form, _) => form.part.as_ref(),
            Panel::Fit(form, _) => form.part.as_ref(),
            Panel::Share(form, _) => form.part.as_ref(),
            Panel::Blur(form, _) => form.part.as_ref(),
            Panel::Upscale(form, _) => form.part.as_ref(),
            _ => None,
        }
    }

    fn width(&self) -> Width {
        match self {
            Panel::Uploads | Panel::Shortcuts => Width::Wide,
            Panel::Blur(..) => Width::Broad,
            _ => Width::Usual,
        }
    }
}

/// What ffprobe says about a file that isn't the open clip, but has a dialog.
#[derive(Default)]
pub struct Other {
    file: PathBuf,
    facts: Later<Result<panels::Facts, String>>,
    /// which of its tracks the dialog counts on is yet to be worked out from them
    unheard: bool,
}

fn known<'a>(clip: &'a Option<Clip>, other: &'a Other, file: &Path) -> Known<'a> {
    match clip {
        Some(clip) if clip.path == file => clip.facts.get(),
        _ if other.file == file => other.facts.get(),
        _ => None,
    }
}

impl Player {
    /// Open a dialog about a file. What it will want to know is found out from here on.
    fn show_about(&mut self, ctx: &Context, panel: Panel, file: &Path) {
        if let Some(tools) = self.tools.get() {
            work::warm_up(ctx, tools, &self.encoders);
            if self.clip.as_ref().is_none_or(|c| c.path != file) {
                let (tools, path): (Tools, PathBuf) = (tools.clone(), file.to_path_buf());
                self.other = Other { file: path.clone(), facts: Later::default(), unheard: false };
                self.other.facts.ask(ctx, move || panels::Facts::read(&tools, &path, &Canceller::default()));
            }
        }
        self.panel = Some(panel);
    }

    /// What a dialog opened now is about: the clip, and which part of it if one is marked. None: there is no clip, or
    /// the marks are too close together to be a part.
    fn subject(&mut self, at: f64) -> Option<(PathBuf, Option<CutOptions>)> {
        let path = self.current()?.to_path_buf();
        if self.trim.is_none() {
            return Some((path, None));
        }
        let now = self.transport.now();
        let trim = self.close_trim(&now, at).then_some(self.trim)??;
        let mut cut = panels::quick_cut(&path, trim.start, trim.end, &self.settings);
        // the very part that is marked, whatever cuts are set to: it is encoded anew anyway
        (cut.exact, cut.keyframes) = (true, self.keyframes_of(&path));
        Some((path, Some(cut)))
    }

    pub(super) fn open_fit(&mut self, ctx: &Context, at: f64) {
        if let Some((path, part)) = self.subject(at) {
            let heard = self.heard_now();
            self.show_fit(ctx, path, part, heard);
        }
    }

    pub(super) fn open_fit_for(&mut self, ctx: &Context, path: PathBuf, heard: Heard) {
        self.show_fit(ctx, path, None, heard);
    }

    fn show_fit(&mut self, ctx: &Context, path: PathBuf, part: Option<CutOptions>, heard: Heard) {
        let form = FitForm::new(path.clone(), heard.names).hearing(heard.places).of(part);
        self.show_about(ctx, Panel::Fit(form, path.clone()), &path);
    }

    /// It is open and plays, rather than being just a file.
    pub(super) fn is_open(&self, file: &Path) -> bool {
        self.current() == Some(file)
    }

    /// The whole of any clip, as it sounds or would sound here.
    pub(super) fn show_fit_of(&mut self, ctx: &Context, path: PathBuf) {
        let open = self.is_open(&path);
        let heard = if open { self.heard_now() } else { Heard::default() };
        self.show_fit(ctx, path, None, heard);
        self.other.unheard = !open;
    }

    pub(super) fn show_share_of(&mut self, ctx: &Context, path: PathBuf) {
        let open = self.is_open(&path);
        let places = if open { self.heard_places() } else { Heard::default().places };
        self.show_share(ctx, path, None, places);
        self.other.unheard = !open;
    }

    /// Now that its tracks are known, the dialog about a clip that isn't open can say which are heard.
    pub(super) fn hear_other(&mut self) {
        if !self.other.facts.poll() || !std::mem::take(&mut self.other.unheard) {
            return;
        }
        let Some(Ok(facts)) = self.other.facts.get() else { return };
        let heard = self.hearing.of(facts.info());
        match &mut self.panel {
            Some(Panel::Fit(form, file)) if *file == self.other.file => form.hear(heard.names, heard.places),
            Some(Panel::Share(form, file)) if *file == self.other.file => form.tracks = heard.places,
            _ => {}
        }
    }

    pub(super) fn open_share(&mut self, ctx: &Context, at: f64) {
        if let Some((path, part)) = self.subject(at) {
            let places = self.heard_places();
            self.show_share(ctx, path, part, places);
        }
    }

    fn show_share(&mut self, ctx: &Context, path: PathBuf, part: Option<CutOptions>, places: Vec<usize>) {
        let form = ShareForm::new(path.clone(), &self.settings).hearing(places).of(part);
        self.show_about(ctx, Panel::Share(form, path.clone()), &path);
    }

    pub(super) fn open_recode(&mut self, ctx: &Context, at: f64) {
        if let Some((path, part)) = self.subject(at) {
            self.show_recode(ctx, path, part);
        }
    }

    pub(super) fn show_recode(&mut self, ctx: &Context, path: PathBuf, part: Option<CutOptions>) {
        self.show_about(ctx, Panel::Recode(RecodeForm::new(path.clone()).of(part), path.clone()), &path);
    }

    pub(super) fn open_blur(&mut self, ctx: &Context, at: f64) {
        if let Some((path, part)) = self.subject(at) {
            self.show_blur(ctx, path, part);
        }
    }

    pub(super) fn show_blur(&mut self, ctx: &Context, path: PathBuf, part: Option<CutOptions>) {
        // of one that isn't open, the moment its picture in the list is from
        let position = if self.is_open(&path) { self.transport.now().position } else { MOMENT };
        let form = BlurForm::new(path.clone(), position, BlurEngine::find(), Presets::of_user(), &mut self.settings).of(part);
        self.show_about(ctx, Panel::Blur(Box::new(form), path.clone()), &path);
    }

    pub(super) fn open_upscale(&mut self, ctx: &Context, at: f64) {
        if let Some((path, part)) = self.subject(at) {
            self.show_upscale(ctx, path, part);
        }
    }

    pub(super) fn show_upscale(&mut self, ctx: &Context, path: PathBuf, part: Option<CutOptions>) {
        self.show_about(ctx, Panel::Upscale(UpscaleForm::new(path.clone()).of(part), path.clone()), &path);
    }

    pub(super) fn show_rename(&mut self, ctx: &Context, path: PathBuf) {
        self.show_about(ctx, Panel::Rename(RenameForm::new(&path), path.clone()), &path);
    }

    pub(super) fn open_after(&mut self, ctx: &Context, source: PathBuf, cut: PathBuf) {
        let size = std::fs::metadata(&cut).map_or(0, |m| m.len());
        let form = AfterExport::new(source, cut.clone(), recoder::human_size(size), &self.settings);
        self.show_about(ctx, Panel::After(form), &cut);
    }

    pub(super) fn export(&mut self, ctx: &Context, now: &Now, at: f64) {
        if self.jobs.is_cutting() || !self.close_trim(now, at) {
            return;
        }
        let (Some(trim), Some(path)) = (self.trim, self.current().map(Path::to_path_buf)) else { return };
        let form = ExportForm::new(path.clone(), trim.start, trim.end);
        self.show_about(ctx, Panel::Export(form, path.clone()), &path);
    }

    /// The dark layer between a dialog and the picture. One for all dialogs, so it stays when one follows another.
    pub(super) fn dim(&mut self, ui: &mut Ui, f: &Facts) {
        let dim = motion::fade(ui.ctx(), Id::unique("dim"), self.panel.is_some(), 0.16, 0.14);
        if dim > 0.0 {
            ui.painter().rect_filled(f.window, 0.0, theme::shade(35.0 * dim));
        }
    }

    pub(super) fn dialogs(&mut self, ctx: &Context, f: &Facts) {
        let ghost = Id::unique("dialog-ghost");
        let Some(mut panel) = self.panel.take() else {
            motion::ghost(ctx, ghost, None, 0.11);
            (self.came, self.sheet) = (None, None);
            return;
        };
        let name = panel.name();
        let again = self.came.is_some();
        if !again {
            self.moved = Vec2::ZERO;
        }
        // one that follows another doesn't come in again
        let came = self.came.get_or_insert((name, f.now)).1;
        let come = (((f.now - came) / 0.17) as f32).clamp(0.0, 1.0);
        let come = 1.0 - (1.0 - come).powi(3);
        if come < 1.0 {
            ctx.request_repaint();
        }
        let id = Id::unique(("dialog", name));
        let frame = theme::pane(self.glass(), theme::Pane::Dialog).inner_margin(0);
        let area = Modal::default_area(id).anchor(Align2::CENTER_CENTER, self.moved);
        let sheet = Sheet::of(f.window.size(), panel.width());
        let shown = Modal::new(id).area(area).frame(frame).backdrop_color(Color32::TRANSPARENT).show(ctx, |ui| {
            ui.set_opacity(come);
            let movable = self.settings.movable_dialogs;
            let sheet = sheet.show(ui, |ui| {
                if movable {
                    self.moved += handle(ui, id);
                }
                self.dialog(ui, &mut panel)
            });
            (sheet.inner, sheet.response.rect)
        });
        self.sheet = Some(shown.inner.1);
        // so far that it still is where the title strip and the edges of the window are not in its way
        let room = ((f.window.size() - shown.inner.1.size()) / 2.0 - vec2(8.0, 8.0)).max(Vec2::ZERO);
        self.moved = self.moved.clamp(-room, room);

        let layer = shown.response.layer_id;
        if panel.part().is_some() {
            // in the colour of the marks: it is about what lies between them, and nothing else
            let edge = Stroke::new(1.5, theme::MARKER.gamma_multiply(come));
            ctx.layer_painter(layer).rect_stroke(shown.inner.1, 14.0, edge, StrokeKind::Outside);
        }
        if come < 1.0 && !motion::reduced(ctx) {
            ctx.transform_layer_shapes(layer, TSTransform::from_translation(vec2(0.0, 8.0 * (1.0 - come))));
        }
        motion::ghost(ctx, ghost, Some(layer), 0.11);
        // a name typed by hand isn't thrown away by a click beside the dialog
        let typed = match &panel {
            Panel::Export(form, _) => form.name_edited,
            Panel::Blur(form, _) => form.is_naming(),
            Panel::Rename(form, _) => form.edited,
            _ => false,
        };
        let keep = typed && shown.backdrop_response.clicked();
        // the key that opened it closes it as well
        let key = again && matches!(panel, Panel::Shortcuts) && fresh(ctx, Key::F1);
        let closed = shown.inner.0 || key || (!keep && shown.should_close());
        // an answer may have opened the next one already
        if !closed && self.panel.is_none() {
            self.panel = Some(panel);
        }
    }

    /// Draw a dialog and do what was asked for in it. True when it is done with.
    fn dialog(&mut self, ui: &mut Ui, panel: &mut Panel) -> bool {
        let ctx = &ui.ctx().clone();
        let encoders = self.encoders.get();
        match panel {
            Panel::Export(form, file) => {
                match panels::export_options(ui, form, known(&self.clip, &self.other, file), &mut self.settings) {
                    None => return false,
                    Some(ExportAction::Folder) => {
                        self.pick_clip_folder(ctx);
                        return false;
                    }
                    Some(ExportAction::Cancel) => {}
                    Some(ExportAction::Export { cut, replace }) => self.export_cut(ctx, cut, replace),
                }
            }
            Panel::After(form) => match panels::after_export(ui, form, &mut self.settings, encoders) {
                None => return false,
                Some(AfterAction::ShowInFolder) => {
                    self.act(ctx, Do::Show(form.exported.clone()));
                    return false;
                }
                Some(AfterAction::Skip) => {}
                Some(AfterAction::Continue { recycle, recode }) => {
                    if recode {
                        self.recode(ctx, form.exported.clone(), true);
                    }
                    if recycle {
                        self.put_away(ctx, form.source.clone(), Some(form.exported.clone()));
                    }
                }
            },
            Panel::Recode(form, file) => {
                let Some(tools) = self.tools.get() else { return true };
                match panels::recode(ui, form, known(&self.clip, &self.other, file), &mut self.settings, encoders, tools) {
                    None => return false,
                    Some(RecodeAction::Cancel) => {}
                    Some(RecodeAction::Convert { .. }) if form.part.is_some() => {
                        let s = &self.settings;
                        let step = Step::Convert { codec: s.codec, quality: s.quality, hardware: s.hardware, heard: None, replace: false };
                        self.run_on(ctx, file.clone(), form.part.take(), vec![step], Then::Recode);
                    }
                    Some(RecodeAction::Convert { replace }) => self.recode(ctx, file.clone(), replace),
                }
            }
            Panel::Fit(form, file) => match panels::fit(ui, form, known(&self.clip, &self.other, file), &mut self.settings, encoders) {
                None => return false,
                Some(FitChoice::Cancel) => {}
                Some(FitChoice::CopyOriginal) => self.copy_file(ctx, file.clone(), Heard::default()),
                Some(FitChoice::Fit { target_bytes, prefs }) => {
                    let fit = Step::Fit { target_bytes, prefs, heard: form.tracks.clone() };
                    self.run_on(ctx, file.clone(), form.part.take(), vec![fit], Then::Fit);
                }
            },
            Panel::Share(form, file) => match panels::share(ui, form, known(&self.clip, &self.other, file), &mut self.settings) {
                None => return false,
                Some(ShareChoice::Cancel) => {}
                Some(ShareChoice::Upload { shrink }) => {
                    let s = &self.settings;
                    let prefs = recoder::FitPrefs { fast: s.fit_fast, ..Default::default() };
                    let upload = Step::Upload { host: s.share_host, userhash: Some(s.catbox_userhash.clone()).filter(|h| !h.is_empty()) };
                    let fit = Step::Fit { target_bytes: EMBED_BYTES, prefs, heard: form.tracks.clone() };
                    let steps = shrink.then_some(fit).into_iter().chain([upload]).collect();
                    self.run_on(ctx, file.clone(), form.part.take(), steps, Then::Share);
                }
            },
            Panel::Blur(form, file) => {
                match panels::blur(ui, form, known(&self.clip, &self.other, file), &mut self.settings, encoders, self.tools.get()) {
                    None => return false,
                    Some(BlurAction::Get) => {
                        self.act(ctx, Do::OpenLink(GET_BLUR.into()));
                        return false;
                    }
                    Some(BlurAction::Copy(config)) => {
                        ctx.copy_text(config);
                        return false;
                    }
                    Some(BlurAction::Recycle(preset)) => {
                        self.recycle_preset(ctx, preset);
                        return false;
                    }
                    Some(BlurAction::Cancel) => {}
                    Some(BlurAction::Blur) => {
                        let step = Step::Blur { config: Box::new(form.config.clone()), rife_card: self.settings.blur_card };
                        self.run_on(ctx, file.clone(), form.part.take(), vec![step], Then::Blur);
                    }
                }
            }
            Panel::Upscale(form, file) => match panels::upscale(ui, form, known(&self.clip, &self.other, file), &mut self.settings, encoders) {
                None => return false,
                Some(UpscaleAction::Cancel) => {}
                Some(UpscaleAction::Upscale) => {
                    let s = &self.settings;
                    let step = Step::Upscale {
                        scaler: s.upscale_filter,
                        lines: s.upscale_lines,
                        codec: s.upscale_codec,
                        hardware: s.upscale_gpu,
                        shader: shader::file(),
                    };
                    self.run_on(ctx, file.clone(), form.part.take(), vec![step], Then::Upscale);
                }
            },
            Panel::Uploads => {
                match panels::shared(ui, &self.shared, &self.settings.catbox_userhash, upload::now()) {
                    Some(SharedChoice::Close) => return true,
                    Some(SharedChoice::Copy(url)) => ctx.copy_text(url),
                    Some(SharedChoice::Open(url)) => self.act(ctx, Do::OpenLink(url)),
                    Some(SharedChoice::Delete(url)) => self.delete_upload(ctx, url),
                    Some(SharedChoice::Forget(url)) => self.forget_upload(&url),
                    None => {}
                }
                return false;
            }
            Panel::Settings => {
                let missing = self.tools.get().is_some_and(|t| t.ffmpeg.is_none() || t.ffprobe.is_none());
                let together = self.settings.hear_all;
                let chosen = panels::settings(ui, &mut self.settings, missing);
                if self.settings.hear_all != together {
                    self.hear_all(!together);
                }
                match chosen {
                    Some(SettingsAction::Close) => return true,
                    Some(SettingsAction::Shortcuts) => *panel = Panel::Shortcuts,
                    Some(SettingsAction::Folder) => self.pick_clip_folder(ctx),
                    // a player under test keeps to its own window
                    Some(SettingsAction::WindowsSettings) if cfg!(feature = "robot") => self.tell("Opened"),
                    Some(SettingsAction::WindowsSettings) => shell::open_default_apps(),
                    None => {}
                }
                return false;
            }
            Panel::Shortcuts => return panels::shortcuts(ui),
            Panel::Rename(form, file) => match panels::rename(ui, form) {
                None => return false,
                Some(None) => {}
                Some(Some(name)) => self.rename(ctx, file, &name),
            },
            Panel::Leaving => {
                let close = match self.jobs.long() {
                    Some(job) => match panels::leaving(ui, &job) {
                        None => return false,
                        Some(close) => close,
                    },
                    // it is done by now, and closing is what was asked for; what went wrong is there to be read first
                    None => self.jobs.went_well(),
                };
                if close {
                    self.leaving = true;
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                }
            }
        }
        true
    }

    /// Where the open clip's keyframes are, if that is known by now: a cut doesn't have to look for them again.
    pub(super) fn keyframes_of(&self, file: &Path) -> Option<Keyframes> {
        self.clip.as_ref().filter(|c| c.path == file)?.keyframes.get().cloned()
    }

    fn export_cut(&mut self, ctx: &Context, mut cut: recoder::CutOptions, replace: bool) {
        // the marks may have gone while the dialog was open
        let trim = self.trim.unwrap_or(Trim { start: cut.start, end: cut.end, anchor: None });
        let source = cut.source.clone();
        cut.keyframes = self.keyframes_of(&source);
        if replace {
            let steps = vec![Step::Cut(cut), Step::Replace { original: source.clone() }];
            self.run(ctx, None, steps, Then::Replace(source));
        } else {
            let heard = self.heard_now();
            self.run(ctx, None, vec![Step::Cut(cut)], Then::Cut { source, trim, copy: false, heard });
        }
    }

    /// Do it to the clip, or to the part of it that is marked: that is cut out first.
    fn run_on(&mut self, ctx: &Context, file: PathBuf, part: Option<CutOptions>, steps: Vec<Step>, then: Then) {
        match part {
            Some(cut) => self.run(ctx, None, [Step::Cut(cut)].into_iter().chain(steps).collect(), then),
            None => self.run(ctx, Some(file), steps, then),
        }
    }

    fn recode(&mut self, ctx: &Context, file: PathBuf, replace: bool) {
        let s = &self.settings;
        let step = Step::Convert { codec: s.codec, quality: s.quality, hardware: s.hardware, heard: None, replace };
        let then = if replace { Then::Replace(file.clone()) } else { Then::Recode };
        self.run(ctx, Some(file), vec![step], then);
    }
}

/// How far the dialog has just been pulled by its title. Asked before the rest of it is drawn, so whatever lies on it comes first.
fn handle(ui: &mut Ui, id: Id) -> Vec2 {
    let all = ui.max_rect().expand(24.0);
    let title = Rect::from_min_size(all.min, vec2(all.width(), HANDLE)).intersect(ui.clip_rect());
    let response = ui.interact(title, id.with("move"), Sense::drag());
    if response.dragged() {
        ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
    }
    response.drag_delta()
}
