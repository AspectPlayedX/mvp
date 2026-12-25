//! A newer version, from the player's own releases on GitHub: looked for when Settings is opened, which has a button for it, and put
//! in the place of this one once that is pressed. How that is done differs from system to system, see `shell`.

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use eframe::egui::Context;
use recoder::Canceller;

use crate::later::Later;
use crate::{shell, upload};

#[cfg(any(test, not(feature = "robot")))]
const RELEASES: &str = "https://github.com/AspectPlayedX/mvp/releases/download/";
/// What GitHub has said is good for this long.
const FRESH: Duration = Duration::from_secs(3600);

/// The folder of a download is called this and a number, and has this file in it.
const FOLDER: &str = "mvp-update-";
const LOCK: &str = "in-use";

#[derive(Clone, Debug, PartialEq)]
struct Update {
    version: String,
    link: String,
    /// the SHA-256 of what is behind it, in hexadecimal
    digest: String,
}

/// How far it is.
#[derive(Clone, Debug, PartialEq)]
pub enum Stage {
    /// this version is out
    Out(String),
    /// this much of it is here, of 1
    Loading(f32),
    /// the files are being exchanged, which isn't to be cut off
    Placing,
    /// it is there, and runs the next time
    Placed,
    Failed(String),
}

#[derive(Default)]
pub struct Updates {
    found: Later<Result<Option<Update>, String>>,
    asked: Option<Instant>,
    out: Option<Update>,
    work: Option<Work>,
}

/// Goes on whether Settings is open or not.
struct Work {
    stage: Arc<Mutex<Stage>>,
    cancel: Canceller,
    thread: JoinHandle<()>,
}

impl Work {
    fn stage(&self) -> Stage {
        locked(&self.stage).clone()
    }
}

fn locked(stage: &Mutex<Stage>) -> MutexGuard<'_, Stage> {
    stage.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Updates {
    /// Settings has been opened. What went wrong the last time is asked for again.
    pub fn look(&mut self, ctx: &Context) {
        self.poll();
        let known = match self.found {
            Later::Unasked | Later::Here(Err(_)) => false,
            Later::Coming(_) => true,
            Later::Here(Ok(_)) => self.asked.is_some_and(|asked| asked.elapsed() < FRESH),
        };
        let at_work = self.work.as_ref().is_some_and(|work| !matches!(work.stage(), Stage::Failed(_)));
        if !known && !at_work {
            (self.found, self.asked) = (Later::default(), Some(Instant::now()));
            self.found.ask(ctx, || {
                clear_left(&place());
                look()
            });
        }
    }

    fn poll(&mut self) {
        if self.found.poll() {
            if let Some(Ok(out)) = self.found.get() {
                self.out = out.clone();
                self.work.take_if(|work| matches!(work.stage(), Stage::Failed(_)));
            }
        }
    }

    /// None: there is nothing to say.
    pub fn stage(&mut self) -> Option<Stage> {
        self.poll();
        let out = || self.out.as_ref().map(|out| Stage::Out(out.version.clone()));
        self.work.as_ref().map(Work::stage).or_else(out)
    }

    /// Does what comes next. Returns the player to start again, if that is it.
    pub fn go_on(&mut self, ctx: &Context) -> Option<PathBuf> {
        match self.stage()? {
            Stage::Out(_) => self.begin(ctx, false),
            Stage::Failed(_) => self.begin(ctx, true),
            Stage::Loading(_) | Stage::Placing => {}
            Stage::Placed => return installed().map(Path::to_path_buf),
        }
        None
    }

    /// `again`: what is said of the release may have changed since it failed.
    fn begin(&mut self, ctx: &Context, again: bool) {
        let Some(update) = self.out.clone() else { return };
        let get = move |cancel: &Canceller, tell: &dyn Fn(Stage)| {
            let update = if again { unless_cancelled(cancel, look)?.ok_or("No Newer Version")? } else { update };
            bring(&update, &place(), cancel, tell, |file| shell::install(file, installed().ok_or("MVP Isn't Installed")?))
        };
        self.work = Some(work(ctx, get));
    }

    /// The player is closing: a download is given up.
    pub fn give_up(&self) {
        self.work.iter().for_each(|work| work.cancel.cancel());
    }

    /// Whether that has yet to happen, or files are being exchanged.
    pub fn is_at_work(&self) -> bool {
        self.work.as_ref().is_some_and(|work| !work.thread.is_finished())
    }
}

/// Does `get` on a thread, which tells how far it is.
fn work(ctx: &Context, get: impl FnOnce(&Canceller, &dyn Fn(Stage)) -> Result<(), String> + Send + 'static) -> Work {
    let (stage, cancel) = (Arc::new(Mutex::new(Stage::Loading(0.0))), Canceller::default());
    let (told, given_up, ctx) = (Arc::clone(&stage), cancel.clone(), ctx.clone());
    let thread = thread::spawn(move || {
        let tell = |stage| {
            *locked(&told) = stage;
            ctx.request_repaint();
        };
        tell(get(&given_up, &tell).map_or_else(Stage::Failed, |()| Stage::Placed));
    });
    Work { stage, cancel, thread }
}

/// What `ask` finds out. GitHub may take its time to answer: when this is cancelled that goes on without us.
fn unless_cancelled<T: Send + 'static>(cancel: &Canceller, ask: impl FnOnce() -> Result<T, String> + Send + 'static) -> Result<T, String> {
    let (tx, answer) = channel();
    thread::spawn(move || tx.send(ask()));
    loop {
        match answer.recv_timeout(Duration::from_millis(50)) {
            _ if cancel.is_cancelled() => return Err("Cancelled".into()),
            Ok(answer) => return answer,
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return Err("No Answer From GitHub".into()),
        }
    }
}

/// Downloads it to a folder of its own in `place` and has it installed from there.
fn bring(update: &Update, place: &Path, cancel: &Canceller, tell: &dyn Fn(Stage), install: impl FnOnce(&Path) -> Result<(), String>) -> Result<(), String> {
    let folder = Folder::new(place).map_err(|e| shell::why(&e))?;
    let file = folder.at.join(shell::DOWNLOAD);
    let mut told = 0;
    let digest = upload::fetch(&update.link, "GitHub", &file, cancel, &mut |share| {
        let percent = (share * 100.0) as u32;
        if percent > told {
            told = percent;
            tell(Stage::Loading(share));
        }
    })?;
    if digest != update.digest {
        return Err("Download Is Damaged".into());
    }
    tell(Stage::Placing);
    // given up in the very last moment
    if cancel.is_cancelled() { Err("Cancelled".into()) } else { install(&file) }
}

/// This player, if it was installed. Found out once: on Linux it has no path any more when another one has taken its place.
fn installed() -> Option<&'static Path> {
    static PLAYER: OnceLock<Option<PathBuf>> = OnceLock::new();
    PLAYER.get_or_init(shell::installed).as_deref()
}

/// Nothing is looked for by a player that wasn't installed.
fn look() -> Result<Option<Update>, String> {
    let Some((latest, releases)) = source().filter(|_| installed().is_some()) else { return Ok(None) };
    let release = upload::get(&latest, "GitHub", Duration::from_secs(30), 8 * 1024 * 1024)?;
    Ok(newer(&release, &releases, env!("CARGO_PKG_VERSION")))
}

/// Who is asked about the latest release, and what links to its files begin with. A player under test goes to a stand-in on this
/// computer, or nowhere.
#[cfg(feature = "robot")]
fn source() -> Option<(String, String)> {
    let there = std::env::var("MVP_RELEASES").ok().filter(|there| there.starts_with(upload::STAND_IN))?;
    Some((format!("{there}/latest"), format!("{there}/download/")))
}

#[cfg(not(feature = "robot"))]
fn source() -> Option<(String, String)> {
    Some(("https://api.github.com/repos/AspectPlayedX/mvp/releases/latest".into(), RELEASES.into()))
}

/// What GitHub says about a release, if it is newer than `than` and has a file for this system that can be checked. From our own
/// releases or not at all.
fn newer(release: &str, releases: &str, than: &str) -> Option<Update> {
    fn text(rest: &str) -> Option<&str> {
        rest.split('"').nth(1)
    }
    let version = text(release.split("\"tag_name\"").nth(1)?)?.trim_start_matches('v').to_owned();
    if numbers(&version)? <= numbers(than)? {
        return None;
    }
    // what it says of a file ends with the link to it
    let files: Vec<&str> = release.split("\"browser_download_url\"").collect();
    files.windows(2).find_map(|pair| {
        let link = text(pair[1]).filter(|link| link.starts_with(releases) && link.to_ascii_lowercase().ends_with(shell::DOWNLOAD))?;
        let digest = text(pair[0].rsplit_once("\"digest\"")?.1)?.strip_prefix("sha256:")?;
        let whole = digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit());
        whole.then(|| Update { version: version.clone(), link: link.to_owned(), digest: digest.to_ascii_lowercase() })
    })
}

fn numbers(version: &str) -> Option<Vec<u32>> {
    version.split('.').map(|n| n.parse().ok()).collect()
}

/// Where downloads go, somewhere of the user's own. The folder for temporary files is everybody's on Linux, and may not let
/// programs run.
fn place() -> PathBuf {
    #[cfg(target_os = "linux")]
    if let Some(cache) = shell::own_folder("XDG_CACHE_HOME", ".cache") {
        return cache.join("mvp");
    }
    std::env::temp_dir()
}

/// A new folder that nobody else can look into. It goes when this does. Until then it is known by its lock to be in use, which ends
/// with the player, however that ends.
struct Folder {
    at: PathBuf,
    lock: Option<File>,
}

impl Folder {
    fn new(place: &Path) -> io::Result<Folder> {
        let mut private = fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut private, 0o700);
        private.recursive(true).create(place)?;
        let at = place.join(format!("{FOLDER}{}", upload::now()));
        // it has to be a new one, or it isn't ours
        private.recursive(false).create(&at)?;
        let mut folder = Folder { at, lock: None };
        let lock = File::create_new(folder.at.join(LOCK))?;
        // where files can't be locked nobody will take it for left behind
        let _ = lock.try_lock();
        folder.lock = Some(lock);
        Ok(folder)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        // a program that has just run from there, or something that checks it for viruses, may keep it for a moment
        for _ in 0..20 {
            if clear(&self.at, &mut self.lock) || !self.at.exists() {
                break;
            }
            thread::sleep(Duration::from_millis(100));
        }
    }
}

/// The lock goes last: as long as something else can't, the folder is still known to be ours. Returns whether all of it is gone.
fn clear(folder: &Path, lock: &mut Option<File>) -> bool {
    let others = || fs::read_dir(folder).into_iter().flatten().flatten().map(|entry| entry.path()).filter(|path| !path.ends_with(LOCK));
    others().for_each(|path| drop(fs::remove_file(&path).or_else(|_| fs::remove_dir_all(&path))));
    others().next().is_none() && {
        *lock = None;
        fs::remove_dir_all(folder).is_ok()
    }
}

/// Takes away the folders of attempts that were cut off by a crash or a shutdown.
fn clear_left(place: &Path) {
    let is_ours = |name: &str| name.strip_prefix(FOLDER).is_some_and(|number| !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()));
    let folders = || {
        let entries = fs::read_dir(place).into_iter().flatten().flatten();
        // a link to a folder isn't one here
        entries.filter(|entry| entry.file_name().to_str().is_some_and(is_ours) && entry.file_type().is_ok_and(|kind| kind.is_dir())).map(|entry| entry.path())
    };
    for at in folders() {
        match File::options().read(true).write(true).open(at.join(LOCK)) {
            Ok(lock) if lock.try_lock().is_ok() => {
                #[cfg(target_os = "macos")]
                shell::let_go(&at);
                clear(&at, &mut Some(lock));
            }
            Ok(_) => {}
            // only an empty one can go this way
            Err(_) => drop(fs::remove_dir(at)),
        }
    }
    #[cfg(target_os = "macos")]
    if folders().next().is_none() {
        installed().into_iter().for_each(shell::clear_beside);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::upload::tests::{serve, stall, HALF};
    use sha2::{Digest, Sha256};

    const SUM: &str = "861347bb9ecb12214ba04d8dfbd5190d9d87a8c7fcfd661fc711d9fea4d3c345";

    fn sha256(bytes: &[u8]) -> String {
        Sha256::digest(bytes).iter().map(|byte| format!("{byte:02x}")).collect()
    }

    /// The way GitHub writes it, with what the files' own digests are.
    fn release(tag: &str, at: &str, digest: impl Fn(&str) -> String) -> String {
        let names = ["linux-x86_64.tar.gz", "macOS-arm64.dmg", "MVP-Setup.exe"];
        let file = |name| format!("{{\n\"name\": \"{name}\",\n\"digest\": {},\n\"download_count\": 6,\n\"browser_download_url\": \"{at}{tag}/{name}\"}}", digest(name));
        let notes = "\"body\": \"\\\"tag_name\\\": \\\"9.9.9\\\", \\\"digest\\\": \\\"sha256:0\\\"\"";
        format!("{{\"tag_name\": \"{tag}\", \"assets\": [{}], {notes}}}", names.map(file).join(", "))
    }

    /// Each file with a digest of its own.
    fn usual(name: &str) -> String {
        format!("\"sha256:{}{SUM}\"", name.len() % 10)[..72].to_owned() + "\""
    }

    #[test]
    fn only_a_newer_version_is_an_update() {
        let ours = |name: &&&str| name.to_ascii_lowercase().ends_with(shell::DOWNLOAD);
        let name = ["linux-x86_64.tar.gz", "macOS-arm64.dmg", "MVP-Setup.exe"].iter().find(ours).unwrap().len();
        for (tag, than) in [("1.0.1", "1.0.0"), ("1.10.0", "1.9.9"), ("v2.0.0", "1.9.9")] {
            let update = newer(&release(tag, RELEASES, usual), RELEASES, than).unwrap();
            assert_eq!(update.version, tag.trim_start_matches('v'));
            assert!(update.link.to_ascii_lowercase().ends_with(shell::DOWNLOAD));
            assert_eq!(update.digest, format!("{}{}", name % 10, &SUM[..63]), "that of another file");
        }
        for tag in ["1.0.0", "0.9.9", "nightly", "1.0.1-beta", ""] {
            assert_eq!(newer(&release(tag, RELEASES, usual), RELEASES, "1.0.0"), None, "{tag}");
        }
        assert_eq!(newer("{\"message\":\"rate limited\"}", RELEASES, "1.0.0"), None);
    }

    #[test]
    fn nothing_comes_from_anywhere_else_or_unchecked() {
        let elsewhere = "https://github.com/somebody/mvp/releases/download/";
        assert_eq!(newer(&release("2.0.0", elsewhere, usual), RELEASES, "1.0.0"), None);
        for digest in ["null", "\"\"", "\"sha256:\"", "\"sha256:861347\"", "\"md5:0123456789abcdef0123456789abcdef\""] {
            assert_eq!(newer(&release("2.0.0", RELEASES, |_| digest.into()), RELEASES, "1.0.0"), None, "{digest}");
        }
    }

    /// A folder for one test, gone at its end.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(test: &str) -> Scratch {
            let at = std::env::temp_dir().join(format!("mvp-updating-{test}-{}", std::process::id()));
            fs::create_dir_all(&at).unwrap();
            Scratch(at)
        }

        fn holds(&self) -> usize {
            fs::read_dir(&self.0).unwrap().count()
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// Everything that is told while it is brought, and whether anything was installed.
    fn brought(update: &Update, place: &Path) -> (Result<(), String>, Vec<Stage>, bool) {
        let (stages, installed) = (Mutex::new(Vec::new()), Mutex::new(false));
        let install = |file: &Path| {
            assert!(file.is_file());
            *installed.lock().unwrap() = true;
            Ok(())
        };
        let done = bring(update, place, &Canceller::default(), &|stage| stages.lock().unwrap().push(stage), install);
        (done, stages.into_inner().unwrap(), installed.into_inner().unwrap())
    }

    #[test]
    fn only_what_was_published_is_installed() {
        let scratch = Scratch::new("checked");
        let bytes = vec![7; 300_000];
        for (digest, usable) in [(sha256(&bytes), true), (SUM.to_owned(), false)] {
            let update = Update { version: "1.0.1".into(), link: serve(vec![("200 OK", bytes.clone())]), digest };
            let (done, stages, installed) = brought(&update, &scratch.0);
            assert_eq!(done, if usable { Ok(()) } else { Err("Download Is Damaged".into()) });
            assert_eq!((installed, stages.last() == Some(&Stage::Placing)), (usable, usable));
            assert!(stages.iter().filter(|stage| matches!(stage, Stage::Loading(_))).count() > 1, "{stages:?}");
            assert_eq!(scratch.holds(), 0, "a download stays behind");
        }
    }

    #[test]
    fn a_download_is_given_up_at_once_and_an_exchange_never() {
        let scratch = Scratch::new("closing");
        let stuck = |stage: &'static str| {
            let place = scratch.0.clone();
            let ((tx, there), (go_on, held)) = (channel(), channel::<()>());
            let get = move |cancel: &Canceller, tell: &dyn Fn(Stage)| {
                let bytes = vec![7; 1000];
                // half of it, and then nothing any more
                let digest = sha256(&bytes);
                let link = if stage == "loading" { stall(HALF) } else { serve(vec![("200 OK", bytes)]) };
                tx.send(()).unwrap();
                bring(&Update { version: "1.0.1".into(), link, digest }, &place, cancel, tell, |_| held.recv().map_err(|_| "Cut Off".into()))
            };
            let updates = Updates { work: Some(work(&Context::default(), get)), ..Updates::default() };
            there.recv().unwrap();
            thread::sleep(Duration::from_millis(400));
            assert_eq!((updates.is_at_work(), scratch.holds()), (true, 1));
            updates.give_up();
            (updates, go_on)
        };
        let ends = |updates: &Updates, within: u64| {
            let since = Instant::now();
            while updates.is_at_work() && since.elapsed() < Duration::from_millis(within) {
                thread::sleep(Duration::from_millis(5));
            }
            !updates.is_at_work()
        };
        let (mut loading, _go_on) = stuck("loading");
        assert!(ends(&loading, 1000));
        assert_eq!((loading.stage(), scratch.holds()), (Some(Stage::Failed("Cancelled".into())), 0));
        let (mut placing, go_on) = stuck("placing");
        assert!(!ends(&placing, 300) && placing.stage() == Some(Stage::Placing));
        go_on.send(()).unwrap();
        assert!(ends(&placing, 5000));
        assert_eq!((placing.stage(), scratch.holds()), (Some(Stage::Placed), 0));
    }

    #[test]
    fn an_answer_that_does_not_come_is_not_waited_for() {
        let cancel = Canceller::default();
        assert_eq!((unless_cancelled(&cancel, || Ok(7)), unless_cancelled(&cancel, || Err::<(), _>("No Answer".into()))), (Ok(7), Err("No Answer".into())));
        let (since, soon) = (Instant::now(), cancel.clone());
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(200));
            soon.cancel();
        });
        let late = || {
            thread::sleep(Duration::from_secs(60));
            Ok(())
        };
        assert_eq!(unless_cancelled(&cancel, late), Err("Cancelled".into()));
        assert!(since.elapsed() < Duration::from_secs(10), "{:?}", since.elapsed());
    }

    #[test]
    fn github_is_asked_once_an_hour_and_again_after_a_failure() {
        let ctx = Context::default();
        let out = Update { version: "1.0.1".into(), link: String::new(), digest: String::new() };
        let asked = |found, ago: u64| Updates { found: Later::Here(found), asked: Instant::now().checked_sub(Duration::from_secs(ago)), ..Updates::default() };
        let asks = |mut updates: Updates| {
            updates.look(&ctx);
            matches!(updates.found, Later::Coming(_))
        };
        assert!(asks(Updates::default()) && asks(asked(Err("No Answer".into()), 1)));
        assert!(!asks(asked(Ok(None), 60)) && !asks(asked(Ok(Some(out.clone())), 60)));
        // while it asks once more, what is known stays
        let mut updates = Updates { out: Some(out), ..asked(Ok(None), 4000) };
        updates.look(&ctx);
        assert_eq!(updates.stage(), Some(Stage::Out("1.0.1".into())));
    }

    #[test]
    fn what_was_left_behind_goes_unless_it_is_in_use_or_not_ours() {
        let scratch = Scratch::new("left");
        let used = Folder::new(&scratch.0).unwrap();
        for name in ["mvp-update-1", "mvp-update-2", "mvp-update-3", "mvp-update-mine", "mvp-update-", "other"] {
            fs::create_dir(scratch.0.join(name)).unwrap();
        }
        // cut off, cut off before there was a lock, and somebody else's under our name
        fs::write(scratch.0.join("mvp-update-1").join(LOCK), "").unwrap();
        fs::write(scratch.0.join("mvp-update-1").join(shell::DOWNLOAD), "half").unwrap();
        fs::write(scratch.0.join("mvp-update-3").join("notes.txt"), "mine").unwrap();
        #[cfg(windows)]
        let held = {
            // a setup that goes on by itself, or whatever else has the file
            fs::create_dir(scratch.0.join("mvp-update-4")).unwrap();
            fs::write(scratch.0.join("mvp-update-4").join(LOCK), "").unwrap();
            fs::write(scratch.0.join("mvp-update-4").join(shell::DOWNLOAD), "all of it").unwrap();
            std::os::windows::fs::OpenOptionsExt::share_mode(File::options().read(true), 1).open(scratch.0.join("mvp-update-4").join(shell::DOWNLOAD)).unwrap()
        };
        clear_left(&scratch.0);
        #[cfg(windows)]
        {
            assert!(scratch.0.join("mvp-update-4").join(LOCK).exists());
            drop(held);
            clear_left(&scratch.0);
        }
        let mut left: Vec<_> = fs::read_dir(&scratch.0).unwrap().map(|entry| entry.unwrap().path()).collect();
        left.sort();
        let mut kept: Vec<_> = ["mvp-update-", "mvp-update-3", "mvp-update-mine", "other"].map(|name| scratch.0.join(name)).into();
        kept.push(used.at.clone());
        kept.sort();
        assert_eq!(left, kept);
        #[cfg(unix)]
        assert_eq!(std::os::unix::fs::PermissionsExt::mode(&used.at.metadata().unwrap().permissions()) & 0o777, 0o700);
        drop(used);
        assert_eq!(scratch.holds(), 4);
    }
}
