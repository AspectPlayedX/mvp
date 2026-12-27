//! The clips as files: choosing one, dropping one on the window, copying, recycling and bringing back. Whatever Windows or
//! a disk may take its time over is done on another thread, and its answer taken up here.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};

use eframe::egui::{self, vec2, ColorImage, Context, Id, Order, Rect, Stroke, StrokeKind};

use recoder::Tools;

use super::dialogs::Panel;
use super::jobs::{Do, Replaced};
use super::picked::clips;
use super::sound::Heard;
use super::{Facts, Player};
use crate::chosen::same_file;
use crate::features::Feature;
use crate::folder::{dir_name, in_bin, Entry, Paths};
use crate::library::rebased;
use crate::shell::{self, Trashed, BIN, NOT_RECYCLED};
use crate::theme::{self, T1, T2};
use crate::{folder, motion, mpv, upload};

/// What Windows' own dialog was opened for.
pub enum Purpose {
    Open,
    Subtitles,
    Directory,
    ClipFolder,
}

/// What another thread has found out or done.
pub enum Answer {
    /// the first video of a folder that was dropped
    First(Option<PathBuf>),
    Newest(Option<PathBuf>),
    /// with its size
    Copied(PathBuf, Heard, Result<u64, String>),
    CopiedFrame(Result<[u32; 2], String>),
    /// how many clips there are now, and how much of them, on the clipboard
    CopiedAll(usize, Result<u64, String>),
    /// Whether it was the open clip. None: it was deleted for good, because Windows has no bin for it and asked
    Recycled(Instant, Vec<(PathBuf, bool, Result<Option<Trashed>, String>)>),
    /// and whether the bin still has it
    /// each with where it is now, or why it isn't back and whether that can be tried again
    Restored(Instant, Vec<(Binned, Result<PathBuf, String>, bool)>),
    /// where each lay in the Recycle Bin, and whether it is gone for good
    Purged(Vec<(PathBuf, Result<(), String>)>),
    /// where each was, and where it is now
    Shifted(Instant, Shift, Vec<(PathBuf, Result<PathBuf, String>)>),
    Made(PathBuf, Result<(), String>),
    /// the file that has the subtitles for this clip
    Subtitles(PathBuf, PathBuf),
    PresetGone(Result<(), String>),
    /// the player was to be the one that videos open with
    #[cfg(not(windows))]
    Default(Result<(), String>),
    /// an upload was deleted from its host
    Unshared(String, Result<(), String>),
}

/// What another thread has been asked for, and since when.
pub struct Asked {
    pub rx: Receiver<Answer>,
    /// "Restoring", for when it takes longer than `SOON`
    pub what: &'static str,
    pub since: Instant,
}

/// A clip in the Recycle Bin.
#[derive(Clone)]
pub struct Binned {
    trashed: Trashed,
    /// it was the open one: brought back, it is opened again
    was_open: bool,
    /// it was a favourite, and is one again then
    starred: bool,
}

/// Why files or a folder are being called something else, or put elsewhere.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Shift {
    Rename,
    /// into another folder
    Move,
    /// one of those is taken back
    Undo,
    /// out of the Recycle Bin
    Restore,
}

/// What Ctrl+Z takes back.
pub enum Deed {
    Recycled(Vec<Binned>),
    /// from where to where
    Shifted(Vec<(PathBuf, PathBuf)>),
    Replaced(Vec<Replaced>),
}

pub struct Deeds(Vec<(Instant, Deed)>);

impl Deeds {
    pub fn new() -> Deeds {
        Deeds(Vec::new())
    }

    /// In the order in which they were asked for, which isn't always the one in which they are done. Clips that were to be
    /// replaced in one go are one deed, though each has its turn.
    pub fn keep(&mut self, when: Instant, deed: Deed) {
        match (self.find(Some(when)).map(|place| &mut self.0[place].1), deed) {
            (Some(Deed::Replaced(all)), Deed::Replaced(more)) => all.extend(more),
            (_, deed) => {
                self.0.push((when, deed));
                self.0.sort_by_key(|(when, _)| *when);
            }
        }
    }

    /// The one that was asked for then, or else the last.
    fn find(&self, which: Option<Instant>) -> Option<usize> {
        which.map_or(self.0.len().checked_sub(1), |when| self.0.iter().position(|(at, _)| *at == when))
    }

    /// Whether what was asked for then can be taken back.
    pub fn has(&self, when: Instant) -> bool {
        self.find(Some(when)).is_some()
    }

    fn is_replaced(&self, which: Option<Instant>) -> bool {
        self.find(which).is_some_and(|place| matches!(self.0[place].1, Deed::Replaced(_)))
    }

    fn take(&mut self, which: Option<Instant>) -> Option<(Instant, Deed)> {
        self.find(which).map(|place| self.0.remove(place))
    }

    /// What lay there in the Recycle Bin doesn't any more, and can't be brought back. Returns what was known about it.
    fn forget(&mut self, gone: &Paths) -> Vec<Binned> {
        let mut known = Vec::new();
        self.0.retain_mut(|(_, deed)| match deed {
            Deed::Recycled(all) => {
                known.extend(all.extract_if(.., |binned| gone.has(binned.trashed.data())));
                !all.is_empty()
            }
            // the original of something that has its place
            Deed::Replaced(all) => {
                let favourites = all.iter().flat_map(|replaced| replaced.favourites()).filter(|trashed| gone.has(trashed.data()));
                known.extend(favourites.map(|trashed| Binned { trashed: trashed.clone(), was_open: false, starred: true }));
                all.retain(|replaced| !replaced.back.needs(gone));
                !all.is_empty()
            }
            Deed::Shifted(_) => true,
        });
        known
    }

    /// This file was deleted, and its star went with it. If it has the place of an original, nobody has taken the star off that.
    fn unstarred(&mut self, file: &Path) {
        let replaced = self.0.iter_mut().filter_map(|(_, deed)| if let Deed::Replaced(all) = deed { Some(all) } else { None });
        replaced.flatten().for_each(|replaced| replaced.unstarred(file));
    }

    /// A file or a folder is somewhere else now, and may be taken back before that is.
    fn follow(&mut self, old: &Path, new: &Path) {
        let replaced = self.0.iter_mut().filter_map(|(_, deed)| if let Deed::Replaced(all) = deed { Some(all) } else { None });
        replaced.flatten().for_each(|replaced| replaced.back.follow(old, new));
    }

    /// When and from where this was deleted that lies in the Recycle Bin.
    fn recycled(&self, data: &Path) -> Option<(Instant, PathBuf)> {
        self.0.iter().find_map(|(when, deed)| match deed {
            Deed::Recycled(all) => all.iter().find(|binned| same_file(binned.trashed.data(), data)).map(|binned| (*when, binned.trashed.file.clone())),
            _ => None,
        })
    }

    /// What was deleted then as `was` is called `now`, as something else has got its name since. If it had got that name by being renamed
    /// or moved, that can still be taken back, and is about this one.
    fn came_back(&mut self, when: Instant, was: &Path, now: &Path) {
        for (_, deed) in self.0.iter_mut().rev().filter(|(at, _)| *at < when) {
            let Deed::Shifted(all) = deed else { continue };
            if let Some((_, to)) = all.iter_mut().find(|(_, to)| same_file(to, was)) {
                *to = now.to_path_buf();
                return;
            }
            // whatever got the name before went on from there: that was another one
            if all.iter().any(|(from, _)| same_file(from, was)) {
                return;
            }
        }
    }
}

const NOT_RESTORED: &str = "Restore Failed";
const IN_USE: &str = "File In Use";
const RECYCLING: &str = "Recycling";
const RESTORING: &str = "Restoring";
const MOVING: &str = "Moving";
const RENAMING: &str = "Renaming";
const UNDOING: &str = "Undoing";
/// One and several, for good. A preset or an upload is no clip, and nothing waits for those.
const DELETING: [&str; 2] = ["Deleting Clip", "Deleting Clips"];

/// Whether Ctrl+Z has to wait for it.
fn is_about_clips(what: &str) -> bool {
    [RECYCLING, RESTORING, MOVING, RENAMING, UNDOING].contains(&what) || DELETING.contains(&what)
}

/// Said of a clip in the Recycle Bin, where nothing is made of it, nor written beside it.
pub const RESTORE_FIRST: &str = "Restore First";

/// The clip that takes the place of the one at `at` when all of `gone` go: the next one that stays, or else the last before.
pub fn instead<'a>(list: &'a [Entry], at: &Path, gone: &[PathBuf]) -> Option<&'a Path> {
    let at = list.iter().position(|e| e.path == at)?;
    let gone: HashSet<&PathBuf> = gone.iter().collect();
    let stays = |e: &&Entry| !gone.contains(&e.path);
    list[at..].iter().find(stays).or(list[..at].iter().rev().find(stays)).map(|e| e.path.as_path())
}

/// Whatever is there by then needs no word that it is on its way.
pub const SOON: Duration = Duration::from_millis(300);

/// Wait until the file can be moved: until everybody who had it open lets that happen. That may be mpv still closing it,
/// or an ffmpeg that was reading its sound.
pub fn wait_until_free(file: &Path) {
    let until = Instant::now() + Duration::from_secs(3);
    while !shell::is_free(file) && Instant::now() < until {
        thread::sleep(Duration::from_millis(10));
    }
}

/// The clipboard belongs to whoever sits at the computer: a player under test leaves it alone.
pub fn clipboard(fill: impl FnOnce() -> Result<(), String>) -> Result<(), String> {
    if cfg!(feature = "robot") { Ok(()) } else { fill() }
}

/// Said of subtitles that have nothing to go with.
const EARLY: &str = "Open A Video First";

/// What several files are about: a film or a folder rather than subtitles, and those rather than whatever came with them.
fn chief(files: &[PathBuf]) -> Option<&PathBuf> {
    let first = |is: fn(&Path) -> bool| files.iter().find(|file| is(file));
    first(folder::can_play).or_else(|| first(|file| !mpv::are_subtitles(file) && file.is_dir())).or_else(|| first(mpv::are_subtitles)).or(files.first())
}

/// Subtitles as DVDs have them come in two files, and mpv wants the one that says when each picture is to be seen.
fn is_half(subtitles: &Path) -> bool {
    subtitles.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("sub"))
}

/// The other one, if there is one. Asks the disk.
fn whole(half: PathBuf) -> PathBuf {
    // where capitals make a difference they are the same in both
    let index = half.with_extension(if half.extension().is_some_and(|ext| ext == "SUB") { "IDX" } else { "idx" });
    if index.is_file() { index } else { half }
}

impl Player {
    pub(super) fn ask(&mut self, ctx: &Context, what: &'static str, work: impl FnOnce() -> Answer + Send + 'static) {
        self.asked.push(Asked { rx: shell::on_thread(ctx, work), what, since: Instant::now() });
        ctx.request_repaint_after(SOON + Duration::from_millis(1));
    }

    /// Take up what has been answered since the last frame. Also runs while the window is minimised.
    pub(super) fn answers(&mut self, ctx: &Context) {
        match self.picker.chosen() {
            Some((Purpose::Open, path)) => self.take_in(ctx, path),
            Some((Purpose::Subtitles, path)) => self.bring_subtitles(ctx, path),
            Some((Purpose::Directory, path)) => self.browse(path),
            Some((Purpose::ClipFolder, path)) => self.settings.export_folder = Some(path),
            None => {}
        }
        let mut answers = Vec::new();
        self.asked.retain(|asked| match asked.rx.try_recv() {
            Ok(answer) => {
                answers.push(answer);
                false
            }
            Err(why) => why == TryRecvError::Empty,
        });
        for answer in answers {
            self.answer(ctx, answer);
        }
        if self.undo_next.first().is_some_and(|which| !self.is_undoable_soon(*which)) {
            let which = self.undo_next.remove(0);
            self.undo(ctx, which);
        }
    }

    /// Something that Ctrl+Z takes back is still being done, or taken back. And a file can only leave its place once a cut that is
    /// being made is done, which takes a moment.
    fn is_undoable_soon(&self, which: Option<Instant>) -> bool {
        let busy = self.asked.iter().any(|asked| is_about_clips(asked.what));
        busy || self.jobs.is_replacing() || self.jobs.is_cutting() && self.deeds.is_replaced(which)
    }

    /// What Ctrl+Z was pressed for came to nothing, and it wasn't meant for what was done before that.
    pub(super) fn call_off_undo(&mut self) {
        self.undo_next.retain(Option::is_some);
    }

    /// Whether one of these is changing places just now, or lies in what is. Then it is said, too.
    fn is_busy(&mut self, files: &[PathBuf]) -> bool {
        let busy = self.jobs.is_moving(files);
        if busy {
            self.tell(IN_USE);
        }
        busy
    }

    fn answer(&mut self, ctx: &Context, answer: Answer) {
        match answer {
            Answer::First(Some(path)) => self.open(ctx, &path),
            Answer::First(None) | Answer::Newest(None) => self.tell("No Videos"),
            Answer::Newest(Some(path)) if self.clip.as_ref().is_some_and(|c| c.path == path) => {
                let now = ctx.input(|i| i.time);
                self.say("Newest Clip".into(), now);
            }
            Answer::Newest(Some(path)) => self.open(ctx, &path),
            Answer::Copied(path, heard, Ok(size)) => {
                let text = format!("Copied · {}", recoder::human_size(size));
                if size > self.settings.fit_mb * 1_000_000 && self.settings.features.has(Feature::Fit) {
                    self.offer(text, vec![("Fit", Do::Fit(path, heard))]);
                } else {
                    self.tell(text);
                }
            }
            Answer::Copied(_, _, Err(why)) => self.regret("Copy Failed", &why),
            Answer::CopiedFrame(Ok([w, h])) => self.tell(format!("Frame Copied · {w} × {h}")),
            Answer::CopiedFrame(Err(why)) => self.regret("Copy Failed", &why),
            Answer::CopiedAll(count, Ok(size)) => self.tell(format!("{} Copied · {}", clips(count), recoder::human_size(size))),
            Answer::CopiedAll(_, Err(why)) => self.regret("Copy Failed", &why),
            Answer::Recycled(when, all) => {
                self.folder.has_left(all.iter().map(|(path, ..)| path));
                let gone = Paths::of(all.iter().filter(|(.., result)| result.is_ok()).map(|(path, ..)| path.as_path()));
                self.start.gone(&gone);
                self.clips.gone(&gone);
                self.look_again(ctx);
                let (count, mut binned, mut deleted, mut failed) = (all.len(), Vec::new(), 0, None);
                let mut unstarred = false;
                for (path, was_open, result) in all {
                    let starred = result.is_ok() && self.library.is_starred(&path);
                    if starred {
                        self.library.star(&path, false);
                        self.deeds.unstarred(&path);
                        unstarred = true;
                    }
                    match result {
                        Ok(Some(trashed)) => binned.push(Binned { trashed, was_open, starred }),
                        Ok(None) => deleted += 1,
                        Err(why) => failed = Some(why),
                    }
                }
                if unstarred {
                    self.keep_library();
                }
                // there is nothing to bring back of what is still there, or gone for good
                if binned.is_empty() {
                    self.call_off_undo();
                }
                let some = |n: usize, does: &str| if count == 1 { does.to_owned() } else { format!("{} {does}", clips(n)) };
                match (binned.len(), failed) {
                    (0, Some(why)) if why == "Cancelled" => self.tell(why),
                    (0, Some(why)) => self.regret(NOT_RECYCLED, &why),
                    (0, None) => self.tell(some(deleted, "Deleted")),
                    (n, None) => self.offer(if count == 1 { format!("Moved To {BIN}") } else { format!("{} Moved To {BIN}", clips(n)) }, vec![("Undo", Do::Undo(when))]),
                    (n, Some(why)) => self.offer(format!("{n} Of {count} Moved To {BIN}: {why}"), vec![("Undo", Do::Undo(when))]),
                }
                if !binned.is_empty() {
                    self.deeds.keep(when, Deed::Recycled(binned));
                }
            }
            Answer::Restored(when, all) => {
                let (count, mut left, mut failed, mut open) = (all.len(), Vec::new(), None, None);
                let mut starred = false;
                // it may have been opened in the bin since, and was closed for this
                let now = self.clip.as_ref().map(|c| c.path.clone());
                let (mut closed, mut there) = (false, None);
                self.start.browse.unbinned(&Paths::of(all.iter().filter(|(_, result, _)| result.is_ok()).map(|(binned, ..)| binned.trashed.data())));
                for (binned, result, is_there) in all {
                    let (data, was) = (binned.trashed.data().to_path_buf(), &binned.trashed.file);
                    let file = result.as_ref().unwrap_or(was).clone();
                    let is_open = now.as_ref().is_some_and(|open| same_file(open, &data));
                    closed |= is_open;
                    // a Mac may not say where that was
                    if result.is_ok() && data.is_absolute() {
                        there = there.or(is_open.then(|| file.clone()));
                        self.relocated(&data, &file);
                    }
                    if result.is_ok() {
                        self.deeds.came_back(when, was, &file);
                    }
                    if result.is_ok() && binned.starred {
                        self.library.star(&file, true);
                        starred = true;
                    }
                    match result {
                        Ok(_) if binned.was_open => open = Some(file),
                        Ok(_) => {}
                        Err(why) => {
                            left.extend(is_there.then_some(binned));
                            failed = Some(why);
                        }
                    }
                }
                if starred {
                    self.keep_library();
                }
                match open {
                    _ if closed => self.goes_on(ctx, &now.unwrap_or_default(), there.as_deref()),
                    Some(file) => {
                        self.open(ctx, &file);
                        // it is where it was, and "Restored" says enough
                        self.resumed = false;
                    }
                    None => self.look_again(ctx),
                }
                match failed {
                    None if count == 1 => self.tell("Restored"),
                    None => self.tell(format!("{} Restored", clips(count))),
                    Some(why) => {
                        self.call_off_undo();
                        self.regret(NOT_RESTORED, &why);
                    }
                }
                // what is gone from the bin isn't in the way of what was done before
                if !left.is_empty() {
                    self.deeds.keep(when, Deed::Recycled(left));
                }
            }
            Answer::Purged(all) => {
                self.folder.has_left(all.iter().map(|(data, _)| data));
                let gone: Vec<&Path> = all.iter().filter(|(_, result)| result.is_ok()).map(|(data, _)| data.as_path()).collect();
                let files = Paths::of(gone.iter().copied());
                self.start.gone(&files);
                self.deeds.forget(&files);
                self.withdraw_undone();
                // Ctrl+Z may have been pressed meanwhile, and this is what it was meant for
                self.call_off_undo();
                self.look_again(ctx);
                match (all.len(), all.iter().find_map(|(_, result)| result.as_ref().err())) {
                    (1, None) => self.tell("Deleted"),
                    (count, None) => self.tell(format!("{} Deleted", clips(count))),
                    (_, Some(why)) if gone.is_empty() => self.regret("Delete Failed", why),
                    (count, Some(why)) => self.regret(&format!("{} Of {count} Deleted", gone.len()), why),
                }
            }
            Answer::Shifted(when, shift, all) => self.shifted(ctx, when, shift, all),
            Answer::Made(dir, Ok(())) => {
                // that is what comes next: something is to go into it
                self.start.seek = Some(dir);
                self.look_again(ctx);
            }
            Answer::Made(_, Err(why)) => self.regret("Folder Not Created", &why),
            Answer::Subtitles(clip, subtitles) => {
                // it may still be on its way
                if self.error.is_none() && self.clip.as_ref().is_some_and(|c| c.path == clip) {
                    self.add_subtitles(&subtitles);
                }
            }
            Answer::PresetGone(Ok(())) => {}
            Answer::PresetGone(Err(why)) => self.regret("Preset Not Deleted", &why),
            #[cfg(not(windows))]
            Answer::Default(Ok(())) => self.tell("Default For Videos"),
            #[cfg(not(windows))]
            Answer::Default(Err(why)) => self.regret("Not Set As Default", &why),
            Answer::Unshared(url, Ok(())) => {
                self.forget_upload(&url);
                self.tell("Deleted From Catbox");
            }
            // it may have been uploaded without the account, or be gone already
            Answer::Unshared(url, Err(why)) => self.offer(format!("Delete Failed: {why}"), vec![("Forget", Do::Forget(url))]),
        }
    }

    // Choosing

    pub(super) fn pick_file(&mut self, ctx: &Context) {
        if cfg!(feature = "robot") {
            return self.tell("Open Dialog");
        }
        let folder = Some(Path::new(&self.settings.last_folder)).filter(|f| !f.as_os_str().is_empty());
        self.picker.video(ctx, Purpose::Open, folder);
    }

    /// They are likely to lie beside the film.
    pub(super) fn pick_subtitles(&mut self, ctx: &Context) {
        if cfg!(feature = "robot") {
            return self.tell("Subtitles Dialog");
        }
        let folder = self.clip.as_ref().and_then(|c| c.known().parent()).filter(|f| !f.as_os_str().is_empty());
        self.picker.subtitles(ctx, Purpose::Subtitles, folder);
    }

    /// Which directory the start screen shows.
    pub(super) fn pick_directory(&mut self, ctx: &Context) {
        if cfg!(feature = "robot") {
            return self.tell("Directory Dialog");
        }
        self.picker.folder(ctx, Purpose::Directory, self.directory().as_deref());
    }

    /// Where clips are saved from now on.
    pub(super) fn pick_clip_folder(&mut self, ctx: &Context) {
        if cfg!(feature = "robot") {
            return self.tell("Folder Dialog");
        }
        let own = self.clip.as_ref().and_then(|c| c.known().parent());
        self.picker.folder(ctx, Purpose::ClipFolder, self.settings.export_folder.as_deref().or(own));
    }

    /// Something dropped on the window: a video, a folder of them, or subtitles for the one that is open.
    pub(super) fn take_drop(&mut self, ctx: &Context) {
        if let Some(files) = self.native.dropped() {
            self.dropped(ctx, files.paths);
        }
    }

    pub(super) fn dropped(&mut self, ctx: &Context, files: Vec<PathBuf>) {
        let Some(path) = chief(&files).cloned() else { return };
        (self.panel, self.next) = (None, None);
        match self.kind_of(&path) {
            Dropped::Clip => {
                // a film together with its subtitles
                let mut subtitles = files.into_iter().filter(|file| mpv::are_subtitles(file)).collect::<Vec<_>>();
                subtitles.sort_by_key(|file| is_half(file));
                let subtitles = subtitles.into_iter().next();
                if self.is_open(&path) && subtitles.is_some() {
                    return subtitles.into_iter().for_each(|subtitles| self.bring_subtitles(ctx, subtitles));
                }
                let (half, whole) = (subtitles.clone().filter(|file| is_half(file)), subtitles.filter(|file| !is_half(file)));
                let mut before = whole.map(|subtitles| self.hearing.add(&path, &subtitles));
                self.take_in(ctx, path);
                self.clip.iter_mut().for_each(|clip| clip.added = before.take().map(|before| (None, before)));
                half.into_iter().for_each(|half| self.bring_subtitles(ctx, half));
            }
            Dropped::Folder | Dropped::Subtitles | Dropped::Early => self.take_in(ctx, path),
            Dropped::Else => self.tell("Not A Video"),
        }
    }

    /// Subtitles for the clip that is open, in one file or two.
    fn bring_subtitles(&mut self, ctx: &Context, path: PathBuf) {
        let Some(clip) = self.clip.as_ref().filter(|_| is_half(&path)).map(|clip| clip.path.clone()) else { return self.add_subtitles(&path) };
        self.ask(ctx, "Adding Subtitles", move || Answer::Subtitles(clip, whole(path)));
    }

    /// A file, or a folder in the place of its first video. Subtitles go with what is open.
    pub(super) fn take_in(&mut self, ctx: &Context, path: PathBuf) {
        match self.kind_of(&path) {
            Dropped::Subtitles => return self.bring_subtitles(ctx, path),
            Dropped::Early => return self.tell(EARLY),
            _ => {}
        }
        if !folder::can_play(&path) && path.is_dir() {
            self.ask(ctx, "Opening", move || Answer::First(folder::first_in(&path)));
        } else {
            self.open(ctx, &path);
        }
    }

    fn kind_of(&self, path: &Path) -> Dropped {
        if mpv::are_subtitles(path) {
            if self.clip.is_some() && self.error.is_none() { Dropped::Subtitles } else { Dropped::Early }
        } else if folder::can_play(path) {
            Dropped::Clip
        } else if path.is_dir() {
            Dropped::Folder
        } else {
            Dropped::Else
        }
    }

    /// A file is held over the window: the whole of it takes the drop, and says what will come of it.
    pub(super) fn drop_target(&mut self, ctx: &Context, f: &Facts) {
        let held = self.native.held().map(|files| files.paths).filter(|files| !files.is_empty());
        #[cfg(feature = "robot")]
        let held = held.or_else(|| Some(vec![self.robot.as_ref()?.held.clone()?]));
        let shown = motion::fade(ctx, Id::unique("drop"), held.is_some(), 0.12, 0.12);
        if let Some(files) = held.filter(|files| self.held.as_ref().is_none_or(|(known, _)| known != files)) {
            let kind = chief(&files).map_or(Dropped::Else, |path| self.kind_of(path));
            self.held = Some((files, kind));
        }
        if shown <= 0.0 {
            self.held = None;
            return;
        }
        let Some((_, kind)) = &self.held else { return };
        let (says, taken) = match kind {
            Dropped::Clip | Dropped::Folder => ("Drop To Play", true),
            Dropped::Subtitles => ("Drop To Add Subtitles", true),
            Dropped::Early => (EARLY, false),
            Dropped::Else => ("Not A Video", false),
        };
        // the pictures on the start screen would be read before the words
        let dim = if self.clip.is_some() { 50.0 } else { 80.0 };
        let glass = self.glass();
        egui::Area::new(Id::unique("drop-target")).order(Order::Tooltip).fixed_pos(f.window.min).constrain(false).interactable(false).show(ctx, |ui| {
            ui.set_opacity(shown);
            let p = ui.painter();
            p.rect_filled(f.window, 0.0, theme::shade(dim));
            if taken {
                p.rect_stroke(f.window.shrink(8.0), 10.0, Stroke::new(2.0, T1), StrokeKind::Inside);
            }
            let color = if taken { T1 } else { T2 };
            let words = p.layout_no_wrap(says.into(), theme::strong(14.0), color);
            let plate = Rect::from_center_size(f.window.center(), vec2(words.size().x + 32.0, 36.0));
            p.add(theme::pane(glass, theme::Pane::Raised).paint(plate));
            p.galley(plate.center() - words.size() / 2.0, words, color);
        });
    }

    // Copying

    pub(super) fn copy_clip(&mut self, ctx: &Context) {
        if let Some(path) = self.current().map(Path::to_path_buf) {
            let heard = self.heard_now();
            self.copy_file(ctx, path, heard);
        }
    }

    /// The file itself, as Copy in Explorer does: pasted into a chat it is sent.
    pub(super) fn copy_file(&mut self, ctx: &Context, path: PathBuf, heard: Heard) {
        if in_bin(&path) {
            // it would be pasted under the name it has there
            return self.tell(RESTORE_FIRST);
        }
        self.ask(ctx, "Copying", move || {
            let copied = clipboard(|| shell::copy_files(std::slice::from_ref(&path)));
            let size = std::fs::metadata(&path).map_or(0, |m| m.len());
            Answer::Copied(path, heard, copied.map(|()| size))
        });
    }

    /// Several of them, or one.
    pub(super) fn copy_files(&mut self, ctx: &Context, files: Vec<PathBuf>) {
        if let [file] = files.as_slice() {
            return self.copy_file(ctx, file.clone(), Heard::default());
        }
        if files.iter().any(|file| in_bin(file)) {
            return self.tell(RESTORE_FIRST);
        }
        self.ask(ctx, "Copying", move || {
            let copied = clipboard(|| shell::copy_files(&files));
            let size = files.iter().filter_map(|file| std::fs::metadata(file).ok()).map(|m| m.len()).sum();
            Answer::CopiedAll(files.len(), copied.map(|()| size))
        });
    }

    /// The picture on screen, in the size it was recorded in.
    pub(super) fn copy_frame(&mut self, ctx: &Context) {
        let (Some(path), Some(tools)) = (self.current().map(Path::to_path_buf), self.tools.get().cloned()) else { return };
        let at = self.transport.now().position;
        self.ask(ctx, "Copying Frame", move || Answer::CopiedFrame(frame_to_clipboard(&tools, &path, at)));
    }

    // Recycling

    /// Delete: to the Recycle Bin, and on to the clip before it.
    pub(super) fn recycle(&mut self, ctx: &Context) {
        // also one that can't be played
        let failed = self.clip.as_ref().filter(|_| self.error.is_some()).map(|c| c.path.as_path());
        let Some(path) = self.current().or(failed.filter(|path| path.exists())).map(Path::to_path_buf) else { return };
        let next = self.folder.beside(&path, -1).or(self.folder.beside(&path, 1)).map(Path::to_path_buf);
        self.put_away(ctx, path, next);
    }

    /// `path` goes to the Recycle Bin. If it is the open clip, `next` opens in its place.
    pub(super) fn put_away(&mut self, ctx: &Context, path: PathBuf, next: Option<PathBuf>) {
        self.bin(ctx, vec![path], next);
    }

    /// Several clips that are listed somewhere, or one.
    pub(super) fn put_all_away(&mut self, ctx: &Context, files: Vec<PathBuf>) {
        if files.is_empty() {
            return;
        }
        if files.iter().any(|file| in_bin(file)) {
            return self.ask_purge(&files);
        }
        self.step_aside(&files);
        self.picked.clear();
        let open = self.clip.as_ref().map(|c| c.path.clone()).filter(|open| files.contains(open));
        let next = open.and_then(|open| {
            let beside = |by: isize| (1..).map(|n| self.folder.beside(&open, n * by)).take_while(Option::is_some).flatten().find(|path| !files.iter().any(|file| file == path));
            beside(-1).or(beside(1)).map(Path::to_path_buf)
        });
        self.bin(ctx, files, next);
    }

    /// These are about to leave the list. The keyboard goes on from the one that takes their place.
    pub(super) fn step_aside(&mut self, files: &[PathBuf]) {
        // one that is open in the bin leaves the page of that, which is where it leads back to
        let on_page = self.clip.is_none() || files.iter().any(|file| in_bin(file));
        let (list, cursor) = if on_page { (self.start.listed(self.settings.browsing), &mut self.start.cursor) } else { (self.clips.listed(&self.folder), &mut self.clips.cursor) };
        if let Some(at) = cursor.as_ref().filter(|at| files.contains(at)) {
            *cursor = instead(&list, at, files).map(Path::to_path_buf);
            self.start.go = self.clip.is_none() && self.start.near && cursor.is_some();
        }
    }

    fn bin(&mut self, ctx: &Context, files: Vec<PathBuf>, next: Option<PathBuf>) {
        if files.iter().any(|file| in_bin(file)) {
            return self.ask_purge(&files);
        }
        if self.is_busy(&files) {
            return;
        }
        let open = self.part_with(ctx, &files, next);
        let when = Instant::now();
        self.ask(ctx, RECYCLING, move || {
            let recycle = |path: PathBuf| {
                wait_until_free(&path);
                let (was_open, recycled) = (open.as_ref() == Some(&path), shell::trash(&path));
                (path, was_open, recycled)
            };
            Answer::Recycled(when, files.into_iter().map(recycle).collect())
        });
    }

    /// These files are about to go: nobody here has them open from now on, nor lists them. If the open clip is one of them, `next` opens
    /// in its place, or nothing does. Returns that clip.
    fn part_with(&mut self, ctx: &Context, files: &[PathBuf], next: Option<PathBuf>) -> Option<PathBuf> {
        self.folder.leaves(files);
        self.last_cut.take_if(|last| files.contains(&last.file));
        // its picture may be being made just now
        self.peek.let_go();
        self.clips.ask_again();
        self.start.ask_again();
        let open = self.clip.as_ref().map(|c| c.path.clone()).filter(|open| files.contains(open));
        if open.is_some() {
            match next {
                Some(next) => self.pick_up(ctx, &next, true),
                None => self.close(),
            }
        }
        open
    }

    /// A preset that was deleted. Nothing more is said about it unless it stays.
    pub(super) fn recycle_preset(&mut self, ctx: &Context, file: PathBuf) {
        self.ask(ctx, "Deleting", move || Answer::PresetGone(shell::trash(&file).map(drop)));
    }

    /// What Ctrl+Z does.
    pub(super) fn undo_last(&mut self, ctx: &Context) {
        // back before the first mark; and from there to the clip recycled last, even when its folder is empty now
        if !self.undo_trim() && self.trim.take().is_none() {
            self.undo(ctx, None);
        }
    }

    /// Whether that would do anything.
    #[cfg(target_os = "macos")]
    pub(super) fn can_undo(&self) -> bool {
        self.trim.is_some() || !self.past.is_empty() || !self.deeds.0.is_empty() || self.is_undoable_soon(None)
    }

    /// What was recycled, moved, renamed or replaced last is as it was before, or what was asked for then. A clip that was open is
    /// opened again.
    pub(super) fn undo(&mut self, ctx: &Context, which: Option<Instant>) {
        // still being done: it is taken back as soon as it is
        if self.is_undoable_soon(which) {
            return self.undo_next.push(which);
        }
        let Some((when, deed)) = self.deeds.take(which) else { return };
        self.hush();
        self.withdraw(|what| matches!(what, Do::Undo(at) if *at == when));
        match deed {
            Deed::Recycled(all) => {
                let files: Vec<PathBuf> = all.iter().map(|binned| binned.trashed.data().to_path_buf()).filter(|data| data.is_absolute()).collect();
                let wait = self.closed(&files);
                self.ask(ctx, RESTORING, move || {
                    let _ = wait.recv();
                    let restore = |binned: Binned| {
                        wait_until_free(binned.trashed.data());
                        let (restored, left) = bring_back(&binned.trashed);
                        (binned, restored, left)
                    };
                    Answer::Restored(when, all.into_iter().map(restore).collect())
                });
            }
            Deed::Shifted(all) => {
                let back = all.iter().map(|(from, to)| (to.clone(), from.clone())).collect();
                // until it is done: it can't be while somebody has one of them open
                self.deeds.keep(when, Deed::Shifted(all));
                self.shift(ctx, when, Shift::Undo, back);
            }
            Deed::Replaced(all) => self.put_back(ctx, when, all),
        }
    }

    // The Recycle Bin

    /// What is known about a clip that lies there.
    pub(super) fn trashed(&self, file: &Path) -> Option<&Trashed> {
        let open = || self.clip.as_ref().filter(|clip| same_file(&clip.path, file))?.trashed.as_ref();
        self.start.browse.binned().iter().find(|trashed| trashed.data() == file).or_else(open)
    }

    /// The same for several, of which there can be as many as the bin has.
    fn all_trashed(&self, files: &[PathBuf]) -> Vec<Trashed> {
        if let [file] = files {
            return self.trashed(file).cloned().into_iter().collect();
        }
        let files: HashSet<&Path> = files.iter().map(PathBuf::as_path).collect();
        self.start.browse.binned().iter().filter(|trashed| files.contains(trashed.data())).cloned().collect()
    }

    /// Clips go back to where they were, or beside what has their name there by now.
    pub(super) fn restore(&mut self, ctx: &Context, files: &[PathBuf]) {
        let known = self.all_trashed(files).into_iter().filter(|trashed| trashed.file.is_absolute());
        let all: Vec<(PathBuf, Trashed)> = known.map(|trashed| (trashed.data().to_path_buf(), trashed)).collect();
        if all.is_empty() {
            return;
        }
        let files: Vec<PathBuf> = all.iter().map(|(data, _)| data.clone()).collect();
        // what was said last may offer to undo something else
        self.hush();
        self.step_aside(&files);
        self.picked.clear();
        self.folder.leaves(&files);
        self.carry(ctx, Instant::now(), Shift::Restore, all, |_, mut trashed| {
            trashed.file = recoder::unique_path(trashed.file);
            shell::restore(&trashed).map(|()| trashed.file)
        });
    }

    /// Whether to delete these for good is always asked. The answer is about them and nothing else, whatever comes into the bin meanwhile.
    pub(super) fn ask_purge(&mut self, files: &[PathBuf]) {
        self.ask_to_delete(self.all_trashed(files), false);
    }

    /// The same for all that is listed of the bin.
    pub(super) fn ask_empty(&mut self) {
        let all = self.start.browse.binned().iter().filter(|trashed| !self.folder.is_leaving(trashed.data())).cloned().collect();
        self.ask_to_delete(all, true);
    }

    fn ask_to_delete(&mut self, all: Vec<Trashed>, whole: bool) {
        if !all.is_empty() {
            // what was said last may offer to bring the same ones back
            self.hush();
            self.panel = Some(Panel::Purge(all, whole));
        }
    }

    /// The answer was yes.
    pub(super) fn purge(&mut self, ctx: &Context, all: Vec<Trashed>) {
        let files: Vec<PathBuf> = all.iter().map(|trashed| trashed.data().to_path_buf()).collect();
        self.step_aside(&files);
        self.picked.clear();
        self.part_with(ctx, &files, None);
        self.ask(ctx, DELETING[usize::from(files.len() > 1)], move || {
            let purge = |trashed: Trashed| {
                wait_until_free(trashed.data());
                (trashed.data().to_path_buf(), shell::purge(&trashed))
            };
            Answer::Purged(all.into_iter().map(purge).collect())
        });
    }

    // Renaming and moving

    /// A clip or a folder is called something else.
    pub(super) fn rename(&mut self, ctx: &Context, old: PathBuf, new: PathBuf) {
        if new != old {
            self.shift(ctx, Instant::now(), Shift::Rename, vec![(old, new)]);
        }
    }

    /// Clips go into another folder, each under its own name or, if that is taken there, with a number after it.
    pub(super) fn move_clips(&mut self, ctx: &Context, files: Vec<PathBuf>, dir: PathBuf) {
        let files: Vec<_> = files.into_iter().filter(|file| file.parent() != Some(&dir)).collect();
        if files.is_empty() {
            return;
        }
        self.step_aside(&files);
        self.picked.clear();
        self.folder.leaves(&files);
        self.shift(ctx, Instant::now(), Shift::Move, files.into_iter().map(|file| (file, dir.clone())).collect());
    }

    /// Each from where it is to where it is to be, which is a folder for one that is moved.
    fn shift(&mut self, ctx: &Context, when: Instant, shift: Shift, all: Vec<(PathBuf, PathBuf)>) {
        if all.iter().any(|(old, to)| in_bin(old) || in_bin(to)) {
            // it would lose the note that says where it was, or have none
            self.folder.has_left(all.iter().map(|(old, _)| old));
            self.deeds.take(Some(when));
            return self.tell(RESTORE_FIRST);
        }
        self.carry(ctx, when, shift, all, move |old, to| match shift {
            Shift::Move => shell::move_into(old, &to),
            // a folder has to wait for whoever is reading something in it
            _ if old.is_dir() => patiently(|| shell::rename(old, &to)).map(|()| to),
            Shift::Undo => shell::move_to(old, &to).map(|()| to),
            _ => shell::rename(old, &to).map(|()| to),
        });
    }

    /// Whoever has one of these files open here, or one in these folders, closes it. There is an answer once nobody has.
    fn closed(&mut self, files: &[PathBuf]) -> Receiver<()> {
        let open = self.clip.as_ref().map(|c| c.path.clone()).filter(|open| files.iter().any(|file| rebased(open, file, file).is_some()));
        let (closed, wait) = channel();
        self.let_go(open.or(files.first().cloned()).unwrap_or_default(), closed);
        wait
    }

    /// Each of these goes somewhere else, which `go` sees to on another thread: it is told what goes with the file, and tells where that
    /// is then. The open clip comes back from its new place.
    fn carry<T: Send + 'static>(&mut self, ctx: &Context, when: Instant, shift: Shift, all: Vec<(PathBuf, T)>, go: impl Fn(&Path, T) -> Result<PathBuf, String> + Send + 'static) {
        let files: Vec<PathBuf> = all.iter().map(|(old, _)| old.clone()).collect();
        if self.is_busy(&files) {
            self.folder.has_left(&files);
            return;
        }
        let wait = self.closed(&files);
        let what = match shift {
            Shift::Rename => RENAMING,
            Shift::Move => MOVING,
            Shift::Undo => UNDOING,
            Shift::Restore => RESTORING,
        };
        self.ask(ctx, what, move || {
            let _ = wait.recv();
            let go = |(old, with): (PathBuf, T)| {
                wait_until_free(&old);
                let there = go(&old, with);
                (old, there)
            };
            Answer::Shifted(when, shift, all.into_iter().map(go).collect())
        });
    }

    /// The open clip was closed for its file to be moved. It goes on from where that is now, or from where it was if it had to stay.
    pub(super) fn goes_on(&mut self, ctx: &Context, open: &Path, there: Option<&Path>) {
        self.come_back(ctx, open, there, there.is_some(), false);
        // one that couldn't be played was not closed, and has nothing to come back to
        if let Some(there) = there.filter(|_| self.clip.as_ref().is_some_and(|c| c.path == open)) {
            self.open(ctx, there);
        }
    }

    fn shifted(&mut self, ctx: &Context, when: Instant, shift: Shift, all: Vec<(PathBuf, Result<PathBuf, String>)>) {
        self.folder.has_left(all.iter().map(|(old, _)| old));
        let there: Vec<(PathBuf, PathBuf)> = all.iter().filter_map(|(old, new)| Some((old.clone(), new.as_ref().ok()?.clone()))).collect();
        let failed = all.iter().find_map(|(_, new)| new.as_ref().err());
        if shift == Shift::Restore {
            let back = Paths::of(there.iter().map(|(old, _)| old.as_path()));
            self.start.browse.unbinned(&back);
            for (data, now) in &there {
                if let Some((when, was)) = self.deeds.recycled(data) {
                    self.deeds.came_back(when, &was, now);
                }
            }
            let known = self.deeds.forget(&back);
            self.withdraw_undone();
            let stars = Paths::of(known.iter().filter(|known| known.starred).map(|known| known.trashed.data()));
            let mut starred = there.iter().filter(|(old, _)| stars.has(old)).peekable();
            if starred.peek().is_some() {
                starred.for_each(|(_, new)| self.library.star(new, true));
                self.keep_library();
            }
        }
        for (old, new) in &there {
            if matches!(shift, Shift::Rename | Shift::Undo) && self.start.near && self.start.cursor.as_ref() == Some(old) {
                self.start.seek = Some(new.clone());
            }
            // what comes out of the bin has its own name again, and is known by it
            if shift != Shift::Restore && folder::spelled(old) != folder::spelled(new) {
                self.hearing.gone(new);
            }
            self.relocated(old, new);
            self.deeds.follow(old, new);
        }
        // the marks stay with it, and so does the moment it was at
        let open = self.clip.as_ref().map(|c| c.path.clone()).unwrap_or_default();
        match there.iter().find_map(|(old, new)| rebased(&open, old, new)) {
            Some(new) => self.goes_on(ctx, &open, Some(&new)),
            None if all.iter().any(|(old, _)| rebased(&open, old, old).is_some()) => self.goes_on(ctx, &open, None),
            // it may be closed for something else just now
            None => self.look_again(ctx),
        }
        let count = all.len();
        if there.is_empty() {
            self.call_off_undo();
        }
        let dir = || there[0].1.parent().map(dir_name).unwrap_or_default();
        match (shift, failed) {
            (Shift::Rename, None) => self.tell("Renamed"),
            (Shift::Rename, Some(why)) => self.regret("Rename Failed", why),
            (Shift::Undo, None) => self.tell("Undone"),
            (Shift::Undo, Some(why)) => self.regret("Undo Failed", why),
            (Shift::Move, None) => {
                let what = if count == 1 { "Moved".into() } else { format!("{} Moved", clips(count)) };
                self.offer(format!("{what} To {}", dir()), vec![("Undo", Do::Undo(when))]);
            }
            (Shift::Move, Some(why)) if there.is_empty() => self.regret("Move Failed", why),
            (Shift::Move, Some(why)) => self.offer(format!("{} Of {count} Moved: {why}", there.len()), vec![("Undo", Do::Undo(when))]),
            (Shift::Restore, None) if count == 1 => self.tell(format!("Restored To {}", dir())),
            (Shift::Restore, None) => self.tell(format!("{} Restored", clips(count))),
            (Shift::Restore, Some(why)) if there.is_empty() => self.regret(NOT_RESTORED, why),
            (Shift::Restore, Some(why)) => self.regret(&format!("{} Of {count} Restored", there.len()), why),
        }
        if matches!(shift, Shift::Rename | Shift::Move) && !there.is_empty() {
            self.deeds.keep(when, Deed::Shifted(there));
        } else if let (Shift::Undo, Some((_, Deed::Shifted(mut left)))) = (shift, self.deeds.take(Some(when))) {
            // whatever else is in the way would stay there, and then no older deed could ever be taken back
            left.retain(|(_, to)| all.iter().any(|(old, new)| old == to && new.as_ref().is_err_and(|why| why == IN_USE)));
            if !left.is_empty() {
                self.deeds.keep(when, Deed::Shifted(left));
            }
        }
    }

    /// Whatever is known here about a file or a folder goes along with it.
    pub(super) fn relocated(&mut self, old: &Path, new: &Path) {
        self.picked.renamed(old, new);
        self.clips.renamed(old, new);
        self.start.renamed(old, new);
        self.hearing.moved(old, new);
        if in_bin(old) {
            // nobody else remembers a file by the name it has there
            return;
        }
        for file in self.last_cut.iter_mut().flat_map(|cut| [&mut cut.file, &mut cut.source]) {
            rebased(file, old, new).into_iter().for_each(|there| *file = there);
        }
        for dir in [&mut self.settings.export_folder, &mut self.settings.directory].into_iter().flatten() {
            rebased(dir, old, new).into_iter().for_each(|there| *dir = there);
        }
        if let Some(there) = rebased(Path::new(&self.settings.last_folder), old, new) {
            self.settings.last_folder = there.to_string_lossy().into_owned();
        }
        for piece in &mut self.pieces {
            rebased(&piece.source, old, new).into_iter().for_each(|there| piece.source = there);
        }
        self.watched.moved(old, new);
        self.dialog_follows(old, new);
        self.offers_follow(old, new);
        if self.library.moved(old, new) {
            self.keep_library();
        }
    }

    pub(super) fn make_folder(&mut self, ctx: &Context, dir: PathBuf) {
        self.ask(ctx, "Creating Folder", move || {
            let made = std::fs::create_dir(&dir).map_err(|e| shell::why(&e));
            Answer::Made(dir, made)
        });
    }

    // Uploads

    pub(super) fn delete_upload(&mut self, ctx: &Context, url: String) {
        let userhash = self.settings.catbox_userhash.clone();
        self.ask(ctx, "Deleting", move || {
            let deleted = upload::delete(&url, &userhash);
            Answer::Unshared(url, deleted)
        });
    }

    pub(super) fn forget_upload(&mut self, url: &str) {
        self.shared.retain(|s| s.url != url);
        self.save_uploads();
    }
}

/// Out of the bin again, and where it is then. If it can't, also whether it can be tried once more: not if somebody else has emptied the
/// bin, but a drive that isn't there may come back.
fn bring_back(trashed: &Trashed) -> (Result<PathBuf, String>, bool) {
    // the original it had replaced may have its name again: then it goes beside that. This would be in the way of every older deed otherwise
    let mut there = trashed.clone();
    there.file = recoder::unique_path(there.file);
    let restored = shell::restore(&there).map(|()| there.file);
    let failed = restored.is_err();
    if failed && trashed.is_gone() { (Err(format!("Not In {BIN}")), false) } else { (restored, failed) }
}

/// Until it works, or has been in the way of somebody for too long.
fn patiently(mut attempt: impl FnMut() -> Result<(), String>) -> Result<(), String> {
    let until = Instant::now() + Duration::from_secs(3);
    loop {
        let result = attempt();
        if result.is_ok() || Instant::now() >= until {
            return result;
        }
        thread::sleep(Duration::from_millis(50));
    }
}

fn frame_to_clipboard(tools: &Tools, path: &Path, at: f64) -> Result<[u32; 2], String> {
    let picture = recoder::grab_frame(tools, &recoder::probe(tools, path)?, at)?;
    let size = [picture.width, picture.height];
    let image = ColorImage::from_rgba_unmultiplied(size.map(|n| n as usize), &picture.rgba);
    clipboard(|| shell::copy_image(&image)).map(|()| size)
}

/// What is held over the window, and so what dropping it would do.
pub enum Dropped {
    Clip,
    Folder,
    Subtitles,
    /// subtitles too, but nothing is open that they could go with
    Early,
    Else,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_next_clip_that_stays_takes_the_place() {
        let list = ["a", "b", "c", "d"].map(|name| Entry { path: name.into(), made: std::time::SystemTime::now(), size: 0 });
        let gone = |names: &[&str]| names.iter().map(PathBuf::from).collect::<Vec<_>>();
        assert_eq!(instead(&list, Path::new("b"), &gone(&["b", "c"])), Some(Path::new("d")));
        assert_eq!(instead(&list, Path::new("c"), &gone(&["c", "d"])), Some(Path::new("b")));
        assert_eq!(instead(&list, Path::new("a"), &gone(&["a", "b", "c", "d"])), None);
        assert_eq!(instead(&list, Path::new("x"), &gone(&["x"])), None);
    }

    #[test]
    fn a_film_counts_more_than_what_came_with_it() {
        let of = |names: &[&str]| chief(&names.iter().map(PathBuf::from).collect::<Vec<_>>()).map(|file| file.display().to_string()).unwrap_or_default();
        assert_eq!(of(&["cover.jpg", "Film.srt", "Film.mkv"]), "Film.mkv");
        assert_eq!(of(&["Film.nfo", "readme.txt", "Film.srt"]), "Film.srt");
        assert_eq!((of(&["Folder", "readme.txt"]), of(&[])), ("Folder".into(), String::new()));
        let folder = std::env::temp_dir().display().to_string();
        assert_eq!((of(&["Film.srt", &folder]), of(&["Film.srt", &folder, "Film.mkv"])), (folder.clone(), "Film.mkv".into()));
    }

    #[test]
    fn subtitles_in_two_files_are_known_by_the_one_that_has_the_times() {
        let dir = std::env::temp_dir().join(format!("mvp-next-whole-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for (name, index) in [("a.sub", "a.idx"), ("B.SUB", "B.IDX")] {
            assert_eq!(whole(dir.join(name)), dir.join(name), "alone");
            std::fs::write(dir.join(index), "x").unwrap();
            assert_eq!(whole(dir.join(name)), dir.join(index));
            assert!(is_half(Path::new(name)) && !is_half(Path::new(index)));
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn what_was_asked_for_last_is_taken_back_first() {
        let mut deeds = Deeds::new();
        let (first, second) = (Instant::now(), Instant::now() + Duration::from_millis(5));
        deeds.keep(second, Deed::Shifted(vec![("b".into(), "c".into())]));
        deeds.keep(first, Deed::Recycled(Vec::new()));
        assert!(matches!(deeds.take(None), Some((when, Deed::Shifted(_))) if when == second));
        // the button of an earlier one is about that one
        deeds.keep(second, Deed::Shifted(Vec::new()));
        assert!(matches!(deeds.take(Some(first)), Some((_, Deed::Recycled(_)))) && !deeds.has(first) && deeds.has(second));
        assert!(deeds.take(Some(first)).is_none(), "and about none once that is taken back");
    }

    #[test]
    fn clips_that_are_replaced_in_one_go_are_taken_back_in_one() {
        let mut deeds = Deeds::new();
        let (all, one) = (Instant::now(), Instant::now() + Duration::from_millis(5));
        deeds.keep(all, Deed::Replaced(vec![Replaced::of("a")]));
        deeds.keep(one, Deed::Replaced(vec![Replaced::of("x")]));
        // it took longer than what was asked for later
        deeds.keep(all, Deed::Replaced(vec![Replaced::of("b")]));
        deeds.follow(Path::new("b"), Path::new("c"));
        assert!(deeds.is_replaced(None) && deeds.is_replaced(Some(all)));
        let mut last = || match deeds.take(None) {
            Some((_, Deed::Replaced(all))) => all.iter().map(|replaced| replaced.back.there.display().to_string()).collect::<Vec<_>>(),
            _ => Vec::new(),
        };
        assert_eq!([last(), last(), last()], [vec!["x".to_owned()], vec!["a".into(), "c".into()], Vec::new()]);
    }

    #[test]
    fn what_left_the_bin_some_other_way_is_not_in_the_way_of_undo() {
        let mut deeds = Deeds::new();
        let place = |name: &str| std::env::temp_dir().join(folder::bin()).join(name);
        let binned = |name: &str, starred| Binned { trashed: Trashed::at(Path::new("clip.mp4"), &place(name)), was_open: false, starred };
        let when = [0, 1, 2, 3].map(|n| Instant::now() + Duration::from_millis(n));
        deeds.keep(when[0], Deed::Shifted(vec![("a".into(), "b".into())]));
        deeds.keep(when[1], Deed::Recycled(vec![binned("1.mp4", false), binned("2.mp4", true), binned("3.mp4", false)]));
        deeds.keep(when[2], Deed::Recycled(vec![binned("4.mp4", false)]));
        let mut forget = |names: &[&str]| deeds.forget(&Paths::of(names.iter().map(|name| place(name)).collect::<Vec<_>>().iter().map(PathBuf::as_path)));
        assert!(forget(&["5.mp4"]).is_empty());
        let known = forget(&["4.mp4", "2.mp4", "5.mp4"]);
        assert_eq!(known.iter().map(|known| (known.trashed.data(), known.starred)).collect::<Vec<_>>(), [(place("2.mp4").as_path(), true), (place("4.mp4").as_path(), false)]);
        assert!(!deeds.has(when[2]) && deeds.has(when[1]), "nothing is left of the one");
        // the others of the same deed come back together, and what was done before comes next
        assert!(matches!(deeds.take(None), Some((at, Deed::Recycled(left))) if at == when[1] && left.len() == 2));
        assert!(matches!(deeds.take(None), Some((_, Deed::Shifted(_)))));
        // the original of something that has replaced it
        deeds.keep(when[3], Deed::Replaced(vec![Replaced::of("x")]));
        assert!(deeds.forget(&Paths::of([place("1.mp4").as_path()])).is_empty() && deeds.has(when[3]));
        assert!(deeds.forget(&Paths::of([Path::new("bin")])).is_empty() && !deeds.has(when[3]));
    }

    #[test]
    fn a_clip_that_came_back_under_another_name_gets_its_first_one_back() {
        let when: Vec<Instant> = (0..5).map(|n| Instant::now() + Duration::from_millis(n)).collect();
        let shifted = |from: &str, to: &str| Deed::Shifted(vec![("x".into(), "y".into()), (from.into(), to.into())]);
        let left = |deeds: &mut Deeds| match deeds.take(None) {
            Some((_, Deed::Shifted(all))) => all.iter().map(|(from, to)| format!("{} {}", from.display(), to.display())).collect::<Vec<_>>().join(", "),
            _ => String::new(),
        };
        // an earlier one had the name before, and what is called that by now has nothing to do with either
        let mut deeds = Deeds::new();
        deeds.keep(when[0], shifted("a", "clip"));
        deeds.keep(when[1], shifted("b", "clip"));
        deeds.keep(when[3], shifted("c", "clip"));
        deeds.came_back(when[2], Path::new("clip"), Path::new("clip (2)"));
        assert_eq!([left(&mut deeds), left(&mut deeds), left(&mut deeds)], ["x y, c clip", "x y, b clip (2)", "x y, a clip"]);
        // the one that was renamed had another name again before this one came
        deeds.keep(when[0], shifted("a", "clip"));
        deeds.keep(when[1], shifted("clip", "d"));
        deeds.came_back(when[2], Path::new("clip"), Path::new("clip (2)"));
        assert_eq!([left(&mut deeds), left(&mut deeds)], ["x y, clip d", "x y, a clip"]);
        // as the bin has it
        let trashed = Trashed::at(Path::new("clip"), Path::new("$R1"));
        deeds.keep(when[4], Deed::Recycled(vec![Binned { trashed, was_open: false, starred: false }]));
        assert_eq!((deeds.recycled(Path::new("$R1")), deeds.recycled(Path::new("clip"))), (Some((when[4], "clip".into())), None));
    }

    #[test]
    fn an_undo_waits_for_clips_and_for_nothing_else() {
        assert!(DELETING.iter().chain(&[RECYCLING, RESTORING, MOVING]).all(|what| is_about_clips(what)));
        // a preset, or an upload
        assert!(!is_about_clips("Deleting") && !is_about_clips("Copying"));
    }

    #[test]
    fn a_clip_that_did_not_come_back_can_be_asked_for_again_unless_it_is_gone() {
        // somebody else has emptied the bin
        let temp = std::env::temp_dir();
        let top = if cfg!(windows) { temp.ancestors().last().unwrap() } else { &temp };
        let emptied = Trashed::at(&temp.join("clip.mp4"), &top.join(folder::bin()).join("mvp-emptied.mp4"));
        assert_eq!(bring_back(&emptied), (Err(format!("Not In {BIN}")), false));
        // the drive was pulled out, and comes back with everything on it
        let bin = if cfg!(windows) { "$RECYCLE.BIN/S-1-5-21" } else if cfg!(target_os = "macos") { ".Trashes/501" } else { ".Trash-1000/files" };
        let letters = || ('A'..='Z').rev().map(|letter| PathBuf::from(format!("{letter}:\\"))).find(|drive| !drive.exists()).unwrap();
        let drive = if cfg!(windows) { letters() } else { "/Volumes/nowhere".into() };
        assert_eq!(bring_back(&Trashed::at(&drive.join("clip.mp4"), &drive.join(bin).join("clip.mp4"))), (Err("Drive Not Found".into()), true));
    }

    #[cfg(windows)]
    #[test]
    fn a_clip_whose_name_is_taken_by_then_comes_back_beside_that() {
        let dir = std::env::temp_dir().join(format!("mvp-beside-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("clip.mp4");
        std::fs::write(&file, "deleted").unwrap();
        let trashed = shell::trash(&file).unwrap().expect("this drive has a Recycle Bin");
        std::fs::write(&file, "the original").unwrap();
        let beside = dir.join("clip (2).mp4");
        assert_eq!(bring_back(&trashed), (Ok(beside.clone()), false));
        let read = |file: &Path| std::fs::read_to_string(file).unwrap();
        assert_eq!([read(&beside), read(&file)], ["deleted", "the original"]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn waits_for_whoever_has_the_file_and_no_longer() {
        use std::os::windows::fs::OpenOptionsExt;
        let file = std::env::temp_dir().join(format!("mvp-free-{}.tmp", std::process::id()));
        std::fs::write(&file, "x").unwrap();
        // shares everything but deleting, as ffmpeg does
        let held = std::fs::OpenOptions::new().read(true).share_mode(3).open(&file).unwrap();
        let since = Instant::now();
        let reader = thread::spawn(move || {
            thread::sleep(Duration::from_millis(120));
            drop(held);
        });
        wait_until_free(&file);
        assert!(since.elapsed() >= Duration::from_millis(100), "did not wait");
        reader.join().unwrap();
        let since = Instant::now();
        wait_until_free(&file);
        std::fs::remove_file(&file).unwrap();
        wait_until_free(&file);
        assert!(since.elapsed() < Duration::from_millis(100), "waited for nobody");
    }
}
