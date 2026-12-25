//! MVP: a player for game clips. The picture is the window; everything else comes when it is wanted, and what is
//! worth doing with a clip (cutting, fitting, sharing) is done without leaving it.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(windows)]
mod angle;
mod app;
#[cfg(target_os = "linux")]
#[path = "linux/bus.rs"]
mod bus;
#[cfg(not(windows))]
mod capitals;
mod chosen;
mod chrome;
mod cinema;
mod clock;
mod desktop;
#[cfg_attr(target_os = "linux", path = "linux/drag.rs")]
#[cfg_attr(target_os = "macos", path = "mac/drag.rs")]
mod drag;
mod features;
mod ffi;
mod folder;
mod folder_art;
#[cfg_attr(target_os = "linux", path = "linux/fonts.rs")]
#[cfg_attr(target_os = "macos", path = "mac/fonts.rs")]
mod fonts;
mod icons;
mod input;
#[cfg_attr(target_os = "linux", path = "linux/instance.rs")]
#[cfg_attr(target_os = "macos", path = "mac/instance.rs")]
mod instance;
mod later;
mod library;
#[cfg(any(test, target_os = "linux"))]
mod mark;
mod motion;
#[cfg(not(windows))]
mod moving;
mod mpv;
#[cfg_attr(target_os = "linux", path = "linux/native.rs")]
#[cfg_attr(target_os = "macos", path = "mac/native.rs")]
mod native;
#[cfg(target_os = "linux")]
#[path = "linux/outputs.rs"]
mod outputs;
mod panels;
mod peek;
mod pick;
#[cfg(not(windows))]
mod place;
mod presets;
mod reel;
mod rewind;
mod scan;
mod scene;
mod settings;
mod shader;
#[cfg_attr(target_os = "linux", path = "linux/shell.rs")]
#[cfg_attr(target_os = "macos", path = "mac/shell.rs")]
mod shell;
mod subtitles;
mod theme;
mod timeline;
mod told;
mod transport;
mod trim;
mod update;
mod upload;
mod wake;
mod watched;
mod work;
#[cfg(target_os = "linux")]
#[path = "linux/x.rs"]
mod x;

use std::path::Path;
use std::thread;

use eframe::egui;

use settings::Settings;

pub const VIDEO_EXTENSIONS: [&str; 17] = [
    "mp4", "mkv", "mov", "avi", "webm", "m4v", "wmv", "flv", "mpg", "mpeg", "ts", "m2ts", "mts", "3gp", "ogv", "vob", "gif",
];

fn main() -> eframe::Result {
    // --without blur,fit: how the setup program passes on what was chosen there
    let mut arguments = std::env::args_os().skip(1);
    if arguments.next().is_some_and(|first| first == "--without") {
        let kept = settings::leave_out(&arguments.next().unwrap_or_default().to_string_lossy());
        std::process::exit(if kept { 0 } else { 1 });
    }
    app::go_first(true);
    let file = std::env::args_os().nth(1).map(|file| instance::full_path(Path::new(&file)));
    // a folder stands for its first video
    let file = file.and_then(|file| if file.is_dir() { folder::first_in(&file) } else { Some(file) });
    // a player under test is on its own, wherever it was told to be
    let robot = cfg!(feature = "robot");
    let listener = match if robot { instance::Launch::Alone } else { instance::start(file.as_deref()) } {
        instance::Launch::First(listener) => Some(listener),
        instance::Launch::HandedOver => return Ok(()),
        instance::Launch::Alone => None,
    };
    #[cfg(windows)]
    shell::clear_old();
    settings::move_in();
    let settings = Settings::load();
    #[cfg(windows)]
    angle::prefer();
    // the slowest parts of starting, while Windows makes the window
    let volume = settings.volume.clamp(5.0, 100.0).to_string();
    let hearing = app::Hearing::new(settings.hear_all);
    let watched = watched::Watched::load();
    let at = file.as_ref().map_or(0.0, |file| watched.place_in(file));
    let (choose, first) = (hearing.choose(), file.clone().map(|file| (file.clone(), at, settings.loop_playback && hearing.added_to(&file).is_none())));
    let mpv = thread::spawn(move || {
        let mut options = vec![("volume", volume.as_str()), ("audio-client-name", app::NAME)];
        let more = mpv::for_tests();
        options.extend(more.iter().map(|(name, value)| (name.as_str(), value.as_str())));
        mpv::Started::new(&options, choose, first)
    });
    let tools = thread::spawn(recoder::find_tools);
    #[cfg(target_os = "linux")]
    fonts::look_ahead();

    let mut viewport = egui::ViewportBuilder::default()
        .with_title(app::NAME)
        .with_inner_size([960.0, 540.0])
        .with_min_inner_size(native::SMALLEST);
    #[cfg(not(target_os = "macos"))]
    {
        viewport = viewport.with_decorations(false);
    }
    #[cfg(windows)]
    {
        // `native` brings its own icons and its own way of dropping files
        viewport = viewport.with_icon(egui::IconData::default()).with_drag_and_drop(false);
    }
    #[cfg(target_os = "macos")]
    {
        // The system's own buttons lie on the picture, and the rest of its title bar isn't seen. The icon is the bundle's
        viewport = viewport.with_fullsize_content_view(true).with_titlebar_shown(false).with_title_shown(false);
        viewport = viewport.with_icon(egui::IconData::default()).with_drag_and_drop(true);
    }
    #[cfg(target_os = "linux")]
    {
        // the name is what a desktop knows the installed player by
        viewport = viewport.with_icon(native::icon()).with_app_id("mvp").with_drag_and_drop(true);
    }
    if robot {
        let place = std::env::var("MVP_PLACE").unwrap_or_default();
        let numbers: Vec<f32> = place.split(',').filter_map(|n| n.trim().parse().ok()).collect();
        if let [x, y, w, h] = numbers[..] {
            viewport = viewport.with_position([x, y]).with_inner_size([w, h]).with_active(false);
        }
    }
    let mut begun = Some(app::Begun { file, at, listener, settings, watched, mpv, hearing, tools });
    #[cfg_attr(not(target_os = "linux"), allow(unused_mut))]
    let mut options = eframe::NativeOptions { viewport, ..Default::default() };
    #[cfg(target_os = "linux")]
    native::choose_display(&mut options);
    #[cfg(target_os = "macos")]
    instance::expect_files();
    #[cfg(windows)]
    let ended = match run(options.clone(), &mut begun) {
        // nothing has begun yet: the same again, drawn the other way
        Err(_) if begun.is_some() && angle::give_up() => match run(options.clone(), &mut begun) {
            Err(_) if begun.is_some() => {
                angle::make_do();
                run(options, &mut begun)
            }
            ended => ended,
        },
        ended => ended,
    };
    #[cfg(not(windows))]
    let ended = run(options, &mut begun);
    // Ending in the usual way, a graphics driver takes itself apart while mpv may still be decoding with it. Everything is
    // saved by now, so there is no need to wait for either.
    #[cfg(target_os = "linux")]
    if ended.is_ok() {
        // SAFETY: it only ends the program
        unsafe { libc::_exit(0) };
    }
    ended
}

/// The window, until it is closed. Takes what has begun once there is something to draw with.
fn run(options: eframe::NativeOptions, begun: &mut Option<app::Begun>) -> eframe::Result {
    let make = |cc: &eframe::CreationContext<'_>| -> Result<Box<dyn eframe::App>, Box<dyn std::error::Error + Send + Sync>> {
        #[cfg(windows)]
        if !cc.gl.as_ref().is_some_and(|gl| angle::is_fit(gl)) {
            return Err("ANGLE Doesn't Work Here".into());
        }
        Ok(Box::new(app::Player::new(cc, begun.take().ok_or("Already Running")?)?))
    };
    eframe::run_native(app::NAME, options, Box::new(make))
}
