//! Reads the mouse and keyboard state that macOS keeps for the login session.
//!
//! The highlighter only reads this state. It does not receive or consume the events, so clicks and
//! key presses still go to the app under the click-through overlay.

use std::time::Duration;

use core_graphics::event::{CGEventType, CGKeyCode, CGMouseButton, KeyCode};
use core_graphics::event_source::CGEventSourceStateID;
use objc2_app_kit::NSEvent;

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGEventSourceCounterForEventType(
        state_id: CGEventSourceStateID,
        event_type: CGEventType,
    ) -> u32;
    fn CGEventSourceKeyState(state_id: CGEventSourceStateID, key: CGKeyCode) -> bool;
    fn CGEventSourceButtonState(state_id: CGEventSourceStateID, button: CGMouseButton) -> bool;
}

/// Mouse button presses of any button: left, right, and the other buttons.
const MOUSE_DOWN_EVENTS: [CGEventType; 3] = [
    CGEventType::LeftMouseDown,
    CGEventType::RightMouseDown,
    CGEventType::OtherMouseDown,
];

/// Gets the number of mouse button presses in the session since the system started.
///
/// The sum wraps on overflow, so callers must compare two counts for inequality only.
pub fn mouse_down_count() -> u32 {
    MOUSE_DOWN_EVENTS
        .into_iter()
        .map(|event_type| {
            // SAFETY: The function only reads a counter and accepts every state and event type.
            unsafe {
                CGEventSourceCounterForEventType(
                    CGEventSourceStateID::CombinedSessionState,
                    event_type,
                )
            }
        })
        .fold(0, u32::wrapping_add)
}

/// Gets the number of left mouse button presses in the session since the system started. The
/// count can wrap, so callers must compare two counts for inequality only.
pub fn left_mouse_down_count() -> u32 {
    // SAFETY: The function only reads a counter and accepts every state and event type.
    unsafe {
        CGEventSourceCounterForEventType(
            CGEventSourceStateID::CombinedSessionState,
            CGEventType::LeftMouseDown,
        )
    }
}

/// Whether the left mouse button is down now.
pub fn is_left_mouse_button_down() -> bool {
    // SAFETY: The function only reads the button state and accepts every state and button.
    unsafe {
        CGEventSourceButtonState(
            CGEventSourceStateID::CombinedSessionState,
            CGMouseButton::Left,
        )
    }
}

/// Gets the longest time between two presses of a double-click, from the user's settings.
pub fn double_click_interval() -> Duration {
    Duration::try_from_secs_f64(NSEvent::doubleClickInterval())
        .unwrap_or(Duration::from_millis(500))
}

/// Whether the Escape key is down now.
pub fn is_escape_key_down() -> bool {
    // SAFETY: The function only reads the key state and accepts every state and key code.
    unsafe { CGEventSourceKeyState(CGEventSourceStateID::CombinedSessionState, KeyCode::ESCAPE) }
}
