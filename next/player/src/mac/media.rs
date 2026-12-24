use std::cell::RefCell;
use std::collections::VecDeque;
use std::ptr::NonNull;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use block2::RcBlock;
use eframe::egui::Context;
use objc2::runtime::AnyObject;
use objc2_foundation::{NSDictionary, NSNumber, NSString};
use objc2_media_player::{
    MPMediaItemPropertyPlaybackDuration, MPMediaItemPropertyTitle, MPNowPlayingInfoCenter, MPNowPlayingInfoPropertyElapsedPlaybackTime,
    MPNowPlayingInfoPropertyPlaybackRate, MPNowPlayingPlaybackState, MPRemoteCommand, MPRemoteCommandCenter, MPRemoteCommandEvent, MPRemoteCommandHandlerStatus,
};

use crate::desktop::{MediaButton, MediaButtons};

const A_JUMP: f64 = 1.0;

#[derive(Clone, Debug, PartialEq)]
pub struct NowPlaying {
    pub title: String,
    pub duration: f64,
    pub position: f64,
    pub speed: f64,
    pub playing: bool,
}

impl NowPlaying {
    fn rate(&self) -> f64 {
        if self.playing { self.speed } else { 0.0 }
    }

    fn follows_from(&self, before: &NowPlaying, seconds_later: f64) -> bool {
        let expected = before.position + seconds_later * before.rate();
        (&self.title, self.duration, self.rate()) == (&before.title, before.duration, before.rate()) && (self.position - expected).abs() < A_JUMP
    }
}

#[derive(Clone, Copy)]
enum Key {
    Play,
    Pause,
    Toggle,
    Next,
    Previous,
}

#[derive(Default)]
struct Keys {
    usable: MediaButtons,
    pressed: VecDeque<MediaButton>,
}

impl Keys {
    fn press(&mut self, key: Key) -> bool {
        let MediaButtons { previous, play, next, playing } = self.usable;
        let (usable, button) = match key {
            Key::Play | Key::Pause | Key::Toggle => (play, MediaButton::PlayPause),
            Key::Next => (next, MediaButton::Next),
            Key::Previous => (previous, MediaButton::Previous),
        };
        let already_so = matches!((key, playing), (Key::Play, true) | (Key::Pause, false));
        if usable && !already_so {
            if button == MediaButton::PlayPause {
                self.usable.playing = !playing;
            }
            self.pressed.push_back(button);
        }
        usable
    }
}

#[derive(Default)]
pub struct Media {
    keys: Arc<Mutex<Keys>>,
    told: RefCell<Option<(NowPlaying, Instant)>>,
}

fn locked(keys: &Mutex<Keys>) -> MutexGuard<'_, Keys> {
    keys.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Media {
    pub fn listen(&self, ctx: &Context) {
        let centre = unsafe { MPRemoteCommandCenter::sharedCommandCenter() };
        let commands = unsafe {
            [
                (centre.playCommand(), Key::Play),
                (centre.pauseCommand(), Key::Pause),
                (centre.togglePlayPauseCommand(), Key::Toggle),
                (centre.nextTrackCommand(), Key::Next),
                (centre.previousTrackCommand(), Key::Previous),
            ]
        };
        for (command, key) in commands {
            self.answer(&command, key, ctx);
        }
    }

    fn answer(&self, command: &MPRemoteCommand, key: Key, ctx: &Context) {
        let (keys, ctx) = (Arc::clone(&self.keys), ctx.clone());
        let pressed = RcBlock::new(move |_: NonNull<MPRemoteCommandEvent>| {
            let taken = locked(&keys).press(key);
            ctx.request_repaint();
            if taken { MPRemoteCommandHandlerStatus::Success } else { MPRemoteCommandHandlerStatus::NoActionableNowPlayingItem }
        });
        unsafe { command.addTargetWithHandler(&pressed) };
    }

    pub fn allow(&self, usable: MediaButtons) {
        let mut keys = locked(&self.keys);
        if keys.usable == usable {
            return;
        }
        let neighbours_changed = (keys.usable.previous, keys.usable.next) != (usable.previous, usable.next);
        keys.usable = usable;
        drop(keys);
        if neighbours_changed && !cfg!(any(test, feature = "robot")) {
            unsafe {
                let centre = MPRemoteCommandCenter::sharedCommandCenter();
                centre.previousTrackCommand().setEnabled(usable.previous);
                centre.nextTrackCommand().setEnabled(usable.next);
            }
        }
    }

    pub fn press(&self, button: MediaButton) {
        locked(&self.keys).pressed.push_back(button);
    }

    pub fn pressed(&self) -> Option<MediaButton> {
        locked(&self.keys).pressed.pop_front()
    }

    pub fn usable(&self) -> MediaButtons {
        locked(&self.keys).usable
    }

    pub fn tell(&self, now: Option<NowPlaying>) {
        let mut told = self.told.borrow_mut();
        let known = match (&*told, &now) {
            (Some((before, since)), Some(now)) => now.follows_from(before, since.elapsed().as_secs_f64()),
            (None, None) => true,
            _ => false,
        };
        if known {
            return;
        }
        show_in_control_center(now.as_ref());
        *told = now.map(|now| (now, Instant::now()));
    }
}

fn show_in_control_center(now: Option<&NowPlaying>) {
    let centre = unsafe { MPNowPlayingInfoCenter::defaultCenter() };
    let Some(now) = now else {
        unsafe {
            centre.setNowPlayingInfo(None);
            centre.setPlaybackState(MPNowPlayingPlaybackState::Stopped);
        }
        return;
    };
    let title = NSString::from_str(&now.title);
    let [duration, position, rate] = [now.duration, now.position, now.rate()].map(NSNumber::new_f64);
    let values: [&AnyObject; 4] = [&title, &duration, &position, &rate];
    unsafe {
        let names = [MPMediaItemPropertyTitle, MPMediaItemPropertyPlaybackDuration, MPNowPlayingInfoPropertyElapsedPlaybackTime, MPNowPlayingInfoPropertyPlaybackRate];
        centre.setNowPlayingInfo(Some(&NSDictionary::from_slices(&names, &values)));
        centre.setPlaybackState(if now.playing { MPNowPlayingPlaybackState::Playing } else { MPNowPlayingPlaybackState::Paused });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn play_and_pause_say_what_is_wanted_and_the_key_turns_it_around() {
        let mut keys = Keys { usable: MediaButtons { play: true, playing: true, ..Default::default() }, ..Default::default() };
        assert!(keys.press(Key::Play), "it plays already");
        assert!(keys.pressed.is_empty());
        assert!(keys.press(Key::Pause) && keys.press(Key::Pause), "twice before the next frame");
        assert_eq!(keys.pressed, [MediaButton::PlayPause]);
        assert!(keys.press(Key::Toggle));
        assert_eq!(keys.pressed, [MediaButton::PlayPause; 2]);
        assert!(!keys.press(Key::Next), "there is no next clip");
        assert_eq!(keys.pressed.len(), 2);
    }

    #[test]
    fn control_center_is_told_only_what_it_cannot_work_out() {
        let at = |position, playing| NowPlaying { title: "Clip".into(), duration: 60.0, position, speed: 2.0, playing };
        assert!(at(14.0, true).follows_from(&at(10.0, true), 2.0), "twice as fast");
        assert!(!at(40.0, true).follows_from(&at(10.0, true), 2.0), "a jump");
        assert!(!at(10.0, false).follows_from(&at(10.0, true), 0.0), "paused");
        assert!(at(10.0, false).follows_from(&at(10.0, false), 500.0));
    }
}
