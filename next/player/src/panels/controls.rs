//! The controls of the small player in a dialog: a line of them, and the keys that work in the window as well.

use super::*;
use crate::chrome::{self, Press};
use crate::cinema::Cinema;
use crate::transport::Now;

/// `frame`: something over the picture that keeps the arrow keys to itself while it has the focus.
pub fn controls(ui: &mut Ui, cinema: &mut Cinema, frame: Option<Id>) {
    let (_, line) = ui.allocate_space(vec2(ui.available_width(), ROW));
    let (from, to) = cinema.stretch();
    let length = (to - from).max(0.0);
    let mut now = cinema.now();
    // a part is told as the clip it would be by itself
    (now.position, now.duration) = ((now.position - from).clamp(0.0, length), length);
    let leap = if length < 60.0 { 1.0 } else { 5.0 };
    let live = cinema.player().is_some();
    when(ui, live, |ui| {
        let at = chrome::within(ui.painter(), line, &now);
        let mut press = chrome::row(ui, &at, &now);
        let mut place = now.position;
        let timeline = ui.scope_builder(UiBuilder::new().scope_id(ui.scope_id().with("timeline")).max_rect(at.rest), |ui| {
            theme::slide(ui, "Timeline", &mut place, 0.0..=length.max(0.001), 0.001, leap, at.rest.width())
        });
        let timeline = timeline.inner;
        press = chrome::volume(ui, &at, &now, false, 0.0, false).or(press);
        cinema.held = timeline.is_pointer_button_down_on() && ui.input(|i| i.pointer.primary_down());
        let Some(player) = cinema.player() else { return };
        if timeline.changed() {
            player.seek(from + place);
        }
        match press {
            Some(Press::PlayPause) => player.play_pause(),
            Some(Press::Mute) => player.toggle_mute(),
            Some(Press::Volume(to)) => {
                player.set_volume(to);
                player.mpv.set_muted(false);
            }
            _ => {}
        }
        keys(ui.ctx(), player, &now, from, leap, [Some(timeline.id), frame]);
    });
}

fn keys(ctx: &Context, player: &mut crate::transport::Transport, now: &Now, from: f64, leap: f64, [timeline, frame]: [Option<Id>; 2]) {
    let focused = ctx.memory(|m| m.focused());
    if Popup::is_any_open(ctx) || focused.is_some() && focused != timeline && focused != frame {
        return;
    }
    if input::fresh(ctx, Key::Space) {
        player.play_pause();
    }
    if input::fresh(ctx, Key::M) {
        player.toggle_mute();
    }
    if focused.is_none() {
        let steps = |more, less| input::repeated(ctx, more) as f64 - input::repeated(ctx, less) as f64;
        let (along, louder) = (steps(Key::ArrowRight, Key::ArrowLeft), steps(Key::ArrowUp, Key::ArrowDown));
        if along != 0.0 {
            player.seek(from + now.position + along * leap);
        }
        if louder != 0.0 {
            player.change_volume(louder);
        }
    }
}

/// What stands where the picture will be, and what is said if there won't be one.
pub fn screen(ui: &Ui, cinema: &Cinema, place: Rect) {
    ui.painter().rect_filled(place, 6.0, theme::veil(5.0));
    if !cinema.paint(ui, place, 6.0) && cinema.error.is_some() {
        ui.painter().text(place.center(), Align2::CENTER_CENTER, "Can't Show Preview", theme::text(12.0), T2);
    }
}
