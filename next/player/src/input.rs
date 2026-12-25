//! Who a click or key belongs to. A click counts as one on the picture only if it began there, with no menu open and no
//! window edge under it, and it isn't half of a double-click on something else. Nothing here draws or needs a window.

use eframe::egui::{self, Key, Modifiers, Pos2, Sense};

/// For a bare surface, or something the arrow keys move anyway: the mouse can press and drag it, Tab goes past it.
pub const GROUND: Sense = Sense::CLICK.union(Sense::DRAG);

/// Longest time between the two clicks of a double-click, for somebody who has left Windows' own at half a second.
const DOUBLE: f64 = 0.3;
/// How far apart they may be.
const NEAR: f32 = 6.0;
/// A click pauses the video for good this long after it, when hardly a second click can still be coming.
pub const SETTLE: f64 = 0.22;

/// Longest time between the two clicks, as somebody has set it in Windows: a pause and a quick second thought are told from
/// a double-click more strictly than there, but in the same proportion.
pub fn double_click(windows: f32) -> f64 {
    DOUBLE * f64::from(windows).clamp(0.2, 2.0) / 0.5
}

/// Nobody has read a question in less than this many seconds.
const READ: f64 = 0.5;

fn double_click_id() -> egui::Id {
    egui::Id::unique("double-click")
}

/// Every question knows from this how long Windows has a double-click last, at most.
pub fn set_double_click(ctx: &egui::Context, windows: f32) {
    ctx.data_mut(|d| d.insert_temp(double_click_id(), f64::from(windows)));
}

/// How many seconds a question about something that can't be undone has to be up before a yes counts. All of Windows' time, and not the
/// stricter one above: until then it may be the second click of a double-click on what led to the question.
pub fn read_after(ctx: &egui::Context) -> f64 {
    ctx.data(|d| d.get_temp::<f64>(double_click_id())).unwrap_or(READ).max(READ)
}

/// Clicks on one surface: the picture or the title strip.
#[derive(Default)]
pub struct Clicks {
    last: Option<(f64, Pos2)>,
    /// the press going on is nobody's click
    spent: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Does {
    Nothing,
    Click,
    Double,
}

impl Clicks {
    /// The left button went down. `ours`: on the bare surface, with no menu open and the window not being moved.
    /// `since_click` is the time since the last click on anything at all, `double` the longest there may be between the
    /// two of a double-click. The second press counts at once, as in Windows, not when it is let go.
    pub fn press(&mut self, now: f64, at: Pos2, ours: bool, since_click: f64, double: f64) -> Does {
        let second = self.last.take().is_some_and(|(t, p)| now - t < double && p.distance(at) < NEAR);
        // the second half of a double-click on a dialog, a menu or a strip is nobody's click
        self.spent = !ours || second || since_click < double;
        if ours && second {
            Does::Double
        } else {
            Does::Nothing
        }
    }

    /// The button came up again without having moved.
    pub fn click(&mut self, now: f64, at: Pos2) -> Does {
        if std::mem::take(&mut self.spent) {
            return Does::Nothing;
        }
        self.last = Some((now, at));
        Does::Click
    }

    /// The press going on turned into something else, such as a drag or a resize.
    pub fn spend(&mut self) {
        self.spent = true;
        self.last = None;
    }
}

/// Whether this key went down in this frame, on its own. Holding it is not pressing it again: held, Space would flip
/// between pause and play thirty times a second.
pub fn fresh(ctx: &egui::Context, key: Key) -> bool {
    fresh_with(ctx, Modifiers::NONE, key)
}

pub fn fresh_with(ctx: &egui::Context, modifiers: Modifiers, key: Key) -> bool {
    take(ctx, modifiers, key, false) > 0
}

/// How often this key was pressed or repeated in this frame.
pub fn repeated(ctx: &egui::Context, key: Key) -> usize {
    repeated_with(ctx, Modifiers::NONE, key)
}

pub fn repeated_with(ctx: &egui::Context, modifiers: Modifiers, key: Key) -> usize {
    take(ctx, modifiers, key, true)
}

fn take(ctx: &egui::Context, wanted: Modifiers, key: Key, repeats: bool) -> usize {
    ctx.input_mut(|i| {
        let mut count = 0;
        i.events.retain(|event| match event {
            egui::Event::Key { key: k, pressed: true, repeat, modifiers, .. } if *k == key && same(*modifiers, wanted) => {
                count += usize::from(repeats || !repeat);
                false
            }
            _ => true,
        });
        count
    })
}

/// Exactly these modifier keys, no more: Alt+Enter must not count as Enter. egui's `command` is Ctrl again on Windows.
fn same(a: Modifiers, b: Modifiers) -> bool {
    (a.alt, a.shift, a.ctrl || a.command) == (b.alt, b.shift, b.ctrl || b.command)
}

/// Whether the open clip, or the ones chosen in a list, are to be thrown away. A Mac's own keyboard has no Delete but what is
/// Backspace elsewhere, and Finder wants ⌘ with that.
pub fn throws_away(ctx: &egui::Context) -> bool {
    fresh(ctx, Key::Delete) || (cfg!(target_os = "macos") && fresh_with(ctx, Modifiers::COMMAND, Key::Backspace))
}

/// How a key is called here. The interface has the names a PC's keyboard has: "Ctrl+Shift+C". Other words stay as they are.
#[cfg(not(target_os = "macos"))]
pub fn key_name(key: &str) -> &str {
    key
}

/// A Mac has signs for the keys that are held, and other keys for some things: "⇧⌘C".
#[cfg(any(test, target_os = "macos"))]
fn on_a_mac(key: &str) -> String {
    let (held, key) = key.rsplit_once('+').unwrap_or(("", key));
    // in the order that every menu there has them in
    let signs = [("Alt", '⌥'), ("Shift", '⇧'), ("Ctrl", '⌘')].into_iter().filter(|(name, _)| held.split('+').any(|held| held == *name));
    let mut signs: String = signs.map(|(_, sign)| sign).collect();
    let key = match key {
        "Delete" => "⌘⌫",
        "Backspace" => "⌫",
        "Enter" => "Return",
        "F11" => "⌃⌘F",
        "Arrows" if !signs.is_empty() => " Arrows",
        other => other,
    };
    signs.push_str(key);
    signs
}

#[cfg(target_os = "macos")]
pub fn key_name(key: &str) -> String {
    on_a_mac(key)
}

/// How far the wheel was turned, in notches: 1 for each step of an ordinary wheel, fractions for a touchpad.
pub fn wheel(ctx: &egui::Context) -> f32 {
    ctx.input(|i| {
        i.raw
            .events
            .iter()
            .filter_map(|event| match event {
                egui::Event::MouseWheel { unit: egui::MouseWheelUnit::Point, delta, .. } => Some(delta.y / 40.0),
                egui::Event::MouseWheel { delta, .. } => Some(delta.y),
                _ => None,
            })
            .sum()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const HERE: Pos2 = Pos2::new(100.0, 100.0);
    const LONG_AGO: f64 = f64::INFINITY;

    #[test]
    fn one_click_is_a_click() {
        let mut c = Clicks::default();
        assert_eq!(c.press(1.0, HERE, true, LONG_AGO, DOUBLE), Does::Nothing);
        assert_eq!(c.click(1.08, HERE), Does::Click);
    }

    #[test]
    fn a_double_click_counts_on_the_second_press_and_only_once() {
        let mut c = Clicks::default();
        c.press(1.0, HERE, true, LONG_AGO, DOUBLE);
        c.click(1.08, HERE);
        assert_eq!(c.press(1.2, HERE, true, 0.12, DOUBLE), Does::Double);
        assert_eq!(c.click(1.28, HERE), Does::Nothing);
        // the third click of a triple-click does nothing
        assert_eq!(c.press(1.4, HERE, true, 0.12, DOUBLE), Does::Nothing);
        assert_eq!(c.click(1.45, HERE), Does::Nothing);
    }

    #[test]
    fn two_slow_or_distant_clicks_are_two_clicks() {
        let mut c = Clicks::default();
        c.press(1.0, HERE, true, LONG_AGO, DOUBLE);
        c.click(1.05, HERE);
        assert_eq!(c.press(1.45, HERE, true, 0.4, DOUBLE), Does::Nothing);
        assert_eq!(c.click(1.5, HERE), Does::Click);
    }

    #[test]
    fn whoever_needs_longer_in_windows_gets_longer_here() {
        assert_eq!(double_click(0.5), DOUBLE);
        let mut c = Clicks::default();
        c.press(1.0, HERE, true, LONG_AGO, double_click(0.9));
        c.click(1.05, HERE);
        assert_eq!(c.press(1.45, HERE, true, 0.4, double_click(0.9)), Does::Double);
    }

    #[test]
    fn a_question_is_up_for_a_whole_double_click_before_a_yes_counts() {
        let ctx = egui::Context::default();
        assert_eq!(read_after(&ctx), 0.5);
        for (windows, least) in [(0.2, 0.5), (0.5, 0.5), (0.9, f64::from(0.9_f32))] {
            set_double_click(&ctx, windows);
            assert_eq!(read_after(&ctx), least);
        }
    }

    #[test]
    fn half_a_double_click_on_a_dialog_is_not_ours() {
        let mut c = Clicks::default();
        // the first click closed a dialog; the second lands on the picture behind it
        assert_eq!(c.press(1.2, HERE, true, 0.15, DOUBLE), Does::Nothing);
        assert_eq!(c.click(1.25, HERE), Does::Nothing);
        // a press on a strip, or one that closes a menu
        assert_eq!(c.press(3.0, HERE, false, LONG_AGO, DOUBLE), Does::Nothing);
        assert_eq!(c.click(3.05, HERE), Does::Nothing);
    }

    #[test]
    fn a_resize_that_ends_quickly_is_not_a_click() {
        let mut c = Clicks::default();
        c.press(1.0, HERE, true, LONG_AGO, DOUBLE);
        c.spend();
        assert_eq!(c.click(1.3, HERE), Does::Nothing);
    }

    /// Each list of keys is one frame's.
    fn frames(presses: &[(Key, Modifiers)], check: impl Fn(usize, &egui::Context)) {
        let ctx = egui::Context::default();
        for (frame, (key, modifiers)) in presses.iter().enumerate() {
            // egui itself works out which press is a repeat: one of a key that is still down
            let event = egui::Event::Key { key: *key, physical_key: None, pressed: true, repeat: false, modifiers: *modifiers };
            let input = egui::RawInput { events: vec![event], ..Default::default() };
            ctx.run_ui(input, |ui| check(frame, ui.ctx())).textures_delta.clear();
        }
    }

    #[test]
    fn holding_a_key_is_not_pressing_it_again() {
        frames(&[(Key::Space, Modifiers::NONE); 3], |frame, ctx| {
            assert_eq!(fresh(ctx, Key::Space), frame == 0);
            assert!(!fresh(ctx, Key::Space), "taken by the first to ask");
        });
        frames(&[(Key::Period, Modifiers::NONE); 3], |_, ctx| assert_eq!(repeated(ctx, Key::Period), 1));
    }

    #[test]
    fn keys_are_called_what_is_written_on_them() {
        let names = ["Ctrl+Shift+C", "Ctrl+←", "Shift+Arrows", "Arrows", "Delete", "Backspace", "Enter", "F11", "Space", "K", "Double-Click To Rename", ""];
        let on_a_mac = names.map(on_a_mac);
        assert_eq!(on_a_mac, ["⇧⌘C", "⌘←", "⇧ Arrows", "Arrows", "⌘⌫", "⌫", "Return", "⌃⌘F", "Space", "K", "Double-Click To Rename", ""]);
        if cfg!(target_os = "macos") {
            assert_eq!(names.map(|name| key_name(name).to_string()), on_a_mac);
        } else {
            assert_eq!(names.map(|name| key_name(name).to_string()), names);
        }
    }

    #[test]
    fn modifiers_must_match() {
        frames(&[(Key::Enter, Modifiers::ALT)], |_, ctx| {
            assert!(!fresh(ctx, Key::Enter));
            assert!(fresh_with(ctx, Modifiers::ALT, Key::Enter));
        });
        let ctrl = Modifiers { ctrl: true, command: true, ..Default::default() };
        frames(&[(Key::Z, ctrl)], |_, ctx| assert!(fresh_with(ctx, Modifiers::CTRL, Key::Z)));
    }
}
