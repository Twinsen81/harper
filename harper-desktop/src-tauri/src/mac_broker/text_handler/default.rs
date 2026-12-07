use super::super::accessibility_text::cf_type_to_string;
use super::edit::{EditPlan, WritePath, choose_write_path, confirm_selection, plan_edit};
use super::selection::{
    activate_target, prefix_offset, range_has_only_text, replace_selected_text, select_range,
    selected_text, set_selection, text_input, type_text,
};
use super::{TextHandler, TextResult, TextTarget};
use accessibility::{attribute::AXUIElementAttributes, ui_element::AXUIElement};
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
        if plan.changes_nothing() {
            eprintln!("Apply suggestion: the text already has the suggestion");
            return Ok(());
        }
        let element = &target.element;
        let selection = select_planned_range(target.pid, element, &current, &plan);
        let selection_note = match &selection {
            Ok((_, range)) => format!("at {}+{}", range.location, range.length),
            Err(error) => format!("not confirmed ({error})"),
        };
        let input = text_input(element);
        let path = choose_write_path(selection, input, &current);
        let path_name = match &path {
            WritePath::SelectedText(_) => "selected text",
            WritePath::Keyboard(_) => "keyboard",
            WritePath::WholeValue(_) => "whole value",
            WritePath::Refuse(_) => "refused",
        };
        eprintln!(
            "Apply suggestion in pid {}: selection {selection_note}, input {input:?}, path {path_name}",
            target.pid
        );
        match path {
            WritePath::SelectedText((_, range)) => {
                replace_selected_text(element, &plan.text)?;
                if let Err(error) = set_selection(element, plan.caret(range.location)) {
                    eprintln!("Unable to move the caret after the suggestion: {error}");
                }
                Ok(())
            }
            WritePath::Keyboard((app, _)) => type_text(target.pid, &app, element, &plan.text),
            WritePath::WholeValue(reason) => {
                eprintln!("Writing the whole editor value: {reason}");
                write_value(target, snapshot, span, suggestion)
            }
            WritePath::Refuse(reason) => {
                Err(format!("cannot locate the suggestion in multi-line text: {reason}").into())
            }
        }
    }
    fn has_only_text(&self, target: &TextTarget, snapshot: &str, span: Span<char>) -> bool {
        range_has_only_text(&target.element, snapshot, span)
    }
}

/// Brings the editor back to the front, selects the planned range and confirms it
/// holds the expected text. Changes only the selection, never the text.
fn select_planned_range(
    pid: i32,
    element: &AXUIElement,
    current: &str,
    plan: &EditPlan,
) -> Result<(AXUIElement, CFRange), String> {
    let app = activate_target(pid).map_err(|error| error.to_string())?;
    let prefix = |n| current.chars().take(n).collect::<String>();
    let confirmed = prefix_offset(element, &prefix(plan.chars.start))
        .zip(prefix_offset(element, &prefix(plan.chars.end)));
    let location = match confirmed {
        Some((start, end)) if end - start == plan.range.length => Some(start),
        Some(_) => return Err("non-text content inside the range".to_owned()),
        // AXStringForRange is missing or disagrees: only the selected text can confirm.
        None => None,
    };
    let range = CFRange {
        location: location.unwrap_or(plan.range.location),
        length: plan.range.length,
    };
    select_range(element, range).map_err(|error| error.to_string())?;
    confirm_selection(
        location.is_some(),
        selected_text(element).as_deref(),
        &plan.original,
    )?;
    Ok((app, range))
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
