//! Mvp Settings: `mpv-player.exe --settings`, its own window with its own Start menu shortcut.
//! Everything the player remembers lives here, so the right-click menu keeps to what you do with a video.
//! Changes are saved at once; an open player picks them up on its own.

use std::time::SystemTime;

use eframe::egui::{self, pos2, Color32, Grid, Rect, RichText, Stroke, TextEdit, Ui, Vec2};
use recoder::{CodecKey, Container, ToolSource, Tools};

use crate::panels::{codec_combo, FIT_SIZES};
use crate::settings::Settings;
use crate::theme::{self, GOOD, MUTED, WARN};
use crate::upload::{Expiry, Host};

#[derive(Clone, Copy, PartialEq)]
enum Page {
    General,
    Trimming,
    Recode,
    Sharing,
    DefaultPlayer,
}

impl Page {
    const ALL: [Page; 5] = [Page::General, Page::Trimming, Page::Recode, Page::Sharing, Page::DefaultPlayer];

    fn title(self) -> &'static str {
        match self {
            Page::General => "General",
            Page::Trimming => "Trimming",
            Page::Recode => "Re-encode",
            Page::Sharing => "Discord & sharing",
            Page::DefaultPlayer => "Default player",
        }
    }
}

struct SettingsApp {
    settings: Settings,
    saved: Settings,
    /// when the settings file was last written, to notice the player changing it while this is open
    seen: Option<SystemTime>,
    page: Page,
    tools: Tools,
}

pub fn run() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_title("Mvp Settings").with_inner_size([660.0, 460.0]).with_min_inner_size([540.0, 360.0]),
        ..Default::default()
    };
    eframe::run_native(
        "Mvp Settings",
        options,
        Box::new(|cc| {
            // no video behind this window, so glass would only look grey
            theme::apply(&cc.egui_ctx, false);
            let settings = Settings::load();
            Ok(Box::new(SettingsApp { saved: settings.clone(), settings, seen: Settings::modified(), page: Page::General, tools: recoder::find_tools() }))
        }),
    )
}

impl eframe::App for SettingsApp {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        if Settings::modified() != self.seen {
            self.settings = Settings::load();
            self.saved = self.settings.clone();
            self.seen = Settings::modified();
        }

        let full = ui.max_rect();
        ui.painter().rect_filled(full, 0.0, theme::PANEL);
        let side = Rect::from_min_size(full.min, Vec2::new(170.0, full.height()));
        ui.painter().rect_filled(side, 0.0, Color32::from_gray(18));
        ui.painter().vline(side.right(), full.y_range(), egui::Stroke::new(1.0, Color32::from_gray(34)));

        let mut nav = ui.new_child(egui::UiBuilder::new().max_rect(side.shrink2(Vec2::new(10.0, 16.0))));
        for page in Page::ALL {
            let button = egui::Button::selectable(self.page == page, page.title()).min_size(Vec2::new(side.width() - 20.0, 28.0));
            if nav.add(button).clicked() {
                self.page = page;
            }
        }

        let main = Rect::from_min_max(egui::pos2(side.right() + 24.0, full.top() + 18.0), full.max - Vec2::new(20.0, 12.0));
        let mut body = ui.new_child(egui::UiBuilder::new().max_rect(main));
        egui::ScrollArea::vertical().auto_shrink(false).show(&mut body, |ui| {
            theme::title(ui, self.page.title());
            ui.add_space(8.0);
            match self.page {
                Page::General => self.general(ui),
                Page::Trimming => trimming(ui, &mut self.settings),
                Page::Recode => recode(ui, &mut self.settings),
                Page::Sharing => sharing(ui, &mut self.settings),
                Page::DefaultPlayer => default_player(ui),
            }
            ui.add_space(10.0);
            theme::muted(ui, "Saved as you go. An open player picks changes up right away.");
        });

        if self.settings != self.saved {
            self.settings.save();
            self.saved = self.settings.clone();
            self.seen = Settings::modified();
        }
    }
}

fn grid(id: &str) -> Grid {
    Grid::new(id).num_columns(2).spacing([24.0, 12.0]).min_col_width(150.0)
}

impl SettingsApp {
    fn general(&mut self, ui: &mut Ui) {
        let s = &mut self.settings;
        grid("general").show(ui, |ui| {
            ui.label("Look");
            theme::check(ui, &mut s.glass, "Glass menus and dialogs").on_hover_text("See-through smoked glass over the video. Off is the solid look.");
            ui.end_row();

            ui.label("Playback");
            theme::check(ui, &mut s.loop_playback, "Loop videos");
            ui.end_row();

            ui.label("ffmpeg");
            match (&self.tools.ffmpeg, self.tools.source) {
                (Some(path), source) => {
                    let from = if source == ToolSource::Bundled { "next to Mvp" } else { "installed" };
                    ui.label(RichText::new(format!("Found ({from})")).color(GOOD)).on_hover_text(path.to_string_lossy());
                }
                (None, _) => {
                    ui.label(RichText::new("Not found: trimming and re-encoding need it").color(WARN));
                }
            }
            ui.end_row();
        });
        ui.add_space(16.0);
        ui.label("Right-click menu in the player");
        ui.add_space(4.0);
        menu_preview(ui, &self.settings);
    }
}

/// The player's right-click menu as it looks with these settings, over a stand-in video so the glass has something to show.
/// shortcut: the items are listed again here; keep them in step with Player::context_menu.
fn menu_preview(ui: &mut Ui, s: &Settings) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(340.0, 270.0), egui::Sense::hover());
    let painter = ui.painter_at(rect);
    let mut mesh = egui::Mesh::default();
    let corners = [(rect.left_top(), (62, 108, 48)), (rect.right_top(), (201, 75, 138)), (rect.right_bottom(), (38, 66, 32)), (rect.left_bottom(), (122, 170, 80))];
    for (at, (r, g, b)) in corners {
        mesh.colored_vertex(at, Color32::from_rgb(r, g, b));
    }
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);
    painter.add(mesh);
    for i in 0..4 {
        let y = rect.top() + 50.0 + i as f32 * 60.0;
        painter.line_segment([pos2(rect.left(), y + 25.0), pos2(rect.right(), y - 25.0)], Stroke::new(3.0, Color32::from_white_alpha(190)));
    }

    let mut menu = ui.new_child(egui::UiBuilder::new().max_rect(Rect::from_min_size(rect.min + Vec2::new(26.0, 16.0), Vec2::new(200.0, 250.0))));
    // a picture, not a menu: nothing in it reacts, but it keeps full colour
    menu.visuals_mut().disabled_alpha = 1.0;
    menu.disable();
    theme::menu_frame(s.glass).show(&mut menu, |ui| {
        // as egui lays out real menus: full-width items with no button background until hovered
        ui.set_width(170.0);
        ui.with_layout(egui::Layout::top_down_justified(egui::Align::LEFT), |ui| menu_items(ui, s));
    });
}

fn menu_items(ui: &mut Ui, s: &Settings) {
    let w = &mut ui.visuals_mut().widgets;
    for state in [&mut w.inactive, &mut w.noninteractive] {
        state.bg_fill = Color32::TRANSPARENT;
        state.weak_bg_fill = Color32::TRANSPARENT;
    }
    {
        theme::menu_spacing(ui);
        ui.add(theme::menu_item("Trim…").shortcut_text("T"));
        ui.add(theme::menu_item("Re-encode…"));
        theme::menu_separator(ui);
        ui.add(theme::menu_item("Fit for Discord…"));
        ui.add(theme::menu_item("Share…"));
        ui.add(theme::menu_item("Uploads…"));
        theme::menu_separator(ui);
        ui.add(theme::menu_item("Open…").shortcut_text("O"));
        theme::menu_check(ui, &mut s.loop_playback.clone(), "Loop");
        theme::menu_check(ui, &mut false, "Always on top");
    }
}

fn trimming(ui: &mut Ui, s: &mut Settings) {
    grid("trimming").show(ui, |ui| {
        ui.label("Start");
        theme::check(ui, &mut s.exact_cut, "Exact frame")
            .on_hover_text("Re-encodes the second or so up to the next keyframe; the rest is copied losslessly. H.264 and H.265 only.");
        ui.end_row();

        ui.label("Format");
        let label = |c: Container| match c {
            Container::Same => "Same as the video",
            Container::Mp4 => "mp4",
            Container::Mkv => "mkv",
            Container::Mov => "mov",
        };
        egui::ComboBox::from_id_salt("container").selected_text(label(s.container)).width(200.0).show_ui(ui, |ui| {
            for c in Container::ALL {
                ui.selectable_value(&mut s.container, c, label(c));
            }
        });
        ui.end_row();

        ui.label("Save to");
        ui.horizontal(|ui| {
            let shown = s.export_folder.as_ref().map_or("Next to the video".into(), |f| f.to_string_lossy().into_owned());
            ui.label(&shown);
            if ui.small_button("Change…").clicked() {
                if let Some(picked) = rfd::FileDialog::new().pick_folder() {
                    s.export_folder = Some(picked);
                }
            }
            if s.export_folder.is_some() && ui.small_button("×").on_hover_text("Back to next to the video").clicked() {
                s.export_folder = None;
            }
        });
        ui.end_row();

        ui.label("Existing files");
        theme::check(ui, &mut s.overwrite, "Replace them");
        ui.end_row();

        ui.label("After a trim");
        ui.vertical(|ui| {
            theme::check(ui, &mut s.trash_original, "Move the original to the Recycle Bin");
            ui.add_enabled_ui(s.trash_original, |ui| {
                ui.indent("delete", |ui| theme::check(ui, &mut s.delete_if_trash_fails, "Delete it if the Recycle Bin can't take it"));
            });
            theme::check(ui, &mut s.convert_after_export, "Re-encode the clip (settings under Re-encode)");
        });
        ui.end_row();
    });
}

fn recode(ui: &mut Ui, s: &mut Settings) {
    grid("recode").show(ui, |ui| {
        ui.label("Codec");
        codec_combo(ui, "codec", &mut s.codec);
        ui.end_row();

        ui.label("Quality");
        ui.horizontal(|ui| {
            ui.spacing_mut().slider_width = 140.0;
            ui.add(egui::Slider::new(&mut s.quality, 0..=100).show_value(false));
            theme::muted(ui, recoder::quality_word(s.quality));
        });
        ui.end_row();

        ui.label("Hardware");
        theme::check(ui, &mut s.hardware, "Use the graphics card when it can");
        ui.end_row();

        ui.label("Original");
        theme::check(ui, &mut s.replace_original, "Replace it with the re-encoded file");
        ui.end_row();
    });
    if s.codec == CodecKey::Av1 {
        theme::muted(ui, "AV1 makes the smallest files but is the slowest to encode.");
    }
}

fn sharing(ui: &mut Ui, s: &mut Settings) {
    grid("sharing").show(ui, |ui| {
        ui.label("Fit for Discord");
        ui.vertical(|ui| {
            for (mb, what) in FIT_SIZES {
                ui.horizontal(|ui| {
                    ui.radio_value(&mut s.fit_mb, mb, format!("{mb} MB"));
                    theme::muted(ui, what);
                });
            }
        });
        ui.end_row();

        ui.label("");
        theme::check(ui, &mut s.fit_fast, "Use the graphics card (faster, a little softer)");
        ui.end_row();

        if s.fit_height.is_some() || s.fit_fps.is_some() {
            ui.label("");
            if ui.button("Reset resolution and frame rate to Auto").clicked() {
                s.fit_height = None;
                s.fit_fps = None;
            }
            ui.end_row();
        }

        ui.label("Share to");
        let expiry = match s.share_host {
            Host::Litterbox(e) => e,
            Host::Catbox => Expiry::Day,
        };
        ui.vertical(|ui| {
            ui.horizontal(|ui| {
                ui.radio_value(&mut s.share_host, Host::Catbox, "Catbox");
                theme::muted(ui, "permanent");
            });
            ui.horizontal(|ui| {
                let litter = matches!(s.share_host, Host::Litterbox(_));
                if ui.radio(litter, "Litterbox").clicked() && !litter {
                    s.share_host = Host::Litterbox(expiry);
                }
                theme::muted(ui, "expires after");
                ui.add_enabled_ui(litter, |ui| {
                    let mut chosen = expiry;
                    egui::ComboBox::from_id_salt("expiry").selected_text(chosen.label()).width(90.0).show_ui(ui, |ui| {
                        for e in Expiry::ALL {
                            ui.selectable_value(&mut chosen, e, e.label());
                        }
                    });
                    if litter && chosen != expiry {
                        s.share_host = Host::Litterbox(chosen);
                    }
                });
            });
        });
        ui.end_row();

        ui.label("");
        theme::check(ui, &mut s.share_fit_first, "Shrink under 100 MB first, so Discord shows a player");
        ui.end_row();

        ui.label("Catbox userhash");
        ui.add(TextEdit::singleline(&mut s.catbox_userhash).password(true).desired_width(240.0).hint_text("optional"))
            .on_hover_text("From your Catbox account; lets Mvp delete your uploads later.");
        ui.end_row();
    });
    s.catbox_userhash.retain(|c| c.is_ascii_alphanumeric());
}

fn default_player(ui: &mut Ui) {
    ui.label("Windows only lets you pick the default player yourself. Mvp is listed there once it's installed.");
    ui.add_space(6.0);
    if theme::primary(ui, "Open Default apps", true).clicked() {
        // a fixed Settings page, opened the way Explorer opens any ms-settings link
        let _ = std::process::Command::new("explorer").arg("ms-settings:defaultapps?registeredAppUser=mvp").spawn();
    }
    ui.add_space(6.0);
    ui.label(RichText::new("Then click “Set default” under Mvp.").color(MUTED));
}
