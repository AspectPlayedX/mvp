//! Something being found out on another thread, so that the window never waits for a disk or for another program.

use std::sync::mpsc::{self, Receiver};
use std::thread;

use eframe::egui::Context;

#[derive(Default)]
pub enum Later<T> {
    #[default]
    Unasked,
    Coming(Receiver<T>),
    Here(T),
}

impl<T: Send + 'static> Later<T> {
    /// Find it out, unless that has been done or is under way.
    pub fn ask(&mut self, ctx: &Context, find_out: impl FnOnce() -> T + Send + 'static) {
        if !matches!(self, Later::Unasked) {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        thread::spawn(move || {
            let _ = tx.send(find_out());
            ctx.request_repaint();
        });
        *self = Later::Coming(rx);
    }

    /// Whether the answer has just come in. Call it once a frame.
    pub fn poll(&mut self) -> bool {
        let Later::Coming(rx) = self else { return false };
        let Ok(answer) = rx.try_recv() else { return false };
        *self = Later::Here(answer);
        true
    }

    pub fn get(&self) -> Option<&T> {
        match self {
            Later::Here(answer) => Some(answer),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn asks_once_and_hands_over_once() {
        let ctx = Context::default();
        let mut later = Later::default();
        later.ask(&ctx, || 7);
        later.ask(&ctx, || 8);
        while later.get().is_none() {
            later.poll();
            thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(later.get(), Some(&7));
    }
}
