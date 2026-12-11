//! PROTOTYPE: writes the edits of "Fix all" through the normal suggestion write path.

use std::time::{Duration, Instant};

use harper_core::linting::Suggestion;

use super::edit::same_text_with_smart_quotes;
use super::{TextHandler, TextResult, TextTarget};
use crate::fix_all::{LineEdit, TextEdit, apply_edit};

/// The longest wait for the editor to show the result of the previous edit. Chromium applies
/// typed input asynchronously.
const APPLY_TIMEOUT: Duration = Duration::from_secs(2);
const APPLY_POLL_INTERVAL: Duration = Duration::from_millis(10);

/// Writes `edits` (sorted by position, relative to `snapshot`) from the last to the first,
/// each with one [`TextHandler::write_text`] call. The earlier edits keep their offsets.
///
/// Each write gets the editor's confirmed text after the previous write as its snapshot.
/// Waits for every write, including the last, and accepts position-preserving smart quotes.
/// Stops at the first error. When the text of the editor is not
/// `snapshot`, the first write fails and nothing is written.
///
/// Never retype the unchanged text between corrections. It can contain formatting, links,
/// mentions or inline images that a plain-text replacement would destroy.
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
        .flat_map(|edit| edit.parts.iter().rev())
        .collect();

    if steps
        .iter()
        .any(|step| !handler.has_only_text(target, snapshot, step.span))
    {
        return Err("a correction contains non-text content".into());
    }

    steps
        .into_iter()
        .try_fold(snapshot.to_owned(), |expected, step| {
            handler.write_text(
                target,
                &expected,
                step.span,
                &Suggestion::ReplaceWith(step.text.chars().collect()),
            )?;
            wait_for_text(handler, target, &apply_edit(&expected, step))
        })
        .map(|_| ())
}

/// Uses the actual text for the next snapshot: Slack can turn a typed apostrophe into a
/// smart quote. Both forms have the same character and UTF-16 offsets. Nothing else may differ.
fn wait_for_text(
    handler: &dyn TextHandler,
    target: &TextTarget,
    expected: &str,
) -> TextResult<String> {
    let started = Instant::now();
    let deadline = started + APPLY_TIMEOUT;

    loop {
        let actual = handler.read_text(target)?;
        let matches = same_text_with_smart_quotes(expected, &actual);
        if matches || Instant::now() >= deadline {
            handler.record_confirmation(target, expected, &actual, started.elapsed(), matches);
            return if matches {
                Ok(actual)
            } else {
                Err("the editor did not show the previous edit in time".into())
            };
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
        rewrite: fn(String) -> String,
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
                rewrite: |text| text,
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
            let updated = (self.rewrite)(apply_edit(
                snapshot,
                &TextEdit {
                    span,
                    text: text.clone(),
                },
            ));

            let mut state = self.state.lock().unwrap();
            state.writes.push((snapshot.to_owned(), span, text));
            match self.lag {
                Some(0) => state.text = updated,
                Some(lag) => state.pending = Some((updated, lag)),
                None => state.pending = Some((updated, usize::MAX)),
            }
            Ok(())
        }

        fn has_only_text(&self, _target: &TextTarget, snapshot: &str, span: Span<char>) -> bool {
            // This fake editor has an inline object between words, outside the fixes.
            self.only_text
                || !snapshot
                    .chars()
                    .skip(span.start)
                    .take(span.len())
                    .any(char::is_whitespace)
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
    fn writes_only_the_corrections_from_last_to_first() {
        let editor = FakeEditor::new(TEXT, Some(0), true);

        write_edits(&editor, &target(), TEXT, &edits()).unwrap();

        assert_eq!(editor.text(), FIXED);
        let writes = editor.writes();
        assert_eq!(writes.len(), 4);
        assert_eq!(writes[0].0, TEXT);
        assert_eq!(writes[0].2, "apples");
        assert_eq!(writes[1].0, "We goed to the stor.\nThey buyed apples.");
        assert_eq!(writes[1].2, "bought");
        assert_eq!(writes[2].2, "store");
        assert_eq!(writes[3].2, "went");
    }

    #[test]
    fn waits_for_an_editor_that_applies_input_later() {
        let editor = FakeEditor::new(TEXT, Some(3), true);

        write_edits(&editor, &target(), TEXT, &edits()).unwrap();

        assert_eq!(editor.text(), FIXED);
        assert_eq!(editor.writes().len(), 4);
        assert!(
            editor.state.lock().unwrap().pending.is_none(),
            "the last edit must also be confirmed"
        );
    }

    #[test]
    fn slack_two_sentences_with_smart_quotes_are_fixed_in_one_call() {
        let text = "We go this wy, as i tld you yusterday.\ndnt change the plan!";
        let fixes = [
            fix(text, "wy", "way"),
            fix(text, "i tld", "I told"),
            fix(text, "yusterday", "yesterday"),
            fix(text, "dnt", "Don't"),
        ];
        let mut editor = FakeEditor::new(text, Some(2), true);
        editor.rewrite = |text| text.replace('\'', "\u{2019}");

        write_edits(&editor, &target(), text, &line_edits(text, &fixes)).unwrap();

        assert_eq!(
            editor.text(),
            "We go this way, as I told you yesterday.\nDon’t change the plan!"
        );
        assert_eq!(editor.writes().len(), 4);
        assert!(editor.writes()[1].0.contains("Don’t"));
    }

    #[test]
    fn waits_beyond_half_a_second_and_confirms_the_final_edit() {
        let text = "I tld you yusterday.";
        let editor = FakeEditor::new(text, Some(60), true);
        let fixes = [
            fix(text, "tld", "told"),
            fix(text, "yusterday", "yesterday"),
        ];

        write_edits(&editor, &target(), text, &line_edits(text, &fixes)).unwrap();

        let state = editor.state.lock().unwrap();
        assert_eq!(state.text, "I told you yesterday.");
        assert!(state.pending.is_none());
        assert_eq!(state.writes.len(), 2);
    }

    #[test]
    fn a_single_edit_is_not_successful_until_it_is_visible() {
        let text = "We goed.";
        let editor = FakeEditor::new(text, None, true);
        assert!(
            write_edits(
                &editor,
                &target(),
                text,
                &line_edits(text, &[fix(text, "goed", "went")])
            )
            .is_err()
        );
        assert_eq!(editor.writes().len(), 1);
    }

    #[test]
    fn a_word_change_outside_the_correction_stops_the_remaining_edits() {
        let mut editor = FakeEditor::new(TEXT, Some(0), true);
        editor.rewrite = |text| text.replace("We", "You");
        assert!(write_edits(&editor, &target(), TEXT, &edits()).is_err());
        assert_eq!(editor.writes().len(), 1);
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

    #[test]
    fn formatted_text_links_and_mentions_between_fixes_are_never_selected() {
        let text = "🙂 We goed past bold text, a link and @someone to the stor.\nNext line.";
        let fixes = [fix(text, "goed", "went"), fix(text, "stor", "store")];
        let editor = FakeEditor::new(text, Some(2), true);

        write_edits(&editor, &target(), text, &line_edits(text, &fixes)).unwrap();

        assert_eq!(
            editor.text(),
            "🙂 We went past bold text, a link and @someone to the store.\nNext line."
        );
        let writes = editor.writes();
        assert_eq!(writes.len(), 2);
        assert_eq!(writes[0].1, fixes[1].span);
        assert_eq!(writes[1].1, fixes[0].span);
    }

    #[test]
    fn correction_that_crosses_an_inline_object_writes_nothing() {
        let text = "We goed @someone home.";
        let editor = FakeEditor::new(text, Some(0), false);
        let edits = line_edits(text, &[fix(text, "goed @someone", "went with someone")]);

        assert!(write_edits(&editor, &target(), text, &edits).is_err());
        assert!(editor.writes().is_empty());
        assert_eq!(editor.text(), text);
    }
}
