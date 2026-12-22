//! Mvp Next: a player for game clips. The picture is the window; everything else comes when it is wanted, and what is
//! worth doing with a clip (cutting, fitting, sharing) is done without leaving it.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod chrome;
mod clock;
mod drag;
mod ffi;
mod folder;
mod icons;
mod input;
mod instance;
mod later;
mod library;
#[cfg(test)]
mod mark;
mod motion;
mod mpv;
mod native;
mod panels;
mod peek;
mod pick;
mod presets;
mod reel;
mod scan;
mod scene;
mod settings;
mod shader;
mod shell;
mod theme;
mod timeline;
mod transport;
mod trim;
mod upload;
mod wake;
mod work;

use std::path::Path;
use std::thread;

use eframe::egui;

use settings::Settings;

pub const VIDEO_EXTENSIONS: [&str; 17] = [
    "mp4", "mkv", "mov", "avi", "webm", "m4v", "wmv", "flv", "mpg", "mpeg", "ts", "m2ts", "mts", "3gp", "ogv", "vob", "gif",
];

fn main() -> eframe::Result {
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
    let settings = Settings::load();
    // the slowest parts of starting, while Windows makes the window
    let volume = settings.volume.clamp(5.0, 100.0).to_string();
    let hearing = app::Hearing::new(settings.hear_all);
    let (choose, first) = (hearing.choose(), file.clone().map(|file| (file, settings.loop_playback)));
    let mpv = thread::spawn(move || {
        let mut options = vec![("volume", volume.as_str()), ("audio-client-name", app::NAME)];
        // a player under test makes no sound, and can be told more, as in MVP_MPV="vd-lavc-threads=2;cache=no"
        let more = if robot { std::env::var("MVP_MPV").unwrap_or_default() } else { String::new() };
        if robot {
            options.push(("ao", "null"));
            options.extend(more.split(';').filter_map(|option| option.split_once('=')));
        }
        mpv::Started::new(&options, choose, first)
    });
    let tools = thread::spawn(recoder::find_tools);

    let mut viewport = egui::ViewportBuilder::default()
        .with_title(app::NAME)
        .with_inner_size([960.0, 540.0])
        .with_min_inner_size(native::SMALLEST)
        .with_decorations(false)
        // `native` brings its own icons and its own way of dropping files
        .with_icon(egui::IconData::default())
        .with_drag_and_drop(false);
    if robot {
        let place = std::env::var("MVP_PLACE").unwrap_or_default();
        let numbers: Vec<f32> = place.split(',').filter_map(|n| n.trim().parse().ok()).collect();
        if let [x, y, w, h] = numbers[..] {
            viewport = viewport.with_position([x, y]).with_inner_size([w, h]).with_active(false);
        }
    }
    let begun = app::Begun { file, listener, settings, mpv, hearing, tools };
    let options = eframe::NativeOptions { viewport, ..Default::default() };
    eframe::run_native(app::NAME, options, Box::new(|cc| Ok(Box::new(app::Player::new(cc, begun)?))))
}
