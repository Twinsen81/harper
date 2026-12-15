use harper_core::linting::Lint;
use serde::Serialize;
use std::collections::BTreeMap;

use crate::rect::ActionableLint;

pub type LintText = Box<dyn FnMut(&str) -> BTreeMap<String, Vec<Lint>>>;

/// PROTOTYPE: the text and the lints of one text field in one poll, for the suggestion log.
pub struct ObservedText<'a> {
    /// The id of the text field. The same field keeps its id while the broker remembers it.
    pub field: u64,
    /// The bundle id of the app.
    pub app: &'a str,
    pub text: &'a str,
    /// The lints that the overlay shows, after the typing hold.
    pub lints: &'a BTreeMap<String, Vec<Lint>>,
    pub rectangles: &'a [ActionableLint],
    pub metrics: TextReadMetrics,
}

/// Times of the existing operations, with no extra Accessibility calls for diagnostics.
#[derive(Debug, Clone, Copy, Default, Serialize)]
pub struct TextReadMetrics {
    pub read_us: u64,
    pub lint_us: u64,
    pub bounds_us: u64,
    pub direct_rectangles: usize,
    pub fallback_rectangles: usize,
    pub static_text_nodes: usize,
    pub clipped_rectangles: usize,
    pub visible_bounds: Option<crate::rect::Rect>,
}

/// PROTOTYPE: called for each linted text field in each poll.
pub struct TextObserver {
    /// Whether the observer wants the text fields now. While it is false, the broker does not
    /// identify the fields and forgets the fields that it knows.
    pub is_active: Box<dyn Fn() -> bool>,
    pub observe: Box<dyn FnMut(&ObservedText)>,
}

/// The kind of a mouse event that went to another app.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseEventKind {
    LeftDown,
    LeftDragged,
    LeftUp,
    /// A press of the right button or of another button.
    OtherDown,
}

/// A mouse event that went to another app. The highlighter only observes it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MouseEvent {
    pub kind: MouseEventKind,
    /// The position on the screen, in the coordinates of [`OsBroker::cursor_position`].
    pub position: egui::Pos2,
    /// 1 for a single click, 2 for the second press of a double-click, and so on. Only presses
    /// and releases have a click count.
    pub click_count: u32,
    /// Whether the Control key was down, which makes a left click a context-menu click on macOS.
    pub control_down: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum AccessibilityPermissionStatus {
    Granted,
    NotGranted,
    Unsupported,
}

/// Provides platform-specific state needed by the highlighter without coupling rendering to an OS.
///
/// The highlighter needs both accessibility-derived lint rectangles and global cursor position, but
/// those APIs are platform-specific. This trait keeps the event loop and renderer independent from
/// macOS accessibility and pointer APIs.
pub trait OsBroker {
    fn set_diagnostic_log(&mut self, _log: crate::suggestion_log::SuggestionLog) {}
    /// Identifies Harper for automatic-discovery exclusion, not for manual integration policy.
    ///
    /// Uses the configured bundle ID on macOS and the current executable path on Windows.
    /// Unsupported platforms return `false`. No broker instance is needed; `Self: Sized` keeps
    /// the trait usable as `dyn OsBroker`.
    fn is_harper_desktop(_app_id: &str) -> bool
    where
        Self: Sized,
    {
        false
    }

    /// Get the actionable lint boxes from the OS, provided a linting source.
    ///
    /// `None` means the accessibility read of the focused field failed and the last successful
    /// result should be retained. A broker returns `None` only while the retained result still
    /// belongs to the focused field. When the focus moves to another app or field and its text
    /// cannot be read, the broker returns an empty list, so the old highlights do not stay on top
    /// of the new target.
    fn get_boxes(
        &mut self,
        lint_text: &mut dyn FnMut(&str) -> BTreeMap<String, Vec<Lint>>,
    ) -> Option<Vec<ActionableLint>>;

    /// PROTOTYPE: sets the observer that [`Self::get_boxes`] calls for each linted text field.
    /// Brokers that cannot identify text fields ignore it.
    fn set_text_observer(&mut self, _observer: TextObserver) {}

    /// Grab the position of the user's cursor on the screen.
    fn cursor_position(&self) -> Option<egui::Pos2>;

    /// Gets a count of mouse button presses anywhere on the screen, also the presses that go to
    /// other apps. Only a change of the count has a meaning; the count can wrap.
    ///
    /// `None` means the platform cannot observe clicks outside the overlay.
    fn mouse_down_count(&self) -> Option<u32> {
        None
    }

    /// Whether the Escape key is down now, also when another app has the keyboard focus.
    fn is_escape_key_down(&self) -> bool {
        false
    }

    /// Gets the mouse events that went to other apps since the last call, oldest first. The
    /// broker only observes them, so the apps still get every click.
    ///
    /// `None` means the platform cannot observe these events. Then the overlay takes the clicks
    /// on underlines itself.
    fn take_mouse_events(&mut self) -> Option<Vec<MouseEvent>> {
        None
    }

    /// Whether the OS currently requires the overlay to be hidden.
    /// Implementations may cache platform checks between calls.
    fn should_hide_overlay(&mut self) -> bool;

    /// Check whether Harper has permission to access the OS' native accessibility API.
    fn accessibility_permission_status(&self) -> AccessibilityPermissionStatus;

    /// Request permission to access the OS' native accessibility API.
    fn request_accessibility_permission(&self) -> AccessibilityPermissionStatus;

    /// Given an application identifier, find that integration's human-readable name.
    fn integration_display_name(&self, bundle_id: &str) -> String {
        bundle_id.to_owned()
    }

    /// Returns the bundle identifiers for installed graphical applications.
    ///
    /// Implementations should return stable bundle ID strings, sorted and deduplicated where
    /// possible. Platforms that do not support bundle IDs should return an error.
    fn installed_application_bundle_ids(&self) -> Result<Vec<String>, String>;

    /// Returns the application icon for `bundle_id` encoded as PNG bytes.
    ///
    /// The broker returns raw bytes so callers can choose their own transport format, such as a
    /// Tauri command converting them into a data URL.
    fn application_icon_png(&self, _bundle_id: &str) -> Result<Vec<u8>, String>;

    /// Start an application given its bundle ID.
    fn launch_app_bundle(&self, _bundle_id: &str) -> Result<(), String>;

    /// Search for an application in the OS' global list of installed apps.
    fn search_apps(&self, _query: &str) -> Result<Vec<AppSearchResult>, String>;
}

#[derive(Debug, Clone, Serialize)]
pub struct AppSearchResult {
    pub name: String,
    pub bundle_id: String,
}

/// No-op platform broker for targets that do not have an OS implementation yet.
///
/// This lets the highlighter compile on non-macOS platforms while making it explicit that there is
/// currently no accessibility or cursor integration there.
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
#[derive(Default)]
pub struct NoopBroker;

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
impl OsBroker for NoopBroker {
    fn should_hide_overlay(&mut self) -> bool {
        false
    }

    fn get_boxes(
        &mut self,
        _lint_text: &mut dyn FnMut(&str) -> BTreeMap<String, Vec<Lint>>,
    ) -> Option<Vec<ActionableLint>> {
        Some(Vec::new())
    }

    fn cursor_position(&self) -> Option<egui::Pos2> {
        None
    }

    fn accessibility_permission_status(&self) -> AccessibilityPermissionStatus {
        AccessibilityPermissionStatus::Unsupported
    }

    fn request_accessibility_permission(&self) -> AccessibilityPermissionStatus {
        AccessibilityPermissionStatus::Unsupported
    }

    fn installed_application_bundle_ids(&self) -> Result<Vec<String>, String> {
        Ok(Vec::new())
    }

    fn application_icon_png(&self, _bundle_id: &str) -> Result<Vec<u8>, String> {
        Err("Cannot get application icons.".to_string())
    }

    fn launch_app_bundle(&self, _bundle_id: &str) -> Result<(), String> {
        Ok(())
    }

    fn search_apps(&self, _query: &str) -> Result<Vec<AppSearchResult>, String> {
        Ok(Vec::new())
    }
}
