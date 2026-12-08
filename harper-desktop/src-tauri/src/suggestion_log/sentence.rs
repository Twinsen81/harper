//! A small sentence splitter for the log. It only gives context to a suggestion, so it does not
//! need Harper's tokenizer: a sentence ends at a line break, or after `.`, `!` or `?` that a
//! whitespace char or the end of the text follows.

use harper_core::Span;

/// The sentence around `span` in `chars`, without whitespace at its ends. A span over two
/// sentences gives both sentences.
pub fn sentence_around(chars: &[char], span: Span<char>) -> Span<char> {
    let span_start = span.start.min(chars.len());
    let span_end = span.end.clamp(span_start, chars.len());

    let start = (0..span_start)
        .rev()
        .find(|&index| ends_sentence(chars, index))
        .map_or(0, |index| index + 1);
    let end = (span_end.max(1) - 1..chars.len())
        .skip_while(|&index| index < span_start)
        .find(|&index| ends_sentence(chars, index) && index + 1 >= span_end)
        .map_or(chars.len(), |index| index + 1);

    let start = (start..span_start)
        .find(|&index| !chars[index].is_whitespace())
        .unwrap_or(span_start);
    let end = (span_end..end)
        .rev()
        .find(|&index| !chars[index].is_whitespace())
        .map_or(span_end, |index| index + 1);

    Span::new(start, end)
}

/// Whether the char at `index` is the last char of a sentence: a line break, or a final
/// punctuation mark that whitespace or the end of the text follows.
fn ends_sentence(chars: &[char], index: usize) -> bool {
    match chars[index] {
        '\n' | '\r' | '\u{2028}' | '\u{2029}' => true,
        '.' | '!' | '?' => chars.get(index + 1).is_none_or(|next| next.is_whitespace()),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The sentence around the first occurrence of `word` in `text`.
    fn sentence_of(text: &str, word: &str) -> String {
        let chars: Vec<char> = text.chars().collect();
        let byte = text.find(word).unwrap();
        let start = text[..byte].chars().count();
        let span = Span::new(start, start + word.chars().count());

        sentence_around(&chars, span).get_content_string(&chars)
    }

    #[test]
    fn finds_the_sentence_between_final_marks() {
        let text = "Hi there. I saw teh cat! Is it ok?";
        assert_eq!(sentence_of(text, "teh"), "I saw teh cat!");
        assert_eq!(sentence_of(text, "Hi"), "Hi there.");
        assert_eq!(sentence_of(text, "ok"), "Is it ok?");
    }

    #[test]
    fn line_breaks_end_a_sentence() {
        let text = "first line\n  second teh line\nthird";
        assert_eq!(sentence_of(text, "teh"), "second teh line");
    }

    #[test]
    fn a_period_inside_a_word_does_not_end_a_sentence() {
        let text = "Open example.com and teh file.";
        assert_eq!(sentence_of(text, "teh"), "Open example.com and teh file.");
    }

    #[test]
    fn a_sentence_without_final_mark_ends_at_the_end_of_the_text() {
        assert_eq!(sentence_of("we go home now", "go"), "we go home now");
    }

    #[test]
    fn a_span_over_two_sentences_gives_both() {
        let text = "One. Two three. Four.";
        let chars: Vec<char> = text.chars().collect();
        let span = Span::new(2, 8);

        assert_eq!(
            sentence_around(&chars, span).get_content_string(&chars),
            "One. Two three."
        );
    }

    #[test]
    fn a_span_on_the_final_mark_stays_in_its_sentence() {
        let text = "We go home. Next one.";
        let chars: Vec<char> = text.chars().collect();
        // The period after "home".
        let span = Span::new(10, 11);

        assert_eq!(
            sentence_around(&chars, span).get_content_string(&chars),
            "We go home."
        );
    }

    #[test]
    fn an_empty_span_at_the_end_is_valid() {
        let chars: Vec<char> = "Hello there".chars().collect();
        assert_eq!(sentence_around(&chars, Span::new(11, 11)), Span::new(0, 11));
        assert_eq!(sentence_around(&[], Span::new(0, 0)), Span::new(0, 0));
    }
}
