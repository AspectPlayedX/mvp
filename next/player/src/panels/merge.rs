//! Clips and marked stretches of clips, one after another in one video.

use recoder::MOST_PARTS;

use super::*;
use crate::icons;

/// A button at the end of a row, and the space between two rows.
const BUTTON: f32 = 28.0;
const BETWEEN: f32 = 4.0;

/// A clip, or a stretch of one.
#[derive(Clone, Debug, PartialEq)]
pub struct Piece {
    pub source: PathBuf,
    /// only from here to there, in seconds
    pub range: Option<(f64, f64)>,
    /// the audio tracks that were heard when it was added, if it was open then
    pub heard: Option<Vec<usize>>,
}

impl From<PathBuf> for Piece {
    fn from(source: PathBuf) -> Piece {
        Piece { source, range: None, heard: None }
    }
}

pub struct MergeForm {
    /// each with a number of its own: the same clip may be in it twice
    pieces: Vec<(usize, Piece)>,
    /// they were added one by one, and stay for as long as nothing has been made of them
    pub collected: bool,
    dir: PathBuf,
    /// without the extension
    name: String,
    /// typed by hand: a click beside the dialog mustn't throw it away
    pub edited: bool,
    fresh: bool,
    /// the row that is being pulled
    held: Option<usize>,
}

impl MergeForm {
    pub fn new(pieces: Vec<Piece>, collected: bool) -> Self {
        let target = pieces.first().map(|first| recoder::beside(&first.source, " - Merged")).unwrap_or_default();
        MergeForm {
            pieces: pieces.into_iter().enumerate().collect(),
            collected,
            dir: target.parent().map(Path::to_path_buf).unwrap_or_default(),
            name: target.file_stem().unwrap_or_default().to_string_lossy().into_owned(),
            edited: false,
            // the order is what this is about, not the name
            fresh: false,
            held: None,
        }
    }

    /// In the order they are in now.
    pub fn pieces(&self) -> Vec<Piece> {
        self.pieces.iter().map(|(_, piece)| piece.clone()).collect()
    }

    pub fn pieces_mut(&mut self) -> impl Iterator<Item = &mut Piece> {
        self.pieces.iter_mut().map(|(_, piece)| piece)
    }

    pub fn sources(&mut self) -> impl Iterator<Item = &mut PathBuf> {
        self.pieces.iter_mut().map(|(_, piece)| &mut piece.source)
    }

    pub fn target(&self) -> PathBuf {
        self.dir.join(recoder::file_name(&self.name, ".mp4"))
    }

    /// The rows. A pulled one changes places with those it comes past.
    fn list(&mut self, ui: &mut Ui, length: impl Fn(&Piece) -> Option<f64>, broken: impl Fn(&Piece) -> bool) {
        let count = self.pieces.len();
        let (_, whole) = ui.allocate_space(vec2(ui.available_width(), count as f32 * (ROW + BETWEEN) - BETWEEN));
        let place = |i: usize| Rect::from_min_size(whole.min + vec2(0.0, i as f32 * (ROW + BETWEEN)), vec2(whole.width(), ROW));
        ui.data_mut(|d| d.get_temp_mut_or_default::<Vec<f32>>(row_tops()).extend((0..count).map(|i| place(i).top())));
        let mut goes: Option<(usize, usize)> = None;
        let mut leaves = None;
        let mut held = None;
        for (i, (number, piece)) in self.pieces.iter().enumerate() {
            let row = place(i);
            let id = ui.scope_id().with(("piece", number));
            // its buttons are for the keyboard
            let grip = ui.interact(row, id, Sense::DRAG);
            let is_held = grip.dragged() || self.held == Some(*number) && grip.is_pointer_button_down_on();
            if is_held {
                held = Some(*number);
                ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
                if let Some(pointer) = ui.input(|input| input.pointer.latest_pos()) {
                    let over = (((pointer.y - whole.top()) / (ROW + BETWEEN)).max(0.0) as usize).min(count - 1);
                    goes = (over != i).then_some((i, over)).or(goes);
                }
            } else if grip.hovered() && self.held.is_none() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
            }
            let name = file_name(&piece.source);
            grip.widget_info(|| WidgetInfo::labeled(Role::ListItem, true, &name));
            ui.painter().rect_filled(row, 6.0, theme::veil(if is_held { 16.0 } else { 6.0 }));
            let middle = row.center().y;
            theme::figures(ui.painter(), pos2(row.left() + 10.0, middle), &(i + 1).to_string(), &theme::text(12.0), T2);

            let right = row.right() - 2.0 - 3.0 * BUTTON;
            let button = |ui: &mut Ui, n: usize, name: &str, usable: bool, icon: fn(&egui::Painter, Pos2, Color32)| {
                let rect = Rect::from_min_size(pos2(right + n as f32 * BUTTON, middle - BUTTON / 2.0), Vec2::splat(BUTTON));
                if !usable {
                    icon(ui.painter(), rect.center(), T1.gamma_multiply(0.25));
                    return false;
                }
                theme::tip(theme::icon_button(ui, rect, id.with(name), name, icon), name, "").clicked()
            };
            if button(ui, 0, "Move Up", i > 0, icons::chevron_up) {
                goes = Some((i, i - 1));
            }
            if button(ui, 1, "Move Down", i + 1 < count, icons::chevron) {
                goes = Some((i, i + 1));
            }
            if button(ui, 2, "Remove", true, icons::close) {
                leaves = Some(i);
            }
            let long = length(piece).map(length_text).unwrap_or_default();
            let color = if piece.range.is_some() { MARKER } else { T2 };
            let width = theme::figures_width(ui.painter(), &long, &theme::text(12.0));
            theme::figures(ui.painter(), pos2(right - 8.0 - width, middle), &long, &theme::text(12.0), color);
            let room = Rect::from_min_max(pos2(row.left() + 32.0, row.top()), pos2(right - 8.0 - width - 12.0, row.bottom()));
            theme::fading_text(ui.painter(), room, &name, theme::text(13.0), if broken(piece) { ERROR } else { T1 });
        }
        self.held = held;
        if let Some((from, to)) = goes {
            let piece = self.pieces.remove(from);
            self.pieces.insert(to, piece);
            ui.ctx().request_repaint();
        }
        if let Some(i) = leaves {
            self.pieces.remove(i);
            ui.ctx().request_repaint();
        }
    }
}

pub enum MergeAction {
    Cancel,
    Merge,
}

/// `known` tells about each file that is in it.
pub fn merge<'a>(ui: &mut Ui, form: &mut MergeForm, known: impl Fn(&Path) -> Known<'a>, settings: &mut Settings, encoders: Option<&EncoderInfo>) -> Option<MergeAction> {
    let length = |piece: &Piece| match (piece.range, known(&piece.source)) {
        (Some((from, to)), _) => Some(to - from),
        (None, Some(Ok(facts))) if facts.length() > 0.0 => Some(facts.length()),
        _ => None,
    };
    let problem = |piece: &Piece| picture_problem(known(&piece.source)).map(|(says, _)| says);
    let count = match form.pieces.len() {
        1 => "1 Clip".to_owned(),
        n => format!("{n} Clips"),
    };
    let pressed = page(ui, "Merge", Some((&count, "", T2)), |ui| {
        form.list(ui, length, |piece| problem(piece).is_some());
        row(ui, "File Name", COLUMN, |ui| form.edited |= name_field(ui, &mut form.name, ".mp4", &mut form.fresh));
        encoder_row(ui, &mut settings.hardware, CodecKey::H264, encoders, None);

        let pieces = &form.pieces;
        if pieces.iter().any(|(_, piece)| matches!(known(&piece.source), Some(Ok(facts)) if facts.info.is_recording())) {
            audio_row(ui, &mut settings.separate_tracks);
        }
        let wrong = pieces.iter().find_map(|(_, piece)| problem(piece).map(|says| (says, file_name(&piece.source))));
        let infos: Option<Vec<&MediaInfo>> = pieces.iter().map(|(_, piece)| known(&piece.source)?.as_ref().ok().map(|facts| &facts.info)).collect();
        let long: Option<f64> = pieces.iter().map(|(_, piece)| length(piece)).sum();
        let error = match (pieces.len(), wrong, name_problem(&form.name)) {
            (0 | 1, ..) => Some(Outcome::new("Add Another Clip", "")),
            (n, ..) if n > MOST_PARTS => Some(Outcome::error(format!("{MOST_PARTS} Clips At Most"), "")),
            (_, Some((says, file)), _) => Some(Outcome::error(says, file)),
            (.., Some((says, detail))) => Some(Outcome::error(says, detail)),
            _ => None,
        };
        let possible = error.is_none();
        let outcome = error.unwrap_or_else(|| match infos.and_then(|infos| recoder::merged(&infos)) {
            None => Outcome::UNKNOWN,
            Some((width, height, fps, barred)) => {
                let outcome = Outcome::new(format!("{} · {width} × {height}", long.map_or("Length Unknown".into(), length_text)), format!("{} FPS", fps.round()));
                if barred { outcome.warn("Black Bars Where Shapes Differ") } else { outcome }
            }
        });
        Foot { enabled: possible, ..Foot::new("Merge", outcome) }
    });
    pressed.map(|pressed| if pressed == Pressed::Bright { MergeAction::Merge } else { MergeAction::Cancel })
}
