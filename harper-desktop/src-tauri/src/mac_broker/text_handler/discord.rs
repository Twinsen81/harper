use super::super::accessibility_text::cf_type_to_string;
use super::edit::plan_edit;
use super::selection::{
    activate_target, prefix_offset, range_has_only_text, select_range, type_text,
};
use super::{DefaultTextHandler, TextHandler, TextResult, TextTarget};
use accessibility::{attribute::AXUIElementAttributes, ui_element::AXUIElement};
use core_foundation::base::CFRange;
use harper_core::{Span, linting::Suggestion};
/// Reads Discord's AX text but commits edits through native input to update its draft model.
pub struct DiscordTextHandler;
impl TextHandler for DiscordTextHandler {
    fn read_text(&self, target: &TextTarget) -> TextResult<String> {
        DefaultTextHandler.read_text(target)
    }
    fn write_text(
        &self,
        target: &TextTarget,
        snapshot: &str,
        span: Span<char>,
        suggestion: &Suggestion,
    ) -> TextResult<()> {
        apply_discord_edit(target.pid, &target.element, snapshot, span, suggestion)
    }
    fn has_only_text(&self, target: &TextTarget, snapshot: &str, span: Span<char>) -> bool {
        range_has_only_text(&target.element, snapshot, span)
    }
}

/// Returns focus from Harper's popup, verifies the original editor and its selection,
/// then delivers native keyboard input. Never fall back to writing AXValue: it changes
/// Discord's rendered text without committing the corresponding draft edit.
/// Discord may expose layout newlines around inline emoji in AXValue but omit them
/// from selectable text, so both ends of the edit are confirmed with `prefix_offset`.
fn apply_discord_edit(
    pid: i32,
    element: &AXUIElement,
    snapshot: &str,
    span: Span<char>,
    suggestion: &Suggestion,
) -> Result<(), Box<dyn std::error::Error>> {
    use super::super::{ax_element_attribute, focused_window_pid::focused_window_pid};
    use accessibility_sys::kAXFocusedUIElementAttribute;
    let app = activate_target(pid)?;
    if focused_window_pid()? != pid
        || ax_element_attribute(&app, kAXFocusedUIElementAttribute)? != *element
    {
        return Err("target is not focused".into());
    }
    let current = cf_type_to_string(&element.value()?).ok_or("not text")?;
    let plan = plan_edit(snapshot, &current, span, suggestion).ok_or("stale suggestion")?;
    let prefix = |n| current.chars().take(n).collect::<String>();
    let location =
        prefix_offset(element, &prefix(plan.chars.start)).ok_or("unmapped selection start")?;
    let end = prefix_offset(element, &prefix(plan.chars.end)).ok_or("unmapped selection end")?;
    if end - location != plan.range.length {
        return Err("non-text content inside edit".into());
    }
    let range = CFRange {
        location,
        length: plan.range.length,
    };
    let text = plan.text;
    if range.length == 0 && text.is_empty() {
        return Ok(());
    }
    select_range(element, range)?;
    type_text(pid, &app, element, &text)
}
