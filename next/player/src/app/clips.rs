//! The list of clips. It slides out on the left when the clip's name is clicked, and stays while one clip after another
//! is looked at.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use eframe::egui::{self, pos2, vec2, Align2, Context, Id, Rect, Role, ScrollArea, Sense, Stroke, StrokeKind, TextureOptions, Ui, UiBuilder, WidgetInfo};

use super::picked::How;
use super::start::{done, length_plate, picked_mark, star, thumbnail, Does, Look, Thumbnail, AGAIN, MOMENT, STAR};
use super::{Facts, Player};
use crate::clock::Day;
use crate::folder::{self, Entry, Folder, Paths};
use crate::later::Later;
use crate::library::rebased;
use crate::peek::{For, Picture};
use crate::theme::{self, T1, T2};
use crate::told::{by_file, Caption};
use crate::{chrome, input, motion};

const EDGE: f32 = 8.0;
const HEAD: f32 = 48.0;
const ROW: f32 = 62.0;
/// How many are selected, over them.
const SELECTED: f32 = 22.0;
const PICTURE: egui::Vec2 = vec2(88.0, 50.0);
/// Pictures that are kept. Each is some 20 KB.
const MOST: usize = 300;

/// Which clips are listed.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Of {
    #[default]
    All,
    Folder,
    Starred,
}

#[derive(Default)]
pub struct Clips {
    open: bool,
    of: Of,
    /// wherever clips are likely to be, newest first
    found: Later<Vec<Entry>>,
    all: Vec<Entry>,
    /// the favourites, and as far as they were known before
    stars: Later<Vec<Entry>>,
    starred: Vec<Entry>,
    /// the row that the keyboard is at, once it has been used here
    pub cursor: Option<PathBuf>,
    /// so many rows on, with the next frame, and whether the selection goes along
    pub step: Option<(isize, bool)>,
    pictures: HashMap<PathBuf, Thumbnail>,
    /// what pictures were last asked for, and the clips that none could be made of
    asked: Vec<PathBuf>,
    broken: HashSet<PathBuf>,
    /// one of those was still being written: when they are tried again
    again: Option<f64>,
    /// those that are being tried again: they look as before until there is an answer
    retried: HashSet<PathBuf>,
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
        self.broken.clear();
        self.retried.clear();
    }

    pub fn toggle(&mut self) {
        self.open = !self.open;
        if self.open {
            (self.shown, self.view, self.cursor) = (None, [0.0; 2], None);
            self.refresh();
        }
    }

    /// Look again: there may be new ones.
    pub fn refresh(&mut self) {
        (self.found, self.stars) = (Later::default(), Later::default());
        self.ask_again();
    }

    /// The clips that are shown now, in their order.
    pub fn listed(&self, folder: &Folder) -> Vec<Entry> {
        let stays = |e: &&Entry| !folder.is_leaving(&e.path);
        match self.of {
            Of::All => self.all.iter().filter(stays).cloned().collect(),
            Of::Folder if folder.is_by_name() => folder.entries().to_vec(),
            // the newest first, as everywhere
            Of::Folder => folder.entries().iter().rev().cloned().collect(),
            Of::Starred => self.starred.iter().filter(stays).cloned().collect(),
        }
    }

    /// Other clips are favourites now, or other folders hidden.
    pub fn changed(&mut self) {
        (self.found, self.stars) = (Later::default(), Later::default());
    }

    /// They are in the Recycle Bin.
    pub fn gone(&mut self, files: &Paths) {
        self.all.retain(|e| !files.has(&e.path));
        self.starred.retain(|e| !files.has(&e.path));
        self.pictures.retain(|path, _| !files.has(path));
    }

    /// Another file has its name now.
    pub fn forget(&mut self, path: &Path) {
        self.pictures.remove(path);
    }

    /// Whether the favourites are listed, and one that is no longer one of them leaves.
    pub fn lists_favourites(&self) -> bool {
        self.open && self.of == Of::Starred
    }

    pub fn renamed(&mut self, old: &Path, new: &Path) {
        self.all.iter_mut().chain(&mut self.starred).for_each(|e| rebased(&e.path, old, new).into_iter().for_each(|there| e.path = there));
        self.cursor.iter_mut().filter(|at| *at == old).for_each(|at| *at = new.to_path_buf());
        self.pictures.remove(old).into_iter().for_each(|picture| drop(self.pictures.insert(new.to_path_buf(), picture)));
    }

    pub fn take(&mut self, ctx: &Context, picture: Picture) {
        if picture.is_none() {
            if picture.unfinished {
                self.again = Some(ctx.input(|i| i.time) + AGAIN);
            }
            self.broken.insert(picture.path);
            return;
        }
        let landed = ctx.input(|i| i.time);
        let texture = ctx.load_texture("clip", picture.image, TextureOptions::LINEAR);
        if self.pictures.len() >= MOST {
            self.pictures.retain(|path, _| self.asked.contains(path));
        }
        self.pictures.insert(picture.path, Thumbnail { texture, landed, seen: landed, duration: picture.duration, wide: picture.wide });
    }
}

/// How far to scroll for this row to be in view: not at all if it is, and else until it is in the middle.
fn scroll_to(row: usize, [from, tall]: [f32; 2]) -> Option<f32> {
    let top = row as f32 * ROW;
    let seen = tall > 0.0 && top >= from && top + ROW <= from + tall;
    (!seen).then(|| (top + ROW / 2.0 - tall / 2.0).max(0.0))
}

/// The same for the keyboard, which goes row by row: no further than it takes.
fn follow(row: usize, [from, tall]: [f32; 2]) -> Option<f32> {
    let top = row as f32 * ROW;
    if top < from { Some(top) } else { (top + ROW > from + tall).then(|| (top + ROW - tall).max(0.0)) }
}

impl Player {
    /// Between the title and the controls, over the picture, but under the small ones that the timeline shows.
    pub(super) fn clip_list(&mut self, ui: &mut Ui, f: &Facts) {
        let ctx = &ui.ctx().clone();
        let up = motion::fade(ctx, Id::unique("clips"), self.clips.open, 0.20, 0.14);
        if up <= 0.0 {
            (self.clips.place, self.clips.pictures, self.clips.step) = (None, HashMap::new(), None);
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
            self.open(ctx, &path);
        }
    }

    fn clip_rows(&mut self, ui: &mut Ui, rect: Rect) -> Option<PathBuf> {
        let ctx = ui.ctx().clone();
        let (dirs, hidden, files) = (self.clip_folders(), self.library.hidden().clone(), self.library.starred());
        self.clips.found.ask(&ctx, move || folder::newest_under(&dirs, usize::MAX, &hidden));
        if self.clips.found.poll() {
            self.clips.all = self.clips.found.get().cloned().unwrap_or_default();
        }
        self.clips.stars.ask(&ctx, move || folder::of(&files));
        if self.clips.stars.poll() {
            self.clips.starred = self.clips.stars.get().cloned().unwrap_or_default();
        }

        let head = rect.with_max_y(rect.top() + HEAD).shrink2(vec2(EDGE, 8.0));
        let mut of = self.clips.of;
        let picked = ui.scope_builder(UiBuilder::new().max_rect(head), |ui| theme::segmented(ui, &mut of, &[(Of::All, "All Clips"), (Of::Folder, "This Folder"), (Of::Starred, "Favourites")])).inner;
        if picked {
            (self.clips.of, self.clips.shown, self.clips.view[1], self.clips.cursor) = (of, None, 0.0, None);
            self.picked.clear();
        }

        let current = self.clip.as_ref().map(|c| c.path.clone());
        let entries = self.clips.listed(&self.folder);
        // what has left the list is no longer selected
        self.picked.keep(entries.iter().map(|e| e.path.as_path()));
        let body = rect.with_min_y(rect.top() + HEAD);
        self.picked.listed(entries.iter().map(|e| e.path.as_path()));
        let step = self.clips.step.take();
        if entries.is_empty() {
            self.picked.clear();
            if self.clips.found.get().is_some() {
                ui.painter().text(body.center(), Align2::CENTER_CENTER, if of == Of::Starred { "No Favourites" } else { "No Clips" }, theme::text(13.0), T2);
            }
            return None;
        }
        let picked = self.picked.len();
        let body = if picked > 0 {
            // what is selected may be out of view
            let line = body.with_max_y(body.top() + SELECTED);
            theme::figures(ui.painter(), pos2(line.left() + 16.0, line.top() + 9.0), &format!("{picked} Selected"), &theme::text(12.0), T1);
            body.with_min_y(line.bottom())
        } else {
            body
        };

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
        if let Some((by, extends)) = step {
            let at = |path: &Option<PathBuf>| path.as_ref().and_then(|path| entries.iter().position(|e| e.path == *path));
            let was = at(&self.clips.cursor).or(at(&current));
            let row = was.map_or(0, |row| row.saturating_add_signed(by).min(entries.len() - 1));
            if extends {
                self.picked.extend_from(was.map(|row| entries[row].path.as_path()));
                self.picked.extends();
                self.picked.range(&entries.iter().map(|e| e.path.as_path()).collect::<Vec<_>>(), &entries[row].path);
            }
            self.clips.cursor = Some(entries[row].path.clone());
            if let Some(to) = follow(row, self.clips.view) {
                scroll = scroll.vertical_scroll_offset(to);
            }
        }
        let (mut chosen, today) = (None, Day::of(SystemTime::now()));
        let (mut in_view, mut did) = (Vec::new(), None);
        let output = ui
            .scope_builder(UiBuilder::new().max_rect(body), |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                theme::calm_scroll(ui);
                scroll.show_rows(ui, ROW, entries.len(), |ui, rows| {
                    for entry in &entries[rows] {
                        let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::hover());
                        in_view.push(entry.path.clone());
                        let picture = self.clips.pictures.get(&entry.path);
                        let path = &entry.path;
                        let look = Look { first: self.clips.cursor.as_ref() == Some(path), lit: self.about.is(path), picked: self.picked.has(path), starred: self.library.is_starred(path) };
                        let said = by_file(path, entry.made, today);
                        let row = Row { place: row, entry, said, picture, broken: self.clips.broken.contains(path) || self.clips.retried.contains(path), current: current.as_ref() == Some(path), with_folder: of != Of::Folder };
                        let does = clip_row(ui, row, look);
                        if does.chosen.is_some() || does.menu.is_some() || does.starred || does.pulled {
                            did = Some((path.clone(), does));
                        }
                    }
                })
            })
            .inner;
        self.clips.view = [output.state.clamped_offset().y, output.inner_rect.height()];
        if output.state.clamped_offset().y > 0.5 {
            theme::hairline(ui.painter(), body.x_range(), body.top(), theme::veil(12.0));
        }
        if let Some((path, does)) = did.filter(|_| self.clips.open) {
            if let Some(at) = does.menu {
                self.ask_about(&path, &entries, at);
            }
            if does.starred {
                self.star(&[path.clone()], ctx.input(|i| i.time));
            }
            if does.pulled {
                let picture = self.clips.pictures.remove(&path);
                self.pull(&path, picture.as_ref());
                picture.into_iter().for_each(|picture| drop(self.clips.pictures.insert(path.clone(), picture)));
            }
            match does.chosen {
                Some(How::Open) => chosen = Some(path),
                Some(How::Toggle) => self.picked.toggle(&path),
                Some(How::Range) => {
                    // the first one goes from the clip that is open
                    self.picked.begin_at(current.as_deref());
                    self.picked.range(&entries.iter().map(|e| e.path.as_path()).collect::<Vec<_>>(), &path);
                }
                None => {}
            }
        }
        if let Some(at) = self.clips.again {
            let left = at - ctx.input(|i| i.time);
            if left > 0.0 {
                ctx.request_repaint_after(Duration::from_secs_f64(left + 0.001));
            } else {
                self.clips.again = None;
                self.clips.asked.clear();
                let broken = std::mem::take(&mut self.clips.broken);
                self.clips.retried.extend(broken);
            }
        }
        // while a file is being replaced nobody may open it, and on its way out the list has nothing to ask for
        if self.clips.open && self.clips.asked != in_view && self.stopped.is_none() {
            let missing: Vec<_> = in_view.iter().filter(|path| !self.clips.pictures.contains_key(*path) && !self.clips.broken.contains(*path)).map(|path| (path.clone(), MOMENT, false)).collect();
            let wide = (PICTURE.x * ctx.pixels_per_point()).ceil() as u32;
            self.peek.row(For::Clips, missing, [wide, wide * 2]);
            self.clips.asked = in_view;
        }
        chosen.filter(|path| current.as_ref() != Some(path))
    }
}

struct Row<'a> {
    place: Rect,
    entry: &'a Entry,
    said: Caption,
    picture: Option<&'a Thumbnail>,
    broken: bool,
    /// it is what plays
    current: bool,
    /// which folder it is in isn't known without saying
    with_folder: bool,
}

/// `look.first`: the keyboard is at it.
fn clip_row(ui: &mut Ui, row: Row, look: Look) -> Does {
    let Row { place: row, entry, said, picture, broken, current, with_folder } = row;
    let Look { first: at_it, lit, picked, starred } = look;
    let name = folder::name(&entry.path);
    let response = ui.interact(row, Id::unique(("clip", &entry.path)), Sense::click_and_drag());
    response.widget_info(|| WidgetInfo::selected(Role::Button, true, current || picked, &name));
    let ground = row.shrink2(vec2(4.0, 0.0));
    let rest = if current { 14.0 } else { 0.0 } + if lit || picked { 8.0 } else { 0.0 };
    ui.painter().rect_filled(ground, 8.0, theme::veiled(ui, &response, rest, rest + 8.0, rest + 12.0));
    let at = Rect::from_min_size(pos2(row.left() + 10.0, row.center().y - PICTURE.y / 2.0), PICTURE);
    thumbnail(ui, at, picture, broken, &response, lit);
    picture.filter(|picture| picture.duration > 0.0).into_iter().for_each(|picture| length_plate(ui.painter(), at, &entry.path, picture.duration));
    if picked {
        picked_mark(ui, at);
    }
    let near = response.contains_pointer() || at_it;
    let place = Rect::from_center_size(pos2(row.right() - 10.0 - STAR / 2.0, row.center().y), egui::Vec2::splat(STAR));
    let words = Rect::from_min_max(pos2(at.right() + 10.0, row.top()), pos2(if near || starred { place.left() - 6.0 } else { row.right() - 14.0 }, row.bottom()));
    let line = |y: f32| Rect::from_min_size(pos2(words.left(), row.center().y + y), vec2(words.width(), 16.0));
    theme::name_text(ui.painter(), line(-17.0), &said.title, if current { theme::strong(13.0) } else { theme::text(13.0) }, T1);
    let folder = entry.path.parent().and_then(Path::file_name).filter(|_| with_folder).map(|name| name.to_string_lossy().into_owned());
    let more: Vec<String> = [Some(said.more).filter(|more| !more.is_empty()), folder].into_iter().flatten().collect();
    theme::fading_text(ui.painter(), line(2.0), &more.join(" · "), theme::text(12.0), T2);
    theme::focus_ring(ui, &response, ground.shrink(2.0), 6.0);
    if at_it {
        ui.painter().rect_stroke(ground.shrink(1.0), 8.0, Stroke::new(1.5, T1), StrokeKind::Inside);
    }
    let pressed = star(ui, place, &entry.path, starred, near);
    done(ui, &response, at, pressed, false)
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

    #[test]
    fn the_keyboard_scrolls_no_further_than_it_takes() {
        let tall = 5.0 * ROW;
        assert_eq!([follow(0, [0.0, tall]), follow(4, [0.0, tall])], [None, None]);
        assert_eq!(follow(5, [0.0, tall]), Some(ROW));
        assert_eq!(follow(2, [3.0 * ROW, tall]), Some(2.0 * ROW));
    }
}
