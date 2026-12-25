//! The window itself. Only the title strip moves it. Its edges, and all else that the desktop has a say in, are seen to in
//! `native`.

use eframe::egui::{self, Context, Id, Order, PointerButton, Rect, Sense, Ui, Vec2, ViewportCommand};

use super::dialogs::Panel;
use super::{Facts, Player, NAME};
use crate::input::{self, Does};
use crate::native::{self, Awake, MediaButton, MediaButtons};
use crate::wake::Wake;
use crate::{chrome, panels};

/// A pointer thrown at the top of a fullscreen picture must not tear it off the screen by accident.
const TEAR_OFF: f32 = 24.0;

/// While somebody watches in this window or waits for it, programs that keep the processor busy elsewhere come second: a clip
/// takes a small share of it, but takes it at the right moment. Not from the background, where that would be at a game's
/// expense.
pub fn go_first(first: bool) {
    // one under test is nobody's to wait for, unless that is what's measured
    if !cfg!(feature = "robot") || std::env::var_os("MVP_FIRST").is_some() {
        native::go_first(first);
    }
}

#[derive(Default)]
pub struct Place {
    /// Windows moves it now, and has the button that egui still takes for pressed
    handed_over: bool,
    last: Option<(Vec2, bool)>,
}

impl Place {
    pub fn is_busy(&self) -> bool {
        self.handed_over
    }

    /// End the press that went over to Windows. Otherwise its release, which comes when the window has been moved, counts
    /// as a click. The pointer is moved far away first, so that this is no click either.
    pub fn release_after_drag(&mut self, ctx: &Context, raw: &mut egui::RawInput) {
        if std::mem::take(&mut self.handed_over) {
            let at = ctx.input(|i| i.pointer.latest_pos()).unwrap_or_default();
            let release = egui::Event::PointerButton { pos: at, button: PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE };
            raw.events.splice(0..0, [egui::Event::PointerMoved(at + Vec2::splat(1000.0)), release]);
        }
    }

    /// Take note of the window's size. After a change the picture is what matters, not the controls.
    pub(super) fn watch(&mut self, f: &Facts, wake: &mut Wake) {
        let now = Some((f.window.size(), f.fullscreen));
        if self.last != now && self.last.is_some() {
            wake.resized(f.now);
        }
        self.last = now;
    }
}

impl Player {
    pub(super) fn name_window(&mut self, ctx: &Context) {
        let title = self.clip.as_ref().map_or(NAME, |c| c.name.as_str());
        if self.title != title {
            self.title = title.to_owned();
            ctx.send_viewport_cmd(ViewportCommand::Title(self.title.clone()));
        }
    }

    /// Previous, Play or Pause and Next under the window's preview on the taskbar, or a Mac's media keys. They do what the keys do, and like those
    /// leave the clip alone that is being trimmed or that a dialog is about. Also while the window is minimised or covered.
    pub(super) fn media_buttons(&mut self, ctx: &Context) {
        let at = ctx.input(|i| i.time);
        // a dialog with a player of its own: both would be heard together
        let own = self.panel.as_ref().is_some_and(|panel| panel.watched().is_some());
        while let Some(button) = self.native.media_button() {
            let [previous, next] = self.neighbours();
            let by = match button {
                MediaButton::PlayPause => {
                    if !own {
                        self.transport.play_pause();
                        self.wake.show_row(at);
                    }
                    continue;
                }
                MediaButton::Previous => previous.then_some(-1),
                MediaButton::Next => next.then_some(1),
            };
            if let Some(by) = by {
                // a menu that is still open is about the clip before
                egui::Popup::close_all(ctx);
                self.flip(ctx, by, at);
            }
        }
        if native::is_minimised() || ctx.input(|i| i.viewport().visible() == Some(false)) {
            // nothing is drawn then, and drawing is what jumps are otherwise passed on with: playing again from the start is one
            self.transport.run(ctx, false);
        }
        let (now, [previous, next]) = (self.transport.now(), self.neighbours());
        let play = !own && (now.loaded || self.transport.is_opening());
        self.native.show_media_buttons(MediaButtons { previous, play, next, playing: play && !now.paused && !now.ended });
        #[cfg(target_os = "macos")]
        self.native.now_playing(self.clip.as_ref().filter(|_| play).map(|clip| native::NowPlaying {
            title: clip.name.clone(),
            duration: now.duration,
            position: now.position,
            speed: now.speed,
            playing: !now.paused && !now.ended,
        }));
    }

    /// Whether there is a clip to go to on either side. Asked at every frame of the clip, so a long list is searched only
    /// when it has changed.
    fn neighbours(&mut self) -> [bool; 2] {
        let busy = self.panel.is_some() || self.naming.is_some() || self.trim.is_some();
        let Some(clip) = self.clip.as_ref().filter(|_| !busy) else { return [false; 2] };
        let (changes, path) = (self.folder.changes(), &clip.path);
        if self.beside.0 != changes || self.beside.1 != *path {
            let there = match self.folder.place(path) {
                Some((n, of)) => [n > 1, n < of],
                None => [-1, 1].map(|by| self.folder.beside(path, by).is_some()),
            };
            self.beside = (changes, path.clone(), there);
        }
        self.beside.2
    }

    /// What Windows does on the player's behalf: progress on the taskbar button, and a screen that stays on during a clip.
    /// Also runs while the window is minimised.
    pub(super) fn tell_windows(&mut self, ctx: &Context) {
        let minimised = native::is_minimised();
        let active = !minimised && ctx.input(|i| i.focused);
        // a dialog has the strip hidden
        if active && self.panel.is_none() {
            self.jobs.seen();
        }
        if std::mem::replace(&mut self.active, active) != active {
            if active {
                // back from a game, for example, with a new recording
                self.look_again(ctx);
            } else if let Some(place) = self.native.place() {
                // there may be no other chance: when Windows shuts down, nothing is asked to close
                self.settings.window = place.to_string();
                self.save_settings();
                self.keep_place();
            }
        }
        self.native.progress(self.jobs.progress());
        let now = self.transport.now();
        let playing = now.loaded && !now.paused && !now.ended;
        let first = self.fresh || (active && (now.loaded || self.transport.is_opening()));
        if self.first != first {
            self.first = first;
            go_first(first);
        }
        #[cfg(target_os = "macos")]
        self.native.busy(self.jobs.long().is_some());
        self.native.stay_awake(if playing && !minimised && self.transport.mpv.state().pictured {
            Awake::Screen
        } else if playing || self.jobs.is_running() {
            Awake::Computer
        } else {
            Awake::Nothing
        });
    }

    /// The window is about to close. What would take long to do again is worth a question.
    pub(super) fn may_close(&mut self, ctx: &Context) {
        if self.leaving || !ctx.input(|i| i.viewport().close_requested()) {
            return;
        }
        if self.jobs.long().is_some() {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            self.panel = Some(Panel::Leaving);
            if native::is_minimised() {
                ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
            }
            ctx.request_repaint();
        }
    }

    pub(super) fn toggle_fullscreen(&mut self, ctx: &Context, f: &Facts) {
        ctx.send_viewport_cmd(ViewportCommand::Fullscreen(!f.fullscreen));
    }

    pub(super) fn toggle_maximised(&mut self, ctx: &Context, f: &Facts) {
        ctx.send_viewport_cmd(ViewportCommand::Maximized(!f.maximised));
    }

    /// The title strip. A dialog blocks everything under it, so while one is open the strip lies over it instead.
    pub(super) fn title_strip(&mut self, ui: &mut Ui, f: &Facts, alpha: f32) {
        let strip = f.window.with_max_y(f.window.top() + chrome::TITLE);
        self.native.maximise_button((alpha > 0.0 && self.has_buttons(f)).then(|| chrome::maximise_button(strip)));
        // the start screen has laid it already, under what is in the strip there; a dialog opened from it is a frame late
        let laid = std::mem::take(&mut self.start.laid);
        if self.panel.is_none() || laid {
            if !laid {
                self.pull_by_strip(ui, f);
            }
            if alpha > 0.0 {
                self.draw_title(ui, f, alpha);
            }
            return;
        }
        let area = egui::Area::new(Id::unique("title-over")).order(Order::Tooltip).fixed_pos(f.window.min).constrain(false);
        area.show(ui.ctx(), |ui| {
            ui.allocate_rect(around_button(ui.ctx(), strip).0, Sense::hover());
            self.pull_by_strip(ui, f);
            if alpha > 0.0 {
                self.draw_title(ui, f, alpha);
            }
        });
    }

    /// The system's own buttons are in the title strip as well, and come and go with it. Nothing of ours can lie over them.
    #[cfg(target_os = "macos")]
    pub(super) fn system_buttons(&self, frame: &eframe::Frame, ctx: &Context, f: &Facts, alpha: f32) {
        let strip = f.window.with_max_y(f.window.top() + chrome::TITLE);
        frame.set_traffic_lights_position(ctx, strip.y_range(), chrome::CAPTIONS_IN);
        let place = chrome::captions(strip);
        let under_menu = [place.left_center(), place.center(), place.right_center()].into_iter().any(|at| ctx.layer_id_at(at).is_some_and(|layer| layer.order == Order::Foreground));
        self.native.show_buttons(alpha, under_menu || !self.has_buttons(f));
    }

    /// The window's own buttons are there to be used: a dialog in a small window lies over them.
    pub(super) fn has_buttons(&self, f: &Facts) -> bool {
        let buttons = chrome::captions(f.window.with_max_y(f.window.top() + chrome::TITLE));
        !f.fullscreen && !self.sheet.is_some_and(|sheet| sheet.intersects(buttons))
    }

    /// Whatever lies on the strip has to come after this.
    pub(super) fn pull_by_strip(&mut self, ui: &mut Ui, f: &Facts) {
        let ctx = ui.ctx().clone();
        let rect = f.window.with_max_y(f.window.top() + chrome::TITLE);
        let (part, rest) = around_button(&ctx, rect);
        let mut strip = ui.interact(part, Id::unique("title-strip"), input::GROUND);
        if let Some(rest) = rest {
            strip |= ui.interact(rest, Id::unique("title-strip-rest"), input::GROUND);
        }
        let (pressed, at, from) = ctx.input(|i| (i.pointer.primary_pressed(), i.pointer.interact_pos(), i.pointer.press_origin()));
        if let Some(at) = at {
            let ours = !f.menu && !self.place.is_busy();
            let double = input::double_click(self.native.preferences().double_click);
            let on = |name: &str, at| ctx.read_response(Id::unique(name)).is_some_and(|r| r.enabled() && r.rect.contains(at));
            // under a dialog none of them can be pressed
            let handles: Vec<Rect> = self.start.handles.iter().filter(|_| self.panel.is_none()).map(|(handle, _)| *handle).collect();
            let on_handle = |at| handles.iter().any(|handle| handle.contains(at));
            if pressed && !on("back", at) && !on("clip-name", at) && !on_handle(at) && (strip.is_pointer_button_down_on() || strip.clicked()) && self.strip.press(f.now, at, ours, f.since_click, double) == Does::Double {
                if f.fullscreen {
                    self.toggle_fullscreen(&ctx, f);
                } else {
                    self.toggle_maximised(&ctx, f);
                }
            }
            if strip.clicked() {
                self.strip.click(f.now, at);
            }
            // a Mac's full screen is a place of its own, which nothing is pulled out of
            let far = if !f.fullscreen { 0.0 } else if cfg!(target_os = "macos") { f32::INFINITY } else { TEAR_OFF };
            // whoever pulls away from a button has thought better of it; the clip's name is there to be pulled as well
            let on_button = |from| (self.has_buttons(f) && chrome::captions(rect).contains(from)) || on("back", from) || on_handle(from);
            let pulled = from.is_some_and(|from| !on_button(from) && from.distance(at) >= far);
            if pulled && strip.dragged_by(PointerButton::Primary) && !self.place.is_busy() {
                self.move_window(&ctx, f);
                self.strip.spend();
            }
        }
    }

    /// Carry on as an ordinary window drag. One that fills the screen first comes back under the pointer, as with any title
    /// bar in Windows: `native` sees to that.
    fn move_window(&mut self, ctx: &Context, f: &Facts) {
        self.place.handed_over = true;
        if f.fullscreen {
            ctx.send_viewport_cmd(ViewportCommand::Fullscreen(false));
        }
        ctx.send_viewport_cmd(ViewportCommand::StartDrag);
    }
}

/// The strip without the button that a dialog has beside its title, or all of it: in a low window that one lies under the strip, and is
/// to be pressed all the same.
fn around_button(ctx: &Context, strip: Rect) -> (Rect, Option<Rect>) {
    match panels::beside_title(ctx).filter(|button| button.intersects(strip)) {
        Some(button) => (strip.with_max_x(button.left()), Some(strip.with_min_x(button.right()))),
        None => (strip, None),
    }
}
