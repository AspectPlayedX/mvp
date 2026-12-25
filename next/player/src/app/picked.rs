//! Several clips at once: which ones are selected, and what is done with all of them.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use eframe::egui::{Context, Ui};

use super::Player;
use crate::folder::{in_bin, Entry};

#[derive(Default)]
pub struct Picked {
    files: HashSet<PathBuf>,
    /// where a range begins
    anchor: Option<PathBuf>,
    /// Ctrl+A: whatever is listed next
    all: bool,
    /// the focus is on its way to the next clip, and the selection goes along
    extending: bool,
}

/// What a click on a clip does, by the keys that are held with it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum How {
    #[default]
    Open,
    /// in or out of the selection
    Toggle,
    /// all from the last one to this
    Range,
}

impl How {
    pub fn of(ui: &Ui) -> How {
        match ui.input(|i| (i.modifiers.command, i.modifiers.shift)) {
            (_, true) => How::Range,
            (true, false) => How::Toggle,
            _ => How::Open,
        }
    }
}

impl Picked {
    pub fn has(&self, file: &Path) -> bool {
        !self.files.is_empty() && self.files.contains(file)
    }

    pub fn len(&self) -> usize {
        self.files.len()
    }

    /// Whether there was anything selected.
    pub fn clear(&mut self) -> bool {
        self.anchor = None;
        (self.all, self.extending) = (false, false);
        !std::mem::take(&mut self.files).is_empty()
    }

    pub fn toggle(&mut self, file: &Path) {
        if !self.files.remove(file) {
            self.files.insert(file.to_path_buf());
        }
        self.anchor = Some(file.to_path_buf());
    }

    /// From where the last range began, or from this one if there is none, to this one.
    pub fn range(&mut self, list: &[&Path], to: &Path) {
        let at = |file: &Path| list.iter().position(|listed| *listed == file);
        let Some(end) = at(to) else { return };
        let start = self.anchor.as_deref().and_then(at).unwrap_or(end);
        self.anchor = Some(list[start].to_path_buf());
        self.files = list[start.min(end)..=start.max(end)].iter().map(|file| file.to_path_buf()).collect();
    }

    /// A range begins at this one if nothing has been selected yet.
    pub fn begin_at(&mut self, file: Option<&Path>) {
        if self.anchor.is_none() {
            self.anchor = file.map(Path::to_path_buf);
        }
    }

    /// The keyboard goes on from this clip with Shift held.
    pub fn extend_from(&mut self, file: Option<&Path>) {
        self.begin_at(file);
        self.extending = true;
    }

    /// Whether the clip that has just been reached belongs to it as well. Asked once.
    pub fn extends(&mut self) -> bool {
        std::mem::take(&mut self.extending)
    }

    pub fn stop_extending(&mut self) {
        self.extending = false;
    }

    pub fn want_all(&mut self) {
        self.all = true;
    }

    /// Before the clips of a list are drawn: all of them were asked for.
    pub fn listed<'a>(&mut self, list: impl Iterator<Item = &'a Path>) {
        if std::mem::take(&mut self.all) {
            self.files = list.map(Path::to_path_buf).collect();
        }
    }

    /// Only what is still there.
    pub fn keep<'a>(&mut self, list: impl Iterator<Item = &'a Path>) {
        if !self.files.is_empty() {
            let there: HashSet<&Path> = list.collect();
            self.files.retain(|file| there.contains(file.as_path()));
        }
    }

    /// It is called something else now, and is still selected.
    pub fn renamed(&mut self, old: &Path, new: &Path) {
        if self.files.remove(old) {
            self.files.insert(new.to_path_buf());
        }
        self.anchor.iter_mut().filter(|at| *at == old).for_each(|at| *at = new.to_path_buf());
    }

    /// The selected ones in the order of the list.
    pub fn of(&self, list: &[Entry]) -> Vec<Entry> {
        list.iter().filter(|e| self.has(&e.path)).cloned().collect()
    }

    pub fn files(&self) -> Vec<PathBuf> {
        let mut files: Vec<_> = self.files.iter().cloned().collect();
        files.sort_by(|a, b| crate::folder::by_name(a, b));
        files
    }
}

/// "3 clips"
pub fn clips(n: usize) -> String {
    if n == 1 { "1 Clip".into() } else { format!("{n} Clips") }
}

impl Player {
    /// In or out of the favourites: all of them in, unless they are already.
    pub(super) fn star(&mut self, files: &[PathBuf], now: f64) {
        if files.iter().any(|file| in_bin(file)) {
            return;
        }
        let on = !files.iter().all(|file| self.library.is_starred(file));
        let leaves = if self.clip.is_none() { self.start.starred } else { self.clips.lists_favourites() };
        if !on && leaves {
            self.step_aside(files);
        }
        files.iter().for_each(|file| self.library.star(file, on));
        self.keep_library();
        if self.clip.as_ref().is_some_and(|c| files.contains(&c.path)) && !self.clips.is_open() {
            self.say(if on { "Added To Favourites" } else { "Removed From Favourites" }.into(), now);
        }
    }

    /// A folder is hidden, or is no longer.
    pub(super) fn hide(&mut self, ctx: &Context, dir: &Path, hidden: bool) {
        self.library.hide(dir, hidden);
        self.keep_library();
        // its clips are gone from everywhere else as well
        self.look_again(ctx);
        if hidden {
            self.offer("Folder Hidden", vec![("Undo", super::jobs::Do::Unhide(dir.to_path_buf()))]);
        }
    }

    /// Write it down, and have what is listed put together anew.
    pub(super) fn keep_library(&mut self) {
        self.start.changed();
        self.clips.changed();
        if !self.library.save() {
            self.tell("Not Saved");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_range_goes_from_the_last_clicked_to_this_one() {
        let list: Vec<&Path> = ["a", "b", "c", "d", "e"].map(Path::new).to_vec();
        let mut picked = Picked::default();
        picked.range(&list, Path::new("c"));
        assert_eq!(picked.files(), [PathBuf::from("c")]);
        picked.range(&list, Path::new("e"));
        assert_eq!(picked.len(), 3);
        picked.range(&list, Path::new("a"));
        assert_eq!(picked.files(), ["a", "b", "c"].map(PathBuf::from));
        // one that is called something else stays selected, and the next range begins there all the same
        picked.renamed(Path::new("c"), Path::new("f"));
        assert_eq!(picked.files(), ["a", "b", "f"].map(PathBuf::from));
        picked.renamed(Path::new("f"), Path::new("c"));
        picked.toggle(Path::new("b"));
        picked.toggle(Path::new("e"));
        assert_eq!(picked.files(), ["a", "c", "e"].map(PathBuf::from));
        picked.range(&list, Path::new("d"));
        assert_eq!(picked.files(), ["d", "e"].map(PathBuf::from));
        picked.range(&list, Path::new("not there"));
        assert_eq!(picked.len(), 2);
    }

    #[test]
    fn the_keyboard_takes_along_where_it_came_from() {
        let list: Vec<&Path> = ["a", "b", "c"].map(Path::new).to_vec();
        let mut picked = Picked::default();
        picked.extend_from(Some(Path::new("a")));
        assert!(picked.extends() && !picked.extends());
        picked.range(&list, Path::new("b"));
        picked.extend_from(Some(Path::new("b")));
        picked.range(&list, Path::new("c"));
        assert_eq!(picked.len(), 3);
        assert!(picked.clear() && !picked.clear());
    }

    #[test]
    fn only_what_is_there_stays_selected() {
        let mut picked = Picked::default();
        picked.want_all();
        picked.listed(["a", "b", "c"].map(Path::new).into_iter());
        picked.listed(["d"].map(Path::new).into_iter());
        assert_eq!(picked.len(), 3);
        picked.keep(["b", "x"].map(Path::new).into_iter());
        assert_eq!(picked.files(), [PathBuf::from("b")]);
    }
}
