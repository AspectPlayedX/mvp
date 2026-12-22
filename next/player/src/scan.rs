//! The clip's own loudness, read in the background and shaped into the ridge that is the seek bar.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver};
use std::thread;
use std::time::Duration;

use eframe::egui::Context;
use recoder::{loudness, Canceller, Loudness, Tools};

/// Finding the sound means reading the file through once, so not for recordings of many gigabytes.
const LARGEST: u64 = 3 << 30;
/// The first picture comes first.
const WAIT: Duration = Duration::from_millis(250);

/// Heights from 0 to 1, one for every `step` seconds.
#[derive(Debug, Default, PartialEq)]
pub struct Ridge {
    step: f64,
    heights: Vec<f32>,
}

impl Ridge {
    /// None when it would say nothing: silence, or the same loudness all along.
    fn new(power: &[f32], step: f64) -> Option<Ridge> {
        if power.len() < 20 {
            return None;
        }
        let db: Vec<f32> = power.iter().map(|p| (10.0 * (p + 1e-9).log10()).max(-90.0)).collect();
        let mut sorted = db.clone();
        sorted.sort_by(f32::total_cmp);
        let at = |share: f32| sorted[((sorted.len() - 1) as f32 * share) as usize];
        let (loud, quiet) = (at(0.99), at(0.20));
        if loud - quiet < 6.0 || loud < -60.0 {
            return None;
        }
        let floor = quiet.clamp(loud - 36.0, loud - 12.0);
        // sound dies away rather than stopping, so a burst reads as one shape instead of a comb
        let fall = (-step as f32 / 0.12).exp();
        let mut held = 0.0_f32;
        let shape = |d: &f32| {
            held = ((d - floor) / (loud - floor)).clamp(0.0, 1.0).powf(1.6).max(held * fall);
            held
        };
        Some(Ridge { step, heights: db.iter().map(shape).collect() })
    }

    /// `count` heights side by side for the stretch from `from` to `to`, each the loudest moment it stands for.
    pub fn columns(&self, from: f64, to: f64, count: usize) -> Vec<f32> {
        let each = (to - from) / count.max(1) as f64;
        let loudest = |i: usize| {
            let at = |t: f64| (t / self.step).max(0.0) as usize;
            let (a, b) = (at(from + i as f64 * each), at(from + (i + 1) as f64 * each));
            let end = self.heights.len();
            self.heights[a.min(end)..b.max(a + 1).min(end)].iter().copied().fold(0.0, f32::max)
        };
        let v: Vec<f32> = (0..count).map(loudest).collect();
        let near = |i: usize, by: isize| v[i.saturating_add_signed(by).min(v.len() - 1)];
        (0..v.len()).map(|i| (near(i, -1) + 2.0 * v[i] + near(i, 1)) / 4.0).collect()
    }

    /// A moment before the next (or previous) burst: where it gets loud after at least a second and a half of quiet.
    pub fn burst(&self, from: f64, forward: bool) -> Option<f64> {
        const LEAD: f64 = 1.0;
        const REST: f64 = 1.5;
        let mut quiet_since = Some(f64::MIN);
        let mut bursts = Vec::new();
        for (i, h) in self.heights.iter().enumerate() {
            let t = i as f64 * self.step;
            if *h >= 0.5 {
                if quiet_since.is_some_and(|since| t - since >= REST) {
                    bursts.push((t - LEAD).max(0.0));
                }
                quiet_since = None;
            } else if *h < 0.35 && quiet_since.is_none() {
                quiet_since = Some(t);
            }
        }
        if forward {
            bursts.into_iter().find(|t| *t > from + 0.25)
        } else {
            // twice in a row, a little apart, has to go on to the one before
            bursts.into_iter().rev().find(|t| *t < from - 0.75)
        }
    }
}

/// Reads one clip's loudness on a thread of its own. Dropping it stops the work and lets go of the file.
pub struct Scan {
    cancel: Canceller,
    done: Receiver<Loudness>,
    /// the audio tracks it reads, counted from 0
    tracks: Vec<usize>,
    step: f64,
    found: Option<Loudness>,
    pub ridge: Option<Ridge>,
}

impl Scan {
    pub fn new(ctx: &Context, tools: &Tools, path: &Path, tracks: Vec<usize>, duration: f64) -> Scan {
        let cancel = Canceller::default();
        let (tx, done) = channel();
        // Fine enough for a clip across the widest screen, and never more than a few thousand steps. Whole milliseconds are a
        // whole number of samples; with a fraction lost at every step, the end of a clip would be drawn too late.
        let step = ((duration / 4.096).ceil() / 1000.0).max(0.01);
        let small = std::fs::metadata(path).is_ok_and(|m| m.len() <= LARGEST);
        if small && duration > 0.5 && !tracks.is_empty() {
            let (ctx, tools, path, tracks, stop) = (ctx.clone(), tools.clone(), PathBuf::from(path), tracks.clone(), cancel.clone());
            let read = move || {
                thread::sleep(WAIT);
                if let Ok(found) = loudness(&tools, &path, &tracks, duration, step, &stop) {
                    let _ = tx.send(found);
                    ctx.request_repaint();
                }
            };
            let _ = thread::Builder::new().name("loudness".into()).spawn(read);
        }
        Scan { cancel, done, tracks, step, found: None, ridge: None }
    }

    /// Take in the result; true in the one frame it lands.
    pub fn poll(&mut self) -> bool {
        let found = self.done.try_recv().ok();
        let landed = found.is_some();
        self.found = found.or(self.found.take());
        landed
    }

    /// See `Loudness`.
    pub fn in_first(&self) -> Option<f32> {
        self.found.as_ref()?.in_first
    }

    /// The ridge shows what is heard. False if a track was asked for that wasn't read.
    pub fn show(&mut self, heard: &[usize]) -> bool {
        if heard.iter().any(|t| !self.tracks.contains(t)) {
            return false;
        }
        if let Some(found) = &self.found {
            let chosen: Vec<&Vec<f32>> = self.tracks.iter().zip(&found.power).filter(|(t, _)| heard.contains(t)).map(|(_, power)| power).collect();
            // different sounds together are about as loud as their powers add up to
            let steps = chosen.iter().map(|power| power.len()).max().unwrap_or(0);
            let power: Vec<f32> = (0..steps).map(|i| chosen.iter().filter_map(|power| power.get(i)).sum()).collect();
            self.ridge = Ridge::new(&power, self.step);
        }
        true
    }
}

impl Drop for Scan {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Loudness in dB per stretch of seconds, at 10 ms a step.
    fn power(parts: &[(f64, f32)]) -> Vec<f32> {
        parts.iter().flat_map(|(seconds, db)| vec![10_f32.powf(db / 10.0); (seconds * 100.0) as usize]).collect()
    }

    #[test]
    fn a_fight_stands_out() {
        let ridge = Ridge::new(&power(&[(10.0, -48.0), (3.0, -14.0), (10.0, -45.0), (1.0, -18.0), (6.0, -50.0)]), 0.01).unwrap();
        let v = ridge.columns(0.0, 30.0, 300);
        assert_eq!(v.len(), 300);
        assert!(v[50] < 0.05 && v[115] > 0.95 && v[180] < 0.05 && v[235] > 0.6 && v[290] < 0.05, "{v:?}");
        // it dies away after the burst instead of stopping dead
        assert!(v[131] > v[133] && v[133] > v[136]);
    }

    #[test]
    fn nothing_to_say_is_no_ridge() {
        assert_eq!(Ridge::new(&power(&[(20.0, -20.0)]), 0.01), None, "music at one level");
        assert_eq!(Ridge::new(&power(&[(10.0, -90.0), (10.0, -70.0)]), 0.01), None, "silence");
        assert_eq!(Ridge::new(&[0.1; 5], 0.01), None, "too short");
    }

    #[test]
    fn columns_never_miss_a_short_bang_or_run_off_the_end() {
        let mut p = power(&[(60.0, -60.0)]);
        p[3000] = 0.5;
        p[100] = 0.5;
        // loudness that is there for 1 % of the time is what counts as loud
        p[4000..4080].fill(0.5);
        let ridge = Ridge::new(&p, 0.01).unwrap();
        assert!(ridge.columns(0.0, 60.0, 60)[30] > 0.4);
        // more columns than steps, and a stretch that starts and ends outside
        assert_eq!(ridge.columns(59.9, 60.1, 100).len(), 100);
        assert_eq!(ridge.columns(-1.0, 400.0, 7).len(), 7);
        assert!(ridge.columns(0.0, 60.0, 0).is_empty());
    }

    #[test]
    fn jumps_from_burst_to_burst() {
        let ridge = Ridge::new(&power(&[(10.0, -48.0), (3.0, -14.0), (10.0, -45.0), (1.0, -16.0), (6.0, -50.0)]), 0.01).unwrap();
        let near = |t: Option<f64>, want: f64| t.is_some_and(|t| (t - want).abs() < 0.05);
        assert!(near(ridge.burst(0.0, true), 9.0));
        assert!(near(ridge.burst(9.0, true), 22.0));
        assert_eq!(ridge.burst(22.0, true), None);
        assert!(near(ridge.burst(28.0, false), 22.0));
        assert!(near(ridge.burst(22.3, false), 9.0), "pressed again right after landing, it goes on");
        assert_eq!(ridge.burst(9.0, false), None);
    }
}
