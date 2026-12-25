//! Looking through a clip on the start screen, by moving the pointer across its picture. All of the clip is read into small
//! pictures as soon as the pointer comes, and those of the first clips on the page before it does: from then on they keep
//! up with it. Until they are there, and in clips that are too long for that, the keyframes have to do.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use eframe::egui::{Context, TextureHandle, TextureOptions, Vec2};
use recoder::{Canceller, MediaInfo, Reel, Tools};

use super::start::Start;
use crate::folder::Paths;
use crate::later::Later;
use crate::peek::{Peek, Picture};
use crate::reel::{self, Preview};

/// Seconds the pointer is at a clip before that is looked through: whoever just crosses the page has left it by then.
const STAY: f64 = 0.1;
/// The pointer has come to rest: now the picture may become as sharp as its place is.
const REST: f32 = 0.08;
/// As many clips on the page are made ready before anybody points at them,
const READY: usize = 6;
/// once it has been left alone for so many seconds.
const CALM: f64 = 0.6;
/// Of so many clips the small pictures are kept: 25 to 85 MB each, in a file.
const KEPT: usize = 8;
/// Shorter than this there is nothing to look for.
const SHORTEST: f64 = 0.5;

/// A clip that is looked through with the pointer: how far across it that is, and what is seen there.
pub struct Skim {
    pub path: PathBuf,
    /// when the pointer came
    since: f64,
    /// it moved by itself, rather than the page under it
    moved: bool,
    pub at: Option<f32>,
    pub picture: Option<TextureHandle>,
    /// which of the small pictures it is, or was until a sharper one of the same moment took its place
    number: Option<usize>,
    /// the moment for which that was asked
    asked: f64,
}

impl Skim {
    /// A picture made for the pointer has come. While the small ones keep up, only the very frame they stand for is better.
    pub fn take(&mut self, ctx: &Context, picture: Picture) {
        if self.number.is_none() || picture.exact && picture.asked == self.asked {
            self.put(ctx, picture.image);
        }
    }

    fn put(&mut self, ctx: &Context, image: eframe::egui::ColorImage) {
        match &mut self.picture {
            Some(texture) => texture.set(image, TextureOptions::LINEAR),
            None => self.picture = Some(ctx.load_texture("skim", image, TextureOptions::LINEAR)),
        }
    }
}

/// What has to be known about a clip before it can be read.
#[derive(Default)]
struct Known {
    info: Later<Option<MediaInfo>>,
    finding: Canceller,
}

impl Known {
    fn ask(&mut self, ctx: &Context, tools: &Tools, path: &Path) {
        let (tools, path, cancel) = (tools.clone(), path.to_path_buf(), self.finding.clone());
        self.info.ask(ctx, move || recoder::probe_until(&tools, &path, &cancel).ok());
        self.info.poll();
    }

    fn is_there(&self) -> bool {
        matches!(self.info, Later::Here(_))
    }
}

impl Drop for Known {
    fn drop(&mut self) {
        self.finding.cancel();
    }
}

#[derive(Default)]
pub struct Rolls {
    known: HashMap<PathBuf, Known>,
    /// the small pictures of clips; those that were used last come first
    kept: Vec<(PathBuf, Preview)>,
    /// what was made ready already: once is enough, however many others have taken its place since
    readied: Vec<PathBuf>,
}

/// Of a film every picture under the pointer is far from the one before anyway, and reading it takes minutes.
fn is_read(duration: f64) -> bool {
    (SHORTEST..=Reel::LONGEST).contains(&duration)
}

/// What is still being read is broken off, and may be made ready once more.
fn drop_unread(kept: &mut Vec<(PathBuf, Preview)>, readied: &mut Vec<PathBuf>) {
    kept.retain(|(path, preview)| {
        let done = preview.is_done();
        if !done {
            readied.retain(|other| other != path);
        }
        done
    });
}

impl Rolls {
    /// The small pictures of this clip, first those around `at`, for a place that is `wide` pixels. The first time they are
    /// only on their way.
    fn of(&mut self, ctx: &Context, tools: &Tools, path: &Path, duration: f64, at: f64, wide: u32) -> Option<&Preview> {
        if !is_read(duration) {
            return None;
        }
        let kept = match self.kept.iter().position(|(kept, _)| kept == path) {
            Some(i) => self.kept.remove(i),
            None => {
                let known = self.known.entry(path.to_path_buf()).or_default();
                known.ask(ctx, tools, path);
                let info = known.info.get()?.as_ref()?;
                // the graphics card does one thing after another: whatever else it was at has to wait
                let fit = if f64::from(wide) > 1.15 * Reel::SMALL[0] { Reel::LARGE } else { Reel::SMALL };
                // an upright one fills its place by the width, and most of its height isn't seen
                let upright = info.video.as_ref().is_some_and(|video| video.height > video.width);
                let fit = if upright { [fit[0] * 2.0 / 3.0, fit[0] * 1.2] } else { fit };
                drop_unread(&mut self.kept, &mut self.readied);
                (path.to_path_buf(), Preview::new(ctx, tools, info, None, duration, fit, at))
            }
        };
        self.kept.insert(0, kept);
        self.kept.truncate(KEPT);
        self.kept.first().map(|(_, preview)| preview)
    }

    /// Whoever wants to move, replace or delete a clip has to be able to: only what has been read of it stays.
    pub fn let_go(&mut self) {
        drop_unread(&mut self.kept, &mut self.readied);
        self.known.retain(|_, known| known.is_there());
    }

    /// Only what was in view is likely to be looked through again.
    pub fn rest(&mut self, in_view: &[PathBuf]) {
        self.let_go();
        self.kept.retain(|(path, _)| in_view.contains(path));
        self.known.retain(|path, _| in_view.contains(path));
    }

    pub fn forget(&mut self, path: &Path) {
        self.kept.retain(|(kept, _)| kept != path);
        self.known.remove(path);
        self.readied.retain(|other| other != path);
    }

    pub fn gone(&mut self, files: &Paths) {
        self.kept.retain(|(path, _)| !files.has(path));
        self.known.retain(|path, _| !files.has(path));
        self.readied.retain(|path| !files.has(path));
    }
}

impl Start {
    /// The pointer is over a clip's picture, so far across it: show what is there in the clip. Not for whoever just crosses
    /// the page or rolls it on.
    pub fn look_through(&mut self, ctx: &Context, peek: &Peek, tools: Option<&Tools>, under: Option<(PathBuf, f32)>, tile: Vec2) {
        let now = ctx.input(|i| i.time);
        let Some((path, at)) = under else {
            if self.skim.take().is_some_and(|skim| skim.at.is_some()) {
                peek.stop_hover();
            }
            return;
        };
        if self.skim.as_ref().is_none_or(|skim| skim.path != path) {
            self.skim = Some(Skim { path: path.clone(), since: now, moved: false, at: None, picture: None, number: None, asked: 0.0 });
        }
        let Some(skim) = &mut self.skim else { return };
        skim.moved |= ctx.input(|i| i.pointer.delta() != Vec2::ZERO);
        if !skim.moved {
            return;
        }
        if now - skim.since < STAY {
            return ctx.request_repaint_after(Duration::from_secs_f64(STAY - (now - skim.since) + 0.001));
        }
        let Some(duration) = self.pictures.get(&path).map(|picture| picture.duration).filter(|duration| *duration > SHORTEST) else { return };
        skim.at = Some(at);
        // the very last frame is one that no picture can be made of in some clips
        let last = duration - 0.05;
        let time = (f64::from(at) * duration).min(last);
        let wide = (tile.x * ctx.pixels_per_point()).ceil() as u32;
        let small = tools.and_then(|tools| self.rolls.of(ctx, tools, &path, duration, time, wide)).and_then(|preview| {
            preview.want(time);
            Some((preview, preview.at(time)?))
        });
        let Some((preview, number)) = small else {
            skim.number = None;
            return peek.hover(&path, time, [wide, wide * 2]);
        };
        if skim.number != Some(number) {
            let Some(image) = preview.image(number) else { return };
            (skim.number, skim.asked) = (Some(number), preview.time(number).min(last));
            skim.put(ctx, image);
        }
        // the same moment in full, for whoever stays with it
        let still = ctx.input(|i| i.pointer.time_since_last_movement());
        if preview.width() * 9 / 8 >= wide {
            peek.stop_hover();
        } else if still < REST {
            peek.stop_hover();
            ctx.request_repaint_after(Duration::from_secs_f32(REST - still + 0.001));
        } else {
            peek.hover(&path, skim.asked, [wide, wide * 2]);
        }
    }

    /// Nobody points at anything, and nothing else is going on: the first clips on the page are read, one after the other.
    pub fn get_ready(&mut self, ctx: &Context, tools: Option<&Tools>, tile: Vec2, calm: bool) {
        let now = ctx.input(|i| i.time);
        if !calm || self.skim.is_some() {
            self.calm = None;
            return;
        }
        let since = *self.calm.get_or_insert(now);
        if now - since < CALM {
            return ctx.request_repaint_after(Duration::from_secs_f64(CALM - (now - since) + 0.001));
        }
        let Some(tools) = tools else { return };
        let long = |path: &PathBuf| self.pictures.get(path).map(|picture| picture.duration).filter(|duration| is_read(*duration));
        // for all of them what takes a moment only, so that whichever is pointed at begins at once
        let known = |path: &PathBuf| self.rolls.known.get(path).is_some_and(Known::is_there);
        let unknown: Vec<PathBuf> = self.in_view.iter().filter(|path| !known(path) && long(path).is_some()).cloned().collect();
        for path in &unknown {
            let known = self.rolls.known.entry(path.clone()).or_default();
            known.ask(ctx, tools, path);
            if !known.is_there() {
                return;
            }
        }
        // whoever reads one says so when that is over
        if self.rolls.kept.iter().any(|(_, preview)| !preview.is_done()) {
            return;
        }
        let next = self.in_view.iter().take(READY).filter(|path| !self.rolls.readied.contains(path)).find_map(|path| Some((path.clone(), long(path)?)));
        let Some((path, duration)) = next else { return };
        let wide = (tile.x * ctx.pixels_per_point()).ceil() as u32;
        self.rolls.readied.push(path.clone());
        // longer ones are read from where the pointer is
        if duration <= reel::SHORT {
            self.rolls.of(ctx, tools, &path, duration, 0.0, wide);
        }
        if self.rolls.kept.iter().all(|(_, preview)| preview.is_done()) {
            // nothing is read of that one: on to the next
            ctx.request_repaint();
        }
    }

    /// What is seen under the pointer, for a test.
    #[cfg(feature = "robot")]
    pub fn told_skim(&self) -> String {
        match self.skim.as_ref().filter(|skim| skim.at.is_some()) {
            None => "\"skim\": null".into(),
            Some(Skim { number: Some(number), .. }) => format!("\"skim\": {number}"),
            Some(skim) => format!("\"skim\": \"{}\"", if skim.picture.is_some() { "keyframe" } else { "nothing" }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::peek::For;
    use eframe::egui::ColorImage;

    fn picture(asked: f64, exact: bool, wide: usize) -> Picture {
        let image = ColorImage::filled([wide, 9], eframe::egui::Color32::BLACK);
        Picture { path: "a.mp4".into(), asked, exact, what: For::Pointer, duration: 30.0, image, unfinished: false, wide: 600 }
    }

    #[test]
    fn a_keyframe_never_takes_the_place_of_the_moment_itself() {
        let ctx = Context::default();
        let mut skim = Skim { path: "a.mp4".into(), since: 0.0, moved: true, at: Some(0.5), picture: None, number: None, asked: 0.0 };
        let wide = |skim: &Skim| skim.picture.as_ref().map(|picture| picture.resolution()[0]);
        // nothing better is there yet
        skim.take(&ctx, picture(15.0, false, 16));
        assert_eq!(wide(&skim), Some(16));
        (skim.number, skim.asked) = (Some(150), 15.1);
        skim.take(&ctx, picture(15.1, false, 32));
        // the very frame, but of where the pointer was before
        skim.take(&ctx, picture(12.0, true, 32));
        assert_eq!(wide(&skim), Some(16));
        skim.take(&ctx, picture(15.1, true, 48));
        assert_eq!(wide(&skim), Some(48));
    }

    #[test]
    fn what_is_still_being_found_out_is_let_go_of() {
        let mut rolls = Rolls::default();
        rolls.known.insert("known.mp4".into(), Known { info: Later::Here(None), finding: Canceller::default() });
        rolls.known.insert("asked.mp4".into(), Known::default());
        let finding = rolls.known[Path::new("asked.mp4")].finding.clone();
        rolls.let_go();
        assert!(finding.is_cancelled());
        assert_eq!(rolls.known.keys().collect::<Vec<_>>(), [Path::new("known.mp4")]);
        rolls.rest(&[]);
        assert!(rolls.known.is_empty());
    }
}
