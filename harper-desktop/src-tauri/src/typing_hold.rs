//! Hides the lints of the word the user is typing.
//!
//! The highlighter reads the focused text on each poll, so a word is linted while it is still
//! incomplete ("Yeste") and its underline turns on and off with each key. [`TypingHold`] finds
//! the edit point from the change between two reads of the text and hides the lints at that
//! point until the user pauses or the edit point leaves the word.

use harper_core::{Span, linting::Lint};
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

/// How long the text must stay unchanged before the lints at the edit point show.
const TYPING_PAUSE: Duration = Duration::from_millis(1000);

/// The largest number of inserted or removed chars that counts as typing. A larger change
/// (a paste, or focus on another field) holds nothing.
const MAX_TYPING_EDIT_CHARS: usize = 6;

/// The part of a text that changed between an old and a new version. All offsets are char
/// offsets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextEdit {
    /// The first changed char. The chars before it are the same in both texts.
    start: usize,
    /// The end of the replaced chars in the old text.
    old_end: usize,
    /// The end of the inserted chars in the new text.
    new_end: usize,
    /// All removed and inserted chars are whitespace, and whitespace stays at the edit point
    /// in the new text. The user is between words. A deleted space that joins two words is
    /// not between words.
    between_words: bool,
    /// Nothing was removed, and all inserted chars separate words (whitespace or
    /// punctuation). The words before and after the edit do not change.
    inserts_separator: bool,
}

/// Returns whether a char ends a word. Apostrophes and hyphens can be inside a word.
fn is_separator(c: char) -> bool {
    c.is_whitespace() || (c.is_ascii_punctuation() && c != '\'' && c != '-')
}

impl TextEdit {
    /// Finds the changed part from the common prefix and the common suffix of both texts.
    pub fn between(old: &str, new: &str) -> Self {
        let edit = Self::offsets(old, new);
        let removed = || old.chars().skip(edit.start).take(edit.removed_len());
        let inserted = || new.chars().skip(edit.start).take(edit.inserted_len());

        let is_whitespace_at = |index: Option<usize>| {
            index
                .and_then(|index| new.chars().nth(index))
                .is_some_and(char::is_whitespace)
        };
        let whitespace_stays = edit.inserted_len() > 0
            || is_whitespace_at(edit.start.checked_sub(1))
            || is_whitespace_at(Some(edit.new_end));

        Self {
            between_words: !edit.is_empty()
                && removed().chain(inserted()).all(char::is_whitespace)
                && whitespace_stays,
            inserts_separator: edit.removed_len() == 0
                && edit.inserted_len() > 0
                && inserted().all(is_separator),
            ..edit
        }
    }

    /// Finds only the offsets of the changed part.
    fn offsets(old: &str, new: &str) -> Self {
        let old_len = old.chars().count();
        let new_len = new.chars().count();

        let prefix = old
            .chars()
            .zip(new.chars())
            .take_while(|(a, b)| a == b)
            .count();
        let suffix = old
            .chars()
            .rev()
            .zip(new.chars().rev())
            .take(old_len.min(new_len) - prefix)
            .take_while(|(a, b)| a == b)
            .count();

        Self {
            start: prefix,
            old_end: old_len - suffix,
            new_end: new_len - suffix,
            between_words: false,
            inserts_separator: false,
        }
    }

    /// The first changed char.
    pub fn start(&self) -> usize {
        self.start
    }

    /// The end of the replaced chars in the old text.
    pub fn old_end(&self) -> usize {
        self.old_end
    }

    /// The end of the inserted chars in the new text.
    pub fn new_end(&self) -> usize {
        self.new_end
    }

    fn removed_len(&self) -> usize {
        self.old_end - self.start
    }

    fn inserted_len(&self) -> usize {
        self.new_end - self.start
    }

    fn is_empty(&self) -> bool {
        self.removed_len() == 0 && self.inserted_len() == 0
    }

    /// Moves a span of the old text to the same chars in the new text. Returns `None` when
    /// the span touches the changed part, because its content is then unknown. An inserted
    /// separator does not change the words next to it, so a span that only touches it stays.
    pub fn map_span(&self, span: Span<char>) -> Option<Span<char>> {
        if self.is_empty() {
            return Some(span);
        }

        let (is_before, is_after) = if self.inserts_separator {
            (span.end <= self.start, span.start >= self.old_end)
        } else {
            (span.end < self.start, span.start > self.old_end)
        };

        if is_before {
            Some(span)
        } else if is_after {
            Some(Span::new(
                span.start - self.old_end + self.new_end,
                span.end - self.old_end + self.new_end,
            ))
        } else {
            None
        }
    }
}

/// The last typing-sized edit of the text.
#[derive(Debug, Clone, Copy)]
struct Typing {
    /// The char offset of the caret after the edit: the end of the inserted chars, or the
    /// deletion point.
    caret: usize,
    at: Instant,
}

/// Remembers where and when the user last typed, and hides the lints at that point.
#[derive(Default)]
pub struct TypingHold {
    last_text: Option<String>,
    typing: Option<Typing>,
}

impl TypingHold {
    /// Records the change from the previous text and removes the lints that touch the edit
    /// point while the last change is younger than [`TYPING_PAUSE`].
    pub fn hold(&mut self, text: &str, lints: &mut BTreeMap<String, Vec<Lint>>, now: Instant) {
        self.observe(text, now);

        let Some(typing) = self.typing else {
            return;
        };

        if now.duration_since(typing.at) >= TYPING_PAUSE {
            return;
        }

        for rule_lints in lints.values_mut() {
            rule_lints
                .retain(|lint| !(lint.span.start <= typing.caret && typing.caret <= lint.span.end));
        }
    }

    fn observe(&mut self, text: &str, now: Instant) {
        let Some(last_text) = self.last_text.as_deref() else {
            self.last_text = Some(text.to_string());
            return;
        };

        if last_text == text {
            return;
        }

        let edit = TextEdit::between(last_text, text);
        // An edit between words leaves the word. The common prefix can also place it after a
        // run of equal spaces, at the start of the next word.
        let is_typing = !edit.between_words
            && edit.removed_len() <= MAX_TYPING_EDIT_CHARS
            && edit.inserted_len() <= MAX_TYPING_EDIT_CHARS;

        self.typing = is_typing.then_some(Typing {
            caret: edit.new_end,
            at: now,
        });
        self.last_text = Some(text.to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use harper_core::{Dialect, Document, linting::LintGroup, spell::FstDictionary};

    const SPELL_CHECK: &str = "SpellCheck";

    /// Lints with the curated rules, like the highlighter does.
    fn lint(text: &str) -> BTreeMap<String, Vec<Lint>> {
        let dictionary = FstDictionary::curated();
        let document = Document::new_markdown_default(text, &dictionary);
        LintGroup::new_curated(dictionary, Dialect::American).organized_lints(&document)
    }

    fn spans(lints: &BTreeMap<String, Vec<Lint>>) -> Vec<(usize, usize)> {
        let mut spans: Vec<_> = lints
            .values()
            .flatten()
            .map(|lint| (lint.span.start, lint.span.end))
            .collect();
        spans.sort();
        spans
    }

    fn lint_at(start: usize, end: usize) -> Lint {
        Lint {
            span: Span::new(start, end),
            ..Default::default()
        }
    }

    fn single_rule(lints: Vec<Lint>) -> BTreeMap<String, Vec<Lint>> {
        BTreeMap::from([(SPELL_CHECK.to_owned(), lints)])
    }

    /// The time between two reads of the focused text in the highlighter.
    const POLL: Duration = Duration::from_millis(16);

    /// Feeds each text to the hold, one poll apart, and returns the time of the next poll.
    fn type_texts(hold: &mut TypingHold, texts: &[&str]) -> Instant {
        let mut now = Instant::now();
        for text in texts {
            hold.hold(text, &mut BTreeMap::new(), now);
            now += POLL;
        }
        now
    }

    /// Returns the start, the old end and the new end of the edit.
    fn offsets(old: &str, new: &str) -> (usize, usize, usize) {
        let edit = TextEdit::between(old, new);
        (edit.start, edit.old_end, edit.new_end)
    }

    #[test]
    fn edit_kinds() {
        let space = TextEdit::between("word next", "word  next");
        assert!(space.between_words && space.inserts_separator);

        let comma = TextEdit::between("Yesterdy", "Yesterdy,");
        assert!(!comma.between_words && comma.inserts_separator);

        let deleted_space = TextEdit::between("word  next", "word next");
        assert!(deleted_space.between_words && !deleted_space.inserts_separator);

        for (old, new) in [("word nxt", "wordnxt"), ("word ", "word")] {
            let edit = TextEdit::between(old, new);
            assert!(!edit.between_words && !edit.inserts_separator, "{new}");
        }

        for (old, new) in [("Yest", "Yeste"), ("don", "don'"), ("well", "well-")] {
            let edit = TextEdit::between(old, new);
            assert!(!edit.between_words && !edit.inserts_separator, "{new}");
        }
    }

    #[test]
    fn edit_of_appended_char() {
        assert_eq!(offsets("Yest", "Yeste"), (4, 4, 5));
    }

    #[test]
    fn edit_of_deleted_char() {
        assert_eq!(offsets("Yesterday", "Yesteday"), (5, 6, 5));
    }

    #[test]
    fn edit_of_repeated_char_stays_in_bounds() {
        assert_eq!(offsets("aa b", "aaa b"), (2, 2, 3));
    }

    #[test]
    fn edit_counts_chars_not_bytes() {
        assert_eq!(offsets("caf\u{e9} x", "caf\u{e9} xy"), (6, 6, 7));
    }

    #[test]
    fn map_span_shifts_spans_after_the_edit() {
        let edit = TextEdit::between("teh word", "xx teh word");

        assert_eq!(edit.map_span(Span::new(4, 8)), Some(Span::new(7, 11)));
    }

    #[test]
    fn map_span_keeps_spans_next_to_an_inserted_separator() {
        // The common prefix places the new space after the old one, at the start of "next".
        let edit = TextEdit::between("word next", "word  next");
        assert_eq!(edit.map_span(Span::new(0, 4)), Some(Span::new(0, 4)));
        assert_eq!(edit.map_span(Span::new(5, 9)), Some(Span::new(6, 10)));

        let edit = TextEdit::between("Yesterdy", "Yesterdy,");
        assert_eq!(edit.map_span(Span::new(0, 8)), Some(Span::new(0, 8)));
    }

    #[test]
    fn map_span_drops_spans_split_by_an_inserted_separator() {
        let edit = TextEdit::between("Yesterdy", "Yester dy");

        assert_eq!(edit.map_span(Span::new(0, 8)), None);
    }

    #[test]
    fn map_span_keeps_spans_before_the_edit() {
        let edit = TextEdit::between("teh word", "teh word more");

        assert_eq!(edit.map_span(Span::new(0, 3)), Some(Span::new(0, 3)));
    }

    #[test]
    fn map_span_drops_spans_that_touch_the_edit() {
        let edit = TextEdit::between("Yest we", "Yeste we");

        assert_eq!(edit.map_span(Span::new(0, 4)), None);
        assert_eq!(edit.map_span(Span::new(5, 7)), Some(Span::new(6, 8)));
    }

    #[test]
    fn word_being_typed_is_held() {
        let mut hold = TypingHold::default();
        let now = type_texts(&mut hold, &["Yes", "Yest"]);

        let mut lints = lint("Yeste");
        assert_eq!(spans(&lints), [(0, 5)]);

        hold.hold("Yeste", &mut lints, now);
        assert!(spans(&lints).is_empty());
    }

    #[test]
    fn word_shows_after_the_pause() {
        let mut hold = TypingHold::default();
        let now = type_texts(&mut hold, &["Yest"]);

        let mut lints = lint("Yeste");
        hold.hold("Yeste", &mut lints, now);
        assert!(spans(&lints).is_empty());

        let mut lints = lint("Yeste");
        hold.hold(
            "Yeste",
            &mut lints,
            now + TYPING_PAUSE - Duration::from_millis(1),
        );
        assert!(spans(&lints).is_empty());

        let mut lints = lint("Yeste");
        hold.hold("Yeste", &mut lints, now + TYPING_PAUSE);
        assert_eq!(spans(&lints), [(0, 5)]);
    }

    #[test]
    fn space_after_the_word_shows_it_at_once() {
        let mut hold = TypingHold::default();
        let now = type_texts(&mut hold, &["Yest", "Yeste"]);

        let mut lints = lint("Yeste ");
        assert_eq!(spans(&lints), [(0, 5)]);

        hold.hold("Yeste ", &mut lints, now);
        assert_eq!(spans(&lints), [(0, 5)]);
    }

    #[test]
    fn lint_in_another_word_is_never_held() {
        let mut hold = TypingHold::default();
        let now = type_texts(&mut hold, &["Yesterdy we went to the offi"]);

        let mut lints = lint("Yesterdy we went to the offic");
        assert!(spans(&lints).contains(&(0, 8)));

        hold.hold("Yesterdy we went to the offic", &mut lints, now);
        assert_eq!(spans(&lints), [(0, 8)]);
    }

    #[test]
    fn backspace_inside_a_word_holds_it() {
        let mut hold = TypingHold::default();
        let now = type_texts(&mut hold, &["Yesterday we"]);

        let mut lints = lint("Yesteday we");
        assert_eq!(spans(&lints), [(0, 8)]);

        hold.hold("Yesteday we", &mut lints, now);
        assert!(spans(&lints).is_empty());
    }

    #[test]
    fn space_before_an_existing_space_holds_nothing() {
        let mut hold = TypingHold::default();
        let now = type_texts(&mut hold, &["word nxt"]);

        // The user types a space after "word" to insert a new word before "nxt".
        let mut lints = single_rule(vec![lint_at(6, 9)]);
        hold.hold("word  nxt", &mut lints, now);
        assert_eq!(spans(&lints), [(6, 9)]);
    }

    #[test]
    fn deleted_space_holds_nothing() {
        let mut hold = TypingHold::default();
        let now = type_texts(&mut hold, &["word  nxt"]);

        let mut lints = single_rule(vec![lint_at(5, 8)]);
        hold.hold("word nxt", &mut lints, now);
        assert_eq!(spans(&lints), [(5, 8)]);
    }

    #[test]
    fn deleted_space_that_joins_two_words_holds_the_new_word() {
        let mut hold = TypingHold::default();
        let now = type_texts(&mut hold, &["word nxt"]);

        let mut lints = single_rule(vec![lint_at(0, 7)]);
        hold.hold("wordnxt", &mut lints, now);
        assert!(spans(&lints).is_empty());
    }

    #[test]
    fn large_replacement_holds_nothing() {
        let mut hold = TypingHold::default();
        let now = type_texts(&mut hold, &["Hello there"]);

        let mut lints = single_rule(vec![lint_at(0, 5)]);
        hold.hold("Yeste is a new text in another field", &mut lints, now);
        assert_eq!(spans(&lints), [(0, 5)]);
    }

    #[test]
    fn first_text_holds_nothing() {
        let mut hold = TypingHold::default();

        let mut lints = single_rule(vec![lint_at(0, 5)]);
        hold.hold("Yeste", &mut lints, Instant::now());
        assert_eq!(spans(&lints), [(0, 5)]);
    }

    #[test]
    fn llm_lint_on_the_held_word_is_held_too() {
        let mut hold = TypingHold::default();
        let now = type_texts(&mut hold, &["we goes ho"]);

        let mut lints = BTreeMap::from([
            (SPELL_CHECK.to_owned(), vec![lint_at(8, 11)]),
            (
                harper_llm::LLM_ORIGIN_TAG.to_owned(),
                vec![lint_at(3, 7), lint_at(8, 11)],
            ),
        ]);
        hold.hold("we goes hom", &mut lints, now);
        assert_eq!(spans(&lints), [(3, 7)]);
    }

    #[test]
    fn unchanged_text_keeps_the_hold_until_the_pause() {
        let mut hold = TypingHold::default();
        let now = type_texts(&mut hold, &["Yest"]);
        hold.hold("Yeste", &mut BTreeMap::new(), now);

        // Later polls of the same text do not restart the pause.
        let mut lints = single_rule(vec![lint_at(0, 5)]);
        hold.hold("Yeste", &mut lints, now + TYPING_PAUSE / 2);
        assert!(spans(&lints).is_empty());

        let mut lints = single_rule(vec![lint_at(0, 5)]);
        hold.hold("Yeste", &mut lints, now + TYPING_PAUSE);
        assert_eq!(spans(&lints), [(0, 5)]);
    }
}
