//! The dialogs: which one is open, how it comes and goes, and what the player does with an answer. What is in them is
//! drawn by `panels`.

use std::path::{Path, PathBuf};

use eframe::egui::emath::TSTransform;
use eframe::egui::{vec2, Align2, Color32, Context, CursorIcon, Id, Key, Modal, Rect, Sense, Stroke, StrokeKind, Ui, Vec2, ViewportCommand};
use recoder::{BlurEngine, Canceller, CutOptions, Keyframes, Part, Tools, MOST_PARTS};

use super::jobs::{Do, Then};
use super::sound::{self, Heard};
use super::start::MOMENT;
use super::{Clip, Facts, Player};
use crate::cinema::Show;
use crate::features::Feature;
use crate::folder::Entry;
use crate::input::fresh;
use crate::later::Later;
use crate::panels::{
    self, AfterAction, AfterExport, BlurAction, BlurForm, ExportAction, ExportForm, FitChoice, FitForm, Known, LookForm, MergeAction, MergeForm, Piece, RecodeAction,
    RecodeForm, RenameForm, SettingsAction, ShareChoice, ShareForm, SharedChoice, Sheet, UpscaleAction, UpscaleForm, VerticalAction, VerticalForm, VolumeAction, VolumeForm, Width,
    EMBED_BYTES,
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
    /// several clips, each on its own
    FitAll(FitForm, Vec<PathBuf>),
    Share(ShareForm, PathBuf),
    Blur(Box<BlurForm>, PathBuf),
    Upscale(UpscaleForm, PathBuf),
    Vertical(Box<VerticalForm>, PathBuf),
    Merge(MergeForm),
    /// of the open clip
    Volume(VolumeForm, PathBuf),
    /// how subtitles look, on the open clip
    Look(LookForm),
    Uploads,
    Settings,
    /// which of them are there
    Features,
    Shortcuts,
    /// None: it is a new folder
    Rename(RenameForm, Option<PathBuf>),
    /// the window was to close while something was running
    Leaving,
}

impl Panel {
    /// Of the job that is watched in it.
    pub(super) fn ticket(&self) -> Option<u64> {
        if let Panel::Blur(form, _) = self { form.ticket() } else { None }
    }

    pub(super) fn name(&self) -> &'static str {
        match self {
            Panel::Export(..) => "export",
            Panel::After(_) => "after",
            Panel::Recode(..) => "recode",
            Panel::Fit(..) => "fit",
            Panel::FitAll(..) => "fit-all",
            Panel::Share(..) => "share",
            Panel::Blur(..) => "blur",
            Panel::Upscale(..) => "upscale",
            Panel::Vertical(..) => "vertical",
            Panel::Merge(_) => "merge",
            Panel::Volume(..) => "volume",
            Panel::Look(_) => "look",
            Panel::Uploads => "uploads",
            Panel::Settings => "settings",
            Panel::Features => "features",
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
            Panel::Vertical(form, _) => form.part.as_ref(),
            _ => None,
        }
    }

    /// What is to be watched in it: from where on, and which of the audio tracks are heard, if that isn't up to the window.
    fn watched(&self) -> Option<(Show, f64, Option<&[usize]>)> {
        match self {
            Panel::Vertical(form, file) => {
                let part = form.part.as_ref().map(|cut| (cut.start, cut.end));
                // from the second mark there would be nothing to see
                let from = part.filter(|(_, end)| form.moment > end - 0.5).map_or(form.moment, |(start, _)| start);
                Some((Show { file: file.clone(), part, sample: false }, from, Some(&form.tracks)))
            }
            Panel::Look(form) => Some((Show { file: form.source.clone(), part: None, sample: true }, form.moment, None)),
            _ => None,
        }
    }

    fn width(&self) -> Width {
        match self {
            Panel::Uploads | Panel::Shortcuts | Panel::Merge(_) => Width::Wide,
            Panel::Blur(..) | Panel::Look(_) => Width::Broad,
            Panel::Vertical(..) => Width::Picture,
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

/// The same for several files, in their order.
#[derive(Default)]
pub struct Others {
    files: Vec<PathBuf>,
    pub facts: Later<Vec<Result<panels::Facts, String>>>,
    /// the one that takes most of whatever is done to all of them
    longest: Option<Result<panels::Facts, String>>,
}

impl Others {
    fn known(&self, file: &Path) -> Known<'_> {
        self.facts.get()?.get(self.files.iter().position(|f| f == file)?)
    }

    fn poll(&mut self) {
        if self.facts.poll() {
            let length = |facts: &Result<panels::Facts, String>| facts.as_ref().map_or(-1.0, panels::Facts::length);
            self.longest = self.facts.get().and_then(|all| all.iter().max_by(|a, b| length(a).total_cmp(&length(b)))).cloned();
        }
    }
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

    /// The same for a dialog about several.
    fn read_all(&mut self, ctx: &Context, files: &[PathBuf]) {
        self.others = Others { files: files.to_vec(), ..Others::default() };
        if let Some(tools) = self.tools.get() {
            work::warm_up(ctx, tools, &self.encoders);
            let (tools, files) = (tools.clone(), files.to_vec());
            self.others.facts.ask(ctx, move || files.iter().map(|file| panels::Facts::read(&tools, file, &Canceller::default())).collect());
        }
    }

    pub(super) fn show_fit_all(&mut self, ctx: &Context, files: Vec<PathBuf>) {
        match files.as_slice() {
            [] => {}
            [file] => self.show_fit_of(ctx, file.clone()),
            _ => {
                self.read_all(ctx, &files);
                let form = FitForm::new(PathBuf::new(), None).of_several(files.len());
                self.panel = Some(Panel::FitAll(form, files));
            }
        }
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
        let form = FitForm::new(path.clone(), heard.names).hearing(heard.places).at_levels(self.hearing.levels(&path)).of(part);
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
        self.others.poll();
        if !self.other.facts.poll() || !std::mem::take(&mut self.other.unheard) {
            return;
        }
        let Some(Ok(facts)) = self.other.facts.get() else { return };
        let heard = self.hearing.of(facts.info());
        match &mut self.panel {
            Some(Panel::Fit(form, file)) if *file == self.other.file => form.hear(heard.names, heard.places),
            Some(Panel::Share(form, file)) if *file == self.other.file => form.tracks = heard.places,
            Some(Panel::Vertical(form, file)) if *file == self.other.file => form.tracks = heard.places,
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
        let under_way = self.jobs.blurring(&path, part.as_ref());
        let mut form = BlurForm::new(path.clone(), position, BlurEngine::find(), Presets::of_user(), &mut self.settings).of(part);
        if let Some((ticket, config)) = under_way {
            form.follow(ticket, config);
        }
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

    pub(super) fn open_vertical(&mut self, ctx: &Context, at: f64) {
        if let Some((path, part)) = self.subject(at) {
            self.show_vertical(ctx, path, part);
        }
    }

    pub(super) fn show_vertical(&mut self, ctx: &Context, path: PathBuf, part: Option<CutOptions>) {
        let open = self.is_open(&path);
        let (moment, tracks) = if open { (self.transport.now().position, self.heard_places()) } else { (MOMENT, Heard::default().places) };
        let form = VerticalForm::new(path.clone(), moment).hearing(tracks).of(part);
        self.show_about(ctx, Panel::Vertical(Box::new(form), path.clone()), &path);
        self.other.unheard = !open;
    }

    pub(super) fn show_volume_of_tracks(&mut self) {
        let Some(path) = self.current().map(Path::to_path_buf) else { return };
        let form = VolumeForm::new(path.clone(), self.track_names(), &self.hearing.levels(&path), &self.heard_places());
        self.panel = Some(Panel::Volume(form, path));
    }

    pub(super) fn show_look(&mut self) {
        if let Some(path) = self.current().map(Path::to_path_buf) {
            self.panel = Some(Panel::Look(LookForm::new(path, self.transport.now().position)));
        }
    }

    /// The small player in a dialog, if that has one. Before the dialogs are drawn.
    pub(super) fn screen(&mut self, ctx: &Context, frame: &mut eframe::Frame) {
        let now = self.transport.now();
        let watched = self.panel.as_ref().and_then(Panel::watched);
        let Some((show, at, tracks)) = watched else {
            self.cinema.show(None, 0.0, false, &self.settings.subtitles);
            if self.halted.take().is_some_and(|file| self.is_open(&file)) {
                self.transport.play();
            }
            return;
        };
        let tracks = tracks.map_or_else(|| self.heard_places(), <[usize]>::to_vec);
        // one that is up goes on in the dialog, and by itself again once that is closed: both at once would be heard together
        let playing = now.loaded && !now.paused && !now.ended;
        let fresh = self.cinema.is_new(&show);
        if playing && fresh {
            self.halted = self.current().map(Path::to_path_buf);
            self.transport.pause();
        }
        let (places, hearing) = (&self.places, &self.hearing);
        self.cinema.wake(ctx, frame, || hearing.choose_places(places.clone()));
        let other = {
            let mut places = self.places.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::replace(&mut *places, tracks.clone()) != tracks
        };
        let levels = self.hearing.levels(&show.file);
        if other && !fresh {
            self.cinema.hear(|all| sound::at_places(all, &tracks, &levels));
        }
        if fresh {
            self.cinema.set_volume(now.volume, now.muted);
        }
        let goes_on = self.halted.as_deref() == Some(&show.file) && !show.sample;
        self.cinema.show(Some(&show), at, goes_on, &self.settings.subtitles);
        self.cinema.listen();
    }

    /// Once they are drawn.
    pub(super) fn after_screen(&mut self, ctx: &Context) {
        self.cinema.run(ctx);
        // there is one volume
        if let Some(player) = self.cinema.player() {
            let (there, here) = (player.now(), self.transport.now());
            if there.volume != here.volume {
                self.transport.set_volume(there.volume);
            }
            if there.muted != here.muted {
                self.transport.mpv.set_muted(there.muted);
            }
        }
    }

    // Merging

    /// What is open, or the part of it that is marked, to be merged with whatever else is added.
    pub(super) fn add_open(&mut self, at: f64) {
        if let Some((source, part)) = self.subject(at) {
            let heard = Some(self.heard_places());
            self.add_piece(Piece { source, range: part.map(|cut| (cut.start, cut.end)), heard });
        }
    }

    pub(super) fn add_piece(&mut self, piece: Piece) {
        if self.pieces.len() >= MOST_PARTS {
            return self.tell(format!("{MOST_PARTS} Clips At Most"));
        }
        self.pieces.push(piece);
        self.offer(format!("Added To Merge · {}", self.pieces.len()), vec![("Merge", Do::Merge)]);
    }

    /// What has been added one by one.
    pub(super) fn show_merge(&mut self, ctx: &Context) {
        if !self.pieces.is_empty() {
            self.show_merge_of(ctx, self.pieces.clone(), true);
        }
    }

    /// Just these, the oldest first: clips are looked through from the newest.
    pub(super) fn show_merge_all(&mut self, ctx: &Context, mut clips: Vec<Entry>) {
        clips.sort_by_key(|entry| entry.made);
        self.show_merge_of(ctx, clips.into_iter().map(|entry| entry.path.into()).collect(), false);
    }

    fn show_merge_of(&mut self, ctx: &Context, pieces: Vec<Piece>, collected: bool) {
        let mut files: Vec<PathBuf> = Vec::new();
        for piece in &pieces {
            if !files.contains(&piece.source) {
                files.push(piece.source.clone());
            }
        }
        self.read_all(ctx, &files);
        // it has said how many there are, and offered this
        self.toast = None;
        self.panel = Some(Panel::Merge(MergeForm::new(pieces, collected)));
    }

    /// For the recoder: with the tracks that were heard, or would be, as loud as they are to be.
    fn part_of(&self, piece: Piece) -> Part {
        let heard = piece.heard.or_else(|| match self.others.known(&piece.source) {
            Some(Ok(facts)) => Some(self.hearing.of(facts.info()).places),
            _ => None,
        });
        Part { heard: heard.unwrap_or(Heard::default().places), levels: self.hearing.levels(&piece.source), range: piece.range, source: piece.source }
    }

    pub(super) fn show_rename(&mut self, path: PathBuf) {
        self.panel = Some(Panel::Rename(RenameForm::new(&path), Some(path)));
    }

    pub(super) fn show_rename_folder(&mut self, dir: PathBuf) {
        self.panel = Some(Panel::Rename(RenameForm::folder(&dir), Some(dir)));
    }

    /// In the directory that is shown.
    pub(super) fn show_new_folder(&mut self) {
        self.panel = Some(Panel::Rename(RenameForm::new_folder(self.start.browse.dir()), None));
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
            Panel::Merge(form) => form.edited,
            _ => false,
        };
        let keep = typed && shown.backdrop_response.clicked();
        // the key that opened it closes it as well
        let key = again && matches!(panel, Panel::Shortcuts) && fresh(ctx, Key::F1);
        let closed = shown.inner.0 || key || (!keep && shown.should_close());
        if let Panel::Merge(form) = &panel {
            if form.collected && !self.pieces.is_empty() {
                // the order they are in now, also when it is closed without having merged them
                self.pieces = form.pieces();
            }
        }
        if let Panel::Volume(form, file) = &panel {
            if closed && form.is_on_its_way() {
                self.set_levels(file, form.levels());
            }
        }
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
            Panel::FitAll(form, files) => match panels::fit(ui, form, self.others.longest.as_ref(), &mut self.settings, encoders) {
                None => return false,
                Some(FitChoice::Fit { target_bytes, prefs }) => self.fit_all(ctx, std::mem::take(files), target_bytes, prefs),
                Some(_) => {}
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
                let render = form.ticket().and_then(|ticket| self.jobs.render_of(ticket));
                match panels::blur(ui, form, known(&self.clip, &self.other, file), &mut self.settings, encoders, self.tools.get(), render) {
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
                    Some(BlurAction::Close) => {}
                    Some(BlurAction::Blur) => {
                        let step = Step::Blur { config: Box::new(form.config.clone()), rife_card: self.settings.blur_card };
                        let ticket = self.run_on(ctx, file.clone(), form.part.clone(), vec![step], Then::Blur);
                        form.follow(ticket, form.config.clone());
                        return false;
                    }
                    Some(BlurAction::Stop) => {
                        form.ticket().into_iter().for_each(|ticket| self.jobs.stop(ticket));
                        return false;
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
            Panel::Vertical(form, file) => match panels::vertical(ui, form, known(&self.clip, &self.other, file), &mut self.settings, encoders, &mut self.cinema) {
                None => return false,
                Some(VerticalAction::Cancel) => {}
                Some(VerticalAction::Crop) => {
                    let part = Part {
                        source: file.clone(),
                        range: form.part.as_ref().map(|cut| (cut.start, cut.end)),
                        heard: form.tracks.clone(),
                        levels: self.hearing.levels(file),
                    };
                    let step = Step::Vertical { part, at: form.at, target: form.target(), hardware: self.settings.hardware };
                    self.run(ctx, None, vec![step], Then::Vertical);
                }
            },
            Panel::Merge(form) => match panels::merge(ui, form, |file| self.others.known(file), &mut self.settings, encoders) {
                // the last one has been taken out
                None if form.pieces().is_empty() => {
                    if form.collected {
                        self.pieces.clear();
                    }
                }
                None => return false,
                Some(MergeAction::Cancel) => {}
                Some(MergeAction::Merge) => {
                    let parts = form.pieces().into_iter().map(|piece| self.part_of(piece)).collect();
                    let step = Step::Merge { parts, target: form.target(), hardware: self.settings.hardware };
                    self.run(ctx, None, vec![step], Then::Merge);
                    if form.collected {
                        self.pieces.clear();
                    }
                    self.picked.clear();
                }
            },
            Panel::Volume(form, file) => {
                if !self.is_open(file) {
                    // another clip has been opened from outside
                    return true;
                }
                match panels::volume(ui, form) {
                    None => return false,
                    Some(VolumeAction::Hear) => {
                        self.tune(file, form.levels());
                        return false;
                    }
                    Some(VolumeAction::Set) => {
                        self.set_levels(file, form.levels());
                        return false;
                    }
                    Some(VolumeAction::Play) => {
                        self.transport.play_pause();
                        return false;
                    }
                    Some(VolumeAction::Close) => {}
                }
            }
            Panel::Look(form) => {
                if !self.is_open(&form.source) {
                    return true;
                }
                let mut look = self.settings.subtitles.clone();
                let done = panels::look(ui, form, &mut look, &mut self.cinema, ui.ctx().content_rect().size());
                if look != self.settings.subtitles {
                    self.cinema.set_look(&look);
                    self.transport.mpv.set_look(&look);
                    self.settings.subtitles = look;
                }
                return done;
            }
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
                let missing = self.settings.features.has(Feature::Trim) && self.tools.get().is_some_and(|t| t.ffmpeg.is_none() || t.ffprobe.is_none());
                let together = self.settings.hear_all;
                let menu = (self.settings.menu_size, self.settings.menu_follows);
                let chosen = panels::settings(ui, &mut self.settings, missing);
                if (self.settings.menu_size, self.settings.menu_follows) != menu {
                    self.sampled = ui.input(|i| i.time) + super::menu::SAMPLED;
                    ctx.request_repaint();
                }
                if self.settings.hear_all != together {
                    self.hear_all(!together);
                }
                match chosen {
                    Some(SettingsAction::Close) => return true,
                    Some(SettingsAction::Shortcuts) => *panel = Panel::Shortcuts,
                    Some(SettingsAction::Features) => *panel = Panel::Features,
                    Some(SettingsAction::Folder) => self.pick_clip_folder(ctx),
                    // a player under test keeps to its own window
                    Some(SettingsAction::Default) if cfg!(all(windows, feature = "robot")) => self.tell("Opened"),
                    #[cfg(windows)]
                    Some(SettingsAction::Default) => shell::open_default_apps(),
                    #[cfg(not(windows))]
                    Some(SettingsAction::Default) => self.ask(ctx, "Setting", || super::files::Answer::Default(shell::become_default())),
                    None => {}
                }
                return false;
            }
            Panel::Features => return panels::features(ui, &mut self.settings.features),
            Panel::Shortcuts => return panels::shortcuts(ui, self.settings.features),
            Panel::Rename(form, file) => match panels::rename(ui, form) {
                None => return false,
                Some(None) => {}
                Some(Some(new)) => match file.take() {
                    Some(old) => self.rename(ctx, old, new),
                    None => self.make_folder(ctx, new),
                },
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
    fn run_on(&mut self, ctx: &Context, file: PathBuf, part: Option<CutOptions>, steps: Vec<Step>, then: Then) -> u64 {
        match part {
            Some(cut) => self.run(ctx, None, [Step::Cut(cut)].into_iter().chain(steps).collect(), then),
            None => self.run(ctx, Some(file), steps, then),
        }
    }

    /// One after the other, each with the tracks that would be heard of it.
    fn fit_all(&mut self, ctx: &Context, files: Vec<PathBuf>, target_bytes: u64, prefs: recoder::FitPrefs) {
        let facts = self.others.facts.get().cloned().unwrap_or_default();
        let heard = |i: usize| facts.get(i).and_then(|f| f.as_ref().ok()).map_or(Heard::default().places, |f| self.hearing.of(f.info()).places);
        let steps: Vec<_> = (0..files.len()).map(|i| Step::Fit { target_bytes, prefs, heard: heard(i) }).collect();
        self.run_all(ctx, files.into_iter().zip(steps).collect());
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
