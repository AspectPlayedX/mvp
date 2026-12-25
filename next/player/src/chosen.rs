//! Which audio tracks and subtitles were chosen by hand: for every clip, and as a habit for the films that come after it.
//! Lines in tracks.txt in the player's own folder, the last one first: the audio, the subtitles and the clip's path, with
//! tabs between them. The habit has no path.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::library::rebased;
use crate::mpv::Track;
use crate::{folder, settings};

const FILE: &str = "tracks.txt";
/// Films, series and clips from years, and still read in a moment.
const MOST: usize = 1000;

/// A track, by what tells it from the others, so that it is found again in a file that has been made anew.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Mark {
    /// among the tracks of its kind, counted from 0
    place: usize,
    language: String,
    title: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Subtitles {
    Off,
    Of(Mark),
    /// a file beside the film, or one that was added
    File(PathBuf),
}

/// What was chosen for a clip.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Choice {
    /// empty when nothing was chosen
    audio: Vec<Mark>,
    subtitles: Option<Subtitles>,
}

/// What was chosen before a file was added.
pub struct Before {
    habit: Option<Subtitles>,
    clip: Option<Subtitles>,
}

/// What is to become of the subtitles as a file is opened.
#[derive(Clone, Debug, PartialEq)]
pub enum Shown {
    /// nothing was ever chosen: what the file and mpv make of it
    Usual,
    Off,
    Track(i64),
    /// this file is to be added, it doesn't come along by itself
    Add(PathBuf),
}

#[derive(Debug, Default)]
pub struct Chosen {
    habit: Choice,
    /// the last one first
    clips: Vec<(PathBuf, Choice)>,
    /// there is a file, but it couldn't be read: it mustn't be written over
    unread: bool,
}

/// Languages have two letters in the names of files and three in films, some of them two ways.
fn language(code: &str) -> &str {
    const SAME: [&str; 38] = [
        "en eng", "nl nld dut", "de deu ger", "fr fra fre", "es spa", "it ita", "pt por", "ru rus", "ja jpn", "ko kor", "zh zho chi", "ar ara", "tr tur",
        "pl pol", "sv swe", "da dan", "no nor nob nb", "fi fin", "cs ces cze", "hu hun", "ro ron rum", "el ell gre", "he heb", "hi hin", "uk ukr", "id ind",
        "th tha", "vi vie", "bg bul", "hr hrv", "sk slk slo", "sr srp", "fa fas per", "ur urd", "et est", "lv lav", "lt lit", "sl slv",
    ];
    let code = code.split(['-', '_']).next().unwrap_or(code);
    SAME.iter().find(|line| line.split(' ').any(|c| c.eq_ignore_ascii_case(code))).map_or(code, |line| &line[..2])
}

fn same_language(a: &str, b: &str) -> bool {
    !a.is_empty() && language(a).eq_ignore_ascii_case(language(b))
}

pub fn same_file(a: &Path, b: &Path) -> bool {
    let whole = |path: &Path| folder::spelled(&std::path::absolute(path).unwrap_or(path.to_path_buf()));
    whole(a) == whole(b)
}

/// One that says less than everything, or more: a comment on the film, or only what is said in another language.
fn is_aside(title: &str) -> bool {
    let title = title.to_lowercase();
    ["comment", "коммент", "forced", "signs"].iter().any(|word| title.contains(word))
}

impl Mark {
    fn of(tracks: &[&Track], id: i64) -> Option<Mark> {
        let place = tracks.iter().position(|t| t.id == id)?;
        Some(Mark { place, language: tracks[place].language.clone(), title: tracks[place].title.clone() })
    }

    /// The same track, in the file it was chosen in.
    fn again(&self, tracks: &[&Track]) -> Option<i64> {
        let is = |t: &&&Track| t.language == self.language && t.title == self.title;
        tracks.get(self.place).filter(is).or_else(|| tracks.iter().find(is)).map(|t| t.id)
    }

    /// The one that comes closest to it, in another film.
    fn like(&self, tracks: &[&Track], first: Option<i64>) -> Option<i64> {
        let speaks = |t: &&&Track| same_language(&self.language, &t.language);
        let named = |t: &&&Track| !self.title.is_empty() && t.title == self.title && (speaks(t) || self.language.is_empty() && t.language.is_empty());
        let preferred = || tracks.iter().find(|t| Some(t.id) == first && speaks(t));
        let plain = || tracks.iter().find(|t| speaks(t) && !is_aside(&t.title));
        tracks.iter().find(named).or_else(preferred).or_else(plain).or_else(|| tracks.iter().find(speaks)).map(|t| t.id)
    }

    fn to_text(&self) -> String {
        format!("{}:{}:{}", self.place, clean(&self.language), clean(&self.title))
    }

    fn parse(text: &str) -> Option<Mark> {
        let mut parts = text.splitn(3, ':');
        let place = parts.next()?.parse().ok()?;
        Some(Mark { place, language: parts.next()?.into(), title: parts.next()?.into() })
    }
}

/// Without what separates things in a line.
fn clean(text: &str) -> String {
    text.chars().map(|c| if c.is_control() || c == '|' { ' ' } else { c }).collect()
}

impl Choice {
    fn to_text(&self, path: &str) -> String {
        let audio = self.audio.iter().map(Mark::to_text).collect::<Vec<_>>().join("|");
        let subtitles = match &self.subtitles {
            None => String::new(),
            Some(Subtitles::Off) => "off".into(),
            Some(Subtitles::Of(mark)) => format!("track {}", mark.to_text()),
            Some(Subtitles::File(file)) => format!("file {}", file.display()),
        };
        format!("{audio}\t{subtitles}\t{path}\n")
    }

    fn parse(audio: &str, subtitles: &str) -> Choice {
        let subtitles = match subtitles.split_once(' ') {
            None if subtitles == "off" => Some(Subtitles::Off),
            Some(("track", mark)) => Mark::parse(mark).map(Subtitles::Of),
            Some(("file", file)) => Some(Subtitles::File(file.into())),
            _ => None,
        };
        Choice { audio: audio.split('|').filter_map(Mark::parse).collect(), subtitles }
    }
}

impl Chosen {
    pub fn load() -> Chosen {
        let Some(file) = settings::folder().filter(|_| !cfg!(test)).map(|dir| dir.join(FILE)) else { return Chosen::default() };
        match settings::read(&file) {
            Ok(text) => Chosen::parse(&text.unwrap_or_default()),
            Err(_) => Chosen { unread: true, ..Chosen::default() },
        }
    }

    fn parse(text: &str) -> Chosen {
        let mut chosen = Chosen::default();
        for line in text.lines() {
            let mut parts = line.splitn(3, '\t');
            let (Some(audio), Some(subtitles), Some(path)) = (parts.next(), parts.next(), parts.next()) else { continue };
            let choice = Choice::parse(audio, subtitles);
            match path {
                "" => chosen.habit = choice,
                _ if chosen.clips.len() < MOST => chosen.clips.push((path.into(), choice)),
                _ => {}
            }
        }
        chosen
    }

    fn to_text(&self) -> String {
        // one that is watched in the bin has another place there every time
        let clips = self.clips.iter().filter(|(path, _)| !folder::in_bin(path)).map(|(path, choice)| choice.to_text(&path.to_string_lossy()));
        std::iter::once(self.habit.to_text("")).chain(clips).collect()
    }

    /// Nothing hangs on it: when it can't be written there is nothing to say.
    fn save(&self) {
        if let Some(dir) = settings::folder().filter(|_| !self.unread && !cfg!(test)) {
            let _ = settings::replace(&dir.join(FILE), &self.to_text());
        }
    }

    pub fn of(&self, clip: &Path) -> Option<&Choice> {
        self.clips.iter().find(|(path, _)| same_file(path, clip)).map(|(_, choice)| choice)
    }

    /// The choice for this clip, as the last one made.
    fn choice(&mut self, clip: &Path) -> &mut Choice {
        let place = self.clips.iter().position(|(path, _)| same_file(path, clip));
        let choice = place.map(|place| self.clips.remove(place).1).unwrap_or_default();
        self.clips.insert(0, (clip.to_path_buf(), choice));
        self.clips.truncate(MOST);
        &mut self.clips[0].1
    }

    /// This is what was chosen for it, whatever came since.
    pub fn put(&mut self, clip: &Path, choice: Option<Choice>) {
        if self.of(clip) == choice.as_ref() {
            return;
        }
        match choice {
            Some(choice) => *self.choice(clip) = choice,
            None => self.clips.retain(|(path, _)| !same_file(path, clip)),
        }
        self.save();
    }

    /// These tracks are to be heard. In a film that is a language, and the next one is to be heard in it too.
    pub fn hear(&mut self, clip: &Path, tracks: &[&Track], ids: &[i64], film: bool) {
        let marks: Vec<Mark> = ids.iter().filter_map(|id| Mark::of(tracks, *id)).collect();
        if let [mark] = &marks[..] {
            if film && !mark.language.is_empty() && !is_aside(&mark.title) {
                self.habit.audio = marks.clone();
            }
        }
        self.choice(clip).audio = marks;
        self.save();
    }

    /// What is heard of this clip isn't chosen for it any more.
    pub fn forget_audio(&mut self, clip: &Path) {
        if self.heard_by_hand(clip) {
            self.choice(clip).audio.clear();
            self.save();
        }
    }

    pub fn heard_by_hand(&self, clip: &Path) -> bool {
        self.of(clip).is_some_and(|choice| !choice.audio.is_empty())
    }

    /// The tracks chosen for this clip, or the one that is chosen as a rule. `usual` is what a film would be heard in otherwise.
    pub fn heard(&self, clip: &Path, tracks: &[&Track], film: bool, usual: Option<i64>) -> Option<Vec<i64>> {
        let marks = self.of(clip).map(|choice| &choice.audio[..]).unwrap_or_default();
        let again: Option<Vec<i64>> = marks.iter().map(|mark| mark.again(tracks)).collect();
        let habit = || self.habit.audio.first().filter(|_| film)?.like(tracks, usual).map(|id| vec![id]);
        // two that are one now: the file was made anew, with its sound in fewer tracks
        let apart = |ids: &Vec<i64>| ids.iter().enumerate().all(|(i, id)| !ids[..i].contains(id));
        again.filter(|ids| !ids.is_empty() && apart(ids)).or_else(habit)
    }

    /// These subtitles are to be seen, or none.
    pub fn show(&mut self, clip: &Path, tracks: &[&Track], id: Option<i64>) {
        let track = id.and_then(|id| tracks.iter().find(|t| t.id == id));
        let shown = match (track, id.and_then(|id| Mark::of(tracks, id))) {
            (Some(track), Some(mark)) => {
                // the name of a file says nothing about another film
                let title = if track.file.is_empty() { mark.title.clone() } else { String::new() };
                self.habit.subtitles = Some(Subtitles::Of(Mark { title, ..mark.clone() }));
                if track.file.is_empty() { Subtitles::Of(mark) } else { Subtitles::File(track.file.clone().into()) }
            }
            _ => {
                self.habit.subtitles = Some(Subtitles::Off);
                Subtitles::Off
            }
        };
        self.choice(clip).subtitles = Some(shown);
        self.save();
    }

    /// This file with subtitles was added to the clip.
    pub fn add(&mut self, clip: &Path, file: &Path) -> Before {
        let habit = self.habit.subtitles.clone();
        if !matches!(self.habit.subtitles, Some(Subtitles::Of(_))) {
            // on, in whatever language
            self.habit.subtitles = Some(Subtitles::Of(Mark::default()));
        }
        let clip = self.choice(clip).subtitles.replace(Subtitles::File(file.to_path_buf()));
        self.save();
        Before { habit, clip }
    }

    /// The file that was added to the clip can't be read: everything is as if it had never been.
    pub fn leave_out(&mut self, clip: &Path, file: &Path, before: Before) {
        if self.file_for(clip) == Some(file) {
            self.habit.subtitles = before.habit;
            self.choice(clip).subtitles = before.clip;
            self.save();
        }
    }

    /// A file that the clip is seen with.
    pub fn file_for(&self, clip: &Path) -> Option<&Path> {
        match self.of(clip)?.subtitles.as_ref()? {
            Subtitles::File(file) => Some(file),
            _ => None,
        }
    }

    pub fn shown(&self, clip: &Path, tracks: &[&Track]) -> Shown {
        match self.of(clip).and_then(|choice| choice.subtitles.as_ref()) {
            Some(Subtitles::Off) => return Shown::Off,
            Some(Subtitles::Of(mark)) => {
                if let Some(id) = mark.again(tracks) {
                    return Shown::Track(id);
                }
            }
            Some(Subtitles::File(file)) => {
                if let Some(track) = tracks.iter().find(|t| !t.file.is_empty() && same_file(Path::new(&t.file), file)) {
                    return Shown::Track(track.id);
                }
                if file.is_file() {
                    return Shown::Add(file.clone());
                }
            }
            None => {}
        }
        self.usual(tracks)
    }

    /// What is to be seen of a clip that nothing was chosen for, or nothing that is there.
    pub fn usual(&self, tracks: &[&Track]) -> Shown {
        match &self.habit.subtitles {
            Some(Subtitles::Off) => Shown::Off,
            Some(Subtitles::Of(mark)) => {
                // they are on: better in another language than none
                let whole = || tracks.iter().find(|t| t.flags.default && !is_aside(&t.title)).or_else(|| tracks.iter().find(|t| !is_aside(&t.title)));
                mark.like(tracks, None).or_else(|| whole().or(tracks.first()).map(|t| t.id)).map_or(Shown::Usual, Shown::Track)
            }
            _ => Shown::Usual,
        }
    }

    /// A file or a folder is somewhere else now. Where it has taken the place of another one, the last choice counts.
    pub fn moved(&mut self, old: &Path, new: &Path) {
        let before = self.clips.clone();
        for (path, choice) in &mut self.clips {
            rebased(path, old, new).into_iter().for_each(|there| *path = there);
            if let Some(Subtitles::File(file)) = &mut choice.subtitles {
                rebased(file, old, new).into_iter().for_each(|there| *file = there);
            }
        }
        if self.clips != before {
            let mut known = HashSet::new();
            self.clips.retain(|(path, _)| known.insert(folder::spelled(path)));
            self.save();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop::native_path;
    use crate::mpv::{Flags, Kind};

    /// Tracks of one kind: their languages, and names if they have any.
    fn tracks(all: &[(&str, &str)]) -> Vec<Track> {
        let track = |(i, (language, title)): (usize, &(&str, &str))| Track {
            kind: Kind::Subtitle,
            id: i as i64 + 1,
            title: (*title).into(),
            language: (*language).into(),
            selected: false,
            flags: Flags::default(),
            file: String::new(),
        };
        all.iter().enumerate().map(track).collect()
    }

    fn film(name: &str) -> PathBuf {
        native_path("C:\\films").join(name)
    }

    #[test]
    fn a_film_comes_back_with_what_was_chosen_for_it() {
        let (one, two) = (film("One.mkv"), film("Two.mkv"));
        let all = tracks(&[("eng", "Forced"), ("eng", ""), ("dut", "")]);
        let all: Vec<&Track> = all.iter().collect();
        let mut chosen = Chosen::default();
        assert_eq!(chosen.shown(&one, &all), Shown::Usual, "nothing was ever chosen");
        chosen.show(&one, &all, Some(3));
        chosen.show(&two, &all, None);
        chosen.hear(&two, &all, &[1, 3], false);
        // the same after it was written down
        let chosen = Chosen::parse(&chosen.to_text());
        assert_eq!((chosen.shown(&one, &all), chosen.shown(&two, &all)), (Shown::Track(3), Shown::Off));
        assert_eq!((chosen.heard(&one, &all, false, None), chosen.heard(&two, &all, false, None)), (None, Some(vec![1, 3])));
        // made anew without the first track
        assert_eq!(chosen.shown(&one, &all[1..]), Shown::Track(3));
    }

    #[test]
    fn a_choice_for_a_clip_in_the_bin_is_kept_once_that_is_back() {
        let (binned, clip) = (folder::bin().join("a.mp4"), film("Clip.mp4"));
        let all = tracks(&[("", ""), ("", "")]);
        let all: Vec<&Track> = all.iter().collect();
        let mut chosen = Chosen::default();
        chosen.hear(&binned, &all, &[2], false);
        assert_eq!((chosen.heard(&binned, &all, false, None), chosen.to_text().lines().count()), (Some(vec![2]), 1), "only the habit is written down");
        chosen.moved(&binned, &clip);
        assert_eq!(Chosen::parse(&chosen.to_text()).heard(&clip, &all, false, None), Some(vec![2]));
    }

    #[test]
    fn a_recording_whose_tracks_became_one_is_heard_as_it_is() {
        let (clip, made) = (film("Clip.mp4"), film("Clip - Vertical.mp4"));
        let (two, one) = (tracks(&[("", ""), ("", "")]), tracks(&[("", "")]));
        let (two, one): (Vec<&Track>, Vec<&Track>) = (two.iter().collect(), one.iter().collect());
        let mut chosen = Chosen::default();
        chosen.hear(&clip, &two, &[1, 2], false);
        assert_eq!((chosen.heard(&clip, &two, false, None), chosen.heard(&clip, &one, false, None)), (Some(vec![1, 2]), None));
        // what took its place had a choice of its own, made later
        chosen.hear(&made, &two, &[2], false);
        chosen.moved(&made, &clip);
        assert_eq!((chosen.clips.len(), chosen.heard(&clip, &two, false, None)), (1, Some(vec![2])));
    }

    #[test]
    fn the_next_film_goes_by_the_last_choice() {
        let mut chosen = Chosen::default();
        let first = tracks(&[("eng", ""), ("nl", "")]);
        let first: Vec<&Track> = first.iter().collect();
        chosen.show(&film("One.mkv"), &first, Some(2));
        chosen.hear(&film("One.mkv"), &first, &[1], true);
        let next = tracks(&[("fre", ""), ("dut", "Forced"), ("dut", ""), ("eng", "Commentary"), ("eng", "")]);
        let next: Vec<&Track> = next.iter().collect();
        assert_eq!(chosen.shown(&film("Two.mkv"), &next), Shown::Track(3));
        assert_eq!(chosen.heard(&film("Two.mkv"), &next, true, Some(1)), Some(vec![5]));
        assert_eq!(chosen.heard(&film("Clip.mp4"), &next, false, None), None, "a recording has no languages");
        // on is on, in whatever language there is
        assert_eq!(chosen.shown(&film("Three.mkv"), &next[..1]), Shown::Track(1));
        assert_eq!(chosen.shown(&film("Clip.mp4"), &[]), Shown::Usual);
        chosen.show(&film("Two.mkv"), &next, None);
        assert_eq!(chosen.shown(&film("Three.mkv"), &next), Shown::Off);
        assert_eq!(chosen.shown(&film("One.mkv"), &first), Shown::Track(2), "that one keeps its own");
        // a comment on the film is no habit
        chosen.hear(&film("Two.mkv"), &next, &[4], true);
        assert_eq!(chosen.heard(&film("Three.mkv"), &next, true, None), Some(vec![5]));
    }

    #[test]
    fn a_file_with_subtitles_is_added_again() {
        let dir = std::env::temp_dir().join(format!("mvp-chosen-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (clip, words) = (dir.join("Film.mkv"), dir.join("words.srt"));
        std::fs::write(&words, "").unwrap();
        let mut chosen = Chosen::default();
        chosen.add(&clip, &words);
        assert_eq!((chosen.shown(&clip, &[]), chosen.file_for(&clip)), (Shown::Add(words.clone()), Some(words.as_path())));
        // where mpv finds it by itself, it is that track
        let mut found = tracks(&[("eng", "")]);
        found[0].file = words.to_string_lossy().replace('\\', "/");
        assert_eq!(chosen.shown(&clip, &found.iter().collect::<Vec<_>>()), Shown::Track(1));
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(chosen.shown(&clip, &[]), Shown::Usual, "it is gone");
        // one that can't be read leaves everything as it was, and only as long as it is still the one that is chosen
        let mut found = tracks(&[("eng", ""), ("ger", "")]);
        found[1].file = "good.srt".into();
        let found: Vec<_> = found.iter().collect();
        for (id, was) in [(None, Shown::Off), (Some(1), Shown::Track(1)), (Some(2), Shown::Track(2))] {
            let mut chosen = Chosen::default();
            chosen.show(&clip, &found, id);
            let habit = chosen.habit.clone();
            let before = chosen.add(&clip, Path::new("bad.srt"));
            assert_eq!(chosen.file_for(&clip), Some(Path::new("bad.srt")));
            chosen.leave_out(&clip, Path::new("bad.srt"), before);
            assert_eq!((chosen.shown(&clip, &found), &chosen.habit), (was, &habit));
            let before = chosen.add(&clip, Path::new("bad.srt"));
            chosen.show(&clip, &found, Some(1));
            chosen.leave_out(&clip, Path::new("bad.srt"), before);
            assert_eq!(chosen.shown(&clip, &found), Shown::Track(1));
        }
        // both go along when their folder gets another name
        let there = film("there");
        chosen.moved(&dir, &there);
        assert_eq!(chosen.file_for(&there.join("Film.mkv")), Some(there.join("words.srt").as_path()));
    }
}
