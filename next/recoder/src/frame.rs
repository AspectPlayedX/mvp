//! One frame as a picture, for the clipboard.

use crate::colour::{for_every_screen, Filters};
use crate::errors::explain;
use crate::ffmpeg::{command, run, Tools, PATIENCE};
use crate::frames::{frames_around, GAP, NO_FRAME};
use crate::job::QUIET;
use crate::probe::{MediaInfo, Video};

/// A picture as an ordinary screen shows it: upright, with square pixels, HDR toned down.
#[derive(Clone, Debug, PartialEq)]
pub struct Picture {
    pub width: u32,
    pub height: u32,
    /// four bytes per pixel: red, green, blue, and 255
    pub rgba: Vec<u8>,
}

/// The frame on screen at this time, at full size. Decodes from the keyframe before, so it takes up to a second:
/// call it on a thread.
pub fn grab_frame(tools: &Tools, info: &MediaInfo, at: f64) -> Result<Picture, String> {
    grab_small_frame(tools, info, at, u32::MAX)
}

/// The same, no higher than `tall`.
pub fn grab_small_frame(tools: &Tools, info: &MediaInfo, at: f64, tall: u32) -> Result<Picture, String> {
    let video = info.picture()?;
    let around = frames_around(tools, info, at, at)?;
    let frame = around.on_screen(at).ok_or(NO_FRAME)?;
    let key = around.key_before(frame.at);
    let (width, height) = if tall < video.height { shrunk(video, tall) } else { (video.width, video.height) };
    let mut filters = vec![format!("trim=start={:.6}", frame.at - key - 2.0 * GAP)];
    filters.extend(for_every_screen(video, Filters::needed_for(tools, video), width, height, "rgba"));
    let mut ask = command(tools.ffmpeg()?);
    ask.args(QUIET).args(["-noaccurate_seek", "-ss", &format!("{:.6}", key + GAP), "-i"]).arg(&info.path);
    ask.args(["-map", "0:V:0", "-vf", &filters.join(","), "-frames:v", "1", "-f", "rawvideo", "-"]);
    let ran = run(&mut ask, PATIENCE)?;
    if ran.stdout.len() != width as usize * height as usize * 4 {
        return Err(explain(&ran.stderr));
    }
    Ok(Picture { width, height, rgba: ran.stdout })
}

/// A size as high as that, or as the picture itself, and even both ways.
pub(crate) fn shrunk(video: &Video, tall: u32) -> (u32, u32) {
    let tall = tall.min(video.height).max(2) & !1;
    let wide = (f64::from(video.width) * f64::from(tall) / f64::from(video.height.max(1)) / 2.0).round() as u32 * 2;
    (wide.max(2), tall)
}
