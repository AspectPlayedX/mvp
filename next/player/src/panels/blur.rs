//! Blur (https://github.com/f0e/blur) as a dialog: everything its own window has, and configs saved under a name.

use eframe::egui::{Popup, TextureFilter, TextureHandle, TextureOptions};
use recoder::{BlurConfig, BlurEngine, Picture, BLOCK_SIZES, SVP_ALGORITHMS, SVP_PRESETS, WEIGHTINGS};

use super::*;
use crate::icons;
use crate::later::Later;
use crate::presets::{Presets, DEFAULT, FROM_BLUR};

/// Its names are longer than those elsewhere.
const NAMES: f32 = 120.0;
/// The numbers beside a slider.
const NUMBER: f32 = 72.0;
/// What has just happened to a preset is said for so many seconds.
const SAID: f64 = 4.0;

pub struct BlurForm {
    source: PathBuf,
    /// only this much of it
    pub part: Option<CutOptions>,
    pub config: BlurConfig,
    /// None where Blur isn't installed
    engine: Option<BlurEngine>,
    /// somebody has set something in Blur itself
    set_in_blur: bool,
    models: Vec<String>,
    cards: Later<Vec<(i32, String)>>,

    presets: Presets,
    /// the preset as it was saved; None when what is here was pasted, or changed the last time
    saved: Option<BlurConfig>,
    naming: Option<Naming>,
    said: Option<(String, Color32, f64)>,

    /// the amount and the output fps it was meant for: the one follows the other from here, however far it goes
    meant: (f64, u32),
    look: Look,
}

/// A name being typed in.
struct Naming {
    text: String,
    /// this preset gets it; otherwise it is for a new one
    renames: Option<String>,
    problem: Option<String>,
    /// not drawn yet
    fresh: bool,
}

impl BlurForm {
    /// `at`: the moment of the clip to be shown as it will look.
    pub fn new(source: PathBuf, at: f64, engine: Option<BlurEngine>, presets: Presets, settings: &mut Settings) -> Self {
        let set_in_blur = BlurEngine::own_config().is_some();
        let first = if settings.blur_preset.is_empty() && presets.last().is_none() {
            // the first time: as it is set in Blur, for whoever has used that
            settings.blur_preset = if set_in_blur { FROM_BLUR } else { DEFAULT }.into();
            true
        } else {
            false
        };
        let saved = Some(&settings.blur_preset).filter(|name| !name.is_empty()).and_then(|name| presets.load(name));
        let config = presets.last().filter(|_| !first).or_else(|| saved.clone()).unwrap_or_default();
        let models = engine.as_ref().map(BlurEngine::models).unwrap_or_default();
        BlurForm {
            source,
            part: None,
            meant: (config.amount, config.output_fps),
            config,
            engine,
            set_in_blur,
            models,
            cards: Later::default(),
            presets,
            saved,
            naming: None,
            said: None,
            look: Look { at, ..Look::default() },
        }
    }

    pub fn of(self, part: Option<CutOptions>) -> Self {
        let mut form = self;
        if let Some(cut) = &part {
            form.look.at = form.look.at.clamp(cut.start, (cut.end - 0.05).max(cut.start));
        }
        form.part = part;
        form
    }

    /// A click beside the dialog mustn't throw a name away.
    pub fn is_naming(&self) -> bool {
        self.naming.is_some()
    }

    fn is_edited(&self) -> bool {
        self.saved.as_ref() != Some(&self.config)
    }

    fn put(&mut self, config: BlurConfig) {
        self.meant = (config.amount, config.output_fps);
        self.config = config;
    }

    fn say(&mut self, ui: &Ui, text: impl Into<String>, color: Color32) {
        self.said = Some((text.into(), color, ui.input(|i| i.time)));
        ui.ctx().request_repaint_after(Duration::from_secs_f64(SAID));
    }

    /// What is on the clipboard takes the place of what is here, and only wants a name.
    fn paste(&mut self, ui: &Ui, text: &str, settings: &mut Settings) {
        let Some(config) = BlurConfig::parse(text) else { return self.say(ui, "No Blur config on the clipboard", WARN) };
        self.put(config);
        (self.saved, settings.blur_preset) = (None, String::new());
        self.name(None, "Pasted config");
        self.say(ui, "Config pasted", T2);
    }

    pub(super) fn name(&mut self, renames: Option<String>, text: &str) {
        self.naming = Some(Naming { text: text.into(), renames, problem: None, fresh: true });
    }
}

impl Drop for BlurForm {
    fn drop(&mut self) {
        self.presets.keep_last(&self.config);
    }
}

pub enum BlurAction {
    Cancel,
    /// With `BlurForm::config`, into a new file.
    Blur,
    /// Blur isn't installed: where it is to be had
    Get,
    Copy(String),
    /// a preset is done with, and its file is to go to the Recycle Bin
    Recycle(PathBuf),
}

pub fn blur(ui: &mut Ui, form: &mut BlurForm, known: Known, settings: &mut Settings, encoders: Option<&EncoderInfo>, tools: Option<&Tools>) -> Option<BlurAction> {
    let problem = picture_problem(known);
    let facts = known.and_then(|k| k.as_ref().ok()).filter(|_| problem.is_none());
    let video = facts.and_then(|f| f.info.video.as_ref());
    let (fps, shape) = (video.map(|v| v.fps), video.map_or(vec2(16.0, 9.0), |v| vec2(v.width as f32, v.height as f32)));
    let usable = encoders.map(|e| e.usable.as_slice()).unwrap_or_default();
    let after = video.map(|v| format!(" · {}p · {} fps", v.width.min(v.height), v.fps.round())).unwrap_or_default();
    let (name, after, color) = about(&form.source, form.part.as_ref(), after);

    // with the cursor in no field, Ctrl+V is for the config
    let pasted = ui.input(|i| i.events.iter().find_map(|e| if let egui::Event::Paste(text) = e { Some(text.clone()) } else { None }));
    if let Some(text) = pasted.filter(|_| !ui.ctx().text_edit_focused()) {
        form.paste(ui, &text, settings);
    }
    form.cards.poll();
    if let (Some(engine), Some(tools), true) = (&form.engine, tools, facts.is_some()) {
        form.look.keep_up(ui.ctx(), tools, engine, &form.config, settings.blur_card, &form.source);
    }

    let (mut action, beside) = (None, has_side(ui));
    let rows = |ui: &mut Ui, form: &mut BlurForm| {
        ui.spacing_mut().item_spacing.y = 8.0;
        if form.engine.is_none() {
            row(ui, "Blur", NAMES, |ui| {
                if theme::secondary(ui, "Get Blur").clicked() {
                    action = Some(BlurAction::Get);
                }
            });
        }
        action = preset_rows(ui, form, settings).or(action.take());
        if !beside {
            let (_, place) = ui.allocate_space(vec2(ui.available_width(), 160.0));
            form.look.show(ui, place, shape);
        }
        blur_rows(ui, form, settings);
        interpolation_rows(ui, form, settings, fps);
        deduplication_rows(ui, &mut form.config);
        output_rows(ui, form, usable);
        gpu_rows(ui, &mut form.config);
        timescale_rows(ui, &mut form.config);
        filter_rows(ui, &mut form.config);
        advanced_rows(ui, form);
        foot(form, problem, facts)
    };
    let side = |ui: &mut Ui, form: &mut BlurForm| beside_rows(ui, form, fps, shape);
    let pressed = page_with(ui, "Blur", Some((&name, &after, color)), form, rows, Some(side));
    match pressed {
        Some(Pressed::Bright) => Some(BlurAction::Blur),
        Some(_) => Some(BlurAction::Cancel),
        None => action,
    }
}

fn foot(form: &BlurForm, problem: Option<Problem>, facts: Option<&Facts>) -> Foot {
    let config = &form.config;
    let nothing = !config.blur && !config.interpolate && !config.deduplicate && !config.timescale && !config.filters;
    let outcome = match (problem, config.problem(), facts.and_then(|f| f.info.video.as_ref().zip(Some(f)))) {
        (Some((says, detail)), ..) => Outcome::error(says, detail),
        _ if form.engine.is_none() => Outcome::error("Blur isn't installed", ""),
        (_, Some(why), _) => Outcome::error("Can't render", why),
        _ if nothing => Outcome::error("Nothing to do", "Everything is off"),
        (.., None) => Outcome::UNKNOWN,
        (.., Some((video, facts))) => {
            let length = config.length(facts.info.duration * facts.share(form.part.as_ref()));
            let says = format!("{} fps · {}", trimmed(config.renders_at(video.fps), 1), length_text(length));
            let between = config.interpolates_to(video.fps);
            let detail = if config.interpolate { format!("Through {} fps", trimmed(between, 0)) } else { "New file".into() };
            // there is nothing to blend with
            if config.blur && config.weights(video.fps).len() < 2 && config.amount > 0.0 {
                Outcome::new(says, "").warn("No visible blur: interpolate higher")
            } else {
                Outcome::new(says, detail)
            }
        }
    };
    let possible = problem.is_none() && form.engine.is_some() && config.problem().is_none() && !nothing;
    Foot { enabled: possible, ..Foot::new("Blur", outcome) }
}

// Presets

enum PresetChoice {
    Paste,
    Copy,
    Save,
    SaveAs,
    Rename,
    Delete,
    Undo,
}

fn preset_rows(ui: &mut Ui, form: &mut BlurForm, settings: &mut Settings) -> Option<BlurAction> {
    let mut action = None;
    let own = form.presets.has(&settings.blur_preset);
    let edited = form.is_edited();
    let (mut picked, mut chosen) = (None, None);
    row(ui, "Preset", NAMES, |ui| {
        ui.horizontal(|ui| {
            let whole = ui.available_width();
            ui.scope(|ui| {
                ui.set_width(whole - ROW - 8.0);
                let shown = if settings.blur_preset.is_empty() { "Unsaved" } else { &settings.blur_preset };
                let detail = if edited && !settings.blur_preset.is_empty() { "edited" } else { "" };
                pick(ui, "Preset", shown, detail, |ui| {
                    let from_blur = form.set_in_blur.then_some(FROM_BLUR);
                    for name in [DEFAULT].into_iter().chain(from_blur).chain(form.presets.names().iter().map(String::as_str)) {
                        let detail = if name == FROM_BLUR { "its current config" } else { "" };
                        if theme::choice(ui, name, detail, name == settings.blur_preset) {
                            picked = Some(name.to_owned());
                        }
                    }
                    picked.is_some()
                });
            });
            let (id, rect) = ui.allocate_space(vec2(ROW, ROW));
            let more = theme::icon_button(ui, rect, id, "Preset options", icons::dots);
            chosen = preset_menu(&more, own, edited && form.saved.is_some());
        });
        let now = ui.input(|i| i.time);
        if let Some((text, color, _)) = form.said.as_ref().filter(|(.., since)| now - since < SAID) {
            ui.label(RichText::new(text).font(theme::text(12.0)).color(*color));
        }
    });
    if let Some(name) = picked {
        match form.presets.load(&name) {
            Some(config) => {
                form.saved = Some(config.clone());
                form.put(config);
                (form.naming, settings.blur_preset) = (None, name);
            }
            None => form.say(ui, "Can't read preset", ERROR),
        }
    }
    match chosen {
        Some(PresetChoice::Paste) => ui.ctx().send_viewport_cmd(egui::ViewportCommand::RequestPaste),
        Some(PresetChoice::Copy) => {
            action = Some(BlurAction::Copy(form.config.text(false)));
            form.say(ui, "Config copied", T2);
        }
        Some(PresetChoice::Save) => match form.presets.save(&settings.blur_preset, &form.config) {
            Ok(()) => {
                form.saved = Some(form.config.clone());
                form.say(ui, "Preset saved", T2);
            }
            Err(why) => form.say(ui, why, ERROR),
        },
        Some(PresetChoice::SaveAs) => {
            let text = if own { format!("{} 2", settings.blur_preset) } else { "My preset".into() };
            form.name(None, &text);
        }
        Some(PresetChoice::Rename) => form.name(Some(settings.blur_preset.clone()), &settings.blur_preset),
        Some(PresetChoice::Delete) => {
            action = form.presets.take_out(&settings.blur_preset).map(BlurAction::Recycle);
            (form.saved, form.naming) = (None, None);
            settings.blur_preset.clear();
            form.say(ui, "Preset in the Recycle Bin", T2);
        }
        Some(PresetChoice::Undo) => {
            if let Some(saved) = form.saved.clone() {
                form.put(saved);
            }
        }
        None => {}
    }
    name_row(ui, form, settings);
    action
}

/// `own`: the preset chosen is one that was saved here. `edited`: there is something to go back to.
fn preset_menu(button: &Response, own: bool, edited: bool) -> Option<PresetChoice> {
    let mut choice = None;
    let frame = theme::pane(false, theme::Pane::Raised).inner_margin(theme::MENU_MARGIN);
    Popup::menu(button).align(egui::RectAlign::BOTTOM_END).width(theme::MENU_WIDTH).gap(4.0).frame(frame).show(|ui| {
        ui.set_width(theme::MENU_WIDTH);
        ui.spacing_mut().item_spacing.y = 0.0;
        let mut item = |ui: &mut Ui, name: &str, key: &str, usable: bool, what: PresetChoice| {
            if theme::menu_item(ui, name, key, false, usable).clicked() {
                choice = Some(what);
            }
        };
        item(ui, "Paste config", "Ctrl+V", true, PresetChoice::Paste);
        item(ui, "Copy config", "", true, PresetChoice::Copy);
        theme::menu_rule(ui);
        item(ui, "Save", "", own && edited, PresetChoice::Save);
        item(ui, "Save as", "", true, PresetChoice::SaveAs);
        item(ui, "Rename", "", own, PresetChoice::Rename);
        item(ui, "Delete", "", own, PresetChoice::Delete);
        theme::menu_rule(ui);
        item(ui, "Reset changes", "", edited, PresetChoice::Undo);
    });
    choice
}

fn name_row(ui: &mut Ui, form: &mut BlurForm, settings: &mut Settings) {
    let Some(mut naming) = form.naming.take() else { return };
    let (mut save, mut leave) = (false, false);
    row(ui, "Name", NAMES, |ui| {
        ui.horizontal(|ui| {
            let id = ui.scope_id().with("typed");
            // Esc is for the name first, wherever the cursor is: egui has taken it out of the field by now. Enter in it
            // isn't for the dialog.
            leave = !Popup::is_any_open(ui.ctx()) && input::fresh(ui.ctx(), Key::Escape);
            save = ui.memory(|m| m.has_focus(id)) && input::fresh(ui.ctx(), Key::Enter);
            let does = if naming.renames.is_some() { "Rename" } else { "Save" };
            let wide = ui.available_width() - theme::button_width(ui, does, 72.0) - 8.0;
            let field = theme::field(ui, TextEdit::singleline(&mut naming.text).id(id).char_limit(60), Some(wide));
            if field.changed() {
                naming.problem = None;
            }
            save |= theme::secondary(ui, does).clicked();
            if std::mem::take(&mut naming.fresh) {
                select_all(ui.ctx(), id, &naming.text);
            }
        });
        if let Some(problem) = &naming.problem {
            ui.label(RichText::new(problem).font(theme::text(12.0)).color(ERROR));
        }
    });
    if save {
        let named = match &naming.renames {
            Some(old) => form.presets.rename(old, &naming.text),
            None => form.presets.save_as(&naming.text, &form.config),
        };
        match named {
            Ok(name) => {
                if naming.renames.is_none() {
                    form.saved = Some(form.config.clone());
                }
                form.say(ui, if naming.renames.is_some() { "Preset renamed" } else { "Preset saved" }, T2);
                settings.blur_preset = name;
                return;
            }
            Err(why) => naming.problem = Some(why),
        }
    }
    if !leave {
        form.naming = Some(naming);
    }
}

// What the rows are made of

/// A group of rows with its name over them, and whether it counts. False: there is nothing more to set.
fn section(ui: &mut Ui, name: &str, on: Option<&mut bool>) -> bool {
    ui.add_space(8.0);
    let top = ui.cursor().top();
    ui.data_mut(|d| d.get_temp_mut_or_default::<Vec<f32>>(row_tops()).push(top));
    theme::hairline(ui.painter(), ui.max_rect().x_range(), top - 8.0, theme::veil(10.0));
    let Some(on) = on else {
        let (_, rect) = ui.allocate_space(vec2(ui.available_width(), ROW));
        ui.painter().text(rect.left_center(), Align2::LEFT_CENTER, name, theme::strong(13.0), T1);
        return true;
    };
    // it keeps its id whatever comes and goes above it
    ui.scope_builder(UiBuilder::new().scope_id(ui.scope_id().with(name)), |ui| theme::check(ui, on, name));
    *on
}

/// Without zeros at its end.
fn trimmed(number: f64, digits: usize) -> String {
    let text = format!("{number:.digits$}");
    if digits == 0 { text } else { text.trim_end_matches('0').trim_end_matches('.').to_owned() }
}

/// Where a slider goes, how fine, and what may be typed in beside it.
struct Scale {
    range: RangeInclusive<f64>,
    step: f64,
    leap: f64,
    typed: RangeInclusive<f64>,
    unit: &'static str,
}

impl Scale {
    fn new(range: RangeInclusive<f64>, step: f64, leap: f64) -> Scale {
        Scale { typed: range.clone(), range, step, leap, unit: "" }
    }

    fn digits(&self) -> usize {
        if self.step >= 1.0 { 0 } else if self.step >= 0.1 { 1 } else { 2 }
    }
}

/// A slider with its number beside it, which can be typed in as well. True when it was changed.
fn number(ui: &mut Ui, name: &str, value: &mut f64, scale: &Scale) -> bool {
    let before = *value;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = GAP;
        let width = ui.available_width() - NUMBER - GAP;
        theme::slide(ui, name, value, scale.range.clone(), scale.step, scale.leap, width);
        let id = ui.scope_id().with("typed");
        let kept = Some(ui.memory(|m| m.has_focus(id))).filter(|typing| *typing).and_then(|_| ui.data(|d| d.get_temp::<String>(id)));
        let mut text = kept.unwrap_or_else(|| trimmed(*value, scale.digits()));
        let suffix = RichText::new(scale.unit).font(theme::text(13.0)).color(T2);
        let field = theme::field(ui, TextEdit::singleline(&mut text).id(id).char_limit(6).suffix(suffix), Some(NUMBER));
        if field.changed() {
            if let Some(n) = text.trim().replace(',', ".").parse().ok().filter(|n| scale.typed.contains(n)) {
                *value = n;
            }
        }
        ui.data_mut(|d| d.insert_temp(id, text));
        not_for_the_dialog(ui, &field);
        field.accessible_name(format!("{name}, typed"));
    });
    *value != before
}

fn number_row(ui: &mut Ui, name: &str, value: &mut f64, scale: Scale, hint: &str) -> bool {
    row(ui, name, NAMES, |ui| {
        let changed = number(ui, name, value, &scale);
        if !hint.is_empty() {
            theme::muted(ui, hint);
        }
        changed
    })
}

/// Enter only finishes what was typed in, instead of starting to render.
fn not_for_the_dialog(ui: &Ui, field: &Response) {
    if field.lost_focus() {
        input::fresh(ui.ctx(), Key::Enter);
    }
}

fn text_row(ui: &mut Ui, name: &str, value: &mut String, hint: &str) {
    row(ui, name, NAMES, |ui| {
        let hint = RichText::new(hint).font(theme::text(13.0)).color(T3);
        let field = theme::field(ui, TextEdit::singleline(value).hint_text(hint), None);
        not_for_the_dialog(ui, &field);
        field.accessible_name(name);
    });
}

fn pick_row<'a>(ui: &mut Ui, name: &str, value: &mut String, choices: impl IntoIterator<Item = &'a str>, says: impl Fn(&str) -> String) {
    row(ui, name, NAMES, |ui| {
        pick(ui, name, &says(value), "", |ui| {
            let now = value.clone();
            let mut picked = false;
            for choice in choices {
                if theme::choice(ui, &says(choice), "", choice == now) {
                    (*value, picked) = (choice.to_owned(), true);
                }
            }
            picked
        });
    });
}

fn segments(ui: &mut Ui, name: &str, value: &mut String, choices: &[(&'static str, &str)], hints: Option<&[&str]>) {
    row(ui, name, NAMES, |ui| {
        let mut now = choices.iter().map(|(key, _)| *key).find(|key| *key == value.as_str()).unwrap_or("");
        if theme::segmented(ui, &mut now, choices) {
            *value = now.to_owned();
        }
        if let Some(hint) = hints.zip(choices.iter().position(|(key, _)| *key == value.as_str())).and_then(|(hints, i)| hints.get(i)) {
            theme::muted(ui, *hint);
        }
    });
}

fn tick(ui: &mut Ui, name: &str, on: &mut bool, says: &str) -> bool {
    row(ui, name, NAMES, |ui| theme::check(ui, on, says).changed())
}

/// "gaussian_sym" as people write it.
fn weighting_name(key: &str) -> String {
    match key {
        "gaussian_sym" => "Gaussian, symmetric".into(),
        "gaussian_reverse" => "Gaussian, reversed".into(),
        "svp" | "rife" => key.to_uppercase(),
        _ => {
            let mut rest = key.chars();
            rest.next().map(|first| first.to_uppercase().chain(rest).collect()).unwrap_or_default()
        }
    }
}

// The rows

fn blur_rows(ui: &mut Ui, form: &mut BlurForm, settings: &mut Settings) {
    let config = &mut form.config;
    if !section(ui, "Motion blur", Some(&mut config.blur)) {
        return;
    }
    let scale = Scale { typed: 0.0..=10.0, ..Scale::new(0.0..=2.0, 0.01, 0.05) };
    if number_row(ui, "Amount", &mut config.amount, scale, "1 blends every frame, more leaves trails") {
        form.meant = (config.amount, config.output_fps);
    }
    let mut fps = f64::from(config.output_fps);
    let scale = Scale { typed: 1.0..=480.0, ..Scale::new(1.0..=120.0, 1.0, 5.0) };
    if number_row(ui, "Output fps", &mut fps, scale, "") {
        config.output_fps = fps.round() as u32;
        if settings.blur_tied {
            let (amount, meant) = form.meant;
            config.amount = ((amount * fps / f64::from(meant.max(1))).clamp(0.0, 10.0) * 100.0).round() / 100.0;
        }
    }
    if tick(ui, "Link", &mut settings.blur_tied, "Amount follows output fps") {
        form.meant = (config.amount, config.output_fps);
    }
    let custom = !WEIGHTINGS.contains(&config.weighting.as_str());
    row(ui, "Weighting", NAMES, |ui| {
        let shown = if custom { "Custom".into() } else { weighting_name(&config.weighting) };
        pick(ui, "Weighting", &shown, "", |ui| {
            let mut picked = false;
            for key in WEIGHTINGS {
                if theme::choice(ui, &weighting_name(key), "", key == config.weighting) {
                    (config.weighting, picked) = (key.into(), true);
                }
            }
            if theme::choice(ui, "Custom", "a list of numbers", custom) && !custom {
                (config.weighting, picked) = ("1, 2, 3".into(), true);
            }
            picked
        });
    });
    if custom {
        text_row(ui, "Weights", &mut config.weighting, "1, 2, 3");
    }
    number_row(ui, "Gamma", &mut config.gamma, Scale::new(1.0..=10.0, 0.1, 0.5), "Higher keeps highlights bright");
}

/// "5x" or "300": so many times the clip's own frame rate, or up to a fixed one. `names`: which of the two it is, and
/// then either of them.
fn target_rows(ui: &mut Ui, names: [&str; 3], value: &mut String, fps: Option<f64>, most: f64) {
    let mut times = value.ends_with('x');
    let now: f64 = value.trim_end_matches('x').parse().unwrap_or(5.0);
    let own = fps.filter(|fps| *fps > 0.0).unwrap_or(60.0);
    let mut number = now;
    row(ui, names[0], NAMES, |ui| {
        if theme::segmented(ui, &mut times, &[(true, "Multiplier"), (false, "Fixed fps")]) {
            number = if times { ((now / own * 10.0).round() / 10.0).clamp(1.0, 10.0) } else { (now * own).round().clamp(1.0, most) };
        }
    });
    let scale = if times {
        Scale { typed: 0.1..=100.0, unit: "x", ..Scale::new(1.0..=10.0, 0.1, 0.5) }
    } else {
        Scale { typed: 1.0..=99_999.0, ..Scale::new(1.0..=most.max(2.0), 1.0, 10.0) }
    };
    number_row(ui, names[if times { 1 } else { 2 }], &mut number, scale, "");
    if number != now || times != value.ends_with('x') {
        *value = trimmed(number, if times { 2 } else { 0 }) + if times { "x" } else { "" };
    }
}

const METHODS: [(&str, &str); 2] = [("svp", "SVP"), ("rife", "RIFE")];

fn interpolation_rows(ui: &mut Ui, form: &mut BlurForm, settings: &mut Settings, fps: Option<f64>) {
    let config = &mut form.config;
    if !section(ui, "Interpolation", Some(&mut config.interpolate)) {
        return;
    }
    target_rows(ui, ["Target", "Multiplier", "Interpolated fps"], &mut config.interpolated_fps, fps, f64::from(config.output_fps) * 50.0);
    segments(ui, "Method", &mut config.method, &METHODS, Some(&["Faster", "Better, slower"]));
    if config.method != "rife" {
        tick(ui, "Pre-interpolation", &mut config.pre_interpolate, "RIFE first, then SVP");
        if config.pre_interpolate {
            let most = fps.map_or(1000.0, |fps| config.interpolates_to(fps));
            target_rows(ui, ["RIFE target", "RIFE multiplier", "RIFE fps"], &mut config.pre_interpolated_fps, fps, most);
        }
    }
    card_row(ui, form, settings);
}

/// Which graphics card RIFE runs on, where there is a choice.
fn card_row(ui: &mut Ui, form: &mut BlurForm, settings: &mut Settings) {
    let Some(engine) = form.engine.as_ref().filter(|_| form.config.uses_rife()) else { return };
    let asked = engine.clone();
    form.cards.ask(ui.ctx(), move || asked.rife_cards());
    let Some(cards) = form.cards.get().filter(|cards| cards.len() > 1) else { return };
    let now = settings.blur_card.unwrap_or(engine.rife_card());
    row(ui, "RIFE runs on", NAMES, |ui| {
        let shown = cards.iter().find(|(number, _)| *number == now).map_or("", |(_, name)| name);
        pick(ui, "RIFE runs on", shown, "", |ui| {
            let mut picked = false;
            for (number, name) in cards {
                if theme::choice(ui, name, "", *number == now) {
                    (settings.blur_card, picked) = (Some(*number), true);
                }
            }
            picked
        });
    });
}

fn deduplication_rows(ui: &mut Ui, config: &mut BlurConfig) {
    if section(ui, "Deduplication", Some(&mut config.deduplicate)) {
        let methods = [METHODS[0], METHODS[1], ("old", "Old")];
        segments(ui, "Dedupe method", &mut config.deduplicate_method, &methods, Some(&["Fills in repeated frames", "Fills in repeated frames, slower", "Blur's first method"]));
    }
}

fn output_rows(ui: &mut Ui, form: &mut BlurForm, usable: &[String]) {
    section(ui, "Rendering", None);
    let config = &mut form.config;
    if config.advanced && !config.custom_ffmpeg.trim().is_empty() {
        row(ui, "Encoding", NAMES, |ui| fact(ui, Some(("Custom ffmpeg", "see Advanced"))));
    } else {
        let presets = form.engine.as_ref().map(|engine| engine.encode_presets(config.gpu_encoding, usable)).unwrap_or_default();
        let says = |key: &str| match key {
            "h264" => "H.264".into(),
            "h265" => "H.265".into(),
            "av1" | "vp9" => key.to_uppercase(),
            _ => key.to_owned(),
        };
        pick_row(ui, "Encoding", &mut config.encode_preset, presets.iter().map(String::as_str), says);
        let range = form.engine.as_ref().map_or(0..=51, |engine| engine.quality_range(config, usable));
        let mut quality = f64::from(config.quality);
        let scale = Scale::new(f64::from(*range.start())..=f64::from(*range.end()), 1.0, 1.0);
        if number_row(ui, "Quality", &mut quality, scale, "Lower is better and larger") {
            config.quality = quality.round() as u32;
        }
    }
    tick(ui, "Progress", &mut config.preview, "Live preview");
    tick(ui, "File name", &mut config.detailed_names, "Include settings");
    tick(ui, "File dates", &mut config.copy_dates, "Same as the clip");
}

fn gpu_rows(ui: &mut Ui, config: &mut BlurConfig) {
    section(ui, "GPU acceleration", None);
    tick(ui, "Decoding", &mut config.gpu_decoding, "GPU");
    tick(ui, "Interpolating", &mut config.gpu_interpolation, "GPU");
    tick(ui, "Encoder", &mut config.gpu_encoding, "GPU");
}

fn timescale_rows(ui: &mut Ui, config: &mut BlurConfig) {
    if section(ui, "Timescale", Some(&mut config.timescale)) {
        let scale = || Scale { typed: 0.01..=100.0, ..Scale::new(0.01..=2.0, 0.01, 0.05) };
        number_row(ui, "Input", &mut config.input_timescale, scale(), "Speed the clip was recorded at");
        number_row(ui, "Output", &mut config.output_timescale, scale(), "Speed it plays at");
        tick(ui, "Audio", &mut config.pitch, "Pitch follows speed");
    }
}

fn filter_rows(ui: &mut Ui, config: &mut BlurConfig) {
    if section(ui, "Filters", Some(&mut config.filters)) {
        for (name, value) in [("Brightness", &mut config.brightness), ("Saturation", &mut config.saturation), ("Contrast", &mut config.contrast)] {
            number_row(ui, name, value, Scale::new(0.0..=2.0, 0.01, 0.05), "");
        }
    }
}

fn advanced_rows(ui: &mut Ui, form: &mut BlurForm) {
    let config = &mut form.config;
    if !section(ui, "Advanced", Some(&mut config.advanced)) {
        return;
    }
    if config.deduplicate && config.deduplicate_method != "old" {
        let mut range = f64::from(config.deduplicate_range);
        if number_row(ui, "Dedupe range", &mut range, Scale::new(-1.0..=10.0, 1.0, 1.0), "Repeats in a row, −1 for any") {
            config.deduplicate_range = range.round() as i32;
        }
    }
    text_row(ui, "Dedupe threshold", &mut config.deduplicate_threshold, "0.001");
    text_row(ui, "Container", &mut config.container, "mp4");
    text_row(ui, "Custom ffmpeg", &mut config.custom_ffmpeg, "-c:v libx264 -crf 16");
    tick(ui, "Log", &mut config.debug, "Debug");
    number_row(ui, "Gaussian std dev", &mut config.gaussian_deviation, Scale::new(0.0..=10.0, 0.1, 0.5), "");
    number_row(ui, "Gaussian mean", &mut config.gaussian_mean, Scale::new(0.0..=2.0, 0.1, 0.1), "");
    text_row(ui, "Gaussian bound", &mut config.gaussian_bound, "[0, 2]");
    pick_row(ui, "SVP preset", &mut config.svp_preset, SVP_PRESETS, weighting_name);
    pick_row(ui, "SVP algorithm", &mut config.svp_algorithm, SVP_ALGORITHMS, str::to_owned);
    pick_row(ui, "Block size", &mut config.block_size, BLOCK_SIZES, str::to_owned);
    let mut mask = f64::from(config.mask_area);
    if number_row(ui, "Mask area", &mut mask, Scale::new(0.0..=500.0, 1.0, 10.0), "Higher blurs still objects less") {
        config.mask_area = mask.round() as u32;
    }
    if !form.models.is_empty() {
        pick_row(ui, "RIFE model", &mut config.rife_model, form.models.iter().map(String::as_str), str::to_owned);
    }
    tick(ui, "Manual SVP", &mut config.manual_svp, "Own parameters");
    if config.manual_svp {
        text_row(ui, "Super", &mut config.super_string, "{}");
        text_row(ui, "Vectors", &mut config.vectors_string, "{}");
        text_row(ui, "Smooth", &mut config.smooth_string, "{}");
    }
    row(ui, "Defaults", NAMES, |ui| {
        if theme::secondary(ui, "Reset advanced").clicked() {
            config.reset_advanced();
        }
    });
}

// Beside the rows

/// The frame, as big as there is room for, and below it how its frames are blended.
fn beside_rows(ui: &mut Ui, form: &mut BlurForm, fps: Option<f64>, shape: Vec2) {
    let place = ui.max_rect();
    // in a low window the picture is what counts
    let told = place.height() >= 220.0;
    let room = if told { place.with_max_y(place.bottom() - BELOW) } else { place };
    let tall = room.height().min(room.width() * shape.y / shape.x.max(1.0));
    let picture = room.with_max_y(room.top() + tall);
    form.look.show(ui, picture, shape);
    let Some(fps) = fps.filter(|_| told) else { return };

    let config = &form.config;
    let below = Rect::from_min_size(pos2(place.left(), picture.bottom() + 16.0), vec2(place.width(), BELOW - 16.0));
    let mut words = below;
    let mut lines = Vec::new();
    if config.blur {
        let weights = config.weights(fps);
        let graph = below.with_max_x(below.left() + (below.width() * 0.4).min(260.0));
        weight_graph(ui, graph, &weights);
        words.min.x = graph.right() + 20.0;
        lines.push(("Frames blended", weights.len().max(1).to_string()));
    }
    let mut steps = vec![trimmed(fps, 2)];
    if config.interpolate {
        steps.push(trimmed(config.interpolates_to(fps), 0));
    }
    steps.push(trimmed(config.renders_at(fps), 1));
    lines.push(("Frame rate", steps.join(" → ") + " fps"));
    // side by side, not at either end of a wide dialog
    words.max.x = words.right().min(words.left() + 240.0);
    let first = words.center().y - 11.0 * (lines.len() - 1) as f32;
    for (i, (name, value)) in lines.iter().enumerate() {
        let y = first + 22.0 * i as f32;
        ui.painter().text(pos2(words.left(), y), Align2::LEFT_CENTER, name, theme::text(12.0), T2);
        ui.painter().text(pos2(words.right(), y), Align2::RIGHT_CENTER, value, theme::text(12.0), T1);
    }
}

/// How much each of the blended frames counts.
fn weight_graph(ui: &Ui, place: Rect, weights: &[f64]) {
    ui.painter().rect_filled(place, 6.0, theme::veil(5.0));
    let inside = place.shrink2(vec2(8.0, 6.0));
    let most = weights.iter().copied().fold(0.0, f64::max);
    if most <= 0.0 {
        return;
    }
    // no more bars than can be told apart: each then stands for the frames that fall on it
    let bars = weights.len().min((inside.width() / 3.0) as usize).max(1);
    let wide = inside.width() / bars as f32;
    for bar in 0..bars {
        let (from, to) = (bar * weights.len() / bars, ((bar + 1) * weights.len() / bars).max(bar * weights.len() / bars + 1));
        let mean = weights[from..to].iter().sum::<f64>() / (to - from) as f64;
        let tall = ((mean / most) as f32 * inside.height()).max(1.0);
        let left = inside.left() + bar as f32 * wide;
        let gap = if wide > 4.0 { 1.0 } else { 0.5 };
        ui.painter().rect_filled(Rect::from_min_max(pos2(left + gap, inside.bottom() - tall), pos2(left + wide - gap, inside.bottom())), 1.0, theme::T2);
    }
}

// One frame of the clip as it will look

type Asked = (BlurConfig, Option<i32>);

#[derive(Default)]
struct Look {
    /// seconds into the clip
    at: f64,
    /// the frame as it is in the clip, until there is a blurred one
    plain: Later<Option<Picture>>,
    before: Option<TextureHandle>,
    wanted: Option<(Asked, f64)>,
    running: Option<Rendering>,
    shown: Option<(Asked, Result<TextureHandle, String>)>,
}

/// Given up as soon as nobody waits for it.
struct Rendering {
    wanted: Asked,
    picture: Receiver<Result<Picture, String>>,
    cancel: Canceller,
}

impl Drop for Rendering {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

/// As sharp in a small window as in a large one.
pub(super) fn texture(ctx: &Context, picture: &Picture) -> TextureHandle {
    let sharp = TextureOptions { mipmap_mode: Some(TextureFilter::Linear), ..TextureOptions::LINEAR };
    let size = [picture.width as usize, picture.height as usize];
    ctx.load_texture("blur-look", egui::ColorImage::from_rgba_unmultiplied(size, &picture.rgba), sharp)
}

impl Look {
    /// How high it is made, in pixels.
    const TALL: u32 = 720;

    /// Renders the frame anew once the settings have changed and then sat still for a moment.
    fn keep_up(&mut self, ctx: &Context, tools: &Tools, engine: &BlurEngine, config: &BlurConfig, card: Option<i32>, source: &Path) {
        let (key, now) = ((config.for_look(), card), ctx.input(|i| i.time));
        if self.wanted.as_ref().is_none_or(|(wanted, _)| *wanted != key) {
            // the first one at once
            let since = if self.wanted.is_some() { now } else { now - STILL };
            self.wanted = Some((key.clone(), since));
        }
        let (their, clip, at) = (tools.clone(), source.to_path_buf(), self.at);
        self.plain.ask(ctx, move || recoder::probe(&their, &clip).and_then(|info| recoder::grab_small_frame(&their, &info, at, Look::TALL)).ok());
        if self.plain.poll() {
            self.before = self.plain.get().and_then(Option::as_ref).map(|picture| texture(ctx, picture));
            self.plain = Later::Here(None);
        }
        if let Some(running) = &self.running {
            let picture = match running.picture.try_recv() {
                Ok(picture) => Some(picture),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => Some(Err("No preview".into())),
            };
            if let Some(picture) = picture {
                self.shown = Some((running.wanted.clone(), picture.map(|picture| texture(ctx, &picture))));
                self.running = None;
            }
        }
        let up_to_date = self.shown.as_ref().is_some_and(|(shown, _)| *shown == key) || self.running.as_ref().is_some_and(|r| r.wanted == key);
        if up_to_date || config.problem().is_some() {
            return;
        }
        let wait = STILL - (now - self.wanted.as_ref().map_or(now, |(_, since)| *since));
        if wait > 0.0 {
            return ctx.request_repaint_after(Duration::from_secs_f64(wait));
        }
        let ((tx, picture), cancel) = (mpsc::channel(), Canceller::default());
        let (ctx, tools, engine, source, stop) = (ctx.clone(), tools.clone(), engine.clone().on_card(card), source.to_path_buf(), cancel.clone());
        let (config, at) = (key.0.clone(), self.at);
        std::thread::spawn(move || {
            let _ = tx.send(recoder::blurred_frame(&tools, &engine, &config, &source, at, Look::TALL, &stop));
            ctx.request_repaint();
        });
        self.running = Some(Rendering { wanted: key, picture, cancel });
    }

    /// All of the picture in the middle of `place`.
    fn show(&self, ui: &Ui, place: Rect, shape: Vec2) {
        let size = shape * (place.width() / shape.x.max(1.0)).min(place.height() / shape.y.max(1.0));
        let frame = Rect::from_center_size(place.center(), size);
        ui.painter().rect_filled(frame, 6.0, theme::veil(5.0));
        let stale = self.running.is_some() || self.shown.as_ref().zip(self.wanted.as_ref()).is_some_and(|((shown, _), (wanted, _))| shown != wanted);
        let mut says = if self.running.is_some() { "Rendering preview" } else { "" };
        let (picture, stale) = match &self.shown {
            Some((_, Ok(picture))) => (Some(picture), stale),
            Some((_, Err(why))) if self.running.is_none() => {
                says = why;
                (self.before.as_ref(), true)
            }
            _ => (self.before.as_ref(), true),
        };
        if let Some(picture) = picture {
            let tint = if stale { Color32::from_gray(140) } else { Color32::WHITE };
            let shape = egui::epaint::RectShape::filled(frame, 6.0, tint).with_texture(picture.id(), Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)));
            ui.painter().add(shape);
        }
        if !says.is_empty() {
            let galley = ui.painter().layout(says.to_owned(), theme::text(12.0), T1, frame.width() - 24.0);
            let back = Rect::from_center_size(frame.center(), galley.size() + vec2(16.0, 8.0));
            ui.painter().rect_filled(back, 6.0, theme::shade(60.0));
            ui.painter().galley(frame.center() - galley.size() / 2.0, galley, T1);
        }
        let id = ui.scope_id().with("look");
        ui.interact(frame, id, Sense::hover()).widget_info(|| WidgetInfo::labeled(Role::Image, true, format!("Preview {says}").trim().to_owned()));
    }
}
