//! What the player remembers between runs: playback, re-encode, export and after-export choices.
//! A plain `key=value` file in %APPDATA%\Mpv, so it can be read and fixed by hand.

use std::fs;
use std::path::PathBuf;
use std::time::SystemTime;

use recoder::{CodecKey, Container};

use crate::upload::{Expiry, Host};

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub codec: CodecKey,
    /// 0-100
    pub quality: u8,
    pub hardware: bool,
    pub replace_original: bool,

    pub container: Container,
    pub overwrite: bool,
    /// empty: next to the source
    pub export_folder: Option<PathBuf>,

    pub trash_original: bool,
    pub delete_if_trash_fails: bool,
    pub convert_after_export: bool,

    /// the size limit "Fit for Discord" aims under, in MB
    pub fit_mb: u64,
    /// picture height and frame rate for Fit for Discord; None lets it choose
    pub fit_height: Option<u32>,
    pub fit_fps: Option<u32>,
    /// use the graphics card for fitting: much faster, a little softer
    pub fit_fast: bool,
    pub share_host: Host,
    /// shrink under 100 MB before uploading, so Discord shows a player instead of a link
    pub share_fit_first: bool,
    /// lets Catbox uploads be deleted later; empty for anonymous uploads
    pub catbox_userhash: String,
    /// start over at the end instead of stopping on the last frame
    pub loop_playback: bool,
    /// trims start on the very frame marked, re-encoding up to the next keyframe
    pub exact_cut: bool,
    /// see-through smoked-glass menus and dialogs; off is the original solid look
    pub glass: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            codec: CodecKey::H265,
            quality: 100,
            hardware: true,
            replace_original: false,
            container: Container::Same,
            overwrite: false,
            export_folder: None,
            trash_original: false,
            delete_if_trash_fails: false,
            convert_after_export: false,
            fit_mb: 10,
            fit_height: None,
            fit_fps: None,
            fit_fast: false,
            share_host: Host::Catbox,
            share_fit_first: true,
            catbox_userhash: String::new(),
            loop_playback: false,
            exact_cut: true,
            glass: true,
        }
    }
}

fn codec_key(text: &str) -> Option<CodecKey> {
    Some(match text {
        "h265" => CodecKey::H265,
        "h264" => CodecKey::H264,
        "av1" => CodecKey::Av1,
        "vp9" => CodecKey::Vp9,
        _ => return None,
    })
}

fn codec_text(key: CodecKey) -> &'static str {
    match key {
        CodecKey::H265 => "h265",
        CodecKey::H264 => "h264",
        CodecKey::Av1 => "av1",
        CodecKey::Vp9 => "vp9",
    }
}

fn container_key(text: &str) -> Option<Container> {
    Some(match text {
        "same" => Container::Same,
        "mp4" => Container::Mp4,
        "mkv" => Container::Mkv,
        "mov" => Container::Mov,
        _ => return None,
    })
}

fn container_text(c: Container) -> &'static str {
    match c {
        Container::Same => "same",
        Container::Mp4 => "mp4",
        Container::Mkv => "mkv",
        Container::Mov => "mov",
    }
}

fn file() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(|d| PathBuf::from(d).join("Mpv").join("settings.txt"))
}

impl Settings {
    pub fn parse(text: &str) -> Settings {
        let mut s = Settings::default();
        for (key, value) in text.lines().filter_map(|l| l.split_once('=')).map(|(k, v)| (k.trim(), v.trim())) {
            let flag = value == "true";
            match key {
                "codec" => s.codec = codec_key(value).unwrap_or(s.codec),
                "quality" => s.quality = value.parse::<u8>().map_or(s.quality, |q| q.min(100)),
                "hardware" => s.hardware = flag,
                "replace_original" => s.replace_original = flag,
                "container" => s.container = container_key(value).unwrap_or(s.container),
                "overwrite" => s.overwrite = flag,
                "export_folder" => s.export_folder = (!value.is_empty()).then(|| PathBuf::from(value)),
                "trash_original" => s.trash_original = flag,
                "delete_if_trash_fails" => s.delete_if_trash_fails = flag,
                "convert_after_export" => s.convert_after_export = flag,
                "fit_mb" => s.fit_mb = value.parse::<u64>().ok().filter(|m| (1..=1000).contains(m)).unwrap_or(s.fit_mb),
                "share_host" => {
                    s.share_host = match value {
                        "catbox" => Host::Catbox,
                        other => other.strip_prefix("litterbox:").and_then(Expiry::from_code).map_or(s.share_host, Host::Litterbox),
                    }
                }
                "share_fit_first" => s.share_fit_first = flag,
                // any even height and any frame rate in reason: Fit's Custom choice takes more than the listed ones
                "fit_height" => s.fit_height = value.parse::<u32>().ok().filter(|h| (144..=4320).contains(h) && h % 2 == 0),
                "fit_fps" => s.fit_fps = value.parse::<u32>().ok().filter(|f| (1..=240).contains(f)),
                "fit_fast" => s.fit_fast = flag,
                "loop" => s.loop_playback = flag,
                "exact_cut" => s.exact_cut = flag,
                "glass" => s.glass = flag,
                "catbox_userhash" => s.catbox_userhash = value.chars().filter(char::is_ascii_alphanumeric).collect(),
                _ => {}
            }
        }
        s
    }

    pub fn to_text(&self) -> String {
        let folder = self.export_folder.as_ref().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
        [
            format!("codec={}", codec_text(self.codec)),
            format!("quality={}", self.quality),
            format!("hardware={}", self.hardware),
            format!("replace_original={}", self.replace_original),
            format!("container={}", container_text(self.container)),
            format!("overwrite={}", self.overwrite),
            format!("export_folder={folder}"),
            format!("trash_original={}", self.trash_original),
            format!("delete_if_trash_fails={}", self.delete_if_trash_fails),
            format!("convert_after_export={}", self.convert_after_export),
            format!("fit_mb={}", self.fit_mb),
            format!(
                "share_host={}",
                match self.share_host {
                    Host::Catbox => "catbox".to_string(),
                    Host::Litterbox(e) => format!("litterbox:{}", e.code()),
                }
            ),
            format!("share_fit_first={}", self.share_fit_first),
            format!("fit_height={}", self.fit_height.map(|h| h.to_string()).unwrap_or_default()),
            format!("fit_fps={}", self.fit_fps.map(|f| f.to_string()).unwrap_or_default()),
            format!("fit_fast={}", self.fit_fast),
            format!("catbox_userhash={}", self.catbox_userhash),
            format!("loop={}", self.loop_playback),
            format!("exact_cut={}", self.exact_cut),
            format!("glass={}", self.glass),
        ]
        .join("\n")
            + "\n"
    }

    /// When the file was last written, by this process or another (the settings window and the player share it).
    pub fn modified() -> Option<SystemTime> {
        file().and_then(|f| fs::metadata(f).ok()).and_then(|m| m.modified().ok())
    }

    pub fn load() -> Settings {
        file().and_then(|f| fs::read_to_string(f).ok()).map(|t| Settings::parse(&t)).unwrap_or_default()
    }

    /// Best effort: losing a preference is not worth bothering anyone about.
    pub fn save(&self) {
        if let Some(path) = file() {
            if let Some(dir) = path.parent() {
                let _ = fs::create_dir_all(dir);
            }
            let _ = fs::write(path, self.to_text());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips() {
        let s = Settings {
            codec: CodecKey::Av1,
            quality: 42,
            container: Container::Mkv,
            export_folder: Some(PathBuf::from("C:\\Users\\me\\Videos")),
            trash_original: true,
            fit_mb: 50,
            fit_height: Some(1000),
            fit_fps: Some(45),
            fit_fast: true,
            share_host: Host::Litterbox(Expiry::Day),
            share_fit_first: false,
            catbox_userhash: "abc123".into(),
            loop_playback: true,
            exact_cut: false,
            glass: false,
            ..Settings::default()
        };
        assert_eq!(Settings::parse(&s.to_text()), s);
    }

    #[test]
    fn ignores_junk() {
        let s = Settings::parse("codec=nope\nquality=250\nrandom\nexport_folder=\n");
        assert_eq!(s.codec, CodecKey::H265);
        assert_eq!(s.quality, 100);
        assert_eq!(s.export_folder, None);
        let odd = Settings::parse("fit_height=721\nfit_fps=999\n");
        assert_eq!((odd.fit_height, odd.fit_fps), (None, None));
    }
}
