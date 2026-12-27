//! What the player remembers between runs: `key=value` lines in settings.txt in %APPDATA%\MVP, or on Linux in
//! ~/.config/mvp, to be read and mended by hand. The first run starts from the original player's settings and uploads, whose
//! files are only ever read.

use std::fs::{self, File};
use std::io::{self, ErrorKind, Write};
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::thread;
use std::time::Duration;

use recoder::{CodecKey, Container, GifQuality, Scaler, GIF_FPS, GIF_HEIGHTS};

use crate::features::Features;
use crate::folder::Sort;
use crate::subtitles::{rgba, Look};
use crate::upload::{self, Expiry, Host, Shared};

/// The sizes Fit for Discord aims under, in MB.
pub const FIT_MB: [u64; 3] = [20, 50, 100];

/// What there is to upscale to: 1440p, 4K, 5K and 8K.
pub const UPSCALE_LINES: [u32; 4] = [1440, 2160, 2880, 4320];

/// How large the right-click menus can be, in percent.
pub const MENU_SIZES: RangeInclusive<f64> = 50.0..=200.0;
pub const START_SIZES: RangeInclusive<f64> = 50.0..=150.0;
pub const FOLDER_SIZES: RangeInclusive<f64> = 50.0..=200.0;
/// How see-through glass can be, in percent: from not at all to hardly tinted.
pub const TRANSPARENCIES: RangeInclusive<f64> = 0.0..=100.0;

/// Not `Debug`: the userhash has no business in a log.
#[derive(Clone, PartialEq)]
pub struct Settings {
    pub codec: CodecKey,
    /// 0 to 100
    pub quality: u8,
    pub hardware: bool,

    pub container: Container,
    /// None: next to the source
    pub export_folder: Option<PathBuf>,
    /// cuts start on the very frame marked, re-encoding up to the next keyframe
    pub exact_cut: bool,
    /// what was ticked after the last cut
    pub trash_original: bool,
    pub convert_after_export: bool,

    /// one of `FIT_MB`
    pub fit_mb: u64,
    /// picture height and frame rate for Fit for Discord; None lets the plan choose
    pub fit_height: Option<u32>,
    pub fit_fps: Option<u32>,
    /// fit on the graphics card: much faster, a little softer
    pub fit_fast: bool,

    /// Merge and Vertical Crop keep the audio tracks of a recording apart, rather than making one of what is heard
    pub separate_tracks: bool,

    pub upscale_filter: Scaler,
    /// the shorter side, one of `UPSCALE_LINES`
    pub upscale_lines: u32,
    /// H.264 or H.265
    pub upscale_codec: CodecKey,
    pub upscale_gpu: bool,

    pub gif_quality: GifQuality,
    /// one of `GIF_HEIGHTS` and one of `GIF_FPS`; None for what suits most clips
    pub gif_height: Option<u32>,
    pub gif_fps: Option<u32>,

    /// the Blur preset that was chosen last; empty when it was none that has a name
    pub blur_preset: String,
    /// the blur grows and shrinks with its output frame rate
    pub blur_tied: bool,
    /// the graphics card for RIFE; None for the one chosen in Blur
    pub blur_card: Option<i32>,

    pub share_host: Host,
    /// shrink under 100 MB before uploading, so that Discord shows a player instead of a link
    pub share_fit_first: bool,
    /// lets uploads to Catbox be deleted later; empty for anonymous ones
    pub catbox_userhash: String,

    /// start over at the end instead of stopping on the last frame
    pub loop_playback: bool,
    /// 0 to 100, and never read as less than 5: a silent start looks like a fault
    pub volume: f64,
    /// all of a recorder's audio tracks at once, not just the first
    pub hear_all: bool,
    /// where the window was, one line in the Windows part's own words; empty when it hasn't said
    pub window: String,
    /// where the last clip was opened from; empty before the first
    pub last_folder: String,

    /// see-through menus and dialogs, or solid ones
    pub glass: bool,
    /// one of `TRANSPARENCIES`: how much shows through glass, and how much light the latest clip gives the start screen
    pub transparency: f64,
    /// one of `MENU_SIZES`, and whether it grows and shrinks with the window as well
    pub menu_size: f64,
    pub menu_follows: bool,
    /// its rows have their icons in front
    pub menu_icons: bool,
    /// one of `START_SIZES`: how large the clips on the start screen are, and all that goes with them
    pub start_size: f64,
    /// the first row there, when it holds the latest clips, is larger than the others
    pub large_latest: bool,
    /// one of `FOLDER_SIZES`: how large the folders there are, and in what colour. None for that of the player
    pub folder_size: f64,
    pub folder_color: Option<[u8; 3]>,
    /// light from the picture on the black bars
    pub ambient: bool,
    pub movable_dialogs: bool,
    /// the newest clips on the start screen
    pub recent: bool,
    /// the start screen shows a directory rather than the newest clips
    pub browsing: bool,
    /// the one that was selected; None for the Videos folder
    pub directory: Option<PathBuf>,
    /// what its clips are sorted by, and whether the other way round
    pub sort: Sort,
    pub sort_back: bool,
    /// hidden folders are there all the same, but told apart
    pub show_hidden: bool,
    /// the seek bar rises where the clip is loud
    pub spectrograph: bool,
    pub subtitles: Look,
    /// what is left out is in no menu
    pub features: Features,

    /// lines this version makes nothing of, handed back as they came
    pub unknown: Vec<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            codec: CodecKey::H265,
            quality: 100,
            hardware: true,
            container: Container::Same,
            export_folder: None,
            exact_cut: true,
            trash_original: false,
            convert_after_export: false,
            fit_mb: FIT_MB[0],
            fit_height: None,
            fit_fps: None,
            fit_fast: false,
            separate_tracks: true,
            upscale_filter: Scaler::Point,
            upscale_lines: 2160,
            upscale_codec: CodecKey::H264,
            upscale_gpu: true,
            gif_quality: GifQuality::default(),
            gif_height: None,
            gif_fps: None,
            blur_preset: String::new(),
            blur_tied: true,
            blur_card: None,
            share_host: Host::Catbox,
            share_fit_first: true,
            catbox_userhash: String::new(),
            loop_playback: false,
            volume: 100.0,
            hear_all: true,
            window: String::new(),
            last_folder: String::new(),
            glass: true,
            transparency: 50.0,
            menu_size: 100.0,
            menu_icons: true,
            menu_follows: true,
            start_size: 100.0,
            large_latest: true,
            folder_size: 100.0,
            folder_color: None,
            ambient: true,
            movable_dialogs: false,
            recent: true,
            browsing: false,
            directory: None,
            sort: Sort::Date,
            sort_back: false,
            show_hidden: false,
            spectrograph: true,
            subtitles: Look::default(),
            features: Features::default(),
            unknown: Vec::new(),
        }
    }
}

const CODEC_KEYS: [(&str, CodecKey); 4] = [("h265", CodecKey::H265), ("h264", CodecKey::H264), ("av1", CodecKey::Av1), ("vp9", CodecKey::Vp9)];
const CONTAINER_KEYS: [(&str, Container); 4] =
    [("same", Container::Same), ("mp4", Container::Mp4), ("mkv", Container::Mkv), ("mov", Container::Mov)];

const GIF_QUALITY_KEYS: [(&str, GifQuality); 3] = [("low", GifQuality::Low), ("medium", GifQuality::Medium), ("high", GifQuality::High)];
const SORT_KEYS: [(&str, Sort); 4] = [("date", Sort::Date), ("name", Sort::Name), ("size", Sort::Size), ("length", Sort::Length)];

fn scaler(name: &str) -> Option<Scaler> {
    Scaler::ALL.into_iter().find(|s| s.name().eq_ignore_ascii_case(name))
}

fn by_name<T: Copy>(names: &[(&str, T)], name: &str) -> Option<T> {
    names.iter().find(|(n, _)| *n == name).map(|(_, value)| *value)
}

fn name_of<T: Copy + PartialEq>(names: &[(&'static str, T)], value: T) -> &'static str {
    names.iter().find(|(_, v)| *v == value).map_or("", |(name, _)| name)
}

fn host(name: &str) -> Option<Host> {
    if name == "catbox" {
        return Some(Host::Catbox);
    }
    name.strip_prefix("litterbox:").and_then(Expiry::from_code).map(Host::Litterbox)
}

/// A size in percent, or the nearest there is.
fn percent(value: &str, sizes: RangeInclusive<f64>) -> Option<f64> {
    let size = value.trim_end_matches('%').trim_end().parse().ok().filter(|v: &f64| v.is_finite())?;
    Some(size.round().clamp(*sizes.start(), *sizes.end()))
}

impl Settings {
    /// Reads what makes sense and leaves the rest at its default.
    fn parse(text: &str) -> Settings {
        let mut s = Settings::default();
        for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
            let (key, value) = line.split_once('=').map_or((line, ""), |(k, v)| (k.trim(), v.trim()));
            let flag = |now: bool| value.eq_ignore_ascii_case("true") || now && !value.eq_ignore_ascii_case("false");
            match key {
                "codec" => s.codec = by_name(&CODEC_KEYS, value).unwrap_or(s.codec),
                "quality" => s.quality = value.parse::<u8>().map_or(s.quality, |q| q.min(100)),
                "hardware" => s.hardware = flag(s.hardware),
                "container" => s.container = by_name(&CONTAINER_KEYS, value).unwrap_or(s.container),
                // Explorer copies paths in quotes
                "export_folder" => s.export_folder = Some(value.trim_matches('"')).filter(|v| !v.is_empty()).map(PathBuf::from),
                "exact_cut" => s.exact_cut = flag(s.exact_cut),
                "trash_original" => s.trash_original = flag(s.trash_original),
                "convert_after_export" => s.convert_after_export = flag(s.convert_after_export),
                // the limit for free accounts was 10 MB once
                "fit_mb" => s.fit_mb = value.parse().ok().filter(|mb| FIT_MB.contains(mb)).unwrap_or(FIT_MB[0]),
                // any even height and any frame rate in reason: Custom takes more than the listed ones
                "fit_height" => s.fit_height = value.parse().ok().filter(|h| (144..=4320).contains(h) && h % 2 == 0),
                "fit_fps" => s.fit_fps = value.parse().ok().filter(|f| (1..=240).contains(f)),
                "fit_fast" => s.fit_fast = flag(s.fit_fast),
                "separate_tracks" => s.separate_tracks = flag(s.separate_tracks),
                "upscale_filter" => s.upscale_filter = scaler(value).unwrap_or(s.upscale_filter),
                "upscale_lines" => s.upscale_lines = value.parse().ok().filter(|n| UPSCALE_LINES.contains(n)).unwrap_or(s.upscale_lines),
                "upscale_codec" => {
                    s.upscale_codec = by_name(&CODEC_KEYS, value).filter(|c| matches!(c, CodecKey::H264 | CodecKey::H265)).unwrap_or(s.upscale_codec);
                }
                "upscale_gpu" => s.upscale_gpu = flag(s.upscale_gpu),
                "gif_quality" => s.gif_quality = by_name(&GIF_QUALITY_KEYS, value).unwrap_or(s.gif_quality),
                "gif_height" => s.gif_height = value.parse().ok().filter(|n| GIF_HEIGHTS.contains(n)),
                "gif_fps" => s.gif_fps = value.parse().ok().filter(|n| GIF_FPS.contains(n)),
                "blur_preset" => s.blur_preset = value.into(),
                "blur_tied" => s.blur_tied = flag(s.blur_tied),
                "blur_card" => s.blur_card = value.parse().ok().filter(|n| (0..32).contains(n)),
                "share_host" => s.share_host = host(value).unwrap_or(s.share_host),
                "share_fit_first" => s.share_fit_first = flag(s.share_fit_first),
                "catbox_userhash" => s.catbox_userhash = value.chars().filter(char::is_ascii_alphanumeric).collect(),
                "loop" => s.loop_playback = flag(s.loop_playback),
                "volume" => s.volume = value.parse().ok().filter(|v: &f64| v.is_finite()).map_or(s.volume, |v| v.clamp(5.0, 100.0)),
                "hear_all" => s.hear_all = flag(s.hear_all),
                "window" => s.window = value.into(),
                "last_folder" => s.last_folder = value.into(),
                "glass" => s.glass = flag(s.glass),
                "transparency" => s.transparency = percent(value, TRANSPARENCIES).unwrap_or(s.transparency),
                "menu_size" => s.menu_size = percent(value, MENU_SIZES).unwrap_or(s.menu_size),
                "start_size" => s.start_size = percent(value, START_SIZES).unwrap_or(s.start_size),
                "large_latest" => s.large_latest = flag(s.large_latest),
                "folder_size" => s.folder_size = percent(value, FOLDER_SIZES).unwrap_or(s.folder_size),
                "folder_color" => s.folder_color = rgba(&format!("{value}FF")).map(|[r, g, b, _]| [r, g, b]),
                "menu_follows" => s.menu_follows = flag(s.menu_follows),
                "menu_icons" => s.menu_icons = flag(s.menu_icons),
                "ambient" => s.ambient = flag(s.ambient),
                "movable_dialogs" => s.movable_dialogs = flag(s.movable_dialogs),
                "recent" => s.recent = flag(s.recent),
                "browsing" => s.browsing = flag(s.browsing),
                "directory" => s.directory = Some(value.trim_matches('"')).filter(|v| !v.is_empty()).map(PathBuf::from),
                "sort" => s.sort = by_name(&SORT_KEYS, value).unwrap_or(s.sort),
                "sort_back" => s.sort_back = flag(s.sort_back),
                "show_hidden" => s.show_hidden = flag(s.show_hidden),
                "spectrograph" => s.spectrograph = flag(s.spectrograph),
                "without" => s.features = Features::parse(value),
                _ if key.starts_with("sub_") && s.subtitles.read(key, value) => {}
                _ => s.unknown.push(line.into()),
            }
        }
        s
    }

    /// The original player's file. What this one asks each time, or never, stays behind, and so does `movable_dialogs`:
    /// it was written down as on whether anybody had wanted that or not.
    fn from_original(text: &str) -> Settings {
        const NOT_KEPT: [&str; 2] = ["replace_original", "delete_if_trash_fails"];
        let mut s = Settings { movable_dialogs: false, ..Settings::parse(text) };
        s.unknown.retain(|line| !NOT_KEPT.contains(&line.split('=').next().unwrap_or_default().trim()));
        s
    }

    fn to_text(&self) -> String {
        let path = |path: &Option<PathBuf>| path.as_ref().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
        let number = |n: Option<u32>| n.map(|n| n.to_string()).unwrap_or_default();
        let host = match self.share_host {
            Host::Catbox => "catbox".into(),
            Host::Litterbox(expiry) => format!("litterbox:{}", expiry.code()),
        };
        let mut lines = vec![
            format!("codec={}", name_of(&CODEC_KEYS, self.codec)),
            format!("quality={}", self.quality),
            format!("hardware={}", self.hardware),
            format!("container={}", name_of(&CONTAINER_KEYS, self.container)),
            format!("export_folder={}", path(&self.export_folder)),
            format!("exact_cut={}", self.exact_cut),
            format!("trash_original={}", self.trash_original),
            format!("convert_after_export={}", self.convert_after_export),
            format!("fit_mb={}", self.fit_mb),
            format!("fit_height={}", number(self.fit_height)),
            format!("fit_fps={}", number(self.fit_fps)),
            format!("fit_fast={}", self.fit_fast),
            format!("separate_tracks={}", self.separate_tracks),
            format!("upscale_filter={}", self.upscale_filter.name().to_lowercase()),
            format!("upscale_lines={}", self.upscale_lines),
            format!("upscale_codec={}", name_of(&CODEC_KEYS, self.upscale_codec)),
            format!("upscale_gpu={}", self.upscale_gpu),
            format!("gif_quality={}", name_of(&GIF_QUALITY_KEYS, self.gif_quality)),
            format!("gif_height={}", number(self.gif_height)),
            format!("gif_fps={}", number(self.gif_fps)),
            format!("blur_preset={}", self.blur_preset),
            format!("blur_tied={}", self.blur_tied),
            format!("blur_card={}", self.blur_card.map(|n| n.to_string()).unwrap_or_default()),
            format!("share_host={host}"),
            format!("share_fit_first={}", self.share_fit_first),
            format!("catbox_userhash={}", self.catbox_userhash),
            format!("loop={}", self.loop_playback),
            format!("volume={}", self.volume),
            format!("hear_all={}", self.hear_all),
            format!("window={}", self.window.replace(['\r', '\n'], " ")),
            format!("last_folder={}", self.last_folder),
            format!("glass={}", self.glass),
            format!("transparency={}", self.transparency),
            format!("menu_size={}", self.menu_size),
            format!("menu_follows={}", self.menu_follows),
            format!("menu_icons={}", self.menu_icons),
            format!("start_size={}", self.start_size),
            format!("large_latest={}", self.large_latest),
            format!("folder_size={}", self.folder_size),
            format!("folder_color={}", self.folder_color.map(|[r, g, b]| format!("#{r:02X}{g:02X}{b:02X}")).unwrap_or_default()),
            format!("ambient={}", self.ambient),
            format!("movable_dialogs={}", self.movable_dialogs),
            format!("recent={}", self.recent),
            format!("browsing={}", self.browsing),
            format!("directory={}", path(&self.directory)),
            format!("sort={}", name_of(&SORT_KEYS, self.sort)),
            format!("sort_back={}", self.sort_back),
            format!("show_hidden={}", self.show_hidden),
            format!("spectrograph={}", self.spectrograph),
            format!("without={}", self.features.without()),
        ];
        lines.extend(self.subtitles.lines());
        lines.extend(self.unknown.iter().cloned());
        lines.join("\n") + "\n"
    }

    /// Reads a small file or two: quick enough for the start of the program.
    pub fn load() -> Settings {
        Files::of_user().map(|mut f| f.settings()).unwrap_or_default()
    }

    /// Best effort: losing a preference is not worth bothering anyone about. Does nothing when nothing changed.
    pub fn save(&self) {
        if let Some(files) = Files::of_user() {
            let _ = files.save_settings(self);
        }
    }
}

/// Writes down which features are left out, for a player that isn't running. False when that didn't work.
pub fn leave_out(without: &str) -> bool {
    move_in();
    let features = Features::parse(without);
    Settings { features, ..Settings::load() }.save();
    Settings::load().features == features
}

/// What was shared so far, oldest first.
pub fn load_uploads() -> Vec<Shared> {
    Files::of_user().map(|mut f| f.uploads()).unwrap_or_default()
}

/// Links that were taken off the list since it was last loaded or saved go from the file, new ones come in; all else
/// that is in the file stays. False when the file couldn't be written.
pub fn save_uploads(list: &[Shared]) -> bool {
    Files::of_user().is_some_and(|mut files| files.save_uploads(list).is_ok())
}

/// Everything the player kept under its earlier name goes along to this one. For the start, before anything is read.
pub fn move_in() {
    data().into_iter().for_each(|data| move_in_at(&data));
}

fn move_in_at(data: &Path) {
    let (before, own) = (data.join(BEFORE), data.join(OWN));
    if before.is_dir() && !own.exists() {
        let _ = patiently(|| fs::rename(&before, &own), pause);
    }
}

/// Where the player keeps what is its own.
pub fn folder() -> Option<PathBuf> {
    data().map(|data| data.join(OWN))
}

/// Where all programs keep such things.
#[cfg(windows)]
fn data() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(PathBuf::from)
}

#[cfg(target_os = "macos")]
use crate::shell::data;

#[cfg(target_os = "linux")]
fn data() -> Option<PathBuf> {
    crate::shell::own_folder("XDG_CONFIG_HOME", ".config")
}

const OWN: &str = if cfg!(target_os = "linux") { "mvp" } else { "MVP" };
/// What that folder was called while the player was "Mvp Next".
const BEFORE: &str = if cfg!(target_os = "linux") { "mvp-next" } else { "Mvp Next" };
const SETTINGS: &str = "settings.txt";
const UPLOADS: &str = "shared.txt";

/// Where all of this is kept, and what has been seen there.
struct Files {
    own: PathBuf,
    /// the original player's folder: never written to
    original: PathBuf,
    /// The settings are there but couldn't be read, so they mustn't be written over with ones that start from nothing.
    unread: bool,
    /// the uploads as they were last read or written here, one line each
    seen: Vec<String>,
}

impl Files {
    /// `data`: where all programs keep such things
    fn new(data: &Path) -> Files {
        Files { own: data.join(OWN), original: data.join("Mpv"), unread: false, seen: Vec::new() }
    }

    fn of_user() -> Option<MutexGuard<'static, Files>> {
        static FILES: OnceLock<Option<Mutex<Files>>> = OnceLock::new();
        let files = FILES.get_or_init(|| data().map(|data| Mutex::new(Files::new(&data))));
        files.as_ref().map(|f| f.lock().unwrap_or_else(|e| e.into_inner()))
    }

    fn settings(&mut self) -> Settings {
        let settings = match read(&self.own.join(SETTINGS)) {
            Ok(None) => read(&self.original.join(SETTINGS)).map(|text| text.map(|t| Settings::from_original(&t))),
            own => own.map(|text| text.map(|t| Settings::parse(&t))),
        };
        self.unread = settings.is_err();
        settings.ok().flatten().unwrap_or_default()
    }

    fn save_settings(&self, settings: &Settings) -> io::Result<()> {
        if self.unread {
            return Err(ErrorKind::PermissionDenied.into());
        }
        replace(&self.own.join(SETTINGS), &settings.to_text())
    }

    /// The list as the disk has it: the original player's, until there is one of its own.
    fn uploads_text(&self) -> io::Result<String> {
        match read(&self.own.join(UPLOADS))? {
            Some(own) => Ok(own),
            None => Ok(read(&self.original.join(UPLOADS))?.unwrap_or_default()),
        }
    }

    fn uploads(&mut self) -> Vec<Shared> {
        let list = self.uploads_text().map(|text| upload::parse_history(&text)).unwrap_or_default();
        self.seen = list.iter().map(line).collect();
        list
    }

    /// The links are all there is to find an upload again. So nothing goes from the file but what was seen and then taken
    /// off the list: not a line this version makes nothing of, nor another window's upload, nor a list that couldn't be
    /// read when the program started.
    fn save_uploads(&mut self, list: &[Shared]) -> io::Result<()> {
        let list: Vec<String> = list.iter().map(line).collect();
        let mut lines = Vec::new();
        for there in self.uploads_text()?.lines().filter(|l| !l.trim().is_empty()) {
            let there = upload::parse_history(there).first().map_or_else(|| format!("{there}\n"), line);
            if list.contains(&there) || !self.seen.contains(&there) {
                lines.push(there);
            }
        }
        let new: Vec<String> = list.iter().filter(|l| !lines.contains(l)).cloned().collect();
        lines.extend(new);
        replace(&self.own.join(UPLOADS), &lines.concat())?;
        self.seen = list;
        Ok(())
    }
}

fn line(upload: &Shared) -> String {
    upload::history_text(std::slice::from_ref(upload))
}

/// None when there is no such file.
pub fn read(path: &Path) -> io::Result<Option<String>> {
    match patiently(|| fs::read(path), pause) {
        Ok(bytes) => Ok(Some(decode(&bytes))),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Whatever Windows' editors and shells may have made of a file that was mended by hand: UTF-8 with a mark in front or
/// without one, UTF-16, or a byte for each letter as in the old days, so that a path keeps its umlauts.
fn decode(bytes: &[u8]) -> String {
    let wide = |bytes: &[u8], unit: fn([u8; 2]) -> u16| {
        let units: Vec<u16> = bytes.chunks_exact(2).map(|b| unit([b[0], b[1]])).collect();
        String::from_utf16_lossy(&units)
    };
    match bytes {
        [0xFF, 0xFE, rest @ ..] => wide(rest, u16::from_le_bytes),
        [0xFE, 0xFF, rest @ ..] => wide(rest, u16::from_be_bytes),
        [0xEF, 0xBB, 0xBF, rest @ ..] => String::from_utf8_lossy(rest).into_owned(),
        _ => String::from_utf8(bytes.to_vec()).unwrap_or_else(|_| bytes.iter().map(|b| char::from(*b)).collect()),
    }
}

/// Writes a new file beside the old one, then puts it in its place in one step: whatever goes wrong half-way, a crash
/// included, one of the two is there whole.
pub fn replace(path: &Path, text: &str) -> io::Result<()> {
    if fs::read(path).is_ok_and(|now| now == text.as_bytes()) {
        return Ok(());
    }
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder)?;
    }
    let new = path.with_extension(format!("{}.new", std::process::id()));
    let written = File::create(&new).and_then(|mut file| {
        file.write_all(text.as_bytes())?;
        // or the new name could reach the disk before what is in the file does
        file.sync_all()
    });
    let done = written.and_then(|()| patiently(|| fs::rename(&new, path), pause));
    if done.is_err() {
        let _ = fs::remove_file(&new);
    }
    done
}

/// A virus scanner or a backup holds a file for a moment only: tries again until it works, for a fifth of a second.
fn patiently<T>(mut act: impl FnMut() -> io::Result<T>, mut wait: impl FnMut()) -> io::Result<T> {
    for _ in 0..20 {
        match act() {
            Err(e) if e.kind() != ErrorKind::NotFound => wait(),
            result => return result,
        }
    }
    act()
}

fn pause() {
    thread::sleep(Duration::from_millis(10));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    /// A place for settings to play with, gone again at the end.
    struct Trial(PathBuf);

    impl Trial {
        fn new() -> Trial {
            static COUNT: AtomicU32 = AtomicU32::new(0);
            let n = COUNT.fetch_add(1, Ordering::Relaxed);
            let folder = std::env::temp_dir().join(format!("mvp-settings-{}-{n}", std::process::id()));
            for player in ["Mpv", OWN] {
                fs::create_dir_all(folder.join(player)).unwrap();
            }
            Trial(folder)
        }

        fn start(&self) -> Files {
            Files::new(&self.0)
        }

        fn original(&self, file: &str) -> PathBuf {
            self.0.join("Mpv").join(file)
        }

        fn own(&self, file: &str) -> PathBuf {
            self.0.join(OWN).join(file)
        }
    }

    impl Drop for Trial {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// Opens a file so that others may do this much with it: 0 nothing at all, 1 read it.
    #[cfg(windows)]
    fn hold(path: &Path, others: u32) -> File {
        use std::os::windows::fs::OpenOptionsExt;
        fs::OpenOptions::new().read(true).share_mode(others).open(path).unwrap()
    }

    /// The same, where nobody can hold a file: the rights to it, or to its folder, are taken away and given back at the end.
    #[cfg(not(windows))]
    struct Held(PathBuf, fs::Permissions);

    #[cfg(not(windows))]
    fn hold(path: &Path, others: u32) -> Held {
        use std::os::unix::fs::PermissionsExt;
        let (at, rights) = if others == 0 { (path, 0) } else { (path.parent().unwrap(), 0o500) };
        let were = fs::metadata(at).unwrap().permissions();
        fs::set_permissions(at, fs::Permissions::from_mode(rights)).unwrap();
        Held(at.to_owned(), were)
    }

    #[cfg(not(windows))]
    impl Drop for Held {
        fn drop(&mut self) {
            let _ = fs::set_permissions(&self.0, self.1.clone());
        }
    }

    #[test]
    fn what_was_kept_under_the_earlier_name_comes_along_once() {
        let trial = Trial::new();
        let (before, own) = (trial.0.join(BEFORE), trial.0.join(OWN));
        fs::remove_dir(&own).unwrap();
        move_in_at(&trial.0);
        assert!(!own.exists(), "nothing to bring");
        fs::create_dir_all(before.join("blur")).unwrap();
        fs::write(before.join(SETTINGS), "volume=35\n").unwrap();
        fs::write(before.join("blur").join("mine.cfg"), "a preset").unwrap();
        move_in_at(&trial.0);
        assert!(!before.exists());
        assert_eq!(trial.start().settings().volume, 35.0);
        assert_eq!(fs::read_to_string(own.join("blur").join("mine.cfg")).unwrap(), "a preset");
        // never over what is there by now
        fs::create_dir_all(&before).unwrap();
        fs::write(before.join(SETTINGS), "volume=80\n").unwrap();
        move_in_at(&trial.0);
        assert_eq!(trial.start().settings().volume, 35.0);
    }

    fn upload(name: &str) -> Shared {
        Shared { at: 1000, host: Host::Catbox, url: format!("https://files.catbox.moe/{name}"), name: name.into(), size: 5 }
    }

    #[test]
    fn everything_comes_back_as_it_was_saved() {
        let s = Settings {
            codec: CodecKey::Av1,
            quality: 42,
            hardware: false,
            container: Container::Mkv,
            export_folder: Some("C:\\Users\\Jörg\\Videos = Clips".into()),
            exact_cut: false,
            trash_original: true,
            convert_after_export: true,
            fit_mb: 50,
            fit_height: Some(1000),
            fit_fps: Some(45),
            fit_fast: true,
            separate_tracks: false,
            share_host: Host::Litterbox(Expiry::HalfDay),
            share_fit_first: false,
            catbox_userhash: "abc123".into(),
            loop_playback: true,
            volume: 35.0,
            hear_all: false,
            window: "2640 120 960 540 max".into(),
            last_folder: "D:\\Clips".into(),
            glass: false,
            transparency: 85.0,
            menu_size: 65.0,
            menu_icons: false,
            menu_follows: false,
            start_size: 80.0,
            large_latest: false,
            folder_size: 160.0,
            folder_color: Some([202, 160, 68]),
            ambient: false,
            movable_dialogs: true,
            recent: false,
            browsing: true,
            directory: Some("E:\\".into()),
            sort: Sort::Length,
            sort_back: true,
            show_hidden: true,
            spectrograph: false,
            upscale_filter: Scaler::Xbr,
            upscale_lines: 4320,
            upscale_codec: CodecKey::H265,
            upscale_gpu: false,
            gif_quality: GifQuality::High,
            gif_height: Some(360),
            gif_fps: Some(15),
            blur_preset: "Jörg = 60 FPS".into(),
            blur_tied: false,
            blur_card: Some(1),
            subtitles: Look { font: "Comic Sans MS".into(), size: 150.0, ..Look::default() },
            features: Features::parse("blur,trim"),
            unknown: vec!["later=1".into()],
        };
        assert!(Settings::parse(&s.to_text()) == s);
        assert!(Settings::parse(&Settings::default().to_text()) == Settings::default());
    }

    #[test]
    fn nonsense_is_left_at_its_default() {
        let odd = "codec=nope\nquality=250\nhardware=maybe\ncontainer=\n\nexport_folder=\"\"\nexact_cut\nfit_height=721\nfit_fps=999\nfit_fast=1\nseparate_tracks=both\n\
            share_host=litterbox:9y\nshare_fit_first=\nvolume=NaN\nhear_all=?\nglass= \ntransparency=NaN\nmenu_size=big\nmenu_follows=1\nmenu_icons=none\nstart_size=small\nlarge_latest=\nfolder_size=?\nfolder_color=grey\nambient=0\nmovable_dialogs=no\nrecent=ja\nbrowsing=1\ndirectory=\nsort=best\nsort_back=1\nshow_hidden=\nspectrograph=2\nloop=on\n\
            upscale_filter=best\nupscale_lines=1081\nupscale_codec=av1\nupscale_gpu=1\ngif_quality=best\ngif_height=481\ngif_fps=fast\nblur_tied=?\nblur_card=one\nsub_size=big\nsub_color=#12\n";
        assert!(Settings::parse(odd) == Settings::default());
        let s = Settings::parse("glass = False\nloop=TRUE\n");
        assert!(!s.glass && s.loop_playback);
        // 1.0.0 didn't write this one down
        assert!(s.separate_tracks && !Settings::parse("separate_tracks=false").separate_tracks);
    }

    #[test]
    fn a_silent_player_does_not_start_silent() {
        assert_eq!(Settings::parse("volume=0").volume, 5.0);
        assert_eq!(Settings::parse("volume=30").volume, 30.0);
        assert_eq!(Settings::parse("volume=130").volume, 100.0);
    }

    #[test]
    fn a_size_stays_within_reason() {
        for (written, read) in [("start_size=75", 75.0), ("start_size=10", 50.0), ("start_size=400", 150.0)] {
            assert_eq!(Settings::parse(written).start_size, read, "{written}");
        }
        assert_eq!([10.0, 120.0, 900.0].map(|size| Settings::parse(&format!("folder_size={size}")).folder_size), [50.0, 120.0, 200.0]);
        assert_eq!(["-5", "0", "72 %", "300"].map(|clear| Settings::parse(&format!("transparency={clear}")).transparency), [0.0, 0.0, 72.0, 100.0]);
        for (written, read) in [("menu_size=75", 75.0), ("menu_size=75 %", 75.0), ("menu_size=5", 50.0), ("menu_size=900", 200.0), ("menu_size=NaN", 100.0)] {
            assert_eq!(Settings::parse(written).menu_size, read, "{written}");
        }
    }

    #[test]
    fn the_old_free_limit_is_read_as_the_new_one() {
        for (saved, read) in [("10", 20), ("20", 20), ("50", 50), ("100", 100), ("25", 20)] {
            assert_eq!(Settings::parse(&format!("fit_mb={saved}")).fit_mb, read);
        }
    }

    /// The original's file, line by line as it writes it, after somebody has been at it.
    const THEIRS: &str = "codec=h264\r\nquality=70\r\nhardware=true\r\nreplace_original=true\r\ncontainer=mkv\r\nexport_folder=\"D:\\Clips für Jörg\"\r\n\
        trash_original=true\r\ndelete_if_trash_fails=false\r\nconvert_after_export=true\r\nfit_mb=10\r\nshare_host=litterbox:72h\r\nshare_fit_first=false\r\n\
        fit_height=1000\r\nfit_fps=\r\nfit_fast=maybe\r\ncatbox_userhash=0123abc\r\nloop=True\r\nexact_cut=\r\nglass=false\r\nmovable_dialogs=true\r\n\
        # mine\r\nsubtitle_size = 40\r\n";

    #[test]
    fn the_first_run_starts_from_the_original_and_leaves_it_alone() {
        let marked = |mark: &[u8], text: Vec<u8>| [mark, &text].concat();
        let utf16 = |unit: fn(u16) -> [u8; 2]| THEIRS.encode_utf16().flat_map(unit).collect();
        let saved = [
            THEIRS.as_bytes().to_vec(),
            marked(b"\xEF\xBB\xBF", THEIRS.into()),
            marked(b"\xFF\xFE", utf16(u16::to_le_bytes)),
            marked(b"\xFE\xFF", utf16(u16::to_be_bytes)),
            THEIRS.chars().map(|c| c as u8).collect(),
        ];
        for (i, bytes) in saved.into_iter().enumerate() {
            let trial = Trial::new();
            fs::write(trial.original(SETTINGS), &bytes).unwrap();
            let mut s = trial.start().settings();
            let expected = Settings {
                codec: CodecKey::H264,
                quality: 70,
                container: Container::Mkv,
                export_folder: Some("D:\\Clips für Jörg".into()),
                share_host: Host::Litterbox(Expiry::ThreeDays),
                share_fit_first: false,
                trash_original: true,
                convert_after_export: true,
                fit_height: Some(1000),
                catbox_userhash: "0123abc".into(),
                loop_playback: true,
                glass: false,
                unknown: vec!["# mine".into(), "subtitle_size = 40".into()],
                ..Settings::default()
            };
            assert!(s == expected, "{i}: {}", s.to_text());

            s.quality = 80;
            trial.start().save_settings(&s).unwrap();
            assert_eq!(fs::read(trial.original(SETTINGS)).unwrap(), bytes);
            fs::write(trial.original(SETTINGS), "quality=1\n").unwrap();
            assert!(trial.start().settings() == s, "its own file counts from now on");
        }
    }

    #[test]
    fn a_newer_versions_lines_survive() {
        let trial = Trial::new();
        fs::write(trial.own(SETTINGS), "speed=2\nquality=70\n# mine\n").unwrap();
        let mut files = trial.start();
        let s = files.settings();
        files.save_settings(&s).unwrap();
        let text = fs::read_to_string(trial.own(SETTINGS)).unwrap();
        assert!(text.contains("quality=70\n") && text.ends_with("speed=2\n# mine\n"));
    }

    #[test]
    fn uploads_come_along_until_there_is_a_list_of_its_own() {
        let trial = Trial::new();
        let theirs = "\u{feff}".to_owned() + &upload::history_text(&[upload("a.mp4"), upload("b.mp4")]);
        fs::write(trial.original(UPLOADS), &theirs).unwrap();
        let mut files = trial.start();
        assert_eq!(files.uploads(), [upload("a.mp4"), upload("b.mp4")]);
        files.save_uploads(&[]).unwrap();
        assert!(trial.start().uploads().is_empty(), "forgotten ones must not come back from the original");
        assert_eq!(fs::read_to_string(trial.original(UPLOADS)).unwrap(), theirs);
    }

    #[test]
    fn only_links_taken_off_the_list_go_from_the_file() {
        let trial = Trial::new();
        let lines = |uploads: &[&str]| uploads.iter().map(|name| line(&upload(name))).collect::<String>();
        fs::write(trial.own(UPLOADS), lines(&["a.mp4", "b.mp4"]) + "of a later version\n").unwrap();
        let (mut one, mut other) = (trial.start(), trial.start());
        assert_eq!((one.uploads().len(), other.uploads().len()), (2, 2));

        one.save_uploads(&["b.mp4", "c.mp4"].map(upload)).unwrap();
        other.save_uploads(&["a.mp4", "b.mp4", "d.mp4"].map(upload)).unwrap();
        let expected = lines(&["b.mp4"]) + "of a later version\n" + &lines(&["c.mp4", "a.mp4", "d.mp4"]);
        assert_eq!(fs::read_to_string(trial.own(UPLOADS)).unwrap(), expected);
    }

    #[test]
    fn what_could_not_be_read_is_not_written_over() {
        let trial = Trial::new();
        fs::write(trial.own(SETTINGS), "catbox_userhash=abc\n").unwrap();
        fs::write(trial.own(UPLOADS), line(&upload("a.mp4"))).unwrap();
        let mut files = trial.start();
        let held = [SETTINGS, UPLOADS].map(|file| hold(&trial.own(file), 0));
        let s = files.settings();
        assert!(s == Settings::default() && files.uploads().is_empty());
        assert!(files.save_uploads(&[upload("b.mp4")]).is_err());
        drop(held);

        assert!(files.save_settings(&s).is_err());
        assert_eq!(trial.start().settings().catbox_userhash, "abc");
        files.save_uploads(&[upload("b.mp4")]).unwrap();
        assert_eq!(trial.start().uploads(), [upload("a.mp4"), upload("b.mp4")]);
    }

    #[test]
    fn a_save_that_fails_leaves_the_old_file_whole() {
        let trial = Trial::new();
        let first = Settings { quality: 70, ..Settings::default() };
        trial.start().save_settings(&first).unwrap();
        let held = hold(&trial.own(SETTINGS), 1);
        assert!(trial.start().save_settings(&Settings { quality: 10, ..first.clone() }).is_err());
        drop(held);
        assert!(trial.start().settings() == first);
        assert_eq!(fs::read_dir(trial.own("")).unwrap().count(), 1, "nothing left lying about");
    }

    #[test]
    fn a_file_held_for_a_moment_is_waited_for() {
        let trial = Trial::new();
        let (old, new) = (trial.own("old"), trial.own("new"));
        fs::write(&old, "1").unwrap();
        fs::write(&new, "2").unwrap();
        let (mut held, mut waits) = (Some(hold(&old, 1)), 0);
        let let_go = || {
            waits += 1;
            held.take_if(|_| waits == 3);
        };
        patiently(|| fs::rename(&new, &old), let_go).unwrap();
        assert_eq!((waits, fs::read_to_string(&old).unwrap().as_str()), (3, "2"));
    }
}
