use std::cell::{Cell, OnceCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use eframe::egui::{pos2, Context, Event, Modifiers, PointerButton, Pos2, RawInput, Vec2};
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{define_class, msg_send, AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSDragOperation, NSDraggingContext, NSDraggingItem, NSDraggingSession, NSDraggingSource, NSEvent, NSEventModifierFlags, NSEventType, NSView, NSWorkspace,
};
use objc2_foundation::{NSArray, NSObject, NSObjectProtocol, NSPoint, NSProcessInfo, NSRect, NSSize, NSString, NSURL};

const LEFT_BUTTON: usize = 1;
const ICON: f64 = 64.0;
const LAST_EVENTS_ARRIVE_WITHIN: Duration = Duration::from_millis(200);

#[derive(Clone, Debug, PartialEq)]
pub struct Files {
    pub paths: Vec<PathBuf>,
}

#[derive(Default)]
struct Journey {
    running: Cell<bool>,
    ended: Cell<Option<Instant>>,
    at: Cell<Option<Pos2>>,
    over_our_window: Cell<bool>,
    landed: Cell<Option<Pos2>>,
    button_still_looks_pressed: Cell<bool>,
}

impl Journey {
    fn is_on(&self) -> bool {
        self.running.get() || self.ended.get().is_some_and(|ended| ended.elapsed() < LAST_EVENTS_ARRIVE_WITHIN)
    }

    fn keep_own_files_from_looking_foreign(&self, raw: &mut RawInput) {
        if self.button_still_looks_pressed.take() {
            let release = Event::PointerButton { pos: Pos2::ZERO, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE };
            let too_far_for_a_click = Event::PointerMoved(Pos2::ZERO - Vec2::splat(1000.0));
            // it is over other windows from here on, or it would seem to rest in the corner, on the title
            raw.events.splice(0..0, [too_far_for_a_click, release, Event::PointerGone]);
        }
        if !self.is_on() {
            return;
        }
        self.over_our_window.set(!raw.hovered_files.is_empty());
        if !raw.dropped_files.is_empty() {
            self.landed.set(self.at.get());
        }
        raw.hovered_files.clear();
        raw.dropped_files.clear();
    }
}

struct SourceState {
    view: Retained<NSView>,
    journey: Rc<Journey>,
    ctx: Context,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "MVPDragSource"]
    #[ivars = SourceState]
    struct Source;

    unsafe impl NSObjectProtocol for Source {}

    unsafe impl NSDraggingSource for Source {
        #[unsafe(method(draggingSession:sourceOperationMaskForDraggingContext:))]
        fn allowed(&self, _session: &NSDraggingSession, _context: NSDraggingContext) -> NSDragOperation {
            NSDragOperation::Copy
        }

        #[unsafe(method(draggingSession:movedToPoint:))]
        fn moved(&self, _session: &NSDraggingSession, on_screen: NSPoint) {
            let SourceState { view, journey, ctx } = self.ivars();
            journey.at.set(point_in(view, on_screen));
            ctx.request_repaint();
        }

        #[unsafe(method(draggingSession:endedAtPoint:operation:))]
        fn ended(&self, _session: &NSDraggingSession, _on_screen: NSPoint, _operation: NSDragOperation) {
            let SourceState { journey, ctx, .. } = self.ivars();
            journey.running.set(false);
            journey.ended.set(Some(Instant::now()));
            ctx.request_repaint_after(LAST_EVENTS_ARRIVE_WITHIN + Duration::from_millis(1));
        }
    }
);

impl Source {
    fn new(main: MainThreadMarker, state: SourceState) -> Retained<Source> {
        let source = Source::alloc(main).set_ivars(state);
        unsafe { msg_send![super(source), init] }
    }
}

fn point_in(view: &NSView, on_screen: NSPoint) -> Option<Pos2> {
    let at = view.convertPoint_fromView(view.window()?.convertPointFromScreen(on_screen), None);
    Some(pos2(at.x as f32, at.y as f32))
}

#[derive(Default)]
pub(crate) struct Drags {
    journey: Rc<Journey>,
    source: OnceCell<Retained<Source>>,
}

impl Drags {
    pub(crate) fn back(&self) -> Option<Pos2> {
        self.journey.at.get().filter(|_| self.journey.over_our_window.get())
    }

    pub(crate) fn landed(&self) -> Option<Pos2> {
        self.journey.landed.take()
    }

    pub(crate) fn welcome(&self, _on: bool) {}

    pub(crate) fn dragging(&self) -> bool {
        self.journey.is_on()
    }

    pub(crate) fn complete(&self, raw: &mut RawInput) {
        self.journey.keep_own_files_from_looking_foreign(raw);
    }

    pub(crate) fn out(&self, view: Retained<NSView>, ctx: &Context, files: &[PathBuf]) {
        let button_is_down = NSEvent::pressedMouseButtons() & LEFT_BUTTON != 0;
        if files.is_empty() || self.journey.running.get() || !button_is_down {
            return;
        }
        let (Some(main), Some(window)) = (MainThreadMarker::new(), view.window()) else { return };
        let in_window = window.mouseLocationOutsideOfEventStream();
        let Some(press) = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
            NSEventType::LeftMouseDragged,
            in_window,
            NSEventModifierFlags::empty(),
            NSProcessInfo::processInfo().systemUptime(),
            window.windowNumber(),
            None,
            0,
            1,
            1.0,
        ) else {
            return;
        };
        let items: Vec<_> = files.iter().filter_map(|file| item(file, view.convertPoint_fromView(in_window, None))).collect();
        if items.is_empty() {
            return;
        }
        let journey = &self.journey;
        (journey.at.set(None), journey.landed.set(None), journey.over_our_window.set(false));
        (journey.running.set(true), journey.button_still_looks_pressed.set(true));
        let source = self.source.get_or_init(|| Source::new(main, SourceState { view: view.clone(), journey: Rc::clone(journey), ctx: ctx.clone() }));
        view.beginDraggingSessionWithItems_event_source(&NSArray::from_retained_slice(&items), &press, ProtocolObject::from_ref(&**source));
    }
}

fn item(file: &PathBuf, pointer: NSPoint) -> Option<Retained<NSDraggingItem>> {
    let file = std::path::absolute(file).ok()?;
    let url = NSURL::from_file_path(&file)?;
    let icon = NSWorkspace::sharedWorkspace().iconForFile(&NSString::from_str(file.to_str()?));
    let item = NSDraggingItem::initWithPasteboardWriter(NSDraggingItem::alloc(), ProtocolObject::from_ref(&*url));
    let under_pointer = NSRect::new(NSPoint::new(pointer.x - ICON / 2.0, pointer.y - ICON / 2.0), NSSize::new(ICON, ICON));
    unsafe { item.setDraggingFrame_contents(under_pointer, Some(&icon)) };
    Some(item)
}

pub(crate) fn held(ctx: &Context) -> Option<Files> {
    let paths: Vec<PathBuf> = ctx.input(|i| i.raw.hovered_files.iter().filter_map(|file| file.path.clone()).collect());
    (!paths.is_empty()).then_some(Files { paths })
}

pub(crate) fn dropped(ctx: &Context) -> Option<Files> {
    let paths: Vec<PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().map(|file| file.path().to_owned()).collect());
    (!paths.is_empty()).then_some(Files { paths })
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::HoveredFile;

    fn hovering() -> RawInput {
        RawInput { hovered_files: vec![HoveredFile { path: Some("clip.mp4".into()), ..Default::default() }], ..Default::default() }
    }

    #[test]
    fn own_files_are_not_taken_for_new_ones() {
        let drags = Drags::default();
        let mut foreign = hovering();
        drags.complete(&mut foreign);
        assert_eq!((foreign.hovered_files.len(), drags.back()), (1, None));

        drags.journey.running.set(true);
        drags.journey.at.set(Some(pos2(5.0, 6.0)));
        assert_eq!(drags.back(), None, "over another program");
        let mut own = hovering();
        drags.complete(&mut own);
        assert_eq!((own.hovered_files.len(), drags.back()), (0, Some(pos2(5.0, 6.0))));
        assert_eq!(drags.landed(), None);
    }

    #[test]
    fn the_press_ends_once_when_files_leave() {
        let drags = Drags::default();
        drags.journey.button_still_looks_pressed.set(true);
        let mut raw = RawInput::default();
        drags.complete(&mut raw);
        assert!(matches!(raw.events[..], [Event::PointerMoved(_), Event::PointerButton { pressed: false, .. }, Event::PointerGone]));
        let mut next = RawInput::default();
        drags.complete(&mut next);
        assert!(next.events.is_empty());
    }
}
