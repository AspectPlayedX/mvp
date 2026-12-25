//! The slice of libmpv's C interface used here (client.h, render.h and render_gl.h of mpv 0.41).
//! On Windows linked with raw-dylib, so building needs no import library; libmpv-2.dll must sit next to the exe at run time.
//! Elsewhere it is the system's own.

use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::ptr;

#[repr(C)]
pub struct Handle(c_void);
#[repr(C)]
pub struct RenderContext(c_void);

#[repr(C)]
pub struct RenderParam {
    pub kind: c_int,
    pub data: *mut c_void,
}

impl RenderParam {
    pub const END: RenderParam = RenderParam { kind: 0, data: ptr::null_mut() };

    pub fn new<T>(kind: c_int, data: *const T) -> RenderParam {
        RenderParam { kind, data: data as *mut c_void }
    }
}

#[repr(C)]
pub struct OpenGlInitParams {
    pub get_proc_address: extern "C" fn(*mut c_void, *const c_char) -> *mut c_void,
    pub get_proc_address_ctx: *mut c_void,
}

#[repr(C)]
pub struct OpenGlFbo {
    pub fbo: c_int,
    pub w: c_int,
    pub h: c_int,
    pub internal_format: c_int,
}

#[repr(C)]
pub struct RawEvent {
    pub event_id: c_int,
    pub error: c_int,
    pub reply_userdata: u64,
    pub data: *mut c_void,
}

/// mpv_render_frame_info
#[repr(C)]
#[derive(Default)]
pub struct FrameInfo {
    pub flags: u64,
    pub target_time: i64,
}

/// There is a picture that hasn't been drawn, and it is the one before or a second go at that.
pub const FRAME_PRESENT: u64 = 1;
pub const FRAME_REDRAW: u64 = 2;
pub const FRAME_REPEAT: u64 = 4;

/// The start of mpv_event_end_file; the playlist fields after it are of no use here.
#[repr(C)]
pub struct RawEndFile {
    pub reason: c_int,
    pub error: c_int,
}

/// mpv_event_hook
#[repr(C)]
pub struct RawHook {
    pub name: *const c_char,
    pub id: u64,
}

#[repr(C)]
pub struct RawProperty {
    pub name: *const c_char,
    pub format: c_int,
    pub data: *mut c_void,
}

pub const FORMAT_STRING: c_int = 1;
pub const FORMAT_FLAG: c_int = 3;
pub const FORMAT_DOUBLE: c_int = 5;

pub const EVENT_NONE: c_int = 0;
pub const EVENT_SHUTDOWN: c_int = 1;
pub const EVENT_SET_PROPERTY_REPLY: c_int = 4;
pub const EVENT_COMMAND_REPLY: c_int = 5;
pub const EVENT_START_FILE: c_int = 6;
pub const EVENT_END_FILE: c_int = 7;
pub const EVENT_FILE_LOADED: c_int = 8;
pub const EVENT_SEEK: c_int = 20;
pub const EVENT_PLAYBACK_RESTART: c_int = 21;
pub const EVENT_PROPERTY_CHANGE: c_int = 22;
pub const EVENT_HOOK: c_int = 25;

pub const END_FILE_REASON_ERROR: c_int = 4;

pub const ERROR_LOADING_FAILED: c_int = -13;
pub const ERROR_NOTHING_TO_PLAY: c_int = -16;
pub const ERROR_UNKNOWN_FORMAT: c_int = -17;

pub const RENDER_PARAM_API_TYPE: c_int = 1;
pub const RENDER_PARAM_OPENGL_INIT_PARAMS: c_int = 2;
pub const RENDER_PARAM_OPENGL_FBO: c_int = 3;
pub const RENDER_PARAM_FLIP_Y: c_int = 4;
#[cfg(target_os = "linux")]
pub const RENDER_PARAM_X11_DISPLAY: c_int = 8;
#[cfg(target_os = "linux")]
pub const RENDER_PARAM_WL_DISPLAY: c_int = 9;
pub const RENDER_PARAM_NEXT_FRAME_INFO: c_int = 11;
pub const RENDER_PARAM_BLOCK_FOR_TARGET_TIME: c_int = 12;
pub const RENDER_PARAM_SKIP_RENDERING: c_int = 13;
pub const RENDER_PARAM_SW_SIZE: c_int = 17;
pub const RENDER_PARAM_SW_FORMAT: c_int = 18;
pub const RENDER_PARAM_SW_STRIDE: c_int = 19;
pub const RENDER_PARAM_SW_POINTER: c_int = 20;

/// mpv_render_context_update: there is a new picture to draw.
pub const RENDER_UPDATE_FRAME: u64 = 1;

#[cfg_attr(windows, link(name = "libmpv-2", kind = "raw-dylib"))]
#[cfg_attr(not(windows), link(name = "mpv"))]
extern "C" {
    pub fn mpv_create() -> *mut Handle;
    pub fn mpv_initialize(ctx: *mut Handle) -> c_int;
    pub fn mpv_terminate_destroy(ctx: *mut Handle);
    pub fn mpv_set_option_string(ctx: *mut Handle, name: *const c_char, data: *const c_char) -> c_int;
    pub fn mpv_command(ctx: *mut Handle, args: *mut *const c_char) -> c_int;
    pub fn mpv_command_async(ctx: *mut Handle, reply: u64, args: *mut *const c_char) -> c_int;
    pub fn mpv_get_property(ctx: *mut Handle, name: *const c_char, format: c_int, data: *mut c_void) -> c_int;
    pub fn mpv_set_property_string(ctx: *mut Handle, name: *const c_char, data: *const c_char) -> c_int;
    pub fn mpv_set_property_async(ctx: *mut Handle, reply: u64, name: *const c_char, format: c_int, data: *mut c_void) -> c_int;
    pub fn mpv_observe_property(ctx: *mut Handle, reply: u64, name: *const c_char, format: c_int) -> c_int;
    pub fn mpv_hook_add(ctx: *mut Handle, reply: u64, name: *const c_char, priority: c_int) -> c_int;
    pub fn mpv_hook_continue(ctx: *mut Handle, id: u64) -> c_int;
    pub fn mpv_wait_event(ctx: *mut Handle, timeout: f64) -> *mut RawEvent;
    pub fn mpv_wakeup(ctx: *mut Handle);
    pub fn mpv_error_string(error: c_int) -> *const c_char;
    pub fn mpv_free(data: *mut c_void);
    pub fn mpv_render_context_create(res: *mut *mut RenderContext, mpv: *mut Handle, params: *mut RenderParam) -> c_int;
    pub fn mpv_render_context_set_update_callback(ctx: *mut RenderContext, cb: extern "C" fn(*mut c_void), d: *mut c_void);
    pub fn mpv_render_context_update(ctx: *mut RenderContext) -> u64;
    pub fn mpv_render_context_render(ctx: *mut RenderContext, params: *mut RenderParam) -> c_int;
    pub fn mpv_render_context_get_info(ctx: *mut RenderContext, param: RenderParam) -> c_int;
    pub fn mpv_render_context_free(ctx: *mut RenderContext);
}

pub fn error_text(code: c_int) -> String {
    unsafe { CStr::from_ptr(mpv_error_string(code)).to_string_lossy().into_owned() }
}

pub fn check(code: c_int, what: &str) -> Result<(), String> {
    if code < 0 {
        Err(format!("{what}: {}", error_text(code)))
    } else {
        Ok(())
    }
}

pub fn cstr(s: &str) -> CString {
    // interior NULs cannot reach mpv; drop them rather than fail
    CString::new(s.replace('\0', "")).unwrap_or_default()
}

/// Call `f` with the arguments as the NULL-ended list mpv wants. mpv copies them before `f` returns.
pub fn with_args(args: &[&str], f: impl FnOnce(*mut *const c_char) -> c_int) -> c_int {
    let owned: Vec<CString> = args.iter().map(|a| cstr(a)).collect();
    let mut ptrs: Vec<*const c_char> = owned.iter().map(|c| c.as_ptr()).collect();
    ptrs.push(ptr::null());
    f(ptrs.as_mut_ptr())
}

/// Have mpv open a file at this point, with options for it alone.
pub fn load(url: &str, options: &str, mut ask: impl FnMut(*mut *const c_char) -> c_int) {
    // before 0.38 there was no place in the list to give
    if with_args(&["loadfile", url, "replace", "-1", options], &mut ask) < 0 {
        with_args(&["loadfile", url, "replace", options], &mut ask);
    }
}

/// Read a number, waiting for mpv's playback thread if it is busy.
///
/// # Safety
/// `handle` must be a live mpv handle.
pub unsafe fn get_f64(handle: *mut Handle, name: &str) -> Option<f64> {
    let mut v = 0.0f64;
    let r = mpv_get_property(handle, cstr(name).as_ptr(), FORMAT_DOUBLE, (&raw mut v).cast());
    (r >= 0 && v.is_finite()).then_some(v)
}
