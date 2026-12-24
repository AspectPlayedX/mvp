//! The upscaler of Couleur Tweak Tips as a dialog.

use recoder::Scaler;

use super::*;
use crate::later::Later;
use crate::settings::UPSCALE_LINES;
use crate::shader;

pub struct UpscaleForm {
    pub source: PathBuf,
    /// only this much of it
    pub part: Option<CutOptions>,
    /// whether FSRCNNX is on this computer
    pub(super) has_shader: bool,
    /// asked for each time, never remembered
    replace: bool,
    download: Later<Result<(), String>>,
}

impl UpscaleForm {
    pub fn new(source: PathBuf) -> Self {
        UpscaleForm { source, part: None, has_shader: shader::is_here(), replace: false, download: Later::default() }
    }

    pub fn of(self, part: Option<CutOptions>) -> Self {
        UpscaleForm { part, ..self }
    }
}

pub enum UpscaleAction {
    Cancel,
    /// With what is in the settings. `replace`: as for `RecodeAction::Convert`.
    Upscale { replace: bool },
}

/// 4K and the like, by the shorter side.
fn known_as(lines: u32) -> &'static str {
    match lines {
        2160 => "4K",
        2880 => "5K",
        4320 => "8K",
        _ => "",
    }
}

fn looks(scaler: Scaler) -> &'static str {
    match scaler {
        Scaler::Point => "Exact Pixels",
        Scaler::Lanczos => "Sharp",
        Scaler::Spline36 => "Sharp, Less Ringing",
        Scaler::Bicubic => "Smooth",
        Scaler::Bilinear => "Softest",
        Scaler::Hqx | Scaler::Xbr => "Pixel Art",
        Scaler::Fsrcnnx => "Neural Network",
    }
}

pub fn upscale(ui: &mut Ui, form: &mut UpscaleForm, known: Known, settings: &mut Settings, encoders: Option<&EncoderInfo>) -> Option<UpscaleAction> {
    let problem = picture_problem(known);
    let facts = known.and_then(|k| k.as_ref().ok()).filter(|_| problem.is_none());
    let video = facts.and_then(|f| f.info.video.as_ref());
    if form.download.poll() {
        form.has_shader = shader::is_here();
    }
    let after = video.map(|v| format!(" · {}p · {} FPS", v.width.min(v.height), v.fps.round())).unwrap_or_default();
    let (name, after, color) = about(&form.source, form.part.as_ref(), after);
    let pressed = page(ui, "CTT Upscale", Some((&name, &after, color)), |ui| {
        let lines = settings.upscale_lines;
        row(ui, "Resolution", COLUMN, |ui| {
            pick(ui, "Resolution", &format!("{lines}p"), known_as(lines), |ui| {
                let mut picked = false;
                for lines in UPSCALE_LINES {
                    if theme::choice(ui, &format!("{lines}p"), known_as(lines), lines == settings.upscale_lines) {
                        (settings.upscale_lines, picked) = (lines, true);
                    }
                }
                picked
            });
        });
        let filter = settings.upscale_filter;
        row(ui, "Filter", COLUMN, |ui| {
            pick(ui, "Filter", filter.name(), looks(filter), |ui| {
                let mut picked = false;
                for scaler in Scaler::ALL {
                    if theme::choice(ui, scaler.name(), looks(scaler), scaler == filter) {
                        (settings.upscale_filter, picked) = (scaler, true);
                    }
                }
                picked
            });
        });
        let missing = settings.upscale_filter == Scaler::Fsrcnnx && !form.has_shader;
        if missing {
            row(ui, "Shader", COLUMN, |ui| match &form.download {
                Later::Coming(_) => fact(ui, Some(("Downloading", ""))),
                tried => {
                    let failed = tried.get().and_then(|result| result.as_ref().err()).cloned();
                    if theme::tip(theme::secondary(ui, "Download From GitHub"), "igv/FSRCNN-TensorFlow", "").clicked() {
                        form.download = Later::default();
                        form.download.ask(ui.ctx(), shader::download);
                    }
                    if let Some(why) = failed {
                        ui.label(RichText::new(why).font(theme::text(12.0)).color(ERROR));
                    }
                }
            });
        }
        row(ui, "Codec", COLUMN, |ui| theme::segmented(ui, &mut settings.upscale_codec, &[(CodecKey::H264, "H.264"), (CodecKey::H265, "H.265")]));
        encoder_row(ui, &mut settings.upscale_gpu, settings.upscale_codec, encoders, None);
        // a part of it can't stand in for all of it
        if form.part.is_none() {
            output_row(ui, &mut form.replace, REPLACE);
        }

        let lines = settings.upscale_lines;
        let size = video.map(|v| (recoder::upscaled_size(v.width, v.height, lines), v));
        let outcome = match (problem, size) {
            (Some((says, detail)), _) => Outcome::error(says, detail),
            (_, None) => Outcome::UNKNOWN,
            (_, Some((None, v))) => Outcome::error(format!("Already {}p", v.width.min(v.height)), "Pick A Higher Resolution"),
            (_, Some((Some((width, height)), v))) => {
                let outcome = Outcome::new(format!("{width} × {height} · {} FPS", v.fps.round()), "Higher Bitrate On YouTube");
                match () {
                    _ if missing => outcome.warn("FSRCNNX Needs Its Shader"),
                    _ if v.fps > 60.5 => outcome.warn("YouTube Caps At 60 FPS"),
                    // NVENC and the like go no further in H.264
                    _ if width.max(height) > 4096 && settings.upscale_gpu && settings.upscale_codec == CodecKey::H264 => {
                        outcome.warn("H.264 This Size Encodes On The CPU")
                    }
                    _ => outcome,
                }
            }
        };
        let possible = problem.is_none() && !missing && !matches!(size, Some((None, _)));
        let outcome = if form.replace && possible { outcome.warn(RECYCLES) } else { outcome };
        Foot { enabled: possible, destructive: form.replace, ..Foot::new("Upscale", outcome) }
    });
    pressed.map(|pressed| if pressed == Pressed::Bright { UpscaleAction::Upscale { replace: form.replace } } else { UpscaleAction::Cancel })
}
