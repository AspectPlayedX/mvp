//! The stretch picked for a cut, and how its markers move.

/// The shortest stretch that can be cut.
pub const SHORTEST: f64 = 0.1;

/// In seconds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Trim {
    pub start: f64,
    pub end: f64,
    /// Where T was pressed, while waiting for the second T: until then the stretch runs from here to the playhead.
    pub anchor: Option<f64>,
}

impl Trim {
    /// T pressed: mark from here, and follow the playhead until T is pressed again.
    pub fn marking(at: f64, duration: f64) -> Trim {
        // a hair after the beginning is meant to be the beginning
        let at = if at < 0.5 { 0.0 } else { at };
        let mut trim = Trim { start: at, end: at, anchor: Some(at) };
        trim.follow(at, duration);
        trim
    }

    /// From the menu: everything from the playhead on, ready to adjust with the mouse.
    pub fn rest_of(at: f64, duration: f64) -> Trim {
        let start = if at > 0.5 && at < duration - 1.0 { at } else { 0.0 };
        Trim { start, end: duration, anchor: None }
    }

    /// While marking, the stretch is whatever lies between the first mark and the playhead, either way round.
    pub fn follow(&mut self, position: f64, duration: f64) {
        let Some(anchor) = self.anchor else { return };
        let (a, b) = if position < anchor { (position, anchor) } else { (anchor, position) };
        self.end = b.max(a + SHORTEST).min(duration);
        self.start = a.min(self.end - SHORTEST).max(0.0);
    }

    /// The second T: the stretch from the first mark to here. False when the two are too close to cut.
    pub fn finish(&mut self, position: f64, duration: f64) -> bool {
        let Some(anchor) = self.anchor else { return true };
        if (position - anchor).abs() < SHORTEST {
            return false;
        }
        self.follow(position, duration);
        self.anchor = None;
        true
    }

    /// The start marker, set to the playhead. Past the end marker there is no stretch between the two, so what is meant
    /// is a new one: from here to the end of the clip.
    pub fn start_here(&mut self, position: f64, duration: f64) {
        if position >= self.end - SHORTEST {
            self.end = duration;
        }
        self.set_start(position);
    }

    /// The end marker, likewise.
    pub fn end_here(&mut self, position: f64, duration: f64) {
        if position <= self.start + SHORTEST {
            self.start = 0.0;
        }
        self.set_end(position, duration);
    }

    /// The start marker, dragged: it stops at the other one.
    pub fn set_start(&mut self, position: f64) {
        self.anchor = None;
        self.start = position.min(self.end - SHORTEST).max(0.0);
    }

    pub fn set_end(&mut self, position: f64, duration: f64) {
        self.anchor = None;
        self.end = position.max(self.start + SHORTEST).min(duration);
    }

    pub fn length(&self) -> f64 {
        self.end - self.start
    }
}

/// Pulls a dragged marker onto a nearby spot, and holds it there a little longer than it took to catch it.
/// All in pixels: `at` is where the pointer puts it, `caught` where it is held already.
pub fn snap(at: f32, spots: impl IntoIterator<Item = f32>, caught: Option<f32>) -> Option<f32> {
    const CATCH: f32 = 5.0;
    const LET_GO: f32 = 8.0;
    caught.filter(|spot| (at - spot).abs() < LET_GO).or_else(|| {
        let near = spots.into_iter().map(|spot| ((at - spot).abs(), spot)).filter(|(away, _)| *away < CATCH);
        near.min_by(|a, b| a.0.total_cmp(&b.0)).map(|(_, spot)| spot)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_stretch_follows_the_playhead_either_way_until_the_second_mark() {
        let mut t = Trim::marking(10.0, 60.0);
        t.follow(14.0, 60.0);
        assert_eq!((t.start, t.end), (10.0, 14.0));
        t.follow(7.0, 60.0);
        assert_eq!((t.start, t.end), (7.0, 10.0));
        assert!(t.finish(13.5, 60.0));
        assert_eq!(t, Trim { start: 10.0, end: 13.5, anchor: None });
        t.follow(30.0, 60.0);
        assert_eq!(t.end, 13.5, "both ends are set now");
    }

    #[test]
    fn two_marks_on_one_spot_are_no_stretch() {
        let mut t = Trim::marking(10.0, 60.0);
        assert!(!t.finish(10.05, 60.0));
        assert!(t.anchor.is_some(), "still waiting for the end");
    }

    #[test]
    fn the_markers_never_cross_or_leave_the_clip() {
        let mut t = Trim { start: 5.0, end: 10.0, anchor: None };
        t.set_start(12.0);
        assert_eq!(t.start, 10.0 - SHORTEST);
        t.set_end(1.0, 60.0);
        assert_eq!(t.end, t.start + SHORTEST);
        t.set_end(99.0, 60.0);
        assert_eq!(t.end, 60.0);
        t.set_start(-3.0);
        assert_eq!(t.start, 0.0);
        let at_the_end = Trim::marking(60.0, 60.0);
        assert!(at_the_end.start < at_the_end.end && at_the_end.end <= 60.0);
    }

    #[test]
    fn a_mark_just_after_the_beginning_is_the_beginning() {
        assert_eq!(Trim::marking(0.3, 60.0).start, 0.0);
        assert_eq!(Trim::rest_of(0.3, 60.0).start, 0.0);
        assert_eq!(Trim::rest_of(59.5, 60.0).start, 0.0, "nothing left to keep after it");
        assert_eq!(Trim::rest_of(20.0, 60.0).start, 20.0);
    }

    #[test]
    fn a_marker_set_beyond_the_other_starts_a_new_stretch() {
        let mut t = Trim { start: 2.0, end: 5.0, anchor: None };
        t.start_here(8.0, 60.0);
        assert_eq!((t.start, t.end), (8.0, 60.0));
        t.end_here(3.0, 60.0);
        assert_eq!((t.start, t.end), (0.0, 3.0));
        t.start_here(1.0, 60.0);
        assert_eq!((t.start, t.end), (1.0, 3.0));
    }

    #[test]
    fn a_marker_sticks_a_little() {
        assert_eq!(snap(104.0, [50.0, 100.0], None), Some(100.0));
        assert_eq!(snap(106.0, [50.0, 100.0], None), None);
        assert_eq!(snap(106.0, [50.0, 100.0], Some(100.0)), Some(100.0));
        assert_eq!(snap(109.0, [50.0, 100.0], Some(100.0)), None);
        assert_eq!(snap(100.0, [98.0, 101.0], None), Some(101.0), "the nearest wins");
    }
}
