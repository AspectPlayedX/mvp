//! The look of everything that isn't the picture. A dark cutting room: panels are dark glass lit by the clip behind
//! them, and nothing has a colour of its own except the yellow that marks the cut.

use std::f32::consts::TAU;
use std::ops::RangeInclusive;
use std::sync::Arc;

use eframe::egui::epaint::shape_transform::adjust_colors;
use eframe::egui::epaint::{ClippedShape, TextShape};
use eframe::egui::epaint::text::{FontData, FontDefinitions, FontInsert, FontPriority, InsertFontFamily};
#[cfg(windows)]
use eframe::egui::epaint::text::{FontTweak, VariationCoords};
use eframe::egui::{
    self, pos2, vec2, Align2, Color32, Context, CornerRadius, FontFamily, FontId, Frame, Id, Margin, Painter, Popup, Pos2, Rect, Response,
    Role, Sense, Shape, Stroke, StrokeKind, TextStyle, Ui, Vec2, WidgetInfo,
};

use crate::icons;

/// The start screen.
pub const PAGE: Color32 = Color32::from_rgb(11, 12, 14);
/// Dialogs: what their glass is made of, and all there is to the solid look.
pub const DIALOG: Color32 = Color32::from_rgb(23, 24, 27);
/// Menus, toasts, lists: one step nearer.
pub const RAISED: Color32 = Color32::from_rgb(29, 30, 34);
pub const T1: Color32 = Color32::from_rgb(237, 238, 240);
pub const T2: Color32 = Color32::from_rgb(184, 188, 195);
/// For the page of the start screen.
pub const QUIET: Color32 = Color32::from_rgb(150, 154, 161);
/// Hints and what can't be used now. Too dark for menus over a bright picture.
pub const T3: Color32 = Color32::from_rgb(138, 142, 149);
/// Text on something light or yellow.
pub const INK: Color32 = Color32::from_rgb(17, 18, 21);
/// The cut, and the player's own mark.
pub const MARKER: Color32 = Color32::from_rgb(248, 209, 79);
pub const WARN: Color32 = Color32::from_rgb(242, 165, 107);
pub const ERROR: Color32 = Color32::from_rgb(245, 139, 136);
pub const CLOSE: Color32 = Color32::from_rgb(196, 43, 28);

/// Glass before its shader is ready, and where there is none: a flat dark tint.
pub const GLASS: Color32 = Color32::from_rgba_premultiplied(20, 21, 24, 218);
/// Tells `Scene::glaze` which frames are glass: a width of line that nothing else has.
/// On the grid of 1/32 point that egui lays things out on.
pub const GLASS_EDGE: f32 = 1.0 + 1.0 / 32.0;
/// The same for glass that lies over other glass: lists in dialogs, and tooltips. It is darker, and set off by that.
pub const DEEP_EDGE: f32 = 1.0 + 2.0 / 32.0;

/// White laid over whatever is behind: the one way a surface gets lighter, so glass and solid work alike.
pub fn veil(percent: f32) -> Color32 {
    Color32::from_white_alpha((percent * 2.55).round() as u8)
}

pub fn shade(percent: f32) -> Color32 {
    Color32::from_black_alpha((percent * 2.55).round() as u8)
}

pub fn text(size: f32) -> FontId {
    FontId::new(size, FontFamily::Proportional)
}

pub fn strong(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("strong".into()))
}

pub fn heading() -> FontId {
    FontId::new(18.0, FontFamily::Name("title".into()))
}

/// Segoe UI Variable, with real weights; on Windows 10 its older sister with the same proportions.
#[cfg(windows)]
fn faces() -> Option<[FontData; 3]> {
    let dir = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into()) + "\\Fonts\\";
    let read = |name: &str| std::fs::read(format!("{dir}{name}")).ok().map(FontData::from_owned);
    // egui centres a line by its ascent and descent, which leaves capitals low by this much
    let tweak = |coords| FontTweak { y_offset_factor: -0.064, coords, ..Default::default() };
    let at = |weight: f32, size: f32| VariationCoords::new([(b"wght", weight), (b"opsz", size)]);
    if let Some(font) = read("SegUIVar.ttf") {
        // clones share the bytes
        Some([font.clone().tweak(tweak(at(400.0, 9.75))), font.clone().tweak(tweak(at(600.0, 9.75))), font.tweak(tweak(at(600.0, 13.5)))])
    } else if let (Some(regular), Some(bold)) = (read("segoeui.ttf"), read("seguisb.ttf")) {
        let plain = || tweak(VariationCoords::default());
        Some([regular.tweak(plain()), bold.clone().tweak(plain()), bold.tweak(plain())])
    } else {
        None
    }
}

#[cfg(not(windows))]
use crate::fonts::faces;

fn install_fonts(ctx: &Context) {
    let Some(faces) = faces() else {
        // a family that isn't there would panic when asked for
        let mut fonts = FontDefinitions::default();
        let usual = fonts.families[&FontFamily::Proportional].clone();
        for name in ["strong", "title"] {
            fonts.families.insert(FontFamily::Name(name.into()), usual.clone());
        }
        return ctx.set_fonts(fonts);
    };
    let mut fonts = FontDefinitions::default();
    let usual = fonts.families[&FontFamily::Proportional].clone();
    for (name, face) in ["ui", "strong", "title"].into_iter().zip(faces) {
        fonts.font_data.insert(name.into(), Arc::new(face));
        let family = if name == "ui" { FontFamily::Proportional } else { FontFamily::Name(name.into()) };
        fonts.families.insert(family, std::iter::once(name.to_string()).chain(usual.iter().cloned()).collect());
    }
    ctx.set_fonts(fonts);
    ctx.add_font_provider(Arc::new(OtherScripts));
}

/// The system's fonts for scripts the interface's own doesn't have, read the first time a file name needs one.
struct OtherScripts;

impl egui::FontProvider for OtherScripts {
    fn font_for(&self, request: &egui::FallbackRequest<'_>) -> Option<FontInsert> {
        let (name, data) = with_letter(request.cluster.chars().next()?)?;
        let families = vec![InsertFontFamily { family: request.family.clone(), priority: FontPriority::Lowest }];
        Some(FontInsert { name, data, families })
    }
}

#[cfg(not(windows))]
fn with_letter(letter: char) -> Option<(String, FontData)> {
    // small pictures there are in colour, which egui can't draw: it has some of its own
    if matches!(letter as u32, 0x2100..=0x2BFF | 0x1F000..=0x1FAFF) { None } else { crate::fonts::with_letter(letter) }
}

#[cfg(windows)]
fn with_letter(letter: char) -> Option<(String, FontData)> {
    let file = match letter as u32 {
        0x0590..=0x06FF | 0x0750..=0x077F | 0xFB1D..=0xFDFF | 0xFE70..=0xFEFF => "segoeui.ttf",
        0x0900..=0x0DFF => "Nirmala.ttc",
        0x0E00..=0x0EFF => "LeelawUI.ttf",
        0x1100..=0x11FF | 0x3130..=0x318F | 0xAC00..=0xD7AF => "malgun.ttf",
        0x3040..=0x30FF => "YuGothM.ttc",
        0x2E80..=0x303F | 0x3400..=0x9FFF | 0xF900..=0xFAFF | 0xFF00..=0xFFEF => "msyh.ttc",
        0x2100..=0x2BFF => "seguisym.ttf",
        0x1F000..=0x1FAFF => "seguiemj.ttf",
        _ => return None,
    };
    let bytes = std::fs::read(format!("{}\\Fonts\\{file}", std::env::var("WINDIR").ok()?)).ok()?;
    Some((file.into(), FontData::from_owned(bytes)))
}

pub fn install(ctx: &Context) {
    install_fonts(ctx);
    ctx.options_mut(|o| o.zoom_with_keyboard = false);
    ctx.all_styles_mut(|style| {
        style.text_styles = [
            (TextStyle::Body, text(13.0)),
            (TextStyle::Button, text(13.0)),
            (TextStyle::Small, text(12.0)),
            (TextStyle::Heading, heading()),
            (TextStyle::Monospace, text(13.0)),
        ]
        .into();
        // menus and lists answer at once; what is worth animating asks for its own time
        style.animation_time = 0.0;
        style.interaction.selectable_labels = false;
        style.interaction.tooltip_delay = 0.4;
        style.interaction.tooltip_grace_time = 0.4;

        let v = &mut style.visuals;
        v.dark_mode = true;
        // egui frames nothing by itself but tooltips
        v.window_fill = RAISED;
        v.panel_fill = PAGE;
        v.extreme_bg_color = shade(35.0);
        v.window_stroke = Stroke::new(1.0, veil(12.0));
        v.window_shadow = egui::Shadow::NONE;
        v.popup_shadow = egui::Shadow { offset: [0, 8], blur: 26, spread: 0, color: shade(45.0) };
        v.window_corner_radius = CornerRadius::same(14);
        v.menu_corner_radius = CornerRadius::same(6);
        v.hyperlink_color = T1;
        v.override_text_color = None;
        v.selection.bg_fill = Color32::from_rgba_unmultiplied(237, 238, 240, 70);
        v.selection.stroke = Stroke::new(1.0, T1);
        v.text_cursor.stroke = Stroke::new(1.0, T1);
        v.warn_fg_color = WARN;
        v.error_fg_color = ERROR;
        let w = &mut v.widgets;
        w.noninteractive.fg_stroke = Stroke::new(1.0, T1);
        w.noninteractive.bg_stroke = Stroke::new(1.0, veil(10.0));
        for (state, percent) in [(&mut w.inactive, 10.0), (&mut w.hovered, 18.0), (&mut w.active, 24.0), (&mut w.open, 18.0)] {
            state.bg_fill = veil(percent);
            state.weak_bg_fill = veil(percent);
            state.bg_stroke = Stroke::NONE;
            state.fg_stroke = Stroke::new(1.0, T1);
            state.corner_radius = CornerRadius::same(6);
            state.expansion = 0.0;
        }

        let s = &mut style.spacing;
        s.item_spacing = vec2(8.0, 8.0);
        s.button_padding = vec2(12.0, 5.0);
        s.interact_size.y = 28.0;
        s.menu_margin = Margin::symmetric(8, 5);
        s.scroll = egui::style::ScrollStyle::thin();
    });
}

fn glass_id() -> Id {
    Id::unique("glass")
}

/// Whether what floats is glass, for what egui frames by itself, which is nothing but tooltips, and for lists in dialogs.
pub fn set_glass(ctx: &Context, glass: bool) {
    if ctx.data_mut(|d| std::mem::replace(d.get_temp_mut_or(glass_id(), !glass), glass)) == glass {
        return;
    }
    let frame = pane(glass, Pane::Deep);
    ctx.all_styles_mut(|style| {
        style.visuals.window_fill = frame.fill;
        style.visuals.window_stroke = frame.stroke;
        style.visuals.popup_shadow = frame.shadow;
    });
}

/// What dialogs are made of, or whatever floats nearer: menus, toasts and strips, and then what lies over those.
#[derive(Clone, Copy, PartialEq)]
pub enum Pane {
    Dialog,
    Raised,
    Deep,
}

pub fn pane(glass: bool, pane: Pane) -> Frame {
    let (solid, radius, shadow) = match pane {
        Pane::Dialog => (DIALOG, 14, egui::Shadow { offset: [0, 16], blur: 48, spread: 0, color: shade(60.0) }),
        Pane::Raised | Pane::Deep => (RAISED, 10, egui::Shadow { offset: [0, 8], blur: 26, spread: 0, color: shade(45.0) }),
    };
    let edge = if pane == Pane::Deep { DEEP_EDGE } else { GLASS_EDGE };
    let (fill, edge) = if glass { (GLASS, Stroke::new(edge, veil(12.0))) } else { (solid, Stroke::new(1.0, veil(10.0))) };
    Frame::new().fill(fill).stroke(edge).corner_radius(radius).shadow(shadow)
}

/// The shadow around what lies straight on the picture: how far out each ring of copies is, how many there are, and how
/// dark one is.
const LIFTED: [(f32, u32, f32); 4] = [(1.0, 6, 0.306), (2.0, 7, 0.18), (3.5, 8, 0.096), (5.5, 9, 0.046)];

/// What was drawn over the picture in the last frame, each with its shadow. Nearly all of it is the same in the next one,
/// and making the shadows takes longer than everything else in the row.
struct Lifted {
    /// what else they depend on: the opacity, the part of the window, the size of a pixel and of the texture with the letters
    by: (f32, Rect, f32, [usize; 2]),
    all: Vec<(ClippedShape, Vec<Shape>)>,
}

/// How many pieces of text in it can be cut off, each at a place of its own: a name that fades out is nine of them.
const PIECES: usize = 24;

/// Draw something straight on the picture, with a soft shadow close around everything in it: white has to be seen on snow
/// as well.
pub fn lifted<R>(ui: &mut Ui, name: &str, add: impl FnOnce(&mut Ui) -> R) -> R {
    let under: Vec<_> = (0..=PIECES).map(|_| ui.painter().add(Shape::Noop)).collect();
    let (layer, clip, opacity) = (ui.layer_id(), ui.clip_rect(), ui.opacity());
    let result = add(ui);
    let (ctx, id) = (ui.ctx(), Id::unique(("lifted", name)));
    let drawn: Vec<ClippedShape> = ctx.graphics_mut(|g| g.entry(layer).all_entries().skip(under[PIECES].0 + 1).cloned().collect());
    let by = (opacity, clip, ctx.pixels_per_point(), ctx.fonts(|fonts| fonts.font_image_resolution()));
    let before = ctx.data_mut(|d| d.remove_temp::<Option<Arc<Lifted>>>(id)).flatten().filter(|before| before.by == by);
    let mut before = before.and_then(Arc::into_inner).map(|before| before.all).unwrap_or_default().into_iter();
    // the shadow of text that is cut off ends where that does, but for what lies above and below it
    let within = |drawn: &ClippedShape| match drawn.shape {
        Shape::Text(ref text) if drawn.clip_rect != clip => {
            let part = drawn.clip_rect.expand2(vec2(0.0, 7.0));
            let begins = text.pos.x > part.left() - 0.5;
            part.with_min_x(part.left() - if begins { 7.0 } else { 0.0 }).intersect(clip)
        }
        _ => clip,
    };
    let shadow = |drawn: &ClippedShape| {
        let shape = Shape::Vec(shadows(std::slice::from_ref(&drawn.shape), opacity));
        let made = ctx.tessellate(vec![ClippedShape::new(within(drawn), shape)], by.2);
        let meshes = made.into_iter().filter_map(|made| if let egui::epaint::Primitive::Mesh(mesh) = made.primitive { Some(Shape::mesh(mesh)) } else { None });
        meshes.collect()
    };
    let all: Vec<_> = drawn.into_iter().map(|shape| match before.next() {
        Some((same, made)) if same == shape => (shape, made),
        _ => {
            let made = shadow(&shape);
            (shape, made)
        }
    }).collect();
    let mut pieces: Vec<(Rect, Vec<Shape>)> = vec![(clip, Vec::new())];
    for (drawn, made) in &all {
        let within = within(drawn);
        match pieces.iter().position(|piece| piece.0 == within) {
            Some(i) => pieces[i].1.extend(made.iter().cloned()),
            None => pieces.push((within, made.clone())),
        }
    }
    ctx.graphics_mut(|g| {
        let list = g.entry(layer);
        for (place, (within, made)) in under.into_iter().zip(pieces) {
            list.set(place, within, Shape::Vec(made));
        }
    });
    ctx.data_mut(|d| d.insert_temp(id, Some(Arc::new(Lifted { by, all }))));
    result
}

/// `opacity` is what all of it was drawn with, and is in its colours.
fn shadows(drawn: &[Shape], opacity: f32) -> Vec<Shape> {
    if opacity <= 0.0 {
        return Vec::new();
    }
    // so many copies on top of each other are dark even when each is faint: they would outlast what fades away over them
    let through: f32 = LIFTED.iter().map(|(_, count, dark)| *count as f32 * (1.0 - dark).ln()).sum();
    let power = (1.0 - (1.0 - through.exp()) * opacity).ln() / through;
    let mut all = Vec::with_capacity(drawn.len() * LIFTED.iter().map(|ring| ring.1 as usize).sum::<usize>());
    for shape in drawn {
        let own = match shape {
            Shape::Noop => continue,
            // the light on the edge of a button, which has a shadow itself
            Shape::Path(edge) if matches!(edge.stroke.color, egui::epaint::ColorMode::UV(_)) => continue,
            // a veil, the ground of a button under the pointer: it lightens, and has an edge for where that can't be seen
            Shape::Rect(ground) if f32::from(ground.fill.a()) < 0.3 * 255.0 * opacity && ground.fill.r() == ground.fill.a() && ground.stroke.is_empty() => {
                let edge = Stroke::new(1.0, Color32::from_black_alpha(ground.fill.a().saturating_mul(3)));
                if ground.fill.a() > 0 {
                    all.push(Shape::rect_stroke(ground.rect, ground.corner_radius, edge, StrokeKind::Outside));
                }
                continue;
            }
            Shape::Text(text) => f32::from(text_alpha(text)),
            _ => 0.0,
        };
        for (out, count, dark) in LIFTED {
            let dark = (1.0 - (1.0 - dark).powf(power)) / opacity;
            let mut copy = shape.clone();
            if let Shape::Text(text) = &mut copy {
                // its colours are in every letter, and those are shared
                text.override_text_color = Some(Color32::from_black_alpha((own * dark).round() as u8));
                // what is selected has its light ground in there too, and that would stay light
                if text.galley.rows.iter().any(|row| row.visuals.mesh.vertices.len() > row.visuals.glyph_vertex_range.len()) {
                    for row in &mut Arc::make_mut(&mut text.galley).rows {
                        let seen = &mut Arc::make_mut(&mut row.row).visuals;
                        let letters = seen.glyph_vertex_range.clone();
                        seen.mesh.vertices.iter_mut().enumerate().filter(|(i, _)| !letters.contains(i)).for_each(|(_, vertex)| vertex.color = Color32::TRANSPARENT);
                    }
                }
            } else {
                adjust_colors(&mut copy, move |color| *color = Color32::from_black_alpha((f32::from(color.a()) * dark).round() as u8));
            }
            all.extend((0..count).map(|i| {
                let mut copy = copy.clone();
                let by = out * Vec2::angled(TAU * i as f32 / count as f32);
                match &mut copy {
                    // egui would make letters of its own for each
                    Shape::Text(text) => text.pos += by,
                    copy => copy.translate(by),
                }
                copy
            }));
        }
    }
    all
}

/// How opaque a text was drawn.
fn text_alpha(text: &TextShape) -> u8 {
    let letters = || text.galley.rows.iter().flat_map(|row| &row.visuals.mesh.vertices).map(|vertex| vertex.color.a()).max();
    text.override_text_color.map_or_else(|| letters().unwrap_or(0), |color| color.a())
}

/// The dark fade behind the title and behind the controls, for whoever needs more contrast: dark enough for the text on it
/// to be read over a white picture, T1 on top, T2 below as well. A straight slope would show where it ends.
pub fn fade(p: &Painter, rect: Rect, at_top: bool, alpha: f32) {
    const STEPS: u32 = 12;
    let most = if at_top { 62.0 } else { 78.0 };
    let mut mesh = egui::Mesh::default();
    for i in 0..=STEPS {
        let t = i as f32 / STEPS as f32;
        let y = if at_top { rect.bottom() - t * rect.height() } else { rect.top() + t * rect.height() };
        // full strength is reached before the edge, as far in as there is text
        let d = (t / 0.8).min(1.0);
        let color = shade(most * d * d * (3.0 - 2.0 * d) * alpha);
        mesh.colored_vertex(pos2(rect.left(), y), color);
        mesh.colored_vertex(pos2(rect.right(), y), color);
        if i > 0 {
            let n = 2 * i;
            mesh.add_triangle(n - 2, n - 1, n);
            mesh.add_triangle(n - 1, n, n + 1);
        }
    }
    p.add(mesh);
}

/// The start screen's ground, over what is there already: all of it down to `from`, then less and less, and nothing from
/// `to` on.
pub fn ground(p: &Painter, rect: Rect, from: f32, to: f32) {
    if from >= rect.bottom() {
        p.rect_filled(rect, 0.0, PAGE);
        return;
    }
    const STEPS: u32 = 8;
    p.rect_filled(rect.with_max_y(from), 0.0, PAGE);
    let mut mesh = egui::Mesh::default();
    for i in 0..=STEPS {
        let t = i as f32 / STEPS as f32;
        let (y, color) = (egui::lerp(from..=to, t), PAGE.gamma_multiply(1.0 - t * t * (3.0 - 2.0 * t)));
        mesh.colored_vertex(pos2(rect.left(), y), color);
        mesh.colored_vertex(pos2(rect.right(), y), color);
        if i > 0 {
            let n = 2 * i;
            mesh.add_triangle(n - 2, n - 1, n);
            mesh.add_triangle(n - 1, n, n + 1);
        }
    }
    p.add(mesh);
}

// Text

/// Every digit in a cell of the same whole number of pixels: in this typeface a 1 is narrower than the rest, and a
/// running clock would shake. Draws from `at`, at the left and half-way up; returns the width.
pub fn figures(p: &Painter, at: Pos2, string: &str, font: &FontId, color: Color32) -> f32 {
    let mut x = at.x;
    each_figure(p, string, font, color, |galley, offset, width| {
        p.galley(pos2(x + offset, at.y - galley.size().y / 2.0), galley, color);
        x += width;
    });
    x - at.x
}

/// How wide a line is.
pub fn wide(p: &Painter, string: &str, font: &FontId) -> f32 {
    p.layout_no_wrap(string.to_owned(), font.clone(), T1).size().x
}

pub fn figures_width(p: &Painter, string: &str, font: &FontId) -> f32 {
    let mut sum = 0.0;
    each_figure(p, string, font, T1, |_, _, width| sum += width);
    sum
}

fn each_figure(p: &Painter, string: &str, font: &FontId, color: Color32, mut each: impl FnMut(Arc<egui::Galley>, f32, f32)) {
    let ppp = p.pixels_per_point();
    let snap = |w: f32| (w * ppp).round() / ppp;
    // the same for every number in a font, and slow to find out
    let id = Id::unique(("figures", font, ppp.to_bits()));
    let known = p.ctx().data(|d| d.get_temp::<f32>(id));
    let cell = known.unwrap_or_else(|| {
        let cell = snap(p.fonts_mut(|f| ('0'..='9').map(|c| f.glyph_width(font, c)).fold(0.0, f32::max)));
        p.ctx().data_mut(|d| d.insert_temp(id, cell));
        cell
    });
    let mut run = String::new();
    let plain = |run: &mut String, each: &mut dyn FnMut(Arc<egui::Galley>, f32, f32)| {
        if !run.is_empty() {
            let galley = p.layout_no_wrap(std::mem::take(run), font.clone(), color);
            let width = snap(galley.size().x);
            each(galley, 0.0, width);
        }
    };
    for c in string.chars() {
        if c.is_ascii_digit() {
            plain(&mut run, &mut each);
            let galley = p.layout_no_wrap(c.to_string(), font.clone(), color);
            let offset = (cell - galley.size().x) / 2.0;
            each(galley, offset, cell);
        } else {
            run.push(c);
        }
    }
    plain(&mut run, &mut each);
}

/// Where the middle of a 12 pt line belongs, for it to stand on the same line as the 13 pt text around `y`.
pub fn beside(p: &Painter, y: f32) -> f32 {
    beside_large(p, y, 1.0)
}

/// The same where both are `scale` times as large.
fn beside_large(p: &Painter, y: f32, scale: f32) -> f32 {
    let sit = |size: f32| {
        let galley = p.layout_no_wrap("0".into(), text(size), T1);
        let row = &galley.rows[0];
        (row.pos.y + row.glyphs[0].pos.y, galley.size().y / 2.0)
    };
    let ((base, half), (small_base, small_half)) = (sit(13.0 * scale), sit(12.0 * scale));
    let on_pixel = |v: f32| (v * p.pixels_per_point()).round() / p.pixels_per_point();
    on_pixel(on_pixel(y - half) + base) - small_base + small_half
}

/// A file's name: what doesn't fit goes from its middle, for clips differ at the end.
pub fn name_text(p: &Painter, rect: Rect, name: &str, font: FontId, color: Color32) -> f32 {
    const TAIL: usize = 12;
    let wide = |s: &str| p.layout_no_wrap(s.to_owned(), font.clone(), color).size().x;
    let from = name.char_indices().rev().nth(TAIL - 1).map_or(0, |(i, _)| i);
    let tail = &name[from..];
    let taken = wide(tail);
    if from == 0 || wide(name) <= rect.width() || taken > rect.width() * 0.7 {
        return fading_text(p, rect, name, font, color);
    }
    fading_text(p, rect.with_max_x(rect.right() - taken - 1.0), &name[..from], font.clone(), color);
    fading_text(p, rect.with_min_x(rect.right() - taken), tail, font, color);
    rect.width()
}

/// One line that fades out over its last stretch where it doesn't fit, instead of stopping half-way a letter.
pub fn fading_text(p: &Painter, rect: Rect, string: &str, font: FontId, color: Color32) -> f32 {
    const FADE: f32 = 24.0;
    let galley = p.layout_no_wrap(string.to_owned(), font, color);
    let at = pos2(rect.left(), rect.center().y - galley.size().y / 2.0);
    let width = galley.size().x;
    if width <= rect.width() {
        p.galley(at, galley, color);
        return width;
    }
    let solid = (rect.width() - FADE).max(0.0);
    p.with_clip_rect(Rect::from_min_size(rect.min, vec2(solid, rect.height()))).galley(at, Arc::clone(&galley), color);
    const SLICES: usize = 8;
    let slice = (rect.width() - solid) / SLICES as f32;
    for i in 0..SLICES {
        let part = Rect::from_min_size(pos2(rect.left() + solid + i as f32 * slice, rect.top()), vec2(slice, rect.height()));
        let left = 1.0 - (i as f32 + 0.5) / SLICES as f32;
        p.with_clip_rect(part).galley_with_override_text_color(at, Arc::clone(&galley), color.gamma_multiply(left));
    }
    rect.width()
}

pub fn muted(ui: &mut Ui, string: impl Into<String>) -> Response {
    let color = if ui.is_enabled() { T2 } else { T3 };
    ui.label(egui::RichText::new(string.into()).font(text(12.0)).color(color))
}

// Controls. There are two kinds in a dialog: wells, which hold what is typed or chosen, and what stands out to be pressed.

/// Let in: darker than what is around it.
pub fn well(p: &Painter, rect: Rect, edge: Color32) {
    p.rect(rect, 6.0, shade(28.0), Stroke::new(1.0, edge), StrokeKind::Inside);
}

/// Light on the upper edge of what stands out.
pub fn lit_edge(p: &Painter, rect: Rect, radius: f32, strength: f32) {
    const DOWN: f32 = 7.0;
    let line = rect.shrink(0.5);
    let r = radius - 0.5;
    let corner = |x: f32, from: f32| (0..=5).map(move |i| pos2(x, line.top() + r) + r * Vec2::angled((from + 18.0 * i as f32).to_radians()));
    let mut points = vec![pos2(line.left(), line.top() + DOWN)];
    points.extend(corner(line.left() + r, 180.0));
    points.extend(corner(line.right() - r, 270.0));
    points.push(pos2(line.right(), line.top() + DOWN));
    let top = line.top();
    let light = move |_: Rect, at: Pos2| veil(strength).gamma_multiply((1.0 - (at.y - top) / DOWN).clamp(0.0, 1.0));
    p.add(egui::epaint::PathShape { points, closed: false, fill: Color32::TRANSPARENT, stroke: egui::epaint::PathStroke::new_uv(1.0, light) });
}

/// A 2 pt ring with a 2 pt gap, for whoever moves about with Tab.
pub fn focus_ring(ui: &Ui, response: &Response, rect: Rect, radius: f32) {
    if response.has_focus() {
        ui.painter().rect_stroke(rect.expand(2.0), radius + 2.0, Stroke::new(2.0, T1), StrokeKind::Outside);
    }
}

/// A small label over a control: what it is and the key that does the same.
pub fn tip(response: Response, name: &str, key: &str) -> Response {
    let key = crate::input::key_name(key);
    let (rect, window) = (response.rect, response.ctx.content_rect());
    // it begins or ends where the control does; with no room for that egui puts it above, over the title of a dialog
    let room = (window.right() - rect.left()).max(rect.right() - window.left()) - 24.0;
    response.on_hover_ui(|ui| {
        ui.spacing_mut().interact_size.y = 0.0;
        // a name or a path that had no room elsewhere: on its own it goes on in the next line
        ui.set_max_width(room.min(480.0));
        let name = egui::RichText::new(name).font(text(12.0)).color(T1);
        if key.is_empty() {
            ui.label(name);
            return;
        }
        ui.horizontal(|ui| {
            ui.label(name);
            ui.label(egui::RichText::new(&*key).font(text(12.0)).color(T2));
        });
    })
}

/// How bright a veil gets with the pointer over it, held down, or neither.
pub fn veiled(ui: &Ui, response: &Response, rest: f32, hover: f32, pressed: f32) -> Color32 {
    if response.is_pointer_button_down_on() {
        return veil(pressed);
    }
    let over = ui.ctx().animate_bool_with_time(response.id.with("over"), response.hovered(), 0.08);
    veil(rest + (hover - rest) * over)
}

#[derive(Clone, Copy, PartialEq)]
pub enum Fill {
    /// The one button that carries a dialog forward.
    Light,
    Quiet,
    /// Only its word, until the pointer is on it.
    Bare,
    /// Makes the cut.
    Marker,
}

pub fn button_width(ui: &Ui, string: &str, at_least: f32) -> f32 {
    let galley = ui.painter().layout_no_wrap(string.to_owned(), strong(13.0), T1);
    (galley.size().x + 28.0).max(at_least).ceil()
}

pub fn button_at(ui: &mut Ui, rect: Rect, id: Id, string: &str, fill: Fill, enabled: bool) -> Response {
    answer_at(ui, rect, id, string, fill, enabled, true)
}

/// One that answers a question. Before anybody can have `read` that it looks no different, but a click that begins by then is none.
pub fn answer_at(ui: &mut Ui, rect: Rect, id: Id, string: &str, fill: Fill, enabled: bool, read: bool) -> Response {
    let sense = match (enabled, read) {
        (true, true) => Sense::click(),
        (true, false) => Sense::focusable_noninteractive(),
        (false, _) => Sense::hover(),
    };
    let response = ui.interact(rect, id, sense);
    response.widget_info(|| WidgetInfo::labeled(Role::Button, enabled, string));
    let (color, font, back) = match fill {
        Fill::Quiet => (T1, text(13.0), veiled(ui, &response, 11.0, 18.0, 24.0)),
        Fill::Bare => (if response.hovered() { T1 } else { T2 }, text(13.0), veiled(ui, &response, 0.0, 12.0, 18.0)),
        Fill::Light | Fill::Marker => {
            let base = if fill == Fill::Light { T1 } else { MARKER };
            let toward = |c: Color32, to: Color32, t: f32| c.lerp_to_gamma(to, t);
            let back = if response.is_pointer_button_down_on() {
                toward(base, Color32::BLACK, 0.16)
            } else {
                let over = ui.ctx().animate_bool_with_time(response.id.with("over"), response.hovered(), 0.08);
                toward(base, Color32::WHITE, over * if fill == Fill::Light { 1.0 } else { 0.3 })
            };
            (INK, strong(13.0), back)
        }
    };
    let dim = if enabled { 1.0 } else { 0.38 };
    ui.painter().rect_filled(rect, 6.0, back.gamma_multiply(dim));
    if fill == Fill::Quiet && enabled {
        lit_edge(ui.painter(), rect, 6.0, 13.0);
    }
    let galley = ui.painter().layout_no_wrap(string.to_owned(), font, color);
    let at = rect.center() - galley.size() / 2.0;
    ui.painter().galley_with_override_text_color(at, galley, color.gamma_multiply(if fill == Fill::Quiet { dim } else { 1.0 }));
    focus_ring(ui, &response, rect, 6.0);
    response
}

/// With its key beside its name.
/// As high as the others and as wide as it has to be, with its left edge or its middle at `x`.
pub fn button_with_key(ui: &mut Ui, x: f32, y: f32, from_left: bool, string: &str, key: &str) -> Response {
    let [width, cap] = button_with_key_width(ui, string, key);
    let rect = Rect::from_min_size(pos2(if from_left { x } else { (x - width / 2.0).round() }, y - 16.0), vec2(width, 32.0));
    let response = button_at(ui, rect, Id::unique(("with-key", string)), "", Fill::Quiet, true);
    response.widget_info(|| WidgetInfo::labeled(Role::Button, true, string));
    let word = ui.painter().layout_no_wrap(string.to_owned(), text(13.0), T1);
    let key = ui.painter().layout_no_wrap(key.to_owned(), text(12.0), T2);
    let left = (rect.center().x - (word.size().x + 8.0 + cap) / 2.0).round();
    let cap = Rect::from_min_size(pos2(left + word.size().x.round() + 8.0, rect.center().y - 9.0), vec2(cap, 18.0));
    ui.painter().rect_filled(cap, 4.0, veil(10.0));
    ui.painter().galley(cap.center() - key.size() / 2.0, key, T2);
    ui.painter().galley(pos2(left, rect.center().y - word.size().y / 2.0), word, T1);
    response
}

/// Of the whole button, and of the key in it.
pub fn button_with_key_width(ui: &Ui, string: &str, key: &str) -> [f32; 2] {
    let cap = (wide(ui.painter(), key, &text(12.0)) + 10.0).max(18.0).ceil();
    [(wide(ui.painter(), string, &text(13.0)) + 8.0 + cap + 28.0).ceil().max(92.0), cap]
}

fn button(ui: &mut Ui, string: &str, fill: Fill, enabled: bool, height: f32, at_least: f32) -> Response {
    let (id, rect) = ui.allocate_space(vec2(button_width(ui, string, at_least), height));
    button_at(ui, rect, id, string, fill, enabled)
}

pub fn secondary(ui: &mut Ui, string: &str) -> Response {
    button(ui, string, Fill::Quiet, true, 32.0, 72.0)
}

/// A button that is only an icon, drawn by `icon` around the centre it is given.
pub fn icon_button(ui: &mut Ui, rect: Rect, id: Id, name: &str, icon: impl FnOnce(&Painter, Pos2, Color32)) -> Response {
    let response = ui.interact(rect, id, Sense::click());
    response.widget_info(|| WidgetInfo::labeled(Role::Button, ui.is_enabled(), name));
    ui.painter().rect_filled(rect, 6.0, veiled(ui, &response, 0.0, 12.0, 18.0));
    icon(ui.painter(), rect.center(), T1);
    focus_ring(ui, &response, rect, 6.0);
    response
}

/// A few choices side by side, all visible. Returns whether another one was picked.
pub fn segmented<T: Copy + PartialEq>(ui: &mut Ui, value: &mut T, options: &[(T, &str)]) -> bool {
    segmented_some(ui, value, &options.iter().map(|(v, name)| (*v, *name, true)).collect::<Vec<_>>())
}

pub fn segmented_some<T: Copy + PartialEq>(ui: &mut Ui, value: &mut T, options: &[(T, &str, bool)]) -> bool {
    let (id, trough) = ui.allocate_space(vec2(ui.available_width(), 32.0));
    well(ui.painter(), trough, veil(7.0));
    let width = trough.width() / options.len() as f32;
    let cell = |at: f32| Rect::from_min_size(trough.min + vec2(at * width, 0.0), vec2(width, trough.height())).shrink(2.0);
    let chosen = options.iter().position(|(v, ..)| v == value);
    if let Some(i) = chosen {
        let at = crate::motion::spring(ui.ctx(), id.with("at"), i as f32, 0.15);
        // lit, but not like the one button that carries the dialog forward
        ui.painter().rect_filled(cell(at), 4.0, veil(21.0));
        lit_edge(ui.painter(), cell(at), 4.0, 13.0);
    }
    let mut changed = false;
    for (i, (v, name, possible)) in options.iter().enumerate() {
        let rect = cell(i as f32);
        let on = chosen == Some(i);
        let response = ui.interact(rect, id.with(i), if *possible { Sense::click() } else { Sense::hover() });
        response.widget_info(|| WidgetInfo::selected(Role::RadioButton, *possible, on, *name));
        if response.clicked() && !on {
            (*value, changed) = (*v, true);
        }
        if !on && *possible {
            ui.painter().rect_filled(rect, 4.0, veiled(ui, &response, 0.0, 6.0, 10.0));
        }
        let (font, color) = match (on, possible) {
            (true, _) => (strong(13.0), T1),
            (false, true) => (text(13.0), T2),
            (false, false) => (text(13.0), T3),
        };
        ui.painter().text(rect.center(), Align2::CENTER_CENTER, name, font, color);
        focus_ring(ui, &response, rect, 4.0);
    }
    changed
}

/// A list that drops down: what is chosen, with a quieter detail after it, as wide as there is room.
pub fn combo(ui: &mut Ui, name: &str, shown: &str, detail: &str, add: impl FnOnce(&mut Ui)) -> Response {
    let (id, rect) = ui.allocate_space(vec2(ui.available_width(), 32.0));
    let response = ui.interact(rect, id, Sense::click());
    let told = if detail.is_empty() { format!("{name}: {shown}") } else { format!("{name}: {shown}, {detail}") };
    response.widget_info(|| WidgetInfo::labeled(Role::ComboBox, ui.is_enabled(), told.clone()));
    let open = Popup::is_id_open(ui.ctx(), Popup::default_response_id(&response));
    ui.painter().rect_filled(rect, 6.0, if open { veil(18.0) } else { veiled(ui, &response, 11.0, 18.0, 24.0) });
    lit_edge(ui.painter(), rect, 6.0, 13.0);
    let inside = Rect::from_min_max(rect.min + vec2(10.0, 0.0), rect.max - vec2(30.0, 0.0));
    let width = fading_text(ui.painter(), inside, shown, text(13.0), T1);
    // its ground is lighter than the glass around it, and over a bright picture T2 is too dark on that
    let quiet = T2.lerp_to_gamma(T1, 0.57);
    if !detail.is_empty() {
        let rest = Rect::from_min_max(inside.min + vec2(width + 8.0, 0.0), inside.max);
        if rest.width() > 24.0 {
            fading_text(ui.painter(), rest, detail, text(13.0), quiet);
        }
    }
    icons::chevron(ui.painter(), pos2(rect.right() - 16.0, rect.center().y), quiet);
    focus_ring(ui, &response, rect, 6.0);
    let glass = ui.data(|d| d.get_temp(glass_id())).unwrap_or(false);
    let frame = pane(glass, Pane::Deep).inner_margin(MENU_MARGIN);
    // under it or over it, never beside it; the frame's margin and line go off its width
    let width = rect.width() - 8.0;
    Popup::menu(&response).align_alternatives(&[egui::RectAlign::TOP_START]).width(width).gap(4.0).frame(frame).show(|ui| {
        ui.set_width(width);
        ui.spacing_mut().item_spacing.y = 0.0;
        egui::ScrollArea::vertical().max_height(28.0 * 9.5).show(ui, add);
    });
    response
}

/// How wide a `drop_down` is.
pub fn drop_down_width(ui: &Ui, shown: &str) -> f32 {
    ui.painter().layout_no_wrap(shown.to_owned(), text(13.0), T1).size().x + 36.0
}

/// A few words that open a menu, with nothing around them until the pointer is there.
pub fn drop_down(ui: &mut Ui, rect: Rect, id: Id, name: &str, shown: &str) -> Response {
    let response = ui.interact(rect, id, Sense::click());
    response.widget_info(|| WidgetInfo::labeled(Role::Button, ui.is_enabled(), format!("{name}: {shown}")));
    let open = Popup::is_id_open(ui.ctx(), Popup::default_response_id(&response));
    ui.painter().rect_filled(rect, 6.0, if open { veil(14.0) } else { veiled(ui, &response, 0.0, 12.0, 18.0) });
    ui.painter().text(pos2(rect.left() + 10.0, rect.center().y), Align2::LEFT_CENTER, shown, text(13.0), T2);
    icons::chevron(ui.painter(), pos2(rect.right() - 14.0, rect.center().y), T2);
    focus_ring(ui, &response, rect, 6.0);
    if open { response } else { tip(response, name, "") }
}

/// A row in a `combo`.
pub fn choice(ui: &mut Ui, string: &str, detail: &str, chosen: bool) -> bool {
    let (id, rect) = ui.allocate_space(vec2(ui.available_width(), 28.0));
    let response = ui.interact(rect, id, Sense::click());
    response.widget_info(|| WidgetInfo::selected(Role::RadioButton, true, chosen, string));
    let fill = if response.has_focus() { veil(10.0) } else { veiled(ui, &response, if chosen { 7.0 } else { 0.0 }, 10.0, 14.0) };
    ui.painter().rect_filled(rect, 6.0, fill);
    let mut inside = rect.shrink2(vec2(10.0, 0.0));
    if chosen {
        icons::tick(ui.painter(), pos2(rect.right() - 16.0, rect.center().y), T1, 1.6);
        inside.max.x -= 20.0;
    }
    let width = fading_text(ui.painter(), inside, string, text(13.0), T1);
    let rest = Rect::from_min_max(inside.min + vec2(width + 8.0, 0.0), inside.max);
    if !detail.is_empty() && rest.width() > 24.0 {
        fading_text(ui.painter(), rest, detail, text(13.0), T2);
    }
    response.clicked()
}

/// One line to type in. `width` for a short one; as wide as there is room without.
pub fn field(ui: &mut Ui, edit: egui::TextEdit<'_>, width: Option<f32>) -> Response {
    field_with(ui, edit, width, 10)
}

/// `after`: what is kept free at its right end.
pub fn field_with(ui: &mut Ui, edit: egui::TextEdit<'_>, width: Option<f32>, after: i8) -> Response {
    let width = width.unwrap_or(ui.available_width());
    let back = ui.painter().add(Shape::Noop);
    // a frame of its own takes no `margin`, and the style would put the text at the top
    let edit = edit.frame(Frame::NONE.inner_margin(Margin { left: 10, right: after, top: 0, bottom: 0 })).align(Align2::LEFT_CENTER);
    let response = ui.add_sized(vec2(width, 32.0), edit.font(text(13.0)).text_color(T1));
    let rect = response.rect;
    let edge = if response.has_focus() { T1 } else { veil(if response.hovered() { 18.0 } else { 7.0 }) };
    ui.painter().set(back, egui::epaint::RectShape::new(rect, 6.0, shade(28.0), Stroke::new(1.0, edge), StrokeKind::Inside));
    response
}

/// Side of the tick box.
const BOX: f32 = 16.0;

pub fn check(ui: &mut Ui, on: &mut bool, string: impl Into<String>) -> Response {
    let string = string.into();
    let enabled = ui.is_enabled();
    let wrap = (ui.available_width() - BOX - 8.0).max(40.0);
    let galley = ui.painter().layout(string.clone(), text(13.0), if enabled { T1 } else { T3 }, wrap);
    let size = vec2(BOX + if string.is_empty() { 0.0 } else { 8.0 + galley.size().x }, galley.size().y.max(ui.spacing().interact_size.y));
    let (rect, mut response) = ui.allocate_exact_size(size, Sense::click());
    if response.clicked() {
        *on = !*on;
        response.mark_changed();
    }
    response.widget_info(|| WidgetInfo::selected(Role::CheckBox, enabled, *on, &string));
    let square = Rect::from_center_size(pos2(rect.left() + BOX / 2.0, rect.center().y), Vec2::splat(BOX));
    let dim = if enabled { 1.0 } else { 0.38 };
    if *on {
        ui.painter().rect_filled(square, 4.0, T1.gamma_multiply(dim));
        icons::tick(ui.painter(), square.center() + vec2(0.1, 0.1), INK, 1.8);
    } else {
        ui.painter().rect_filled(square, 4.0, veiled(ui, &response, 0.0, 8.0, 14.0));
        ui.painter().rect_stroke(square, 4.0, Stroke::new(1.2, veil(45.0).gamma_multiply(dim)), StrokeKind::Inside);
    }
    ui.painter().galley(pos2(square.right() + 8.0, rect.center().y - galley.size().y / 2.0), galley, T1);
    focus_ring(ui, &response, square, 4.0);
    response
}

/// A plain slider from 0 to 100 for things that aren't loudness.
pub fn slider(ui: &mut Ui, name: &str, value: &mut u8, width: f32) -> Response {
    let mut at = f64::from(*value);
    let response = slide(ui, name, &mut at, 0.0..=100.0, 1.0, 5.0, width);
    *value = at as u8;
    response
}

/// The same for any numbers. It stops at every `step`; an arrow key goes `leap` far. A value from beyond the range stays as
/// it is until the slider is moved.
pub fn slide(ui: &mut Ui, name: &str, value: &mut f64, range: RangeInclusive<f64>, step: f64, leap: f64, width: f32) -> Response {
    const KNOB: f32 = 6.0;
    let (rect, mut response) = ui.allocate_exact_size(vec2(width, 32.0), Sense::click_and_drag());
    // as long as every other control in the column; the knob stays within its ends
    let line = Rect::from_center_size(rect.center(), vec2(width, 3.0));
    let travel = line.x_range().shrink(KNOB);
    let (first, last) = (*range.start(), *range.end());
    let stop = |v: f64| {
        // what steps of 0.01 add up to isn't quite a hundredth
        let stop = (((v - first) / step).round() * step + first).clamp(first, last);
        (stop * 1e6).round() / 1e6
    };
    let mut new = *value;
    if let Some(p) = response.interact_pointer_pos() {
        let share = f64::from(egui::remap_clamp(p.x, travel, 0.0..=1.0));
        new = stop(first + (last - first) * share);
    }
    if response.has_focus() {
        ui.memory_mut(|m| m.set_focus_lock_filter(response.id, egui::EventFilter { horizontal_arrows: true, ..Default::default() }));
        let steps = ui.input_mut(|i| {
            i.count_and_consume_key(egui::Modifiers::NONE, egui::Key::ArrowRight) as i32 - i.count_and_consume_key(egui::Modifiers::NONE, egui::Key::ArrowLeft) as i32
        });
        if steps != 0 {
            new = stop(*value + f64::from(steps) * leap);
        }
    }
    if new != *value {
        *value = new;
        response.mark_changed();
    }
    response.widget_info(|| WidgetInfo::slider(ui.is_enabled(), *value, name));
    let share = ((*value - first) / (last - first).max(1e-9)).clamp(0.0, 1.0) as f32;
    let knob = pos2(travel.min + travel.span() * share, line.center().y);
    // it ends at the knob on both sides: dimmed, it would shine through
    let (before, after) = (line.with_max_x(knob.x - KNOB + 0.5), line.with_min_x(knob.x + KNOB - 0.5));
    ui.painter().rect_filled(before, CornerRadius { nw: 2, sw: 2, ne: 0, se: 0 }, T1);
    ui.painter().rect_filled(after, CornerRadius { nw: 0, sw: 0, ne: 2, se: 2 }, veil(42.0));
    let grown = ui.ctx().animate_bool_with_time(response.id.with("over"), response.hovered() || response.dragged(), 0.08);
    ui.painter().circle_filled(knob, KNOB + grown, T1);
    focus_ring(ui, &response, Rect::from_center_size(knob, Vec2::splat(14.0)), 7.0);
    response
}

/// A row in a dialog: what it is on the left, the control on the right; one above the other where that is too narrow.
pub fn row<R>(ui: &mut Ui, name: &str, column: f32, add: impl FnOnce(&mut Ui) -> R) -> R {
    if ui.available_width() < column + 230.0 {
        return ui
            .vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 4.0;
                muted(ui, name);
                add(ui)
            })
            .inner;
    }
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        let height = ui.spacing().interact_size.y;
        let (rect, _) = ui.allocate_exact_size(vec2(column, height), Sense::hover());
        // a name somebody else has given may be longer than the column
        fading_text(ui.painter(), rect.with_max_x(rect.right() - 8.0), name, text(13.0), if ui.is_enabled() { T2 } else { T3 });
        ui.vertical(|ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing = vec2(8.0, 4.0);
            add(ui)
        })
        .inner
    })
    .inner
}

// The right-click menu

/// How wide a menu is at its plain size. One that is wider or narrower has rows, text and icons to match.
pub const MENU_WIDTH: f32 = 208.0;

fn menu_size_id() -> Id {
    Id::unique("menu-size")
}

/// How large the right-click menus are to be, in percent, whether that grows and shrinks with the window, and whether their
/// rows have icons.
pub fn set_menu(ctx: &Context, percent: f64, follows: bool, icons: bool) {
    ctx.data_mut(|d| {
        d.insert_temp(menu_size_id(), (percent as f32 / 100.0, follows));
        d.insert_temp(menu_size_id(), icons);
    });
}

fn menu_icons(ctx: &Context) -> bool {
    ctx.data(|d| d.get_temp(menu_size_id())).unwrap_or(true)
}

/// How far from the left the words begin in a menu whose rows have icons, or would have.
fn menu_words(ctx: &Context) -> f32 {
    if menu_icons(ctx) { 28.0 } else { 10.0 }
}

/// How large they are in this window, next to their plain size.
pub fn menu_scale(ctx: &Context) -> f32 {
    let (size, follows) = ctx.data(|d| d.get_temp(menu_size_id())).unwrap_or((1.0, true));
    menu_scale_in(ctx.content_rect().size(), size, follows)
}

fn menu_scale_in(window: Vec2, size: f32, follows: bool) -> f32 {
    let most = (window.x - 24.0) / MENU_WIDTH;
    in_percent((size * if follows { scale_in(window) } else { 1.0 }).min(most).max(0.4))
}

/// They follow the window at half its pace: they are still to be read in a small one, and not to fill a large one. In a new
/// window the longest of them just fits. In steps, for each size has letters of its own to be drawn.
fn scale_in(window: Vec2) -> f32 {
    ((window.x / 1280.0).min(window.y / 720.0).max(0.0).powf(0.58) * 20.0).round().clamp(16.0, 40.0) / 20.0
}

fn in_percent(scale: f32) -> f32 {
    (scale * 100.0).round() / 100.0
}

/// How large the menu is that this is in.
fn scale_here(ui: &Ui) -> f32 {
    in_percent(ui.available_width() / MENU_WIDTH)
}

/// The next row of a menu, `height` tall at its plain size.
fn menu_place(ui: &mut Ui, height: f32) -> (Id, Rect, f32) {
    let k = scale_here(ui);
    let (id, rect) = ui.allocate_space(vec2(MENU_WIDTH * k, (height * k).round()));
    (id, rect, k)
}
/// From the left edge of a row to the middle of its icon.
const MENU_ICON: f32 = 14.0;
/// With the pane's own line outside of it, a row's corners are round about the same middle as the pane's.
pub const MENU_MARGIN: i8 = 3;

/// egui fades what goes on beyond an edge into a dark veil, which is a box on glass; `more` says the same with a line.
pub fn calm_scroll(ui: &mut Ui) {
    let bar = &mut ui.spacing_mut().scroll;
    bar.fade.strength = 0.0;
    // on glass a dark trough shows better than the light handle in it, and so in all the wrong places
    (bar.dormant_background_opacity, bar.active_background_opacity, bar.interact_background_opacity) = (0.0, 0.0, 0.0);
    (bar.dormant_handle_opacity, bar.active_handle_opacity, bar.interact_handle_opacity) = (0.22, 0.32, 0.5);
    bar.foreground_color = true;
}

/// A list of rows as tall as fits, which says at its edges where it goes on.
pub fn menu_list<R>(ui: &mut Ui, most: f32, rows: impl FnOnce(&mut Ui) -> R) -> R {
    let width = MENU_WIDTH * menu_scale(ui.ctx());
    ui.set_width(width);
    // egui gives it what there is below the pointer. It is moved up instead, which takes knowing how tall it wants to be
    ui.set_max_height(most);
    ui.spacing_mut().item_spacing.y = 0.0;
    calm_scroll(ui);
    let shown = egui::ScrollArea::vertical().max_height(most).show(ui, |ui| {
        // a scroll bar stands over the rows, it takes nothing off them
        ui.set_width(width);
        rows(ui)
    });
    let (view, hidden) = (shown.inner_rect, shown.content_size.y - shown.inner_rect.height());
    for (more, y) in [(shown.state.clamped_offset().y > 0.5, view.top()), (shown.state.clamped_offset().y < hidden - 0.5, view.bottom() - 1.0)] {
        if more {
            hairline(ui.painter(), view.x_range(), y, veil(12.0));
        }
    }
    shown.inner
}

/// One of several to choose from. `key` is its shortcut. `on` puts a tick in front.
pub fn menu_item(ui: &mut Ui, string: &str, key: &str, on: bool, enabled: bool) -> Response {
    menu_row(ui, None, string, key, on, enabled)
}

/// Something to do, with its icon in front, unless the settings are against that. The tick, if there is one, stands at its
/// other end then.
pub fn menu_row(ui: &mut Ui, icon: Option<icons::menu::Icon>, string: &str, key: &str, on: bool, enabled: bool) -> Response {
    let (id, rect, k) = menu_place(ui, 24.0);
    let response = ui.interact(rect, id, if enabled { Sense::click() } else { Sense::hover() });
    response.widget_info(|| WidgetInfo::selected(Role::MenuItem, enabled, on, string));
    let lit = enabled && (response.hovered() || response.has_focus());
    let fill = if response.is_pointer_button_down_on() { veil(14.0) } else if lit { veil(10.0) } else { Color32::TRANSPARENT };
    ui.painter().rect_filled(rect, 6.0, fill);
    let dim = if enabled { 1.0 } else { 0.38 };
    let color = if lit { T1 } else { T2.gamma_multiply(dim) };
    if let Some(icon) = icon.filter(|_| menu_icons(ui.ctx())) {
        let at = rect.left_center() + vec2(MENU_ICON * k, 0.0);
        icons::scaled(ui.painter(), at, k, |p| icon(p, at, color));
    }
    let mut right = rect.right() - 10.0 * k;
    if on {
        let left = pos2(if icon.is_none() { rect.left() } else { right - 20.0 * k }, rect.center().y);
        icons::scaled(ui.painter(), left, k, |p| icons::menu_tick(p, left, T1.gamma_multiply(dim)));
        right -= if icon.is_none() { 0.0 } else { 18.0 * k };
    }
    let y = beside_large(ui.painter(), rect.center().y, k);
    let key = crate::input::key_name(key);
    let taken = if key.is_empty() { 0.0 } else { ui.painter().text(pos2(right, y), Align2::RIGHT_CENTER, key, text(12.0 * k), color).width() + 16.0 * k };
    let words = if icon.is_some() { menu_words(ui.ctx()) } else { 28.0 };
    let room = Rect::from_min_max(pos2(rect.left() + words * k, rect.top()), pos2(right - taken, rect.bottom()));
    let whole = ui.painter().layout_no_wrap(string.to_owned(), text(13.0 * k), T1).size().x <= room.width();
    fading_text(ui.painter(), room, string, text(13.0 * k), T1.gamma_multiply(dim));
    // egui closes a menu for the pointer only
    if response.clicked() && !ui.input(|i| i.pointer.any_click()) {
        response.surrender_focus();
        ui.close();
    }
    if whole { response } else { tip(response, string, "") }
}

/// Something was chosen in the menu of this button. The keyboard, if that is what it was done with, goes on from there.
pub fn back_to(button: &Response) {
    if !button.ctx.input(|i| i.pointer.any_click()) {
        button.request_focus();
    }
}

/// Over the rows that are about the marked stretch, in the colour of the marks: what they are about and how long it is.
pub fn menu_note(ui: &mut Ui, string: &str, detail: &str) {
    let (id, rect, k) = menu_place(ui, 22.0);
    ui.interact(rect, id, Sense::hover()).widget_info(|| WidgetInfo::labeled(Role::Label, true, format!("{string}, {detail}")));
    let y = rect.center().y + 1.0;
    ui.painter().text(pos2(rect.left() + menu_words(ui.ctx()) * k, y), Align2::LEFT_CENTER, string, text(12.0 * k), MARKER);
    ui.painter().text(pos2(rect.right() - 10.0 * k, y), Align2::RIGHT_CENTER, detail, text(12.0 * k), MARKER);
}

/// Over the rows that are about several things: what they are, and how much of it.
pub fn menu_head(ui: &mut Ui, string: &str, detail: &str) {
    let (id, rect, k) = menu_place(ui, 24.0);
    ui.interact(rect, id, Sense::hover()).widget_info(|| WidgetInfo::labeled(Role::Label, true, format!("{string}, {detail}")));
    let y = rect.center().y;
    ui.painter().text(pos2(rect.left() + menu_words(ui.ctx()) * k, y), Align2::LEFT_CENTER, string, strong(12.0 * k), T2);
    ui.painter().text(pos2(rect.right() - 10.0 * k, y), Align2::RIGHT_CENTER, detail, text(12.0 * k), T2);
}

/// A row that opens another menu; `now` is what is chosen there.
pub fn menu_more(ui: &mut Ui, icon: icons::menu::Icon, string: &str, now: &str) -> Response {
    let (id, rect, k) = menu_place(ui, 24.0);
    let response = ui.interact(rect, id, Sense::click());
    response.widget_info(|| WidgetInfo::labeled(Role::MenuItem, true, format!("{string}: {now}")));
    let open = Popup::is_id_open(ui.ctx(), egui::containers::menu::SubMenu::id_from_widget_id(id));
    let lit = response.hovered() || response.has_focus() || open;
    ui.painter().rect_filled(rect, 6.0, if lit { veil(10.0) } else { Color32::TRANSPARENT });
    let word = ui.painter().text(rect.left_center() + vec2(menu_words(ui.ctx()) * k, 0.0), Align2::LEFT_CENTER, string, text(13.0 * k), T1);
    let color = if lit { T1 } else { T2 };
    if menu_icons(ui.ctx()) {
        let at = rect.left_center() + vec2(MENU_ICON * k, 0.0);
        icons::scaled(ui.painter(), at, k, |p| icon(p, at, color));
    }
    let room = Rect::from_min_max(pos2(word.right() + 16.0 * k, rect.top()), pos2(rect.right() - 22.0 * k, rect.bottom()));
    let wide = ui.painter().layout_no_wrap(now.to_owned(), text(12.0 * k), color).size().x;
    let low = vec2(0.0, beside_large(ui.painter(), rect.center().y, k) - rect.center().y);
    fading_text(ui.painter(), room.with_min_x((room.right() - wide).max(room.left())).translate(low), now, text(12.0 * k), color);
    let end = pos2(rect.right() - 13.0 * k, rect.center().y);
    icons::scaled(ui.painter(), end, k, |p| icons::arrow(p, end, color, false));
    response
}

/// For the menus egui frames by itself: the ones that open from a row.
pub fn menu_style(style: &mut egui::Style, glass: bool) {
    let look = pane(glass, Pane::Raised);
    let v = &mut style.visuals;
    (v.window_fill, v.window_stroke, v.popup_shadow, v.menu_corner_radius) = (look.fill, look.stroke, look.shadow, look.corner_radius);
    style.spacing.menu_margin = Margin::same(MENU_MARGIN);
    style.spacing.item_spacing.y = 0.0;
}

pub fn menu_rule(ui: &mut Ui) {
    let (_, rect, _) = menu_place(ui, 9.0);
    hairline(ui.painter(), rect.x_range().shrink(8.0), rect.center().y, veil(10.0));
}

/// One device pixel, on a pixel.
pub fn hairline(p: &Painter, x: egui::Rangef, y: f32, color: Color32) {
    let px = 1.0 / p.pixels_per_point();
    let y = (y / px).floor() * px;
    p.rect_filled(Rect::from_x_y_ranges(x, y..=y + px), 0.0, color);
}

/// The middle of a picture, in the shape of the place it fills.
pub fn crop(picture: Vec2, place: Vec2) -> Rect {
    let (have, want) = (picture.x / picture.y.max(1.0), place.x / place.y.max(0.1));
    let keep = if have > want { vec2(want / have, 1.0) } else { vec2(1.0, have / want) };
    Rect::from_center_size(pos2(0.5, 0.5), keep)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_lifted_has_a_shadow_that_fades_with_it() {
        let dot = |color| Shape::circle_filled(pos2(50.0, 50.0), 4.0, color);
        // what is left of the light under all copies of it
        let left = |shape: Shape, opacity: f32| {
            let all = shadows(&[shape], opacity);
            let dots = all.iter().map(|s| if let Shape::Circle(dot) = s { dot } else { panic!("{s:?}") });
            assert!(dots.clone().all(|dot| dot.center != pos2(50.0, 50.0) && dot.fill == Color32::from_black_alpha(dot.fill.a())));
            dots.map(|dot| 1.0 - f32::from(dot.fill.a()) / 255.0).product::<f32>()
        };
        assert!(left(dot(Color32::WHITE), 1.0) < 0.02);
        for opacity in [0.8, 0.5, 0.25] {
            let left = left(dot(Color32::from_white_alpha((255.0 * opacity) as u8)), opacity);
            assert!((left - (1.0 - opacity)).abs() < 0.12, "{left} at {opacity}");
        }
        assert!(shadows(&[dot(Color32::WHITE), Shape::Noop], 0.0).is_empty() && shadows(&[Shape::Noop], 1.0).is_empty());
    }

    #[test]
    fn a_button_under_the_pointer_gets_an_edge_and_no_shadow() {
        let ground = |strength: f32| shadows(&[Shape::rect_filled(Rect::from_min_size(Pos2::ZERO, vec2(32.0, 32.0)), 6.0, veil(strength))], 1.0);
        assert!(ground(0.0).is_empty());
        let [Shape::Rect(edge)] = &ground(12.0)[..] else { panic!("one edge") };
        assert_eq!((edge.fill, edge.stroke.color.r()), (Color32::TRANSPARENT, 0));
        assert!(ground(42.0).len() > 20, "the part of the ramp that is not in use");
        let plate = Shape::rect_filled(Rect::from_min_size(Pos2::ZERO, vec2(32.0, 20.0)), 4.0, shade(62.0).gamma_multiply(0.3));
        assert!(shadows(&[plate], 1.0).len() > 20, "a dark plate that is fading out is no veil");
    }

    #[test]
    fn the_menu_grows_with_the_window() {
        let sizes = [vec2(320.0, 180.0), vec2(960.0, 540.0), vec2(1280.0, 720.0), vec2(1920.0, 1080.0), vec2(2560.0, 1440.0), vec2(9000.0, 9000.0)];
        assert_eq!(sizes.map(scale_in), [0.8, 0.85, 1.0, 1.25, 1.5, 2.0]);
        // a tall window has no more room beside the menu than a low one
        assert_eq!(scale_in(vec2(640.0, 1400.0)), 0.8);
        // on top of that, or instead of it, whatever somebody has set
        let usual = vec2(960.0, 540.0);
        assert_eq!([(1.0, true), (0.5, true), (0.73, false), (2.0, false)].map(|(size, follows)| menu_scale_in(usual, size, follows)), [0.85, 0.43, 0.73, 2.0]);
        assert!(menu_scale_in(vec2(320.0, 180.0), 2.0, false) * MENU_WIDTH <= 300.0, "never wider than the window");
        let ctx = Context::default();
        for k in [0.43, 0.73, 0.85, 1.0, 1.25, 1.5, 2.0] {
            let mut rows = Vec::new();
            ctx.run_ui(egui::RawInput::default(), |ui| {
                ui.set_width(MENU_WIDTH * k);
                rows = vec![menu_item(ui, "Trim", "T", true, true).rect, menu_more(ui, icons::menu::audio, "Audio", "Original").rect];
            })
            .textures_delta
            .clear();
            assert!(rows.iter().all(|row| (row.width() - MENU_WIDTH * k).abs() < 0.1 && row.height() == (24.0 * k).round()), "{k}: {rows:?}");
        }
    }
}
