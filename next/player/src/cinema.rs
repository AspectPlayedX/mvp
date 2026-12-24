//! The small player in a dialog: what is being worked on can be watched there, and the clip that is open stays as it is. It
//! has an mpv of its own, which starts with the first dialog that wants it and rests between them. Its pictures go into a
//! texture, which egui then draws like any other.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use eframe::egui::{self, Color32, Context, Pos2, Rect, Shape, TextureId, Ui};
use eframe::glow::{self, HasContext as _};

use crate::later::Later;
use crate::mpv::{Choose, Event, Mpv, Renderer, Started, Voice};
use crate::scene::{self, Target};
use crate::subtitles::Look;
use crate::transport::{Now, Transport};

/// Two lines, so that everything there is to choose can be seen on them. For when nothing is being said.
const SAMPLE: &str = "The quick brown fox\njumps over the lazy dog";
/// A page of signs or a song is more than a look can be judged on.
const MOST_LINES: usize = 4;

/// What a dialog wants to have shown.
#[derive(Clone, Debug, PartialEq)]
pub struct Show {
    pub file: PathBuf,
    /// only this stretch of it, in seconds
    pub part: Option<(f64, f64)>,
    /// what the subtitles say there, to try a look on. It stands still then; without them there are no subtitles at all
    pub words: Option<String>,
}

#[derive(Default)]
pub struct Cinema {
    coming: Later<Result<Started, String>>,
    screen: Option<Screen>,
    /// why there is none
    pub error: Option<String>,
    showing: Option<Show>,
    /// a picture of it is up
    ready: bool,
    /// the timeline is held
    pub held: bool,
}

struct Screen {
    transport: Transport,
    canvas: Arc<Canvas>,
    texture: TextureId,
}

impl Cinema {
    /// Get it going, unless it is. Once a frame while there is something to show.
    pub fn wake(&mut self, ctx: &Context, frame: &mut eframe::Frame, choose: impl FnOnce() -> Choose) {
        if self.screen.is_some() || self.error.is_some() {
            return;
        }
        if let Later::Unasked = self.coming {
            let choose = choose();
            self.coming.ask(ctx, move || {
                let more = crate::mpv::for_tests();
                // no looking around for subtitles that nobody gets to see
                let mut options = vec![("audio-client-name", crate::app::NAME), ("sub-auto", "no")];
                options.extend(more.iter().map(|(name, value)| (name.as_str(), value.as_str())));
                Started::new(&options, choose, None)
            });
        }
        if !self.coming.poll() {
            return;
        }
        let made = match std::mem::take(&mut self.coming) {
            Later::Here(started) => started.and_then(|started| Screen::new(ctx, frame, started)),
            _ => return,
        };
        match made {
            Ok(screen) => self.screen = Some(screen),
            Err(why) => self.error = Some(why),
        }
    }

    /// Whether this isn't what is shown already.
    pub fn is_new(&self, show: &Show) -> bool {
        self.showing.as_ref() != Some(show)
    }

    pub fn set_volume(&self, volume: f64, muted: bool) {
        if let Some(screen) = &self.screen {
            screen.transport.mpv.set_volume(volume);
            screen.transport.mpv.set_muted(muted);
        }
    }

    /// Have this shown from `at` on, or nothing. Asked for again, it goes on as it is.
    pub fn show(&mut self, want: Option<&Show>, at: f64, play: bool, look: &Look) {
        let Some(screen) = &mut self.screen else { return };
        if self.showing.as_ref() == want {
            return;
        }
        (self.showing, self.ready, self.held) = (want.cloned(), false, false);
        let Some(show) = want else { return screen.transport.close() };
        let mpv = &screen.transport.mpv;
        mpv.set("end", &show.part.map_or("none".into(), |(_, end)| format!("{end:.3}")));
        mpv.set("sub-visibility", if show.words.is_some() { "yes" } else { "no" });
        if show.words.is_some() {
            mpv.set_look(&plain(look));
        }
        screen.transport.limit(show.part);
        screen.transport.open(&show.file, at, play, false);
    }

    /// What has happened in it since the last frame.
    pub fn listen(&mut self) {
        let Some(screen) = &mut self.screen else { return };
        for event in screen.transport.listen() {
            match event {
                Event::Loaded(_) => {
                    if let Some(words) = self.showing.as_ref().and_then(|show| show.words.as_ref()) {
                        screen.transport.mpv.command(&["sub-add", &as_file(words), "select"]);
                    }
                }
                Event::Seeked => self.ready = self.showing.is_some(),
                _ => {}
            }
        }
    }

    /// Once a frame, after the dialog has been drawn.
    pub fn run(&mut self, ctx: &Context) {
        if let Some(screen) = self.screen.as_mut().filter(|_| self.showing.is_some()) {
            screen.transport.run(ctx, self.held);
        }
    }

    /// Whether `place` could be filled with the picture. The picture takes whatever shape the place has, with bars.
    pub fn paint(&self, ui: &Ui, place: Rect, radius: f32) -> bool {
        let Some(screen) = self.screen.as_ref().filter(|_| self.ready) else { return false };
        let canvas = Arc::clone(&screen.canvas);
        let draw = egui_glow::CallbackFn::new(move |info, painter| canvas.paint(&info, painter));
        ui.painter().add(Shape::Callback(egui::PaintCallback { rect: place, callback: Arc::new(draw) }));
        let whole = Rect::from_min_max(Pos2::ZERO, egui::pos2(1.0, 1.0));
        let picture = egui::epaint::RectShape::filled(place, radius, Color32::WHITE).with_texture(screen.texture, whole);
        ui.painter().add(picture);
        true
    }

    pub fn now(&self) -> Now {
        self.screen.as_ref().filter(|_| self.showing.is_some()).map(|screen| screen.transport.now()).unwrap_or_default()
    }

    /// Whether nothing is on the way any more, for a test.
    #[cfg(feature = "robot")]
    pub fn is_settled(&self) -> bool {
        self.error.is_some() || self.ready && self.screen.as_ref().is_some_and(|screen| screen.transport.is_settled())
    }

    /// The stretch that is shown.
    pub fn stretch(&self) -> (f64, f64) {
        let whole = (0.0, self.now().duration);
        self.showing.as_ref().and_then(|show| show.part).unwrap_or(whole)
    }

    /// Its controls, once it has a picture.
    pub fn player(&mut self) -> Option<&mut Transport> {
        self.screen.as_mut().filter(|_| self.ready).map(|screen| &mut screen.transport)
    }

    /// Have these audio tracks heard.
    pub fn hear(&self, voices: impl FnOnce(&[crate::mpv::Track]) -> Vec<Voice>) {
        if let Some(screen) = &self.screen {
            let state = screen.transport.mpv.state();
            screen.transport.mpv.hear(&voices(&state.tracks));
        }
    }

    pub fn set_look(&self, look: &Look) {
        if let Some(screen) = &self.screen {
            screen.transport.mpv.set_look(&plain(look));
        }
    }

    /// While the GL context is still current (eframe's on_exit).
    pub fn free(&self) {
        if let Some(screen) = &self.screen {
            screen.transport.mpv.set_paused(true);
            screen.transport.mpv.free_renderer();
        }
    }
}

/// A file with subtitles that say just this, all the time.
fn as_file(words: &str) -> String {
    // these begin what isn't said but done with it, and an empty line would be its end
    let plain: String = words.chars().filter(|c| !matches!(c, '{' | '}' | '\\' | '<' | '>')).collect();
    let lines: Vec<_> = plain.lines().map(str::trim).filter(|line| !line.is_empty()).take(MOST_LINES).collect();
    let said = if lines.is_empty() { SAMPLE.to_owned() } else { lines.join("\n") };
    format!("memory://1\n00:00:00,000 --> 99:00:00,000\n{said}\n")
}

/// The sample has no style of its own that would have to be overridden, and an older mpv loses a line while it changes that.
fn plain(look: &Look) -> Look {
    Look { over_styled: false, ..look.clone() }
}

impl Screen {
    fn new(ctx: &Context, frame: &mut eframe::Frame, started: Started) -> Result<Screen, String> {
        let gl = Arc::clone(frame.gl().ok_or("no OpenGL")?);
        let mpv = Mpv::new(started, ctx);
        // SAFETY: eframe has its context current on this thread, and nothing of its own bound that this changes
        let target = unsafe {
            let target = Target::new(&gl, glow::RGBA8)?;
            gl.bind_texture(glow::TEXTURE_2D, Some(target.texture()));
            // whatever mpv leaves there, the picture isn't see-through
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_SWIZZLE_A, glow::ONE as i32);
            gl.bind_texture(glow::TEXTURE_2D, None);
            target
        };
        mpv.attach()?;
        // it is eframe's from here on
        let texture = frame.register_native_glow_texture(target.texture());
        let canvas = Arc::new(Canvas { renderer: mpv.renderer(), target: Mutex::new(target), stale: AtomicBool::new(true) });
        let stale = Arc::clone(&canvas);
        Ok(Screen { transport: Transport::new(mpv, move || stale.stale.store(true, Ordering::Relaxed)), canvas, texture })
    }
}

/// What the pictures are drawn on, as large as they are shown.
struct Canvas {
    renderer: Arc<Renderer>,
    // only ever used on the window's thread; the lock is there because egui wants callbacks to be Send and Sync
    target: Mutex<Target>,
    stale: AtomicBool,
}

impl Canvas {
    fn paint(&self, info: &egui::PaintCallbackInfo, painter: &egui_glow::Painter) {
        let gl: &glow::Context = painter.gl();
        let place = info.viewport_in_pixels();
        let size = [place.width_px, place.height_px];
        if size[0] <= 0 || size[1] <= 0 {
            return;
        }
        let mut target = self.target.lock().unwrap_or_else(PoisonError::into_inner);
        let (new, stale) = (self.renderer.has_new_frame(), self.stale.swap(false, Ordering::Relaxed));
        // SAFETY: this is a paint callback, so the context is current
        unsafe {
            if target.size() != size {
                scene::to_defaults(gl);
                if target.resize(gl, size).is_err() {
                    return gl.bind_framebuffer(glow::FRAMEBUFFER, painter.intermediate_fbo());
                }
            } else if !new && !stale {
                return;
            }
            scene::to_defaults(gl);
            // its first row first, as egui has its pictures
            self.renderer.draw(target.framebuffer(), size, false);
            gl.bind_framebuffer(glow::FRAMEBUFFER, painter.intermediate_fbo());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_said_is_shown_as_it_is_and_something_else_when_nothing_is() {
        let said = |words: &str| as_file(words).strip_prefix("memory://1\n00:00:00,000 --> 99:00:00,000\n").unwrap().to_owned();
        assert_eq!(said("Where were you?\n– At home."), "Where were you?\n– At home.\n");
        assert_eq!(said(" Up {there}\n\n \nand <here> "), "Up there\nand here\n");
        assert_eq!(said("1\n2\n3\n4\n5"), "1\n2\n3\n4\n");
        for nothing in ["", " \n ", "{}"] {
            assert_eq!(said(nothing), format!("{SAMPLE}\n"));
        }
    }
}
