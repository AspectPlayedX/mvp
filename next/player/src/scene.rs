//! The picture, and the glass over it. mpv draws into a texture of ours; that is shown in the window, blurred once for
//! every new frame, and seen through by every menu, dialog and strip. Before a clip is open there is no picture; the
//! start screen is then a dark room, lit by the newest clip of the page, and the glass sees that. Whatever fails here
//! switches itself off and leaves the plain look: the video straight into the window, and a dark tint without blur.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use eframe::egui::epaint::{ClippedShape, RectShape};
use eframe::egui::{self, PaintCallback, PaintCallbackInfo, Pos2, Rect, Shape};
use eframe::glow::{self, HasContext as _};
use egui_glow::CallbackFn;

use crate::mpv::Renderer;
use crate::theme;

/// Side of a texel in the sharpest blur level, in points. The blur's sigma is 7.6 times this: 30.5 points at 4.
const CELL: f32 = 4.0;
/// Seconds the blur takes to follow the picture while playing, so a flash in the game doesn't flash in every menu.
const SETTLE: f32 = 0.08;
/// The glass: how much colours are boosted, how hard bright pictures are held down, the grain that hides banding. What has
/// three values goes from the one to the next with `Wants::clear`: not see-through at all, as usual, and as clear as it gets.
const SATURATION: f32 = 1.6;
const SQUEEZE: [[f32; 1]; 3] = [[2.0], [2.0], [1.7]];
/// How much of the picture is seen through it nearly sharp rather than blurred.
const SHARP: [[f32; 1]; 3] = [[0.0], [0.0], [0.65]];
const GRAIN: f32 = 2.4 / 255.0;
/// Its tint, and the tint's share. With the two above, text of grey 236 keeps 8:1 over any picture, and 5.5:1 when it is
/// at its clearest.
const TINT: [[f32; 4]; 3] = [[0.114, 0.118, 0.133, 1.0], [0.170, 0.175, 0.195, 0.45], [0.170, 0.175, 0.195, 0.10]];
/// The tint of the deeper kind, which lies over the other, and how much darker what is behind it is taken to be.
const DEEP: [[f32; 4]; 3] = [[0.075, 0.078, 0.088, 1.0], [0.075, 0.078, 0.088, 0.62], [0.075, 0.078, 0.088, 0.30]];
const DEEPER: f32 = 0.35;
/// How far the picture's colours spill over the black bars under glass, in points.
const SPILL: f32 = 60.0;
/// Seconds the room takes to go from the light of one clip to that of another.
const DUSK: f32 = 0.6;
/// The picture that lights the room, smaller and smaller: at the last size a dot is a twentieth of the window, and the
/// blur's sigma about the same.
const LAMP: [[i32; 2]; 5] = [[320, 180], [160, 90], [80, 45], [40, 23], [20, 12]];
/// How much of that light there is at the top of the room and at its foot, how much its colours are boosted, and how hard
/// bright pictures are held down. The darkest text there, `theme::T3`, keeps 4.3:1 over any picture, and
/// 3.5:1 with the most light. Bright ones are held down harder there, so it is the dark ones that gain the most.
const LIGHT: [[f32; 4]; 3] = [[0.0, 0.0, 1.0, 1.6], [0.30, 0.14, 1.0, 1.6], [0.80, 0.48, 1.0, 4.0]];

/// What has these values at 0, at one half and at 1 has this one at `at`.
fn between<const N: usize>([none, half, all]: [[f32; N]; 3], at: f32) -> [f32; N] {
    let at = at.clamp(0.0, 1.0) * 2.0;
    let (from, to, share) = if at < 1.0 { (none, half, at) } else { (half, all, at - 1.0) };
    std::array::from_fn(|i| from[i] + (to[i] - from[i]) * share)
}

/// What the window shows this frame besides the picture.
#[derive(Clone, Copy, Default)]
pub struct Wants {
    /// Glass or Ambient is on in Settings. Off, the video goes straight into the window, as it always did.
    pub on: bool,
    /// Something is drawn over the video, or a file is being opened. The picture is kept, so drawing the window again
    /// costs a copy instead of another run of mpv's scalers, and the last frame stays up until the next one is there.
    pub keep: bool,
    /// The picture stands still although mpv plays on: its frames are taken and thrown away.
    pub hold: bool,
    /// Somebody else takes mpv's frames, and says what to show.
    pub lent: bool,
    /// Nothing is open or being opened: whatever picture is left must go.
    pub blank: bool,
    /// The start screen is up, and is to be a room with a light in it.
    pub room: bool,
    /// The light: a clip's picture. Without one it stays as it is.
    pub lamp: Option<egui::TextureId>,
    /// How see-through the glass is and how bright that light, 0-1. Half is the usual look.
    pub clear: f32,
    /// How brightly the picture lights the black bars, 0-1.
    pub ambient: f32,
    /// Playing, so the blur may follow the picture softly.
    pub playing: bool,
    /// The video's size as displayed, once known.
    pub video: Option<[i32; 2]>,
    /// A file is open and no other is on its way, so `video` is about the picture on screen.
    pub settled: bool,
}

pub struct Scene {
    renderer: Arc<Renderer>,
    state: Mutex<State>,
}

struct State {
    stage: Stage,
    wants: Wants,
    /// glass is on screen this frame
    glass: bool,
    /// mpv must draw again even if it has no new frame
    stale: bool,
    /// the window has been painted once
    shown: bool,
    /// how large it was then, in pixels
    size: [i32; 2],
}

impl Scene {
    pub fn new(renderer: Arc<Renderer>) -> Arc<Self> {
        let state = State { stage: Stage::Cold, wants: Wants::default(), glass: false, stale: true, shown: false, size: [0; 2] };
        Arc::new(Scene { renderer, state: Mutex::new(state) })
    }

    // only ever taken on the GUI thread; the lock is there because egui wants paint callbacks to be Send and Sync
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Say what this frame needs. Once per frame, before `glaze`.
    pub fn begin(&self, wants: Wants) {
        let mut s = self.state();
        s.wants = wants;
        s.glass = false;
    }

    /// Have mpv draw its picture again, new frame or not: once a seek or a new file is done, so nothing old stays up.
    pub fn redraw(&self) {
        self.state().stale = true;
    }

    /// The window's size when it was last painted, in pixels.
    pub fn size(&self) -> [i32; 2] {
        self.state().size
    }

    /// Make sure that there is a copy of the picture on screen, so mpv can go elsewhere under it. False when that can't be.
    pub fn keep(&self, gl: &glow::Context) -> bool {
        let mut guard = self.state();
        let State { stage: Stage::Ready(gpu), size, .. } = &mut *guard else { return false };
        if gpu.current && gpu.size == *size {
            return true;
        }
        unsafe {
            to_defaults(gl);
            let kept = gpu.fit(gl, *size).is_ok();
            if kept {
                self.renderer.draw(gpu.picture.framebuffer(), *size, true);
                (gpu.size, gpu.current, gpu.blurred) = (*size, true, false);
            }
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            kept
        }
    }

    /// mpv's picture into this, just as it would be on screen.
    pub fn draw(&self, gl: &glow::Context, target: &Target) {
        unsafe {
            to_defaults(gl);
            self.renderer.draw(target.framebuffer(), target.size, true);
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
        }
    }

    /// One of those is on screen from now on.
    pub fn show(&self, gl: &glow::Context, target: &Target) {
        let mut guard = self.state();
        let State { stage: Stage::Ready(gpu), .. } = &mut *guard else { return };
        let [w, h] = target.size;
        unsafe {
            if gpu.fit(gl, target.size).is_err() {
                return;
            }
            to_defaults(gl);
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(target.framebuffer));
            gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, Some(gpu.picture.framebuffer));
            gl.blit_framebuffer(0, 0, w, h, 0, 0, w, h, glow::COLOR_BUFFER_BIT, glow::NEAREST);
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
        }
        (gpu.size, gpu.current, gpu.blurred) = (target.size, true, false);
    }

    /// The picture, filling the window.
    pub fn video(self: &Arc<Self>, rect: Rect) -> Shape {
        let scene = Arc::clone(self);
        callback(rect, move |info, painter| scene.paint_video(&info, painter))
    }

    /// The start screen's ground, over what is there already: all of it down to `from`, then less and less, and nothing
    /// from `to` on. A plain dark one until the light is ready, and where there is none.
    pub fn room(self: &Arc<Self>, painter: &egui::Painter, rect: Rect, from: f32, to: f32) {
        let ready = {
            let s = self.state();
            s.wants.room && matches!(&s.stage, Stage::Ready(gpu) if gpu.lamp.is_some())
        };
        if ready {
            let scene = Arc::clone(self);
            painter.add(callback(rect, move |info, painter| scene.paint_room(&info, painter.gl(), [from, to])));
        } else {
            theme::ground(painter, rect, from, to);
        }
    }

    /// Turn every frame the theme marked as glass into the real thing. Takes the finished frame (`App::output_hook`), so
    /// it reaches menus, combo boxes and tooltips that egui paints by itself. Until the shaders are ready, and if they
    /// never are, the frames stay as the theme drew them.
    pub fn glaze(self: &Arc<Self>, ctx: &egui::Context, shapes: &mut [ClippedShape]) {
        let window = ctx.content_rect();
        let mut s = self.state();
        let ready = matches!(s.stage, Stage::Ready(_));
        // what the backdrops of open dialogs let through: whatever is drawn after one is seen against a darker picture
        let mut light = 1.0;
        for clipped in shapes {
            let (shadow, frame) = match &clipped.shape {
                Shape::Rect(frame) => (None, frame),
                Shape::Vec(parts) => match parts.as_slice() {
                    [Shape::Rect(shadow), Shape::Rect(frame)] => (Some(shadow), frame),
                    _ => continue,
                },
                _ => continue,
            };
            let [r, g, b, a] = frame.fill.to_array();
            let deep = frame.stroke.width == theme::DEEP_EDGE;
            if frame.stroke.width != theme::GLASS_EDGE && !deep {
                if (r, g, b) == (0, 0, 0) && frame.rect.contains_rect(window) {
                    light *= 1.0 - f32::from(a) / 255.0;
                }
                continue;
            }
            if a == 0 {
                continue;
            }
            s.glass = true;
            if ready {
                let opacity = f32::from(a) / f32::from(theme::GLASS.a());
                let pane = Pane::new(frame, shadow, opacity.min(1.0), 1.0 - light * if deep { 1.0 - DEEPER } else { 1.0 }, deep);
                let scene = Arc::clone(self);
                clipped.shape = callback(pane.reach, move |info, painter| scene.paint_glass(&info, painter.gl(), &pane));
            }
        }
        let dawning = matches!(&s.stage, Stage::Ready(gpu) if s.wants.room && s.wants.clear > 0.0 && gpu.is_changing(s.wants.lamp));
        if ((s.glass || s.wants.room) && !ready && !matches!(s.stage, Stage::Off)) || dawning {
            ctx.request_repaint();
        }
    }

    /// Delete everything while the GL context is still current (eframe's on_exit).
    pub fn destroy(&self, gl: &glow::Context) {
        if let Stage::Ready(gpu) = std::mem::replace(&mut self.state().stage, Stage::Off) {
            unsafe { gpu.delete(gl) };
        }
    }

    fn paint_video(&self, info: &PaintCallbackInfo, painter: &egui_glow::Painter) {
        let gl: &glow::Context = painter.gl();
        let size = info.screen_size_px.map(|v| v as i32);
        if size[0] <= 0 || size[1] <= 0 {
            return;
        }
        let mut guard = self.state();
        let s = &mut *guard;
        // the window first, the shaders from the second frame on
        if s.wants.on && s.shown {
            s.stage.advance(gl);
        }
        (s.shown, s.size) = (true, size);
        unsafe { to_defaults(gl) };
        if let Stage::Ready(gpu) = &mut s.stage {
            if s.wants.room {
                if self.renderer.has_new_frame() {
                    self.renderer.skip();
                }
                let lamp = s.wants.lamp.and_then(|id| Some((id, painter.texture(id)?)));
                let lit = unsafe { gpu.light(gl, lamp, size, info.pixels_per_point) };
                unsafe { gl.bind_framebuffer(glow::FRAMEBUFFER, painter.intermediate_fbo()) };
                if let Err(why) = lit {
                    unsafe { gpu.delete(gl) };
                    s.stage = off(why);
                }
                return;
            }
            let job = Job {
                gl,
                renderer: &self.renderer,
                window: painter.intermediate_fbo(),
                size,
                points: info.pixels_per_point,
                wants: s.wants,
                glass: s.glass,
                stale: s.stale,
            };
            match unsafe { gpu.paint(&job) } {
                Ok(true) => {
                    // a held picture owes the new one until it is let go
                    s.stale &= s.wants.hold;
                    return;
                }
                Ok(false) => {}
                Err(why) => {
                    unsafe {
                        gpu.delete(gl);
                        to_defaults(gl);
                    }
                    s.stage = off(why);
                }
            }
        }
        self.renderer.draw(0, size, true);
        unsafe { gl.bind_framebuffer(glow::FRAMEBUFFER, painter.intermediate_fbo()) };
    }

    // The two below run after `paint_video` in the same frame: the video is the first shape of the lowest layer. egui has set blending, the
    // viewport and the clip rectangle, and puts back whatever is changed here.

    fn paint_glass(&self, info: &PaintCallbackInfo, gl: &glow::Context, pane: &Pane) {
        let guard = self.state();
        let Stage::Ready(gpu) = &guard.stage else { return };
        if !gpu.blurred {
            return;
        }
        // a layer that egui scales, such as a popup growing into place, arrives here as a scaled rectangle
        let grow = info.viewport.width() / pane.reach.width();
        let scale = info.pixels_per_point * grow;
        let to_px = |p: Pos2| info.viewport.min.to_vec2() * info.pixels_per_point + (p - pane.reach.min) * scale;
        let (mut low, mut high) = (to_px(pane.panel.min), to_px(pane.panel.max));
        if grow == 1.0 {
            // whole pixels, like egui's own rectangles, or the hairline turns to mush at 125 %
            (low, high) = (low.round(), high.round());
        }
        let [x, y, w, h] = gpu.area.map(|v| v as f32);
        let [sigma, drop, strength] = pane.shadow;
        let hairline = info.pixels_per_point.floor().max(1.0);
        let u = [
            [low.x, low.y, high.x, high.y],
            [pane.radius * scale, hairline, pane.opacity, pane.dim],
            [x, y, w, h],
            [gpu.size[1] as f32, (sigma * scale).max(0.01), drop * scale, strength],
            between(if pane.deep { DEEP } else { TINT }, guard.wants.clear),
            [SATURATION, between(SQUEEZE, guard.wants.clear)[0], GRAIN, 1.0 / (SPILL * info.pixels_per_point)],
            // the room is nothing but light, there is no picture behind it
            [if guard.wants.room { 0.0 } else { between(SHARP, guard.wants.clear)[0] }, 0.0, 0.0, 0.0],
        ];
        unsafe { gpu.fill(gl, &gpu.glass, &gpu.soft, &gpu.levels[0], u.as_flattened()) };
    }

    fn paint_room(&self, info: &PaintCallbackInfo, gl: &glow::Context, ends: [f32; 2]) {
        let guard = self.state();
        let Stage::Ready(gpu) = &guard.stage else { return };
        if !gpu.blurred {
            return;
        }
        let [w, h] = gpu.size.map(|v| v as f32);
        let [from, to] = ends.map(|y| y * info.pixels_per_point);
        let [r, g, b, _] = theme::PAGE.to_normalized_gamma_f32();
        let u = [[w, h, from, to.max(from + 0.01)], [r, g, b, 0.0], between(LIGHT, guard.wants.clear)];
        unsafe { gpu.fill(gl, &gpu.room, &gpu.soft, &gpu.soft, u.as_flattened()) };
    }
}

fn callback(rect: Rect, paint: impl Fn(PaintCallbackInfo, &egui_glow::Painter) + Send + Sync + 'static) -> Shape {
    Shape::Callback(PaintCallback { rect, callback: Arc::new(CallbackFn::new(paint)) })
}

/// One glass surface, in points.
#[derive(Clone, Copy)]
struct Pane {
    /// where there is anything to draw: the panel and its shadow
    reach: Rect,
    panel: Rect,
    radius: f32,
    opacity: f32,
    /// how much a dialog's backdrop darkens what is behind, 0-1
    dim: f32,
    /// its sigma, how far it drops, how dark it is
    shadow: [f32; 3],
    /// of the darker kind
    deep: bool,
}

impl Pane {
    fn new(frame: &RectShape, shadow: Option<&RectShape>, opacity: f32, dim: f32, deep: bool) -> Self {
        let shadow = shadow.map_or([0.0; 3], |s| {
            // the frame's opacity is in the shadow's colour already, and the shader applies it to both
            [s.blur_width / 2.0, s.rect.top() - frame.rect.top(), f32::from(s.fill.a()) / 255.0 / opacity]
        });
        Pane {
            reach: frame.rect.expand(2.0 + 3.0 * shadow[0] + shadow[1].abs()),
            panel: frame.rect,
            radius: f32::from(frame.corner_radius.nw),
            opacity,
            dim,
            shadow,
            deep,
        }
    }
}

enum Stage {
    Cold,
    /// with the driver, which may compile on threads of its own; collected on the next frame
    Building(Building),
    Ready(Box<Gpu>),
    /// something failed: the plain look, for good
    Off,
}

impl Stage {
    fn advance(&mut self, gl: &glow::Context) {
        *self = match std::mem::replace(self, Stage::Off) {
            Stage::Cold => unsafe { Building::start(gl) }.map_or_else(off, Stage::Building),
            Stage::Building(b) => unsafe { b.finish(gl) }.map_or_else(off, |gpu| Stage::Ready(Box::new(gpu))),
            done => done,
        };
    }
}

fn off(why: String) -> Stage {
    if cfg!(debug_assertions) {
        eprintln!("glass is off: {why}");
    }
    Stage::Off
}

struct Building {
    shaders: Vec<glow::Shader>,
    programs: Vec<glow::Program>,
}

// Whatever a failed build leaves behind goes with the context; it happens once at most.
impl Building {
    unsafe fn start(gl: &glow::Context) -> Result<Self, String> {
        let version = gl.version();
        // of the smaller kind only ANGLE's has been tried
        let (dialect, enough) = if version.is_embedded { (ES, cfg!(windows) && version.major >= 3) } else { (CORE, (version.major, version.minor) >= (3, 3)) };
        if !enough {
            return Err(format!("OpenGL {}.{}", version.major, version.minor));
        }
        let mut b = Building { shaders: Vec::new(), programs: Vec::new() };
        let vertex = b.shader(gl, glow::VERTEX_SHADER, &format!("{dialect}{VERTEX}"))?;
        for source in [REDUCE, DOWN, UP, SHOW, GLASS, TAKE, MIX, ROOM] {
            let fragment = b.shader(gl, glow::FRAGMENT_SHADER, &format!("{dialect}{COMMON}{source}"))?;
            let program = gl.create_program()?;
            gl.attach_shader(program, vertex);
            gl.attach_shader(program, fragment);
            gl.link_program(program);
            b.programs.push(program);
        }
        Ok(b)
    }

    unsafe fn shader(&mut self, gl: &glow::Context, kind: u32, source: &str) -> Result<glow::Shader, String> {
        let shader = gl.create_shader(kind)?;
        gl.shader_source(shader, source);
        gl.compile_shader(shader);
        self.shaders.push(shader);
        Ok(shader)
    }

    unsafe fn finish(self, gl: &glow::Context) -> Result<Gpu, String> {
        let mut programs = Vec::new();
        for id in self.programs {
            if !gl.get_program_link_status(id) {
                let logs = self.shaders.iter().map(|s| gl.get_shader_info_log(*s));
                return Err(logs.chain([gl.get_program_info_log(id)]).collect());
            }
            gl.use_program(Some(id));
            gl.uniform_1_i32(gl.get_uniform_location(id, "image").as_ref(), 0);
            gl.uniform_1_i32(gl.get_uniform_location(id, "other").as_ref(), 1);
            programs.push(Program { id, u: gl.get_uniform_location(id, "u") });
        }
        gl.use_program(None);
        for shader in self.shaders {
            gl.delete_shader(shader);
        }
        let Ok([reduce, down, up, show, glass, take, mix, room]) = <[Program; 8]>::try_from(programs) else {
            return Err("a shader is missing".into());
        };
        let level = || Target::new(gl, glow::RGB10_A2);
        Ok(Gpu {
            vao: gl.create_vertex_array()?,
            reduce,
            down,
            up,
            show,
            glass,
            take,
            mix,
            room,
            lamp: None,
            picture: Target::new(gl, glow::RGBA8)?,
            levels: [level()?, level()?, level()?, level()?],
            soft: level()?,
            size: [0; 2],
            points: 0.0,
            area: [0; 4],
            video: None,
            current: false,
            blurred: false,
            lit: false,
            eased: false,
            blurred_at: None,
        })
    }
}

struct Program {
    id: glow::Program,
    u: Option<glow::UniformLocation>,
}

/// A texture that can be drawn into.
pub struct Target {
    texture: glow::Texture,
    framebuffer: glow::Framebuffer,
    format: u32,
    size: [i32; 2],
}

impl Target {
    pub unsafe fn new(gl: &glow::Context, format: u32) -> Result<Self, String> {
        let target = Target { texture: gl.create_texture()?, framebuffer: gl.create_framebuffer()?, format, size: [0; 2] };
        gl.bind_texture(glow::TEXTURE_2D, Some(target.texture));
        for (name, value) in [
            (glow::TEXTURE_MIN_FILTER, glow::LINEAR),
            (glow::TEXTURE_MAG_FILTER, glow::LINEAR),
            (glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE),
            (glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE),
        ] {
            gl.tex_parameter_i32(glow::TEXTURE_2D, name, value as i32);
        }
        gl.bind_texture(glow::TEXTURE_2D, None);
        Ok(target)
    }

    /// Make it this size. What was in it is gone.
    pub unsafe fn resize(&mut self, gl: &glow::Context, size: [i32; 2]) -> Result<(), String> {
        gl.bind_texture(glow::TEXTURE_2D, Some(self.texture));
        let nothing = glow::PixelUnpackData::Slice(None);
        // OpenGL ES wants the one that goes with the format, even for nothing
        let kind = if self.format == glow::RGB10_A2 { glow::UNSIGNED_INT_2_10_10_10_REV } else { glow::UNSIGNED_BYTE };
        gl.tex_image_2d(glow::TEXTURE_2D, 0, self.format as i32, size[0], size[1], 0, glow::RGBA, kind, nothing);
        gl.bind_texture(glow::TEXTURE_2D, None);
        gl.bind_framebuffer(glow::FRAMEBUFFER, Some(self.framebuffer));
        gl.framebuffer_texture_2d(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::TEXTURE_2D, Some(self.texture), 0);
        let status = gl.check_framebuffer_status(glow::FRAMEBUFFER);
        gl.bind_framebuffer(glow::FRAMEBUFFER, None);
        if status != glow::FRAMEBUFFER_COMPLETE || gl.get_error() == glow::OUT_OF_MEMORY {
            return Err(format!("no {}x{} texture ({status:#x})", size[0], size[1]));
        }
        self.size = size;
        Ok(())
    }

    /// While the GL context is current.
    pub unsafe fn delete(&self, gl: &glow::Context) {
        gl.delete_framebuffer(self.framebuffer);
        gl.delete_texture(self.texture);
    }

    pub fn size(&self) -> [i32; 2] {
        self.size
    }

    pub fn texture(&self) -> glow::Texture {
        self.texture
    }

    /// Its framebuffer, by OpenGL's own number.
    pub fn framebuffer(&self) -> i32 {
        self.framebuffer.0.get() as i32
    }
}

/// What `Gpu::paint` needs to know about the frame.
struct Job<'a> {
    gl: &'a glow::Context,
    renderer: &'a Renderer,
    window: Option<glow::Framebuffer>,
    /// the window, in pixels
    size: [i32; 2],
    /// pixels per point
    points: f32,
    wants: Wants,
    glass: bool,
    stale: bool,
}

struct Gpu {
    /// empty: the vertex shader makes up its one triangle, but a core context wants something bound
    vao: glow::VertexArray,
    reduce: Program,
    down: Program,
    up: Program,
    show: Program,
    glass: Program,
    take: Program,
    mix: Program,
    room: Program,
    /// what lights the start screen, once there has been anything
    lamp: Option<Lamp>,
    /// the window's content as mpv draws it, in the texture's bottom left corner
    picture: Target,
    /// the video alone at 4, 8, 16 and 32 points a texel
    levels: [Target; 4],
    /// the finished blur, at 8 points a texel
    soft: Target,
    /// the window and its scale when `picture` was drawn
    size: [i32; 2],
    points: f32,
    /// where in the window the video is: left, top, width, height in pixels
    area: [i32; 4],
    /// the size of the video in `picture`
    video: Option<[i32; 2]>,
    /// `picture` is what mpv would draw now
    current: bool,
    /// `soft` was made from `picture`, or is the light of the room
    blurred: bool,
    lit: bool,
    /// by mixing it into the blur before
    eased: bool,
    blurred_at: Option<Instant>,
}

/// The light of the start screen: from the clip before to the one it is now.
struct Lamp {
    levels: [Target; 5],
    /// both finished, at the second of those sizes
    ends: [Target; 2],
    now: egui::TextureId,
    since: Instant,
    /// `soft` holds the end of it
    done: bool,
}

impl Lamp {
    unsafe fn new(gl: &glow::Context, now: egui::TextureId) -> Result<Lamp, String> {
        let target = |size| {
            let mut target = Target::new(gl, glow::RGB10_A2)?;
            target.resize(gl, size)?;
            Ok::<_, String>(target)
        };
        let [a, b, c, d, e] = LAMP;
        let lamp = Lamp {
            levels: [target(a)?, target(b)?, target(c)?, target(d)?, target(e)?],
            ends: [target(b)?, target(b)?],
            now,
            since: Instant::now(),
            done: false,
        };
        // the first one comes up out of the dark
        for end in &lamp.ends {
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(end.framebuffer));
            gl.clear_color(0.0, 0.0, 0.0, 1.0);
            gl.clear(glow::COLOR_BUFFER_BIT);
        }
        Ok(lamp)
    }
}

impl Gpu {
    /// Whether the light is still on its way to that of this clip.
    fn is_changing(&self, to: Option<egui::TextureId>) -> bool {
        self.lamp.as_ref().map_or(to.is_some(), |lamp| !lamp.done || to.is_some_and(|to| to != lamp.now))
    }

    /// The room's light, as it is in this frame, to where the glass looks for its blur.
    unsafe fn light(&mut self, gl: &glow::Context, to: Option<(egui::TextureId, glow::Texture)>, size: [i32; 2], points: f32) -> Result<(), String> {
        (self.current, self.video) = (false, None);
        let another = to.filter(|(id, _)| self.lamp.as_ref().is_none_or(|lamp| lamp.now != *id));
        if let Some((id, texture)) = another {
            let lamp = match self.lamp.take() {
                Some(mut lamp) => {
                    // from what is to be seen now, also half-way between two
                    if self.lit {
                        self.copy(gl, &self.soft, &lamp.ends[0]);
                    } else {
                        lamp.ends.swap(0, 1);
                    }
                    (lamp.now, lamp.since, lamp.done) = (id, Instant::now(), false);
                    lamp
                }
                None => Lamp::new(gl, id)?,
            };
            let first = &lamp.levels[0];
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(first.framebuffer));
            gl.viewport(0, 0, first.size[0], first.size[1]);
            self.fill_with(gl, &self.take, texture, texture, &[1.0 / first.size[0] as f32, 1.0 / first.size[1] as f32, 0.0, 0.0]);
            for i in 1..lamp.levels.len() {
                let (from, to) = (&lamp.levels[i - 1], &lamp.levels[i]);
                self.pass(gl, &self.down, from, to, &texels(from, to));
            }
            for i in (2..lamp.levels.len()).rev() {
                let from = &lamp.levels[i];
                let to = if i == 2 { &lamp.ends[1] } else { &lamp.levels[i - 1] };
                self.pass(gl, &self.up, from, to, &texels(from, to));
            }
            self.lamp = Some(lamp);
        }
        if self.soft.size != LAMP[1] {
            self.soft.resize(gl, LAMP[1])?;
            self.lit = false;
        }
        (self.size, self.points, self.area) = (size, points, [0, 0, size[0], size[1]]);
        let Some(mut lamp) = self.lamp.take() else {
            // nothing has given any light yet: the glass is over the dark
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(self.soft.framebuffer));
            gl.clear_color(0.0, 0.0, 0.0, 1.0);
            gl.clear(glow::COLOR_BUFFER_BIT);
            (self.lit, self.blurred, self.eased) = (false, true, false);
            return Ok(());
        };
        if !lamp.done || !self.lit {
            let t = (lamp.since.elapsed().as_secs_f32() / DUSK).min(1.0);
            let u = [1.0 / LAMP[1][0] as f32, 1.0 / LAMP[1][1] as f32, t * t * (3.0 - 2.0 * t), 0.0];
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(self.soft.framebuffer));
            gl.viewport(0, 0, LAMP[1][0], LAMP[1][1]);
            self.fill(gl, &self.mix, &lamp.ends[0], &lamp.ends[1], &u);
            lamp.done = t >= 1.0;
        }
        self.lamp = Some(lamp);
        (self.lit, self.blurred, self.eased) = (true, true, false);
        gl.viewport(0, 0, size[0], size[1]);
        Ok(())
    }

    unsafe fn copy(&self, gl: &glow::Context, from: &Target, to: &Target) {
        gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(from.framebuffer));
        gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, Some(to.framebuffer));
        gl.blit_framebuffer(0, 0, from.size[0], from.size[1], 0, 0, to.size[0], to.size[1], glow::COLOR_BUFFER_BIT, glow::NEAREST);
        gl.bind_framebuffer(glow::FRAMEBUFFER, None);
    }

    /// The picture into the window, by way of the texture. False when nothing this frame needs that.
    unsafe fn paint(&mut self, job: &Job) -> Result<bool, String> {
        let Job { gl, size, points, wants, .. } = *job;
        if wants.settled {
            self.video = wants.video;
        }
        let lit = wants.ambient > 0.0 && picture_area(size, self.video) != [0, 0, size[0], size[1]];
        // there is something to hold only if the picture was kept until now, in a window of the same size
        let held = wants.hold && self.current && self.size == size;
        if !wants.on || !(job.glass || wants.keep || lit || held) {
            self.current = false;
            return Ok(false);
        }

        self.fit(gl, size)?;
        let new_frame = !(held && wants.lent) && job.renderer.has_new_frame();
        if held {
            if new_frame {
                job.renderer.skip();
            }
        } else if new_frame || job.stale || wants.blank || !self.current || self.size != size {
            if new_frame {
                self.video = wants.video;
            }
            job.renderer.draw(self.picture.framebuffer(), size, true);
            self.size = size;
            self.current = true;
            self.blurred = false;
        }

        let area = picture_area(size, self.video);
        let moved = self.area != area || self.points != points;
        if (job.glass || lit) && (!self.blurred || moved || (self.eased && !wants.playing)) {
            self.area = area;
            self.points = points;
            self.blur(gl, wants.playing)?;
        }

        let [x, y, w, h] = area.map(|v| v as f32);
        let (width, height) = (size[0] as f32, size[1] as f32);
        let bar = x.max(y).max(width - x - w).max(height - y - h).max(1.0);
        gl.bind_framebuffer(glow::FRAMEBUFFER, job.window);
        gl.viewport(0, 0, size[0], size[1]);
        let u = [x, height - y - h, w, h, bar, if lit { wants.ambient } else { 0.0 }, 0.0, 0.0];
        self.fill(gl, &self.show, &self.picture, &self.soft, &u);
        Ok(true)
    }

    /// Make room for a picture of this size.
    unsafe fn fit(&mut self, gl: &glow::Context, size: [i32; 2]) -> Result<(), String> {
        if size[0] > self.picture.size[0] || size[1] > self.picture.size[1] {
            // with room to grow, or dragging the window's edge would make a new texture for every pixel
            let room = [0, 1].map(|i| (size[i].max(self.picture.size[i]) + 255) / 256 * 256);
            self.picture.resize(gl, room)?;
            self.current = false;
        }
        Ok(())
    }

    /// Dual-filter blur of the video, bars left out: averaged down to 4 points a texel, halved three times, doubled
    /// twice. Sized in points, so it looks the same and costs the same at any scale.
    unsafe fn blur(&mut self, gl: &glow::Context, playing: bool) -> Result<(), String> {
        let [x, y, w, h] = self.area;
        let mut resized = false;
        let soft = std::iter::once((&mut self.soft, 1));
        for (target, level) in self.levels.iter_mut().zip(0..).chain(soft) {
            let texel = CELL * self.points * (1 << level) as f32;
            let size = [w, h].map(|px| ((px as f32 / texel).round() as i32).max(1));
            if target.size != size {
                target.resize(gl, size)?;
                resized = true;
            }
        }

        let [across, down] = self.levels[0].size.map(|v| v as f32);
        let taps = ((w as f32 / across).max(h as f32 / down) / 2.0 - 0.001).ceil().clamp(1.0, 5.0);
        let [tw, th] = self.picture.size.map(|v| 1.0 / v as f32);
        let from_bottom = (self.size[1] - y - h) as f32;
        let u = [x as f32, from_bottom, w as f32, h as f32, across, down, taps, 0.0, tw, th, 0.0, 0.0];
        // the first one follows the picture softly, and everything made from it as well: clear glass shows some of both
        let share = match self.blurred_at {
            Some(last) if playing && !resized => 1.0 - (-last.elapsed().as_secs_f32() / SETTLE).exp(),
            _ => 1.0,
        };
        let eased = share < 0.99;
        if eased {
            gl.enable(glow::BLEND);
            gl.blend_func(glow::CONSTANT_ALPHA, glow::ONE_MINUS_CONSTANT_ALPHA);
            gl.blend_color(0.0, 0.0, 0.0, share);
        }
        self.pass(gl, &self.reduce, &self.picture, &self.levels[0], &u);
        gl.disable(glow::BLEND);
        for i in 1..4 {
            let (from, to) = (&self.levels[i - 1], &self.levels[i]);
            self.pass(gl, &self.down, from, to, &texels(from, to));
        }
        let (from, to) = (&self.levels[3], &self.levels[2]);
        self.pass(gl, &self.up, from, to, &texels(from, to));

        let (from, to) = (&self.levels[2], &self.soft);
        self.pass(gl, &self.up, from, to, &texels(from, to));

        self.eased = eased;
        (self.blurred, self.lit) = (true, false);
        self.blurred_at = Some(Instant::now());
        Ok(())
    }

    unsafe fn pass(&self, gl: &glow::Context, program: &Program, from: &Target, to: &Target, u: &[f32]) {
        gl.bind_framebuffer(glow::FRAMEBUFFER, Some(to.framebuffer));
        gl.viewport(0, 0, to.size[0], to.size[1]);
        self.fill(gl, program, from, from, u);
    }

    /// Run a shader over the whole viewport.
    unsafe fn fill(&self, gl: &glow::Context, program: &Program, image: &Target, other: &Target, u: &[f32]) {
        self.fill_with(gl, program, image.texture, other.texture, u);
    }

    unsafe fn fill_with(&self, gl: &glow::Context, program: &Program, image: glow::Texture, other: glow::Texture, u: &[f32]) {
        gl.use_program(Some(program.id));
        gl.uniform_4_f32_slice(program.u.as_ref(), u);
        gl.active_texture(glow::TEXTURE1);
        gl.bind_texture(glow::TEXTURE_2D, Some(other));
        gl.active_texture(glow::TEXTURE0);
        gl.bind_texture(glow::TEXTURE_2D, Some(image));
        gl.bind_vertex_array(Some(self.vao));
        gl.draw_arrays(glow::TRIANGLES, 0, 3);
    }

    unsafe fn delete(&self, gl: &glow::Context) {
        for program in [&self.reduce, &self.down, &self.up, &self.show, &self.glass, &self.take, &self.mix, &self.room] {
            gl.delete_program(program.id);
        }
        let lamp = self.lamp.iter().flat_map(|lamp| lamp.levels.iter().chain(&lamp.ends));
        for target in self.levels.iter().chain([&self.picture, &self.soft]).chain(lamp) {
            gl.delete_framebuffer(target.framebuffer);
            gl.delete_texture(target.texture);
        }
        gl.delete_vertex_array(self.vao);
    }
}

fn texels(from: &Target, to: &Target) -> [f32; 4] {
    [1.0 / to.size[0] as f32, 1.0 / to.size[1] as f32, 1.0 / from.size[0] as f32, 1.0 / from.size[1] as f32]
}

/// mpv wants OpenGL's defaults (render_gl.h), but egui paints with blending on, and mpv's first pass would inherit it.
pub unsafe fn to_defaults(gl: &glow::Context) {
    gl.disable(glow::BLEND);
    gl.disable(glow::SCISSOR_TEST);
    gl.use_program(None);
    gl.bind_vertex_array(None);
    gl.bind_buffer(glow::ARRAY_BUFFER, None);
    gl.active_texture(glow::TEXTURE0);
    gl.bind_texture(glow::TEXTURE_2D, None);
    gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 4);
}

/// Where mpv puts a video of this size in the window: left, top, width and height in pixels, worked out as its aspect.c
/// does. One pixel in from each bar, so light laid on the bars never leaves a dark seam. The whole window when there are
/// no bars to speak of, or the size isn't known.
fn picture_area([w, h]: [i32; 2], video: Option<[i32; 2]>) -> [i32; 4] {
    let whole = [0, 0, w, h];
    let Some([vw, vh]) = video.filter(|v| v[0] > 0 && v[1] > 0) else { return whole };
    let (vw, vh) = (vw as f32, vh as f32);
    let (mut pw, mut ph) = (w, (w as f32 / vw * vh) as i32);
    if ph > h {
        (pw, ph) = ((h as f32 / vh * vw) as i32, h);
    }
    if (w - pw <= 2 && h - ph <= 2) || pw < 16 || ph < 16 {
        return whole;
    }
    let (x, y) = ((w - pw) / 2, (h - ph) / 2);
    let (dx, dy) = (i32::from(x > 0), i32::from(y > 0));
    [x + dx, y + dy, pw - 2 * dx, ph - 2 * dy]
}

/// What a shader begins with, in OpenGL and in OpenGL ES.
const CORE: &str = "#version 330 core
";
const ES: &str = "#version 300 es
precision highp float;
precision highp sampler2D;
";

const VERTEX: &str = "
void main() {
    vec2 corner = vec2((gl_VertexID << 1) & 2, gl_VertexID & 2);
    gl_Position = vec4(corner * 2.0 - 1.0, 0.0, 1.0);
}
";

/// Before every fragment shader. Colours stay in sRGB throughout, like egui's.
const COMMON: &str = "
uniform sampler2D image;
uniform sampler2D other;
uniform vec4 u[7];
out vec4 color;
const vec3 LUMA = vec3(0.2126, 0.7152, 0.0722);
float grain(vec2 p) { return fract(52.9829189 * fract(dot(p, vec2(0.06711056, 0.00583715)))) - 0.5; }
vec3 boost(vec3 c, float by) { return clamp(mix(vec3(dot(c, LUMA)), c, by), 0.0, 1.0); }
";

const REDUCE: &str = "
// u[0]: the video in texels of image: x, y, width, height; u[1]: size of this level, reads a side; u[2]: 1 / size of image
void main() {
    vec2 cell = u[0].zw / u[1].xy, from = u[0].xy + (gl_FragCoord.xy - 0.5) * cell;
    vec2 low = u[0].xy + 1.0, high = u[0].xy + u[0].zw - 1.0;
    vec3 sum = vec3(0.0);
    for (float y = 0.5; y < u[1].z; y += 1.0) {
        for (float x = 0.5; x < u[1].z; x += 1.0) {
            sum += textureLod(image, clamp(from + vec2(x, y) * cell / u[1].z, low, high) * u[2].xy, 0.0).rgb;
        }
    }
    color = vec4(sum / (u[1].z * u[1].z), 1.0);
}
";

const DOWN: &str = "
// u[0]: 1 / size of this level, 1 / size of image
void main() {
    vec2 at = gl_FragCoord.xy * u[0].xy, d = u[0].zw;
    vec3 sum = textureLod(image, at, 0.0).rgb * 4.0;
    sum += textureLod(image, at + vec2(-d.x, -d.y), 0.0).rgb + textureLod(image, at + vec2(d.x, -d.y), 0.0).rgb;
    sum += textureLod(image, at + vec2(-d.x, d.y), 0.0).rgb + textureLod(image, at + vec2(d.x, d.y), 0.0).rgb;
    color = vec4(sum / 8.0, 1.0);
}
";

const UP: &str = "
// u[0]: 1 / size of this level, 1 / size of image
void main() {
    vec2 at = gl_FragCoord.xy * u[0].xy, d = u[0].zw * 0.5;
    vec3 sum = textureLod(image, at + vec2(-d.x, -d.y), 0.0).rgb + textureLod(image, at + vec2(d.x, -d.y), 0.0).rgb;
    sum += textureLod(image, at + vec2(-d.x, d.y), 0.0).rgb + textureLod(image, at + vec2(d.x, d.y), 0.0).rgb;
    sum *= 2.0;
    sum += textureLod(image, at - vec2(2.0 * d.x, 0.0), 0.0).rgb + textureLod(image, at + vec2(2.0 * d.x, 0.0), 0.0).rgb;
    sum += textureLod(image, at - vec2(0.0, 2.0 * d.y), 0.0).rgb + textureLod(image, at + vec2(0.0, 2.0 * d.y), 0.0).rgb;
    color = vec4(sum / 12.0, 1.0);
}
";

const SHOW: &str = "
// u[0]: the video in the window, from the bottom left; u[1]: the widest bar, how brightly the bars are lit
void main() {
    vec2 p = gl_FragCoord.xy, q = clamp(p, u[0].xy, u[0].xy + u[0].zw), off = abs(p - q);
    float away = max(off.x, off.y) / u[1].x;
    vec3 c = texelFetch(image, ivec2(p), 0).rgb;
    if (u[1].y > 0.0 && away > 0.0) {
        // mirrored and squeezed: a point in a bar shows what lies 0.6 times as deep in the picture
        vec3 glow = boost(textureLod(other, (q + (q - p) * 0.6 - u[0].xy) / u[0].zw, 0.0).rgb, 1.35);
        glow = glow * mix(0.10, 0.42, (1.0 - away) * (1.0 - away)) + grain(p) / 255.0;
        // the brighter of the two, so subtitles that mpv puts in the bars stay as they are
        c = max(c, glow * u[1].y);
    }
    color = vec4(c, 1.0);
}
";

const GLASS: &str = "
// u[0]: the panel: left, top, right, bottom; u[1]: corner radius, hairline, opacity, how much what is behind is dimmed
// u[2]: the video: left, top, width, height; u[3]: window height, then the shadow: sigma, drop, strength
// u[4]: tint, its share; u[5]: saturation, squeeze, grain, 1 / spill; u[6]: the share of the sharper picture
float cover(float d) { return clamp(0.5 - d, 0.0, 1.0); }
vec4 bell(vec4 x) {
    // the error function, to 0.0005
    vec4 a = abs(x), t = 1.0 + (0.278393 + (0.230389 + 0.078108 * a * a) * a) * a;
    t *= t;
    return sign(x) * (1.0 - 1.0 / (t * t));
}
void main() {
    vec2 p = vec2(gl_FragCoord.x, u[3].x - gl_FragCoord.y);
    vec2 from = p - (u[0].xy + u[0].zw) * 0.5, q = abs(from) - (u[0].zw - u[0].xy) * 0.5 + u[1].x;
    // distance to the panel's edge, negative inside
    float d = min(max(q.x, q.y), 0.0) + length(max(q, 0.0)) - u[1].x;
    float inside = cover(d), shadow = 0.0;
    vec3 c = vec3(0.0);
    if (inside > 0.0) {
        vec2 at = clamp((p - u[2].xy) / u[2].zw, 0.0, 1.0), out_by = max(max(u[2].xy - p, p - u[2].xy - u[2].zw), 0.0);
        at.y = 1.0 - at.y;
        float away = max(out_by.x, out_by.y) * u[5].w;
        c = textureLod(image, at, 0.0).rgb;
        if (u[6].x > 0.0) {
            // four reads, or its texels would be seen
            vec2 texel = 0.5 / vec2(textureSize(other, 0));
            vec3 near = textureLod(other, at + texel, 0.0).rgb + textureLod(other, at - texel, 0.0).rgb;
            near += textureLod(other, at + vec2(texel.x, -texel.y), 0.0).rgb + textureLod(other, at + vec2(-texel.x, texel.y), 0.0).rgb;
            // over the black bars it would be nothing but stripes
            c = mix(c, near * 0.25, u[6].x * exp(-8.0 * away));
        }
        c *= (1.0 - u[1].w) * exp(-away);
        c = boost(c, u[5].x);
        c = mix(c / (1.0 + u[5].y * dot(c, LUMA)), u[4].rgb, u[4].a);
        // a hairline of light just inside the edge, brightest on top
        vec2 n = q.x > 0.0 && q.y > 0.0 ? normalize(q) : (q.x > q.y ? vec2(1.0, 0.0) : vec2(0.0, 1.0));
        float up = -n.y * sign(from.y), light = up > 0.0 ? mix(0.13, 0.26, up) : mix(0.13, 0.05, -up);
        c = mix(c, vec3(1.0), light * (inside - cover(d + u[1].y)));
        c += grain(p - u[0].xy) * u[5].z;
    }
    if (inside < 1.0) {
        // the panel's box blurred by a Gaussian, exactly; and a thin dark line that holds the edge on bright pictures
        vec4 e = bell((vec4(p, p) - u[0] - vec4(0.0, u[3].z, 0.0, u[3].z)) * (0.70710678 / u[3].y));
        shadow = max(u[3].w * 0.25 * (e.x - e.z) * (e.y - e.w), 0.30 * cover(d - u[1].y));
    }
    color = vec4(c * inside, inside + shadow * (1.0 - inside)) * u[1].z;
}
";

const TAKE: &str = "
// u[0].xy: 1 / size of this level. image is one of egui's textures, which begin at the top
void main() {
    vec2 at = gl_FragCoord.xy * u[0].xy;
    color = vec4(textureLod(image, vec2(at.x, 1.0 - at.y), 0.0).rgb, 1.0);
}
";

const MIX: &str = "
// u[0]: 1 / size of this level, the share of other
void main() {
    vec2 at = gl_FragCoord.xy * u[0].xy;
    color = vec4(mix(textureLod(image, at, 0.0).rgb, textureLod(other, at, 0.0).rgb, u[0].z), 1.0);
}
";

const ROOM: &str = "
// u[0]: the window's width and height, where the ground begins to go and where it is gone; u[1]: its colour in the dark
// u[2]: how much light there is at the top and at the foot, saturation, squeeze
void main() {
    vec2 p = vec2(gl_FragCoord.x, u[0].y - gl_FragCoord.y), at = p / u[0].xy;
    vec3 c = boost(textureLod(image, vec2(at.x, 1.0 - at.y), 0.0).rgb, u[2].z);
    // a strong blue or red is bright too, whatever its luminance says
    c /= 1.0 + u[2].w * max(dot(c, LUMA), 0.6 * max(c.r, max(c.g, c.b)));
    c = u[1].rgb + c * mix(u[2].x, u[2].y, smoothstep(0.0, 1.0, at.y)) + grain(p) / 255.0;
    float a = 1.0 - smoothstep(u[0].z, u[0].w, p.y);
    color = vec4(c * a, a);
}
";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_picture_like_mpv() {
        let hd = Some([1920, 1080]);
        assert_eq!(picture_area([960, 540], hd), [0, 0, 960, 540]);
        // a pixel or two over is not a bar
        assert_eq!(picture_area([961, 541], hd), [0, 0, 961, 541]);
        assert_eq!(picture_area([1140, 540], hd), [91, 0, 958, 540]);
        assert_eq!(picture_area([2560, 1440], Some([2560, 1072])), [0, 185, 2560, 1070]);
        assert_eq!(picture_area([960, 540], None), [0, 0, 960, 540]);
    }

    /// How text of this colour stands out on this ground, as a ratio.
    fn contrast(text: egui::Color32, ground: [f32; 3]) -> f32 {
        let linear = |v: f32| if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) };
        let bright = |[r, g, b]: [f32; 3]| 0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b);
        let [r, g, b, _] = text.to_normalized_gamma_f32();
        (bright([r, g, b]) + 0.05) / (bright(ground) + 0.05)
    }

    fn luma([r, g, b]: [f32; 3]) -> f32 {
        0.2126 * r + 0.7152 * g + 0.0722 * b
    }

    fn boosted(c: [f32; 3], by: f32) -> [f32; 3] {
        c.map(|v| (luma(c) + (v - luma(c)) * by).clamp(0.0, 1.0))
    }

    /// Over what the shaders make of a picture that is all of one colour; on the page at the top of the window.
    #[test]
    fn text_can_be_read_however_clear_the_glass_is() {
        let steps = || (0..=8).map(|i| i as f32 / 8.0);
        let colours: Vec<[f32; 3]> = steps().flat_map(|r| steps().flat_map(move |g| steps().map(move |b| [r, g, b]))).collect();
        for clear in (0..=20).map(|i| i as f32 / 20.0) {
            let [top, _, by, squeeze] = between(LIGHT, clear);
            let page = theme::PAGE.to_normalized_gamma_f32();
            let room = |c: &[f32; 3]| {
                let c = boosted(*c, by);
                let held = 1.0 + squeeze * luma(c).max(0.6 * c[0].max(c[1]).max(c[2]));
                contrast(theme::T3, std::array::from_fn(|i| page[i] + c[i] / held * top))
            };
            let [r, g, b, share] = between(TINT, clear);
            let pane = |c: &[f32; 3]| {
                let c = boosted(*c, SATURATION);
                let held = 1.0 + between(SQUEEZE, clear)[0] * luma(c);
                let ground = std::array::from_fn(|i| c[i] / held + ([r, g, b][i] - c[i] / held) * share);
                // the white text stands out more than this
                contrast(theme::T2, ground)
            };
            let least = |all: &dyn Fn(&[f32; 3]) -> f32| colours.iter().map(all).fold(f32::MAX, f32::min);
            let (room, pane) = (least(&room), least(&pane));
            let enough = if clear > 0.5 { [3.5, 3.4] } else { [4.3, 5.0] };
            assert!(room > enough[0] && pane > enough[1], "{clear}: {room} on the page, {pane} on a pane");
        }
        // the usual look is the one in the middle, and with none of it there is nothing to see through
        assert_eq!((between(LIGHT, 0.5), between(TINT, 0.5), between(TINT, 0.0)[3]), (LIGHT[1], TINT[1], 1.0));
    }
}
