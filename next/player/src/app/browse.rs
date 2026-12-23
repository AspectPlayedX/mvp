//! A directory on the start screen: its folders, which can be gone into, and its clips.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver};
use std::time::{Duration, Instant, SystemTime};

use eframe::egui::{pos2, vec2, Align2, Context, FocusDirection, Id, Key, Modifiers, Popup, Rect, Response, Role, Sense, TextEdit, Ui, UiBuilder, WidgetInfo};
use recoder::Tools;

use super::files::SOON;
use super::pull::welcome;
use super::shelf::{corner, some, Chose, Dir, Shelf, Shown};
use super::start::ages;
use super::Player;
use crate::folder::{self, dir_name, Entry, Listing, Sort};
use crate::input::{fresh, fresh_with};
use crate::later::Later;
use crate::library::Library;
use crate::settings::Settings;
use crate::theme::{self, T1, T2};
use crate::{icons, shell};

/// The way up, the names of the folders, and what is in this one.
const PATH: f32 = 28.0;
/// The least it is wide with the tools in the same line, and with a search in it.
const ONE_LINE: f32 = 400.0;
const ONE_LINE_SEARCHING: f32 = 560.0;
const SEARCH: f32 = 184.0;
/// How old a clip is, is told in minutes.
const MINUTE: Duration = Duration::from_secs(60);

/// What a page was put together from.
#[derive(Clone, Debug, Default, PartialEq)]
struct Made {
    sort: Sort,
    back: bool,
    starred: bool,
    show_hidden: bool,
    typed: String,
    leaving: Vec<PathBuf>,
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
    /// the field for a search is there, and has yet to get the keyboard
    searching: bool,
    fresh: bool,
    typed: String,
    /// every clip in this directory and in the folders in it
    everything: Later<Vec<Entry>>,
    /// how long clips are, as far as it is known, and those it is being found out about
    lengths: HashMap<PathBuf, f64>,
    measuring: Option<Receiver<(PathBuf, Option<f64>)>>,
    measured: HashSet<PathBuf>,
    /// all favourites, from wherever they are, and as far as they were known before
    stars: Later<Vec<Entry>>,
    favourites: Option<Vec<Entry>>,
    pub shown: Shown,
    made: Option<Made>,
    /// when the ages in it were worked out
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
        let (root, lengths, favourites) = (std::mem::take(&mut self.root), std::mem::take(&mut self.lengths), self.favourites.take());
        *self = Browse { root, dir, lengths, favourites, ..Browse::default() };
    }

    /// Look again: something may have come or gone.
    pub fn refresh(&mut self) {
        (self.found, self.everything, self.stars) = (Later::default(), Later::default(), Later::default());
    }

    /// Put the page together again: what is known about its clips and folders has changed.
    pub fn changed(&mut self) {
        self.made = None;
        (self.counted, self.stars) = (Later::default(), Later::default());
    }

    pub fn is_set(&self) -> bool {
        !self.dir.as_os_str().is_empty()
    }

    pub fn dir(&self) -> &Path {
        &self.dir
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

    /// A folder is called something else, or lies elsewhere.
    pub fn renamed(&mut self, old: &Path, new: &Path) {
        for dir in [&mut self.root, &mut self.dir] {
            if let Some(there) = crate::library::rebased(dir, old, new) {
                *dir = there;
            }
        }
        if let Some(length) = self.lengths.remove(old) {
            self.lengths.insert(new.to_path_buf(), length);
        }
        self.refresh();
    }

    /// `starred`: only the favourites are wanted. Returns the clips whose files are no longer what they were.
    fn poll(&mut self, ctx: &Context, library: &Library, starred: bool) -> Vec<PathBuf> {
        let hidden = library.hidden();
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
            for path in &changed {
                self.lengths.remove(path);
                self.measured.remove(path);
            }
            (self.listing, self.problem, self.since, self.aged) = (listing, problem, None, None);
            self.changed();
        }
        if self.found.get().is_some() && !self.listing.folders.is_empty() {
            let (folders, hidden) = (self.listing.folders.clone(), hidden.clone());
            // told a moment later than what is there: each has to be opened for it
            self.counted.ask(ctx, move || folders.into_iter().map(|dir| (dir.clone(), folder::count(&dir, &hidden))).collect());
            if self.counted.poll() {
                self.inside = self.counted.get().cloned().unwrap_or_default();
                self.made = None;
            }
        }
        if starred {
            let files = library.starred();
            self.stars.ask(ctx, move || folder::of(&files));
            if self.stars.poll() {
                self.favourites = self.stars.get().cloned();
                self.made = None;
            }
        } else if !self.typed.trim().is_empty() {
            let (dir, hidden) = (self.dir.clone(), hidden.clone());
            self.everything.ask(ctx, move || folder::all_under(&dir, &hidden));
            if self.everything.poll() {
                self.made = None;
            }
        }
        changed
    }

    /// The page as it is to be seen, if that isn't how it was put together last. Whether it has been.
    fn arrange(&mut self, settings: &Settings, library: &Library, starred: bool, leaving: Vec<PathBuf>) -> bool {
        let typed = self.typed.trim().to_owned();
        let made = Made { sort: settings.sort, back: settings.sort_back, starred, show_hidden: settings.show_hidden, typed, leaving };
        let now = SystemTime::now();
        let aged = self.aged.is_none_or(|then| now.duration_since(then).is_ok_and(|past| past >= MINUTE));
        if !aged && self.made.as_ref() == Some(&made) {
            return false;
        }
        let searching = !made.typed.is_empty();
        let seen = |dir: &&PathBuf| (made.show_hidden || !library.hidden().is(dir)) && !starred && (!searching || folder::matches(dir, &made.typed));
        let dirs = self.listing.folders.iter().filter(seen);
        self.shown.dirs = dirs.map(|dir| Dir { path: dir.clone(), inside: self.inside.get(dir).copied(), hidden: library.hidden().is(dir) }).collect();
        let from = if starred {
            self.favourites.as_deref().unwrap_or_default()
        } else {
            // until everything has been found, what is right here
            self.everything.get().filter(|_| searching).unwrap_or(&self.listing.clips)
        };
        let wanted = |e: &&Entry| !made.leaving.contains(&e.path) && (!starred || library.is_starred(&e.path)) && (!searching || folder::matches(&e.path, &made.typed));
        self.shown.clips = from.iter().filter(wanted).cloned().collect();
        folder::sort(&mut self.shown.clips, made.sort, made.back, &self.lengths);
        self.shown.lines = ages(self.shown.clips.iter().map(|e| e.made), now);
        for (entry, line) in self.shown.clips.iter().zip(&mut self.shown.lines) {
            if made.sort == Sort::Size {
                *line = format!("{} · {line}", recoder::human_size(entry.size));
            }
            // found in another folder
            if let Some(dir) = entry.path.parent().filter(|dir| *dir != self.dir) {
                *line += &format!(" · {}", dir_name(dir));
            }
        }
        (self.made, self.aged) = (Some(made), Some(now));
        true
    }

    /// Find out how long the clips are that are shown. mp4 says so at once, anything else takes ffprobe a moment.
    fn measure(&mut self, ctx: &Context, tools: Option<&Tools>) {
        if let Some(rx) = &self.measuring {
            let mut any = false;
            for (path, length) in rx.try_iter() {
                any |= length.is_some();
                self.lengths.extend(length.map(|length| (path, length)));
            }
            if any {
                self.made = None;
            }
        }
        let Some(tools) = tools else { return };
        let wanted: Vec<PathBuf> = self.shown.clips.iter().map(|e| &e.path).filter(|path| !self.lengths.contains_key(*path) && !self.measured.contains(*path)).cloned().collect();
        if wanted.is_empty() {
            return;
        }
        self.measured.extend(wanted.iter().cloned());
        let (tx, rx) = channel();
        self.measuring = Some(rx);
        let (tools, ctx) = (tools.clone(), ctx.clone());
        std::thread::spawn(move || {
            let mut last = Instant::now();
            for path in wanted {
                let length = recoder::mp4_length(&path).or_else(|| recoder::probe(&tools, &path).ok().map(|info| info.duration).filter(|d| *d > 0.0));
                // nobody is there to be told any more
                if tx.send((path, length)).is_err() {
                    return;
                }
                if last.elapsed() > Duration::from_millis(200) {
                    last = Instant::now();
                    ctx.request_repaint();
                }
            }
            drop(tx);
            ctx.request_repaint();
        });
    }

    /// What to say in the place of folders and clips.
    fn says(&self, ctx: &Context) -> Option<&'static str> {
        let made = self.made.as_ref();
        let starred = made.is_some_and(|made| made.starred);
        if let Some(why) = self.problem.filter(|_| !starred) {
            return Some(why);
        }
        if !self.shown.is_empty() {
            return None;
        }
        if starred {
            let none = if made.is_some_and(|made| made.typed.is_empty()) { "No Favourites" } else { "No Matches" };
            return self.stars.get().is_some().then_some(none);
        }
        if made.is_some_and(|made| !made.typed.is_empty()) {
            return self.everything.get().is_some().then_some("No Matches");
        }
        match self.since.map(|since| since.elapsed()) {
            None => Some("No Clips"),
            Some(waited) => {
                ctx.request_repaint_after(SOON.saturating_sub(waited) + Duration::from_millis(1));
                (waited >= SOON).then_some("Loading")
            }
        }
    }

    /// Whether there was a search to end.
    fn end_search(&mut self) -> bool {
        self.typed.clear();
        self.everything = Later::default();
        std::mem::take(&mut self.searching)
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
        self.picked.clear();
        self.start.starred = false;
        self.start.browse.select(dir);
        self.start.ask_again();
    }

    /// Whether there was anywhere to go. From the favourites it is back to the directory.
    fn go_up(&mut self) -> bool {
        if std::mem::take(&mut self.start.starred) {
            self.picked.clear();
            self.start.changed();
            return true;
        }
        let up = self.start.browse.parent();
        let any = up.is_some();
        up.into_iter().for_each(|dir| self.go_to_folder(dir));
        any
    }

    pub(super) fn go_to_folder(&mut self, dir: PathBuf) {
        self.picked.clear();
        self.start.starred = false;
        // on the way up the keyboard is at the folder that was left
        let left = self.start.browse.dir().to_path_buf();
        self.start.cursor = left.ancestors().find(|at| at.parent() == Some(&dir)).map(Path::to_path_buf);
        self.start.browse.go(dir);
        self.start.ask_again();
    }

    /// `room`: from the bar down to the foot of the window. The clip that was clicked.
    pub(super) fn directory_page(&mut self, ui: &mut Ui, room: Rect, go: bool) -> Option<PathBuf> {
        let ctx = ui.ctx().clone();
        if !self.start.browse.is_set() {
            self.start.browse.select(self.directory()?);
        }
        for path in self.start.browse.poll(&ctx, &self.library, self.start.starred) {
            self.start.forget(&path);
        }
        if self.settings.sort == Sort::Length {
            self.start.browse.measure(&ctx, self.tools.get());
        }
        if self.start.browse.arrange(&self.settings, &self.library, self.start.starred, self.folder.leaving()) {
            self.picked.keep(self.start.browse.shown.clips.iter().map(|e| e.path.as_path()));
        }

        let line = Rect::from_min_size(corner(room), vec2(Shelf::of(room.width(), 0, 0).width(), PATH));
        let apart = line.width() < if self.start.browse.searching { ONE_LINE_SEARCHING } else { ONE_LINE };
        let tools = if apart { line.translate(vec2(0.0, PATH + 8.0)) } else { line };
        let right = self.page_tools(ui, tools, apart);
        if let Some(dir) = self.path_line(ui, if apart { line } else { line.with_max_x(right - 12.0) }) {
            self.go_to_folder(dir);
            return None;
        }
        let body = room.with_min_y(tools.bottom() + 12.0);
        if let Some(says) = self.start.browse.says(&ctx) {
            ui.painter().text(body.center(), Align2::CENTER_CENTER, says, theme::text(13.0), T2);
            return None;
        }
        let shown = std::mem::take(&mut self.start.browse.shown);
        let salt = ("directory", self.start.starred, self.start.browse.dir().to_path_buf());
        let chose = self.shelf(ui, body, salt, &shown, go);
        self.start.browse.shown = shown;
        match chose {
            Some(Chose::Folder(dir)) => {
                self.go_to_folder(dir);
                None
            }
            Some(Chose::Clip(path)) => Some(path),
            None => None,
        }
    }

    /// Where this is, one folder after the other. The one that was clicked. Clips can be dropped on them as well.
    fn path_line(&mut self, ui: &mut Ui, line: Rect) -> Option<PathBuf> {
        let browse = &self.start.browse;
        let starred = self.start.starred;
        let middle = line.center().y;
        let up = browse.parent().filter(|_| !starred);
        let over = self.over.clone();
        let mut drop_on = None;
        let mut takes = |ui: &Ui, place: Rect, dir: &Path| {
            if over.as_ref().is_some_and(|over| over.into(ui, place, dir)) {
                welcome(ui, place);
                drop_on = Some(dir.to_path_buf());
            }
        };
        // the arrow in it stands where the pictures begin
        let button = Rect::from_min_size(line.min - vec2(8.0, 0.0), vec2(PATH, PATH));
        let does = if starred { "Back" } else { "Up" };
        let pressed = ui.add_enabled_ui(starred || up.is_some(), |ui| theme::tip(theme::icon_button(ui, button, Id::unique("folder-up"), does, icons::up), does, "Backspace").clicked()).inner;
        up.iter().for_each(|up| takes(ui, button, up));
        let mut to = up.filter(|_| pressed);

        let mut right = line.right();
        let (dirs, clips) = (browse.shown.dirs.len(), browse.shown.clips.len());
        let has = [some(dirs, "Folder"), some(clips, "Clip")];
        let has = has[usize::from(dirs == 0)..].join(" · ");
        let picked = self.picked.len();
        let (has, color) = if picked > 0 { (format!("{picked} Selected"), T1) } else { (has, T2) };
        let wide = theme::figures_width(ui.painter(), &has, &theme::text(12.0));
        if !browse.shown.is_empty() && line.width() > wide + 180.0 {
            theme::figures(ui.painter(), pos2(right - wide, middle), &has, &theme::text(12.0), color);
            right -= wide + 16.0;
        }

        // the last ones, as many as there is room for
        let trail = if starred { vec![(PathBuf::new(), "Favourites".to_owned())] } else { browse.trail() };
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
                takes(ui, place, dir);
            }
            x = place.right() + BETWEEN;
        }
        self.drop_on = drop_on.or(self.drop_on.take());
        if starred && pressed {
            self.go_up();
        }
        to
    }

    /// What the clips are sorted by and a search, up to the right end of the line or from its left. Their left edge.
    fn page_tools(&mut self, ui: &mut Ui, line: Rect, from_left: bool) -> f32 {
        const BETWEEN: f32 = 4.0;
        let sort = self.settings.sort.name();
        let sort_wide = theme::drop_down_width(ui, sort);
        let search = if self.start.browse.searching { SEARCH.min(line.width() - 2.0 * (PATH + BETWEEN) - sort_wide) } else { PATH };
        // without the newest clips there is no switch that leads back
        let close = !self.settings.recent;
        let all = sort_wide + BETWEEN + search + if close { 2.0 * (BETWEEN + PATH) } else { 0.0 };
        let left = if from_left { line.left() - 8.0 } else { line.right() - all };
        let mut x = left;
        let mut next = |wide: f32| {
            let place = Rect::from_min_size(pos2(x, line.top()), vec2(wide, PATH));
            x = place.right() + BETWEEN;
            place
        };
        // the favourites have their switch beside that one
        if close {
            self.star_filter(ui, next(PATH));
        }
        let (sorted, searched) = (next(sort_wide), next(search));
        let button = theme::drop_down(ui, sorted, Id::unique("sort"), "Sort By", sort);
        self.sort_menu(&button);
        if self.start.browse.searching {
            self.search_field(ui, searched);
        } else if theme::tip(theme::icon_button(ui, searched, Id::unique("search"), "Search", icons::search), "Search", "Ctrl+F").clicked() {
            self.search();
        }
        if close && theme::tip(theme::icon_button(ui, next(PATH), Id::unique("directory-close"), "Close Directory", icons::close), "Close Directory", "").clicked() {
            self.settings.browsing = false;
            self.picked.clear();
        }
        left
    }

    fn sort_menu(&mut self, button: &Response) {
        let frame = theme::pane(self.glass(), theme::Pane::Raised).inner_margin(theme::MENU_MARGIN);
        Popup::menu(button).gap(4.0).frame(frame).width(theme::MENU_WIDTH).show(|ui| {
            ui.set_width(theme::MENU_WIDTH);
            ui.spacing_mut().item_spacing.y = 0.0;
            for (sort, name) in Sort::ALL {
                if theme::menu_item(ui, name, "", self.settings.sort == sort, true).clicked() {
                    self.settings.sort = sort;
                }
            }
            theme::menu_rule(ui);
            if theme::menu_item(ui, "Reverse Order", "", self.settings.sort_back, true).clicked() {
                self.settings.sort_back = !self.settings.sort_back;
            }
        });
    }

    /// Ctrl+F, or the button.
    pub(super) fn search(&mut self) {
        (self.start.browse.searching, self.start.browse.fresh) = (true, true);
    }

    fn search_field(&mut self, ui: &mut Ui, place: Rect) {
        let id = Id::unique("search-field");
        let browse = &mut self.start.browse;
        let before = browse.typed.clone();
        let edit = TextEdit::singleline(&mut browse.typed).id(id).char_limit(120).hint_text("Search");
        let inner = place.expand2(vec2(0.0, 2.0));
        let field = ui.scope_builder(UiBuilder::new().max_rect(inner), |ui| theme::field(ui, edit, Some(inner.width()))).inner;
        if std::mem::take(&mut browse.fresh) {
            field.request_focus();
        }
        // the arrow keys pass it by: whoever goes about with W and S would start to type
        let by_arrow = |via| matches!(via, FocusDirection::Up | FocusDirection::Down | FocusDirection::Left | FocusDirection::Right);
        if field.gained_focus() && ui.memory(|m| m.focused_via()).is_some_and(by_arrow) {
            field.surrender_focus();
            self.start.go = true;
        }
        let pressed = |key| ui.input(|i| i.key_pressed(key));
        if field.lost_focus() && pressed(Key::Escape) {
            browse.end_search();
        } else if (field.lost_focus() && pressed(Key::Enter)) || (field.has_focus() && pressed(Key::ArrowDown)) {
            // on to what was found
            field.surrender_focus();
            (self.start.cursor, self.start.go) = (None, true);
            ui.ctx().request_repaint();
        }
        if browse.typed != before {
            self.picked.clear();
        }
    }

    /// Backspace, the mouse's button for going back, and Ctrl+F.
    pub(super) fn directory_keys(&mut self, ctx: &Context) {
        if !self.settings.browsing {
            return;
        }
        let back = ctx.input(|i| i.pointer.button_pressed(eframe::egui::PointerButton::Extra1));
        if (back || fresh(ctx, Key::Backspace)) && (self.start.browse.end_search() || self.go_up()) {
            ctx.request_repaint();
        }
        if fresh_with(ctx, Modifiers::CTRL, Key::F) {
            self.search();
        }
    }

    /// Whether there was a search to end.
    pub(super) fn end_search(&mut self) -> bool {
        self.start.browse.end_search()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop::native_path;

    #[test]
    fn the_way_back_leads_to_what_was_selected_and_beyond() {
        const TOP: &str = if cfg!(windows) { "D:" } else { "/" };
        let mut browse = Browse::default();
        browse.select(native_path("D:\\Clips"));
        browse.go(native_path("D:\\Clips\\Apex\\Old"));
        let names = |browse: &Browse| browse.trail().into_iter().map(|(_, name)| name).collect::<Vec<_>>();
        assert_eq!(names(&browse), ["Clips", "Apex", "Old"]);
        browse.go(browse.parent().unwrap());
        assert_eq!(names(&browse), ["Clips", "Apex"]);
        browse.go(native_path("D:\\Clips"));
        browse.go(browse.parent().unwrap());
        assert_eq!((names(&browse), browse.parent()), (vec![TOP.to_owned()], None));
        // and from there down again
        browse.go(native_path("D:\\Clips"));
        assert_eq!(names(&browse), [TOP, "Clips"]);
    }

    fn entry(path: &str, minutes: u64, size: u64) -> Entry {
        Entry { path: native_path(path), made: SystemTime::now() - MINUTE * minutes as u32, size: size * 1_048_576 }
    }

    fn names(browse: &Browse) -> Vec<String> {
        let dirs = browse.shown.dirs.iter().map(|dir| dir_name(&dir.path));
        dirs.chain(browse.shown.clips.iter().map(|e| folder::name(&e.path))).collect()
    }

    #[test]
    fn a_page_shows_what_is_asked_for_and_no_more() {
        let mut browse = Browse::default();
        browse.select(native_path("D:\\Clips"));
        browse.listing.folders = vec![native_path("D:\\Clips\\Apex"), native_path("D:\\Clips\\Old")];
        browse.listing.clips = vec![entry("D:\\Clips\\Ace.mp4", 1, 5), entry("D:\\Clips\\Clutch.mp4", 2, 9), entry("D:\\Clips\\Bug.mp4", 3, 7)];
        let (mut settings, mut library) = (Settings::default(), Library::default());
        library.hide(&native_path("D:\\Clips\\Old"), true);
        library.star(&native_path("D:\\Clips\\Bug.mp4"), true);
        assert!(browse.arrange(&settings, &library, false, Vec::new()));
        assert_eq!(names(&browse), ["Apex", "Ace", "Clutch", "Bug"]);
        assert!(!browse.arrange(&settings, &library, false, Vec::new()), "nothing has changed");
        settings.show_hidden = true;
        browse.arrange(&settings, &library, false, vec![native_path("D:\\Clips\\Clutch.mp4")]);
        assert_eq!((names(&browse), browse.shown.dirs[1].hidden), (["Apex", "Old", "Ace", "Bug"].map(String::from).to_vec(), true));
        (settings.show_hidden, settings.sort) = (false, Sort::Size);
        browse.arrange(&settings, &library, false, Vec::new());
        assert_eq!(names(&browse), ["Apex", "Clutch", "Bug", "Ace"]);
        assert_eq!(browse.shown.lines[1], "7.0 MB · 3 Min Ago");
        // the favourites are from everywhere, and nothing is one any more that isn't in the library
        library.star(&native_path("E:\\Best\\Cup.mp4"), true);
        browse.favourites = Some(vec![entry("D:\\Clips\\Bug.mp4", 3, 7), entry("E:\\Best\\Cup.mp4", 8, 2), entry("E:\\Best\\Gone.mp4", 9, 2)]);
        browse.arrange(&settings, &library, true, Vec::new());
        assert_eq!((names(&browse), browse.shown.lines[1].as_str()), (["Bug", "Cup"].map(String::from).to_vec(), "2.0 MB · 8 Min Ago · Best"));
        // the search goes through the folders as well, once they have been looked through
        browse.typed = " c ".into();
        browse.arrange(&settings, &library, false, Vec::new());
        assert_eq!(names(&browse), ["Clutch", "Ace"]);
        browse.everything = Later::Here(vec![entry("D:\\Clips\\Ace.mp4", 1, 5), entry("D:\\Clips\\Apex\\Cache.mp4", 9, 1)]);
        browse.changed();
        browse.arrange(&settings, &library, false, Vec::new());
        assert_eq!((names(&browse), browse.shown.lines[1].as_str()), (["Ace", "Cache"].map(String::from).to_vec(), "1.0 MB · 9 Min Ago · Apex"));
    }

    #[test]
    fn a_folder_that_is_renamed_is_still_shown() {
        let mut browse = Browse::default();
        browse.select(native_path("D:\\Clips"));
        browse.go(native_path("D:\\Clips\\Apex\\Old"));
        browse.renamed(&native_path("D:\\Clips\\Apex"), &native_path("D:\\Clips\\Legends"));
        assert_eq!((browse.dir(), browse.root.as_path()), (native_path("D:\\Clips\\Legends\\Old").as_path(), native_path("D:\\Clips").as_path()));
    }
}
