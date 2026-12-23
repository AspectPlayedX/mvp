//! Files dragged into the window. winit sees to that here, but it says nothing of where the pointer is, and it has no way out:
//! clips can be pulled onto a folder in the window, not into another program.

use std::path::PathBuf;

use eframe::egui::{Context, Pos2};

/// Files another program holds over the window, or has dropped on it.
#[derive(Clone, Debug, PartialEq)]
pub struct Files {
    pub paths: Vec<PathBuf>,
}

/// What becomes of files of ours outside the window, which here is nothing.
#[derive(Default)]
pub(crate) struct Drags;

impl Drags {
    pub(crate) fn back(&self) -> Option<Pos2> {
        None
    }

    pub(crate) fn landed(&self) -> Option<Pos2> {
        None
    }

    pub(crate) fn welcome(&self, _on: bool) {}
}

pub(crate) fn held(ctx: &Context) -> Option<Files> {
    let paths: Vec<PathBuf> = ctx.input(|i| i.raw.hovered_files.iter().filter_map(|file| file.path.clone()).collect());
    (!paths.is_empty()).then_some(Files { paths })
}

pub(crate) fn dropped(ctx: &Context) -> Option<Files> {
    let paths: Vec<PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().map(|file| file.path().to_owned()).collect());
    (!paths.is_empty()).then_some(Files { paths })
}
