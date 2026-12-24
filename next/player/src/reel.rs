//! The small picture that keeps up with the pointer, over the timeline and on the start screen. The whole clip is read once,
//! quickly, into small pictures (see `recoder::Reel`): a short one before anybody asks, a longer one from where the pointer
//! is. They wait in a temporary file rather than in memory, and it goes with the clip.

use std::fs::{File, OpenOptions};
use std::ops::Range;
#[cfg(not(windows))]
use std::os::unix::fs::{FileExt, OpenOptionsExt};
#[cfg(windows)]
use std::os::windows::fs::{FileExt, OpenOptionsExt};
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use eframe::egui::{Color32, ColorImage, Context};
use recoder::{Canceller, Keyframes, MediaInfo, Reel, Tools, Way};

/// Clips up to this many seconds are read as soon as they are open. By the time the pointer gets to the timeline the
/// pictures are there: starting an ffmpeg that uses the graphics card can take two seconds on a busy PC.
pub const SHORT: f64 = 180.0;
/// Reading a longer one stops when nobody has asked for a picture for so long.
const PATIENCE: Duration = Duration::from_secs(3);
/// Pictures before the pointer's own that are read along with it, rather than by another ffmpeg later.
const ALONG: usize = 40;
/// Starting another ffmpeg where the pointer is now takes about as long as reading on for this many seconds.
const RESTART: f64 = 0.8;
/// What is read within so many seconds isn't broken off, wherever the pointer has gone: moving to and fro it would never end.
const SOON: f64 = 3.0;
/// So many pictures tell how fast they come, or a second of them where they come slowly: the graphics card takes its time
/// over the first ones.
const TELLING: usize = 20;
/// A picture this many steps away still shows the moment.
const NEAR: usize = 2;

struct State {
    /// the picture under the pointer, and when that was last said
    wanted: Option<(usize, Instant)>,
    /// read all of it, asked or not
    whole: bool,
    have: Vec<bool>,
    /// there, or known not to be had
    settled: Vec<bool>,
    way: usize,
    running: bool,
    run: Canceller,
    quit: bool,
}

impl State {
    /// The picture to go for, while anybody cares.
    fn wanted(&self) -> Option<usize> {
        // the picture itself is always seen to: one that takes longer would be begun anew each time
        let cared_for = |picture: usize, since: Instant| self.whole || !self.settled[picture] || since.elapsed() < PATIENCE;
        self.wanted.filter(|(picture, since)| !self.quit && cared_for(*picture, *since)).map(|(picture, _)| picture)
    }
}

struct Desk {
    plan: Reel,
    tools: Tools,
    file: File,
    ctx: Context,
    state: Mutex<State>,
}

/// The small pictures of one clip. Dropping it stops the reading and lets go of the clip.
pub struct Preview {
    /// none where the clip needs none, see `Reel::plan`
    desk: Option<Arc<Desk>>,
}

/// The way that worked for the clip before.
static WAY: AtomicUsize = AtomicUsize::new(0);

impl Preview {
    /// The pictures fit in `fit`, and those around `from` are read first.
    pub fn new(ctx: &Context, tools: &Tools, info: &MediaInfo, keyframes: Option<&Keyframes>, duration: f64, fit: [f64; 2], from: f64) -> Preview {
        let desk = Reel::plan(info, keyframes, duration, fit).and_then(|plan| {
            let state = State {
                wanted: None,
                whole: duration <= SHORT,
                have: vec![false; plan.count()],
                settled: vec![false; plan.count()],
                way: WAY.load(Ordering::Relaxed),
                running: false,
                run: Canceller::default(),
                quit: false,
            };
            Some(Arc::new(Desk { plan, tools: tools.clone(), file: scratch()?, ctx: ctx.clone(), state: Mutex::new(state) }))
        });
        let preview = Preview { desk };
        if duration <= SHORT {
            preview.want(from);
        }
        preview
    }

    /// The pointer is here: this moment and those around it first.
    pub fn want(&self, time: f64) {
        let Some(desk) = &self.desk else { return };
        let mut state = desk.lock();
        let picture = desk.plan.at(time);
        // a pointer that rests has what it wants
        let same = state.wanted.is_some_and(|(before, _)| before == picture) && state.settled[picture];
        state.wanted = Some((picture, Instant::now()));
        if state.running || same || state.settled.iter().all(|s| *s) {
            return;
        }
        state.running = true;
        let reader = Arc::clone(desk);
        if thread::Builder::new().name("preview".into()).spawn(move || work(&reader)).is_err() {
            state.running = false;
        }
    }

    /// The picture that shows this moment, by its number, if it has been read.
    pub fn at(&self, time: f64) -> Option<usize> {
        let desk = self.desk.as_ref()?;
        let (state, picture) = (desk.lock(), desk.plan.at(time));
        (0..=NEAR).flat_map(|by| [picture.checked_sub(by), Some(picture + by)]).flatten().find(|i| state.have.get(*i) == Some(&true))
    }

    /// The moment it shows.
    pub fn time(&self, picture: usize) -> f64 {
        self.desk.as_ref().map_or(0.0, |desk| desk.plan.time(picture))
    }

    /// How wide they are, in pixels.
    pub fn width(&self) -> u32 {
        self.desk.as_ref().map_or(0, |desk| desk.plan.size()[0])
    }

    /// Whether nothing of the clip is being read.
    pub fn is_done(&self) -> bool {
        self.desk.as_ref().is_none_or(|desk| !desk.lock().running)
    }

    pub fn image(&self, picture: usize) -> Option<ColorImage> {
        let desk = self.desk.as_ref()?;
        let mut stored = vec![0; desk.plan.bytes()];
        read_all(&desk.file, &mut stored, (picture * desk.plan.bytes()) as u64)?;
        let pixels = desk.plan.colours(&stored).into_iter().map(|[r, g, b]| Color32::from_rgb(r, g, b)).collect();
        Some(ColorImage::new(desk.plan.size().map(|n| n as usize), pixels))
    }
}

impl Drop for Preview {
    fn drop(&mut self) {
        if let Some(desk) = &self.desk {
            let mut state = desk.lock();
            state.quit = true;
            state.run.cancel();
        }
    }
}

impl Desk {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// A file that Windows keeps in its cache rather than on the disk, and deletes when we close it, however we end.
#[cfg(windows)]
fn scratch() -> Option<File> {
    const DELETE_ON_CLOSE: u32 = 0x0400_0000;
    const TEMPORARY: u32 = 0x100;
    let name = scratch_name();
    let mut open = OpenOptions::new();
    open.read(true).write(true).create(true).truncate(true).share_mode(0).attributes(TEMPORARY).custom_flags(DELETE_ON_CLOSE);
    open.open(std::env::temp_dir().join(name)).ok()
}

/// A file that has no name from the start, and so goes when we close it, however we end. Where there is a choice it isn't in /tmp,
/// which on many systems is memory.
#[cfg(not(windows))]
fn scratch() -> Option<File> {
    let disk = [std::path::PathBuf::from("/var/tmp"), std::env::temp_dir()];
    disk.iter().find_map(|dir| {
        let path = dir.join(scratch_name());
        let file = OpenOptions::new().read(true).write(true).create_new(true).mode(0o600).open(&path).ok()?;
        std::fs::remove_file(&path).ok()?;
        Some(file)
    })
}

fn scratch_name() -> String {
    static NUMBER: AtomicU32 = AtomicU32::new(0);
    format!("mvp-{}-{}.pictures", std::process::id(), NUMBER.fetch_add(1, Ordering::Relaxed))
}

#[cfg(windows)]
fn read_at(file: &File, into: &mut [u8], at: u64) -> std::io::Result<usize> {
    file.seek_read(into, at)
}

#[cfg(windows)]
fn write_at(file: &File, from: &[u8], at: u64) -> std::io::Result<usize> {
    file.seek_write(from, at)
}

#[cfg(not(windows))]
fn read_at(file: &File, into: &mut [u8], at: u64) -> std::io::Result<usize> {
    FileExt::read_at(file, into, at)
}

#[cfg(not(windows))]
fn write_at(file: &File, from: &[u8], at: u64) -> std::io::Result<usize> {
    FileExt::write_at(file, from, at)
}

fn read_all(file: &File, mut into: &mut [u8], mut at: u64) -> Option<()> {
    while !into.is_empty() {
        let n = read_at(file, into, at).ok().filter(|n| *n > 0)?;
        (into, at) = (&mut into[n..], at + n as u64);
    }
    Some(())
}

fn write_all(file: &File, mut from: &[u8], mut at: u64) -> Option<()> {
    while !from.is_empty() {
        let n = write_at(file, from, at).ok().filter(|n| *n > 0)?;
        (from, at) = (&from[n..], at + n as u64);
    }
    Some(())
}

/// The parts to read next: from the pointer on to where it has been read already, with a little of what lies before.
fn next_parts(plan: &Reel, settled: &[bool], wanted: usize) -> Option<Range<usize>> {
    let missing = |part: usize| plan.pictures(part..part + 1).any(|i| !settled[i]);
    let (here, count) = (plan.part_of(wanted), plan.parts());
    let first = (here..count).find(|p| missing(*p)).or_else(|| (0..here).rev().find(|p| missing(*p)))?;
    let along = |from: usize| plan.pictures(from..first + 1).len() - plan.pictures(first..first + 1).len() <= ALONG;
    let from = (0..first).rev().take_while(|p| missing(*p) && along(*p)).last().unwrap_or(first);
    let to = (first + 1..count).take_while(|p| missing(*p)).last().unwrap_or(first) + 1;
    Some(from..to)
}

/// Whether a run that has just read picture `i`, and would go on to `last`, is broken off: another one would be at the pointer's
/// picture sooner. `read` is how many it has read, and in how many seconds.
fn is_elsewhere(plan: &Reel, settled: &[bool], wanted: usize, i: usize, last: usize, read: (usize, f64)) -> bool {
    let speed = read.0 as f64 / read.1.max(0.001);
    let told = read.0 > TELLING || read.1 > 1.0;
    if settled[wanted] || !told || (last - i) as f64 <= SOON * speed {
        return false;
    }
    // where the other one would begin: that may be right here, or even before what this one has read so far
    let begins = || next_parts(plan, settled, wanted).map_or(i, |next| plan.pictures(next).start);
    wanted < i || begins().checked_sub(i + 1).is_some_and(|ahead| ahead > 0 && ahead as f64 > RESTART * speed)
}

fn work(desk: &Desk) {
    loop {
        let (parts, way, run) = {
            let mut state = desk.lock();
            let next = state.wanted().and_then(|picture| next_parts(&desk.plan, &state.settled, picture));
            let Some(parts) = next else {
                state.running = false;
                // whoever waits for it to end, to have another clip read, isn't drawn otherwise
                desk.ctx.request_repaint();
                return;
            };
            state.run = Canceller::default();
            (parts, state.way, state.run.clone())
        };
        let mut first: Option<(Instant, usize)> = None;
        let last = desk.plan.pictures(parts.clone()).end;
        let got = |i: usize, picture: &[u8]| {
            let written = write_all(&desk.file, picture, (i * desk.plan.bytes()) as u64).is_some();
            let mut state = desk.lock();
            (state.have[i], state.settled[i]) = (written, true);
            let (began, from) = *first.get_or_insert((Instant::now(), i));
            let Some(wanted) = state.wanted() else { return run.cancel() };
            if wanted.abs_diff(i) <= NEAR {
                desk.ctx.request_repaint();
            }
            if is_elsewhere(&desk.plan, &state.settled, wanted, i, last, (i - from, began.elapsed().as_secs_f64())) {
                run.cancel();
            }
        };
        let read = desk.plan.read(&desk.tools, parts.clone(), Way::ALL[way], &run, got);
        if run.is_cancelled() {
            continue;
        }
        let mut state = desk.lock();
        if read.is_err() && first.is_none() && !state.have.contains(&true) {
            // Not on this computer, or not with this kind of clip
            state.way = (way + 1) % Way::ALL.len();
            if state.way == WAY.load(Ordering::Relaxed) {
                state.settled.fill(true);
            }
            continue;
        }
        WAY.store(way, Ordering::Relaxed);
        // what hasn't come lies past the last frame, or in a damaged part
        state.settled[desk.plan.pictures(parts)].fill(true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Four parts of 20, 41, 19 and 20 pictures.
    fn plan() -> Reel {
        let (mut info, mut video) = (MediaInfo::default(), recoder::Video::default());
        (video.width, video.height) = (1920, 1080);
        info.video = Some(video);
        Reel::plan(&info, Some(&Keyframes { times: vec![0.0, 2.0, 6.05, 8.0], codec: "h264".into() }), 10.0, Reel::SMALL).unwrap()
    }

    #[test]
    fn the_pointers_part_comes_first_and_nothing_twice() {
        let plan = plan();
        assert_eq!((plan.parts(), plan.count()), (4, 100));
        let mut settled = vec![false; 100];
        // what lies just before comes along, a longer stretch doesn't
        assert_eq!(next_parts(&plan, &settled, 30), Some(0..4));
        assert_eq!(next_parts(&plan, &settled, 70), Some(2..4));
        assert_eq!(next_parts(&plan, &settled, 85), Some(2..4));
        settled[61..].fill(true);
        // nothing left where the pointer is or after it
        assert_eq!(next_parts(&plan, &settled, 85), Some(0..2));
        settled[..20].fill(true);
        assert_eq!(next_parts(&plan, &settled, 5), Some(1..2));
        settled.fill(true);
        assert_eq!(next_parts(&plan, &settled, 5), None);
    }

    /// How many runs it takes to get to the picture `wanted`, at so many pictures a second. None: it never does.
    fn runs(plan: &Reel, settled: &mut [bool], wanted: usize, speed: f64) -> Option<usize> {
        (1..20).find(|_| {
            let pictures = plan.pictures(next_parts(plan, settled, wanted).unwrap());
            let (first, last) = (pictures.start, pictures.end);
            for i in pictures {
                settled[i] = true;
                if is_elsewhere(plan, settled, wanted, i, last, (i - first, (i - first) as f64 / speed)) {
                    break;
                }
            }
            settled[wanted]
        })
    }

    #[test]
    fn however_slowly_they_come_the_pointers_picture_comes() {
        let (mut info, mut video) = (MediaInfo::default(), recoder::Video::default());
        (video.width, video.height) = (1920, 1080);
        info.video = Some(video);
        for duration in [30.0, 60.0, 120.0, 180.0, 300.0, 900.0] {
            let plan = Reel::plan(&info, None, duration, Reel::SMALL).unwrap();
            for speed in [0.4, 1.9, 2.5, 4.5, 7.0, 12.0, 30.0, 120.0] {
                for wanted in [0, plan.count() / 2, plan.count() - 1] {
                    let mut settled = vec![false; plan.count()];
                    assert_eq!(runs(&plan, &mut settled, wanted, speed), Some(1), "{duration} s, {speed} a second, to {wanted}");
                }
            }
            // the pointer has gone far ahead of a run: that is left, but nothing it has read is read again without end
            let mut settled = vec![false; plan.count()];
            settled[..plan.count() / 10].fill(true);
            let (i, last) = (plan.count() / 10 - 1, plan.count());
            if last as f64 > 60.0 {
                assert!(is_elsewhere(&plan, &settled, last - 1, i, last, (30, 10.0)), "{duration} s");
            }
            assert!(runs(&plan, &mut settled, last - 1, 3.0).is_some());
        }
    }

    #[test]
    fn a_picture_is_seen_to_until_it_is_there_and_no_longer() {
        let mut state = State { wanted: None, whole: false, have: vec![false; 4], settled: vec![false; 4], way: 0, running: false, run: Canceller::default(), quit: false };
        assert_eq!(state.wanted(), None);
        let Some(long_ago) = Instant::now().checked_sub(2 * PATIENCE) else { return };
        state.wanted = Some((2, long_ago));
        assert_eq!(state.wanted(), Some(2), "however long it takes");
        state.settled[2] = true;
        assert_eq!(state.wanted(), None, "nobody has asked for more since");
        state.wanted = Some((2, Instant::now()));
        assert_eq!(state.wanted(), Some(2));
        state.quit = true;
        assert_eq!(state.wanted(), None);
    }

    #[test]
    fn pictures_come_back_as_they_were_stored() {
        let file = scratch().unwrap();
        write_all(&file, &[1; 1000], 0).unwrap();
        write_all(&file, &[2; 1000], 3000).unwrap();
        let mut back = [9; 1000];
        read_all(&file, &mut back, 3000).unwrap();
        assert_eq!(back, [2; 1000]);
        assert!(read_all(&file, &mut back, 3500).is_none(), "past the end");
    }
}
