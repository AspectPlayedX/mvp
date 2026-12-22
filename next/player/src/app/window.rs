//! The window itself. Only the title strip moves it. Its edges, and all else that Windows has a say in, are seen to in
//! `native`.

use eframe::egui::{self, Context, Id, Order, PointerButton, Sense, Ui, Vec2, ViewportCommand};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::Win32::System::Threading::{GetCurrentProcess, SetPriorityClass, ABOVE_NORMAL_PRIORITY_CLASS, NORMAL_PRIORITY_CLASS};
use windows::Win32::UI::WindowsAndMessaging::{IsIconic, ShowWindow, SW_HIDE};

use super::dialogs::Panel;
use super::{Facts, Player, NAME};
use crate::input::{self, Does};
use crate::native::Awake;
use crate::wake::Wake;
use crate::{chrome, shell};

/// A pointer thrown at the top of a fullscreen picture must not tear it off the screen by accident.
const TEAR_OFF: f32 = 24.0;

pub fn handle(cc: &eframe::CreationContext<'_>) -> isize {
    match cc.window_handle().map(|h| h.as_raw()) {
        Ok(RawWindowHandle::Win32(w)) => w.hwnd.get(),
        _ => 0,
    }
}

pub fn is_minimised() -> bool {
    unsafe { IsIconic(shell::window()) }.as_bool()
}

/// Off the screen at once, for whatever still has to be done before the process can end.
pub fn hide() {
    let _ = unsafe { ShowWindow(shell::window(), SW_HIDE) };
}

/// While somebody watches in this window or waits for it, programs that keep the processor busy elsewhere come second: a clip
/// takes a small share of it, but takes it at the right moment. Not from the background, where that would be at a game's
/// expense.
pub fn go_first(first: bool) {
    // one under test is nobody's to wait for, unless that is what's measured
    if cfg!(feature = "robot") && std::env::var_os("MVP_FIRST").is_none() {
        return;
    }
    let class = if first { ABOVE_NORMAL_PRIORITY_CLASS } else { NORMAL_PRIORITY_CLASS };
    let _ = unsafe { SetPriorityClass(GetCurrentProcess(), class) };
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

    /// What Windows does on the player's behalf: progress on the taskbar button, and a screen that stays on during a clip.
    /// Also runs while the window is minimised.
    pub(super) fn tell_windows(&mut self, ctx: &Context) {
        let minimised = is_minimised();
        let active = !minimised && ctx.input(|i| i.focused);
        if active {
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
            if is_minimised() {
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
        if self.panel.is_none() {
            return self.strip(ui, f, alpha);
        }
        let area = egui::Area::new(Id::unique("title-over")).order(Order::Tooltip).fixed_pos(f.window.min).constrain(false);
        area.show(ui.ctx(), |ui| {
            ui.allocate_rect(strip, Sense::hover());
            self.strip(ui, f, alpha);
        });
    }

    /// The window's own buttons are there to be used: a dialog in a small window lies over them.
    pub(super) fn has_buttons(&self, f: &Facts) -> bool {
        let buttons = chrome::captions(f.window.with_max_y(f.window.top() + chrome::TITLE));
        !f.fullscreen && !self.sheet.is_some_and(|sheet| sheet.intersects(buttons))
    }

    fn strip(&mut self, ui: &mut Ui, f: &Facts, alpha: f32) {
        let ctx = ui.ctx().clone();
        let rect = f.window.with_max_y(f.window.top() + chrome::TITLE);
        let strip = ui.interact(rect, Id::unique("title-strip"), input::GROUND);
        let (pressed, at, from) = ctx.input(|i| (i.pointer.primary_pressed(), i.pointer.interact_pos(), i.pointer.press_origin()));
        if let Some(at) = at {
            let ours = !f.menu && !self.place.is_busy();
            let double = input::double_click(self.native.preferences().double_click);
            let on = |name: &str, at| ctx.read_response(Id::unique(name)).is_some_and(|r| r.enabled() && r.rect.contains(at));
            if pressed && !on("back", at) && !on("clip-name", at) && (strip.is_pointer_button_down_on() || strip.clicked()) && self.strip.press(f.now, at, ours, f.since_click, double) == Does::Double {
                if f.fullscreen {
                    self.toggle_fullscreen(&ctx, f);
                } else {
                    self.toggle_maximised(&ctx, f);
                }
            }
            if strip.clicked() {
                self.strip.click(f.now, at);
            }
            let far = if f.fullscreen { TEAR_OFF } else { 0.0 };
            // whoever pulls away from a button has thought better of it; the clip's name is there to be pulled as well
            let on_button = |from| (self.has_buttons(f) && chrome::captions(rect).contains(from)) || on("back", from);
            let pulled = from.is_some_and(|from| !on_button(from) && from.distance(at) >= far);
            if pulled && strip.dragged_by(PointerButton::Primary) && !self.place.is_busy() {
                self.move_window(&ctx, f);
                self.strip.spend();
            }
        }
        if alpha > 0.0 {
            self.draw_title(ui, f, alpha);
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
