//! Observes the mouse events that go to other apps with a global `NSEvent` monitor.
//!
//! A global monitor only observes: macOS still delivers every event to the app under the cursor,
//! and the monitor cannot change or stop it. Mouse events need no permission. The monitor does not
//! get the events that go to Harper's own windows, such as clicks on the popup.

use std::cell::RefCell;
use std::ptr::NonNull;
use std::rc::Rc;

use block2::RcBlock;
use core_graphics::display::CGDisplay;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_app_kit::{NSEvent, NSEventMask, NSEventModifierFlags, NSEventType};

use crate::os_broker::{MouseEvent, MouseEventKind};

/// The most events that wait for the next poll. Drag events above it are dropped, so that a poll
/// that is late does not let the queue grow without limit. Presses and releases are always kept.
const MAX_QUEUED_EVENTS: usize = 512;

pub struct MouseMonitor {
    events: Rc<RefCell<Vec<MouseEvent>>>,
    monitor: Retained<AnyObject>,
}

impl MouseMonitor {
    /// Installs the monitor. Call it on the main thread, where AppKit then calls the handler.
    /// `None` means that macOS did not install it.
    pub fn new() -> Option<Self> {
        let events = Rc::new(RefCell::new(Vec::new()));
        let queue = Rc::clone(&events);
        let handler = RcBlock::new(move |event: NonNull<NSEvent>| {
            // SAFETY: AppKit gives the handler a valid event for the duration of the call.
            let event = unsafe { event.as_ref() };
            if let Some(event) = mouse_event(event) {
                push(&mut queue.borrow_mut(), event);
            }
        });
        let mask = NSEventMask::LeftMouseDown
            | NSEventMask::LeftMouseDragged
            | NSEventMask::LeftMouseUp
            | NSEventMask::RightMouseDown
            | NSEventMask::OtherMouseDown;
        let Some(monitor) = NSEvent::addGlobalMonitorForEventsMatchingMask_handler(mask, &handler)
        else {
            eprintln!(
                "Cannot observe mouse events: clicks on underlines go to the overlay instead of the app"
            );
            return None;
        };
        Some(Self { events, monitor })
    }

    /// Gets the events since the last call, oldest first.
    pub fn take_events(&self) -> Vec<MouseEvent> {
        std::mem::take(&mut self.events.borrow_mut())
    }
}

impl Drop for MouseMonitor {
    fn drop(&mut self) {
        // SAFETY: `monitor` is the object that `addGlobalMonitorForEventsMatchingMask` returned.
        unsafe { NSEvent::removeMonitor(&self.monitor) };
    }
}

fn push(queue: &mut Vec<MouseEvent>, event: MouseEvent) {
    if queue.len() < MAX_QUEUED_EVENTS || event.kind != MouseEventKind::LeftDragged {
        queue.push(event);
    }
}

fn mouse_event(event: &NSEvent) -> Option<MouseEvent> {
    let kind = match event.r#type() {
        NSEventType::LeftMouseDown => MouseEventKind::LeftDown,
        NSEventType::LeftMouseDragged => MouseEventKind::LeftDragged,
        NSEventType::LeftMouseUp => MouseEventKind::LeftUp,
        NSEventType::RightMouseDown | NSEventType::OtherMouseDown => MouseEventKind::OtherDown,
        _ => return None,
    };
    let click_count = match kind {
        MouseEventKind::LeftDragged => 0,
        _ => u32::try_from(event.clickCount()).unwrap_or(0),
    };
    // An event without a window, like an event of another app, has its location in screen
    // coordinates: points from the bottom-left corner of the main display, y up.
    let location = event.locationInWindow();
    let main_display_height = CGDisplay::main().bounds().size.height;
    Some(MouseEvent {
        kind,
        position: egui::pos2(location.x as f32, (main_display_height - location.y) as f32),
        click_count,
        control_down: event
            .modifierFlags()
            .contains(NSEventModifierFlags::Control),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(kind: MouseEventKind) -> MouseEvent {
        MouseEvent {
            kind,
            position: egui::pos2(1.0, 2.0),
            click_count: 1,
            control_down: false,
        }
    }

    #[test]
    fn full_queue_drops_only_drag_events() {
        let mut queue = vec![event(MouseEventKind::LeftDragged); MAX_QUEUED_EVENTS];
        push(&mut queue, event(MouseEventKind::LeftDragged));
        assert_eq!(queue.len(), MAX_QUEUED_EVENTS);
        push(&mut queue, event(MouseEventKind::LeftUp));
        push(&mut queue, event(MouseEventKind::LeftDown));
        push(&mut queue, event(MouseEventKind::OtherDown));
        assert_eq!(queue.len(), MAX_QUEUED_EVENTS + 3);
    }
}
