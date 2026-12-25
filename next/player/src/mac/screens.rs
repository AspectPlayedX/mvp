use objc2::MainThreadMarker;
use objc2_app_kit::NSScreen;
use objc2_foundation::NSRect;

type LeftTopWidthHeight = [i32; 4];

pub struct Screen {
    frame: LeftTopWidthHeight,
    usable: LeftTopWidthHeight,
    scale: f64,
}

pub fn screens() -> Vec<Screen> {
    let Some(main) = MainThreadMarker::new() else { return Vec::new() };
    let all = NSScreen::screens(main);
    let main_height = all.iter().next().map_or(0.0, |main_screen| main_screen.frame().size.height);
    all.iter()
        .map(|screen| Screen {
            frame: from_top_left(screen.frame(), main_height),
            usable: from_top_left(screen.visibleFrame(), main_height),
            scale: screen.backingScaleFactor(),
        })
        .collect()
}

fn from_top_left(from_bottom_left: NSRect, main_height: f64) -> LeftTopWidthHeight {
    let (origin, size) = (from_bottom_left.origin, from_bottom_left.size);
    [origin.x, main_height - origin.y - size.height, size.width, size.height].map(|side| side.round() as i32)
}

pub fn usable_area(screens: &[Screen], point: Option<(i32, i32)>) -> Option<(LeftTopWidthHeight, f64)> {
    let contains = |[left, top, width, height]: LeftTopWidthHeight, (x, y)| (left..left + width).contains(&x) && (top..top + height).contains(&y);
    let main_screen = screens.first();
    let screen = point.and_then(|point| screens.iter().find(|screen| contains(screen.frame, point))).or(main_screen)?;
    Some((screen.usable, screen.scale))
}

#[cfg(test)]
mod tests {
    use super::*;
    use objc2_foundation::{NSPoint, NSSize};

    #[test]
    fn screens_are_counted_from_the_top() {
        let rect = |x: f64, y: f64, w: f64, h: f64| NSRect::new(NSPoint::new(x, y), NSSize::new(w, h));
        let between_menu_bar_and_dock = rect(0.0, 80.0, 1440.0, 795.0);
        assert_eq!(from_top_left(between_menu_bar_and_dock, 900.0), [0, 25, 1440, 795]);
        let larger_with_level_lower_edge = rect(1440.0, 0.0, 2560.0, 1440.0);
        assert_eq!(from_top_left(larger_with_level_lower_edge, 900.0), [1440, -540, 2560, 1440]);
    }

    #[test]
    fn a_point_on_no_screen_falls_back_to_the_main_one() {
        let screens = [
            Screen { frame: [0, 0, 1440, 900], usable: [0, 25, 1440, 795], scale: 2.0 },
            Screen { frame: [1440, -540, 2560, 1440], usable: [1440, -515, 2560, 1415], scale: 1.0 },
        ];
        assert_eq!(usable_area(&screens, Some((2000, -100))), Some(([1440, -515, 2560, 1415], 1.0)));
        assert_eq!(usable_area(&screens, Some((9000, 0))), Some(([0, 25, 1440, 795], 2.0)));
        assert_eq!(usable_area(&screens, None), Some(([0, 25, 1440, 795], 2.0)));
        assert_eq!(usable_area(&[], None), None);
    }
}
