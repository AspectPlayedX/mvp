//! What goes over D-Bus, where the parts of a Linux desktop talk to each other: that nothing may go to sleep, how far a job is,
//! and what the user has set for all programs. Not every desktop has every part, so each is a wish and nothing depends on it.

use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use eframe::egui::Context;
use zbus::blocking::connection::Builder;
use zbus::blocking::{Connection, Proxy};
use zbus::zvariant::{OwnedFd, OwnedValue, Value};

use crate::desktop::{Awake, Preferences, Progress};

/// For how long to wait for an answer.
const PATIENCE: Duration = Duration::from_secs(5);
/// What the desktop calls the player, see scripts/install.sh.
const LAUNCHER: &str = "application://mvp-next.desktop";

pub enum Wish {
    Awake(Awake),
    Progress(Progress),
}

/// Takes wishes from now on, one after another.
pub fn listen() -> Sender<Wish> {
    let (wish, wishes) = channel();
    let _ = thread::Builder::new().name("desktop".into()).spawn(move || {
        let Some(bus) = session() else { return };
        let mut hold = None;
        for wish in wishes {
            match wish {
                Wish::Awake(awake) => {
                    // the new one first, so that nothing sleeps in between
                    let new = Hold::take(&bus, awake);
                    if let Some(old) = std::mem::replace(&mut hold, new) {
                        old.release(&bus);
                    }
                }
                Wish::Progress(progress) => show(&bus, progress),
            }
        }
    });
    wish
}

fn session() -> Option<Connection> {
    Builder::session().ok()?.method_timeout(PATIENCE).build().ok()
}

/// Some part of the desktop has promised to stay awake. It ends with the player at the latest, because then the line goes dead.
enum Hold {
    /// who, and the number to give it back with
    Promise(&'static Place, u32),
    /// for as long as this is open
    Login(#[allow(dead_code)] OwnedFd),
}

/// Where to ask for it.
struct Place {
    name: &'static str,
    path: &'static str,
    release: &'static str,
}

const SCREEN: Place = Place { name: "org.freedesktop.ScreenSaver", path: "/org/freedesktop/ScreenSaver", release: "UnInhibit" };
const POWER: Place = Place { name: "org.freedesktop.PowerManagement.Inhibit", path: "/org/freedesktop/PowerManagement/Inhibit", release: "UnInhibit" };
const SESSION: Place = Place { name: "org.gnome.SessionManager", path: "/org/gnome/SessionManager", release: "Uninhibit" };

impl Hold {
    fn take(bus: &Connection, awake: Awake) -> Option<Hold> {
        const WHO: &str = "Mvp Next";
        // the session manager's own numbers: not to suspend, and not to count as left alone
        const SUSPEND: u32 = 4;
        const IDLE: u32 = 8;
        let (place, why, flags) = match awake {
            Awake::Nothing => return None,
            Awake::Computer => (&POWER, "Working", SUSPEND),
            Awake::Screen => (&SCREEN, "Playing", SUSPEND | IDLE),
        };
        let ask = |place: &'static Place, what: &dyn Fn() -> zbus::Result<zbus::Message>| Some(Hold::Promise(place, what().ok()?.body().deserialize().ok()?));
        ask(place, &|| bus.call_method(Some(place.name), place.path, Some(place.name), "Inhibit", &(WHO, why)))
            .or_else(|| ask(&SESSION, &|| bus.call_method(Some(SESSION.name), SESSION.path, Some(SESSION.name), "Inhibit", &(WHO, 0_u32, why, flags))))
            .or_else(|| {
                const LOGIN: &str = "org.freedesktop.login1";
                let system = Builder::system().ok()?.method_timeout(PATIENCE).build().ok()?;
                let answer = system.call_method(Some(LOGIN), "/org/freedesktop/login1", Some("org.freedesktop.login1.Manager"), "Inhibit", &("idle", WHO, why, "block"));
                Some(Hold::Login(answer.ok()?.body().deserialize().ok()?))
            })
    }

    fn release(self, bus: &Connection) {
        if let Hold::Promise(place, number) = self {
            let _ = bus.call_method(Some(place.name), place.path, Some(place.name), place.release, &(number,));
        }
    }
}

/// On the player's button in docks and taskbars. Whoever shows such a thing listens for this.
fn show(bus: &Connection, progress: Progress) {
    let (part, visible) = match progress {
        Progress::Part(part) => (f64::from(part.clamp(0.0, 1.0)), true),
        Progress::Busy => (0.0, true),
        Progress::None | Progress::Failed => (0.0, false),
    };
    let says = std::collections::HashMap::from([("progress", Value::from(part)), ("progress-visible", Value::from(visible))]);
    let _ = bus.emit_signal(None::<&str>, "/com/mvpnext/Player", "com.canonical.Unity.LauncherEntry", "Update", &(LAUNCHER, says));
}

const PORTAL: &str = "org.freedesktop.portal.Desktop";
const GNOME: &str = "org.gnome.desktop.interface";
const LOOKS: &str = "org.freedesktop.appearance";
const ANIMATIONS: (&str, &str) = (GNOME, "enable-animations");
const REDUCED: (&str, &str) = (LOOKS, "reduced-motion");
const CONTRAST: (&str, &str) = (LOOKS, "contrast");

/// Keeps `preferences` as the user has them, from a moment after this on.
pub fn follow_preferences(ctx: &Context, preferences: Arc<Mutex<Preferences>>) {
    let ctx = ctx.clone();
    let _ = thread::Builder::new().name("preferences".into()).spawn(move || {
        let Some(bus) = session() else { return };
        let Ok(portal) = Proxy::new(&bus, PORTAL, "/org/freedesktop/portal/desktop", "org.freedesktop.portal.Settings") else { return };
        // listening comes first, or a change in between would be lost
        let Ok(changes) = portal.receive_signal("SettingChanged") else { return };
        let set = |(space, key): (&str, &str), value: &Value| {
            let mut now = preferences.lock().unwrap_or_else(PoisonError::into_inner);
            let was = *now;
            learn(&mut now, (space, key), value);
            if *now != was {
                ctx.request_repaint();
            }
        };
        for (space, key) in [ANIMATIONS, REDUCED, CONTRAST] {
            if let Ok(value) = portal.call::<_, _, OwnedValue>("Read", &(space, key)) {
                set((space, key), &value);
            }
        }
        for change in changes {
            if let Ok((space, key, value)) = change.body().deserialize::<(String, String, OwnedValue)>() {
                set((&space, &key), &value);
            }
        }
    });
}

fn learn(preferences: &mut Preferences, which: (&str, &str), value: &Value) {
    match (which, value) {
        // older portals wrap the answer once more
        (_, Value::Value(inner)) => learn(preferences, which, inner),
        (ANIMATIONS, Value::Bool(on)) => preferences.animations = *on,
        (REDUCED, Value::U32(reduced)) if *reduced == 1 => preferences.animations = false,
        (CONTRAST, Value::U32(contrast)) => preferences.high_contrast = *contrast == 1,
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_desktops_settings_are_understood() {
        let mut p = Preferences { animations: true, message: 5.0, double_click: 0.4, high_contrast: false };
        learn(&mut p, ANIMATIONS, &Value::Value(Box::new(Value::Bool(false))));
        assert!(!p.animations);
        learn(&mut p, ANIMATIONS, &Value::Bool(true));
        learn(&mut p, REDUCED, &Value::U32(0));
        assert!(p.animations && !p.high_contrast);
        learn(&mut p, REDUCED, &Value::U32(1));
        learn(&mut p, CONTRAST, &Value::U32(1));
        assert!(!p.animations && p.high_contrast);
        learn(&mut p, (GNOME, "font-name"), &Value::from("Inter 11"));
        assert!(p.high_contrast);
    }
}
