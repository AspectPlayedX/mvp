//! One player at a time: the first one owns a named pipe, and every later launch sends it the file it was given,
//! brings its window forward and quits.

use std::path::{Path, PathBuf};

/// What a launch turned out to be.
pub enum Launch {
    /// No other player: run, and take files from later launches.
    First(Listener),
    /// Another player has the file now: quit.
    HandedOver,
    /// Another player holds the pipe but can't be reached, e.g. it runs as administrator: open a window anyway
    /// rather than nothing.
    Alone,
}

#[cfg(windows)]
pub use imp::Listener;

#[cfg(windows)]
pub fn start(file: Option<&Path>) -> Launch {
    imp::start_as(&imp::pipe_name(), file)
}

#[cfg(not(windows))]
pub struct Listener;

#[cfg(not(windows))]
impl Listener {
    pub fn listen(self, _window: isize, _on_launch: impl FnMut(Option<PathBuf>) -> bool + Send + 'static) {}
}

#[cfg(not(windows))]
pub fn start(_file: Option<&Path>) -> Launch {
    Launch::Alone
}

/// The other player may have another working folder, so files go by their full path. Anything else (a link) goes as is.
pub fn full_path(file: &Path) -> PathBuf {
    if file.exists() {
        std::path::absolute(file).unwrap_or_else(|_| file.to_path_buf())
    } else {
        file.to_path_buf()
    }
}

#[cfg(windows)]
mod imp {
    use std::ffi::{c_void, OsString};
    use std::fs::{File, OpenOptions};
    use std::io::{self, Read, Write};
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    use std::path::{Path, PathBuf};
    use std::thread;
    use std::time::{Duration, Instant};

    use super::Launch;

    const PIPE_ACCESS_DUPLEX: u32 = 0x3;
    const FILE_FLAG_FIRST_PIPE_INSTANCE: u32 = 0x0008_0000;
    const PIPE_REJECT_REMOTE_CLIENTS: u32 = 0x8;
    const SECURITY_IDENTIFICATION: u32 = 0x0001_0000;
    const INVALID_HANDLE: isize = -1;
    const ERROR_FILE_NOT_FOUND: i32 = 2;
    const ERROR_BROKEN_PIPE: i32 = 109;
    const ERROR_PIPE_BUSY: i32 = 231;
    const ERROR_NO_DATA: i32 = 232;
    const ERROR_PIPE_NOT_CONNECTED: i32 = 233;
    const ERROR_PIPE_CONNECTED: i32 = 535;
    const SW_RESTORE: i32 = 9;

    /// Longest path Windows allows, in bytes of UTF-16.
    const MAX_MESSAGE: usize = 32_768 * 2;
    /// How long to wait for a player that is busy with another launch, or closing. A test may have to share the processor with a
    /// whole build, and waits longer.
    const PATIENCE: Duration = Duration::from_secs(if cfg!(test) { 60 } else { 5 });

    #[link(name = "kernel32", kind = "raw-dylib")]
    extern "system" {
        fn CreateNamedPipeW(name: *const u16, open: u32, mode: u32, instances: u32, out: u32, into: u32, wait: u32, security: *const c_void) -> isize;
        fn ConnectNamedPipe(pipe: *mut c_void, overlapped: *mut c_void) -> i32;
        fn DisconnectNamedPipe(pipe: *mut c_void) -> i32;
        fn GetCurrentProcessId() -> u32;
        fn ProcessIdToSessionId(process: u32, session: *mut u32) -> i32;
    }

    #[link(name = "user32", kind = "raw-dylib")]
    extern "system" {
        fn IsIconic(window: isize) -> i32;
        fn ShowWindowAsync(window: isize, show: i32) -> i32;
        fn SetForegroundWindow(window: isize) -> i32;
    }

    /// One per signed-in session, so two people on one PC each get their own player.
    pub fn pipe_name() -> String {
        let mut session = 0;
        unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut session) };
        format!(r"\\.\pipe\mvp-next-{session}")
    }

    /// The pipe later launches talk to. It is never closed while the player runs, so nobody else can take the name.
    pub struct Listener(File);

    fn create(name: &str) -> io::Result<Listener> {
        let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
        let open = PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE;
        let handle = unsafe { CreateNamedPipeW(wide.as_ptr(), open, PIPE_REJECT_REMOTE_CLIENTS, 1, 64, MAX_MESSAGE as u32, 0, std::ptr::null()) };
        if handle == INVALID_HANDLE {
            return Err(io::Error::last_os_error());
        }
        Ok(Listener(unsafe { File::from_raw_handle(handle as *mut c_void) }))
    }

    impl Listener {
        /// Pass every later launch's file to `on_launch`, on a thread of its own. It answers false when this player is
        /// closing; that launch then waits for the name and opens its own window.
        pub fn listen(self, window: isize, mut on_launch: impl FnMut(Option<PathBuf>) -> bool + Send + 'static) {
            thread::spawn(move || loop {
                let connected = unsafe { ConnectNamedPipe(self.0.as_raw_handle(), std::ptr::null_mut()) } != 0
                    || io::Error::last_os_error().raw_os_error() == Some(ERROR_PIPE_CONNECTED);
                if connected {
                    if let Ok(file) = receive(&self.0) {
                        let answer = if on_launch(file) { window } else { 0 };
                        // sync waits until the other side has read it; disconnecting sooner would throw it away
                        let _ = (&self.0).write_all(&(answer as i64).to_le_bytes()).and_then(|()| self.0.sync_all());
                    }
                } else {
                    thread::sleep(Duration::from_millis(50));
                }
                unsafe { DisconnectNamedPipe(self.0.as_raw_handle()) };
            });
        }
    }

    fn receive(mut pipe: &File) -> io::Result<Option<PathBuf>> {
        let mut length = [0; 4];
        pipe.read_exact(&mut length)?;
        let length = u32::from_le_bytes(length) as usize;
        if length > MAX_MESSAGE || length % 2 != 0 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut bytes = vec![0; length];
        pipe.read_exact(&mut bytes)?;
        let wide: Vec<u16> = bytes.chunks_exact(2).map(|b| u16::from_le_bytes([b[0], b[1]])).collect();
        Ok((!wide.is_empty()).then(|| OsString::from_wide(&wide).into()))
    }

    /// Send the file to the running player. Returns its window, or 0 if it is closing.
    fn send(name: &str, file: Option<&Path>) -> io::Result<isize> {
        let mut pipe = OpenOptions::new().read(true).write(true).security_qos_flags(SECURITY_IDENTIFICATION).open(name)?;
        let path: Vec<u8> = file.map(|f| f.as_os_str().encode_wide().flat_map(u16::to_le_bytes).collect()).unwrap_or_default();
        let mut message = (path.len() as u32).to_le_bytes().to_vec();
        message.extend(path);
        pipe.write_all(&message)?;
        let mut window = [0; 8];
        pipe.read_exact(&mut window)?;
        Ok(i64::from_le_bytes(window) as isize)
    }

    /// This launch was the user's doing, so Windows lets it hand the focus on; the running player couldn't take it.
    fn bring_forward(window: isize) {
        unsafe {
            if IsIconic(window) != 0 {
                ShowWindowAsync(window, SW_RESTORE);
            }
            SetForegroundWindow(window);
        }
    }

    pub fn start_as(name: &str, file: Option<&Path>) -> Launch {
        let file = file.map(super::full_path);
        let began = Instant::now();
        loop {
            if let Ok(listener) = create(name) {
                return Launch::First(listener);
            }
            match send(name, file.as_deref()) {
                Ok(0) => {}
                Ok(window) => {
                    bring_forward(window);
                    return Launch::HandedOver;
                }
                // it is talking to another launch, or has just quit
                Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => {}
                Err(e) if matches!(
                    e.raw_os_error(),
                    Some(ERROR_FILE_NOT_FOUND | ERROR_BROKEN_PIPE | ERROR_PIPE_BUSY | ERROR_NO_DATA | ERROR_PIPE_NOT_CONNECTED)
                ) => {}
                Err(_) => return Launch::Alone,
            }
            if began.elapsed() > PATIENCE {
                return Launch::Alone;
            }
            thread::sleep(Duration::from_millis(30));
        }
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::sync::mpsc;

    /// Not a real window, so bringing it forward does nothing.
    const NO_WINDOW: isize = 0x7fff_fff0;

    fn name(test: &str) -> String {
        format!(r"\\.\pipe\mvp-next-test-{test}-{}", std::process::id())
    }

    #[test]
    fn later_launches_hand_their_file_over() {
        let name = name("hand-over");
        let Launch::First(listener) = imp::start_as(&name, None) else { panic!("the first launch must run") };
        let (tx, rx) = mpsc::channel();
        listener.listen(NO_WINDOW, move |file| tx.send(file).is_ok());

        assert!(matches!(imp::start_as(&name, Some(Path::new("Cargo.toml"))), Launch::HandedOver));
        assert_eq!(rx.recv().unwrap(), Some(std::path::absolute("Cargo.toml").unwrap()));
        assert!(matches!(imp::start_as(&name, Some(Path::new("https://example.com/Ünïcode 日本.mp4"))), Launch::HandedOver));
        assert_eq!(rx.recv().unwrap(), Some(PathBuf::from("https://example.com/Ünïcode 日本.mp4")));
        assert!(matches!(imp::start_as(&name, None), Launch::HandedOver));
        assert_eq!(rx.recv().unwrap(), None);
    }

    #[test]
    fn many_launches_at_once_all_get_through() {
        let name = name("many");
        let Launch::First(listener) = imp::start_as(&name, None) else { panic!("the first launch must run") };
        let launches: Vec<_> = (0..8)
            .map(|i| {
                let name = name.clone();
                std::thread::spawn(move || matches!(imp::start_as(&name, Some(Path::new(&format!("clip {i}.mp4")))), Launch::HandedOver))
            })
            .collect();
        // they start before the first player is ready to listen, as when several files are opened together
        std::thread::sleep(std::time::Duration::from_millis(100));
        let (tx, rx) = mpsc::channel();
        listener.listen(NO_WINDOW, move |file| tx.send(file).is_ok());
        assert!(launches.into_iter().all(|l| l.join().unwrap()));
        let mut got: Vec<PathBuf> = rx.try_iter().flatten().collect();
        got.sort();
        assert_eq!(got, (0..8).map(|i| PathBuf::from(format!("clip {i}.mp4"))).collect::<Vec<_>>());
    }

    #[test]
    fn a_launch_while_the_player_closes_takes_over() {
        let name = name("closing");
        let Launch::First(listener) = imp::start_as(&name, None) else { panic!("the first launch must run") };
        let next = {
            let name = name.clone();
            std::thread::spawn(move || matches!(imp::start_as(&name, None), Launch::First(_)))
        };
        std::thread::sleep(std::time::Duration::from_millis(100));
        drop(listener);
        assert!(next.join().unwrap());
    }
}
