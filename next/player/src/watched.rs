//! Which clips were watched here last, and where each was left. Lines in watched.txt in the player's own folder, the last
//! one first: when, in seconds since 1970, where in the clip, in seconds, and its path.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::library::rebased;
use crate::transport::Now;
use crate::{folder, settings};

const FILE: &str = "watched.txt";
/// More than the start page ever shows, and enough to find the place again in a film from long ago.
const MOST: usize = 300;
/// So close to its beginning or its end there is no place to remember.
const EDGE: f64 = 0.5;

#[derive(Clone, Debug, PartialEq)]
struct Seen {
    path: PathBuf,
    /// seconds since 1970
    when: u64,
    /// where it goes on; 0 is from its beginning
    at: f64,
}

#[derive(Debug, Default)]
pub struct Watched {
    /// the last one first
    seen: Vec<Seen>,
    /// something is yet to be written down
    changed: bool,
    /// there is a file, but it couldn't be read: it mustn't be written over
    unread: bool,
}

/// Where a clip goes on the next time, going by how it is left now: where it is paused, or from its beginning.
pub fn place(now: &Now) -> f64 {
    let kept = now.paused && !now.ended && now.position > EDGE && now.position < now.duration - EDGE;
    if kept { now.position } else { 0.0 }
}

fn same(a: &Path, b: &Path) -> bool {
    folder::spelled(a) == folder::spelled(b)
}

impl Watched {
    pub fn load() -> Watched {
        let Some(file) = settings::folder().map(|dir| dir.join(FILE)) else { return Watched::default() };
        match settings::read(&file) {
            Ok(text) => Watched::parse(&text.unwrap_or_default()),
            Err(_) => Watched { unread: true, ..Watched::default() },
        }
    }

    fn parse(text: &str) -> Watched {
        let line = |line: &str| {
            let mut parts = line.splitn(3, ' ');
            let (when, at) = (parts.next()?.parse().ok()?, parts.next()?.parse().ok()?);
            let path = parts.next().filter(|path| !path.trim().is_empty())?;
            Some(Seen { path: path.into(), when, at: if f64::is_finite(at) { at.max(0.0) } else { 0.0 } })
        };
        Watched { seen: text.lines().filter_map(line).take(MOST).collect(), ..Watched::default() }
    }

    fn to_text(&self) -> String {
        self.seen.iter().map(|s| format!("{} {:.3} {}\n", s.when, s.at, s.path.display())).collect()
    }

    /// Nothing hangs on it: when it can't be written there is nothing to say.
    pub fn save(&mut self) {
        if let Some(dir) = settings::folder().filter(|_| std::mem::take(&mut self.changed) && !self.unread) {
            let _ = settings::replace(&dir.join(FILE), &self.to_text());
        }
    }

    fn find(&self, file: &Path) -> Option<&Seen> {
        self.seen.iter().find(|s| same(&s.path, file))
    }

    /// It is being watched.
    pub fn note(&mut self, file: &Path, when: SystemTime) {
        let at = self.place_in(file);
        self.seen.retain(|s| !same(&s.path, file));
        let when = when.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
        self.seen.insert(0, Seen { path: file.to_path_buf(), when, at });
        self.seen.truncate(MOST);
        self.changed = true;
    }

    /// It goes on from there the next time.
    pub fn leave(&mut self, file: &Path, at: f64) {
        for seen in self.seen.iter_mut().filter(|s| same(&s.path, file) && s.at != at) {
            (seen.at, self.changed) = (at, true);
        }
    }

    pub fn place_in(&self, file: &Path) -> f64 {
        self.find(file).map_or(0.0, |s| s.at)
    }

    /// The last `count` and when that was, the very last first.
    pub fn last(&self, count: usize) -> Vec<(PathBuf, SystemTime)> {
        self.seen.iter().take(count).map(|s| (s.path.clone(), UNIX_EPOCH + Duration::from_secs(s.when))).collect()
    }

    /// A file or a folder is somewhere else now.
    pub fn moved(&mut self, old: &Path, new: &Path) {
        for seen in &mut self.seen {
            if let Some(there) = rebased(&seen.path, old, new) {
                (seen.path, self.changed) = (there, true);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop::native_path;

    fn at(seconds: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(seconds)
    }

    #[test]
    fn the_last_one_comes_first_and_only_once() {
        let mut watched = Watched::default();
        let [a, b] = ["D:\\Clips\\a b.mp4", "D:\\Clips\\Jörg = 2.mkv"].map(native_path);
        watched.note(&a, at(100));
        watched.leave(&a, 2.5);
        watched.note(&b, at(200));
        watched.leave(&b, 61.25);
        watched.note(&a, at(300));
        assert_eq!(watched.last(9), [(a.clone(), at(300)), (b.clone(), at(200))]);
        assert_eq!((watched.place_in(&a), watched.place_in(&b)), (2.5, 61.25));
        assert_eq!(Watched::parse(&watched.to_text()).seen, watched.seen);
        watched.moved(&native_path("D:\\Clips"), &native_path("E:\\Best"));
        assert_eq!((watched.place_in(&a), watched.place_in(&native_path("E:\\Best\\a b.mp4"))), (0.0, 2.5));
        watched.leave(&native_path("E:\\Best\\a b.mp4"), 0.0);
        assert_eq!(watched.place_in(&native_path("E:\\Best\\a b.mp4")), 0.0);
        assert!(Watched::parse("nonsense\n12 x D:\\a.mp4\n12 nan D:\\a.mp4\n").seen.iter().all(|s| s.at == 0.0));
        (0..MOST as u64 + 9).for_each(|i| watched.note(Path::new(&format!("{i}.mp4")), at(i)));
        assert_eq!(watched.seen.len(), MOST);
    }

    #[test]
    fn a_clip_goes_on_where_it_was_paused() {
        let now = |position, duration, paused| Now { loaded: true, position, duration, paused, ..Now::default() };
        assert_eq!([place(&now(12.0, 30.0, true)), place(&now(12.0, 30.0, false))], [12.0, 0.0]);
        assert_eq!([place(&now(0.2, 30.0, true)), place(&now(29.8, 30.0, true)), place(&now(5.0, 0.0, true))], [0.0; 3]);
        assert_eq!(place(&Now { ended: true, ..now(12.0, 30.0, true) }), 0.0);
    }
}
