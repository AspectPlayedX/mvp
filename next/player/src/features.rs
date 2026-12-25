//! What a player can do without. It is chosen in the setup program and changed in the settings; what isn't wanted is in no
//! menu and has no key. The setup program is built with this file too.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Feature {
    Fit,
    Blur,
    Upscale,
    Vertical,
    Gif,
    Share,
    Recode,
    Merge,
    Volume,
    /// With everything else that needs ffmpeg. Only the setup program leaves it out, as it leaves out ffmpeg then.
    Trim,
}

/// What can be chosen one by one, as it is called.
pub const TOOLS: [(Feature, &str); 9] = [
    (Feature::Fit, "Fit For Discord"),
    (Feature::Blur, "Blur"),
    (Feature::Upscale, "CTT Upscale"),
    (Feature::Vertical, "Vertical Crop"),
    (Feature::Gif, "Export As GIF"),
    (Feature::Share, "Share"),
    (Feature::Recode, "Re-encode"),
    (Feature::Merge, "Merge"),
    (Feature::Volume, "Track Volume"),
];

/// How they are written down.
const KEYS: [(Feature, &str); 10] = [
    (Feature::Fit, "fit"),
    (Feature::Blur, "blur"),
    (Feature::Upscale, "upscale"),
    (Feature::Vertical, "vertical"),
    (Feature::Gif, "gif"),
    (Feature::Share, "share"),
    (Feature::Recode, "recode"),
    (Feature::Merge, "merge"),
    (Feature::Volume, "volume"),
    (Feature::Trim, "trim"),
];

/// The features of a player: all of them, unless some were left out.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Features {
    /// a bit for each
    without: u16,
}

impl Features {
    /// Nothing that needs ffmpeg.
    #[allow(dead_code)]
    pub fn player_only() -> Features {
        Features::default().without_ffmpeg()
    }

    fn without_ffmpeg(mut self) -> Features {
        KEYS.iter().filter(|(feature, _)| *feature != Feature::Volume).for_each(|(feature, _)| self.set(*feature, false));
        self
    }

    pub fn has(self, feature: Feature) -> bool {
        self.without & 1 << feature as u16 == 0
    }

    pub fn set(&mut self, feature: Feature, on: bool) {
        let bit = 1 << feature as u16;
        self.without = if on { self.without & !bit } else { self.without | bit };
    }

    /// From a list of what is left out: "blur,fit".
    pub fn parse(without: &str) -> Features {
        let mut features = Features::default();
        for name in without.split(',').map(str::trim) {
            KEYS.iter().filter(|(_, key)| *key == name).for_each(|(feature, _)| features.set(*feature, false));
        }
        // a list from before there was one of the tools doesn't name that one
        if features.has(Feature::Trim) { features } else { features.without_ffmpeg() }
    }

    /// The same list again.
    pub fn without(self) -> String {
        KEYS.iter().filter(|(feature, _)| !self.has(*feature)).map(|(_, key)| *key).collect::<Vec<_>>().join(",")
    }

    /// As they are in the player's settings file.
    #[allow(dead_code)]
    pub fn in_settings(text: &str) -> Features {
        text.lines().find_map(|line| line.trim().strip_prefix("without=")).map(Features::parse).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_left_out_is_written_down_and_read_again() {
        assert_eq!(Features::default().without(), "");
        assert!(TOOLS.iter().all(|(feature, _)| Features::parse("").has(*feature)));
        let some = Features::parse("fit, blur,nonsense,");
        assert!(!some.has(Feature::Fit) && !some.has(Feature::Blur) && some.has(Feature::Share) && some.has(Feature::Trim));
        assert_eq!(some.without(), "fit,blur");
        assert_eq!(Features::in_settings("volume=30\r\nwithout=fit,blur\r\nglass=true\r\n"), some);
        assert_eq!(Features::in_settings("volume=30\n"), Features::default());
        let mut again = some;
        again.set(Feature::Fit, true);
        again.set(Feature::Blur, true);
        assert_eq!(again, Features::default());
        // each has a bit and a word of its own
        for (feature, key) in KEYS.into_iter().filter(|(feature, _)| *feature != Feature::Trim) {
            assert_eq!(Features::parse(key).without(), key);
            assert!(KEYS.iter().all(|(other, _)| Features::parse(key).has(*other) == (*other != feature)));
        }
    }

    #[test]
    fn a_mere_player_has_nothing_that_needs_ffmpeg() {
        let only = Features::player_only();
        assert!(only.has(Feature::Volume));
        assert_eq!(KEYS.iter().filter(|(feature, _)| only.has(*feature)).count(), 1);
        // it stays one when there are new tools, which no older list leaves out
        assert_eq!(Features::parse("fit,blur,upscale,vertical,share,recode,merge,trim"), only);
        assert!(!Features::parse("trim,volume").has(Feature::Volume));
    }
}
