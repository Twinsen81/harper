use core_foundation::base::CFRange;
use harper_core::{Span, linting::Suggestion};
use std::ops::Range;

/// One suggestion, planned as a replacement of a single range of the editor text.
#[derive(Debug, PartialEq)]
pub struct EditPlan {
    /// Character offsets of the replaced text in the snapshot.
    pub chars: Range<usize>,
    /// The same range in UTF-16 code units, as AX text ranges count them.
    pub range: CFRange,
    /// Text that replaces the range.
    pub text: String,
    /// Text that the range holds in the snapshot.
    pub original: String,
}

impl EditPlan {
    /// Caret after the replacement when the range starts at the UTF-16 offset
    /// `location` of the editor's text ranges.
    pub fn caret(&self, location: isize) -> CFRange {
        CFRange {
            location: location + utf16_len(&self.text),
            length: 0,
        }
    }

    /// Returns whether the edit leaves the text as it is (an empty range and no text).
    pub fn changes_nothing(&self) -> bool {
        self.range.length == 0 && self.text.is_empty()
    }
}

/// How the default handler writes a planned edit.
#[derive(Debug, PartialEq)]
pub enum WritePath<T> {
    /// Replace AXSelectedText in the confirmed selection.
    SelectedText(T),
    /// Type the replacement as native keyboard input into the confirmed selection.
    /// Used for every web view: Electron editors can accept an AXSelectedText write and ignore it.
    Keyboard(T),
    /// Do not write when the exact range or a safe input method cannot be confirmed.
    Refuse(String),
}

/// How an editor can take the replacement text, apart from a whole-value write.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TextInput {
    /// AXSelectedText is settable.
    SelectedText,
    /// The editor is a web view (Chromium or WebKit: AXSelectedTextMarkerRange is
    /// settable) that inserts the Unicode string of a keyboard event.
    TypedText,
    /// Neither. Other frameworks can ignore the event string and use the key code.
    None,
}

impl TextInput {
    /// A web view always gets typed text. Electron editors such as Conductor report
    /// AXSelectedText as settable, accept the write without an error, and do not
    /// change the text.
    pub fn from_settable(selected_text: bool, selected_text_marker_range: bool) -> Self {
        match (selected_text, selected_text_marker_range) {
            (_, true) => Self::TypedText,
            (true, false) => Self::SelectedText,
            (false, false) => Self::None,
        }
    }
}

/// Chooses a range-only write path. Writing AXValue can destroy formatting and inline
/// content even in a field with no line breaks.
pub fn choose_write_path<T>(selected: Result<T, String>, input: TextInput) -> WritePath<T> {
    let reason = match (selected, input) {
        (Ok(selection), TextInput::SelectedText) => return WritePath::SelectedText(selection),
        (Ok(selection), TextInput::TypedText) => return WritePath::Keyboard(selection),
        (Ok(_), TextInput::None) => {
            "the editor takes neither AXSelectedText nor typed text".to_owned()
        }
        (Err(reason), _) => reason,
    };
    WritePath::Refuse(reason)
}

/// Splits `text` into chunks of at most `max_units` UTF-16 code units, on char
/// boundaries, so a surrogate pair is never split. Keyboard events can lose the
/// part of a long string after 20 units.
pub fn utf16_chunks(text: &str, max_units: usize) -> Vec<String> {
    let mut chunks = Vec::new();
    let mut chunk = String::new();
    let mut units = 0;
    for c in text.chars() {
        if units + c.len_utf16() > max_units && !chunk.is_empty() {
            chunks.push(std::mem::take(&mut chunk));
            units = 0;
        }
        chunk.push(c);
        units += c.len_utf16();
    }
    if !chunk.is_empty() {
        chunks.push(chunk);
    }
    chunks
}

/// Maps Harper's character span to the UTF-16 range and text a native editor needs.
/// Rejects stale snapshots rather than editing whatever now occupies the same offsets.
/// Smart-quote substitutions keep both character and UTF-16 offsets unchanged.
pub fn plan_edit(
    snapshot: &str,
    current: &str,
    span: Span<char>,
    suggestion: &Suggestion,
) -> Option<EditPlan> {
    if !same_text_with_smart_quotes(snapshot, current)
        || span.start > span.end
        || span.end > current.chars().count()
    {
        return None;
    }
    let snapshot = current;
    let (mut start, text): (_, String) = match suggestion {
        Suggestion::InsertAfter(text) => (span.end, text.iter().collect()),
        Suggestion::Remove => (span.start, String::new()),
        Suggestion::ReplaceWith(text) => (span.start, text.iter().collect()),
    };
    let original: Vec<char> = snapshot
        .chars()
        .skip(start)
        .take(span.end - start)
        .collect();
    let replacement: Vec<char> = text.chars().collect();
    // LLM insertions are anchored to an existing word for the underline. Leave that word
    // and its formatting in place, and insert only the new text.
    let prefix = common_word_prefix(&original, &replacement);
    let reverse = |chars: &[char]| chars[prefix..].iter().rev().copied().collect::<Vec<_>>();
    let suffix = common_word_prefix(&reverse(&original), &reverse(&replacement));
    start += prefix;
    let end = span.end - suffix;
    let text = replacement[prefix..replacement.len() - suffix]
        .iter()
        .collect();
    let units = |n| snapshot.chars().take(n).map(char::len_utf16).sum::<usize>() as isize;
    let location = units(start);
    Some(EditPlan {
        chars: start..end,
        range: CFRange {
            location,
            length: units(end) - location,
        },
        text,
        original: snapshot.chars().skip(start).take(end - start).collect(),
    })
}

/// Editors can substitute smart quotes asynchronously after typed input. Accept only these
/// one-character, one-UTF-16-unit substitutions; words, spaces and line breaks stay exact.
pub fn same_text_with_smart_quotes(expected: &str, actual: &str) -> bool {
    let quote = |c| match c {
        '\u{2018}' | '\u{2019}' => '\'',
        '\u{201c}' | '\u{201d}' => '"',
        _ => c,
    };
    expected.chars().map(quote).eq(actual.chars().map(quote))
}

/// Keeps whole unchanged words outside the native replacement selection.
fn common_word_prefix(a: &[char], b: &[char]) -> usize {
    let common = a.iter().zip(b).take_while(|(a, b)| a == b).count();
    let boundary = |chars: &[char], i: usize| {
        i == 0
            || i == chars.len()
            || !(chars[i - 1].is_alphanumeric() && chars[i].is_alphanumeric())
    };
    (0..=common)
        .rev()
        .find(|&i| boundary(a, i) && boundary(b, i))
        .unwrap_or(0)
}

/// Decides whether the editor's selection is the planned range. The selected text
/// confirms it when it matches the original, allowing smart quotes. An empty range, or an
/// editor without AXSelectedText, needs a prefix confirmed by AXStringForRange.
pub fn confirm_selection(
    prefix_confirmed: bool,
    selected: Option<&str>,
    original: &str,
) -> Result<(), String> {
    match selected {
        // Only the lengths: the message goes to the highlighter log, which must not hold the
        // user's text.
        Some(selected) if !same_text_with_smart_quotes(selected, original) => Err(format!(
            "selection holds other text: {} chars, expected {} chars",
            selected.chars().count(),
            original.chars().count()
        )),
        Some(_) if !original.is_empty() => Ok(()),
        _ if prefix_confirmed => Ok(()),
        _ => Err("cannot confirm the range".to_owned()),
    }
}

/// Line separators that editors expose in AXValue.
fn is_line_break(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

/// Returns whether the text spans more than one line.
pub fn has_line_break(text: &str) -> bool {
    text.chars().any(is_line_break)
}

/// The forms a text prefix can have in an editor's selectable text. Some web editors
/// list line breaks in AXValue but not in their text ranges, so the second form
/// drops them. Callers must confirm a form with the editor before they use it.
pub fn prefix_candidates(prefix: &str) -> Vec<String> {
    let mut candidates = vec![prefix.to_owned()];
    if has_line_break(prefix) {
        candidates.push(prefix.chars().filter(|&c| !is_line_break(c)).collect());
    }
    candidates
}

/// Number of UTF-16 code units in `text`.
fn utf16_len(text: &str) -> isize {
    text.encode_utf16().count() as isize
}

#[cfg(test)]
mod tests {
    use super::*;

    fn replace(text: &str) -> Suggestion {
        Suggestion::ReplaceWith(text.chars().collect())
    }

    fn insert(text: &str) -> Suggestion {
        Suggestion::InsertAfter(text.chars().collect())
    }

    /// Char span of the first `needle` in `text`.
    fn span_of(text: &str, needle: &str) -> Span<char> {
        let byte = text.find(needle).unwrap();
        let start = text[..byte].chars().count();
        Span::new(start, start + needle.chars().count())
    }

    /// Applies the plan the way an editor does: replace the UTF-16 range.
    fn apply_utf16(text: &str, plan: &EditPlan) -> String {
        let mut units: Vec<u16> = text.encode_utf16().collect();
        let start = plan.range.location as usize;
        let end = start + plan.range.length as usize;
        units.splice(start..end, plan.text.encode_utf16());
        String::from_utf16(&units).unwrap()
    }

    fn plan(text: &str, span: Span<char>, suggestion: &Suggestion) -> EditPlan {
        plan_edit(text, text, span, suggestion).unwrap()
    }

    #[test]
    fn smart_quotes_keep_offsets_but_the_plan_uses_the_actual_selected_text() {
        let snapshot = "🙂 He say 'dont'.";
        let current = "🙂 He say ‘dont’.";
        let plan = plan_edit(
            snapshot,
            current,
            span_of(snapshot, "'dont'"),
            &replace("don't"),
        )
        .unwrap();
        assert_eq!(plan.original, "‘dont’");
        assert_eq!(apply_utf16(current, &plan), "🙂 He say don't.");
    }

    #[test]
    fn smart_quote_matching_never_ignores_words_spaces_or_line_breaks() {
        assert!(same_text_with_smart_quotes(
            "He said \"don't\".",
            "He said “don’t”."
        ));
        for current in [
            "They say don’t.",
            "We say  don’t.",
            "We say\ndon’t.",
            "We say don’t.🙂",
            "We say dont.",
        ] {
            assert!(
                !same_text_with_smart_quotes("We say don't.", current),
                "{current:?}"
            );
            assert!(
                plan_edit("We say don't.", current, Span::new(3, 6), &replace("said")).is_none()
            );
        }
    }

    #[test]
    fn multi_line_replacement_keeps_every_line_break() {
        for separator in ["\n", "\r\n", "\u{2028}", "\u{2029}", "\n\n"] {
            let text = format!("first line{separator}second line with teh typo{separator}end");
            let span = span_of(&text, "teh");
            let plan = plan(&text, span, &replace("the"));

            let expected = format!("first line{separator}second line with the typo{separator}end");
            assert_eq!(apply_utf16(&text, &plan), expected, "{separator:?}");
            assert_eq!(plan.original, "teh");
            assert_eq!(plan.chars, span.start..span.end);
        }
    }

    #[test]
    fn utf16_range_matches_harper_char_edit() {
        let text = "one\r\ntwo\u{2028}three teh\u{2029}four";
        let span = span_of(text, "teh");
        let suggestion = replace("the");
        let mut chars: Vec<char> = text.chars().collect();
        suggestion.apply(span, &mut chars);

        let plan = plan(text, span, &suggestion);

        assert_eq!(apply_utf16(text, &plan), chars.iter().collect::<String>());
    }

    #[test]
    fn emoji_before_the_span_counts_two_utf16_units() {
        let text = "🙂 hi\nI saw teh cat";
        let span = span_of(text, "teh");
        let plan = plan(text, span, &replace("the"));

        // 11 chars before the span; the emoji is 2 UTF-16 units.
        assert_eq!(span.start, 11);
        assert_eq!(plan.range.location, 12);
        assert_eq!(plan.range.length, 3);
        assert_eq!(apply_utf16(text, &plan), "🙂 hi\nI saw the cat");
    }

    #[test]
    fn emoji_inside_the_span_counts_two_utf16_units() {
        let text = "a\nb 🙂🙂 c";
        let span = span_of(text, "🙂🙂");
        let plan = plan(text, span, &replace("x"));

        assert_eq!(plan.range.location, 4);
        assert_eq!(plan.range.length, 4);
        assert_eq!(plan.original, "🙂🙂");
        assert_eq!(apply_utf16(text, &plan), "a\nb x c");
    }

    #[test]
    fn remove_deletes_only_the_span() {
        let text = "line one\nthe the end\nline three";
        let span = span_of(text, "the ");
        let plan = plan(text, span, &Suggestion::Remove);

        assert_eq!(plan.text, "");
        assert_eq!(plan.range.length, 4);
        assert_eq!(apply_utf16(text, &plan), "line one\nthe end\nline three");
        assert_eq!(
            plan.caret(plan.range.location).location,
            plan.range.location
        );
    }

    #[test]
    fn insert_after_uses_an_empty_range_at_the_span_end() {
        let text = "Hello\nHowever we went";
        let span = span_of(text, "However");
        let plan = plan(text, span, &insert(","));

        assert_eq!(plan.chars, span.end..span.end);
        assert_eq!(plan.range.location, 13);
        assert_eq!(plan.range.length, 0);
        assert_eq!(plan.original, "");
        assert_eq!(apply_utf16(text, &plan), "Hello\nHowever, we went");
        assert_eq!(plan.caret(plan.range.location).location, 14);
    }

    #[test]
    fn caret_is_after_the_replacement() {
        let text = "a\nteh b";
        let plan = plan(text, span_of(text, "teh"), &replace("thé🙂"));

        // "thé🙂" is 5 UTF-16 units and starts at 2.
        assert_eq!(plan.caret(plan.range.location).location, 7);
        assert_eq!(plan.caret(plan.range.location).length, 0);
        // Editors that drop the line break from their ranges start one unit earlier.
        assert_eq!(plan.caret(1).location, 6);
    }

    #[test]
    fn anchored_insertions_do_not_replace_existing_formatted_words() {
        let text = "Read book and visit here";
        for (word, replacement, expected) in [
            ("book", "a book", "Read a book and visit here"),
            ("here", "here.", "Read book and visit here."),
        ] {
            let plan = plan(text, span_of(text, word), &replace(replacement));
            assert_eq!(plan.original, "");
            assert_eq!(plan.range.length, 0);
            assert_eq!(apply_utf16(text, &plan), expected);
        }
    }

    #[test]
    fn unchanged_words_around_a_correction_keep_their_formatting() {
        let text = "🙂 Open teh link now";
        let plan = plan(
            text,
            span_of(text, "Open teh link"),
            &replace("Open the link"),
        );
        assert_eq!(plan.original, "teh");
        assert_eq!(plan.text, "the");
        assert_eq!(apply_utf16(text, &plan), "🙂 Open the link now");
    }

    #[test]
    fn stale_snapshot_is_rejected() {
        let snapshot = "first\nsecond teh";
        let span = span_of(snapshot, "teh");

        assert_eq!(
            plan_edit(snapshot, "first\nsecond teh!", span, &replace("the")),
            None
        );
        assert_eq!(
            plan_edit(snapshot, "first second teh", span, &replace("the")),
            None
        );
    }

    #[test]
    fn span_outside_the_text_is_rejected() {
        let text = "short";

        assert_eq!(plan_edit(text, text, Span::new(3, 9), &replace("x")), None);
    }

    #[test]
    fn selection_with_the_original_text_is_confirmed() {
        assert_eq!(confirm_selection(false, Some("teh"), "teh"), Ok(()));
        assert_eq!(confirm_selection(true, Some("teh"), "teh"), Ok(()));
        assert_eq!(confirm_selection(false, Some("don’t"), "don't"), Ok(()));
    }

    #[test]
    fn selection_with_other_text_is_rejected() {
        assert!(confirm_selection(true, Some("te"), "teh").is_err());
        assert!(confirm_selection(false, Some("\nteh"), "teh").is_err());
        assert!(confirm_selection(true, Some("x"), "").is_err());
    }

    #[test]
    fn empty_or_unreadable_selection_needs_a_confirmed_prefix() {
        assert_eq!(confirm_selection(true, Some(""), ""), Ok(()));
        assert_eq!(confirm_selection(true, None, "teh"), Ok(()));
        assert!(confirm_selection(false, Some(""), "").is_err());
        assert!(confirm_selection(false, None, "teh").is_err());
        assert!(confirm_selection(false, None, "").is_err());
    }

    const INPUTS: [TextInput; 3] = [
        TextInput::SelectedText,
        TextInput::TypedText,
        TextInput::None,
    ];

    #[test]
    fn confirmed_range_uses_selected_text_when_it_is_settable() {
        assert_eq!(
            choose_write_path(Ok(()), TextInput::SelectedText),
            WritePath::SelectedText(())
        );
    }

    #[test]
    fn confirmed_range_is_typed_in_web_views_without_selected_text() {
        // Chromium: Conductor, Slack, Linear.
        assert_eq!(
            choose_write_path(Ok(()), TextInput::TypedText),
            WritePath::Keyboard(())
        );
    }

    #[test]
    fn unsupported_input_does_not_rewrite_the_field() {
        assert!(matches!(
            choose_write_path(Ok(()), TextInput::None),
            WritePath::Refuse(_)
        ));
    }

    #[test]
    fn unconfirmed_selection_is_refused_for_every_input_method() {
        for input in INPUTS {
            assert_eq!(
                choose_write_path::<()>(Err("unconfirmed".to_owned()), input),
                WritePath::Refuse("unconfirmed".to_owned())
            );
        }
    }

    #[test]
    fn typed_text_is_split_into_chunks_of_at_most_20_utf16_units() {
        let text = "a much longer replacement than twenty units";
        let chunks = utf16_chunks(text, 20);

        assert_eq!(chunks.concat(), text);
        assert_eq!(chunks.len(), 3);
        assert!(chunks.iter().all(|chunk| utf16_len(chunk) <= 20));
        assert_eq!(utf16_chunks("short", 20), vec!["short"]);
        assert!(utf16_chunks("", 20).is_empty());
    }

    #[test]
    fn chunks_never_split_a_surrogate_pair() {
        // The emoji would take units 20 and 21: it starts the second chunk.
        let text = format!("{}🙂{}", "x".repeat(19), "y".repeat(5));
        let chunks = utf16_chunks(&text, 20);

        assert_eq!(chunks, vec!["x".repeat(19), format!("🙂{}", "y".repeat(5))]);
        // Exactly 20 units with the emoji at the end stays one chunk.
        let text = format!("{}🙂", "x".repeat(18));
        assert_eq!(utf16_chunks(&text, 20), vec![text.clone()]);
    }

    #[test]
    fn only_an_empty_edit_changes_nothing() {
        let text = "a\nteh b";
        let span = span_of(text, "teh");

        assert!(plan(text, span, &insert("")).changes_nothing());
        assert!(plan(text, Span::new(2, 2), &Suggestion::Remove).changes_nothing());
        assert!(!plan(text, span, &insert(",")).changes_nothing());
        assert!(!plan(text, span, &Suggestion::Remove).changes_nothing());
        assert!(!plan(text, span, &replace("")).changes_nothing());
    }

    #[test]
    fn line_breaks_are_detected() {
        assert!(!has_line_break("one line"));
        for text in ["a\nb", "a\rb", "a\u{2028}b", "a\u{2029}b"] {
            assert!(has_line_break(text), "{text:?}");
        }
    }

    #[test]
    fn prefix_candidates_add_a_form_without_line_breaks() {
        assert_eq!(prefix_candidates("no break"), vec!["no break"]);
        assert_eq!(
            prefix_candidates("a\r\nb\u{2028}c\u{2029}d\n"),
            vec!["a\r\nb\u{2028}c\u{2029}d\n", "abcd"]
        );
    }

    #[test]
    fn web_views_get_typed_text_even_with_a_settable_selected_text() {
        assert_eq!(TextInput::from_settable(true, true), TextInput::TypedText);
        assert_eq!(TextInput::from_settable(false, true), TextInput::TypedText);
        assert_eq!(
            TextInput::from_settable(true, false),
            TextInput::SelectedText
        );
        assert_eq!(TextInput::from_settable(false, false), TextInput::None);
    }
}
