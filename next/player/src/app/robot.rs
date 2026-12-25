//! For testing only, behind the `robot` feature: plays a script of pointer movements, clicks and keys into the window
//! and saves pictures of it, so that nobody's real mouse, keyboard or screen is needed.
//!
//! MVP_ROBOT names the script. One step per line: `wait 0.5`, `move 100 200`, `down`, `up`, `click 100 200`,
//! `double 100 200`, `right 100 200`, `key Space`, `hold Right`, `release Right`, `text abc`, `wheel 1`, `copy`,
//! `paste C:\\a.txt` (what is written in that file),
//! `directory C:\\clips`: that one is selected; `leave`, `size 960 540`, `shot name.png`, `state`, `settle` (until nothing is under way, or for as many seconds), `say anything`, `close`;
//! `sweep 900 2`: the pointer goes there evenly in two seconds, and what is shown over it is told for every frame;
//! `tap Copy`: a click on what is written there, `menu Copy`: a right-click, `point Copy`: only the pointer goes there;
//! `await Copied`: until that is written somewhere, for a minute at most;
//! `with Ctrl` or `with Shift`: held during the clicks that follow, until `with`;
//! `open fit`, or another dialog from the menu; `look name`: a picture, and what the frame in it is made of (see `write_look`); `over C:\\a.mp4`: a file is held over the window, or
//! `over nothing`; `drop C:\\a.mp4`: it is dropped there; `away` and `here`: whether this is the window in use.
//!
//! Of the system's bin it shows only what was deleted from the folder that MVP_BIN names, and nothing without that.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use eframe::egui::{self, pos2, vec2, Context, Event, Key, Modifiers, MouseWheelUnit, PointerButton, Pos2, RawInput, ViewportCommand};

pub struct Robot {
    steps: VecDeque<String>,
    folder: PathBuf,
    until: Instant,
    at: Pos2,
    shots: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    /// keeps the real pointer out
    inside: bool,
    down: Vec<(Key, Modifiers)>,
    /// the player's state was asked for
    curious: bool,
    began: Instant,
    /// frames of the window so far
    frames: usize,
    /// what the last step sent, until a frame has dealt with it: on a busy machine eframe puts one in without the interface
    sent: Vec<Event>,
    /// waits for the player to come to rest, at most until then
    patient: Option<Instant>,
    /// since when it has been looking for what is to be written somewhere
    looking: Option<Instant>,
    /// the pointer is on its way: from, to, since, for so many seconds
    sweep: Option<(f32, f32, Instant, f32)>,
    /// where to write down what the frame is made of
    pub(super) look: Option<PathBuf>,
    /// as if it was held over the window
    pub(super) held: Option<PathBuf>,
    /// a dialog from the menu
    open: Option<String>,
    /// as if it had been chosen in Windows' dialog
    directory: Option<PathBuf>,
    /// files to drop on the window
    dropped: Vec<PathBuf>,
    away: bool,
    /// held during a click
    with: Modifiers,
    /// what is written where, read when the next step asks for it
    texts: Vec<(String, egui::Rect)>,
}

fn chord(name: &str) -> Option<(Modifiers, Key)> {
    let mut modifiers = Modifiers::NONE;
    let mut key = None;
    for part in name.split('+') {
        match part {
            "Ctrl" => modifiers = modifiers | Modifiers::CTRL | Modifiers::COMMAND,
            "Shift" => modifiers = modifiers | Modifiers::SHIFT,
            "Alt" => modifiers = modifiers | Modifiers::ALT,
            name => key = Key::from_name(name),
        }
    }
    key.map(|key| (modifiers, key))
}

impl Robot {
    pub fn from_environment() -> Option<Robot> {
        let script = PathBuf::from(std::env::var_os("MVP_ROBOT")?);
        let steps = std::fs::read_to_string(&script).ok()?;
        Some(Robot {
            steps: steps.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).map(str::to_owned).collect(),
            folder: script.parent()?.to_path_buf(),
            until: Instant::now(),
            at: pos2(-10.0, -10.0),
            shots: Default::default(),
            inside: false,
            down: Vec::new(),
            curious: false,
            began: Instant::now(),
            frames: 0,
            sent: Vec::new(),
            patient: None,
            looking: None,
            sweep: None,
            look: None,
            held: None,
            open: None,
            directory: None,
            dropped: Vec::new(),
            away: false,
            with: Modifiers::NONE,
            texts: Vec::new(),
        })
    }

    /// What the frame says, for a step that goes by what is written.
    pub fn read(&mut self, output: &egui::FullOutput) {
        self.sent.clear();
        if !self.steps.front().is_some_and(|step| ["tap ", "point ", "menu ", "await "].iter().any(|what| step.starts_with(what))) {
            return;
        }
        fn walk(shape: &egui::Shape, clip: egui::Rect, texts: &mut Vec<(String, egui::Rect)>) {
            match shape {
                egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| walk(s, clip, texts)),
                egui::Shape::Text(t) => {
                    let rect = t.galley.rect.translate(t.pos.to_vec2());
                    if clip.contains(rect.center()) {
                        texts.push((t.galley.text().to_owned(), rect));
                    }
                }
                _ => {}
            }
        }
        self.texts.clear();
        output.shapes.iter().for_each(|s| walk(&s.shape, s.clip_rect, &mut self.texts));
    }

    /// The middle of what is written like this, the topmost one if there are several.
    fn find(&self, text: &str) -> Option<Pos2> {
        let whole = self.texts.iter().rfind(|(t, _)| t.eq_ignore_ascii_case(text));
        whole.or_else(|| self.texts.iter().rfind(|(t, _)| t.to_lowercase().starts_with(&text.to_lowercase()))).map(|(_, rect)| rect.center())
    }

    pub fn play(&mut self, ctx: &Context, raw: &mut RawInput, at_rest: bool) {
        self.frames += 1;
        // whatever the real mouse and keyboard do over this window is none of its business
        raw.events.retain(|e| matches!(e, Event::WindowFocused(_)));
        if self.steps.is_empty() {
            return;
        }
        ctx.request_repaint();
        raw.focused = !self.away;
        if !self.sent.is_empty() {
            return raw.events.extend(self.sent.iter().cloned());
        }
        if let Some((from, to, since, seconds)) = self.sweep {
            let part = (since.elapsed().as_secs_f32() / seconds).min(1.0);
            self.at.x = from + (to - from) * part;
            raw.events.push(Event::PointerMoved(self.at));
            self.sweep = self.sweep.filter(|_| part < 1.0);
            return;
        }
        if self.patient.is_some_and(|most| !at_rest && Instant::now() < most) {
            return;
        }
        self.patient = None;
        if Instant::now() < self.until || self.shots.load(std::sync::atomic::Ordering::Acquire) > 0 {
            return;
        }
        // how long a job takes is up to the machine
        if let Some(text) = self.steps.front().and_then(|step| step.strip_prefix("await ")) {
            let there = self.find(text).is_some();
            if !there && self.looking.get_or_insert_with(Instant::now).elapsed() < Duration::from_secs(60) {
                return;
            }
            self.looking = None;
        }
        let Some(step) = self.steps.pop_front() else { return };
        let mut words = step.split_whitespace();
        let what = words.next().unwrap_or_default();
        let rest: Vec<&str> = words.collect();
        let number = |i: usize| rest.get(i).and_then(|w| w.parse::<f32>().ok());
        let with = self.with;
        let button = |pressed, button, pos| Event::PointerButton { pos, button, pressed, modifiers: with };
        if let ("move" | "click" | "quick" | "double" | "right" | "down", Some(x), Some(y)) = (what, number(0), number(1)) {
            let size = ctx.content_rect().size();
            // from the right or the lower edge when negative
            let from = |v: f32, whole: f32| if v < 0.0 { whole + v } else { v };
            self.at = pos2(from(x, size.x), from(y, size.y));
            self.inside = true;
            raw.events.push(Event::PointerMoved(self.at));
        }
        if let "tap" | "point" | "menu" = what {
            match self.find(&rest.join(" ")) {
                Some(at) => {
                    (self.at, self.inside) = (at, true);
                    raw.events.push(Event::PointerMoved(at));
                }
                None => return eprintln!("robot: nothing says {:?} here", rest.join(" ")),
            }
        }
        let later = |steps: &mut VecDeque<String>, next: &[&str]| next.iter().rev().for_each(|s| steps.push_front((*s).to_owned()));
        match what {
            "wait" => self.until = Instant::now() + Duration::from_secs_f32(number(0).unwrap_or(0.1)),
            "settle" => self.patient = Some(Instant::now() + Duration::from_secs_f32(number(0).unwrap_or(15.0))),
            "move" | "point" | "await" => {}
            "sweep" => self.sweep = Some((self.at.x, number(0).unwrap_or(0.0), Instant::now(), number(1).unwrap_or(1.0))),
            "down" => raw.events.push(button(true, PointerButton::Primary, self.at)),
            "up" => raw.events.push(button(false, PointerButton::Primary, self.at)),
            "click" | "tap" => {
                raw.events.push(button(true, PointerButton::Primary, self.at));
                later(&mut self.steps, &["up"]);
            }
            // over within one frame
            "quick" => raw.events.extend([true, false].map(|pressed| button(pressed, PointerButton::Primary, self.at))),
            "double" => {
                raw.events.push(button(true, PointerButton::Primary, self.at));
                later(&mut self.steps, &["up", "wait 0.08", "down", "up"]);
            }
            "right" | "menu" => {
                raw.events.push(button(true, PointerButton::Secondary, self.at));
                later(&mut self.steps, &["rightup"]);
            }
            "rightup" => raw.events.push(button(false, PointerButton::Secondary, self.at)),
            "back" => raw.events.push(button(true, PointerButton::Extra1, self.at)),
            "leave" => {
                self.inside = false;
                raw.events.push(Event::PointerGone);
            }
            "wheel" => raw.events.push(Event::MouseWheel {
                unit: MouseWheelUnit::Line,
                source: egui::MouseWheelSource::Wheel,
                delta: vec2(0.0, number(0).unwrap_or(1.0)),
                phase: egui::TouchPhase::Move,
                modifiers: Modifiers::NONE,
            }),
            "key" | "hold" | "release" => {
                if let Some((modifiers, key)) = rest.first().and_then(|name| chord(name)) {
                    let event = |pressed| Event::Key { key, physical_key: Some(key), pressed, repeat: false, modifiers };
                    raw.events.push(Event::ModifiersChanged(modifiers));
                    if what != "release" {
                        raw.events.push(event(true));
                        self.down.push((key, modifiers));
                    }
                    if what != "hold" {
                        raw.events.push(event(false));
                        raw.events.push(Event::ModifiersChanged(Modifiers::NONE));
                        self.down.retain(|(k, _)| *k != key);
                    }
                }
            }
            "with" => {
                self.with = rest.first().and_then(|name| chord(&format!("{name}+A"))).map_or(Modifiers::NONE, |(modifiers, _)| modifiers);
                raw.events.push(Event::ModifiersChanged(self.with));
            }
            "copy" => raw.events.push(Event::Copy),
            // what is in this file, as if it had been on the clipboard
            "paste" => raw.events.push(Event::Paste(std::fs::read_to_string(rest.join(" ")).unwrap_or_default())),
            "text" => raw.events.push(Event::Text(rest.join(" "))),
            "size" => {
                if let (Some(w), Some(h)) = (number(0), number(1)) {
                    ctx.send_viewport_cmd(ViewportCommand::InnerSize(vec2(w, h)));
                }
            }
            "away" | "here" => {
                self.away = what == "away";
                raw.focused = !self.away;
                raw.events.push(Event::WindowFocused(!self.away));
            }
            "open" => self.open = rest.first().map(|name| (*name).to_owned()),
            "over" => self.held = Some(PathBuf::from(rest.join(" "))).filter(|p| p.is_file()),
            "directory" => self.directory = Some(PathBuf::from(rest.join(" "))),
            "drop" => self.dropped = rest.join(" ").split('|').map(PathBuf::from).collect(),
            "shot" | "look" => {
                let path = self.folder.join(rest.first().copied().unwrap_or("shot.png"));
                if what == "look" {
                    self.look = Some(path.with_extension("json"));
                }
                let shots = std::sync::Arc::clone(&self.shots);
                shots.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
                ctx.send_viewport_cmd(ViewportCommand::Screenshot(egui::ScreenshotCallback::new(move |image| {
                    // raw, with its size in front: whatever reads it can make a PNG of it
                    let [w, h] = image.resolution();
                    let mut bytes = Vec::with_capacity(8 + w * h * 4);
                    bytes.extend((w as u32).to_le_bytes());
                    bytes.extend((h as u32).to_le_bytes());
                    image.pixels().iter().for_each(|c| bytes.extend(c.to_array()));
                    let _ = std::fs::write(path.with_extension("rgba"), bytes);
                    shots.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
                })));
            }
            "state" => self.curious = true,
            "say" => eprintln!("{}", rest.join(" ")),
            "close" => ctx.send_viewport_cmd(ViewportCommand::Close),
            _ => eprintln!("robot: what is {step:?}?"),
        }
        self.sent = raw.events.iter().filter(|e| !matches!(e, Event::WindowFocused(_))).cloned().collect();
    }
}

impl super::Player {
    /// One step of the script, and a line about the player when it asks for one.
    pub(super) fn play_robot(&mut self, ctx: &Context, raw: &mut RawInput) {
        let at_rest = (self.transport.now().loaded || self.error.is_some() || self.clip.is_none())
            && !self.transport.is_opening()
            && self.transport.is_settled()
            && self.transport.is_covered() == [false; 2]
            && (self.cinema.is_settled() || !self.panel.as_ref().is_some_and(|panel| matches!(panel.name(), "vertical" | "look")))
            && !self.jobs.is_running()
            && self.asked.is_empty();
        let Some(robot) = &mut self.robot else { return };
        if robot.sweep.is_some() {
            eprintln!("OVER {{\"at\": {:.4}, {}, {}, \"position\": {:.4}, \"shown\": {:.4}, \"drawn\": {}}}", robot.began.elapsed().as_secs_f64(), self.timeline.told_over(), self.start.told_skim(), self.transport.mpv.state().position, self.transport.now().position, crate::mpv::DRAWN.load(std::sync::atomic::Ordering::Relaxed));
        }
        robot.play(ctx, raw, at_rest);
        let (curious, open, dropped) = (std::mem::take(&mut robot.curious), robot.open.take(), std::mem::take(&mut robot.dropped));
        let directory = robot.directory.take();
        if !dropped.is_empty() {
            self.dropped(ctx, dropped);
        }
        if let Some(dir) = directory {
            self.browse(dir);
        }
        let at = ctx.input(|i| i.time);
        match open.as_deref() {
            Some("fit") => self.open_fit(ctx, at),
            Some("share") => self.open_share(ctx, at),
            Some("recode") => self.open_recode(ctx, at),
            Some("blur") => self.open_blur(ctx, at),
            Some("upscale") => self.open_upscale(ctx, at),
            Some("vertical") => self.open_vertical(ctx, at),
            Some("gif") => self.open_gif(ctx, at),
            Some("merge") => self.show_merge(ctx),
            Some("volume") => self.show_volume_of_tracks(),
            Some("look") => self.show_look(),
            Some("uploads") => self.panel = Some(super::dialogs::Panel::Uploads),
            Some("settings") => self.show_settings(ctx),
            Some("features") => self.panel = Some(super::dialogs::Panel::Features),
            _ => {}
        }
        let Some(robot) = self.robot.as_ref().filter(|_| curious) else { return };
        let (at, frames, drawn) = (robot.began.elapsed().as_secs_f32(), robot.frames, crate::mpv::DRAWN.load(std::sync::atomic::Ordering::Relaxed));
        let now = self.transport.now();
        let trim = self.trim.map_or("null".to_owned(), |t| format!("[{:.4}, {:.4}, {}]", t.start, t.end, t.anchor.is_some()));
        let heard = self.clip.as_ref().map(|c| c.heard.clone()).unwrap_or_default();
        let seen: Vec<i64> = self.transport.mpv.state().tracks.iter().filter(|t| t.kind == crate::mpv::Kind::Subtitle && t.selected).map(|t| t.id).collect();
        let subtitles = seen.len();
        let small = self.cinema.now();
        let inner = format!("[{:.3}, {:.3}, {}, {}]", small.position, small.duration, small.paused, small.ended);
        let fullscreen = ctx.input(|i| i.viewport().fullscreen.unwrap_or(false));
        let focus = ctx.memory(|m| m.focused()).and_then(|id| ctx.read_response(id)).map_or("null".to_owned(), |r| format!("[{:.0}, {:.0}]", r.rect.center().x, r.rect.center().y));
        // in the bin a clip goes by what it was called before
        let name = |path: &std::path::Path| self.trashed(path).map_or(path, |trashed| &trashed.file).file_name().unwrap_or_default().to_string_lossy().into_owned();
        let cursor = if self.clip.is_none() { &self.start.cursor } else { &self.clips.cursor };
        let picked: Vec<String> = self.picked.files().iter().map(|file| name(file)).collect();
        let listed = if self.clip.is_none() { self.start.listed(self.settings.browsing) } else if self.clips.is_open() { self.clips.listed(&self.folder) } else { Vec::new() };
        let listed: Vec<String> = listed.iter().map(|e| name(&e.path)).collect();
        let dirs: Vec<String> = if self.clip.is_none() && self.settings.browsing { self.start.browse.shown.dirs.iter().map(|dir| format!("{}{}", name(&dir.path), if dir.hidden { " (hidden)" } else { "" })).collect() } else { Vec::new() };
        eprintln!(
            "STATE {{\"clip\": {:?}, \"loaded\": {}, \"position\": {:.4}, \"duration\": {:.4}, \"paused\": {}, \"ended\": {}, \"volume\": {}, \"muted\": {}, \"speed\": {}, \"trim\": {trim}, \"focus\": {focus}, \"heard\": {heard:?}, \"subtitles\": {subtitles}, \"seen\": {seen:?}, \"panel\": {:?}, \"toast\": {:?}, \"error\": {:?}, \"fullscreen\": {fullscreen}, \"cutting\": {}, \"jobs\": {:?}, \"dir\": {:?}, \"cursor\": {:?}, \"aim\": {:?}, \"picked\": {picked:?}, \"listed\": {listed:?}, \"dirs\": {dirs:?}, \"list\": {}, \"naming\": {}, \"inner\": {inner}, \"menu\": [{}, {}], \"size\": [{}, {}], \"at\": {at:.3}, \"frames\": {frames}, \"drawn\": {drawn}}}",
            self.clip.as_ref().map_or("", |c| c.name.as_str()),
            now.loaded,
            now.position,
            now.duration,
            now.paused,
            now.ended,
            now.volume,
            now.muted,
            now.speed,
            self.panel.as_ref().map_or("", |p| p.name()),
            self.toast.as_ref().map_or("", |t| t.text()),
            self.error.as_deref().unwrap_or(""),
            self.jobs.is_running(),
            self.jobs.says(),
            if self.clip.is_none() && self.settings.browsing { self.start.browse.name() } else { String::new() },
            cursor.as_deref().map(name).unwrap_or_default(),
            self.start.aim.as_ref().map(|(path, _)| name(path)).unwrap_or_default(),
            self.clips.is_open(),
            self.naming.is_some(),
            self.settings.menu_size,
            self.settings.menu_follows,
            self.settings.start_size,
            self.start.scrolled,
        );
    }
}

/// Every text, rectangle and thing to click on in this frame, for a check of the design from outside.
pub fn write_look(ctx: &Context, output: &egui::FullOutput, path: &std::path::Path) {
    use std::fmt::Write;
    fn quoted(s: &str) -> String {
        s.chars().fold("\"".to_owned(), |mut out, c| {
            match c {
                '"' | '\\' => out.extend(['\\', c]),
                c if (c as u32) < 32 => out += &format!("\\u{:04x}", c as u32),
                c => out.push(c),
            }
            out
        }) + "\""
    }
    let rect = |r: egui::Rect| format!("[{:.2},{:.2},{:.2},{:.2}]", r.left().max(-9999.0), r.top().max(-9999.0), r.right().min(9999.0), r.bottom().min(9999.0));
    let color = |c: egui::Color32| format!("{:?}", c.to_srgba_unmultiplied());
    fn walk(shape: &egui::Shape, clip: egui::Rect, each: &mut dyn FnMut(&egui::Shape, egui::Rect)) {
        match shape {
            egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| walk(s, clip, each)),
            shape => each(shape, clip),
        }
    }
    let mut out = format!("{{\"screen\":{},\"scale\":{},\"shapes\":[", rect(ctx.content_rect()), output.pixels_per_point);
    for clipped in &output.shapes {
        walk(&clipped.shape, clipped.clip_rect, &mut |shape, clip| {
            let _ = match shape {
                egui::Shape::Text(t) => {
                    let format = t.galley.job.sections.first().map(|s| s.format.clone()).unwrap_or_default();
                    let ink = t.override_text_color.unwrap_or(if format.color == egui::Color32::PLACEHOLDER { t.fallback_color } else { format.color });
                    let ink = ink.gamma_multiply(t.opacity_factor);
                    let family = format!("{}", format.font_id.family);
                    let glyphs = t.galley.mesh_bounds.translate(t.pos.to_vec2());
                    let line = t.galley.rect.translate(t.pos.to_vec2());
                    write!(out, "{{\"kind\":\"text\",\"text\":{},\"size\":{},\"family\":{},\"color\":{},\"glyphs\":{},\"line\":{},\"elided\":{},\"clip\":{}}},", quoted(t.galley.text()), format.font_id.size, quoted(&family), color(ink), rect(glyphs), rect(line), t.galley.elided, rect(clip))
                }
                egui::Shape::Rect(r) => write!(
                    out,
                    "{{\"kind\":\"rect\",\"rect\":{},\"radius\":[{},{},{},{}],\"fill\":{},\"stroke\":[{},{}],\"blur\":{},\"clip\":{}}},",
                    rect(r.rect), r.corner_radius.nw, r.corner_radius.ne, r.corner_radius.sw, r.corner_radius.se, color(r.fill), r.stroke.width, color(r.stroke.color), r.blur_width, rect(clip)
                ),
                _ => Ok(()),
            };
        });
    }
    out = out.trim_end_matches(',').to_owned() + "],\"widgets\":[";
    ctx.viewport(|v| {
        for (layer, widgets) in v.prev_pass.widgets.layers() {
            for w in widgets.iter().filter(|w| w.sense.interactive()) {
                let _ = write!(
                    out,
                    "{{\"id\":{},\"layer\":{},\"rect\":{},\"seen\":{},\"click\":{},\"drag\":{},\"focus\":{},\"enabled\":{}}},",
                    quoted(&format!("{:?}", w.id)), quoted(&format!("{:?}", layer.order)), rect(w.rect), rect(w.interact_rect), w.sense.senses_click(), w.sense.senses_drag(), w.sense.is_focusable(), w.enabled
                );
            }
        }
    });
    let _ = std::fs::write(path, out.trim_end_matches(',').to_owned() + "]}");
}
