use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;

use eframe::egui::Context;
use objc2::rc::Retained;
use objc2::runtime::Sel;
use objc2::{define_class, msg_send, sel, DefinedClass, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSApplication, NSControlStateValueOff, NSControlStateValueOn, NSEventModifierFlags, NSMenu, NSMenuItem, NSMenuItemValidation,
};
use objc2_foundation::{NSObject, NSObjectProtocol, NSString};

use super::media::Media;
use crate::chrome::{speed_text, SPEEDS};
use crate::desktop::MediaButton;
use crate::shell::{RECYCLE, SHOW};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MenuChoice {
    Open,
    Newest,
    Rename,
    Show,
    Trash,
    Restore,
    Gif,
    Undo,
    Media(MediaButton),
    Speed(f64),
    Loop,
    Mute,
    Settings,
    Shortcuts,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MenuState {
    pub no_dialog: bool,
    pub newest: bool,
    pub file: bool,
    pub binned: bool,
    pub gif: bool,
    pub undo: bool,
    pub loaded: bool,
    pub speed: f64,
    pub loops: bool,
    pub muted: bool,
}

struct Look {
    enabled: bool,
    ticked: bool,
    title: Option<&'static str>,
}

fn look(choice: MenuChoice, state: MenuState, media: &Media) -> Look {
    let buttons = media.usable();
    let (enabled, ticked) = match choice {
        MenuChoice::Media(MediaButton::PlayPause) => (buttons.play, false),
        MenuChoice::Media(MediaButton::Previous) => (buttons.previous, false),
        MenuChoice::Media(MediaButton::Next) => (buttons.next, false),
        MenuChoice::Open | MenuChoice::Settings | MenuChoice::Shortcuts => (state.no_dialog, false),
        MenuChoice::Newest => (state.no_dialog && state.newest, false),
        MenuChoice::Rename | MenuChoice::Show | MenuChoice::Trash => (state.no_dialog && state.file, false),
        MenuChoice::Restore => (state.no_dialog && state.binned, false),
        MenuChoice::Gif => (state.no_dialog && state.gif, false),
        MenuChoice::Undo => (state.no_dialog && state.undo, false),
        MenuChoice::Speed(speed) => (state.no_dialog && state.loaded, state.loaded && (speed - state.speed).abs() < 0.001),
        MenuChoice::Loop => (state.no_dialog && state.loaded, state.loops),
        MenuChoice::Mute => (state.no_dialog && state.loaded, state.muted),
    };
    let title = (choice == MenuChoice::Media(MediaButton::PlayPause)).then_some(if buttons.playing { "Pause" } else { "Play" });
    Look { enabled, ticked, title }
}

struct TargetState {
    choices: RefCell<Vec<MenuChoice>>,
    chosen: RefCell<VecDeque<MenuChoice>>,
    state: Cell<MenuState>,
    media: Rc<Media>,
    ctx: Context,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "MVPMenuTarget"]
    #[ivars = TargetState]
    struct Target;

    unsafe impl NSObjectProtocol for Target {}

    impl Target {
        #[unsafe(method(choose:))]
        fn choose(&self, item: &NSMenuItem) {
            let TargetState { chosen, media, ctx, .. } = self.ivars();
            match self.choice(item) {
                Some(MenuChoice::Media(button)) => media.press(button),
                Some(choice) => {
                    chosen.borrow_mut().push_back(choice);
                    show_window();
                }
                None => return,
            }
            ctx.request_repaint();
        }
    }

    unsafe impl NSMenuItemValidation for Target {
        #[unsafe(method(validateMenuItem:))]
        fn validate(&self, item: &NSMenuItem) -> bool {
            let TargetState { state, media, .. } = self.ivars();
            self.choice(item).is_some_and(|choice| {
                let look = look(choice, state.get(), media);
                item.setState(if look.ticked { NSControlStateValueOn } else { NSControlStateValueOff });
                if let Some(title) = look.title {
                    item.setTitle(&NSString::from_str(title));
                }
                look.enabled
            })
        }
    }
);

impl Target {
    fn choice(&self, item: &NSMenuItem) -> Option<MenuChoice> {
        let tag = usize::try_from(item.tag()).ok()?;
        self.ivars().choices.borrow().get(tag).copied()
    }
}

fn show_window() {
    if let Some(window) = super::system_window().filter(|window| window.isMiniaturized()) {
        window.deminiaturize(None);
    }
}

pub struct MenuBar(Retained<Target>);

impl MenuBar {
    pub fn install(main: MainThreadMarker, media: Rc<Media>, ctx: &Context) -> Option<MenuBar> {
        let app = NSApplication::sharedApplication(main);
        let bar = app.mainMenu()?;
        let state = TargetState { choices: RefCell::default(), chosen: RefCell::default(), state: Cell::default(), media, ctx: ctx.clone() };
        let target = Target::alloc(main).set_ivars(state);
        let made = MenuBar(unsafe { msg_send![super(target), init] });

        if let Some(own) = bar.itemAtIndex(0).and_then(|first| first.submenu()) {
            own.insertItem_atIndex(&NSMenuItem::separatorItem(main), 1);
            own.insertItem_atIndex(&made.item(main, "Settings", MenuChoice::Settings, ","), 2);
        }

        let file = submenu(main, &bar, "File");
        file.addItem(&made.item(main, "Open", MenuChoice::Open, "o"));
        file.addItem(&made.item(main, "Newest Clip", MenuChoice::Newest, ""));
        file.addItem(&NSMenuItem::separatorItem(main));
        file.addItem(&made.item(main, "Export As GIF", MenuChoice::Gif, ""));
        file.addItem(&NSMenuItem::separatorItem(main));
        file.addItem(&made.item(main, "Undo", MenuChoice::Undo, ""));
        file.addItem(&made.item(main, "Rename", MenuChoice::Rename, ""));
        file.addItem(&made.item(main, SHOW, MenuChoice::Show, ""));
        file.addItem(&made.item(main, &format!("Move To {RECYCLE}"), MenuChoice::Trash, ""));
        file.addItem(&made.item(main, "Restore", MenuChoice::Restore, ""));
        file.addItem(&NSMenuItem::separatorItem(main));
        file.addItem(&system_item(main, "Close", sel!(performClose:), "w", NSEventModifierFlags::Command));

        let playback = submenu(main, &bar, "Playback");
        playback.addItem(&made.item(main, "Play", MenuChoice::Media(MediaButton::PlayPause), ""));
        playback.addItem(&made.item(main, "Previous Clip", MenuChoice::Media(MediaButton::Previous), ""));
        playback.addItem(&made.item(main, "Next Clip", MenuChoice::Media(MediaButton::Next), ""));
        playback.addItem(&NSMenuItem::separatorItem(main));
        let speeds = submenu(main, &playback, "Speed");
        for speed in SPEEDS {
            speeds.addItem(&made.item(main, &speed_text(speed), MenuChoice::Speed(speed), ""));
        }
        playback.addItem(&made.item(main, "Loop", MenuChoice::Loop, ""));
        playback.addItem(&made.item(main, "Mute", MenuChoice::Mute, ""));

        let window = submenu(main, &bar, "Window");
        window.addItem(&system_item(main, "Minimise", sel!(performMiniaturize:), "m", NSEventModifierFlags::Command));
        window.addItem(&system_item(main, "Zoom", sel!(performZoom:), "", NSEventModifierFlags::Command));
        window.addItem(&system_item(main, "Enter Full Screen", sel!(toggleFullScreen:), "f", NSEventModifierFlags::Command | NSEventModifierFlags::Control));
        app.setWindowsMenu(Some(&window));

        let help = submenu(main, &bar, "Help");
        help.addItem(&made.item(main, "Keyboard Shortcuts", MenuChoice::Shortcuts, ""));
        app.setHelpMenu(Some(&help));
        Some(made)
    }

    pub fn show(&self, state: MenuState) {
        self.0.ivars().state.set(state);
    }

    pub fn chosen(&self) -> Option<MenuChoice> {
        self.0.ivars().chosen.borrow_mut().pop_front()
    }

    fn item(&self, main: MainThreadMarker, title: &str, choice: MenuChoice, key: &str) -> Retained<NSMenuItem> {
        let item = system_item(main, title, sel!(choose:), key, NSEventModifierFlags::Command);
        let mut choices = self.0.ivars().choices.borrow_mut();
        item.setTag(choices.len() as isize);
        choices.push(choice);
        unsafe { item.setTarget(Some(&self.0)) };
        item
    }
}

fn system_item(main: MainThreadMarker, title: &str, does: Sel, key: &str, held: NSEventModifierFlags) -> Retained<NSMenuItem> {
    let item = unsafe { NSMenuItem::initWithTitle_action_keyEquivalent(NSMenuItem::alloc(main), &NSString::from_str(title), Some(does), &NSString::from_str(key)) };
    item.setKeyEquivalentModifierMask(held);
    item
}

fn submenu(main: MainThreadMarker, parent: &NSMenu, title: &str) -> Retained<NSMenu> {
    let title = NSString::from_str(title);
    let menu = NSMenu::initWithTitle(NSMenu::alloc(main), &title);
    let head = NSMenuItem::new(main);
    head.setTitle(&title);
    head.setSubmenu(Some(&menu));
    parent.addItem(&head);
    menu
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop::MediaButtons;

    #[test]
    fn a_dialog_and_a_missing_clip_turn_items_off() {
        let media = Media::default();
        let page = MenuState { no_dialog: true, ..Default::default() };
        let on = |choice, state| look(choice, state, &media).enabled;
        assert!(on(MenuChoice::Open, page) && !on(MenuChoice::Trash, page) && !on(MenuChoice::Loop, page));
        let clip = MenuState { file: true, loaded: true, speed: 1.0, ..page };
        assert!(on(MenuChoice::Trash, clip) && look(MenuChoice::Speed(1.0), clip, &media).ticked && !look(MenuChoice::Speed(2.0), clip, &media).ticked);
        assert!(![MenuChoice::Restore, MenuChoice::Gif, MenuChoice::Undo].into_iter().any(|choice| on(choice, clip)));
        let binned = MenuState { binned: true, undo: true, ..page };
        assert!(on(MenuChoice::Restore, binned) && on(MenuChoice::Undo, binned) && !on(MenuChoice::Trash, binned));
        assert!(!on(MenuChoice::Trash, MenuState { no_dialog: false, ..clip }), "a dialog is about something else");
    }

    #[test]
    fn play_is_called_what_it_will_do() {
        let media = Media::default();
        let play = MenuChoice::Media(MediaButton::PlayPause);
        assert_eq!(look(play, MenuState::default(), &media).title, Some("Play"));
        media.allow(MediaButtons { play: true, playing: true, ..Default::default() });
        let now = look(play, MenuState::default(), &media);
        assert_eq!((now.enabled, now.title), (true, Some("Pause")));
    }
}
