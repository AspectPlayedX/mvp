//! A directory on the start screen: its folders, which can be gone into, and its clips.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use eframe::egui::{pos2, vec2, Align2, Context, Id, Key, Pos2, Rect, Role, ScrollArea, Sense, Ui, UiBuilder, Vec2, WidgetInfo};

use super::files::SOON;
use super::start::{ages, Tile};
use super::Player;
use crate::folder::{self, Listing};
use crate::later::Later;
use crate::theme::{self, T1, T2};
use crate::{icons, shell};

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
/// The way up, the names of the folders, and what is in this one.
const PATH: f32 = 28.0;
/// About as wide as a picture is in a window of usual size; one that covers the screen gets larger ones.
const TILE: f32 = 200.0;
/// How old a clip is, is told in minutes.
const MINUTE: Duration = Duration::from_secs(60);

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

/// Which directory is shown, and what is in it.
#[derive(Default)]
pub struct Browse {
    /// the one that was selected
    root: PathBuf,
    /// the one that is shown: that, or a folder somewhere in it
    dir: PathBuf,
    found: Later<Result<Listing, &'static str>>,
    since: Option<Instant>,
    listing: Listing,
    problem: Option<&'static str>,
    counted: Later<HashMap<PathBuf, [usize; 2]>>,
    inside: HashMap<PathBuf, [usize; 2]>,
    /// how old the clips are, and when that was worked out
    ages: Vec<String>,
    aged: Option<SystemTime>,
}

impl Browse {
    pub fn select(&mut self, dir: PathBuf) {
        self.root.clone_from(&dir);
        self.go(dir);
    }

    fn go(&mut self, dir: PathBuf) {
        if !dir.starts_with(&self.root) {
            self.root.clone_from(&dir);
        }
        let root = std::mem::take(&mut self.root);
        *self = Browse { root, dir, ..Browse::default() };
    }

    /// Look again: something may have come or gone.
    pub fn refresh(&mut self) {
        self.found = Later::default();
    }

    pub fn is_set(&self) -> bool {
        !self.dir.as_os_str().is_empty()
    }

    #[cfg(feature = "robot")]
    pub fn name(&self) -> String {
        dir_name(&self.dir)
    }

    pub fn has_clips(&self) -> bool {
        !self.listing.clips.is_empty()
    }

    fn parent(&self) -> Option<PathBuf> {
        self.dir.parent().filter(|dir| !dir.as_os_str().is_empty()).map(Path::to_path_buf)
    }

    /// The folders from the selected one to the one that is shown.
    fn trail(&self) -> Vec<(PathBuf, String)> {
        let within = |dir: &&Path| dir.starts_with(&self.root);
        let named = |dir: &Path| (dir.to_path_buf(), dir_name(dir));
        let mut trail: Vec<_> = self.dir.ancestors().take_while(within).map(named).collect();
        trail.reverse();
        trail
    }

    /// Returns the clips whose files are no longer what they were.
    fn poll(&mut self, ctx: &Context) -> Vec<PathBuf> {
        let dir = self.dir.clone();
        // for another look nothing has to go: what is known stays until then
        if matches!(self.found, Later::Unasked) && self.aged.is_none() {
            self.since = Some(Instant::now());
        }
        self.found.ask(ctx, move || folder::list(&dir));
        let mut changed = Vec::new();
        if self.found.poll() {
            let (listing, problem) = match self.found.get().cloned() {
                Some(Ok(listing)) => (listing, None),
                Some(Err(why)) => (Listing::default(), Some(why)),
                None => return changed,
            };
            let now: HashSet<_> = listing.clips.iter().map(|e| (&e.path, e.made, e.size)).collect();
            changed.extend(self.listing.clips.iter().filter(|e| !now.contains(&(&e.path, e.made, e.size))).map(|e| e.path.clone()));
            (self.listing, self.problem, self.since, self.aged) = (listing, problem, None, None);
            self.counted = Later::default();
        }
        if self.found.get().is_some() && !self.listing.folders.is_empty() {
            let folders = self.listing.folders.clone();
            // told a moment later than what is there: each has to be opened for it
            self.counted.ask(ctx, move || folders.into_iter().map(|dir| (dir.clone(), folder::count(&dir))).collect());
            if self.counted.poll() {
                self.inside = self.counted.get().cloned().unwrap_or_default();
            }
        }
        let now = SystemTime::now();
        if self.aged.is_none_or(|then| now.duration_since(then).is_ok_and(|past| past >= MINUTE)) {
            self.ages = ages(self.listing.clips.iter().map(|e| e.made), now);
            self.aged = Some(now);
        }
        changed
    }

    /// What to say in the place of folders and clips.
    fn says(&self, ctx: &Context) -> Option<&'static str> {
        if let Some(why) = self.problem {
            return Some(why);
        }
        if !self.listing.folders.is_empty() || !self.listing.clips.is_empty() {
            return None;
        }
        match self.since.map(|since| since.elapsed()) {
            None => Some("No clips"),
            Some(waited) => {
                ctx.request_repaint_after(SOON.saturating_sub(waited) + Duration::from_millis(1));
                (waited >= SOON).then_some("Loading")
            }
        }
    }
}

/// A folder's name, or "D:" for a whole drive.
fn dir_name(dir: &Path) -> String {
    dir.file_name().map_or_else(|| dir.to_string_lossy().trim_end_matches('\\').to_owned(), |name| name.to_string_lossy().into_owned())
}

fn some(n: usize, one: &str) -> String {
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

impl Player {
    /// The directory that is shown unless another one was selected.
    pub(super) fn directory(&self) -> Option<PathBuf> {
        self.settings.directory.clone().or_else(shell::videos)
    }

    /// Another one was selected.
    pub(super) fn browse(&mut self, dir: PathBuf) {
        self.settings.directory = Some(dir.clone());
        self.settings.browsing = true;
        self.start.browse.select(dir);
        self.start.ask_again();
    }

    /// Whether there was anywhere to go.
    fn go_up(&mut self) -> bool {
        let up = self.start.browse.parent();
        let any = up.is_some();
        up.into_iter().for_each(|dir| self.go_to_folder(dir));
        any
    }

    fn go_to_folder(&mut self, dir: PathBuf) {
        self.start.browse.go(dir);
        self.start.ask_again();
    }

    /// `room`: from the bar down to the foot of the window. The clip that was clicked.
    pub(super) fn directory_page(&mut self, ui: &mut Ui, room: Rect, start: bool) -> Option<PathBuf> {
        let ctx = ui.ctx().clone();
        if !self.start.browse.is_set() {
            self.start.browse.select(self.directory()?);
        }
        for path in self.start.browse.poll(&ctx) {
            self.start.forget(&path);
        }
        let leaving = self.folder.leaving();
        self.start.browse.listing.clips.retain(|e| !leaving.contains(&e.path));

        let line = Rect::from_min_size(corner(room), vec2(Shelf::of(room.width(), 0, 0).width(), PATH));
        if let Some(dir) = self.path_line(ui, line) {
            self.go_to_folder(dir);
            return None;
        }
        let body = room.with_min_y(line.bottom() + 12.0);
        if let Some(says) = self.start.browse.says(&ctx) {
            ui.painter().text(body.center(), Align2::CENTER_CENTER, says, theme::text(13.0), T2);
            return None;
        }

        let (folders, clips) = (self.start.browse.listing.folders.len(), self.start.browse.listing.clips.len());
        let shelf = Shelf::of(room.width(), folders, clips);
        let (mut into, mut chosen, mut in_view) = (None, None, Vec::new());
        // each keeps its own place, for whoever comes back to it
        let area = ScrollArea::vertical().id_salt(("directory", &self.start.browse.dir)).auto_shrink(false);
        let shown = ui.scope_builder(UiBuilder::new().max_rect(body), |ui| {
            theme::calm_scroll(ui);
            area.show_viewport(ui, |ui, view| {
                let (whole, _) = ui.allocate_exact_size(vec2(ui.available_width(), shelf.height() + MARGIN), Sense::hover());
                let first = pos2(room.left() + MARGIN, whole.top());
                let [some_folders, some_clips] = shelf.between(view.top(), view.bottom());
                let browse = &self.start.browse;
                for i in some_folders {
                    let (dir, at) = (&browse.listing.folders[i], shelf.folder(i).translate(first.to_vec2()));
                    if folder_tile(ui, at, dir, browse.inside.get(dir).copied(), start && i == 0) {
                        into = Some(dir.clone());
                    }
                }
                for i in some_clips {
                    let (entry, at) = (&browse.listing.clips[i], shelf.clip(i).translate(first.to_vec2()));
                    if ui.is_rect_visible(at) {
                        in_view.push(entry.path.clone());
                    }
                    let tile = Tile { path: &entry.path, age: browse.ages.get(i).map_or("", String::as_str), picture: self.start.pictures.get(&entry.path) };
                    let does = tile.show(ui, at, shelf.tile, start && folders == 0 && i == 0, self.about.is(&entry.path));
                    if let Some(at) = does.menu {
                        self.about.ask(&entry.path, at);
                    }
                    if does.chosen {
                        chosen = Some(entry.path.clone());
                    }
                }
            })
        });
        if shown.inner.state.clamped_offset().y > 0.5 {
            theme::hairline(ui.painter(), body.x_range(), body.top(), theme::veil(12.0));
        }
        self.start.want(&ctx, &self.peek, in_view, shelf.tile);
        if let Some(dir) = into {
            self.go_to_folder(dir);
        }
        chosen
    }

    /// Where this is, one folder after the other. The one that was clicked.
    fn path_line(&mut self, ui: &mut Ui, line: Rect) -> Option<PathBuf> {
        let browse = &self.start.browse;
        let middle = line.center().y;
        let up = browse.parent();
        // the arrow in it stands where the pictures begin
        let button = Rect::from_min_size(line.min - vec2(8.0, 0.0), vec2(PATH, PATH));
        let pressed = ui.add_enabled_ui(up.is_some(), |ui| theme::tip(theme::icon_button(ui, button, Id::unique("folder-up"), "Up", icons::up), "Up", "Backspace").clicked()).inner;
        let mut to = up.filter(|_| pressed);

        // without the newest clips there is no switch that leads back
        let mut right = line.right();
        if !self.settings.recent {
            let close = Rect::from_min_size(pos2(right - PATH, line.top()), vec2(PATH, PATH));
            if theme::tip(theme::icon_button(ui, close, Id::unique("directory-close"), "Close directory", icons::close), "Close directory", "").clicked() {
                self.settings.browsing = false;
            }
            right = close.left() - 12.0;
        }
        let has = [some(browse.listing.folders.len(), "folder"), some(browse.listing.clips.len(), "clip")];
        let has = [&has[usize::from(browse.listing.folders.is_empty())..]].concat().join(" · ");
        let wide = theme::figures_width(ui.painter(), &has, &theme::text(12.0));
        let any = !browse.listing.folders.is_empty() || browse.has_clips();
        if any && line.width() > wide + 260.0 {
            theme::figures(ui.painter(), pos2(right - wide, middle), &has, &theme::text(12.0), T2);
            right -= wide + 16.0;
        }

        // the last ones, as many as there is room for
        let trail = browse.trail();
        let last = trail.len().saturating_sub(1);
        let width = |i: usize, name: &str| {
            let font = if i == last { theme::strong(13.0) } else { theme::text(13.0) };
            ui.painter().layout_no_wrap(name.to_owned(), font, T1).size().x + 16.0
        };
        let widths: Vec<f32> = trail.iter().enumerate().map(|(i, (_, name))| width(i, name)).collect();
        const BETWEEN: f32 = 14.0;
        let (mut x, mut first) = (button.right() + 6.0, 0);
        while first < last && x + widths[first..].iter().map(|w| w + BETWEEN).sum::<f32>() - BETWEEN > right {
            first += 1;
        }
        for (i, (dir, name)) in trail.iter().enumerate().skip(first) {
            let place = Rect::from_min_size(pos2(x, line.top()), vec2(widths[i].min(right - x).max(0.0), PATH));
            let words = place.shrink2(vec2(8.0, 0.0));
            if i == last {
                theme::fading_text(ui.painter(), words, name, theme::strong(13.0), T1);
                ui.interact(place, Id::unique("folder-shown"), Sense::hover()).widget_info(|| WidgetInfo::labeled(Role::Label, true, name));
            } else {
                let response = ui.interact(place, Id::unique(("trail", i)), Sense::click());
                response.widget_info(|| WidgetInfo::labeled(Role::Button, true, name));
                ui.painter().rect_filled(place, 6.0, theme::veiled(ui, &response, 0.0, 12.0, 18.0));
                theme::fading_text(ui.painter(), words, name, theme::text(13.0), T2);
                theme::focus_ring(ui, &response, place, 6.0);
                if response.clicked() {
                    to = Some(dir.clone());
                }
                icons::arrow(ui.painter(), pos2(place.right() + BETWEEN / 2.0, middle), T2, false);
            }
            x = place.right() + BETWEEN;
        }
        to
    }

    /// Backspace, and the mouse's button for going back.
    pub(super) fn directory_keys(&mut self, ctx: &Context) {
        let back = ctx.input(|i| i.pointer.button_pressed(eframe::egui::PointerButton::Extra1));
        if self.settings.browsing && (back || crate::input::fresh(ctx, Key::Backspace)) && self.go_up() {
            ctx.request_repaint();
        }
    }
}

/// True when it is clicked.
fn folder_tile(ui: &mut Ui, rect: Rect, dir: &Path, inside: Option<[usize; 2]>, first: bool) -> bool {
    let (name, inside) = (dir_name(dir), inside.map(told).unwrap_or_default());
    let response = ui.interact(rect, Id::unique(("folder", dir)), Sense::click());
    super::start::reach(ui, &response, rect, first);
    response.widget_info(|| WidgetInfo::labeled(Role::Button, true, format!("{name}, {inside}")));
    let p = ui.painter();
    p.rect_filled(rect, 6.0, theme::RAISED);
    p.rect_filled(rect, 6.0, theme::veiled(ui, &response, 0.0, 8.0, 12.0));
    icons::folder(p, pos2(rect.left() + 20.0, rect.center().y), T2);
    let font = theme::text(12.0);
    let wide = theme::figures_width(p, &inside, &font);
    theme::figures(p, pos2(rect.right() - 12.0 - wide, theme::beside(p, rect.center().y)), &inside, &font, T2);
    let words = Rect::from_min_max(pos2(rect.left() + 36.0, rect.top()), pos2(rect.right() - 12.0 - wide - 10.0, rect.bottom()));
    theme::fading_text(p, words, &name, theme::text(13.0), T1);
    theme::focus_ring(ui, &response, rect, 6.0);
    response.clicked()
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
    fn the_way_back_leads_to_what_was_selected_and_beyond() {
        let mut browse = Browse::default();
        browse.select("D:\\Clips".into());
        browse.go("D:\\Clips\\Apex\\Old".into());
        let names = |browse: &Browse| browse.trail().into_iter().map(|(_, name)| name).collect::<Vec<_>>();
        assert_eq!(names(&browse), ["Clips", "Apex", "Old"]);
        browse.go(browse.parent().unwrap());
        assert_eq!(names(&browse), ["Clips", "Apex"]);
        browse.go("D:\\Clips".into());
        browse.go(browse.parent().unwrap());
        assert_eq!((names(&browse), browse.parent()), (vec!["D:".to_owned()], None));
        // and from there down again
        browse.go("D:\\Clips".into());
        assert_eq!(names(&browse), ["D:", "Clips"]);
    }

    #[test]
    fn a_folder_says_what_is_in_it() {
        assert_eq!([told([0, 0]), told([1, 4]), told([12, 0]), told([0, 1])], ["Empty", "1 clip", "12 clips", "1 folder"]);
    }
}
