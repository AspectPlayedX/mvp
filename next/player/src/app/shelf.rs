//! Folders and clips side by side on a page that scrolls, and what can be done with them there.

use std::hash::Hash;
use std::ops::Range;
use std::path::{Path, PathBuf};

use eframe::egui::{pos2, vec2, Pos2, Rect, Role, ScrollArea, Sense, Stroke, StrokeKind, Ui, UiBuilder, Vec2, WidgetInfo};

use super::picked::How;
use super::pull::{welcome, Over};
use super::start::{menu_asked, reach, Does, Look, Tile};
use super::Player;
use crate::folder::{dir_name, Entry};
use crate::theme::{self, T1, T2};
use crate::icons;

/// Between the page and the edges of the window.
pub const MARGIN: f32 = 24.0;
const GAP: f32 = 16.0;
/// The name and the age under a picture, and how far the next row stays away from them.
pub const WORDS: f32 = 44.0;
const APART: f32 = 12.0;
/// A folder is a low row of its own, and the clips begin well below the last.
const FOLDER: f32 = 40.0;
const FOLDERS_APART: f32 = 8.0;
const CLIPS_BELOW: f32 = 24.0;
/// About as wide as a picture is in a window of usual size; one that covers the screen gets larger ones.
const TILE: f32 = 200.0;

/// Where everything on a page of folders and clips goes, from the corner of the first.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shelf {
    pub across: usize,
    pub tile: Vec2,
    folders: usize,
    clips: usize,
}

impl Shelf {
    pub fn of(window: f32, folders: usize, clips: usize) -> Shelf {
        let (inside, about) = (window - 2.0 * MARGIN, TILE.max(window / 8.0));
        let across = ((inside + GAP) / (about + GAP)).round().max(1.0);
        let wide = ((inside + GAP) / across - GAP).floor().max(1.0);
        Shelf { across: across as usize, tile: vec2(wide, (wide * 9.0 / 16.0).round()), folders, clips }
    }

    pub fn width(&self) -> f32 {
        self.across as f32 * (self.tile.x + GAP) - GAP
    }

    /// How many whole rows of clips there is room for.
    pub fn rows_in(&self, height: f32) -> usize {
        ((height + APART) / self.step()).floor().max(0.0) as usize
    }

    /// From one row of clips to the next.
    fn step(&self) -> f32 {
        self.tile.y + WORDS + APART
    }

    fn clips_top(&self) -> f32 {
        let rows = self.folders.div_ceil(self.across) as f32;
        if rows > 0.0 { rows * (FOLDER + FOLDERS_APART) - FOLDERS_APART + CLIPS_BELOW } else { 0.0 }
    }

    fn height(&self) -> f32 {
        let rows = self.clips.div_ceil(self.across) as f32;
        if rows > 0.0 { self.clips_top() + rows * self.step() - APART } else { (self.clips_top() - CLIPS_BELOW).max(0.0) }
    }

    fn column(&self, i: usize) -> f32 {
        (i % self.across) as f32 * (self.tile.x + GAP)
    }

    fn folder(&self, i: usize) -> Rect {
        Rect::from_min_size(pos2(self.column(i), (i / self.across) as f32 * (FOLDER + FOLDERS_APART)), vec2(self.tile.x, FOLDER))
    }

    /// The picture and the words under it.
    pub fn clip(&self, i: usize) -> Rect {
        Rect::from_min_size(pos2(self.column(i), self.clips_top() + (i / self.across) as f32 * self.step()), self.tile + vec2(0.0, WORDS - 6.0))
    }

    /// Which folders and which clips there are between two heights, and a row more on either side: that is where the arrow
    /// keys go next.
    fn between(&self, from: f32, to: f32) -> [Range<usize>; 2] {
        let rows = |top: f32, step: f32, count: usize| {
            let row = |y: f32| ((y - top) / step).floor().max(-1.0) as isize;
            let (first, last) = ((row(from) - 1).max(0) as usize, (row(to) + 2).max(0) as usize);
            (first * self.across).min(count)..(last * self.across).min(count)
        };
        [rows(0.0, FOLDER + FOLDERS_APART, self.folders), rows(self.clips_top(), self.step(), self.clips)]
    }
}

pub struct Dir {
    pub path: PathBuf,
    /// clips and folders in it, once they have been counted
    pub inside: Option<[usize; 2]>,
    pub hidden: bool,
}

/// What a page shows, in this order.
#[derive(Default)]
pub struct Shown {
    pub dirs: Vec<Dir>,
    pub clips: Vec<Entry>,
    /// what stands under the name of each clip
    pub lines: Vec<String>,
}

impl Shown {
    pub fn is_empty(&self) -> bool {
        self.dirs.is_empty() && self.clips.is_empty()
    }

    fn at(&self, i: usize) -> &Path {
        if i < self.dirs.len() { &self.dirs[i].path } else { &self.clips[i - self.dirs.len()].path }
    }

    fn count(&self) -> usize {
        self.dirs.len() + self.clips.len()
    }
}

/// What was chosen on a page.
pub enum Chose {
    Clip(PathBuf),
    Folder(PathBuf),
}

/// What a clip or a folder on the page came to in this frame.
struct Did {
    path: PathBuf,
    folder: bool,
    does: Does,
}

impl Player {
    /// The page, from the corner that is given down to the foot of the window. `go`: the keyboard begins here.
    pub(super) fn shelf(&mut self, ui: &mut Ui, body: Rect, salt: impl Hash + std::fmt::Debug, shown: &Shown, go: bool) -> Option<Chose> {
        let ctx = ui.ctx().clone();
        let shelf = Shelf::of(body.width(), shown.dirs.len(), shown.clips.len());
        self.picked.listed(shown.clips.iter().map(|e| e.path.as_path()));
        let covered = self.panel.is_some() || eframe::egui::Popup::is_any_open(&ctx);
        let free = !covered && ctx.memory(|m| m.focused()).is_none();
        let sought = self.start.seek.take_if(|at| (0..shown.count()).any(|i| shown.at(i) == at.as_path()));
        // back from a dialog or a menu that was opened for it
        let go = go || sought.is_some() || (free && self.start.near && ctx.input(|i| !i.pointer.any_down()));
        self.start.cursor = sought.or(self.start.cursor.take());
        // back to where the keyboard was, or else to the first
        let begin = go.then(|| (0..shown.count()).find(|i| self.start.cursor.as_deref() == Some(shown.at(*i))).unwrap_or(0)).filter(|_| shown.count() > 0);
        let (over, mut did, mut in_view) = (self.over.clone(), Vec::new(), Vec::new());
        // each keeps its own place, for whoever comes back to it
        let area = ScrollArea::vertical().id_salt(salt).auto_shrink(false);
        let output = ui.scope_builder(UiBuilder::new().max_rect(body), |ui| {
            theme::calm_scroll(ui);
            area.show_viewport(ui, |ui, view| {
                let (whole, ground) = ui.allocate_exact_size(vec2(ui.available_width(), (shelf.height() + MARGIN).max(view.height())), Sense::CLICK);
                if ground.clicked() {
                    self.picked.clear();
                }
                if let Some(speed) = over.as_ref().map(|over| over.scrolls(body)).filter(|speed| *speed != 0.0) {
                    ui.scroll_with_delta(vec2(0.0, speed * ui.input(|i| i.stable_dt.min(0.05))));
                    ui.ctx().request_repaint();
                }
                let first = pos2(body.left() + MARGIN, whole.top()).to_vec2();
                let [dirs, clips] = shelf.between(view.top(), view.bottom());
                let clips = clips.start + shown.dirs.len()..clips.end + shown.dirs.len();
                // where the keyboard begins may be out of view
                let also = begin.filter(|i| !dirs.contains(i) && !clips.contains(i));
                for i in dirs.chain(clips).chain(also) {
                    let (path, now) = (shown.at(i), begin == Some(i));
                    let does = if let Some(dir) = shown.dirs.get(i) {
                        folder_tile(ui, shelf.folder(i).translate(first), dir, now, self.about.is(path), over.as_ref())
                    } else {
                        let i = i - shown.dirs.len();
                        let at = shelf.clip(i).translate(first);
                        if ui.is_rect_visible(at) {
                            in_view.push(path.to_path_buf());
                        }
                        let tile = Tile { path, line: shown.lines.get(i).map_or("", String::as_str), picture: self.start.pictures.get(path) };
                        let look = Look { first: now, lit: self.about.is(path), picked: self.picked.has(path), starred: self.library.is_starred(path) };
                        tile.show(ui, at, shelf.tile, look)
                    };
                    if does.any() {
                        did.push(Did { path: path.to_path_buf(), folder: i < shown.dirs.len(), does });
                    }
                }
            })
        });
        if output.inner.state.clamped_offset().y > 0.5 {
            theme::hairline(ui.painter(), body.x_range(), body.top(), theme::veil(12.0));
        }
        self.start.want(&ctx, &self.peek, in_view, shelf.tile);

        let mut chose = None;
        self.start.aim = None;
        if !covered {
            self.start.near = did.iter().any(|did| did.does.focused);
        }
        for Did { path, folder, does } in did {
            if does.focused {
                self.start.cursor = Some(path.clone());
            }
            if does.reached && !folder && self.picked.extends() {
                let list: Vec<&Path> = shown.clips.iter().map(|e| e.path.as_path()).collect();
                self.picked.range(&list, &path);
            }
            if does.focused || (does.hovered && self.start.aim.is_none()) {
                self.start.aim = Some((path.clone(), folder));
            }
            if does.takes {
                self.drop_on = Some(path.clone());
            }
            if let Some(at) = does.menu {
                if folder {
                    self.about.ask_folder(&path, at);
                } else {
                    self.ask_about(&path, &shown.clips, at);
                }
            }
            if does.starred {
                self.star(&[path.clone()], ctx.input(|i| i.time));
            }
            if does.pulled {
                let picture = self.start.pictures.remove(&path);
                self.pull(&path, picture.as_ref());
                picture.into_iter().for_each(|picture| drop(self.start.pictures.insert(path.clone(), picture)));
            }
            match does.chosen {
                None => {}
                Some(_) if folder => chose = Some(Chose::Folder(path)),
                Some(How::Open) => chose = Some(Chose::Clip(path)),
                Some(How::Toggle) => self.picked.toggle(&path),
                Some(How::Range) => {
                    let list: Vec<&Path> = shown.clips.iter().map(|e| e.path.as_path()).collect();
                    self.picked.range(&list, &path);
                }
            }
        }
        chose
    }
}

fn folder_tile(ui: &mut Ui, rect: Rect, dir: &Dir, first: bool, lit: bool, over: Option<&Over>) -> Does {
    let (name, inside) = (dir_name(&dir.path), dir.inside.map(told).unwrap_or_default());
    let response = ui.interact(rect, eframe::egui::Id::unique(("folder", &dir.path)), Sense::click());
    let reached = reach(ui, &response, rect, first);
    response.widget_info(|| WidgetInfo::labeled(Role::Button, true, format!("{name}, {}{inside}", if dir.hidden { "hidden, " } else { "" })));
    let p = ui.painter();
    p.rect_filled(rect, 6.0, theme::RAISED);
    p.rect_filled(rect, 6.0, theme::veiled(ui, &response, if lit { 8.0 } else { 0.0 }, 8.0, 12.0));
    let icon = pos2(rect.left() + 20.0, rect.center().y);
    if dir.hidden {
        icons::folder_hidden(p, icon, theme::T3, theme::RAISED);
        // not all there: its edge is drawn, and the words are quieter
        p.rect_stroke(rect, 6.0, Stroke::new(1.0, theme::veil(10.0)), StrokeKind::Inside);
    } else {
        icons::folder(p, icon, T2);
    }
    let font = theme::text(12.0);
    let wide = theme::figures_width(p, &inside, &font);
    let quiet = if dir.hidden { theme::T3 } else { T2 };
    theme::figures(p, pos2(rect.right() - 12.0 - wide, theme::beside(p, rect.center().y)), &inside, &font, quiet);
    let words = Rect::from_min_max(pos2(rect.left() + 36.0, rect.top()), pos2(rect.right() - 12.0 - wide - 10.0, rect.bottom()));
    theme::fading_text(p, words, &name, theme::text(13.0), if dir.hidden { theme::T3 } else { T1 });
    theme::focus_ring(ui, &response, rect, 6.0);
    let takes = over.is_some_and(|over| over.into(ui, rect, &dir.path));
    if takes {
        welcome(ui, rect);
    }
    Does {
        chosen: response.clicked().then_some(How::Open),
        menu: menu_asked(ui, &response, rect),
        focused: response.has_focus(),
        hovered: response.hovered(),
        reached,
        takes,
        ..Does::default()
    }
}

pub fn some(n: usize, one: &str) -> String {
    if n == 1 { format!("1 {one}") } else { format!("{n} {one}s") }
}

/// "12 clips", or what else there is.
fn told(inside: [usize; 2]) -> String {
    match inside {
        [0, 0] => "Empty".into(),
        [0, folders] => some(folders, "folder"),
        [clips, _] => some(clips, "clip"),
    }
}

/// From the corner of the page.
pub fn corner(room: Rect) -> Pos2 {
    room.min + vec2(MARGIN, 0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tiles_fill_the_window_at_about_their_usual_size() {
        let of = |x| {
            let shelf = Shelf::of(x, 0, 0);
            assert!(shelf.width() <= x - 2.0 * MARGIN && shelf.width() > x - 2.0 * MARGIN - shelf.across as f32, "{shelf:?} in {x}");
            (shelf.across, shelf.tile.x)
        };
        assert_eq!([of(360.0), of(640.0), of(960.0), of(1920.0), of(2560.0)], [(2, 148.0), (3, 186.0), (4, 216.0), (7, 253.0), (8, 300.0)]);
    }

    #[test]
    fn clips_come_below_the_folders() {
        // four across
        let shelf = Shelf::of(960.0, 5, 9);
        assert_eq!(shelf.folder(4).min, pos2(0.0, 48.0));
        assert_eq!(shelf.clip(0).min, pos2(0.0, 48.0 + 40.0 + 24.0));
        assert_eq!(shelf.clip(8).bottom() + 6.0, shelf.height());
        let bare = Shelf::of(960.0, 0, 9);
        assert_eq!(bare.clip(0).min, Pos2::ZERO);
        assert_eq!(Shelf::of(960.0, 5, 0).height(), 88.0);
        assert_eq!(Shelf::of(960.0, 0, 0).height(), 0.0);
    }

    #[test]
    fn only_what_is_in_view_and_a_row_around_it_is_drawn() {
        let shelf = Shelf::of(960.0, 8, 1000);
        assert_eq!(shelf.between(0.0, 400.0), [0..8, 0..12]);
        let row = shelf.clip(400);
        let [folders, clips] = shelf.between(row.top() + 1.0, row.top() + 2.0);
        assert!(folders.is_empty() || folders == (8..8), "{folders:?}");
        assert_eq!(clips, 396..408);
        assert_eq!(shelf.between(1e9, 1e9 + 400.0)[1], 1000..1000);
    }

    #[test]
    fn a_folder_says_what_is_in_it() {
        assert_eq!([told([0, 0]), told([1, 4]), told([12, 0]), told([0, 1])], ["Empty", "1 clip", "12 clips", "1 folder"]);
    }
}
