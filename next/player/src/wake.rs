//! When the controls are up. The pointer brings all of them, playing and jumping by key the control row, and a change of
//! the volume by key only that. They leave quickly, also from a paused picture, which can only be looked at without them.

use eframe::egui::Pos2;

/// Seconds without a movement until they leave.
const PLAYING: f64 = 1.5;
const PAUSED: f64 = 2.5;
/// After the pointer has left the window, and after the window has changed its size, which may move the pointer over it.
const GONE: f64 = 0.3;
const RESIZED: f64 = 0.6;
/// How long a part shown by a key stays.
const KEY: f64 = 0.9;
/// A pointer at rest trembles this much, in points.
const STILL: f32 = 4.0;

/// The parts that are up.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Up {
    pub title: bool,
    pub row: bool,
    pub volume: bool,
}

/// What holds them there.
#[derive(Clone, Copy, Debug, Default)]
pub struct Reasons {
    /// The pointer rests on a control, something is dragged, or a menu is open.
    pub busy: bool,
    /// The timeline is a trim editor for now.
    pub trimming: bool,
}

pub struct Wake {
    /// where the pointer came to rest
    rest: Option<Pos2>,
    /// until when the pointer keeps everything up
    all: f64,
    row: f64,
    volume: f64,
    /// pointer changes before this come from the window's own change
    deaf: f64,
}

impl Default for Wake {
    fn default() -> Self {
        Wake { rest: None, all: 0.0, row: 0.0, volume: 0.0, deaf: 0.0 }
    }
}

impl Wake {
    /// Once a frame: where the pointer is, if it is over the window. A click alone brings nothing up: it stopped the
    /// picture, which is what there is to look at.
    pub fn pointer(&mut self, now: f64, at: Option<Pos2>, paused: bool) {
        let stay = if paused { PAUSED } else { PLAYING };
        match (at, self.rest) {
            _ if now < self.deaf => self.rest = at,
            (Some(at), Some(rest)) if at.distance(rest) < STILL => {}
            (Some(at), Some(_)) => {
                self.rest = Some(at);
                self.all = now + stay;
            }
            // it came in, or the window opened under it
            (Some(at), None) => {
                self.rest = Some(at);
                self.all = now + stay;
            }
            (None, Some(_)) => {
                self.rest = None;
                self.all = self.all.min(now + GONE);
            }
            (None, None) => {}
        }
    }

    /// Tab: whoever goes from control to control needs to see them.
    pub fn show_all(&mut self, now: f64) {
        self.all = self.all.max(now + PAUSED);
    }

    /// Playing, pausing and moving about by key.
    pub fn show_row(&mut self, now: f64) {
        self.row = now + KEY;
    }

    pub fn show_volume(&mut self, now: f64) {
        self.volume = now + KEY;
    }

    pub fn is_volume_shown(&self, now: f64) -> bool {
        now < self.volume
    }

    /// The window has a new size or went fullscreen: the picture is what matters then.
    pub fn resized(&mut self, now: f64) {
        self.deaf = now + GONE;
        self.all = self.all.min(now + RESIZED);
    }

    pub fn up(&self, now: f64, why: Reasons) -> Up {
        let all = why.busy || now < self.all;
        Up { title: all, row: all || why.trimming || now < self.row, volume: all || now < self.row || now < self.volume }
    }

    /// Seconds until something leaves by itself.
    pub fn next_change(&self, now: f64) -> Option<f64> {
        [self.all, self.row, self.volume].into_iter().filter(|t| *t > now).map(|t| t - now).min_by(f64::total_cmp)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HERE: Pos2 = Pos2::new(300.0, 200.0);
    const PLAYING_ON: Reasons = Reasons { busy: false, trimming: false };

    #[test]
    fn a_trembling_pointer_brings_nothing_up() {
        let mut w = Wake::default();
        w.pointer(0.0, Some(HERE), false);
        assert!(w.up(0.1, PLAYING_ON).title);
        w.pointer(5.0, Some(HERE + eframe::egui::vec2(3.0, 0.0)), false);
        assert_eq!(w.up(5.0, PLAYING_ON), Up::default());
        w.pointer(6.0, Some(HERE + eframe::egui::vec2(4.5, 0.0)), false);
        assert_eq!(w.up(6.0, PLAYING_ON), Up { title: true, row: true, volume: true });
        assert_eq!(w.up(7.6, PLAYING_ON), Up::default());
    }

    #[test]
    fn they_leave_soon_after_the_pointer_does() {
        let mut w = Wake::default();
        w.pointer(0.0, Some(HERE), true);
        w.pointer(0.5, None, true);
        assert!(w.up(0.7, PLAYING_ON).title);
        assert!(!w.up(0.81, PLAYING_ON).title);
    }

    #[test]
    fn a_key_shows_only_its_own_part() {
        let mut w = Wake::default();
        w.show_volume(1.0);
        assert_eq!(w.up(1.5, PLAYING_ON), Up { volume: true, ..Default::default() });
        w.show_row(2.0);
        assert_eq!(w.up(2.5, PLAYING_ON), Up { row: true, volume: true, ..Default::default() }, "which the volume is a part of");
        assert_eq!(w.up(3.0, PLAYING_ON), Up::default());
    }

    #[test]
    fn tab_brings_everything_up() {
        let mut w = Wake::default();
        w.show_all(1.0);
        assert_eq!(w.up(3.4, PLAYING_ON), Up { title: true, row: true, volume: true });
        assert_eq!(w.up(3.6, PLAYING_ON), Up::default());
    }

    #[test]
    fn going_fullscreen_does_not_cover_the_picture() {
        let mut w = Wake::default();
        w.pointer(0.0, Some(HERE), false);
        w.resized(1.0);
        // the same pointer is somewhere else in the larger window
        w.pointer(1.1, Some(HERE * 2.0), false);
        assert!(!w.up(1.65, PLAYING_ON).title);
        w.pointer(1.7, Some(HERE * 2.0), false);
        assert!(!w.up(1.7, PLAYING_ON).title, "it hasn't moved since");
        w.pointer(1.8, Some(HERE), false);
        assert!(w.up(1.8, PLAYING_ON).title);
    }

    #[test]
    fn trimming_keeps_the_row() {
        let w = Wake::default();
        assert_eq!(w.up(9.0, Reasons { trimming: true, ..Default::default() }), Up { row: true, ..Default::default() });
        assert!(w.up(9.0, Reasons { busy: true, ..Default::default() }).title);
    }
}
