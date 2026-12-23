//! Asks a Wayland desktop two things before there is a window: whether it enlarges what is drawn, and what it can share.

use std::sync::OnceLock;
use wayland_client::protocol::wl_output::{self, WlOutput};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::{Connection, Dispatch, QueueHandle};

#[derive(Clone, Copy, Default)]
struct Answer {
    enlarges: bool,
    shares: bool,
}

impl Dispatch<WlRegistry, ()> for Answer {
    fn event(answer: &mut Self, registry: &WlRegistry, event: wl_registry::Event, _: &(), _: &Connection, queue: &QueueHandle<Self>) {
        if let wl_registry::Event::Global { name, interface, version } = event {
            // from the second version on a screen tells its scale
            if interface == "wl_output" && version >= 2 {
                registry.bind::<WlOutput, _, _>(name, 2, queue, ());
            }
            // from the fourth version on this tells which graphics card is meant
            answer.shares |= interface == "zwp_linux_dmabuf_v1" && version >= 4;
        }
    }
}

impl Dispatch<WlOutput, ()> for Answer {
    fn event(answer: &mut Self, _: &WlOutput, event: wl_output::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        // one of 125 % is counted as 2 as well
        if let wl_output::Event::Scale { factor } = event {
            answer.enlarges |= factor > 1;
        }
    }
}

fn ask() -> Answer {
    static ANSWER: OnceLock<Answer> = OnceLock::new();
    *ANSWER.get_or_init(|| {
        // an open line that was handed to the player can be used only once
        if std::env::var_os("WAYLAND_SOCKET").is_some() {
            return Answer::default();
        }
        let ask = || {
            let desktop = Connection::connect_to_env().ok()?;
            let mut queue = desktop.new_event_queue();
            desktop.display().get_registry(&queue.handle(), ());
            let mut answer = Answer::default();
            // the first answer names the screens, the second describes them
            queue.roundtrip(&mut answer).ok()?;
            queue.roundtrip(&mut answer).ok()?;
            Some(answer)
        };
        ask().unwrap_or_default()
    })
}

/// Whether any screen is. False where there is no such desktop.
pub fn are_enlarged() -> bool {
    ask().enlarges
}

/// Whether programs can hand the desktop what is in the graphics card's memory. It can't where there is no such card.
pub fn share_memory() -> bool {
    ask().shares
}
