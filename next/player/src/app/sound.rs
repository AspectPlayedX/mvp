//! Which of a clip's audio tracks are heard, and which subtitles are seen.
//!
//! A film's tracks are translations: one is heard, the original if the file tells which that is. A recorder's are parts, the game, the microphone, everyone's voice,
//! and are meant to be heard together, where other programs only play the first. But some recorders put the finished mix
//! on that first track, and with it everything would be heard twice. The names say which it is, or the sound itself.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use recoder::MediaInfo;

use super::Player;
use crate::chosen::{Before, Choice as ByHand, Chosen, Shown};
use crate::folder::spelled;
use crate::library::rebased;
use crate::mpv::{Choose, Flags, Kind, Track, Tracks, Voice};
use crate::panels::LOUDEST;

/// What there is to choose from: a name, and mpv's numbers of the tracks behind it.
pub struct Choice {
    pub name: String,
    pub tracks: Vec<i64>,
}

/// What is heard of a clip, for whatever is made from it.
#[derive(Clone, Debug, PartialEq)]
pub struct Heard {
    /// among the audio tracks, counted from 0, as ffmpeg does
    pub places: Vec<usize>,
    /// "Game + Mic"; None where there is only one to hear
    pub names: Option<String>,
}

impl Default for Heard {
    /// The first track, which is what anything plays that isn't told otherwise.
    fn default() -> Heard {
        Heard { places: vec![0], names: None }
    }
}

/// What is heard of a clip unless something else is chosen. mpv's thread asks as it opens a file, so that playback starts
/// with the right tracks.
#[derive(Default)]
struct Taste {
    /// the parts of a recording together, not just the first
    together: bool,
    /// Recorders whose first track turned out to be a mix of the others, or not, by the names of their tracks: the next
    /// clip is then right from its first moment.
    mixes: HashMap<String, bool>,
    /// Clips, as `folder::spelled` has them, with tracks that only repeat another one, counted from 0. The names say nothing about that,
    /// so it is known once the clip has been read.
    repeats: HashMap<String, Vec<usize>>,
    /// to be heard once more, as a clip is opened again, and how many audio tracks that has
    again: Option<(Vec<i64>, usize)>,
    /// clips, as `folder::spelled` has them, with tracks that have been made louder or quieter: how loud each is, 1 being as it was
    /// recorded
    levels: HashMap<String, Vec<f32>>,
    /// what was chosen by hand, today or long ago
    chosen: Chosen,
}

impl Taste {
    /// What is heard of this clip, going by what was chosen for it, then by the habit, then by the file.
    fn wanted(&self, file: &Path, audio: &[&Track]) -> Vec<i64> {
        let (film, usual) = (audio.len() > 1 && !is_recorded(audio), self.usual(file, audio));
        let chosen = self.chosen.heard(file, audio, film, usual.first().copied());
        chosen.map_or(usual, |chosen| self.once(file, audio, chosen))
    }

    /// Of several tracks of a recording that are heard together, those that don't only repeat another one: `All` may have been chosen
    /// before that was known.
    fn once(&self, file: &Path, audio: &[&Track], together: Vec<i64>) -> Vec<i64> {
        let Some(again) = self.repeats.get(&spelled(file)).filter(|_| together.len() > 1 && is_recorded(audio)) else { return together };
        let repeats = |id: &i64| audio.iter().position(|t| t.id == *id).is_some_and(|place| again.contains(&place));
        let once: Vec<i64> = together.iter().copied().filter(|id| !repeats(id)).collect();
        if once.is_empty() { together } else { once }
    }

    fn first_is_a_mix(&self, tracks: &[&Track]) -> bool {
        self.mixes.get(&signature(tracks)).copied().unwrap_or_else(|| {
            let first = plain(&tracks[0].title).to_lowercase();
            // OBS calls them Track1 and so on, and by default records everything on each
            ["all", "mix", "master", "everything"].iter().any(|word| first.split_whitespace().any(|w| w == *word)) || first.starts_with("track")
        })
    }

    /// The parts of a recording that are heard together: none if the first is the mix of them.
    fn parts(&self, file: &Path, audio: &[&Track]) -> Vec<i64> {
        if !is_recorded(audio) || self.first_is_a_mix(audio) {
            return Vec::new();
        }
        self.once(file, audio, audio.iter().map(|t| t.id).collect())
    }

    /// Several tracks to be mixed; or none, when mpv is to choose one.
    fn usual(&self, file: &Path, audio: &[&Track]) -> Vec<i64> {
        if is_recorded(audio) {
            return if self.together { self.parts(file, audio) } else { Vec::new() };
        }
        original(audio).filter(|place| *place > 0).map(|place| audio[place].id).into_iter().collect()
    }
}

/// Which of a film's tracks is the original, going by the surest sign there is. Releases with a dub tend to put that first
/// and to flag it as the one to play, so that flag only counts on another track.
fn original(audio: &[&Track]) -> Option<usize> {
    let words = |title: &str| title.to_lowercase().split(|c: char| !c.is_alphanumeric()).map(ToOwned::to_owned).collect::<Vec<_>>();
    let talked_over = |t: &Track| words(&t.title).iter().any(|w| ["comment", "коммент"].iter().any(|start| w.starts_with(start)));
    let named = |t: &Track| words(&t.title).iter().any(|w| w == "orig" || ["original", "оригинал"].iter().any(|start| w.starts_with(start)));
    let find = |is: &dyn Fn(&Track) -> bool| audio.iter().position(|t| is(t) && !talked_over(t));
    let flagged = || find(&|t| t.flags.default).filter(|place| *place > 0 && !audio[0].flags.default);
    find(&|t| t.flags.original).or_else(|| find(&named)).or_else(flagged).or_else(|| find(&|t| t.flags.of_picture))
}

/// The taste, shared by the window's thread and mpv's.
#[derive(Clone, Default)]
pub struct Hearing(Arc<Mutex<Taste>>);

impl Hearing {
    pub fn new(together: bool) -> Hearing {
        Hearing(Arc::new(Mutex::new(Taste { together, chosen: Chosen::load(), ..Taste::default() })))
    }

    fn lock(&self) -> MutexGuard<'_, Taste> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether the tracks of a recording are heard together from now on.
    pub fn together(&self, on: bool) {
        self.lock().together = on;
    }

    /// The clip that is opened next is the one that is open: what is heard of it stays. `count`: as many audio tracks as it has.
    /// With more or fewer it has been made anew, and those numbers may be of others.
    pub fn keep(&self, heard: Vec<i64>, count: usize) {
        self.lock().again = Some((heard, count));
    }

    /// It is another clip after all.
    pub fn forget(&self) {
        self.lock().again = None;
    }

    /// How loud each audio track of this clip is to be; empty where all are as they were recorded.
    pub fn levels(&self, file: &Path) -> Vec<f32> {
        self.lock().levels.get(&spelled(file)).cloned().unwrap_or_default()
    }

    pub fn set_levels(&self, file: &Path, levels: Vec<f32>) {
        let mut taste = self.lock();
        if levels.iter().all(|level| *level == 1.0) {
            taste.levels.remove(&spelled(file));
        } else {
            taste.levels.insert(spelled(file), levels);
        }
    }

    /// What was made of this clip is about to have its place. It is as loud by itself as the clip was to be by then, see
    /// `Made::levels`, and what has been set since is still to be done to it. None: it was made of others, too, and nobody can tell
    /// whose tracks those are now, neither how loud they are to be nor which of them were chosen.
    pub fn replaced(&self, clip: &Path, by: &Path, made_at: Option<&[f32]>) {
        if made_at.is_none() {
            self.lock().chosen.forget_audio(clip);
        }
        let made_at = made_at.unwrap_or_default();
        // which of its tracks only repeat another one is known of the new file, or still true if it has as many as the clip had
        let known = self.repeats(by).or_else(|| self.repeats(clip).filter(|again| again.iter().all(|track| *track < made_at.len())));
        self.set_repeats(by, None);
        self.set_repeats(clip, known);
        let (now, own) = (self.levels(clip), self.levels(by));
        let left = |(track, was): (usize, &f32)| {
            let level = now.get(track).copied().unwrap_or(1.0);
            // silence stays silent
            if *was > 0.0 { (level / was).min((LOUDEST / 100.0) as f32) } else { 1.0 }
        };
        // tracks that have become one since are not there any more to be louder or quieter
        let same = now.is_empty() || now.len() == made_at.len();
        let levels = if !own.is_empty() { own } else if same { made_at.iter().enumerate().map(left).collect() } else { Vec::new() };
        self.set_levels(by, Vec::new());
        self.set_levels(clip, levels);
    }

    /// A clip, or a folder, is somewhere else now.
    pub fn moved(&self, old: &Path, new: &Path) {
        /// What was known of a file that was there before goes.
        fn follow<T>(known: &mut HashMap<String, T>, old: &Path, new: &Path) {
            let to = |file: &str| rebased(Path::new(file), old, new).map(|there| spelled(&there));
            let (moved, rest): (Vec<_>, Vec<_>) = std::mem::take(known).into_iter().map(|(file, what)| (to(&file), file, what)).partition(|(to, ..)| to.is_some());
            known.extend(rest.into_iter().map(|(_, file, what)| (file, what)));
            known.extend(moved.into_iter().map(|(to, file, what)| (to.unwrap_or(file), what)));
        }
        let mut taste = self.lock();
        follow(&mut taste.levels, old, new);
        follow(&mut taste.repeats, old, new);
        taste.chosen.moved(old, new);
    }

    /// Whatever had this name isn't there any more, nor what was in it if it was a folder.
    pub fn gone(&self, file: &Path) {
        let mut taste = self.lock();
        let is_left = |known: &str| rebased(Path::new(known), file, file).is_none();
        taste.levels.retain(|known, _| is_left(known));
        taste.repeats.retain(|known, _| is_left(known));
    }

    /// The tracks of this clip that only repeat another one, counted from 0. None: nobody knows yet.
    pub fn repeats(&self, file: &Path) -> Option<Vec<usize>> {
        self.lock().repeats.get(&spelled(file)).cloned()
    }

    pub fn set_repeats(&self, file: &Path, tracks: Option<Vec<usize>>) {
        let mut taste = self.lock();
        match tracks {
            Some(tracks) => _ = taste.repeats.insert(spelled(file), tracks),
            None => _ = taste.repeats.remove(&spelled(file)),
        }
    }

    /// The tracks that were chosen for this clip by hand.
    pub fn chosen_for(&self, file: &Path) -> Option<ByHand> {
        self.lock().chosen.of(file).cloned()
    }

    pub fn choose_for(&self, file: &Path, tracks: Option<ByHand>) {
        self.lock().chosen.put(file, tracks);
    }

    /// The subtitles that were added to this clip, or lie beside it, if those are the ones to be seen.
    pub fn added_to(&self, file: &Path) -> Option<PathBuf> {
        self.lock().chosen.file_for(file).map(Path::to_path_buf)
    }

    /// Those of them that haven't come along by themselves.
    pub fn to_add(&self, file: &Path, tracks: &[Track]) -> Option<PathBuf> {
        match self.lock().chosen.shown(file, &subtitles(tracks)) {
            Shown::Add(subtitles) => Some(subtitles),
            _ => None,
        }
    }

    pub fn add(&self, file: &Path, subtitles: &Path) -> Before {
        self.lock().chosen.add(file, subtitles)
    }

    /// The file that was added to this clip can't be read. Returns what is to be seen instead. `before`: what was chosen before
    /// it was added. None: it was there the last time, and may be again the next: its disk is away, or somebody is writing it.
    pub fn leave_out(&self, file: &Path, unread: &Path, before: Option<Before>, tracks: &[Track]) -> Shown {
        let (chosen, tracks) = (&mut self.lock().chosen, subtitles(tracks));
        match before {
            Some(before) => chosen.leave_out(file, unread, before),
            None if chosen.file_for(file) == Some(unread) => return chosen.usual(&tracks),
            None => {}
        }
        chosen.shown(file, &tracks)
    }

    /// What would be heard of a clip that isn't open, if it was opened now.
    pub fn of(&self, info: &MediaInfo) -> Heard {
        let track = |(i, a): (usize, &recoder::Audio)| {
            let flags = Flags { default: a.default, original: a.original, of_picture: !a.language.is_empty() && a.language == info.language };
            Track { kind: Kind::Audio, id: i as i64 + 1, title: a.title.clone(), language: a.language.clone(), selected: i == 0, flags, file: String::new() }
        };
        let tracks: Vec<Track> = info.audio.iter().enumerate().map(track).collect();
        let tracks = audio(&tracks);
        if tracks.is_empty() {
            return Heard::default();
        }
        let wanted = self.lock().wanted(&info.path, &tracks);
        let places = if wanted.is_empty() { vec![0] } else { wanted.iter().map(|id| *id as usize - 1).collect() };
        Heard { names: told(&tracks, &places), places }
    }

    /// The answer for the small player in a dialog: the tracks that is about, by their places, as loud as they are here.
    pub fn choose_places(&self, places: Places) -> Choose {
        let taste = self.clone();
        Box::new(move |file, tracks| at_places(tracks, &places.lock().unwrap_or_else(|e| e.into_inner()), &taste.levels(file)).into())
    }

    /// The answer for mpv's thread.
    pub fn choose(&self) -> Choose {
        let taste = self.clone();
        Box::new(move |file, tracks| {
            let mut taste = taste.lock();
            let audio = audio(tracks);
            let known = |(again, count): &(Vec<i64>, usize)| *count == audio.len() && again.iter().all(|id| audio.iter().any(|t| t.id == *id));
            let mut heard = taste.again.take().filter(known).map_or_else(|| taste.wanted(file, &audio), |(again, _)| again);
            let levels = taste.levels.get(&spelled(file)).map(Vec::as_slice).unwrap_or_default();
            if heard.is_empty() && levels.first().is_some_and(|level| *level != 1.0) {
                // left to itself, mpv would play it as it was recorded
                heard.extend(audio.first().map(|t| t.id));
            }
            let subtitles = match taste.chosen.shown(file, &subtitles(tracks)) {
                Shown::Usual => "auto".into(),
                // the file is added once the clip is open
                Shown::Off | Shown::Add(_) => "no".into(),
                Shown::Track(id) => id.to_string(),
            };
            Tracks { heard: voices(&audio, &heard, levels), subtitles }
        })
    }
}

/// Which of a clip's audio tracks a dialog is about, counted from 0.
pub type Places = Arc<Mutex<Vec<usize>>>;

pub fn at_places(tracks: &[Track], places: &[usize], levels: &[f32]) -> Vec<Voice> {
    let audio = audio(tracks);
    let heard: Vec<i64> = places.iter().filter_map(|place| audio.get(*place)).map(|t| t.id).collect();
    voices(&audio, &heard, levels)
}

fn audio(tracks: &[Track]) -> Vec<&Track> {
    tracks.iter().filter(|t| t.kind == Kind::Audio).collect()
}

fn subtitles(tracks: &[Track]) -> Vec<&Track> {
    tracks.iter().filter(|t| t.kind == Kind::Subtitle).collect()
}

/// These tracks, each as loud as it is to be.
fn voices(audio: &[&Track], heard: &[i64], levels: &[f32]) -> Vec<Voice> {
    let level = |id: i64| audio.iter().position(|t| t.id == id).and_then(|place| levels.get(place)).copied().unwrap_or(1.0);
    heard.iter().map(|id| (*id, level(*id))).collect()
}

fn signature(tracks: &[&Track]) -> String {
    // people come and go between recordings; what they are recorded by stays
    tracks.iter().map(|t| plain(&t.title)).collect::<Vec<_>>().join("|")
}

/// "591075204185456641:voice", as Discord calls it, is a voice.
fn plain(title: &str) -> String {
    let title = title.trim();
    let title = title.split_once(':').filter(|(number, _)| !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit())).map_or(title, |(_, rest)| rest);
    title.replace('_', " ").trim().to_owned()
}

/// Names for tracks of one kind, in their order. Several of the same name are numbered.
pub fn names<'a>(tracks: impl Iterator<Item = &'a Track>) -> Vec<String> {
    let name = |(i, track): (usize, &Track)| {
        let mut name = plain(&track.title);
        if let Some(first) = name.chars().next().filter(|c| c.is_lowercase()) {
            name.replace_range(..first.len_utf8(), &first.to_uppercase().to_string());
        }
        if let Some(number) = name.strip_prefix("Track").filter(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())) {
            name = format!("Track {number}");
        }
        match (name.is_empty(), track.language.as_str()) {
            (true, "") => format!("Track {}", i + 1),
            (true, language) => language.to_uppercase(),
            (false, "") => name,
            (false, language) => format!("{name} ({})", language.to_uppercase()),
        }
    };
    let names: Vec<String> = tracks.enumerate().map(name).collect();
    let numbered = |(i, name): (usize, &String)| {
        let same = |names: &[String]| names.iter().filter(|n| *n == name).count();
        if same(&names) > 1 { format!("{name} {}", same(&names[..i]) + 1) } else { name.clone() }
    };
    names.iter().enumerate().map(numbered).collect()
}

/// "Game + Mic", for the tracks at these places; None where there is only one to hear.
fn told(tracks: &[&Track], places: &[usize]) -> Option<String> {
    let names = names(tracks.iter().copied());
    let heard = places.iter().filter_map(|i| names.get(*i).cloned()).collect::<Vec<_>>();
    match heard.len() {
        0 => None,
        _ if names.len() < 2 => None,
        1..=3 => Some(heard.join(" + ")),
        n => Some(format!("{n} Tracks")),
    }
}

/// Parts of one recording rather than the same film in several languages?
fn is_recorded(audio: &[&Track]) -> bool {
    audio.len() > 1 && audio.iter().all(|t| t.language.is_empty())
}

/// `parts`: those that are heard together, see `Taste::parts`.
fn choices(audio: &[&Track], parts: Vec<i64>) -> Vec<Choice> {
    let all = Some(parts).filter(|parts| parts.len() > 1).map(|tracks| Choice { name: "All".into(), tracks });
    let single = audio.iter().zip(names(audio.iter().copied())).map(|(t, name)| Choice { name, tracks: vec![t.id] });
    // Discord adds a copy of the mix under another name
    let single = single.filter(|choice| !choice.name.ends_with(" copy"));
    all.into_iter().chain(single).collect()
}

impl Player {
    /// What of the open clip can be heard, the usual first.
    pub(super) fn audio_choices(&self) -> Vec<Choice> {
        let state = self.transport.mpv.state();
        let audio = audio(&state.tracks);
        if audio.is_empty() {
            return Vec::new();
        }
        let file = self.clip.as_ref().map(|c| c.path.as_path()).unwrap_or(Path::new(""));
        choices(&audio, self.hearing.lock().parts(file, &audio))
    }

    /// The clip has opened, and these are the tracks that are heard.
    pub(super) fn heard(&mut self, tracks: Vec<i64>) {
        let recorded = is_recorded(&audio(&self.transport.mpv.state().tracks));
        if let Some(clip) = &mut self.clip {
            (clip.heard, clip.recorded) = (tracks, recorded);
            clip.picked |= self.hearing.lock().chosen.heard_by_hand(&clip.path);
        }
    }

    /// One track, or several mixed together.
    fn hear(&mut self, tracks: Vec<i64>) {
        let Some(clip) = self.clip.as_mut().filter(|c| c.heard != tracks) else { return };
        clip.heard = tracks;
        self.sound_changed();
    }

    /// Have mpv play what is to be heard now, as loud as it is to be.
    fn sound_changed(&mut self) {
        let Some(clip) = &self.clip else { return };
        let levels = self.hearing.levels(&clip.path);
        self.transport.mpv.hear(&voices(&audio(&self.transport.mpv.state().tracks), &clip.heard, &levels));
        let heard = self.heard_levels();
        if let Some(clip) = &mut self.clip {
            // the ridge shows what is heard
            clip.scan.take_if(|scan| !scan.show(&heard));
            self.timeline.forget_ridge();
        }
    }

    /// The same while a slider is on its way: only what is heard follows, `set_levels` comes once it rests.
    pub(super) fn tune(&mut self, file: &Path, levels: Vec<f32>) {
        if let Some(clip) = self.clip.as_ref().filter(|c| c.path == file) {
            self.transport.mpv.tune(&voices(&audio(&self.transport.mpv.state().tracks), &clip.heard, &levels));
        }
        self.hearing.set_levels(file, levels);
    }

    /// The tracks of a clip get louder or quieter, here and in whatever is made of it.
    pub(super) fn set_levels(&mut self, file: &Path, levels: Vec<f32>) {
        self.hearing.set_levels(file, levels);
        if self.is_open(file) {
            self.sound_changed();
        }
    }

    /// Names for the audio tracks of the open clip, all of them and in their order.
    pub(super) fn track_names(&self) -> Vec<String> {
        names(audio(&self.transport.mpv.state().tracks).into_iter())
    }

    /// The setting has changed. The clip that is open follows it too, unless there is nothing to choose there.
    pub(super) fn hear_all(&mut self, together: bool) {
        self.hearing.together(together);
        if let Some(clip) = &self.clip {
            self.hearing.lock().chosen.forget_audio(&clip.path);
        }
        // all of them first, then one after another
        let mut choices = self.audio_choices();
        if choices.len() > 1 && choices[0].tracks.len() > 1 {
            self.hear(choices.swap_remove(usize::from(!together)).tracks);
        }
    }

    pub(super) fn hear_and_say(&mut self, choice: Choice, now: f64) {
        if let Some(clip) = &mut self.clip {
            clip.picked = true;
            let state = self.transport.mpv.state();
            let audio = audio(&state.tracks);
            self.hearing.lock().chosen.hear(&clip.path, &audio, &choice.tracks, audio.len() > 1 && !is_recorded(&audio));
        }
        let several = choice.tracks.len() > 1;
        if several || self.audio_choices().iter().any(|c| c.tracks.len() > 1) {
            self.settings.hear_all = several;
            self.hearing.together(several);
        }
        self.hear(choice.tracks);
        self.say(choice.name, now);
    }

    /// Subtitles by mpv's number, or none. The clip is seen with them the next time, and other films go by it.
    pub(super) fn see(&mut self, id: Option<i64>) {
        self.transport.mpv.set("sid", &id.map_or("no".into(), |id| id.to_string()));
        if let Some(clip) = &self.clip {
            self.hearing.lock().chosen.show(&clip.path, &subtitles(&self.transport.mpv.state().tracks), id);
        }
    }

    /// The next of the choices, by key.
    pub(super) fn next_audio(&mut self, now: f64) {
        let mut choices = self.audio_choices();
        if choices.len() < 2 {
            return self.say(if choices.is_empty() { "No Audio" } else { "One Audio Track" }.into(), now);
        }
        let heard = self.clip.as_ref().map(|c| c.heard.as_slice()).unwrap_or_default();
        let next = choices.iter().position(|c| c.tracks == heard).map_or(0, |i| (i + 1) % choices.len());
        self.hear_and_say(choices.swap_remove(next), now);
    }

    /// The heard tracks as ffmpeg counts them: among the audio tracks, from 0.
    pub(super) fn heard_places(&self) -> Vec<usize> {
        let state = self.transport.mpv.state();
        let heard = self.clip.as_ref().map(|c| c.heard.as_slice()).unwrap_or_default();
        audio(&state.tracks).iter().enumerate().filter(|(_, t)| heard.contains(&t.id)).map(|(i, _)| i).collect()
    }

    fn heard_levels(&self) -> Vec<(usize, f32)> {
        let levels = self.clip.as_ref().map(|c| self.hearing.levels(&c.path)).unwrap_or_default();
        self.heard_places().into_iter().map(|place| (place, levels.get(place).copied().unwrap_or(1.0))).collect()
    }

    pub(super) fn heard_now(&self) -> Heard {
        let places = self.heard_places();
        Heard { names: told(&audio(&self.transport.mpv.state().tracks), &places), places }
    }

    /// The tracks whose sound is worth reading: all of a recording, of a film just the one that is heard.
    pub(super) fn places_to_scan(&self) -> Vec<usize> {
        let count = audio(&self.transport.mpv.state().tracks).len();
        if self.clip.as_ref().is_some_and(|c| c.recorded) && count <= recoder::MOST_TRACKS {
            (0..count).collect()
        } else {
            self.heard_places()
        }
    }

    /// The clip's sound has been read: draw it, and correct what was guessed from the names.
    pub(super) fn sound_is_known(&mut self) {
        let Some((clip, scan)) = self.clip.as_ref().and_then(|c| Some((c, c.scan.as_ref()?))) else { return };
        let (file, picked, recorded, in_first, repeats) = (clip.path.clone(), clip.picked, clip.recorded, scan.in_first(), scan.repeats());
        let twice = !repeats.is_empty();
        self.hearing.set_repeats(&file, Some(repeats));
        if recorded && (twice || in_first.is_some()) {
            let before = self.heard_places();
            let state = self.transport.mpv.state();
            let audio = audio(&state.tracks);
            let hears = {
                let mut taste = self.hearing.lock();
                if let Some(in_first) = in_first.filter(|_| !picked) {
                    taste.mixes.insert(signature(&audio), in_first > 0.5);
                }
                // what was chosen, and not what is left of it by now: a clip may be read again once its length is known
                if picked { taste.wanted(&file, &audio) } else { taste.usual(&file, &audio) }
            };
            let one = || audio.iter().find(|t| t.selected).or(audio.first()).map(|t| t.id).into_iter().collect();
            self.hear(if hears.is_empty() { one() } else { hears });
            self.heard_changed(&file, &before);
        }
        let heard = self.heard_levels();
        if let Some(scan) = self.clip.as_mut().and_then(|c| c.scan.as_mut()) {
            scan.show(&heard);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop::native_path;

    const FILE: &str = "a.mp4";

    fn recording(titles: &[&str]) -> Vec<Track> {
        let track = |(i, title): (usize, &&str)| {
            let (title, language) = ((*title).into(), String::new());
            Track { kind: Kind::Audio, id: i as i64 + 1, title, language, selected: i == 0, flags: Flags::default(), file: String::new() }
        };
        titles.iter().enumerate().map(track).collect()
    }

    fn offered(tracks: &[Track], taste: &Taste) -> Vec<String> {
        let tracks = audio(tracks);
        choices(&tracks, taste.parts(Path::new(FILE), &tracks)).into_iter().map(|c| c.name).collect()
    }

    #[test]
    fn a_discord_clip_starts_with_its_mix() {
        let clip = recording(&["0:all", "0:application", "0:soundboard", "591075204185456641:voice", "858100775523319839:voice", "0:all_copy"]);
        assert_eq!(offered(&clip, &Taste::default()), ["All", "Application", "Soundboard", "Voice 1", "Voice 2"]);
        assert_eq!(choices(&audio(&clip), Taste::default().parts(Path::new(FILE), &audio(&clip)))[0].tracks, [1], "the mix alone, not everything twice");
        assert!(Taste { together: true, ..Taste::default() }.usual(Path::new(FILE), &audio(&clip)).is_empty(), "mpv takes the first by itself");
    }

    #[test]
    fn separate_parts_can_be_heard_together() {
        let mut taste = Taste { together: true, ..Taste::default() };
        assert_eq!(offered(&recording(&["", ""]), &taste), ["All", "Track 1", "Track 2"]);
        assert_eq!(offered(&recording(&["Game", "Mic"]), &taste), ["All", "Game", "Mic"]);
        // OBS: the same on every track, until the sound itself says otherwise
        let obs = recording(&["Track1", "Track2"]);
        assert_eq!(offered(&obs, &taste), ["Track 1", "Track 2"]);
        taste.mixes.insert(signature(&audio(&obs)), false);
        assert_eq!(offered(&obs, &taste), ["All", "Track 1", "Track 2"]);
        assert_eq!(taste.usual(Path::new(FILE), &audio(&obs)), [1, 2]);
        taste.repeats.insert(spelled(Path::new(FILE)), vec![1]);
        assert_eq!((taste.usual(Path::new(FILE), &audio(&obs)), offered(&obs, &taste)), (vec![1], vec!["Track 1".into(), "Track 2".into()]), "the same twice");
        assert_eq!(taste.usual(Path::new("b.mp4"), &audio(&obs)), [1, 2], "in that clip only");
        let three = recording(&["", "", ""]);
        assert_eq!(taste.usual(Path::new(FILE), &audio(&three)), [1, 3]);
        assert_eq!(taste.once(Path::new(FILE), &audio(&three), vec![1, 2, 3]), [1, 3], "All, chosen before that was known");
        assert_eq!(taste.once(Path::new(FILE), &audio(&three), vec![2]), [2], "that one, chosen by hand");
        taste.repeats.insert(spelled(Path::new(FILE)), Vec::new());
        assert_eq!(taste.once(Path::new(FILE), &audio(&three), vec![1, 2, 3]), [1, 2, 3], "read again, and it has more on it");
        taste.together = false;
        assert!(taste.usual(Path::new(FILE), &audio(&obs)).is_empty());
    }

    #[test]
    fn a_film_has_languages() {
        let mut film = recording(&["Commentary", "", ""]);
        (film[0].language, film[1].language, film[2].language) = ("eng".into(), "eng".into(), "deu".into());
        assert_eq!(offered(&film, &Taste::default()), ["Commentary (ENG)", "ENG", "DEU"]);
        assert!(Taste { together: true, ..Taste::default() }.usual(Path::new(FILE), &audio(&film)).is_empty(), "never several languages at once");
    }

    #[test]
    fn a_film_is_heard_in_its_original_language() {
        let film = |tracks: &[(&str, &str, &str)]| {
            let mut film = recording(&tracks.iter().map(|t| t.0).collect::<Vec<_>>());
            for (track, (_, language, flags)) in film.iter_mut().zip(tracks) {
                track.language = (*language).into();
                track.flags = Flags { default: flags.contains('d'), original: flags.contains('o'), of_picture: flags.contains('p') };
            }
            Taste { together: true, ..Taste::default() }.usual(Path::new(FILE), &audio(&film))
        };
        let dub = ("HDrezka Studio", "rus", "d");
        assert_eq!(film(&[dub, ("", "ukr", ""), ("", "eng", "o")]), [3]);
        assert_eq!(film(&[dub, ("Commentary, original crew", "eng", ""), ("Original (Atmos)", "eng", "")]), [3]);
        assert_eq!(film(&[dub, ("Оригинал", "eng", "")]), [2]);
        assert_eq!(film(&[("Studio", "rus", ""), ("", "ukr", ""), ("", "eng", "d")]), [3]);
        assert_eq!(film(&[dub, ("", "eng", "p"), ("Commentary", "eng", "p")]), [2]);
        assert!(film(&[("", "eng", "dp"), ("", "deu", "")]).is_empty() && film(&[dub, ("", "eng", "")]).is_empty(), "the first, as mpv plays it");
    }

    #[test]
    fn a_clip_that_is_not_open_would_sound_as_if_it_was() {
        let info = |titles: &[&str]| {
            let audio = |title: &&str| {
                let mut audio = recoder::Audio::default();
                audio.title = (*title).into();
                audio
            };
            let mut info = MediaInfo::default();
            info.audio = titles.iter().map(audio).collect();
            info
        };
        let hearing = Hearing::new(true);
        let of = |hearing: &Hearing, titles: &[&str]| hearing.of(&info(titles));
        assert_eq!(of(&hearing, &["Game", "Mic"]), Heard { places: vec![0, 1], names: Some("Game + Mic".into()) });
        assert_eq!(of(&hearing, &["0:all", "0:application"]), Heard { places: vec![0], names: Some("All".into()) });
        assert_eq!([of(&hearing, &["Game"]), of(&hearing, &[])], [Heard::default(), Heard::default()]);
        hearing.together(false);
        assert_eq!(of(&hearing, &["Game", "Mic"]).places, [0]);
    }

    #[test]
    fn a_clip_opened_again_sounds_as_before() {
        let hearing = Hearing::new(true);
        let (clip, file) = (recording(&["Game", "Mic"]), Path::new("a.mp4"));
        hearing.keep(vec![2], 2);
        let choose = hearing.choose();
        assert_eq!(choose(file, &clip).heard, [(2, 1.0)]);
        assert_eq!(choose(file, &clip).heard, [(1, 1.0), (2, 1.0)], "only that once");
        hearing.keep(vec![7], 2);
        assert_eq!(choose(file, &clip).heard, [(1, 1.0), (2, 1.0)], "not in a clip without that track");
        // what it was merged into has a microphone as well
        hearing.keep(vec![1], 1);
        assert_eq!(choose(file, &clip).heard, [(1, 1.0), (2, 1.0)], "not in one with more of them");
    }

    #[test]
    fn a_track_stays_as_loud_as_it_was_set() {
        let hearing = Hearing::new(true);
        let (clip, file, moved) = (recording(&["Game", "Mic"]), &native_path("C:\\Clips\\a.mp4"), &native_path("C:\\Best\\a.mp4"));
        let choose = hearing.choose();
        hearing.set_levels(file, vec![1.0, 0.4]);
        assert_eq!(choose(file, &clip).heard, [(1, 1.0), (2, 0.4)]);
        assert_eq!(choose(Path::new("b.mp4"), &clip).heard, [(1, 1.0), (2, 1.0)], "only that clip");
        hearing.moved(&native_path("C:\\Clips"), &native_path("C:\\Best"));
        assert_eq!((hearing.levels(file), hearing.levels(moved)), (vec![], vec![1.0, 0.4]));
        // where mpv chooses by itself there is nothing to set
        hearing.together(false);
        assert_eq!(choose(moved, &clip).heard, []);
        hearing.set_levels(moved, vec![1.5, 0.4]);
        assert_eq!(choose(moved, &clip).heard, [(1, 1.5)]);
        hearing.set_levels(moved, vec![1.0, 1.0]);
        assert_eq!(hearing.levels(moved), []);
    }

    #[test]
    fn a_repeated_track_is_known_wherever_the_clip_goes() {
        let (a, b, new) = (&native_path("C:\\Clips\\a.mp4"), &native_path("C:\\Clips\\b.mp4"), &native_path("C:\\Clips\\a - Merged.mp4"));
        let hearing = Hearing::new(true);
        let heard = |file: &Path| hearing.choose()(file, &recording(&["Game", "Game 2", "Mic"])).heard.iter().map(|(id, _)| *id).collect::<Vec<_>>();
        hearing.set_repeats(a, Some(vec![1]));
        hearing.set_repeats(b, Some(vec![2]));
        assert_eq!((heard(a), heard(b)), (vec![1, 3], vec![1, 2]));
        hearing.moved(a, b);
        assert_eq!((heard(a), heard(b)), (vec![1, 2, 3], vec![1, 3]), "what was there before is gone");
        hearing.moved(&native_path("C:\\Clips"), &native_path("C:\\Best"));
        let b = &native_path("C:\\Best\\b.mp4");
        assert_eq!(heard(b), [1, 3]);
        // the same tracks in another format, then something made of others, too
        hearing.replaced(b, new, Some(&[1.0, 1.0, 1.0]));
        assert_eq!(heard(b), [1, 3]);
        hearing.replaced(b, new, None);
        assert_eq!(heard(b), [1, 2, 3], "nobody knows yet");
        hearing.set_repeats(b, Some(vec![1]));
        hearing.set_repeats(new, Some(vec![]));
        hearing.replaced(b, new, None);
        assert_eq!(heard(b), [1, 2, 3], "it was listened to by itself");
        assert_eq!(hearing.repeats(new), None);
        // another file gets a name that was known
        hearing.set_repeats(b, Some(vec![1]));
        hearing.gone(&native_path("C:\\Best\\B"));
        assert_eq!(hearing.repeats(b), Some(vec![1]));
        hearing.gone(b.parent().unwrap());
        assert_eq!(heard(b), [1, 2, 3]);
    }

    #[test]
    fn what_replaces_a_clip_is_only_as_loud_as_it_was_set_once() {
        let (clip, new) = (Path::new("a.mkv"), Path::new("a - Upscaled.mp4"));
        // how loud the clip is, how loud it was when the new file was made, and what is left to be done to that
        let left = |now: &[f32], made_at: &[f32]| {
            let hearing = Hearing::new(true);
            hearing.set_levels(clip, now.to_vec());
            hearing.replaced(clip, new, Some(made_at));
            hearing.levels(clip)
        };
        assert_eq!(left(&[1.0, 0.5], &[1.0, 0.5]), [], "it is in the file");
        assert_eq!(left(&[1.0, 0.5], &[1.0, 1.0]), [1.0, 0.5], "set since");
        assert_eq!(left(&[1.0, 0.25], &[1.0, 0.5]), [1.0, 0.5], "set again since");
        assert_eq!(left(&[], &[1.0, 0.5]), [1.0, 2.0], "taken back since");
        assert_eq!(left(&[], &[0.0, 0.1]), [1.0, 2.0], "there is a limit, and nothing to be made of silence");
        assert_eq!((left(&[1.0, 0.5], &[1.0]), left(&[1.0, 0.5], &[])), (vec![], vec![]), "in one track now");
        // the new one has been listened to by itself
        let hearing = Hearing::new(true);
        hearing.set_levels(clip, vec![1.0, 0.5]);
        hearing.set_levels(new, vec![0.8, 1.0]);
        hearing.replaced(clip, new, Some(&[1.0, 1.0]));
        assert_eq!((hearing.levels(clip), hearing.levels(new)), (vec![0.8, 1.0], vec![]));
    }

    #[test]
    fn what_was_chosen_for_one_clip_says_nothing_about_a_merge() {
        let (clip, new) = (Path::new("a.mp4"), Path::new("a - Merged.mp4"));
        let tracks = recording(&["Game", "Mic"]);
        let heard = |made_at: Option<&[f32]>| {
            let hearing = Hearing::new(true);
            hearing.lock().chosen.hear(clip, &audio(&tracks), &[1], false);
            hearing.replaced(clip, new, made_at);
            hearing.choose()(clip, &tracks).heard
        };
        assert_eq!(heard(Some(&[1.0, 1.0])), [(1, 1.0)], "the same clip, cropped for example");
        assert_eq!(heard(None), [(1, 1.0), (2, 1.0)], "the microphone is of another clip, too");
    }

    #[cfg(windows)]
    #[test]
    fn a_clip_is_as_loud_in_other_letters() {
        let hearing = Hearing::new(true);
        hearing.set_levels(Path::new("C:\\Clips\\a.mp4"), vec![0.4]);
        assert_eq!(hearing.levels(Path::new("c:\\clips\\A.mp4")), [0.4]);
    }
}
