//! What is seen of the setup program, and the work behind it.

use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::{fs, io, thread};

use eframe::egui::{self, pos2, vec2, Align2, Color32, Context, Id, Key, Painter, Rect, Role, Sense, Stroke, StrokeKind, Ui, ViewportCommand, WidgetInfo};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_WINDOW_CORNER_PREFERENCE};

use crate::features::{Feature, Features, TOOLS};
use crate::pack::Pack;
use crate::theme::{self, Fill, ERROR, MARKER, T1, T2, T3};
use crate::{icons, mark};

/// As in scripts/install.ps1, like the folder and the names of the files.
const NAME: &str = "Mvp";
const PLAYER: &str = "mvp.exe";
const UNINSTALL: &str = "uninstall.exe";
const SCRIPT: &str = "install.ps1";

const SIZE: egui::Vec2 = vec2(560.0, 364.0);
const TITLE: f32 = 36.0;
const CAPTION: f32 = 46.0;
const SIDE: f32 = 32.0;
/// How much of the bar is for unpacking; the script takes the rest, and can't say how far it is.
const UNPACKED: f32 = 0.9;

#[derive(Clone, PartialEq)]
enum Stage {
    Ready,
    Working(f32),
    Done,
    Failed(String),
}

/// How much of the player is wanted.
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Everything,
    /// what is ticked
    Choose,
    /// without ffmpeg, and all that needs it
    PlayerOnly,
}

struct Setup {
    stage: Arc<Mutex<Stage>>,
    removing: bool,
    /// there is one already, maybe from when it was called "Mvp Next"
    update: bool,
    /// what it takes up, for the line under the name
    size: u64,
    /// how much of that is only needed for the tools
    tools: u64,
    kind: Kind,
    /// for `Kind::Choose`
    features: Features,
    desktop: bool,
}

fn folder() -> PathBuf {
    PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap_or_default()).join("Programs").join("mvp")
}

pub fn run() -> eframe::Result {
    let me = std::env::current_exe().unwrap_or_default();
    let removing = me.file_name().is_some_and(|name| name.eq_ignore_ascii_case(UNINSTALL));
    // a folder that is somebody's current one can't be deleted
    let _ = std::env::set_current_dir(std::env::temp_dir());
    // all that is packed but the player, libmpv and the script belongs to ffmpeg
    let is_tool = |name: &str| ![PLAYER, "libmpv-2.dll", SCRIPT].contains(&name);
    let (stage, size, tools) = match Pack::open(&me) {
        Ok(pack) => (Stage::Ready, pack.size(), pack.size_of(is_tool)),
        Err(_) if removing => (Stage::Ready, 0, 0),
        Err(e) => (Stage::Failed(e.to_string()), 0, 0),
    };
    // what was chosen before, here or in the player's settings, is chosen again
    let settings = PathBuf::from(std::env::var_os("APPDATA").unwrap_or_default()).join(NAME).join("settings.txt");
    let before = Features::in_settings(&fs::read_to_string(settings).unwrap_or_default());
    let (kind, features) = match before {
        _ if !before.has(Feature::Trim) => (Kind::PlayerOnly, Features::default()),
        _ if before == Features::default() => (Kind::Everything, before),
        _ => (Kind::Choose, before),
    };
    let (edge, cut) = mark::SIZES[7];
    let viewport = egui::ViewportBuilder::default()
        .with_title(format!("{NAME} Setup"))
        .with_icon(egui::IconData { rgba: mark::rgba(edge, cut), width: edge, height: edge })
        .with_inner_size(SIZE)
        .with_resizable(false)
        .with_maximize_button(false)
        .with_decorations(false);
    let options = eframe::NativeOptions { viewport, centered: true, ..Default::default() };
    let setup = Setup { stage: Arc::new(Mutex::new(stage)), removing, update: folder().join(PLAYER).is_file() || folder().with_file_name("mvp-next").join("mvp-next.exe").is_file(), size, tools, kind, features, desktop: false };
    eframe::run_native(
        &format!("{NAME} Setup"),
        options,
        Box::new(move |cc| {
            theme::install(&cc.egui_ctx);
            round_corners(cc);
            Ok(Box::new(setup))
        }),
    )
}

/// Windows 11 rounds the corners of ordinary windows by itself, but not of one without a frame. Windows 10 ignores it.
fn round_corners(cc: &eframe::CreationContext<'_>) {
    if let Ok(RawWindowHandle::Win32(handle)) = cc.window_handle().map(|h| h.as_raw()) {
        let round = 2u32;
        let _ = unsafe { DwmSetWindowAttribute(HWND(handle.hwnd.get() as _), DWMWA_WINDOW_CORNER_PREFERENCE, (&raw const round).cast(), 4) };
    }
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
        .map_err(|e| format!("PowerShell didn't start: {e}"))?;
    if ran.status.success() {
        return Ok(());
    }
    Err(complaint(&String::from_utf8_lossy(&ran.stderr)))
}

/// What went wrong, without where in the script: PowerShell wraps the one and puts the other after it, on a line with "At ".
fn complaint(said: &str) -> String {
    let words: Vec<&str> = said.lines().take_while(|l| !l.starts_with("At ")).flat_map(str::split_whitespace).collect();
    let text: String = words.join(" ").chars().take(150).collect();
    if text.is_empty() { "Windows refused a change".into() } else { text }
}

/// A player that runs would write its settings over the new ones, and keeps its files from being removed.
fn expect_closed() -> Result<(), String> {
    const SHARING_VIOLATION: i32 = 32;
    // a program that runs can't be written to
    let open = fs::OpenOptions::new().write(true).open(folder().join(PLAYER)).is_err_and(|e| e.raw_os_error() == Some(SHARING_VIOLATION));
    if open { Err(format!("{NAME} is open. Close it first")) } else { Ok(()) }
}

fn install(desktop: bool, features: Features, progress: impl Fn(f32)) -> Result<(), String> {
    expect_closed()?;
    let mut pack = std::env::current_exe().and_then(|me| Pack::open(&me)).map_err(|e| e.to_string())?;
    let staging = std::env::temp_dir().join(format!("mvp-setup-{}", std::process::id()));
    let unpacked = (|| -> io::Result<()> {
        fs::create_dir_all(&staging)?;
        let whole = pack.size().max(1) as f32;
        pack.unpack(&staging, |done| progress(done as f32 / whole * UNPACKED))?;
        fs::write(staging.join(UNINSTALL), pack.program()?)
    })();
    let done = unpacked.map_err(|e| e.to_string()).and_then(|()| {
        // -Update: the page for the default player is opened by a button here
        let source = staging.to_string_lossy();
        let mut arguments = vec!["-Source", &source, "-Update"];
        arguments.extend(desktop.then_some("-Desktop"));
        arguments.extend((!features.has(Feature::Trim)).then_some("-PlayerOnly"));
        script(&staging.join(SCRIPT), &arguments)?;
        // the player knows best how to write that down
        let kept = Command::new(folder().join(PLAYER)).args(["--without", &features.without()]).status();
        if kept.is_ok_and(|status| status.success()) { Ok(()) } else { Err("Installed, but the choice of features wasn't saved".into()) }
    });
    let _ = fs::remove_dir_all(&staging);
    done
}

fn uninstall() -> Result<(), String> {
    expect_closed()?;
    let dir = folder();
    // This one can't be deleted either, but it can be moved, on the same drive. Windows clears that folder now and then.
    let me = std::env::current_exe().map_err(|e| e.to_string())?;
    let inside = me.parent() == Some(&dir);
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

impl Setup {
    fn start(&self, ctx: &Context) {
        let (stage, ctx, removing, desktop) = (Arc::clone(&self.stage), ctx.clone(), self.removing, self.desktop);
        let features = match self.kind {
            Kind::Everything => Features::default(),
            Kind::Choose => self.features,
            Kind::PlayerOnly => Features::player_only(),
        };
        let tell = move |now: Stage| {
            *stage.lock().unwrap() = now;
            ctx.request_repaint();
        };
        tell(Stage::Working(0.0));
        thread::spawn(move || {
            let done = if removing { uninstall() } else { install(desktop, features, |part| tell(Stage::Working(part))) };
            tell(done.map_or_else(Stage::Failed, |()| Stage::Done));
        });
    }

    /// The line under the name.
    fn line(&self, stage: &Stage) -> (String, Color32) {
        let said = match (stage, self.removing) {
            (Stage::Failed(why), _) => return (why.clone(), ERROR),
            (Stage::Ready, false) if self.kind == Kind::PlayerOnly => format!("No Trimming, No Tools · {} MB", (self.size - self.tools) / 1_000_000),
            (Stage::Ready, false) if self.update => "Ready To Update · Your Settings Stay".into(),
            (Stage::Ready, false) => format!("A Minimal Video Player · {} MB", self.size / 1_000_000),
            (Stage::Ready, true) => "Uninstall? Your Clips And Settings Stay".into(),
            (Stage::Working(part), false) if *part >= UNPACKED => "Adding It To Windows".into(),
            (Stage::Working(_), false) => "Unpacking".into(),
            (Stage::Working(_), true) => "Removing".into(),
            (Stage::Done, false) => "Installed".into(),
            (Stage::Done, true) => "Removed".into(),
        };
        (said, T2)
    }
}

// The window

impl eframe::App for Setup {
    fn ui(&mut self, ui: &mut Ui, _: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let stage = self.stage.lock().unwrap().clone();
        let working = matches!(stage, Stage::Working(_));
        let window = ui.max_rect();
        ui.painter().rect_filled(window, 0.0, theme::PAGE);

        // the whole of it moves the window; what is added later lies on top
        if ui.interact(window, Id::unique("ground"), Sense::drag()).drag_started() {
            ctx.send_viewport_cmd(ViewportCommand::StartDrag);
        }
        captions(ui, window, working);
        // half an installation is worse than waiting for the rest
        if working && ctx.input(|i| i.viewport().close_requested()) {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
        }

        let middle = window.center().x;
        icons::mark(ui.painter(), pos2(middle, 88.0), 60.0, 1.0);
        ui.painter().text(pos2(middle, 146.0), Align2::CENTER_CENTER, NAME, theme::heading(), T1);
        let (line, color) = self.line(&stage);
        let said = ui.painter().layout(line.clone(), theme::text(13.0), color, window.width() - 2.0 * SIDE);
        ui.painter().galley(pos2(middle - said.size().x / 2.0, 164.0), said, color);

        let part = match &stage {
            Stage::Working(part) => *part,
            Stage::Done => 1.0,
            _ => 0.0,
        };
        // pieces of 16 MB would jump; taking something away needs no counting
        let part = if part == 0.0 { 0.0 } else { ctx.animate_value_with_time(Id::unique("part"), part, 0.35) };
        let bar = Rect::from_min_max(pos2(window.left() + SIDE, 238.0), pos2(window.right() - SIDE, 280.0));
        let choosing = stage == Stage::Ready && !self.removing;
        if choosing {
            let kinds = Rect::from_min_max(pos2(bar.left(), 194.0), pos2(bar.right(), 226.0));
            let mut ui = ui.new_child(egui::UiBuilder::new().scope_id(Id::unique("kinds")).max_rect(kinds));
            theme::segmented(&mut ui, &mut self.kind, &[(Kind::Everything, "Everything"), (Kind::Choose, "Choose"), (Kind::PlayerOnly, "Player Only")]);
        }
        if choosing && self.kind == Kind::Choose {
            self.ticks(ui, bar);
        } else {
            ridge(ui.painter(), bar, part, working && !self.removing, stage == Stage::Done && !self.removing);
            let response = ui.interact(bar, Id::unique("bar"), Sense::hover());
            response.widget_info(|| WidgetInfo::slider(true, f64::from(part) * 100.0, &line));
        }

        let row = Rect::from_min_max(pos2(window.left() + SIDE, window.bottom() - 60.0), pos2(window.right() - SIDE, window.bottom() - 28.0));
        self.row(ui, row, &stage, part);
        if !working && ctx.input(|i| i.key_pressed(Key::Escape)) {
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }
    }
}

impl Setup {
    /// The tools, in the place of the bar: two rows of four.
    fn ticks(&mut self, ui: &mut Ui, place: Rect) {
        let size = vec2(place.width() / 4.0, 24.0);
        for (i, (feature, name)) in TOOLS.into_iter().enumerate() {
            let at = place.min + vec2((i % 4) as f32 * size.x, (i / 4) as f32 * (size.y + 4.0) - 2.0);
            let mut ui = ui.new_child(egui::UiBuilder::new().scope_id(Id::unique(name)).max_rect(Rect::from_min_size(at, size)));
            ui.spacing_mut().interact_size.y = size.y;
            let mut on = self.features.has(feature);
            if theme::check(&mut ui, &mut on, name).changed() {
                self.features.set(feature, on);
            }
        }
    }

    /// What there is to do, from the right; a choice or how far it is on the left.
    fn row(&mut self, ui: &mut Ui, row: Rect, stage: &Stage, part: f32) {
        let ctx = ui.ctx().clone();
        let mut right = row.right();
        // Enter takes the first one, unless another has the focus
        let enter = ctx.memory(|m| m.focused().is_none()) && ctx.input(|i| i.key_pressed(Key::Enter));
        let mut button = |ui: &mut Ui, name: &str, fill: Fill| {
            let rect = Rect::from_min_max(pos2(right - theme::button_width(ui, name, 92.0), row.top()), pos2(right, row.bottom()));
            right = rect.left() - 8.0;
            theme::button_at(ui, rect, Id::unique(name), name, fill, true).clicked() || (enter && fill != Fill::Quiet)
        };
        let close = || ctx.send_viewport_cmd(ViewportCommand::Close);
        match stage {
            Stage::Ready => {
                let name = if self.removing { "Uninstall" } else if self.update { "Update" } else { "Install" };
                if button(ui, name, if self.removing { Fill::Light } else { Fill::Marker }) {
                    self.start(&ctx);
                }
                if self.removing {
                    if button(ui, "Cancel", Fill::Quiet) {
                        close();
                    }
                } else {
                    let mut left = ui.new_child(egui::UiBuilder::new().max_rect(row.with_max_x(row.center().x)).layout(egui::Layout::left_to_right(egui::Align::Center)));
                    theme::check(&mut left, &mut self.desktop, "Desktop Shortcut");
                }
            }
            Stage::Working(_) if !self.removing => {
                theme::figures(ui.painter(), row.left_center(), &format!("{:.0}%", part * 100.0), &theme::text(13.0), T1);
            }
            Stage::Working(_) => {}
            Stage::Done if self.removing => {
                if button(ui, "Close", Fill::Light) {
                    close();
                }
            }
            Stage::Done => {
                let player = folder().join(PLAYER);
                if button(ui, "Open", Fill::Light) {
                    let _ = Command::new(&player).spawn();
                    close();
                }
                // Windows leaves this choice to its own page
                if button(ui, "Set As Default", Fill::Quiet) {
                    let _ = Command::new("explorer").arg("ms-settings:defaultapps?registeredAppUser=mvp").spawn();
                }
            }
            Stage::Failed(_) => {
                // without its files there is nothing to try again
                if (self.size > 0 || self.removing) && button(ui, "Try Again", Fill::Light) {
                    self.start(&ctx);
                }
                if button(ui, "Close", Fill::Quiet) {
                    close();
                }
            }
        }
    }
}

fn captions(ui: &mut Ui, window: Rect, working: bool) {
    for (i, name) in [(1.0, "Minimise"), (0.0, "Close")] {
        let rect = Rect::from_min_size(pos2(window.right() - CAPTION * (i + 1.0), window.top()), vec2(CAPTION, TITLE));
        let is_close = i == 0.0;
        let response = ui.interact(rect, Id::unique(name), if is_close && working { Sense::hover() } else { Sense::CLICK });
        response.widget_info(|| WidgetInfo::labeled(Role::Button, !(is_close && working), name));
        let red = is_close && !working && response.hovered();
        let back = if red { theme::CLOSE } else { theme::veiled(ui, &response, 0.0, if is_close { 0.0 } else { 12.0 }, 18.0) };
        ui.painter().rect_filled(rect, 0.0, back);
        let color = if is_close && working { T3 } else { T1 };
        let icon = if is_close { icons::close } else { icons::minimise };
        icon(ui.painter(), rect.center(), color);
        if response.clicked() {
            ui.ctx().send_viewport_cmd(if is_close { ViewportCommand::Close } else { ViewportCommand::Minimized(true) });
        }
    }
}

/// How loud an imaginary clip is at `x`, 0-1: the seek bar of the player, before there is a clip.
fn loudness(x: f32) -> f32 {
    let swell = (x * 9.0 + 0.6).sin() * 0.5 + (x * 21.0).sin() * 0.3 + (x * 4.3 + 2.0).cos() * 0.35;
    let grain = (x * 173.0).sin() * 0.5 + (x * 311.0).cos() * 0.5;
    (0.42 + swell * 0.42 + grain * 0.07).clamp(0.08, 1.0)
}

/// Progress as the player shows it: bright up to where it is. Once installed, it is framed like the part of a clip that is kept.
fn ridge(p: &Painter, bar: Rect, part: f32, playhead: bool, kept: bool) {
    let reached = bar.left() + bar.width() * part;
    let mut mesh = egui::Mesh::default();
    let mut x = bar.left();
    while x < bar.right() {
        let next = (x + 2.0).min(bar.right());
        let high = |x: f32| bar.bottom() - bar.height() * loudness((x - bar.left()) / bar.width());
        let color = if x < reached { T1 } else { theme::veil(22.0) };
        let n = mesh.vertices.len() as u32;
        for at in [pos2(x, bar.bottom()), pos2(x, high(x)), pos2(next, high(next)), pos2(next, bar.bottom())] {
            mesh.colored_vertex(at, color);
        }
        mesh.add_triangle(n, n + 1, n + 2);
        mesh.add_triangle(n, n + 2, n + 3);
        x = next;
    }
    p.add(mesh);
    if playhead {
        p.rect_filled(Rect::from_center_size(pos2(reached, bar.center().y), vec2(2.0, bar.height() + 10.0)), 1.0, T1);
    }
    if kept {
        let frame = bar.expand2(vec2(10.0, 6.0));
        for edge in [frame.with_max_x(frame.left() + 10.0), frame.with_min_x(frame.right() - 10.0)] {
            p.rect_filled(edge, 4.0, MARKER);
            p.rect_filled(Rect::from_center_size(edge.center(), vec2(2.0, 16.0)), 1.0, theme::INK);
        }
        p.rect_stroke(frame, 4.0, Stroke::new(2.0, MARKER), StrokeKind::Inside);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_error_is_whole_and_without_where_it_was() {
        let said = "Copy-Item : Cannot find path 'C:\\x' because \r\nit does not exist.\r\nAt C:\\install.ps1:78 char:5\r\n+ Copy-Item\r\n";
        assert_eq!(complaint(said), "Copy-Item : Cannot find path 'C:\\x' because it does not exist.");
        assert_eq!(complaint(""), "Windows refused a change");
    }
}
