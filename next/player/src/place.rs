//! Where the window is, and where it opens the next time: what Linux and the Mac do alike, for their `native`.

use std::fmt;

/// The picture on the desktop, in pixels; on a Mac in points, which is what its screens are measured in.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spot {
    /// nobody knows on Wayland
    pub at: Option<(i32, i32)>,
    pub size: (i32, i32),
}

/// Where the window opens next time: the picture in pixels of the whole desktop, the scale of the screen it was on, and whether
/// it was maximised. Written out it is one line for the settings file, "640 336 1280 720 96 maximised", with "- -" for a place that
/// isn't known.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Place {
    pub spot: Spot,
    pub dpi: u32,
    pub maximised: bool,
}

impl fmt::Display for Place {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self.spot.at {
            Some((x, y)) => write!(f, "{x} {y}")?,
            None => f.write_str("- -")?,
        }
        write!(f, " {} {} {}", self.spot.size.0, self.spot.size.1, self.dpi)?;
        f.write_str(if self.maximised { " maximised" } else { "" })
    }
}

impl Place {
    /// None if the line makes no sense.
    pub fn parse(line: &str) -> Option<Place> {
        let mut words = line.split_whitespace();
        let mut corner = || {
            let word = words.next()?;
            if word == "-" { Some(None) } else { word.parse().ok().filter(|n| (-100_000..=100_000).contains(n)).map(Some) }
        };
        let (x, y): (Option<i32>, Option<i32>) = (corner()?, corner()?);
        let mut number = |sane: std::ops::RangeInclusive<i32>| words.next()?.parse().ok().filter(|n| sane.contains(n));
        let size = (number(1..=32_000)?, number(1..=32_000)?);
        let dpi = number(48..=960)? as u32;
        Some(Place { spot: Spot { at: x.zip(y), size }, dpi, maximised: words.next() == Some("maximised") })
    }
}

/// `r` moved so far that it lies within `room`, and cut to it where it is too large.
pub fn inside([x, y, w, h]: [i32; 4], room: [i32; 4]) -> [i32; 4] {
    let (w, h) = (w.min(room[2]), h.min(room[3]));
    [x.clamp(room[0], room[0] + room[2] - w), y.clamp(room[1], room[1] + room[3] - h), w, h]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_place_survives_being_written_down() {
        for line in ["640 336 1280 720 96", "-1900 40 960 540 144 maximised", "- - 1280 720 192"] {
            assert_eq!(Place::parse(line).unwrap().to_string(), line);
        }
        for line in ["", "640 336 1280", "640 336 0 720 96", "640 336 1280 720 5", "a b c d e"] {
            assert_eq!(Place::parse(line), None, "{line}");
        }
    }

    #[test]
    fn a_window_from_a_screen_that_is_gone_moves_onto_one_that_is_there() {
        let room = [0, 0, 2560, 1392];
        assert_eq!(inside([2700, 300, 1280, 720], room), [1280, 300, 1280, 720]);
        assert_eq!(inside([-300, 1300, 1280, 720], room), [0, 672, 1280, 720]);
        assert_eq!(inside([100, 100, 3000, 2000], room), room);
        assert_eq!(inside([100, 100, 1280, 720], room), [100, 100, 1280, 720]);
    }
}
