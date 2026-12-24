use std::cell::{Cell, OnceCell};

use objc2::rc::Retained;
use objc2::{define_class, msg_send, DefinedClass, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{NSApplication, NSBezierPath, NSColor, NSView};
use objc2_foundation::{ns_string, NSObjectProtocol, NSPoint, NSRect, NSSize};

use crate::desktop::Progress;

const BAR_WIDTH: f64 = 0.8;
const BAR_HEIGHT: f64 = 0.14;
const BAR_FROM_BELOW: f64 = 0.12;

define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "MVPDockIcon"]
    #[ivars = Cell<f64>]
    struct IconWithBar;

    unsafe impl NSObjectProtocol for IconWithBar {}

    impl IconWithBar {
        #[unsafe(method(drawRect:))]
        fn draw(&self, _dirty: NSRect) {
            let whole = self.bounds();
            if let Some(icon) = NSApplication::sharedApplication(self.mtm()).applicationIconImage() {
                icon.drawInRect(whole);
            }
            let bar = bar_in(whole.size, 1.0);
            NSColor::blackColor().colorWithAlphaComponent(0.7).setFill();
            pill(bar).fill();
            NSColor::whiteColor().setFill();
            pill(bar_in(whole.size, self.ivars().get())).fill();
        }
    }
);

fn bar_in(icon: NSSize, part: f64) -> NSRect {
    let (width, height) = (icon.width * BAR_WIDTH, icon.height * BAR_HEIGHT);
    let filled = if part > 0.0 { (width * part).max(height) } else { 0.0 };
    NSRect::new(NSPoint::new((icon.width - width) / 2.0, icon.height * BAR_FROM_BELOW), NSSize::new(filled, height))
}

fn pill(area: NSRect) -> Retained<NSBezierPath> {
    let radius = area.size.width.min(area.size.height) / 2.0;
    NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(area, radius, radius)
}

pub struct Dock {
    shown: Cell<Progress>,
    icon: OnceCell<Retained<IconWithBar>>,
}

impl Default for Dock {
    fn default() -> Dock {
        Dock { shown: Cell::new(Progress::None), icon: OnceCell::new() }
    }
}

impl Dock {
    pub fn show(&self, progress: Progress) {
        let progress = in_steps(progress);
        if self.shown.replace(progress) == progress {
            return;
        }
        let Some(main) = MainThreadMarker::new() else { return };
        let tile = NSApplication::sharedApplication(main).dockTile();
        tile.setBadgeLabel((progress == Progress::Failed).then_some(ns_string!("!")));
        match filled(progress) {
            Some(part) => {
                let icon = self.icon.get_or_init(|| {
                    let icon = IconWithBar::alloc(main).set_ivars(Cell::new(0.0));
                    unsafe { msg_send![super(icon), initWithFrame: NSRect::new(NSPoint::new(0.0, 0.0), tile.size())] }
                });
                icon.ivars().set(part);
                tile.setContentView(Some(icon));
            }
            None => tile.setContentView(None),
        }
        tile.display();
    }
}

fn in_steps(progress: Progress) -> Progress {
    match progress {
        Progress::Part(part) => Progress::Part((part.clamp(0.0, 1.0) * 100.0).round() / 100.0),
        other => other,
    }
}

fn filled(progress: Progress) -> Option<f64> {
    match progress {
        Progress::Busy => Some(0.0),
        Progress::Part(part) => Some(f64::from(part)),
        Progress::None | Progress::Failed => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_icon_is_drawn_again_only_for_a_whole_percent() {
        assert_eq!(in_steps(Progress::Part(0.501)), in_steps(Progress::Part(0.5)));
        assert_ne!(in_steps(Progress::Part(0.51)), in_steps(Progress::Part(0.5)));
        assert_eq!([Progress::None, Progress::Busy, Progress::Part(1.0), Progress::Failed].map(filled), [None, Some(0.0), Some(1.0), None]);
    }

    #[test]
    fn the_bar_grows_from_the_left_and_is_never_a_sliver() {
        let widths = [0.0, 0.01, 0.5, 1.0].map(|part| bar_in(NSSize::new(100.0, 100.0), part).size.width.round());
        assert_eq!(widths, [0.0, 14.0, 40.0, 80.0]);
    }
}
