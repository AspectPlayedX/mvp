//! Taking back that something has replaced a clip: what was known about the files before, and how the player goes on once the
//! originals are in their places again.

use std::path::Path;
use std::time::Instant;

use eframe::egui::Context;

use super::super::files::Deed;
use super::super::Player;
use super::{Do, Job, Then};
use crate::chosen::{same_file, Choice};
use crate::folder::Paths;
use crate::panels::Piece;
use crate::shell::Trashed;
use crate::trim::Trim;
use crate::watched::Seen;
use crate::work::{file_name, Back, Step};

const FAILED: &str = "Undo Failed";

/// What the player knows about a file, whatever is in it.
#[derive(Clone, Debug, Default, PartialEq)]
struct About {
    starred: bool,
    levels: Vec<f32>,
    repeats: Option<Vec<usize>>,
    chosen: Option<Choice>,
    watched: Option<Seen>,
}

impl About {
    /// What a clip is to be known by again: as before, but for what was changed since then. `same`: a moment in the one is that
    /// moment in the other, too.
    fn again(self, since: &About, now: About, same: bool) -> About {
        About {
            starred: if now.starred == since.starred { self.starred } else { now.starred },
            chosen: if now.chosen == since.chosen { self.chosen } else { now.chosen },
            watched: if now.watched == since.watched || !same { self.watched } else { now.watched },
            levels: self.levels,
            repeats: self.repeats,
        }
    }
}

/// The clip that was open when it was replaced.
#[derive(Clone, Debug)]
struct Stood {
    /// which of the originals; None: it was what took their place
    which: Option<usize>,
    at: f64,
    trim: Option<Trim>,
}

/// Something in the place of its originals, and what was known about each of them before.
#[derive(Clone)]
pub struct Replaced {
    pub back: Back,
    /// it begins somewhere else than the original does
    part: bool,
    originals: Vec<About>,
    /// the same about the new file, while it had a name of its own, and since it has theirs
    made: About,
    since: About,
    /// it was the last cut
    cut: bool,
    /// what had been added of the first original, to be merged
    pieces: Vec<Piece>,
    stood: Option<Stood>,
}

impl Replaced {
    /// The originals that were favourites, in the bin.
    pub fn favourites(&self) -> impl Iterator<Item = &Trashed> {
        self.back.in_bin().zip(&self.originals).filter(|(_, about)| about.starred).map(|(trashed, _)| trashed)
    }

    /// The star is gone from this file, but not because somebody took it off.
    pub fn unstarred(&mut self, file: &Path) {
        if same_file(&self.back.there, file) {
            self.since.starred = false;
        }
    }

    /// Whether a moment in the new file is that moment in the original.
    fn is_same(&self) -> bool {
        !self.part && self.originals.len() == 1
    }
}

/// The clip has its name again. Of what is to be merged under that name, only what had been added before is of the clip: the rest
/// is of the new file, which is `there` now.
fn hand_over(pieces: &mut [Piece], mut before: Vec<Piece>, clip: &Path, there: &Path) {
    for piece in pieces.iter_mut().filter(|piece| same_file(&piece.source, clip)) {
        match before.iter().position(|known| (known.range, &known.heard) == (piece.range, &piece.heard)) {
            Some(known) => _ = before.remove(known),
            None => piece.source = there.to_path_buf(),
        }
    }
}

impl Player {
    fn about(&self, file: &Path) -> About {
        let (levels, repeats, chosen) = (self.hearing.levels(file), self.hearing.repeats(file), self.hearing.chosen_for(file));
        About { starred: self.library.is_starred(file), levels, repeats, chosen, watched: self.watched.seen(file) }
    }

    /// Returns whether it is a favourite now and wasn't before, or the other way round.
    fn know(&mut self, file: &Path, about: About) -> bool {
        let starred = self.library.is_starred(file) != about.starred;
        self.library.star(file, about.starred);
        self.hearing.set_levels(file, about.levels);
        self.hearing.set_repeats(file, about.repeats);
        self.hearing.choose_for(file, about.chosen);
        self.watched.put(file, about.watched);
        starred
    }

    /// Something is about to be known by the name of these originals.
    pub(super) fn before(&self, back: Back, part: bool) -> Replaced {
        let stood = self.stopped.as_ref().and_then(|stopped| {
            let which = back.originals().position(|file| same_file(file, &stopped.file));
            (which.is_some() || same_file(&stopped.file, &back.was)).then_some(Stood { which, at: stopped.at, trim: stopped.trim })
        });
        let (originals, made) = (back.originals().map(|file| self.about(file)).collect(), self.about(&back.was));
        let cut = self.last_cut.as_ref().is_some_and(|last| last.file == back.was);
        let is = |piece: &&Piece| back.originals().next().is_some_and(|original| same_file(&piece.source, original));
        let pieces = self.pieces.iter().filter(is).cloned().collect();
        Replaced { back, part, originals, made, since: About::default(), cut, pieces, stood }
    }

    /// Now it is, and Ctrl+Z can take that back.
    pub(super) fn after(&mut self, when: Instant, mut replaced: Replaced) {
        replaced.since = self.about(&replaced.back.there);
        self.deeds.keep(when, Deed::Replaced(vec![replaced]));
    }

    /// Everything that was replaced in one go is as it was before.
    pub(in super::super) fn put_back(&mut self, ctx: &Context, when: Instant, all: Vec<Replaced>) {
        let step = Step::GoBack(all.iter().map(|replaced| replaced.back.clone()).collect());
        let errand = self.errand(None, vec![step], Then::Undo(all), when);
        let busy = self.jobs.long.iter().map(|job| &job.errand).chain(&self.jobs.waiting).any(|other| errand.disturbs(other));
        if busy {
            let Then::Undo(all) = errand.then else { return };
            self.deeds.keep(when, Deed::Replaced(all));
            return self.not_undone(FAILED, "Clip Still Needed", when, true);
        }
        self.take_on(ctx, errand);
    }

    /// The originals have their places again. `to`: where the new file is now, if it isn't in the bin.
    pub(super) fn returned(&mut self, ctx: &Context, replaced: &Replaced, to: Option<&Path>) {
        self.settle_back(replaced, to);
        // one that somebody was watching in the bin goes on in its place, and sounds as it did there
        let open = self.clip.as_ref().map(|clip| clip.path.clone()).unwrap_or_default();
        let mut watched = None;
        self.start.browse.unbinned(&Paths::of(replaced.back.binned().map(|(data, _)| data)));
        for (data, file) in replaced.back.binned() {
            let chosen = self.hearing.chosen_for(data);
            self.relocated(data, file);
            if chosen.is_some() {
                self.hearing.choose_for(file, chosen);
            }
            watched = watched.or(same_file(data, &open).then_some(file));
        }
        if watched.is_some() {
            return self.goes_on(ctx, &open, watched);
        }
        let (there, originals) = (&replaced.back.there, replaced.back.originals().map(Path::to_path_buf).collect::<Vec<_>>());
        self.read_again(ctx, &originals);
        let Some(stopped) = self.stopped.take_if(|stopped| same_file(&stopped.file, there)) else {
            // one that can't be played was not closed
            if self.clip.as_ref().is_some_and(|clip| same_file(&clip.path, there)) {
                return self.open(ctx, &originals[0]);
            }
            return self.look_again(ctx);
        };
        // which tracks were heard says nothing about those of another file
        self.hearing.forget();
        let (file, at, trim) = match (&replaced.stood, to) {
            (Some(Stood { which: None, .. }), Some(to)) => (to, stopped.at, stopped.trim),
            _ if replaced.is_same() => (originals[0].as_path(), stopped.at, stopped.trim),
            (Some(stood), _) => (originals[stood.which.unwrap_or(0)].as_path(), stood.at, stood.trim),
            (None, _) => (originals[0].as_path(), self.watched.place_in(&originals[0]), None),
        };
        self.load(ctx, file, at, stopped.playing);
        self.trim = trim;
    }

    /// Whoever knows the new file by the name of the original knows the original again.
    pub(super) fn settle_back(&mut self, replaced: &Replaced, to: Option<&Path>) {
        let Replaced { back, part, originals, made, since, cut, pieces, .. } = replaced;
        let (there, now) = (&back.there, self.about(&back.there));
        let files: Vec<&Path> = back.originals().collect();
        self.jobs.batch.lose(there);
        self.panel.take_if(|panel| panel.ends_with(there, *part));
        // in another format it had another ending
        if there != files[0] {
            self.relocated(there, files[0]);
        }
        if let Some(mut last) = self.last_cut.take_if(|last| *cut && last.file == files[0]) {
            // that was never the original
            self.last_cut = to.map(|to| {
                last.file = to.to_path_buf();
                last
            });
        }
        if let Some(to) = to {
            hand_over(&mut self.pieces, pieces.clone(), files[0], to);
        }
        let mut starred = false;
        for (i, (file, about)) in files.iter().zip(originals).enumerate() {
            let about = about.clone();
            starred |= self.know(file, if i == 0 { about.again(since, now.clone(), replaced.is_same()) } else { about });
        }
        if let Some(to) = to {
            starred |= self.know(to, made.clone());
        }
        if starred {
            self.keep_library();
        }
        for file in files.into_iter().chain([there.as_path()]).chain(to) {
            self.start.forget(file);
            self.clips.forget(file);
        }
    }

    /// The job is over that was to undo this.
    pub(super) fn undone(&mut self, ctx: &Context, job: Job) {
        let Job { errand, cancel, error, returned, stays, .. } = job;
        let when = errand.asked;
        if let Some(stopped) = self.stopped.as_ref().map(|stopped| stopped.file.clone()).filter(|file| errand.takes(file)) {
            self.come_back(ctx, &stopped, None, false, false);
        }
        self.look_again(ctx);
        let Then::Undo(all) = errand.then else { return };
        let count = |is: &dyn Fn(usize) -> bool| all.iter().enumerate().filter(|(which, _)| is(*which)).map(|(_, replaced)| replaced.originals.len()).sum::<usize>();
        let is_back = |which: usize| returned.iter().any(|(back, _)| *back == which);
        let (came, of) = (count(&is_back), count(&|_| true));
        // one that isn't where it was
        let elsewhere = returned.iter().find_map(|(which, to)| to.as_deref().filter(|to| !all[*which].back.was_at(to)));
        let whose = stays.first().map(|(which, why, _)| match all[*which].back.originals().next() {
            Some(original) if of > 1 => super::whose(original, why),
            _ => why.clone(),
        });
        // what can't work the next time either isn't in the way of what was done before it
        let lasting = |which: &usize| stays.iter().any(|(stays, _, again)| stays == which && !again);
        let left: Vec<Replaced> = all.iter().enumerate().filter(|(which, _)| !is_back(*which) && !lasting(which)).map(|(_, replaced)| replaced.clone()).collect();
        let again = !left.is_empty();
        if again {
            self.deeds.keep(when, Deed::Replaced(left));
        }
        if came < of {
            self.call_off_undo();
        }
        let restored = match (came, of) {
            (_, 1) => "Original Restored".to_owned(),
            _ if came == of => format!("{of} Originals Restored"),
            _ => format!("{came} Of {of} Originals Restored"),
        };
        match elsewhere {
            Some(to) if came == of => self.tell(format!("{restored} · New File Is {}", file_name(to))),
            None if came == of => self.tell(restored),
            _ if came == 0 && whose.is_none() && cancel.is_cancelled() => self.tell("Cancelled"),
            _ => {
                let why = whose.or(error).unwrap_or_else(|| "Unexpected Error".into());
                self.not_undone(if came > 0 { &restored } else { FAILED }, &why, when, again);
            }
        }
    }

    fn not_undone(&mut self, what: &str, why: &str, when: Instant, again: bool) {
        self.jobs.failed = true;
        self.offer(format!("{what}: {why}"), again.then_some(("Retry", Do::Undo(when))).into_iter().collect());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::watched::Watched;
    use std::time::SystemTime;

    impl Replaced {
        /// Something in the place of this clip.
        pub fn of(clip: &str) -> Replaced {
            let back = Back::of(Path::new(clip), Path::new("made"), &[Path::new(clip)]);
            Replaced { back, part: false, originals: vec![About::default()], made: About::default(), since: About::default(), cut: false, pieces: Vec::new(), stood: None }
        }
    }

    #[test]
    fn what_was_to_be_merged_of_the_new_file_is_not_of_the_clip() {
        let piece = |source: &str, range| Piece { source: source.into(), range, heard: None };
        // the clip and a part of it had been added, then its blur, and once that had the clip's name, all of it again
        let before = vec![piece("clip.mp4", None), piece("clip.mp4", Some((1.0, 2.0)))];
        let mut pieces = [before.clone(), vec![piece("other.mp4", None), piece("clip.mp4", Some((3.0, 4.0))), piece("clip.mp4", None)]].concat();
        hand_over(&mut pieces, before, Path::new("clip.mp4"), Path::new("clip - Blur.mp4"));
        let sources = pieces.iter().map(|piece| piece.source.to_str().unwrap()).collect::<Vec<_>>();
        assert_eq!(sources, ["clip.mp4", "clip.mp4", "other.mp4", "clip - Blur.mp4", "clip - Blur.mp4"]);
    }

    #[test]
    fn a_clip_is_known_as_before_but_for_what_was_changed_since() {
        let clip = Path::new("clip.mp4");
        let left_at = |at: f64| {
            let mut watched = Watched::default();
            watched.note(clip, SystemTime::UNIX_EPOCH);
            watched.leave(clip, at);
            watched.seen(clip)
        };
        let about = |starred, level, at| About { starred, levels: vec![level], repeats: None, chosen: None, watched: left_at(at) };
        // the blur that replaced it was a favourite and was left at 7 seconds
        let (before, since) = (about(false, 0.5, 3.0), about(true, 1.0, 7.0));
        assert_eq!(before.clone().again(&since, since.clone(), true), before);
        // since then it has been watched on, and has lost its star
        let now = about(false, 2.0, 9.0);
        assert_eq!(about(true, 0.5, 3.0).again(&since, now.clone(), true), about(false, 0.5, 9.0));
        // a moment in a part of it, or in several clips, is another moment in the clip
        assert_eq!(before.again(&since, now, false), about(false, 0.5, 3.0));
    }
}
