use super::super::accessibility_text::cf_type_to_string;
use super::edit::{EditPlan, confirm_selection, has_line_break, plan_edit};
use super::selection::{
    activate_target, can_replace_selected_text, prefix_offset, replace_selected_text, select_range,
    selected_text, set_selection,
};
use super::{TextHandler, TextResult, TextTarget};
use accessibility::attribute::AXUIElementAttributes;
use core_foundation::{
    base::{CFRange, TCFType},
    string::CFString,
};
use harper_core::{Span, linting::Suggestion};

/// Reads AXValue and replaces only the suggestion's range for editors without a
/// registered handler.
pub struct DefaultTextHandler;
impl TextHandler for DefaultTextHandler {
    fn read_text(&self, target: &TextTarget) -> TextResult<String> {
        cf_type_to_string(&target.element.value()?).ok_or_else(|| "editor value is not text".into())
    }
    fn write_text(
        &self,
        target: &TextTarget,
        snapshot: &str,
        span: Span<char>,
        suggestion: &Suggestion,
    ) -> TextResult<()> {
        let current = self.read_text(target)?;
        let plan = plan_edit(snapshot, &current, span, suggestion).ok_or("stale suggestion")?;
        match replace_range(target, &current, &plan) {
            Ok(()) => Ok(()),
            // Writing AXValue rebuilds the content of web rich-text editors, and they
            // drop line breaks. Only text without line breaks can take that path.
            Err(ReplaceError::Unverified(reason)) if !has_line_break(&current) => {
                eprintln!("Writing the whole editor value: {reason}");
                write_value(target, snapshot, span, suggestion)
            }
            Err(ReplaceError::Unverified(reason)) => {
                Err(format!("cannot locate the suggestion in multi-line text: {reason}").into())
            }
            Err(ReplaceError::Failed(error)) => Err(error),
        }
    }
}

/// Why a range replacement did not happen.
enum ReplaceError {
    /// The editor text is unchanged: the range could not be confirmed.
    Unverified(String),
    /// The text write itself failed. Another write could apply the edit twice.
    Failed(Box<dyn std::error::Error>),
}

/// Selects the suggestion's range, confirms it holds the expected text, and replaces
/// the selected text. The editor keeps the rest of its content, including line breaks.
fn replace_range(target: &TextTarget, current: &str, plan: &EditPlan) -> Result<(), ReplaceError> {
    let unverified = |reason: &dyn std::fmt::Display| ReplaceError::Unverified(reason.to_string());
    let element = &target.element;
    if !can_replace_selected_text(element) {
        return Err(unverified(&"AXSelectedText is not settable"));
    }
    activate_target(target.pid).map_err(|error| unverified(&error))?;

    let prefix = |n| current.chars().take(n).collect::<String>();
    let confirmed = prefix_offset(element, &prefix(plan.chars.start))
        .zip(prefix_offset(element, &prefix(plan.chars.end)));
    let location = match confirmed {
        Some((start, end)) if end - start == plan.range.length => Some(start),
        Some(_) => return Err(unverified(&"non-text content inside the range")),
        // AXStringForRange is missing or disagrees: only the selected text can confirm.
        None => None,
    };
    let range = CFRange {
        location: location.unwrap_or(plan.range.location),
        length: plan.range.length,
    };
    select_range(element, range).map_err(|error| unverified(&error))?;
    confirm_selection(
        location.is_some(),
        selected_text(element).as_deref(),
        &plan.original,
    )
    .map_err(|reason| unverified(&reason))?;

    replace_selected_text(element, &plan.text).map_err(ReplaceError::Failed)?;
    if let Err(error) = set_selection(element, plan.caret(range.location)) {
        eprintln!("Unable to move the caret after the suggestion: {error}");
    }
    Ok(())
}

/// Applies the suggestion to the snapshot and writes the whole AXValue.
fn write_value(
    target: &TextTarget,
    snapshot: &str,
    span: Span<char>,
    suggestion: &Suggestion,
) -> TextResult<()> {
    let mut chars = snapshot.chars().collect();
    suggestion.apply(span, &mut chars);
    let updated = chars.into_iter().collect::<String>();
    target
        .element
        .set_value(CFString::new(&updated).as_CFType())?;
    Ok(())
}
