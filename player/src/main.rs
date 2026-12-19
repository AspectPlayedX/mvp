//! The player window: video only, with a title strip and a floating control pill that fade in on mouse movement.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod mpv;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use eframe::egui::{
    self, Align2, Color32, CursorIcon, FontId, Id, Key, Pos2, Rect, ResizeDirection, Response, Sense, Shape, Stroke,
    StrokeKind, Ui, Vec2, ViewportCommand,
};

/// Seconds without input before the controls fade out during playback.
const HIDE_AFTER: f64 = 1.5;
/// Width of the invisible resize border around the borderless window.
const EDGE: f32 = 6.0;
const TOP_BAR: f32 = 36.0;

fn main() -> eframe::Result {
    let file = std::env::args_os().nth(1).map(PathBuf::from);
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Mpv")
            .with_inner_size([960.0, 540.0])
            .with_min_inner_size([360.0, 220.0])
            .with_decorations(false)
            .with_drag_and_drop(true),
        ..Default::default()
    };
    eframe::run_native("Mpv", options, Box::new(|cc| Ok(Box::new(Player::new(cc, file)?))))
}

struct Player {
    mpv: mpv::Mpv,
    title: String,
    loaded: bool,
    error: Option<String>,
    last_activity: f64,
    last_pointer: Option<Pos2>,
    over_controls: bool,
    /// seek-bar position while it is being dragged, 0-1
    scrub: Option<f64>,
}

impl Player {
    fn new(cc: &eframe::CreationContext<'_>, file: Option<PathBuf>) -> Result<Self, String> {
        let mut player = Player {
            mpv: mpv::Mpv::new(&cc.egui_ctx)?,
            title: "Mpv".into(),
            loaded: false,
            error: None,
            last_activity: 0.0,
            last_pointer: None,
            over_controls: false,
            scrub: None,
        };
        if let Some(file) = file {
            player.open(&file);
        }
        Ok(player)
    }

    fn open(&mut self, path: &Path) {
        self.error = None;
        self.mpv.command(&["loadfile", &path.to_string_lossy()]);
        self.mpv.set_flag("pause", false);
    }

    fn open_dialog(&mut self) {
        let video: Vec<&str> = recoder::VIDEO_SUFFIXES.iter().map(|s| &s[1..]).collect();
        if let Some(path) = rfd::FileDialog::new().add_filter("Videos", &video).add_filter("All files", &["*"]).pick_file() {
            self.open(&path);
        }
    }

    fn shortcuts(&mut self, ctx: &egui::Context, paused: bool, volume: f64, muted: bool, fullscreen: bool) {
        let pressed = |key| ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, key));
        if pressed(Key::Space) || pressed(Key::K) {
            self.mpv.set_flag("pause", !paused);
        }
        if pressed(Key::ArrowRight) {
            self.mpv.command(&["seek", "5"]);
        }
        if pressed(Key::ArrowLeft) {
            self.mpv.command(&["seek", "-5"]);
        }
        if pressed(Key::ArrowUp) {
            self.mpv.set_f64("volume", (volume + 5.0).min(100.0));
        }
        if pressed(Key::ArrowDown) {
            self.mpv.set_f64("volume", (volume - 5.0).max(0.0));
        }
        if pressed(Key::M) {
            self.mpv.set_flag("mute", !muted);
        }
        if pressed(Key::F) || pressed(Key::Enter) {
            ctx.send_viewport_cmd(ViewportCommand::Fullscreen(!fullscreen));
        }
        if fullscreen && pressed(Key::Escape) {
            ctx.send_viewport_cmd(ViewportCommand::Fullscreen(false));
        }
        if pressed(Key::O) {
            self.open_dialog();
        }
    }
}

impl eframe::App for Player {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0, 0.0, 0.0, 1.0]
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.mpv.free_renderer();
    }

    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        for event in self.mpv.events() {
            match event {
                mpv::Event::FileLoaded => {
                    self.loaded = true;
                    self.error = None;
                }
                mpv::Event::Failed(message) => {
                    self.loaded = false;
                    self.error = Some(message);
                }
            }
        }
        if let Some(path) = ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).find(|p| !p.as_os_str().is_empty())) {
            self.open(&path);
        }

        let title = self.mpv.get_string("media-title").filter(|_| self.loaded).unwrap_or_else(|| "Mpv".into());
        if title != self.title {
            ctx.send_viewport_cmd(ViewportCommand::Title(title.clone()));
            self.title = title;
        }

        let paused = self.mpv.get_flag("pause");
        let position = self.mpv.get_f64("time-pos").unwrap_or(0.0);
        let duration = self.mpv.get_f64("duration").unwrap_or(0.0);
        let volume = self.mpv.get_f64("volume").unwrap_or(100.0);
        let muted = self.mpv.get_flag("mute");
        let (fullscreen, maximized) =
            ctx.input(|i| (i.viewport().fullscreen.unwrap_or(false), i.viewport().maximized.unwrap_or(false)));

        self.shortcuts(&ctx, paused, volume, muted, fullscreen);

        let wheel: f32 = ctx.input(|i| i.raw.events.iter().filter_map(|e| match e { egui::Event::MouseWheel { delta, .. } => Some(delta.y), _ => None }).sum());
        if wheel != 0.0 {
            self.mpv.set_f64("volume", (volume + 5.0 * wheel.signum() as f64).clamp(0.0, 100.0));
        }

        let now = ctx.input(|i| i.time);
        let pointer = ctx.input(|i| i.pointer.hover_pos());
        let input_seen = ctx.input(|i| i.pointer.any_down() || !i.keys_down.is_empty());
        if pointer != self.last_pointer || input_seen || wheel != 0.0 {
            self.last_activity = now;
            self.last_pointer = pointer;
        }

        let rect = ui.max_rect();

        // the video, drawn by mpv straight into the window's framebuffer
        let renderer = self.mpv.renderer();
        ui.painter().add(egui::PaintCallback {
            rect,
            callback: Arc::new(egui_glow::CallbackFn::new(move |info, _painter| {
                let [w, h] = info.screen_size_px;
                renderer.draw(w as i32, h as i32);
            })),
        });

        let idle_for = now - self.last_activity;
        let visible = !self.loaded || paused || self.scrub.is_some() || self.over_controls || idle_for < HIDE_AFTER;
        let alpha = ctx.animate_bool_with_time(Id::unique("chrome"), visible, 0.18);
        if visible && self.loaded && !paused {
            ctx.request_repaint_after(Duration::from_secs_f64((HIDE_AFTER - idle_for).max(0.05)));
        }

        // the whole window: drag to move, double-click for fullscreen, click to pause
        let background = ui.interact(rect, Id::unique("video"), Sense::click_and_drag());
        let resize = if fullscreen || maximized || !visible { None } else { pointer.and_then(|p| edge_at(rect, p)) };
        if let Some(direction) = resize {
            ctx.set_cursor_icon(resize_cursor(direction));
            if ctx.input(|i| i.pointer.primary_pressed()) {
                ctx.send_viewport_cmd(ViewportCommand::BeginResize(direction));
            }
        } else if background.drag_started() && !fullscreen {
            ctx.send_viewport_cmd(ViewportCommand::StartDrag);
        }
        if background.double_clicked() {
            ctx.send_viewport_cmd(ViewportCommand::Fullscreen(!fullscreen));
            // the first click of the pair already toggled pause; undo it
            if self.loaded {
                self.mpv.set_flag("pause", !paused);
            }
        } else if background.clicked() && self.loaded {
            self.mpv.set_flag("pause", !paused);
        }

        if !self.loaded {
            let painter = ui.painter();
            painter.text(rect.center(), Align2::CENTER_CENTER, "Drop a video or press O", FontId::proportional(16.0), Color32::from_gray(150));
            if let Some(error) = &self.error {
                let at = rect.center() + Vec2::new(0.0, 26.0);
                painter.text(at, Align2::CENTER_CENTER, format!("Couldn't play that file: {error}"), FontId::proportional(13.0), Color32::from_rgb(240, 149, 149));
            }
        }

        if alpha <= 0.0 {
            ctx.set_cursor_icon(CursorIcon::None);
            self.over_controls = false;
            return;
        }

        let top = Rect::from_min_size(rect.min, Vec2::new(rect.width(), TOP_BAR));
        let pill = Rect::from_min_max(Pos2::new(rect.left() + 12.0, rect.bottom() - 68.0), Pos2::new(rect.right() - 12.0, rect.bottom() - 12.0));
        self.over_controls = pointer.is_some_and(|p| top.contains(p) || pill.contains(p));

        self.top_bar(ui, top, alpha, maximized, fullscreen);
        self.control_pill(ui, pill, alpha, Playback { paused, position, duration, volume, muted, fullscreen });
    }
}

struct Playback {
    paused: bool,
    position: f64,
    duration: f64,
    volume: f64,
    muted: bool,
    fullscreen: bool,
}

impl Player {
    fn top_bar(&mut self, ui: &mut Ui, top: Rect, alpha: f32, maximized: bool, fullscreen: bool) {
        let ctx = ui.ctx().clone();
        let fg = foreground(alpha);
        ui.painter().rect_filled(top, 0.0, Color32::from_black_alpha((120.0 * alpha) as u8));

        let button = Vec2::new(44.0, TOP_BAR);
        let close = Rect::from_min_size(Pos2::new(top.right() - button.x, top.top()), button);
        let max = close.translate(Vec2::new(-button.x, 0.0));
        let min = max.translate(Vec2::new(-button.x, 0.0));

        let title_area = Rect::from_min_max(top.min + Vec2::new(14.0, 0.0), Pos2::new(min.left() - 8.0, top.bottom()));
        ui.painter().with_clip_rect(title_area).text(
            title_area.left_center(),
            Align2::LEFT_CENTER,
            &self.title,
            FontId::proportional(13.0),
            fg,
        );

        if fullscreen {
            return;
        }
        let close_response = ui.interact(close, Id::unique("close"), Sense::click());
        if close_response.hovered() {
            ui.painter().rect_filled(close, 0.0, Color32::from_rgb(196, 43, 28).gamma_multiply(alpha));
        }
        label(&close_response, "Close");
        let c = close.center();
        let s = 5.0;
        let stroke = Stroke::new(1.2, fg);
        ui.painter().line_segment([c - Vec2::splat(s), c + Vec2::splat(s)], stroke);
        ui.painter().line_segment([c + Vec2::new(-s, s), c + Vec2::new(s, -s)], stroke);
        if close_response.clicked() {
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }

        let max_label = if maximized { "Restore" } else { "Maximize" };
        if icon_button(ui, max, "maximize", max_label, alpha, 0.0).clicked() {
            ctx.send_viewport_cmd(ViewportCommand::Maximized(!maximized));
        }
        let box_rect = Rect::from_center_size(max.center(), Vec2::splat(9.0));
        if maximized {
            let back = box_rect.translate(Vec2::new(2.0, -2.0));
            ui.painter().line_segment([back.left_top(), back.right_top()], stroke);
            ui.painter().line_segment([back.right_top(), back.right_bottom()], stroke);
            ui.painter().rect_stroke(box_rect.translate(Vec2::new(-1.0, 1.0)), 0.0, stroke, StrokeKind::Inside);
        } else {
            ui.painter().rect_stroke(box_rect, 0.0, stroke, StrokeKind::Inside);
        }

        if icon_button(ui, min, "minimize", "Minimize", alpha, 0.0).clicked() {
            ctx.send_viewport_cmd(ViewportCommand::Minimized(true));
        }
        let m = min.center();
        ui.painter().line_segment([m - Vec2::new(5.0, 0.0), m + Vec2::new(5.0, 0.0)], stroke);
    }

    fn control_pill(&mut self, ui: &mut Ui, pill: Rect, alpha: f32, p: Playback) {
        let ctx = ui.ctx().clone();
        let fg = foreground(alpha);
        let painter = ui.painter().clone();
        painter.rect_filled(pill, 10.0, Color32::from_rgba_unmultiplied(24, 24, 24, (225.0 * alpha) as u8));

        // seek bar
        let track = Rect::from_min_max(Pos2::new(pill.left() + 14.0, pill.top() + 14.0), Pos2::new(pill.right() - 14.0, pill.top() + 18.0));
        let seek = ui.interact(track.expand2(Vec2::new(6.0, 9.0)), Id::unique("seek"), Sense::click_and_drag());
        let fraction_at = |x: f32| f64::from(((x - track.left()) / track.width()).clamp(0.0, 1.0));
        if p.duration > 0.0 {
            if seek.is_pointer_button_down_on() {
                if let Some(at) = seek.interact_pointer_pos() {
                    let f = fraction_at(at.x);
                    if self.scrub != Some(f) {
                        self.scrub = Some(f);
                        self.mpv.command(&["seek", &(f * 100.0).to_string(), "absolute-percent+keyframes"]);
                    }
                }
            }
            if seek.drag_stopped() || seek.clicked() {
                if let Some(f) = seek.interact_pointer_pos().map(|at| fraction_at(at.x)).or(self.scrub) {
                    self.mpv.command(&["seek", &(f * 100.0).to_string(), "absolute-percent+exact"]);
                }
                self.scrub = None;
            }
        }
        let shown = self.scrub.unwrap_or(if p.duration > 0.0 { p.position / p.duration } else { 0.0 }).clamp(0.0, 1.0);
        seek.widget_info(|| egui::WidgetInfo::slider(true, shown * 100.0, "Seek"));
        let active = seek.hovered() || self.scrub.is_some();
        let bar = if active { track.expand2(Vec2::new(0.0, 1.0)) } else { track };
        painter.rect_filled(bar, 2.0, Color32::from_gray(70).gamma_multiply(alpha));
        let filled_x = bar.left() + bar.width() * shown as f32;
        painter.rect_filled(Rect::from_min_max(bar.min, Pos2::new(filled_x, bar.bottom())), 2.0, fg);
        if active {
            painter.circle_filled(Pos2::new(filled_x, bar.center().y), 6.0, fg);
            if let (Some(hover), true) = (seek.hover_pos(), p.duration > 0.0) {
                let at = Pos2::new(hover.x.clamp(track.left() + 20.0, track.right() - 20.0), track.top() - 14.0);
                painter.text(at, Align2::CENTER_CENTER, fmt_time(fraction_at(hover.x) * p.duration), FontId::proportional(12.0), fg);
            }
        }

        // buttons row
        let y = pill.bottom() - 19.0;
        let size = Vec2::splat(30.0);
        let stroke = Stroke::new(1.5, fg);

        let play = Rect::from_center_size(Pos2::new(pill.left() + 28.0, y), size);
        let play_label = if p.paused { "Play (Space)" } else { "Pause (Space)" };
        if icon_button(ui, play, "play", play_label, alpha, 6.0).clicked() {
            self.mpv.set_flag("pause", !p.paused);
        }
        let c = play.center();
        if p.paused {
            painter.add(Shape::convex_polygon(vec![c + Vec2::new(-4.0, -7.0), c + Vec2::new(7.0, 0.0), c + Vec2::new(-4.0, 7.0)], fg, Stroke::NONE));
        } else {
            painter.rect_filled(Rect::from_center_size(c - Vec2::new(4.0, 0.0), Vec2::new(3.5, 13.0)), 1.0, fg);
            painter.rect_filled(Rect::from_center_size(c + Vec2::new(4.0, 0.0), Vec2::new(3.5, 13.0)), 1.0, fg);
        }

        let time = format!("{} / {}", fmt_time(p.position), fmt_time(p.duration));
        painter.text(Pos2::new(play.right() + 8.0, y), Align2::LEFT_CENTER, time, FontId::proportional(13.0), fg);

        let full = Rect::from_center_size(Pos2::new(pill.right() - 28.0, y), size);
        let full_label = if p.fullscreen { "Exit fullscreen (F)" } else { "Fullscreen (F)" };
        if icon_button(ui, full, "fullscreen", full_label, alpha, 6.0).clicked() {
            ctx.send_viewport_cmd(ViewportCommand::Fullscreen(!p.fullscreen));
        }
        let f = Rect::from_center_size(full.center(), Vec2::splat(12.0));
        for (corner, dx, dy) in [(f.left_top(), 1.0, 1.0), (f.right_top(), -1.0, 1.0), (f.left_bottom(), 1.0, -1.0), (f.right_bottom(), -1.0, -1.0)] {
            painter.line_segment([corner, corner + Vec2::new(4.0 * dx, 0.0)], stroke);
            painter.line_segment([corner, corner + Vec2::new(0.0, 4.0 * dy)], stroke);
        }

        // volume: slider, with a mute button to its left
        let slider = Rect::from_min_max(Pos2::new(full.left() - 82.0, y - 2.0), Pos2::new(full.left() - 10.0, y + 2.0));
        let volume_response = ui.interact(slider.expand2(Vec2::new(4.0, 10.0)), Id::unique("volume"), Sense::click_and_drag());
        if volume_response.is_pointer_button_down_on() {
            if let Some(at) = volume_response.interact_pointer_pos() {
                let v = ((at.x - slider.left()) / slider.width()).clamp(0.0, 1.0) as f64 * 100.0;
                self.mpv.set_f64("volume", v.round());
                if p.muted {
                    self.mpv.set_flag("mute", false);
                }
            }
        }
        volume_response.widget_info(|| egui::WidgetInfo::slider(true, p.volume, "Volume"));
        let level = if p.muted { 0.0 } else { (p.volume / 100.0) as f32 };
        painter.rect_filled(slider, 2.0, Color32::from_gray(70).gamma_multiply(alpha));
        painter.rect_filled(Rect::from_min_max(slider.min, Pos2::new(slider.left() + slider.width() * level, slider.bottom())), 2.0, fg);

        let speaker = Rect::from_center_size(Pos2::new(slider.left() - 20.0, y), size);
        let mute_label = if p.muted { "Unmute (M)" } else { "Mute (M)" };
        if icon_button(ui, speaker, "mute", mute_label, alpha, 6.0).clicked() {
            self.mpv.set_flag("mute", !p.muted);
        }
        let s = speaker.center() - Vec2::new(3.0, 0.0);
        painter.add(Shape::convex_polygon(
            vec![s + Vec2::new(-5.0, -2.5), s + Vec2::new(-2.0, -2.5), s + Vec2::new(2.5, -6.0), s + Vec2::new(2.5, 6.0), s + Vec2::new(-2.0, 2.5), s + Vec2::new(-5.0, 2.5)],
            fg,
            Stroke::NONE,
        ));
        if p.muted || p.volume <= 0.0 {
            painter.line_segment([s + Vec2::new(5.0, -3.0), s + Vec2::new(10.0, 3.0)], stroke);
            painter.line_segment([s + Vec2::new(5.0, 3.0), s + Vec2::new(10.0, -3.0)], stroke);
        } else {
            painter.line_segment([s + Vec2::new(5.5, -2.5), s + Vec2::new(5.5, 2.5)], stroke);
            if p.volume > 50.0 {
                painter.line_segment([s + Vec2::new(8.5, -4.5), s + Vec2::new(8.5, 4.5)], stroke);
            }
        }
    }
}

fn foreground(alpha: f32) -> Color32 {
    Color32::from_gray(236).gamma_multiply(alpha)
}

fn label(response: &Response, text: &str) {
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, text));
}

/// A clickable area with a hover highlight, a tooltip and a screen-reader label. The caller paints the icon.
fn icon_button(ui: &Ui, rect: Rect, id: &str, text: &str, alpha: f32, rounding: f32) -> Response {
    let response = ui.interact(rect, Id::unique(id), Sense::click());
    if response.hovered() {
        ui.painter().rect_filled(rect, rounding, Color32::from_white_alpha((30.0 * alpha) as u8));
    }
    label(&response, text);
    response.on_hover_text(text)
}

fn fmt_time(seconds: f64) -> String {
    let s = seconds.max(0.0) as u64;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s % 3600 / 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

fn edge_at(window: Rect, p: Pos2) -> Option<ResizeDirection> {
    use ResizeDirection::*;
    let left = p.x - window.left() < EDGE;
    let right = window.right() - p.x < EDGE;
    let top = p.y - window.top() < EDGE;
    let bottom = window.bottom() - p.y < EDGE;
    Some(match (left, right, top, bottom) {
        (true, _, true, _) => NorthWest,
        (_, true, true, _) => NorthEast,
        (true, _, _, true) => SouthWest,
        (_, true, _, true) => SouthEast,
        (true, ..) => West,
        (_, true, ..) => East,
        (_, _, true, _) => North,
        (_, _, _, true) => South,
        _ => return None,
    })
}

fn resize_cursor(direction: ResizeDirection) -> CursorIcon {
    use ResizeDirection::*;
    match direction {
        North | South => CursorIcon::ResizeVertical,
        East | West => CursorIcon::ResizeHorizontal,
        NorthWest | SouthEast => CursorIcon::ResizeNwSe,
        NorthEast | SouthWest => CursorIcon::ResizeNeSw,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_times() {
        assert_eq!(fmt_time(0.0), "0:00");
        assert_eq!(fmt_time(252.9), "4:12");
        assert_eq!(fmt_time(3723.0), "1:02:03");
        assert_eq!(fmt_time(-3.0), "0:00");
    }

    #[test]
    fn finds_resize_edges() {
        let w = Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 450.0));
        assert_eq!(edge_at(w, Pos2::new(400.0, 200.0)), None);
        assert_eq!(edge_at(w, Pos2::new(2.0, 200.0)), Some(ResizeDirection::West));
        assert_eq!(edge_at(w, Pos2::new(798.0, 448.0)), Some(ResizeDirection::SouthEast));
        assert_eq!(edge_at(w, Pos2::new(400.0, 1.0)), Some(ResizeDirection::North));
        assert_eq!(edge_at(w, Pos2::new(1.0, 1.0)), Some(ResizeDirection::NorthWest));
    }
}
