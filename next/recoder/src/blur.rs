//! Motion blur with Blur (https://github.com/f0e/blur), which has to be installed: its script renders the picture through
//! VapourSynth, and ffmpeg encodes what comes out. This is its front end: the settings, their text form, and the calls.

use std::fs;
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use crate::convert::on_scale_of;
use crate::errors::{cause, explain_io, shorten};
use crate::ffmpeg::{command, worker, Tools, PATIENCE};
use crate::frame::{shrunk, Picture};
use crate::frames::frames_around;
use crate::job::{run_job, run_picturing, spawn, Canceller, CANCELLED, QUIET, REPORT, REPORT_ASIDE};
use crate::names::{extended, sweep, unique_path, Kind, Work};
use crate::probe::{accept, probe, Audio, MediaInfo, Video};
use crate::sound::{changed, names};

/// Everything Blur can be told, under its own names. The defaults are its own as well.
#[derive(Clone, Debug, PartialEq)]
pub struct BlurConfig {
    pub blur: bool,
    /// 0 blends nothing, 1 every frame between two that are kept, and more than that leaves ghosts
    pub amount: f64,
    pub output_fps: u32,
    /// one of `WEIGHTINGS`, or numbers with commas between them
    pub weighting: String,
    pub gamma: f64,

    pub interpolate: bool,
    /// "1200", or "5x" for so many times what the clip has
    pub interpolated_fps: String,
    /// "svp" or "rife"
    pub method: String,
    pub pre_interpolate: bool,
    pub pre_interpolated_fps: String,

    pub deduplicate: bool,
    /// "svp", "rife" or "old"
    pub deduplicate_method: String,

    pub encode_preset: String,
    pub quality: u32,
    pub preview: bool,
    pub detailed_names: bool,
    pub copy_dates: bool,

    pub gpu_decoding: bool,
    pub gpu_interpolation: bool,
    pub gpu_encoding: bool,

    pub timescale: bool,
    pub input_timescale: f64,
    pub output_timescale: f64,
    pub pitch: bool,

    pub filters: bool,
    pub brightness: f64,
    pub saturation: f64,
    pub contrast: f64,

    pub advanced: bool,
    /// -1: no limit
    pub deduplicate_range: i32,
    pub deduplicate_threshold: String,
    pub container: String,
    /// takes the place of everything about encoding, sound included
    pub custom_ffmpeg: String,
    pub debug: bool,
    pub gaussian_deviation: f64,
    pub gaussian_mean: f64,
    pub gaussian_bound: String,
    pub svp_preset: String,
    pub svp_algorithm: String,
    pub block_size: String,
    pub mask_area: u32,
    pub rife_model: String,
    pub manual_svp: bool,
    pub super_string: String,
    pub vectors_string: String,
    pub smooth_string: String,
}

pub const WEIGHTINGS: [&str; 8] = ["equal", "gaussian_sym", "vegas", "pyramid", "gaussian", "ascending", "descending", "gaussian_reverse"];
pub const SVP_PRESETS: [&str; 6] = ["weak", "film", "smooth", "animation", "default", "test"];
pub const SVP_ALGORITHMS: [&str; 6] = ["1", "2", "11", "13", "21", "23"];
pub const BLOCK_SIZES: [&str; 4] = ["4", "8", "16", "32"];
const DEFAULT_MODEL: &str = "rife-v4.26_ensembleFalse";

impl Default for BlurConfig {
    fn default() -> BlurConfig {
        BlurConfig {
            blur: true,
            amount: 1.0,
            output_fps: 60,
            weighting: "equal".into(),
            gamma: 1.0,
            interpolate: true,
            interpolated_fps: "1200".into(),
            method: "svp".into(),
            pre_interpolate: false,
            pre_interpolated_fps: "360".into(),
            deduplicate: true,
            deduplicate_method: "svp".into(),
            encode_preset: "h264".into(),
            quality: 16,
            preview: true,
            detailed_names: false,
            copy_dates: false,
            gpu_decoding: true,
            gpu_interpolation: true,
            gpu_encoding: false,
            timescale: false,
            input_timescale: 1.0,
            output_timescale: 1.0,
            pitch: false,
            filters: false,
            brightness: 1.0,
            saturation: 1.0,
            contrast: 1.0,
            advanced: false,
            deduplicate_range: 2,
            deduplicate_threshold: "0.001".into(),
            container: "mp4".into(),
            custom_ffmpeg: String::new(),
            debug: false,
            gaussian_deviation: 1.0,
            gaussian_mean: 2.0,
            gaussian_bound: "[0,2]".into(),
            svp_preset: "weak".into(),
            svp_algorithm: "13".into(),
            block_size: "8".into(),
            mask_area: 0,
            rife_model: DEFAULT_MODEL.into(),
            manual_svp: false,
            super_string: String::new(),
            vectors_string: String::new(),
            smooth_string: String::new(),
        }
    }
}

/// One setting, as it is found by its name in a text.
enum Value<'a> {
    Flag(&'a mut bool),
    Real(&'a mut f64),
    Whole(&'a mut u32),
    Signed(&'a mut i32),
    Text(&'a mut String),
}

impl Value<'_> {
    /// What can't be read leaves it as it was.
    fn read(self, text: &str) {
        fn into<T: std::str::FromStr>(place: &mut T, text: &str) {
            if let Ok(value) = text.parse() {
                *place = value;
            }
        }
        match self {
            Value::Flag(place) => match text {
                "true" | "1" => *place = true,
                "false" | "0" => *place = false,
                _ => {}
            },
            Value::Real(place) => {
                if let Some(value) = text.parse().ok().filter(|v: &f64| v.is_finite()) {
                    *place = value;
                }
            }
            Value::Whole(place) => into(place, text),
            Value::Signed(place) => into(place, text),
            Value::Text(place) => *place = text.to_owned(),
        }
    }

    fn write(&self) -> String {
        match self {
            Value::Flag(value) => value.to_string(),
            Value::Real(value) => value.to_string(),
            Value::Whole(value) => value.to_string(),
            Value::Signed(value) => value.to_string(),
            Value::Text(value) => (**value).clone(),
        }
    }
}

/// In the order of Blur's own files: what a section is called, whether there is anything in it to tell, and its settings.
type Section<'a> = (&'static str, bool, Vec<(&'static str, Value<'a>)>);

const CUSTOM_FFMPEG: &str = "custom ffmpeg filters";

impl BlurConfig {
    fn sections(&mut self) -> Vec<Section<'_>> {
        use Value::{Flag, Real, Signed, Text, Whole};
        let c = self;
        let gpu = c.gpu_decoding || c.gpu_interpolation || c.gpu_encoding;
        let (advanced, manual) = (c.advanced, c.advanced && c.manual_svp);
        vec![
            ("blur", c.blur, vec![
                ("blur", Flag(&mut c.blur)),
                ("blur amount", Real(&mut c.amount)),
                ("blur output fps", Whole(&mut c.output_fps)),
                ("blur weighting", Text(&mut c.weighting)),
                ("blur gamma", Real(&mut c.gamma)),
            ]),
            ("interpolation", c.interpolate, vec![
                ("interpolate", Flag(&mut c.interpolate)),
                ("interpolated fps", Text(&mut c.interpolated_fps)),
                ("interpolation method", Text(&mut c.method)),
            ]),
            ("pre-interpolation", c.pre_interpolate, vec![
                ("pre-interpolate", Flag(&mut c.pre_interpolate)),
                ("pre-interpolated fps", Text(&mut c.pre_interpolated_fps)),
            ]),
            ("deduplication", c.deduplicate, vec![
                ("deduplicate", Flag(&mut c.deduplicate)),
                ("deduplicate method", Text(&mut c.deduplicate_method)),
            ]),
            ("rendering", true, vec![
                ("encode preset", Text(&mut c.encode_preset)),
                ("quality", Whole(&mut c.quality)),
                ("preview", Flag(&mut c.preview)),
                ("detailed filenames", Flag(&mut c.detailed_names)),
                ("copy dates", Flag(&mut c.copy_dates)),
            ]),
            ("gpu acceleration", gpu, vec![
                ("gpu decoding", Flag(&mut c.gpu_decoding)),
                ("gpu interpolation", Flag(&mut c.gpu_interpolation)),
                ("gpu encoding", Flag(&mut c.gpu_encoding)),
            ]),
            ("timescale", c.timescale, vec![
                ("timescale", Flag(&mut c.timescale)),
                ("input timescale", Real(&mut c.input_timescale)),
                ("output timescale", Real(&mut c.output_timescale)),
                ("adjust timescaled audio pitch", Flag(&mut c.pitch)),
            ]),
            ("filters", c.filters, vec![
                ("filters", Flag(&mut c.filters)),
                ("brightness", Real(&mut c.brightness)),
                ("saturation", Real(&mut c.saturation)),
                ("contrast", Real(&mut c.contrast)),
            ]),
            ("advanced", advanced, vec![("advanced", Flag(&mut c.advanced))]),
            ("advanced deduplication", advanced, vec![
                ("deduplicate range", Signed(&mut c.deduplicate_range)),
                ("deduplicate threshold", Text(&mut c.deduplicate_threshold)),
            ]),
            ("advanced rendering", advanced, vec![
                ("video container", Text(&mut c.container)),
                (CUSTOM_FFMPEG, Text(&mut c.custom_ffmpeg)),
                ("debug", Flag(&mut c.debug)),
            ]),
            ("advanced blur", advanced, vec![
                ("blur weighting gaussian std dev", Real(&mut c.gaussian_deviation)),
                ("blur weighting gaussian mean", Real(&mut c.gaussian_mean)),
                ("blur weighting gaussian bound", Text(&mut c.gaussian_bound)),
            ]),
            ("advanced interpolation", advanced, vec![
                ("svp interpolation preset", Text(&mut c.svp_preset)),
                ("svp interpolation algorithm", Text(&mut c.svp_algorithm)),
                ("interpolation block size", Text(&mut c.block_size)),
                ("interpolation mask area", Whole(&mut c.mask_area)),
                ("rife model", Text(&mut c.rife_model)),
            ]),
            ("manual svp override", manual, vec![
                ("manual svp", Flag(&mut c.manual_svp)),
                ("super string", Text(&mut c.super_string)),
                ("vectors string", Text(&mut c.vectors_string)),
                ("smooth string", Text(&mut c.smooth_string)),
            ]),
        ]
    }

    /// Reads a config as Blur writes it, or pieces of one: what isn't there is at its default. None when there is nothing
    /// of Blur's in it.
    pub fn parse(text: &str) -> Option<BlurConfig> {
        let mut config = BlurConfig::default();
        let mut found = 0;
        let lines: Vec<(&str, String)> = text
            .lines()
            .filter_map(|line| line.split_once(':'))
            .map(|(key, value)| (key.trim(), value.trim()))
            .map(|(key, value)| (key, if key == CUSTOM_FFMPEG { value.to_owned() } else { value.replace(' ', "") }))
            .collect();
        for (_, _, settings) in config.sections() {
            for (name, place) in settings {
                if let Some((_, value)) = lines.iter().rfind(|(key, _)| *key == name) {
                    place.read(value);
                    found += 1;
                }
            }
        }
        if !config.advanced {
            // Blur leaves them unread as well: what it doesn't show mustn't count
            config.reset_advanced();
        }
        config.settle();
        // a text about something else may have a line with "quality: 5"
        (found >= 3).then_some(config)
    }

    /// Its text, as Blur reads it. `whole`: also what is switched off. Without that there is still a line for every
    /// switch that is off and wouldn't be if nothing was said: Blur's own export leaves those out, and what it had
    /// switched off is on again where that is pasted.
    pub fn text(&self, whole: bool) -> String {
        let (mut config, mut usual) = (self.clone(), BlurConfig::default());
        let mut text = "[blur v2.45]\n".to_owned();
        for ((section, told, mut settings), (_, _, usual)) in config.sections().into_iter().zip(usual.sections()) {
            if !(told || whole) {
                let mut usual = usual.into_iter().map(|(_, value)| value.write());
                settings.retain(|(_, value)| usual.next().is_some_and(|usual| usual == "true" && value.write() == "false"));
            }
            if settings.is_empty() {
                continue;
            }
            text += &format!("\n- {section}\n");
            for (name, value) in settings {
                text += &format!("{name}: {}\n", value.write());
            }
        }
        text
    }

    pub fn reset_advanced(&mut self) {
        let d = BlurConfig::default();
        *self = BlurConfig {
            deduplicate_range: d.deduplicate_range,
            deduplicate_threshold: d.deduplicate_threshold,
            container: d.container,
            custom_ffmpeg: d.custom_ffmpeg,
            debug: d.debug,
            gaussian_deviation: d.gaussian_deviation,
            gaussian_mean: d.gaussian_mean,
            gaussian_bound: d.gaussian_bound,
            svp_preset: d.svp_preset,
            svp_algorithm: d.svp_algorithm,
            block_size: d.block_size,
            mask_area: d.mask_area,
            rife_model: d.rife_model,
            manual_svp: d.manual_svp,
            super_string: d.super_string,
            vectors_string: d.vectors_string,
            smooth_string: d.smooth_string,
            ..std::mem::take(self)
        };
    }

    /// What there is no such choice for goes back to its default, and numbers into the range they can have.
    fn settle(&mut self) {
        let d = BlurConfig::default();
        let known = |value: &mut String, choices: &[&str], default: &str| {
            if !choices.contains(&value.as_str()) {
                default.clone_into(value);
            }
        };
        known(&mut self.svp_preset, &SVP_PRESETS, &d.svp_preset);
        known(&mut self.svp_algorithm, &SVP_ALGORITHMS, &d.svp_algorithm);
        known(&mut self.block_size, &BLOCK_SIZES, &d.block_size);
        known(&mut self.method, &["svp", "rife"], &d.method);
        known(&mut self.deduplicate_method, &["svp", "rife", "old"], &d.deduplicate_method);
        self.output_fps = self.output_fps.clamp(1, 480);
        self.amount = self.amount.clamp(0.0, 10.0);
        self.gamma = self.gamma.clamp(1.0, 10.0);
        self.quality = self.quality.min(63);
        for scale in [&mut self.input_timescale, &mut self.output_timescale] {
            *scale = scale.clamp(0.01, 100.0);
        }
    }

    /// Why it can't be rendered with these, in a few words.
    pub fn problem(&self) -> Option<&'static str> {
        let fps = |text: &str| match text.strip_suffix('x') {
            Some(times) => times.parse::<f64>().is_ok_and(|n| n.is_finite() && n > 0.0),
            None => text.parse::<u32>().is_ok_and(|n| n > 0),
        };
        if self.blur && !WEIGHTINGS.contains(&self.weighting.as_str()) && listed(&self.weighting).is_none() {
            return Some("Weighting Isn't A List Of Numbers");
        }
        if self.interpolate && !fps(&self.interpolated_fps) || self.pre_interpolates() && !fps(&self.pre_interpolated_fps) {
            return Some("Interpolated FPS Isn't A Number");
        }
        if self.advanced {
            if self.deduplicate && self.deduplicate_threshold.parse::<f64>().is_err() {
                return Some("Threshold Isn't A Number");
            }
            if bound(&self.gaussian_bound).is_none_or(|[from, to]| from == to) {
                return Some("Gaussian Bound Must Be Like [0,2]");
            }
            if self.container.is_empty() || !self.container.chars().all(|c| c.is_ascii_alphanumeric()) {
                return Some("Unknown Container");
            }
            if self.timescale && (self.custom_ffmpeg.contains("-c:a copy") || self.custom_ffmpeg.contains("-codec:a copy")) {
                return Some("Timescale Needs The Audio Re-encoded");
            }
        }
        None
    }

    /// RIFE needs no help from itself.
    pub fn pre_interpolates(&self) -> bool {
        self.interpolate && self.pre_interpolate && self.method != "rife"
    }

    pub fn uses_rife(&self) -> bool {
        self.interpolate && (self.method == "rife" || self.pre_interpolate) || self.deduplicate && self.deduplicate_method == "rife"
    }

    /// What the clip's own frame rate is raised to before the blur.
    pub fn interpolates_to(&self, fps: f64) -> f64 {
        let fps = if self.timescale { fps / self.input_timescale } else { fps };
        if !self.interpolate {
            return fps;
        }
        let to = match self.interpolated_fps.strip_suffix('x') {
            Some(times) => times.parse().map_or(fps, |times: f64| fps * times),
            None => self.interpolated_fps.parse().unwrap_or(fps),
        };
        to.max(fps)
    }

    /// The frame rate that comes out of it.
    pub fn renders_at(&self, fps: f64) -> f64 {
        if self.blur { f64::from(self.output_fps) } else { self.interpolates_to(fps) * if self.timescale { self.output_timescale } else { 1.0 } }
    }

    /// The same, but for what doesn't show: two that are equal in this give the same picture.
    pub fn for_look(&self) -> BlurConfig {
        let d = BlurConfig::default();
        BlurConfig {
            encode_preset: d.encode_preset,
            quality: d.quality,
            preview: d.preview,
            detailed_names: d.detailed_names,
            copy_dates: d.copy_dates,
            gpu_encoding: d.gpu_encoding,
            pitch: d.pitch,
            container: d.container,
            custom_ffmpeg: d.custom_ffmpeg,
            ..self.clone()
        }
    }

    /// How long something of this length will be.
    pub fn length(&self, seconds: f64) -> f64 {
        if self.timescale { seconds * self.input_timescale / self.output_timescale } else { seconds }
    }

    /// How much each of the blended frames counts, for a clip with this frame rate. They add up to 1.
    pub fn weights(&self, fps: f64) -> Vec<f64> {
        let before = self.interpolates_to(fps) * if self.timescale { self.output_timescale } else { 1.0 };
        let gap = (before / f64::from(self.output_fps.max(1))).floor();
        let count = (gap * self.amount) as usize;
        if !self.blur || count == 0 {
            return Vec::new();
        }
        weigh(self, (count | 1).min(4001))
    }

    /// "clip - blur", or with what it was made with.
    fn name(&self, stem: &str) -> String {
        if !self.detailed_names {
            return extended(stem, " - blur");
        }
        let blurred = self.blur.then(|| format!("{}fps", self.output_fps));
        let with = [self.interpolate.then(|| self.interpolated_fps.clone()), self.blur.then(|| self.amount.to_string())];
        let with = with.into_iter().flatten().collect::<Vec<_>>().join(", ");
        let all = [Some("blur ~".to_owned()), blurred, (!with.is_empty()).then(|| format!("({with})"))].into_iter().flatten().collect::<Vec<_>>().join(" ");
        extended(stem, &format!(" - {all}"))
    }

    /// Its settings as the script takes them.
    fn json(&self, engine: &BlurEngine, card: &str) -> String {
        let c = self;
        let model = engine.models_folder().join(&c.rife_model);
        let model = if model.exists() { model } else { engine.models_folder().join(DEFAULT_MODEL) };
        let text = |value: &str| quoted(value);
        let entries = [
            ("blur", c.blur.to_string()),
            ("blur_amount", c.amount.to_string()),
            ("blur_output_fps", c.output_fps.to_string()),
            ("blur_weighting", text(&c.weighting)),
            ("blur_gamma", c.gamma.to_string()),
            ("interpolate", c.interpolate.to_string()),
            ("interpolated_fps", text(&c.interpolated_fps)),
            ("interpolation_method", text(&c.method)),
            ("pre_interpolate", c.pre_interpolate.to_string()),
            ("pre_interpolated_fps", text(&c.pre_interpolated_fps)),
            ("deduplicate", c.deduplicate.to_string()),
            ("deduplicate_method", text(&c.deduplicate_method)),
            ("timescale", c.timescale.to_string()),
            ("input_timescale", c.input_timescale.to_string()),
            ("output_timescale", c.output_timescale.to_string()),
            ("output_timescale_audio_pitch", c.pitch.to_string()),
            ("filters", c.filters.to_string()),
            ("brightness", c.brightness.to_string()),
            ("saturation", c.saturation.to_string()),
            ("contrast", c.contrast.to_string()),
            ("encode preset", text(&c.encode_preset)),
            ("quality", c.quality.to_string()),
            ("preview", c.preview.to_string()),
            ("detailed_filenames", c.detailed_names.to_string()),
            ("gpu_decoding", c.gpu_decoding.to_string()),
            ("gpu_interpolation", c.gpu_interpolation.to_string()),
            ("gpu_encoding", c.gpu_encoding.to_string()),
            ("deduplicate_range", c.deduplicate_range.to_string()),
            ("deduplicate_threshold", text(&c.deduplicate_threshold)),
            ("debug", c.debug.to_string()),
            ("blur_weighting_gaussian_std_dev", c.gaussian_deviation.to_string()),
            ("blur_weighting_gaussian_mean", c.gaussian_mean.to_string()),
            ("blur_weighting_gaussian_bound", text(&c.gaussian_bound)),
            ("svp_interpolation_preset", text(&c.svp_preset)),
            ("svp_interpolation_algorithm", text(&c.svp_algorithm)),
            ("interpolation_blocksize", text(&c.block_size)),
            ("interpolation_mask_area", c.mask_area.to_string()),
            ("rife_model", text(&model.to_string_lossy())),
            ("manual_svp", c.manual_svp.to_string()),
            ("super_string", text(&c.super_string)),
            ("vectors_string", text(&c.vectors_string)),
            ("smooth_string", text(&c.smooth_string)),
            ("gpu_type", text(card)),
            ("rife_gpu_index", engine.rife_card.max(0).to_string()),
        ];
        format!("{{{}}}", entries.map(|(key, value)| format!("{}:{value}", quoted(key))).join(","))
    }
}

/// As JSON has it.
fn quoted(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '"' | '\\' => out.extend(['\\', c]),
            c if c.is_control() => out += &format!("\\u{:04x}", c as u32),
            c => out.push(c),
        }
    }
    out + "\""
}

/// Weights typed by hand: "1, 2, 1". Blur also takes them in brackets.
fn listed(text: &str) -> Option<Vec<f64>> {
    let inside = text.trim().trim_start_matches('[').trim_end_matches(']');
    let all: Option<Vec<f64>> = inside.split(',').map(|n| n.trim().parse().ok().filter(|n: &f64| n.is_finite())).collect();
    all.filter(|all| !all.is_empty())
}

/// "[0,2]"
fn bound(text: &str) -> Option<[f64; 2]> {
    let inside = text.trim().strip_prefix('[')?.strip_suffix(']')?;
    listed(inside)?.try_into().ok()
}

fn weigh(config: &BlurConfig, count: usize) -> Vec<f64> {
    let spread = |from: f64, to: f64| (0..count).map(move |i| if count == 1 { from } else { from + (to - from) * i as f64 / (count - 1) as f64 });
    let bell = |mean: f64, from: f64, to: f64| -> Vec<f64> {
        let wide = 2.0 * config.gaussian_deviation.powi(2);
        spread(from, to).map(|x| (-(x - mean).powi(2) / wide.max(1e-9)).exp()).collect()
    };
    let [from, to] = bound(&config.gaussian_bound).unwrap_or([0.0, 2.0]);
    let mut weights: Vec<f64> = match config.weighting.as_str() {
        "ascending" => (1..=count).map(|n| n as f64).collect(),
        "descending" => (1..=count).rev().map(|n| n as f64).collect(),
        "pyramid" => {
            let half = (count - 1) as f64 / 2.0;
            (0..count).map(|i| half - (i as f64 - half).abs() + 1.0).collect()
        }
        "gaussian" => bell(config.gaussian_mean, from, to),
        "gaussian_reverse" => bell(config.gaussian_mean, from, to).into_iter().rev().collect(),
        "gaussian_sym" => {
            let far = from.abs().max(to.abs());
            bell(0.0, -far, far)
        }
        // Vegas counts the first and the last half, but only of an even number, which this never is
        "equal" | "vegas" => vec![1.0; count],
        own => {
            let own = listed(own).unwrap_or_else(|| vec![1.0]);
            spread(0.0, own.len() as f64 - 0.1).map(|i| own[i as usize]).collect()
        }
    };
    let least = weights.iter().copied().fold(0.0, f64::min);
    if least < 0.0 {
        weights.iter_mut().for_each(|w| *w += 1.0 - least);
    }
    let all: f64 = weights.iter().sum();
    weights.iter_mut().for_each(|w| *w /= if all > 0.0 { all } else { 1.0 });
    weights
}

/// Blur as it is installed here.
#[derive(Clone, Debug, PartialEq)]
pub struct BlurEngine {
    folder: PathBuf,
    /// which graphics card RIFE runs on, as chosen in Blur itself
    rife_card: i32,
    /// encoder presets somebody has added in Blur: for which cards, the name and ffmpeg's arguments
    presets: Vec<[String; 3]>,
    /// Linux: where VapourSynth's own libraries are, if that had to be said in Blur
    libraries: String,
}

/// Blur's own: name, and what encodes it on the processor, with NVIDIA, AMD, Intel and Apple.
const PRESETS: [(&str, [&str; 5]); 4] = [
    ("h264", ["libx264", "h264_nvenc", "h264_amf", "h264_qsv", "h264_videotoolbox"]),
    ("h265", ["libx265", "hevc_nvenc", "hevc_amf", "hevc_qsv", "hevc_videotoolbox"]),
    ("av1", ["libaom-av1", "av1_nvenc", "av1_amf", "av1_qsv", ""]),
    ("vp9", ["libvpx-vp9", "", "", "", ""]),
];
const CARDS: [&str; 5] = ["cpu", "nvidia", "amd", "intel", "mac"];
const MAC: usize = 4;

impl BlurEngine {
    /// Where its installer puts it, next to the player, or wherever PATH leads to.
    pub fn find() -> Option<BlurEngine> {
        let var = |name: &str| std::env::var_os(name).map(PathBuf::from);
        let own = std::env::current_exe().ok().and_then(|exe| Some(exe.parent()?.to_path_buf()));
        let home = |rest: &str| var("HOME").map(|home| home.join(rest));
        let usual = if cfg!(windows) {
            vec![var("ProgramFiles(x86)"), var("ProgramFiles"), var("LOCALAPPDATA").map(|dir| dir.join("Programs")), var("LOCALAPPDATA")]
        } else if cfg!(target_os = "macos") {
            Vec::new()
        } else {
            vec![var("XDG_DATA_HOME"), home(".local/share"), home(".local/lib"), Some("/opt".into()), Some("/usr/share".into()), Some("/usr/lib".into())]
        };
        let installed = [own].into_iter().chain(usual).flatten().map(|dir| dir.join("blur"));
        // a Mac has it all in one bundle
        let bundles = if cfg!(target_os = "macos") { vec![Some("/Applications".into()), home("Applications")] } else { Vec::new() };
        let bundles = bundles.into_iter().flatten().map(|dir: PathBuf| dir.join("Blur.app/Contents/Resources"));
        let path = std::env::var_os("PATH").unwrap_or_default();
        // on Linux what is there may be a link to the program, and its own folder elsewhere
        let linked = std::env::split_paths(&path).filter_map(|dir| dir.join("blur").canonicalize().ok()?.parent().map(Path::to_path_buf));
        let folder = installed.chain(bundles).chain(std::env::split_paths(&path)).chain(linked).find(|dir| BlurEngine::is_in(dir))?;
        let settings = settings_folder().unwrap_or_default();
        let read = |name: &str| fs::read_to_string(settings.join(name)).unwrap_or_default();
        Some(BlurEngine::new(folder, &read("blur.cfg"), &read("presets.cfg")))
    }

    fn is_in(folder: &Path) -> bool {
        lib(folder, "blur.py").is_file() && vspipe(folder).is_some()
    }

    /// What runs Blur's scripts. On Linux it doesn't bring its own.
    fn runner(&self, start: fn(&Path) -> Command) -> Command {
        let mut run = start(&vspipe(&self.folder).unwrap_or_else(|| "vspipe".into()));
        if !self.libraries.is_empty() {
            run.env("LD_LIBRARY_PATH", &self.libraries).env("PYTHONPATH", format!("{}/python3.12/site-packages", self.libraries));
        }
        if self.is_bundle() {
            let own = |rest: &str| self.folder.join(rest);
            run.env("PYTHONHOME", own("python")).env("PYTHONPATH", own("python/lib/python3.12/site-packages"));
            run.env("VK_ICD_FILENAMES", own("vulkan/icd.d/MoltenVK_icd.json"));
        }
        run
    }

    /// On a Mac it has Python and VapourSynth inside, and they have to be told where they are.
    fn is_bundle(&self) -> bool {
        cfg!(target_os = "macos") && self.folder.join(BUNDLED_VSPIPE).is_file()
    }

    /// How its scripts find the plugins that read the clip.
    fn plugins(&self) -> &'static str {
        if cfg!(windows) {
            "enable_lsmash=true"
        } else if cfg!(target_os = "macos") {
            if self.is_bundle() { "macos_bundled=true" } else { "macos_bundled=false" }
        } else if self.folder.join("vapoursynth-plugins").is_dir() {
            "linux_bundled=true"
        } else {
            "linux_bundled=false"
        }
    }

    fn new(folder: PathBuf, app: &str, presets: &str) -> BlurEngine {
        let said = |key: &str| app.lines().filter_map(|line| line.split_once(':')).find(|(name, _)| name.trim() == key).map(|(_, value)| value.trim());
        let libraries = said("vapoursynth lib path").filter(|_| !cfg!(windows)).unwrap_or_default().to_owned();
        let mut group = String::new();
        let mut added = Vec::new();
        for line in presets.lines().map(str::trim) {
            if let Some(name) = line.strip_prefix('-') {
                name.trim().clone_into(&mut group);
            } else if let Some((name, arguments)) = line.split_once(':').filter(|_| !group.is_empty() && !line.starts_with(['*', '[', '#'])) {
                added.push([group.clone(), name.trim().to_owned(), arguments.trim().to_owned()]);
            }
        }
        BlurEngine { folder, rife_card: said("rife gpu number").and_then(|n| n.parse().ok()).unwrap_or(0), presets: added, libraries }
    }

    /// The settings that Blur itself was last used with.
    pub fn own_config() -> Option<BlurConfig> {
        let mut config = BlurConfig::parse(&fs::read_to_string(settings_folder()?.join(".blur-config.cfg")).ok()?)?;
        if cfg!(target_os = "macos") && config.gpu_encoding {
            // there it is the encoder's own number, of which more is better
            config.quality = (110 - config.quality.min(100)) * 4 / 9;
        }
        Some(config)
    }

    fn models_folder(&self) -> PathBuf {
        if cfg!(target_os = "macos") { self.folder.join("models") } else { lib(&self.folder, "models") }
    }

    /// What RIFE can work with, by name.
    pub fn models(&self) -> Vec<String> {
        let read = fs::read_dir(self.models_folder()).into_iter().flatten().flatten();
        let mut models: Vec<String> = read.filter(|e| e.path().is_dir()).map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        models.sort();
        models
    }

    /// The encoder presets there are, by name.
    pub fn encode_presets(&self, gpu: bool, usable: &[String]) -> Vec<String> {
        let card = card(gpu, usable);
        let own = PRESETS.iter().filter(|(_, encoders)| !encoders[card].is_empty()).map(|(name, _)| name.to_string());
        own.chain(self.presets.iter().filter(|p| p[0] == CARDS[card]).map(|p| p[1].clone())).collect()
    }

    /// ffmpeg's arguments for the picture. A preset that only the processor has runs there.
    fn encoding(&self, config: &BlurConfig, gpu: bool, usable: &[String]) -> Vec<String> {
        for card in [card(gpu, usable), 0] {
            let quality = if card == MAC { on_scale_of("h264_videotoolbox", config.quality as i32).to_string() } else { config.quality.to_string() };
            if let Some([_, _, arguments]) = self.presets.iter().find(|p| p[0] == CARDS[card] && p[1] == config.encode_preset) {
                return arguments_of(&arguments.replace("{quality}", &quality));
            }
            let encoder = PRESETS.iter().find(|(name, _)| *name == config.encode_preset).map_or("", |(_, encoders)| encoders[card]);
            if !encoder.is_empty() {
                return built_in(encoder, &quality);
            }
        }
        built_in("libx264", &config.quality.to_string())
    }

    /// The numbers the encoder takes for `BlurConfig::quality`. The lower the better.
    pub fn quality_range(&self, config: &BlurConfig, usable: &[String]) -> RangeInclusive<u32> {
        let arguments = self.encoding(config, config.gpu_encoding, usable);
        let encoder = arguments.iter().position(|a| a == "-c:v" || a == "-codec:v").and_then(|at| arguments.get(at + 1)).map_or("", String::as_str);
        match encoder {
            _ if encoder.ends_with("_nvenc") || encoder.ends_with("_qsv") => 1..=51,
            "libaom-av1" | "libvpx-vp9" => 15..=50,
            _ => 0..=51,
        }
    }

    /// The graphics cards RIFE can run on, with the number it knows each by. Takes a second or two.
    pub fn rife_cards(&self) -> Vec<(i32, String)> {
        let mut ask = self.runner(command);
        ask.args(["-c", "y4m"]);
        if !cfg!(windows) {
            ask.args(["-a", self.plugins()]);
        }
        ask.arg(lib(&self.folder, "get_rife_gpus.py")).arg("-");
        let said = crate::ffmpeg::run(&mut ask, PATIENCE).map(|ran| ran.stderr.to_string() + &ran.text()).unwrap_or_default();
        // "[0 NVIDIA GeForce RTX 5070] queueC=2[8]  queueG=0[16]"
        let mut cards: Vec<(i32, String)> = said
            .lines()
            .filter_map(|line| line.trim().strip_prefix('[')?.split_once(']')?.0.split_once(' '))
            .filter_map(|(number, name)| Some((number.parse().ok()?, name.trim().to_owned())))
            .collect();
        cards.sort();
        cards.dedup_by_key(|card| card.0);
        cards
    }

    /// The same Blur, with RIFE on this card.
    pub fn on_card(self, card: Option<i32>) -> BlurEngine {
        BlurEngine { rife_card: card.unwrap_or(self.rife_card), ..self }
    }

    pub fn rife_card(&self) -> i32 {
        self.rife_card.max(0)
    }

    /// The script on its way to ffmpeg, as raw pictures, from the frame `first` on, counted in those that come out. `only`: that one alone.
    fn script(&self, info: &MediaInfo, video: &Video, config: &BlurConfig, card: &str, first: u64, only: bool) -> Command {
        let mut run = self.runner(worker);
        let (top, bottom) = video.rate.split_once('/').unwrap_or((&video.rate, "1"));
        let range = if video.colour.range.is_empty() { "undefined" } else { &video.colour.range };
        let path = std::path::absolute(&info.path).unwrap_or_else(|_| info.path.clone()).to_string_lossy().replace('\\', "/");
        run.args(["-c", "y4m"]);
        let settings = config.json(self, card);
        for (key, value) in [("video_path", path.as_str()), ("fps_num", top), ("fps_den", bottom), ("color_range", range), ("settings", &settings)] {
            run.arg("-a").arg(format!("{key}={value}"));
        }
        run.args(["-a", self.plugins()]);
        run.args(["-s", &first.to_string()]);
        if only {
            run.args(["-e", &first.to_string()]);
        }
        run.arg(lib(&self.folder, "blur.py")).arg("-");
        run
    }
}

fn lib(folder: &Path, name: &str) -> PathBuf {
    folder.join("lib").join(name)
}

fn vspipe(folder: &Path) -> Option<PathBuf> {
    if cfg!(windows) {
        return Some(lib(folder, "vapoursynth").join("vspipe.exe")).filter(|vspipe| vspipe.is_file());
    }
    let own = Some(folder.join(BUNDLED_VSPIPE)).filter(|vspipe| cfg!(target_os = "macos") && vspipe.is_file());
    own.or_else(|| crate::ffmpeg::find_system_tool("vspipe"))
}

/// Within Blur for the Mac.
const BUNDLED_VSPIPE: &str = "vapoursynth/vspipe";

/// Where Blur keeps what was set in it.
fn settings_folder() -> Option<PathBuf> {
    let var = |name: &str| std::env::var_os(name).filter(|dir| !dir.is_empty()).map(PathBuf::from);
    let home = |rest: &str| Some(var("HOME")?.join(rest));
    let all = if cfg!(windows) {
        var("APPDATA")
    } else if cfg!(target_os = "macos") {
        home("Library/Application Support")
    } else {
        var("XDG_CONFIG_HOME").or_else(|| home(".config"))
    };
    Some(all?.join("blur"))
}

/// Which of `CARDS` encodes.
fn card(gpu: bool, usable: &[String]) -> usize {
    let has = |family: &str| usable.iter().any(|name| name.ends_with(family));
    if !gpu { 0 } else { ["_nvenc", "_amf", "_qsv", "_videotoolbox"].iter().position(|family| has(family)).map_or(0, |i| i + 1) }
}

fn built_in(encoder: &str, quality: &str) -> Vec<String> {
    let rest: Vec<&str> = match encoder {
        _ if encoder.ends_with("_nvenc") => vec!["-preset", "p5", "-rc", "vbr", "-cq", quality],
        _ if encoder.ends_with("_amf") => vec!["-rc", "cqp", "-qp_i", quality, "-qp_p", quality, "-qp_b", quality],
        _ if encoder.ends_with("_qsv") => vec!["-global_quality", quality, "-preset", "veryfast"],
        _ if encoder.ends_with("_videotoolbox") => vec!["-q:v", quality],
        "libaom-av1" => vec!["-cpu-used", "4", "-crf", quality],
        "libvpx-vp9" => vec!["-deadline", "good", "-crf", quality, "-b:v", "0"],
        _ => vec!["-preset", "veryfast", "-crf", quality],
    };
    ["-c:v", encoder].into_iter().chain(rest).map(String::from).collect()
}

/// Splits what was typed as arguments for ffmpeg at its spaces, but not within quotes.
fn arguments_of(typed: &str) -> Vec<String> {
    let (mut all, mut one, mut within, mut any) = (Vec::new(), String::new(), None, false);
    for c in typed.chars() {
        match (c, within) {
            (c, Some(quote)) if c == quote => within = None,
            ('"' | '\'', None) => (within, any) = (Some(c), true),
            (c, None) if c.is_whitespace() => {
                if any || !one.is_empty() {
                    all.push(std::mem::take(&mut one));
                }
                any = false;
            }
            (c, _) => one.push(c),
        }
    }
    if any || !one.is_empty() {
        all.push(one);
    }
    all
}

#[derive(Clone, Debug)]
pub struct BlurOptions {
    pub source: PathBuf,
    pub config: BlurConfig,
    /// None: next to the source
    pub destination: Option<PathBuf>,
    /// from `probe_hardware`
    pub encoders: Vec<String>,
    /// how loud each audio track is to be, see `MediaInfo::at_levels`
    pub levels: Vec<f32>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum BlurEvent {
    Progress(f64),
    /// what has just been rendered, if `BlurConfig::preview` asks for it
    Picture(Picture),
}

/// How high that is at most.
const LOOK: u32 = 540;
/// Ten times a second by the clock on the wall, whether a second of the clip takes a moment to render or a minute.
const NOW_AND_THEN: &str = "select='if(gte(time(0)-ld(0),0.1),st(0,time(0)),0)'";

/// How the picture has to be turned, and labelled as the source was: neither goes through the pipe.
fn after(video: &Video) -> Vec<String> {
    let turn = match video.rotation {
        90 => Some("transpose=cclock"),
        180 => Some("hflip,vflip"),
        270 => Some("transpose=clock"),
        _ => None,
    };
    let c = &video.colour;
    let range = match c.range.as_str() {
        "pc" => "full",
        "tv" => "limited",
        _ => "",
    };
    let labels = [("range", range), ("colorspace", &c.matrix), ("color_trc", &c.transfer), ("color_primaries", &c.primaries)];
    let labels: Vec<String> = labels.iter().filter(|(_, v)| !v.is_empty()).map(|(k, v)| format!("{k}={v}")).collect();
    let labels = (!labels.is_empty()).then(|| format!("setparams={}", labels.join(":")));
    turn.map(String::from).into_iter().chain(labels).collect()
}

/// What the sound goes through to keep step with a clip that runs at another speed.
fn sound_filters(config: &BlurConfig, sample_rate: u32) -> Vec<String> {
    let mut filters = Vec::new();
    if config.timescale {
        let rate = f64::from(if sample_rate == 0 { 48_000 } else { sample_rate });
        if config.input_timescale != 1.0 {
            filters.extend([format!("asetrate={:.0}", rate / config.input_timescale), "aresample=48000".into()]);
        }
        if config.output_timescale != 1.0 && config.pitch {
            let rate = if config.input_timescale == 1.0 { rate } else { 48_000.0 };
            filters.extend([format!("asetrate={:.0}", rate * config.output_timescale), "aresample=48000".into()]);
        } else if config.output_timescale != 1.0 {
            // it takes no less than half of it at once
            let mut left = config.output_timescale;
            while left < 0.5 {
                filters.push("atempo=0.5".into());
                left /= 0.5;
            }
            filters.push(format!("atempo={left}"));
        }
    }
    filters
}

/// Every track goes through the same filters, and then becomes as loud as it is to be.
fn track_filters(info: &MediaInfo, same: &[String]) -> Vec<String> {
    let of = |(i, track): (usize, &Audio)| {
        let filters: Vec<String> = same.iter().cloned().chain(changed(track.level)).collect();
        (!filters.is_empty()).then(|| [format!("-filter:a:{i}"), filters.join(",")])
    };
    info.audio.iter().enumerate().filter_map(of).flatten().collect()
}

/// Arguments of someone's own that copy the sound can't have it filtered, and those that filter it are to be left alone.
fn handles_sound(arguments: &str) -> bool {
    ["-c:a copy", "-codec:a copy", "-acodec copy", "-c copy", "-codec copy", "-af ", "-filter:a", "-an"].iter().any(|own| arguments.contains(own))
}

/// How many frames come out before the clip begins. One that was cut without encoding it anew starts at a keyframe and hides what
/// is before the cut, but Blur reads that as well.
fn hidden(tools: &Tools, info: &MediaInfo, video: &Video, config: &BlurConfig) -> u64 {
    // shortcut: what is hidden after the end still gets rendered; matters once clips turn up that hide more than a few frames there
    let frames = frames_around(tools, info, 0.0, 0.0).map_or(Vec::new(), |frames| frames.list);
    let before = frames.iter().filter(|frame| !frame.shown).map(|frame| -frame.at).fold(0.0, f64::max);
    (config.length(before) * config.renders_at(video.fps)).round() as u64
}

/// Renders a file with motion blur, blocking until done. The original stays as it is.
pub fn blur(tools: &Tools, engine: &BlurEngine, options: &BlurOptions, cancel: &Canceller, on_event: &mut dyn FnMut(BlurEvent)) -> Result<MediaInfo, String> {
    let (ffmpeg, config) = (tools.ffmpeg()?, &options.config);
    if let Some(problem) = config.problem() {
        return Err(problem.into());
    }
    let info = probe(tools, &options.source)?.at_levels(&options.levels);
    info.expect_whole()?;
    let video = info.picture()?;
    let folder = options.destination.as_deref().or(options.source.parent()).unwrap_or(Path::new(""));
    let stem = options.source.file_stem().unwrap_or_default().to_string_lossy();
    let target = folder.join(format!("{}.{}", config.name(&stem), config.container));
    sweep(folder);
    let work = Work::on(&target, Kind::Recode);
    let (length, first) = (config.length(info.duration), hidden(tools, &info, video, config));

    let mut render = |gpu: bool| {
        let mut encode = worker(ffmpeg);
        encode.args(QUIET).args(["-i", "-", "-fflags", "+genpts"]).args(info.whole()).arg("-i").arg(&info.path).args(["-map", "0:v", "-map", "1:a?"]).args(names(&info.audio));
        let filters = after(video);
        if !filters.is_empty() {
            encode.args(["-vf", &filters.join(",")]);
        }
        if config.custom_ffmpeg.is_empty() {
            encode.args(["-pix_fmt", &video.pix_fmt]);
            let sound = sound_filters(config, sample_rate(tools, &info));
            encode.args(track_filters(&info, &sound));
            encode.args(engine.encoding(config, gpu, &options.encoders));
            encode.args(["-c:a", "aac", "-b:a", "320k", "-movflags", "+faststart"]);
        } else {
            if !handles_sound(&config.custom_ffmpeg) {
                encode.args(track_filters(&info, &[]));
            }
            encode.args(arguments_of(&config.custom_ffmpeg));
        }
        encode.args(if config.preview { &REPORT_ASIDE[..] } else { &REPORT[..] }).arg(&*work);
        let small = config.preview.then(|| shrunk(video, LOOK));
        if let Some((width, height)) = small {
            let mut filters = vec![NOW_AND_THEN.to_owned()];
            filters.extend(after(video));
            filters.push(format!("scale={width}:{height},format=rgba"));
            encode.args(["-map", "0:v", "-vf", &filters.join(","), "-fps_mode", "passthrough", "-f", "rawvideo", "pipe:1"]);
        }
        let card = CARDS[card(gpu, &options.encoders)];
        piped(engine.script(&info, video, config, card, first, false), encode, length, cancel, small, on_event)
    };
    let mut done = render(config.gpu_encoding);
    if done.is_err() && !cancel.is_cancelled() && config.gpu_encoding && config.custom_ffmpeg.is_empty() {
        // a graphics card may refuse one particular size or depth
        done = render(false);
    }
    done?;
    accept(tools, work, &unique_path(target), false, info.indexed_length().map(|l| config.length(l)))
}

/// ffprobe is asked for it only when the speed changes.
fn sample_rate(tools: &Tools, info: &MediaInfo) -> u32 {
    let Ok(ffprobe) = tools.ffprobe() else { return 0 };
    let mut ask = command(ffprobe);
    ask.args(["-v", "error", "-select_streams", "a:0", "-show_entries", "stream=sample_rate", "-of", "csv=p=0"]).arg(&info.path);
    ask.output().ok().and_then(|out| String::from_utf8_lossy(&out.stdout).lines().next()?.trim().parse().ok()).unwrap_or(0)
}

/// Runs the script into ffmpeg. Whichever of them fails, it is the script that knows why, if it has anything to say.
fn piped(mut script: Command, mut encode: Command, length: f64, cancel: &Canceller, small: Option<(u32, u32)>, on_event: &mut dyn FnMut(BlurEvent)) -> Result<(), String> {
    if cancel.is_cancelled() {
        return Err(CANCELLED.into());
    }
    let missing = |_| "Blur Can't Be Started".to_owned();
    let mut child = spawn(script.stdout(Stdio::piped()).stderr(Stdio::piped())).map_err(missing)?;
    let (pictures, said) = (child.stdout.take().ok_or("Blur Can't Be Started")?, child.stderr.take());
    let rendering = Canceller::default();
    rendering.watch(child);
    let stop = rendering.clone();
    let _stop = cancel.on_cancel(move || stop.cancel());
    // read to the end, or it would wait for somebody to do so
    let said = thread::spawn(move || {
        let mut all = Vec::new();
        if let Some(mut said) = said {
            let _ = std::io::Read::read_to_end(&mut said, &mut all);
        }
        String::from_utf8_lossy(&all).into_owned()
    });
    let encode_from = encode.stdin(Stdio::from(pictures));
    let on_event = std::cell::RefCell::new(on_event);
    let mut on_fraction = |done| on_event.borrow_mut()(BlurEvent::Progress(done));
    let encoded = match small {
        Some((width, height)) => run_picturing(encode_from, length, cancel, &mut on_fraction, width as usize * height as usize * 4, &mut |rgba| {
            on_event.borrow_mut()(BlurEvent::Picture(Picture { width, height, rgba }));
        }),
        None => run_job(encode_from, length, cancel, &mut on_fraction),
    };
    // it holds the other end of the pipe, which ends the script as well
    drop(encode);
    if encoded.is_err() {
        rendering.cancel();
    }
    let code = rendering.finish();
    let said = said.join().unwrap_or_default();
    if cancel.is_cancelled() {
        return Err(CANCELLED.into());
    }
    match (encoded, code) {
        (Ok(()), Some(0)) => Ok(()),
        (encoded, _) => Err(why(&said).or(encoded.err()).unwrap_or_else(|| "Blur Stopped Unexpectedly".into())),
    }
}

/// What the script complained about: Python puts the reason last.
fn why(said: &str) -> Option<String> {
    if said.contains("out of memory") || said.contains("OutOfMemory") || said.contains("vkAllocateMemory") {
        return Some("Out Of Graphics Memory".into());
    }
    let line = said.lines().map(str::trim).rfind(|line| line.contains("Error: ") || line.contains("Exception: ") || line.starts_with("Error"))?;
    let line = line.rsplit_once("Error: ").or(line.rsplit_once("Exception: ")).map_or(line, |(_, why)| why);
    let line = shorten(&cause(line), 90);
    (!line.is_empty()).then_some(line)
}

/// One frame as it will come out, for a look at the settings before everything is rendered. `at`: seconds into the clip.
/// Takes a second or more: call it on a thread.
pub fn blurred_frame(tools: &Tools, engine: &BlurEngine, config: &BlurConfig, source: &Path, at: f64, tall: u32, cancel: &Canceller) -> Result<Picture, String> {
    if let Some(problem) = config.problem() {
        return Err(problem.into());
    }
    let info = probe(tools, source)?;
    let video = info.picture()?;
    let fps = config.renders_at(video.fps);
    let last = (config.length(info.duration) * fps - 2.0).max(0.0);
    let frame = (config.length(at.max(0.0)) * fps).clamp(0.0, last) as u64 + hidden(tools, &info, video, config);
    let (wide, tall) = shrunk(video, tall);

    let mut filters = after(video);
    filters.push(format!("scale={wide}:{tall},format=rgba"));
    let mut shrink = command(tools.ffmpeg()?);
    shrink.args(QUIET).args(["-i", "-", "-vf", &filters.join(","), "-frames:v", "1", "-f", "rawvideo", "-"]);

    let mut script = engine.script(&info, video, config, CARDS[0], frame, true);
    let mut child = spawn(script.stdout(Stdio::piped()).stderr(Stdio::piped())).map_err(|_| "Blur Can't Be Started")?;
    let (pictures, said) = (child.stdout.take().ok_or("Blur Can't Be Started")?, child.stderr.take());
    let rendering = Canceller::default();
    rendering.watch(child);
    let stop = rendering.clone();
    let _stop = cancel.on_cancel(move || stop.cancel());
    let said = thread::spawn(move || {
        let mut all = Vec::new();
        if let Some(mut said) = said {
            let _ = std::io::Read::read_to_end(&mut said, &mut all);
        }
        String::from_utf8_lossy(&all).into_owned()
    });
    let output = shrink.stdin(Stdio::from(pictures)).stdout(Stdio::piped()).stderr(Stdio::null());
    let output = spawn(output).and_then(std::process::Child::wait_with_output).map_err(|e| explain_io(&e))?;
    drop(shrink);
    // the one picture is there; whatever it does after that is of no use
    let since = Instant::now();
    while since.elapsed() < Duration::from_millis(200) && !said.is_finished() {
        thread::sleep(Duration::from_millis(5));
    }
    rendering.cancel();
    rendering.finish();
    let said = said.join().unwrap_or_default();
    if cancel.is_cancelled() {
        return Err(CANCELLED.into());
    }
    if output.stdout.len() != wide as usize * tall as usize * 4 {
        return Err(why(&said).unwrap_or_else(|| "No Picture Came Out".into()));
    }
    Ok(Picture { width: wide, height: tall, rgba: output.stdout })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_config_reads_as_it_was_written() {
        let config = BlurConfig {
            amount: 1.46,
            weighting: "gaussian_sym".into(),
            gamma: 1.045,
            interpolated_fps: "6x".into(),
            advanced: true,
            svp_algorithm: "23".into(),
            custom_ffmpeg: "-c:v libx264 -crf 18".into(),
            deduplicate_range: -1,
            manual_svp: true,
            super_string: "{pel:1}".into(),
            ..BlurConfig::default()
        };
        for whole in [true, false] {
            assert_eq!(BlurConfig::parse(&config.text(whole)), Some(config.clone()));
        }
        assert_eq!(BlurConfig::parse(&BlurConfig::default().text(true)), Some(BlurConfig::default()));
        // what is off stays off where the short form is pasted, and nothing more is said about it
        let off = BlurConfig { blur: false, interpolate: false, deduplicate: false, ..BlurConfig::default() };
        let short = off.text(false);
        assert_eq!(BlurConfig::parse(&short), Some(off));
        assert!(short.contains("\ninterpolate: false\n") && !short.contains("interpolated fps"), "{short}");
        assert!(!short.contains("timescale") && !short.contains("svp interpolation"));
    }

    #[test]
    fn what_was_pasted_may_be_only_a_part_or_something_else() {
        let some = BlurConfig::parse("- blur\r\nblur: true\r\nblur amount: 0.8\r\nblur output fps: 30\r\n").unwrap();
        assert_eq!((some.amount, some.output_fps, some.interpolated_fps.as_str()), (0.8, 30, "1200"));
        assert_eq!(BlurConfig::parse("dear all: hello\nquality: 5\n"), None);
        assert_eq!(BlurConfig::parse(""), None);
        // without "advanced" none of it counts, as in Blur
        let off = BlurConfig::parse("blur: true\nadvanced: false\nvideo container: mkv\nsvp interpolation algorithm: 23\n").unwrap();
        assert_eq!((off.container.as_str(), off.svp_algorithm.as_str()), ("mp4", "13"));
        // nor does what there is no such choice for
        let odd = BlurConfig::parse("advanced: true\nsvp interpolation algorithm: 99\ninterpolation block size: 7\nblur amount: lots\nblur output fps: 0\n").unwrap();
        assert_eq!((odd.svp_algorithm.as_str(), odd.block_size.as_str(), odd.amount, odd.output_fps), ("13", "8", 1.0, 1));
    }

    #[test]
    fn says_what_is_wrong_with_it() {
        let with = |change: fn(&mut BlurConfig)| {
            let mut config = BlurConfig { advanced: true, ..BlurConfig::default() };
            change(&mut config);
            config.problem()
        };
        assert_eq!(with(|_| {}), None);
        assert_eq!(with(|c| c.weighting = "1, 2,1".into()), None);
        assert!(with(|c| c.weighting = "1,b".into()).is_some());
        assert!(with(|c| c.interpolated_fps = "x".into()).is_some());
        assert_eq!(with(|c| c.interpolated_fps = "2.5x".into()), None);
        assert!(with(|c| c.gaussian_bound = "0,2".into()).is_some() && with(|c| c.gaussian_bound = "[1,1]".into()).is_some());
        assert!(with(|c| c.deduplicate_threshold = "low".into()).is_some());
        assert!(with(|c| (c.timescale, c.custom_ffmpeg) = (true, "-c:v copy -c:a copy".into())).is_some());
        // what isn't used does no harm
        assert_eq!(with(|c| (c.interpolate, c.interpolated_fps) = (false, "x".into())), None);
    }

    #[test]
    fn frames_are_weighed_as_blur_does() {
        let config = |weighting: &str, amount| BlurConfig { weighting: weighting.into(), amount, interpolated_fps: "5x".into(), ..BlurConfig::default() };
        let near = |a: &[f64], b: &[f64]| a.len() == b.len() && a.iter().zip(b).all(|(a, b)| (a - b).abs() < 1e-3);
        assert!(near(&config("equal", 1.0).weights(60.0), &[0.2; 5]));
        // an odd number of them, always
        assert_eq!(config("equal", 0.8).weights(60.0).len(), 5);
        assert!(near(&config("ascending", 1.0).weights(60.0), &[1.0 / 15.0, 2.0 / 15.0, 0.2, 4.0 / 15.0, 5.0 / 15.0]));
        assert!(near(&config("pyramid", 1.0).weights(60.0), &[1.0 / 9.0, 2.0 / 9.0, 3.0 / 9.0, 2.0 / 9.0, 1.0 / 9.0]));
        let bell = config("gaussian_sym", 1.0).weights(60.0);
        assert!(bell[2] > bell[1] && (bell[1] - bell[3]).abs() < 1e-9 && (bell.iter().sum::<f64>() - 1.0).abs() < 1e-9);
        assert!(near(&config("1,3", 1.0).weights(60.0), &[1.0 / 9.0, 1.0 / 9.0, 1.0 / 9.0, 3.0 / 9.0, 3.0 / 9.0]));
        assert!(config("equal", 0.0).weights(60.0).is_empty() && config("equal", 0.1).weights(60.0).is_empty());
    }

    #[test]
    fn rates_lengths_and_names() {
        let config = BlurConfig { interpolated_fps: "5x".into(), ..BlurConfig::default() };
        assert_eq!((config.interpolates_to(60.0), config.renders_at(60.0)), (300.0, 60.0));
        assert_eq!(BlurConfig { interpolated_fps: "30".into(), ..config.clone() }.interpolates_to(60.0), 60.0, "never fewer");
        assert_eq!(BlurConfig { blur: false, ..config.clone() }.renders_at(60.0), 300.0);
        let slow = BlurConfig { timescale: true, output_timescale: 0.5, ..config.clone() };
        assert_eq!(slow.length(10.0), 20.0);
        assert_eq!(config.name("ace"), "ace - blur");
        assert_eq!(BlurConfig { detailed_names: true, ..config.clone() }.name("ace"), "ace - blur ~ 60fps (5x, 1)");
        assert_eq!(sound_filters(&slow, 48_000), ["atempo=0.5"]);
        assert_eq!(sound_filters(&BlurConfig { output_timescale: 0.2, ..slow.clone() }, 0), ["atempo=0.5", "atempo=0.5", "atempo=0.8"]);
        assert_eq!(sound_filters(&BlurConfig { pitch: true, ..slow }, 44_100), ["asetrate=22050", "aresample=48000"]);
        assert!(sound_filters(&config, 48_000).is_empty());
    }

    #[test]
    fn encodes_with_the_preset_that_was_chosen() {
        let own = "[blur v2.45]\n* = default\n- nvidia\n*h264: -c:v nope\nmine: -c:v hevc_nvenc -cq {quality} -x \"a b\"\n- cpu\nslow: -c:v libx264 -crf {quality}\n";
        let engine = BlurEngine::new("C:/blur".into(), "gpu type: nvidia\nrife gpu number: 1\n", own);
        let (nvidia, none) = (vec!["libx264".to_owned(), "h264_nvenc".into(), "h264_qsv".into()], Vec::new());
        let with = |preset: &str, gpu, usable: &[String]| engine.encoding(&BlurConfig { encode_preset: preset.into(), ..BlurConfig::default() }, gpu, usable).join(" ");
        assert_eq!(engine.rife_card, 1);
        assert_eq!(with("h264", true, &nvidia), "-c:v h264_nvenc -preset p5 -rc vbr -cq 16");
        assert_eq!(with("h264", true, &none), "-c:v libx264 -preset veryfast -crf 16");
        assert_eq!(with("mine", true, &nvidia), "-c:v hevc_nvenc -cq 16 -x a b");
        assert_eq!(with("slow", true, &nvidia), "-c:v libx264 -crf 16");
        assert_eq!(with("vp9", true, &nvidia), "-c:v libvpx-vp9 -deadline good -crf 16 -b:v 0");
        assert_eq!(with("gone", true, &nvidia), "-c:v libx264 -preset veryfast -crf 16");
        let apple = vec!["libx264".to_owned(), "h264_videotoolbox".into()];
        assert_eq!(with("h265", true, &apple), "-c:v hevc_videotoolbox -q:v 74");
        assert_eq!(with("av1", true, &apple), "-c:v libaom-av1 -cpu-used 4 -crf 16");
        let range = |preset: &str, gpu| engine.quality_range(&BlurConfig { encode_preset: preset.into(), gpu_encoding: gpu, ..BlurConfig::default() }, &nvidia);
        assert_eq!((range("h264", true), range("h264", false), range("vp9", true)), (1..=51, 0..=51, 15..=50));
        assert_eq!(engine.encode_presets(true, &nvidia), ["h264", "h265", "av1", "mine"]);
        assert_eq!(engine.encode_presets(false, &nvidia), ["h264", "h265", "av1", "vp9", "slow"]);
        assert_eq!(arguments_of("-vf \"scale=1:2, x\"  -a '' b"), ["-vf", "scale=1:2, x", "-a", "", "b"]);
    }

    #[test]
    fn the_script_gets_its_settings_as_json() {
        let engine = BlurEngine::new("C:/no such place".into(), "", "");
        let config = BlurConfig { super_string: "{\"pel\":1}\\".into(), ..BlurConfig::default() };
        let json = config.json(&engine, "nvidia");
        assert!(json.starts_with("{\"blur\":true,\"blur_amount\":1,\"blur_output_fps\":60,"), "{json}");
        assert!(json.contains("\"super_string\":\"{\\\"pel\\\":1}\\\\\"") && json.contains("\"interpolated_fps\":\"1200\""));
        assert!(json.contains(&format!("{DEFAULT_MODEL}\"")) && json.ends_with("\"rife_gpu_index\":0}"));
        assert_eq!(why("Script evaluation failed:\nTraceback\n  File x\nvapoursynth.Error: LWLibavSource: failed to open\n"), Some("LWLibavSource: failed to open".into()));
        assert_eq!(why("Frame: 3/4\n"), None);
    }
}
