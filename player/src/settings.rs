//! What the player remembers between runs: re-encode choices, export choices and what to do after an export.
//! A plain `key=value` file in %APPDATA%\Mpv, so it can be read and fixed by hand.

use std::fs;
use std::path::PathBuf;

use recoder::{CodecKey, Container};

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

    pub ask_after_export: bool,
    pub trash_original: bool,
    pub delete_if_trash_fails: bool,
    pub convert_after_export: bool,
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
            ask_after_export: true,
            trash_original: false,
            delete_if_trash_fails: false,
            convert_after_export: false,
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
                "ask_after_export" => s.ask_after_export = flag,
                "trash_original" => s.trash_original = flag,
                "delete_if_trash_fails" => s.delete_if_trash_fails = flag,
                "convert_after_export" => s.convert_after_export = flag,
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
            format!("ask_after_export={}", self.ask_after_export),
            format!("trash_original={}", self.trash_original),
            format!("delete_if_trash_fails={}", self.delete_if_trash_fails),
            format!("convert_after_export={}", self.convert_after_export),
        ]
        .join("\n")
            + "\n"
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
    }
}
