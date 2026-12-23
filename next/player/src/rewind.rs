//! Back frame by frame. mpv goes to the frame before by way of the keyframe before that, and decodes all there is in
//! between: in a recording that may be 250 frames, for every single step. So a run of frames is fetched on the way, and
//! kept on the graphics card. Every further step is only another picture, and the next run is fetched while there still
//! are some.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use eframe::glow;

use crate::mpv::Mpv;
use crate::scene::{Scene, Target};

/// What the pictures may take on the graphics card, and how many of them there are at least and at most.
const ROOM: usize = 1 << 30;
const FEWEST: usize = 24;
const MOST: usize = 96;
/// So many the first time, for that is waited for. A key that is held gets through them while the next run is fetched.
const FIRST: usize = 20;
/// About what one of them takes, once mpv has jumped.
const EACH: Duration = Duration::from_millis(10);
/// Steps are no further apart than this while there are pictures for them.
const SLOWEST: Duration = Duration::from_millis(70);
/// How long a frame of the window may wait for pictures: with others to show in the meantime, and without.
const WAIT: Duration = Duration::from_millis(9);
const LONG_WAIT: Duration = Duration::from_millis(40);
/// mpv follows to the picture that is shown once nobody has stepped for so long.
const REST: Duration = Duration::from_millis(250);
/// The pictures are given up after so long.
const KEPT: Duration = Duration::from_secs(15);
/// After so long without an answer from mpv it is left to do this its own way.
const GIVE_UP: Duration = Duration::from_secs(4);

/// mpv stops at the first frame that is no more than this before the spot it is sent to.
const SLACK: f64 = 0.005;

/// Where to send mpv for the frame at `at` and not the one before.
pub fn aimed(at: f64, frame: f64) -> f64 {
    at + (SLACK - frame / 2.0).max(0.0)
}

struct Shot<P> {
    at: f64,
    picture: P,
}

/// Pictures that follow each other without a gap, and which of them is shown in place of mpv's own.
struct Strip<P> {
    shots: VecDeque<Shot<P>>,
    shown: Option<usize>,
    /// the first of them is the clip's first
    whole: bool,
}

impl<P> Strip<P> {
    fn new() -> Strip<P> {
        Strip { shots: VecDeque::new(), shown: None, whole: false }
    }

    /// The picture that is shown, or else the one of this moment.
    fn here(&self, at: f64, frame: f64) -> Option<usize> {
        self.shown.or_else(|| self.shots.iter().position(|s| (s.at - at).abs() < frame / 4.0))
    }

    /// Steps back, as far as there are pictures for them. Those that have piled up are made good over several frames of the
    /// window, not in one leap. Whether another one is shown now.
    fn back(&mut self, at: f64, frame: f64, steps: &mut u32) -> bool {
        let Some(here) = self.here(at, frame) else { return false };
        let to = here.saturating_sub((*steps).min(1 + *steps / 6) as usize);
        *steps -= (here - to) as u32;
        if to == 0 && self.whole {
            *steps = 0;
        }
        if to < here {
            self.shown = Some(to);
        }
        to < here
    }

    /// The same the other way. False when there is none.
    fn on(&mut self) -> bool {
        let next = self.shown.map(|i| i + 1).filter(|i| *i < self.shots.len());
        self.shown = next.or(self.shown);
        next.is_some()
    }

    /// These come before the ones there are, and end with the first of those, or with the one that was on screen. Returns
    /// what there is no more need for.
    fn add(&mut self, mut got: Vec<Shot<P>>, whole: bool, most: usize) -> Vec<P> {
        let mut spare = Vec::new();
        if self.shots.is_empty() {
            self.shown = got.len().checked_sub(1);
        } else {
            spare.extend(got.pop().map(|s| s.picture));
            self.shown = self.shown.map(|i| i + got.len());
        }
        got.into_iter().rev().for_each(|shot| self.shots.push_front(shot));
        self.whole = whole;
        while self.shots.len() > most && self.shown.is_none_or(|i| i + 2 < self.shots.len()) {
            spare.extend(self.shots.pop_back().map(|s| s.picture));
        }
        spare
    }
}

/// A run of pictures that is being fetched.
struct Fill {
    /// up to the frame at this moment
    until: f64,
    got: Vec<Shot<Target>>,
    /// The first picture. mpv only says that it has jumped once somebody has taken that.
    first: Option<Target>,
    /// mpv has jumped to the first of them
    landed: bool,
    whole: bool,
    count: usize,
    began: Instant,
    /// when there was the last sign of life
    since: Instant,
}

pub struct Rewind {
    strip: Strip<Target>,
    spare: Vec<Target>,
    size: [i32; 2],
    /// see `Mpv::changes`
    changes: u32,
    fill: Option<Fill>,
    last: Option<Instant>,
    /// when the picture last changed, and how long the last jump took
    moved: Instant,
    jump: Duration,
    /// it didn't work, for whatever reason
    broken: bool,
}

/// What has to be done after `run`.
#[derive(PartialEq)]
pub enum Next {
    Nothing,
    /// mpv is to go where the picture is that is shown
    Follow,
    /// mpv has to do the steps itself
    Plain,
}

impl Rewind {
    pub fn new() -> Rewind {
        Rewind { strip: Strip::new(), spare: Vec::new(), size: [0; 2], changes: 0, fill: None, last: None, moved: Instant::now(), jump: Duration::ZERO, broken: false }
    }

    /// Whether the picture on screen isn't mpv's own, which is busy with others.
    pub fn is_active(&self) -> bool {
        self.fill.is_some() || self.strip.shown.is_some()
    }

    /// Where the picture on screen is from.
    pub fn position(&self) -> Option<f64> {
        let shown = self.strip.shown.map(|i| self.strip.shots[i].at);
        shown.or(self.fill.as_ref().map(|fill| fill.until))
    }

    /// Whether mpv is on its way for it, and since when.
    pub fn jumping(&self) -> Option<Instant> {
        self.fill.as_ref().filter(|fill| !fill.landed).map(|fill| fill.since)
    }

    pub fn landed(&mut self) {
        if let Some(fill) = &mut self.fill {
            (fill.landed, fill.since) = (true, Instant::now());
            self.jump = fill.began.elapsed();
        }
    }

    /// One frame on, if its picture is there.
    pub fn on(&mut self, gl: &glow::Context, scene: &Scene) -> bool {
        self.last = Some(Instant::now());
        let any = self.strip.on();
        if any {
            self.show(gl, scene);
        }
        any
    }

    /// From here on it is mpv's own picture again. The others stay, for whoever goes on stepping.
    pub fn leave(&mut self, mpv: &Mpv) {
        self.strip.shown = None;
        let Some(fill) = self.fill.take() else { return };
        if let Some(last) = fill.got.last().filter(|_| fill.landed) {
            // a step under way would have it paused after whatever comes next
            mpv.await_next(last.at, Duration::from_millis(60));
        }
        self.spare.extend(fill.got.into_iter().map(|s| s.picture).chain(fill.first));
    }

    /// Another clip.
    pub fn forget(&mut self) {
        let strip = std::mem::replace(&mut self.strip, Strip::new());
        self.spare.extend(strip.shots.into_iter().map(|s| s.picture));
        self.spare.extend(self.fill.take().into_iter().flat_map(|fill| fill.got.into_iter().map(|s| s.picture).chain(fill.first)));
        self.broken = false;
    }

    /// Give back what the pictures take up, once nobody needs them.
    pub fn tidy(&mut self, gl: &glow::Context, playing: bool) -> Option<Duration> {
        if self.is_active() || (self.strip.shots.is_empty() && self.spare.is_empty()) {
            return None;
        }
        let left = KEPT.checked_sub(self.last.map_or(KEPT, |last| last.elapsed())).filter(|left| !playing && !left.is_zero());
        if left.is_none() {
            let broken = self.broken;
            self.forget();
            self.broken = broken;
            self.spare.drain(..).for_each(|picture| unsafe { picture.delete(gl) });
        }
        left
    }

    /// Once a frame while there are steps to make or something is under way. `at`: where the playhead is. `idle`: mpv is
    /// nowhere on its way.
    pub fn run(&mut self, gl: &glow::Context, scene: &Scene, mpv: &Mpv, at: f64, steps: &mut u32, idle: bool) -> Next {
        if self.broken {
            return Next::Plain;
        }
        let state = mpv.state();
        let frame = if state.fps > 0.0 { 1.0 / state.fps } else { 1.0 / 30.0 };
        if self.size != scene.size() || self.changes != mpv.changes() {
            if self.is_active() {
                self.leave(mpv);
                return Next::Follow;
            }
            self.forget();
            self.spare.drain(..).for_each(|picture| unsafe { picture.delete(gl) });
            (self.size, self.changes) = (scene.size(), mpv.changes());
        }
        if self.fill.as_ref().is_some_and(|fill| fill.since.elapsed() > GIVE_UP) {
            self.broken = true;
            return Next::Follow;
        }
        if self.fill.is_some() {
            if let Err(why) = self.fetch(gl, scene, mpv, frame) {
                if cfg!(debug_assertions) {
                    eprintln!("no pictures to step back to: {why}");
                }
                self.broken = true;
                return Next::Follow;
            }
        }
        if *steps > 0 {
            self.last = Some(Instant::now());
        }
        if self.moved.elapsed() >= self.pace() && self.strip.back(at, frame, steps) {
            self.moved = Instant::now();
            self.show(gl, scene);
        }
        let most = (ROOM / (4 * self.size[0].max(1) as usize * self.size[1].max(1) as usize)).clamp(FEWEST, MOST);
        let more = most / 2 - 2;
        if self.fill.is_none() && idle {
            let here = self.strip.here(at, frame);
            let (until, count) = match here {
                None if *steps > 0 => {
                    let old = std::mem::replace(&mut self.strip, Strip::new());
                    self.spare.extend(old.shots.into_iter().map(|s| s.picture));
                    (Some(at), FIRST)
                }
                Some(i) if !self.strip.whole && self.strip.shown.is_some() && (i < more * 3 / 4 || *steps > 0) => (self.strip.shots.front().map(|s| s.at), more),
                _ => (None, 0),
            };
            if let Some(until) = until {
                if until < frame / 2.0 {
                    // there is nothing before it
                    *steps = 0;
                    self.strip.whole = true;
                } else {
                    // what is on screen stays there while mpv goes elsewhere
                    if !self.strip.shown.is_some() && !scene.keep(gl) {
                        return Next::Plain;
                    }
                    let from = until - count as f64 * frame;
                    self.fill = Some(Fill { until, got: Vec::new(), first: None, landed: false, whole: from < frame / 2.0, count, began: Instant::now(), since: Instant::now() });
                    mpv.seek(aimed(from.max(0.0), frame));
                }
            }
        }
        let resting = self.fill.is_none() && *steps == 0 && self.last.is_none_or(|last| last.elapsed() >= REST);
        if self.strip.shown.is_some() && resting { Next::Follow } else { Next::Nothing }
    }

    /// How long a picture stays at least. While others are being fetched the ones there are have to do: rather a little
    /// slower than all at once and then none.
    fn pace(&self) -> Duration {
        let (Some(fill), Some(left)) = (&self.fill, self.strip.shown.filter(|left| *left > 0)) else { return Duration::ZERO };
        let to_jump = if fill.landed { Duration::ZERO } else { self.jump.saturating_sub(fill.began.elapsed()) };
        let to_come = to_jump + EACH * fill.count.saturating_sub(fill.got.len()) as u32;
        (to_come / left as u32).min(SLOWEST)
    }

    /// When to come back to have mpv follow.
    pub fn rests_in(&self) -> Option<Duration> {
        self.strip.shown.map(|_| REST.saturating_sub(self.last.map_or(REST, |last| last.elapsed())))
    }

    pub fn is_fetching(&self) -> bool {
        self.fill.is_some()
    }

    fn show(&self, gl: &glow::Context, scene: &Scene) {
        if let Some(shot) = self.strip.shown.and_then(|i| self.strip.shots.get(i)) {
            scene.show(gl, &shot.picture);
        }
    }

    /// Take the picture mpv is at, have it go one on, and so forth until the last one that is wanted.
    fn fetch(&mut self, gl: &glow::Context, scene: &Scene, mpv: &Mpv, frame: f64) -> Result<(), String> {
        let until = Instant::now() + if self.strip.shown.is_some_and(|i| i > 0) { WAIT } else { LONG_WAIT };
        let Some(fill) = &mut self.fill else { return Ok(()) };
        let (size, spare) = (self.size, &mut self.spare);
        let mut take = || {
            let mut picture = spare.pop().map_or_else(|| unsafe { Target::new(gl, glow::RGBA8) }, Ok)?;
            if picture.size() != size {
                unsafe { picture.resize(gl, size) }?;
            }
            scene.draw(gl, &picture);
            Ok::<Target, String>(picture)
        };
        if !fill.landed {
            if fill.first.is_none() && mpv.await_fresh(until.saturating_duration_since(Instant::now())) {
                fill.first = Some(take()?);
            }
            return Ok(());
        }
        loop {
            let at = match fill.got.last() {
                None => mpv.state().position,
                Some(last) => match mpv.await_next(last.at, until.saturating_duration_since(Instant::now())) {
                    Some(at) => at,
                    None => return Ok(()),
                },
            };
            let first = fill.first.take().filter(|_| !mpv.await_fresh(Duration::ZERO));
            let picture = first.map_or_else(&mut take, Ok)?;
            fill.since = Instant::now();
            fill.got.push(Shot { at, picture });
            if at > fill.until - frame / 4.0 {
                break;
            }
            if fill.got.len() > 2 * MOST {
                return Err("far more frames than there were to be".into());
            }
            mpv.next_frame();
            if Instant::now() >= until {
                return Ok(());
            }
        }
        if let Some(fill) = self.fill.take() {
            let most = (ROOM / (4 * self.size[0].max(1) as usize * self.size[1].max(1) as usize)).clamp(FEWEST, MOST);
            self.spare.extend(self.strip.add(fill.got, fill.whole, most));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAME: f64 = 0.01;

    /// Frames 10 ms apart, each with its number for a picture.
    fn run(from: u32, to: u32) -> Vec<Shot<u32>> {
        (from..=to).map(|n| Shot { at: f64::from(n) * FRAME, picture: n }).collect()
    }

    fn shown(strip: &Strip<u32>) -> Option<u32> {
        strip.shown.map(|i| strip.shots[i].picture)
    }

    #[test]
    fn one_frame_after_the_other_and_back_again() {
        let mut strip = Strip::new();
        let (at, mut steps) = (0.2, 1);
        assert!(!strip.back(at, FRAME, &mut steps), "there is none yet");
        strip.add(run(15, 20), false, 24);
        assert_eq!(shown(&strip), Some(20), "the one that was on screen all along");
        assert!(strip.back(at, FRAME, &mut steps));
        assert_eq!((shown(&strip), steps), (Some(19), 0));
        // further than there are pictures: the rest waits for more
        steps = 6;
        assert!(strip.back(at, FRAME, &mut steps));
        assert_eq!((shown(&strip), steps), (Some(17), 4), "not all at once");
        while strip.back(at, FRAME, &mut steps) {}
        assert_eq!((shown(&strip), steps), (Some(15), 2));
        assert_eq!(strip.add(run(5, 15), false, 24), [15], "that one was there already");
        assert_eq!(shown(&strip), Some(15));
        while strip.back(at, FRAME, &mut steps) {}
        assert_eq!((shown(&strip), steps), (Some(13), 0));
        assert!(strip.on() && shown(&strip) == Some(14));
        // mpv shows it itself now: it is still known where that is
        strip.shown = None;
        assert_eq!(strip.here(0.1401, FRAME), Some(9));
        assert_eq!(strip.here(0.3, FRAME), None);
    }

    #[test]
    fn the_clip_begins_with_its_first_frame() {
        let mut strip = Strip::new();
        strip.add(run(0, 2), true, 24);
        let mut steps = 5;
        while strip.back(0.02, FRAME, &mut steps) {}
        assert_eq!((shown(&strip), steps), (Some(0), 0));
        steps = 1;
        assert!(!strip.back(0.0, FRAME, &mut steps));
        assert_eq!(steps, 0);
    }

    #[test]
    fn the_last_ones_make_room() {
        let mut strip = Strip::new();
        strip.add(run(50, 60), false, 12);
        let mut steps = 8;
        while strip.back(0.6, FRAME, &mut steps) {}
        let gone = strip.add(run(40, 50), false, 12);
        assert_eq!(gone, [50, 60, 59, 58, 57, 56, 55, 54]);
        assert_eq!((shown(&strip), strip.shots.len()), (Some(52), 14), "with a way on");
    }

    #[test]
    fn mpv_lands_on_the_frame_and_not_beside_it() {
        for fps in [24.0, 60.0, 120.0, 240.0, 300.0] {
            let frame = 1.0 / fps;
            let to = aimed(1.0, frame);
            assert!(1.0 >= to - SLACK && 1.0 - frame < to - SLACK, "{fps}");
        }
    }
}
