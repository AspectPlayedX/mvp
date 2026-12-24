//! For testing only, behind the `robot` feature: plays a script of pointer movements, clicks and keys into the window and saves
//! pictures of it, so that nobody's real mouse, keyboard or screen is needed. Nothing is installed or taken away then, unless
//! MVP_SETUP_REAL is 1.
//!
//! MVP_ROBOT names the script, MVP_PLACE=x,y where the window opens (never in front), MVP_SCALE how many pixels a point has,
//! MVP_REDUCED=1 turns movement off, MVP_FAKE=3 is how long the work seems to take, MVP_FAKE=3,Disk full that it fails.
//!
//! One step per line: `wait 0.5`, `nap 5` (the same, but it lets the window sleep), `move 100 200`, `leave`, `down`, `up`,
//! `click 100 200`, `key Tab`, `clock 0.06` (every frame is that much later than the one before; `clock` again: the real time),
//! `shot name.png`, `film name 12` (that many frames in a row), `state`, `tree` (what a screen reader is told),
//! `scale 1.5`, `size 1100 480`, `pull 1100 480 name 12` (to that size in so many frames, with a picture of each),
//! `stage working 0.46`, `stage done`, `stage failed Why`, `until done`, `say anything`, `close`.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::{self, pos2, vec2, Context, Event, Key, Modifiers, PointerButton, Pos2, RawInput, ResizeDirection, Vec2, ViewportCommand};

use crate::picture::SIZE;

fn numbers(name: &str) -> Vec<f32> {
    std::env::var(name).unwrap_or_default().split(',').filter_map(|n| n.trim().parse().ok()).collect()
}

pub fn is_real() -> bool {
    std::env::var("MVP_SETUP_REAL").is_ok_and(|v| v == "1")
}

/// On a screen where it is in nobody's way, and never in front.
pub fn place(mut options: eframe::NativeOptions) -> eframe::NativeOptions {
    if let [x, y] = numbers("MVP_PLACE")[..] {
        options.centered = false;
        options.viewport = options.viewport.with_position([x, y]).with_active(false);
    }
    options
}

pub fn prepare(ctx: &Context) {
    if let [scale] = numbers("MVP_SCALE")[..] {
        ctx.set_zoom_factor(scale);
        ctx.send_viewport_cmd(ViewportCommand::InnerSize(SIZE));
    }
    if !numbers("MVP_REDUCED").is_empty() {
        crate::motion::set_reduced(ctx, true);
    }
    ctx.enable_accesskit();
}

/// Instead of the work: pieces of 16 MB, and then the script.
pub fn pretend(unpacked: f32, tell: impl Fn(f32)) -> Result<(), String> {
    let asked = std::env::var("MVP_FAKE").unwrap_or_default();
    let (seconds, why) = asked.split_once(',').unwrap_or((&asked, ""));
    let seconds: f32 = seconds.parse().unwrap_or(3.0);
    const PIECES: u32 = 21;
    for piece in 1..=PIECES {
        std::thread::sleep(Duration::from_secs_f32(seconds * 0.6 / PIECES as f32));
        tell(unpacked * piece as f32 / PIECES as f32);
        if !why.is_empty() && piece == PIECES * 2 / 3 {
            return Err(why.to_owned());
        }
    }
    std::thread::sleep(Duration::from_secs_f32(seconds * 0.4));
    Ok(())
}

pub struct Robot {
    steps: VecDeque<String>,
    folder: PathBuf,
    began: Instant,
    /// the time the window is told, and how much later every frame is when that isn't the real one
    pub time: f64,
    clock: Option<f64>,
    real: Instant,
    until: f64,
    at: Pos2,
    shots: Arc<AtomicUsize>,
    film: Option<(String, usize, usize)>,
    /// from this size to that one, while it is filmed
    pull: Option<[Vec2; 2]>,
    pub frames: usize,
    /// sleeping since this frame
    asleep: Option<usize>,
    /// how often the window was about to be moved
    pub pulled: usize,
    /// and at which of its edges it was pulled
    pub resized: Vec<ResizeDirection>,
    /// what the window itself has to do for a step
    pub order: Option<String>,
    tree: bool,
}

impl Robot {
    pub fn from_environment() -> Option<Robot> {
        let script = PathBuf::from(std::env::var_os("MVP_ROBOT")?);
        let steps = std::fs::read_to_string(&script).ok()?;
        Some(Robot {
            steps: steps.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).map(str::to_owned).collect(),
            folder: script.parent()?.to_path_buf(),
            began: Instant::now(),
            time: 0.0,
            clock: None,
            real: Instant::now(),
            until: 0.0,
            at: pos2(-10.0, -10.0),
            shots: Default::default(),
            film: None,
            pull: None,
            frames: 0,
            asleep: None,
            pulled: 0,
            resized: Vec::new(),
            order: None,
            tree: false,
        })
    }

    pub fn seconds(&self) -> f32 {
        self.began.elapsed().as_secs_f32()
    }

    pub fn play(&mut self, ctx: &Context, raw: &mut RawInput, is_working: bool) {
        self.frames += 1;
        self.time += self.clock.unwrap_or(self.real.elapsed().as_secs_f64());
        self.real = Instant::now();
        raw.time = Some(self.time);
        // whatever the real mouse and keyboard do over this window is none of its business
        raw.events.clear();
        raw.focused = true;
        if let Some((name, n, of)) = self.film.take() {
            self.shoot(ctx, &format!("{name}-{n:02}.png"));
            if let Some([from, to]) = self.pull {
                ctx.send_viewport_cmd(ViewportCommand::InnerSize(from + (to - from) * (n + 1) as f32 / of as f32));
            }
            self.film = (n + 1 < of).then_some((name, n + 1, of));
            return ctx.request_repaint();
        }
        if let Some(since) = self.asleep {
            if self.time < self.until {
                return;
            }
            self.asleep = None;
            eprintln!("NAP {} frames", self.frames - since - 1);
        }
        if self.steps.is_empty() {
            return;
        }
        ctx.request_repaint();
        if self.time < self.until || self.shots.load(Ordering::Acquire) > 0 {
            return;
        }
        let Some(step) = self.steps.pop_front() else { return };
        let (what, rest) = step.split_once(' ').unwrap_or((&step, ""));
        let values: Vec<f32> = rest.split_whitespace().filter_map(|w| w.parse().ok()).collect();
        let value = values.first().copied();
        let button = |pressed, pos| Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        if let ("move" | "click" | "down", [x, y]) = (what, &values[..]) {
            self.at = pos2(*x, *y);
            raw.events.push(Event::PointerMoved(self.at));
        }
        match what {
            "wait" => self.until = self.time + f64::from(value.unwrap_or(0.1)),
            "nap" => {
                self.until = self.time + f64::from(value.unwrap_or(1.0));
                self.asleep = Some(self.frames);
                // it can't be asked for from here: this frame hasn't begun, and forgets it
                let (ctx, seconds) = (ctx.clone(), value.unwrap_or(1.0));
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_secs_f32(seconds + 0.05));
                    ctx.request_repaint();
                });
            }
            "move" => {}
            "leave" => raw.events.push(Event::PointerGone),
            "down" => raw.events.push(button(true, self.at)),
            "up" => raw.events.push(button(false, self.at)),
            "click" => {
                raw.events.push(button(true, self.at));
                self.steps.push_front("up".into());
            }
            "key" => {
                let (modifiers, name) = rest.strip_prefix("Shift+").map_or((Modifiers::NONE, rest), |name| (Modifiers::SHIFT, name));
                if let Some(key) = Key::from_name(name) {
                    let event = |pressed| Event::Key { key, physical_key: Some(key), pressed, repeat: false, modifiers };
                    raw.events.push(Event::ModifiersChanged(modifiers));
                    raw.events.extend([true, false].map(event));
                    raw.events.push(Event::ModifiersChanged(Modifiers::NONE));
                }
            }
            "clock" => self.clock = value.map(f64::from),
            "shot" => self.shoot(ctx, rest),
            "film" => {
                let (name, count) = rest.split_once(' ').unwrap_or((rest, "10"));
                (self.film, self.pull) = (Some((name.to_owned(), 0, count.parse().unwrap_or(10))), None);
            }
            "pull" => {
                let mut words = rest.split_whitespace().skip(2);
                let (name, count) = (words.next().unwrap_or("pull"), words.next().and_then(|n| n.parse().ok()).unwrap_or(10));
                let now = raw.screen_rect.map_or(SIZE, |r| r.size());
                self.pull = Some([now, vec2(values[0], values[1])]);
                self.film = Some((name.to_owned(), 0, count));
            }
            "size" => ctx.send_viewport_cmd(ViewportCommand::InnerSize(vec2(values[0], values[1]))),
            "until" => {
                if is_working {
                    self.steps.push_front(step.clone());
                }
            }
            "scale" => {
                ctx.set_zoom_factor(value.unwrap_or(1.0));
                ctx.send_viewport_cmd(ViewportCommand::InnerSize(SIZE));
                self.until = self.time + 0.4;
            }
            "tree" => self.tree = true,
            "state" | "stage" => self.order = Some(step.clone()),
            "say" => eprintln!("{rest}"),
            "close" => ctx.send_viewport_cmd(ViewportCommand::Close),
            _ => eprintln!("robot: what is {step:?}?"),
        }
    }

    fn shoot(&self, ctx: &Context, name: &str) {
        let (path, shots) = (self.folder.join(name), Arc::clone(&self.shots));
        shots.fetch_add(1, Ordering::AcqRel);
        ctx.send_viewport_cmd(ViewportCommand::Screenshot(egui::ScreenshotCallback::new(move |image| {
            let [width, height] = image.resolution().map(|v| v as u32);
            let written = std::fs::File::create(&path).map_err(png::EncodingError::from).and_then(|file| {
                let mut encoder = png::Encoder::new(file, width, height);
                encoder.set_color(png::ColorType::Rgba);
                encoder.set_compression(png::Compression::Fast);
                encoder.write_header()?.write_image_data(image.as_raw())
            });
            if let Err(e) = written {
                eprintln!("robot: {}: {e}", path.display());
            }
            shots.fetch_sub(1, Ordering::AcqRel);
        })));
    }

    /// What a screen reader is told in this frame, one thing per line.
    pub fn read(&mut self, output: &egui::FullOutput) {
        let Some(update) = output.platform_output.accesskit_update.as_ref().filter(|_| std::mem::take(&mut self.tree)) else { return };
        for (id, node) in &update.nodes {
            let focus = if *id == update.focus { " FOCUS" } else { "" };
            let live = node.live().map_or(String::new(), |live| format!(" {live:?}"));
            let value = node.value().map(str::to_owned).or(node.numeric_value().map(|v| v.to_string())).unwrap_or_default();
            let hidden = if node.is_hidden() { " hidden" } else { "" };
            eprintln!("TREE {:?} {:?} {value:?} {:?}{live}{hidden}{focus}", node.role(), node.label().unwrap_or_default(), node.toggled());
        }
    }
}
