//! The list of clips. It slides out on the left when the clip's name is clicked, and stays while one clip after another
//! is looked at.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use eframe::egui::{self, pos2, vec2, Align2, Context, Id, Rect, Role, ScrollArea, Sense, TextureOptions, Ui, UiBuilder, WidgetInfo};

use super::start::{age, menu_asked, thumbnail, Does, Thumbnail, MOMENT};
use super::{Facts, Player};
use crate::folder::{self, Entry};
use crate::later::Later;
use crate::peek::{For, Picture};
use crate::theme::{self, T1, T2};
use crate::{chrome, input, motion};

const EDGE: f32 = 8.0;
const HEAD: f32 = 48.0;
const ROW: f32 = 62.0;
const PICTURE: egui::Vec2 = vec2(88.0, 50.0);
/// Pictures that are kept. Each is some 20 KB.
const MOST: usize = 300;

/// Which clips are listed.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Of {
    #[default]
    All,
    Folder,
}

#[derive(Default)]
pub struct Clips {
    open: bool,
    of: Of,
    /// wherever clips are likely to be, newest first
    found: Later<Vec<Entry>>,
    all: Vec<Entry>,
    pictures: HashMap<PathBuf, Thumbnail>,
    /// what pictures were last asked for
    asked: Vec<PathBuf>,
    /// the clip that was last made sure to be in view
    shown: Option<PathBuf>,
    /// how far it is scrolled, and how much is in view
    view: [f32; 2],
    place: Option<Rect>,
}

impl Clips {
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Whether the wheel and the right button belong to it here.
    pub fn is_under(&self, pointer: Option<egui::Pos2>) -> bool {
        self.open && self.place.zip(pointer).is_some_and(|(place, at)| place.contains(at))
    }

    /// Whether it was open.
    pub fn close(&mut self) -> bool {
        std::mem::take(&mut self.open)
    }

    /// Whoever makes the pictures was told to stop: the ones that are missing have to be asked for again.
    pub fn ask_again(&mut self) {
        self.asked.clear();
    }

    pub fn toggle(&mut self) {
        self.open = !self.open;
        if self.open {
            (self.shown, self.view) = (None, [0.0; 2]);
            self.refresh();
        }
    }

    /// Look again: there may be new ones.
    pub fn refresh(&mut self) {
        self.found = Later::default();
        self.ask_again();
    }

    pub fn renamed(&mut self, old: &Path, new: &Path) {
        self.all.iter_mut().filter(|e| e.path == old).for_each(|e| e.path = new.to_path_buf());
        self.pictures.remove(old).into_iter().for_each(|picture| drop(self.pictures.insert(new.to_path_buf(), picture)));
    }

    pub fn take(&mut self, ctx: &Context, picture: Picture) {
        let landed = ctx.input(|i| i.time);
        let texture = ctx.load_texture("clip", picture.image, TextureOptions::LINEAR);
        if self.pictures.len() >= MOST {
            self.pictures.retain(|path, _| self.asked.contains(path));
        }
        self.pictures.insert(picture.path, Thumbnail { texture, landed, duration: picture.duration });
    }
}

/// How far to scroll for this row to be in view: not at all if it is, and else until it is in the middle.
fn scroll_to(row: usize, [from, tall]: [f32; 2]) -> Option<f32> {
    let top = row as f32 * ROW;
    let seen = tall > 0.0 && top >= from && top + ROW <= from + tall;
    (!seen).then(|| (top + ROW / 2.0 - tall / 2.0).max(0.0))
}

impl Player {
    /// Between the title and the controls, over the picture, but under the small ones that the timeline shows.
    pub(super) fn clip_list(&mut self, ui: &mut Ui, f: &Facts) {
        let ctx = &ui.ctx().clone();
        let up = motion::fade(ctx, Id::unique("clips"), self.clips.open, 0.20, 0.14);
        if up <= 0.0 {
            (self.clips.place, self.clips.pictures) = (None, HashMap::new());
            return;
        }
        let foot = if self.trim.is_some() { chrome::ROW + 72.0 } else { chrome::ROW };
        let size = vec2((f.window.width() * 0.3).clamp(304.0, 360.0).min(f.window.width() - 2.0 * EDGE), f.window.height() - chrome::TITLE - foot - EDGE);
        let place = Rect::from_min_size(f.window.min + vec2(EDGE, chrome::TITLE), size.max(vec2(0.0, HEAD + ROW)));
        self.clips.place = Some(place);
        let away = if motion::reduced(ctx) { 0.0 } else { (1.0 - up) * (place.width() + 2.0 * EDGE) };
        let place = place.translate(vec2(-away.round(), 0.0));
        let mut part = super::faded(ui, place, up);
        // what is on its way out can't be clicked any more
        let sense = if self.clips.open { input::GROUND } else { Sense::hover() };
        part.interact(place, Id::unique("clip-list"), sense);
        part.painter().add(theme::pane(self.glass(), theme::Pane::Dialog).paint(place));
        let chosen = self.clip_rows(&mut part, place).filter(|_| self.clips.open);
        if let Some(path) = chosen {
            self.load(ctx, &path, 0.0, true);
        }
    }

    fn clip_rows(&mut self, ui: &mut Ui, rect: Rect) -> Option<PathBuf> {
        let ctx = ui.ctx().clone();
        let dirs = self.clip_folders();
        self.clips.found.ask(&ctx, move || folder::newest_under(&dirs, usize::MAX));
        if self.clips.found.poll() {
            self.clips.all = self.clips.found.get().cloned().unwrap_or_default();
        }

        let head = rect.with_max_y(rect.top() + HEAD).shrink2(vec2(EDGE, 8.0));
        let mut of = self.clips.of;
        let picked = ui.scope_builder(UiBuilder::new().max_rect(head), |ui| theme::segmented(ui, &mut of, &[(Of::All, "All clips"), (Of::Folder, "This folder")])).inner;
        if picked {
            (self.clips.of, self.clips.shown, self.clips.view[1]) = (of, None, 0.0);
        }

        let current = self.clip.as_ref().map(|c| c.path.clone());
        let entries: Vec<&Entry> = match of {
            Of::All => self.clips.all.iter().filter(|e| !self.folder.is_leaving(&e.path)).collect(),
            Of::Folder => self.folder.entries().iter().collect(),
        };
        let body = rect.with_min_y(rect.top() + HEAD);
        if entries.is_empty() {
            if self.clips.found.get().is_some() {
                ui.painter().text(body.center(), Align2::CENTER_CENTER, "No clips", theme::text(13.0), T2);
            }
            return None;
        }

        let mut scroll = ScrollArea::vertical().id_salt(("clips", of == Of::All)).auto_shrink(false).max_height(body.height());
        if let Some(row) = current.as_ref().filter(|path| self.clips.shown.as_ref() != Some(path)).and_then(|path| entries.iter().position(|e| e.path == *path)) {
            let view = [self.clips.view[0], if self.clips.view[1] > 0.0 { self.clips.view[1] } else { 0.0 }];
            if let Some(to) = scroll_to(row, view) {
                // before it has been drawn once, its height is that of the place it gets
                let to = if view[1] > 0.0 { to } else { (to - body.height() / 2.0).max(0.0) };
                scroll = scroll.vertical_scroll_offset(to);
            }
            self.clips.shown.clone_from(&current);
        }
        let (mut chosen, now) = (None, SystemTime::now());
        let mut in_view = Vec::new();
        let output = ui
            .scope_builder(UiBuilder::new().max_rect(body), |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                theme::calm_scroll(ui);
                scroll.show_rows(ui, ROW, entries.len(), |ui, rows| {
                    for entry in &entries[rows] {
                        let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::hover());
                        in_view.push(entry.path.clone());
                        let picture = self.clips.pictures.get(&entry.path);
                        let does = clip_row(ui, row, entry, picture, [current.as_deref() == Some(&entry.path), self.about.is(&entry.path)], of == Of::All, now);
                        if let Some(at) = does.menu.filter(|_| self.clips.open) {
                            self.about.ask(&entry.path, at);
                        }
                        if does.chosen {
                            chosen = Some(entry.path.clone());
                        }
                    }
                })
            })
            .inner;
        self.clips.view = [output.state.clamped_offset().y, output.inner_rect.height()];
        if output.state.clamped_offset().y > 0.5 {
            theme::hairline(ui.painter(), body.x_range(), body.top(), theme::veil(12.0));
        }
        // while a file is being replaced nobody may open it
        if self.clips.asked != in_view && self.stopped.is_none() {
            let missing: Vec<_> = in_view.iter().filter(|path| !self.clips.pictures.contains_key(*path)).map(|path| (path.clone(), MOMENT, false)).collect();
            let px = PICTURE * ctx.pixels_per_point();
            self.peek.row(For::Clips, missing, [px.x.ceil() as u32, px.y.ceil() as u32]);
            self.clips.asked = in_view;
        }
        chosen.filter(|path| current.as_ref() != Some(path))
    }
}

/// It is the `current` one, or `lit` because its menu is open.
fn clip_row(ui: &mut Ui, row: Rect, entry: &Entry, picture: Option<&Thumbnail>, [current, lit]: [bool; 2], with_folder: bool, now: SystemTime) -> Does {
    let name = folder::name(&entry.path);
    let response = ui.interact(row, Id::unique(("clip", &entry.path)), Sense::click());
    response.widget_info(|| WidgetInfo::selected(Role::Button, true, current, &name));
    let ground = row.shrink2(vec2(4.0, 0.0));
    let rest = if current { 14.0 } else { 0.0 } + if lit { 8.0 } else { 0.0 };
    ui.painter().rect_filled(ground, 8.0, theme::veiled(ui, &response, rest, rest + 8.0, rest + 12.0));
    let at = Rect::from_min_size(pos2(row.left() + 10.0, row.center().y - PICTURE.y / 2.0), PICTURE);
    thumbnail(ui, at, picture, &response, lit);
    let words = Rect::from_min_max(pos2(at.right() + 10.0, row.top()), pos2(row.right() - 14.0, row.bottom()));
    let line = |y: f32| Rect::from_min_size(pos2(words.left(), row.center().y + y), vec2(words.width(), 16.0));
    theme::name_text(ui.painter(), line(-17.0), &name, if current { theme::strong(13.0) } else { theme::text(13.0) }, T1);
    let folder = entry.path.parent().and_then(Path::file_name).filter(|_| with_folder).map(|name| format!(" · {}", name.to_string_lossy()));
    theme::fading_text(ui.painter(), line(2.0), &format!("{}{}", age(entry.made, now), folder.unwrap_or_default()), theme::text(12.0), T2);
    theme::focus_ring(ui, &response, ground.shrink(2.0), 6.0);
    Does { chosen: response.clicked(), menu: menu_asked(ui, &response, at) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_open_clip_is_brought_into_view_once() {
        // five rows in view
        let tall = 5.0 * ROW;
        assert_eq!(scroll_to(2, [0.0, tall]), None);
        assert_eq!(scroll_to(4, [0.0, tall]), None);
        assert_eq!(scroll_to(5, [0.0, tall]), Some(3.0 * ROW));
        assert_eq!(scroll_to(0, [ROW, tall]), Some(0.0));
        assert_eq!(scroll_to(40, [0.0, tall]), Some(38.0 * ROW));
    }
}
