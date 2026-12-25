//! A directory on the start screen: its folders, which can be gone into, and its clips.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, TryRecvError};
use std::time::{Duration, Instant, SystemTime};

use eframe::egui::{Context, Key, Modifiers, Ui};
use recoder::Tools;

use super::files::SOON;
use super::shelf::{Chose, Dir, Shown};
use super::{Facts, Player};
use crate::clock::Day;
use crate::desktop::Closed;
use crate::folder::{self, dir_name, in_bin, Entry, Inside, Listing, Paths, Sort};
use crate::input::{fresh, fresh_with};
use crate::later::Later;
use crate::library::{rebased, Library};
use crate::settings::Settings;
use crate::shell::{self, Trashed};
use crate::told::{self, Caption};

/// What was today is yesterday at some point.
const MINUTE: Duration = Duration::from_secs(60);

/// What a page was put together from.
#[derive(Clone, Debug, Default, PartialEq)]
struct Made {
    sort: Sort,
    back: bool,
    starred: bool,
    bin: bool,
    show_hidden: bool,
    typed: String,
    leaving: HashSet<PathBuf>,
}

/// Which directory is shown, and what is in it.
#[derive(Default)]
pub struct Browse {
    /// the one that was selected, which has the bin in it, wherever one has gone from there
    home: PathBuf,
    /// that, or one further up: where the way to the one that is shown begins
    root: PathBuf,
    /// the one that is shown: that, or a folder somewhere in it
    dir: PathBuf,
    found: Later<Result<Listing, &'static str>>,
    since: Option<Instant>,
    listing: Listing,
    /// it could be read
    listed: bool,
    problem: Option<&'static str>,
    looked_into: Later<HashMap<PathBuf, Inside>>,
    inside: HashMap<PathBuf, Inside>,
    /// the field for a search is there, and has yet to get the keyboard
    searching: bool,
    pub fresh: bool,
    pub typed: String,
    /// every clip in this directory and in the folders in it
    everything: Later<Vec<Entry>>,
    /// the same as far as it was known before
    all: Option<Vec<Entry>>,
    /// how long clips are, as far as it is known, and those it is being found out about
    lengths: HashMap<PathBuf, f64>,
    measuring: Option<Receiver<(PathBuf, Option<f64>)>>,
    measured: HashSet<PathBuf>,
    /// all favourites, from wherever they are, and as far as they were known before
    stars: Later<Vec<Entry>>,
    favourites: Option<Vec<Entry>>,
    /// the page of the bin is shown, which leads back to the directory, and since when
    bin: bool,
    entered: Option<Instant>,
    /// the clips in it, the one that was deleted last first, and as far as they were known before
    dug: Later<Result<Vec<Trashed>, Closed>>,
    binned: Option<Vec<Trashed>>,
    /// the system doesn't let the player see them
    closed: bool,
    pub shown: Shown,
    made: Option<Made>,
    /// when the ages in it were worked out
    aged: Option<SystemTime>,
}

impl Browse {
    pub fn select(&mut self, dir: PathBuf) {
        self.root.clone_from(&dir);
        self.home.clone_from(&dir);
        self.go(dir);
    }

    fn go(&mut self, dir: PathBuf) {
        if !dir.starts_with(&self.root) {
            self.root.clone_from(&dir);
        }
        let (home, root, lengths) = (std::mem::take(&mut self.home), std::mem::take(&mut self.root), std::mem::take(&mut self.lengths));
        let (favourites, binned, closed) = (self.favourites.take(), self.binned.take(), self.closed);
        *self = Browse { home, root, dir, lengths, favourites, binned, closed, ..Browse::default() };
    }

    /// Look again: something may have come or gone.
    pub fn refresh(&mut self) {
        (self.found, self.everything, self.stars, self.dug) = (Later::default(), Later::default(), Later::default(), Later::default());
    }

    /// The page of the bin, in the place of the directory, or that again.
    fn turn_to_bin(&mut self, on: bool) {
        if self.bin != on {
            self.end_search();
            (self.bin, self.entered, self.made) = (on, on.then(Instant::now), None);
            self.refresh();
        }
    }

    /// Something else is shown now, and leads back to the directory.
    pub fn leave_bin(&mut self) {
        self.turn_to_bin(false);
    }

    pub fn is_bin(&self) -> bool {
        self.bin
    }

    /// The page of the bin is shown, and it has turned out that the system doesn't let the player see what is in it.
    fn is_shut_out(&self) -> bool {
        self.bin && self.closed
    }

    /// Whether the way to the bin is on this page.
    fn has_bin(&self) -> bool {
        self.listed && self.dir == self.home
    }

    /// The clips in it, as far as they are known.
    pub fn binned(&self) -> &[Trashed] {
        self.binned.as_deref().unwrap_or_default()
    }

    /// Put the page together again: what is known about its clips and folders has changed.
    pub fn changed(&mut self) {
        self.made = None;
        (self.looked_into, self.stars) = (Later::default(), Later::default());
    }

    pub fn is_set(&self) -> bool {
        !self.dir.as_os_str().is_empty()
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    #[cfg(feature = "robot")]
    pub fn name(&self) -> String {
        dir_name(if self.bin { folder::bin() } else { &self.dir })
    }

    pub fn has_clips(&self) -> bool {
        !self.listing.clips.is_empty()
    }

    pub fn is_searching(&self) -> bool {
        self.searching
    }

    pub fn parent(&self) -> Option<PathBuf> {
        if self.bin {
            return Some(self.dir.clone());
        }
        self.dir.parent().filter(|dir| !dir.as_os_str().is_empty()).map(Path::to_path_buf)
    }

    /// The folders from the selected one to the one that is shown.
    pub fn trail(&self) -> Vec<(PathBuf, String)> {
        let within = |dir: &&Path| dir.starts_with(&self.root);
        let named = |dir: &Path| (dir.to_path_buf(), dir_name(dir));
        let mut trail: Vec<_> = self.dir.ancestors().take_while(within).map(named).collect();
        trail.reverse();
        trail.extend(self.bin.then(|| named(folder::bin())));
        trail
    }

    /// They are in the Recycle Bin, or not even there any more.
    pub fn gone(&mut self, files: &Paths) {
        self.unbinned(files);
        self.listing.clips.retain(|entry| !files.has(&entry.path));
        self.all.iter_mut().for_each(|all| all.retain(|entry| !files.has(&entry.path)));
        // others can have their names later on
        self.lengths.retain(|path, _| !files.has(path));
        self.measured.retain(|path| !files.has(path));
    }

    /// They aren't in the bin any more.
    pub fn unbinned(&mut self, files: &Paths) {
        self.binned.iter_mut().for_each(|all| all.retain(|trashed| !files.has(trashed.data())));
        self.made = None;
    }

    /// A clip or a folder is called something else, or lies elsewhere.
    pub fn renamed(&mut self, old: &Path, new: &Path) {
        if in_bin(old) {
            // of all lists only that of the bin had it, see `unbinned`
            return self.refresh();
        }
        if new.parent() != Some(&self.dir) {
            self.listing.clips.retain(|entry| entry.path != old);
        }
        // moved to where the search doesn't look
        let inside = new.starts_with(&self.dir);
        self.all.iter_mut().for_each(|all| all.retain(|entry| inside || entry.path != old));
        let entries = self.listing.clips.iter_mut().chain(self.all.iter_mut().flatten()).chain(self.favourites.iter_mut().flatten());
        entries.for_each(|entry| rebased(&entry.path, old, new).into_iter().for_each(|there| entry.path = there));
        self.made = None;
        for dir in [&mut self.home, &mut self.root, &mut self.dir] {
            if let Some(there) = rebased(dir, old, new) {
                *dir = there;
            }
        }
        self.measured.remove(old);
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
            (self.listing, self.listed, self.problem, self.since, self.aged) = (listing, problem.is_none(), problem, None, None);
            self.changed();
        }
        if self.found.get().is_some() && !self.listing.folders.is_empty() {
            let (folders, hidden) = (self.listing.folders.clone(), hidden.clone());
            // told a moment later than what is there: each has to be opened for it
            self.looked_into.ask(ctx, move || folders.into_iter().map(|dir| (dir.clone(), folder::inside(&dir, &hidden))).collect());
            if self.looked_into.poll() {
                self.inside = self.looked_into.get().cloned().unwrap_or_default();
                self.made = None;
            }
        }
        if !starred && (self.bin || self.has_bin()) {
            self.dug.ask(ctx, shell::list);
            if self.dug.poll() {
                match self.dug.get() {
                    Some(Ok(all)) => (self.binned, self.closed) = (Some(all.clone()), false),
                    _ => (self.binned, self.closed) = (None, true),
                }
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
                self.all = self.everything.get().cloned();
                self.made = None;
            }
        }
        changed
    }

    /// The page as it is to be seen, if that isn't how it was put together last. Whether it has been.
    fn arrange(&mut self, settings: &Settings, library: &Library, starred: bool, leaving: HashSet<PathBuf>) -> bool {
        let typed = self.typed.trim().to_owned();
        let made = Made { sort: settings.sort, back: settings.sort_back, starred, bin: self.bin, show_hidden: settings.show_hidden, typed, leaving };
        let now = SystemTime::now();
        let aged = self.aged.is_none_or(|then| now.duration_since(then).is_ok_and(|past| past >= MINUTE));
        if !aged && self.made.as_ref() == Some(&made) {
            return false;
        }
        let binned: Vec<&Trashed> = self.binned().iter().filter(|trashed| !made.leaving.contains(trashed.data())).collect();
        if made.bin {
            self.shown = deleted(&binned, now);
            (self.made, self.aged) = (Some(made), Some(now));
            return true;
        }
        let searching = !made.typed.is_empty();
        let seen = |dir: &&PathBuf| (made.show_hidden || !library.hidden().is(dir)) && !starred && (!searching || folder::matches(dir, &made.typed));
        let dirs = self.listing.folders.iter().filter(seen);
        let dirs = dirs.map(|dir| Dir { path: dir.clone(), inside: self.inside.get(dir).cloned(), hidden: library.hidden().is(dir) });
        // before all others, and like one of them
        let inside = self.binned.is_some().then(|| Inside { clips: binned.len(), ..Inside::default() });
        let bin = (self.has_bin() && !starred && !searching).then(|| Dir { path: folder::bin().to_path_buf(), inside, hidden: false });
        let dirs = bin.into_iter().chain(dirs).collect();
        let from = if starred {
            self.favourites.as_deref().unwrap_or_default()
        } else {
            // until everything has been found, what is right here
            self.all.as_ref().filter(|_| searching).unwrap_or(&self.listing.clips)
        };
        let today = Day::of(now);
        let wanted = |e: &&Entry| !made.leaving.contains(&e.path) && (!starred || library.is_starred(&e.path)) && (!searching || told::finds(&e.path, e.made, today, &made.typed));
        let mut clips: Vec<Entry> = from.iter().filter(wanted).cloned().collect();
        folder::sort(&mut clips, made.sort, made.back, &self.lengths);
        let days = (made.sort == Sort::Date).then(|| clips.iter().map(|e| e.made).collect());
        self.shown = Shown::of(dirs, clips, days, now);
        if made.sort == Sort::Size {
            self.shown.sizes = self.shown.clips.iter().map(|e| recoder::human_size(e.size)).collect();
        }
        if made.sort == Sort::Name {
            // whoever goes by the names has to see them
            for (entry, caption) in self.shown.clips.iter().zip(&mut self.shown.captions) {
                *caption = told::by_name(&entry.path, entry.made, today);
            }
        }
        // the light changes neither with every letter that is typed nor to a clip that is on its way to the bin
        if searching || self.shown.newest.as_ref().is_some_and(|clip| made.leaving.contains(clip)) {
            self.shown.newest = None;
        }
        self.shown.lead = made.sort == Sort::Date && !made.back && !searching && !starred;
        for (entry, caption) in self.shown.clips.iter().zip(&mut self.shown.captions) {
            // found in another folder
            if let Some(dir) = entry.path.parent().filter(|dir| *dir != self.dir) {
                caption.add(&dir_name(dir));
            }
        }
        (self.made, self.aged) = (Some(made), Some(now));
        true
    }

    /// Find out how long the clips are that are shown. mp4 says so at once, anything else takes ffprobe a moment.
    fn measure(&mut self, ctx: &Context, tools: Option<&Tools>) {
        if let Some(rx) = &self.measuring {
            let mut any = false;
            let ended = loop {
                match rx.try_recv() {
                    Ok((path, length)) => {
                        any |= length.is_some();
                        self.lengths.extend(length.map(|length| (path, length)));
                    }
                    Err(why) => break why == TryRecvError::Disconnected,
                }
            };
            if any {
                self.made = None;
            }
            // whatever has come since is for the next round
            if !ended {
                return;
            }
        }
        self.measuring = None;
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
        if let Some(why) = self.problem.filter(|_| !starred && !self.bin) {
            return Some(why);
        }
        if !self.shown.is_empty() {
            return None;
        }
        if starred {
            let none = if made.is_some_and(|made| made.typed.is_empty()) { "No Favourites" } else { "No Matches" };
            return self.favourites.is_some().then_some(none);
        }
        if made.is_some_and(|made| !made.typed.is_empty()) {
            return self.all.is_some().then_some("No Matches");
        }
        let since = if self.bin { self.entered.filter(|_| self.binned.is_none()) } else { self.since };
        match since.map(|since| since.elapsed()) {
            None => Some(if self.bin { "No Deleted Clips" } else { "No Clips" }),
            Some(waited) if waited < SOON => {
                ctx.request_repaint_after(SOON - waited + Duration::from_millis(1));
                None
            }
            // the answer wakes the window by itself, and a disk that sleeps takes seconds
            Some(_) => Some("Loading"),
        }
    }

    /// The page of the bin has no field to type in, and a search nobody sees would be in the way of Backspace.
    fn search(&mut self) {
        (self.searching, self.fresh) = (!self.bin, !self.bin);
    }

    /// Whether there was a search to end.
    pub fn end_search(&mut self) -> bool {
        self.typed.clear();
        (self.everything, self.all) = (Later::default(), None);
        std::mem::take(&mut self.searching)
    }
}

/// The page of the bin. Each has its name from before, the folder it was in, and the day on which it was deleted.
fn deleted(binned: &[&Trashed], now: SystemTime) -> Shown {
    let clips = binned.iter().map(|trashed| Entry { path: trashed.data().to_path_buf(), made: trashed.made, size: trashed.size }).collect();
    let mut shown = Shown::of(Vec::new(), clips, Some(binned.iter().map(|trashed| trashed.when).collect()), now);
    for ((trashed, day), caption) in binned.iter().zip(&shown.days).zip(&mut shown.captions) {
        let Caption { title, more } = told::told(&trashed.file).caption(trashed.made, Some(*day), Day::of(now));
        // that is where Restore puts it, so it is the last to go where there is no room. On a Mac nobody may know it
        *caption = Caption { title, more: trashed.file.parent().filter(|dir| dir.is_absolute()).map(dir_name).unwrap_or_default() };
        caption.add(&more);
    }
    shown.known = binned.iter().map(|trashed| trashed.file.clone()).collect();
    // the light stays as it is
    shown.newest = None;
    shown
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
    pub(super) fn go_up(&mut self) -> bool {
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
        if in_bin(&dir) {
            return self.go_to_bin();
        }
        self.picked.clear();
        self.start.starred = false;
        // on the way up the keyboard is at the folder that was left
        let left = self.start.browse.dir().to_path_buf();
        self.start.cursor = left.ancestors().find(|at| at.parent() == Some(&dir)).map(Path::to_path_buf);
        if self.start.browse.is_bin() && dir == left {
            self.start.cursor = Some(folder::bin().to_path_buf());
            self.start.browse.leave_bin();
            // there is no moment without a page, in which the keyboard would let go of the one before
            self.start.go = self.start.near;
        } else {
            self.start.browse.go(dir);
        }
        self.start.ask_again();
    }

    fn go_to_bin(&mut self) {
        #[cfg(target_os = "macos")]
        if self.start.browse.closed {
            // a player under test keeps to its own window
            return if cfg!(feature = "robot") { self.tell("Opened") } else { shell::open_bin() };
        }
        self.picked.clear();
        self.start.cursor = None;
        self.start.browse.turn_to_bin(true);
        self.start.go = self.start.near;
        self.start.ask_again();
    }

    /// The clip that was clicked.
    pub(super) fn directory_page(&mut self, ui: &mut Ui, f: &Facts, go: bool) -> Option<PathBuf> {
        let ctx = ui.ctx().clone();
        if !self.start.browse.is_set() {
            self.start.browse.select(self.directory()?);
        }
        let unknown = self.start.browse.binned.is_none();
        for path in self.start.browse.poll(&ctx, &self.library, self.start.starred) {
            self.start.forget(&path);
        }
        if self.start.browse.is_shut_out() {
            self.go_to_folder(self.start.browse.dir().to_path_buf());
            // the click came before that was known
            if unknown && cfg!(target_os = "macos") {
                self.go_to_bin();
            }
        }
        let bin = self.start.browse.is_bin();
        if self.settings.sort == Sort::Length && !bin {
            self.start.browse.measure(&ctx, self.tools.get());
        }
        if self.start.browse.arrange(&self.settings, &self.library, self.start.starred, self.folder.leaving()) {
            self.picked.keep(self.start.browse.shown.clips.iter().map(|e| e.path.as_path()));
        }

        let shown = std::mem::take(&mut self.start.browse.shown);
        let one = if self.start.starred { "Favourite" } else if self.start.browse.typed.trim().is_empty() { "Clip" } else { "Match" };
        let mut count = self.counted(&shown, one);
        if bin && !count.picked && !shown.clips.is_empty() {
            // it takes up room until it is emptied
            count.says += &format!(" · {}", recoder::human_size(shown.clips.iter().map(|e| e.size).sum()));
        }
        let to = self.head(ui, f, &count);
        self.start.browse.shown = shown;
        if let Some(dir) = to {
            self.go_to_folder(dir);
            return None;
        }
        let (says, empty) = (self.start.browse.says(&ctx), self.start.browse.shown.is_empty());
        let only_bin = empty && !self.start.browse.shown.dirs.is_empty();
        if let Some(says) = says {
            let room = if only_bin { self.under_folders(f.window) } else { f.window };
            self.says(ui, room, says);
        }
        // not listed yet: an empty page would forget how far down it was
        if !only_bin && (empty || says.is_some()) {
            return None;
        }
        let shown = std::mem::take(&mut self.start.browse.shown);
        let salt = ("directory", self.start.starred, bin, self.start.browse.dir().to_path_buf());
        let chose = self.shelf(ui, f, salt, &shown, go);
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

    /// Ctrl+F, or the button.
    pub(super) fn search(&mut self) {
        self.start.browse.search();
    }

    /// Backspace, the mouse's button for going back, and Ctrl+F.
    pub(super) fn directory_keys(&mut self, ctx: &Context) {
        let browsing = self.settings.browsing;
        if !browsing && !self.start.starred {
            return;
        }
        let back = ctx.input(|i| i.pointer.button_pressed(eframe::egui::PointerButton::Extra1));
        if (back || fresh(ctx, Key::Backspace)) && ((browsing && self.start.browse.end_search()) || self.go_up()) {
            ctx.request_repaint();
        }
        if browsing && fresh_with(ctx, Modifiers::CTRL, Key::F) {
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
        assert!(browse.arrange(&settings, &library, false, HashSet::new()));
        assert_eq!(names(&browse), ["Apex", "Ace", "Clutch", "Bug"]);
        assert!(!browse.arrange(&settings, &library, false, HashSet::new()), "nothing has changed");
        settings.show_hidden = true;
        browse.arrange(&settings, &library, false, HashSet::from([native_path("D:\\Clips\\Clutch.mp4")]));
        assert_eq!((names(&browse), browse.shown.dirs[1].hidden), (["Apex", "Old", "Ace", "Bug"].map(String::from).to_vec(), true));
        (settings.show_hidden, settings.sort) = (false, Sort::Size);
        browse.arrange(&settings, &library, false, HashSet::new());
        assert_eq!(names(&browse), ["Apex", "Clutch", "Bug", "Ace"]);
        assert_eq!((browse.shown.sizes[1].as_str(), browse.shown.days.len()), ("7.0 MB", 0));
        // the favourites are from everywhere, and nothing is one any more that isn't in the library
        library.star(&native_path("E:\\Best\\Cup.mp4"), true);
        browse.favourites = Some(vec![entry("D:\\Clips\\Bug.mp4", 3, 7), entry("E:\\Best\\Cup.mp4", 8, 2), entry("E:\\Best\\Gone.mp4", 9, 2)]);
        browse.arrange(&settings, &library, true, HashSet::new());
        assert_eq!((names(&browse), browse.shown.sizes[1].as_str()), (["Bug", "Cup"].map(String::from).to_vec(), "2.0 MB"));
        assert!(browse.shown.captions[1].more.ends_with(" · Best") && !browse.shown.captions[0].more.contains("Clips"));
        // the search goes through the folders as well, once they have been looked through
        browse.typed = " c ".into();
        browse.arrange(&settings, &library, false, HashSet::new());
        assert_eq!(names(&browse), ["Clutch", "Ace"]);
        browse.all = Some(vec![entry("D:\\Clips\\Ace.mp4", 1, 5), entry("D:\\Clips\\Apex\\Cache.mp4", 9, 1)]);
        browse.changed();
        browse.arrange(&settings, &library, false, HashSet::new());
        assert_eq!(names(&browse), ["Ace", "Cache"]);
        assert!(browse.shown.captions[1].more.ends_with(" · Apex"));
        // what was found stays while it is looked for again, and what is renamed or gone is so at once
        browse.refresh();
        browse.renamed(&native_path("D:\\Clips\\Ace.mp4"), &native_path("D:\\Clips\\Ice.mp4"));
        browse.arrange(&settings, &library, false, HashSet::new());
        assert_eq!(names(&browse), ["Ice", "Cache"]);
        // also when the folder it is in is called something else
        browse.renamed(&native_path("D:\\Clips\\Apex"), &native_path("D:\\Clips\\Legends"));
        browse.arrange(&settings, &library, false, HashSet::new());
        assert_eq!(browse.shown.clips[1].path, native_path("D:\\Clips\\Legends\\Cache.mp4"));
        browse.gone(&Paths::of([native_path("D:\\Clips\\Legends\\Cache.mp4").as_path()]));
        browse.arrange(&settings, &library, false, HashSet::new());
        assert_eq!(names(&browse), ["Ice"]);
        // and what is moved out of the directory is no longer found in it
        browse.renamed(&native_path("D:\\Clips\\Ice.mp4"), &native_path("D:\\Ice.mp4"));
        browse.arrange(&settings, &library, false, HashSet::new());
        assert!(names(&browse).is_empty());
        assert!(browse.end_search() || browse.typed.is_empty());
        browse.renamed(&native_path("D:\\Clips\\Clutch.mp4"), &native_path("D:\\Clips\\Apex\\Clutch.mp4"));
        browse.arrange(&settings, &library, false, HashSet::new());
        assert!(!names(&browse).contains(&"Clutch".to_owned()) && !names(&browse).is_empty());
    }

    fn binned(file: &str, data: &str, hours: u32) -> Trashed {
        let mut trashed = Trashed::at(&native_path(file), &folder::bin().join(data));
        (trashed.when, trashed.made, trashed.size) = (SystemTime::now() - 60 * MINUTE * hours, SystemTime::now() - 60 * MINUTE * 24 * 9, 1_048_576);
        trashed
    }

    #[test]
    fn the_bin_is_in_the_directory_that_was_selected_and_nowhere_else() {
        let (settings, library) = (Settings::default(), Library::default());
        let mut browse = Browse::default();
        let seen = |browse: &mut Browse, starred| {
            // as if it had been read
            browse.listed = true;
            browse.changed();
            browse.arrange(&settings, &library, starred, HashSet::new());
            browse.shown.dirs.first().is_some_and(|dir| in_bin(&dir.path))
        };
        browse.select(native_path("D:\\Clips"));
        browse.arrange(&settings, &library, false, HashSet::new());
        assert!(browse.shown.dirs.is_empty(), "not before it is known what else there is");
        assert!(seen(&mut browse, false) && !seen(&mut browse, true));
        // with nothing but that, it is still said that there are no clips
        seen(&mut browse, false);
        assert_eq!((browse.shown.is_empty(), browse.says(&Context::default())), (true, Some("No Clips")));
        assert!(browse.shown.dirs[0].inside.is_none(), "nobody has looked into it");
        browse.binned = Some(vec![binned("D:\\Clips\\a.mp4", "1.mp4", 1), binned("D:\\Clips\\a.mp4", "2.mp4", 2)]);
        seen(&mut browse, false);
        assert_eq!(browse.shown.dirs[0].inside.as_ref().map(|inside| inside.clips), Some(2));
        browse.typed = "a".into();
        assert!(!seen(&mut browse, false));
        browse.end_search();
        for (dir, there) in [("D:\\Clips\\Apex", false), ("D:\\Clips", true), ("D:\\", false), ("D:\\Clips", true)] {
            browse.go(native_path(dir));
            assert_eq!(seen(&mut browse, false), there, "{dir}");
        }
        browse.renamed(&native_path("D:\\Clips"), &native_path("D:\\Best"));
        assert!(seen(&mut browse, false));
    }

    #[test]
    fn the_bin_shows_what_each_clip_was() {
        let (settings, library) = (Settings { sort: Sort::Name, ..Settings::default() }, Library::default());
        let mut browse = Browse::default();
        browse.select(native_path("D:\\Clips"));
        browse.listing.clips = vec![entry("D:\\Clips\\Here.mp4", 1, 5)];
        browse.listed = true;
        // two had the same name in the same folder
        browse.binned = Some(vec![binned("D:\\Clips\\Ace.mp4", "1.mp4", 1), binned("D:\\Clips\\Ace.mp4", "2.mp4", 2), binned("D:\\Clips\\Apex\\Bug.mp4", "3.mp4", 80)]);
        browse.turn_to_bin(true);
        let show = |browse: &mut Browse, leaving: &[&str]| {
            browse.arrange(&settings, &library, false, leaving.iter().map(|name| folder::bin().join(name)).collect());
            let titles = browse.shown.captions.iter().map(|caption| caption.title.clone()).collect::<Vec<_>>();
            (titles.join(" "), browse.shown.known.iter().map(|file| folder::name(file)).collect::<Vec<_>>().join(" "))
        };
        assert_eq!(show(&mut browse, &[]), ("Ace Ace Bug".into(), "Ace Ace Bug".into()), "by when they were deleted, whatever the others are sorted by");
        let shown = &browse.shown;
        assert!(shown.captions[0].more.starts_with("Clips · ") && shown.captions[2].more.starts_with("Apex · "));
        assert!(shown.clips[0].path != shown.clips[1].path && shown.clips.iter().all(|e| in_bin(&e.path)));
        assert_eq!((shown.days[0] != shown.days[2], shown.newest.as_ref(), shown.dirs.len()), (true, None, 0));
        assert_eq!(browse.trail().last().map(|(_, name)| name.as_str()), Some(shell::BIN));
        assert_eq!(browse.parent(), Some(native_path("D:\\Clips")));
        browse.search();
        assert!(!browse.end_search(), "there is nothing to search in");
        assert_eq!(show(&mut browse, &["1.mp4"]).1, "Ace Bug");
        // one is back in its place, and another one is gone for good
        let binned = |name: &str| Paths::of([folder::bin().join(name).as_path()]);
        browse.unbinned(&binned("1.mp4"));
        browse.renamed(&folder::bin().join("1.mp4"), &native_path("D:\\Clips\\Ace.mp4"));
        browse.gone(&binned("3.mp4"));
        assert_eq!((show(&mut browse, &[]).1, browse.says(&Context::default())), ("Ace".into(), None));
        browse.gone(&binned("2.mp4"));
        assert_eq!((show(&mut browse, &[]).1, browse.says(&Context::default())), (String::new(), Some("No Deleted Clips")));
        browse.leave_bin();
        browse.arrange(&settings, &library, false, HashSet::new());
        assert_eq!((names(&browse), browse.trail().len()), (vec![shell::BIN.to_owned(), "Here".into()], 1));
    }

    #[test]
    fn whoever_waits_for_the_bin_is_woken_by_the_answer_and_not_before() {
        let mut browse = Browse::default();
        browse.select(native_path("D:\\Clips"));
        browse.turn_to_bin(true);
        let says = |browse: &Browse| {
            let (ctx, woken) = (Context::default(), std::sync::Arc::new(std::sync::Mutex::new(Vec::new())));
            let wakes = woken.clone();
            ctx.set_request_repaint_callback(move |info| wakes.lock().unwrap().push(info.delay));
            let says = browse.says(&ctx);
            let woken = woken.lock().unwrap().clone();
            (says, woken)
        };
        // once, for the word
        let (said, woken) = says(&browse);
        assert!(said.is_none() && matches!(woken[..], [delay] if !delay.is_zero() && delay <= SOON + Duration::from_millis(1)), "{woken:?}");
        browse.entered = Instant::now().checked_sub(SOON);
        assert_eq!(says(&browse), (Some("Loading"), Vec::new()));
        // the same for a directory
        browse.leave_bin();
        browse.since = Instant::now().checked_sub(SOON);
        assert_eq!(says(&browse), (Some("Loading"), Vec::new()));
    }

    #[test]
    fn a_bin_that_may_not_be_looked_into_is_known_as_soon_as_the_system_says_so() {
        let (ctx, library) = (Context::default(), Library::default());
        let mut browse = Browse::default();
        browse.select(native_path("D:\\Clips"));
        browse.turn_to_bin(true);
        let (answer, dug) = channel();
        browse.dug = Later::Coming(dug);
        browse.poll(&ctx, &library, false);
        assert!(!browse.is_shut_out(), "nobody knows yet");
        answer.send(Err(Closed)).unwrap();
        browse.poll(&ctx, &library, false);
        assert!(browse.is_shut_out());
        browse.leave_bin();
        assert!(!browse.is_shut_out() && browse.closed, "and stays so for the next click");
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
