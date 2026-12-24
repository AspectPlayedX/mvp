//! Playing, pausing and getting about in a clip, as the person at the screen sees it. What they do shows in the same
//! frame; mpv is told, and catches up.

use std::path::Path;
use std::time::{Duration, Instant};

use eframe::{egui, glow};

use crate::input::SETTLE;
use crate::mpv::{Event, Mpv};
use crate::rewind::{aimed, Next, Rewind};
use crate::scene::Scene;

/// After this a jump counts as done even if mpv never said so.
const LONGEST_SEEK: Duration = Duration::from_secs(3);
/// Steps back that may wait for their pictures, and for each other where mpv makes them. Then each takes a while in a clip
/// with few keyframes.
const MOST_STEPS: u32 = 30;
const MOST_PLAIN_STEPS: u32 = 5;
/// mpv plays for the length of a frame to step one on. It is paused all the same.
const STEP: Duration = Duration::from_millis(150);

pub const SPEEDS: [f64; 8] = [0.1, 0.25, 0.5, 0.75, 1.0, 1.25, 1.5, 2.0];

/// One exact jump at a time, always to the latest spot asked for, so the picture shows the very frame under the pointer
/// and never falls behind a queue of jumps.
#[derive(Default)]
struct Seeks {
    /// Where the playhead is drawn until the picture gets there.
    aim: Option<f64>,
    waiting: Option<f64>,
    under_way: Option<Instant>,
}

impl Seeks {
    fn to(&mut self, seconds: f64) {
        self.aim = Some(seconds);
        self.waiting = Some(seconds);
    }

    /// The jump to make now, if it is time for one.
    fn next(&mut self) -> Option<f64> {
        if self.under_way.is_some_and(|since| since.elapsed() > LONGEST_SEEK) {
            self.under_way = None;
        }
        if self.under_way.is_some() {
            return None;
        }
        let to = self.waiting.take()?;
        self.under_way = Some(Instant::now());
        Some(to)
    }

    fn landed(&mut self) {
        self.under_way = None;
    }

    fn is_idle(&self) -> bool {
        self.under_way.is_none() && self.waiting.is_none()
    }
}

/// Past the end of any clip.
const BEYOND: f64 = 1e6;

/// The picture was clicked while playing. It stands still from that very frame on, but mpv is only told once it is
/// clear that no second click follows: a double-click is for fullscreen and must not disturb playback.
struct Frozen {
    at: f64,
    since: f64,
    settled: bool,
}

/// Playback in this frame.
#[derive(Clone, Copy, Debug, Default)]
pub struct Now {
    pub loaded: bool,
    pub paused: bool,
    /// played to the end, and resting on the last frame
    pub ended: bool,
    pub position: f64,
    pub duration: f64,
    pub volume: f64,
    pub muted: bool,
    pub speed: f64,
    /// frames per second, 0 when unknown
    pub fps: f64,
}

pub struct Transport {
    pub mpv: Mpv,
    /// have the picture drawn again
    redraw: Box<dyn Fn()>,
    seeks: Seeks,
    frozen: Option<Frozen>,
    /// the still picture was clicked: it starts to move once no second click can follow
    starting: Option<f64>,
    /// it moves because of the last click
    started: bool,
    /// it stands still because of the last click
    halted: bool,
    /// it was playing before the timeline, a marker or an arrow key was held
    resume: bool,
    /// it was sent to its end, and has stood there since
    at_end: bool,
    /// steps back still to make
    steps: u32,
    stepped: Option<Instant>,
    /// the pictures for them, and steps on through those
    rewind: Rewind,
    ahead: u32,
    /// the picture on screen stays until mpv has got to where that is from
    covered: bool,
    /// the file has been opened, so there is something to show
    loaded: bool,
    /// a file was asked for and its first picture isn't up yet
    opening: bool,
    /// where that file was to begin
    from: f64,
    /// it is played from here to there; further than any clip, to its end
    part: (f64, f64),
}

impl Transport {
    pub fn new(mpv: Mpv, redraw: impl Fn() + 'static) -> Transport {
        Transport {
            mpv,
            redraw: Box::new(redraw),
            seeks: Seeks::default(),
            frozen: None,
            starting: None,
            started: false,
            halted: false,
            resume: false,
            at_end: false,
            steps: 0,
            stepped: None,
            rewind: Rewind::new(),
            ahead: 0,
            covered: false,
            loaded: false,
            opening: false,
            from: 0.0,
            part: (0.0, f64::INFINITY),
        }
    }

    /// mpv is opening a file.
    pub fn expect(&mut self, start: f64) {
        self.forget();
        self.from = start;
        (self.loaded, self.opening) = (false, true);
        self.seeks.under_way = Some(Instant::now());
    }

    /// Files opened from now on are played from here to there only, or as a whole. mpv has to be told where to stop.
    pub fn limit(&mut self, part: Option<(f64, f64)>) {
        self.part = part.unwrap_or((0.0, f64::INFINITY));
    }

    /// Open a file. The picture before it stays up until its own is there.
    pub fn open(&mut self, path: &Path, start: f64, play: bool, looped: bool) {
        self.expect(start);
        self.mpv.load(path, start, looped);
        self.mpv.set_paused(!play);
        self.mpv.set_speed(1.0);
    }

    pub fn close(&mut self) {
        self.forget();
        (self.loaded, self.opening) = (false, false);
        self.mpv.close();
    }

    fn forget(&mut self) {
        self.seeks = Seeks::default();
        (self.frozen, self.starting, self.stepped, self.steps, self.resume) = (None, None, None, 0, false);
        (self.started, self.halted, self.at_end) = (false, false, false);
        self.rewind.forget();
        (self.ahead, self.covered) = (0, false);
    }

    /// What has happened in mpv. Returns what the player has to act on: a file that opened, or one that won't.
    pub fn listen(&mut self) -> Vec<Event> {
        let events: Vec<Event> = self.mpv.events().collect();
        for event in &events {
            match event {
                Event::Loaded(_) => self.loaded = true,
                Event::NoSubtitles(_) => {}
                Event::Failed(_) => {
                    self.forget();
                    (self.loaded, self.opening) = (false, false);
                }
                Event::Seeked if self.rewind.jumping().is_some() => {
                    self.rewind.landed();
                    (self.redraw)();
                }
                Event::Seeked => {
                    self.seeks.landed();
                    self.covered &= !self.seeks.is_idle();
                    self.opening = false;
                    (self.redraw)();
                }
            }
        }
        events
    }

    /// Whether the picture on screen isn't the one mpv is at, and whether mpv's frames are being collected meanwhile.
    pub fn is_covered(&self) -> [bool; 2] {
        let active = self.rewind.is_active();
        [self.covered || active, active]
    }

    /// Once a frame, before the picture is painted: the steps back.
    pub fn rewind(&mut self, ctx: &egui::Context, gl: &glow::Context, scene: &Scene) {
        if self.steps == 0 && self.ahead == 0 && !self.rewind.is_active() {
            let playing = !self.now().paused;
            if let Some(left) = self.rewind.tidy(gl, playing) {
                ctx.request_repaint_after(left);
            }
            return;
        }
        let at = self.now().position;
        for _ in 0..std::mem::take(&mut self.ahead) {
            if !self.rewind.on(gl, scene) {
                // past the last of them
                let state = self.mpv.state();
                let to = self.now().position + if state.fps > 0.0 { 1.0 / state.fps } else { 0.0 };
                return self.seek(to);
            }
        }
        if self.steps > 0 && !self.mpv.state().pictured {
            self.steps = 0;
        }
        match self.rewind.run(gl, scene, &self.mpv, at, &mut self.steps, self.seeks.is_idle()) {
            Next::Nothing => {}
            Next::Follow => self.follow(),
            // as `run` does it
            Next::Plain => {
                self.steps = self.steps.min(MOST_PLAIN_STEPS);
                return;
            }
        }
        if self.rewind.is_fetching() {
            ctx.request_repaint();
        } else if let Some(left) = self.rewind.rests_in() {
            ctx.request_repaint_after(left + Duration::from_millis(1));
        }
        self.stepped = Some(Instant::now());
    }

    /// mpv goes where the picture is that is shown, under that picture.
    fn follow(&mut self) {
        let Some(at) = self.rewind.position() else { return };
        self.uncover();
        let fps = self.mpv.state().fps;
        self.seeks.to(at);
        self.seeks.waiting = Some(aimed(at, if fps > 0.0 { 1.0 / fps } else { 1.0 / 30.0 }));
    }

    /// mpv is to go somewhere: from there on its own picture is shown again.
    fn uncover(&mut self) {
        if !self.rewind.is_active() {
            return;
        }
        if let Some(since) = self.rewind.jumping() {
            // that one has to land first
            self.seeks.under_way = Some(since);
        }
        self.rewind.leave(&self.mpv);
        self.stepped = Some(Instant::now());
        self.covered = true;
    }

    /// Once a frame, after input. `held`: something on the timeline is held, so the picture waits under it; otherwise it
    /// would run away from a pointer that rests, with bits of sound between the jumps.
    pub fn run(&mut self, ctx: &egui::Context, held: bool) {
        let (now, button) = ctx.input(|i| (i.time, i.pointer.primary_down()));
        self.settle(now, button);
        let state = self.mpv.state();
        let stepping = self.rewind.is_active() || self.stepped.is_some_and(|at| at.elapsed() < STEP);
        if held && !state.paused && !self.resume && self.frozen.is_none() && !stepping {
            self.resume = true;
            self.mpv.set_paused(true);
        }
        if !state.paused && self.seeks.is_idle() && state.position + 1.0 < state.duration {
            // it has begun again by itself, in a loop
            self.at_end = false;
        }
        if let Some(to) = self.seeks.next() {
            self.mpv.seek(to);
        }
        if self.steps > 0 && self.seeks.is_idle() && !self.rewind.is_active() {
            let first = state.position < if state.fps > 0.0 { 0.5 / state.fps } else { 0.001 };
            if first {
                // in a looped clip the lap before comes in front of it
                self.steps = 0;
            } else {
                self.steps -= 1;
                self.seeks.under_way = Some(Instant::now());
                self.mpv.previous_frame();
            }
        }
        // mpv starts by itself when the jump under way lands; only one that still waits must go first
        if !held && self.resume && self.seeks.waiting.is_none() {
            self.resume = false;
            self.mpv.set_paused(false);
        }
        if self.seeks.is_idle() && std::mem::take(&mut self.covered) {
            (self.redraw)();
        }
        if self.seeks.is_idle() && !held {
            self.seeks.aim = None;
            if self.frozen.as_ref().is_some_and(|f| f.settled) {
                self.frozen = None;
                (self.redraw)();
            }
        }
        if self.seeks.under_way.is_some() {
            ctx.request_repaint_after(LONGEST_SEEK);
        }
        let waiting = self.frozen.as_ref().filter(|f| !f.settled).map(|f| f.since).or(self.starting);
        if let Some(since) = waiting {
            ctx.request_repaint_after(Duration::from_secs_f64((since + SETTLE - now).max(0.0) + 0.001));
        }
        if self.stepped.is_some_and(|at| at.elapsed() < STEP) {
            ctx.request_repaint_after(STEP);
        }
    }

    fn settle(&mut self, now: f64, button: bool) {
        if button {
            return;
        }
        if let Some(frozen) = self.frozen.as_mut().filter(|f| !f.settled && now - f.since >= SETTLE) {
            // mpv has played on under the still picture: back to the frame that was clicked
            frozen.settled = true;
            self.mpv.set_paused(true);
            self.seeks.to(frozen.at);
            self.halted = true;
        }
        if self.starting.is_some_and(|since| now - since >= SETTLE) {
            self.starting = None;
            self.play();
            self.started = true;
        }
    }

    pub fn now(&self) -> Now {
        let state = self.mpv.state();
        let stepping = self.stepped.is_some_and(|at| at.elapsed() < STEP);
        let ended = self.loaded && state.ended && self.seeks.aim.is_none() && self.starting.is_none();
        let position = self.frozen.as_ref().map(|f| f.at).or(self.rewind.position()).or(self.seeks.aim).unwrap_or(state.position);
        let mut duration = state.duration;
        if state.unsure && duration > 0.0 && position < BEYOND {
            // at least as long as where it is on its way to
            duration = duration.max(position);
        }
        Now {
            loaded: self.loaded,
            paused: self.frozen.is_some() || self.rewind.is_active() || (stepping && !self.resume) || (state.paused && !self.resume && self.starting.is_none()),
            ended,
            position: position.clamp(0.0, if duration > 0.0 { duration } else { f64::MAX }),
            duration,
            volume: state.volume,
            muted: state.muted,
            speed: state.speed,
            fps: state.fps,
        }
    }

    /// The picture stands still although mpv may be playing.
    pub fn is_frozen(&self) -> bool {
        self.frozen.is_some()
    }

    pub fn is_opening(&self) -> bool {
        self.opening
    }

    /// Where the open file was asked to begin, or the one that is being opened.
    pub fn began(&self) -> f64 {
        self.from
    }

    /// Whether the picture on screen is the one the playhead is at.
    pub fn is_settled(&self) -> bool {
        self.seeks.is_idle() && self.frozen.is_none()
    }

    pub fn seek(&mut self, seconds: f64) {
        if !self.loaded {
            return;
        }
        let state = self.mpv.state();
        if state.duration <= 0.0 && seconds == f64::MAX {
            // nobody knows how long it is, so there is no going to its end
            return;
        }
        // where the end isn't known yet, mpv stops there by itself; where only a part is played, its last picture is the end
        let last = if state.unsure { BEYOND } else { state.duration };
        self.uncover();
        let last = last.min(self.part.1 - if state.fps > 0.0 { 1.0 / state.fps } else { 0.05 }).max(self.part.0);
        let to = seconds.clamp(self.part.0, last);
        if let Some(frozen) = self.frozen.as_mut().filter(|f| !f.settled) {
            // the click just before has paused it, and this is where it rests now
            (frozen.at, frozen.settled) = (to, true);
            self.mpv.set_paused(true);
        }
        (self.halted, self.steps, self.at_end) = (false, 0, seconds >= state.duration.min(self.part.1));
        self.seeks.to(to);
    }

    /// From a key, or its button: at once. A clip that is still being opened then opens paused.
    pub fn play_pause(&mut self) {
        if !self.loaded && !self.opening {
            return;
        }
        let now = self.now();
        if now.paused || now.ended {
            self.play();
        } else {
            self.pause();
        }
    }

    pub fn pause(&mut self) {
        (self.starting, self.resume, self.halted) = (None, false, false);
        if self.frozen.is_none() && !self.rewind.is_active() {
            self.mpv.set_paused(true);
        }
    }

    /// Go on, or start over from the end.
    pub fn play(&mut self) {
        let now = self.now();
        if self.rewind.is_active() {
            // it goes on from the picture that is shown, once mpv is there
            self.follow();
            (self.starting, self.resume, self.steps, self.halted, self.at_end) = (None, true, 0, false, false);
            return;
        }
        // On the last frame there is nothing left to play. Where the sound goes on for longer than the picture that frame comes
        // well before the end, and an older mpv says that a paused clip has ended only once it is to go on.
        let last = now.duration.min(self.part.1) - if now.fps > 0.0 { 1.5 / now.fps } else { 0.05 };
        let resting = now.paused && (self.at_end || now.position >= last && !self.mpv.state().unsure);
        if self.loaded && (now.ended || resting) {
            self.seeks.to(self.part.0);
        }
        if self.frozen.take().is_some() {
            (self.redraw)();
        }
        (self.starting, self.resume, self.steps, self.stepped, self.halted, self.at_end) = (None, false, 0, None, false, false);
        self.mpv.set_paused(false);
    }

    /// The picture was clicked.
    pub fn click(&mut self, now: f64) {
        if !self.loaded {
            return;
        }
        let shown = self.now();
        (self.started, self.halted) = (false, false);
        if shown.paused || shown.ended {
            self.starting = Some(now);
        } else if self.starting.take().is_none() {
            self.frozen = Some(Frozen { at: shown.position, since: now, settled: false });
        }
    }

    /// That click turned out to be the first half of a double-click: as if it had never been.
    pub fn unclick(&mut self) {
        self.starting = None;
        if std::mem::take(&mut self.started) {
            self.pause();
        }
        let halted = std::mem::take(&mut self.halted);
        if self.frozen.take().is_some() {
            if halted {
                self.seeks = Seeks::default();
            }
            (self.redraw)();
        }
        if halted {
            self.mpv.set_paused(false);
        }
    }

    /// One frame on or back, from a standstill.
    pub fn step(&mut self, forward: bool) {
        let now = self.now();
        if !now.loaded {
            return;
        }
        let frame = if now.fps > 0.0 { 1.0 / now.fps } else { 0.0 };
        if self.frozen.as_ref().is_some_and(|f| !f.settled) {
            // mpv has played on since the click: from the frame that was clicked
            return self.seek(now.position + if forward { frame } else { -frame });
        }
        (self.starting, self.resume, self.halted) = (None, false, false);
        if !now.paused {
            self.mpv.set_paused(true);
        }
        self.stepped = Some(Instant::now());
        if forward && self.rewind.is_active() {
            (self.steps, self.ahead) = (0, self.ahead + 1);
        } else if forward {
            if !now.ended {
                self.steps = 0;
                self.mpv.next_frame();
            }
        } else if self.mpv.state().pictured {
            (self.steps, self.at_end) = ((self.steps + 1).min(MOST_STEPS), false);
        }
    }

    /// The next speed up or down.
    pub fn change_speed(&mut self, up: bool) -> f64 {
        let speed = self.mpv.state().speed;
        let next = if up { SPEEDS.iter().find(|s| **s > speed + 0.01) } else { SPEEDS.iter().rev().find(|s| **s < speed - 0.01) };
        let next = next.copied().unwrap_or(speed);
        self.mpv.set_speed(next);
        next
    }

    /// Louder or softer by so many steps of 5. Turning it up ends a mute.
    pub fn change_volume(&mut self, steps: f64) {
        let state = self.mpv.state();
        self.set_volume(state.volume + 5.0 * steps);
        if steps > 0.0 && state.muted {
            self.mpv.set_muted(false);
        }
    }

    pub fn set_volume(&mut self, volume: f64) {
        self.mpv.set_volume(volume.clamp(0.0, 100.0));
    }

    pub fn toggle_mute(&mut self) {
        let muted = self.mpv.state().muted;
        self.mpv.set_muted(!muted);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_jump_at_a_time_always_to_the_latest_spot() {
        let mut s = Seeks::default();
        s.to(1.0);
        assert_eq!(s.next(), Some(1.0));
        s.to(2.0);
        s.to(3.0);
        assert_eq!(s.next(), None, "one is under way");
        assert_eq!(s.aim, Some(3.0), "the playhead is already there");
        s.landed();
        assert_eq!(s.next(), Some(3.0), "2.0 was only passed on the way");
        assert_eq!(s.next(), None);
        s.landed();
        assert!(s.is_idle());
    }

    #[test]
    fn a_jump_mpv_never_answers_does_not_block_the_rest() {
        let mut s = Seeks::default();
        s.to(1.0);
        s.next();
        s.under_way = Some(Instant::now() - LONGEST_SEEK * 2);
        s.to(2.0);
        assert_eq!(s.next(), Some(2.0));
    }
}
