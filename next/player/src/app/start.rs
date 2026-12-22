//! What there is before a clip is open: the mark, a button and the newest clips. Also what stands in for a clip that
//! can't be played.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use eframe::egui::epaint::RectShape;
use eframe::egui::{
    lerp, pos2, vec2, Align2, Color32, Context, FocusDirection, Id, Key, Pos2, Rect, Role, Sense, Stroke, StrokeKind, TextureHandle, TextureOptions, Ui, Vec2,
    WidgetInfo,
};

use super::jobs::sentence;
use super::{Facts, Player};
use crate::clock::{clock, time_of_day, Detail};
use crate::folder::{self, Entry, Folder};
use crate::later::Later;
use crate::peek::{Peek, Picture};
use crate::theme::{self, T1, T2};
use crate::{chrome, icons};

/// The least and the most a picture is wide in a window of usual size; one that covers the screen gets larger ones.
const TILE: [f32; 2] = [160.0, 200.0];
const GAP: f32 = 16.0;
/// The name and the age under a picture, and how far the next row stays away from them.
const WORDS: f32 = 44.0;
const APART: f32 = 12.0;
/// The mark and the button over the clips.
const HEAD: f32 = 32.0;
const MOST: usize = 8;
/// Seconds into the clip its picture is from. Not the very start: that is often black.
const MOMENT: f64 = 3.0;

struct Tile {
    entry: Entry,
    name: String,
    picture: Option<(TextureHandle, f64)>,
    duration: f64,
}

/// The newest clips.
#[derive(Default)]
pub struct Start {
    found: Later<Vec<Entry>>,
    tiles: Vec<Tile>,
}

impl Start {
    /// Look again the next time the screen is shown.
    pub fn refresh(&mut self) {
        self.found = Later::default();
    }

    pub fn wants(&self, picture: &Picture) -> bool {
        !picture.hover && picture.asked == MOMENT && self.tiles.iter().any(|t| t.entry.path == picture.path && t.picture.is_none())
    }

    pub fn take(&mut self, ctx: &Context, picture: Picture) {
        let now = ctx.input(|i| i.time);
        if let Some(tile) = self.tiles.iter_mut().find(|t| t.entry.path == picture.path) {
            tile.duration = picture.duration;
            tile.picture = Some((ctx.load_texture("recent", picture.image, TextureOptions::LINEAR), now));
        }
    }

    pub fn newest(&self) -> Option<&Path> {
        self.tiles.first().map(|t| t.entry.path.as_path())
    }

    fn look(&mut self, ctx: &Context, dirs: Vec<PathBuf>, leaving: &Folder, peek: &Peek) {
        self.found.ask(ctx, move || folder::newest_under(&dirs, MOST));
        if !self.found.poll() {
            return;
        }
        let Some(found) = self.found.get() else { return };
        let mut old = std::mem::take(&mut self.tiles);
        self.tiles = found
            .iter()
            .filter(|entry| !leaving.is_leaving(&entry.path))
            .map(|entry| match old.iter().position(|t| t.entry == *entry) {
                Some(i) => old.swap_remove(i),
                None => Tile { entry: entry.clone(), name: folder::name(&entry.path), picture: None, duration: 0.0 },
            })
            .collect();
        let missing = self.tiles.iter().filter(|t| t.picture.is_none()).map(|t| (t.entry.path.clone(), MOMENT, false));
        // sharp at any size they can have here
        let wide = TILE[1].max(ctx.content_rect().width() / 8.0) * ctx.pixels_per_point();
        peek.row(missing, [wide.ceil() as u32, (wide * 9.0 / 16.0).ceil() as u32]);
    }
}

/// The clips on the page: how many across and down, and the size of a picture.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Grid {
    across: usize,
    down: usize,
    tile: Vec2,
}

impl Grid {
    fn of(room: Vec2, count: usize) -> Grid {
        let inside = room.x - 2.0 * 24.0;
        let across = (((inside + GAP) / (TILE[0] + GAP)).floor() as usize).min(4);
        if across < 2 || count == 0 {
            return Grid { across: 0, down: 0, tile: Vec2::ZERO };
        }
        let wide = ((inside + GAP) / across as f32 - GAP).min(TILE[1].max(room.x / 8.0)).floor();
        let tile = vec2(wide, (wide * 9.0 / 16.0).round());
        let down = ((room.y + APART) / (tile.y + WORDS + APART)).floor().max(0.0) as usize;
        Grid { across, down: down.min(count.div_ceil(across)).min(2), tile }
    }

    fn size(&self) -> Vec2 {
        let step = self.tile + vec2(GAP, WORDS + APART);
        vec2(self.across as f32 * step.x - GAP, self.down as f32 * step.y - APART)
    }

    fn at(&self, i: usize) -> Vec2 {
        (self.tile + vec2(GAP, WORDS + APART)) * vec2((i % self.across) as f32, (i / self.across) as f32)
    }
}

/// "12 min ago". Clips are told apart by when they were made more than by the names recorders give them.
fn age(made: SystemTime, now: SystemTime) -> String {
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
fn ages(made: Vec<SystemTime>, now: SystemTime) -> Vec<String> {
    let ages: Vec<String> = made.iter().map(|made| age(*made, now)).collect();
    let twice = |age: &String| ages.iter().filter(|other| *other == age).count() > 1;
    let time = |(age, made): (&String, SystemTime)| if twice(age) { format!("{age} · {}", time_of_day(made)) } else { age.clone() };
    ages.iter().zip(made).map(time).collect()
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
        if self.settings.recent {
            let dirs = self.clip_folders();
            self.start.look(&ctx, dirs, &self.folder, &self.peek);
        }

        let tiles = if self.settings.recent { self.start.tiles.len() } else { 0 };
        let grid = Grid::of(vec2(room.width(), room.height() - HEAD - 2.0 * 24.0), tiles);
        let middle = f.window.center().x;
        if grid.down == 0 {
            // the mark, the line, the button; the mark's middle lies at two fifths
            let top = (f.window.top() + 0.4 * f.window.height() - 28.0).max(room.top()).round();
            icons::mark(ui.painter(), pos2(middle, top + 28.0), 56.0, 1.0);
            ui.painter().text(pos2(middle, top + 84.0), Align2::CENTER_CENTER, "Drop a video", theme::text(14.0), T1);
            if theme::button_with_key(ui, middle, top + 124.0, false, "Open", "O").clicked() {
                self.pick_file(&ctx);
            }
            return;
        }
        // one line with the mark at one end and what to do at the other, over the clips
        let size = grid.size();
        let left = (middle - size.x / 2.0).round();
        let top = (room.center().y - (HEAD + 24.0 + size.y) / 2.0 - 6.0).max(room.top()).round();
        let line = top + HEAD / 2.0;
        icons::mark(ui.painter(), pos2(left + 14.0, line), HEAD, 1.0);
        let button = theme::button_with_key(ui, left + size.x - 92.0, line, true, "Open", "O");
        ui.painter().text(pos2(button.rect.left() - 14.0, line), Align2::RIGHT_CENTER, "Drop a video", theme::text(13.0), T2);
        if button.clicked() {
            self.pick_file(&ctx);
        }
        // the arrow keys go from clip to clip, and start with the newest
        let arrows = [Key::ArrowDown, Key::ArrowRight, Key::ArrowUp, Key::ArrowLeft];
        let start = !f.menu && self.panel.is_none() && ctx.memory(|m| m.focused()).is_none() && ctx.input(|i| arrows.iter().any(|k| i.key_pressed(*k)));
        if let Some(path) = self.recent_clips(ui, pos2(left, top + HEAD + 24.0), grid, start) {
            self.open(&ctx, &path);
        }
    }

    /// Where clips are likely to be.
    pub(super) fn clip_folders(&self) -> Vec<PathBuf> {
        let mut dirs: Vec<PathBuf> = Vec::new();
        let last = Some(PathBuf::from(&self.settings.last_folder)).filter(|p| !p.as_os_str().is_empty());
        let videos = std::env::var_os("USERPROFILE").map(|home| PathBuf::from(home).join("Videos"));
        for dir in [last, self.settings.export_folder.clone(), videos].into_iter().flatten() {
            // One inside another is searched twice, which does no harm. The outer one alone isn't searched as deep
            if !dirs.contains(&dir) {
                dirs.push(dir);
            }
        }
        dirs
    }

    fn recent_clips(&self, ui: &mut Ui, first: Pos2, grid: Grid, start: bool) -> Option<PathBuf> {
        let now = ui.input(|i| i.time);
        let tiles = &self.start.tiles[..self.start.tiles.len().min(grid.across * grid.down)];
        let ages = ages(tiles.iter().map(|t| t.entry.made).collect(), SystemTime::now());
        let mut chosen = None;
        for (i, (tile, age)) in tiles.iter().zip(ages).enumerate() {
            let at = first + grid.at(i);
            let picture = Rect::from_min_size(at, grid.tile);
            let whole = Rect::from_min_size(at, grid.tile + vec2(0.0, WORDS - 6.0));
            let response = ui.interact(whole, Id::unique(("recent", i)), Sense::click());
            if start && i == 0 {
                response.request_focus();
                // or it would go one further at once
                ui.memory_mut(|m| m.move_focus(FocusDirection::None));
            }
            response.widget_info(|| WidgetInfo::labeled(Role::Button, true, format!("{}, {age}", tile.name)));
            let p = ui.painter();
            p.rect_filled(picture, 6.0, theme::RAISED);
            if let Some((texture, landed)) = &tile.picture {
                let shown = (((now - landed) / 0.15) as f32).clamp(0.0, 1.0);
                if shown < 1.0 {
                    ui.ctx().request_repaint();
                }
                let light = if response.is_pointer_button_down_on() { 0.8 } else { 1.0 };
                let color = Color32::from_gray((255.0 * light) as u8).gamma_multiply(shown);
                p.add(RectShape::filled(picture, 6.0, color).with_texture(texture.id(), theme::crop(texture.resolution_vec2(), grid.tile)));
            }
            let over = ui.ctx().animate_bool_with_time(response.id.with("over"), response.hovered(), 0.08);
            p.rect_stroke(picture, 6.0, Stroke::new(1.0, theme::veil(lerp(10.0..=60.0, over))), StrokeKind::Inside);
            if tile.duration > 0.0 {
                let time = clock(tile.duration, Detail::Seconds);
                let font = theme::text(12.0);
                let wide = theme::figures_width(p, &time, &font) + 10.0;
                let plate = Rect::from_min_max(picture.max - vec2(wide + 5.0, 23.0), picture.max - vec2(5.0, 5.0));
                p.rect_filled(plate, 4.0, theme::shade(62.0));
                theme::figures(p, pos2(plate.left() + 5.0, plate.center().y), &time, &font, T1);
            }
            let line = |y: f32| Rect::from_min_size(pos2(at.x + 1.0, picture.bottom() + y), vec2(grid.tile.x - 2.0, 16.0));
            theme::name_text(p, line(5.0), &tile.name, theme::text(12.0), T1);
            theme::fading_text(p, line(21.0), &age, theme::text(12.0), T2);
            theme::focus_ring(ui, &response, picture, 6.0);
            if response.clicked() {
                chosen = Some(tile.entry.path.clone());
            }
        }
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
        let shown = ages(made.to_vec(), now);
        assert_eq!([&shown[0], &shown[3]], ["1 min ago", "3 h ago"]);
        assert!(shown[1].starts_with("1 h ago · ") && shown[2].starts_with("1 h ago · ") && shown[1] != shown[2], "{shown:?}");
    }

    #[test]
    fn only_whole_rows_of_clips_are_shown() {
        let of = |x, y, count| {
            let grid = Grid::of(vec2(x, y), count);
            (grid.across, grid.down, grid.tile.x)
        };
        assert_eq!(of(960.0, 424.0, 8), (4, 2, 200.0));
        assert_eq!(of(960.0, 424.0, 3), (4, 1, 200.0));
        assert_eq!(of(640.0, 244.0, 8), (3, 1, 186.0));
        assert_eq!(of(1920.0, 964.0, 8), (4, 2, 240.0));
        assert_eq!(of(360.0, 300.0, 8).1, 0);
        assert_eq!(of(960.0, 90.0, 8).1, 0);
        for (x, y) in [(960.0, 424.0), (800.0, 500.0), (640.0, 244.0), (420.0, 600.0)] {
            let size = Grid::of(vec2(x, y), 8).size();
            assert!(size.x <= x - 48.0 && size.y <= y, "{size} in {x} x {y}");
        }
    }
}
