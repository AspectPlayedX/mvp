//! The slice of libmpv the player needs: a handle, a few commands and properties, and the OpenGL render API.
//! Linked with raw-dylib, so building needs no import library; libmpv-2.dll must sit next to the exe at run time.

use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::ptr;
use std::sync::atomic::{AtomicPtr, Ordering};
use std::sync::Arc;

use eframe::egui;

#[repr(C)]
struct Handle(c_void);
#[repr(C)]
struct RenderContext(c_void);

#[repr(C)]
struct RenderParam {
    kind: c_int,
    data: *mut c_void,
}

#[repr(C)]
struct OpenGlInitParams {
    get_proc_address: extern "C" fn(*mut c_void, *const c_char) -> *mut c_void,
    get_proc_address_ctx: *mut c_void,
}

#[repr(C)]
struct OpenGlFbo {
    fbo: c_int,
    w: c_int,
    h: c_int,
    internal_format: c_int,
}

#[repr(C)]
struct RawEvent {
    event_id: c_int,
    error: c_int,
    reply_userdata: u64,
    data: *mut c_void,
}

#[repr(C)]
struct RawEndFile {
    reason: c_int,
    error: c_int,
}

const FORMAT_STRING: c_int = 1;
const FORMAT_FLAG: c_int = 3;
const FORMAT_DOUBLE: c_int = 5;

const EVENT_NONE: c_int = 0;
const EVENT_END_FILE: c_int = 7;
const EVENT_FILE_LOADED: c_int = 8;
const END_FILE_REASON_ERROR: c_int = 4;

const RENDER_PARAM_API_TYPE: c_int = 1;
const RENDER_PARAM_OPENGL_INIT_PARAMS: c_int = 2;
const RENDER_PARAM_OPENGL_FBO: c_int = 3;
const RENDER_PARAM_FLIP_Y: c_int = 4;
const RENDER_PARAM_BLOCK_FOR_TARGET_TIME: c_int = 12;

#[link(name = "libmpv-2", kind = "raw-dylib")]
extern "C" {
    fn mpv_create() -> *mut Handle;
    fn mpv_initialize(ctx: *mut Handle) -> c_int;
    fn mpv_terminate_destroy(ctx: *mut Handle);
    fn mpv_set_option_string(ctx: *mut Handle, name: *const c_char, data: *const c_char) -> c_int;
    fn mpv_command(ctx: *mut Handle, args: *mut *const c_char) -> c_int;
    fn mpv_get_property(ctx: *mut Handle, name: *const c_char, format: c_int, data: *mut c_void) -> c_int;
    fn mpv_set_property(ctx: *mut Handle, name: *const c_char, format: c_int, data: *mut c_void) -> c_int;
    fn mpv_wait_event(ctx: *mut Handle, timeout: f64) -> *mut RawEvent;
    fn mpv_set_wakeup_callback(ctx: *mut Handle, cb: extern "C" fn(*mut c_void), d: *mut c_void);
    fn mpv_error_string(error: c_int) -> *const c_char;
    fn mpv_free(data: *mut c_void);
    fn mpv_render_context_create(res: *mut *mut RenderContext, mpv: *mut Handle, params: *mut RenderParam) -> c_int;
    fn mpv_render_context_set_update_callback(ctx: *mut RenderContext, cb: extern "C" fn(*mut c_void), d: *mut c_void);
    fn mpv_render_context_update(ctx: *mut RenderContext) -> u64;
    fn mpv_render_context_render(ctx: *mut RenderContext, params: *mut RenderParam) -> c_int;
    fn mpv_render_context_free(ctx: *mut RenderContext);
}

// OpenGL function lookup for mpv's renderer. eframe uses WGL on Windows, where core 1.1 functions only come from
// opengl32.dll and everything newer only from wglGetProcAddress.
#[link(name = "opengl32", kind = "raw-dylib")]
extern "system" {
    fn wglGetProcAddress(name: *const c_char) -> *mut c_void;
}
#[link(name = "kernel32", kind = "raw-dylib")]
extern "system" {
    fn GetModuleHandleA(name: *const c_char) -> *mut c_void;
    fn GetProcAddress(module: *mut c_void, name: *const c_char) -> *mut c_void;
}

extern "C" fn get_proc_address(_ctx: *mut c_void, name: *const c_char) -> *mut c_void {
    unsafe {
        let p = wglGetProcAddress(name);
        // wglGetProcAddress signals failure with 0, 1, 2, 3 or -1
        if !matches!(p as isize, -1..=3) {
            return p;
        }
        GetProcAddress(GetModuleHandleA(c"opengl32.dll".as_ptr()), name)
    }
}

extern "C" fn repaint(ctx: *mut c_void) {
    // Called from mpv's threads; request_repaint is thread-safe and is all we do here.
    unsafe { (*(ctx as *const egui::Context)).request_repaint() }
}

fn error_text(code: c_int) -> String {
    unsafe { CStr::from_ptr(mpv_error_string(code)).to_string_lossy().into_owned() }
}

fn check(code: c_int, what: &str) -> Result<(), String> {
    if code < 0 {
        Err(format!("{what}: {}", error_text(code)))
    } else {
        Ok(())
    }
}

fn cstr(s: &str) -> CString {
    // interior NULs cannot reach mpv; drop them rather than fail
    CString::new(s.replace('\0', "")).unwrap_or_default()
}

pub enum Event {
    FileLoaded,
    /// playback stopped because the file could not be played
    Failed(String),
}

/// The OpenGL renderer, shared with egui's paint callback. Freed once, on exit, while the GL context is current.
pub struct Renderer(AtomicPtr<RenderContext>);

impl Renderer {
    /// Draw the current video frame over the whole default framebuffer.
    pub fn draw(&self, width: i32, height: i32) {
        let ctx = self.0.load(Ordering::Acquire);
        if ctx.is_null() {
            return;
        }
        let mut fbo = OpenGlFbo { fbo: 0, w: width, h: height, internal_format: 0 };
        let mut flip: c_int = 1;
        let mut block: c_int = 0; // never stall the UI thread waiting for a frame's display time
        let mut params = [
            RenderParam { kind: RENDER_PARAM_OPENGL_FBO, data: (&raw mut fbo).cast() },
            RenderParam { kind: RENDER_PARAM_FLIP_Y, data: (&raw mut flip).cast() },
            RenderParam { kind: RENDER_PARAM_BLOCK_FOR_TARGET_TIME, data: (&raw mut block).cast() },
            RenderParam { kind: 0, data: ptr::null_mut() },
        ];
        unsafe {
            mpv_render_context_update(ctx);
            mpv_render_context_render(ctx, params.as_mut_ptr());
        }
    }

    fn free(&self) {
        let ctx = self.0.swap(ptr::null_mut(), Ordering::AcqRel);
        if !ctx.is_null() {
            unsafe { mpv_render_context_free(ctx) }
        }
    }
}

// SAFETY: the render context is only used on the GUI thread (paint callback and on_exit); mpv allows that.
unsafe impl Send for Renderer {}
unsafe impl Sync for Renderer {}

pub struct Mpv {
    handle: *mut Handle,
    renderer: Arc<Renderer>,
    // kept alive for the callbacks, which hold raw pointers to them
    _wakeup_ctx: Box<egui::Context>,
    _render_ctx: Box<egui::Context>,
}

impl Mpv {
    /// Must be called with the GL context current (eframe's creation callback).
    pub fn new(egui_ctx: &egui::Context) -> Result<Self, String> {
        let handle = unsafe { mpv_create() };
        if handle.is_null() {
            return Err("could not create mpv".into());
        }
        let mpv = Mpv {
            handle,
            renderer: Arc::new(Renderer(AtomicPtr::new(ptr::null_mut()))),
            _wakeup_ctx: Box::new(egui_ctx.clone()),
            _render_ctx: Box::new(egui_ctx.clone()),
        };
        for (name, value) in [
            ("vo", "libmpv"),
            ("hwdec", "auto-safe"),
            ("keep-open", "yes"),
            ("idle", "yes"),
            ("input-default-bindings", "no"),
        ] {
            check(unsafe { mpv_set_option_string(handle, cstr(name).as_ptr(), cstr(value).as_ptr()) }, name)?;
        }
        check(unsafe { mpv_initialize(handle) }, "initialize")?;

        let mut init = OpenGlInitParams { get_proc_address, get_proc_address_ctx: ptr::null_mut() };
        let mut params = [
            RenderParam { kind: RENDER_PARAM_API_TYPE, data: c"opengl".as_ptr() as *mut c_void },
            RenderParam { kind: RENDER_PARAM_OPENGL_INIT_PARAMS, data: (&raw mut init).cast() },
            RenderParam { kind: 0, data: ptr::null_mut() },
        ];
        let mut ctx = ptr::null_mut();
        check(unsafe { mpv_render_context_create(&mut ctx, handle, params.as_mut_ptr()) }, "OpenGL renderer")?;
        mpv.renderer.0.store(ctx, Ordering::Release);
        unsafe {
            let render_ctx = &*mpv._render_ctx as *const egui::Context as *mut c_void;
            mpv_render_context_set_update_callback(ctx, repaint, render_ctx);
            let wakeup_ctx = &*mpv._wakeup_ctx as *const egui::Context as *mut c_void;
            mpv_set_wakeup_callback(handle, repaint, wakeup_ctx);
        }
        Ok(mpv)
    }

    pub fn renderer(&self) -> Arc<Renderer> {
        Arc::clone(&self.renderer)
    }

    /// Free the renderer. Call while the GL context is current (eframe's on_exit).
    pub fn free_renderer(&self) {
        self.renderer.free();
    }

    pub fn command(&self, args: &[&str]) {
        let owned: Vec<CString> = args.iter().map(|a| cstr(a)).collect();
        let mut ptrs: Vec<*const c_char> = owned.iter().map(|c| c.as_ptr()).collect();
        ptrs.push(ptr::null());
        unsafe { mpv_command(self.handle, ptrs.as_mut_ptr()) };
    }

    pub fn get_f64(&self, name: &str) -> Option<f64> {
        let mut v = 0.0f64;
        let r = unsafe { mpv_get_property(self.handle, cstr(name).as_ptr(), FORMAT_DOUBLE, (&raw mut v).cast()) };
        (r >= 0).then_some(v)
    }

    pub fn get_flag(&self, name: &str) -> bool {
        let mut v: c_int = 0;
        let r = unsafe { mpv_get_property(self.handle, cstr(name).as_ptr(), FORMAT_FLAG, (&raw mut v).cast()) };
        r >= 0 && v != 0
    }

    pub fn get_string(&self, name: &str) -> Option<String> {
        let mut v: *mut c_char = ptr::null_mut();
        let r = unsafe { mpv_get_property(self.handle, cstr(name).as_ptr(), FORMAT_STRING, (&raw mut v).cast()) };
        if r < 0 || v.is_null() {
            return None;
        }
        let s = unsafe { CStr::from_ptr(v).to_string_lossy().into_owned() };
        unsafe { mpv_free(v.cast()) };
        Some(s)
    }

    pub fn set_f64(&self, name: &str, mut value: f64) {
        unsafe { mpv_set_property(self.handle, cstr(name).as_ptr(), FORMAT_DOUBLE, (&raw mut value).cast()) };
    }

    pub fn set_flag(&self, name: &str, value: bool) {
        let mut v = c_int::from(value);
        unsafe { mpv_set_property(self.handle, cstr(name).as_ptr(), FORMAT_FLAG, (&raw mut v).cast()) };
    }

    /// Everything mpv has queued since the last call. Must be drained regularly or mpv's queue fills up.
    pub fn events(&self) -> Vec<Event> {
        let mut out = Vec::new();
        loop {
            let e = unsafe { &*mpv_wait_event(self.handle, 0.0) };
            match e.event_id {
                EVENT_NONE => break,
                EVENT_FILE_LOADED => out.push(Event::FileLoaded),
                EVENT_END_FILE if !e.data.is_null() => {
                    let end = unsafe { &*(e.data as *const RawEndFile) };
                    if end.reason == END_FILE_REASON_ERROR {
                        out.push(Event::Failed(error_text(end.error)));
                    }
                }
                _ => {}
            }
        }
        out
    }
}

impl Drop for Mpv {
    fn drop(&mut self) {
        // the renderer must go before the core it was made from
        self.renderer.free();
        unsafe { mpv_terminate_destroy(self.handle) };
    }
}
