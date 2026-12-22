//! What there is before a clip is open: the newest clips or a directory, and two buttons. Also what stands in for a clip
//! that can't be played.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use eframe::egui::epaint::RectShape;
use eframe::egui::{
    lerp, pos2, vec2, Align2, Color32, Context, FocusDirection, Id, Key, Pos2, Rect, Response, Role, Sense, Stroke, StrokeKind, TextureHandle, TextureOptions, Ui,
    UiBuilder, Vec2, WidgetInfo,
};

use super::browse::{corner, Browse, Shelf, MARGIN};
use super::jobs::sentence;
use super::{Facts, Player};
use crate::clock::{clock, time_of_day, Detail};
use crate::folder::{self, Entry};
use crate::later::Later;
use crate::peek::{For, Peek, Picture};
use crate::theme::{self, T1, T2};
use crate::{chrome, icons, shell};

/// The mark, the switch and the buttons over the clips.
const BAR: f32 = 32.0;
/// The least it is wide with all of that in one line.
const ONE_LINE: f32 = 510.0;
const SWITCH: f32 = 200.0;
const OPEN: f32 = 92.0;
const SELECT: &str = "Select directory";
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
    found: Later<Vec<Entry>>,
    newest: Vec<Entry>,
    pub browse: Browse,
    pub pictures: HashMap<PathBuf, Thumbnail>,
    /// which pictures were last asked for, and how wide
    asked: (Vec<PathBuf>, u32),
}

impl Start {
    /// Look again the next time the screen is shown.
    pub fn refresh(&mut self) {
        self.found = Later::default();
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
        !self.newest.is_empty() || self.browse.has_clips()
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

    fn look(&mut self, ctx: &Context, dirs: Vec<PathBuf>) {
        self.found.ask(ctx, move || folder::newest_under(&dirs, MOST));
        if self.found.poll() {
            let old = std::mem::replace(&mut self.newest, self.found.get().cloned().unwrap_or_default());
            // another file with the same name
            for entry in old.iter().filter(|e| self.newest.iter().any(|new| new.path == e.path && new != *e)) {
                self.pictures.remove(&entry.path);
                self.asked.0.clear();
            }
        }
    }
}

/// A clip on the page.
pub struct Tile<'a> {
    pub path: &'a Path,
    pub age: &'a str,
    pub picture: Option<&'a Thumbnail>,
}

/// What was done with it.
#[derive(Default)]
pub struct Does {
    pub chosen: bool,
    /// its menu was asked for, here
    pub menu: Option<Pos2>,
}

impl Tile<'_> {
    /// `first`: the arrow keys start here. `lit`: its menu is open.
    pub fn show(&self, ui: &mut Ui, whole: Rect, size: Vec2, first: bool, lit: bool) -> Does {
        let name = folder::name(self.path);
        let picture = Rect::from_min_size(whole.min, size);
        let response = ui.interact(whole, Id::unique(("tile", self.path)), Sense::click());
        reach(ui, &response, whole, first);
        response.widget_info(|| WidgetInfo::labeled(Role::Button, true, format!("{name}, {}", self.age)));
        thumbnail(ui, picture, self.picture, &response, lit);
        let p = ui.painter();
        let line = |y: f32| Rect::from_min_size(pos2(whole.left() + 1.0, picture.bottom() + y), vec2(size.x - 2.0, 16.0));
        theme::name_text(p, line(5.0), &name, theme::text(12.0), T1);
        theme::fading_text(p, line(21.0), self.age, theme::text(12.0), T2);
        theme::focus_ring(ui, &response, picture, 6.0);
        Does { chosen: response.clicked(), menu: menu_asked(ui, &response, picture) }
    }
}

/// Where the menu of something was asked for: with the right button, or with the keyboard's own key while it has the focus.
pub fn menu_asked(ui: &Ui, response: &Response, rect: Rect) -> Option<Pos2> {
    if response.secondary_clicked() {
        return response.interact_pointer_pos();
    }
    (response.has_focus() && super::menu::key(ui.ctx())).then(|| rect.left_bottom() + vec2(8.0, -8.0))
}

/// The arrow keys go from one to the next, also to what is out of view, and start with the `first`.
pub fn reach(ui: &Ui, response: &Response, rect: Rect, first: bool) {
    if first {
        response.request_focus();
        // or it would go one further at once
        ui.memory_mut(|m| m.move_focus(FocusDirection::None));
    }
    if response.gained_focus() {
        ui.scroll_to_rect(rect.expand(8.0), None);
    }
}

/// "12 min ago". Clips are told apart by when they were made more than by the names recorders give them.
pub fn age(made: SystemTime, now: SystemTime) -> String {
    let minutes = now.duration_since(made).map_or(0, |d| d.as_secs() / 60);
    let some = |n: u64, one: &str| if n == 1 { format!("1 {one} ago") } else { format!("{n} {one}s ago") };
    match (minutes, minutes / 60, minutes / (24 * 60)) {
        (0, ..) => "Just now".into(),
        (m, 0, _) => format!("{m} min ago"),
        (_, h, 0) => format!("{h} h ago"),
        (_, _, 1) => "Yesterday".into(),
        (_, _, d) if d < 14 => some(d, "day"),
        (_, _, d) if d < 60 => some(d / 7, "week"),
        (_, _, d) if d < 365 => some(d / 30, "month"),
        (_, _, d) => some(d / 365, "year"),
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
            self.start.look(&ctx, dirs);
        }
        // the arrow keys go from clip to clip
        let arrows = [Key::ArrowDown, Key::ArrowRight, Key::ArrowUp, Key::ArrowLeft];
        let start = !f.menu && self.panel.is_none() && ctx.memory(|m| m.focused()).is_none() && ctx.input(|i| arrows.iter().any(|k| i.key_pressed(*k)));

        let shelf = Shelf::of(room.width(), 0, 0);
        let bar = Rect::from_min_size(corner(room) + vec2(0.0, if room.height() < 360.0 { 4.0 } else { 16.0 }), vec2(shelf.width(), BAR));
        let under = |lines: f32| room.with_min_y(bar.top() + lines * (BAR + 8.0) - 8.0 + if room.height() < 360.0 { 12.0 } else { 20.0 });
        let lines = if bar.width() < ONE_LINE { 2.0 } else { 1.0 };
        let chosen = if self.settings.browsing {
            self.start_bar(ui, bar, lines > 1.0 && self.settings.recent);
            self.directory_page(ui, under(if self.settings.recent { lines } else { 1.0 }), start)
        } else {
            let page = under(lines);
            let rows = shelf.rows_in(page.height() - MARGIN);
            let newest: Vec<&Entry> = self.start.newest.iter().filter(|e| self.settings.recent && !self.folder.is_leaving(&e.path)).take(shelf.across * rows).collect();
            if newest.is_empty() || shelf.across < 2 {
                return self.bare_page(ui, f, room);
            }
            let newest: Vec<Entry> = newest.into_iter().cloned().collect();
            self.start_bar(ui, bar, lines > 1.0);
            self.newest_page(ui, corner(page), &newest, start)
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
        ui.painter().text(pos2(middle, top + 84.0), Align2::CENTER_CENTER, "Drop a video", theme::text(14.0), T1);
        let wide = OPEN + 8.0 + theme::button_width(ui, SELECT, 0.0);
        self.start_buttons(ui, &ctx, pos2((middle + wide / 2.0).round(), top + 124.0));
    }

    /// Open, and Select directory, up to the right edge that is given. Returns their left edge.
    fn start_buttons(&mut self, ui: &mut Ui, ctx: &Context, right: Pos2) -> f32 {
        let wide = theme::button_width(ui, SELECT, 0.0);
        let left = right.x - wide - 8.0 - OPEN;
        if theme::button_with_key(ui, left, right.y, true, "Open", "O").clicked() {
            self.pick_file(ctx);
        }
        let select = Rect::from_min_size(pos2(right.x - wide, right.y - 16.0), vec2(wide, 32.0));
        if theme::button_at(ui, select, Id::unique("select-directory"), SELECT, theme::Fill::Quiet, true).clicked() {
            self.pick_directory(ctx);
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
                self.start.refresh();
            }
            left = if two_lines { left } else { place.right() };
        }
        if free - left > 130.0 {
            ui.painter().text(pos2(free - 14.0, line), Align2::RIGHT_CENTER, "Drop a video", theme::text(13.0), T2);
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
    fn newest_page(&mut self, ui: &mut Ui, first: Pos2, newest: &[Entry], start: bool) -> Option<PathBuf> {
        let shelf = Shelf::of(ui.max_rect().width(), 0, newest.len());
        let ages = ages(newest.iter().map(|e| e.made), SystemTime::now());
        let mut chosen = None;
        for (i, (entry, age)) in newest.iter().zip(&ages).enumerate() {
            let tile = Tile { path: &entry.path, age, picture: self.start.pictures.get(&entry.path) };
            let does = tile.show(ui, shelf.clip(i).translate(first.to_vec2()), shelf.tile, start && i == 0, self.about.is(&entry.path));
            if let Some(at) = does.menu {
                self.about.ask(&entry.path, at);
            }
            if does.chosen {
                chosen = Some(entry.path.clone());
            }
        }
        let in_view = newest.iter().map(|e| e.path.clone()).collect();
        self.start.want(&ui.ctx().clone(), &self.peek, in_view, shelf.tile);
        chosen
    }

    fn failure(&mut self, ui: &mut Ui, room: Rect, why: &str) {
        let p = ui.painter();
        let middle = room.center().x;
        let reason = p.layout(sentence(why), theme::text(12.0), theme::ERROR, room.width() - 64.0);
        let top = room.center().y - (20.0 + 6.0 + reason.size().y + 20.0 + 32.0) / 2.0 - 12.0;
        p.text(pos2(middle, top + 10.0), Align2::CENTER_CENTER, "Can't play this file", theme::strong(14.0), T1);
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
            self.load(&ctx, &next, 0.0, true);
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
        assert_eq!(age(now - Duration::from_secs(20), now), "Just now");
        assert_eq!(age(now - Duration::from_secs(12 * 60 + 30), now), "12 min ago");
        assert_eq!([ago(1), ago(23), ago(24), ago(47)], ["1 h ago", "23 h ago", "Yesterday", "Yesterday"]);
        assert_eq!([ago(48), ago(24 * 15), ago(24 * 70), ago(24 * 400)], ["2 days ago", "2 weeks ago", "2 months ago", "1 year ago"]);
        // a clock that was set back
        assert_eq!(age(now + Duration::from_secs(60), now), "Just now");
    }

    #[test]
    fn two_clips_of_the_same_age_are_told_apart_by_the_clock() {
        let now = SystemTime::now();
        let made = [1, 60, 100, 200].map(|minutes| now - Duration::from_secs(minutes * 60));
        let shown = ages(made.into_iter(), now);
        assert_eq!([&shown[0], &shown[3]], ["1 min ago", "3 h ago"]);
        assert!(shown[1].starts_with("1 h ago · ") && shown[2].starts_with("1 h ago · ") && shown[1] != shown[2], "{shown:?}");
    }
}
