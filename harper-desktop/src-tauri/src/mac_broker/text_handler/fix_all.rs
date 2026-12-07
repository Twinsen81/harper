//! PROTOTYPE: writes the edits of "Fix all" through the normal suggestion write path.

use std::time::{Duration, Instant};

use harper_core::linting::Suggestion;

use super::{TextHandler, TextResult, TextTarget};
use crate::fix_all::{LineEdit, TextEdit, apply_edit};

/// The longest wait for the editor to show the result of the previous edit. Chromium applies
/// typed input asynchronously.
const APPLY_TIMEOUT: Duration = Duration::from_millis(500);
const APPLY_POLL_INTERVAL: Duration = Duration::from_millis(10);

/// Writes `edits` (sorted by position, relative to `snapshot`) from the last to the first,
/// each with one [`TextHandler::write_text`] call. The earlier edits keep their offsets.
///
/// Each write gets the text that the previous writes give as its snapshot, so the stale check of
/// the write path also works for the later writes. Before each write after the first, waits
/// until the editor shows that text. Stops at the first error. When the text of the editor is not
/// `snapshot`, the first write fails and nothing is written.
///
/// A combined edit retypes the text between its fixes on the keyboard path. When that text holds
/// non-text content (an inline image, a mention), the fixes of that line are written one by one.
pub fn write_edits(
    handler: &dyn TextHandler,
    target: &TextTarget,
    snapshot: &str,
    edits: &[LineEdit],
) -> TextResult<()> {
    // All checks run before the first write: the text before each range does not change.
    let steps: Vec<&TextEdit> = edits
        .iter()
        .rev()
        .flat_map(|edit| {
            if edit.parts.len() > 1 && !handler.has_only_text(target, snapshot, edit.combined.span)
            {
                eprintln!("Fix all: non-text content in a line, writing its fixes one by one");
                edit.parts.iter().rev().collect()
            } else {
                vec![&edit.combined]
            }
        })
        .collect();

    steps
        .into_iter()
        .enumerate()
        .try_fold(snapshot.to_owned(), |expected, (index, step)| {
            if index > 0 {
                wait_for_text(handler, target, &expected)?;
            }
            handler.write_text(
                target,
                &expected,
                step.span,
                &Suggestion::ReplaceWith(step.text.chars().collect()),
            )?;
            Ok(apply_edit(&expected, step))
        })
        .map(|_| ())
}

/// Waits until the editor's text is `expected`, at most [`APPLY_TIMEOUT`].
fn wait_for_text(handler: &dyn TextHandler, target: &TextTarget, expected: &str) -> TextResult<()> {
    let deadline = Instant::now() + APPLY_TIMEOUT;

    loop {
        if handler.read_text(target)? == expected {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err("the editor did not show the previous edit in time".into());
        }
        std::thread::sleep(APPLY_POLL_INTERVAL);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use accessibility::ui_element::AXUIElement;
    use harper_core::Span;

    use super::*;
    use crate::fix_all::line_edits;

    /// An editor in memory. A write shows in the text only after `lag` reads, like typed input
    /// in Chromium. `None` never shows it.
    struct FakeEditor {
        state: Mutex<FakeState>,
        lag: Option<usize>,
        only_text: bool,
    }

    struct FakeState {
        text: String,
        /// The text after the last write, and the number of reads until it shows.
        pending: Option<(String, usize)>,
        writes: Vec<(String, Span<char>, String)>,
    }

    impl FakeEditor {
        fn new(text: &str, lag: Option<usize>, only_text: bool) -> Self {
            Self {
                state: Mutex::new(FakeState {
                    text: text.to_owned(),
                    pending: None,
                    writes: Vec::new(),
                }),
                lag,
                only_text,
            }
        }

        fn text(&self) -> String {
            let state = self.state.lock().unwrap();
            state
                .pending
                .as_ref()
                .map_or(state.text.clone(), |(text, _)| text.clone())
        }

        fn writes(&self) -> Vec<(String, Span<char>, String)> {
            self.state.lock().unwrap().writes.clone()
        }
    }

    impl TextHandler for FakeEditor {
        fn read_text(&self, _target: &TextTarget) -> TextResult<String> {
            let mut state = self.state.lock().unwrap();
            if let Some((text, reads)) = state.pending.take() {
                if reads == 0 {
                    state.text = text;
                } else {
                    state.pending = Some((text, reads - 1));
                }
            }
            Ok(state.text.clone())
        }

        fn write_text(
            &self,
            target: &TextTarget,
            snapshot: &str,
            span: Span<char>,
            suggestion: &Suggestion,
        ) -> TextResult<()> {
            if self.read_text(target)? != snapshot {
                return Err("stale suggestion".into());
            }
            let Suggestion::ReplaceWith(text) = suggestion else {
                return Err("unexpected suggestion".into());
            };
            let text: String = text.iter().collect();
            let updated = apply_edit(
                snapshot,
                &TextEdit {
                    span,
                    text: text.clone(),
                },
            );

            let mut state = self.state.lock().unwrap();
            state.writes.push((snapshot.to_owned(), span, text));
            match self.lag {
                Some(0) => state.text = updated,
                Some(lag) => state.pending = Some((updated, lag)),
                None => state.pending = Some((updated, usize::MAX)),
            }
            Ok(())
        }

        fn has_only_text(&self, _target: &TextTarget, _snapshot: &str, _span: Span<char>) -> bool {
            self.only_text
        }
    }

    fn target() -> TextTarget {
        TextTarget {
            pid: std::process::id() as i32,
            bundle_id: Arc::from("com.example.editor"),
            element: AXUIElement::application(std::process::id() as i32),
        }
    }

    fn fix(text: &str, word: &str, replacement: &str) -> TextEdit {
        let byte = text.find(word).unwrap();
        let start = text[..byte].chars().count();
        TextEdit {
            span: Span::new(start, start + word.chars().count()),
            text: replacement.to_owned(),
        }
    }

    const TEXT: &str = "We goed to the stor.\nThey buyed aples.";

    fn edits() -> Vec<LineEdit> {
        line_edits(
            TEXT,
            &[
                fix(TEXT, "goed", "went"),
                fix(TEXT, "stor", "store"),
                fix(TEXT, "buyed", "bought"),
                fix(TEXT, "aples", "apples"),
            ],
        )
    }

    const FIXED: &str = "We went to the store.\nThey bought apples.";

    #[test]
    fn writes_one_edit_per_line_from_the_last_line() {
        let editor = FakeEditor::new(TEXT, Some(0), true);

        write_edits(&editor, &target(), TEXT, &edits()).unwrap();

        assert_eq!(editor.text(), FIXED);
        let writes = editor.writes();
        assert_eq!(writes.len(), 2);
        assert_eq!(writes[0].0, TEXT);
        assert_eq!(writes[0].2, "bought apples");
        assert_eq!(writes[1].0, "We goed to the stor.\nThey bought apples.");
        assert_eq!(writes[1].2, "went to the store");
    }

    #[test]
    fn waits_for_an_editor_that_applies_input_later() {
        let editor = FakeEditor::new(TEXT, Some(3), true);

        write_edits(&editor, &target(), TEXT, &edits()).unwrap();

        assert_eq!(editor.text(), FIXED);
        assert_eq!(editor.writes().len(), 2);
    }

    #[test]
    fn stops_when_the_editor_does_not_show_the_edit() {
        let editor = FakeEditor::new(TEXT, None, true);

        assert!(write_edits(&editor, &target(), TEXT, &edits()).is_err());
        assert_eq!(editor.writes().len(), 1);
    }

    #[test]
    fn changed_text_writes_nothing() {
        let editor = FakeEditor::new("We goed to the store.\nThey buyed aples.", Some(0), true);

        assert!(write_edits(&editor, &target(), TEXT, &edits()).is_err());
        assert!(editor.writes().is_empty());
    }

    #[test]
    fn line_with_non_text_content_is_written_fix_by_fix() {
        let editor = FakeEditor::new(TEXT, Some(0), false);

        write_edits(&editor, &target(), TEXT, &edits()).unwrap();

        assert_eq!(editor.text(), FIXED);
        let replacements: Vec<String> = editor
            .writes()
            .into_iter()
            .map(|(_, _, text)| text)
            .collect();
        assert_eq!(replacements, ["apples", "bought", "store", "went"]);
    }
}
