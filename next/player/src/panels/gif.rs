//! A clip as a GIF: how large, how fast, and what that comes to.

use recoder::{GifPrefs, Video, GIF_FPS, GIF_HEIGHTS};

use super::*;

pub struct GifForm {
    pub source: PathBuf,
    /// only this much of it
    pub part: Option<CutOptions>,
    estimate: SizeEstimate<GifPrefs>,
}

impl GifForm {
    pub fn new(source: PathBuf) -> Self {
        GifForm { source, part: None, estimate: SizeEstimate::default() }
    }

    pub fn of(self, part: Option<CutOptions>) -> Self {
        GifForm { part, ..self }
    }

    pub fn range(&self) -> Option<(f64, f64)> {
        self.part.as_ref().map(|cut| (cut.start, cut.end))
    }

    /// Beside the clip, or where the cut would have gone.
    pub fn target(&self) -> PathBuf {
        self.part.as_ref().map_or(&self.source, |cut| &cut.target).with_extension("gif")
    }
}

pub enum GifAction {
    Cancel,
    /// with what is in the settings
    Export,
}

/// One of the numbers in a list, or Auto. `comes_to` says what a choice leads to: one that the clip doesn't have isn't offered,
/// and one made for another clip counts as Auto and stays saved for the next.
fn number_row(ui: &mut Ui, name: &str, unit: &str, listed: &[u32], saved: &mut Option<u32>, comes_to: impl Fn(Option<u32>) -> Option<u32>) {
    let with_unit = |n: u32| format!("{n}{unit}");
    let has = |n: u32| comes_to(Some(n)).is_none_or(|made| made == n);
    let now = saved.filter(|n| has(*n));
    let auto = comes_to(None).map(with_unit).unwrap_or_default();
    row(ui, name, COLUMN, |ui| {
        let (shown, detail) = now.map_or(("Auto".into(), auto.as_str()), |n| (with_unit(n), ""));
        pick(ui, name, &shown, detail, |ui| {
            let mut picked = false;
            if theme::choice(ui, "Auto", &auto, now.is_none()) {
                (*saved, picked) = (None, true);
            }
            for &n in listed.iter().filter(|n| has(**n)) {
                if theme::choice(ui, &with_unit(n), "", now == Some(n)) {
                    (*saved, picked) = (Some(n), true);
                }
            }
            picked
        });
    });
}

/// How large and how fast it will be. `video`: what it is made of, if that is known.
pub(super) fn gif_rows(ui: &mut Ui, video: Option<&Video>, settings: &mut Settings) {
    let shape = |height, fps| video.map(|v| GifPrefs { height, fps }.shape(v));
    number_row(ui, "Resolution", "p", &GIF_HEIGHTS, &mut settings.gif_height, |height| shape(height, None).map(|(width, height, _)| width.min(height)));
    number_row(ui, "Frame Rate", " FPS", &GIF_FPS, &mut settings.gif_fps, |fps| shape(None, fps).map(|(.., fps)| fps.round() as u32));
}

/// What is in the settings.
pub fn gif_prefs(settings: &Settings) -> GifPrefs {
    GifPrefs { height: settings.gif_height, fps: settings.gif_fps }
}

/// How much it will weigh, measured in the background, and its shape. `source`: the clip may be called something else by now.
pub(super) fn gif_outcome(ctx: &Context, estimate: &mut SizeEstimate<GifPrefs>, source: &Path, range: Option<(f64, f64)>, facts: Option<&Facts>, settings: &Settings, tools: &Tools) -> Outcome {
    let Some((facts, video)) = facts.and_then(|facts| Some((facts, facts.info.video.as_ref()?))) else { return Outcome::UNKNOWN };
    let prefs = gif_prefs(settings);
    let (width, height, fps) = prefs.shape(video);
    let size = estimate.of(ctx, prefs, 0.0, || {
        let (tools, mut info) = (tools.clone(), facts.info.clone());
        info.path = source.to_path_buf();
        move |cancel, rough| recoder::estimate_gif(&tools, &info, range, prefs, cancel, rough)
    });
    let shape = format!("{width} × {height} · {} FPS", fps.round());
    let about = |bytes: u64| format!("~{}", recoder::human_size(bytes));
    match (size.cloned(), estimate.last()) {
        (Some(Ok(bytes)), _) => Outcome::new(about(bytes), shape),
        (Some(Err(why)), _) => Outcome::new("Size Unknown", why),
        // what it was a moment ago, or is about to be, says more than nothing
        (None, last) => Outcome { says: last.map(about), color: T3, ..Outcome::new("", shape) },
    }
}

pub fn gif(ui: &mut Ui, form: &mut GifForm, known: Known, settings: &mut Settings, tools: &Tools) -> Option<GifAction> {
    let facts = known.and_then(|k| k.as_ref().ok());
    let problem = picture_problem(known).or(facts.filter(|f| f.length() <= 0.0).map(|_| (NO_LENGTH, "")));
    let video = facts.and_then(|f| f.info.video.as_ref()).filter(|_| problem.is_none());
    let (name, after, color) = about(&form.source, form.part.as_ref(), facts.map(Facts::size_and_length).unwrap_or_default());
    let pressed = page(ui, "Export As GIF", Some((&name, &after, color)), |ui| {
        gif_rows(ui, video, settings);
        let outcome = match problem {
            Some((says, detail)) => Outcome::error(says, detail),
            None => {
                let range = form.range();
                gif_outcome(ui.ctx(), &mut form.estimate, &form.source, range, facts, settings, tools)
            }
        };
        Foot { enabled: problem.is_none(), ..Foot::new("Export", outcome) }
    });
    pressed.map(|pressed| if pressed == Pressed::Bright { GifAction::Export } else { GifAction::Cancel })
}
