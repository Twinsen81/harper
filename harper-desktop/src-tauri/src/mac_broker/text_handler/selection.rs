use super::super::{
    accessibility_text::cf_type_to_string, ax_element_attribute,
    focused_window_pid::focused_window_pid,
};
use super::TextResult;
use super::edit::{TextInput, prefix_candidates, utf16_chunks};
use accessibility::{
    attribute::{AXAttribute, AXUIElementAttributes},
    ui_element::AXUIElement,
};
use accessibility_sys::{
    AXUIElementCopyParameterizedAttributeValue, AXValueCreate, AXValueGetValue, AXValueRef,
    kAXErrorSuccess, kAXFocusedUIElementAttribute, kAXSelectedTextAttribute,
    kAXSelectedTextRangeAttribute, kAXValueTypeCFRange,
};
use core_foundation::{
    base::{CFRange, CFType, TCFType},
    string::CFString,
};
use harper_core::Span;
use std::ptr;

/// Brings the editor's app back to the front when a click on Harper's popup made
/// the highlighter the focused process.
pub fn activate_target(pid: i32) -> TextResult<AXUIElement> {
    let app = AXUIElement::application(pid);
    let front = focused_window_pid()?;
    if front == std::process::id() as i32 {
        app.set_frontmost(true)?;
        // Chromium restores AXFocusedUIElement asynchronously after activation.
        for _ in 0..15 {
            let front = focused_window_pid()?;
            if front != std::process::id() as i32 && front != pid {
                break;
            }
            if front == pid && ax_element_attribute(&app, kAXFocusedUIElementAttribute).is_ok() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
    Ok(app)
}

/// Returns the UTF-16 offset in the editor's text ranges that matches the end of
/// `prefix`. Confirms the entire prefix against AXStringForRange before it uses
/// a coordinate system; does not guess when no form of the prefix matches.
pub fn prefix_offset(element: &AXUIElement, prefix: &str) -> Option<isize> {
    for candidate in prefix_candidates(prefix) {
        let length = candidate.encode_utf16().count() as isize;
        if length == 0 {
            return Some(0);
        }
        let range = CFRange {
            location: 0,
            length,
        };
        let parameter = range_value(range)?;
        let mut result = ptr::null();
        let status = unsafe {
            AXUIElementCopyParameterizedAttributeValue(
                element.as_concrete_TypeRef(),
                CFString::new(accessibility_sys::kAXStringForRangeParameterizedAttribute)
                    .as_concrete_TypeRef(),
                parameter.as_CFTypeRef(),
                &mut result,
            )
        };
        if status == kAXErrorSuccess && !result.is_null() {
            let text = unsafe { CFType::wrap_under_create_rule(result) };
            if cf_type_to_string(&text).as_deref() == Some(&candidate) {
                return Some(length);
            }
        }
    }
    None
}

/// Wraps a range in the AXValue that AX range attributes take.
fn range_value(range: CFRange) -> Option<CFType> {
    let raw = unsafe { AXValueCreate(kAXValueTypeCFRange, (&range as *const CFRange).cast()) };
    (!raw.is_null()).then(|| unsafe { CFType::wrap_under_create_rule(raw.cast()) })
}

fn selected_range_attribute() -> AXAttribute<CFType> {
    AXAttribute::new(&CFString::new(kAXSelectedTextRangeAttribute))
}

fn selected_text_attribute() -> AXAttribute<CFType> {
    AXAttribute::new(&CFString::new(kAXSelectedTextAttribute))
}

/// PROTOTYPE: whether the editor's text ranges count the characters of `span` in `text` like
/// the text does. A different count means non-text content (an inline image or a mention) in
/// the range. Returns `true` when AXStringForRange cannot confirm the ends of the range.
pub fn range_has_only_text(element: &AXUIElement, text: &str, span: Span<char>) -> bool {
    let prefix = |n| text.chars().take(n).collect::<String>();
    let units = text
        .chars()
        .skip(span.start)
        .take(span.len())
        .map(char::len_utf16)
        .sum::<usize>() as isize;

    match (
        prefix_offset(element, &prefix(span.start)),
        prefix_offset(element, &prefix(span.end)),
    ) {
        (Some(start), Some(end)) => end - start == units,
        _ => true,
    }
}

/// Sets the editor's selection without waiting for it to take effect.
pub fn set_selection(element: &AXUIElement, range: CFRange) -> TextResult<()> {
    let value = range_value(range).ok_or("invalid selection")?;
    element.set_attribute(&selected_range_attribute(), value)?;
    Ok(())
}

/// Sets the editor's selection and waits until the editor reports it. Chromium
/// applies selection changes asynchronously.
pub fn select_range(element: &AXUIElement, range: CFRange) -> TextResult<()> {
    set_selection(element, range)?;
    let selection = selected_range_attribute();
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(200);
    loop {
        let selected = element.attribute(&selection)?;
        let mut actual = CFRange {
            location: 0,
            length: 0,
        };
        if !unsafe {
            AXValueGetValue(
                selected.as_CFTypeRef() as AXValueRef,
                kAXValueTypeCFRange,
                (&mut actual as *mut CFRange).cast(),
            )
        } {
            return Err("invalid selection readback".into());
        }
        if actual == range {
            return Ok(());
        }
        if std::time::Instant::now() >= deadline {
            return Err(format!("selection {actual:?} did not settle to {range:?}").into());
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

/// Reads the selected text, if the editor exposes it.
pub fn selected_text(element: &AXUIElement) -> Option<String> {
    cf_type_to_string(&element.attribute(&selected_text_attribute()).ok()?)
}

/// Replaces the selected text the way typing does, so the editor keeps the rest of
/// its content and its own model of it.
pub fn replace_selected_text(element: &AXUIElement, text: &str) -> TextResult<()> {
    element.set_attribute(&selected_text_attribute(), CFString::new(text).as_CFType())?;
    Ok(())
}

/// Types `text` into the selection of the focused editor as native keyboard input,
/// or deletes the selection when `text` is empty. Refuses when `element` of `pid`
/// is no longer the focused editor: the input would go somewhere else.
pub fn type_text(pid: i32, app: &AXUIElement, element: &AXUIElement, text: &str) -> TextResult<()> {
    use core_graphics::{
        event::CGEvent,
        event_source::{CGEventSource, CGEventSourceStateID},
    };
    if focused_window_pid()? != pid
        || ax_element_attribute(app, kAXFocusedUIElementAttribute)? != *element
    {
        return Err("editor focus changed".into());
    }
    let source =
        CGEventSource::new(CGEventSourceStateID::Private).map_err(|_| "keyboard unavailable")?;
    // An empty text is one Delete key press (key code 51) without a string.
    let chunks = utf16_chunks(text, MAX_TYPED_UNITS);
    let (key, strings) = if chunks.is_empty() {
        (51, vec![None])
    } else {
        (0, chunks.into_iter().map(Some).collect())
    };
    let event = |down| {
        CGEvent::new_keyboard_event(source.clone(), key, down)
            .map_err(|_| "keyboard event unavailable")
    };
    // Create every event before the first is posted, so an error types nothing.
    let mut presses = Vec::new();
    for string in strings {
        let down = event(true)?;
        let up = event(false)?;
        if let Some(string) = string {
            down.set_string(&string);
            up.set_string(&string);
        }
        presses.push((down, up));
    }
    for (down, up) in presses {
        down.post_to_pid(pid);
        up.post_to_pid(pid);
    }
    Ok(())
}

/// Longest string, in UTF-16 units, put into one keyboard event.
const MAX_TYPED_UNITS: usize = 20;

/// Tells how the editor can take replacement text. A settable
/// AXSelectedTextMarkerRange marks a Chromium or WebKit web view, which inserts
/// the Unicode string of a keyboard event.
pub fn text_input(element: &AXUIElement) -> TextInput {
    let settable = |name: &str| {
        element
            .is_settable(&AXAttribute::<CFType>::new(&CFString::new(name)))
            .unwrap_or(false)
    };
    TextInput::from_settable(
        settable(kAXSelectedTextAttribute),
        settable("AXSelectedTextMarkerRange"),
    )
}
