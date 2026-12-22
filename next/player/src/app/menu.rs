//! The right-click menus. The one of the window: while a stretch is marked, it is about that stretch; before a clip is open,
//! about the player. And the one of a clip in a list, which is about that file, whatever is open.

use std::path::{Path, PathBuf};
use std::time::Duration;

use eframe::egui::containers::menu::{MenuConfig, SubMenu};
use eframe::egui::{
    self, pos2, Context, FocusDirection, Id, Key, LayerId, Modifiers, Order, Popup, PopupKind, Pos2, Rect, Response, SetOpenCommand, Stroke, StrokeKind, Ui, Vec2,
    ViewportCommand,
};

use super::{dialogs::Panel, jobs::Do, picked, sound, Facts, Player};
use crate::chrome::{speed_text, TITLE};
use crate::clock::length;
use crate::folder::Entry;
use crate::input::{fresh, fresh_with};
use crate::motion;
use crate::mpv::Kind;
use crate::panels::Piece;
use crate::theme::{self, menu_item, menu_list, menu_more, menu_rule};

/// How near it comes to the edges of the window.
const EDGE: f32 = 4.0;
const SPEEDS: [f64; 5] = [0.25, 0.5, 1.0, 1.5, 2.0];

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
    Hear(sound::Choice),
    Subtitles(Option<i64>),
    Speed(f64),
    Loop,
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
    TrackVolume,
    NewFolder,
    ShowHidden,
    /// into a folder, by a click on it
    Enter,
    Hide(bool),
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
            self.about.by_key = key(ctx);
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
                .width(theme::MENU_WIDTH)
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
            if menu_item(ui, name, key, on, true).clicked() {
                choice = Some(what);
            }
        };
        theme::menu_head(ui, &picked::clips(clips.len()), &recoder::human_size(clips.iter().map(|e| e.size).sum()));
        item(ui, "Fit for Discord", "", false, Choice::FitAll);
        item(ui, "Merge", "", false, Choice::MergeAll);
        item(ui, "Favourite", "B", clips.iter().all(|e| self.library.is_starred(&e.path)), Choice::Favourite);
        menu_rule(ui);
        item(ui, "Copy", "Ctrl+C", false, Choice::Copy);
        item(ui, "Recycle", "Delete", false, Choice::Recycle);
        choice
    }

    fn folder_items(&self, ui: &mut Ui, dir: &Path) -> Option<Choice> {
        let mut choice = None;
        let mut item = |ui: &mut Ui, name: &str, key: &str, what: Choice| {
            if menu_item(ui, name, key, false, true).clicked() {
                choice = Some(what);
            }
        };
        let hidden = self.library.hidden().is(dir);
        item(ui, "Open", "Enter", Choice::Enter);
        menu_rule(ui);
        item(ui, "Rename", "F2", Choice::Rename);
        item(ui, "Show in folder", "", Choice::Do(Do::Show(dir.to_path_buf())));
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
            _ => {}
        }
        ctx.request_repaint_after(Duration::from_millis(1));
    }

    fn choose_for_folder(&mut self, ctx: &Context, choice: Choice, dir: PathBuf, f: &Facts) {
        match choice {
            Choice::Enter => self.go_to_folder(dir),
            Choice::Rename => self.show_rename_folder(dir),
            Choice::Hide(hidden) => self.hide(ctx, &dir, hidden),
            what => self.choose(ctx, what, f),
        }
        ctx.request_repaint_after(Duration::from_millis(1));
    }

    fn clip_items(&self, ui: &mut Ui, file: &Path) -> Option<Choice> {
        let mut choice = None;
        let mut item = |ui: &mut Ui, name: &str, key: &str, on: bool, what: Choice| {
            if menu_item(ui, name, key, on, true).clicked() {
                choice = Some(what);
            }
        };
        if self.clip.as_ref().is_none_or(|c| c.path != file) {
            item(ui, "Play", "", false, Choice::Do(Do::Play(file.to_path_buf())));
            menu_rule(ui);
        }
        on_the_clip(ui, &mut item);
        menu_rule(ui);
        item(ui, "Favourite", "B", self.library.is_starred(file), Choice::Favourite);
        item(ui, "Copy", "", false, Choice::Copy);
        item(ui, "Rename", "F2", false, Choice::Rename);
        item(ui, "Show in folder", "", false, Choice::Do(Do::Show(file.to_path_buf())));
        item(ui, "Recycle", "", false, Choice::Recycle);
        choice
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
            Choice::Recycle => self.put_away(ctx, file, None),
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
        if let Some(at) = f.pointer.filter(|_| right && title) {
            Popup::close_all(ctx);
            self.native.system_menu(at);
        }
        let asked = right && !title;
        // the keyboard's own menu key, which closes it as well
        let key = self.panel.is_none() && self.about.what.is_none() && key(ctx);
        if asked || (key && !f.menu) {
            let top = pos2(f.window.center().x - theme::MENU_WIDTH / 2.0, f.window.top() + 24.0);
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
            .width(theme::MENU_WIDTH);
        // the frame around the rows, and what is left free around that
        let most = f.window.height() - 2.0 * (EDGE + 5.0);
        let shown = popup.show(|ui| menu_list(ui, most, |ui| self.menu_items(ui, most)));
        motion::ghost(ctx, Id::unique("menu-ghost"), shown.as_ref().map(|s| s.response.layer_id), 0.10);
        if let Some(choice) = shown.and_then(|s| s.inner) {
            self.choose(ctx, choice, f);
        }
    }

    fn menu_items(&mut self, ui: &mut Ui, most: f32) -> Option<Choice> {
        let now = self.transport.now();
        let trimming = self.trim.is_some();
        let mut choice = None;
        let mut item = |ui: &mut Ui, name: &str, key: &str, on: bool, what: Choice| {
            if menu_item(ui, name, key, on, true).clicked() {
                choice = Some(what);
            }
        };
        let config = || {
            let glass = self.glass();
            MenuConfig::new().submenu_gap(3.0).style(move |style: &mut egui::Style| theme::menu_style(style, glass))
        };

        let file = self.clip.as_ref().map(|c| c.path.clone());
        let added = if self.pieces.is_empty() { String::new() } else { picked::clips(self.pieces.len()) };
        if self.clip.is_none() && !added.is_empty() {
            item(ui, "Merge", &added, false, Choice::Merge);
            menu_rule(ui);
        }
        if now.loaded && trimming {
            item(ui, "Cut", "Enter", false, Choice::Cut);
            item(ui, "Cut and copy", "Ctrl+C", false, Choice::CutAndCopy);
            item(ui, "Export", "E", false, Choice::Export);
            ui.add_space(4.0);
            let top = ui.cursor().min;
            theme::menu_note(ui, "Selection only", &self.trim.map_or(String::new(), |t| length(t.length())));
            on_the_clip(ui, &mut item);
            // in the colour of the marks: these are about what lies between them
            let group = Rect::from_min_max(top, pos2(top.x + theme::MENU_WIDTH, ui.min_rect().bottom()));
            ui.painter().rect_stroke(group, 7.0, Stroke::new(1.5, theme::MARKER), StrokeKind::Outside);
            ui.add_space(4.0);
            item(ui, "Copy frame", "Ctrl+Shift+C", false, Choice::CopyFrame);
            if !added.is_empty() {
                item(ui, "Merge", &added, false, Choice::Merge);
            }
            menu_rule(ui);
        } else if now.loaded {
            item(ui, "Trim", "T", false, Choice::Trim);
            on_the_clip(ui, &mut item);
            if !added.is_empty() {
                item(ui, "Merge", &added, false, Choice::Merge);
            }
            menu_rule(ui);
            item(ui, "Favourite", "B", file.as_ref().is_some_and(|file| self.library.is_starred(file)), Choice::Favourite);
            item(ui, "Copy", "Ctrl+C", false, Choice::Copy);
            item(ui, "Copy frame", "Ctrl+Shift+C", false, Choice::CopyFrame);
        }
        if let Some(file) = file.filter(|_| !trimming && (now.loaded || self.error.is_some())) {
            item(ui, "Rename", "F2", false, Choice::Rename);
            item(ui, "Show in folder", "", false, Choice::Do(Do::Show(file)));
            item(ui, "Recycle", "Delete", false, Choice::Recycle);
            if let Some(last) = &self.last_cut {
                let more = menu_more(ui, "Last cut", "");
                SubMenu::new().config(config()).show(ui, &more, |ui| {
                    menu_list(ui, most, |ui| {
                        item(ui, "Play", "", false, Choice::Do(Do::Play(last.file.clone())));
                        item(ui, "Copy", "", false, Choice::Do(Do::Copy(last.file.clone(), last.heard.clone())));
                        item(ui, "Fit for Discord", "", false, Choice::Do(Do::Fit(last.file.clone(), last.heard.clone())));
                        item(ui, "Show in folder", "", false, Choice::Do(Do::Show(last.file.clone())));
                        item(ui, "Finish", "", false, Choice::Do(Do::Finish { source: last.source.clone(), cut: last.file.clone() }));
                    })
                });
            }
            menu_rule(ui);
        }

        if self.clip.is_none() && self.settings.browsing && self.error.is_none() {
            item(ui, "New folder", "", false, Choice::NewFolder);
            item(ui, "Show hidden folders", "", self.settings.show_hidden, Choice::ShowHidden);
            menu_rule(ui);
        }

        if now.loaded {
            let heard = self.clip.as_ref().map(|c| c.heard.clone()).unwrap_or_default();
            let audio = self.audio_choices();
            let set = file_levels(self);
            if audio.len() == 1 {
                item(ui, "Track volume", "", set, Choice::TrackVolume);
            }
            if audio.len() > 1 {
                let more = menu_more(ui, "Audio", audio.iter().find(|c| c.tracks == heard).map_or("", |c| c.name.as_str()));
                SubMenu::new().config(config()).show(ui, &more, |ui| {
                    menu_list(ui, most, |ui| {
                        for choice in audio {
                            let name = choice.name.clone();
                            item(ui, &name, "", choice.tracks == heard, Choice::Hear(choice));
                        }
                        menu_rule(ui);
                        item(ui, "Track volume", "", set, Choice::TrackVolume);
                    })
                });
            }
            let state = self.transport.mpv.state();
            let subtitles: Vec<_> = state.tracks.iter().filter(|t| t.kind == Kind::Subtitle).collect();
            if !subtitles.is_empty() {
                let names = sound::names(subtitles.iter().copied());
                let chosen = subtitles.iter().position(|t| t.selected);
                let more = menu_more(ui, "Subtitles", chosen.map_or("Off", |i| names[i].as_str()));
                SubMenu::new().config(config()).show(ui, &more, |ui| {
                    menu_list(ui, most, |ui| {
                        item(ui, "Off", "", chosen.is_none(), Choice::Subtitles(None));
                        for (track, name) in subtitles.iter().zip(&names) {
                            item(ui, name, "", track.selected, Choice::Subtitles(Some(track.id)));
                        }
                    })
                });
            }
            let more = menu_more(ui, "Speed", &speed_text(now.speed));
            SubMenu::new().config(config()).show(ui, &more, |ui| {
                menu_list(ui, most, |ui| {
                    for speed in SPEEDS {
                        item(ui, &speed_text(speed), "", (speed - now.speed).abs() < 0.001, Choice::Speed(speed));
                    }
                })
            });
            item(ui, if trimming { "Loop selection" } else { "Loop" }, "", self.settings.loop_playback, Choice::Loop);
        }
        item(ui, "Always on top", "", self.on_top, Choice::OnTop);
        menu_rule(ui);
        item(ui, "Open", if trimming { "Ctrl+O" } else { "O" }, false, Choice::Open);
        if self.clip.is_none() {
            item(ui, "Select directory", "", false, Choice::Directory);
        }
        if self.clip.is_some() || self.start.has_clips() {
            item(ui, "Newest clip", if trimming { "" } else { "N" }, false, Choice::Newest);
        }
        item(ui, "Uploads", "", false, Choice::Uploads);
        item(ui, "Shortcuts", "F1", false, Choice::Shortcuts);
        item(ui, "Settings", "", false, Choice::Settings);
        choice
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
            Choice::AddToMerge => self.add_open(f.now),
            Choice::Merge => self.show_merge(ctx),
            Choice::TrackVolume => self.show_volume_of_tracks(),
            Choice::Copy => self.copy_clip(ctx),
            Choice::CopyFrame => self.copy_frame(ctx),
            Choice::Do(what) => self.act(ctx, what),
            Choice::Recycle => self.recycle(ctx),
            Choice::Hear(choice) => self.hear_and_say(choice, f.now),
            Choice::Subtitles(id) => {
                let id = id.map_or("no".into(), |id| id.to_string());
                self.transport.mpv.set("sid", &id);
            }
            Choice::Speed(speed) => {
                self.transport.mpv.set_speed(speed);
                self.say(speed_text(speed), f.now);
            }
            Choice::Loop => self.toggle_loop(),
            Choice::OnTop => {
                self.on_top = !self.on_top;
                let level = if self.on_top { egui::WindowLevel::AlwaysOnTop } else { egui::WindowLevel::Normal };
                ctx.send_viewport_cmd(ViewportCommand::WindowLevel(level));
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
            // only what is in a list has these
            Choice::FitAll | Choice::MergeAll | Choice::Enter | Choice::Hide(_) => {}
            Choice::Newest => self.open_newest(ctx),
            Choice::Uploads => self.panel = Some(Panel::Uploads),
            Choice::Shortcuts => self.panel = Some(Panel::Shortcuts),
            Choice::Settings => self.panel = Some(Panel::Settings),
        }
        ctx.request_repaint_after(Duration::from_millis(1));
    }
}

/// Whether one of the open clip's tracks is louder or quieter than it was recorded.
fn file_levels(player: &Player) -> bool {
    player.clip.as_ref().is_some_and(|clip| !player.hearing.levels(&clip.path).is_empty())
}

/// What can be made of the clip, or of the part of it that is marked.
fn on_the_clip(ui: &mut Ui, item: &mut impl FnMut(&mut Ui, &str, &str, bool, Choice)) {
    item(ui, "Fit for Discord", "", false, Choice::Fit);
    item(ui, "Blur", "", false, Choice::Blur);
    item(ui, "CTT upscale", "", false, Choice::Upscale);
    item(ui, "Vertical crop", "", false, Choice::Vertical);
    item(ui, "Share", "", false, Choice::Share);
    item(ui, "Re-encode", "", false, Choice::Recode);
    item(ui, "Add to merge", "", false, Choice::AddToMerge);
}
