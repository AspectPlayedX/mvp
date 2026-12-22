//! What the keys, the wheel and the mouse's side buttons do. Only asked while no menu and no dialog is open: those have
//! the keys to themselves.

use eframe::egui::{self, Context, EventFilter, Key, Modifiers, PointerButton};

use super::files::Answer;
use super::{dialogs::Panel, sound, Facts, Player};
use crate::chrome::speed_text;
use crate::folder;
use crate::input::{fresh, fresh_with, repeated, wheel};
use crate::mpv::Kind;
use crate::transport::Now;
use crate::trim::Trim;

/// An arrow key held for so long glides through the clip instead of jumping again and again.
const HOLD: f64 = 0.35;
/// Seconds the length in the trim row says that the marks are too close together.
const TOO_SHORT: f64 = 1.5;

#[derive(Clone, Copy)]
pub struct Glide {
    forward: bool,
    since: f64,
    last: f64,
    pub moving: bool,
}

impl Player {
    pub(super) fn keys(&mut self, ctx: &Context, f: &Facts) {
        let pressed = |key| fresh(ctx, key);
        self.ring(ctx, f);
        if pressed(Key::F1) {
            self.panel = Some(Panel::Shortcuts);
        }
        if pressed(Key::F) || pressed(Key::F11) || fresh_with(ctx, Modifiers::ALT, Key::Enter) {
            self.toggle_fullscreen(ctx, f);
        }
        // the ring goes first; egui has already taken it away
        if pressed(Key::Escape) && !self.ringed {
            self.back(ctx, f);
        }
        self.ringed = ctx.memory(|m| m.focused()).is_some();
        if fresh_with(ctx, Modifiers::CTRL, Key::O) || (self.trim.is_none() && pressed(Key::O)) {
            self.pick_file(ctx);
        }
        if fresh_with(ctx, Modifiers::CTRL, Key::Z) && !self.undo_trim() {
            // back before the first mark; and from there to the clip recycled last, even when its folder is empty now
            if self.trim.take().is_none() {
                self.undo_recycle(ctx);
            }
        }
        let now = self.transport.now();
        // these don't wait for a clip that is still on its way: it then opens paused, or muted
        if now.loaded || self.transport.is_opening() {
            if (!self.ringed && pressed(Key::Space)) || pressed(Key::K) || pressed(Key::MediaPlayPause) {
                self.transport.play_pause();
                self.wake.show_row(f.now);
            }
            let louder = repeated(ctx, Key::ArrowUp) as f64 - repeated(ctx, Key::ArrowDown) as f64 + f64::from(wheel(ctx));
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
            // past a clip that can't be played, or one that is still on its way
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
        self.copy_keys(ctx, &now, f.now);
        if self.trim.is_some() {
            self.trim_keys(ctx, f);
        } else {
            self.folder_keys(ctx, f.now);
            if !self.ringed && pressed(Key::Enter) {
                self.toggle_fullscreen(ctx, f);
            }
            if pressed(Key::T) || pressed(Key::I) {
                self.start_marking(&now, f.now);
            }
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

    /// One step back: a held marker or playhead, then the selection, then fullscreen. Never the player.
    fn back(&mut self, ctx: &Context, f: &Facts) {
        let marker = self.timeline.is_marker_held();
        if let Some(origin) = self.timeline.cancel() {
            if marker {
                self.trim = self.past.pop().or(self.trim);
            }
            self.transport.seek(origin);
        } else if self.trim.is_some() {
            if !self.jobs.cancel_cut() {
                self.end_trim();
            }
        } else if f.fullscreen {
            self.toggle_fullscreen(ctx, f);
        }
    }

    fn arrows(&mut self, ctx: &Context, f: &Facts) {
        for (key, forward) in [(Key::ArrowLeft, false), (Key::ArrowRight, true)] {
            let now = self.transport.now();
            let to = if fresh(ctx, key) {
                self.glide = Some(Glide { forward, since: f.now, last: f.now, moving: false });
                // a third of a replay at once would be past the moment
                let step = if now.duration < 60.0 { 1.0 } else { 5.0 };
                Some(now.position + if forward { step } else { -step })
            } else if fresh_with(ctx, Modifiers::SHIFT, key) {
                let ends = self.trim.map_or([0.0, f64::MAX], |t| [t.start, t.end]);
                Some(ends[usize::from(forward)])
            } else if fresh_with(ctx, Modifiers::CTRL, key) {
                let ridge = self.clip.as_ref().and_then(|c| c.scan.as_ref()).and_then(|s| s.ridge.as_ref());
                self.wake.show_row(f.now);
                let loud = ridge.and_then(|r| r.burst(now.position, forward));
                if loud.is_none() {
                    self.say("No loud moment".into(), f.now);
                }
                loud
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

    fn go_to(&mut self, seconds: f64, now: f64) {
        self.marked = false;
        self.transport.seek(seconds);
        self.wake.show_row(now);
    }

    fn show_volume(&mut self, now: f64) {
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
        if fresh_with(ctx, Modifiers::CTRL | Modifiers::SHIFT, Key::C) {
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
        if fresh(ctx, Key::Delete) {
            self.recycle(ctx);
        }
    }

    /// The next or previous clip of the folder.
    fn flip(&mut self, ctx: &Context, by: isize, now: f64) {
        let Some(clip) = &self.clip else { return };
        if let Some(path) = self.folder.beside(&clip.path, by).map(ToOwned::to_owned) {
            let playing = self.transport.now();
            self.load(ctx, &path, 0.0, !playing.paused || playing.ended);
        }
        // said even where there is nowhere to go
        if let Some((n, of)) = self.clip.as_ref().and_then(|c| self.folder.place(&c.path)) {
            self.say(format!("{n} / {of}"), now);
        }
    }

    /// The newest clip of the folder, or of all folders on the start page. Looked for now: it may be a second old.
    pub(super) fn open_newest(&mut self, ctx: &Context) {
        let here = self.clip.as_ref().and_then(|c| c.path.parent()).map(ToOwned::to_owned);
        let (dirs, leaving) = (self.clip_folders(), self.folder.leaving());
        self.ask(ctx, "Looking", move || {
            Answer::Newest(match here {
                Some(dir) => folder::newest_in(&dir, &leaving),
                None => folder::newest_under(&dirs, leaving.len() + 1).into_iter().map(|e| e.path).find(|path| !leaving.contains(path)),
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
        if now.loaded && now.duration <= 0.0 {
            self.say("Length unknown".into(), at);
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
            return self.say("No subtitles".into(), now);
        }
        let next = subtitles.iter().position(|t| t.selected).map_or(0, |i| i + 1);
        match subtitles.get(next) {
            Some(track) => {
                self.transport.mpv.set("sid", &track.id.to_string());
                self.say(sound::names(subtitles.iter().copied()).swap_remove(next), now);
            }
            None => {
                self.transport.mpv.set("sid", "no");
                self.say("Subtitles off".into(), now);
            }
        }
    }
}
