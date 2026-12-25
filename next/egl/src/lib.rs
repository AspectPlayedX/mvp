//! libEGL.dll, the way into ANGLE (see player/src/angle.rs). ANGLE has one of its own, which does nothing but pass every call on to
//! libGLESv2.dll. So does this one, but for a single answer. That it can tell which Direct3D device it draws with
//! (EGL_EXT_device_query) ANGLE says where the specification wants it, among what goes without a display. mpv looks for it among
//! what a display can do, doesn't find it, and has every picture copied by the processor. Here it is said in both places.
#![cfg(windows)]

use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::ptr;
use std::sync::OnceLock;

const EXTENSIONS: c_int = 0x3055;

macro_rules! pass_on {
    ($($name:ident)*) => { concat!($(" /EXPORT:egl", stringify!($name), "=libGLESv2.EGL_", stringify!($name)),*) };
}

/// All of EGL 1.5 but the one function below. Its extensions aren't here: whoever uses those asks `eglGetProcAddress` for them.
const PASSED_ON: &str = pass_on!(
    BindAPI BindTexImage ChooseConfig ClientWaitSync CopyBuffers CreateContext CreateImage CreatePbufferFromClientBuffer
    CreatePbufferSurface CreatePixmapSurface CreatePlatformPixmapSurface CreatePlatformWindowSurface CreateSync CreateWindowSurface
    DestroyContext DestroyImage DestroySurface DestroySync GetConfigAttrib GetConfigs GetCurrentContext GetCurrentDisplay
    GetCurrentSurface GetDisplay GetError GetPlatformDisplay GetProcAddress GetSyncAttrib Initialize MakeCurrent QueryAPI
    QueryContext QuerySurface ReleaseTexImage ReleaseThread SurfaceAttrib SwapBuffers SwapInterval Terminate WaitClient WaitGL
    WaitNative WaitSync
);

/// The linker reads this and leaves it out. It takes no such thing from a build script.
#[used]
#[link_section = ".drectve"]
static FOR_THE_LINKER: [u8; PASSED_ON.len()] = *PASSED_ON.as_bytes().first_chunk().unwrap();

#[link(name = "libGLESv2", kind = "raw-dylib")]
extern "system" {
    fn EGL_QueryString(display: *mut c_void, name: c_int) -> *const c_char;
}

/// # Safety
/// As in EGL's manual: `display` is one that EGL has given out, or null.
#[no_mangle]
pub unsafe extern "system" fn eglQueryString(display: *mut c_void, name: c_int) -> *const c_char {
    // the player has only one display
    static MORE: OnceLock<Option<CString>> = OnceLock::new();
    let said = EGL_QueryString(display, name);
    if display.is_null() || name != EXTENSIONS || said.is_null() {
        return said;
    }
    let more = MORE.get_or_init(|| CString::new([CStr::from_ptr(said).to_bytes(), b" EGL_EXT_device_query"].concat()).ok());
    more.as_ref().map_or(ptr::null(), |more| more.as_ptr())
}
