//! The clips as files: choosing one, dropping one on the window, copying, recycling and bringing back. Whatever Windows or
//! a disk may take its time over is done on another thread, and its answer taken up here.

use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};

use eframe::egui::{self, vec2, ColorImage, Context, Id, Order, Rect, Stroke, StrokeKind};

use recoder::Tools;

use super::jobs::Do;
use super::sound::Heard;
use super::{Facts, Player};
use crate::shell::{self, Trashed};
use crate::theme::{self, T1, T2};
use crate::{folder, motion, mpv, panels, upload};

/// What Windows' own dialog was opened for.
pub enum Purpose {
    Open,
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
    /// Whether it was the open clip. None: it was deleted for good, because Windows has no bin for it and asked
    Recycled(Instant, PathBuf, bool, Result<Option<Trashed>, String>),
    Restored(Binned, Result<(), String>),
    /// from this name to that one
    Renamed(PathBuf, PathBuf, Result<(), String>),
    PresetGone(Result<(), String>),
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
pub struct Binned {
    when: Instant,
    trashed: Trashed,
    /// it was the open one: brought back, it is opened again
    was_open: bool,
}

const RECYCLING: &str = "Recycling";

/// Whatever is there by then needs no word that it is on its way.
pub const SOON: Duration = Duration::from_millis(300);

/// Wait until the file can be moved: until everybody who had it open lets that happen. That may be mpv still closing it,
/// or an ffmpeg that was reading its sound.
pub fn wait_until_free(file: &Path) {
    const DELETE: u32 = 0x1_0000;
    const IN_USE: i32 = 32;
    let until = Instant::now() + Duration::from_secs(3);
    let in_use = || std::fs::OpenOptions::new().access_mode(DELETE).open(file).is_err_and(|e| e.raw_os_error() == Some(IN_USE));
    while in_use() && Instant::now() < until {
        thread::sleep(Duration::from_millis(10));
    }
}

/// The clipboard belongs to whoever sits at the computer: a player under test leaves it alone.
pub fn clipboard(fill: impl FnOnce() -> Result<(), String>) -> Result<(), String> {
    if cfg!(feature = "robot") { Ok(()) } else { fill() }
}

impl Player {
    pub(super) fn ask(&mut self, ctx: &Context, what: &'static str, work: impl FnOnce() -> Answer + Send + 'static) {
        self.asked.push(Asked { rx: shell::on_thread(ctx, work), what, since: Instant::now() });
        ctx.request_repaint_after(SOON + Duration::from_millis(1));
    }

    /// Take up what has been answered since the last frame. Also runs while the window is minimised.
    pub(super) fn answers(&mut self, ctx: &Context) {
        match self.picker.chosen() {
            Some((Purpose::Open, path)) => self.open(ctx, &path),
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
        if self.undo_next && !self.is_recycling() {
            self.undo_recycle(ctx);
        }
    }

    fn is_recycling(&self) -> bool {
        self.asked.iter().any(|asked| asked.what == RECYCLING)
    }

    fn answer(&mut self, ctx: &Context, answer: Answer) {
        match answer {
            Answer::First(Some(path)) => self.open(ctx, &path),
            Answer::First(None) | Answer::Newest(None) => self.tell("No videos"),
            Answer::Newest(Some(path)) if self.clip.as_ref().is_some_and(|c| c.path == path) => {
                let now = ctx.input(|i| i.time);
                self.say("Newest clip".into(), now);
            }
            Answer::Newest(Some(path)) => self.open(ctx, &path),
            Answer::Copied(path, heard, Ok(size)) => {
                let text = format!("Copied · {}", recoder::human_size(size));
                if size > self.settings.fit_mb * 1_000_000 {
                    self.offer(text, vec![("Fit", Do::Fit(path, heard))]);
                } else {
                    self.tell(text);
                }
            }
            Answer::Copied(_, _, Err(why)) => self.regret("Copy failed", &why),
            Answer::CopiedFrame(Ok([w, h])) => self.tell(format!("Frame copied · {w} × {h}")),
            Answer::CopiedFrame(Err(why)) => self.regret("Copy failed", &why),
            Answer::Recycled(when, path, was_open, result) => {
                self.folder.has_left(&path);
                self.look_again(ctx);
                // there is nothing to bring back of what is still there, or gone for good
                self.undo_next &= matches!(result, Ok(Some(_)));
                match result {
                    Ok(Some(trashed)) => {
                        self.keep_trashed(Binned { when, trashed, was_open });
                        self.offer("Moved to Recycle Bin", vec![("Undo", Do::Undo)]);
                    }
                    Ok(None) => self.tell("Deleted"),
                    Err(why) if why == "Cancelled" => self.tell(why),
                    Err(why) => self.regret("Recycling failed", &why),
                }
            }
            Answer::Restored(binned, Ok(())) => {
                if binned.was_open {
                    self.open(ctx, &binned.trashed.file);
                } else {
                    self.look_again(ctx);
                }
                self.tell("Restored");
            }
            Answer::Restored(binned, Err(why)) => {
                self.keep_trashed(binned);
                self.regret("Restoring failed", &why);
            }
            Answer::Renamed(old, new, result) => {
                // the marks stay with it, and so does the moment it was at
                self.come_back(ctx, &old, Some(&new), result.is_ok(), false);
                match result {
                    Ok(()) => {
                        for file in self.last_cut.iter_mut().flat_map(|cut| [&mut cut.file, &mut cut.source]).filter(|file| **file == old) {
                            file.clone_from(&new);
                        }
                        // one that couldn't be played was not closed, and has nothing to come back to
                        if self.clip.as_ref().is_some_and(|c| c.path == old) {
                            self.open(ctx, &new);
                        }
                        self.clips.renamed(&old, &new);
                        self.start.renamed(&old, &new);
                        self.tell("Renamed");
                    }
                    Err(why) => self.regret("Rename failed", &why),
                }
            }
            Answer::PresetGone(Ok(())) => {}
            Answer::PresetGone(Err(why)) => self.regret("Preset not deleted", &why),
            Answer::Unshared(url, Ok(())) => {
                self.forget_upload(&url);
                self.tell("Deleted from Catbox");
            }
            // it may have been uploaded without the account, or be gone already
            Answer::Unshared(url, Err(why)) => self.offer(format!("Delete failed: {why}"), vec![("Forget", Do::Forget(url))]),
        }
    }

    // Choosing

    pub(super) fn pick_file(&mut self, ctx: &Context) {
        if cfg!(feature = "robot") {
            return self.tell("Open dialog");
        }
        let folder = Some(Path::new(&self.settings.last_folder)).filter(|f| !f.as_os_str().is_empty());
        self.picker.video(ctx, Purpose::Open, folder);
    }

    /// Which directory the start screen shows.
    pub(super) fn pick_directory(&mut self, ctx: &Context) {
        if cfg!(feature = "robot") {
            return self.tell("Directory dialog");
        }
        self.picker.folder(ctx, Purpose::Directory, self.directory().as_deref());
    }

    /// Where clips are saved from now on.
    pub(super) fn pick_clip_folder(&mut self, ctx: &Context) {
        if cfg!(feature = "robot") {
            return self.tell("Folder dialog");
        }
        let own = self.clip.as_ref().and_then(|c| c.path.parent());
        self.picker.folder(ctx, Purpose::ClipFolder, self.settings.export_folder.as_deref().or(own));
    }

    /// Something dropped on the window: a video, a folder of them, or subtitles for the one that is open.
    pub(super) fn take_drop(&mut self, ctx: &Context) {
        if let Some(path) = self.native.dropped().and_then(|files| files.paths.into_iter().next()) {
            self.dropped(ctx, path);
        }
    }

    pub(super) fn dropped(&mut self, ctx: &Context, path: PathBuf) {
        self.panel = None;
        match self.kind_of(&path) {
            Dropped::Folder | Dropped::Clip => self.take_in(ctx, path),
            Dropped::Subtitles => self.add_subtitles(&path),
            Dropped::Else => self.tell("Not a video"),
        }
    }

    /// A file, or a folder in the place of its first video.
    pub(super) fn take_in(&mut self, ctx: &Context, path: PathBuf) {
        if !folder::can_play(&path) && path.is_dir() {
            self.ask(ctx, "Opening", move || Answer::First(folder::first_in(&path)));
        } else {
            self.open(ctx, &path);
        }
    }

    fn kind_of(&self, path: &Path) -> Dropped {
        let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
        if mpv::SUBTITLES.contains(&ext.as_str()) && self.transport.now().loaded {
            Dropped::Subtitles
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
        let held = self.native.held().and_then(|files| files.paths.into_iter().next());
        #[cfg(feature = "robot")]
        let held = held.or_else(|| self.robot.as_ref()?.held.clone());
        let shown = motion::fade(ctx, Id::unique("drop"), held.is_some(), 0.12, 0.12);
        if let Some(path) = held.filter(|path| self.held.as_ref().is_none_or(|(known, _)| known != path)) {
            let kind = self.kind_of(&path);
            self.held = Some((path, kind));
        }
        if shown <= 0.0 {
            self.held = None;
            return;
        }
        let Some((_, kind)) = &self.held else { return };
        let (says, taken) = match kind {
            Dropped::Clip | Dropped::Folder => ("Drop to play", true),
            Dropped::Subtitles => ("Drop to add subtitles", true),
            Dropped::Else => ("Not a video", false),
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
        self.ask(ctx, "Copying", move || {
            let copied = clipboard(|| shell::copy_file(&path));
            let size = std::fs::metadata(&path).map_or(0, |m| m.len());
            Answer::Copied(path, heard, copied.map(|()| size))
        });
    }

    /// The picture on screen, in the size it was recorded in.
    pub(super) fn copy_frame(&mut self, ctx: &Context) {
        let (Some(path), Some(tools)) = (self.current().map(Path::to_path_buf), self.tools.get().cloned()) else { return };
        let at = self.transport.now().position;
        self.ask(ctx, "Copying frame", move || Answer::CopiedFrame(frame_to_clipboard(&tools, &path, at)));
    }

    // Recycling

    /// Delete: to the Recycle Bin, and on to the next clip.
    pub(super) fn recycle(&mut self, ctx: &Context) {
        // also one that can't be played
        let failed = self.clip.as_ref().filter(|_| self.error.is_some()).map(|c| c.path.as_path());
        let Some(path) = self.current().or(failed.filter(|path| path.exists())).map(Path::to_path_buf) else { return };
        let next = self.folder.beside(&path, 1).or(self.folder.beside(&path, -1)).map(Path::to_path_buf);
        self.put_away(ctx, path, next);
    }

    /// `path` goes to the Recycle Bin. If it is the open clip, `next` opens in its place.
    pub(super) fn put_away(&mut self, ctx: &Context, path: PathBuf, next: Option<PathBuf>) {
        self.folder.leaves(&path);
        self.last_cut.take_if(|last| last.file == path);
        // its picture may be being made just now
        self.peek.let_go();
        self.clips.ask_again();
        self.start.ask_again();
        let was_open = self.clip.as_ref().is_some_and(|c| c.path == path);
        if was_open {
            let now = self.transport.now();
            match next {
                // playing or paused, as it was
                Some(next) => self.load(ctx, &next, 0.0, !now.paused || now.ended || self.error.is_some()),
                None => self.close(),
            }
        }
        let when = Instant::now();
        self.ask(ctx, RECYCLING, move || {
            wait_until_free(&path);
            let recycled = shell::trash(&path);
            Answer::Recycled(when, path, was_open, recycled)
        });
    }

    /// A preset that was deleted. Nothing more is said about it unless it stays.
    pub(super) fn recycle_preset(&mut self, ctx: &Context, file: PathBuf) {
        self.ask(ctx, "Deleting", move || Answer::PresetGone(shell::trash(&file).map(drop)));
    }

    /// In the order in which they were deleted, which isn't always the one in which they arrive.
    fn keep_trashed(&mut self, binned: Binned) {
        self.trashed.push(binned);
        self.trashed.sort_by_key(|binned| binned.when);
    }

    /// The clip recycled last comes back, and is opened if it was open.
    pub(super) fn undo_recycle(&mut self, ctx: &Context) {
        // the last one is still on its way there: it comes back as soon as it has arrived
        self.undo_next = self.is_recycling();
        if self.undo_next {
            return;
        }
        let Some(binned) = self.trashed.pop() else { return };
        self.toast = None;
        self.ask(ctx, "Restoring", move || {
            let restored = shell::restore(&binned.trashed);
            Answer::Restored(binned, restored)
        });
    }

    // Renaming

    /// `name` is what it is to be called, without the extension.
    pub(super) fn rename(&mut self, ctx: &Context, file: &Path, name: &str) {
        let (old, new) = (file.to_path_buf(), panels::renamed(file, name));
        if new == old {
            return;
        }
        // whoever has it open here closes it first, and the open clip comes back under its new name
        let (closed, wait) = channel();
        self.let_go(old.clone(), closed);
        self.ask(ctx, "Renaming", move || {
            let _ = wait.recv();
            let renamed = shell::rename(&old, &new);
            Answer::Renamed(old, new, renamed)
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
    Else,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waits_for_whoever_has_the_file_and_no_longer() {
        let file = std::env::temp_dir().join(format!("mvp-next-free-{}.tmp", std::process::id()));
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
