//! The right-click menus. The one of the window: while a stretch is marked, it is about that stretch; before a clip is open,
//! about the player. And the one of a clip in a list, which is about that file, whatever is open.

use std::cell::Cell;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use eframe::egui::containers::menu::{MenuConfig, SubMenu};
use eframe::egui::{
    self, pos2, Align2, Area, Context, FocusDirection, Id, Key, LayerId, Modifiers, Order, Popup, PopupKind, Pos2, Rect, Response, SetOpenCommand, Stroke,
    StrokeKind, Ui, Vec2, ViewportCommand,
};

use super::{dialogs::Panel, head::{EMPTY, SELECT}, jobs::Do, picked, sound, Facts, Player};
use crate::chrome::{speed_text, SPEEDS, TITLE};
use crate::clock::length;
use crate::features::{Feature, Features};
use crate::folder::{in_bin, Entry, Sort};
use crate::icons::{self, menu::{self as icon, Icon}};
use crate::input::{fresh, fresh_with};
use crate::motion;
use crate::mpv::Kind;
#[cfg(target_os = "macos")]
use crate::native::{MenuChoice, MenuState};
use crate::panels::Piece;
use crate::shell::{RECYCLE, SHOW};
use crate::theme::{self, menu_list, menu_more, menu_row, menu_rule};

/// How near it comes to the edges of the window.
const EDGE: f32 = 4.0;
/// For so many seconds Settings shows the menu after its size was changed.
pub(super) const SAMPLED: f64 = 1.2;

enum Choice {
    Trim,
    Cut,
    CutAndCopy,
    Export,
    Fit,
    Blur,
    Upscale,
    Share,
    Recode,
    Copy,
    CopyFrame,
    Rename,
    /// something about a file, as the buttons in a toast do it
    Do(Do),
    Recycle,
    /// out of the bin
    Restore,
    /// out of the bin as well, and gone for good
    Purge,
    /// the same for all that is in it
    EmptyBin,
    Hear(sound::Choice),
    Subtitles(Option<i64>),
    AddSubtitles,
    SubtitleLook,
    Speed(f64),
    Loop,
    LoopSelection,
    OnTop,
    Open,
    Directory,
    Newest,
    Uploads,
    Shortcuts,
    Settings,
    Favourite,
    FitAll,
    MergeAll,
    /// what has been added to be merged
    Merge,
    AddToMerge,
    Vertical,
    Gif,
    TrackVolume,
    NewFolder,
    ShowHidden,
    /// the page of the last clips
    Recent,
    /// nothing but the favourites, or everything again
    Favourites,
    SortBy(Sort),
    SortBack,
    /// into a folder, by a click on it
    Enter,
    Hide(bool),
}

impl Choice {
    /// None for the values of something: those have a tick at the one that is chosen.
    fn icon(&self, on: bool) -> Option<Icon> {
        Some(match self {
            Choice::Hear(_) | Choice::Subtitles(_) | Choice::Speed(_) | Choice::SortBy(_) | Choice::SortBack => return None,
            Choice::Trim => icon::trim,
            Choice::Cut => icon::cut,
            Choice::CutAndCopy => icon::cut_and_copy,
            Choice::Export => icon::export,
            Choice::Fit | Choice::FitAll | Choice::Do(Do::Fit(..)) => icon::fit,
            Choice::Blur => icon::blur,
            Choice::Upscale => icon::upscale,
            Choice::Share => icon::share,
            Choice::Recode => icon::recode,
            Choice::Copy | Choice::Do(Do::Copy(..)) => icon::copy,
            Choice::CopyFrame => icon::picture,
            Choice::Rename => icon::rename,
            Choice::Do(Do::Play(_)) => icon::play,
            Choice::Do(Do::Show(_)) => icon::show_in_folder,
            Choice::Do(_) => icon::finish,
            Choice::Recycle | Choice::Purge | Choice::EmptyBin => icon::recycle,
            Choice::Restore => icon::restore,
            Choice::Loop => icon::repeat,
            Choice::LoopSelection => icon::repeat_part,
            Choice::OnTop => icon::on_top,
            Choice::Open => icon::open,
            Choice::Directory => icon::directory,
            Choice::Newest | Choice::Recent => icon::newest,
            Choice::Uploads => icon::uploads,
            Choice::Shortcuts => icon::shortcuts,
            Choice::Settings => icon::settings,
            Choice::Favourite | Choice::Favourites if on => icon::star_full,
            Choice::Favourite | Choice::Favourites => icon::star,
            Choice::Merge | Choice::MergeAll => icon::merge,
            Choice::AddToMerge => icon::add_to_merge,
            Choice::Vertical => icon::vertical,
            Choice::Gif => icon::gif,
            Choice::AddSubtitles => icon::open,
            Choice::SubtitleLook => icon::look,
            Choice::TrackVolume => icon::track_volume,
            Choice::NewFolder => icon::new_folder,
            Choice::ShowHidden => icon::hidden_folders,
            Choice::Enter => icon::enter,
            Choice::Hide(true) => icon::hide,
            Choice::Hide(false) => icon::unhide,
        })
    }
}

/// What a menu in a list is about.
#[derive(Clone)]
pub enum Subject {
    Clip(PathBuf),
    Several(Vec<Entry>),
    Folder(PathBuf),
}

/// The clip, the clips or the folder in a list whose menu is open.
#[derive(Default)]
pub struct About {
    what: Option<Subject>,
    at: Pos2,
    /// asked for in this frame
    fresh: bool,
    by_key: bool,
}

impl About {
    pub fn is(&self, path: &Path) -> bool {
        matches!(&self.what, Some(Subject::Clip(what) | Subject::Folder(what)) if what == path)
    }

    fn ask(&mut self, what: Subject, at: Pos2) {
        (self.what, self.at, self.fresh) = (Some(what), at, true);
    }

    pub fn ask_folder(&mut self, dir: &Path, at: Pos2) {
        self.ask(Subject::Folder(dir.to_path_buf()), at);
    }
}

/// The keyboard's own key for a menu.
pub fn key(ctx: &Context) -> bool {
    fresh(ctx, Key::Menu) || fresh_with(ctx, Modifiers::SHIFT, Key::F10)
}

impl Player {
    /// The menu of a clip in a list was asked for. One of several that are selected has the menu of all of them.
    pub(super) fn ask_about(&mut self, file: &Path, list: &[Entry], at: Pos2) {
        if self.picked.len() > 1 && self.picked.has(file) {
            return self.about.ask(Subject::Several(self.picked.of(list)), at);
        }
        self.picked.clear();
        self.about.ask(Subject::Clip(file.to_path_buf()), at);
    }

    /// What can be done with a clip that isn't necessarily the open one, with several, or with a folder.
    pub(super) fn clip_menu(&mut self, ctx: &Context, f: &Facts) {
        let id = Id::unique("clip-menu");
        let asked = std::mem::take(&mut self.about.fresh);
        if asked {
            // the key itself has been taken already
            self.about.by_key = !ctx.input(|i| i.pointer.secondary_clicked() || i.any_touches());
            ctx.memory_mut(|m| m.focused().into_iter().for_each(|id| m.surrender_focus(id)));
        } else if f.menu && self.about.what.is_some() && self.about.by_key && ctx.memory(|m| m.focused()).is_none() && !ctx.input(|i| i.pointer.is_moving()) {
            ctx.memory_mut(|m| m.move_focus(FocusDirection::Down));
        }
        let room = f.window.shrink(EDGE);
        let size = ctx.read_response(id).map_or(Vec2::ZERO, |r| r.rect.size());
        let at = self.about.at.min(room.max - size).max(room.min);
        let most = f.window.height() - 2.0 * (EDGE + 5.0);
        let what = self.about.what.clone();
        let shown = what.as_ref().and_then(|what| {
            Popup::new(id, ctx.clone(), at, LayerId::background())
                .kind(PopupKind::Menu)
                .open_memory(asked.then_some(SetOpenCommand::Bool(true)))
                .frame(theme::pane(self.glass(), theme::Pane::Raised).inner_margin(theme::MENU_MARGIN))
                .width(theme::MENU_WIDTH * theme::menu_scale(ctx))
                .show(|ui| {
                    menu_list(ui, most, |ui| match what {
                        Subject::Clip(file) => self.clip_items(ui, file),
                        Subject::Several(clips) => self.several_items(ui, clips),
                        Subject::Folder(dir) => self.folder_items(ui, dir),
                    })
                })
        });
        motion::ghost(ctx, Id::unique("clip-menu-ghost"), shown.as_ref().map(|s| s.response.layer_id), 0.10);
        let chosen = shown.map(|s| s.inner);
        if !Popup::is_id_open(ctx, id) {
            self.about = About::default();
        }
        match (what, chosen.flatten()) {
            (Some(Subject::Clip(file)), Some(choice)) => self.choose_for(ctx, choice, file, f),
            (Some(Subject::Several(clips)), Some(choice)) => self.choose_for_all(ctx, choice, clips, f),
            (Some(Subject::Folder(dir)), Some(choice)) => self.choose_for_folder(ctx, choice, dir, f),
            _ => {}
        }
    }

    fn several_items(&self, ui: &mut Ui, clips: &[Entry]) -> Option<Choice> {
        let mut choice = None;
        let mut item = |ui: &mut Ui, name: &str, key: &str, on: bool, what: Choice| {
            if menu_row(ui, what.icon(on), name, key, on, true).clicked() {
                choice = Some(what);
            }
        };
        theme::menu_head(ui, &picked::clips(clips.len()), &recoder::human_size(clips.iter().map(|e| e.size).sum()));
        if clips.iter().any(|e| in_bin(&e.path)) {
            let files: HashSet<&Path> = clips.iter().map(|e| e.path.as_path()).collect();
            if self.start.browse.binned().iter().any(|trashed| trashed.file.is_absolute() && files.contains(trashed.data())) {
                item(ui, "Restore", "R", false, Choice::Restore);
            }
            item(ui, "Delete", "Delete", false, Choice::Purge);
            return choice;
        }
        if self.settings.features.has(Feature::Fit) {
            item(ui, "Fit For Discord", "", false, Choice::FitAll);
        }
        if self.settings.features.has(Feature::Merge) {
            item(ui, "Merge", "", false, Choice::MergeAll);
        }
        item(ui, "Favourite", "B", clips.iter().all(|e| self.library.is_starred(&e.path)), Choice::Favourite);
        menu_rule(ui);
        item(ui, "Copy", "Ctrl+C", false, Choice::Copy);
        item(ui, RECYCLE, "Delete", false, Choice::Recycle);
        choice
    }

    fn folder_items(&self, ui: &mut Ui, dir: &Path) -> Option<Choice> {
        let mut choice = None;
        if in_bin(dir) {
            for (name, key, what, on) in [("Open", "Enter", Choice::Enter, true), (EMPTY, "", Choice::EmptyBin, !self.start.browse.binned().is_empty())] {
                if menu_row(ui, what.icon(false), name, key, false, on).clicked() {
                    choice = Some(what);
                }
            }
            return choice;
        }
        let mut item = |ui: &mut Ui, name: &str, key: &str, what: Choice| {
            if menu_row(ui, what.icon(false), name, key, false, true).clicked() {
                choice = Some(what);
            }
        };
        let hidden = self.library.hidden().is(dir);
        item(ui, "Open", "Enter", Choice::Enter);
        menu_rule(ui);
        item(ui, "Rename", "F2", Choice::Rename);
        item(ui, SHOW, "", Choice::Do(Do::Show(dir.to_path_buf())));
        item(ui, if hidden { "Unhide" } else { "Hide" }, "", Choice::Hide(!hidden));
        choice
    }

    fn choose_for_all(&mut self, ctx: &Context, choice: Choice, clips: Vec<Entry>, f: &Facts) {
        let files: Vec<PathBuf> = clips.iter().map(|e| e.path.clone()).collect();
        match choice {
            Choice::MergeAll => self.show_merge_all(ctx, clips),
            Choice::FitAll => self.show_fit_all(ctx, files),
            Choice::Favourite => self.star(&files, f.now),
            Choice::Copy => self.copy_files(ctx, files),
            Choice::Recycle => self.put_all_away(ctx, files),
            Choice::Restore => self.restore(ctx, &files),
            Choice::Purge => self.ask_purge(&files),
            _ => {}
        }
        ctx.request_repaint_after(Duration::from_millis(1));
    }

    fn choose_for_folder(&mut self, ctx: &Context, choice: Choice, dir: PathBuf, f: &Facts) {
        match choice {
            Choice::Enter => self.go_to_folder(dir),
            Choice::Rename => self.show_rename_folder(dir),
            Choice::Hide(hidden) => self.hide(ctx, &dir, hidden),
            Choice::EmptyBin => self.ask_empty(),
            what => self.choose(ctx, what, f),
        }
        ctx.request_repaint_after(Duration::from_millis(1));
    }

    fn clip_items(&self, ui: &mut Ui, file: &Path) -> Option<Choice> {
        let mut choice = None;
        let mut item = |ui: &mut Ui, name: &str, key: &str, on: bool, what: Choice| {
            if menu_row(ui, what.icon(on), name, key, on, true).clicked() {
                choice = Some(what);
            }
        };
        if self.clip.as_ref().is_none_or(|c| c.path != file) {
            item(ui, "Play", "", false, Choice::Do(Do::Play(file.to_path_buf())));
            menu_rule(ui);
        }
        if in_bin(file) {
            self.bin_items(ui, file, ["R", ""], &mut item);
            return choice;
        }
        if on_the_clip(ui, self.settings.features, false, &mut item) {
            menu_rule(ui);
        }
        item(ui, "Favourite", "B", self.library.is_starred(file), Choice::Favourite);
        item(ui, "Copy", "", false, Choice::Copy);
        item(ui, "Rename", "F2", false, Choice::Rename);
        item(ui, SHOW, "", false, Choice::Do(Do::Show(file.to_path_buf())));
        item(ui, RECYCLE, "", false, Choice::Recycle);
        choice
    }

    /// What can be done with a clip in the bin, but for playing it. `keys`: those of the two.
    fn bin_items(&self, ui: &mut Ui, file: &Path, [restore, delete]: [&str; 2], item: &mut impl FnMut(&mut Ui, &str, &str, bool, Choice)) {
        let Some(trashed) = self.trashed(file) else { return };
        if trashed.file.is_absolute() {
            item(ui, "Restore", restore, false, Choice::Restore);
        } else {
            // only Finder knows where it was
            item(ui, SHOW, "", false, Choice::Do(Do::Show(file.to_path_buf())));
        }
        item(ui, "Delete", delete, false, Choice::Purge);
    }

    /// All of it, also of the open clip while a stretch of that is marked.
    fn choose_for(&mut self, ctx: &Context, choice: Choice, file: PathBuf, f: &Facts) {
        match choice {
            Choice::Fit => self.show_fit_of(ctx, file),
            Choice::Blur => self.show_blur(ctx, file, None),
            Choice::Upscale => self.show_upscale(ctx, file, None),
            Choice::Share => self.show_share_of(ctx, file),
            Choice::Recode => self.show_recode(ctx, file, None),
            Choice::Vertical => self.show_vertical(ctx, file, None),
            Choice::Gif => self.show_gif(ctx, file, None),
            Choice::AddToMerge => {
                let heard = self.is_open(&file).then(|| self.heard_places());
                self.add_piece(Piece { source: file, range: None, heard });
            }
            Choice::Copy => {
                let heard = if self.is_open(&file) { self.heard_now() } else { sound::Heard::default() };
                self.copy_file(ctx, file, heard);
            }
            Choice::Rename => self.show_rename(file),
            Choice::Favourite => self.star(&[file], f.now),
            Choice::Recycle if self.clip.as_ref().is_some_and(|c| c.path == file) => self.recycle(ctx),
            Choice::Recycle => self.put_all_away(ctx, vec![file]),
            Choice::Restore => self.restore(ctx, &[file]),
            Choice::Purge => self.ask_purge(&[file]),
            what => self.choose(ctx, what, f),
        }
        ctx.request_repaint_after(Duration::from_millis(1));
    }

    pub(super) fn context_menu(&mut self, ctx: &Context, picture: &Response, f: &Facts) {
        // anywhere on the window's own surface: the picture, the controls, the start screen. The title strip has Windows' own
        let title = !f.fullscreen && f.pointer.is_some_and(|at| at.y < f.window.top() + TITLE);
        let right = self.panel.is_none()
            && ctx.input(|i| i.pointer.secondary_clicked())
            && !self.clips.is_under(f.pointer)
            && !self.about.fresh
            && f.pointer.is_some_and(|at| ctx.layer_id_at(at).is_none_or(|layer| layer.order == Order::Background));
        // where the desktop has none for windows, ours will do
        let theirs = f.pointer.filter(|_| right && title).is_some_and(|at| {
            Popup::close_all(ctx);
            self.native.system_menu(at)
        });
        let asked = right && !theirs;
        // the keyboard's own menu key, which closes it as well
        let key = self.panel.is_none() && self.about.what.is_none() && key(ctx);
        if asked || (key && !f.menu) {
            let top = pos2(f.window.center().x - theme::MENU_WIDTH * theme::menu_scale(ctx) / 2.0, f.window.top() + 24.0);
            self.menu_at = (f.pointer.unwrap_or(top), key);
            ctx.memory_mut(|m| m.focused().into_iter().for_each(|id| m.surrender_focus(id)));
        } else if key {
            Popup::close_all(ctx);
        } else if f.menu && self.menu_at.1 && ctx.memory(|m| m.focused()).is_none() && !ctx.input(|i| i.pointer.is_moving()) {
            // and its first line is lit
            ctx.memory_mut(|m| m.move_focus(FocusDirection::Down));
        }
        // all of it inside the window. Its size is known from its second frame on, and the first isn't shown
        let room = f.window.shrink(EDGE);
        let size = ctx.read_response(Popup::default_response_id(picture)).map_or(Vec2::ZERO, |r| r.rect.size());
        let popup = Popup::context_menu(picture)
            .at_position(self.menu_at.0.min(room.max - size).max(room.min))
            .open_memory((asked || (key && !f.menu)).then_some(SetOpenCommand::Bool(true)))
            .frame(theme::pane(self.glass(), theme::Pane::Raised).inner_margin(theme::MENU_MARGIN))
            .width(theme::MENU_WIDTH * theme::menu_scale(ctx));
        // the frame around the rows, and what is left free around that
        let most = f.window.height() - 2.0 * (EDGE + 5.0);
        let shown = popup.show(|ui| menu_list(ui, most, |ui| self.menu_items(ui, most)));
        motion::ghost(ctx, Id::unique("menu-ghost"), shown.as_ref().map(|s| s.response.layer_id), 0.10);
        if let Some(choice) = shown.and_then(|s| s.inner) {
            self.choose(ctx, choice, f);
        }
    }

    /// How the menu gets, beside Settings while its size or its icons are being changed. Only to be looked at.
    pub(super) fn menu_sample(&mut self, ctx: &Context, f: &Facts) {
        let (id, ghost) = (Id::unique("menu-sample"), Id::unique("menu-sample-ghost"));
        if f.down && f.now < self.sampled {
            self.sampled = f.now + SAMPLED;
        }
        let up = f.now < self.sampled && matches!(self.panel, Some(Panel::Settings));
        let whole = theme::MENU_WIDTH * theme::menu_scale(ctx) + 2.0 * f32::from(theme::MENU_MARGIN) + 2.0;
        let left = |sheet: Rect| (sheet.left() - 12.0 - whole).max(f.window.left() + EDGE);
        // over the names at most: the slider has to stay in sight
        let Some(left) = self.sheet.filter(|_| up).map(|sheet| (left(sheet), sheet)).filter(|(left, sheet)| left + whole < sheet.left() + 160.0) else {
            return motion::ghost(ctx, ghost, None, 0.14);
        };
        let wait = if f.down { SAMPLED / 2.0 } else { self.sampled - f.now + 0.001 };
        ctx.request_repaint_after(Duration::from_secs_f64(wait));
        let most = f.window.height() - 2.0 * (EDGE + 5.0);
        let area = Area::new(id).order(Order::Tooltip).interactable(false).constrain(false);
        let shown = area.pivot(Align2::LEFT_CENTER).fixed_pos(pos2(left.0, f.window.center().y)).show(ctx, |ui| {
            theme::pane(self.glass(), theme::Pane::Raised).inner_margin(theme::MENU_MARGIN).show(ui, |ui| {
                menu_list(ui, most, |ui| {
                    let mut item = |ui: &mut Ui, name: &str, key: &str, on: bool, what: Choice| drop(menu_row(ui, what.icon(on), name, key, on, true));
                    let with = self.settings.features;
                    if with.has(Feature::Trim) {
                        item(ui, "Trim", "T", false, Choice::Trim);
                    }
                    if on_the_clip(ui, with, true, &mut item) || with.has(Feature::Trim) {
                        menu_rule(ui);
                    }
                    item(ui, "Favourite", "B", false, Choice::Favourite);
                    item(ui, "Copy", "Ctrl+C", false, Choice::Copy);
                    if with.has(Feature::Trim) {
                        item(ui, "Copy Frame", "Ctrl+Shift+C", false, Choice::CopyFrame);
                    }
                    item(ui, "Rename", "F2", false, Choice::Rename);
                    item(ui, SHOW, "", false, Choice::Do(Do::Show(PathBuf::new())));
                    item(ui, RECYCLE, "Delete", false, Choice::Recycle);
                    menu_rule(ui);
                    menu_more(ui, icon::audio, "Audio", "All");
                    menu_more(ui, icon::speed, "Speed", "1×");
                    item(ui, "Loop", "", false, Choice::Loop);
                    item(ui, "Always On Top", "", false, Choice::OnTop);
                    menu_rule(ui);
                    item(ui, "Open", "O", false, Choice::Open);
                    item(ui, "Newest Clip", "N", false, Choice::Newest);
                    if with.has(Feature::Share) {
                        item(ui, "Uploads", "", false, Choice::Uploads);
                    }
                    item(ui, "Shortcuts", "F1", false, Choice::Shortcuts);
                    item(ui, "Settings", "", false, Choice::Settings);
                });
            });
        });
        motion::ghost(ctx, ghost, Some(shown.response.layer_id), 0.14);
    }

    fn menu_items(&mut self, ui: &mut Ui, most: f32) -> Option<Choice> {
        let now = self.transport.now();
        let trimming = self.trim.is_some();
        let mut choice = None;
        // among rows that may have a tick in front, the words begin where those do, without icons as well
        let (icons, ticks) = (self.settings.menu_icons, Cell::new(false));
        let mut item = |ui: &mut Ui, name: &str, key: &str, on: bool, what: Choice| {
            if menu_row(ui, what.icon(on).filter(|_| icons || !ticks.get()), name, key, on, true).clicked() {
                choice = Some(what);
            }
        };
        let config = || {
            let glass = self.glass();
            MenuConfig::new().submenu_gap(3.0).style(move |style: &mut egui::Style| theme::menu_style(style, glass))
        };

        let file = self.clip.as_ref().map(|c| c.path.clone());
        let with = self.settings.features;
        let added = if self.pieces.is_empty() || !with.has(Feature::Merge) { String::new() } else { picked::clips(self.pieces.len()) };
        if self.clip.is_none() && !added.is_empty() {
            item(ui, "Merge", &added, false, Choice::Merge);
            menu_rule(ui);
        }
        if now.loaded && trimming {
            item(ui, "Cut", "Enter", false, Choice::Cut);
            item(ui, "Cut And Copy", "Ctrl+C", false, Choice::CutAndCopy);
            item(ui, "Export", "E", false, Choice::Export);
            ui.add_space(4.0);
            let (top, wash) = (ui.cursor().min, ui.painter().add(eframe::egui::Shape::Noop));
            theme::menu_note(ui, "Selection Only", &self.trim.map_or(String::new(), |t| length(t.length())));
            on_the_clip(ui, with, true, &mut item);
            item(ui, "Loop Selection", "", self.settings.loop_playback, Choice::LoopSelection);
            // in the colour of the marks: these are about what lies between them
            let group = Rect::from_min_max(top, pos2(top.x + ui.min_rect().width(), ui.min_rect().bottom()));
            let edge = Stroke::new(1.0, theme::MARKER.gamma_multiply(0.36));
            ui.painter().set(wash, eframe::egui::epaint::RectShape::new(group, 7.0, theme::MARKER.gamma_multiply(0.05), edge, StrokeKind::Inside));
            ui.add_space(4.0);
            item(ui, "Copy Frame", "Ctrl+Shift+C", false, Choice::CopyFrame);
            if !added.is_empty() {
                item(ui, "Merge", &added, false, Choice::Merge);
            }
            menu_rule(ui);
        } else if let Some(file) = file.as_ref().filter(|file| in_bin(file)) {
            self.bin_items(ui, file, ["R", "Delete"], &mut item);
            if now.loaded && with.has(Feature::Trim) {
                item(ui, "Copy Frame", "Ctrl+Shift+C", false, Choice::CopyFrame);
            }
            menu_rule(ui);
        } else if now.loaded {
            if with.has(Feature::Trim) {
                item(ui, "Trim", "T", false, Choice::Trim);
            }
            let any = on_the_clip(ui, with, true, &mut item);
            if !added.is_empty() {
                item(ui, "Merge", &added, false, Choice::Merge);
            }
            if any || with.has(Feature::Trim) {
                menu_rule(ui);
            }
            item(ui, "Favourite", "B", file.as_ref().is_some_and(|file| self.library.is_starred(file)), Choice::Favourite);
            item(ui, "Copy", "Ctrl+C", false, Choice::Copy);
            if with.has(Feature::Trim) {
                item(ui, "Copy Frame", "Ctrl+Shift+C", false, Choice::CopyFrame);
            }
        }
        if let Some(file) = file.filter(|file| !trimming && (now.loaded || self.error.is_some()) && !in_bin(file)) {
            item(ui, "Rename", "F2", false, Choice::Rename);
            item(ui, SHOW, "", false, Choice::Do(Do::Show(file)));
            item(ui, RECYCLE, "Delete", false, Choice::Recycle);
            if let Some(last) = &self.last_cut {
                let more = menu_more(ui, icon::last_cut, "Last Cut", "");
                SubMenu::new().config(config()).show(ui, &more, |ui| {
                    menu_list(ui, most, |ui| {
                        item(ui, "Play", "", false, Choice::Do(Do::Play(last.file.clone())));
                        item(ui, "Copy", "", false, Choice::Do(Do::Copy(last.file.clone(), last.heard.clone())));
                        if with.has(Feature::Fit) {
                            item(ui, "Fit For Discord", "", false, Choice::Do(Do::Fit(last.file.clone(), last.heard.clone())));
                        }
                        item(ui, SHOW, "", false, Choice::Do(Do::Show(last.file.clone())));
                        item(ui, "Finish", "", false, Choice::Do(Do::Finish { source: last.source.clone(), cut: last.file.clone() }));
                    })
                });
            }
            menu_rule(ui);
        }

        // what a small window has no room for in its title bar
        let [recent, favourites, sort] = self.start.no_room.map(|gone| gone && self.clip.is_none() && self.error.is_none());
        if recent {
            item(ui, "Recent", "", false, Choice::Recent);
        }
        if favourites {
            item(ui, "Favourites", "", self.start.starred, Choice::Favourites);
        }
        if sort {
            let more = menu_more(ui, icons::sort, "Sort By", self.settings.sort.name());
            SubMenu::new().config(config()).show(ui, &more, |ui| {
                menu_list(ui, most, |ui| {
                    for (sort, name) in Sort::ALL {
                        item(ui, name, "", self.settings.sort == sort, Choice::SortBy(sort));
                    }
                    menu_rule(ui);
                    item(ui, "Reverse Order", "", self.settings.sort_back, Choice::SortBack);
                })
            });
        }
        if recent || favourites || sort {
            menu_rule(ui);
        }
        if self.clip.is_none() && self.settings.browsing && self.error.is_none() && !self.start.starred && !self.start.browse.is_bin() {
            item(ui, "New Folder", "", false, Choice::NewFolder);
            item(ui, "Show Hidden Folders", "", self.settings.show_hidden, Choice::ShowHidden);
            menu_rule(ui);
        }

        if now.loaded {
            let heard = self.clip.as_ref().map(|c| c.heard.clone()).unwrap_or_default();
            let audio = self.audio_choices();
            let set = file_levels(self);
            if audio.len() == 1 && with.has(Feature::Volume) {
                item(ui, "Track Volume", "", set, Choice::TrackVolume);
            }
            if audio.len() > 1 {
                let more = menu_more(ui, icon::audio, "Audio", audio.iter().find(|c| c.tracks == heard).map_or("", |c| c.name.as_str()));
                SubMenu::new().config(config()).show(ui, &more, |ui| {
                    menu_list(ui, most, |ui| {
                        for choice in audio {
                            let name = choice.name.clone();
                            item(ui, &name, "", choice.tracks == heard, Choice::Hear(choice));
                        }
                        if with.has(Feature::Volume) {
                            menu_rule(ui);
                            ticks.set(true);
                            item(ui, "Track Volume", "", set, Choice::TrackVolume);
                            ticks.set(false);
                        }
                    })
                });
            }
            let state = self.transport.mpv.state();
            let subtitles: Vec<_> = state.tracks.iter().filter(|t| t.kind == Kind::Subtitle).collect();
            let names = sound::names(subtitles.iter().copied());
            let chosen = subtitles.iter().position(|t| t.selected);
            let more = menu_more(ui, icon::subtitles, "Subtitles", chosen.map_or(if subtitles.is_empty() { "" } else { "Off" }, |i| names[i].as_str()));
            SubMenu::new().config(config()).show(ui, &more, |ui| {
                menu_list(ui, most, |ui| {
                    if !subtitles.is_empty() {
                        item(ui, "Off", "", chosen.is_none(), Choice::Subtitles(None));
                        for (track, name) in subtitles.iter().zip(&names) {
                            item(ui, name, "", track.selected, Choice::Subtitles(Some(track.id)));
                        }
                        menu_rule(ui);
                    }
                    ticks.set(!subtitles.is_empty());
                    item(ui, "Add File", "", false, Choice::AddSubtitles);
                    item(ui, "Visual Options", "", false, Choice::SubtitleLook);
                    ticks.set(false);
                })
            });
            let more = menu_more(ui, icon::speed, "Speed", &speed_text(now.speed));
            SubMenu::new().config(config()).show(ui, &more, |ui| {
                menu_list(ui, most, |ui| {
                    for speed in SPEEDS {
                        item(ui, &speed_text(speed), "", (speed - now.speed).abs() < 0.001, Choice::Speed(speed));
                    }
                })
            });
            if !trimming {
                item(ui, "Loop", "", self.settings.loop_playback, Choice::Loop);
            }
        }
        if self.native.can_stay_on_top() {
            item(ui, "Always On Top", "", self.on_top, Choice::OnTop);
        }
        menu_rule(ui);
        item(ui, "Open", if trimming { "Ctrl+O" } else { "O" }, false, Choice::Open);
        if self.clip.is_none() {
            item(ui, SELECT, "", false, Choice::Directory);
        }
        if self.clip.is_some() || self.start.has_clips() {
            item(ui, "Newest Clip", if trimming { "" } else { "N" }, false, Choice::Newest);
        }
        // what went up can still be taken down
        if with.has(Feature::Share) || !self.shared.is_empty() {
            item(ui, "Uploads", "", false, Choice::Uploads);
        }
        item(ui, "Shortcuts", "F1", false, Choice::Shortcuts);
        item(ui, "Settings", "", false, Choice::Settings);
        choice
    }

    /// What was chosen in the menu bar. A dialog leaves nothing there to choose.
    #[cfg(target_os = "macos")]
    pub(super) fn menu_bar(&mut self, ctx: &Context, f: &Facts) {
        let (now, no_dialog) = (self.transport.now(), self.panel.is_none() && self.naming.is_none());
        let file = self.clip.as_ref().map(|c| c.path.clone()).filter(|file| self.trim.is_none() && (now.loaded || self.error.is_some()) && !in_bin(file));
        let binned = self.clip.as_ref().is_some_and(|c| self.trashed(&c.path).is_some_and(|trashed| trashed.file.is_absolute()));
        let gif = self.settings.features.has(Feature::Gif) && self.current().is_some_and(|file| !in_bin(file));
        self.native.show_menu(MenuState {
            no_dialog,
            undo: self.can_undo(),
            gif,
            binned,
            newest: self.clip.is_some() || self.start.has_clips(),
            file: file.is_some(),
            loaded: now.loaded,
            speed: now.speed,
            loops: self.settings.loop_playback,
            muted: now.muted,
        });
        while let Some(chosen) = self.native.menu_choice() {
            if !no_dialog {
                continue;
            }
            // one that is still open here is about something else
            Popup::close_all(ctx);
            let choice = match (chosen, &file) {
                (MenuChoice::Open, _) => Choice::Open,
                (MenuChoice::Newest, _) => Choice::Newest,
                (MenuChoice::Settings, _) => Choice::Settings,
                (MenuChoice::Shortcuts, _) => Choice::Shortcuts,
                (MenuChoice::Rename, Some(_)) => Choice::Rename,
                (MenuChoice::Show, Some(file)) => Choice::Do(Do::Show(file.clone())),
                (MenuChoice::Trash, Some(_)) => Choice::Recycle,
                (MenuChoice::Restore, _) if binned => Choice::Restore,
                (MenuChoice::Gif, _) if gif => Choice::Gif,
                (MenuChoice::Undo, _) => {
                    self.undo_last(ctx);
                    continue;
                }
                (MenuChoice::Speed(speed), _) if now.loaded => Choice::Speed(speed),
                (MenuChoice::Loop, _) if now.loaded => Choice::Loop,
                (MenuChoice::Mute, _) if now.loaded => {
                    self.transport.toggle_mute();
                    self.show_volume(f.now);
                    continue;
                }
                _ => continue,
            };
            self.choose(ctx, choice, f);
            return;
        }
    }

    fn choose(&mut self, ctx: &Context, choice: Choice, f: &Facts) {
        let now = self.transport.now();
        match choice {
            Choice::Trim => self.trim_rest(&now, f.now),
            Choice::Cut => self.cut(ctx, &now, f.now),
            Choice::CutAndCopy => self.cut_and_copy(ctx, &now, f.now),
            Choice::Export => self.export(ctx, &now, f.now),
            Choice::Fit => self.open_fit(ctx, f.now),
            Choice::Blur => self.open_blur(ctx, f.now),
            Choice::Upscale => self.open_upscale(ctx, f.now),
            Choice::Share => self.open_share(ctx, f.now),
            Choice::Recode => self.open_recode(ctx, f.now),
            Choice::Vertical => self.open_vertical(ctx, f.now),
            Choice::Gif => self.open_gif(ctx, f.now),
            Choice::AddToMerge => self.add_open(f.now),
            Choice::Merge => self.show_merge(ctx),
            Choice::TrackVolume => self.show_volume_of_tracks(),
            Choice::Copy => self.copy_clip(ctx),
            Choice::CopyFrame => self.copy_frame(ctx),
            Choice::Do(what) => self.act(ctx, what),
            Choice::Recycle => self.recycle(ctx),
            Choice::Restore | Choice::Purge => {
                let file = self.clip.as_ref().map(|c| c.path.clone());
                file.into_iter().for_each(|file| if matches!(choice, Choice::Restore) { self.restore(ctx, &[file]) } else { self.ask_purge(&[file]) });
            }
            Choice::Hear(choice) => self.hear_and_say(choice, f.now),
            Choice::Subtitles(id) => self.see(id),
            Choice::AddSubtitles => self.pick_subtitles(ctx),
            Choice::SubtitleLook => self.show_look(),
            Choice::Speed(speed) => {
                self.transport.mpv.set_speed(speed);
                self.say(speed_text(speed), f.now);
            }
            Choice::Loop | Choice::LoopSelection => self.toggle_loop(),
            Choice::OnTop => {
                self.on_top = !self.on_top;
                let level = if self.on_top { egui::WindowLevel::AlwaysOnTop } else { egui::WindowLevel::Normal };
                ctx.send_viewport_cmd(ViewportCommand::WindowLevel(level));
                #[cfg(target_os = "macos")]
                self.native.stay_on_top(self.on_top);
            }
            Choice::Open => self.pick_file(ctx),
            Choice::Directory => self.pick_directory(ctx),
            Choice::Rename => self.start_naming(),
            Choice::Favourite => {
                let file = self.clip.as_ref().map(|c| c.path.clone());
                file.into_iter().for_each(|file| self.star(&[file], f.now));
            }
            Choice::NewFolder => self.show_new_folder(),
            Choice::ShowHidden => self.settings.show_hidden = !self.settings.show_hidden,
            Choice::Recent => self.go_to_page(false),
            Choice::Favourites => self.turn_favourites(),
            Choice::SortBy(sort) => self.settings.sort = sort,
            Choice::SortBack => self.settings.sort_back = !self.settings.sort_back,
            // only what is in a list has these
            Choice::FitAll | Choice::MergeAll | Choice::Enter | Choice::Hide(_) | Choice::EmptyBin => {}
            Choice::Newest => self.open_newest(ctx),
            Choice::Uploads => self.panel = Some(Panel::Uploads),
            Choice::Shortcuts => self.panel = Some(Panel::Shortcuts),
            Choice::Settings => self.show_settings(ctx),
        }
        ctx.request_repaint_after(Duration::from_millis(1));
    }
}

/// Whether one of the open clip's tracks is louder or quieter than it was recorded.
fn file_levels(player: &Player) -> bool {
    player.clip.as_ref().is_some_and(|clip| !player.hearing.levels(&clip.path).is_empty())
}

/// What can be made of the clip, or of the part of it that is marked. `open`: it is the one that keys are about. False when
/// nothing of that is wanted.
fn on_the_clip(ui: &mut Ui, with: Features, open: bool, item: &mut impl FnMut(&mut Ui, &str, &str, bool, Choice)) -> bool {
    let all = [
        (Feature::Fit, "Fit For Discord", Choice::Fit),
        (Feature::Blur, "Blur", Choice::Blur),
        (Feature::Upscale, "CTT Upscale", Choice::Upscale),
        (Feature::Vertical, "Vertical Crop", Choice::Vertical),
        (Feature::Gif, "Export As GIF", Choice::Gif),
        (Feature::Share, "Share", Choice::Share),
        (Feature::Recode, "Re-encode", Choice::Recode),
        (Feature::Merge, "Add To Merge", Choice::AddToMerge),
    ];
    let mut any = false;
    for (_, name, what) in all.into_iter().filter(|(feature, ..)| with.has(*feature)) {
        let key = if open && matches!(what, Choice::Gif) { "G" } else { "" };
        item(ui, name, key, false, what);
        any = true;
    }
    any
}
