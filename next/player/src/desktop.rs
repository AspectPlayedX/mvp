//! What the player wants of the desktop, whichever one it runs on. How each does it is in its own `native`.

use std::path::{Path, PathBuf};

use crate::library::rebased;

/// How near a new window must come to the clip's own size, or half of it, to open at exactly that.
const CLEAN: f64 = 0.08;
/// Smallest picture, in points. The same goes to winit as the smallest inner size.
pub const SMALLEST: [f32; 2] = [360.0, 220.0];

/// What a job is doing, for the taskbar button or the icon in the Dock.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Progress {
    None,
    /// at work, and no telling how far
    Busy,
    /// 0 to 1
    Part(f32),
    Failed,
}

/// One of the buttons under the window's preview on the taskbar, or of a Mac's media keys.
#[cfg_attr(target_os = "linux", allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MediaButton {
    Previous,
    PlayPause,
    Next,
}

/// Which of them can be pressed, and whether the one in the middle pauses.
#[cfg_attr(target_os = "linux", allow(dead_code))]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MediaButtons {
    pub previous: bool,
    pub play: bool,
    pub next: bool,
    pub playing: bool,
}

/// What must not go to sleep while nobody touches the mouse.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Awake {
    #[default]
    Nothing,
    /// a job is running
    Computer,
    /// a clip is playing
    Screen,
}

/// What the user has set for all programs and the interface goes by.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Preferences {
    /// "Animation effects"
    pub animations: bool,
    /// how long a message stays, in seconds
    pub message: f32,
    /// longest time between the clicks of a double-click, in seconds
    pub double_click: f32,
    /// how many lines one notch of the wheel is
    pub lines: f32,
    pub high_contrast: bool,
}

/// The picture for a clip that opens in a window of `area`: that much of it in the clip's shape, but neither smaller than `least`
/// nor larger than the `room`; a clip too long for both gets bars. If the clip's own size or half of it is near, exactly that, so
/// that its pixels stay clean.
pub fn fit(clip: (u32, u32), area: f64, least: [f64; 2], room: [f64; 2]) -> [f64; 2] {
    let whole = clip.0 as f64;
    let shape = whole / clip.1 as f64;
    let (narrowest, widest) = (least[0].max(least[1] * shape), room[0].min(room[1] * shape));
    let w = (area * shape).sqrt().max(narrowest).min(widest);
    let clean = [whole, whole / 2.0].into_iter().find(|clean| (w / clean - 1.0).abs() < CLEAN && (narrowest..=widest).contains(clean));
    let w = clean.unwrap_or(w);
    [w.max(least[0]), (w / shape).max(least[1])]
}

/// The system doesn't let the player look into its bin. Only macOS is like that.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Closed;

/// Whether a deleted file may be shown, and deleted for good. The bin belongs to whoever sits here: a player under test sees in it only what
/// came out of the one folder that MVP_BIN names, and nothing where none is named.
pub fn may_touch(deleted: &Path) -> bool {
    if cfg!(test) {
        // from the folder of a test of this very run, see `Scratch`
        let end = format!(" {}", std::process::id());
        return deleted.iter().filter_map(|part| part.to_str()).any(|name| name.starts_with("mvp ") && name.ends_with(&end));
    }
    if cfg!(feature = "robot") {
        let own = std::env::var_os("MVP_BIN").map(PathBuf::from).filter(|own| own.is_absolute() && own.parent().is_some());
        return own.is_some_and(|own| rebased(deleted, &own, &own).is_some());
    }
    true
}

/// For tests: a path as Windows writes it, the way this system does.
#[cfg(test)]
pub fn native_path(windows: &str) -> PathBuf {
    if cfg!(windows) { windows.into() } else { windows[2..].replace('\\', "/").into() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_test_sees_nothing_in_the_bin_but_its_own() {
        let own = format!("C:\\Temp\\mvp undo {}\\a.mp4", std::process::id());
        assert!(may_touch(&native_path(&own)));
        for other in ["C:\\Clips\\a.mp4", "C:\\Temp\\mvp undo 0\\a.mp4", "C:\\mvp\\a.mp4"] {
            assert!(!may_touch(&native_path(other)), "{other}");
        }
    }

    #[test]
    fn a_new_window_takes_the_shape_of_the_clip() {
        let fit = |clip, area| fit(clip, area, [360.0, 220.0], [2560.0, 1392.0]).map(|side| side.round() as i32);
        assert_eq!(fit((2560, 1440), 1280.0 * 700.0), [1280, 720], "half the clip is near enough to be exactly that");
        assert_eq!(fit((1280, 720), 1240.0 * 700.0), [1280, 720], "and so is the clip itself");
        assert_eq!(fit((2560, 1440), 960.0 * 540.0), [960, 540], "otherwise the area stays");
        assert_eq!(fit((1080, 1920), 1280.0 * 720.0), [720, 1280], "a phone clip stands upright");
        assert_eq!(fit((3840, 2160), 4000.0 * 3000.0), [2475, 1392], "nothing is larger than the screen");
        assert_eq!(fit((320, 240), 100.0 * 100.0), [360, 270], "nor smaller than the interface can take");
        assert_eq!(fit((340, 255), 100.0 * 100.0), [360, 270], "not even to match the clip");
        assert_eq!(fit((6400, 100), 1280.0 * 720.0), [2560, 220], "a strip that is thinner than that gets bars");
        assert_eq!(fit((100, 4000), 1280.0 * 720.0), [360, 1392]);
    }
}
