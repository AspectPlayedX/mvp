//! How loud each audio track of the open clip is, heard while it is set.

use super::*;

/// In percent.
const MOST: f64 = 200.0;
/// As much as can be told apart. It stops at 100 by itself that way.
const STEP: f64 = 5.0;
/// A slider that has stood still for so long is heard, even while it is held.
const HEARD: f64 = 0.15;

pub struct VolumeForm {
    source: PathBuf,
    /// a name for each track, its level in percent, and whether it is playing
    tracks: Vec<(String, f64, bool)>,
    /// changed since it was last listened to, and when
    changed: Option<f64>,
}

impl VolumeForm {
    /// `levels` are those already set, 1 being as recorded; `heard` counts the tracks from 0.
    pub fn new(source: PathBuf, names: Vec<String>, levels: &[f32], heard: &[usize]) -> Self {
        let level = |i: usize| f64::from(levels.get(i).copied().unwrap_or(1.0) * 100.0).round();
        let tracks = names.into_iter().enumerate().map(|(i, name)| (name, level(i), heard.contains(&i))).collect();
        VolumeForm { source, tracks, changed: None }
    }

    pub fn levels(&self) -> Vec<f32> {
        self.tracks.iter().map(|(_, percent, _)| (percent / 100.0) as f32).collect()
    }
}

#[derive(Debug, PartialEq)]
pub enum VolumeAction {
    Close,
    /// have it sound like this
    Hear,
    Play,
}

pub fn volume(ui: &mut Ui, form: &mut VolumeForm) -> Option<VolumeAction> {
    let now = ui.input(|i| i.time);
    let name = file_name(&form.source);
    let mut on_slider = false;
    let changed = form.tracks.iter().any(|(_, percent, _)| *percent != 100.0);
    let pressed = page(ui, "Track volume", Some((&name, "", T2)), |ui| {
        for (name, percent, heard) in &mut form.tracks {
            when(ui, *heard, |ui| {
                row(ui, name, COLUMN, |ui| {
                    ui.horizontal(|ui| {
                        let room = 48.0;
                        let width = ui.available_width() - room - GAP;
                        let slider = theme::slide(ui, name, percent, 0.0..=MOST, STEP, STEP, width);
                        if slider.changed() {
                            form.changed = Some(now);
                        }
                        on_slider |= slider.has_focus();
                        let (_, rect) = ui.allocate_space(vec2(ui.available_width(), ROW));
                        small_print(ui, rect.right_center(), &format!("{percent:.0}%"), if *heard { T1 } else { T3 });
                    });
                    let row = ui.min_rect();
                    if !*heard {
                        theme::tip(ui.interact(row, ui.scope_id().with("why"), Sense::hover()), "Not playing", "");
                    }
                })
            });
        }
        theme::muted(ui, "Applies to playback and exports");
        Foot::close(if changed { Aside::Button("Reset") } else { Aside::Nothing })
    });
    match pressed {
        Some(Pressed::Aside) => {
            form.tracks.iter_mut().for_each(|(_, percent, _)| *percent = 100.0);
            form.changed = None;
            return Some(VolumeAction::Hear);
        }
        Some(_) => return Some(VolumeAction::Close),
        None => {}
    }
    if let Some(since) = form.changed {
        // mpv starts its sound over with every change: not with each step of a drag
        if now - since >= HEARD || ui.input(|i| i.pointer.any_released()) {
            form.changed = None;
            return Some(VolumeAction::Hear);
        }
        ui.ctx().request_repaint_after(Duration::from_secs_f64(HEARD - (now - since)));
    }
    let free = on_slider || ui.memory(|m| m.focused()).is_none();
    (free && input::fresh(ui.ctx(), Key::Space)).then_some(VolumeAction::Play)
}
