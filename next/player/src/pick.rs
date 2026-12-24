//! The system's own dialogs for choosing a file or a folder. Each runs on a thread of its own and belongs to the player's window: the
//! picture goes on moving behind it, and it stays in front of a player that is always on top.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, TryRecvError};

use eframe::egui::Context;
use rfd::FileDialog;

use crate::{mpv, shell, VIDEO_EXTENSIONS};

/// One dialog at a time. `T` says what it is for and comes back with the answer.
pub struct Picker<T> {
    open: Option<(T, Receiver<Option<PathBuf>>)>,
}

impl<T> Default for Picker<T> {
    fn default() -> Self {
        Picker { open: None }
    }
}

impl<T> Picker<T> {
    /// Without a `folder` the dialog starts where the last one ended.
    pub fn video(&mut self, ctx: &Context, purpose: T, folder: Option<&Path>) {
        let dialog = dialog(folder).add_filter("Videos", &VIDEO_EXTENSIONS[..]).add_filter("All Files", &["*"]);
        self.ask(ctx, purpose, move || dialog.pick_file());
    }

    pub fn subtitles(&mut self, ctx: &Context, purpose: T, folder: Option<&Path>) {
        let dialog = dialog(folder).add_filter("Subtitles", &mpv::SUBTITLES[..]).add_filter("All Files", &["*"]);
        self.ask(ctx, purpose, move || dialog.pick_file());
    }

    pub fn folder(&mut self, ctx: &Context, purpose: T, folder: Option<&Path>) {
        let dialog = dialog(folder);
        self.ask(ctx, purpose, move || dialog.pick_folder());
    }

    /// Each frame. Nothing comes of a dialog that was cancelled.
    pub fn chosen(&mut self) -> Option<(T, PathBuf)> {
        let answer = match self.open.as_ref()?.1.try_recv() {
            Err(TryRecvError::Empty) => return None,
            answer => answer.ok().flatten(),
        };
        let (purpose, _) = self.open.take()?;
        Some((purpose, answer?))
    }

    fn ask(&mut self, ctx: &Context, purpose: T, dialog: impl FnOnce() -> Option<PathBuf> + Send + 'static) {
        if self.open.is_none() {
            self.open = Some((purpose, shell::on_thread(ctx, dialog)));
        }
    }
}

fn dialog(folder: Option<&Path>) -> FileDialog {
    // spelled as Windows does, or it would start somewhere else
    let folder = folder.and_then(|f| std::path::absolute(f).ok());
    let dialog = folder.map_or(FileDialog::new(), |f| FileDialog::new().set_directory(f));
    owned(dialog)
}

/// By itself: from another thread the window would be blocked by it twice over.
#[cfg(target_os = "macos")]
fn owned(dialog: FileDialog) -> FileDialog {
    dialog
}

/// By the player's window, once there is one.
#[cfg(target_os = "linux")]
fn owned(dialog: FileDialog) -> FileDialog {
    match crate::native::window() {
        Some(window) => dialog.set_parent(window.as_ref()),
        None => dialog,
    }
}

#[cfg(windows)]
fn owned(dialog: FileDialog) -> FileDialog {
    match std::num::NonZeroIsize::new(shell::window().0 as isize) {
        Some(window) => dialog.set_parent(&owner::Owner(window)),
        None => dialog,
    }
}

#[cfg(windows)]
mod owner {
    use raw_window_handle::{DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle, RawWindowHandle, Win32WindowHandle, WindowHandle};

    /// The player's window, in the form rfd asks for.
    pub struct Owner(pub std::num::NonZeroIsize);

    impl HasWindowHandle for Owner {
        fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
            // SAFETY: the window is there for as long as the process
            Ok(unsafe { WindowHandle::borrow_raw(RawWindowHandle::Win32(Win32WindowHandle::new(self.0))) })
        }
    }

    impl HasDisplayHandle for Owner {
        fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
            Ok(DisplayHandle::windows())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;
    use std::time::{Duration, Instant};

    /// Asks each frame until the dialog is closed.
    fn wait<T>(picker: &mut Picker<T>) -> Option<(T, PathBuf)> {
        let began = Instant::now();
        // a busy computer may let a thread wait for seconds
        while began.elapsed() < Duration::from_secs(60) {
            let chosen = picker.chosen();
            if chosen.is_some() || picker.open.is_none() {
                return chosen;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        panic!("the dialog never closed");
    }

    #[test]
    fn the_answer_comes_back_with_what_it_is_for() {
        let mut picker = Picker::default();
        picker.ask(&Context::default(), "open", || Some("clip.mp4".into()));
        assert_eq!(wait(&mut picker), Some(("open", PathBuf::from("clip.mp4"))));
        assert!(picker.open.is_none());
    }

    #[test]
    fn a_second_dialog_waits_for_the_first_to_close() {
        let (close, closed) = channel::<()>();
        let mut picker = Picker::default();
        picker.ask(&Context::default(), 1, move || closed.recv().ok().and(None));
        picker.ask(&Context::default(), 2, || panic!("two dialogs at once"));
        assert!(picker.open.is_some() && picker.chosen().is_none());
        close.send(()).unwrap();
        assert_eq!(wait(&mut picker), None, "cancelled");
        picker.ask(&Context::default(), 3, || Some("clips".into()));
        assert_eq!(wait(&mut picker), Some((3, PathBuf::from("clips"))));
    }

    #[test]
    fn a_dialog_that_breaks_counts_as_cancelled() {
        let mut picker = Picker::default();
        picker.ask(&Context::default(), (), || panic!("on purpose"));
        assert_eq!(wait(&mut picker), None);
    }
}
