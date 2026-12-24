//! How subtitles look: what there is to choose, how it is kept in the settings file, and what mpv calls it.

/// Red, green, blue and how opaque, not multiplied with each other.
pub type Rgba = [u8; 4];

const WHITE: Rgba = [255, 255, 255, 255];
const BLACK: Rgba = [0, 0, 0, 255];
/// Letters as high as mpv has them, on a picture 720 high.
const SIZE: f64 = 38.0;
/// How far a background reaches around the words, on that same picture.
const AROUND: f64 = 5.0;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Side {
    Left,
    #[default]
    Middle,
    Right,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Look {
    /// empty for the system's own
    pub font: String,
    /// in percent, as is `raised`
    pub size: f64,
    pub bold: bool,
    pub italic: bool,
    pub color: Rgba,
    /// what follows is measured on a picture 720 high
    pub outline: f64,
    pub outline_color: Rgba,
    pub shadow: f64,
    pub shadow_color: Rgba,
    /// a plate behind the words; it takes the shadow's place
    pub plate: bool,
    pub plate_color: Rgba,
    /// how soft the edges are
    pub blur: f64,
    /// how far up the picture they stand
    pub raised: f64,
    pub side: Side,
    /// how far they keep from the left and right edges
    pub margin: f64,
    pub letter_gap: f64,
    pub line_gap: f64,
    /// they may stand on the black bars
    pub on_bars: bool,
    /// subtitles that bring a look of their own get this one as well
    pub over_styled: bool,
}

impl Default for Look {
    fn default() -> Look {
        Look {
            font: String::new(),
            size: 100.0,
            bold: false,
            italic: false,
            color: WHITE,
            outline: 1.75,
            outline_color: BLACK,
            shadow: 0.0,
            shadow_color: [0, 0, 0, 175],
            plate: false,
            plate_color: [0, 0, 0, 160],
            blur: 0.0,
            raised: 0.0,
            side: Side::Middle,
            margin: 20.0,
            letter_gap: 0.0,
            line_gap: 0.0,
            on_bars: true,
            over_styled: true,
        }
    }
}

const SIDES: [(&str, Side); 3] = [("left", Side::Left), ("center", Side::Middle), ("right", Side::Right)];

impl Look {
    /// Take in a line of the settings file, if it makes sense. False when it isn't about subtitles.
    pub fn read(&mut self, key: &str, value: &str) -> bool {
        let number = |into: &mut f64, least: f64, most: f64| {
            *into = value.parse().ok().filter(|v: &f64| v.is_finite()).map_or(*into, |v| v.clamp(least, most));
        };
        let flag = |into: &mut bool| *into = value.parse().unwrap_or(*into);
        let color = |into: &mut Rgba| *into = rgba(value).unwrap_or(*into);
        match key {
            "sub_font" => self.font = value.into(),
            "sub_size" => number(&mut self.size, 25.0, 400.0),
            "sub_bold" => flag(&mut self.bold),
            "sub_italic" => flag(&mut self.italic),
            "sub_color" => color(&mut self.color),
            "sub_outline" => number(&mut self.outline, 0.0, 10.0),
            "sub_outline_color" => color(&mut self.outline_color),
            "sub_shadow" => number(&mut self.shadow, 0.0, 10.0),
            "sub_shadow_color" => color(&mut self.shadow_color),
            "sub_background" => flag(&mut self.plate),
            "sub_background_color" => color(&mut self.plate_color),
            "sub_blur" => number(&mut self.blur, 0.0, 10.0),
            "sub_height" => number(&mut self.raised, 0.0, 100.0),
            "sub_align" => self.side = SIDES.iter().find(|(name, _)| *name == value).map_or(self.side, |(_, side)| *side),
            "sub_margin" => number(&mut self.margin, 0.0, 400.0),
            "sub_letter_spacing" => number(&mut self.letter_gap, -5.0, 10.0),
            "sub_line_spacing" => number(&mut self.line_gap, -20.0, 60.0),
            "sub_on_bars" => flag(&mut self.on_bars),
            "sub_over_styled" => flag(&mut self.over_styled),
            _ => return false,
        }
        true
    }

    /// The lines for the settings file.
    pub fn lines(&self) -> Vec<String> {
        let side = SIDES.iter().find(|(_, side)| *side == self.side).map_or("", |(name, _)| name);
        let color = |[r, g, b, a]: Rgba| format!("#{r:02X}{g:02X}{b:02X}{a:02X}");
        vec![
            format!("sub_font={}", self.font.replace(['\r', '\n'], " ")),
            format!("sub_size={}", self.size),
            format!("sub_bold={}", self.bold),
            format!("sub_italic={}", self.italic),
            format!("sub_color={}", color(self.color)),
            format!("sub_outline={}", self.outline),
            format!("sub_outline_color={}", color(self.outline_color)),
            format!("sub_shadow={}", self.shadow),
            format!("sub_shadow_color={}", color(self.shadow_color)),
            format!("sub_background={}", self.plate),
            format!("sub_background_color={}", color(self.plate_color)),
            format!("sub_blur={}", self.blur),
            format!("sub_height={}", self.raised),
            format!("sub_align={side}"),
            format!("sub_margin={}", self.margin),
            format!("sub_letter_spacing={}", self.letter_gap),
            format!("sub_line_spacing={}", self.line_gap),
            format!("sub_on_bars={}", self.on_bars),
            format!("sub_over_styled={}", self.over_styled),
        ]
    }

    /// What mpv has to be told. An `older` one draws a plate as soon as there is a colour for it, and has other names for
    /// some of this; it doesn't mind being told both.
    pub fn options(&self, older: bool) -> Vec<(&'static str, String)> {
        let color = |[r, g, b, a]: Rgba| format!("#{a:02X}{r:02X}{g:02X}{b:02X}");
        let word = |on: bool| if on { "yes" } else { "no" }.to_owned();
        // as it comes, subtitles with a look of their own keep it
        let force = self.over_styled && *self != Look { over_styled: true, ..Look::default() };
        let behind = match (self.plate, older) {
            (true, _) => self.plate_color,
            (false, true) => [0; 4],
            (false, false) => self.shadow_color,
        };
        // an mpv that overrides a style leaves these of it alone
        let weight = |on: bool| if on { -1 } else { 0 };
        let mut own = format!("Bold={},Italic={}", weight(self.bold), weight(self.italic));
        // signs stand where they belong, unless all is to be at one side
        match self.side {
            Side::Left => own += ",Alignment=1",
            Side::Middle => {}
            Side::Right => own += ",Alignment=3",
        }
        vec![
            ("sub-font", if self.font.is_empty() { "sans-serif".into() } else { self.font.clone() }),
            ("sub-font-size", format!("{:.2}", SIZE * self.size / 100.0)),
            ("sub-bold", word(self.bold)),
            ("sub-italic", word(self.italic)),
            ("sub-color", color(self.color)),
            ("sub-border-size", self.outline.to_string()),
            ("sub-border-color", color(self.outline_color)),
            ("sub-border-style", if self.plate { "background-box" } else { "outline-and-shadow" }.into()),
            ("sub-shadow-offset", if self.plate { AROUND } else { self.shadow }.to_string()),
            // one and the same in a newer mpv: the last counts
            ("sub-shadow-color", color(self.shadow_color)),
            ("sub-back-color", color(behind)),
            ("sub-blur", self.blur.to_string()),
            ("sub-pos", (100.0 - self.raised).to_string()),
            ("sub-align-x", match self.side {
                Side::Left => "left",
                Side::Middle => "center",
                Side::Right => "right",
            }.into()),
            ("sub-margin-x", format!("{:.0}", self.margin)),
            ("sub-margin-y", "34".into()),
            ("sub-spacing", self.letter_gap.to_string()),
            (if older { "sub-ass-line-spacing" } else { "sub-line-spacing" }, self.line_gap.to_string()),
            ("sub-use-margins", word(self.on_bars)),
            ("sub-ass-style-overrides", if force { own } else { String::new() }),
            ("sub-ass-override", if force { "force" } else if older { "yes" } else { "scale" }.into()),
        ]
    }
}

pub fn rgba(text: &str) -> Option<Rgba> {
    let digits = text.strip_prefix('#').filter(|d| d.len() == 8 && d.is_ascii())?;
    let mut color = [0; 4];
    for (i, part) in color.iter_mut().enumerate() {
        *part = u8::from_str_radix(&digits[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(color)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn other() -> Look {
        Look {
            font: "Comic Sans MS".into(),
            size: 145.0,
            bold: true,
            italic: true,
            color: [255, 221, 0, 230],
            outline: 3.25,
            outline_color: [10, 20, 30, 40],
            shadow: 2.5,
            shadow_color: [1, 2, 3, 4],
            plate: true,
            plate_color: [9, 8, 7, 6],
            blur: 1.5,
            raised: 12.0,
            side: Side::Right,
            margin: 60.0,
            letter_gap: -1.5,
            line_gap: 8.0,
            on_bars: false,
            over_styled: false,
        }
    }

    #[test]
    fn a_look_comes_back_as_it_was_kept() {
        for look in [Look::default(), other()] {
            let mut read = if look == Look::default() { other() } else { Look::default() };
            for line in look.lines() {
                let (key, value) = line.split_once('=').unwrap();
                assert!(read.read(key, value), "{line}");
            }
            assert_eq!(read, look);
        }
        let mut look = Look::default();
        for (key, value) in [("sub_size", "big"), ("sub_color", "#12"), ("sub_color", "#ÄÄÄÄ"), ("sub_align", "up")] {
            assert!(look.read(key, value));
        }
        assert!(!look.read("sub_size_", "1"));
        assert_eq!(look, Look::default());
        assert!(look.read("sub_size", "9000"));
        assert_eq!(look.size, 400.0);
    }

    #[test]
    fn styled_subtitles_are_left_alone_until_there_is_a_look() {
        let option = |look: &Look, older: bool, what: &str| look.options(older).into_iter().find(|(name, _)| *name == what).unwrap().1;
        let told = |look: &Look, older: bool| option(look, older, "sub-ass-override");
        assert_eq!(option(&Look::default(), false, "sub-ass-style-overrides"), "");
        assert_eq!(option(&Look { bold: true, side: Side::Right, ..Look::default() }, false, "sub-ass-style-overrides"), "Bold=-1,Italic=0,Alignment=3");
        assert_eq!(option(&other(), false, "sub-ass-style-overrides"), "");
        assert_eq!(told(&Look::default(), false), "scale");
        assert_eq!(told(&Look::default(), true), "yes");
        assert_eq!(told(&Look { bold: true, ..Look::default() }, false), "force");
        assert_eq!(told(&other(), false), "scale");
    }
}
