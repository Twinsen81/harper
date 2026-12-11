mod default;
mod discord;
mod edit;
mod fix_all;
mod router;
mod selection;

use accessibility::ui_element::AXUIElement;
use default::DefaultTextHandler;
use discord::DiscordTextHandler;
pub use fix_all::write_edits;
use harper_core::{Span, linting::Suggestion};
pub use router::RoutingTextHandler;
use std::sync::Arc;

type TextResult<T> = Result<T, Box<dyn std::error::Error>>;

/// Editor captured at lint time; popup callbacks keep this target even if focus moves.
#[derive(Clone)]
pub struct TextTarget {
    pub pid: i32,
    pub bundle_id: Arc<str>,
    pub element: AXUIElement,
}

/// App-specific text access, independent of lint geometry and popup focus.
pub trait TextHandler: Send + Sync {
    /// Read the editor snapshot to lint.
    fn read_text(&self, target: &TextTarget) -> TextResult<String>;
    /// Apply a suggestion at character offsets in the original snapshot (not UTF-16 offsets).
    fn write_text(
        &self,
        target: &TextTarget,
        snapshot: &str,
        span: Span<char>,
        suggestion: &Suggestion,
    ) -> TextResult<()>;
    /// Records a batch edit's readback in the optional local suggestion log.
    fn record_confirmation(
        &self,
        _target: &TextTarget,
        _expected: &str,
        _observed: &str,
        _elapsed: std::time::Duration,
        _matched: bool,
    ) {
    }
    /// PROTOTYPE: whether the editor's text ranges hold the characters of `span` in `snapshot`
    /// and nothing else (no inline image or mention). "Fix all" refuses to replace an object.
    /// Returns `true` when the editor cannot tell.
    fn has_only_text(&self, _target: &TextTarget, _snapshot: &str, _span: Span<char>) -> bool {
        true
    }
}
