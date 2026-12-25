//! The setup program: one window in the player's own look, with the player's files behind it (see `pack`).
//! What is done to Windows is done by scripts/install.ps1, which is among those files: this unpacks them and runs it.
//! A copy without the files is installed as uninstall.exe, and is known by that name.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
#![cfg_attr(not(windows), allow(unused))]

#[cfg(windows)]
#[path = "../../player/src/features.rs"]
mod features;
#[cfg(windows)]
mod frame;
#[cfg(windows)]
mod ground;
#[cfg(windows)]
#[allow(dead_code)]
#[path = "../../player/src/icons.rs"]
mod icons;
#[cfg(windows)]
mod input {
    //! What theme.rs asks of the player's module of this name: only a Mac calls its keys differently.
    pub fn key_name(key: &str) -> &str {
        key
    }
}
#[cfg(windows)]
#[allow(dead_code)]
#[path = "../../player/src/mark.rs"]
mod mark;
#[cfg(windows)]
#[allow(dead_code)]
#[path = "../../player/src/motion.rs"]
mod motion;
#[cfg(windows)]
mod pack;
#[cfg(windows)]
mod picture;
#[cfg(all(windows, feature = "robot"))]
mod robot;
#[cfg(windows)]
#[allow(dead_code)]
#[path = "../../player/src/theme.rs"]
mod theme;
#[cfg(windows)]
mod turn;
#[cfg(windows)]
mod window;
#[cfg(windows)]
mod words;

#[cfg(windows)]
fn main() {
    // --pack to.exe file...: how scripts/pack.ps1 makes the setup program
    let mut arguments = std::env::args_os().skip(1);
    if arguments.next().is_some_and(|a| a == "--pack") {
        let paths: Vec<std::path::PathBuf> = arguments.map(Into::into).collect();
        let packed = match &paths[..] {
            [to, files @ ..] if !files.is_empty() => std::env::current_exe().and_then(|me| pack::write(&me, files, to)),
            _ => Err(std::io::Error::other("--pack needs a target and files")),
        };
        if let Err(e) = packed {
            eprintln!("{e}");
            std::process::exit(1);
        }
        return;
    }
    // --update: how the player has a newer version put in its place, without a window and while it runs
    if std::env::args_os().nth(1).is_some_and(|a| a == "--update") {
        if let Err(why) = window::update() {
            eprintln!("{why}");
            std::process::exit(1);
        }
        return;
    }
    if window::run().is_err() {
        window::cannot_draw();
        std::process::exit(1);
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("On Linux, use scripts/install.sh");
    std::process::exit(1);
}
