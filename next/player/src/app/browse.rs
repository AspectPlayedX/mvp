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
use crate::folder::{self, dir_name, Entry, Inside, Listing, Sort};
use crate::input::{fresh, fresh_with};
use crate::later::Later;
use crate::library::{rebased, Library};
use crate::settings::Settings;
use crate::{shell, told};

/// What was today is yesterday at some point.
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
        dir_name(&self.dir)
    }

    pub fn has_clips(&self) -> bool {
        !self.listing.clips.is_empty()
    }

    pub fn is_searching(&self) -> bool {
        self.searching
    }

    pub fn parent(&self) -> Option<PathBuf> {
        self.dir.parent().filter(|dir| !dir.as_os_str().is_empty()).map(Path::to_path_buf)
    }

    /// The folders from the selected one to the one that is shown.
    pub fn trail(&self) -> Vec<(PathBuf, String)> {
        let within = |dir: &&Path| dir.starts_with(&self.root);
        let named = |dir: &Path| (dir.to_path_buf(), dir_name(dir));
        let mut trail: Vec<_> = self.dir.ancestors().take_while(within).map(named).collect();
        trail.reverse();
        trail
    }

    /// It is in the Recycle Bin.
    pub fn gone(&mut self, path: &Path) {
        self.listing.clips.retain(|entry| entry.path != path);
        self.all.iter_mut().for_each(|all| all.retain(|entry| entry.path != path));
        // another one can have its name later on
        (self.lengths.remove(path), self.measured.remove(path));
        self.made = None;
    }

    /// A clip or a folder is called something else, or lies elsewhere.
    pub fn renamed(&mut self, old: &Path, new: &Path) {
        if new.parent() != Some(&self.dir) {
            self.listing.clips.retain(|entry| entry.path != old);
        }
        // moved to where the search doesn't look
        let inside = new.starts_with(&self.dir);
        self.all.iter_mut().for_each(|all| all.retain(|entry| inside || entry.path != old));
        let entries = self.listing.clips.iter_mut().chain(self.all.iter_mut().flatten()).chain(self.favourites.iter_mut().flatten());
        entries.for_each(|entry| rebased(&entry.path, old, new).into_iter().for_each(|there| entry.path = there));
        self.made = None;
        for dir in [&mut self.root, &mut self.dir] {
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
            (self.listing, self.problem, self.since, self.aged) = (listing, problem, None, None);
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
        let dirs = dirs.map(|dir| Dir { path: dir.clone(), inside: self.inside.get(dir).cloned(), hidden: library.hidden().is(dir) }).collect();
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
        if let Some(why) = self.problem.filter(|_| !starred) {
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
        match self.since.map(|since| since.elapsed()) {
            None => Some("No Clips"),
            Some(waited) => {
                ctx.request_repaint_after(SOON.saturating_sub(waited) + Duration::from_millis(1));
                (waited >= SOON).then_some("Loading")
            }
        }
    }

    /// Whether there was a search to end.
    pub fn end_search(&mut self) -> bool {
        self.typed.clear();
        (self.everything, self.all) = (Later::default(), None);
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
        self.picked.clear();
        self.start.starred = false;
        // on the way up the keyboard is at the folder that was left
        let left = self.start.browse.dir().to_path_buf();
        self.start.cursor = left.ancestors().find(|at| at.parent() == Some(&dir)).map(Path::to_path_buf);
        self.start.browse.go(dir);
        self.start.ask_again();
    }

    /// The clip that was clicked.
    pub(super) fn directory_page(&mut self, ui: &mut Ui, f: &Facts, go: bool) -> Option<PathBuf> {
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

        let shown = std::mem::take(&mut self.start.browse.shown);
        let one = if self.start.starred { "Favourite" } else if self.start.browse.typed.trim().is_empty() { "Clip" } else { "Match" };
        let count = self.counted(&shown, one);
        let to = self.head(ui, f, &count);
        self.start.browse.shown = shown;
        if let Some(dir) = to {
            self.go_to_folder(dir);
            return None;
        }
        if let Some(says) = self.start.browse.says(&ctx) {
            self.says(ui, f.window, says);
            return None;
        }
        // not listed yet: an empty page would forget how far down it was
        if self.start.browse.shown.is_empty() {
            return None;
        }
        let shown = std::mem::take(&mut self.start.browse.shown);
        let salt = ("directory", self.start.starred, self.start.browse.dir().to_path_buf());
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
        (self.start.browse.searching, self.start.browse.fresh) = (true, true);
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
        assert!(browse.arrange(&settings, &library, false, Vec::new()));
        assert_eq!(names(&browse), ["Apex", "Ace", "Clutch", "Bug"]);
        assert!(!browse.arrange(&settings, &library, false, Vec::new()), "nothing has changed");
        settings.show_hidden = true;
        browse.arrange(&settings, &library, false, vec![native_path("D:\\Clips\\Clutch.mp4")]);
        assert_eq!((names(&browse), browse.shown.dirs[1].hidden), (["Apex", "Old", "Ace", "Bug"].map(String::from).to_vec(), true));
        (settings.show_hidden, settings.sort) = (false, Sort::Size);
        browse.arrange(&settings, &library, false, Vec::new());
        assert_eq!(names(&browse), ["Apex", "Clutch", "Bug", "Ace"]);
        assert_eq!((browse.shown.sizes[1].as_str(), browse.shown.days.len()), ("7.0 MB", 0));
        // the favourites are from everywhere, and nothing is one any more that isn't in the library
        library.star(&native_path("E:\\Best\\Cup.mp4"), true);
        browse.favourites = Some(vec![entry("D:\\Clips\\Bug.mp4", 3, 7), entry("E:\\Best\\Cup.mp4", 8, 2), entry("E:\\Best\\Gone.mp4", 9, 2)]);
        browse.arrange(&settings, &library, true, Vec::new());
        assert_eq!((names(&browse), browse.shown.sizes[1].as_str()), (["Bug", "Cup"].map(String::from).to_vec(), "2.0 MB"));
        assert!(browse.shown.captions[1].more.ends_with(" · Best") && !browse.shown.captions[0].more.contains("Clips"));
        // the search goes through the folders as well, once they have been looked through
        browse.typed = " c ".into();
        browse.arrange(&settings, &library, false, Vec::new());
        assert_eq!(names(&browse), ["Clutch", "Ace"]);
        browse.all = Some(vec![entry("D:\\Clips\\Ace.mp4", 1, 5), entry("D:\\Clips\\Apex\\Cache.mp4", 9, 1)]);
        browse.changed();
        browse.arrange(&settings, &library, false, Vec::new());
        assert_eq!(names(&browse), ["Ace", "Cache"]);
        assert!(browse.shown.captions[1].more.ends_with(" · Apex"));
        // what was found stays while it is looked for again, and what is renamed or gone is so at once
        browse.refresh();
        browse.renamed(&native_path("D:\\Clips\\Ace.mp4"), &native_path("D:\\Clips\\Ice.mp4"));
        browse.arrange(&settings, &library, false, Vec::new());
        assert_eq!(names(&browse), ["Ice", "Cache"]);
        // also when the folder it is in is called something else
        browse.renamed(&native_path("D:\\Clips\\Apex"), &native_path("D:\\Clips\\Legends"));
        browse.arrange(&settings, &library, false, Vec::new());
        assert_eq!(browse.shown.clips[1].path, native_path("D:\\Clips\\Legends\\Cache.mp4"));
        browse.gone(&native_path("D:\\Clips\\Legends\\Cache.mp4"));
        browse.arrange(&settings, &library, false, Vec::new());
        assert_eq!(names(&browse), ["Ice"]);
        // and what is moved out of the directory is no longer found in it
        browse.renamed(&native_path("D:\\Clips\\Ice.mp4"), &native_path("D:\\Ice.mp4"));
        browse.arrange(&settings, &library, false, Vec::new());
        assert!(names(&browse).is_empty());
        assert!(browse.end_search() || browse.typed.is_empty());
        browse.renamed(&native_path("D:\\Clips\\Clutch.mp4"), &native_path("D:\\Clips\\Apex\\Clutch.mp4"));
        browse.arrange(&settings, &library, false, Vec::new());
        assert!(!names(&browse).contains(&"Clutch".to_owned()) && !names(&browse).is_empty());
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
