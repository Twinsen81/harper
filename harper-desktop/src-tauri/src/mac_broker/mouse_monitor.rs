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

/// Converts an AppKit screen position to the coordinates of the overlay and of
/// `OsBroker::cursor_position`.
///
/// AppKit measures from the bottom-left corner of the main display with y up. The overlay uses
/// Quartz coordinates, which measure from the top-left corner of the main display with y down.
/// Both use points and the same x axis, so only y changes, on every display.
fn overlay_position(x: f64, y: f64, main_display_height: f64) -> egui::Pos2 {
    egui::pos2(x as f32, (main_display_height - y) as f32)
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
    // coordinates.
    let location = event.locationInWindow();
    Some(MouseEvent {
        kind,
        position: overlay_position(
            location.x,
            location.y,
            CGDisplay::main().bounds().size.height,
        ),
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

    /// The height of a 1512 x 982 point main display.
    const MAIN_HEIGHT: f64 = 982.0;

    #[test]
    fn main_display_corners_flip_y() {
        assert_eq!(
            overlay_position(0.0, MAIN_HEIGHT, MAIN_HEIGHT),
            egui::pos2(0.0, 0.0)
        );
        assert_eq!(
            overlay_position(1512.0, 0.0, MAIN_HEIGHT),
            egui::pos2(1512.0, 982.0)
        );
        assert_eq!(
            overlay_position(100.0, 882.0, MAIN_HEIGHT),
            egui::pos2(100.0, 100.0)
        );
    }

    #[test]
    fn second_display_to_the_right_keeps_x_and_flips_y() {
        // A 1920 x 1080 display right of the main display, top edges aligned. In Quartz it is
        // x 1512..3432, y 0..1080. In AppKit it is y -98..982. A point 100 points below its top
        // edge:
        assert_eq!(
            overlay_position(2000.0, 882.0, MAIN_HEIGHT),
            egui::pos2(2000.0, 100.0)
        );
        // Its bottom edge is below the main display: negative y in AppKit.
        assert_eq!(
            overlay_position(2000.0, -98.0, MAIN_HEIGHT),
            egui::pos2(2000.0, 1080.0)
        );
    }

    #[test]
    fn second_display_to_the_left_has_negative_x() {
        // A 1920 x 1080 display left of the main display, bottom edges aligned. In Quartz it is
        // x -1920..0, y -98..982.
        assert_eq!(
            overlay_position(-1000.0, 0.0, MAIN_HEIGHT),
            egui::pos2(-1000.0, 982.0)
        );
        assert_eq!(
            overlay_position(-1000.0, 1080.0, MAIN_HEIGHT),
            egui::pos2(-1000.0, -98.0)
        );
    }

    #[test]
    fn second_display_above_has_negative_quartz_y() {
        // A 1920 x 1080 display above the main display. In AppKit it is y 982..2062, in Quartz
        // y -1080..0.
        assert_eq!(
            overlay_position(500.0, 2062.0, MAIN_HEIGHT),
            egui::pos2(500.0, -1080.0)
        );
        assert_eq!(
            overlay_position(500.0, 1082.0, MAIN_HEIGHT),
            egui::pos2(500.0, -100.0)
        );
    }

    #[test]
    fn second_display_below_has_negative_appkit_y() {
        // A 1920 x 1080 display below the main display. In AppKit it is y -1080..0, in Quartz
        // y 982..2062.
        assert_eq!(
            overlay_position(500.0, -100.0, MAIN_HEIGHT),
            egui::pos2(500.0, 1082.0)
        );
        assert_eq!(
            overlay_position(500.0, -1080.0, MAIN_HEIGHT),
            egui::pos2(500.0, 2062.0)
        );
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
