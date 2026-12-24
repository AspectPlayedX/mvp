//! Files dragged into the window and out of it. winit's own way in ends the process when Windows asks it something it didn't
//! expect, and doesn't say where the pointer is; and it has no way out. So neither goes through winit.

use std::cell::{Cell, RefCell};
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;

use eframe::egui::{pos2, Pos2};
use windows::core::{implement, Ref, Result, HSTRING};
use windows::Win32::Foundation::{LPARAM, POINT, POINTL, WPARAM};
use windows::Win32::System::Com::{CoCreateInstance, IDataObject, CLSCTX_INPROC_SERVER, DVASPECT_CONTENT, FORMATETC, TYMED_HGLOBAL};
use windows::Win32::System::Ole::{
    IDropTarget, IDropTarget_Impl, OleInitialize, RegisterDragDrop, ReleaseStgMedium, RevokeDragDrop, CF_HDROP, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK,
    DROPEFFECT_NONE,
};
use windows::Win32::System::SystemServices::{MK_LBUTTON, MODIFIERKEYS_FLAGS};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_LBUTTON};
use windows::Win32::UI::Shell::{
    BHID_DataObject, CLSID_DragDropHelper, DefSubclassProc, DragQueryFileW, IDropTargetHelper, ILCreateFromPathW, ILFree, IShellItem, SHCreateItemFromParsingName,
    SHCreateShellItemArrayFromIDLists, SHDoDragDrop, HDROP,
};
use windows::Win32::UI::WindowsAndMessaging::{AllowSetForegroundWindow, GetCursorPos, PostMessageW, SetForegroundWindow, WM_LBUTTONUP, WM_MOUSEMOVE};

use crate::native::{packed, to_picture, Native};

/// Files another program holds over the window, or has dropped on it.
#[derive(Clone, Debug, PartialEq)]
pub struct Files {
    pub paths: Vec<PathBuf>,
    /// where the pointer is, in points
    pub at: Pos2,
}

#[derive(Default)]
pub(crate) struct Drags {
    held: RefCell<Option<Files>>,
    dropped: RefCell<Option<Files>>,
    /// files of ours that are about to leave
    pulled: RefCell<Vec<PathBuf>>,
    /// they are under the pointer now
    out: Cell<bool>,
    /// where they are, once they are back over the window
    back: Cell<Option<Pos2>>,
    /// where they were let go over it
    landed: Cell<Option<Pos2>>,
    /// there is something under them now that takes them
    welcome: Cell<bool>,
}

impl Drags {
    /// Whether the drag can begin.
    pub(crate) fn pull(&self, files: &[PathBuf]) -> bool {
        let files = if self.out.get() { &[] } else { files };
        *self.pulled.borrow_mut() = files.iter().filter_map(|file| std::path::absolute(file).ok()).collect();
        (self.landed.take(), self.welcome.set(false));
        !self.pulled.borrow().is_empty()
    }

    /// Where files of ours are held over the window, after they had left it.
    pub(crate) fn back(&self) -> Option<Pos2> {
        self.back.get()
    }

    /// Where they were let go, once.
    pub(crate) fn landed(&self) -> Option<Pos2> {
        self.landed.take()
    }

    /// Whether letting go of them now would do anything.
    pub(crate) fn welcome(&self, on: bool) {
        self.welcome.set(on);
    }

    pub(crate) fn dragging(&self) -> bool {
        self.out.get()
    }

    pub(crate) fn held(&self) -> Option<Files> {
        self.held.borrow().clone()
    }

    pub(crate) fn dropped(&self) -> Option<Files> {
        self.dropped.borrow_mut().take()
    }
}

/// From now on files can be dropped on the window.
pub(crate) fn accept(native: &'static Native) {
    unsafe {
        // winit does this only for a drop target of its own
        let _ = OleInitialize(None);
        let helper = CoCreateInstance(&CLSID_DragDropHelper, None, CLSCTX_INPROC_SERVER).ok();
        let target: IDropTarget = Target { native, helper }.into();
        // the window has winit's if that wasn't turned off
        let _ = RevokeDragDrop(native.window());
        let _ = RegisterDragDrop(native.window(), &target);
    }
}

#[implement(IDropTarget)]
struct Target {
    native: &'static Native,
    /// goes on showing the picture of the file under the pointer
    helper: Option<IDropTargetHelper>,
}

impl Target {
    fn point(&self, at: &POINTL) -> Pos2 {
        let p = to_picture(self.native.window(), POINT { x: at.x, y: at.y });
        let scale = self.native.ctx().pixels_per_point();
        pos2(p.x as f32 / scale, p.y as f32 / scale)
    }

    fn hold(&self, files: Option<Files>) {
        let changed = {
            let mut held = self.native.drags().held.borrow_mut();
            let changed = *held != files;
            *held = files;
            changed
        };
        if changed {
            self.native.ctx().request_repaint();
        }
    }

    /// The same for files of our own.
    fn follow(&self, at: Option<Pos2>) {
        if self.native.drags().back.replace(at) != at {
            self.native.ctx().request_repaint();
        }
    }

    /// Tells the other program what would happen to its files: they are only read. Moving is never accepted, or it would delete
    /// them afterwards.
    ///
    /// # Safety
    /// `effect` holds what the other program allows.
    unsafe fn answer(&self, effect: *mut DROPEFFECT) -> DROPEFFECT {
        let allowed = unsafe { *effect };
        let drags = self.native.drags();
        let welcome = if drags.out.get() { drags.welcome.get() } else { drags.held.borrow().is_some() };
        let answer = [DROPEFFECT_COPY, DROPEFFECT_LINK].into_iter().find(|e| welcome && allowed.contains(*e)).unwrap_or(DROPEFFECT_NONE);
        unsafe { *effect = answer };
        answer
    }
}

impl IDropTarget_Impl for Target_Impl {
    fn DragEnter(&self, data: Ref<IDataObject>, _: MODIFIERKEYS_FLAGS, at: &POINTL, effect: *mut DROPEFFECT) -> Result<()> {
        if self.native.dragging() {
            // our own, which are here already
            self.follow(Some(self.point(at)));
        } else {
            let paths = data.as_ref().map(files).unwrap_or_default();
            self.hold((!paths.is_empty()).then(|| Files { paths, at: self.point(at) }));
        }
        let answer = unsafe { self.answer(effect) };
        if let Some(helper) = &self.helper {
            let _ = unsafe { helper.DragEnter(self.native.window(), data.as_ref(), &POINT { x: at.x, y: at.y }, answer) };
        }
        Ok(())
    }

    fn DragOver(&self, _: MODIFIERKEYS_FLAGS, at: &POINTL, effect: *mut DROPEFFECT) -> Result<()> {
        if self.native.dragging() {
            self.follow(Some(self.point(at)));
        } else {
            let moved = self.native.held().map(|files| Files { at: self.point(at), ..files });
            self.hold(moved);
        }
        let answer = unsafe { self.answer(effect) };
        if let Some(helper) = &self.helper {
            let _ = unsafe { helper.DragOver(&POINT { x: at.x, y: at.y }, answer) };
        }
        Ok(())
    }

    fn DragLeave(&self) -> Result<()> {
        self.follow(None);
        self.hold(None);
        if let Some(helper) = &self.helper {
            let _ = unsafe { helper.DragLeave() };
        }
        Ok(())
    }

    fn Drop(&self, data: Ref<IDataObject>, _: MODIFIERKEYS_FLAGS, at: &POINTL, effect: *mut DROPEFFECT) -> Result<()> {
        let answer = unsafe { self.answer(effect) };
        if let Some(helper) = &self.helper {
            let _ = unsafe { helper.Drop(data.as_ref(), &POINT { x: at.x, y: at.y }, answer) };
        }
        if self.native.dragging() {
            self.native.drags().landed.set(Some(self.point(at)).filter(|_| answer != DROPEFFECT_NONE));
            self.follow(None);
            return Ok(());
        }
        let files = self.native.held().filter(|_| answer != DROPEFFECT_NONE).map(|files| Files { at: self.point(at), ..files });
        // The other program still has the keyboard, but the next key is meant for the player. OLE has it allowed to come forward, and
        // where that didn't work, trying would only make its taskbar button blink.
        if files.is_some() && unsafe { AllowSetForegroundWindow(std::process::id()) }.is_ok() {
            let _ = unsafe { SetForegroundWindow(self.native.window()) };
        }
        self.native.drags().dropped.replace(files);
        self.hold(None);
        Ok(())
    }
}

/// The files another program offers. None for text, a link, or something that is no file yet, such as a mail attachment.
fn files(data: &IDataObject) -> Vec<PathBuf> {
    let list = FORMATETC { cfFormat: CF_HDROP.0, dwAspect: DVASPECT_CONTENT.0, lindex: -1, tymed: TYMED_HGLOBAL.0 as u32, ..Default::default() };
    let Ok(mut medium) = (unsafe { data.GetData(&list) }) else { return Vec::new() };
    let list = HDROP(unsafe { medium.u.hGlobal }.0);
    let name = |i| {
        let mut name = vec![0; unsafe { DragQueryFileW(list, i, None) } as usize + 1];
        let length = unsafe { DragQueryFileW(list, i, Some(&mut name)) } as usize;
        PathBuf::from(OsString::from_wide(&name[..length]))
    };
    let names = (0..unsafe { DragQueryFileW(list, u32::MAX, None) }).map(name).collect();
    unsafe { ReleaseStgMedium(&mut medium) };
    names
}

/// What Explorer would hand over for these files, their picture included. They may be from several folders.
pub(crate) fn data_of(files: &[PathBuf]) -> Result<IDataObject> {
    unsafe {
        if let [file] = files {
            let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(file.as_path()), None)?;
            return item.BindToHandler(None, &BHID_DataObject);
        }
        let ids: Vec<_> = files.iter().map(|file| ILCreateFromPathW(&HSTRING::from(file.as_path())).cast_const()).filter(|id| !id.is_null()).collect();
        let data = SHCreateShellItemArrayFromIDLists(&ids).and_then(|all| all.BindToHandler(None, &BHID_DataObject));
        ids.iter().for_each(|id| ILFree(Some(*id)));
        data
    }
}

/// The whole drag, from a message of its own. It returns once the file is dropped somewhere or the user gives up. Until then
/// Windows goes on delivering messages, and with them frames.
pub(crate) fn out(native: &Native) {
    let files = std::mem::take(&mut *native.drags().pulled.borrow_mut());
    // let go in the meantime
    if files.is_empty() || unsafe { GetKeyState(VK_LBUTTON.0 as i32) } >= 0 {
        return;
    }
    let Ok(data) = data_of(&files) else { return };
    native.drags().out.set(true);
    unsafe {
        // OLE holds back every other message until the mouse has moved for the first time
        let _ = PostMessageW(Some(native.window()), WM_MOUSEMOVE, WPARAM(MK_LBUTTON.0 as usize), pointer(native));
        // a copy only: Explorer would otherwise move the clip away when it is dropped on a folder of the same disk
        let _ = SHDoDragDrop(Some(native.window()), &data, None, DROPEFFECT_COPY);
    }
    native.drags().out.set(false);
    native.drags().back.set(None);
    let_go(native);
}

/// The drag kept the mouse to itself, so winit and egui still think the button is down where it was pressed.
fn let_go(native: &Native) {
    // over another program there is no pointer for us; over the picture the next move brings it back
    for (message, at) in [(WM_MOUSEMOVE, pointer(native)), (WM_LBUTTONUP, pointer(native)), (WM_MOUSELEAVE, LPARAM(0))] {
        unsafe { DefSubclassProc(native.window(), message, WPARAM(0), at) };
    }
    native.ctx().request_repaint();
}

/// Where the pointer is now, as a mouse message says it.
fn pointer(native: &Native) -> LPARAM {
    let mut pointer = POINT::default();
    let _ = unsafe { GetCursorPos(&mut pointer) };
    packed(to_picture(native.window(), pointer))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::tests::with_window;
    use std::sync::{Mutex, MutexGuard, PoisonError};
    use windows::core::Interface;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::Com::IDataObject;
    use windows::Win32::System::Ole::DROPEFFECT_MOVE;
    use windows::Win32::UI::Shell::{FOLDERID_ComputerFolder, SHGetKnownFolderItem, KF_FLAG_DEFAULT};
    use windows::Win32::UI::WindowsAndMessaging::{DispatchMessageW, PeekMessageW, MSG, PM_REMOVE};

    const HERE: POINTL = POINTL { x: 340, y: 250 };
    const KEYS: MODIFIERKEYS_FLAGS = MODIFIERKEYS_FLAGS(0);

    /// The shell has one picture per process for what is under the pointer, and breaks if two threads move it at once. The player
    /// has a single window, but tests run side by side.
    fn alone() -> MutexGuard<'static, ()> {
        static POINTER: Mutex<()> = Mutex::new(());
        POINTER.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Two files as Explorer would hand them over, one with a name that isn't plain.
    fn two_files(test: &str) -> (Vec<PathBuf>, IDataObject) {
        let clip = std::env::temp_dir().join(format!("mvp {test} #1 日本 {}.mp4", std::process::id()));
        let files = vec![std::path::absolute("Cargo.toml").unwrap(), clip];
        std::fs::write(&files[1], "").unwrap();
        let data = data_of(&files).unwrap();
        // only its name is needed from here on
        std::fs::remove_file(&files[1]).unwrap();
        (files, data)
    }

    fn target(native: &'static Native) -> IDropTarget {
        Target { native, helper: unsafe { CoCreateInstance(&CLSID_DragDropHelper, None, CLSCTX_INPROC_SERVER) }.ok() }.into()
    }

    /// What the target makes of an offer.
    fn enter(target: &IDropTarget, data: &IDataObject, allowed: DROPEFFECT) -> DROPEFFECT {
        let mut effect = allowed;
        unsafe { target.DragEnter(data, KEYS, HERE, &mut effect) }.unwrap();
        effect
    }

    #[test]
    fn files_from_explorer_are_seen_followed_and_dropped() {
        let _alone = alone();
        with_window(|window, native| {
            let ((files, data), target) = (two_files("dropped"), target(native));
            assert_eq!(enter(&target, &data, DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK), DROPEFFECT_COPY, "never a move");
            let at = |x: i32, y: i32| {
                let p = to_picture(window, POINT { x, y });
                pos2(p.x as f32, p.y as f32)
            };
            assert_eq!(native.held(), Some(Files { paths: files.clone(), at: at(340, 250) }));
            let mut effect = DROPEFFECT_COPY;
            unsafe { target.DragOver(KEYS, POINTL { x: 500, y: 300 }, &mut effect) }.unwrap();
            assert_eq!((effect, native.held().unwrap().at), (DROPEFFECT_COPY, at(500, 300)));
            unsafe { target.Drop(&data, KEYS, POINTL { x: 510, y: 310 }, &mut effect) }.unwrap();
            assert_eq!((effect, native.held()), (DROPEFFECT_COPY, None));
            assert_eq!(native.dropped(), Some(Files { paths: files.clone(), at: at(510, 310) }));
            assert_eq!(native.dropped(), None, "only once");
        });
    }

    #[test]
    fn only_copies_and_links_of_files_are_welcome() {
        let _alone = alone();
        with_window(|_, native| {
            let ((_, data), target) = (two_files("refused"), target(native));
            assert_eq!(enter(&target, &data, DROPEFFECT_LINK), DROPEFFECT_LINK);
            unsafe { target.DragLeave() }.unwrap();
            assert_eq!(native.held(), None);
            assert_eq!(enter(&target, &data, DROPEFFECT_MOVE), DROPEFFECT_NONE);
            let mut effect = DROPEFFECT_MOVE;
            unsafe { target.Drop(&data, KEYS, HERE, &mut effect) }.unwrap();
            assert_eq!((effect, native.dropped()), (DROPEFFECT_NONE, None));
            let no_file: IDataObject = unsafe {
                let computer: IShellItem = SHGetKnownFolderItem(&FOLDERID_ComputerFolder, KF_FLAG_DEFAULT, None).unwrap();
                computer.BindToHandler(None, &BHID_DataObject).unwrap()
            };
            assert_eq!(enter(&target, &no_file, DROPEFFECT_COPY), DROPEFFECT_NONE);
            assert_eq!(native.held(), None);
        });
    }

    #[test]
    fn a_file_of_our_own_is_only_taken_back_where_there_is_a_place_for_it() {
        let _alone = alone();
        with_window(|_, native| {
            let (data, target) = (data_of(&["C:\\Windows\\explorer.exe".into()]).unwrap(), target(native));
            native.drags().out.set(true);
            assert_eq!(enter(&target, &data, DROPEFFECT_COPY), DROPEFFECT_NONE);
            assert_eq!(native.held(), None, "it is nobody else's");
            assert!(native.drags().back().is_some());
            assert!(!native.drags().pull(&["Cargo.toml".into()]), "nor pulled twice");
            let mut effect = DROPEFFECT_COPY;
            unsafe { target.Drop(&data, KEYS, HERE, &mut effect) }.unwrap();
            assert_eq!((effect, native.drags().landed()), (DROPEFFECT_NONE, None));
            native.drags().welcome(true);
            assert_eq!(enter(&target, &data, DROPEFFECT_COPY), DROPEFFECT_COPY);
            let at = native.drags().back();
            effect = DROPEFFECT_COPY;
            unsafe { target.Drop(&data, KEYS, HERE, &mut effect) }.unwrap();
            assert_eq!((native.drags().back(), native.drags().landed()), (None, at));
            assert_eq!((native.drags().landed(), native.dropped()), (None, None), "only once, and nobody else's");
            native.drags().out.set(false);
            assert_eq!(enter(&target, &data, DROPEFFECT_COPY), DROPEFFECT_COPY);
        });
    }

    /// What this thread believes of the mouse. The real one may be in use, and would begin a drag that nothing ends.
    fn button(down: bool) {
        let mut keys = [0; 256];
        keys[VK_LBUTTON.0 as usize] = if down { 0x80 } else { 0 };
        unsafe { windows::Win32::UI::Input::KeyboardAndMouse::SetKeyboardState(&keys) }.unwrap();
        assert_eq!(unsafe { GetKeyState(VK_LBUTTON.0 as i32) } < 0, down);
    }

    #[test]
    fn nothing_is_dragged_once_the_button_is_up() {
        with_window(|_, native| {
            button(true);
            native.drag_out(&["Cargo.toml".into()]);
            assert_eq!(*native.drags().pulled.borrow(), [std::path::absolute("Cargo.toml").unwrap()]);
            let mut message = MSG::default();
            while unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE) }.as_bool() {
                button(false);
                unsafe { DispatchMessageW(&message) };
            }
            assert!(native.drags().pulled.borrow().is_empty() && !native.dragging());
        });
    }

    #[test]
    fn anyone_may_ask_the_target_for_what_it_is() {
        with_window(|_, native| {
            let unknown: windows::core::IUnknown = target(native).cast().unwrap();
            assert!(unknown.cast::<IDropTarget>().is_ok());
            assert!(unknown.cast::<IDataObject>().is_err(), "winit's ends the process here");
        });
    }

    #[test]
    fn the_window_has_the_target() {
        with_window(|window, _| {
            assert!(unsafe { RegisterDragDrop(HWND(window.0), &IDropTarget::from(Nobody)) }.is_err(), "it is taken");
        });
    }

    #[implement(IDropTarget)]
    struct Nobody;

    impl IDropTarget_Impl for Nobody_Impl {
        fn DragEnter(&self, _: Ref<IDataObject>, _: MODIFIERKEYS_FLAGS, _: &POINTL, _: *mut DROPEFFECT) -> Result<()> {
            Ok(())
        }
        fn DragOver(&self, _: MODIFIERKEYS_FLAGS, _: &POINTL, _: *mut DROPEFFECT) -> Result<()> {
            Ok(())
        }
        fn DragLeave(&self) -> Result<()> {
            Ok(())
        }
        fn Drop(&self, _: Ref<IDataObject>, _: MODIFIERKEYS_FLAGS, _: &POINTL, _: *mut DROPEFFECT) -> Result<()> {
            Ok(())
        }
    }
}
