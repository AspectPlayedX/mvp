//! One player at a time, and the files it is given. Finder starts a program once and tells it of every file as an event, of the
//! first one as well; only a terminal can start a second one, and that hands its file over and quits.
//!
//! winit has those events end at its own application delegate, which knows nothing of files. So that gets a class of ours, made
//! from its own when the program is about to have started: see `take_events`.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};

use block2::RcBlock;
use objc2::rc::autoreleasepool;
use objc2::runtime::{AnyObject, ClassBuilder, Sel};
use objc2::{sel, MainThreadMarker};
use objc2_app_kit::{NSApplication, NSApplicationTerminateReply, NSApplicationWillFinishLaunchingNotification, NSRunningApplication, NSWindowDelegate};
use objc2_foundation::{ns_string, NSArray, NSDictionary, NSNotificationCenter, NSString, NSUserDefaults, NSURL};

use crate::folder;
pub use crate::moving::full_path;
use crate::native::{self, Handle};

/// What the system knows the player by, see scripts/pack-mac.sh.
const PLAYER: &str = "com.mvp.player";

/// What a launch turned out to be.
pub enum Launch {
    /// No other player: run, and take files as they come.
    First(Listener),
    /// Another player has the file now: quit.
    HandedOver,
    /// Only for itself, which is what a player under test is.
    Alone,
}

pub struct Listener(());

type Taker = Box<dyn FnMut(Option<PathBuf>) -> bool + Send>;

/// Who is told of a file, and one that came before there was anybody.
struct Desk {
    taker: Option<(Taker, Handle)>,
    early: Option<PathBuf>,
}

static DESK: Mutex<Desk> = Mutex::new(Desk { taker: None, early: None });
/// The player is at something it would have to begin again.
static BUSY: AtomicBool = AtomicBool::new(false);

pub fn start(file: Option<&Path>) -> Launch {
    if is_from_terminal() && other_player().is_some_and(|player| hand_over(&player, file)) {
        return Launch::HandedOver;
    }
    Launch::First(Listener(()))
}

/// What Finder, the Dock and `open` start is the system's own child.
fn is_from_terminal() -> bool {
    // SAFETY: it only answers
    unsafe { libc::getppid() != 1 }
}

/// Where the one that runs is.
fn other_player() -> Option<PathBuf> {
    let own = std::process::id() as i32;
    autoreleasepool(|_| {
        let running = NSRunningApplication::runningApplicationsWithBundleIdentifier(&NSString::from_str(PLAYER));
        let other = running.iter().find(|player| player.processIdentifier() != own)?;
        other.bundleURL()?.to_file_path()
    })
}

/// The system takes the file there and brings that player forward.
fn hand_over(player: &Path, file: Option<&Path>) -> bool {
    let mut open = Command::new("/usr/bin/open");
    open.arg("-a").arg(player).args(file.map(full_path)).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    open.status().is_ok_and(|status| status.success())
}

impl Listener {
    /// Pass every later file to `on_launch`, and bring the window forward. It answers false when this player is closing.
    pub fn listen(self, window: Handle, on_launch: impl FnMut(Option<PathBuf>) -> bool + Send + 'static) {
        DESK.lock().unwrap_or_else(PoisonError::into_inner).taker = Some((Box::new(on_launch), window));
    }
}

/// The file the player was started for, once: it comes before there is a window.
pub fn first_file() -> Option<PathBuf> {
    DESK.lock().unwrap_or_else(PoisonError::into_inner).early.take()
}

fn arrived(file: PathBuf) {
    // a folder stands for its first video
    let Some(file) = (if file.is_dir() { folder::first_in(&file) } else { Some(file) }) else { return };
    let mut desk = DESK.lock().unwrap_or_else(PoisonError::into_inner);
    match &mut desk.taker {
        Some((taker, window)) => {
            if taker(Some(file)) {
                window.upgrade().iter().for_each(|window| native::come_forward(window));
            }
        }
        None => desk.early = Some(file),
    }
}

/// Whether to ask before the player is quit.
pub fn set_busy(busy: bool) {
    BUSY.store(busy, Ordering::Relaxed);
}

/// Once, before there is an event loop.
pub fn expect_files() {
    autoreleasepool(|_| {
        // A file on the command line is seen to by `main`. AppKit would send it a second time
        let no: &AnyObject = ns_string!("NO");
        let own = NSDictionary::from_slices(&[ns_string!("NSTreatUnknownArgumentsAsOpen")], &[no]);
        // SAFETY: a word for a switch, as `defaults write` puts it there
        unsafe { NSUserDefaults::standardUserDefaults().registerDefaults(&own) };
        let about_to_start = RcBlock::new(|_| {
            let main = MainThreadMarker::new().expect("AppKit starts on the main thread");
            take_events(&NSApplication::sharedApplication(main));
        });
        // SAFETY: the block needs nothing but the thread this is posted on. It stays registered for as long as the process
        unsafe {
            NSNotificationCenter::defaultCenter().addObserverForName_object_queue_usingBlock(
                Some(NSApplicationWillFinishLaunchingNotification),
                None,
                None,
                &about_to_start,
            )
        };
    });
}

/// winit makes sure that the delegate is one of its own, and one of a class made from that is.
fn take_events(app: &NSApplication) {
    let Some(delegate) = app.delegate() else { return };
    let object: &AnyObject = (*delegate).as_ref();
    let Some(mut class) = ClassBuilder::new(c"MvpApplicationDelegate", object.class()) else { return };
    // SAFETY: both look as AppKit describes them, and the new class has no more in it than the old one
    unsafe {
        class.add_method(sel!(application:openURLs:), open_files as extern "C-unwind" fn(_, _, _, _));
        class.add_method(sel!(applicationShouldTerminate:), may_quit as extern "C-unwind" fn(_, _, _) -> _);
        AnyObject::set_class(object, class.register());
    }
    // what a delegate can do is only looked at when it is set
    app.setDelegate(None);
    app.setDelegate(Some(&delegate));
}

/// Of several files the first: there is one window.
extern "C-unwind" fn open_files(_: &AnyObject, _: Sel, _: &NSApplication, files: &NSArray<NSURL>) {
    let file = files.iter().find_map(|file| if file.isFileURL() { file.to_file_path() } else { Some(file.absoluteString()?.to_string().into()) });
    file.into_iter().for_each(arrived);
}

/// Quit, or the end of the session. What would take long to do again is worth a question, which the window asks when it is to close.
extern "C-unwind" fn may_quit(_: &AnyObject, _: Sel, app: &NSApplication) -> NSApplicationTerminateReply {
    if !BUSY.load(Ordering::Relaxed) {
        return NSApplicationTerminateReply::TerminateNow;
    }
    if let Some(window) = native::system_window() {
        app.activate();
        window.deminiaturize(None);
        // as its button does, which can't be pressed while a dialog covers it
        window.delegate().iter().for_each(|delegate| _ = delegate.windowShouldClose(&window));
    }
    NSApplicationTerminateReply::TerminateCancel
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn a_file_waits_until_there_is_somebody_to_take_it() {
        let (first, second) = (PathBuf::from("/clips/first.mp4"), PathBuf::from("/clips/second.mp4"));
        arrived(first.clone());
        assert_eq!([first_file(), first_file()], [Some(first), None]);
        let (tx, rx) = mpsc::channel();
        Listener(()).listen(Handle::new(), move |file| tx.send(file).is_ok());
        arrived(second.clone());
        assert_eq!((rx.try_recv(), first_file()), (Ok(Some(second)), None));
    }

    /// What winit's delegate is like, as far as it matters here.
    #[test]
    fn a_delegate_learns_about_files_and_quitting() {
        use objc2::{msg_send, ClassType};
        use objc2::runtime::{NSObject, NSObjectProtocol};
        let class = ClassBuilder::new(c"MvpTestDelegate", NSObject::class()).unwrap().register();
        assert!(!class.responds_to(sel!(application:openURLs:)));
        let mut own = ClassBuilder::new(c"MvpTestOwnDelegate", class).unwrap();
        // SAFETY: as in `take_events`
        unsafe {
            own.add_method(sel!(application:openURLs:), open_files as extern "C-unwind" fn(_, _, _, _));
            own.add_method(sel!(applicationShouldTerminate:), may_quit as extern "C-unwind" fn(_, _, _) -> _);
        }
        let own = own.register();
        // SAFETY: a plain object, and the new class adds no room to it
        let object: objc2::rc::Retained<NSObject> = unsafe { msg_send![class, new] };
        unsafe { AnyObject::set_class(&object, own) };
        assert_eq!(object.class(), own);
        assert!(own.responds_to(sel!(application:openURLs:)) && own.responds_to(sel!(applicationShouldTerminate:)));
        assert!(object.isKindOfClass(class), "still what it was");
    }
}
