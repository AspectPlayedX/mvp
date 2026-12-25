//! Which clips were watched here last, and where each was left. Lines in watched.txt in the player's own folder, the last
//! one first: when, in seconds since 1970, where in the clip, in seconds, and its path.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::library::rebased;
use crate::transport::Now;
use crate::{folder, settings};

const FILE: &str = "watched.txt";
/// More than the start page ever shows, and enough to find the place again in a film from long ago.
const MOST: usize = 300;
/// So close to its beginning or its end there is no place to remember.
const EDGE: f64 = 0.5;
/// From this length on it is a film rather than a clip.
const FILM: f64 = 300.0;
/// The place is written down no more often than this.
const SOON: Duration = Duration::from_secs(2);

#[derive(Clone, Debug, PartialEq)]
pub struct Seen {
    path: PathBuf,
    /// as paths are compared
    spelled: String,
    /// seconds since 1970
    when: u64,
    /// where it goes on; 0 is from its beginning
    at: f64,
}

impl Seen {
    fn new(path: PathBuf, when: u64, at: f64) -> Seen {
        Seen { spelled: folder::spelled(&path), path, when, at }
    }
}

#[derive(Debug, Default)]
pub struct Watched {
    /// the last one first
    seen: Vec<Seen>,
    /// something is yet to be written down
    changed: bool,
    /// there is a file, but it couldn't be read: it mustn't be written over
    unread: bool,
    /// when it was last written down in passing
    written: Option<Instant>,
    /// that, for as long as it takes; whether it worked
    writing: Option<JoinHandle<bool>>,
}

/// Where a clip goes on the next time, going by how it is left now: where it is paused, or from its beginning. A film goes
/// on from where it is, playing or not.
pub fn place(now: &Now) -> f64 {
    let kept = (now.paused || now.duration >= FILM) && !now.ended && now.position > EDGE && now.position < now.duration - EDGE;
    if kept { now.position } else { 0.0 }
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
            Some(Seen::new(path.into(), when, if f64::is_finite(at) { at.max(0.0) } else { 0.0 }))
        };
        Watched { seen: text.lines().filter_map(line).take(MOST).collect(), ..Watched::default() }
    }

    fn to_text(&self) -> String {
        self.seen.iter().map(|s| format!("{} {:.3} {}\n", s.when, s.at, s.path.display())).collect()
    }

    /// The clip that is open is here now. That is written down as it goes, so the place isn't lost when the player or the
    /// computer stops without a warning; on another thread, as a disk can take longer than a frame. Returns when to come
    /// back if something is left to write.
    pub fn follow(&mut self, file: &Path, at: f64) -> Option<Duration> {
        let seen = self.seen.first_mut().filter(|s| s.path == file)?;
        self.changed |= std::mem::replace(&mut seen.at, at) != at;
        if !self.changed || self.unread {
            return None;
        }
        let wait = SOON.saturating_sub(self.written.map_or(SOON, |last| last.elapsed()));
        if !wait.is_zero() {
            return Some(wait);
        }
        if self.writing.as_ref().is_some_and(|writing| !writing.is_finished()) {
            return Some(SOON);
        }
        self.finish();
        let (file, text) = (settings::folder()?.join(FILE), self.to_text());
        (self.changed, self.written) = (false, Some(Instant::now()));
        self.writing = Some(thread::spawn(move || settings::replace(&file, &text).is_ok()));
        None
    }

    /// Waits for what is being written. If that fails, it is left to the next time.
    fn finish(&mut self) {
        if let Some(writing) = self.writing.take() {
            self.changed |= !writing.join().unwrap_or(false);
        }
    }

    /// Nothing hangs on it: when it can't be written there is nothing to say.
    pub fn save(&mut self) {
        self.finish();
        if let Some(dir) = settings::folder().filter(|_| std::mem::take(&mut self.changed) && !self.unread) {
            let _ = settings::replace(&dir.join(FILE), &self.to_text());
        }
    }

    fn find(&self, file: &Path) -> Option<&Seen> {
        let file = folder::spelled(file);
        self.seen.iter().find(|s| s.spelled == file)
    }

    /// It is being watched. One in the bin isn't among those that somebody would go on with.
    pub fn note(&mut self, file: &Path, when: SystemTime) {
        if folder::in_bin(file) {
            return;
        }
        let at = self.place_in(file);
        let when = when.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
        let seen = Seen::new(file.to_path_buf(), when, at);
        self.seen.retain(|s| s.spelled != seen.spelled);
        self.seen.insert(0, seen);
        self.seen.truncate(MOST);
        self.changed = true;
    }

    /// It goes on from there the next time.
    pub fn leave(&mut self, file: &Path, at: f64) {
        let file = folder::spelled(file);
        for seen in self.seen.iter_mut().filter(|s| s.spelled == file && s.at != at) {
            (seen.at, self.changed) = (at, true);
        }
    }

    pub fn place_in(&self, file: &Path) -> f64 {
        self.find(file).map_or(0.0, |s| s.at)
    }

    /// All that is known about this clip, to be `put` back some day.
    pub fn seen(&self, file: &Path) -> Option<Seen> {
        self.find(file).cloned()
    }

    /// This is what is known about it, whatever came since.
    pub fn put(&mut self, file: &Path, seen: Option<Seen>) {
        let spelled = folder::spelled(file);
        self.seen.retain(|s| s.spelled != spelled);
        if let Some(Seen { when, at, .. }) = seen {
            let place = self.seen.iter().position(|s| s.when <= when).unwrap_or(self.seen.len());
            self.seen.insert(place, Seen { path: file.to_path_buf(), spelled, when, at });
        }
        self.changed = true;
    }

    /// The last `count` and when that was, the very last first.
    pub fn last(&self, count: usize) -> Vec<(PathBuf, SystemTime)> {
        self.seen.iter().take(count).map(|s| (s.path.clone(), UNIX_EPOCH + Duration::from_secs(s.when))).collect()
    }

    /// A file or a folder is somewhere else now. Where it has taken the place of another one, what was watched last counts.
    pub fn moved(&mut self, old: &Path, new: &Path) {
        for seen in &mut self.seen {
            if let Some(there) = rebased(&seen.path, old, new) {
                (*seen, self.changed) = (Seen::new(there, seen.when, seen.at), true);
            }
        }
        let mut known = HashSet::new();
        self.seen.retain(|s| known.insert(s.spelled.clone()));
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
        // what was made of it takes its place: the last one that was watched of the two is what it is now
        let made = native_path("E:\\Best\\a b - Vertical.mp4");
        watched.note(&made, at(400));
        watched.leave(&made, 7.0);
        watched.moved(&made, &native_path("E:\\Best\\a b.mp4"));
        assert_eq!((watched.last(9).len(), watched.place_in(&native_path("E:\\Best\\a b.mp4"))), (2, 7.0));
        watched.leave(&native_path("E:\\Best\\a b.mp4"), 0.0);
        assert_eq!(watched.place_in(&native_path("E:\\Best\\a b.mp4")), 0.0);
        assert!(Watched::parse("nonsense\n12 x D:\\a.mp4\n12 nan D:\\a.mp4\n").seen.iter().all(|s| s.at == 0.0));
        (0..MOST as u64 + 9).for_each(|i| watched.note(Path::new(&format!("{i}.mp4")), at(i)));
        assert_eq!(watched.seen.len(), MOST);
    }

    #[test]
    fn what_was_known_about_a_clip_can_be_put_back() {
        let mut watched = Watched::default();
        let [a, b, c] = ["D:\\Clips\\a.mp4", "D:\\Clips\\b.mp4", "D:\\Clips\\c.mp4"].map(native_path);
        for (clip, when) in [(&a, 100), (&b, 200), (&c, 300)] {
            watched.note(clip, at(when));
        }
        watched.leave(&b, 2.5);
        let before = watched.seen(&b);
        // something else has had its name for a while
        watched.leave(&b, 0.0);
        watched.note(&b, at(400));
        watched.put(&b, before);
        assert_eq!(watched.last(9), [(c.clone(), at(300)), (b.clone(), at(200)), (a.clone(), at(100))]);
        assert_eq!(watched.place_in(&b), 2.5);
        watched.put(&b, None);
        assert_eq!((watched.seen(&b), watched.last(9).len()), (None, 2));
    }

    #[test]
    fn what_is_watched_in_the_bin_is_not_remembered() {
        let mut watched = Watched::default();
        let clip = folder::bin().join("a.mp4");
        watched.note(&clip, at(100));
        watched.leave(&clip, 2.5);
        assert_eq!((watched.last(9).len(), watched.place_in(&clip), watched.follow(&clip, 3.0)), (0, 0.0, None));
    }

    #[test]
    fn a_clip_goes_on_where_it_was_paused() {
        let now = |position, duration, paused| Now { loaded: true, position, duration, paused, ..Now::default() };
        assert_eq!([place(&now(12.0, 30.0, true)), place(&now(12.0, 30.0, false))], [12.0, 0.0]);
        assert_eq!([place(&now(0.2, 30.0, true)), place(&now(29.8, 30.0, true)), place(&now(5.0, 0.0, true))], [0.0; 3]);
        assert_eq!(place(&Now { ended: true, ..now(12.0, 30.0, true) }), 0.0);
    }

    #[test]
    fn a_film_goes_on_where_it_was_left() {
        let now = |position, paused| Now { loaded: true, position, duration: 7200.0, paused, ..Now::default() };
        assert_eq!([place(&now(4000.0, false)), place(&now(4000.0, true))], [4000.0; 2]);
        assert_eq!([place(&now(0.2, false)), place(&now(7199.9, false))], [0.0; 2]);
        assert_eq!(place(&Now { ended: true, ..now(4000.0, false) }), 0.0);
    }

    #[test]
    fn the_place_is_followed_but_not_written_all_the_time() {
        let [film, other] = ["D:\\Films\\a.mkv", "D:\\Films\\b.mkv"].map(native_path);
        // written just now, so nothing gets written in this test
        let mut watched = Watched { written: Some(Instant::now()), ..Watched::default() };
        watched.note(&other, at(100));
        watched.note(&film, at(200));
        assert!(watched.follow(&film, 61.5).is_some_and(|wait| wait <= SOON));
        assert_eq!((watched.place_in(&film), watched.changed), (61.5, true));
        // only the one that is open
        assert_eq!((watched.follow(&other, 9.0), watched.place_in(&other)), (None, 0.0));
        watched.changed = false;
        assert_eq!(watched.follow(&film, 61.5), None);
        // what couldn't be read isn't written over
        watched.unread = true;
        assert_eq!((watched.follow(&film, 70.0), watched.place_in(&film)), (None, 70.0));
        assert!(watched.writing.is_none());
    }
}
