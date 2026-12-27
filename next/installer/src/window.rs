//! What is seen of the setup program, and the work behind it.
//!
//! A pane of frosted glass lies over a picture, and on it the words for what comes along. Its bright edge is the progress: it
//! moves to the left, takes the words with it, and what is behind it is clear. Taking the player away is the same backwards.

use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::{fs, io, thread};

use eframe::egui::accesskit::{Live, Role};
use eframe::egui::{self, pos2, vec2, Color32, Context, CursorIcon, Event, FontId, Id, Key, Painter, Pos2, Rect, Response};
use eframe::egui::{ResizeDirection, Sense, Shape, Stroke, Ui, ViewportCommand, WidgetInfo};
use windows::core::HSTRING;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{SystemParametersInfoW, SPI_GETCLIENTAREAANIMATION, SW_SHOWNORMAL, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS};

use crate::features::{Feature, Features, TOOLS};
use crate::ground::{slope, Ground, Ready};
use crate::pack::Pack;
use crate::picture::{Play, FOOT, SIZE, SMALLEST};
use crate::theme::{self, Fill, ERROR, T1, T2, T3};
use crate::turn::{glide, settle, Progress, Turn};
use crate::words::{look, look_left, standing, Look, Words, SOFT, SWEEP};
use crate::{frame, icons, mark, motion};

/// As in scripts/install.ps1, like the folder and the names of the files.
const NAME: &str = "MVP";
const PLAYER: &str = "mvp.exe";
const UNINSTALL: &str = "uninstall.exe";
const SCRIPT: &str = "install.ps1";
/// How much of the progress is for unpacking; the script takes the rest, and can't say how far it is.
const UNPACKED: f32 = 0.9;

const TITLE: f32 = 36.0;
const CAPTION: f32 = 46.0;
/// One edge on the left for everything: the two kinds, the words, the name.
const SIDE: f32 = 24.0;
/// What can be pressed reaches this much further than its text.
const PAD: f32 = 8.0;
/// The kinds and the words are one block in the middle of the pane: so far above that do they begin.
const KINDS_ABOVE: f32 = 164.0;
const KINDS_HIGH: f32 = 28.0;
const WORDS_ABOVE: f32 = 124.0;
const WORD_HIGH: f32 = 32.0;
/// And so far below the pane the bar.
const BAR_BELOW: f32 = 20.0;
const BAR_HIGH: f32 = 32.0;
/// What the letters stand on: in the kinds and the words from their upper edge, in the bar from the end of the pane.
const KIND_STANDS: f32 = 19.0;
const WORD_STANDS: f32 = 26.0;
const BAR_STANDS: f32 = 43.0;
/// Between the name and what is said beside it, and between two things that are said.
const AFTER_NAME: f32 = 16.0;
const BETWEEN: f32 = 10.0;
/// Room for two digits and the sign for percent.
const PERCENT: f32 = 35.0;
const DESKTOP: &str = "Desktop Shortcut";

/// The pane gives by this much when it is about to go.
const GIVE: f32 = 8.0;
/// How far its shadow reaches, and how it gets lighter on the way, in percent.
const SHADOW: f32 = 72.0;
const SHADOW_FALLS: [(f32, f32); 8] = [(0.0, 42.0), (0.07, 30.0), (0.13, 21.0), (0.22, 13.5), (0.33, 8.0), (0.47, 4.0), (0.67, 1.5), (1.0, 0.0)];
/// How long what comes and goes with a stage takes for that.
const ARRIVES: f32 = 0.16;
/// How long the mark takes to fade and to grow when it leaves.
const LOGO_FADES: f32 = 0.32;
const LOGO_GROWS: f32 = 0.5;
/// As far as this from its edge the pointer pulls at the window, and near a corner at both edges.
const GRIP: f32 = 6.0;
const CORNER: f32 = 14.0;
/// A new stage takes no click for a moment: that was meant for what was there before.
const DEAF: f64 = 0.3;

#[derive(Clone, Debug, PartialEq)]
enum Stage {
    Ready,
    Working(f32),
    Done,
    Failed(String),
}

/// What a button does.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Does {
    Begin,
    Close,
    Open,
    SetAsDefault,
}

/// Where things are in a window of this size.
#[derive(Clone, Copy)]
struct Room {
    window: Rect,
    /// where the pane ends
    foot: f32,
    /// where the kinds, the words and the bar begin, and what the letters in the bar stand on
    kinds: f32,
    words: f32,
    bar: f32,
    stands: f32,
    play: Play,
}

impl Room {
    fn new(window: Rect) -> Room {
        let foot = window.bottom() - FOOT;
        let middle = (foot / 2.0).round();
        Room {
            window,
            foot,
            kinds: middle - KINDS_ABOVE,
            words: middle - WORDS_ABOVE,
            bar: foot + BAR_BELOW,
            stands: foot + BAR_STANDS,
            play: Play::within(window.size()),
        }
    }
}

struct Setup {
    /// how far the work is, as it says itself
    told: Arc<Mutex<Stage>>,
    /// what is shown: the same, once the line has got there
    stage: Stage,
    since: f64,
    removing: bool,
    /// there is one already, maybe from when it was called "Mvp Next"
    update: bool,
    /// what it takes up
    size: u64,
    /// how much of that is only needed for the tools
    tools: u64,
    features: Features,
    desktop: bool,

    /// being painted since the program started
    ready: Option<thread::JoinHandle<Ready>>,
    ground: Option<Ground>,
    room: Room,
    words: Words,
    /// pressed, and the pointer or the focus is still there
    fresh: [bool; TOOLS.len()],
    /// how much the pane gives, how far it still has to come back after a failure, how much is seen of what a stage brings, and of
    /// the kinds, which go when the work begins
    give: Turn<1>,
    back: Turn<1>,
    arrives: Turn<1>,
    kinds: Turn<1>,
    progress: Option<Progress>,
    /// it has been seen, and the words have come into focus
    opened: bool,
    /// when a button of the mouse went down, and whether a click now is too early to be meant
    pressed: f64,
    early: bool,
    /// begun with the keyboard, so that has to find its way on
    by_key: bool,
    /// the edge of the window that the pointer is on, and whether a press there went over to Windows
    edge: Option<ResizeDirection>,
    pulls: bool,
    #[cfg(feature = "robot")]
    robot: Option<crate::robot::Robot>,
}

fn folder() -> PathBuf {
    PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap_or_default()).join("Programs").join("mvp")
}

/// Without a graphics driver there is no OpenGL to draw the window with. Windows can still say so.
pub fn cannot_draw() {
    use windows::core::w;
    use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONWARNING};
    let _ = unsafe { MessageBoxW(None, w!("No Graphics Driver"), &HSTRING::from(format!("{NAME} Setup")), MB_ICONWARNING) };
}

pub fn run() -> eframe::Result {
    let ready = thread::spawn(Ready::new);
    let me = std::env::current_exe().unwrap_or_default();
    let removing = me.file_name().is_some_and(|name| name.eq_ignore_ascii_case(UNINSTALL));
    // a folder that is somebody's current one can't be deleted
    let _ = std::env::set_current_dir(std::env::temp_dir());
    // all else that is packed belongs to ffmpeg
    let is_tool = |name: &str| ![PLAYER, "libmpv-2.dll", "libEGL.dll", "libGLESv2.dll", SCRIPT, "licences.txt"].contains(&name);
    let (stage, size, tools) = match Pack::open(&me) {
        Ok(pack) => (Stage::Ready, pack.size(), pack.size_of(is_tool)),
        Err(_) if removing => (Stage::Ready, 0, 0),
        Err(e) => (Stage::Failed(e.to_string()), 0, 0),
    };
    let features = chosen_in_settings();
    let update = folder().join(PLAYER).is_file() || folder().with_file_name("mvp-next").join("mvp-next.exe").is_file();
    let setup = Setup { removing, update, size, tools, features, ready: Some(ready), ..Setup::new(stage) };

    // the largest Windows shows on nearly every screen. The next size takes longer to paint than all of the window
    let (edge, cut) = mark::SIZES[6];
    let viewport = egui::ViewportBuilder::default()
        .with_title(format!("{NAME} Setup"))
        .with_icon(egui::IconData { rgba: mark::rgba(edge, cut), width: edge, height: edge })
        .with_inner_size(SIZE)
        .with_min_inner_size(SMALLEST)
        .with_decorations(false);
    let options = eframe::NativeOptions { viewport, centered: true, ..Default::default() };
    #[cfg(feature = "robot")]
    let options = crate::robot::place(options);
    eframe::run_native(
        &format!("{NAME} Setup"),
        options,
        Box::new(move |cc| {
            furnish(&cc.egui_ctx);
            motion::set_reduced(&cc.egui_ctx, !animations());
            #[cfg(feature = "robot")]
            crate::robot::prepare(&cc.egui_ctx);
            frame::dress(cc);
            Ok(Box::new(setup))
        }),
    )
}

/// The player's fonts and colours. They are made for the dark: where Windows is set to light, egui would draw the letters for that,
/// and the row of pixels at the top of the window that is Windows' own would be white (see `frame`).
fn furnish(ctx: &Context) {
    theme::install(ctx);
    ctx.set_theme(egui::Theme::Dark);
}

/// Windows' "Animation effects". They are on unless it says otherwise.
fn animations() -> bool {
    let mut on = 1_i32;
    let _ = unsafe { SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, Some((&raw mut on).cast()), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0)) };
    on != 0
}

// The work

/// Runs install.ps1, without a window.
fn script(file: &Path, arguments: &[&str]) -> Result<(), String> {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let windows = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
    let ran = Command::new(format!("{windows}\\System32\\WindowsPowerShell\\v1.0\\powershell.exe"))
        .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(file)
        .args(arguments)
        // set by a newer PowerShell, it leads this one to modules it can't load
        .env_remove("PSModulePath")
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("PowerShell Didn't Start: {e}"))?;
    if ran.status.success() {
        return Ok(());
    }
    Err(complaint(&String::from_utf8_lossy(&ran.stderr)))
}

/// What went wrong, without where in the script: PowerShell wraps the one and puts the other after it, on a line with "At ".
fn complaint(said: &str) -> String {
    let words: Vec<&str> = said.lines().take_while(|l| !l.starts_with("At ")).flat_map(str::split_whitespace).collect();
    let text: String = words.join(" ").chars().take(150).collect();
    if text.is_empty() { "Windows Refused A Change".into() } else { text }
}

/// Another program has it.
const SHARING_VIOLATION: i32 = 32;

/// Two that work at once would pull the files from under each other. This one is alone until the file is dropped, or it ends in
/// any other way: then Windows takes the file away.
fn alone() -> Result<fs::File, String> {
    const DELETE_ON_CLOSE: u32 = 0x0400_0000;
    let (dir, mut only) = (std::env::temp_dir(), fs::OpenOptions::new());
    only.write(true).create(true).share_mode(0).custom_flags(DELETE_ON_CLOSE);
    fs::create_dir_all(&dir).and_then(|()| only.open(dir.join("mvp-setup.lock"))).map_err(|e| match e.raw_os_error() {
        Some(SHARING_VIOLATION) => format!("{NAME} Setup Is Already Running"),
        _ => e.to_string(),
    })
}

/// Whether both lead to the same folder. A program is told its path the way it was typed.
fn is_same(a: &Path, b: &Path) -> bool {
    a == b || fs::canonicalize(a).is_ok_and(|a| fs::canonicalize(b).is_ok_and(|b| a == b))
}

/// A player that runs would write its settings over the new ones, and keeps its files from being removed.
fn expect_closed() -> Result<(), String> {
    if runs_from(&folder()) { Err(format!("Close {NAME} First")) } else { Ok(()) }
}

/// One that was updated while it was open still runs, from the file that was put aside for the new one.
fn runs_from(folder: &Path) -> bool {
    let is_player = |name: &str| name == PLAYER || name.strip_prefix(PLAYER).is_some_and(|rest| rest.ends_with(".old"));
    let players = fs::read_dir(folder).into_iter().flatten().flatten().filter(|file| file.file_name().to_str().is_some_and(|name| is_player(&name.to_lowercase())));
    // a program that runs can't be written to
    players.map(|file| fs::OpenOptions::new().write(true).open(file.path())).any(|tried| tried.is_err_and(|e| e.raw_os_error() == Some(SHARING_VIOLATION)))
}

fn install(desktop: bool, features: Features, progress: impl Fn(f32)) -> Result<(), String> {
    let _alone = alone()?;
    expect_closed()?;
    put_in_place(desktop, features, progress)?;
    // the player knows best how to write that down
    let kept = Command::new(folder().join(PLAYER)).args(["--without", &features.without()]).status();
    if kept.is_ok_and(|status| status.success()) { Ok(()) } else { Err("Installed, Tools Not Saved".into()) }
}

/// The same tools again. The player may be open: the script moves its files aside, and nothing is written to its settings.
pub fn update() -> Result<(), String> {
    let _alone = alone()?;
    put_in_place(false, chosen_in_settings(), |_| {})
}

/// Where the files are unpacked: this and a number, in the folder for temporary files.
const STAGING: &str = "mvp-setup-";

/// What one that was cut off has left there. Whoever calls this is alone, so none of it is in use.
fn clear_staging(dir: &Path) {
    let is_ours = |name: &str| name.strip_prefix(STAGING).is_some_and(|number| !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()));
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        if entry.file_name().to_str().is_some_and(is_ours) && entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

/// In few words, where Windows has many.
fn why(error: &io::Error) -> String {
    if error.kind() == io::ErrorKind::StorageFull { "Disk Full".into() } else { error.to_string() }
}

fn put_in_place(desktop: bool, features: Features, progress: impl Fn(f32)) -> Result<(), String> {
    let mut pack = std::env::current_exe().and_then(|me| Pack::open(&me)).map_err(|e| e.to_string())?;
    let dir = std::env::temp_dir();
    clear_staging(&dir);
    let staging = dir.join(format!("{STAGING}{}", std::process::id()));
    let unpacked = (|| -> io::Result<()> {
        fs::create_dir_all(&staging)?;
        let whole = pack.size().max(1) as f32;
        pack.unpack(&staging, |done| progress(done as f32 / whole * UNPACKED))?;
        fs::write(staging.join(UNINSTALL), pack.program()?)
    })();
    let done = unpacked.map_err(|e| why(&e)).and_then(|()| {
        // -Update: the page for the default player is opened by a button here
        let source = staging.to_string_lossy();
        let mut arguments = vec!["-Source", &source, "-Update"];
        arguments.extend(desktop.then_some("-Desktop"));
        arguments.extend((!features.has(Feature::Trim)).then_some("-PlayerOnly"));
        script(&staging.join(SCRIPT), &arguments)
    });
    let _ = fs::remove_dir_all(&staging);
    done
}

fn uninstall() -> Result<(), String> {
    let _alone = alone()?;
    expect_closed()?;
    let dir = folder();
    // This one can't be deleted either, but it can be moved, on the same drive. Windows clears that folder now and then.
    let me = std::env::current_exe().map_err(|e| e.to_string())?;
    let inside = me.parent().is_some_and(|at| is_same(at, &dir));
    let away = dir.parent().and_then(Path::parent).unwrap_or(&dir).join("Temp").join(format!("mvp-uninstall-{}.exe", std::process::id()));
    if inside {
        away.parent().map(fs::create_dir_all).transpose().and_then(|_| fs::rename(&me, &away)).map_err(|e| e.to_string())?;
    }
    let done = script(&dir.join(SCRIPT), &["-Uninstall"]);
    if inside && done.is_err() {
        let _ = fs::rename(&away, &me);
    }
    done
}

// What comes along

/// What was chosen before, here or in the player's settings, is chosen again.
fn chosen_in_settings() -> Features {
    let settings = PathBuf::from(std::env::var_os("APPDATA").unwrap_or_default()).join(NAME).join("settings.txt");
    chosen_before(&fs::read_to_string(settings).unwrap_or_default())
}

/// As it is in the player's settings. Without ffmpeg there is nothing but the volume of the tracks to choose.
fn chosen_before(settings: &str) -> Features {
    let before = Features::in_settings(settings);
    if before.has(Feature::Trim) {
        return before;
    }
    let mut only = Features::player_only();
    only.set(Feature::Volume, before.has(Feature::Volume));
    only
}

/// The one word pressed. Without ffmpeg only the volume of the tracks can come and go by itself; every other tool brings
/// ffmpeg along, and trimming with it.
fn press(features: &mut Features, tool: Feature) {
    let on = !features.has(tool);
    features.set(tool, on);
    if on && tool != Feature::Volume {
        features.set(Feature::Trim, true);
    }
}

fn count(features: Features) -> usize {
    TOOLS.iter().filter(|(tool, _)| features.has(*tool)).count()
}

/// What there is to say about a choice.
fn told_of(features: Features) -> Option<String> {
    match count(features) {
        _ if !features.has(Feature::Trim) => Some("No Trimming".into()),
        _ if features == Features::default() => None,
        0 => Some("No Tools".into()),
        1 => Some("1 Tool".into()),
        n => Some(format!("{n} Tools")),
    }
}

/// How far it is, in words. It isn't done before it is done.
fn percent(part: f32) -> String {
    format!("{}%", ((part * 100.0 + 1e-3) as u32).min(99))
}

// The window

impl eframe::App for Setup {
    fn raw_input_hook(&mut self, ctx: &Context, raw: &mut egui::RawInput) {
        #[cfg(feature = "robot")]
        self.play_robot(ctx, raw);
        self.catch_edges(ctx, raw);
        // a key held down on one button must not press what comes after it
        let held = |key: &Key| matches!(key, Key::Enter | Key::Space) && ctx.input(|i| i.key_down(*key));
        raw.events.retain(|event| !matches!(event, Event::Key { key, pressed: true, .. } if held(key)));
    }

    #[cfg(feature = "robot")]
    fn output_hook(&mut self, _: &Context, output: &mut egui::FullOutput) {
        if let Some(robot) = &mut self.robot {
            robot.read(output);
        }
    }

    /// This is done for a minimised window too, of which nothing is drawn.
    fn logic(&mut self, ctx: &Context, _: &mut eframe::Frame) {
        self.stay(ctx);
    }

    fn ui(&mut self, ui: &mut Ui, _: &mut eframe::Frame) {
        let mut ready = || self.ready.take().and_then(|ready| ready.join().ok()).unwrap_or_else(Ready::new);
        self.ground.get_or_insert_with(|| Ground::new(ui.ctx(), ready())).fit(ui.ctx(), ui.max_rect().size());
        if let Some(does) = self.show(ui) {
            self.act(ui.ctx(), does);
        }
    }
}

/// A line of text with its letters standing on `at`; returns its right end.
fn text(p: &Painter, at: Pos2, string: &str, font: FontId, color: Color32) -> f32 {
    let galley = p.layout_no_wrap(string.to_owned(), font, color);
    let corner = standing(p, &galley, at);
    let right = corner.x + galley.size().x;
    p.galley(corner, galley, color);
    right
}

/// The same for numbers that change: each digit takes the same room.
fn figures(p: &Painter, at: Pos2, string: &str, font: FontId, color: Color32) -> f32 {
    let galley = p.layout_no_wrap("0".into(), font.clone(), color);
    let middle = standing(p, &galley, at).y + galley.size().y / 2.0;
    at.x + theme::figures(p, pos2(at.x, middle), string, &font, color)
}

/// Whether the pointer is on anything that can be pressed or pulled.
fn is_on_something(ctx: &Context) -> bool {
    let under = ctx.interaction_snapshot(|seen| seen.hovered.clone());
    under.iter().any(|id| ctx.read_response(*id).is_some_and(|response| response.sense.interactive()))
}

/// Which edge or corner of the window this point pulls at.
fn edge_of(window: Rect, at: Pos2) -> Option<ResizeDirection> {
    if !window.contains(at) || window.shrink(GRIP).contains(at) {
        return None;
    }
    let (left, right) = (at.x - window.left() < CORNER, window.right() - at.x < CORNER);
    let (top, bottom) = (at.y - window.top() < CORNER, window.bottom() - at.y < CORNER);
    Some(match (left, right, top, bottom) {
        (true, _, true, _) => ResizeDirection::NorthWest,
        (_, true, true, _) => ResizeDirection::NorthEast,
        (true, _, _, true) => ResizeDirection::SouthWest,
        (_, true, _, true) => ResizeDirection::SouthEast,
        (true, ..) => ResizeDirection::West,
        (_, true, ..) => ResizeDirection::East,
        (_, _, true, _) => ResizeDirection::North,
        _ => ResizeDirection::South,
    })
}

fn resizes(edge: ResizeDirection) -> CursorIcon {
    match edge {
        ResizeDirection::North | ResizeDirection::South => CursorIcon::ResizeVertical,
        ResizeDirection::East | ResizeDirection::West => CursorIcon::ResizeHorizontal,
        ResizeDirection::NorthEast | ResizeDirection::SouthWest => CursorIcon::ResizeNeSw,
        ResizeDirection::NorthWest | ResizeDirection::SouthEast => CursorIcon::ResizeNwSe,
    }
}

/// Something that is said to whoever can't see it, now or when it changes.
fn say(ui: &Ui, rect: Rect, what: &str, live: Live) {
    let status = ui.interact(rect, Id::unique("status"), Sense::hover());
    status.widget_info(|| WidgetInfo::labeled(Role::Label, true, what));
    ui.ctx().accesskit_node_builder(status.id, |node| node.set_live(live));
}

impl Setup {
    fn new(stage: Stage) -> Setup {
        Setup {
            told: Arc::new(Mutex::new(stage.clone())),
            stage,
            since: 0.0,
            removing: false,
            update: false,
            size: 0,
            tools: 0,
            features: Features::default(),
            desktop: false,
            ready: None,
            ground: None,
            room: Room::new(Rect::from_min_size(Pos2::ZERO, SIZE)),
            words: Words::new(SOFT),
            fresh: Default::default(),
            give: Turn::new([0.0], 0.26, glide),
            back: Turn::new([0.0], 0.6, glide),
            arrives: Turn::new([1.0], ARRIVES, |k| k),
            kinds: Turn::new([1.0], ARRIVES, |k| k),
            progress: None,
            opened: false,
            pressed: f64::NEG_INFINITY,
            early: true,
            by_key: false,
            edge: None,
            pulls: false,
            #[cfg(feature = "robot")]
            robot: crate::robot::Robot::from_environment(),
        }
    }

    fn is_working(&self) -> bool {
        matches!(self.stage, Stage::Working(_))
    }

    /// Without its files there is nothing to begin.
    fn can_begin(&self) -> bool {
        !self.is_working() && self.stage != Stage::Done && (self.size > 0 || self.removing)
    }

    fn is_choosing(&self) -> bool {
        self.can_begin() && !self.removing
    }

    fn begin(&mut self, ctx: &Context, now: f64) {
        let (told, ctx, removing, desktop, features) = (Arc::clone(&self.told), ctx.clone(), self.removing, self.desktop, self.features);
        let tell = move |now: Stage| {
            *told.lock().unwrap() = now;
            ctx.request_repaint();
        };
        tell(Stage::Working(0.0));
        // nothing can be counted while it is taken away
        self.progress = Some(Progress::new(now, if removing { 0.0 } else { UNPACKED }));
        self.enter(Stage::Working(0.0), now);
        thread::spawn(move || {
            #[cfg(feature = "robot")]
            if !crate::robot::is_real() {
                let done = crate::robot::pretend(UNPACKED, |part| tell(Stage::Working(part)));
                return tell(done.map_or_else(Stage::Failed, |()| Stage::Done));
            }
            let done = if removing { uninstall() } else { install(desktop, features, |part| tell(Stage::Working(part))) };
            tell(done.map_or_else(Stage::Failed, |()| Stage::Done));
        });
    }

    fn enter(&mut self, stage: Stage, now: f64) {
        self.stage = stage;
        self.since = now;
        self.fresh = Default::default();
        self.arrives.put([0.0]);
        self.arrives.send([1.0], now, 0.0);
        if !self.is_working() {
            self.give.put([0.0]);
        }
    }

    /// How far the work is, as it is to be shown, 0 to 1. The end of it is only taken note of when the line is there.
    fn follow(&mut self, now: f64, calm: bool) -> f32 {
        let [back] = self.back.at(now);
        let Some(progress) = &mut self.progress else { return if self.stage == Stage::Done { 1.0 } else { back } };
        let told = self.told.lock().unwrap().clone();
        match &told {
            Stage::Working(part) => progress.tell(*part, now),
            Stage::Done => progress.tell(1.0, now),
            _ => {}
        }
        let part = progress.follow(now, calm).max(back);
        match told {
            Stage::Done if part == 1.0 => {
                self.progress = None;
                self.back.put([0.0]);
                self.enter(Stage::Done, now);
            }
            Stage::Failed(why) => {
                let given = self.given(part, now);
                self.progress = None;
                self.back.put([part]);
                self.back.send([0.0], now, 0.0);
                if calm {
                    self.back.put([0.0]);
                }
                self.enter(Stage::Failed(why), now);
                // it may have failed at once: then the pointer is still on the button, and the pane where it was
                self.give.put([given]);
            }
            _ => {}
        }
        part
    }

    /// How much the pane gives. Once the work gets anywhere it is on its way, and that is over.
    fn given(&self, part: f32, now: f64) -> f32 {
        let [give] = self.give.at(now);
        if self.is_working() { give * (1.0 - part * 8.0).max(0.0) } else { give }
    }

    /// All there is to see. Returns what is to be done, and does none of it: so it can be tried out without a window.
    fn show(&mut self, ui: &mut Ui) -> Option<Does> {
        let ctx = ui.ctx().clone();
        let (now, calm) = (ctx.input(|i| i.time), motion::reduced(&ctx));
        self.room = Room::new(ui.max_rect());
        let Room { window, foot, play: mark, .. } = self.room;
        self.open(&ctx, now, calm);
        let part = self.follow(now, calm);
        if ctx.input(|i| i.pointer.any_pressed()) {
            self.pressed = now;
        }
        let deaf = self.since + DEAF;
        self.early = now < deaf || (ctx.input(|i| i.pointer.any_click()) && self.pressed < deaf);

        let working = self.is_working();
        let on_pixel = |v: f32| (v * ctx.pixels_per_point()).round() / ctx.pixels_per_point();
        let wide = window.width();
        let edge = on_pixel(if self.removing { wide * part } else { wide * (1.0 - part) - self.given(part, now) }.max(0.0));

        self.draw_ground(ui.painter(), edge, now, calm);
        let mut gives = false;
        let mut begins = false;
        if self.can_begin() && !self.removing {
            let play = ui.interact(mark.rect(), Id::unique("play"), Sense::CLICK | Sense::DRAG);
            ctx.accesskit_node_builder(play.id, |node| node.set_hidden());
            // a pull that begins on it is one at the window
            if play.drag_started() {
                self.move_window(&ctx);
            }
            let on_it = |at: Option<Pos2>| at.is_some_and(|at| mark.has(at));
            if play.hovered() && on_it(play.hover_pos()) {
                gives = true;
                ctx.set_cursor_icon(CursorIcon::PointingHand);
            }
            begins = self.is_pressed(&play) && on_it(play.interact_pointer_pos());
        }

        let [arrived] = self.arrives.at(now);
        if !self.removing && self.size > 0 && self.stage != Stage::Done {
            // they lie on the pane, and leave with it
            let pane = Rect::from_min_max(window.min, pos2(edge, foot));
            let mut ui = ui.new_child(egui::UiBuilder::new().scope_id(Id::unique("pane")).max_rect(pane));
            ui.shrink_clip_rect(pane);
            let shown = [f32::from(u8::from(self.is_choosing()))];
            if calm { self.kinds.put(shown) } else { self.kinds.send(shown, now, 0.0) }
            let [shown] = self.kinds.at(now);
            if shown > 0.0 {
                ui.set_opacity(shown);
                self.kinds(&mut ui, now, calm);
                ui.set_opacity(1.0);
            }
            self.all_words(&mut ui, now, calm);
        }
        let (does, on_main) = self.bar(ui, part, edge, arrived, calm);
        self.captions(ui, working);
        // the whole ground moves the window. It isn't something to interact with, or it would take the press from the buttons on it
        if ctx.input(|i| i.pointer.primary_pressed()) && !is_on_something(&ctx) {
            self.move_window(&ctx);
        }
        // a button that has just come knows of the pointer on it only in the next frame
        if self.is_choosing() && !calm && now > self.since {
            self.give.send([if gives || on_main { GIVE } else { 0.0 }], now, 0.0);
        }
        if !working && !self.early && ctx.input(|i| i.key_pressed(Key::Escape)) {
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }
        if let Some(edge) = self.edge {
            ctx.set_cursor_icon(resizes(edge));
        }
        self.go_on(&ctx, now, calm);
        does.or(begins.then_some(Does::Begin))
    }

    fn act(&mut self, ctx: &Context, does: Does) {
        match does {
            Does::Begin => self.begin(ctx, ctx.input(|i| i.time)),
            Does::Close => ctx.send_viewport_cmd(ViewportCommand::Close),
            Does::Open => {
                start(&mut Command::new(folder().join(PLAYER)));
                ctx.send_viewport_cmd(ViewportCommand::Close);
            }
            // Windows leaves this choice to its own page
            Does::SetAsDefault => show_page("ms-settings:defaultapps?registeredAppUser=mvp"),
        }
    }

    /// Half an installation is worse than waiting for the rest.
    fn stay(&self, ctx: &Context) {
        if ctx.input(|i| i.viewport().close_requested()) && matches!(*self.told.lock().unwrap(), Stage::Working(_)) {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
        }
    }

    /// The first time it is seen, the words come into focus: that is how it works here.
    fn open(&mut self, ctx: &Context, now: f64, calm: bool) {
        if self.opened {
            return;
        }
        // Windows shows the window when there is something to see on it, so what moves begins after that
        self.opened = ctx.cumulative_frame_nr() > 0;
        self.since = now;
        for (n, turn) in self.words.turns.iter_mut().enumerate() {
            let rest = look(self.features.has(TOOLS[n].0), false, false, false, false);
            if calm {
                turn.put(rest);
            } else if self.opened {
                turn.send(rest, now, n as f32 * SWEEP);
            }
        }
        ctx.request_repaint();
    }

    fn is_pressed(&self, response: &Response) -> bool {
        response.clicked() && !self.early
    }

    fn move_window(&mut self, ctx: &Context) {
        #[cfg(feature = "robot")]
        if let Some(robot) = &mut self.robot {
            robot.pulled += 1;
            return;
        }
        ctx.send_viewport_cmd(ViewportCommand::StartDrag);
    }

    /// Before each frame: what the pointer does on the edge of the window is about its size, and nothing in it hears of that.
    fn catch_edges(&mut self, ctx: &Context, raw: &mut egui::RawInput) {
        // one that fills the screen has no edges
        let window = (!raw.viewport().maximized.unwrap_or(false)).then_some(self.room.window);
        let edge = |at: Pos2| window.and_then(|window| edge_of(window, at));
        let mut down = ctx.input(|i| i.pointer.any_down());
        let mut pulled = None;
        raw.events.retain_mut(|event| match *event {
            // what is held down goes on as it began
            Event::PointerMoved(at) if !down => {
                self.edge = edge(at);
                if self.edge.is_some() {
                    *event = Event::PointerGone;
                }
                true
            }
            Event::PointerGone => {
                self.edge = None;
                true
            }
            Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, .. } => {
                let ours = if pressed { edge(pos).is_some() } else { self.pulls };
                self.pulls = ours && pressed;
                if self.pulls {
                    pulled = edge(pos);
                }
                down = pressed && !ours;
                !ours
            }
            _ => true,
        });
        if let Some(edge) = pulled {
            self.pull_edge(ctx, edge);
        }
    }

    fn pull_edge(&mut self, ctx: &Context, edge: ResizeDirection) {
        #[cfg(feature = "robot")]
        if let Some(robot) = &mut self.robot {
            robot.resized.push(edge);
            return;
        }
        ctx.send_viewport_cmd(ViewportCommand::BeginResize(edge));
    }

    /// Asks for the next picture only when something will look different then.
    fn go_on(&self, ctx: &Context, now: f64, calm: bool) {
        let words = self.words.turns.iter().filter_map(|turn| turn.rests(now));
        let turns = words.chain([self.give, self.back, self.arrives, self.kinds].into_iter().filter_map(|turn| turn.rests(now)));
        let line = self.progress.as_ref().filter(|_| !calm).map(|progress| progress.next(1.0 / self.room.window.width() / ctx.pixels_per_point()));
        let mark = (self.stage == Stage::Done && !self.removing && ((now - self.since) as f32) < LOGO_FADES).then_some(0.0);
        if let Some(rests) = turns.chain(line).chain(mark).reduce(f32::min) {
            ctx.request_repaint_after_secs(rests);
        }
    }

    // What is seen

    fn draw_ground(&self, p: &Painter, edge: f32, now: f64, calm: bool) {
        let Some(ground) = &self.ground else { return };
        let on_pixel = |v: f32| (v * p.pixels_per_point()).round() / p.pixels_per_point();
        let hair = p.pixels_per_point().round().max(1.0) / p.pixels_per_point();
        let Room { window, play, .. } = self.room;
        let foot = on_pixel(self.room.foot);
        let clear = Rect::from_min_max(pos2(edge, 0.0), pos2(window.right(), foot));
        let pane = Rect::from_min_max(Pos2::ZERO, pos2(edge, foot));
        if !clear.is_positive() {
            return ground.glass(p, &play);
        }
        ground.glass(&p.with_clip_rect(window.with_min_y(foot)), &play);
        if pane.is_positive() {
            ground.glass(&p.with_clip_rect(pane), &play);
        }
        {
            let p = p.with_clip_rect(clear);
            ground.clear(&p);
            self.draw_play(&p, now, calm);
            if edge > 0.0 {
                // what the pane throws on what lies behind it
                let shadow = Rect::from_min_size(clear.min, vec2(SHADOW, clear.height()));
                slope(&p, shadow, false, &SHADOW_FALLS.map(|(at, dark)| (at, theme::shade(dark))));
            }
        }
        p.rect_filled(Rect::from_min_size(pos2(edge, foot), vec2(window.right() - edge, hair)), 0.0, theme::veil(20.0));
        if edge > 0.0 {
            let line = Rect::from_min_size(pos2(on_pixel(edge - 1.0), 0.0), vec2(on_pixel(2.0), foot));
            slope(p, line, true, &[(0.0, 50.0), (0.22, 100.0), (1.0, 55.0)].map(|(at, light)| (at, theme::veil(light))));
        }
    }

    /// The mark, white where the picture is clear. When all of that is, it grows a little and is gone.
    fn draw_play(&self, p: &Painter, now: f64, calm: bool) {
        let gone = if self.stage == Stage::Done { (now - self.since) as f32 } else { 0.0 };
        let shown = 1.0 - gone / LOGO_FADES;
        if shown <= 0.0 {
            return;
        }
        let large = if calm || gone == 0.0 { 1.0 } else { 1.0 + 0.16 * settle((gone / LOGO_GROWS).min(1.0)) };
        let Play { middle, .. } = self.room.play;
        let outline = self.room.play.outline().into_iter().map(|at| middle + (at - middle) * large).collect();
        p.add(Shape::convex_polygon(outline, T1.gamma_multiply(shown), Stroke::NONE));
    }

    /// Everything, or only what plays.
    fn kinds(&mut self, ui: &mut Ui, now: f64, calm: bool) {
        let mut left = SIDE - PAD;
        for (name, features, on) in [
            ("Everything", Features::default(), self.features == Features::default()),
            ("Player Only", Features::player_only(), !self.features.has(Feature::Trim)),
        ] {
            // the one that is chosen is heavier, and must not push the other
            let width = theme::wide(ui.painter(), name, &theme::strong(13.0)) + 2.0 * PAD;
            let rect = Rect::from_min_size(pos2(left, self.room.kinds), vec2(width, KINDS_HIGH));
            left = rect.right();
            let response = ui.interact(rect, Id::unique(name), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
            response.widget_info(|| WidgetInfo::selected(Role::RadioButton, true, on, name));
            ui.painter().rect_filled(rect, 6.0, theme::veiled(ui, &response, 0.0, 11.0, 18.0));
            let lit = ui.ctx().animate_bool_with_time(response.id.with("lit"), on || response.hovered(), 0.12);
            let font = if on { theme::strong(13.0) } else { theme::text(13.0) };
            text(ui.painter(), pos2(rect.left() + PAD, rect.top() + KIND_STANDS), name, font, T2.lerp_to_gamma(T1, lit));
            theme::focus_ring(ui, &response, rect.shrink(4.0), 2.0);
            // what goes is still seen for a moment
            if self.is_choosing() && self.is_pressed(&response) {
                self.features = features;
                self.sweep(features == Features::default(), now, calm);
            }
        }
    }

    /// The words follow one after the other: down to the last one, or `up` again from it.
    fn sweep(&mut self, up: bool, now: f64, calm: bool) {
        for (n, turn) in self.words.turns.iter_mut().enumerate() {
            let place = if up { TOOLS.len() - 1 - n } else { n };
            let rest = look(self.features.has(TOOLS[n].0), false, false, false, false);
            if calm { turn.put(rest) } else { turn.send(rest, now, place as f32 * SWEEP) }
        }
    }

    fn all_words(&mut self, ui: &mut Ui, now: f64, calm: bool) {
        for (n, (tool, name)) in TOOLS.into_iter().enumerate() {
            let top = self.room.words + n as f32 * WORD_HIGH;
            let rect = Rect::from_min_size(pos2(SIDE - PAD, top), vec2(Words::width(ui.painter(), n) + 2.0 * PAD, WORD_HIGH));
            let mut seen: Look = look_left(self.features.has(tool));
            if self.is_choosing() {
                let response = ui.interact(rect, Id::unique(name), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
                if self.is_pressed(&response) {
                    press(&mut self.features, tool);
                    self.fresh[n] = true;
                }
                let on = self.features.has(tool);
                response.widget_info(|| WidgetInfo::selected(Role::CheckBox, true, on, name));
                let (over, keys) = (response.contains_pointer() && response.hovered(), response.has_focus());
                self.fresh[n] &= over || keys;
                seen = look(on, over, over && response.is_pointer_button_down_on(), keys, self.fresh[n]);
                theme::focus_ring(ui, &response, rect.shrink(4.0), 2.0);
            }
            if calm {
                self.words.turns[n].put(seen);
            } else if self.opened {
                self.words.turns[n].send(seen, now, 0.0);
            }
            self.words.draw(ui.painter(), n, pos2(SIDE, top + WORD_STANDS), now);
        }
    }

    /// The foot: the name, what there is to say, and what there is to do. Returns what is to be done, and whether the pointer is
    /// on the button that carries on.
    fn bar(&mut self, ui: &mut Ui, part: f32, edge: f32, arrived: f32, calm: bool) -> (Option<Does>, bool) {
        let ctx = ui.ctx().clone();
        let Room { window, bar, stands, .. } = self.room;
        let name = text(ui.painter(), pos2(SIDE, stands), NAME, theme::heading(), T1);
        let said = name + AFTER_NAME;
        let mut ui = ui.new_child(egui::UiBuilder::new().scope_id(Id::unique("bar")).max_rect(ui.max_rect()));
        ui.set_opacity(arrived);
        let ui = &mut ui;
        let row = Rect::from_min_max(pos2(said, bar), pos2(window.right() - SIDE, bar + BAR_HIGH));

        // from the right, the one that carries on first
        let begin = if self.removing { "Uninstall" } else if self.update { "Update" } else { "Install" };
        let buttons: &[(&str, Fill, Does)] = match self.stage {
            Stage::Ready if self.removing => &[(begin, Fill::Light, Does::Begin), ("Cancel", Fill::Quiet, Does::Close)],
            Stage::Ready => &[(begin, Fill::Light, Does::Begin)],
            Stage::Working(_) => &[],
            Stage::Done if self.removing => &[("Close", Fill::Light, Does::Close)],
            Stage::Done => &[("Open", Fill::Light, Does::Open), ("Set As Default", Fill::Quiet, Does::SetAsDefault)],
            Stage::Failed(_) if self.can_begin() => &[("Try Again", Fill::Light, Does::Begin), ("Close", Fill::Quiet, Does::Close)],
            Stage::Failed(_) => &[("Close", Fill::Light, Does::Close)],
        };
        let mut right = row.right();
        let mut placed = Vec::new();
        for (name, fill, does) in buttons {
            let rect = Rect::from_min_max(pos2(right - theme::button_width(ui, name, 92.0), row.top()), pos2(right, row.bottom()));
            right = rect.left() - 8.0;
            placed.push((rect, *name, *fill, *does));
        }

        match self.stage.clone() {
            Stage::Ready if self.removing => self.line(ui, said, "Your Clips And Settings Stay"),
            Stage::Ready => {
                self.choice(ui, said);
                let width = theme::wide(ui.painter(), DESKTOP, &theme::text(13.0)) + 24.0;
                let left = right + 8.0 - 20.0 - width;
                // a little wider than it is: at some sizes of a pixel its text would think it has no room
                let rect = Rect::from_min_max(pos2(left, row.top()), pos2(left + width + 2.0, row.bottom()));
                let mut ui = ui.new_child(egui::UiBuilder::new().scope_id(Id::unique("desktop")).max_rect(rect));
                ui.spacing_mut().interact_size.y = BAR_HIGH;
                let before = self.desktop;
                theme::check(&mut ui, &mut self.desktop, DESKTOP);
                if self.early {
                    self.desktop = before;
                }
            }
            Stage::Working(_) if self.removing => self.line(ui, said, "Removing"),
            Stage::Working(_) => self.ride(ui, said, part, edge, calm),
            Stage::Done => self.line(ui, said, if self.removing { "Removed" } else { "Installed" }),
            Stage::Failed(why) => reason(ui, row.with_max_x(right + 8.0 - 16.0), stands, &why),
        }

        // Enter takes the one that carries on, unless another has the focus
        let free = ctx.memory(|m| m.focused().is_none());
        let enter = free && !self.early && ctx.input(|i| i.key_pressed(Key::Enter));
        let mut does = None;
        let mut on_main = false;
        for (n, (rect, name, fill, what)) in placed.into_iter().enumerate().rev() {
            let response = theme::button_at(ui, rect, Id::unique(name), name, fill, true);
            let main = n == 0;
            if main && std::mem::take(&mut self.by_key) {
                response.request_focus();
            }
            on_main = main && response.hovered();
            if self.is_pressed(&response) || (main && enter) {
                does = Some(what);
                self.by_key = what == Does::Begin && response.has_focus();
            }
        }
        (does, on_main)
    }

    /// How large it will be. Only without trimming ffmpeg stays behind.
    fn takes(&self) -> String {
        let left_out = if self.features.has(Feature::Trim) { 0 } else { self.tools };
        format!("{} MB", (self.size - left_out) / 1_000_000)
    }

    /// How much comes along, and how large that is.
    fn choice(&self, ui: &Ui, left: f32) {
        let size = self.takes();
        let (p, mut at) = (ui.painter(), pos2(left, self.room.stands));
        let told = told_of(self.features);
        if let Some(told) = &told {
            at.x = figures(p, at, told, theme::text(13.0), T2) + BETWEEN;
        }
        let right = figures(p, at, &size, theme::text(13.0), T2);
        let all = told.map_or(size.clone(), |told| format!("{told}, {size}"));
        say(ui, self.in_bar(left, right), &all, Live::Polite);
    }

    fn line(&self, ui: &Ui, left: f32, what: &str) {
        let right = text(ui.painter(), pos2(left, self.room.stands), what, theme::text(13.0), T2);
        say(ui, self.in_bar(left, right), what, Live::Polite);
    }

    fn in_bar(&self, left: f32, right: f32) -> Rect {
        Rect::from_min_max(pos2(left, self.room.bar), pos2(right, self.room.bar + BAR_HIGH))
    }

    /// How far it is rides along with the edge of the pane, between the name and the right side.
    fn ride(&self, ui: &Ui, dock: f32, part: f32, edge: f32, calm: bool) {
        const LAST: &str = "Adding It To Windows";
        let p = ui.painter();
        let (large, small) = (theme::heading(), theme::text(13.0));
        let width = PERCENT + BETWEEN + theme::wide(p, LAST, &small);
        let far = self.room.window.right() - SIDE - width;
        let left = if calm { dock } else { edge.min(far).max(dock) };
        let done = percent(part);
        figures(p, pos2(left + PERCENT - theme::figures_width(p, &done, &large), self.room.stands), &done, large, T1);
        let doing = if part >= UNPACKED { LAST } else { "Unpacking" };
        text(p, pos2(left + PERCENT + BETWEEN, self.room.stands), doing, small, T2);
        let rect = self.in_bar(left, left + width);
        let bar = ui.interact(rect, Id::unique("progress"), Sense::hover());
        bar.widget_info(|| WidgetInfo { role: Role::ProgressIndicator, ..WidgetInfo::slider(true, f64::from(part * 100.0).floor(), "Installation") });
        ui.ctx().accesskit_node_builder(bar.id, |node| {
            node.set_min_numeric_value(0.0);
            node.set_max_numeric_value(100.0);
        });
        say(ui, rect, doing, Live::Polite);
    }

    fn captions(&self, ui: &mut Ui, working: bool) {
        let window = self.room.window;
        for (i, name) in [(1.0, "Minimise"), (0.0, "Close Window")] {
            let rect = Rect::from_min_size(pos2(window.right() - CAPTION * (i + 1.0), window.top()), vec2(CAPTION, TITLE));
            let is_close = i == 0.0;
            let response = ui.interact(rect, Id::unique(name), if is_close && working { Sense::hover() } else { Sense::click() });
            response.widget_info(|| WidgetInfo::labeled(Role::Button, !(is_close && working), name));
            let red = is_close && !working && response.hovered();
            let back = if red { theme::CLOSE } else { theme::veiled(ui, &response, 0.0, if is_close { 0.0 } else { 12.0 }, 18.0) };
            ui.painter().rect_filled(rect, 0.0, back);
            let color = if is_close && working { T3 } else { T1 };
            let icon = if is_close { icons::close } else { icons::minimise };
            icon(ui.painter(), rect.center(), color);
            theme::focus_ring(ui, &response, rect.shrink(6.0), 2.0);
            if self.is_pressed(&response) {
                ui.ctx().send_viewport_cmd(if is_close { ViewportCommand::Close } else { ViewportCommand::Minimized(true) });
            }
        }
    }
}

/// Why it didn't work, on two lines at most. What has no room there is in the tooltip.
fn reason(ui: &Ui, rect: Rect, stands: f32, why: &str) {
    let format = egui::text::TextFormat { font_id: theme::text(13.0), color: ERROR, line_height: Some(18.0), ..Default::default() };
    let mut job = egui::text::LayoutJob::single_section(why.to_owned(), format);
    job.wrap = egui::text::TextWrapping { max_width: rect.width(), max_rows: 2, ..Default::default() };
    let galley = ui.painter().fonts_mut(|f| f.layout_job(job));
    let corner = if galley.rows.len() == 1 {
        standing(ui.painter(), &galley, pos2(rect.left(), stands))
    } else {
        pos2(rect.left(), rect.center().y - galley.size().y / 2.0)
    };
    let elided = galley.elided;
    ui.painter().galley(corner, galley, ERROR);
    say(ui, rect, why, Live::Assertive);
    if elided {
        theme::tip(ui.interact(rect, Id::unique("reason"), Sense::hover()), why, "");
    }
}

/// Another program, which goes on by itself.
fn start(program: &mut Command) {
    #[cfg(feature = "robot")]
    if !crate::robot::is_real() {
        return eprintln!("robot: would start {program:?}");
    }
    let _ = program.spawn();
}

/// A page of Windows' settings. Not by way of Explorer: for that a "=" ends the address, and it opens Documents instead.
fn show_page(address: &str) {
    #[cfg(feature = "robot")]
    if !crate::robot::is_real() {
        return eprintln!("robot: would open {address}");
    }
    unsafe { ShellExecuteW(None, None, &HSTRING::from(address), None, None, SW_SHOWNORMAL) };
}

#[cfg(feature = "robot")]
impl Setup {
    /// One step of the script, and what only the window can do for it.
    fn play_robot(&mut self, ctx: &Context, raw: &mut egui::RawInput) {
        let is_working = self.is_working();
        let Some(robot) = &mut self.robot else { return };
        robot.play(ctx, raw, is_working);
        let (now, order) = (robot.time, robot.order.take());
        let (frames, pulled, resized, seconds) = (robot.frames, robot.pulled, robot.resized.clone(), robot.seconds());
        match order.as_deref().and_then(|order| order.split_once(' ').or(Some((order, "")))) {
            Some(("stage", what)) => {
                let (stage, rest) = what.split_once(' ').unwrap_or((what, ""));
                let stage = match stage {
                    "working" => Stage::Working(rest.parse().unwrap_or(0.5)),
                    "done" => Stage::Done,
                    "failed" => Stage::Failed(rest.to_owned()),
                    _ => Stage::Ready,
                };
                self.progress = None;
                self.back.put([if let Stage::Working(part) = stage { part } else { 0.0 }]);
                self.enter(stage, now);
            }
            Some(("state", _)) => {
                let part = self.progress.as_mut().map_or(-1.0, |progress| progress.follow(now, false));
                let look = |turn: &Turn<2>| format!("{:.2}/{:.2}", turn.at(now)[0], turn.at(now)[1]);
                let looks: Vec<String> = self.words.turns.iter().map(look).collect();
                let focus = ctx.memory(|m| m.focused()).and_then(|id| ctx.read_response(id)).map(|r| r.rect.center());
                eprintln!(
                    "STATE stage {:?}, part {part:.4}, without {:?}, told {:?}, desktop {}, words {looks:?}, give {:?}, focus {focus:?}, \
                     pulled {pulled}, resized {resized:?}, edge {:?}, size {:?}, frames {frames}, at {now:.3}, real {seconds:.3}",
                    self.stage, self.features.without(), told_of(self.features), self.desktop, self.give.at(now), self.edge, self.room.window.size(),
                );
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_error_is_whole_and_without_where_it_was() {
        let said = "Copy-Item : Cannot find path 'C:\\x' because \r\nit does not exist.\r\nAt C:\\install.ps1:78 char:5\r\n+ Copy-Item\r\n";
        assert_eq!(complaint(said), "Copy-Item : Cannot find path 'C:\\x' because it does not exist.");
        assert_eq!(complaint(""), "Windows Refused A Change");
    }

    #[test]
    fn the_script_runs_and_complains_in_a_folder_with_any_name() {
        let dir = std::env::temp_dir().join(format!("mvp-script-{} O'Brien & J\u{f6}rg \u{41f}\u{451}\u{442}\u{440} \u{7530}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join(SCRIPT);
        // what the real one does about its errors, and an error that names the folder
        let real = include_str!("../../scripts/install.ps1");
        let begins = real.find("$ErrorActionPreference").unwrap()..real.find("$name =").unwrap();
        let last = "[IO.File]::WriteAllText((Join-Path $Source 'told'), $Source)\nGet-Item -LiteralPath (Join-Path $Source 'missing')\n'went on'\n";
        fs::write(&file, format!("param([string]$Source, [switch]$Update)\n{}{last}", &real[begins])).unwrap();
        let source = dir.to_string_lossy();
        let why = script(&file, &["-Source", &source, "-Update"]).unwrap_err();
        let missing = format!("Cannot find path '{}' because it does not exist.", dir.join("missing").display());
        assert_eq!((why, fs::read_to_string(dir.join("told")).unwrap().as_str()), (missing.chars().take(150).collect(), &*source));
        fs::remove_dir_all(&dir).unwrap();
        assert!(script(&file, &[]).is_err());
    }

    /// Every file in a folder with what is in it.
    fn all_in(dir: &Path) -> Vec<(String, String)> {
        let mut all: Vec<_> = fs::read_dir(dir).unwrap().flatten().map(|file| (file.file_name().to_string_lossy().into_owned(), fs::read_to_string(file.path()).unwrap_or_default())).collect();
        all.sort();
        all
    }

    #[test]
    fn all_files_are_exchanged_or_none() {
        let dir = std::env::temp_dir().join(format!("mvp-exchange-{}", std::process::id()));
        let there = dir.join("there");
        fs::create_dir_all(&there).unwrap();
        // that part of the real one, for a folder of the test's own
        let real = include_str!("../../scripts/install.ps1");
        let part = |from: &str, to: &str| real[real.find(from).unwrap()..].split_once(to).unwrap().0.to_owned();
        let parts = [part("$ErrorActionPreference", "$name ="), part("$ffmpeg = ", "$classes ="), part("function Move-File", "# Explorer keeps")].concat();
        let files = ["avcodec-62.dll", "libmpv-2.dll", "swscale-9.dll", "mvp.exe"];
        let list = files.map(|name| format!("(Join-Path $Source '{name}')")).join(", ");
        let file = dir.join(SCRIPT);
        fs::write(&file, format!("param([string]$Source)\n$dest = Join-Path $Source 'there'\n{parts}\nRemove-Leftovers\nInstall-Files @({list})\nRemove-Leftovers\n")).unwrap();
        files.iter().for_each(|name| fs::write(dir.join(name), "new").unwrap());
        let before = [("libmpv-2.dll", "old"), ("mine.old", "mine"), ("mvp.exe", "old"), ("swscale-9.dll", "old")];
        before.iter().for_each(|(name, text)| fs::write(there.join(name), text).unwrap());
        let before = all_in(&there);
        // what was left the last time doesn't matter
        fs::write(there.join("mvp.exe.639021234567890123.old"), "older").unwrap();
        fs::write(there.join("libmpv-2.dll.new"), "half").unwrap();

        // the third can't be moved, as some program that looks at it is in the way. Another one looks at the first, which is new by
        // then, and still does when that is to go back
        let look_at = |name: &str| fs::OpenOptions::new().read(true).share_mode(1).open(there.join(name));
        let held = look_at("swscale-9.dll").unwrap();
        thread::scope(|scope| {
            scope.spawn(|| {
                let since = std::time::Instant::now();
                while since.elapsed() < std::time::Duration::from_secs(60) {
                    if let Ok(_held) = look_at("avcodec-62.dll") {
                        return thread::sleep(std::time::Duration::from_secs(4));
                    }
                    thread::sleep(std::time::Duration::from_millis(1));
                }
            });
            assert_eq!(script(&file, &["-Source", &dir.to_string_lossy()]), Err("File In Use".into()));
        });
        drop(held);
        assert_eq!(all_in(&there), before);
        // one of them is missing
        fs::rename(dir.join("mvp.exe"), dir.join("away")).unwrap();
        assert!(script(&file, &["-Source", &dir.to_string_lossy()]).is_err());
        fs::rename(dir.join("away"), dir.join("mvp.exe")).unwrap();
        assert_eq!(all_in(&there), before);
        // one that lets go of it soon is waited for
        let held = look_at("swscale-9.dll").unwrap();
        let soon = thread::spawn(move || {
            thread::sleep(std::time::Duration::from_millis(1500));
            drop(held);
        });
        assert_eq!(script(&file, &["-Source", &dir.to_string_lossy()]), Ok(()));
        soon.join().unwrap();
        let after = [("avcodec-62.dll", "new"), ("libmpv-2.dll", "new"), ("mine.old", "mine"), ("mvp.exe", "new"), ("swscale-9.dll", "new")];
        assert_eq!(all_in(&there), after.map(|(name, text)| (name.to_owned(), text.to_owned())));

        // over a program that runs, which goes on under another name
        fs::copy(r"C:\Windows\System32\PING.EXE", there.join(PLAYER)).unwrap();
        let mut running = Command::new(there.join(PLAYER)).args(["-n", "60", "127.0.0.1"]).stdout(std::process::Stdio::null()).creation_flags(0x0800_0000).spawn().unwrap();
        assert!(runs_from(&there));
        assert_eq!(script(&file, &["-Source", &dir.to_string_lossy()]), Ok(()));
        let aside = |all: Vec<(String, String)>| all.into_iter().filter(|(name, _)| name.starts_with("mvp.exe.")).count();
        assert_eq!((fs::read_to_string(there.join(PLAYER)).unwrap().as_str(), aside(all_in(&there)), runs_from(&there)), ("new", 1, true));
        running.kill().unwrap();
        running.wait().unwrap();
        let since = std::time::Instant::now();
        while runs_from(&there) && since.elapsed() < std::time::Duration::from_secs(10) {
            thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(!runs_from(&there));
        assert_eq!(script(&file, &["-Source", &dir.to_string_lossy()]), Ok(()));
        assert_eq!(aside(all_in(&there)), 0);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn only_our_own_leftovers_go() {
        let dir = std::env::temp_dir().join(format!("mvp-leftovers-{}", std::process::id()));
        for name in ["mvp-setup-123", "mvp-setup-mine", "mvp-setup-", "other"] {
            fs::create_dir_all(dir.join(name)).unwrap();
            fs::write(dir.join(name).join("file"), "x").unwrap();
        }
        fs::write(dir.join("mvp-setup-7"), "a file").unwrap();
        clear_staging(&dir);
        assert_eq!(all_in(&dir).into_iter().map(|(name, _)| name).collect::<Vec<_>>(), ["mvp-setup-", "mvp-setup-7", "mvp-setup-mine", "other"]);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn only_one_works_at_a_time() {
        let first = alone().unwrap();
        assert_eq!(alone().unwrap_err(), "MVP Setup Is Already Running");
        drop(first);
        assert!(alone().is_ok() && !std::env::temp_dir().join("mvp-setup.lock").exists());
    }

    #[test]
    fn a_folder_is_the_same_however_it_is_written() {
        let dir = std::env::temp_dir();
        let shouted = PathBuf::from(dir.to_string_lossy().to_uppercase());
        assert!(is_same(&dir, &shouted) && is_same(&dir.join("missing"), &dir.join("missing")));
        assert!(!is_same(&dir, dir.parent().unwrap()) && !is_same(&dir, &dir.join("missing")));
    }

    #[test]
    fn what_is_pressed_comes_along_or_stays() {
        let told = |features: Features| told_of(features).unwrap_or_default();
        let mut some = Features::default();
        assert_eq!(told_of(some), None);
        press(&mut some, Feature::Upscale);
        press(&mut some, Feature::Merge);
        assert_eq!((told(some).as_str(), some.without().as_str()), ("7 Tools", "upscale,merge"));
        // all of them again is everything
        press(&mut some, Feature::Merge);
        press(&mut some, Feature::Upscale);
        assert!(some == Features::default() && told_of(some).is_none());
        // without any tool there is still trimming, and ffmpeg for it
        TOOLS[1..].iter().for_each(|(tool, _)| press(&mut some, *tool));
        assert_eq!(told(some), "1 Tool");
        press(&mut some, TOOLS[0].0);
        assert!(told(some) == "No Tools" && some.has(Feature::Trim));
    }

    #[test]
    fn only_a_tool_that_needs_ffmpeg_brings_it_back() {
        let mut only = Features::player_only();
        for on in [false, true] {
            press(&mut only, Feature::Volume);
            assert!(only.has(Feature::Volume) == on && !only.has(Feature::Trim) && told_of(only).as_deref() == Some("No Trimming"));
        }
        assert!(only == Features::player_only());
        press(&mut only, Feature::Blur);
        assert!(only.has(Feature::Trim) && told_of(only).as_deref() == Some("2 Tools"));
        // and it stays when that one goes again
        press(&mut only, Feature::Blur);
        assert!(only.has(Feature::Trim) && told_of(only).as_deref() == Some("1 Tool"));
    }

    #[test]
    fn what_was_chosen_before_is_chosen_again() {
        assert!(chosen_before("") == Features::default() && chosen_before("volume=30\r\nwithout=\r\n") == Features::default());
        assert_eq!(chosen_before("without=blur,fit").without(), "fit,blur");
        assert!(chosen_before(&format!("without={}", Features::player_only().without())) == Features::player_only());
        // no trimming, but tools that can't be without it: there is no such thing here
        assert!(chosen_before("without=trim") == Features::player_only());
        assert!(!chosen_before("without=trim,volume").has(Feature::Volume));
    }

    #[test]
    fn the_size_is_that_of_the_files_that_come_along() {
        let mut setup = Setup { size: 332_900_000, tools: 201_000_000, ..Setup::new(Stage::Ready) };
        assert_eq!(setup.takes(), "332 MB");
        setup.features = Features::player_only();
        assert_eq!(setup.takes(), "131 MB");
        press(&mut setup.features, Feature::Share);
        assert_eq!(setup.takes(), "332 MB");
    }

    #[test]
    fn a_hundred_percent_is_never_said_before_the_end() {
        assert_eq!([0.0, 0.05, 0.46, 0.4599, 0.8999, 0.9, 0.9999, 1.0].map(percent), ["0%", "5%", "46%", "45%", "89%", "90%", "99%", "99%"]);
    }

    /// The window without a window, and a hand for the mouse and the keys.
    struct Tried {
        ctx: Context,
        setup: Setup,
        size: egui::Vec2,
        maximised: bool,
        now: f64,
        /// in how long it wants to be drawn again
        again: std::time::Duration,
        cursor: CursorIcon,
    }

    /// Where these are. On the mark is also on the pane, but on none of the words.
    const MARK: Pos2 = pos2(390.0, 250.0);
    const EMPTY: Pos2 = pos2(400.0, 440.0);
    const MAIN: Pos2 = pos2(SIZE.x - SIDE - 46.0, SIZE.y - FOOT + BAR_BELOW + BAR_HIGH / 2.0);
    const FIRST_WORD: Pos2 = pos2(60.0, 100.0);

    impl Tried {
        fn new(stage: Stage, removing: bool) -> Tried {
            let ctx = Context::default();
            furnish(&ctx);
            let size = if removing { 0 } else { 332_000_000 };
            let setup = Setup { size, removing, ..Setup::new(stage) };
            let mut tried = Tried { ctx, setup, size: SIZE, maximised: false, now: 0.0, again: Default::default(), cursor: Default::default() };
            // it counts as open from the second frame on
            tried.wait(0.0);
            tried.wait(1.0);
            tried
        }

        /// One frame: what the window wants to have done, and whether it is to be moved, resized or closed.
        fn frame(&mut self, events: Vec<Event>) -> (Option<Does>, Vec<ViewportCommand>) {
            self.now += 0.01;
            let screen_rect = Some(Rect::from_min_size(Pos2::ZERO, self.size));
            let mut does = None;
            let mut raw = egui::RawInput { screen_rect, time: Some(self.now), events, ..Default::default() };
            raw.viewports.entry(raw.viewport_id).or_default().maximized = Some(self.maximised);
            self.setup.catch_edges(&self.ctx, &mut raw);
            let mut output = self.ctx.run_ui(raw, |ui| does = self.setup.show(ui));
            output.textures_delta.clear();
            let root = output.viewport_output.remove(&egui::ViewportId::ROOT).expect("there is a window");
            self.again = root.repaint_delay;
            self.cursor = output.platform_output.cursor_icon;
            (does, root.commands)
        }

        fn wait(&mut self, seconds: f64) {
            self.frame(Vec::new());
            self.now += seconds;
            self.frame(Vec::new());
            self.frame(Vec::new());
        }

        /// Presses at the first place, goes to the others, lets go at the last: all that came of it.
        fn hand(&mut self, way: &[Pos2]) -> (Vec<Does>, Vec<ViewportCommand>) {
            let mut frames = vec![vec![Event::PointerMoved(way[0])], vec![button(way[0], true)]];
            frames.extend(way[1..].iter().map(|at| vec![Event::PointerMoved(*at)]));
            frames.extend([vec![button(way[way.len() - 1], false)], Vec::new()]);
            let (does, commands): (Vec<_>, Vec<_>) = frames.into_iter().map(|events| self.frame(events)).unzip();
            (does.into_iter().flatten().collect(), commands.into_iter().flatten().collect())
        }

        /// The place of something, if it is there now.
        fn place(&self, name: &str) -> Option<Rect> {
            self.ctx.read_response(Id::unique(name)).map(|response| response.rect)
        }

        fn key(&mut self, key: Key) -> (Option<Does>, Vec<ViewportCommand>) {
            let event = |pressed| Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: Default::default() };
            let done = self.frame(vec![event(true)]);
            self.frame(vec![event(false)]);
            done
        }
    }

    fn button(pos: Pos2, pressed: bool) -> Event {
        Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() }
    }

    fn moved(commands: &[ViewportCommand]) -> usize {
        commands.iter().filter(|command| **command == ViewportCommand::StartDrag).count()
    }

    #[test]
    fn a_drag_is_not_a_click() {
        let mut tried = Tried::new(Stage::Ready, false);
        // from the mark, a little at a time and all at once, and back to where it began
        let away = |x: f32| MARK + vec2(x, 0.0);
        for way in [&[MARK, away(4.0), away(30.0)][..], &[MARK, away(60.0)], &[MARK, away(40.0), MARK]] {
            let (does, commands) = tried.hand(way);
            assert!(does.is_empty() && moved(&commands) == 1, "{does:?} {commands:?}");
        }
        // the ground moves the window at once
        let (does, commands) = tried.hand(&[EMPTY]);
        assert!(does.is_empty() && moved(&commands) == 1);
        // what can be pressed doesn't
        let (does, commands) = tried.hand(&[FIRST_WORD, FIRST_WORD + vec2(20.0, 0.0)]);
        assert!(does.is_empty() && moved(&commands) == 0);
        for at in [MARK, MAIN] {
            let (does, commands) = tried.hand(&[at]);
            assert!(does == [Does::Begin] && moved(&commands) == 0, "{does:?} {commands:?}");
        }
        // only its shape is the mark, not the corner beside it, and the pointer says so
        let corner = tried.setup.room.play.rect().right_top() + vec2(-3.0, 3.0);
        assert!(tried.hand(&[corner]).0.is_empty() && tried.cursor == CursorIcon::Default);
        tried.hand(&[MARK]);
        assert_eq!(tried.cursor, CursorIcon::PointingHand);
    }

    #[test]
    fn a_pull_at_the_edge_is_only_for_the_size() {
        let window = Rect::from_min_size(Pos2::ZERO, SIZE);
        let (right, bottom) = (SIZE.x, SIZE.y);
        let edges = [
            (pos2(3.0, 200.0), Some(ResizeDirection::West)),
            (pos2(right - 1.0, 200.0), Some(ResizeDirection::East)),
            (pos2(400.0, 1.0), Some(ResizeDirection::North)),
            (pos2(400.0, bottom - 5.0), Some(ResizeDirection::South)),
            (pos2(12.0, 2.0), Some(ResizeDirection::NorthWest)),
            (pos2(right - 2.0, 12.0), Some(ResizeDirection::NorthEast)),
            (pos2(2.0, bottom - 12.0), Some(ResizeDirection::SouthWest)),
            (pos2(right - 12.0, bottom - 2.0), Some(ResizeDirection::SouthEast)),
            // inside, and beside it
            (pos2(7.0, 7.0), None),
            (pos2(right - 7.0, 200.0), None),
            (pos2(-1.0, 200.0), None),
        ];
        let is_pull = |command: &ViewportCommand| matches!(command, ViewportCommand::BeginResize(_));
        for (at, edge) in edges {
            assert_eq!(edge_of(window, at), edge, "{at:?}");
        }
        for stage in [Stage::Ready, Stage::Working(0.4), Stage::Done] {
            let mut tried = Tried::new(stage, false);
            for (at, edge) in edges.into_iter().filter_map(|(at, edge)| Some((at, edge?))) {
                // it ends far away, on the mark or on a button: that is no click there
                let (does, commands) = tried.hand(&[at, MARK, MAIN]);
                let pulled: Vec<_> = commands.iter().filter(|command| is_pull(command)).collect();
                assert_eq!((does.len(), moved(&commands), pulled), (0, 0, vec![&ViewportCommand::BeginResize(edge)]), "{at:?} {commands:?}");
                tried.frame(vec![Event::PointerMoved(at)]);
                assert_eq!(tried.cursor, resizes(edge));
                tried.frame(vec![Event::PointerMoved(EMPTY)]);
                assert_eq!(tried.cursor, CursorIcon::Default);
            }
        }
        // the close button is to be had up to the corner when the window fills the screen
        let mut tried = Tried::new(Stage::Ready, false);
        tried.maximised = true;
        let (_, commands) = tried.hand(&[pos2(right - 1.0, 1.0)]);
        assert!(commands == [ViewportCommand::Close], "{commands:?}");
        // a drag that began inside goes on over the edge, and is none at it
        let (_, commands) = Tried::new(Stage::Ready, false).hand(&[EMPTY, pos2(right - 1.0, 300.0)]);
        assert!(moved(&commands) == 1 && !commands.iter().any(is_pull), "{commands:?}");
    }

    #[test]
    fn everything_has_room_at_every_size() {
        const WHY: &str = "Windows can't replace C:\\Program Files\\Some Folder\\avcodec-61.dll because another program is still using it, so close it, \
                           wait a moment and then try once more";
        assert!(WHY.len() >= 150);
        for size in [SMALLEST, SIZE, vec2(1100.0, 480.0), vec2(640.0, 900.0), vec2(1280.0, 720.0), vec2(2560.0, 1400.0)] {
            let stages = [(Stage::Ready, false), (Stage::Working(0.46), false), (Stage::Working(0.95), false), (Stage::Done, false)];
            let more = [(Stage::Failed(WHY.into()), false), (Stage::Ready, true), (Stage::Done, true), (Stage::Failed(WHY.into()), true)];
            for (stage, removing) in stages.into_iter().chain(more) {
                let mut tried = Tried::new(stage.clone(), removing);
                tried.size = size;
                // the longest there is to say about a choice
                tried.setup.features = Features::player_only();
                tried.wait(1.0);
                let pressed = ["Everything", "Player Only", DESKTOP, "Install", "Uninstall", "Cancel", "Try Again", "Close", "Open", "Set As Default"];
                let names = pressed.into_iter().chain(["Minimise", "Close Window", "status", "play"]).chain(TOOLS.map(|(_, name)| name));
                let mut places: Vec<(&str, Rect)> = names.filter_map(|name| Some((name, tried.place(name)?))).collect();
                if let Some((_, desktop)) = places.iter_mut().find(|(name, _)| *name == DESKTOP) {
                    // it is a little wider than what is seen of it
                    desktop.max.x -= 2.0;
                }
                assert!(places.len() >= 3, "{stage:?} {places:?}");
                for (n, (name, place)) in places.iter().enumerate() {
                    assert!(Rect::from_min_size(Pos2::ZERO, size).contains_rect(*place), "{name} at {place:?} in {size:?}, {stage:?}");
                    for (other, beside) in &places[n + 1..] {
                        // the two kinds and the two in the corner have no gap between them, nor have the words
                        assert!(!place.shrink(0.01).intersects(*beside), "{name} {place:?} and {other} {beside:?} in {size:?}, {stage:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn the_pane_stays_where_it_is_when_it_fails_at_once() {
        let mut tried = Tried::new(Stage::Ready, false);
        tried.frame(vec![Event::PointerMoved(MAIN)]);
        tried.wait(1.0);
        let given = |tried: &Tried| tried.setup.give.at(tried.now)[0];
        assert_eq!(given(&tried), GIVE);
        tried.setup.progress = Some(Progress::new(tried.now, UNPACKED));
        tried.setup.enter(Stage::Working(0.0), tried.now);
        *tried.setup.told.lock().unwrap() = Stage::Failed("Why".into());
        for _ in 0..40 {
            tried.frame(Vec::new());
            assert_eq!((&tried.setup.stage, given(&tried)), (&Stage::Failed("Why".into()), GIVE));
            assert!(tried.setup.kinds.at(tried.now)[0] > 0.9);
        }
        // the kinds are on their way out while it works, and take no click any more
        let mut leaves = Tried::new(Stage::Working(0.0), false);
        leaves.setup.kinds.put([1.0]);
        leaves.hand(&[leaves.place("Player Only").map_or(pos2(130.0, 54.0), |place| place.center())]);
        assert!(leaves.setup.kinds.at(leaves.now)[0] > 0.0 && leaves.setup.features == Features::default());
        // with the pointer elsewhere it goes back, but doesn't jump
        tried.setup.enter(Stage::Ready, tried.now);
        tried.setup.give.put([GIVE]);
        tried.setup.progress = Some(Progress::new(tried.now, UNPACKED));
        tried.setup.enter(Stage::Working(0.0), tried.now);
        tried.frame(vec![Event::PointerMoved(EMPTY)]);
        assert!(given(&tried) > GIVE - 0.01);
        tried.wait(1.0);
        assert_eq!(given(&tried), 0.0);
    }

    #[test]
    fn a_click_meant_for_what_was_there_before_does_nothing() {
        let mut tried = Tried::new(Stage::Ready, false);
        for stage in [Stage::Done, Stage::Failed("Why".into()), Stage::Ready] {
            tried.setup.enter(stage, tried.now);
            assert!(tried.hand(&[MAIN]).0.is_empty() && tried.key(Key::Enter).0.is_none() && tried.key(Key::Escape).1.is_empty());
            // pressed before, let go long after
            tried.frame(vec![button(MAIN, true)]);
            tried.now += 0.35;
            assert!(tried.frame(vec![button(MAIN, false)]).0.is_none());
            tried.wait(0.4);
            assert_eq!(tried.hand(&[MAIN]).0.len(), 1);
        }
    }

    #[test]
    fn every_stage_can_be_left_but_the_work() {
        let closes = |(_, commands): (Option<Does>, Vec<ViewportCommand>)| commands.contains(&ViewportCommand::Close);
        for removing in [false, true] {
            let last = if removing { Does::Close } else { Does::Open };
            for (stage, enter) in [(Stage::Ready, Does::Begin), (Stage::Failed("Why".into()), Does::Begin), (Stage::Done, last)] {
                let mut tried = Tried::new(stage, removing);
                assert_eq!(tried.key(Key::Enter).0, Some(enter));
                assert!(closes(tried.key(Key::Escape)));
            }
            let mut tried = Tried::new(Stage::Working(0.4), removing);
            assert!(tried.key(Key::Enter).0.is_none() && !closes(tried.key(Key::Escape)));
            for at in [MARK, MAIN, pos2(SIZE.x - 20.0, 18.0)] {
                let (does, commands) = tried.hand(&[at]);
                assert!(does.is_empty() && !commands.contains(&ViewportCommand::Close));
            }
        }
        // a file without anything in it can only be closed, and the mark starts nothing. Neither does it in the uninstaller
        let mut broken = Tried::new(Stage::Failed("Why".into()), false);
        broken.setup.size = 0;
        assert!(broken.hand(&[MARK]).0.is_empty() && broken.hand(&[FIRST_WORD]).0.is_empty());
        assert_eq!(broken.hand(&[MAIN]).0, [Does::Close]);
        assert!(Tried::new(Stage::Ready, true).hand(&[MARK]).0.is_empty());
    }

    #[test]
    fn the_work_can_t_be_cut_off_not_even_in_a_minimised_window() {
        for (stage, stays) in [(Stage::Ready, false), (Stage::Working(0.4), true), (Stage::Done, false), (Stage::Failed("Why".into()), false)] {
            let tried = Tried::new(stage, false);
            let mut raw = egui::RawInput::default();
            raw.viewports.entry(raw.viewport_id).or_default().events.push(egui::ViewportEvent::Close);
            // nothing is drawn of a minimised one: this is all it hears
            let minimised = tried.ctx.run_logic(&raw, |ctx| tried.setup.stay(ctx)).viewport_commands;
            let kept = |commands: &[ViewportCommand]| commands.contains(&ViewportCommand::CancelClose);
            assert_eq!(minimised.get(&egui::ViewportId::ROOT).is_some_and(|commands| kept(commands)), stays);
            // it is over, but the line isn't there yet
            *tried.setup.told.lock().unwrap() = Stage::Done;
            assert!(tried.ctx.run_logic(&raw, |ctx| tried.setup.stay(ctx)).viewport_commands.is_empty());
        }
    }

    #[test]
    fn windows_is_told_that_the_window_is_dark() {
        let mut setup = Setup::new(Stage::Ready);
        let ctx = Context::default();
        furnish(&ctx);
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| _ = setup.show(ui));
        output.textures_delta.clear();
        let commands = &output.viewport_output[&egui::ViewportId::ROOT].commands;
        assert!(commands.contains(&ViewportCommand::SetTheme(egui::SystemTheme::Dark)), "{commands:?}");
    }

    #[test]
    fn tab_goes_from_the_top_to_the_bottom() {
        let mut tried = Tried::new(Stage::Ready, false);
        let mut names = Vec::new();
        for _ in 0..15 {
            tried.key(Key::Tab);
            let focused = tried.ctx.memory(|m| m.focused()).and_then(|id| tried.ctx.read_response(id)).map(|r| r.rect.center());
            names.push(focused.unwrap_or_default());
        }
        // the two kinds, the nine words, then the foot and the corner
        assert!(names[0].y == names[1].y && names[0].x < names[1].x);
        assert!(names[1..11].windows(2).all(|w| w[1].y > w[0].y), "{names:?}");
        assert!(names[11].y == names[12].y && names[11].x < names[12].x && names[12].distance(MAIN) < 60.0, "{names:?}");
        assert!(names[13].y < TITLE && names[13].x < names[14].x);
        // a word with the focus takes Enter for itself, and Space
        let mut tried = Tried::new(Stage::Ready, false);
        (0..3).for_each(|_| drop(tried.key(Key::Tab)));
        assert!(tried.key(Key::Enter).0.is_none() && !tried.setup.features.has(TOOLS[0].0));
        assert!(tried.key(Key::Space).0.is_none() && tried.setup.features == Features::default());
    }

    #[test]
    fn it_only_draws_again_while_something_moves() {
        for stage in [Stage::Ready, Stage::Failed("Why".into()), Stage::Done] {
            for removing in [false, true] {
                let mut tried = Tried::new(stage.clone(), removing);
                tried.wait(1.0);
                tried.frame(Vec::new());
                let again = tried.again;
                assert!(again > std::time::Duration::from_secs(60), "{stage:?} {removing} {again:?}");
            }
        }
    }
}
