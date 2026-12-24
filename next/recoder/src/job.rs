//! Running ffmpeg for minutes at a time: progress, cancelling, and never outliving the player.

use std::io::{self, BufRead, BufReader, Read};
use std::process::{Child, ChildStderr, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;

use crate::errors::explain;

type Hook = (u64, Box<dyn Fn() + Send>);

/// Stops running work from another thread, at once. Files being written are removed; finished files are kept.
#[derive(Clone, Default)]
pub struct Canceller {
    cancelled: Arc<AtomicBool>,
    child: Arc<Mutex<Option<Child>>>,
    hooks: Arc<Mutex<Vec<Hook>>>,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Canceller {
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        if let Some(child) = locked(&self.child).as_mut() {
            #[cfg(windows)]
            leash::hurry(child);
            let _ = child.kill();
        }
        locked(&self.hooks).iter().for_each(|(_, stop)| stop());
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    /// Have `cancel` call this too, until the guard is dropped. For work that isn't a process, such as an upload.
    pub fn on_cancel(&self, stop: impl Fn() + Send + 'static) -> OnCancel {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let mut hooks = locked(&self.hooks);
        // cancel() may already have run. Checked under the lock, so it can't slip in between
        if self.is_cancelled() {
            stop();
        }
        hooks.push((id, Box::new(stop)));
        OnCancel { hooks: Arc::clone(&self.hooks), id }
    }

    /// Have `cancel` stop this process too.
    pub(crate) fn watch(&self, child: Child) {
        *locked(&self.child) = Some(child);
        if self.is_cancelled() {
            // cancel() ran before the child was stored
            self.cancel();
        }
    }

    /// Wait for the watched process to end, and return its exit code.
    pub(crate) fn finish(&self) -> Option<i32> {
        // taken out first: a cancel() meanwhile must not have to wait for the lock
        let child = locked(&self.child).take();
        child.and_then(|mut c| c.wait().ok()).and_then(|s| s.code())
    }
}

/// While this lives, cancelling calls the function given to `Canceller::on_cancel`.
pub struct OnCancel {
    hooks: Arc<Mutex<Vec<Hook>>>,
    id: u64,
}

impl Drop for OnCancel {
    fn drop(&mut self) {
        locked(&self.hooks).retain(|(id, _)| *id != self.id);
    }
}

/// Start a process that ends when we do, however we end: a crash or a kill must not leave ffmpeg writing on.
pub(crate) fn spawn(command: &mut Command) -> io::Result<Child> {
    #[cfg(not(windows))]
    leash::tie(command);
    let child = command.spawn()?;
    #[cfg(windows)]
    leash::tie(&child);
    Ok(child)
}

pub(crate) use leash::is_running;

#[cfg(not(windows))]
pub(crate) use leash::give_way;

#[cfg(not(windows))]
mod leash {
    #[cfg(target_os = "linux")]
    use std::ffi::c_long;
    use std::ffi::{c_int, c_uint};
    use std::io;
    use std::os::unix::process::CommandExt;
    use std::process::Command;
    #[cfg(target_os = "macos")]
    use std::process::{Child, Stdio};
    #[cfg(target_os = "macos")]
    use std::sync::Mutex;

    #[cfg(target_os = "linux")]
    extern "C" {
        fn prctl(option: c_int, value: c_long, ...) -> c_int;
        fn getppid() -> c_int;
    }

    extern "C" {
        fn kill(process: c_int, signal: c_int) -> c_int;
        fn setpriority(which: c_uint, who: c_uint, priority: c_int) -> c_int;
    }

    /// Linux ends the process with the thread that started it. Whoever starts one waits for it on the same thread.
    #[cfg(target_os = "linux")]
    pub fn tie(command: &mut Command) {
        const SET_DEATH_SIGNAL: c_int = 1;
        const KILL: c_long = 9;
        let ours = std::process::id();
        // SAFETY: between fork and exec only plain system calls are allowed, and these are
        unsafe {
            command.pre_exec(move || {
                prctl(SET_DEATH_SIGNAL, KILL);
                // we may have ended before it was set
                if getppid() as u32 == ours { Ok(()) } else { Err(io::ErrorKind::Interrupted.into()) }
            });
        }
    }

    /// A Mac ends no process with another. So all that we start join the group of a shell that does nothing but wait for our
    /// end.
    #[cfg(target_os = "macos")]
    pub fn tie(command: &mut Command) {
        static GUARD: Mutex<Option<Child>> = Mutex::new(None);
        let mut guard = super::locked(&GUARD);
        if guard.as_mut().is_none_or(|shell| !matches!(shell.try_wait(), Ok(None))) {
            *guard = self::guard().ok();
        }
        if let Some(shell) = guard.as_ref() {
            command.process_group(shell.id() as i32);
        }
    }

    /// Our end, of whatever kind, closes the pipe it reads from, and then it takes its group with it.
    #[cfg(target_os = "macos")]
    fn guard() -> io::Result<Child> {
        let mut shell = Command::new("/bin/sh");
        shell.args(["-c", "read -r _; kill -9 0"]).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null());
        shell.process_group(0).spawn()
    }

    /// An encode gets what others leave of the processor, but never nothing: a tenth of a core that everybody wants.
    pub fn give_way(command: &mut Command) {
        const PROCESS: c_uint = 0;
        const NICE: c_int = 10;
        // SAFETY: as above
        unsafe {
            command.pre_exec(|| {
                setpriority(PROCESS, 0, NICE);
                Ok(())
            });
        }
    }

    /// Whether the process with this number is still there. It may also be another one that got the number after it.
    pub(crate) fn is_running(process: u32) -> bool {
        const NOT_OURS: i32 = 1;
        let Ok(process) = c_int::try_from(process) else { return false };
        // SAFETY: signal 0 only asks
        process > 0 && (unsafe { kill(process, 0) } == 0 || io::Error::last_os_error().raw_os_error() == Some(NOT_OURS))
    }

    #[cfg(test)]
    mod tests {
        use std::process::Stdio;
        use std::time::{Duration, Instant};

        #[cfg(target_os = "macos")]
        #[test]
        fn a_process_ends_with_its_guard_and_gives_way_meanwhile() {
            use std::os::unix::process::CommandExt;
            let mut guard = super::guard().unwrap();
            let mut sleep = crate::ffmpeg::worker("/bin/sleep".as_ref());
            let mut child = sleep.arg("60").stdout(Stdio::null()).process_group(guard.id() as i32).spawn().unwrap();
            let asked = std::process::Command::new("/bin/ps").args(["-o", "nice=", "-p", &child.id().to_string()]).output().unwrap();
            assert_eq!(String::from_utf8_lossy(&asked.stdout).trim(), "10");
            assert!(super::is_running(child.id()) && super::is_running(std::process::id()) && super::is_running(1));
            // as our end would
            drop(guard.stdin.take());
            let began = Instant::now();
            while child.try_wait().unwrap().is_none() {
                assert!(began.elapsed() < Duration::from_secs(20), "it lives on");
                std::thread::sleep(Duration::from_millis(5));
            }
            let _ = guard.wait();
            assert!(!super::is_running(child.id()));
        }

        #[cfg(target_os = "linux")]
        #[test]
        fn a_process_ends_with_whoever_started_it_and_gives_way_meanwhile() {
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let mut sleep = crate::ffmpeg::worker("sleep".as_ref());
                let child = super::super::spawn(sleep.arg("60").stdout(Stdio::null())).unwrap();
                let stat = std::fs::read_to_string(format!("/proc/{}/stat", child.id())).unwrap();
                // the 19th, counted from the start; the name in brackets may hold spaces
                let nice = stat.rsplit_once(") ").unwrap().1.split(' ').nth(16).unwrap().to_owned();
                tx.send((child, nice)).unwrap();
            });
            let (mut child, nice) = rx.recv().unwrap();
            assert_eq!(nice, "10");
            let began = Instant::now();
            while child.try_wait().unwrap().is_none() {
                assert!(began.elapsed() < Duration::from_secs(20), "it lives on");
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(!super::is_running(child.id()) && super::is_running(std::process::id()) && super::is_running(1));
        }
    }
}

#[cfg(windows)]
mod leash {
    use std::ffi::c_void;
    use std::io;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::process::Child;
    use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
    use std::sync::{Arc, Mutex, OnceLock};
    use std::thread;
    use std::time::Duration;

    use super::locked;

    #[link(name = "kernel32", kind = "raw-dylib")]
    extern "system" {
        fn CreateJobObjectW(attributes: *const c_void, name: *const u16) -> isize;
        fn SetInformationJobObject(job: isize, class: i32, info: *const c_void, size: u32) -> i32;
        fn AssignProcessToJobObject(job: isize, process: *mut c_void) -> i32;
        fn GetProcessTimes(process: *mut c_void, created: *mut u64, ended: *mut u64, kernel: *mut u64, user: *mut u64) -> i32;
        fn SetPriorityClass(process: *mut c_void, class: u32) -> i32;
        fn OpenProcess(access: u32, inherit: i32, process: u32) -> *mut c_void;
        fn WaitForSingleObject(handle: *mut c_void, milliseconds: u32) -> u32;
        #[cfg(test)]
        fn GetPriorityClass(process: *mut c_void) -> u32;
    }

    /// JOBOBJECT_EXTENDED_LIMIT_INFORMATION; only the flags are set.
    #[repr(C)]
    #[derive(Default)]
    struct Limits {
        times: [i64; 2],
        flags: u32,
        working_set: [usize; 2],
        active_processes: u32,
        affinity: usize,
        priority_and_scheduling: [u32; 2],
        io_counters: [u64; 6],
        memory: [usize; 4],
    }

    const EXTENDED_LIMIT_INFORMATION: i32 = 9;
    const KILL_ON_JOB_CLOSE: u32 = 0x2000;

    /// Windows closes the job's only handle when our process ends, and with it every process tied to the job.
    fn job() -> isize {
        static JOB: OnceLock<isize> = OnceLock::new();
        *JOB.get_or_init(|| {
            let limits = Limits { flags: KILL_ON_JOB_CLOSE, ..Limits::default() };
            // SAFETY: `limits` has the layout the class asks for and outlives the call
            unsafe {
                let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
                if job != 0 {
                    SetInformationJobObject(job, EXTENDED_LIMIT_INFORMATION, (&raw const limits).cast(), size_of::<Limits>() as u32);
                }
                job
            }
        })
    }

    pub fn tie(child: &Child) {
        // SAFETY: the child's handle is open for as long as `child` lives. Failing leaves the process untied, no worse.
        unsafe { AssignProcessToJobObject(job(), child.as_raw_handle()) };
    }

    /// Whether the process with this number is still there. It may also be another one that got the number after it.
    pub(crate) fn is_running(process: u32) -> bool {
        const SYNCHRONIZE: u32 = 0x10_0000;
        const ACCESS_DENIED: i32 = 5;
        const ENDED: u32 = 0;
        // SAFETY: takes nothing of ours, and the handle that comes back is ours alone to close
        let process = unsafe {
            let process = OpenProcess(SYNCHRONIZE, 0, process);
            if process.is_null() {
                return io::Error::last_os_error().raw_os_error() == Some(ACCESS_DENIED);
            }
            OwnedHandle::from_raw_handle(process)
        };
        // SAFETY: the handle is open, and it was opened for this
        unsafe { WaitForSingleObject(process.as_raw_handle(), 0) != ENDED }
    }

    /// The processor time it has had so far, on all cores together.
    fn time_had(child: &Child) -> Duration {
        let (mut created, mut ended, mut kernel, mut user) = (0, 0, 0, 0);
        // SAFETY: the handle is open for as long as `child` lives, and a FILETIME is as large as a u64
        unsafe { GetProcessTimes(child.as_raw_handle(), &mut created, &mut ended, &mut kernel, &mut user) };
        Duration::from_nanos((kernel + user) * 100)
    }

    const NORMAL_PRIORITY_CLASS: u32 = 0x20;
    const HIGH_PRIORITY_CLASS: u32 = 0x80;

    fn set_priority(child: &Child, class: u32) {
        // SAFETY: as above. Failing changes nothing
        unsafe { SetPriorityClass(child.as_raw_handle(), class) };
    }

    /// For one that is about to be killed: its threads need a turn even to end, and on a busy PC an encode waits long for it.
    pub fn hurry(child: &Child) {
        set_priority(child, HIGH_PRIORITY_CLASS);
    }

    /// Encodes run below normal priority, so a game beside them keeps its frames. But where other programs want every
    /// core all the time, they would stand still for minutes: one that has had less than half a core for `a_while` gets
    /// the same priority as everybody else. Goes on until it has, or what is returned is dropped.
    pub fn see_that_it_gets_a_turn(child: &Arc<Mutex<Option<Child>>>, a_while: Duration) -> Sender<()> {
        let (running, over) = channel();
        let child = Arc::clone(child);
        thread::spawn(move || {
            let mut before = Duration::ZERO;
            while over.recv_timeout(a_while) == Err(RecvTimeoutError::Timeout) {
                let child = locked(&child);
                let Some(child) = child.as_ref() else { return };
                let now = time_had(child);
                if now.saturating_sub(before) < a_while / 2 {
                    return set_priority(child, NORMAL_PRIORITY_CLASS);
                }
                before = now;
            }
        });
        running
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::job::Canceller;
        use std::process::Stdio;

        #[test]
        fn limits_have_windows_layout() {
            assert_eq!(size_of::<Limits>(), if cfg!(target_pointer_width = "64") { 144 } else { 112 });
        }

        #[test]
        fn a_process_that_gets_no_turn_is_given_normal_priority() {
            // one that waits looks just like one that is kept waiting
            let waiting = crate::ffmpeg::worker("ping".as_ref()).args(["-n", "60", "127.0.0.1"]).stdout(Stdio::null()).spawn().unwrap();
            let cancel = Canceller::default();
            cancel.watch(waiting);
            // SAFETY: the handle is open for as long as the child is there
            let priority = || locked(&cancel.child).as_ref().map(|child| unsafe { GetPriorityClass(child.as_raw_handle()) });
            assert_ne!(priority(), Some(NORMAL_PRIORITY_CLASS));
            let _running = see_that_it_gets_a_turn(&cancel.child, Duration::from_millis(100));
            let raised = (0..100).any(|_| {
                thread::sleep(Duration::from_millis(100));
                priority() == Some(NORMAL_PRIORITY_CLASS)
            });
            cancel.cancel();
            cancel.finish();
            assert!(raised);
        }
    }
}

/// Lossy per-line reading: a file name in an odd encoding must not stop us draining the pipe.
fn each_line(reader: impl Read, mut f: impl FnMut(&str)) {
    let mut reader = BufReader::new(reader);
    let mut buf = Vec::new();
    while reader.read_until(b'\n', &mut buf).is_ok_and(|n| n > 0) {
        f(String::from_utf8_lossy(&buf).trim());
        buf.clear();
    }
}

/// What ffmpeg complained about: the first lines, which name the cause, and the last ones.
#[derive(Default)]
struct Complaints {
    first: Vec<String>,
    last: Vec<String>,
}

impl Complaints {
    fn add(&mut self, line: &str) {
        if line.is_empty() {
            return;
        }
        if self.first.len() < 40 {
            self.first.push(line.to_string());
            return;
        }
        if self.last.len() == 10 {
            self.last.remove(0);
        }
        self.last.push(line.to_string());
    }

    fn text(&self) -> String {
        [&self.first[..], &self.last[..]].concat().join("\n")
    }
}

/// What every job says before its own arguments. Only errors are printed, so the first line printed is the cause.
pub(crate) const QUIET: [&str; 5] = ["-hide_banner", "-nostdin", "-loglevel", "error", "-y"];
/// And what makes it report how far it is.
pub(crate) const REPORT: [&str; 3] = ["-progress", "pipe:1", "-nostats"];

/// Every picture keeps its own time. Without it ffmpeg before 7 evens them out for an mp4 but not for the first of two
/// passes, and x264 breaks on a picture that the first pass never saw.
pub(crate) const TIMED: [&str; 2] = ["-fps_mode", "vfr"];

/// Run ffmpeg to the end. `total` is the length of what it writes in seconds; `on_fraction` hears how much is done.
/// The error is a few words for the screen, or "Cancelled".
pub(crate) fn run_job(ffmpeg: &mut Command, total: f64, cancel: &Canceller, on_fraction: &mut dyn FnMut(f64)) -> Result<(), String> {
    let (child, stdout, stderr) = start(ffmpeg, cancel)?;
    cancel.watch(child);
    #[cfg(windows)]
    let _running = leash::see_that_it_gets_a_turn(&cancel.child, std::time::Duration::from_secs(5));
    let complaints = thread::spawn(move || {
        let mut complaints = Complaints::default();
        if let Some(stderr) = stderr {
            each_line(stderr, |line| complaints.add(line));
        }
        complaints
    });
    if let Some(stdout) = stdout {
        let mut most = 0.0;
        each_line(stdout, |line| on_fraction_of(line, total, &mut most, on_fraction));
    }
    over(cancel, &complaints.join().unwrap_or_default())
}

/// What `run_picturing` wants instead of `REPORT`: the other pipe is for the pictures, which are handed on with each report.
pub(crate) const REPORT_ASIDE: [&str; 5] = ["-progress", "pipe:2", "-nostats", "-stats_period", "0.1"];

/// The same for a job that also writes raw pictures of so many `bytes` each to pipe:1, to be looked at while it runs.
/// Pictures that come faster than they can be shown are left out.
pub(crate) fn run_picturing(
    ffmpeg: &mut Command,
    total: f64,
    cancel: &Canceller,
    on_fraction: &mut dyn FnMut(f64),
    bytes: usize,
    on_picture: &mut dyn FnMut(Vec<u8>),
) -> Result<(), String> {
    let (child, stdout, stderr) = start(ffmpeg, cancel)?;
    cancel.watch(child);
    #[cfg(windows)]
    let _running = leash::see_that_it_gets_a_turn(&cancel.child, std::time::Duration::from_secs(5));
    let (tx, pictures) = channel();
    let reading = thread::spawn(move || {
        let Some(mut stdout) = stdout else { return };
        let mut picture = vec![0; bytes.max(1)];
        while stdout.read_exact(&mut picture).is_ok() {
            let _ = tx.send(picture.clone());
        }
    });
    let mut complaints = Complaints::default();
    let mut most = 0.0;
    if let Some(stderr) = stderr {
        each_line(stderr, |line| {
            if !is_report(line) {
                return complaints.add(line);
            }
            on_fraction_of(line, total, &mut most, on_fraction);
            if let Some(newest) = pictures.try_iter().last() {
                on_picture(newest);
            }
        });
    }
    let _ = reading.join();
    over(cancel, &complaints)
}

type Started = (Child, Option<ChildStdout>, Option<ChildStderr>);

fn start(ffmpeg: &mut Command, cancel: &Canceller) -> Result<Started, String> {
    if cancel.is_cancelled() {
        return Err(CANCELLED.into());
    }
    let mut child = spawn(ffmpeg.stdout(Stdio::piped()).stderr(Stdio::piped())).map_err(|e| explain(&e.to_string()))?;
    let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
    Ok((child, stdout, stderr))
}

/// Wait for its end and say how it went.
fn over(cancel: &Canceller, complaints: &Complaints) -> Result<(), String> {
    let code = cancel.finish();
    if cancel.is_cancelled() {
        return Err(CANCELLED.into());
    }
    match code {
        Some(0) => Ok(()),
        _ => Err(explain(&complaints.text())),
    }
}

/// `most` is how far it was: when one of several streams ends, ffmpeg goes back to the time of another.
fn on_fraction_of(line: &str, total: f64, most: &mut f64, on_fraction: &mut dyn FnMut(f64)) {
    // despite the name, this is in microseconds
    if let Some(us) = line.strip_prefix("out_time_ms=").and_then(|v| v.parse::<f64>().ok()) {
        if total > 0.0 {
            *most = (us / 1_000_000.0 / total).clamp(*most, 0.999);
            on_fraction(*most);
        }
    }
}

/// A line of `-progress`, and no complaint.
fn is_report(line: &str) -> bool {
    const KEYS: [&str; 11] = ["frame", "fps", "bitrate", "total_size", "out_time_us", "out_time_ms", "out_time", "dup_frames", "drop_frames", "speed", "progress"];
    line.split_once('=').is_some_and(|(key, _)| KEYS.contains(&key) || key.starts_with("stream_"))
}

pub(crate) const CANCELLED: &str = "Cancelled";

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn hooks_run_once_cancelled_and_go_with_their_guard() {
        let (cancel, calls) = (Canceller::default(), Arc::new(AtomicUsize::new(0)));
        let count = |calls: &Arc<AtomicUsize>| {
            let calls = Arc::clone(calls);
            move || {
                calls.fetch_add(1, Ordering::SeqCst);
            }
        };
        drop(cancel.on_cancel(count(&calls)));
        let _kept = cancel.on_cancel(count(&calls));
        cancel.cancel();
        assert_eq!(calls.load(Ordering::SeqCst), 1, "the dropped one must not run");
        // too late for the first call, so this one runs at once
        let _late = cancel.on_cancel(count(&calls));
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn what_is_done_stays_done() {
        let (mut most, mut heard) = (0.0, Vec::new());
        for line in ["out_time_ms=N/A", "out_time_ms=-20000", "out_time_ms=1000000", "frame=30", "out_time_ms=950000", "out_time_ms=1500000", "out_time_ms=2100000"] {
            on_fraction_of(line, 2.0, &mut most, &mut |done| heard.push(done));
        }
        assert_eq!(heard, [0.0, 0.5, 0.5, 0.75, 0.999]);
    }

    #[test]
    fn tells_reports_from_complaints() {
        assert!(["frame=12", "stream_0_0_q=28.0", "out_time=00:00:01.0", "progress=end"].into_iter().all(is_report));
        assert!(!is_report("[libx264 @ 0x1] width not divisible") && !is_report("Unrecognized option 'x=1'"));
    }

    #[test]
    fn keeps_the_first_and_the_last_complaints() {
        let mut complaints = Complaints::default();
        (0..200).for_each(|n| complaints.add(&format!("line {n}")));
        let text = complaints.text();
        assert!(text.starts_with("line 0\n") && text.ends_with("line 199"));
        assert_eq!(text.lines().count(), 50);
    }
}
