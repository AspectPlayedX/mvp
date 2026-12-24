//! What a file's name says to a person. Recorders name clips by the clock, chat programs by numbers nobody can read, and
//! films carry their whole make-up along; a list of those tells nothing. The file keeps its name: sorting and renaming go by
//! that, and searching by both.

use std::path::Path;
use std::time::{Duration, SystemTime};

use crate::clock::{minutes_from, time_of_day, Day};
use crate::folder;

/// What recorders call whatever they record. A clip with such a name is known by its time.
const PLAIN: [&str; 18] = [
    "replay", "recording", "clip", "video", "vid", "capture", "screen", "desktop", "screen recording", "screen capture", "screenrecord", "screenrecorder", "obs", "mvi", "img", "pxl",
    "bandicam", "screencast",
];

/// The parts of a name.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Told {
    /// what is left of it: "Replay", "Rocket League", or all of a name that somebody gave
    pub title: String,
    /// when it was recorded, by the clock on the wall: year, month, day, hour, minute
    pub recorded: Option<[u32; 5]>,
    /// where it was cut out of that recording, in seconds
    pub cut: Option<[f64; 2]>,
    /// what was made of it: "Converted", "Blur", "Discord 20 MB"
    pub note: String,
    /// whoever named it did so by hand
    pub given: bool,
    /// a film or an episode
    pub film: bool,
    pub year: Option<u32>,
}

/// What stands under a clip's picture: what it is known by, and what else there is to say.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Caption {
    pub title: String,
    pub more: String,
}

impl Caption {
    /// In one line.
    pub fn whole(&self) -> String {
        if self.more.is_empty() { self.title.clone() } else { format!("{}, {}", self.title, self.more) }
    }

    /// One more thing to say, after the others.
    pub fn add(&mut self, more: &str) {
        if !self.more.is_empty() && !more.is_empty() {
            self.more += " · ";
        }
        self.more += more;
    }

    /// As much of what there is to say as fits. What stands last goes first, and nothing is cut in the middle.
    pub fn fitting(&self, fits: impl Fn(&str) -> bool) -> &str {
        let mut left = self.more.as_str();
        while !left.is_empty() && !fits(left) {
            left = left.rfind(" · ").map_or("", |at| &left[..at]);
        }
        left
    }
}

impl Told {
    fn is_plain(&self) -> bool {
        let word = self.title.trim_end_matches(|c: char| c.is_ascii_digit() || c == ' ').to_lowercase();
        PLAIN.contains(&word.as_str())
    }

    /// When it was recorded, if that isn't when the file was made, and by which of the two it goes.
    fn times(&self, made: SystemTime) -> (Option<SystemTime>, SystemTime) {
        let ago = self.recorded.map(|then| minutes_from(then.map(i64::from), made)).filter(|ago| *ago > 2);
        let recorded = ago.and_then(|ago| made.checked_sub(Duration::from_secs(ago as u64 * 60)));
        // where the clocks have changed in between, that is an hour off
        let recorded = recorded.zip(self.recorded).map(|(at, then)| {
            let off = minutes_from(then.map(i64::from), at);
            let by = Duration::from_secs(off.unsigned_abs() * 60);
            if off > 0 { at - by } else { at + by }
        });
        // One that was cut or made into something else is known by when that was done, and a copy by when it was recorded
        (recorded, recorded.filter(|_| self.cut.is_none()).unwrap_or(made))
    }

    /// For a clip that was made then. `under`: the day that is told already, where the page goes from day to day.
    pub fn caption(self, made: SystemTime, under: Option<Day>, today: Day) -> Caption {
        let (recorded, at) = self.times(made);
        let (time, day) = (time_of_day(at), Day::of(at));
        let when = if under == Some(day) { time } else { format!("{} {time}", day.told(today)) };
        let (title, mut more) = if self.is_replay() {
            (when, Vec::new())
        } else if self.is_timed() {
            (when, vec![self.title.clone()])
        } else if self.film {
            // when somebody got hold of a film says nothing about it
            (self.title.clone(), self.year.map(|year| year.to_string()).into_iter().collect())
        } else {
            (self.title.clone(), vec![when])
        };
        if self.cut.is_some() {
            more.push(recorded.map_or("Cut".into(), |from| {
                let on = Day::of(from);
                let day = if on == day { String::new() } else { on.told(today) + " " };
                format!("Cut From {day}{}", time_of_day(from))
            }));
        }
        if !self.note.is_empty() {
            more.push(self.note);
        }
        Caption { title, more: more.join(" · ") }
    }

    fn is_replay(&self) -> bool {
        !self.given && ["replay", "recording"].iter().any(|word| self.title.eq_ignore_ascii_case(word))
    }

    /// Whether it is known by its time.
    fn is_timed(&self) -> bool {
        self.is_plain() && !self.given
    }
}

/// The file's name as it is, and when the clip was made. When somebody got hold of a film says nothing about it.
pub fn by_file(path: &Path, made: SystemTime, today: Day) -> Caption {
    let told = told(path);
    let (_, at) = told.times(made);
    let more = if told.film { String::new() } else { format!("{} {}", Day::of(at).told(today), time_of_day(at)) };
    Caption { title: folder::name(path), more }
}

/// The same where the names are what a list goes by: what is known by its time elsewhere has its file's name there.
pub fn by_name(path: &Path, made: SystemTime, today: Day) -> Caption {
    let told = told(path);
    // with words behind the date it is still listed by what stands before them
    let behind = told.given && told.recorded.is_some();
    if told.is_timed() || behind { by_file(path, made, today) } else { told.caption(made, None, today) }
}

/// Whether every word that was typed is in the name of the file or in what is said of it.
pub fn finds(path: &Path, made: SystemTime, today: Day, typed: &str) -> bool {
    folder::matches(path, typed) || {
        let said = format!("{} {}", folder::name(path), told(path).caption(made, None, today).whole()).to_lowercase();
        typed.to_lowercase().split_whitespace().all(|word| said.contains(word))
    }
}

pub fn told(path: &Path) -> Told {
    let name = folder::name(path);
    read(&name).filter(|told| !told.title.is_empty()).unwrap_or(Told { title: name, given: true, ..Told::default() })
}

fn read(name: &str) -> Option<Told> {
    let (mut rest, mut notes, mut cut, mut ours) = (name, Vec::new(), None, false);
    // what was made of it, one thing after another, from the last to the first
    loop {
        if let (front, Some([from, to])) = split_cut(rest) {
            // where a cut of a cut is in the recording
            cut = Some(cut.map_or([from, to], |[a, b]: [f64; 2]| [from + a, from + b]));
            rest = front;
            continue;
        }
        let (front, note) = split_note(rest);
        // a longer one is the year of a film
        let number = (1..4).contains(&note.len()) && note.bytes().all(|b| b.is_ascii_digit());
        if !is_ours(note) && !number && note != "Copy" {
            break;
        }
        ours |= is_ours(note);
        // "- Copy (2)" is one copy and not two
        if note != "Copy" || !notes.first().is_some_and(|first: &String| first.starts_with("Copy ")) {
            notes.insert(0, if number { format!("Copy {note}") } else { capital(note.split(" ~").next().unwrap_or(note)) });
        }
        rest = front;
    }
    let (rest, date) = split_date(rest);
    let (dated, given) = (date.is_some(), date.as_ref().map_or("", |date| date.words));
    let mut told = Told { recorded: date.as_ref().and_then(|date| date.recorded), cut, ..Told::default() };
    let numbered = without_number(rest);
    let words = if let Some(words) = numbered {
        words.replace('_', " ")
    } else if let Some((title, year, shape)) = film(rest).filter(|_| !dated) {
        (told.film, told.year) = (true, year);
        if !shape.is_empty() {
            notes.insert(0, shape);
        }
        title
    } else {
        let words = rest.trim_matches(|c: char| c == ' ' || c == '-' || c == '_');
        let words = ["_replay", " from", " From"].iter().find_map(|end| words.strip_suffix(end)).filter(|_| dated).unwrap_or(words);
        // a recorder that puts no spaces in the name of a game
        if dated && !words.contains(' ') { words.replace('_', " ") } else { words.to_owned() }
    };
    told.given = !dated && numbered.is_none() && !told.film;
    // this one writes the time in Greenwich
    if words.eq_ignore_ascii_case("pxl") {
        told.recorded = None;
    }
    // a name that is nothing but a date is a recording all the same
    told.title = if words.is_empty() && dated { "Recording".into() } else { words };
    if !given.is_empty() {
        // the best there is; what the recorder said comes after it
        if !told.is_plain() {
            notes.insert(0, std::mem::take(&mut told.title));
        }
        (told.title, told.given) = (given.to_owned(), true);
    }
    told.note = notes.join(" · ");
    (dated || cut.is_some() || told.film || numbered.is_some() || ours).then_some(told)
}

/// "(Discord 20 MB)" at the end, or " - blur": what was made of it.
fn split_note(name: &str) -> (&str, &str) {
    let last = || if name.ends_with(')') { name.rfind(" (") } else { name.rfind(" - ").filter(|at| name[*at + 3..].chars().all(char::is_alphabetic)) };
    // Blur can say how it was set, and has a pair of brackets of its own there. What was made of it after that stands behind
    let ours = |at: &usize| is_ours(name[*at..].trim_matches(|c| "()- ".contains(c)));
    let set = |at: &usize| {
        let set = &name[at + " - blur ~ ".len()..];
        set.find(')').map_or(!set.contains(' '), |end| end + 1 == set.len())
    };
    let at = last().filter(ours).or_else(|| name.rfind(" - blur ~ ").filter(set)).or_else(last);
    at.map_or((name, ""), |at| (&name[..at], name[at..].trim_matches(|c| "()- ".contains(c))))
}

/// What this player adds to the names of what it makes. Anything else belongs to a name that somebody gave.
fn is_ours(note: &str) -> bool {
    let word = note.to_lowercase();
    ["converted", "blur", "merged", "vertical", "upscaled"].contains(&word.as_str()) || word.starts_with("blur ~ ") || (word.starts_with("discord ") && word.ends_with(" mb"))
}

/// "-00.00.09.853-00.00.15.900" at the end, as this player and others name what they cut.
fn split_cut(name: &str) -> (&str, Option<[f64; 2]>) {
    const LONG: usize = "-00.00.09.853".len();
    let part = |end: usize| -> Option<f64> {
        let text = name.get(end.checked_sub(LONG)?..end)?.strip_prefix('-')?;
        let numbers: Vec<f64> = text.split('.').filter(|n| n.bytes().all(|b| b.is_ascii_digit())).filter_map(|n| n.parse().ok()).collect();
        let [h, m, s, ms] = numbers[..] else { return None };
        Some(h * 3600.0 + m * 60.0 + s + ms / 1000.0)
    };
    match (name.len().checked_sub(LONG).and_then(part), part(name.len())) {
        (Some(start), Some(end)) if end > start => (&name[..name.len() - 2 * LONG], Some([start, end])),
        _ => (name, None),
    }
}

/// The date in a name.
struct Date<'a> {
    /// by the clock on the wall, if that is the one it goes by
    recorded: Option<[u32; 5]>,
    /// what somebody wrote behind it
    words: &'a str,
}

/// "2026-05-08 19-40-06" or "20260508_194006", wherever it is in the name, with whatever is between the numbers.
fn split_date(name: &str) -> (&str, Option<Date<'_>>) {
    // of instant replays
    let name = name.len().checked_sub(4).and_then(|at| name.split_at_checked(at)).filter(|(_, end)| end.eq_ignore_ascii_case(".dvr")).map_or(name, |(front, _)| front);
    let bytes = name.as_bytes();
    for from in (0..bytes.len()).filter(|i| bytes[*i].is_ascii_digit() && (*i == 0 || !bytes[*i - 1].is_ascii_digit())) {
        let (mut at, mut numbers, mut found, mut apart) = (from, [0; 6], 0, true);
        for (i, digits) in [4, 2, 2, 2, 2, 2].into_iter().enumerate() {
            let between = match bytes[at..].iter().take_while(|b| b" -_.:T".contains(b)).count() {
                _ if i == 0 => 0,
                _ if i == 3 && name[at..].starts_with(" at ") => 4,
                between => between,
            };
            let from = at + if between <= 4 { between } else { 0 };
            let Some(text) = name.get(from..from + digits).filter(|text| text.bytes().all(|b| b.is_ascii_digit())) else { break };
            (at, found, numbers[i]) = (from + digits, i + 1, text.parse().unwrap_or(0));
            apart &= i == 0 || between > 0;
        }
        let [year, month, day, mut hour, minute, second] = numbers;
        let real = (1990..2100).contains(&year) && (1..=12).contains(&month) && (1..=31).contains(&day) && hour < 24 && minute < 60 && second < 61;
        // some recorders leave the seconds out
        if !real || !(found == 6 || (found == 5 && apart && at == bytes.len())) {
            continue;
        }
        let after = &name[at..];
        if after.eq_ignore_ascii_case("z") {
            // in Greenwich
            return (&name[..from], Some(Date { recorded: None, words: "" }));
        }
        // a pair of brackets around all of it goes; any others belong to the words
        let whole = after.trim_matches(|c| "- _".contains(c));
        let inside = whole.strip_prefix('(').and_then(|words| words.strip_suffix(')')).filter(|words| !words.contains(['(', ')']));
        let mut words = inside.map_or(whole, str::trim);
        if let Some(noon) = ["am", "pm"].iter().position(|half| words.eq_ignore_ascii_case(half)).filter(|_| (1..=12).contains(&hour)) {
            (hour, words) = (hour % 12 + 12 * noon as u32, "");
        } else if after.bytes().all(|b| b.is_ascii_digit() || b" .-_".contains(&b)) && after.len() <= 5 {
            // no more than a hundredth of a second
            words = "";
        } else if !after.starts_with(' ') || !words.trim_start_matches('(').starts_with(char::is_alphabetic) {
            // it is something else
            continue;
        }
        return (&name[..from], Some(Date { recorded: Some([year, month, day, hour, minute]), words }));
    }
    (name, None)
}

/// The name in front of "_0b7c51d2-3f48-4a6e-9c15-7d2e8f4a6b90" or a like number of 24 digits and more.
fn without_number(name: &str) -> Option<&str> {
    let start = name.rfind(|c: char| !c.is_ascii_hexdigit() && c != '-').map_or(0, |i| i + name[i..].chars().next().map_or(1, char::len_utf8));
    let number = &name[start..];
    let digits = number.bytes().filter(u8::is_ascii_hexdigit).count();
    (start > 0 && digits >= 24 && number.bytes().any(|b| b.is_ascii_digit())).then(|| name[..start].trim_end_matches(['_', '-', ' ', '.']))
}

/// "The.Long.Way.Home.2026.2160p" and more: the words, the year and how large it is.
fn film(name: &str) -> Option<(String, Option<u32>, String)> {
    let split = if name.contains(' ') { return None } else if name.matches('.').count() >= 2 { '.' } else { return None };
    let parts: Vec<&str> = name.split(split).collect();
    let year = |s: &str| s.parse::<u32>().ok().filter(|y| s.len() == 4 && (1900..2100).contains(y));
    let episode = |s: &str| s.len() >= 6 && s.as_bytes()[0].eq_ignore_ascii_case(&b's') && s[1..].bytes().all(|b| b.is_ascii_digit() || b.eq_ignore_ascii_case(&b'e'));
    let shape = |s: &str| ["480p", "576p", "720p", "1080p", "2160p", "4k"].iter().any(|known| s.eq_ignore_ascii_case(known));
    // the last year is the film's: some have one in their name
    let at = parts.iter().position(|s| s.is_ascii() && (shape(s) || episode(s))).unwrap_or(parts.len());
    let dated = parts[..at].iter().rposition(|s| year(s).is_some()).filter(|i| *i > 0);
    if at == parts.len() {
        return None;
    }
    let large = parts.iter().find(|s| shape(s)).map_or(String::new(), |s| if s.starts_with('2') || s.starts_with('4') && s.len() == 2 { "4K".into() } else { s.to_lowercase() });
    let part = Some(parts[at]).filter(|part| episode(part));
    let title = |words: &[&str]| words.iter().copied().chain(part).collect::<Vec<_>>().join(" ");
    if let Some(i) = dated {
        return Some((title(&parts[..i]), year(parts[i]), large));
    }
    (at > 0).then(|| (title(&parts[..at]), None, large))
}

fn capital(word: &str) -> String {
    let mut letters = word.chars();
    letters.next().map_or_else(String::new, |first| first.to_uppercase().chain(letters).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(name: &str) -> Told {
        told(Path::new(name))
    }

    #[test]
    fn a_replay_is_told_by_when_it_was_recorded() {
        let told = of("Replay 2026-05-08 19-40-06.mp4");
        assert_eq!((told.title.as_str(), told.recorded, told.cut), ("Replay", Some([2026, 5, 8, 19, 40]), None));
        assert_eq!(of("2026-05-08 19-40-06.mkv").title, "Recording");
        assert_eq!(of("VID_20260508_194006.mp4").recorded, Some([2026, 5, 8, 19, 40]));
        let game = |title: &str| Told { title: title.into(), recorded: Some([2026, 5, 8, 19, 40]), ..Told::default() };
        for name in ["Valorant 2026.05.08 - 19.40.06.04", "Valorant 2026.05.08 - 19.40.06.04.DVR", "Valorant_replay_2026.05.08-19.40", "Valorant 2026-05-08 at 19.40.06"] {
            assert_eq!(of(&format!("{name}.mp4")), game("Valorant"), "{name}");
        }
        assert_eq!(of("Rocket_League_2026-05-08_19-40-06.mp4"), game("Rocket League"));
        assert_eq!(of("Screen Recording 2026-05-08 at 07.40.06 PM.mp4"), game("Screen Recording"));
        assert_eq!(of("Clip 2026-05-08 12-10-06 AM.mp4").recorded, Some([2026, 5, 8, 0, 10]));
        // by the clock in Greenwich: then the file knows better
        for (name, title) in [("20260508T194006Z.mp4", "Recording"), ("PXL_20260508_194006123.mp4", "PXL")] {
            assert_eq!(of(name), Told { title: title.into(), ..Told::default() });
        }
        for other in ["2026-05-08 goals", "Patch 2026.05.08.1 notes", "2026-05-08 19-40-06x", "2026-05-08 1940"] {
            assert!(of(&format!("{other}.mp4")).given, "{other}");
        }
    }

    #[test]
    fn one_thing_after_another_was_made_of_it() {
        let title = |name: &str| {
            let told = of(&format!("{name}.mp4"));
            (told.title, told.note)
        };
        let is = |name: &str, title_: &str, note: &str| assert_eq!(title(name), (title_.into(), note.into()), "{name}");
        is("Replay 2026-05-08 19-40-06 - blur (Discord 20 MB)", "Replay", "Blur · Discord 20 MB");
        is("Replay 2026-05-08 19-40-06-00.00.09.853-00.00.15.900 - blur (Discord 20 MB)", "Replay", "Blur · Discord 20 MB");
        is("Replay 2026-05-08 19-40-06 (converted) (2)", "Replay", "Converted · Copy 2");
        is("Replay 2026-05-08 19-40-06 - blur ~ 60fps (240, 1)", "Replay", "Blur");
        is("Replay 2026-05-08 19-40-06 - Copy", "Replay", "Copy");
        is("Ace on Ascent - blur (Discord 20 MB)", "Ace on Ascent", "Blur · Discord 20 MB");
        // a cut of what was made of a cut
        assert_eq!(of("Replay 2026-05-08 19-40-06-00.01.00.000-00.02.00.000 (converted)-00.00.10.000-00.00.15.500.mp4").cut, Some([70.0, 75.5]));
        // what somebody wrote behind the date
        is("Replay 2026-05-08 19-40-06 ace on ascent", "ace on ascent", "");
        is("Replay 2026-05-08 19-40-06 - clutch (converted)", "clutch", "Converted");
        is("Valorant 2026-05-08 19-40-06 (clutch)", "clutch", "Valorant");
        is("Replay 2026-05-08 19-40-06 ace (1v5)", "ace (1v5)", "");
        is("Replay 2026-05-08 19-40-06 (ace) clean", "(ace) clean", "");
        is("Replay 2026-05-08 19-40-06 - Copy (2)", "Replay", "Copy 2");
        is("Replay 2026-05-08 19-40-06 - blur ~ 60fps (5x, 1)-00.00.01.000-00.00.02.000 (Discord 20 MB)", "Replay", "Blur · Discord 20 MB");
        is("Replay 2026-05-08 19-40-06 - blur ~ 60fps (5x, 1) (2)", "Replay", "Blur · Copy 2");
        // a year is no number of a copy
        is("Night Train (2021)-00.00.09.853-00.00.15.900", "Night Train (2021)", "");
        is("Night Train (2021) (Discord 20 MB)", "Night Train (2021)", "Discord 20 MB");
        // the recorders of Linux' desktops
        is("Screencast from 2026-05-08 19-40-06", "Screencast", "");
        is("Screencast_20260508_194006", "Screencast", "");
        is("Screencast From 2026-05-08 19-40-06", "Screencast", "");
        is("Replay 2026-05-08 19-40-06 - blur ~ 60fps (5x, 1) - Upscaled (2)", "Replay", "Blur · Upscaled · Copy 2");
        is("Replay 2026-05-08 19-40-06 - blur ~ 60fps (5x, 1) - Copy (2)", "Replay", "Blur · Copy 2");
        assert_eq!(of("Replay 2026-05-08 19-40-06 - blur ~ 60fps (5x, 1)-00.00.01.000-00.00.02.000 (2).mp4").cut, Some([1.0, 2.0]));
    }

    #[test]
    fn a_cut_says_where_it_is_from() {
        let told = of("Replay 2026-05-09 11-20-45-00.00.09.853-00.00.15.900.mp4");
        assert_eq!((told.title.as_str(), told.recorded, told.cut), ("Replay", Some([2026, 5, 9, 11, 20]), Some([9.853, 15.9])));
        let told = of("Replay 2026-05-10 08-15-30-00.00.15.969-00.00.25.600 (converted).mp4");
        assert_eq!((told.title.as_str(), told.note.as_str(), told.cut), ("Replay", "Converted", Some([15.969, 25.6])));
        assert_eq!(of("Ace on Ascent-00.00.01.050-00.00.03.050.mp4").title, "Ace on Ascent");
    }

    #[test]
    fn numbers_that_nobody_can_read_go() {
        assert_eq!(of("Screen_1_0b7c51d2-3f48-4a6e-9c15-7d2e8f4a6b90.mp4").title, "Screen 1");
        assert_eq!(of("Rocket_League_5a1f9e34-6c27-4b80-8d3a-2e7b4c9f1d56.mp4").title, "Rocket League");
        // nothing would be left
        assert_eq!(of("5a1f9e34-6c27-4b80-8d3a-2e7b4c9f1d56.mp4").title, "5a1f9e34-6c27-4b80-8d3a-2e7b4c9f1d56");
    }

    #[test]
    fn a_film_has_a_title_and_a_year() {
        let film = |name| {
            let told = of(name);
            (told.title, told.year)
        };
        assert_eq!(film("The.Long.Way.Home.2026.2160p.DV.HDR.DDP5.1.Atmos.H.265.mkv"), ("The Long Way Home".into(), Some(2026)));
        assert_eq!(film("Blade.Runner.2049.2017.1080p.BluRay.mkv"), ("Blade Runner 2049".into(), Some(2017)));
        assert_eq!(film("Some.Show.S01E02.720p.mkv"), ("Some Show S01E02".into(), None));
        assert_eq!(film("Some.Show.2026.S01E03.1080p.WEB.mkv"), ("Some Show S01E03".into(), Some(2026)));
        assert_eq!(film("version.1.2.3.mp4"), ("version.1.2.3".into(), None));
    }

    #[test]
    fn a_clip_is_known_by_its_time_or_by_its_name() {
        // half past nine in the evening, by the clock on the wall
        let (day, minute) = (Duration::from_secs(24 * 3600), Duration::from_secs(60));
        let from = SystemTime::now() - 30 * day;
        let made = (0..24 * 60).map(|m| from + minute * m).find(|at| minutes_from([2000, 1, 1, 21, 30], *at) % (24 * 60) == 0).unwrap();
        let (on, today) = (Day::of(made), Day::of(SystemTime::now()));
        let date = format!("{}-{:02}-{:02}", on.year, on.month, on.day);
        let said = |name: &str, under| {
            let said = of(name).caption(made, under, today);
            [said.title, said.more]
        };
        let is = |name: &str, title: &str, more: &str| assert_eq!(said(name, Some(on)), [title, more], "{name}");
        let (time, early, day) = (time_of_day(made), time_of_day(made - 60 * minute), on.told(today));
        is(&format!("Replay {date} 21-30-33.mp4"), &time, "");
        is(&format!("Replay {date} 21-29-33-00.00.09.853-00.00.15.900.mp4"), &time, "Cut");
        is(&format!("Replay {date} 20-30-33-00.00.09.853-00.00.15.900 (converted).mp4"), &time, &format!("Cut From {early} · Converted"));
        is(&format!("Valorant {date} 21-30-33.mp4"), "Valorant", &time);
        is("Screen_1_0b7c51d2-3f48-4a6e-9c15-7d2e8f4a6b90.mp4", &time, "Screen 1");
        is("Ace on Ascent - blur.mp4", "Ace on Ascent", &format!("{time} · Blur"));
        is("Ace (Discord 20 MB).mp4", "Ace", &format!("{time} · Discord 20 MB"));
        is(&format!("Replay {date} 21-30-33 (2).mp4"), &time, "Copy 2");
        is("Clip 9.mp4", "Clip 9", &time);
        is("Clip 9 - blur.mp4", "Clip 9", &format!("{time} · Blur"));
        is(&format!("Replay {date} 20-30-33 clutch.mp4"), "clutch", &early);
        is("The.Long.Way.Home.2026.2160p.mkv", "The Long Way Home", "2026 · 4K");
        // a copy that was made later
        is(&format!("Replay {date} 20-30-33.mp4"), &early, "");
        is("Replay 2019-05-04 21-30-33.mp4", &format!("4 May 2019 {time}"), "");
        is("Replay 2019-05-04 21-30-33-00.00.09.853-00.00.15.900.mp4", &time, &format!("Cut From 4 May 2019 {time}"));
        // where the names are what it goes by
        let named = |name: &str| by_name(Path::new(name), made, today);
        let file = format!("Replay {date} 21-30-33");
        assert_eq!(named(&format!("{file}.mp4")), Caption { title: file, more: format!("{day} {time}") });
        assert_eq!(named("Clip 9.mp4").title, "Clip 9");
        // and where the files are
        let filed = |name: &str| {
            let said = by_file(Path::new(name), made, today);
            [said.title, said.more]
        };
        for name in ["Screen_1_0b7c51d2-3f48-4a6e-9c15-7d2e8f4a6b90", "Ace on Ascent - blur", "Replay 2019-05-04 21-30-33-00.00.09.853-00.00.15.900"] {
            assert_eq!(filed(&format!("{name}.mp4")), [name.to_owned(), format!("{day} {time}")]);
        }
        // a copy that was made later
        assert_eq!(filed("Replay 2019-05-04 21-30-33.mp4")[1], format!("4 May 2019 {time}"));
        assert_eq!(filed("The.Long.Way.Home.2026.2160p.mkv"), ["The.Long.Way.Home.2026.2160p", ""]);
        // nothing around it tells the day
        assert_eq!(said(&format!("Replay {date} 21-30-33.mp4"), None), [format!("{day} {time}"), String::new()]);
    }

    #[test]
    fn a_search_goes_by_what_is_said_as_well() {
        let now = SystemTime::now();
        let finds = |name: &str, typed: &str| finds(Path::new(name), now, Day::of(now), typed);
        assert!(finds("The.Long.Way.Home.2026.2160p.mkv", "way home 4k"));
        assert!(finds("Replay 2019-05-04 21-30-33.mp4", "2019-05") && finds("Replay 2019-05-04 21-30-33.mp4", "4 may 2019"));
        assert!(!finds("Replay 2019-05-04 21-30-33.mp4", "valorant"));
    }

    #[test]
    fn a_name_that_somebody_gave_stays() {
        for name in ["Ace - first try", "Ace (first try)", "Clip 9", "Clip (2)", "1080p test", "2026 goals", "über-Clip", "a_b"] {
            assert_eq!(of(&format!("{name}.mp4")), Told { title: name.into(), given: true, ..Told::default() }, "{name}");
        }
    }
}
