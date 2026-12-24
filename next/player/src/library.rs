//! What the player remembers about folders and clips without touching them: which folders are hidden, and which clips are
//! favourites. Lines in library.txt in the player's own folder, one path each.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf, MAIN_SEPARATOR};
use std::sync::Arc;

use crate::{folder, settings};

const FILE: &str = "library.txt";

fn key(path: &Path) -> String {
    let text = folder::spelled(path);
    text.trim_end_matches(MAIN_SEPARATOR).to_owned()
}

/// Where `path` is once `old` has become `new`: None unless it is that or lies in it.
pub fn rebased(path: &Path, old: &Path, new: &Path) -> Option<PathBuf> {
    let (whole, start) = (key(path), key(old));
    let rest = whole.strip_prefix(&start)?;
    if rest.is_empty() {
        return Some(new.to_path_buf());
    }
    rest.starts_with(MAIN_SEPARATOR).then(|| new.join(path.components().skip(old.components().count()).collect::<PathBuf>()))
}

/// Folders nobody wants to see, to be looked up by other threads as well.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Hidden(Arc<BTreeSet<String>>);

impl Hidden {
    /// This very folder.
    pub fn is(&self, dir: &Path) -> bool {
        !self.0.is_empty() && self.0.contains(&key(dir))
    }

    /// It lies in one of them, or is one.
    pub fn covers(&self, path: &Path) -> bool {
        !self.0.is_empty() && path.ancestors().any(|dir| self.0.contains(&key(dir)))
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Library {
    hidden: BTreeMap<String, PathBuf>,
    starred: BTreeMap<String, PathBuf>,
    /// the same folders, for whoever only asks
    out: Hidden,
    /// lines this version makes nothing of, handed back as they came
    unknown: Vec<String>,
    /// there is a file, but it couldn't be read: it mustn't be written over with a list that starts from nothing
    unread: bool,
}

impl Library {
    pub fn load() -> Library {
        let Some(file) = settings::folder().map(|dir| dir.join(FILE)) else { return Library::default() };
        match settings::read(&file) {
            Ok(text) => Library::parse(&text.unwrap_or_default()),
            Err(_) => Library { unread: true, ..Library::default() },
        }
    }

    fn parse(text: &str) -> Library {
        let mut library = Library::default();
        for line in text.lines().filter(|l| !l.trim().is_empty()) {
            match line.split_once('=').map(|(what, path)| (what.trim(), PathBuf::from(path.trim()))) {
                Some(("hidden", path)) => drop(library.hidden.insert(key(&path), path)),
                Some(("favourite", path)) => drop(library.starred.insert(key(&path), path)),
                _ => library.unknown.push(line.into()),
            }
        }
        library.settle();
        library
    }

    fn to_text(&self) -> String {
        let lines = |what: &str, of: &BTreeMap<String, PathBuf>| of.values().map(|path| format!("{what}={}\n", path.display())).collect::<String>();
        lines("hidden", &self.hidden) + &lines("favourite", &self.starred) + &self.unknown.iter().map(|line| format!("{line}\n")).collect::<String>()
    }

    fn settle(&mut self) {
        self.out = Hidden(Arc::new(self.hidden.keys().cloned().collect()));
    }

    /// Written down at each change. False when that didn't work.
    pub fn save(&self) -> bool {
        !self.unread && settings::folder().is_some_and(|dir| settings::replace(&dir.join(FILE), &self.to_text()).is_ok())
    }

    pub fn hidden(&self) -> &Hidden {
        &self.out
    }

    pub fn hide(&mut self, dir: &Path, hidden: bool) {
        if hidden {
            self.hidden.insert(key(dir), dir.to_path_buf());
        } else {
            self.hidden.remove(&key(dir));
        }
        self.settle();
    }

    pub fn is_starred(&self, file: &Path) -> bool {
        !self.starred.is_empty() && self.starred.contains_key(&key(file))
    }

    pub fn star(&mut self, file: &Path, on: bool) {
        if on {
            self.starred.insert(key(file), file.to_path_buf());
        } else {
            self.starred.remove(&key(file));
        }
    }

    pub fn starred(&self) -> Vec<PathBuf> {
        self.starred.values().cloned().collect()
    }

    /// A file or a folder is somewhere else, or called something else. What is known about it, and about what is in it, goes
    /// along. True when there was anything.
    pub fn moved(&mut self, old: &Path, new: &Path) -> bool {
        let mut any = false;
        for of in [&mut self.hidden, &mut self.starred] {
            for path in std::mem::take(of).into_values() {
                let there = rebased(&path, old, new);
                any |= there.is_some();
                let path = there.unwrap_or(path);
                of.insert(key(&path), path);
            }
        }
        self.settle();
        any
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop::native_path;

    /// The same place in other letters, which Linux doesn't take for the same.
    fn otherwise(path: &str) -> PathBuf {
        let path = native_path(path);
        if cfg!(target_os = "linux") { path } else { path.to_string_lossy().to_lowercase().into() }
    }

    #[test]
    fn everything_comes_back_as_it_was_saved() {
        let mut library = Library::default();
        library.hide(&native_path("D:\\Clips\\Old = bad"), true);
        library.star(&native_path("D:\\Clips\\Jörg.mp4"), true);
        library.unknown.push("later=1".into());
        assert_eq!(Library::parse(&library.to_text()), library);
        library.hide(&otherwise("D:\\Clips\\Old = bad"), false);
        library.star(&otherwise("D:\\Clips\\Jörg.mp4"), false);
        assert_eq!(library.to_text(), "later=1\n");
    }

    #[test]
    fn a_hidden_folder_covers_what_is_in_it() {
        let mut library = Library::default();
        assert!(!library.hidden().covers(&native_path("D:\\Clips\\a.mp4")));
        library.hide(&native_path("D:\\Clips\\Old"), true);
        let hidden = library.hidden();
        assert!(hidden.is(&otherwise("D:\\Clips\\Old\\")) && !hidden.is(&native_path("D:\\Clips")));
        assert!(hidden.covers(&native_path("D:\\Clips\\Old\\2024\\a.mp4")) && !hidden.covers(&native_path("D:\\Clips\\Older\\a.mp4")));
    }

    #[test]
    fn what_is_known_goes_along() {
        let mut library = Library::default();
        library.star(&native_path("D:\\Clips\\Apex\\a.mp4"), true);
        library.star(&native_path("D:\\Clips\\Apex 2\\b.mp4"), true);
        library.hide(&native_path("D:\\Clips\\Apex\\Old"), true);
        assert!(library.moved(&otherwise("D:\\Clips\\Apex"), &native_path("D:\\Clips\\Legends")));
        assert!(library.is_starred(&native_path("D:\\Clips\\Legends\\a.mp4")) && !library.is_starred(&native_path("D:\\Clips\\Apex\\a.mp4")));
        assert!(library.is_starred(&native_path("D:\\Clips\\Apex 2\\b.mp4")) && library.hidden().is(&native_path("D:\\Clips\\Legends\\Old")));
        assert!(library.moved(&native_path("D:\\Clips\\Legends\\a.mp4"), &native_path("D:\\Best\\c.mp4")));
        assert_eq!(library.starred(), [native_path("D:\\Best\\c.mp4"), native_path("D:\\Clips\\Apex 2\\b.mp4")]);
        assert!(!library.moved(&native_path("D:\\x.mp4"), &native_path("D:\\y.mp4")));
    }
}
