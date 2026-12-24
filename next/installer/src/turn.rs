//! What moves in the window. Each movement knows its beginning, its end and how long it takes, so nothing is drawn again once
//! it is over.

/// How most things here arrive: quick to set off, slow to come to rest. The curve is cubic-bezier(.23, 1, .32, 1).
pub fn settle(k: f32) -> f32 {
    let along = |t: f32, a: f32, b: f32| ((1.0 - 3.0 * b + 3.0 * a) * t + 3.0 * b - 6.0 * a) * t * t + 3.0 * a * t;
    let (mut low, mut high) = (0.0, 1.0);
    for _ in 0..20 {
        let t = (low + high) / 2.0;
        if along(t, 0.23, 0.32) < k { low = t } else { high = t }
    }
    along(low, 1.0, 1.0)
}

/// The pane, giving way or coming back.
pub fn glide(k: f32) -> f32 {
    1.0 - (1.0 - k).powi(4)
}

/// Some numbers on their way to others. They can be sent elsewhere at any time, and go on from where they are.
#[derive(Clone, Copy, Debug)]
pub struct Turn<const N: usize> {
    from: [f32; N],
    to: [f32; N],
    since: f64,
    seconds: f32,
    curve: fn(f32) -> f32,
}

impl<const N: usize> Turn<N> {
    pub fn new(at: [f32; N], seconds: f32, curve: fn(f32) -> f32) -> Self {
        Turn { from: at, to: at, since: f64::NEG_INFINITY, seconds, curve }
    }

    pub fn at(&self, now: f64) -> [f32; N] {
        let k = ((now - self.since) as f32 / self.seconds).clamp(0.0, 1.0);
        if k == 1.0 {
            return self.to;
        }
        let k = (self.curve)(k);
        std::array::from_fn(|n| self.from[n] + (self.to[n] - self.from[n]) * k)
    }

    /// Off to somewhere else, in a while. Nothing happens when that is where it goes already.
    pub fn send(&mut self, to: [f32; N], now: f64, wait: f32) {
        if self.to != to {
            *self = Turn { from: self.at(now), to, since: now + f64::from(wait), ..*self };
        }
    }

    /// There at once.
    pub fn put(&mut self, at: [f32; N]) {
        *self = Turn { from: at, to: at, since: f64::NEG_INFINITY, ..*self };
    }

    /// How long until it moves, if it still will.
    pub fn rests(&self, now: f64) -> Option<f32> {
        let gone = (now - self.since) as f32;
        (gone < self.seconds).then(|| (-gone).max(0.0))
    }
}

/// How quickly the line follows, in seconds.
const RESPONSE: f32 = 0.5;
/// What comes without a count: how far it seems to get, and how long it takes for most of that.
const UNCOUNTED: f32 = 0.9;
const UNHURRIED: f32 = 1.2;
/// Less than a pixel of the window, on any screen.
const THERE: f32 = 1.0 / 4000.0;

/// Progress as it is shown. What is told comes in leaps; this goes on at the pace so far until the next one, never back, and
/// is only complete when the work is.
pub struct Progress {
    /// the last that was told, when, and how large a leap it was
    told: f32,
    at: f64,
    leap: f32,
    began: f64,
    /// from here on nothing is told until the end
    counted: f32,
    aim: f32,
    shown: f32,
    speed: f32,
    drawn: f64,
}

impl Progress {
    pub fn new(now: f64, counted: f32) -> Progress {
        Progress { told: 0.0, at: now, leap: 0.0, began: now, counted, aim: 0.0, shown: 0.0, speed: 0.0, drawn: now }
    }

    pub fn tell(&mut self, part: f32, now: f64) {
        if part > self.told {
            (self.leap, self.told, self.at) = (part - self.told, part, now);
        }
    }

    /// How far it is at `now`, 0 to 1. `leaps`: at once where it was told to be, for whoever wants nothing to move.
    pub fn follow(&mut self, now: f64, leaps: bool) -> f32 {
        let since = (now - self.at) as f32;
        let aim = if self.told >= 1.0 {
            1.0
        } else if leaps {
            self.told
        } else if self.told >= self.counted {
            self.told + (1.0 - self.told) * UNCOUNTED * (1.0 - (-since / UNHURRIED).exp())
        } else {
            let pace = self.told / ((self.at - self.began) as f32).max(0.05);
            (self.told + (pace * since).min(self.leap)).min(self.counted)
        };
        self.aim = self.aim.max(aim);
        if leaps {
            (self.shown, self.speed) = (self.aim, 0.0);
        }
        // critically damped: it can't shoot past
        let t = (now - self.drawn).max(0.0) as f32;
        self.drawn = now;
        let w = std::f32::consts::TAU / RESPONSE;
        let (behind, fading) = (self.shown - self.aim, (-w * t).exp());
        let pull = self.speed + w * behind;
        self.shown = (self.aim + (behind + pull * t) * fading).max(self.shown).min(self.aim);
        self.speed = ((self.speed - w * pull * t) * fading).max(0.0);
        if self.aim == 1.0 && self.shown > 1.0 - THERE {
            self.shown = 1.0;
        }
        self.shown
    }

    /// In how many seconds it will have moved by `step`.
    pub fn next(&self, step: f32) -> f32 {
        const ATTENTIVE: f32 = 0.1;
        if self.speed * ATTENTIVE > step { step / self.speed } else { ATTENTIVE }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_curve_is_the_one_from_the_drawing() {
        assert!(settle(0.0) < 1e-3 && settle(1.0) > 0.999);
        // worked out by hand: at t = 0.5 the curve is at x = 0.33125 and y = 0.875
        assert!((settle(0.33125) - 0.875).abs() < 1e-3, "{}", settle(0.33125));
        let steps: Vec<f32> = (0..=50).map(|i| settle(i as f32 / 50.0)).collect();
        assert!(steps.windows(2).all(|w| w[1] >= w[0]));
    }

    #[test]
    fn a_turn_waits_and_can_be_turned_round() {
        let mut turn = Turn::new([0.0, 1.0], 0.4, |k| k);
        assert_eq!((turn.at(5.0), turn.rests(5.0)), ([0.0, 1.0], None));
        turn.send([2.0, 0.0], 10.0, 0.1);
        assert_eq!(turn.at(10.05), [0.0, 1.0]);
        assert!((turn.rests(10.05).unwrap() - 0.05).abs() < 1e-5);
        assert!((turn.at(10.3)[0] - 1.0).abs() < 1e-5 && turn.rests(10.3) == Some(0.0));
        // back from half-way, without a jump
        turn.send([0.0, 1.0], 10.3, 0.0);
        assert!((turn.at(10.3)[0] - 1.0).abs() < 1e-5);
        // the same again changes nothing
        let before = turn.since;
        turn.send([0.0, 1.0], 10.5, 0.0);
        assert_eq!(turn.since, before);
        assert_eq!((turn.at(10.8), turn.rests(10.8)), ([0.0, 1.0], None));
        turn.put([3.0, 3.0]);
        assert_eq!((turn.at(10.8), turn.rests(10.8)), ([3.0, 3.0], None));
    }

    /// All that is shown while the work tells these parts at these times, and until it is complete.
    fn shown(told: &[(f64, f32)], fps: f64, leaps: bool) -> Vec<(f64, f32)> {
        let mut progress = Progress::new(0.0, 0.9);
        let mut out = Vec::new();
        for frame in 0..(20.0 * fps) as usize {
            let now = frame as f64 / fps;
            told.iter().filter(|(at, _)| *at <= now).for_each(|(at, part)| progress.tell(*part, *at));
            out.push((now, progress.follow(now, leaps)));
            if progress.shown == 1.0 {
                break;
            }
        }
        out
    }

    #[test]
    fn progress_never_goes_back_and_is_complete_only_at_the_end() {
        // even pieces, then a slow one, a small one, the script, the end
        let mut told: Vec<(f64, f32)> = (1..=15).map(|i| (f64::from(i) * 0.15, i as f32 * 0.05)).collect();
        told.extend([(4.5, 0.8), (4.6, 0.81), (4.9, 0.9), (7.0, 1.0)]);
        for leaps in [false, true] {
            for fps in [25.0, 60.0, 144.0] {
                let all = shown(&told, fps, leaps);
                assert!(all.windows(2).all(|w| w[1].1 >= w[0].1), "went back at {fps}");
                assert!(all.iter().all(|(at, part)| *at >= 7.0 || *part < 1.0), "too early at {fps}");
                let (end, last) = all[all.len() - 1];
                assert!(last == 1.0 && end < 7.9, "{last} after {end}");
                // the last tenth begins when the files are there
                assert!(all.iter().all(|(at, part)| *at >= 4.9 || *part <= 0.9));
            }
        }
        // no leaps: in none of 60 frames a second does the line go further than 14 points
        assert!(shown(&told, 60.0, false).windows(2).all(|w| w[1].1 - w[0].1 < 0.02));
        // told once a second, it moves in between as well
        let slow = shown(&[(1.0, 0.1), (2.0, 0.2), (3.0, 0.3), (4.0, 0.4), (5.0, 1.0)], 60.0, false);
        let moves = |from: f64, to: f64| slow.iter().filter(|(at, _)| *at >= from && *at < to).map(|(_, p)| *p).collect::<Vec<_>>();
        assert!(moves(2.5, 4.0).windows(6).all(|w| w[5] - w[0] > 0.004), "it stood still");
    }

    #[test]
    fn what_isn_t_counted_glides_and_is_seen_to_happen() {
        // over at once, and it still takes a moment
        let mut progress = Progress::new(0.0, 0.0);
        progress.follow(0.0, false);
        progress.tell(1.0, 0.01);
        let end = (1..).map(|i| f64::from(i) / 60.0).find(|now| progress.follow(*now, false) == 1.0).unwrap();
        assert!((0.6..1.2).contains(&end), "{end}");
        // however long it takes, it waits for the end
        let mut progress = Progress::new(0.0, 0.0);
        let parts: Vec<f32> = (0..1200).map(|i| progress.follow(f64::from(i) / 60.0, false)).collect();
        assert!(parts.windows(2).all(|w| w[1] >= w[0]) && parts[1199] < UNCOUNTED + 1e-3 && parts[120] > 0.6, "{}", parts[120]);
    }
}
