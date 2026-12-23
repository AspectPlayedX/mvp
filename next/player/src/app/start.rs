//! What there is before a clip is open: the last clips or a directory, and two buttons. Also what stands in for a clip
//! that can't be played.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use eframe::egui::epaint::RectShape;
use eframe::egui::{
    lerp, pos2, vec2, Align2, Color32, Context, FocusDirection, Id, Pos2, Rect, Response, Role, Sense, Stroke, StrokeKind, TextureHandle, TextureOptions, Ui,
    UiBuilder, Vec2, WidgetInfo,
};

use super::browse::Browse;
use super::dialogs::Panel;
use super::jobs::sentence;
use super::picked::How;
use super::pull::is_pulled;
use super::shelf::{corner, Chose, Shelf, Shown, MARGIN};
use super::{Facts, Player};
use crate::clock::{clock, time_of_day, Detail};
use crate::folder::{self, Entry};
use crate::later::Later;
use crate::library::{Hidden, Library};
use crate::peek::{For, Peek, Picture};
use crate::theme::{self, T1, T2};
use crate::watched::Watched;
use crate::{chrome, icons, shell};

/// The mark, the switch and the buttons over the clips.
const BAR: f32 = 32.0;
/// The least it is wide with all of that in one line.
const ONE_LINE: f32 = 510.0;
const SWITCH: f32 = 200.0;
const OPEN: f32 = 92.0;
const SELECT: &str = "Select Directory";
/// The newest clips there are pictures of on the largest screen.
const MOST: usize = 40;
/// Pictures that are kept. A large one is some 200 KB.
const PICTURES: usize = 96;
/// Seconds into the clip its picture is from. Not the very start: that is often black.
pub const MOMENT: f64 = 3.0;

/// A clip's picture, since when it is there, and how long the clip is.
pub struct Thumbnail {
    pub texture: TextureHandle,
    pub landed: f64,
    pub duration: f64,
}

#[derive(Default)]
pub struct Start {
    found: Later<Vec<(Entry, SystemTime)>>,
    /// the clips that were watched or made last, and when that was
    recent: Vec<(Entry, SystemTime)>,
    /// only the favourites, here and in a directory
    pub starred: bool,
    /// all of them, newest first
    stars: Later<Vec<Entry>>,
    shown: Shown,
    pub browse: Browse,
    /// the clip or folder that the keyboard was at last, or that was open
    pub cursor: Option<PathBuf>,
    /// the keyboard goes there in the next frame
    pub go: bool,
    /// it goes to this one as soon as that is listed
    pub seek: Option<PathBuf>,
    /// one of them has the focus, or had it when a menu or a dialog opened
    pub near: bool,
    /// what the keyboard or else the pointer is at, and whether it is a folder
    pub aim: Option<(PathBuf, bool)>,
    pub pictures: HashMap<PathBuf, Thumbnail>,
    /// which pictures were last asked for, and how wide
    asked: (Vec<PathBuf>, u32),
}

impl Start {
    /// Look again the next time the screen is shown.
    pub fn refresh(&mut self) {
        (self.found, self.stars) = (Later::default(), Later::default());
        self.browse.refresh();
        self.ask_again();
    }

    /// Whoever makes the pictures was told to stop, or something else is to be seen: ask for the missing ones again.
    pub fn ask_again(&mut self) {
        self.asked.0.clear();
    }

    /// A clip is open now. What was last in view is there again at once when it is closed.
    pub fn rest(&mut self) {
        self.pictures.retain(|path, _| self.asked.0.contains(path));
    }

    pub fn forget(&mut self, path: &Path) {
        self.pictures.remove(path);
        self.ask_again();
    }

    pub fn renamed(&mut self, old: &Path, new: &Path) {
        self.pictures.remove(old).into_iter().for_each(|picture| drop(self.pictures.insert(new.to_path_buf(), picture)));
        self.cursor.iter_mut().filter(|at| *at == old).for_each(|at| *at = new.to_path_buf());
        self.browse.renamed(old, new);
    }

    /// The clips that are shown now, in their order.
    pub fn listed(&self, browsing: bool) -> Vec<Entry> {
        match (browsing, self.starred) {
            (true, _) => self.browse.shown.clips.clone(),
            (_, true) => self.shown.clips.clone(),
            _ => self.recent.iter().map(|(entry, _)| entry.clone()).collect(),
        }
    }

    pub fn wants(&self, picture: &Picture) -> bool {
        self.asked.0.contains(&picture.path)
    }

    pub fn take(&mut self, ctx: &Context, picture: Picture) {
        if self.pictures.len() >= PICTURES {
            self.pictures.retain(|path, _| self.asked.0.contains(path));
        }
        let texture = ctx.load_texture("start", picture.image, TextureOptions::LINEAR);
        // a sharper one takes the place of what is there already
        let landed = if self.pictures.contains_key(&picture.path) { f64::NEG_INFINITY } else { ctx.input(|i| i.time) };
        self.pictures.insert(picture.path, Thumbnail { texture, landed, duration: picture.duration });
    }

    /// Whether there is a clip to be seen.
    pub fn has_clips(&self) -> bool {
        !self.recent.is_empty() || self.browse.has_clips()
    }

    /// Have pictures made of the clips in view, sharp at this size.
    pub fn want(&mut self, ctx: &Context, peek: &Peek, in_view: Vec<PathBuf>, tile: Vec2) {
        let wide = (tile.x * ctx.pixels_per_point()).ceil() as u32;
        // a window that is being pulled wider shouldn't have them made again at every step
        let grown = wide > self.asked.1 + self.asked.1 / 4;
        if in_view == self.asked.0 && !grown {
            return;
        }
        let missing: Vec<_> = in_view.iter().filter(|path| grown || !self.pictures.contains_key(*path)).map(|path| (path.clone(), MOMENT, false)).collect();
        let wide = if grown { wide } else { self.asked.1 };
        peek.row(For::Clips, missing, [wide, (wide * 9).div_ceil(16)]);
        self.asked = (in_view, wide);
    }

    /// Returns whether the clips have changed.
    fn look(&mut self, ctx: &Context, dirs: Vec<PathBuf>, library: &Library, watched: &Watched) -> bool {
        if self.starred {
            let files = library.starred();
            self.stars.ask(ctx, move || folder::of(&files));
            if self.stars.poll() {
                let clips = self.stars.get().cloned().unwrap_or_default();
                let lines = ages(clips.iter().map(|e| e.made), SystemTime::now());
                self.shown = Shown { dirs: Vec::new(), clips, lines };
                return true;
            }
        }
        let (hidden, last) = (library.hidden().clone(), watched.last(MOST));
        self.found.ask(ctx, move || recent(folder::newest_under(&dirs, MOST, &hidden), last, &hidden));
        let any = self.found.poll();
        if any {
            let old = std::mem::replace(&mut self.recent, self.found.get().cloned().unwrap_or_default());
            // another file with the same name
            for (entry, _) in old.iter().filter(|(e, _)| self.recent.iter().any(|(new, _)| new.path == e.path && new != e)) {
                self.pictures.remove(&entry.path);
                self.asked.0.clear();
            }
        }
        any
    }

    /// The favourites have changed, or what is hidden has.
    pub fn changed(&mut self) {
        self.stars = Later::default();
        self.browse.changed();
    }
}

/// The clips that were made or watched last, whichever was later, in that order.
fn recent(made: Vec<Entry>, watched: Vec<(PathBuf, SystemTime)>, hidden: &Hidden) -> Vec<(Entry, SystemTime)> {
    let files: Vec<PathBuf> = watched.iter().map(|(path, _)| path.clone()).filter(|path| !hidden.covers(path)).collect();
    let when: HashMap<String, SystemTime> = watched.into_iter().map(|(path, when)| (folder::spelled(&path), when)).collect();
    let mut seen = HashSet::new();
    let all = made.into_iter().chain(folder::of(&files)).filter(|e| seen.insert(folder::spelled(&e.path)));
    let mut all: Vec<_> = all.map(|e| (when.get(&folder::spelled(&e.path)).map_or(e.made, |when| e.made.max(*when)), e)).map(|(when, e)| (e, when)).collect();
    all.sort_by(|(a, x), (b, y)| y.cmp(x).then_with(|| a.path.cmp(&b.path)));
    all.truncate(MOST);
    all
}

/// A clip on the page.
pub struct Tile<'a> {
    pub path: &'a Path,
    /// how old it is, for one
    pub line: &'a str,
    pub picture: Option<&'a Thumbnail>,
}

/// How it stands with a clip in a list.
#[derive(Clone, Copy, Default)]
pub struct Look {
    /// the keyboard begins here
    pub first: bool,
    /// its menu is open
    pub lit: bool,
    pub picked: bool,
    pub starred: bool,
}

/// What was done with it, or with a folder.
#[derive(Default)]
pub struct Does {
    pub chosen: Option<How>,
    /// its menu was asked for, here
    pub menu: Option<Pos2>,
    /// into the favourites, or out of them
    pub starred: bool,
    /// caught and pulled away
    pub pulled: bool,
    pub focused: bool,
    pub hovered: bool,
    /// the focus has just come here
    pub reached: bool,
    /// the clips that are being pulled would go in here
    pub takes: bool,
}

impl Does {
    pub fn any(&self) -> bool {
        self.chosen.is_some() || self.menu.is_some() || self.starred || self.pulled || self.focused || self.hovered || self.takes
    }
}

impl Tile<'_> {
    pub fn show(&self, ui: &mut Ui, whole: Rect, size: Vec2, look: Look) -> Does {
        let name = folder::name(self.path);
        let picture = Rect::from_min_size(whole.min, size);
        let response = ui.interact(whole, Id::unique(("tile", self.path)), Sense::click_and_drag());
        let reached = reach(ui, &response, whole, look.first);
        response.widget_info(|| WidgetInfo::selected(Role::Button, true, look.picked, format!("{name}, {}", self.line)));
        thumbnail(ui, picture, self.picture, &response, look.lit);
        if look.picked {
            picked_mark(ui, picture);
        }
        let place = Rect::from_min_size(picture.min + vec2(4.0, 4.0), Vec2::splat(STAR));
        let starred = star(ui, place, self.path, look.starred, response.contains_pointer() || response.has_focus(), true);
        let p = ui.painter();
        let line = |y: f32| Rect::from_min_size(pos2(whole.left() + 1.0, picture.bottom() + y), vec2(size.x - 2.0, 16.0));
        theme::name_text(p, line(5.0), &name, theme::text(12.0), T1);
        theme::fading_text(p, line(21.0), self.line, theme::text(12.0), T2);
        theme::focus_ring(ui, &response, picture, 6.0);
        done(ui, &response, picture, starred, reached)
    }
}

/// What came of a clip in this frame.
pub fn done(ui: &Ui, response: &Response, rect: Rect, starred: bool, reached: bool) -> Does {
    Does {
        chosen: response.clicked().then(|| How::of(ui)),
        menu: menu_asked(ui, response, rect),
        starred,
        pulled: is_pulled(ui, response),
        focused: response.has_focus(),
        hovered: response.contains_pointer(),
        reached,
        takes: false,
    }
}

pub const STAR: f32 = 24.0;

/// In the corner of a favourite, and of any other clip while the pointer is on that. True when it is pressed.
pub fn star(ui: &mut Ui, place: Rect, path: &Path, on: bool, near: bool, plate: bool) -> bool {
    if !on && !near {
        return false;
    }
    // Tab and the arrow keys go past it: they have B
    let response = ui.interact(place, Id::unique(("star", path)), Sense::CLICK);
    response.widget_info(|| WidgetInfo::selected(Role::Button, true, on, "Favourite"));
    if plate {
        ui.painter().rect_filled(place, 6.0, theme::shade(62.0));
    }
    ui.painter().rect_filled(place, 6.0, theme::veiled(ui, &response, 0.0, 14.0, 22.0));
    icons::star(ui.painter(), place.center(), T1, on);
    theme::tip(response, "Favourite", "B").clicked()
}

/// Around a clip that is selected, with a tick in its corner.
pub fn picked_mark(ui: &Ui, picture: Rect) {
    let p = ui.painter();
    p.rect_filled(picture, 6.0, theme::veil(12.0));
    p.rect_stroke(picture, 6.0, Stroke::new(2.0, T1), StrokeKind::Inside);
    let small = picture.width() < 120.0;
    let (away, r) = if small { (11.0, 7.5) } else { (15.0, 9.0) };
    let middle = pos2(picture.right() - away, picture.top() + away);
    p.circle_filled(middle, r, T1);
    icons::tick(p, middle + vec2(0.1, 0.1), theme::INK, 1.8);
}

/// Where the menu of something was asked for: with the right button, or with the keyboard's own key while it has the focus.
pub fn menu_asked(ui: &Ui, response: &Response, rect: Rect) -> Option<Pos2> {
    if response.secondary_clicked() {
        return response.interact_pointer_pos();
    }
    (response.has_focus() && super::menu::key(ui.ctx())).then(|| rect.left_bottom() + vec2(8.0, -8.0))
}

/// The arrow keys go from one to the next, also to what is out of view, and start with the `first`. Whether they have just
/// come here.
pub fn reach(ui: &Ui, response: &Response, rect: Rect, first: bool) -> bool {
    if first {
        response.request_focus();
        // or it would go one further at once
        ui.memory_mut(|m| m.move_focus(FocusDirection::None));
    }
    // egui moves the focus between two frames, and calls it nothing new in the next
    let reached = response.has_focus() && {
        let now = ui.ctx().cumulative_pass_nr();
        let was = ui.data_mut(|d| std::mem::replace(d.get_temp_mut_or(Id::unique("reached"), (Id::NULL, 0)), (response.id, now)));
        was.0 != response.id || was.1 + 1 < now
    };
    if reached || first {
        ui.scroll_to_rect(rect.expand(8.0), None);
    }
    reached
}

/// "12 Min Ago". Clips are told apart by when they were made more than by the names recorders give them.
pub fn age(made: SystemTime, now: SystemTime) -> String {
    let minutes = now.duration_since(made).map_or(0, |d| d.as_secs() / 60);
    let some = |n: u64, one: &str| if n == 1 { format!("1 {one} Ago") } else { format!("{n} {one}s Ago") };
    match (minutes, minutes / 60, minutes / (24 * 60)) {
        (0, ..) => "Just Now".into(),
        (m, 0, _) => format!("{m} Min Ago"),
        (_, h, 0) => format!("{h} Hr Ago"),
        (_, _, 1) => "Yesterday".into(),
        (_, _, d) if d < 14 => some(d, "Day"),
        (_, _, d) if d < 60 => some(d / 7, "Week"),
        (_, _, d) if d < 365 => some(d / 30, "Month"),
        (_, _, d) => some(d / 365, "Year"),
    }
}

/// The ages, with the time of day where two of them would read the same.
pub fn ages(made: impl Iterator<Item = SystemTime>, now: SystemTime) -> Vec<String> {
    let made: Vec<(String, SystemTime)> = made.map(|made| (age(made, now), made)).collect();
    let mut times: HashMap<&str, usize> = HashMap::new();
    made.iter().for_each(|(age, _)| *times.entry(age).or_default() += 1);
    made.iter().map(|(age, made)| if times[age.as_str()] > 1 { format!("{age} · {}", time_of_day(*made)) } else { age.clone() }).collect()
}

/// A clip's picture with its length in the corner, brighter at the edge under the pointer and while it is `lit`.
pub fn thumbnail(ui: &Ui, rect: Rect, picture: Option<&Thumbnail>, response: &Response, lit: bool) {
    let p = ui.painter();
    p.rect_filled(rect, 6.0, theme::RAISED);
    if let Some(picture) = picture {
        let shown = (((ui.input(|i| i.time) - picture.landed) / 0.15) as f32).clamp(0.0, 1.0);
        if shown < 1.0 {
            ui.ctx().request_repaint();
        }
        let light = if response.is_pointer_button_down_on() { 0.8 } else { 1.0 };
        let color = Color32::from_gray((255.0 * light) as u8).gamma_multiply(shown);
        p.add(RectShape::filled(rect, 6.0, color).with_texture(picture.texture.id(), theme::crop(picture.texture.resolution_vec2(), rect.size())));
    }
    let over = ui.ctx().animate_bool_with_time(response.id.with("edge"), response.hovered() || lit, 0.08);
    p.rect_stroke(rect, 6.0, Stroke::new(1.0, theme::veil(lerp(10.0..=60.0, over))), StrokeKind::Inside);
    if let Some(duration) = picture.map(|picture| picture.duration).filter(|d| *d > 0.0) {
        let (time, font) = (clock(duration, Detail::Seconds), theme::text(12.0));
        // a small one has it closer to the corner
        let away = if rect.width() < 120.0 { 3.0 } else { 5.0 };
        let wide = theme::figures_width(p, &time, &font) + 10.0;
        let plate = Rect::from_min_max(rect.max - vec2(wide + away, 18.0 + away), rect.max - vec2(away, away));
        p.rect_filled(plate, 4.0, theme::shade(62.0));
        theme::figures(p, pos2(plate.left() + 5.0, plate.center().y), &time, &font, T1);
    }
}

impl Player {
    /// Everything on the page except the title strip.
    pub(super) fn start_screen(&mut self, ui: &mut Ui, f: &Facts) {
        let ctx = ui.ctx().clone();
        ui.painter().rect_filled(f.window, 0.0, theme::PAGE);
        let room = f.window.with_min_y(f.window.top() + chrome::TITLE);
        if let Some(why) = self.error.clone() {
            return self.failure(ui, room, &why);
        }
        if self.transport.is_opening() {
            return;
        }
        if self.settings.recent && !self.settings.browsing {
            let dirs = self.clip_folders();
            if self.start.look(&ctx, dirs, &self.library, &self.watched) {
                self.picked.keep(self.start.listed(false).iter().map(|e| e.path.as_path()));
            }
        }
        let start = std::mem::take(&mut self.start.go);
        self.start.aim = None;

        let shelf = Shelf::of(room.width(), 0, 0);
        let bar = Rect::from_min_size(corner(room) + vec2(0.0, if room.height() < 360.0 { 4.0 } else { 16.0 }), vec2(shelf.width(), BAR));
        let under = |lines: f32| room.with_min_y(bar.top() + lines * (BAR + 8.0) - 8.0 + if room.height() < 360.0 { 12.0 } else { 20.0 });
        let lines = if bar.width() < ONE_LINE { 2.0 } else { 1.0 };
        let chosen = if self.settings.browsing {
            self.start_bar(ui, bar, lines > 1.0 && self.settings.recent);
            self.directory_page(ui, under(if self.settings.recent { lines } else { 1.0 }), start)
        } else if self.settings.recent && self.start.starred {
            self.start_bar(ui, bar, lines > 1.0);
            self.starred_page(ui, under(lines), start)
        } else {
            let page = under(lines);
            let rows = shelf.rows_in(page.height() - MARGIN);
            let recent = self.start.recent.iter().filter(|(e, _)| self.settings.recent && !self.folder.is_leaving(&e.path));
            let (clips, when): (Vec<Entry>, Vec<SystemTime>) = recent.take(shelf.across * rows).cloned().unzip();
            if clips.is_empty() || shelf.across < 2 {
                return self.bare_page(ui, f, room);
            }
            self.start_bar(ui, bar, lines > 1.0);
            let shown = Shown { dirs: Vec::new(), clips, lines: ages(when.into_iter(), SystemTime::now()) };
            self.recent_page(ui, page.with_max_y(f.window.bottom()), &shown, start)
        };
        if let Some(path) = chosen {
            self.open(&ctx, &path);
        }
    }

    /// The mark, what there is to do, and the buttons for it.
    fn bare_page(&mut self, ui: &mut Ui, f: &Facts, room: Rect) {
        let ctx = ui.ctx().clone();
        let middle = f.window.center().x;
        // the mark's middle lies at two fifths
        let top = (f.window.top() + 0.4 * f.window.height() - 28.0).max(room.top()).round();
        icons::mark(ui.painter(), pos2(middle, top + 28.0), 56.0, 1.0);
        ui.painter().text(pos2(middle, top + 84.0), Align2::CENTER_CENTER, "Drop A Video", theme::text(14.0), T1);
        let wide = OPEN + 8.0 + theme::button_width(ui, SELECT, 0.0) + 8.0 + BAR;
        self.start_buttons(ui, &ctx, pos2((middle + wide / 2.0).round(), top + 124.0));
    }

    /// Open, Select directory and the settings, up to the right edge that is given. Returns their left edge.
    fn start_buttons(&mut self, ui: &mut Ui, ctx: &Context, right: Pos2) -> f32 {
        let settings = Rect::from_min_size(pos2(right.x - BAR, right.y - BAR / 2.0), Vec2::splat(BAR));
        let (right, wide) = (pos2(settings.left() - 8.0, right.y), theme::button_width(ui, SELECT, 0.0));
        let left = right.x - wide - 8.0 - OPEN;
        if theme::button_with_key(ui, left, right.y, true, "Open", "O").clicked() {
            self.pick_file(ctx);
        }
        let select = Rect::from_min_size(pos2(right.x - wide, right.y - 16.0), vec2(wide, 32.0));
        if theme::button_at(ui, select, Id::unique("select-directory"), SELECT, theme::Fill::Quiet, true).clicked() {
            self.pick_directory(ctx);
        }
        if theme::tip(theme::icon_button(ui, settings, Id::unique("open-settings"), "Settings", icons::menu::settings), "Settings", "").clicked() {
            self.panel = Some(Panel::Settings);
        }
        left
    }

    /// One line over the clips: the mark and the switch at one end, the buttons at the other. The switch goes below where
    /// there is no room for it.
    fn start_bar(&mut self, ui: &mut Ui, bar: Rect, two_lines: bool) {
        let ctx = ui.ctx().clone();
        let line = bar.center().y;
        let mut left = bar.left();
        let free = self.start_buttons(ui, &ctx, pos2(bar.right(), line));
        if free - left > 40.0 {
            icons::mark(ui.painter(), pos2(left + 14.0, line), BAR, 1.0);
            left += 48.0;
        }
        if self.settings.recent {
            let place = if two_lines { bar.translate(vec2(0.0, BAR + 8.0)) } else { Rect::from_min_size(pos2(left, bar.top()), vec2(SWITCH, BAR)) };
            let mut browsing = self.settings.browsing;
            let switched = ui.scope_builder(UiBuilder::new().max_rect(place), |ui| theme::segmented(ui, &mut browsing, &[(false, "Recent"), (true, "Directory")])).inner;
            if switched {
                self.settings.browsing = browsing;
                self.picked.clear();
                self.start.refresh();
            }
            left = if two_lines { left } else { place.right() };
            let at = Rect::from_center_size(pos2(place.right() + 8.0 + 14.0, place.center().y), Vec2::splat(28.0));
            self.star_filter(ui, at);
            left = if two_lines { left } else { at.right() };
        }
        let picked = self.picked.len();
        let (says, color) = if picked > 0 { (format!("{picked} Selected"), T1) } else { ("Drop A Video".into(), T2) };
        if free - left > 130.0 && (picked == 0 || !self.settings.browsing) {
            theme::figures(ui.painter(), pos2(free - 14.0 - theme::figures_width(ui.painter(), &says, &theme::text(13.0)), line), &says, &theme::text(13.0), color);
        }
    }

    /// Favourites only.
    pub(super) fn star_filter(&mut self, ui: &mut Ui, rect: Rect) {
        let on = self.start.starred;
        let response = ui.interact(rect, Id::unique("starred"), Sense::click());
        response.widget_info(|| WidgetInfo::selected(Role::CheckBox, true, on, "Favourites"));
        let rest = if on { 14.0 } else { 0.0 };
        ui.painter().rect_filled(rect, 6.0, theme::veiled(ui, &response, rest, rest + 10.0, rest + 14.0));
        icons::star(ui.painter(), rect.center(), if on { T1 } else { T2 }, on);
        theme::focus_ring(ui, &response, rect, 6.0);
        if theme::tip(response, "Favourites", "").clicked() {
            self.start.starred = !on;
            self.picked.clear();
            self.start.changed();
        }
    }

    /// All favourites, from wherever they are.
    fn starred_page(&mut self, ui: &mut Ui, body: Rect, go: bool) -> Option<PathBuf> {
        let mut shown = std::mem::take(&mut self.start.shown);
        let before = shown.clips.len();
        if !self.folder.leaving().is_empty() {
            let stays: Vec<bool> = shown.clips.iter().map(|e| !self.folder.is_leaving(&e.path)).collect();
            let mut stay = stays.iter();
            shown.lines.retain(|_| *stay.next().unwrap_or(&true));
            shown.clips.retain(|e| !self.folder.is_leaving(&e.path));
        }
        if shown.clips.is_empty() {
            if self.start.stars.get().is_some() || before > 0 {
                ui.painter().text(body.center(), Align2::CENTER_CENTER, "No Favourites", theme::text(13.0), T2);
            }
            self.start.shown = shown;
            return None;
        }
        let chose = self.shelf(ui, body, "favourites", &shown, go);
        self.start.shown = shown;
        match chose {
            Some(Chose::Clip(path)) => Some(path),
            _ => None,
        }
    }

    /// Where clips are likely to be.
    pub(super) fn clip_folders(&self) -> Vec<PathBuf> {
        let mut dirs: Vec<PathBuf> = Vec::new();
        let last = Some(PathBuf::from(&self.settings.last_folder)).filter(|p| !p.as_os_str().is_empty());
        for dir in [last, self.settings.export_folder.clone(), self.settings.directory.clone(), shell::videos()].into_iter().flatten() {
            // One inside another is searched twice, which does no harm. The outer one alone isn't searched as deep
            if !dirs.contains(&dir) {
                dirs.push(dir);
            }
        }
        dirs
    }

    /// The clip that was clicked.
    fn recent_page(&mut self, ui: &mut Ui, body: Rect, shown: &Shown, go: bool) -> Option<PathBuf> {
        match self.shelf(ui, body, "recent", shown, go) {
            Some(Chose::Clip(path)) => Some(path),
            _ => None,
        }
    }

    fn failure(&mut self, ui: &mut Ui, room: Rect, why: &str) {
        let p = ui.painter();
        let middle = room.center().x;
        let reason = p.layout(sentence(why), theme::text(12.0), theme::ERROR, room.width() - 64.0);
        let top = room.center().y - (20.0 + 6.0 + reason.size().y + 20.0 + 32.0) / 2.0 - 12.0;
        p.text(pos2(middle, top + 10.0), Align2::CENTER_CENTER, "Can't Play This File", theme::strong(14.0), T1);
        let line = top + 26.0 + reason.size().y + 36.0;
        p.galley(pos2(middle - reason.size().x / 2.0, top + 26.0), reason, theme::ERROR);
        let ctx = ui.ctx().clone();
        let next = self.clip.as_ref().and_then(|c| self.folder.beside(&c.path, 1)).map(Path::to_path_buf);
        let Some(next) = next else {
            if theme::button_with_key(ui, middle, line, false, "Open", "O").clicked() {
                self.pick_file(&ctx);
            }
            return;
        };
        if theme::button_with_key(ui, middle - 98.0, line, true, "Open", "O").clicked() {
            self.pick_file(&ctx);
        }
        if theme::button_with_key(ui, middle + 2.0, line, true, "Next", "Page Down").clicked() {
            self.open(&ctx, &next);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn ages_are_short() {
        let now = SystemTime::now();
        let ago = |hours: u64| age(now - Duration::from_secs(hours * 3600), now);
        assert_eq!(age(now - Duration::from_secs(20), now), "Just Now");
        assert_eq!(age(now - Duration::from_secs(12 * 60 + 30), now), "12 Min Ago");
        assert_eq!([ago(1), ago(23), ago(24), ago(47)], ["1 Hr Ago", "23 Hr Ago", "Yesterday", "Yesterday"]);
        assert_eq!([ago(48), ago(24 * 15), ago(24 * 70), ago(24 * 400)], ["2 Days Ago", "2 Weeks Ago", "2 Months Ago", "1 Year Ago"]);
        // a clock that was set back
        assert_eq!(age(now + Duration::from_secs(60), now), "Just Now");
    }

    #[test]
    fn what_was_watched_or_made_last_comes_first() {
        let dir = std::env::temp_dir().join(format!("mvp-recent-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("Old")).unwrap();
        let now = SystemTime::now();
        let ago = |minutes: u64| now - Duration::from_secs(60 * minutes);
        for (name, minutes) in [("a.mp4", 50), ("b.mp4", 40), ("c.mp4", 1), ("Old/d.mp4", 900), ("elsewhere.mkv", 9000)] {
            std::fs::File::create(dir.join(name)).unwrap().set_modified(ago(minutes)).unwrap();
        }
        let made = folder::of(&["a.mp4", "b.mp4", "c.mp4"].map(|name| dir.join(name)));
        let watched = [("a.mp4", 5), ("gone.mp4", 6), ("elsewhere.mkv", 45), ("Old/d.mp4", 2)].map(|(name, minutes)| (dir.join(name), ago(minutes)));
        let mut library = Library::default();
        library.hide(&dir.join("Old"), true);
        let found = recent(made, watched.to_vec(), library.hidden());
        let told: Vec<String> = found.iter().map(|(e, when)| format!("{}: {}", folder::name(&e.path), age(*when, now))).collect();
        assert_eq!(told, ["c: 1 Min Ago", "a: 5 Min Ago", "b: 40 Min Ago", "elsewhere: 45 Min Ago"]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn two_clips_of_the_same_age_are_told_apart_by_the_clock() {
        let now = SystemTime::now();
        let made = [1, 60, 100, 200].map(|minutes| now - Duration::from_secs(minutes * 60));
        let shown = ages(made.into_iter(), now);
        assert_eq!([&shown[0], &shown[3]], ["1 Min Ago", "3 Hr Ago"]);
        assert!(shown[1].starts_with("1 Hr Ago · ") && shown[2].starts_with("1 Hr Ago · ") && shown[1] != shown[2], "{shown:?}");
    }
}
