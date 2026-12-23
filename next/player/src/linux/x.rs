//! The few things to say to an X server, or to the window manager through it, that winit has no words for.

use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::window::Window;
use x11rb::connection::{Connection, RequestConnection};
use x11rb::errors::ReplyError;
use x11rb::properties::{WmSizeHints, WmSizeHintsSpecification};
use x11rb::protocol::screensaver::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{AtomEnum, ClientMessageEvent, ConnectionExt as _, EventMask, PropMode};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

/// Whether there is a server that answers. Behind many a Wayland desktop it is only started by this.
pub fn is_there() -> bool {
    std::env::var_os("DISPLAY").is_some_and(|name| !name.is_empty()) && RustConnection::connect(None).is_ok()
}

pub struct X {
    server: RustConnection,
    root: u32,
    window: u32,
}

impl X {
    /// None on Wayland.
    pub fn of(window: &Window) -> Option<X> {
        let window = match window.window_handle().ok()?.as_raw() {
            RawWindowHandle::Xlib(w) => w.window as u32,
            RawWindowHandle::Xcb(w) => w.window.get(),
            _ => return None,
        };
        let (server, screen) = RustConnection::connect(None).ok()?;
        let root = server.setup().roots.get(screen)?.root;
        Some(X { server, root, window })
    }

    fn atom(&self, name: &str) -> Result<u32, ReplyError> {
        Ok(self.server.intern_atom(false, name.as_bytes())?.reply()?.atom)
    }

    fn numbers(&self, of: u32, name: &str, kind: AtomEnum) -> Option<Vec<u32>> {
        let answer = self.server.get_property(false, of, self.atom(name).ok()?, kind, 0, 4096).ok()?.reply().ok()?;
        let numbers = answer.value32()?.collect();
        Some(numbers)
    }

    /// Whether the window manager has heard of this.
    pub fn knows(&self, what: &str) -> bool {
        self.atom(what).is_ok_and(|what| self.numbers(self.root, "_NET_SUPPORTED", AtomEnum::ATOM).is_some_and(|all| all.contains(&what)))
    }

    /// What panels leave of all screens together, from its left and upper edge.
    pub fn work_area(&self) -> Option<[i32; 4]> {
        match self.numbers(self.root, "_NET_WORKAREA", AtomEnum::CARDINAL)?[..] {
            [x, y, w, h, ..] if w > 0 && h > 0 => Some([x, y, w, h].map(|n| n as i32)),
            _ => None,
        }
    }

    /// For a window that isn't shown yet: it opens at its place, which a window manager would otherwise choose, and maximised if it
    /// was that.
    pub fn arrive(&self, at: Option<(i32, i32)>, maximised: bool) -> Result<(), ReplyError> {
        if let Some((x, y)) = at {
            let mut hints = WmSizeHints::get_normal_hints(&self.server, self.window)?.reply()?.unwrap_or_default();
            hints.position = Some((WmSizeHintsSpecification::UserSpecified, x, y));
            hints.set_normal_hints(&self.server, self.window)?;
        }
        if maximised {
            let states = [self.atom("_NET_WM_STATE_MAXIMIZED_VERT")?, self.atom("_NET_WM_STATE_MAXIMIZED_HORZ")?];
            self.server.change_property32(PropMode::REPLACE, self.window, self.atom("_NET_WM_STATE")?, AtomEnum::ATOM, &states)?;
        }
        // all of it has arrived before winit, which has a line of its own, shows the window
        self.server.sync()
    }

    fn ask(&self, what: &str, data: [u32; 5]) -> Result<(), ReplyError> {
        let message = ClientMessageEvent::new(32, self.window, self.atom(what)?, data);
        self.server.send_event(false, self.root, EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY, message)?;
        Ok(self.server.flush()?)
    }

    /// In front of all others, out of the taskbar if need be. 2 says that the user wants it, as a taskbar does: from a program of
    /// its own accord many window managers take this for a disturbance.
    pub fn come_forward(&self) {
        let _ = self.ask("_NET_ACTIVE_WINDOW", [2, x11rb::CURRENT_TIME, 0, 0, 0]);
    }

    /// The menu the window manager has for every window, where the pointer is.
    pub fn open_menu(&self) -> bool {
        const MENU: &str = "_GTK_SHOW_WINDOW_MENU";
        let at = self.server.query_pointer(self.root).ok().and_then(|asked| asked.reply().ok());
        let Some(at) = at.filter(|_| self.knows(MENU)) else { return false };
        // the button went down over our window, which would keep the menu from getting the pointer
        let _ = self.server.ungrab_pointer(x11rb::CURRENT_TIME);
        self.ask(MENU, [0, at.root_x as u32, at.root_y as u32, 0, 0]).is_ok()
    }

    /// For desktops that leave the screen to the server. Holds for as long as this does.
    pub fn keep_screen_on(&self, on: bool) {
        if self.server.extension_information(screensaver::X11_EXTENSION_NAME).ok().flatten().is_some() {
            let _ = self.server.screensaver_suspend(u32::from(on)).and_then(|_| self.server.flush());
        }
    }
}
