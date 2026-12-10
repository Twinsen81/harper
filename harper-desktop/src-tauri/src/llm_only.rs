//! PROTOTYPE: the experiment "LLM finds all errors" (EVA-196).
//!
//! In the LLM-only mode, Harper's rules (also the spell check) make no lints in the
//! highlighter. The underlines come only from the LLM check, all in one color, and a click on
//! an underline opens the "Fix all" preview of the text field at once (see
//! [`crate::fix_all::llm_only_fixes`]).
//!
//! The setting [`LlmSettings::llm_only`] turns the experiment on. Harper uses its rules as
//! before when the setting is off, when the LLM check is off, or when the last request to the
//! LLM server failed.
//!
//! The functions here do not use the UI or the Accessibility API.

use harper_core::linting::{Lint, Suggestion};
use harper_core::spell::{Dictionary, MutableDictionary};
use serde::Serialize;

use crate::config::LlmSettings;

/// Which checks make the lints of the highlighter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LintMode {
    /// Harper's rules, and the LLM check when it is on.
    Rules,
    /// Only the LLM check.
    LlmOnly,
}

/// The mode for `settings`. `llm_reachable` is `false` when the last request to the LLM server
/// failed.
pub fn lint_mode(settings: &LlmSettings, llm_reachable: bool) -> LintMode {
    if settings.llm_only && settings.check.enabled && llm_reachable {
        LintMode::LlmOnly
    } else {
        LintMode::Rules
    }
}

/// The line for the highlighter log when the mode changes from `previous` to `mode`, or `None`
/// when it does not change. `previous` is `None` before the first lint.
pub fn mode_change_message(
    previous: Option<LintMode>,
    mode: LintMode,
    settings: &LlmSettings,
    llm_reachable: bool,
) -> Option<&'static str> {
    if previous == Some(mode) {
        return None;
    }

    Some(match mode {
        LintMode::LlmOnly => "Lint mode: LLM only, Harper's rules are off",
        LintMode::Rules if !settings.llm_only => "Lint mode: Harper's rules",
        LintMode::Rules if !settings.check.enabled => {
            "Lint mode: Harper's rules, because the AI check is off"
        }
        LintMode::Rules if !llm_reachable => {
            "Lint mode: Harper's rules, because the LLM server cannot be reached"
        }
        LintMode::Rules => "Lint mode: Harper's rules",
    })
}

/// The longest text that the "Fix only" and "Add to dict" buttons show in full. With this
/// limit, the two widest labels fit side by side in the width of the preview (a test in
/// `fix_all_preview.rs` measures it).
const MAX_LABEL_CHARS: usize = 10;

/// The actions of the LLM-only popup for the clicked underline, below the preview.
#[derive(Debug, Clone, PartialEq)]
pub struct PopupActions {
    /// The fix of the clicked underline and the label of its button ("Fix only: flag").
    pub fix_this_only: Option<(Suggestion, String)>,
    /// The clicked word, for "Add to dictionary". Only a single word that the fix replaces.
    pub dictionary_word: Option<String>,
}

impl PopupActions {
    /// The label of the "Add to dictionary" button, with the word: "Add to dict: flg".
    pub fn dictionary_label(&self) -> Option<String> {
        self.dictionary_word.as_ref().map(|word| {
            let chars: Vec<char> = word.chars().collect();
            format!("Add to dict: {}", shortened(&chars))
        })
    }
}

/// The actions for the lint `lint` in the text `source_text`.
pub fn popup_actions(lint: &Lint, source_text: &str) -> PopupActions {
    let chars: Vec<char> = source_text.chars().collect();
    let problem_text: String = lint
        .span
        .try_get_content(&chars)
        .map(|content| content.iter().collect())
        .unwrap_or_default();
    let suggestion = lint.suggestions.first();

    PopupActions {
        fix_this_only: suggestion.map(|suggestion| {
            (
                suggestion.clone(),
                fix_this_only_label(suggestion, &problem_text),
            )
        }),
        dictionary_word: changed_word(lint, &problem_text),
    }
}

/// The word that the fix of `lint` replaces with one other word, or `None`. `problem_text` is
/// the text at the span of the lint. A replacement that contains the word (for example "book"
/// to "a book", an insertion next to the word) does not change the word.
fn changed_word(lint: &Lint, problem_text: &str) -> Option<String> {
    let word = problem_text.trim();
    let Some(Suggestion::ReplaceWith(replacement)) = lint.suggestions.first() else {
        return None;
    };
    let replacement: String = replacement.iter().collect();
    let replacement = replacement.trim();

    (is_single_word(word)
        && is_single_word(replacement)
        && replacement != word
        && replaces_word(replacement, word))
    .then(|| word.to_owned())
}

/// Whether `replacement` drops `word`: it does not contain the word (ignoring case).
fn replaces_word(replacement: &str, word: &str) -> bool {
    !replacement.to_lowercase().contains(&word.to_lowercase())
}

/// Whether `suggestion` keeps `word`, the text it applies to: it inserts text after the word or
/// replaces the word with text that contains it.
fn keeps_word(suggestion: &Suggestion, word: &str) -> bool {
    match suggestion {
        Suggestion::InsertAfter(_) => true,
        Suggestion::ReplaceWith(replacement) => {
            !replaces_word(&replacement.iter().collect::<String>(), word)
        }
        Suggestion::Remove => false,
    }
}

/// Removes the LLM lints whose fix changes or removes a word of the user dictionary in `text`.
/// Unlike [`crate::llm_worker::drop_user_dictionary_words`], a fix that keeps the word stays,
/// for example the insertion "need book" to "need a book" with "book" in the dictionary.
pub fn drop_dictionary_word_changes(
    llm_lints: Vec<Lint>,
    text: &str,
    user_dictionary: &MutableDictionary,
) -> Vec<Lint> {
    if llm_lints.is_empty() {
        return llm_lints;
    }

    let chars: Vec<char> = text.chars().collect();
    llm_lints
        .into_iter()
        .filter(|lint| {
            let Some(content) = lint.span.try_get_content(&chars) else {
                return true;
            };
            let content: String = content.iter().collect();
            let word = content.trim();
            word.is_empty()
                || !user_dictionary.contains_word_str(word)
                || lint
                    .suggestions
                    .first()
                    .is_some_and(|suggestion| keeps_word(suggestion, word))
        })
        .collect()
}

/// The label of the "Fix only" button, with the new text of the fix: "Fix only: flag".
fn fix_this_only_label(suggestion: &Suggestion, problem_text: &str) -> String {
    match suggestion {
        Suggestion::ReplaceWith(chars) if !chars.is_empty() => {
            format!("Fix only: {}", quoted_if_punctuation(&shortened(chars)))
        }
        Suggestion::InsertAfter(chars) if !chars.is_empty() => {
            format!("Fix only: add {}", quoted_if_punctuation(&shortened(chars)))
        }
        Suggestion::ReplaceWith(_) | Suggestion::InsertAfter(_) | Suggestion::Remove => {
            let problem_text: Vec<char> = problem_text.trim().chars().collect();
            format!(
                "Fix only: remove {}",
                quoted_if_punctuation(&shortened(&problem_text))
            )
        }
    }
}

/// `text` in quotes when it has no letters or digits (for example a comma), so that it can be
/// seen in the label.
fn quoted_if_punctuation(text: &str) -> String {
    if text.chars().any(char::is_alphanumeric) {
        text.to_owned()
    } else {
        format!("\"{text}\"")
    }
}

/// `chars` as a string, cut to [`MAX_LABEL_CHARS`] with "..." when it is longer.
fn shortened(chars: &[char]) -> String {
    if chars.len() <= MAX_LABEL_CHARS {
        chars.iter().collect()
    } else {
        chars[..MAX_LABEL_CHARS - 3]
            .iter()
            .chain(&['.', '.', '.'])
            .collect()
    }
}

/// Whether `text` is one word: letters and digits, with apostrophes and hyphens inside.
fn is_single_word(text: &str) -> bool {
    text.chars().any(char::is_alphanumeric)
        && text
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '\'' | '’' | '-'))
}

/// The line of the preview while the LLM checks other sentences of the text field, or `None`
/// when no sentence waits.
pub fn checking_label(waiting_sentences: usize) -> Option<String> {
    match waiting_sentences {
        0 => None,
        1 => Some("Checking 1 more sentence...".to_owned()),
        count => Some(format!("Checking {count} more sentences...")),
    }
}

#[cfg(test)]
mod tests {
    use harper_core::{DictWordMetadata, Span};

    use super::*;

    fn settings(llm_only: bool, enabled: bool) -> LlmSettings {
        let mut settings = LlmSettings {
            llm_only,
            ..LlmSettings::default()
        };
        settings.check.enabled = enabled;
        settings
    }

    #[test]
    fn llm_only_needs_the_setting_the_check_and_the_server() {
        assert_eq!(lint_mode(&settings(true, true), true), LintMode::LlmOnly);
        assert_eq!(lint_mode(&settings(false, true), true), LintMode::Rules);
        assert_eq!(lint_mode(&settings(true, false), true), LintMode::Rules);
        assert_eq!(lint_mode(&settings(true, true), false), LintMode::Rules);
    }

    #[test]
    fn default_settings_use_the_rules_until_the_check_is_on() {
        let mut settings = LlmSettings::default();
        assert_eq!(lint_mode(&settings, true), LintMode::Rules);

        settings.check.enabled = true;
        assert_eq!(lint_mode(&settings, true), LintMode::LlmOnly);
    }

    #[test]
    fn mode_change_is_logged_once_with_its_reason() {
        let on = settings(true, true);

        assert_eq!(
            mode_change_message(None, LintMode::LlmOnly, &on, true),
            Some("Lint mode: LLM only, Harper's rules are off")
        );
        assert_eq!(
            mode_change_message(Some(LintMode::LlmOnly), LintMode::LlmOnly, &on, true),
            None
        );
        assert_eq!(
            mode_change_message(Some(LintMode::LlmOnly), LintMode::Rules, &on, false),
            Some("Lint mode: Harper's rules, because the LLM server cannot be reached")
        );
        assert_eq!(
            mode_change_message(Some(LintMode::Rules), LintMode::Rules, &on, false),
            None
        );
        assert_eq!(
            mode_change_message(
                Some(LintMode::LlmOnly),
                LintMode::Rules,
                &settings(true, false),
                true
            ),
            Some("Lint mode: Harper's rules, because the AI check is off")
        );
        assert_eq!(
            mode_change_message(None, LintMode::Rules, &settings(false, true), true),
            Some("Lint mode: Harper's rules")
        );
    }

    fn lint(start: usize, end: usize, suggestion: Suggestion) -> Lint {
        Lint {
            span: Span::new(start, end),
            suggestions: vec![suggestion],
            ..Lint::default()
        }
    }

    fn replace(text: &str) -> Suggestion {
        Suggestion::ReplaceWith(text.chars().collect())
    }

    #[test]
    fn replaced_word_gets_both_actions() {
        let actions = popup_actions(&lint(6, 11, replace("your")), "Is it youre car?");

        assert_eq!(
            actions.fix_this_only,
            Some((replace("your"), "Fix only: your".to_owned()))
        );
        assert_eq!(actions.dictionary_word.as_deref(), Some("youre"));
    }

    #[test]
    fn several_words_cannot_go_to_the_dictionary() {
        let actions = popup_actions(&lint(10, 15, replace("went")), "Yesterday we go home.");
        assert_eq!(actions.dictionary_word, None);

        let actions = popup_actions(&lint(10, 15, replace("went to")), "Yesterday go to home.");
        assert_eq!(actions.dictionary_word, None);
    }

    #[test]
    fn inserted_or_removed_text_cannot_go_to_the_dictionary() {
        let insert = Suggestion::InsertAfter(vec![',']);
        let actions = popup_actions(&lint(0, 7, insert.clone()), "However we left.");
        assert_eq!(
            actions.fix_this_only,
            Some((insert, "Fix only: add \",\"".to_owned()))
        );
        assert_eq!(actions.dictionary_word, None);

        let actions = popup_actions(&lint(4, 8, Suggestion::Remove), "the the cat");
        assert_eq!(
            actions.fix_this_only,
            Some((Suggestion::Remove, "Fix only: remove the".to_owned()))
        );
        assert_eq!(actions.dictionary_word, None);
    }

    #[test]
    fn a_word_goes_to_the_dictionary_only_when_one_other_word_replaces_it() {
        let text = "need book now";

        let actions = popup_actions(&lint(5, 9, replace("a book")), text);
        assert_eq!(actions.dictionary_word, None);

        let actions = popup_actions(&lint(5, 9, replace("books")), text);
        assert_eq!(actions.dictionary_word, None);

        let actions = popup_actions(&lint(5, 9, replace("Book")), text);
        assert_eq!(actions.dictionary_word, None);

        let actions = popup_actions(&lint(5, 9, replace("")), text);
        assert_eq!(actions.dictionary_word, None);

        let actions = popup_actions(&lint(5, 9, replace("look")), text);
        assert_eq!(actions.dictionary_word.as_deref(), Some("book"));
    }

    fn dictionary(words: &[&str]) -> MutableDictionary {
        let mut dictionary = MutableDictionary::new();
        for word in words {
            dictionary.append_word_str(word, DictWordMetadata::default());
        }
        dictionary
    }

    #[test]
    fn dictionary_words_hide_only_the_fixes_that_change_them() {
        let text = "We need book from Kubernetis.";
        let user_dictionary = dictionary(&["book", "Kubernetis"]);
        let insertion = lint(8, 12, replace("a book"));
        let insert_after = lint(8, 12, Suggestion::InsertAfter(vec!['s']));
        let new_spelling = lint(18, 28, replace("Kubernetes"));
        let removal = lint(8, 12, Suggestion::Remove);
        let other_word = lint(3, 7, replace("needs"));

        let kept = drop_dictionary_word_changes(
            vec![
                insertion.clone(),
                insert_after.clone(),
                new_spelling,
                removal,
                other_word.clone(),
            ],
            text,
            &user_dictionary,
        );

        assert_eq!(kept, vec![insertion, insert_after, other_word]);
    }

    #[test]
    fn without_dictionary_words_every_lint_stays() {
        let text = "We need book from Kubernetis.";
        let lints = vec![
            lint(8, 12, replace("a book")),
            lint(18, 28, replace("Kubernetes")),
        ];

        let kept = drop_dictionary_word_changes(lints.clone(), text, &dictionary(&[]));

        assert_eq!(kept, lints);
    }

    #[test]
    fn words_with_apostrophes_and_hyphens_are_single_words() {
        let actions = popup_actions(&lint(0, 7, replace("e-mail")), "e-maill me");
        assert_eq!(actions.dictionary_word.as_deref(), Some("e-maill"));

        let actions = popup_actions(&lint(0, 5, replace("don't")), "dont' go");
        assert_eq!(actions.dictionary_word.as_deref(), Some("dont'"));

        let actions = popup_actions(&lint(0, 2, replace("x")), ", x");
        assert_eq!(actions.dictionary_word, None);
    }

    #[test]
    fn long_replacements_are_shortened_in_the_label() {
        let actions = popup_actions(
            &lint(0, 2, replace("a very long replacement text")),
            "ab cd",
        );

        assert_eq!(actions.fix_this_only.unwrap().1, "Fix only: a very ...");
    }

    #[test]
    fn the_dictionary_label_has_the_clicked_word() {
        let actions = popup_actions(&lint(0, 3, replace("flag")), "flg here");
        assert_eq!(
            actions.dictionary_label().as_deref(),
            Some("Add to dict: flg")
        );
        assert_eq!(actions.fix_this_only.unwrap().1, "Fix only: flag");

        let long = popup_actions(&lint(0, 14, replace("word")), "averylongwordx");
        assert_eq!(
            long.dictionary_label().as_deref(),
            Some("Add to dict: averylo...")
        );
        let none = popup_actions(&lint(0, 2, replace("a b")), "ab");
        assert_eq!(none.dictionary_label(), None);
    }

    #[test]
    fn lint_without_suggestions_has_no_actions() {
        let lint = Lint {
            span: Span::new(0, 3),
            ..Lint::default()
        };

        assert_eq!(
            popup_actions(&lint, "teh cat"),
            PopupActions {
                fix_this_only: None,
                dictionary_word: None,
            }
        );
    }

    #[test]
    fn checking_label_counts_the_waiting_sentences() {
        assert_eq!(checking_label(0), None);
        assert_eq!(
            checking_label(1).as_deref(),
            Some("Checking 1 more sentence...")
        );
        assert_eq!(
            checking_label(3).as_deref(),
            Some("Checking 3 more sentences...")
        );
    }
}
