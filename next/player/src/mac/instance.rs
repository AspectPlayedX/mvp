use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

use block2::RcBlock;
use objc2::rc::autoreleasepool;
use objc2::runtime::{AnyObject, ClassBuilder, Sel};
use objc2::{sel, MainThreadMarker};
use objc2_app_kit::{NSApplication, NSApplicationTerminateReply, NSApplicationWillFinishLaunchingNotification, NSRunningApplication, NSWindowDelegate};
use objc2_foundation::{ns_string, NSArray, NSDictionary, NSNotificationCenter, NSString, NSUserDefaults, NSURL};

use crate::folder;
pub use crate::moving::full_path;
use crate::native::{self, Handle};

const BUNDLE_ID: &str = "com.mvp.player";

pub enum Launch {
    First(Listener),
    HandedOver,
    Alone,
}

pub struct Listener(());

type OnFile = Box<dyn FnMut(Option<PathBuf>) -> bool + Send>;

struct Inbox {
    listener: Option<(OnFile, Handle)>,
    waiting: Option<PathBuf>,
}

static INBOX: Mutex<Inbox> = Mutex::new(Inbox { listener: None, waiting: None });
static HAS_UNFINISHED_WORK: AtomicBool = AtomicBool::new(false);

fn inbox() -> MutexGuard<'static, Inbox> {
    INBOX.lock().unwrap_or_else(PoisonError::into_inner)
}

pub fn start(file: Option<&Path>) -> Launch {
    if was_started_from_terminal() && other_player().is_some_and(|player| hand_over(&player, file)) {
        return Launch::HandedOver;
    }
    Launch::First(Listener(()))
}

fn was_started_from_terminal() -> bool {
    const LAUNCHD: libc::pid_t = 1;
    unsafe { libc::getppid() != LAUNCHD }
}

fn other_player() -> Option<PathBuf> {
    let own = std::process::id() as i32;
    autoreleasepool(|_| {
        let running = NSRunningApplication::runningApplicationsWithBundleIdentifier(&NSString::from_str(BUNDLE_ID));
        let other = running.iter().find(|player| player.processIdentifier() != own)?;
        other.bundleURL()?.to_file_path()
    })
}

fn hand_over(player: &Path, file: Option<&Path>) -> bool {
    let mut open = Command::new("/usr/bin/open");
    open.arg("-a").arg(player).args(file.map(full_path)).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    open.status().is_ok_and(|status| status.success())
}

impl Listener {
    pub fn listen(self, window: Handle, on_launch: impl FnMut(Option<PathBuf>) -> bool + Send + 'static) {
        inbox().listener = Some((Box::new(on_launch), window));
    }
}

pub fn first_file() -> Option<PathBuf> {
    inbox().waiting.take()
}

fn deliver(file: PathBuf) {
    let Some(file) = (if file.is_dir() { folder::first_in(&file) } else { Some(file) }) else { return };
    let mut inbox = inbox();
    match &mut inbox.listener {
        Some((listener, window)) => {
            if listener(Some(file)) {
                window.upgrade().iter().for_each(|window| native::come_forward(window));
            }
        }
        None => inbox.waiting = Some(file),
    }
}

pub fn set_busy(busy: bool) {
    HAS_UNFINISHED_WORK.store(busy, Ordering::Relaxed);
}

pub fn expect_files() {
    autoreleasepool(|_| {
        ignore_files_on_the_command_line();
        let about_to_start = RcBlock::new(|_| {
            let main = MainThreadMarker::new().expect("AppKit starts on the main thread");
            receive_app_events(&NSApplication::sharedApplication(main));
        });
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

fn ignore_files_on_the_command_line() {
    let no: &AnyObject = ns_string!("NO");
    let defaults = NSDictionary::from_slices(&[ns_string!("NSTreatUnknownArgumentsAsOpen")], &[no]);
    unsafe { NSUserDefaults::standardUserDefaults().registerDefaults(&defaults) };
}

fn receive_app_events(app: &NSApplication) {
    let Some(delegate) = app.delegate() else { return };
    let object: &AnyObject = (*delegate).as_ref();
    let Some(mut class) = ClassBuilder::new(c"MvpApplicationDelegate", object.class()) else { return };
    unsafe {
        class.add_method(sel!(application:openURLs:), application_open_urls as extern "C-unwind" fn(_, _, _, _));
        class.add_method(sel!(applicationShouldTerminate:), application_should_terminate as extern "C-unwind" fn(_, _, _) -> _);
        AnyObject::set_class(object, class.register());
    }
    let refresh_known_delegate_methods = || {
        app.setDelegate(None);
        app.setDelegate(Some(&delegate));
    };
    refresh_known_delegate_methods();
}

extern "C-unwind" fn application_open_urls(_: &AnyObject, _: Sel, _: &NSApplication, files: &NSArray<NSURL>) {
    let file = files.iter().find_map(|file| if file.isFileURL() { file.to_file_path() } else { Some(file.absoluteString()?.to_string().into()) });
    file.into_iter().for_each(deliver);
}

extern "C-unwind" fn application_should_terminate(_: &AnyObject, _: Sel, app: &NSApplication) -> NSApplicationTerminateReply {
    if !HAS_UNFINISHED_WORK.load(Ordering::Relaxed) {
        return NSApplicationTerminateReply::TerminateNow;
    }
    if let Some(window) = native::system_window() {
        app.activate();
        window.deminiaturize(None);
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
        deliver(first.clone());
        assert_eq!([first_file(), first_file()], [Some(first), None]);
        let (tx, rx) = mpsc::channel();
        Listener(()).listen(Handle::new(), move |file| tx.send(file).is_ok());
        deliver(second.clone());
        assert_eq!((rx.try_recv(), first_file()), (Ok(Some(second)), None));
    }

    #[test]
    fn a_delegate_learns_about_files_and_quitting() {
        use objc2::{msg_send, ClassType};
        use objc2::runtime::{NSObject, NSObjectProtocol};
        let class = ClassBuilder::new(c"MvpTestDelegate", NSObject::class()).unwrap().register();
        assert!(!class.responds_to(sel!(application:openURLs:)));
        let mut own = ClassBuilder::new(c"MvpTestOwnDelegate", class).unwrap();
        unsafe {
            own.add_method(sel!(application:openURLs:), application_open_urls as extern "C-unwind" fn(_, _, _, _));
            own.add_method(sel!(applicationShouldTerminate:), application_should_terminate as extern "C-unwind" fn(_, _, _) -> _);
        }
        let own = own.register();
        let object: objc2::rc::Retained<NSObject> = unsafe { msg_send![class, new] };
        unsafe { AnyObject::set_class(&object, own) };
        assert_eq!(object.class(), own);
        assert!(own.responds_to(sel!(application:openURLs:)) && own.responds_to(sel!(applicationShouldTerminate:)));
        assert!(object.isKindOfClass(class), "still what it was");
    }
}
