//! Things that move. All of it can be turned round half-way, and asks for repaints only while something moves.
//! Values run from 0 to 1; callers map them to pixels or opacity.

use std::f32::consts::TAU;
use std::sync::Arc;

use eframe::egui::epaint::{shape_transform::adjust_colors, ClippedShape};
use eframe::egui::{Context, Id, LayerId, Order};

#[derive(Clone, Copy, Debug)]
struct Spring {
    x: f32,
    v: f32,
    at: f64,
}

impl Spring {
    /// `t` seconds on, critically damped: no bounce, and a new target half-way keeps the speed it has.
    fn step(&mut self, target: f32, response: f32, t: f32) {
        let w = TAU / response;
        let (d, e) = (self.x - target, (-w * t).exp());
        let b = self.v + w * d;
        self.x = target + (d + b * t) * e;
        self.v = (self.v - w * b * t) * e;
        if (self.x - target).abs() < 1e-3 && self.v.abs() < 1e-2 {
            (self.x, self.v) = (target, 0.0);
        }
    }
}

/// `response` is about how long it takes, in seconds: 0.15 for a level, 0.18 for the timeline, 0.25 for anything larger.
pub fn spring(ctx: &Context, id: Id, target: f32, response: f32) -> f32 {
    let (now, dt) = ctx.input(|i| (i.time, i.stable_dt));
    let jump = reduced(ctx);
    let s = ctx.data_mut(|d| {
        let s = d.get_temp_mut_or_insert_with(id, || Spring { x: target, v: 0.0, at: now });
        // a long sleep counts as one frame; asked twice in a frame, it stands still
        let t = ((now - s.at) as f32).clamp(0.0, dt.min(1.0 / 30.0));
        s.at = now;
        if jump {
            (s.x, s.v) = (target, 0.0);
        } else {
            s.step(target, response, t);
        }
        *s
    });
    if s.x != target {
        ctx.request_repaint();
    }
    s.x
}

/// Put a spring somewhere at once, for example at 0 so that it grows from there.
pub fn restart(ctx: &Context, id: Id, x: f32) {
    let at = ctx.input(|i| i.time);
    ctx.data_mut(|d| d.insert_temp(id, Spring { x, v: 0.0, at }));
}

/// A fade with its own time each way. egui's eased version jumps when turned round, so: linear inside, smooth outside.
pub fn fade(ctx: &Context, id: Id, on: bool, seconds_in: f32, seconds_out: f32) -> f32 {
    let t = ctx.animate_bool_with_time(id, on, if on { seconds_in } else { seconds_out });
    t * t * (3.0 - 2.0 * t)
}

fn reduced_id() -> Id {
    Id::unique("reduced-motion")
}

/// Whether Windows' "Animation effects" is off: then things fade, but don't travel or grow.
pub fn reduced(ctx: &Context) -> bool {
    ctx.data(|d| d.get_temp::<bool>(reduced_id())).unwrap_or(false)
}

pub fn set_reduced(ctx: &Context, reduced: bool) {
    ctx.data_mut(|d| d.insert_temp(reduced_id(), reduced));
}

#[derive(Clone)]
struct Ghost {
    shapes: Arc<Vec<ClippedShape>>,
    order: Order,
    closed: Option<f64>,
}

/// Fades out something that is already gone, so that nothing waits for the fade. Call each frame with its layer while it
/// is open, after it is drawn, and with None once it is closed.
pub fn ghost(ctx: &Context, id: Id, layer: Option<LayerId>, seconds: f32) {
    if let Some(layer) = layer {
        let shapes = ctx.graphics(|g| g.get(layer).map(|l| l.all_entries().cloned().collect::<Vec<_>>())).unwrap_or_default();
        ctx.data_mut(|d| d.insert_temp(id, Ghost { shapes: Arc::new(shapes), order: layer.order, closed: None }));
        return;
    }
    let Some(mut ghost) = ctx.data(|d| d.get_temp::<Ghost>(id)) else { return };
    let now = ctx.input(|i| i.time);
    let left = 1.0 - (now - *ghost.closed.get_or_insert(now)) as f32 / seconds;
    if left <= 0.0 {
        ctx.data_mut(|d| d.remove::<Ghost>(id));
        return;
    }
    let to = LayerId::new(ghost.order, id);
    ctx.graphics_mut(|layers| {
        for clipped in ghost.shapes.iter() {
            let mut shape = clipped.shape.clone();
            adjust_colors(&mut shape, move |color| *color = color.gamma_multiply(left));
            layers.entry(to).add(clipped.clip_rect, shape);
        }
    });
    ctx.data_mut(|d| d.insert_temp(id, ghost));
    ctx.request_repaint();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(spring: &mut Spring, target: f32, seconds: f32) -> Vec<f32> {
        (0..(seconds * 240.0) as usize)
            .map(|_| {
                spring.step(target, 0.2, 1.0 / 240.0);
                spring.x
            })
            .collect()
    }

    #[test]
    fn springs_arrive_without_bouncing() {
        let mut s = Spring { x: 0.0, v: 0.0, at: 0.0 };
        let path = run(&mut s, 1.0, 0.4);
        assert!(path.windows(2).all(|w| w[1] >= w[0]), "went back on itself");
        assert!(path.iter().all(|x| *x <= 1.0), "shot past");
        assert!(path[47] > 0.97, "{} after one response", path[47]);
        assert_eq!(s.x, 1.0);
    }

    #[test]
    fn turning_round_half_way_does_not_jump() {
        let mut s = Spring { x: 0.0, v: 0.0, at: 0.0 };
        let out = run(&mut s, 1.0, 0.05);
        let back = run(&mut s, 0.0, 0.4);
        let largest = out.windows(2).chain(back.windows(2)).map(|w| (w[1] - w[0]).abs()).fold(0.0, f32::max);
        assert!((back[0] - out.last().unwrap()).abs() <= largest);
        assert_eq!(s.x, 0.0);
    }

    #[test]
    fn the_frame_rate_makes_no_difference() {
        let at = |steps: usize| {
            let mut s = Spring { x: 0.0, v: 0.0, at: 0.0 };
            (0..steps).for_each(|_| s.step(1.0, 0.25, 0.1 / steps as f32));
            s.x
        };
        assert!((at(6) - at(24)).abs() < 1e-4);
    }
}
