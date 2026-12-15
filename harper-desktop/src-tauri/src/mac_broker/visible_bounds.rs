//! Text-range bounds can include scrolled-out glyphs. In Chromium, the element frame is
//! clipped to its scroll containers, while AXBoundsForRange is explicitly unclipped:
//! https://github.com/chromium/chromium/blob/main/ui/accessibility/platform/browser_accessibility_cocoa.mm
//! Read the frame once per field read, not once per lint or by walking the page tree.

use accessibility::{attribute::AXAttribute, ui_element::AXUIElement};
use accessibility_sys::{
    AXValueGetType, AXValueGetTypeID, AXValueGetValue, AXValueRef, kAXPositionAttribute,
    kAXSizeAttribute, kAXValueTypeCGPoint, kAXValueTypeCGSize,
};
use core_foundation::{
    base::{CFType, TCFType},
    string::CFString,
};
use core_graphics::geometry::{CGPoint, CGSize};
use std::{ffi::c_void, mem::MaybeUninit};

use crate::rect::Rect;

/// A zero-size frame means the field is outside the visible viewport. Missing or invalid
/// attributes are unknown bounds, so existing integrations can still display their lints.
pub fn element_clip_rect(element: &AXUIElement) -> Option<Rect> {
    let position = element
        .attribute(&AXAttribute::new(&CFString::from_static_string(
            kAXPositionAttribute,
        )))
        .ok()?;
    let size = element
        .attribute(&AXAttribute::new(&CFString::from_static_string(
            kAXSizeAttribute,
        )))
        .ok()?;
    rect_from_values(&position, &size)
}

fn rect_from_values(position: &CFType, size: &CFType) -> Option<Rect> {
    if position.type_of() != unsafe { AXValueGetTypeID() }
        || size.type_of() != unsafe { AXValueGetTypeID() }
    {
        return None;
    }
    let position = position.as_CFTypeRef() as AXValueRef;
    let size = size.as_CFTypeRef() as AXValueRef;
    if unsafe { AXValueGetType(position) } != kAXValueTypeCGPoint
        || unsafe { AXValueGetType(size) } != kAXValueTypeCGSize
    {
        return None;
    }
    let mut point = MaybeUninit::<CGPoint>::uninit();
    let mut extent = MaybeUninit::<CGSize>::uninit();
    if !unsafe {
        AXValueGetValue(
            position,
            kAXValueTypeCGPoint,
            point.as_mut_ptr() as *mut c_void,
        )
    } || !unsafe {
        AXValueGetValue(size, kAXValueTypeCGSize, extent.as_mut_ptr() as *mut c_void)
    } {
        return None;
    }
    let point = unsafe { point.assume_init() };
    let extent = unsafe { extent.assume_init() };
    let rect = Rect::new(point.x, point.y, extent.width, extent.height);
    (rect.x.is_finite()
        && rect.y.is_finite()
        && rect.width.is_finite()
        && rect.height.is_finite()
        && rect.width >= 0.0
        && rect.height >= 0.0)
        .then_some(rect)
}

#[cfg(test)]
mod tests {
    use super::*;
    use accessibility_sys::AXValueCreate;

    fn values(rect: Rect) -> (CFType, CFType) {
        let point = CGPoint::new(rect.x, rect.y);
        let size = CGSize::new(rect.width, rect.height);
        unsafe {
            (
                CFType::wrap_under_create_rule(AXValueCreate(
                    kAXValueTypeCGPoint,
                    &point as *const _ as *const c_void,
                ) as _),
                CFType::wrap_under_create_rule(AXValueCreate(
                    kAXValueTypeCGSize,
                    &size as *const _ as *const c_void,
                ) as _),
            )
        }
    }

    #[test]
    fn reads_screen_coordinates_including_negative_monitor_origins() {
        for rect in [
            Rect::new(30.0, 170.0, 900.0, 600.0),
            Rect::new(-1440.0, -900.0, 1440.0, 900.0),
        ] {
            let (point, size) = values(rect);
            assert_eq!(rect_from_values(&point, &size), Some(rect));
        }
    }

    #[test]
    fn empty_frame_is_hidden_instead_of_unknown() {
        let rect = Rect::new(30.0, 170.0, 0.0, 0.0);
        let (point, size) = values(rect);
        assert_eq!(rect_from_values(&point, &size), Some(rect));
    }

    #[test]
    fn malformed_frame_values_are_not_used_as_clipping_bounds() {
        let (point, size) = values(Rect::new(0.0, 0.0, 100.0, 50.0));
        assert!(rect_from_values(&size, &point).is_none());
        assert!(rect_from_values(&CFString::new("not a point").as_CFType(), &size).is_none());
        for rect in [
            Rect::new(0.0, 0.0, -1.0, 5.0),
            Rect::new(f64::NAN, 0.0, 10.0, 5.0),
            Rect::new(0.0, 0.0, f64::INFINITY, 5.0),
        ] {
            let (point, size) = values(rect);
            assert!(rect_from_values(&point, &size).is_none());
        }
    }
}
