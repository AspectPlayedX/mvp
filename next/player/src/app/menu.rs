//! The right-click menu. While a stretch is marked, it is about that stretch; before a clip is open, about the player.

use std::time::Duration;

use eframe::egui::containers::menu::{MenuConfig, SubMenu};
use eframe::egui::{self, pos2, Context, FocusDirection, Id, Key, Modifiers, Order, Popup, Response, SetOpenCommand, Ui, Vec2, ViewportCommand};

use super::{dialogs::Panel, jobs::Do, sound, Facts, Player};
use crate::chrome::{speed_text, TITLE};
use crate::input::{fresh, fresh_with};
use crate::motion;
use crate::mpv::Kind;
use crate::theme::{self, menu_item, menu_list, menu_more, menu_rule};

/// How near it comes to the edges of the window.
const EDGE: f32 = 4.0;
const SPEEDS: [f64; 5] = [0.25, 0.5, 1.0, 1.5, 2.0];

enum Choice {
    Trim,
    Cut,
    CutAndCopy,
    Export,
    Fit,
    Share,
    Recode,
    Copy,
    CopyFrame,
    /// something about a file, as the buttons in a toast do it
    Do(Do),
    Recycle,
    Hear(sound::Choice),
    Subtitles(Option<i64>),
    Speed(f64),
    Loop,
    OnTop,
    Open,
    Newest,
    Uploads,
    Shortcuts,
    Settings,
}

impl Player {
    pub(super) fn context_menu(&mut self, ctx: &Context, picture: &Response, f: &Facts) {
        // anywhere on the window's own surface: the picture, the controls, the start screen. The title strip has Windows' own
        let title = !f.fullscreen && f.pointer.is_some_and(|at| at.y < f.window.top() + TITLE);
        let right = self.panel.is_none()
            && ctx.input(|i| i.pointer.secondary_clicked())
            && f.pointer.is_some_and(|at| ctx.layer_id_at(at).is_none_or(|layer| layer.order == Order::Background));
        if let Some(at) = f.pointer.filter(|_| right && title) {
            Popup::close_all(ctx);
            self.native.system_menu(at);
        }
        let asked = right && !title;
        // the keyboard's own menu key, which closes it as well
        let key = self.panel.is_none() && (fresh(ctx, Key::Menu) || fresh_with(ctx, Modifiers::SHIFT, Key::F10));
        if asked || (key && !f.menu) {
            let top = pos2(f.window.center().x - theme::MENU_WIDTH / 2.0, f.window.top() + 24.0);
            self.menu_at = (f.pointer.unwrap_or(top), key);
            ctx.memory_mut(|m| m.focused().into_iter().for_each(|id| m.surrender_focus(id)));
        } else if key {
            Popup::close_all(ctx);
        } else if f.menu && self.menu_at.1 && ctx.memory(|m| m.focused()).is_none() && !ctx.input(|i| i.pointer.is_moving()) {
            // and its first line is lit
            ctx.memory_mut(|m| m.move_focus(FocusDirection::Down));
        }
        // all of it inside the window. Its size is known from its second frame on, and the first isn't shown
        let room = f.window.shrink(EDGE);
        let size = ctx.read_response(Popup::default_response_id(picture)).map_or(Vec2::ZERO, |r| r.rect.size());
        let popup = Popup::context_menu(picture)
            .at_position(self.menu_at.0.min(room.max - size).max(room.min))
            .open_memory((asked || (key && !f.menu)).then_some(SetOpenCommand::Bool(true)))
            .frame(theme::pane(self.glass(), theme::Pane::Raised).inner_margin(theme::MENU_MARGIN))
            .width(theme::MENU_WIDTH);
        // the frame around the rows, and what is left free around that
        let most = f.window.height() - 2.0 * (EDGE + 5.0);
        let shown = popup.show(|ui| menu_list(ui, most, |ui| self.menu_items(ui, most)));
        motion::ghost(ctx, Id::unique("menu-ghost"), shown.as_ref().map(|s| s.response.layer_id), 0.10);
        if let Some(choice) = shown.and_then(|s| s.inner) {
            self.choose(ctx, choice, f);
        }
    }

    fn menu_items(&mut self, ui: &mut Ui, most: f32) -> Option<Choice> {
        let now = self.transport.now();
        let trimming = self.trim.is_some();
        let mut choice = None;
        let mut item = |ui: &mut Ui, name: &str, key: &str, on: bool, what: Choice| {
            if menu_item(ui, name, key, on, true).clicked() {
                choice = Some(what);
            }
        };
        let config = || {
            let glass = self.glass();
            MenuConfig::new().submenu_gap(3.0).style(move |style: &mut egui::Style| theme::menu_style(style, glass))
        };

        let file = self.clip.as_ref().map(|c| c.path.clone());
        if now.loaded && trimming {
            item(ui, "Cut", "Enter", false, Choice::Cut);
            item(ui, "Cut and copy", "Ctrl+C", false, Choice::CutAndCopy);
            item(ui, "Export", "E", false, Choice::Export);
            menu_rule(ui);
            item(ui, "Copy frame", "Ctrl+Shift+C", false, Choice::CopyFrame);
            menu_rule(ui);
        } else if now.loaded {
            item(ui, "Trim", "T", false, Choice::Trim);
            item(ui, "Fit for Discord", "", false, Choice::Fit);
            item(ui, "Share", "", false, Choice::Share);
            item(ui, "Re-encode", "", false, Choice::Recode);
            menu_rule(ui);
            item(ui, "Copy", "Ctrl+C", false, Choice::Copy);
            item(ui, "Copy frame", "Ctrl+Shift+C", false, Choice::CopyFrame);
        }
        if let Some(file) = file.filter(|_| !trimming && (now.loaded || self.error.is_some())) {
            item(ui, "Show in folder", "", false, Choice::Do(Do::Show(file)));
            item(ui, "Recycle", "Delete", false, Choice::Recycle);
            if let Some(last) = &self.last_cut {
                let more = menu_more(ui, "Last cut", "");
                SubMenu::new().config(config()).show(ui, &more, |ui| {
                    menu_list(ui, most, |ui| {
                        item(ui, "Play", "", false, Choice::Do(Do::Play(last.file.clone())));
                        item(ui, "Copy", "", false, Choice::Do(Do::Copy(last.file.clone(), last.heard.clone())));
                        item(ui, "Fit for Discord", "", false, Choice::Do(Do::Fit(last.file.clone(), last.heard.clone())));
                        item(ui, "Show in folder", "", false, Choice::Do(Do::Show(last.file.clone())));
                        item(ui, "Finish", "", false, Choice::Do(Do::Finish { source: last.source.clone(), cut: last.file.clone() }));
                    })
                });
            }
            menu_rule(ui);
        }

        if now.loaded {
            let heard = self.clip.as_ref().map(|c| c.heard.clone()).unwrap_or_default();
            let audio = self.audio_choices();
            if audio.len() > 1 {
                let more = menu_more(ui, "Audio", audio.iter().find(|c| c.tracks == heard).map_or("", |c| c.name.as_str()));
                SubMenu::new().config(config()).show(ui, &more, |ui| {
                    menu_list(ui, most, |ui| {
                        for choice in audio {
                            let name = choice.name.clone();
                            item(ui, &name, "", choice.tracks == heard, Choice::Hear(choice));
                        }
                    })
                });
            }
            let state = self.transport.mpv.state();
            let subtitles: Vec<_> = state.tracks.iter().filter(|t| t.kind == Kind::Subtitle).collect();
            if !subtitles.is_empty() {
                let names = sound::names(subtitles.iter().copied());
                let chosen = subtitles.iter().position(|t| t.selected);
                let more = menu_more(ui, "Subtitles", chosen.map_or("Off", |i| names[i].as_str()));
                SubMenu::new().config(config()).show(ui, &more, |ui| {
                    menu_list(ui, most, |ui| {
                        item(ui, "Off", "", chosen.is_none(), Choice::Subtitles(None));
                        for (track, name) in subtitles.iter().zip(&names) {
                            item(ui, name, "", track.selected, Choice::Subtitles(Some(track.id)));
                        }
                    })
                });
            }
            let more = menu_more(ui, "Speed", &speed_text(now.speed));
            SubMenu::new().config(config()).show(ui, &more, |ui| {
                menu_list(ui, most, |ui| {
                    for speed in SPEEDS {
                        item(ui, &speed_text(speed), "", (speed - now.speed).abs() < 0.001, Choice::Speed(speed));
                    }
                })
            });
            item(ui, if trimming { "Loop selection" } else { "Loop" }, "", self.settings.loop_playback, Choice::Loop);
        }
        item(ui, "Always on top", "", self.on_top, Choice::OnTop);
        menu_rule(ui);
        item(ui, "Open", if trimming { "Ctrl+O" } else { "O" }, false, Choice::Open);
        if self.clip.is_some() || self.start.newest().is_some() {
            item(ui, "Newest clip", if trimming { "" } else { "N" }, false, Choice::Newest);
        }
        item(ui, "Uploads", "", false, Choice::Uploads);
        item(ui, "Shortcuts", "F1", false, Choice::Shortcuts);
        item(ui, "Settings", "", false, Choice::Settings);
        choice
    }

    fn choose(&mut self, ctx: &Context, choice: Choice, f: &Facts) {
        let now = self.transport.now();
        match choice {
            Choice::Trim => self.trim_rest(&now, f.now),
            Choice::Cut => self.cut(ctx, &now, f.now),
            Choice::CutAndCopy => self.cut_and_copy(ctx, &now, f.now),
            Choice::Export => self.export(ctx, &now, f.now),
            Choice::Fit => self.open_fit(ctx),
            Choice::Share => self.open_share(ctx),
            Choice::Recode => self.open_recode(ctx),
            Choice::Copy => self.copy_clip(ctx),
            Choice::CopyFrame => self.copy_frame(ctx),
            Choice::Do(what) => self.act(ctx, what),
            Choice::Recycle => self.recycle(ctx),
            Choice::Hear(choice) => self.hear_and_say(choice, f.now),
            Choice::Subtitles(id) => {
                let id = id.map_or("no".into(), |id| id.to_string());
                self.transport.mpv.set("sid", &id);
            }
            Choice::Speed(speed) => {
                self.transport.mpv.set_speed(speed);
                self.say(speed_text(speed), f.now);
            }
            Choice::Loop => self.toggle_loop(),
            Choice::OnTop => {
                self.on_top = !self.on_top;
                let level = if self.on_top { egui::WindowLevel::AlwaysOnTop } else { egui::WindowLevel::Normal };
                ctx.send_viewport_cmd(ViewportCommand::WindowLevel(level));
            }
            Choice::Open => self.pick_file(ctx),
            Choice::Newest => self.open_newest(ctx),
            Choice::Uploads => self.panel = Some(Panel::Uploads),
            Choice::Shortcuts => self.panel = Some(Panel::Shortcuts),
            Choice::Settings => self.panel = Some(Panel::Settings),
        }
        ctx.request_repaint_after(Duration::from_millis(1));
    }
}
