//! Guards reject fixes that are probably harmful, even when the model is sure.
//!
//! Ported from Margin's `guards.ts` (MIT, see `THIRD_PARTY_NOTICES.md`).

use std::sync::LazyLock;

use harper_core::spell::{Dictionary, FstDictionary};
use regex::Regex;

use crate::diff::Hunk;

/// Why a fix was rejected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Rejection {
    /// The model removed, repeated or reordered a protected-span placeholder.
    Placeholders,
    /// The model's own reason says that nothing was wrong.
    SaysNoError,
    /// The number of negation words changed, including common contraction typos.
    Negation,
    /// The numbers changed.
    Numbers,
    /// The quoted text changed.
    Quotes,
    /// The number of Markdown characters changed.
    Markdown,
    /// The fix only adds or removes a serial comma, a style choice that Harper owns.
    HarperStyle,
    /// The fix changes too many words.
    EditRatio,
    /// An optional rewrite changes a user dictionary word.
    DictionaryWord,
    /// A rewrite would replace a line break through keyboard input.
    LineBreak,
}

static NEGATION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:not|no|never|none|nobody|nothing|nowhere|neither|nor|cannot|dont|dnt|doesnt|didnt|isnt|arent|wasnt|werent|cant|couldnt|wont|wouldnt|shouldnt|hasnt|havent|hadnt|mustnt|neednt)\b|n['’]t\b")
        .unwrap()
});
static NUMBER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\d+(?:[.,:/]\d+)*").unwrap());
static QUOTED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#""[^"\n]*"|“[^”\n]*”"#).unwrap());
// Markup characters that a grammar fix never needs to add or remove.
static MARKDOWN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[*_~`\[\]<>|#]").unwrap());
static WORD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[\p{L}\p{N}]+(?:['’]\p{L}+)*").unwrap());
static SAYS_NO_ERROR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\bno (?:changes?|corrections?|errors?|fix(?:es)?) (?:are |is )?(?:needed|required|necessary|found)\b|\b(?:sentence|it|this) is (?:already )?(?:grammatically )?correct\b",
    )
    .unwrap()
});
static SERIAL_COMMA_CONTEXT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^,?\s+(?:and|or)\b").unwrap());

fn all<'a>(regex: &Regex, text: &'a str) -> Vec<&'a str> {
    regex.find_iter(text).map(|m| m.as_str()).collect()
}

fn same_multiset(mut a: Vec<&str>, mut b: Vec<&str>) -> bool {
    a.sort_unstable();
    b.sort_unstable();
    a == b
}

/// The number of words in `text`.
pub fn count_words(text: &str) -> usize {
    WORD.find_iter(text).count()
}

/// Checks a fix. `hunks` are relative to `original` (in `char`s).
/// Returns why the fix is rejected, or `None` if the fix may be shown.
pub fn guard_fix(
    original: &str,
    fixed: &str,
    hunks: &[Hunk],
    max_edit_ratio: f64,
) -> Option<Rejection> {
    if all(&NEGATION, original).len() != all(&NEGATION, fixed).len() {
        return Some(Rejection::Negation);
    }
    if !same_multiset(all(&NUMBER, original), all(&NUMBER, fixed)) {
        return Some(Rejection::Numbers);
    }
    if all(&QUOTED, original) != all(&QUOTED, fixed) {
        return Some(Rejection::Quotes);
    }
    if all(&MARKDOWN, original).len() != all(&MARKDOWN, fixed).len() {
        return Some(Rejection::Markdown);
    }

    let chars: Vec<char> = original.chars().collect();
    let slice = |start: usize, end: usize| chars[start..end].iter().collect::<String>();

    if !hunks.is_empty() && hunks.iter().all(|hunk| is_serial_comma(&chars, hunk)) {
        return Some(Rejection::HarperStyle);
    }

    let changed: usize = hunks
        .iter()
        .map(|hunk| changed_words(&slice(hunk.start, hunk.end), &hunk.replacement))
        .sum();
    let total = count_words(original).max(1);

    if changed > 1 && changed as f64 / total as f64 > max_edit_ratio {
        return Some(Rejection::EditRatio);
    }

    None
}

/// Case, apostrophe and small spelling corrections are not sentence rewrites. Count the
/// remaining word changes against the ratio, keeping the limit for paraphrases.
fn changed_words(original: &str, fixed: &str) -> usize {
    let old = all(&WORD, original);
    let new = all(&WORD, fixed);
    if old.len() != new.len() {
        return old.len().max(new.len());
    }
    old.iter()
        .zip(&new)
        .filter(|(old, new)| !is_surface_correction(old, new))
        .count()
}

fn is_surface_correction(old: &str, new: &str) -> bool {
    let old = old.to_lowercase();
    let new = new.to_lowercase();
    let letters = |text: &str| {
        text.chars()
            .filter(|c| !matches!(c, '\'' | '’'))
            .collect::<Vec<_>>()
    };
    let a = letters(&old);
    let b = letters(&new);
    if a == b {
        return true;
    }
    // A small change to a valid word can change its meaning. Exempt only a misspelling
    // corrected to a dictionary word, not pairs such as "good" and "food".
    let dictionary = FstDictionary::curated();
    !dictionary.contains_word_str(&old) && dictionary.contains_word_str(&new) && one_typo(&a, &b)
}

/// One insertion, deletion, substitution or adjacent transposition.
fn one_typo(a: &[char], b: &[char]) -> bool {
    let prefix = a.iter().zip(b).take_while(|(a, b)| a == b).count();
    let (a, b) = (&a[prefix..], &b[prefix..]);
    match (a.len(), b.len()) {
        (a_len, b_len) if a_len == b_len => {
            a.is_empty()
                || a[1..] == b[1..]
                || (a.len() >= 2 && a[0] == b[1] && a[1] == b[0] && a[2..] == b[2..])
        }
        (a_len, b_len) if a_len + 1 == b_len => a == &b[1..],
        (a_len, b_len) if a_len == b_len + 1 => &a[1..] == b,
        _ => false,
    }
}

/// True when the model's reason says that nothing was wrong ("No changes needed."),
/// although it changed the sentence. Such a change is a polish, not a fix.
pub fn says_no_error(why: &str) -> bool {
    SAYS_NO_ERROR.is_match(why)
}

/// A hunk that only adds or removes the comma before "and" or "or".
fn is_serial_comma(original: &[char], hunk: &Hunk) -> bool {
    let removed: String = original[hunk.start..hunk.end].iter().collect();
    let removed = removed.trim();
    let added = hunk.replacement.trim();
    let comma_only = (removed.is_empty() && added == ",") || (removed == "," && added.is_empty());
    let after: String = original[hunk.end..].iter().collect();

    comma_only && SERIAL_COMMA_CONTEXT.is_match(&after)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diff::to_hunks;

    fn check(original: &str, fixed: &str) -> Option<Rejection> {
        guard_fix(original, fixed, &to_hunks(original, fixed), 0.35)
    }

    #[test]
    fn accepts_a_normal_fix() {
        assert_eq!(
            check("She have three children.", "She has three children."),
            None
        );
    }

    #[test]
    fn rejects_a_negation_change() {
        assert_eq!(
            check("I don't like the new design.", "I like the new design."),
            Some(Rejection::Negation)
        );
    }

    #[test]
    fn accepts_a_contraction_that_keeps_the_negation() {
        assert_eq!(
            check("He don't like coffee.", "He doesn't like coffee."),
            None
        );
    }

    #[test]
    fn rejects_changed_numbers() {
        assert_eq!(
            check("We was there 3 times.", "We were there 4 times."),
            Some(Rejection::Numbers)
        );
    }

    #[test]
    fn rejects_changed_quotes() {
        assert_eq!(
            check(
                r#"He said "we was late" again."#,
                r#"He said "we were late" again."#
            ),
            Some(Rejection::Quotes)
        );
    }

    #[test]
    fn rejects_leaked_markdown() {
        assert_eq!(
            check("This are important.", "This is **important**."),
            Some(Rejection::Markdown)
        );
    }

    #[test]
    fn rejects_serial_comma_only() {
        assert_eq!(
            check(
                "We need eggs, milk and bread.",
                "We need eggs, milk, and bread."
            ),
            Some(Rejection::HarperStyle)
        );
    }

    #[test]
    fn rejects_a_rewrite() {
        assert_eq!(
            check(
                "The meeting was long and boring.",
                "The lengthy meeting bored everyone."
            ),
            Some(Rejection::EditRatio)
        );
    }

    #[test]
    fn counts_words_like_margin() {
        assert_eq!(count_words("I don't know, it's 2026!"), 5);
    }

    #[test]
    fn detects_no_error_reasons() {
        assert!(says_no_error("No changes needed."));
        assert!(says_no_error("The sentence is already correct."));
        assert!(!says_no_error("Plural subject takes a plural verb."));
    }

    #[test]
    fn several_small_typos_do_not_reject_the_whole_sentence() {
        assert_eq!(
            check(
                "As i tld you yusterday, ok?",
                "As I told you yesterday, ok?"
            ),
            None
        );
        assert_eq!(check("teh smal hous", "the small house"), None);
    }

    #[test]
    fn capitalization_and_punctuation_are_not_rewrites() {
        assert_eq!(
            check("i told alice yesterday", "I told Alice yesterday."),
            None
        );
    }

    #[test]
    fn misspelled_negative_contractions_keep_their_meaning() {
        for (old, new) in [
            ("dnt", "Don't"),
            ("dont", "don't"),
            ("didnt", "didn’t"),
            ("cant", "can't"),
        ] {
            assert_eq!(
                check(
                    &format!("I {old} mention it."),
                    &format!("I {new} mention it.")
                ),
                None
            );
        }
        assert_eq!(
            check(
                "dnt mention me in the chat!",
                "Don't mention me in the chat!"
            ),
            None
        );
    }

    #[test]
    fn malformed_negation_still_cannot_be_removed() {
        assert_eq!(
            check("I dnt like it.", "I like it."),
            Some(Rejection::Negation)
        );
        assert_eq!(
            check("I dont like it.", "I do like it."),
            Some(Rejection::Negation)
        );
    }

    #[test]
    fn real_negation_still_cannot_be_added() {
        assert_eq!(
            check("Mention me in the chat!", "Don't mention me in the chat!"),
            Some(Rejection::Negation)
        );
    }

    #[test]
    fn real_word_changes_still_count_toward_the_ratio() {
        assert_eq!(check("good food", "food good"), Some(Rejection::EditRatio));
        assert_eq!(
            check("he likes the old car", "she hates the new car"),
            Some(Rejection::EditRatio)
        );
        assert!(!is_surface_correction("kitten", "sitting"));
    }
}
