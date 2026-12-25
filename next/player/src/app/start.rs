//! What there is before a clip is open: the last clips or a directory. Also what stands in for a clip that can't be
//! played.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use eframe::egui::epaint::RectShape;
use eframe::egui::{
    lerp, pos2, vec2, Align2, Color32, Context, FocusDirection, Id, Painter, Pos2, Rect, Response, Role, Sense, Stroke, StrokeKind, TextureHandle,
    TextureOptions, Ui, Vec2, WidgetInfo,
};

use super::browse::Browse;
use super::head::Count;
use super::jobs::sentence;
use super::picked::How;
use super::pull::is_pulled;
use super::shelf::{margin, some, Anchor, Chose, Far, Shown, Sizes, Zoom};
use super::skim::{Rolls, Skim};
use super::{Facts, Player};
use crate::clock::{clock, Day, Detail};
use crate::folder::{self, Entry, Paths};
use crate::later::Later;
use crate::folder_art::{Art, Bin};
use crate::library::{rebased, Hidden, Library};
use crate::peek::{For, Peek, Picture};
use crate::theme::{self, T1, T2};
use crate::told::Caption;
use crate::watched::Watched;
use crate::{chrome, icons, motion, shell};

/// The newest clips there are.
const MOST: usize = 40;
/// Pictures are kept until they take this many bytes. A large one is some 500 KB.
const PICTURES: usize = 80 << 20;
/// The small ones in folders, which are some 10 KB each, or 40 KB in the largest folders, and up to four times that on a
/// screen at 200 %. A large window has several hundred of them in view.
const COVERS: usize = 1024;
/// Seconds the pointer is at a clip before the name of its file is shown.
const STAY: f64 = 0.25;
/// Seconds until a clip that was still being written is tried again.
pub const AGAIN: f64 = 2.0;
/// Seconds into the clip its picture is from. Not the very start: that is often black.
pub const MOMENT: f64 = 3.0;

/// A clip's picture, since when it is there, and how long the clip is.
pub struct Thumbnail {
    pub texture: TextureHandle,
    pub landed: f64,
    /// when its clip was last in view
    pub seen: f64,
    pub duration: f64,
    /// how wide it was asked for, in pixels
    pub wide: u32,
}

#[derive(Default)]
pub struct Start {
    found: Later<Vec<(Entry, SystemTime)>>,
    /// the clips that were watched or made last, and when that was
    recent: Vec<(Entry, SystemTime)>,
    /// only the favourites, here and in a directory
    pub starred: bool,
    /// all of them, newest first, and as far as they were known before
    stars: Later<Vec<Entry>>,
    favourites: Option<Vec<Entry>>,
    /// one of the two, put together, and what it was put together from
    shown: Shown,
    made: Option<(bool, HashSet<PathBuf>, u64)>,
    pub browse: Browse,
    /// the clip or folder that the keyboard was at last, or that was open
    pub cursor: Option<PathBuf>,
    /// the keyboard goes there in the next frame
    pub go: bool,
    /// or from where it is to what is next to that
    pub way: Option<FocusDirection>,
    /// the page is to be moved on by keys
    pub far: Option<Far>,
    /// it goes to this one as soon as that is listed
    pub seek: Option<PathBuf>,
    /// one of them has the focus, or had it when a menu or a dialog opened
    pub near: bool,
    /// what the keyboard or else the pointer is at, and whether it is a folder
    pub aim: Option<(PathBuf, bool)>,
    pub skim: Option<Skim>,
    pub rolls: Rolls,
    /// since when nobody has pointed at a clip, nor has anything else gone on
    pub calm: Option<f64>,
    /// how far down the page is
    pub scrolled: f32,
    /// the size in which each page was last shown, how far down it was, and what egui knows it by
    pub pages: HashMap<Id, (Sizes, f32, Id)>,
    /// what stays in its place for as long as the size is being changed
    pub anchor: Option<Anchor>,
    pub pictures: HashMap<PathBuf, Thumbnail>,
    /// which pictures were last asked for, and how wide
    asked: (Vec<PathBuf>, u32),
    /// the clip that lights the page, and its picture. It stays until there is one of the next
    pub lamp: Option<(PathBuf, TextureHandle)>,
    /// what was in view last
    pub in_view: Vec<PathBuf>,
    /// what folders look like
    pub art: Option<Art>,
    pub bin_art: Option<Bin>,
    /// small pictures of the newest clips in folders and how wide each was asked for, and which were last, and how wide
    pub covers: HashMap<PathBuf, (TextureHandle, u32)>,
    asked_covers: (Vec<PathBuf>, u32),
    /// clips that no picture could be made of
    pub broken: HashSet<PathBuf>,
    /// those of them that were still being written, and when they are tried again
    pub unfinished: HashMap<PathBuf, f64>,
    /// what can be pressed in the title bar: the window isn't pulled by that. Without an id the arrow keys pass it by
    pub handles: Vec<(Rect, Option<Id>)>,
    /// what there was no room for in it: the last clips, the favourites and the order
    pub no_room: [bool; 3],
    /// the title bar can be pulled by already in this frame
    pub laid: bool,
}

/// Whether a picture that was asked for so wide can stand for one of a folder: much larger than it is seen it would look
/// ragged.
fn cover_fits(asked: u32, wide: u32) -> bool {
    (asked..=asked * 5 / 3 + 16).contains(&wide)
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
        self.asked_covers.0.clear();
        self.broken.clear();
        self.unfinished.clear();
        self.skim = None;
        self.rolls.let_go();
    }

    /// A clip is open now. What was last in view is there again at once when it is closed.
    pub fn rest(&mut self) {
        self.pictures.retain(|path, _| self.in_view.contains(path));
        self.rolls.rest(&self.in_view);
        (self.skim, self.calm) = (None, None);
        self.handles.clear();
    }

    pub fn forget(&mut self, path: &Path) {
        self.pictures.remove(path);
        self.covers.remove(path);
        // there is another picture under its name now
        self.relight(path, Path::new(""));
        self.rolls.forget(path);
        self.ask_again();
    }

    /// The clip that lights the page is called something else, or is another one. The light stays until there is one of that.
    fn relight(&mut self, old: &Path, new: &Path) {
        self.lamp.iter_mut().filter(|(lit, _)| lit == old).for_each(|(lit, _)| *lit = new.to_path_buf());
    }

    /// They are in the Recycle Bin, or not even there any more. What was found before that was known has to go without them.
    pub fn gone(&mut self, files: &Paths) {
        self.recent.retain(|(entry, _)| !files.has(&entry.path));
        self.pictures.retain(|path, _| !files.has(path));
        self.covers.retain(|path, _| !files.has(path));
        self.lamp.iter_mut().filter(|(lit, _)| files.has(lit)).for_each(|(lit, _)| *lit = PathBuf::new());
        self.rolls.gone(files);
        self.made = None;
        self.browse.gone(files);
    }

    pub fn renamed(&mut self, old: &Path, new: &Path) {
        // nobody goes on with a clip from the bin, nor is one a favourite
        let entries = self.recent.iter_mut().map(|(entry, _)| entry).chain(self.favourites.iter_mut().flatten()).filter(|_| !folder::in_bin(old));
        entries.for_each(|entry| rebased(&entry.path, old, new).into_iter().for_each(|there| entry.path = there));
        self.in_view.iter_mut().filter(|path| *path == old).for_each(|path| *path = new.to_path_buf());
        self.made = None;
        self.pictures.remove(old).into_iter().for_each(|picture| drop(self.pictures.insert(new.to_path_buf(), picture)));
        self.covers.remove(old).into_iter().for_each(|cover| drop(self.covers.insert(new.to_path_buf(), cover)));
        self.relight(old, new);
        self.rolls.forget(old);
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

    pub fn take(&mut self, ctx: &Context, picture: Picture) {
        if picture.is_none() {
            if picture.unfinished {
                self.unfinished.insert(picture.path.clone(), ctx.input(|i| i.time) + AGAIN);
            } else {
                self.unfinished.remove(&picture.path);
            }
            // or it would be tried again whenever the page moves
            self.broken.insert(picture.path);
            return;
        }
        self.broken.remove(&picture.path);
        self.unfinished.remove(&picture.path);
        match picture.what {
            For::Folders if self.asked_covers.0.contains(&picture.path) && cover_fits(self.asked_covers.1, picture.wide) => {
                self.covers.insert(picture.path, (ctx.load_texture("cover", picture.image, TextureOptions::LINEAR), picture.wide));
                return;
            }
            For::Pointer => {
                if let Some(skim) = self.skim.as_mut().filter(|skim| skim.path == picture.path && skim.at.is_some()) {
                    skim.take(ctx, picture);
                }
                return;
            }
            // the list beside a clip asks for smaller ones
            For::Clips if self.asked.0.contains(&picture.path) && picture.wide >= self.asked.1 => {}
            _ => return,
        }
        let texture = ctx.load_texture("start", picture.image, TextureOptions::LINEAR);
        let now = ctx.input(|i| i.time);
        // a sharper one takes the place of what is there already
        let landed = if self.pictures.contains_key(&picture.path) { f64::NEG_INFINITY } else { now };
        // the small one it began with may be from before the clip was written anew
        self.lamp.iter_mut().filter(|(lit, _)| *lit == picture.path).for_each(|(_, lit)| *lit = texture.clone());
        self.pictures.insert(picture.path, Thumbnail { texture, landed, seen: now, duration: picture.duration, wide: picture.wide });
        self.make_room();
    }

    /// When the pictures take more than they may, those go that were in view longest ago.
    fn make_room(&mut self) {
        let mut taken: usize = self.pictures.values().map(|picture| picture.texture.byte_size()).sum();
        if taken <= PICTURES {
            return;
        }
        let mut others: Vec<_> = self.pictures.iter().filter(|(path, _)| !self.asked.0.contains(path)).map(|(path, picture)| (picture.seen, path.clone())).collect();
        others.sort_by(|(a, _), (b, _)| a.total_cmp(b));
        for (_, path) in others {
            if taken <= PICTURES {
                break;
            }
            taken -= self.pictures.remove(&path).map_or(0, |picture| picture.texture.byte_size());
        }
    }

    /// Whether there is a clip to be seen.
    pub fn has_clips(&self) -> bool {
        !self.recent.is_empty() || self.browse.has_clips()
    }

    /// Have pictures made of the clips in view, sharp at this size, and so wide ones of the clips that stand for folders.
    pub fn want(&mut self, ctx: &Context, peek: &Peek, in_view: Vec<PathBuf>, (covers, card): (Vec<PathBuf>, f32), tile: Vec2) {
        let now = ctx.input(|i| i.time);
        let mut due = Vec::new();
        for (path, at) in self.unfinished.iter_mut().filter(|(path, at)| **at <= now && (in_view.contains(path) || covers.contains(path))) {
            *at = now + AGAIN;
            due.push(path.clone());
        }
        // pictures are made in steps of 16, and never wider than asked for
        let cover = ((card * ctx.pixels_per_point()).ceil() as u32).next_multiple_of(16);
        // not at every step of a slider that is held
        let held = self.asked_covers.1 > 0 && ctx.input(|i| i.pointer.any_down());
        let cover = if held { self.asked_covers.1 } else { cover };
        if cover != self.asked_covers.1 || covers != self.asked_covers.0 || covers.iter().any(|path| due.contains(path)) {
            if self.covers.len() > COVERS {
                self.covers.retain(|path, _| covers.contains(path));
            }
            // until there is another one it stays
            let fits = |(_, wide): &(TextureHandle, u32)| cover_fits(cover, *wide);
            let missing = covers.iter().filter(|path| !self.covers.get(*path).is_some_and(fits) && (!self.broken.contains(*path) || due.contains(path)));
            peek.row(For::Folders, missing.map(|path| (path.clone(), MOMENT, false)), [cover, 2 * cover]);
            self.asked_covers = (covers, cover);
        }
        let wide = (tile.x * ctx.pixels_per_point()).ceil() as u32;
        // a window that is being pulled wider shouldn't have them made again at every step, nor a slider that is held
        let settled = self.asked.1 == 0 || !ctx.input(|i| i.pointer.any_down());
        let grown = settled && wide > self.asked.1 + self.asked.1 / 4;
        // much smaller than they were made they would look ragged
        let shrunk = settled && wide < self.asked.1 * 3 / 5;
        if let Some(next) = self.unfinished.values().copied().filter(|at| *at > now).reduce(f64::min) {
            ctx.request_repaint_after(Duration::from_secs_f64(next - now + 0.001));
        }
        if in_view == self.asked.0 && !grown && !shrunk && due.is_empty() {
            // also when there was nothing to ask for: the last ones here may be on their way to the bin, and nobody may read them
            if self.in_view != in_view {
                self.in_view = in_view;
            }
            return;
        }
        in_view.iter().for_each(|path| self.pictures.get_mut(path).into_iter().for_each(|picture| picture.seen = now));
        if grown {
            // the others would come back into view as they are
            self.pictures.retain(|path, _| in_view.contains(path));
        }
        let wide = if grown || shrunk { wide } else { self.asked.1 };
        let fits = |picture: &Thumbnail| (wide..=wide * 5 / 3 + 1).contains(&picture.wide);
        let lacks = |path: &&PathBuf| !self.pictures.get(*path).is_some_and(fits) && (!self.broken.contains(*path) || due.contains(path));
        let missing: Vec<_> = in_view.iter().filter(lacks).map(|path| (path.clone(), MOMENT, false)).collect();
        // an upright one fills the place by its width as well
        peek.row(For::Clips, missing, [wide, wide * 2]);
        self.in_view.clone_from(&in_view);
        self.asked = (in_view, wide);
    }

    /// Returns whether the clips have changed.
    fn look(&mut self, ctx: &Context, dirs: Vec<PathBuf>, library: &Library, watched: &Watched) -> bool {
        if self.starred {
            let files = library.starred();
            self.stars.ask(ctx, move || folder::of(&files));
            if self.stars.poll() {
                self.favourites = self.stars.get().cloned();
                self.made = None;
                return true;
            }
        }
        let (hidden, last) = (library.hidden().clone(), watched.last(MOST));
        self.found.ask(ctx, move || recent(folder::newest_under(&dirs, MOST, &hidden), last, &hidden));
        let any = self.found.poll();
        if any {
            self.made = None;
            let mut new = self.found.get().cloned().unwrap_or_default();
            if self.scrolled > 0.5 {
                // whoever comes back from a clip further down finds it where it was, and not at the top
                for (entry, when) in &mut new {
                    self.recent.iter().filter(|(old, _)| old.path == entry.path).for_each(|(_, was)| *when = *was);
                }
                last_first(&mut new);
            }
            let old = std::mem::replace(&mut self.recent, new);
            // another file with the same name
            let another = |e: &Entry| self.recent.iter().any(|(new, _)| new.path == e.path && new != e);
            let others: Vec<PathBuf> = old.into_iter().filter(|(e, _)| another(e)).map(|(e, _)| e.path).collect();
            for path in &others {
                self.pictures.remove(path);
                self.covers.remove(path);
                self.relight(path, Path::new(""));
                self.rolls.forget(path);
                self.asked.0.clear();
                self.asked_covers.0.clear();
            }
        }
        any
    }

    /// Put the page of the last clips together, or that of the favourites, unless nothing about it has changed. `leaving`:
    /// these are on their way out.
    fn arrange(&mut self, library: &Library, leaving: HashSet<PathBuf>) {
        let now = SystemTime::now();
        // what was today is yesterday at some point
        let minute = now.duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs() / 60);
        let made = Some((self.starred, leaving, minute));
        if self.made == made {
            return;
        }
        let stays = |e: &Entry| !made.iter().any(|(_, leaving, _)| leaving.contains(&e.path));
        let (clips, when): (Vec<Entry>, Vec<SystemTime>) = if self.starred {
            self.favourites.iter().flatten().filter(|e| stays(e) && library.is_starred(&e.path)).map(|e| (e.clone(), e.made)).unzip()
        } else {
            self.recent.iter().filter(|(e, _)| stays(e)).cloned().unzip()
        };
        let mut shown = Shown::of(Vec::new(), clips, Some(when), now);
        shown.lead = !self.starred;
        // they are from everywhere
        for (entry, caption) in shown.clips.iter().zip(&mut shown.captions) {
            caption.add(&entry.path.parent().map(folder::dir_name).unwrap_or_default());
        }
        (self.shown, self.made) = (shown, made);
    }

    /// The favourites have changed, or what is hidden has.
    pub fn changed(&mut self) {
        (self.stars, self.made) = (Later::default(), None);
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
    last_first(&mut all);
    all.truncate(MOST);
    all
}

fn last_first(clips: &mut [(Entry, SystemTime)]) {
    clips.sort_by(|(a, x), (b, y)| y.cmp(x).then_with(|| a.path.cmp(&b.path)));
}

/// A clip on the page.
pub struct Tile<'a> {
    pub path: &'a Path,
    /// what it is called, which in the bin isn't what the file is
    pub known: &'a Path,
    pub zoom: Zoom,
    pub caption: &'a Caption,
    /// the day it is under, and today
    pub day: Option<(Day, Day)>,
    /// before how long it is, or in the place of that
    pub size: Option<&'a str>,
    pub picture: Option<&'a Thumbnail>,
    pub broken: bool,
    pub skim: Option<&'a Skim>,
    /// where it goes on, and how long it is
    pub watched: Option<(f64, f64)>,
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
    /// the pointer is on its picture, so far across
    pub over: Option<f32>,
}

impl Does {
    pub fn any(&self) -> bool {
        self.chosen.is_some() || self.menu.is_some() || self.starred || self.pulled || self.focused || self.hovered || self.takes
    }
}

impl Tile<'_> {
    pub fn show(&self, ui: &mut Ui, whole: Rect, size: Vec2, look: Look) -> Does {
        let place = Rect::from_min_size(whole.min, size);
        let response = ui.interact(whole, Id::unique(("tile", self.path)), Sense::click_and_drag());
        // its day as well
        let reached = reach(ui, &response, whole, look.first, if self.day.is_some() { self.zoom.day() + 8.0 } else { 16.0 });
        let name = folder::name(self.known);
        response.widget_info(|| {
            let day = self.day.map_or(String::new(), |(day, today)| format!("{}, ", day.told(today)));
            WidgetInfo::selected(Role::Button, true, look.picked, format!("{name}, {day}{}", self.caption.whole()))
        });

        // one that is selected lies on a ground of its own
        let picked = ui.ctx().animate_bool_with_time(response.id.with("picked"), look.picked, 0.12);
        let small = if motion::reduced(ui.ctx()) { f32::from(look.picked) } else { picked };
        let picture = place.shrink(8.0 * small);
        if picked > 0.0 {
            ui.painter().rect_filled(place, 8.0, theme::veil(18.0 * picked));
        }
        thumbnail(ui, picture, self.picture, self.broken, &response, look.lit);
        let p = ui.painter();
        let skim = self.skim.and_then(|skim| Some((skim.at?, skim.picture.as_ref())));
        if let Some(seen) = skim.and_then(|(_, picture)| picture) {
            picture_in(p, picture, 6.0, seen, 1.0);
        }
        if let Some((at, of)) = self.watched.filter(|(_, of)| *of > 0.0) {
            foot_line(p, picture, ((at / of) as f32).clamp(0.0, 1.0));
        }
        let duration = self.picture.map(|picture| picture.duration).filter(|d| *d > 0.0);
        if let Some(((at, _), whole)) = skim.zip(duration) {
            playhead(p, picture, at, f64::from(at) * whole);
        }
        if picked > 0.0 {
            let middle = picture.min + vec2(15.0, 15.0);
            p.circle_filled(middle, 10.0 * small, T1);
            icons::tick(p, middle + vec2(0.1, 0.1), theme::INK.gamma_multiply(picked), 1.8);
        }

        // up to the foot of the whole, and a little away from the picture
        let words = Rect::from_min_max(pos2(whole.left(), place.bottom() + 2.0 / 7.0 * self.zoom.words()), pos2(whole.right(), place.bottom() + self.zoom.words()));
        let size = self.zoom.text(14.0);
        let (font, bold) = (theme::text(size), theme::strong(size));
        let title = theme::wide(p, &self.caption.title, &bold);
        let long = duration.map(|whole| match self.watched {
            Some((at, _)) => format!("{} / {}", clock(at, Detail::Seconds), length(self.path, whole)),
            None => length(self.path, whole),
        });
        let right = match (self.size, long) {
            (Some(size), long) => {
                let both = long.map(|long| format!("{size} · {long}"));
                both.filter(|both| title + theme::figures_width(p, both, &font) + 12.0 + STAR <= words.width()).unwrap_or_else(|| size.to_owned())
            }
            (None, long) => long.unwrap_or_default(),
        };
        let wide = theme::figures_width(p, &right, &font);
        theme::figures(p, pos2(words.right() - wide, words.center().y), &right, &font, T2);
        let mut end = words.right() - if wide > 0.0 { wide + 12.0 } else { 0.0 };
        // nothing in the bin is a favourite
        let near = (response.contains_pointer() || response.has_focus()) && !folder::in_bin(self.path);
        // the star itself ends where the picture does, if there is nothing to the right of it
        let target = Rect::from_center_size(pos2(end - if wide > 0.0 { 5.0 } else { 8.0 }, words.center().y), Vec2::splat(STAR));
        let starred = star(ui, target, self.path, look.starred, near);
        if look.starred || near {
            end = target.left();
        }
        let p = ui.painter();
        let line = words.with_max_x(end);
        let taken = theme::name_text(p, line, &self.caption.title, bold, T1);
        let rest = line.with_min_x(line.left() + taken + 8.0);
        let more = self.caption.fitting(|more| theme::wide(p, more, &font) <= rest.width());
        p.text(rest.left_center(), Align2::LEFT_CENTER, more, font, T2);
        // what the file is really called, for whoever stays with it
        let more = name != self.caption.title || title > line.width();
        let asked = ui.ctx().animate_bool_with_time(response.id.with("name"), stays(ui, &response) && more, 0.12);
        if asked > 0.0 {
            let below = Rect::from_min_size(pos2(whole.left(), words.bottom()), vec2(whole.width(), 16.0));
            theme::name_text(p, below, &name, theme::text(12.0), T2.gamma_multiply(asked));
        }
        theme::focus_ring(ui, &response, place, 6.0);
        let over = ui.input(|i| i.pointer.hover_pos()).filter(|at| response.contains_pointer() && place.contains(*at)).map(|at| ((at.x - place.left()) / place.width()).clamp(0.0, 1.0));
        Does { over, ..done(ui, &response, place, starred, reached) }
    }
}

/// Whether the pointer has been on it for a moment, or the keyboard is.
pub fn stays(ui: &Ui, response: &Response) -> bool {
    let (now, on) = (ui.input(|i| i.time), response.contains_pointer());
    let since = ui.data_mut(|d| {
        let last = d.get_temp_mut_or(Id::unique("stays"), (Id::NULL, now));
        match (on, last.0 == response.id) {
            (true, false) => *last = (response.id, now),
            // gone: the next time it begins anew
            (false, true) => last.0 = Id::NULL,
            _ => {}
        }
        last.1
    });
    let long = on && now - since >= STAY;
    if on && !long {
        ui.ctx().request_repaint_after(Duration::from_secs_f64(STAY - (now - since) + 0.001));
    }
    long || response.has_focus()
}

/// Where in a clip the pointer is, as on the timeline, and when that is.
fn playhead(p: &Painter, picture: Rect, at: f32, time: f64) {
    let x = lerp(picture.left() + 2.0..=picture.right() - 2.0, at.clamp(0.0, 1.0)).round();
    let line = Rect::from_min_max(pos2(x - 1.0, picture.top()), pos2(x + 1.0, picture.bottom()));
    let inside = p.with_clip_rect(picture.intersect(p.clip_rect()));
    inside.rect_filled(line.expand2(vec2(1.0, 0.0)), 0.0, theme::shade(40.0));
    inside.rect_filled(line, 0.0, T1);
    let (time, font) = (clock(time, Detail::Seconds), theme::text(12.0));
    let half = theme::figures_width(p, &time, &font) / 2.0 + 5.0;
    let middle = x.clamp(picture.left() + half + 4.0, (picture.right() - half - 4.0).max(picture.left() + half + 4.0)).round();
    let plate = Rect::from_min_max(pos2(middle - half, picture.bottom() - 26.0), pos2(middle + half, picture.bottom() - 8.0));
    p.rect_filled(plate, 4.0, theme::shade(72.0));
    theme::figures(p, pos2(plate.left() + 5.0, plate.center().y), &time, &font, T1);
}

/// Along the foot of a picture, up to where its clip was left.
fn foot_line(p: &Painter, picture: Rect, far: f32) {
    const HIGH: f32 = 3.0;
    // within the picture's rounded corners
    let line = Rect::from_min_max(pos2(picture.left(), picture.bottom() - HIGH), picture.max);
    let inside = p.with_clip_rect(line.intersect(p.clip_rect()));
    inside.rect_filled(picture, 6.0, theme::shade(45.0));
    inside.rect_filled(picture, 6.0, theme::veil(24.0));
    let done = line.with_max_x(lerp(line.left()..=line.right(), far));
    p.with_clip_rect(done.intersect(p.clip_rect())).rect_filled(picture, 6.0, T1);
}

/// A picture that fills its place, with nothing of it stretched.
pub fn picture_in(p: &Painter, place: Rect, round: f32, texture: &TextureHandle, light: f32) {
    let colour = Color32::from_gray((255.0 * light) as u8);
    p.add(RectShape::filled(place, round, colour).with_texture(texture.id(), theme::crop(texture.resolution_vec2(), place.size())));
}

/// What came of a clip in this frame.
pub fn done(ui: &Ui, response: &Response, rect: Rect, starred: bool, reached: bool) -> Does {
    Does {
        // the second click on a folder comes down on what is in it
        chosen: response.clicked().then(|| How::of(ui)).filter(|how| *how != How::Open || !is_again(response)),
        menu: menu_asked(ui, response, rect),
        starred,
        pulled: is_pulled(ui, response),
        focused: response.has_focus(),
        hovered: response.contains_pointer(),
        reached,
        takes: false,
        over: None,
    }
}

/// One more click right after another one, on whatever was there.
pub fn is_again(response: &Response) -> bool {
    response.double_clicked() || response.triple_clicked()
}

pub const STAR: f32 = 28.0;

/// Beside the name of a favourite, and of any other clip while the pointer is on that. True when it is pressed.
pub fn star(ui: &mut Ui, place: Rect, path: &Path, on: bool, near: bool) -> bool {
    if !on && !near {
        return false;
    }
    // Tab and the arrow keys go past it: they have B
    let response = ui.interact(place, Id::unique(("star", path)), Sense::CLICK);
    response.widget_info(|| WidgetInfo::selected(Role::Button, true, on, "Favourite"));
    ui.painter().rect_filled(place, 6.0, theme::veiled(ui, &response, 0.0, 14.0, 22.0));
    icons::star(ui.painter(), place.center(), T1, on);
    theme::tip(response, "Favourite", "B").clicked()
}

/// Around a clip that is selected, with a tick in its corner.
pub fn picked_mark(ui: &Ui, picture: Rect) {
    let p = ui.painter();
    p.rect_filled(picture, 6.0, theme::veil(12.0));
    p.rect_stroke(picture, 6.0, Stroke::new(2.0, T1), StrokeKind::Inside);
    let middle = picture.min + vec2(12.0, 12.0);
    p.circle_filled(middle, 8.0, T1);
    icons::tick(p, middle + vec2(0.1, 0.1), theme::INK, 1.8);
}

/// Where the menu of something was asked for: with the right button, or with the keyboard's own key while it has the focus.
pub fn menu_asked(ui: &Ui, response: &Response, rect: Rect) -> Option<Pos2> {
    if response.secondary_clicked() {
        return response.interact_pointer_pos();
    }
    (response.has_focus() && super::menu::key(ui.ctx())).then(|| rect.left_bottom() + vec2(8.0, -8.0))
}

/// The arrow keys go from one to the next, also to what is out of view, and start with the `first`. `above`: so much over it
/// belongs to it. Whether they have just come here.
pub fn reach(ui: &Ui, response: &Response, rect: Rect, first: bool, above: f32) -> bool {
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
        ui.scroll_to_rect(Rect::from_min_max(rect.min - vec2(0.0, above), rect.max + vec2(0.0, 24.0)), None);
    }
    reached
}

/// A clip's picture, brighter at the edge under the pointer and while it is `lit`. `broken`: there won't be one.
pub fn thumbnail(ui: &Ui, rect: Rect, picture: Option<&Thumbnail>, broken: bool, response: &Response, lit: bool) {
    let p = ui.painter();
    let shown = picture.map_or(0.0, |picture| (((ui.input(|i| i.time) - picture.landed) / 0.15) as f32).clamp(0.0, 1.0));
    if shown < 1.0 {
        p.rect_filled(rect, 6.0, theme::veil(6.0));
    }
    if broken && picture.is_none() {
        icons::clip(p, rect.center(), theme::T3);
    }
    if let Some(picture) = picture {
        if shown < 1.0 {
            ui.ctx().request_repaint();
        }
        let light = if response.is_pointer_button_down_on() { 0.8 } else { 1.0 };
        let colour = Color32::from_gray((255.0 * light) as u8).gamma_multiply(shown);
        p.add(RectShape::filled(rect, 6.0, colour).with_texture(picture.texture.id(), theme::crop(picture.texture.resolution_vec2(), rect.size())));
    }
    let over = ui.ctx().animate_bool_with_time(response.id.with("edge"), response.hovered() || lit, 0.08);
    p.rect_stroke(rect, 6.0, Stroke::new(1.0, theme::veil(lerp(10.0..=45.0, over))), StrokeKind::Inside);
}

/// How long a clip is. A GIF says that it is one: it lies beside the clip it was made of, with the same name and picture.
pub fn length(path: &Path, duration: f64) -> String {
    let is_gif = path.extension().is_some_and(|ending| ending.eq_ignore_ascii_case("gif"));
    clock(duration, Detail::Seconds) + if is_gif { " · GIF" } else { "" }
}

/// The same in the corner of its picture.
pub fn length_plate(p: &Painter, rect: Rect, path: &Path, duration: f64) {
    let (time, font) = (length(path, duration), theme::text(12.0));
    let wide = theme::figures_width(p, &time, &font) + 10.0;
    let plate = Rect::from_min_max(rect.max - vec2(wide + 3.0, 21.0), rect.max - vec2(3.0, 3.0));
    p.rect_filled(plate, 4.0, theme::shade(62.0));
    theme::figures(p, pos2(plate.left() + 5.0, plate.center().y), &time, &font, T1);
}

impl Player {
    /// Everything on the page except the window's own buttons.
    pub(super) fn start_screen(&mut self, ui: &mut Ui, f: &Facts) {
        let ctx = ui.ctx().clone();
        self.scene.room(ui.painter(), f.window, f.window.bottom(), f.window.bottom());
        if self.panel.is_none() {
            // under all that lies in it
            self.pull_by_strip(ui, f);
            self.start.laid = true;
        }
        (self.start.no_room, _) = ([false; 3], self.start.handles.clear());
        let room = f.window.with_min_y(f.window.top() + chrome::TITLE);
        if let Some(why) = self.error.clone() {
            return self.failure(ui, room, &why);
        }
        if self.transport.is_opening() {
            return;
        }
        let start = std::mem::take(&mut self.start.go);
        self.start.aim = None;
        let chosen = if self.settings.browsing { self.directory_page(ui, f, start) } else { self.recent_page(ui, f, start) };
        // what no page has taken isn't for the next one
        (self.start.way, self.start.far) = (None, None);
        if let Some(path) = chosen {
            self.open(&ctx, &path);
        }
    }

    /// The mark, what there is to do, and the buttons for it, on a screen that is dark so far.
    fn bare_page(&mut self, ui: &mut Ui, f: &Facts) {
        let (window, middle) = (f.window, f.window.center());
        let wide = 640f32.min(window.width() - 2.0 * margin(window.width())).min((window.height() - 2.0 * chrome::TITLE - 32.0) * 16.0 / 9.0).floor();
        let screen = Rect::from_center_size(middle.round(), vec2(wide, (wide * 9.0 / 16.0).round()));
        let p = ui.painter();
        // in a small window there is no room for one around the buttons
        if wide > 340.0 {
            p.rect_filled(screen, 10.0, theme::veil(2.8));
            p.rect_stroke(screen, 10.0, Stroke::new(1.0, theme::veil(12.0)), StrokeKind::Inside);
        }
        let top = middle.y - 72.0;
        icons::mark(p, pos2(middle.x - 22.0, top + 22.0), 44.0, 1.0);
        p.text(pos2(middle.x, top + 78.0), Align2::CENTER_CENTER, "Drop A Video", theme::strong(20.0), T1);
        self.open_buttons_at(ui, pos2(middle.x, top + 128.0));
    }

    /// The last clips, or the favourites. The clip that was clicked.
    fn recent_page(&mut self, ui: &mut Ui, f: &Facts, go: bool) -> Option<PathBuf> {
        if self.settings.recent {
            let dirs = self.clip_folders();
            if self.start.look(ui.ctx(), dirs, &self.library, &self.watched) {
                self.picked.keep(self.start.listed(false).iter().map(|e| e.path.as_path()));
            }
            self.start.arrange(&self.library, self.folder.leaving());
        }
        let starred = self.start.starred;
        if !self.settings.recent || (!starred && self.start.shown.is_empty()) {
            self.bare_page(ui, f);
            return None;
        }
        let shown = std::mem::take(&mut self.start.shown);
        let mut count = self.counted(&shown, if starred { "Favourite" } else { "Clip" });
        if !starred && !count.picked {
            // the last few of all there are: how many says nothing
            count.says.clear();
        }
        self.head(ui, f, &count);
        let chose = if shown.is_empty() {
            if self.start.favourites.is_some() {
                self.says(ui, f.window, "No Favourites");
            }
            None
        } else {
            self.shelf(ui, f, if starred { "favourites" } else { "recent" }, &shown, go)
        };
        if self.start.shown.is_empty() {
            self.start.shown = shown;
        }
        match chose {
            Some(Chose::Clip(path)) => Some(path),
            _ => None,
        }
    }

    /// How many clips there are, or are selected, and then how large those are together.
    pub(super) fn counted(&self, shown: &Shown, one: &str) -> Count {
        let picked = self.picked.len();
        if picked == 0 {
            let says = match shown.clips.len() {
                0 => String::new(),
                n if one == "Match" => if n == 1 { "1 Match".into() } else { format!("{n} Matches") },
                n => some(n, one),
            };
            return Count { says, picked: false };
        }
        let size: u64 = shown.clips.iter().filter(|e| self.picked.has(&e.path)).map(|e| e.size).sum();
        Count { says: format!("{picked} Selected · {}", recoder::human_size(size)), picked: true }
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

    fn failure(&mut self, ui: &mut Ui, room: Rect, why: &str) {
        let p = ui.painter();
        let middle = room.center().x;
        let reason = p.layout(sentence(why), theme::text(12.0), theme::ERROR, room.width() - 64.0);
        let top = room.center().y - (20.0 + 6.0 + reason.size().y + 20.0 + 32.0) / 2.0 - 12.0;
        p.text(pos2(middle, top + 10.0), Align2::CENTER_CENTER, "Can't Play This File", theme::strong(20.0), T1);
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
        let [first, second] = [("Open", "O"), ("Next", "Page Down")].map(|(string, key)| theme::button_with_key_width(ui, string, key)[0]);
        let left = (middle - (first + 8.0 + second) / 2.0).round();
        if theme::button_with_key(ui, left, line, true, "Open", "O").clicked() {
            self.pick_file(&ctx);
        }
        if theme::button_with_key(ui, left + first + 8.0, line, true, "Next", "Page Down").clicked() {
            self.open(&ctx, &next);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn what_has_left_the_page_is_not_read_any_more() {
        let ctx = Context::default();
        let (mut start, peek) = (Start::default(), Peek::new(&ctx));
        let nothing = |start: &mut Start| start.want(&ctx, &peek, Vec::new(), (Vec::new(), 64.0), vec2(320.0, 180.0));
        nothing(&mut start);
        // a clip was in view, and is being recycled
        start.in_view = vec!["a.mp4".into()];
        start.ask_again();
        nothing(&mut start);
        assert!(start.in_view.is_empty());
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
        let told: Vec<String> = found.iter().map(|(e, when)| format!("{} {}", folder::name(&e.path), now.duration_since(*when).unwrap().as_secs() / 60)).collect();
        assert_eq!(told, ["c 1", "a 5", "b 40", "elsewhere 45"]);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
