//! The start screen's page: folders, then clips day by day in one unbroken grid, and what can be done with them there.

use std::collections::HashSet;
use std::hash::Hash;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use eframe::egui::style::ScrollAnimation;
use eframe::egui::{
    pos2, scroll_area, vec2, Align2, FocusDirection, FontId, Id, Painter, Pos2, Rangef, Rect, Role, ScrollArea, Sense, Ui, UiBuilder, Vec2, WidgetInfo,
};

use super::dialogs::Panel;
use super::picked::How;
use super::pull::{welcome, Over};
use super::start::{is_again, menu_asked, reach, Does, Look, Tile};
use super::{Facts, Player};
use crate::clock::Day;
use crate::folder::{dir_name, in_bin, Entry, Inside};
use crate::folder_art::{self, Art, Bin, CARD};
use crate::settings::Settings;
use crate::theme::{self, T1, T2};
use crate::told::{told, Caption};
use crate::{chrome, motion};

/// A folder's ground reaches this far beyond what is on it, and they keep so far from each other.
const AROUND: f32 = 8.0;
const FOLDERS_APART: f32 = 4.0;
/// How large a folder is at 100 percent, of what it is drawn at.
const FOLDER_USUAL: f32 = 0.6;
/// The least width of what is on it, and how high its name and what is in it are.
const FOLDER_NAME: Vec2 = vec2(100.0, 38.0);
/// From the title bar to the folders, or to the clips where there are none, and from the folders to those.
const FOLDERS_TOP: f32 = 4.0;
const CLIPS_TOP: f32 = 16.0;
const CLIPS_BELOW: f32 = 12.0;
/// Over so much the page goes out of sight under the title bar.
const VEIL: f32 = 24.0;
/// So much of what is in view Page Up and Page Down go on by.
const PAGE: f32 = 0.9;
/// So many pages a second, and no pictures are asked for: nobody sees them.
const FAST: f32 = 4.0;

/// Where the keyboard's other keys lead.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Far {
    Pages(f32),
    Top,
    Foot,
}

/// The size of the page from the settings, 1 being the usual one. The pictures follow it all the way, what lies between
/// them half as far, and words no further than they can be read.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Zoom(f32);

impl Default for Zoom {
    fn default() -> Self {
        Zoom(1.0)
    }
}

impl Zoom {
    pub fn of(percent: f64) -> Zoom {
        Zoom(percent as f32 / 100.0)
    }

    fn words_by(self) -> f32 {
        1.0 + (self.0 - 1.0) * 2.0 / 7.0
    }

    /// 14 points go from 12 to 16, by half ones: every size of a letter has to be drawn once.
    pub fn text(self, usual: f32) -> f32 {
        ((2.0 * usual * self.words_by()).round() / 2.0).max(12.0)
    }

    fn room(self, usual: f32) -> f32 {
        (usual * (1.0 + (self.0 - 1.0) / 2.0)).round()
    }

    /// The name of a day, and what keeps it from the pictures under it.
    pub fn day(self) -> f32 {
        (28.0 * self.words_by()).round()
    }

    /// The line under a picture, and what keeps it from that.
    pub fn words(self) -> f32 {
        (28.0 * self.words_by()).round()
    }
}

/// The size of the folders from the settings. That of the clips doesn't change it.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Folders(f32);

impl Folders {
    fn of(percent: f64) -> Folders {
        Folders(FOLDER_USUAL * percent as f32 / 100.0)
    }

    fn art(self) -> Vec2 {
        (folder_art::SIZE * self.0).ceil()
    }

    /// One with its name and what is in it.
    fn tile(self) -> Vec2 {
        let art = self.art();
        vec2(art.x.max(FOLDER_NAME.x), art.y + FOLDER_NAME.y) + Vec2::splat(2.0 * AROUND)
    }

    /// So far from the left edge of that is the edge of the folder.
    fn indent(self) -> f32 {
        AROUND + (folder_art::EDGE * self.0).round()
    }
}

/// What the settings have to say about how large everything on a page is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sizes {
    zoom: Zoom,
    large_latest: bool,
    folders: Folders,
}

impl Sizes {
    fn of(settings: &Settings) -> Sizes {
        Sizes { zoom: Zoom::of(settings.start_size), large_latest: settings.large_latest, folders: Folders::of(settings.folder_size) }
    }
}

/// What stays where it is while the size changes: a folder or a clip, how far under the title bar it begins or how much
/// of it is out of view there, and how far down the page is with it.
#[derive(Clone, Copy, Debug)]
pub struct Anchor {
    of: usize,
    under: f32,
    hidden: f32,
    scrolled: f32,
}

/// How far a page keeps from the edges of the window, and its clips from each other. A small window has no room to spare.
fn spacing(window: f32) -> [f32; 2] {
    match window {
        w if w < 720.0 => [20.0, 12.0],
        w if w < 1600.0 => [32.0, 20.0],
        _ => [48.0, 24.0],
    }
}

pub fn margin(window: f32) -> f32 {
    spacing(window)[0]
}

/// Where everything on a page goes, from its upper left corner.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shelf {
    zoom: Zoom,
    across: usize,
    tile: Vec2,
    /// the newest few stand in a first row of their own, and are larger
    lead: usize,
    first: Vec2,
    margin: f32,
    gap: f32,
    /// from the words under a clip to the next row
    apart: f32,
    /// the room over each row for the names of days
    day: f32,
    folder: Folders,
    /// as many as there is room for
    folders_across: usize,
    folders: usize,
    clips: usize,
}

impl Shelf {
    /// How large the clips are depends on nothing but the window and the settings: they mustn't jump when one of them goes.
    /// `days`: they have the names of their days over them. `lead`: the first ones matter most.
    pub fn of(window: f32, sizes: Sizes, folders: usize, clips: usize, days: bool, lead: bool) -> Shelf {
        let Sizes { zoom, large_latest, folders: folder } = sizes;
        let [margin, gap] = spacing(window);
        let gap = zoom.room(gap);
        // both more of them and larger ones in a larger window
        let across = (window / ((200.0 + 0.11 * window) * zoom.0)).round().max(1.0);
        let wide = |across: f32| ((window - 2.0 * margin + gap) / across - gap).max(1.0);
        let picture = |across: f32| vec2(wide(across), (wide(across) * 9.0 / 16.0).round());
        // one less than in the other rows. Of the many on a small page it takes more, or nobody would see that they are larger
        let usual = (window / (200.0 + 0.11 * window)).round().max(5.0);
        let lead = if lead && large_latest && across > 2.0 { across - (across / usual).ceil() } else { 0.0 };
        // the first one begins where the clips under it do, and the last one goes no further than they
        let folders_across = ((window - 2.0 * (margin - folder.indent()) + FOLDERS_APART) / (folder.tile().x + FOLDERS_APART)).floor().max(1.0);
        Shelf {
            zoom,
            across: across as usize,
            tile: picture(across),
            lead: lead as usize,
            first: if lead > 0.0 { picture(lead) } else { picture(across) },
            margin,
            gap,
            apart: zoom.room(if window < 1600.0 { 24.0 } else { 28.0 }),
            day: if days { zoom.day() } else { 0.0 },
            folder,
            folders_across: folders_across as usize,
            folders,
            clips,
        }
    }

    /// The largest picture on the page.
    pub fn largest(&self) -> Vec2 {
        self.first
    }

    /// In which row a clip is, and how far along that.
    fn row(&self, i: usize) -> [usize; 2] {
        if self.lead == 0 {
            [i / self.across, i % self.across]
        } else if i < self.lead {
            [0, i]
        } else {
            [1 + (i - self.lead) / self.across, (i - self.lead) % self.across]
        }
    }

    /// The clips in a row, whether there are so many or not.
    fn in_row(&self, row: usize) -> Range<usize> {
        match (self.lead, row) {
            (0, row) => row * self.across..(row + 1) * self.across,
            (lead, 0) => 0..lead,
            (lead, row) => lead + (row - 1) * self.across..lead + row * self.across,
        }
    }

    pub fn picture(&self, i: usize) -> Vec2 {
        if self.row(i)[0] == 0 { self.first } else { self.tile }
    }

    /// From one row of clips to the next.
    fn step(&self, picture: Vec2) -> f32 {
        self.day + picture.y + self.zoom.words() + self.apart
    }

    fn row_top(&self, row: usize) -> f32 {
        self.clips_top() + if row == 0 { 0.0 } else { self.step(self.first) + (row - 1) as f32 * self.step(self.tile) }
    }

    fn folders_foot(&self) -> f32 {
        let rows = self.folders.div_ceil(self.folders_across) as f32;
        FOLDERS_TOP + rows * (self.folder.tile().y + FOLDERS_APART) - FOLDERS_APART
    }

    fn clips_top(&self) -> f32 {
        if self.folders > 0 { self.folders_foot() + CLIPS_BELOW } else { CLIPS_TOP }
    }

    fn height(&self) -> f32 {
        let foot = if self.clips > 0 { self.row_top(self.row(self.clips - 1)[0] + 1) - self.apart } else { self.folders_foot() };
        foot + self.margin
    }

    fn folder(&self, i: usize) -> Rect {
        let tile = self.folder.tile();
        let step = tile + Vec2::splat(FOLDERS_APART);
        let [along, down] = [i % self.folders_across, i / self.folders_across].map(|n| n as f32);
        Rect::from_min_size(pos2(self.margin - self.folder.indent() + along * step.x, FOLDERS_TOP + down * step.y), tile)
    }

    /// The picture and the words under it.
    pub fn clip(&self, i: usize) -> Rect {
        let ([row, along], picture) = (self.row(i), self.picture(i));
        let left = self.margin + along as f32 * (picture.x + self.gap);
        let top = self.row_top(row) + self.day;
        // on whole points, and every row ends at the same one
        Rect::from_min_max(pos2(left.round(), top), pos2((left + picture.x).round(), top + picture.y + self.zoom.words()))
    }

    /// Of a folder or a clip. They are counted from the first folder to the last clip.
    fn place(&self, i: usize) -> Rect {
        if i < self.folders { self.folder(i) } else { self.clip(i - self.folders) }
    }

    /// What is at the top of the page `scrolled` so far.
    fn anchor(&self, scrolled: f32) -> Option<Anchor> {
        // of which there is more than half
        let of = (0..self.folders + self.clips).find(|i| self.place(*i).center().y > scrolled)?;
        let place = self.place(of);
        let under = place.top() - scrolled;
        Some(Anchor { of, under: under.max(0.0), hidden: (-under / place.height()).max(0.0), scrolled })
    }

    /// How far down a page has to be for it to be there again, `tall` being what is in view.
    fn scrolled_to(&self, anchor: &Anchor, tall: f32) -> f32 {
        let place = self.place(anchor.of);
        (place.top() + anchor.hidden * place.height() - anchor.under).clamp(0.0, (self.height() - tall).max(0.0))
    }

    /// The one that the other keys lead to from one of them, `tall` being what is in view.
    fn far(&self, i: usize, far: Far, tall: f32) -> usize {
        let last = (self.folders + self.clips).saturating_sub(1);
        let pages = match far {
            Far::Top => return 0,
            Far::Foot => return last,
            Far::Pages(pages) => pages,
        };
        let to = self.place(i).center() + vec2(0.0, pages * PAGE * tall);
        let away = |i: &usize| (self.place(*i).center() - to).length_sq();
        let there = (0..=last).min_by(|a, b| away(a).total_cmp(&away(b))).unwrap_or(i);
        // on by a row at least
        if there != i { there } else { self.beside(i, if pages > 0.0 { FocusDirection::Down } else { FocusDirection::Up }).unwrap_or(i) }
    }

    /// Where an arrow key leads from one of them.
    fn beside(&self, i: usize, way: FocusDirection) -> Option<usize> {
        let count = self.folders + self.clips;
        let rows = self.folders.div_ceil(self.folders_across.max(1));
        let row = if i < self.folders { i / self.folders_across } else { rows + self.row(i - self.folders)[0] };
        let to = match way {
            FocusDirection::Left => return i.checked_sub(1),
            FocusDirection::Right => return Some(i + 1).filter(|i| *i < count),
            FocusDirection::Up => row.checked_sub(1)?,
            _ => row + 1,
        };
        let range = if to < rows {
            to * self.folders_across..((to + 1) * self.folders_across).min(self.folders)
        } else {
            let clips = self.in_row(to - rows);
            self.folders + clips.start.min(self.clips)..self.folders + clips.end.min(self.clips)
        };
        let middle = |i: usize| self.place(i).center().x;
        range.min_by(|a, b| (middle(*a) - middle(i)).abs().total_cmp(&(middle(*b) - middle(i)).abs()))
    }

    /// Which folders and which clips there are between two heights, and a row more on either side: that is where the arrow
    /// keys go next.
    fn between(&self, from: f32, to: f32) -> [Range<usize>; 2] {
        let row = |y: f32| ((y - FOLDERS_TOP) / (self.folder.tile().y + FOLDERS_APART)).floor().max(-1.0) as isize;
        let (first, last) = ((row(from) - 1).max(0) as usize, (row(to) + 2).max(0) as usize);
        let folders = (first * self.folders_across).min(self.folders)..(last * self.folders_across).min(self.folders);
        // the first row may be higher than the others
        let row = |y: f32| match y - self.row_top(1) {
            _ if y < self.clips_top() => -1,
            below if below < 0.0 => 0,
            below => 1 + (below / self.step(self.tile)) as isize,
        };
        let (first, last) = ((row(from) - 1).max(0) as usize, (row(to) + 1).max(0) as usize);
        [folders, self.in_row(first).start.min(self.clips)..self.in_row(last).end.min(self.clips)]
    }

    /// Whether the name of a day goes over this clip: whether the day begins with it, and the last clip in this row that is
    /// of the same day. Every row says which day it goes on with.
    fn day_over(&self, i: usize, days: &[Day]) -> Option<(bool, usize)> {
        let day = days.get(i)?;
        let [row, along] = self.row(i);
        let begins = i == 0 || days[i - 1] != *day;
        if !begins && along != 0 {
            return None;
        }
        let end = self.in_row(row).end.min(days.len());
        let last = days[i..end].iter().take_while(|other| *other == day).count() - 1 + i;
        Some((begins, last))
    }
}

pub struct Dir {
    pub path: PathBuf,
    /// what is in it, once that has been looked up
    pub inside: Option<Inside>,
    pub hidden: bool,
}

/// What a page shows, in this order.
#[derive(Default)]
pub struct Shown {
    pub dirs: Vec<Dir>,
    pub clips: Vec<Entry>,
    /// what is said of each clip
    pub captions: Vec<Caption>,
    /// where each was, on the page of the bin: the files are called something else there
    pub known: Vec<PathBuf>,
    /// the day each belongs to; none where they aren't in the order of their days
    pub days: Vec<Day>,
    today: Option<Day>,
    /// how large each is, where that is what they are sorted by
    pub sizes: Vec<String>,
    /// the first ones are the newest, and more is made of them unless the settings say otherwise
    pub lead: bool,
    /// the clip that lights the page. None: the light stays as it is
    pub newest: Option<PathBuf>,
}

/// The newest clip here, whatever they are sorted by, or where there are only folders the newest right in those.
fn newest<'a>(dirs: &'a [Dir], clips: &'a [Entry], good: impl Fn(&Path) -> bool) -> Option<&'a Path> {
    if !clips.is_empty() {
        return clips.iter().filter(|e| good(&e.path)).max_by_key(|e| e.made).map(|e| e.path.as_path());
    }
    let seen = || dirs.iter().filter(|dir| !dir.hidden && !in_bin(&dir.path));
    // until it is known what is in all of them the light stays
    if seen().any(|dir| dir.inside.is_none()) {
        return None;
    }
    let clips = seen().filter_map(|dir| dir.inside.as_ref()).flat_map(|inside| inside.newest.iter().zip(&inside.made));
    clips.filter(|(path, _)| good(path)).max_by_key(|(_, made)| **made).map(|(path, _)| path.as_path())
}

impl Shown {
    /// `days`: when each clip belongs to the page, if that goes from day to day.
    pub fn of(dirs: Vec<Dir>, clips: Vec<Entry>, days: Option<Vec<SystemTime>>, now: SystemTime) -> Shown {
        let today = Day::of(now);
        let days: Vec<Day> = days.unwrap_or_default().into_iter().map(Day::of).collect();
        let newest = newest(&dirs, &clips, |_| true).map(Path::to_path_buf);
        let captions = clips.iter().enumerate().map(|(i, e)| told(&e.path).caption(e.made, days.get(i).copied(), today)).collect();
        Shown { dirs, clips, captions, known: Vec::new(), days, today: Some(today), sizes: Vec::new(), lead: false, newest }
    }

    /// What lights the page, as long as there is a picture of it: if not, the next newest.
    fn light(&self, broken: &HashSet<PathBuf>) -> Option<PathBuf> {
        let light = self.newest.as_ref()?;
        if broken.contains(light) { newest(&self.dirs, &self.clips, |path| !broken.contains(path)).map(Path::to_path_buf) } else { Some(light.clone()) }
    }

    /// Whether there is nothing on it but the way to the bin.
    pub fn is_empty(&self) -> bool {
        self.dirs.iter().all(|dir| in_bin(&dir.path)) && self.clips.is_empty()
    }

    /// Where the keyboard begins: at the first folder or else the newest clip, and at the way to the bin only where there is neither.
    fn first(&self) -> usize {
        let folder = self.dirs.iter().position(|dir| !in_bin(&dir.path));
        folder.or((!self.clips.is_empty()).then_some(self.dirs.len())).unwrap_or(0)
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
    /// Words in the middle of the window go no higher than this where there is a row of folders over them.
    pub(super) fn under_folders(&self, window: Rect) -> Rect {
        let foot = window.top() + chrome::TITLE + Shelf::of(window.width(), Sizes::of(&self.settings), 1, 0, false, false).folders_foot();
        let down = (foot + 16.0).min(window.bottom() - 16.0) - window.center().y;
        window.translate(vec2(0.0, down.max(0.0)))
    }

    /// The page, from the title bar down to the foot of the window. `go`: the keyboard begins here.
    pub(super) fn shelf(&mut self, ui: &mut Ui, f: &Facts, salt: impl Hash + std::fmt::Debug, shown: &Shown, go: bool) -> Option<Chose> {
        let ctx = ui.ctx().clone();
        let body = f.window.with_min_y(f.window.top() + chrome::TITLE);
        let sized = |sizes| Shelf::of(body.width(), sizes, shown.dirs.len(), shown.clips.len(), !shown.days.is_empty(), shown.lead);
        let sizes = Sizes::of(&self.settings);
        let (zoom, folder) = (sizes.zoom, sizes.folders);
        let shelf = sized(sizes);
        self.picked.listed(shown.clips.iter().map(|e| e.path.as_path()));
        let covered = self.panel.is_some() || eframe::egui::Popup::is_any_open(&ctx);
        let free = !covered && ctx.memory(|m| m.focused()).is_none();
        let sought = self.start.seek.take_if(|at| (0..shown.count()).any(|i| shown.at(i) == at.as_path()));
        // back from a dialog or a menu that was opened for it
        let go = go || sought.is_some() || (free && self.start.near && ctx.input(|i| !i.pointer.any_down()));
        self.start.cursor = sought.or(self.start.cursor.take());
        // back to where the keyboard was, or else to where it begins
        let there = |cursor: &Option<PathBuf>| (0..shown.count()).find(|i| cursor.as_deref() == Some(shown.at(*i)));
        let mut begin = go.then(|| there(&self.start.cursor).unwrap_or_else(|| shown.first())).filter(|_| shown.count() > 0);
        if let Some((way, from)) = self.start.way.take().and_then(|way| Some((way, there(&self.start.cursor)?))) {
            begin = shelf.beside(from, way);
            if begin.is_none() {
                // there is nothing in that direction for the selection to go to
                self.picked.stop_extending();
            }
            if begin.is_none() && way == FocusDirection::Up {
                // into the title bar, to what is right over it
                let x = body.left() + shelf.place(from).center().x;
                let away = |place: &Rect| (place.center().x - x).abs();
                let over = self.start.handles.iter().filter_map(|(place, id)| Some((place, (*id)?))).min_by(|(a, _), (b, _)| away(a).total_cmp(&away(b)));
                over.into_iter().for_each(|(_, id)| ctx.memory_mut(|m| m.request_focus(id)));
            }
        }
        // the keyboard goes along if it is among them
        let mut far = self.start.far.take();
        if let Some((to, from)) = far.filter(|_| self.start.near).and_then(|to| Some((to, there(&self.start.cursor)?))) {
            (begin, far) = (Some(shelf.far(from, to, body.height())), None);
        }
        let began = begin.is_some();
        let (over, mut did, mut in_view, mut covers) = (self.over.clone(), Vec::new(), Vec::new(), Vec::new());
        // each keeps its own place, for whoever comes back to it
        let page = Id::unique(("page", &salt));
        let mut area = ScrollArea::vertical().id_salt(salt).auto_shrink(false);
        let mut set = false;
        // the same one for as long as the settings are open: the page may be too short for its place in between
        let anchor = self.start.anchor.take().filter(|_| matches!(self.panel, Some(Panel::Settings)));
        if let Some((was, scrolled, area_id)) = self.start.pages.get(&page).copied().filter(|(was, ..)| *was != sizes) {
            if self.panel.is_none() {
                // it was left while a key still moved it, perhaps, and would go on to where that was in the old size
                scroll_area::State::default().store(&ctx, area_id);
            }
            let same = anchor.filter(|anchor| (anchor.scrolled - scrolled).abs() < 1.0);
            let anchor = same.or_else(|| sized(was).anchor(scrolled).filter(|_| scrolled > 0.5));
            if let Some(anchor) = anchor.filter(|anchor| anchor.of < shown.count()) {
                let scrolled = shelf.scrolled_to(&anchor, body.height());
                self.start.anchor = Some(Anchor { scrolled, ..anchor });
                (area, set) = (area.vertical_scroll_offset(scrolled), true);
            }
        } else {
            self.start.anchor = anchor;
        }
        let color = self.settings.folder_color.unwrap_or(folder_art::GREY);
        if !shown.dirs.is_empty() && self.start.art.as_ref().is_none_or(|art| !art.fits(&ctx, folder.0, color)) {
            self.start.art = Some(Art::new(&ctx, folder.0, color));
        }
        if shown.dirs.iter().any(|dir| in_bin(&dir.path)) && self.start.bin_art.as_ref().is_none_or(|art| !art.fits(&ctx, folder.0, color)) {
            self.start.bin_art = Some(Bin::new(&ctx, folder.0, color));
        }
        let output = ui.scope_builder(UiBuilder::new().max_rect(body), |ui| {
            theme::calm_scroll(ui);
            if motion::reduced(&ctx) {
                ui.style_mut().scroll_animation = ScrollAnimation::none();
            }
            if set {
                // egui goes by how long the page was before, and would spring back to where that ended
                ui.spacing_mut().scroll.kinetic.rubber_band = false;
            }
            area.show_viewport(ui, |ui, view| {
                let (whole, ground) = ui.allocate_exact_size(vec2(ui.available_width(), shelf.height().max(view.height())), Sense::CLICK);
                if ground.clicked() {
                    self.picked.clear();
                }
                if let Some(speed) = over.as_ref().map(|over| over.scrolls(body)).filter(|speed| *speed != 0.0) {
                    ui.scroll_with_delta(vec2(0.0, speed * ui.input(|i| i.stable_dt.min(0.05))));
                    ui.ctx().request_repaint();
                }
                if let Some(far) = far {
                    ui.scroll_with_delta(vec2(0.0, match far {
                        Far::Pages(pages) => -pages * PAGE * view.height(),
                        Far::Top => view.top(),
                        Far::Foot => view.bottom() - whole.height(),
                    }));
                }
                let first = pos2(body.left(), whole.top()).to_vec2();
                let [dirs, clips] = shelf.between(view.top(), view.bottom());
                for i in clips.clone() {
                    if let Some((begins, last)) = shelf.day_over(i, &shown.days) {
                        let across = shelf.clip(i).union(shelf.clip(last)).translate(first);
                        let (day, today) = (shown.days[i], shown.today.unwrap_or(shown.days[i]));
                        day_line(ui, across, zoom, &day.told(today), day.date(today).filter(|_| begins), begins);
                    }
                }
                let clips = clips.start + shown.dirs.len()..clips.end + shown.dirs.len();
                // where the keyboard begins may be out of view
                let also = begin.filter(|i| !dirs.contains(i) && !clips.contains(i));
                for i in dirs.chain(clips).chain(also) {
                    let (path, now) = (shown.at(i), begin == Some(i));
                    let does = if let Some(dir) = shown.dirs.get(i) {
                        let at = shelf.folder(i).translate(first);
                        let newest = dir.inside.as_ref().filter(|_| !dir.hidden).map_or(&[][..], |inside| &inside.newest);
                        if ui.is_rect_visible(at) {
                            covers.extend(newest.iter().cloned().enumerate());
                        }
                        let look = Look { first: now, lit: self.about.is(path), ..Look::default() };
                        if in_bin(path) {
                            let full = dir.inside.as_ref().is_some_and(|inside| inside.clips > 0);
                            let paint = |p: &Painter, at, lift, light| self.start.bin_art.iter().for_each(|art| art.paint(p, at, full, lift, light));
                            folder_tile(ui, at, folder, dir, paint, true, look, over.as_ref())
                        } else {
                            let cards: Vec<_> = newest.iter().map(|clip| self.start.covers.get(clip).map(|(cover, _)| cover)).collect();
                            let paint = |p: &Painter, at, lift, light| self.start.art.iter().for_each(|art| art.paint(p, at, &cards, lift, light));
                            folder_tile(ui, at, folder, dir, paint, !cards.is_empty(), look, over.as_ref())
                        }
                    } else {
                        let i = i - shown.dirs.len();
                        let at = shelf.clip(i).translate(first);
                        if ui.is_rect_visible(at) {
                            in_view.push(path.to_path_buf());
                        }
                        let picture = self.start.pictures.get(path);
                        let tile = Tile {
                            path,
                            known: shown.known.get(i).map_or(path, PathBuf::as_path),
                            zoom,
                            caption: &shown.captions[i],
                            day: shown.days.get(i).map(|day| (*day, shown.today.unwrap_or(*day))),
                            size: shown.sizes.get(i).map(String::as_str),
                            picture,
                            broken: self.start.broken.contains(path),
                            skim: self.start.skim.as_ref().filter(|skim| skim.path == *path),
                            watched: picture.map(|picture| (self.watched.place_in(path), picture.duration)).filter(|(at, _)| *at > 0.0),
                        };
                        let look = Look { first: now, lit: self.about.is(path), picked: self.picked.has(path), starred: self.library.is_starred(path) };
                        tile.show(ui, at, vec2(at.width(), shelf.picture(i).y), look)
                    };
                    if does.any() {
                        did.push(Did { path: path.to_path_buf(), folder: i < shown.dirs.len(), does });
                    }
                }
            })
        });
        let scrolled = output.inner.state.clamped_offset().y;
        self.start.pages.insert(page, (sizes, scrolled, output.inner.id));
        if scrolled > 0.5 {
            let share = (scrolled / VEIL).min(1.0);
            self.scene.room(&ui.painter().with_clip_rect(body), f.window, body.top(), body.top() + VEIL * share);
        }
        let by = (std::mem::replace(&mut self.start.scrolled, scrolled) - scrolled).abs();
        if by > FAST * body.height() * ctx.input(|i| i.stable_dt.min(0.05)) {
            ctx.request_repaint();
        } else {
            if let Some(light) = shown.light(&self.start.broken).filter(|light| self.start.lamp.as_ref().is_none_or(|(lit, _)| lit != light)) {
                // the small one is there already where the folder was seen before it was opened
                let large = self.start.pictures.get(&light).map(|picture| &picture.texture);
                if let Some(picture) = large.or(self.start.covers.get(&light).map(|(cover, _)| cover)).cloned() {
                    self.start.lamp = Some((light, picture));
                    // this frame was begun with the one before
                    ctx.request_repaint();
                } else if shown.clips.is_empty() {
                    if !covers.iter().any(|(_, clip)| *clip == light) {
                        covers.push((0, light));
                    }
                } else if !in_view.contains(&light) {
                    in_view.push(light);
                }
            }
            // a recording that isn't finished yet is tried again and again, but only for as long as it is asked for
            if let Some(newest) = shown.newest.clone().filter(|newest| self.start.unfinished.contains_key(newest)) {
                if !shown.clips.is_empty() {
                    in_view.extend(Some(newest).filter(|newest| !in_view.contains(newest)));
                } else if !covers.iter().any(|(_, clip)| *clip == newest) {
                    covers.push((0, newest));
                }
            }
            // the one in front of every folder comes first
            covers.sort_by_key(|(behind, _)| *behind);
            let covers = covers.into_iter().map(|(_, clip)| clip).collect();
            self.start.want(&ctx, &self.peek, in_view, (covers, CARD.x * folder.0), shelf.largest());
        }

        let mut chose = None;
        self.start.aim = None;
        if !covered {
            self.start.near = did.iter().any(|did| did.does.focused);
        }
        let under = did.iter().find(|did| !did.folder && did.does.over.is_some()).map(|did| (did.path.clone(), did.does.over.unwrap_or_default()));
        let quiet = by == 0.0 && !began && !covered && self.pull.is_none() && self.stopped.is_none() && !f.down;
        self.start.look_through(&ctx, &self.peek, self.tools.get(), under.filter(|_| quiet), shelf.largest());
        // not beside work that needs the graphics card, nor for somebody who is at something else
        let calm = quiet && f.active && !self.jobs.is_running();
        self.start.get_ready(&ctx, self.tools.get(), shelf.largest(), calm);
        for Did { path, folder, does } in did {
            if does.focused {
                self.start.cursor = Some(path.clone());
            }
            if does.reached && self.picked.extends() && !folder {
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

/// The name of a day over its clips in one row, its date where that says more, and a line from there to the last of them.
fn day_line(ui: &Ui, across: Rect, zoom: Zoom, name: &str, date: Option<String>, begins: bool) {
    let (p, y) = (ui.painter(), across.top() - zoom.day() + (10.0 / 28.0 * zoom.day()).round());
    let (large, small) = (theme::strong(zoom.text(16.0)), theme::text(zoom.text(14.0)));
    let mut x = across.left();
    // one of another year can be wider than a small clip
    let mut write = |text: &str, font: FontId, color, y: f32| {
        let room = Rect::from_x_y_ranges(x..=across.right(), Rangef::point(y).expand(16.0));
        x += theme::fading_text(p, room, text, font, color) + 8.0;
    };
    if begins {
        write(name, large.clone(), T1, y);
        // on the same line as the larger word before it, where there is room for it
        let room = across.width() - theme::wide(p, name, &large) - 8.0;
        let date = date.filter(|date| theme::wide(p, date, &small) <= room);
        date.into_iter().for_each(|date| write(&date, small.clone(), theme::QUIET, y + 1.0));
    } else {
        write(name, small, T2, y);
    }
    if x + 20.0 < across.right() {
        theme::hairline(p, Rangef::new(x + 4.0, across.right()), y.round(), theme::veil(12.0));
    }
}

/// `paint` draws it there, opened up so far, and with less light if it is hidden. `opens`: there is something to see in it.
#[allow(clippy::too_many_arguments)]
fn folder_tile(ui: &mut Ui, rect: Rect, size: Folders, dir: &Dir, paint: impl FnOnce(&Painter, Pos2, f32, f32), opens: bool, look: Look, over: Option<&Over>) -> Does {
    let (name, inside) = (dir_name(&dir.path), dir.inside.as_ref().map(counted).unwrap_or_default());
    let response = ui.interact(rect, Id::unique(("folder", &dir.path)), Sense::click());
    let reached = reach(ui, &response, rect, look.first, 16.0);
    response.widget_info(|| WidgetInfo::labeled(Role::Button, true, format!("{name}, {}{inside}", if dir.hidden { "Hidden, " } else { "" })));
    let takes = over.is_some_and(|over| over.into(ui, rect, &dir.path));
    // it opens up a little for the pointer, and further for what is to go in
    let open = if takes { 1.0 } else if response.hovered() && opens { 0.6 } else { 0.0 };
    let open = motion::spring(ui.ctx(), response.id.with("open"), open, 0.2);
    let (p, hidden) = (ui.painter(), dir.hidden);
    p.rect_filled(rect, 8.0, theme::veiled(ui, &response, if look.lit { 8.0 } else { 0.0 }, 8.0, 14.0));
    let words = Rect::from_x_y_ranges(rect.left() + size.indent()..=rect.right() - AROUND, rect.top() + AROUND + size.art().y..=rect.bottom() - AROUND);
    let (line, font) = (words.with_max_y(words.top() + 22.0), theme::strong(14.0));
    let named = theme::wide(p, &name, &font);
    let cut = named > line.width();
    // the bin is narrower than a folder: it and the words under it have one middle
    let middle = in_bin(&dir.path).then(|| words.left() + named.min(line.width()).max(Bin::WIDE * size.0) / 2.0);
    let left = middle.map_or(rect.left() + AROUND, |middle| middle - Bin::MIDDLE * size.0);
    paint(p, pos2(left, rect.top() + AROUND), open, if hidden { 0.4 } else { 1.0 });
    let line = middle.filter(|_| !cut).map_or(line, |middle| line.with_min_x(middle - named / 2.0));
    theme::fading_text(p, line, &name, font.clone(), if hidden { theme::T3 } else { T1 });
    let (at, align) = middle.map_or((words.left(), Align2::LEFT_CENTER), |middle| (middle, Align2::CENTER_CENTER));
    p.text(pos2(at, words.bottom() - 8.0), align, &inside, theme::text(12.0), if hidden { theme::T3 } else { T2 });
    theme::focus_ring(ui, &response, rect, 8.0);
    if takes {
        welcome(ui, rect);
    }
    let response = if cut { theme::tip(response, &name, "") } else { response };
    Does {
        chosen: response.clicked().then_some(How::Open).filter(|_| !is_again(&response)),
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

/// "12 Clips", or what else there is.
fn counted(inside: &Inside) -> String {
    match (inside.clips, inside.folders) {
        (0, 0) => "Empty".into(),
        (0, folders) => some(folders, "Folder"),
        (clips, _) => some(clips, "Clip"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sizes(clips: f64, folders: f64) -> Sizes {
        Sizes::of(&Settings { start_size: clips, folder_size: folders, ..Settings::default() })
    }

    fn of(window: f32, folders: usize, clips: usize, days: bool, lead: bool) -> Shelf {
        Shelf::of(window, sizes(100.0, 100.0), folders, clips, days, lead)
    }

    #[test]
    fn a_page_is_lit_by_its_latest_clip() {
        let at = |minutes: u64| SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000 + 60 * minutes);
        let clip = |name: &str, minutes| Entry { path: name.into(), made: at(minutes), size: 1 };
        let dir = |name: &str, minutes: &[u64], hidden| {
            let newest = minutes.iter().map(|m| format!("{name}/{m}.mp4").into()).collect();
            Dir { path: name.into(), inside: Some(Inside { clips: minutes.len(), newest, made: minutes.iter().map(|m| at(*m)).collect(), ..Inside::default() }), hidden }
        };
        let dirs = || vec![dir("Apex", &[7, 3], false), dir("Empty", &[], false), dir("Old", &[9, 2], false), dir("Private", &[99], true)];
        let lit = |shown: &Shown, broken: &[&str]| shown.light(&broken.iter().map(PathBuf::from).collect()).map(|path| path.to_string_lossy().into_owned());
        // by when it was made, not by where it stands, and before anything in the folders here
        let page = Shown::of(dirs(), vec![clip("a.mp4", 4), clip("b.mp4", 6), clip("c.mp4", 5)], None, at(100));
        assert_eq!(lit(&page, &[]).as_deref(), Some("b.mp4"));
        assert_eq!(lit(&page, &["b.mp4"]).as_deref(), Some("c.mp4"));
        assert_eq!(lit(&page, &["a.mp4", "b.mp4", "c.mp4"]), None);
        // only folders: the latest of all that is right in them, but not in what is hidden
        let page = Shown::of(dirs(), Vec::new(), None, at(100));
        assert_eq!(lit(&page, &[]).as_deref(), Some("Old/9.mp4"));
        assert_eq!(lit(&page, &["Old/9.mp4"]).as_deref(), Some("Apex/7.mp4"));
        // one that has just been renamed hasn't been looked into yet
        let page = Shown::of(vec![Dir { path: "Legends".into(), inside: None, hidden: false }, dir("Old", &[9, 2], false)], Vec::new(), None, at(100));
        assert_eq!(lit(&page, &[]), None);
        assert_eq!(lit(&Shown::of(vec![dir("Empty", &[], false)], Vec::new(), None, at(100)), &[]), None);
        // nor is it waited for what is in the bin
        let bin = Dir { path: crate::folder::bin().to_path_buf(), inside: None, hidden: false };
        assert_eq!(lit(&Shown::of(vec![bin, dir("Old", &[9, 2], false)], Vec::new(), None, at(100)), &[]).as_deref(), Some("Old/9.mp4"));
    }

    #[test]
    fn the_keyboard_begins_at_the_bin_only_where_there_is_nothing_else() {
        let dir = |path: &Path| Dir { path: path.to_path_buf(), inside: None, hidden: false };
        let clip = |path: PathBuf| Entry { path, made: SystemTime::UNIX_EPOCH, size: 1 };
        let bin = crate::folder::bin();
        let first = |dirs: &[&Path], clips: &[&str]| {
            let shown = Shown::of(dirs.iter().map(|path| dir(path)).collect(), clips.iter().map(|name| clip(name.into())).collect(), None, SystemTime::UNIX_EPOCH);
            shown.at(shown.first()).to_path_buf()
        };
        assert_eq!(first(&[bin], &["new.mp4", "old.mp4"]), Path::new("new.mp4"));
        assert_eq!(first(&[bin, Path::new("Apex")], &["new.mp4"]), Path::new("Apex"), "as where there is no bin");
        assert_eq!(first(&[Path::new("Apex")], &["new.mp4"]), Path::new("Apex"));
        assert_eq!(first(&[bin], &[]), bin);
        // on the page of the bin
        let last = bin.join("2.mp4");
        assert_eq!(first(&[], &[last.to_str().unwrap(), "1.mp4"]), last);
    }

    #[test]
    fn the_arrow_keys_know_their_way() {
        use FocusDirection::{Down, Left, Right, Up};
        // six folders in rows of three, a first row of two clips, then rows of three, and one in the last
        let shelf = Shelf { folders_across: 3, ..of(960.0, 6, 9, true, true) };
        assert_eq!((shelf.lead, shelf.across), (2, 3));
        assert_eq!([shelf.beside(0, Left), shelf.beside(0, Up)], [None, None]);
        assert_eq!([shelf.beside(2, Right), shelf.beside(3, Left)], [Some(3), Some(2)]);
        assert_eq!([shelf.beside(1, Down), shelf.beside(4, Up)], [Some(4), Some(1)]);
        // from the folders to the clips and back
        assert_eq!([shelf.beside(5, Right), shelf.beside(6, Left)], [Some(6), Some(5)]);
        assert_eq!([shelf.beside(3, Down), shelf.beside(5, Down)], [Some(6), Some(6)]);
        assert!((3..6).contains(&shelf.beside(6, Up).unwrap()));
        // nothing lies below the last row, and nothing after the last clip
        assert_eq!([shelf.beside(14, Down), shelf.beside(14, Right)], [None, None]);
        assert_eq!(shelf.beside(13, Down), Some(14));
        // going right leads past every one of them, and going left back again
        assert!((0..14).all(|i| shelf.beside(i, Right) == Some(i + 1) && shelf.beside(i + 1, Left) == Some(i)));
    }

    #[test]
    fn the_other_keys_go_further() {
        let shelf = of(1331.0, 0, 400, true, false);
        // a row is 250 high: three of them are nearest to 0.9 of 800
        assert_eq!(shelf.far(1, Far::Pages(1.0), 800.0), 13);
        assert_eq!(shelf.far(13, Far::Pages(-1.0), 800.0), 1);
        assert_eq!([shelf.far(9, Far::Top, 800.0), shelf.far(9, Far::Foot, 800.0)], [0, 399]);
        // a row at least, and no further than there is anything
        assert_eq!([shelf.far(1, Far::Pages(1.0), 90.0), shelf.far(398, Far::Pages(1.0), 90.0), shelf.far(2, Far::Pages(-1.0), 800.0)], [5, 398, 2]);
    }

    #[test]
    fn folders_begin_where_the_clips_under_them_do() {
        for window in [560.0, 960.0, 1331.0, 1920.0, 2560.0] {
            for size in [50.0, 100.0, 200.0] {
                let shelf = Shelf::of(window, sizes(100.0, size), 30, 30, true, true);
                assert_eq!(shelf.folder(0).left() + shelf.folder.indent(), shelf.clip(0).left());
                // as many as there is room for, whatever the size of the clips is
                let right = shelf.folder(shelf.folders_across - 1).right() - shelf.folder.indent();
                assert!(right <= window - shelf.margin && right + shelf.folder.tile().x + FOLDERS_APART > window - shelf.margin, "{shelf:?}");
                let small = Shelf::of(window, sizes(50.0, size), 30, 30, true, true);
                assert!((0..30).all(|i| small.folder(i) == shelf.folder(i)));
            }
        }
    }

    #[test]
    fn a_larger_window_has_more_clips_and_larger_ones() {
        let of = |x| {
            let shelf = of(x, 0, 0, true, false);
            let right = shelf.clip(shelf.across - 1).right();
            assert_eq!(right, x - shelf.margin, "{shelf:?}");
            (shelf.across, shelf.tile.x.floor())
        };
        assert_eq!([of(360.0), of(560.0), of(960.0), of(1331.0), of(1920.0), of(2560.0)], [(2, 154.0), (2, 254.0), (3, 285.0), (4, 301.0), (5, 345.0), (5, 473.0)]);
    }

    #[test]
    fn a_smaller_page_has_more_clips_that_still_fill_it() {
        let across = |window: f32, percent: f64| {
            let shelf = Shelf::of(window, sizes(percent, 100.0), 5, 200, true, true);
            assert_eq!(shelf.clip(shelf.lead + shelf.across - 1).right(), window - shelf.margin, "{shelf:?}");
            assert_eq!(shelf.clip(shelf.lead - 1).right(), window - shelf.margin, "{shelf:?}");
            assert!(shelf.first.x > 1.15 * shelf.tile.x, "{shelf:?}");
            [shelf.lead, shelf.across]
        };
        assert_eq!([50.0, 75.0, 100.0, 150.0].map(|percent| across(2560.0, percent)), [[8, 11], [5, 7], [4, 5], [3, 4]]);
        assert_eq!([50.0, 100.0].map(|percent| across(960.0, percent)), [[4, 6], [2, 3]]);
    }

    #[test]
    fn words_stay_readable_at_any_size() {
        assert_eq!([50.0, 100.0, 150.0].map(|percent| Zoom::of(percent).text(14.0)), [12.0, 14.0, 16.0]);
        assert_eq!(Zoom::of(50.0).text(12.0), 12.0);
        let usual = Zoom::default();
        assert_eq!((usual.day(), usual.words()), (28.0, 28.0));
    }

    #[test]
    fn what_is_at_the_top_stays_there() {
        let (usual, small) = (of(1331.0, 6, 400, true, true), Shelf::of(1331.0, sizes(60.0, 100.0), 6, 400, true, true));
        let row = usual.clip(43);
        // a little of it is out of view, and it is the first in its row
        let anchor = usual.anchor(row.top() + 30.0).unwrap();
        assert_eq!((anchor.of, anchor.under), (6 + 43, 0.0));
        let share = |shelf: &Shelf, scrolled: f32| (scrolled - shelf.place(anchor.of).top()) / shelf.place(anchor.of).height();
        for shelf in [&usual, &small] {
            assert!((share(shelf, shelf.scrolled_to(&anchor, 700.0)) - 30.0 / row.height()).abs() < 0.001, "{shelf:?}");
        }
        // most of it is out of view: the row under it counts, and stays as far down as it is
        let anchor = usual.anchor(row.bottom() - 30.0).unwrap();
        assert_eq!((anchor.of, anchor.hidden, anchor.under), (6 + 47, 0.0, usual.clip(47).top() - row.bottom() + 30.0));
        assert_eq!(small.place(anchor.of).top() - small.scrolled_to(&anchor, 700.0), anchor.under);
        // at the foot of a page that gets shorter, and then longer again
        let anchor = usual.anchor(usual.height() - 700.0).unwrap();
        assert!(small.scrolled_to(&anchor, 700.0) <= small.height() - 700.0);
        assert!((usual.scrolled_to(&anchor, 700.0) - usual.height() + 700.0).abs() < 0.01);
        assert!(of(1331.0, 0, 0, true, true).anchor(0.0).is_none());
    }

    #[test]
    fn the_usual_size_is_as_it_always_was() {
        for window in [360.0, 960.0, 1331.0, 1920.0, 2560.0, 3072.0, 3440.0, 5120.0] {
            let shelf = of(window, 6, 200, true, true);
            assert_eq!(shelf.lead, if shelf.across > 2 { shelf.across - 1 } else { 0 }, "at {window}");
        }
    }

    #[test]
    fn the_newest_stand_larger_in_a_row_of_their_own() {
        let shelf = of(1331.0, 0, 9, true, true);
        assert_eq!((shelf.lead, shelf.picture(2).floor(), shelf.picture(3).floor()), (3, vec2(409.0, 230.0), vec2(301.0, 170.0)));
        assert_eq!((shelf.clip(2).right(), shelf.clip(6).right()), (1299.0, 1299.0));
        assert_eq!(shelf.clip(3).min, pos2(32.0, 16.0 + 28.0 + 230.0 + 28.0 + 24.0 + 28.0));
        assert_eq!(shelf.clip(8).bottom() + 32.0, shelf.height());
        assert_eq!([0, 2, 3, 6, 7].map(|i| shelf.row(i)), [[0, 0], [0, 2], [1, 0], [1, 3], [2, 0]]);
        // where there is only room for two there is none for that
        assert_eq!(of(560.0, 0, 9, true, true), of(560.0, 0, 9, true, false));
    }

    #[test]
    fn clips_come_below_the_folders() {
        // seven folders in a row, and one under them
        let shelf = of(960.0, 8, 7, true, false);
        assert_eq!((shelf.folder(6).min, shelf.folder(7).min), (pos2(22.0 + 6.0 * 120.0, 4.0), pos2(22.0, 4.0 + 121.0)));
        assert_eq!(shelf.clip(0).min, pos2(32.0, 4.0 + 121.0 + 117.0 + 12.0 + 28.0));
        assert_eq!(shelf.clip(6).bottom() + 32.0, shelf.height());
        // without days there is no room for their names
        let bare = of(960.0, 0, 7, false, false);
        assert_eq!(bare.clip(0).min, pos2(32.0, 16.0));
        assert_eq!(of(960.0, 5, 0, true, false).height(), 4.0 + 117.0 + 32.0);
    }

    #[test]
    fn only_what_is_in_view_and_a_row_around_it_is_drawn() {
        for lead in [false, true] {
            let shelf = of(1331.0, 6, 1000, true, lead);
            let head = if lead { 3 } else { 4 };
            assert_eq!(shelf.between(0.0, 380.0), [0..6, 0..if lead { 7 } else { 8 }]);
            let row = shelf.clip(head + 400);
            let [folders, clips] = shelf.between(row.top() + 1.0, row.top() + 2.0);
            assert!(folders.is_empty(), "{folders:?}");
            assert_eq!(clips, head + 396..head + 408);
            assert_eq!(shelf.between(1e6, 1e6 + 400.0)[1], 1000..1000);
        }
    }

    #[test]
    fn every_row_says_which_day_it_is() {
        let day = |day| Day { year: 2026, month: 12, day };
        let days = [21, 21, 20, 20, 20, 18].map(day);
        // four across
        let shelf = of(1280.0, 0, 6, true, false);
        let over: Vec<_> = (0..6).map(|i| shelf.day_over(i, &days)).collect();
        assert_eq!(over, [Some((true, 1)), None, Some((true, 3)), None, Some((false, 4)), Some((true, 5))]);
        // and three before them
        let shelf = of(1280.0, 0, 6, true, true);
        assert_eq!([2, 3].map(|i| shelf.day_over(i, &days)), [Some((true, 2)), Some((false, 4))]);
        assert_eq!(shelf.day_over(0, &[]), None);
    }

    #[test]
    fn a_folder_says_what_is_in_it() {
        let of = |clips, folders| counted(&Inside { clips, folders, ..Inside::default() });
        assert_eq!([of(0, 0), of(1, 4), of(12, 0), of(0, 1)], ["Empty", "1 Clip", "12 Clips", "1 Folder"]);
    }
}
