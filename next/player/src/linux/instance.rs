//! One player at a time: the first one owns a socket, and every later launch sends it the file it was given and quits. The first
//! one then brings its window forward.

use std::io::{self, ErrorKind, Read, Write};
use std::os::fd::AsRawFd;
use std::os::linux::net::SocketAddrExt;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::net::{SocketAddr, UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use crate::native::{self, Handle};

/// What a launch turned out to be.
pub enum Launch {
    /// No other player: run, and take files from later launches.
    First(Listener),
    /// Another player has the file now: quit.
    HandedOver,
    /// Somebody holds the name but doesn't answer as a player of this user would: open a window anyway rather than nothing.
    Alone,
}

const MAX_MESSAGE: usize = 64 * 1024;
/// How long to wait for a player that is busy with another launch, or closing. A test may have to share the processor with a
/// whole build, and waits longer.
const PATIENCE: Duration = Duration::from_secs(if cfg!(test) { 60 } else { 5 });

const TAKEN: u8 = 1;
const CLOSING: u8 = 0;

/// The socket later launches talk to. The name goes with the process, whatever becomes of that.
pub struct Listener(UnixListener);

pub fn start(file: Option<&Path>) -> Launch {
    start_as(&name(), file)
}

/// One for each user and each of their desktops. It is no file: names like this one the kernel keeps itself.
fn name() -> String {
    let desktop = ["DISPLAY", "WAYLAND_DISPLAY"].iter().find_map(|var| std::env::var(var).ok().filter(|v| !v.is_empty())).unwrap_or_default();
    format!("mvp-next-{}-{desktop}", unsafe { libc::getuid() })
}

/// The other player may have another working folder, so files go by their full path. Anything else (a link) goes as is.
pub fn full_path(file: &Path) -> PathBuf {
    if file.exists() {
        std::path::absolute(file).unwrap_or_else(|_| file.to_path_buf())
    } else {
        file.to_path_buf()
    }
}

/// Any user of this computer can use such a name: files are only taken from ourselves and only given to ourselves.
fn is_ours(line: &UnixStream) -> bool {
    let mut who = libc::ucred { pid: 0, uid: u32::MAX, gid: 0 };
    let mut size = size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: as much room as it is told there is
    let asked = unsafe { libc::getsockopt(line.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PEERCRED, (&raw mut who).cast(), &mut size) };
    asked == 0 && who.uid == unsafe { libc::getuid() }
}

impl Listener {
    /// Pass every later launch's file to `on_launch`, on a thread of its own, and bring the window forward. It answers false when
    /// this player is closing; that launch then waits for the name and opens its own window.
    pub fn listen(self, window: Handle, mut on_launch: impl FnMut(Option<PathBuf>) -> bool + Send + 'static) {
        thread::spawn(move || {
            for line in self.0.incoming() {
                let Some(mut line) = line.ok().filter(is_ours) else {
                    thread::sleep(Duration::from_millis(1));
                    continue;
                };
                let _ = line.set_read_timeout(Some(PATIENCE));
                if let Ok(file) = receive(&mut line) {
                    let taken = on_launch(file);
                    let _ = line.write_all(&[if taken { TAKEN } else { CLOSING }]);
                    if let Some(window) = window.upgrade().filter(|_| taken) {
                        native::come_forward(&window);
                    }
                }
            }
        });
    }
}

fn receive(line: &mut UnixStream) -> io::Result<Option<PathBuf>> {
    let mut length = [0; 4];
    line.read_exact(&mut length)?;
    let length = u32::from_le_bytes(length) as usize;
    if length > MAX_MESSAGE {
        return Err(ErrorKind::InvalidData.into());
    }
    let mut bytes = vec![0; length];
    line.read_exact(&mut bytes)?;
    Ok((!bytes.is_empty()).then(|| std::ffi::OsString::from_vec(bytes).into()))
}

/// Send the file to the running player. Returns whether it has taken it.
fn send(at: &SocketAddr, file: Option<&Path>) -> io::Result<bool> {
    let mut line = UnixStream::connect_addr(at)?;
    if !is_ours(&line) {
        return Err(ErrorKind::PermissionDenied.into());
    }
    line.set_read_timeout(Some(PATIENCE))?;
    let path = file.map_or(&[][..], |f| f.as_os_str().as_bytes());
    let mut message = (path.len() as u32).to_le_bytes().to_vec();
    message.extend(path);
    line.write_all(&message)?;
    let mut answer = [CLOSING];
    line.read_exact(&mut answer)?;
    Ok(answer[0] == TAKEN)
}

fn start_as(name: &str, file: Option<&Path>) -> Launch {
    let file = file.map(full_path);
    let Ok(at) = SocketAddr::from_abstract_name(name) else { return Launch::Alone };
    let began = Instant::now();
    loop {
        if let Ok(listener) = UnixListener::bind_addr(&at) {
            return Launch::First(Listener(listener));
        }
        match send(&at, file.as_deref()) {
            Ok(true) => return Launch::HandedOver,
            Ok(false) => {}
            // it has just quit
            Err(e) if matches!(e.kind(), ErrorKind::ConnectionRefused | ErrorKind::ConnectionReset | ErrorKind::UnexpectedEof | ErrorKind::BrokenPipe) => {}
            Err(_) => return Launch::Alone,
        }
        if began.elapsed() > PATIENCE {
            return Launch::Alone;
        }
        thread::sleep(Duration::from_millis(30));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    fn name(test: &str) -> String {
        format!("mvp-next-test-{test}-{}", std::process::id())
    }

    #[test]
    fn later_launches_hand_their_file_over() {
        let name = name("hand-over");
        let Launch::First(listener) = start_as(&name, None) else { panic!("the first launch must run") };
        let (tx, rx) = mpsc::channel();
        listener.listen(std::sync::Weak::new(), move |file| tx.send(file).is_ok());

        assert!(matches!(start_as(&name, Some(Path::new("Cargo.toml"))), Launch::HandedOver));
        assert_eq!(rx.recv().unwrap(), Some(std::path::absolute("Cargo.toml").unwrap()));
        assert!(matches!(start_as(&name, Some(Path::new("https://example.com/Ünïcode 日本.mp4"))), Launch::HandedOver));
        assert_eq!(rx.recv().unwrap(), Some(PathBuf::from("https://example.com/Ünïcode 日本.mp4")));
        assert!(matches!(start_as(&name, None), Launch::HandedOver));
        assert_eq!(rx.recv().unwrap(), None);
    }

    #[test]
    fn many_launches_at_once_all_get_through() {
        let name = name("many");
        let Launch::First(listener) = start_as(&name, None) else { panic!("the first launch must run") };
        let launches: Vec<_> = (0..8)
            .map(|i| {
                let name = name.clone();
                thread::spawn(move || matches!(start_as(&name, Some(Path::new(&format!("clip {i}.mp4")))), Launch::HandedOver))
            })
            .collect();
        // they start before the first player is ready to listen, as when several files are opened together
        thread::sleep(Duration::from_millis(100));
        let (tx, rx) = mpsc::channel();
        listener.listen(std::sync::Weak::new(), move |file| tx.send(file).is_ok());
        assert!(launches.into_iter().all(|l| l.join().unwrap()));
        let mut got: Vec<PathBuf> = rx.try_iter().flatten().collect();
        got.sort();
        assert_eq!(got, (0..8).map(|i| PathBuf::from(format!("clip {i}.mp4"))).collect::<Vec<_>>());
    }

    #[test]
    fn a_launch_while_the_player_closes_takes_over() {
        let name = name("closing");
        let Launch::First(listener) = start_as(&name, None) else { panic!("the first launch must run") };
        let next = {
            let name = name.clone();
            thread::spawn(move || matches!(start_as(&name, None), Launch::First(_)))
        };
        thread::sleep(Duration::from_millis(100));
        drop(listener);
        assert!(next.join().unwrap());
    }
}
