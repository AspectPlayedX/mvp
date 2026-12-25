//! The start screen's own title bar: where one is at the left, what there is to do at the right, and between them the
//! window to pull by.

use std::path::{Path, PathBuf};

use eframe::egui::{pos2, vec2, Align2, FocusDirection, FontId, Id, Key, Popup, Rect, Response, Role, Sense, TextEdit, Ui, UiBuilder, Vec2, WidgetInfo};

use super::pull::welcome;
use super::shelf::margin;
use super::{Facts, Player};
use crate::folder::{self, dir_name, Sort};
use crate::theme::{self, T1, T2};
use crate::{chrome, icons};

/// Everything that can be pressed in it.
pub const TALL: f32 = 32.0;
pub const OPEN: f32 = 92.0;
pub const SELECT: &str = if cfg!(target_os = "macos") { "Choose Folder" } else { "Select Directory" };
const CLOSE: &str = if cfg!(target_os = "macos") { "Close Folder" } else { "Close Directory" };
/// All that is in the bin goes for good.
pub const EMPTY: &str = "Empty";
/// Open without its key.
const OPEN_SMALL: f32 = 60.0;
const MARK: f32 = 20.0;
const SEARCH: f32 = 240.0;
/// Smaller words beside a larger name go down so far, onto the same line.
const BASE: f32 = 2.0;
/// The room kept for the name of a folder before other things have to go.
const NAME: f32 = 140.0;
/// Between the two pages, with a line in the middle.
const PAGES_APART: f32 = 17.0;

/// What there is on the page, for the title bar to say.
pub struct Count {
    pub says: String,
    /// about what is selected
    pub picked: bool,
}

/// Where the next thing in the bar goes.
struct Row {
    x: f32,
    y: f32,
}

impl Row {
    fn next(&mut self, wide: f32) -> Rect {
        let place = Rect::from_min_size(pos2(self.x, self.y - TALL / 2.0), vec2(wide, TALL));
        self.x = place.right();
        place
    }
}

impl Player {
    /// The bar. Returns the folder that was asked for.
    pub(super) fn head(&mut self, ui: &mut Ui, f: &Facts, count: &Count) -> Option<PathBuf> {
        let strip = f.window.with_max_y(f.window.top() + chrome::TITLE);
        let edge = margin(f.window.width());
        // all of the strip, or what the window's own buttons leave of it
        let free = if f.fullscreen { strip } else { chrome::beside_captions(strip) };
        let side = |taken: bool| if taken { 12.0 } else { edge };
        let left = (free.left() + side(free.left() > strip.left())).max(strip.left() + edge);
        let right = free.right() - side(free.right() < strip.right());
        self.start.handles.clear();

        let wide = |string: &str, font: FontId| theme::wide(ui.painter(), string, &font);
        let browsing = self.settings.browsing;
        // the page of the bin has nothing to search through or to put in order, but can be emptied
        let bin = browsing && self.start.browse.is_bin();
        let empty_wide = theme::button_width(ui, EMPTY, 0.0);
        let sort = self.settings.sort.name();
        let (sort_wide, select_wide) = (theme::drop_down_width(ui, sort), theme::button_width(ui, SELECT, 0.0));
        let counted = wide(&count.says, theme::text(14.0)) + 12.0;
        let beside = self.folder_beside();
        let name = if self.start.starred { "Favourites".into() } else { dir_name(if bin { folder::bin() } else { &beside }) };
        let first = if self.settings.recent { wide("Recent", theme::strong(20.0)) + 8.0 + PAGES_APART } else { 0.0 };
        let up = if browsing || self.start.starred { TALL + 4.0 } else { 0.0 };
        let name = (wide(&name, theme::strong(20.0)) + 8.0).min(NAME);
        // in the order in which they go when there is no room: how many clips there are, the words of Select Directory, the
        // mark, the order's name, all of Select Directory, Open, the favourites and the order. The menu has them then
        let has = |gone: usize, what: usize| gone <= what;
        let searching = browsing && self.start.browse.is_searching();
        let fits = |recent: f32, gone: &usize| {
            let when = |what: usize, width: f32| if has(*gone, what) { width } else { 0.0 };
            let buttons = if has(*gone, 1) { OPEN + 8.0 + select_wide + 4.0 } else { when(5, OPEN_SMALL) + when(4, 4.0 + TALL) };
            let order = if !browsing || bin { 0.0 } else if has(*gone, 3) { sort_wide } else { when(7, TALL) };
            let search = if bin { empty_wide } else if searching { SEARCH } else if browsing { TALL } else { 0.0 };
            // where there is no other page, the directory can be closed
            let close = if first > 0.0 { 0.0 } else { TALL };
            let at_left = when(2, MARK + 12.0) + up + recent + name + close + when(0, counted);
            at_left + 24.0 + if bin { 0.0 } else { when(6, TALL) } + order + search + 12.0 + buttons + TALL <= right - left
        };
        // and with all of that gone the other page goes before the name of a directory or of the favourites
        let other = browsing || self.start.starred;
        let least = if other { 0.0 } else { first };
        let (recent, gone) = [first, least].into_iter().find_map(|recent| Some((recent, (0..8).find(|gone| fits(recent, gone))?))).unwrap_or((least, 8));
        let [count_too, words, mark, order_word, select, open, star, sorts] = std::array::from_fn(|what| has(gone, what));
        let no_room = [!star && !bin, browsing && !sorts && !bin];
        let [order_word, star, sorts] = [order_word, star, sorts].map(|there| there && !bin);
        // a search in a small window takes the place of the folder's name
        let search_wide = if bin { if gone == 8 { TALL } else { empty_wide } } else if searching { SEARCH.min(right - left - TALL - 12.0) } else { TALL };
        let alone = searching && gone == 8;

        // the right half is laid out first, for the left one to know where it ends
        let when = |on: bool, width: f32| if on { width } else { 0.0 };
        let buttons = if words { OPEN + 8.0 + select_wide + 4.0 } else { when(open, OPEN_SMALL) + when(select, 4.0 + TALL) };
        let order = if order_word { sort_wide } else { when(sorts, TALL) };
        let tools = when(star, TALL) + when(browsing, order + search_wide);
        let mut row = Row { x: (right - TALL - buttons - 12.0 - tools).round(), y: strip.center().y };
        let mut to = None;
        let both = first > 0.0 && !alone && (!other || recent > 0.0);
        self.start.no_room = [first > 0.0 && !both, no_room[0], no_room[1]];
        if !alone {
            let mut line = Row { x: left, y: strip.center().y };
            if mark {
                let place = line.next(MARK);
                icons::mark(ui.painter(), place.left_center(), MARK, 1.0);
                line.x += 12.0;
            } else {
                // the arrow itself begins where the pictures do, or else the name of the first page
                line.x -= if both { 4.0 } else { 8.0 };
            }
            // without the newest clips there is no other page that leads back. While clips are selected it would look like
            // a way to end that
            let close = browsing && !self.settings.recent && !self.start.starred && !searching && !count.picked && !bin;
            let end = row.x - 16.0 - if close { 32.0 } else { 0.0 };
            to = self.where_we_are(ui, &mut line, end - if count_too { counted } else { 0.0 }, both);
            if count_too && line.x + counted <= end {
                let color = if count.picked { T1 } else { T2 };
                line.x = ui.painter().text(pos2(line.x + 8.0, line.y + BASE), Align2::LEFT_CENTER, &count.says, theme::text(14.0), color).right();
            }
            if close {
                self.close_button(ui, &mut line);
            }
        }

        if star {
            let place = row.next(TALL);
            self.star_filter(ui, place);
        }
        if browsing {
            if sorts {
                let place = row.next(order);
                let button = if order_word {
                    theme::drop_down(ui, place, Id::unique("sort"), "Sort By", sort)
                } else {
                    theme::tip(theme::icon_button(ui, place, Id::unique("sort"), &format!("Sort By: {sort}"), icons::sort), "Sort By", sort)
                };
                self.start.handles.push((place, Some(button.id)));
                self.sort_menu(&button);
            }
            let place = row.next(search_wide);
            if bin {
                let any = !self.start.browse.binned().is_empty();
                let id = Id::unique("bin-empty");
                let button = if gone < 8 {
                    theme::button_at(ui, place, id, EMPTY, theme::Fill::Quiet, any)
                } else {
                    // the name of the page needs the room more than the word does
                    ui.add_enabled_ui(any, |ui| theme::tip(theme::icon_button(ui, place, id, EMPTY, icons::menu::recycle), EMPTY, "")).inner
                };
                self.start.handles.push((place, any.then_some(button.id)));
                if button.clicked() {
                    self.ask_empty();
                }
            } else if searching {
                // whoever goes about with W and S would start to type in it
                self.start.handles.push((place, None));
                self.search_field(ui, place);
            } else {
                let button = theme::tip(theme::icon_button(ui, place, Id::unique("search"), "Search", icons::search), "Search", "Ctrl+F");
                self.start.handles.push((place, Some(button.id)));
                if button.clicked() {
                    self.search();
                }
            }
        }
        row.x += 12.0;
        if words {
            self.open_buttons(ui, &mut row);
        } else {
            let ctx = ui.ctx().clone();
            if open {
                let place = row.next(OPEN_SMALL);
                let button = theme::button_at(ui, place, Id::unique("open-file"), "Open", theme::Fill::Quiet, true);
                self.start.handles.push((place, Some(button.id)));
                if button.clicked() {
                    self.pick_file(&ctx);
                }
            }
            if select {
                row.x += 4.0;
                let place = row.next(TALL);
                let button = theme::tip(theme::icon_button(ui, place, Id::unique("select-directory"), SELECT, icons::menu::directory), SELECT, "");
                self.start.handles.push((place, Some(button.id)));
                if button.clicked() {
                    self.pick_directory(&ctx);
                }
            }
            self.settings_button(ui, &mut row);
        }
        to
    }

    /// Open, Select Directory and the settings, one after the other.
    fn open_buttons(&mut self, ui: &mut Ui, row: &mut Row) {
        let ctx = ui.ctx().clone();
        let place = row.next(OPEN);
        let button = theme::button_with_key(ui, place.left(), row.y, true, "Open", "O");
        self.start.handles.push((place, Some(button.id)));
        if button.clicked() {
            self.pick_file(&ctx);
        }
        row.x += 8.0;
        let place = row.next(theme::button_width(ui, SELECT, 0.0));
        let button = theme::button_at(ui, place, Id::unique("select-directory"), SELECT, theme::Fill::Quiet, true);
        self.start.handles.push((place, Some(button.id)));
        if button.clicked() {
            self.pick_directory(&ctx);
        }
        row.x += 4.0;
        self.settings_button(ui, row);
    }

    fn settings_button(&mut self, ui: &mut Ui, row: &mut Row) {
        let place = row.next(TALL);
        let button = theme::tip(theme::icon_button(ui, place, Id::unique("open-settings"), "Settings", icons::menu::settings), "Settings", "");
        self.start.handles.push((place, Some(button.id)));
        if button.clicked() {
            self.show_settings(ui.ctx());
        }
    }

    /// The directory that is shown, or that is one click away from the page of the last clips.
    fn folder_beside(&self) -> PathBuf {
        if self.start.browse.is_set() { self.start.browse.dir().to_path_buf() } else { self.directory().unwrap_or_default() }
    }

    /// The same three where there is nothing else, around `middle`.
    pub(super) fn open_buttons_at(&mut self, ui: &mut Ui, middle: eframe::egui::Pos2) {
        let wide = OPEN + 8.0 + theme::button_width(ui, SELECT, 0.0) + 4.0 + TALL;
        self.open_buttons(ui, &mut Row { x: (middle.x - wide / 2.0).round(), y: middle.y });
    }

    /// The folders from the selected one to the one that is shown, up to `end`, and with `both` the page of the last clips
    /// before them. The one that was clicked. Clips can be dropped on them as well.
    fn where_we_are(&mut self, ui: &mut Ui, row: &mut Row, end: f32, both: bool) -> Option<PathBuf> {
        let (starred, browsing) = (self.start.starred, self.settings.browsing);
        let over = self.over.clone();
        let mut drop_on = None;
        let mut takes = |ui: &Ui, place: Rect, dir: &Path| {
            if over.as_ref().is_some_and(|over| over.into(ui, place, dir)) {
                welcome(ui, place);
                drop_on = Some(dir.to_path_buf());
            }
        };
        let p = ui.painter().clone();
        let title = |name: &str, font: FontId| theme::wide(&p, name, &font) + 8.0;
        // the page of the last clips, and the directory beside it: whichever is shown is written in white
        if both {
            let place = row.next(title("Recent", theme::strong(20.0)));
            if self.page_name(ui, place, "Recent", false, !browsing && !starred) {
                self.go_to_page(false);
            }
            let line = Rect::from_center_size(pos2((row.x + PAGES_APART / 2.0).floor() + 0.5, row.y), vec2(1.0, 16.0));
            ui.painter().rect_filled(line, 0.0, theme::veil(18.0));
            row.x += PAGES_APART;
        }
        if !browsing && !starred {
            let name = dir_name(&self.folder_beside());
            let place = row.next(title(&name, theme::strong(20.0)).min(end - row.x).max(0.0));
            if self.page_name(ui, place, &name, true, false) {
                self.go_to_page(true);
            }
            return None;
        }

        // one folder up. Beside another page it stands after the name, or it would seem to lead there
        let up = self.start.browse.parent().filter(|_| !starred);
        let (does, any) = (if starred { "Back" } else { "Up" }, starred || up.is_some());
        let up_button = |ui: &mut Ui, place: Rect| {
            let button = ui.add_enabled_ui(any, |ui| theme::tip(theme::icon_button(ui, place, Id::unique("folder-up"), does, icons::up), does, "Backspace")).inner;
            ((place, any.then_some(button.id)), button.clicked())
        };
        let mut pressed = false;
        if !both {
            let button = row.next(TALL);
            let (handle, clicked) = up_button(ui, button);
            self.start.handles.push(handle);
            up.iter().for_each(|up| takes(ui, button, up));
            pressed = clicked;
            row.x += 4.0;
        }
        let end = if both { end - TALL } else { end };
        let mut to = None;

        // the last ones, as many as there is room for
        let trail = if starred { vec![(PathBuf::new(), "Favourites".to_owned())] } else { self.start.browse.trail() };
        let last = trail.len().saturating_sub(1);
        let widths: Vec<f32> = trail.iter().enumerate().map(|(i, (_, name))| title(name, if i == last { theme::strong(20.0) } else { theme::text(14.0) }) + if i == last { 0.0 } else { 8.0 }).collect();
        const BETWEEN: f32 = 14.0;
        let mut first = 0;
        while first < last && row.x + widths[first..].iter().map(|w| w + BETWEEN).sum::<f32>() - BETWEEN > end {
            first += 1;
        }
        for (i, (dir, name)) in trail.iter().enumerate().skip(first) {
            let place = row.next(widths[i].min(end - row.x).max(0.0));
            if i == last {
                theme::fading_text(ui.painter(), place.shrink2(vec2(4.0, 0.0)), name, theme::strong(20.0), T1);
                ui.interact(place, Id::unique("folder-shown"), Sense::hover()).widget_info(|| WidgetInfo::labeled(Role::Label, true, name));
                continue;
            }
            let response = ui.interact(place, Id::unique(("trail", i)), Sense::click());
            response.widget_info(|| WidgetInfo::labeled(Role::Button, true, name));
            ui.painter().rect_filled(place, 6.0, theme::veiled(ui, &response, 0.0, 12.0, 18.0));
            theme::fading_text(ui.painter(), place.shrink2(vec2(8.0, 0.0)), name, theme::text(14.0), T2);
            theme::focus_ring(ui, &response, place, 6.0);
            if response.clicked() {
                to = Some(dir.clone());
            }
            icons::arrow(ui.painter(), pos2(place.right() + BETWEEN / 2.0, row.y), T2, false);
            takes(ui, place, dir);
            self.start.handles.push((place, Some(response.id)));
            row.x += BETWEEN;
        }
        if both {
            let button = row.next(TALL);
            let (handle, clicked) = up_button(ui, button);
            self.start.handles.push(handle);
            up.iter().for_each(|up| takes(ui, button, up));
            pressed = clicked;
        }
        to = to.or(up.filter(|_| pressed));
        self.drop_on = drop_on.or(self.drop_on.take());
        if starred && pressed {
            self.go_up();
        }
        to
    }

    fn close_button(&mut self, ui: &mut Ui, row: &mut Row) {
        row.x += 4.0;
        let place = Rect::from_center_size(row.next(28.0).center(), Vec2::splat(28.0));
        let button = theme::tip(theme::icon_button(ui, place, Id::unique("directory-close"), CLOSE, |p, c, _| icons::close(p, c, T2)), CLOSE, "");
        self.start.handles.push((place, Some(button.id)));
        if button.clicked() {
            self.settings.browsing = false;
            self.picked.clear();
        }
    }

    /// One of the two pages, by its name. A directory can be called "Recent" too. Whether it was asked for.
    fn page_name(&mut self, ui: &mut Ui, place: Rect, name: &str, directory: bool, shown: bool) -> bool {
        let response = ui.interact(place, Id::unique(("page", directory)), Sense::click());
        self.start.handles.push((place, Some(response.id)));
        response.widget_info(|| WidgetInfo::selected(Role::RadioButton, true, shown, name));
        let near = ui.ctx().animate_bool_with_time(response.id.with("near"), shown || response.hovered(), 0.10);
        theme::fading_text(ui.painter(), place.shrink2(vec2(4.0, 0.0)), name, theme::strong(20.0), theme::QUIET.lerp_to_gamma(T1, near));
        theme::focus_ring(ui, &response, place, 6.0);
        response.clicked() && !shown
    }

    pub(super) fn go_to_page(&mut self, browsing: bool) {
        self.settings.browsing = browsing;
        self.start.browse.leave_bin();
        self.start.starred = false;
        self.start.scrolled = 0.0;
        self.picked.clear();
        self.start.refresh();
    }

    /// Favourites only, or everything again.
    pub(super) fn turn_favourites(&mut self) {
        self.start.starred = !self.start.starred;
        self.start.browse.leave_bin();
        self.start.scrolled = 0.0;
        self.picked.clear();
        self.start.changed();
    }

    fn star_filter(&mut self, ui: &mut Ui, rect: Rect) {
        let on = self.start.starred;
        let response = ui.interact(rect, Id::unique("starred"), Sense::click());
        self.start.handles.push((rect, Some(response.id)));
        response.widget_info(|| WidgetInfo::selected(Role::CheckBox, true, on, "Favourites"));
        let rest = if on { 14.0 } else { 0.0 };
        ui.painter().rect_filled(rect, 6.0, theme::veiled(ui, &response, rest, rest + 10.0, rest + 14.0));
        icons::star(ui.painter(), rect.center(), T1, on);
        theme::focus_ring(ui, &response, rect, 6.0);
        if theme::tip(response, "Favourites", "").clicked() {
            self.turn_favourites();
        }
    }

    fn sort_menu(&mut self, button: &Response) {
        let frame = theme::pane(self.glass(), theme::Pane::Raised).inner_margin(theme::MENU_MARGIN);
        let before = (self.settings.sort, self.settings.sort_back);
        let mut chosen = false;
        Popup::menu(button).gap(4.0).frame(frame).width(theme::MENU_WIDTH).show(|ui| {
            ui.set_width(theme::MENU_WIDTH);
            ui.spacing_mut().item_spacing.y = 0.0;
            for (sort, name) in Sort::ALL {
                if theme::menu_item(ui, name, "", before.0 == sort, true).clicked() {
                    (self.settings.sort, chosen) = (sort, true);
                }
            }
            theme::menu_rule(ui);
            if theme::menu_item(ui, "Reverse Order", "", before.1, true).clicked() {
                (self.settings.sort_back, chosen) = (!before.1, true);
            }
        });
        if chosen {
            theme::back_to(button);
        }
    }

    fn search_field(&mut self, ui: &mut Ui, place: Rect) {
        let id = Id::unique("search-field");
        let browse = &mut self.start.browse;
        let before = browse.typed.clone();
        let edit = TextEdit::singleline(&mut browse.typed).id(id).char_limit(120).hint_text("Search");
        let field = ui.scope_builder(UiBuilder::new().max_rect(place), |ui| theme::field_with(ui, edit, Some(place.width()), 30)).inner;
        if std::mem::take(&mut browse.fresh) {
            field.request_focus();
        }
        // the arrow keys pass it by
        let by_arrow = |via| matches!(via, FocusDirection::Up | FocusDirection::Down | FocusDirection::Left | FocusDirection::Right);
        if field.gained_focus() && ui.memory(|m| m.focused_via()).is_some_and(by_arrow) {
            field.surrender_focus();
            self.start.go = true;
        }
        let pressed = |key| ui.input(|i| i.key_pressed(key));
        let ends = Rect::from_center_size(pos2(place.right() - 16.0, place.center().y), Vec2::splat(24.0));
        if field.lost_focus() && pressed(Key::Escape) {
            browse.end_search();
        } else if (field.lost_focus() && pressed(Key::Enter)) || (field.has_focus() && pressed(Key::ArrowDown)) {
            // on to what was found
            field.surrender_focus();
            (self.start.cursor, self.start.go) = (None, true);
            ui.ctx().request_repaint();
        } else if theme::tip(theme::icon_button(ui, ends, Id::unique("search-end"), "End Search", |p, c, _| icons::close(p, c, T2)), "End Search", "Esc").clicked() {
            browse.end_search();
        }
        if browse.typed != before {
            self.picked.clear();
        }
    }

    /// Words in the middle of a page that has nothing else to show.
    pub(super) fn says(&mut self, ui: &mut Ui, room: Rect, says: &str) {
        ui.painter().text(room.center(), Align2::CENTER_CENTER, says, theme::text(14.0), T2);
        if says == "No Matches" {
            let wide = theme::button_width(ui, "End Search", 0.0);
            let place = Rect::from_center_size(room.center() + vec2(0.0, 36.0), vec2(wide, TALL));
            if theme::button_at(ui, place, Id::unique("no-matches"), "End Search", theme::Fill::Quiet, true).clicked() {
                self.start.browse.end_search();
            }
        }
    }
}
