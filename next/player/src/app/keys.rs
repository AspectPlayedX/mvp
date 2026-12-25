//! What the keys, the wheel and the mouse's side buttons do. Only asked while no menu and no dialog is open: those have
//! the keys to themselves.

use std::path::PathBuf;

use eframe::egui::{self, Context, EventFilter, FocusDirection, Id, Key, Modifiers, PointerButton};

use super::files::{Answer, RESTORE_FIRST};
use super::shelf::Far;
use super::{dialogs::Panel, sound, Facts, Player};
use crate::chrome::speed_text;
use crate::features::Feature;
use crate::folder;
use crate::input::{fresh, fresh_with, repeated, repeated_with, throws_away, wheel};
use crate::mpv::Kind;
use crate::transport::Now;
use crate::trim::Trim;

/// An arrow key held for so long glides through the clip instead of jumping again and again.
const HOLD: f64 = 0.35;
/// Ctrl and an arrow go on to the next clip when pressed again this soon.
const AGAIN: f64 = 0.4;
/// Seconds the length in the trim row says that the marks are too close together.
const TOO_SHORT: f64 = 1.5;

/// Seconds an arrow key goes: a third of a replay at once would be past the moment.
fn step(duration: f64) -> f64 {
    if duration < 60.0 { 1.0 } else { 5.0 }
}

#[derive(Clone, Copy)]
pub struct Glide {
    forward: bool,
    since: f64,
    last: f64,
    pub moving: bool,
}

const ARROWS: [(Key, Key, FocusDirection); 4] = [
    (Key::W, Key::ArrowUp, FocusDirection::Up),
    (Key::A, Key::ArrowLeft, FocusDirection::Left),
    (Key::S, Key::ArrowDown, FocusDirection::Down),
    (Key::D, Key::ArrowRight, FocusDirection::Right),
];

impl Player {
    pub(super) fn keys(&mut self, ctx: &Context, f: &Facts) {
        if self.naming.is_some() || ctx.text_edit_focused() {
            // they are letters now
            return;
        }
        let pressed = |key| fresh(ctx, key);
        if self.clip.is_none() {
            self.page_keys(ctx, f);
        } else if self.clips.is_open() && self.trim.is_none() {
            self.list_keys(ctx, f);
        }
        self.ring(ctx, f);
        if pressed(Key::F1) {
            self.panel = Some(Panel::Shortcuts);
        }
        if cfg!(target_os = "macos") && fresh_with(ctx, Modifiers::COMMAND, Key::Comma) {
            self.show_settings(ctx);
        }
        if pressed(Key::F) || pressed(Key::F11) || fresh_with(ctx, Modifiers::ALT, Key::Enter) {
            self.toggle_fullscreen(ctx, f);
        }
        // egui has already taken the ring away. On a clip it goes first; on the page it is where the keyboard is, and that
        // is given up last
        // while clips are being pulled it is for those
        if self.pull.is_none() && pressed(Key::Escape) && (self.clip.is_none() || !self.ringed) && !self.back(ctx, f) {
            self.start.near = false;
        }
        self.ringed = ctx.memory(|m| m.focused()).is_some();
        if self.clip.is_some() && pressed(Key::F2) {
            self.start_naming();
        }
        if let Some(file) = self.clip.as_ref().map(|c| c.path.clone()).filter(|_| pressed(Key::B)) {
            self.star(&[file], f.now);
        }
        if let Some(file) = self.clip.as_ref().map(|c| c.path.clone()).filter(|file| folder::in_bin(file) && pressed(Key::R)) {
            return self.restore(ctx, &[file]);
        }
        if fresh_with(ctx, Modifiers::CTRL, Key::O) || (self.trim.is_none() && pressed(Key::O)) {
            self.pick_file(ctx);
        }
        if fresh_with(ctx, Modifiers::CTRL, Key::Z) && !self.undo_trim() {
            // back before the first mark; and from there to the clip recycled last, even when its folder is empty now
            if self.trim.take().is_none() {
                self.undo(ctx, None);
            }
        }
        let now = self.transport.now();
        // these don't wait for a clip that is still on its way: it then opens paused, or muted
        if now.loaded || self.transport.is_opening() {
            if (!self.ringed && pressed(Key::Space)) || pressed(Key::K) || pressed(Key::MediaPlayPause) {
                self.transport.play_pause();
                self.wake.show_row(f.now);
            }
            let louder = repeated(ctx, Key::ArrowUp) as f64 - repeated(ctx, Key::ArrowDown) as f64 + if self.clips.is_under(f.pointer) { 0.0 } else { f64::from(wheel(ctx)) };
            if louder != 0.0 {
                self.transport.change_volume(louder);
                self.show_volume(f.now);
            }
            if pressed(Key::M) {
                self.transport.toggle_mute();
                self.show_volume(f.now);
            }
        }
        if !now.loaded {
            self.glide = None;
            if self.clip.is_none() {
                self.directory_keys(ctx);
            }
            // past a clip that can't be played, or one that is still on its way
            self.go_on(ctx, f);
            return self.folder_keys(ctx, f.now);
        }

        self.arrows(ctx, f);
        let (back, on) = (repeated(ctx, Key::Comma), repeated(ctx, Key::Period));
        if back + on > 0 {
            (0..back).for_each(|_| self.transport.step(false));
            (0..on).for_each(|_| self.transport.step(true));
            self.marked = false;
            self.show_time(f.now);
        }
        for (key, up) in [(Key::J, false), (Key::L, true)] {
            if pressed(key) {
                let speed = self.transport.change_speed(up);
                self.say(speed_text(speed), f.now);
            }
        }
        if pressed(Key::A) {
            self.next_audio(f.now);
        }
        if pressed(Key::S) {
            self.next_subtitles(f.now);
        }
        if self.settings.features.has(Feature::Gif) && pressed(Key::G) {
            match &self.clip {
                Some(clip) if folder::in_bin(&clip.path) => self.say(RESTORE_FIRST.into(), f.now),
                _ => self.open_gif(ctx, f.now),
            }
        }
        self.copy_keys(ctx, &now, f.now);
        if self.trim.is_some() {
            self.trim_keys(ctx, f);
        } else {
            self.folder_keys(ctx, f.now);
            if !self.ringed && pressed(Key::Enter) {
                self.toggle_fullscreen(ctx, f);
            }
            if self.settings.features.has(Feature::Trim) && (pressed(Key::T) || pressed(Key::I)) {
                self.start_marking(&now, f.now);
            }
        }
    }

    /// On the start page: W, A, S and D as well as the arrow keys go from one clip or folder to the next, and Enter opens
    /// what has the focus.
    fn page_keys(&mut self, ctx: &Context, f: &Facts) {
        let nowhere = ctx.memory(|m| m.focused()).is_none();
        // egui would take whatever is nearest, wherever that is
        let in_bar = ctx.memory(|m| m.focused()).and_then(|id| self.beside_in_bar(id));
        let near = self.start.near && !nowhere && in_bar.is_none();
        let mut moves = false;
        for (letter, arrow, way) in ARROWS {
            // only looked at: egui goes by them as well
            let mut goes = ctx.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Key { key, pressed: true, modifiers, .. } if *key == arrow && !modifiers.any())));
            if repeated(ctx, letter) > 0 {
                goes = true;
                ctx.memory_mut(|m| m.move_focus(way));
            }
            let extends = [letter, arrow].into_iter().any(|key| repeated_with(ctx, Modifiers::SHIFT, key) > 0);
            if extends {
                goes = true;
                let at = self.start.aim.as_ref().filter(|(_, folder)| !folder && !nowhere).map(|(path, _)| path.clone());
                self.picked.extend_from(at.as_deref());
                ctx.memory_mut(|m| m.move_focus(way));
            } else if goes {
                self.picked.stop_extending();
            }
            if goes && near {
                self.start.way = Some(way);
                ctx.memory_mut(|m| m.move_focus(FocusDirection::None));
            }
            if let Some([left, right]) = in_bar.filter(|_| goes) {
                ctx.memory_mut(|m| m.move_focus(FocusDirection::None));
                let to = match way {
                    FocusDirection::Left => left,
                    FocusDirection::Right => right,
                    FocusDirection::Down => {
                        self.start.go = true;
                        None
                    }
                    _ => None,
                };
                to.into_iter().for_each(|id| ctx.memory_mut(|m| m.request_focus(id)));
            }
            moves |= goes;
        }
        if moves && nowhere {
            self.start.go = true;
            ctx.memory_mut(|m| m.move_focus(FocusDirection::None));
        }
        for (key, far) in [(Key::PageUp, Far::Pages(-1.0)), (Key::PageDown, Far::Pages(1.0)), (Key::Home, Far::Top), (Key::End, Far::Foot)] {
            if repeated(ctx, key) > 0 {
                self.picked.stop_extending();
                self.start.far = Some(far);
            }
        }
        if fresh_with(ctx, Modifiers::CTRL, Key::A) {
            self.picked.want_all();
        }
        let aimed = self.start.aim.clone();
        let files = |player: &Player| if player.picked.len() > 0 { player.picked.files() } else { aimed.iter().filter(|(_, folder)| !folder).map(|(path, _)| path.clone()).collect() };
        if fresh(ctx, Key::F2) {
            match (self.picked.files().as_slice(), &aimed) {
                ([file], _) => self.show_rename(file.clone()),
                (_, Some((dir, true))) => self.show_rename_folder(dir.clone()),
                (_, Some((file, false))) => self.show_rename(file.clone()),
                _ => {}
            }
        }
        if fresh(ctx, Key::B) {
            let files = files(self);
            if !files.is_empty() {
                self.star(&files, f.now);
            }
        }
        if self.settings.browsing && self.start.browse.is_bin() && fresh(ctx, Key::R) {
            let files = files(self);
            self.restore(ctx, &files);
        }
        // what the pointer merely rests on isn't thrown away
        if throws_away(ctx) {
            let files = if self.picked.len() > 0 || !nowhere { files(self) } else { Vec::new() };
            self.put_all_away(ctx, files);
        }
        self.copy_picked(ctx, files(self));
    }

    /// What is at the left and at the right of something in the start screen's title bar.
    fn beside_in_bar(&self, id: Id) -> Option<[Option<Id>; 2]> {
        let mut handles: Vec<(f32, Id)> = self.start.handles.iter().filter_map(|(place, id)| Some((place.left(), (*id)?))).collect();
        handles.sort_by(|(a, _), (b, _)| a.total_cmp(b));
        let at = handles.iter().position(|(_, handle)| *handle == id)?;
        let id = |at: usize| handles.get(at).map(|(_, id)| *id);
        Some([at.checked_sub(1).and_then(id), id(at + 1)])
    }

    /// While the list of clips is out, the keys that go up and down go through that. Left and right still move the clip.
    fn list_keys(&mut self, ctx: &Context, f: &Facts) {
        for (keys, by) in [([Key::W, Key::ArrowUp], -1), ([Key::S, Key::ArrowDown], 1)] {
            let plain: usize = keys.into_iter().map(|key| repeated(ctx, key)).sum();
            let extends: usize = keys.into_iter().map(|key| repeated_with(ctx, Modifiers::SHIFT, key)).sum();
            if plain + extends > 0 {
                self.clips.step = Some((by * (plain + extends) as isize, extends > 0));
            }
        }
        for (key, by) in [(Key::A, -1.0), (Key::D, 1.0)] {
            let times = repeated(ctx, key) as f64;
            if times > 0.0 {
                let now = self.transport.now();
                self.go_to(now.position + times * by * step(now.duration), f.now);
            }
        }
        if fresh_with(ctx, Modifiers::CTRL, Key::A) {
            self.picked.want_all();
        }
        let open = self.clip.as_ref().map(|c| c.path.clone());
        let other = self.clips.cursor.clone().filter(|file| Some(file) != open.as_ref());
        if let Some(file) = other.clone().filter(|_| !self.ringed && fresh(ctx, Key::Enter)) {
            self.open(ctx, &file);
            return;
        }
        let files: Vec<PathBuf> = if self.picked.len() > 0 { self.picked.files() } else { other.into_iter().collect() };
        if files.is_empty() {
            // they are about the clip that is open
            return;
        }
        if files.len() == 1 && Some(&files[0]) != open.as_ref() && fresh(ctx, Key::F2) {
            self.show_rename(files[0].clone());
        }
        if fresh(ctx, Key::B) {
            self.star(&files, f.now);
        }
        if throws_away(ctx) {
            self.put_all_away(ctx, files.clone());
        }
        if self.picked.len() > 0 {
            self.copy_picked(ctx, files);
        }
    }

    /// Ctrl+C for clips in a list.
    fn copy_picked(&mut self, ctx: &Context, files: Vec<PathBuf>) {
        let copy = ctx.input_mut(|i| {
            let before = i.events.len();
            i.events.retain(|e| !matches!(e, egui::Event::Copy));
            i.events.len() < before
        });
        let held = (copy || self.copying) && ctx.input(|i| i.modifiers.command);
        let again = std::mem::replace(&mut self.copying, held);
        if copy && !again && !files.is_empty() {
            self.copy_files(ctx, files);
        }
    }

    /// Tab brings the controls up and puts a ring around one after another. That one gets Space and Enter; the arrow keys
    /// go on moving the clip.
    fn ring(&mut self, ctx: &Context, f: &Facts) {
        if ctx.input(|i| i.key_pressed(Key::Tab)) {
            self.wake.show_all(f.now);
        }
        let Some(id) = ctx.memory(|m| m.focused()) else { return };
        ctx.input_mut(|i| i.events.retain(|e| !matches!(e, egui::Event::Key { key: Key::Space | Key::Enter, repeat: true, .. })));
        if self.clip.is_some() && self.error.is_none() {
            ctx.memory_mut(|m| m.set_focus_lock_filter(id, EventFilter { horizontal_arrows: true, vertical_arrows: true, ..Default::default() }));
        }
        if ctx.input(|i| !i.keys_down.is_empty()) {
            self.wake.show_all(f.now);
        }
    }

    /// One step back: a held marker or playhead, then clips that are selected, then their list or a search, then the marks,
    /// then fullscreen. Never the player. False when there was nothing of all that.
    fn back(&mut self, ctx: &Context, f: &Facts) -> bool {
        let marker = self.timeline.is_marker_held();
        if let Some(origin) = self.timeline.cancel() {
            if marker {
                self.trim = self.past.pop().or(self.trim);
            }
            self.transport.seek(origin);
        } else if self.picked.clear() || self.clips.close() || (self.clip.is_none() && self.end_search()) {
            // one thing at a time
        } else if self.trim.is_some() {
            if !self.jobs.cancel_cut() {
                self.end_trim();
            }
        } else if f.fullscreen {
            self.toggle_fullscreen(ctx, f);
        } else {
            return false;
        }
        true
    }

    fn arrows(&mut self, ctx: &Context, f: &Facts) {
        for (key, forward) in [(Key::ArrowLeft, false), (Key::ArrowRight, true)] {
            let now = self.transport.now();
            let to = if fresh(ctx, key) {
                self.glide = Some(Glide { forward, since: f.now, last: f.now, moving: false });
                Some(now.position + if forward { step(now.duration) } else { -step(now.duration) })
            } else if fresh_with(ctx, Modifiers::CTRL, key) {
                let again = self.jumped.replace((forward, f.now)).is_some_and(|(way, when)| way == forward && f.now - when < AGAIN);
                match self.trim {
                    // on from the mark to the end of the clip; to another one the marks can't come along
                    Some(trim) if !again => Some(if forward { trim.end } else { trim.start }),
                    None if again => {
                        self.flip(ctx, if forward { 1 } else { -1 }, f.now);
                        return;
                    }
                    _ => Some(if forward { f64::MAX } else { 0.0 }),
                }
            } else {
                None
            };
            if let Some(to) = to {
                self.go_to(to, f.now);
            }
        }
        if fresh(ctx, Key::Home) {
            self.go_to(0.0, f.now);
        }
        if fresh(ctx, Key::End) {
            self.go_to(f64::MAX, f.now);
        }
        let Some(mut glide) = self.glide else { return };
        let key = if glide.forward { Key::ArrowRight } else { Key::ArrowLeft };
        // without the focus, the key's release would never be seen
        if !f.active || !ctx.input(|i| i.key_down(key) && !i.modifiers.any()) {
            self.glide = None;
            return;
        }
        let seconds = (f.now - glide.last).min(0.05);
        glide.last = f.now;
        glide.moving = f.now - glide.since > HOLD;
        self.glide = Some(glide);
        if glide.moving {
            let now = self.transport.now();
            let speed = (now.duration / 6.0).clamp(2.0, 60.0);
            self.go_to(now.position + if glide.forward { speed } else { -speed } * seconds, f.now);
            ctx.request_repaint();
        } else {
            ctx.request_repaint_after(std::time::Duration::from_secs_f64(HOLD - (f.now - glide.since) + 0.001));
        }
    }

    /// Ctrl and an arrow pressed again and again go from clip to clip, faster than those open.
    fn go_on(&mut self, ctx: &Context, f: &Facts) {
        for (key, forward) in [(Key::ArrowLeft, false), (Key::ArrowRight, true)] {
            if self.clip.is_some() && fresh_with(ctx, Modifiers::CTRL, key) && self.jumped.replace((forward, f.now)).is_some_and(|(way, _)| way == forward) {
                self.flip(ctx, if forward { 1 } else { -1 }, f.now);
            }
        }
    }

    fn go_to(&mut self, seconds: f64, now: f64) {
        self.marked = false;
        self.transport.seek(seconds);
        self.wake.show_row(now);
    }

    pub(super) fn show_volume(&mut self, now: f64) {
        if self.trim.is_some() {
            // its place in the row is taken
            let playback = self.transport.now();
            self.say(if playback.muted { "Muted".into() } else { format!("Volume {:.0}", playback.volume) }, now);
        } else {
            self.wake.show_volume(now);
        }
    }

    /// Ctrl+C arrives as a request to copy, not as a key.
    fn copy_keys(&mut self, ctx: &Context, now: &Now, at: f64) {
        let copy = ctx.input_mut(|i| {
            let before = i.events.len();
            i.events.retain(|e| !matches!(e, egui::Event::Copy));
            i.events.len() < before
        });
        // held down it goes on asking, and would copy the whole clip once the cut has been copied
        let again = self.copying;
        let let_go = |e: &egui::Event| matches!(e, egui::Event::Key { key: Key::C | Key::Insert, pressed: false, .. });
        self.copying = (copy || again) && ctx.input(|i| i.modifiers.command && !i.events.iter().any(let_go));
        if copy && !again {
            if self.trim.is_some() {
                self.cut_and_copy(ctx, now, at);
            } else {
                self.copy_clip(ctx);
            }
        }
        if self.settings.features.has(Feature::Trim) && fresh_with(ctx, Modifiers::CTRL | Modifiers::SHIFT, Key::C) {
            self.copy_frame(ctx);
        }
    }

    fn folder_keys(&mut self, ctx: &Context, now: f64) {
        let side = |button| ctx.input(|i| i.pointer.button_pressed(button));
        if fresh(ctx, Key::PageDown) || side(PointerButton::Extra2) {
            self.flip(ctx, 1, now);
        }
        if fresh(ctx, Key::PageUp) || side(PointerButton::Extra1) {
            self.flip(ctx, -1, now);
        }
        if fresh(ctx, Key::N) {
            self.open_newest(ctx);
        }
        // on the page Backspace leads back, but here it has nothing else to do
        if throws_away(ctx) || (cfg!(target_os = "macos") && self.clip.is_some() && fresh(ctx, Key::Backspace)) {
            self.recycle(ctx);
        }
    }

    /// The next or previous clip of the folder.
    pub(super) fn flip(&mut self, ctx: &Context, by: isize, now: f64) {
        let Some(clip) = &self.clip else { return };
        if let Some(path) = self.folder.beside(&clip.path, by).map(ToOwned::to_owned) {
            let playing = self.transport.now();
            self.pick_up(ctx, &path, !playing.paused || playing.ended);
        }
        // said even where there is nowhere to go
        if let Some((n, of)) = self.clip.as_ref().and_then(|c| self.folder.place(&c.path)) {
            self.say(format!("{n} / {of}"), now);
        }
    }

    /// The newest clip of the folder, or of all folders on the start page. Looked for now: it may be a second old.
    pub(super) fn open_newest(&mut self, ctx: &Context) {
        let here = self.clip.as_ref().and_then(|c| c.path.parent()).filter(|dir| !folder::in_bin(dir)).map(ToOwned::to_owned);
        let (dirs, leaving, hidden) = (self.clip_folders(), self.folder.leaving(), self.library.hidden().clone());
        self.ask(ctx, "Looking", move || {
            Answer::Newest(match here {
                Some(dir) => folder::newest_in(&dir, &leaving),
                None => folder::newest_under(&dirs, leaving.len() + 1, &hidden).into_iter().map(|e| e.path).find(|path| !leaving.contains(path)),
            })
        });
    }

    /// T marks the start, T again the end, and from then on T starts over from here. I and O as in LosslessCut.
    fn trim_keys(&mut self, ctx: &Context, f: &Facts) {
        let now = self.transport.now();
        if fresh(ctx, Key::T) {
            if self.trim.is_some_and(|t| t.anchor.is_some()) {
                self.mark_end(&now, f.now);
            } else {
                self.start_marking(&now, f.now);
            }
        }
        if fresh(ctx, Key::I) {
            self.mark_start(&now, f.now);
        }
        if fresh(ctx, Key::O) {
            self.mark_end(&now, f.now);
        }
        if !self.ringed && fresh(ctx, Key::Enter) {
            self.cut(ctx, &now, f.now);
        }
        if fresh(ctx, Key::E) {
            self.export(ctx, &now, f.now);
        }
    }

    fn can_be_marked(&mut self, now: &Now, at: f64) -> bool {
        if self.clip.as_ref().is_some_and(|c| folder::in_bin(&c.path)) {
            // there would be nowhere to put what is cut out
            self.say(RESTORE_FIRST.into(), at);
            return false;
        }
        if now.loaded && now.duration <= 0.0 {
            self.say("Length Unknown".into(), at);
        }
        now.duration > crate::trim::SHORTEST
    }

    pub(super) fn start_marking(&mut self, now: &Now, at: f64) {
        if self.can_be_marked(now, at) {
            self.keep_trim();
            self.trim = Some(Trim::marking(now.position, now.duration));
            self.reached = now.position;
        }
    }

    /// From the menu: everything from here on, with both markers there to be dragged.
    pub(super) fn trim_rest(&mut self, now: &Now, at: f64) {
        if self.can_be_marked(now, at) {
            self.keep_trim();
            self.set_trim(Trim::rest_of(now.position, now.duration), at);
        }
    }

    pub(super) fn mark_start(&mut self, now: &Now, at: f64) {
        let Some(mut trim) = self.trim else { return };
        if trim.anchor.is_some() {
            return self.start_marking(now, at);
        }
        self.keep_trim();
        trim.start_here(now.position, now.duration);
        self.set_trim(trim, at);
    }

    pub(super) fn mark_end(&mut self, now: &Now, at: f64) {
        let Some(mut trim) = self.trim else { return };
        if trim.anchor.is_some() {
            self.close_trim(now, at);
        } else {
            self.keep_trim();
            trim.end_here(now.position, now.duration);
            self.set_trim(trim, at);
        }
    }

    fn set_trim(&mut self, trim: Trim, at: f64) {
        self.trim = Some(trim);
        self.marked = true;
        self.too_short = self.too_short.min(at);
    }

    /// Mark the end here if it hasn't been. False when that leaves nothing to cut.
    pub(super) fn close_trim(&mut self, now: &Now, at: f64) -> bool {
        let Some(mut trim) = self.trim else { return false };
        if trim.anchor.is_none() {
            return true;
        }
        let here = self.mark_at(now);
        if trim.finish(here, now.duration) {
            self.set_trim(trim, at);
            true
        } else {
            self.too_short = at + TOO_SHORT;
            false
        }
    }

    fn next_subtitles(&mut self, now: f64) {
        let state = self.transport.mpv.state();
        let subtitles: Vec<_> = state.tracks.iter().filter(|t| t.kind == Kind::Subtitle).collect();
        if subtitles.is_empty() {
            return self.say("No Subtitles".into(), now);
        }
        let next = subtitles.iter().position(|t| t.selected).map_or(0, |i| i + 1);
        match subtitles.get(next) {
            Some(track) => {
                let (id, name) = (track.id, sound::names(subtitles.iter().copied()).swap_remove(next));
                self.see(Some(id));
                self.say(name, now);
            }
            None => {
                self.see(None);
                self.say("Subtitles Off".into(), now);
            }
        }
    }
}
