//! Colours that come out right on every screen. A file says how its numbers stand for colours, or says nothing, and
//! players that don't look, or guess, show it too pale, too dark or tinted. So what is made for sharing is brought to
//! the one form they all assume, and says so: BT.709 in the limited range, with HDR toned down to it.

use crate::ffmpeg::{command, run, Tools, PATIENCE};
use crate::probe::{Colour, Video};

/// What reads as white in HDR, in candelas per square metre: games and Windows draw their menus at about this.
const HDR_WHITE: f64 = 203.0;
/// And the brightest highlights to make room for.
const HDR_PEAK: f64 = 1000.0;

/// The filters this ffmpeg has for the job. Builds differ, and older or slimmer ones have neither.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Filters {
    zscale: bool,
    libplacebo: bool,
}

impl Filters {
    #[cfg(test)]
    pub const ALL: Filters = Filters { zscale: true, libplacebo: true };

    /// Asks ffmpeg, but only when the picture needs them.
    pub fn needed_for(tools: &Tools, video: &Video) -> Filters {
        let (true, Ok(ffmpeg)) = (video.colour.is_hdr() || is_wide(&video.colour), tools.ffmpeg()) else { return Filters::default() };
        let listed = run(command(ffmpeg).args(["-hide_banner", "-filters"]), PATIENCE).map_or(String::new(), |ran| ran.text().into_owned());
        let has = |name: &str| listed.lines().any(|line| line.split_whitespace().nth(1) == Some(name));
        Filters { zscale: has("zscale") && has("tonemap"), libplacebo: has("libplacebo") }
    }
}

/// More colours than an ordinary screen has.
fn is_wide(colour: &Colour) -> bool {
    colour.primaries == "bt2020"
}

/// The same labels with the gaps filled the way players fill them.
fn assumed(video: &Video) -> Colour {
    let or = |said: &str, else_: &str| if said.is_empty() { else_.to_string() } else { said.to_string() };
    let c = &video.colour;
    let (primaries, transfer, matrix) = if c.is_hdr() || is_wide(c) {
        ("bt2020", "bt2020-10", "bt2020nc")
    } else if video.width.min(video.height) >= 720 {
        ("bt709", "bt709", "bt709")
    } else {
        ("smpte170m", "smpte170m", "smpte170m")
    };
    // older formats call the full range by another pixel format
    let range = if video.pix_fmt.starts_with("yuvj") { "pc" } else { "tv" };
    Colour { primaries: or(&c.primaries, primaries), transfer: or(&c.transfer, transfer), matrix: or(&c.matrix, matrix), range: or(&c.range, range) }
}

fn label(c: &Colour) -> String {
    format!("setparams=range={}:color_primaries={}:color_trc={}:colorspace={}", c.range, c.primaries, c.transfer, c.matrix)
}

fn ordinary() -> Colour {
    let bt709 = || "bt709".to_string();
    Colour { primaries: bt709(), transfer: bt709(), matrix: bt709(), range: "tv".into() }
}

/// Filters from the picture as it is decoded to one of `width` x `height` that every screen shows right.
/// `format` is ffmpeg's name for the pixels wanted: "yuv420p" for video, "rgba" for a still, "bgra" for the pictures of a GIF.
pub(crate) fn for_every_screen(video: &Video, filters: Filters, width: u32, height: u32, format: &str) -> Vec<String> {
    let from = assumed(video);
    let still = format != "yuv420p";
    let resized = (width, height) != (video.width, video.height) || video.stretched;
    let resize = resized.then(|| format!("scale={width}:{height}:flags=lanczos"));
    let mut chain = Vec::new();
    if from != video.colour {
        chain.push(label(&from));
    }
    let mut to = ordinary();
    if (from.is_hdr() || is_wide(&from)) && filters.zscale {
        // made smaller first, because the rest is slow
        chain.extend(resize);
        if from.is_hdr() {
            // most of the picture stays as bright as it was; only what is near white and above is squeezed together
            chain.push(format!("zscale=t=linear:npl={HDR_WHITE},format=gbrpf32le,tonemap=mobius:param=0.7:desat=0:peak={:.2}", HDR_PEAK / HDR_WHITE));
        }
        chain.push("zscale=p=bt709:t=bt709:m=bt709:r=tv".into());
    } else if from.is_hdr() && filters.libplacebo {
        let range = if still { "pc" } else { "tv" };
        chain.push(format!("libplacebo=w={width}:h={height}:colorspace=bt709:color_primaries=bt709:color_trc=bt709:range={range}"));
    } else if from.is_hdr() && !still {
        // nothing here can tone it down. With its labels kept, players that know HDR still show it right
        chain.extend(resize);
        to = from.clone();
    } else if still {
        chain.push(format!("scale={width}:{height}:flags=lanczos+accurate_rnd+full_chroma_int"));
    } else if resized || from.matrix != to.matrix || from.range != to.range {
        chain.push(format!("scale={width}:{height}:flags=lanczos:out_color_matrix=bt709:out_range=tv"));
    }
    chain.push(format!("format={format}"));
    if !still && from != to {
        chain.push(label(&to));
    }
    if video.stretched {
        chain.push("setsar=1".into());
    }
    chain
}

#[cfg(test)]
mod tests {
    use super::*;

    fn video(height: u32, [primaries, transfer, matrix, range]: [&str; 4]) -> Video {
        let colour = Colour { primaries: primaries.into(), transfer: transfer.into(), matrix: matrix.into(), range: range.into() };
        Video { width: height * 16 / 9, height, pix_fmt: "yuv420p".into(), colour, ..Video::default() }
    }

    fn chain(video: &Video, filters: Filters, height: u32, format: &str) -> String {
        for_every_screen(video, filters, height * 16 / 9, height, format).join(",")
    }

    const BT709: &str = "setparams=range=tv:color_primaries=bt709:color_trc=bt709:colorspace=bt709";

    #[test]
    fn ordinary_colours_are_left_alone() {
        let source = video(1080, ["bt709", "bt709", "bt709", "tv"]);
        assert_eq!(chain(&source, Filters::ALL, 1080, "yuv420p"), "format=yuv420p");
        assert_eq!(chain(&source, Filters::ALL, 720, "yuv420p"), "scale=1280:720:flags=lanczos:out_color_matrix=bt709:out_range=tv,format=yuv420p");
    }

    #[test]
    fn gaps_are_filled_as_players_do() {
        // said out loud, because a player guesses anew from the size it was made
        assert_eq!(chain(&video(1080, ["", "", "", ""]), Filters::ALL, 1080, "yuv420p"), format!("{BT709},format=yuv420p"));
        let dvd = chain(&video(480, ["", "", "", ""]), Filters::ALL, 480, "yuv420p");
        assert!(dvd.starts_with("setparams=range=tv:color_primaries=smpte170m:color_trc=smpte170m:colorspace=smpte170m,scale="), "{dvd}");
        assert!(dvd.contains("out_color_matrix=bt709") && dvd.ends_with(BT709), "{dvd}");
        let full = Video { pix_fmt: "yuvj420p".into(), ..video(1080, ["bt709", "bt709", "bt709", ""]) };
        assert!(chain(&full, Filters::ALL, 1080, "yuv420p").contains("range=pc:color_primaries=bt709"));
        assert!(chain(&full, Filters::ALL, 1080, "yuv420p").contains("out_range=tv"));
    }

    #[test]
    fn hdr_is_toned_down_with_what_there_is() {
        let hdr = video(1440, ["bt2020", "smpte2084", "", "tv"]);
        let best = chain(&hdr, Filters::ALL, 1080, "yuv420p");
        assert!(best.starts_with("setparams=range=tv:color_primaries=bt2020:color_trc=smpte2084:colorspace=bt2020nc,scale=1920:1080"), "{best}");
        assert!(best.contains("tonemap=mobius") && best.ends_with(&format!("format=yuv420p,{BT709}")), "{best}");
        let next = chain(&hdr, Filters { zscale: false, libplacebo: true }, 1080, "yuv420p");
        assert!(next.contains("libplacebo=w=1920:h=1080") && next.ends_with(BT709), "{next}");
        // without either the picture stays HDR and says so
        let none = chain(&hdr, Filters::default(), 1080, "yuv420p");
        assert!(none.ends_with("format=yuv420p") && !none.contains("bt709"), "{none}");
    }

    #[test]
    fn stills_are_never_labelled() {
        assert_eq!(chain(&video(1080, ["bt709", "bt709", "bt709", "tv"]), Filters::ALL, 1080, "rgba"), "scale=1920:1080:flags=lanczos+accurate_rnd+full_chroma_int,format=rgba");
        let hdr = chain(&video(1080, ["bt2020", "arib-std-b67", "bt2020nc", "tv"]), Filters::ALL, 1080, "rgba");
        assert!(hdr.contains("tonemap") && hdr.ends_with("format=rgba"), "{hdr}");
    }
}
