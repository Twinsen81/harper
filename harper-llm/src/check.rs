//! The check pipeline without I/O: prepare a request for a batch of sentences,
//! then turn the answer into one [`Outcome`] per sentence.

use std::collections::HashSet;

use anyhow::Result;
use harper_core::Dialect;
use serde_json::Value;

use crate::LlmConfig;
use crate::diff::{Hunk, anchor_insertion, apply_hunks, to_hunks, tokenize};
use crate::guards::{Rejection, guard_fix, says_no_error};
use crate::mask::{Masked, mask, unmask};
use crate::prompt::{keep_words_note, request_body};
use crate::response::{Change, Fix, parse_fixes};

/// Optional phrasing changes use this kind in the existing response, never a second request.
pub const PROOFREADING_KIND: &str = "natural";

/// One suggested change inside a sentence. Offsets are `char`s, relative to the sentence.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct SentenceFix {
    pub start: usize,
    pub end: usize,
    pub replacement: String,
    /// "grammar", "word", "punctuation" or "clarity".
    pub kind: String,
    /// The model's short reason for this change. Empty when the model gave no reason that
    /// surely belongs to this change.
    pub why: String,
}

/// The result of the check for one sentence.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(tag = "result", content = "value", rename_all = "snake_case")]
pub enum Outcome {
    /// The model did not change the sentence.
    Correct,
    /// The model flagged the sentence but returned it unchanged (or changed only whitespace).
    /// The caller should ask once more for this sentence alone, with
    /// [`crate::prompt::ECHO_NOTE`], and treat a second echo as [`Outcome::Correct`].
    Echo,
    /// The model changed the sentence and the change passed all guards.
    Fixed(Vec<SentenceFix>),
    /// The model changed the sentence, but a guard rejected the change.
    Rejected(Rejection),
}

/// A request for one batch, and what is needed to read its answer.
#[derive(Debug, Clone)]
pub struct Prepared {
    pub sentences: Vec<String>,
    pub masked: Vec<Masked>,
    pub body: Value,
}

/// Masks the sentences and builds the request body.
/// `note` is added after the sentences (see [`crate::prompt::ECHO_NOTE`]), after the list of
/// the user dictionary words in the sentences (see [`crate::prompt::KEEP_WORDS_NOTE`]).
pub fn prepare(
    config: &LlmConfig,
    dialect: Dialect,
    sentences: Vec<String>,
    note: Option<&str>,
) -> Prepared {
    let masked: Vec<Masked> = sentences.iter().map(|sentence| mask(sentence)).collect();
    let masked_texts: Vec<String> = masked.iter().map(|m| m.text.clone()).collect();
    let user_words = sentences
        .iter()
        .flat_map(|sentence| config.user_words_in(sentence))
        .fold(Vec::new(), |mut words, word| {
            if !words.contains(&word) {
                words.push(word);
            }
            words
        });
    let notes: Vec<String> = keep_words_note(&user_words)
        .into_iter()
        .chain(note.map(str::to_owned))
        .collect();
    let notes = (!notes.is_empty()).then(|| notes.join("\n\n"));
    let body = request_body(config, dialect, &masked_texts, notes.as_deref());

    Prepared {
        sentences,
        masked,
        body,
    }
}

/// Reads a chat completions response body and returns one outcome per sentence,
/// in the order of [`Prepared::sentences`].
///
/// Unknown ids are ignored. If the model returns the same id twice, the first fix wins.
pub fn interpret(
    prepared: &Prepared,
    config: &LlmConfig,
    response_body: &str,
) -> Result<Vec<Outcome>> {
    let fixes = parse_fixes(response_body)?;
    let mut outcomes = vec![Outcome::Correct; prepared.sentences.len()];
    let mut seen = HashSet::new();

    // Grammar takes priority even when a model returns the same sentence in both modes.
    let mut fixes = fixes;
    for fix in &mut fixes {
        if fix.kind.eq_ignore_ascii_case(PROOFREADING_KIND) {
            fix.kind = PROOFREADING_KIND.to_owned();
        }
    }
    fixes.sort_by_key(|fix| fix.kind == PROOFREADING_KIND);
    for fix in fixes {
        if fix.kind == PROOFREADING_KIND && !config.proofreading {
            continue;
        }
        let Some(index) = fix.id.checked_sub(1).filter(|&i| i < outcomes.len()) else {
            continue;
        };
        if !seen.insert(index) {
            continue;
        }

        if fix.kind == PROOFREADING_KIND {
            let original = &prepared.sentences[index];
            if let Some(fixed) = unmask(&fix.text, &prepared.masked[index].originals) {
                let old_words = tokenize(original);
                let new_words = tokenize(&fixed);
                if config.user_words_in(original).iter().any(|word| {
                    old_words.iter().filter(|token| *token == word).count()
                        != new_words.iter().filter(|token| *token == word).count()
                }) {
                    outcomes[index] = Outcome::Rejected(Rejection::DictionaryWord);
                    continue;
                }
            }
        }

        outcomes[index] = evaluate(
            &prepared.sentences[index],
            &prepared.masked[index],
            &fix,
            config.max_edit_ratio,
        );
    }

    Ok(outcomes)
}

/// Checks one fix against its original sentence.
pub fn evaluate(original: &str, masked: &Masked, fix: &Fix, max_edit_ratio: f64) -> Outcome {
    let proofreading = fix.kind == PROOFREADING_KIND;
    let Some(fixed) = unmask(&fix.text, &masked.originals) else {
        return Outcome::Rejected(Rejection::Placeholders);
    };

    let hunks = to_hunks(original, &fixed);
    if hunks.is_empty() {
        return if proofreading || says_no_error(&fix.why) {
            Outcome::Correct
        } else {
            Outcome::Echo
        };
    }

    if proofreading {
        let chars: Vec<_> = original.chars().collect();
        let line_break = |c: &char| matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}');
        if hunks.iter().any(|hunk| {
            chars[hunk.start..hunk.end].iter().any(line_break)
                || hunk.replacement.chars().any(|c| line_break(&c))
        }) {
            return Outcome::Rejected(Rejection::LineBreak);
        }
    }

    if !proofreading && says_no_error(&fix.why) {
        return Outcome::Rejected(Rejection::SaysNoError);
    }
    let ratio = if proofreading {
        max_edit_ratio.max(0.6)
    } else {
        max_edit_ratio
    };
    if let Some(rejection) = guard_fix(original, &fixed, &hunks, ratio) {
        return Outcome::Rejected(rejection);
    }

    let changes: Vec<Change> = fix
        .changes
        .iter()
        .map(|change| Change {
            old: unmask_part(&change.old, &masked.originals),
            new: unmask_part(&change.new, &masked.originals),
            ..change.clone()
        })
        .collect();
    let mut fixes = explained_fixes(original, hunks, &changes, &fix.kind, fix.why.trim());
    if proofreading {
        let words = |s: &str| {
            tokenize(s)
                .into_iter()
                .filter(|word| word.chars().any(char::is_alphanumeric))
                .map(|word| word.to_lowercase())
                .collect::<Vec<_>>()
        };
        if words(original) == words(&fixed) {
            return Outcome::Correct;
        }
        for part in &mut fixes {
            part.kind = PROOFREADING_KIND.to_owned();
        }
    }

    if fixes.is_empty() {
        Outcome::Correct
    } else {
        Outcome::Fixed(fixes)
    }
}

/// The text after `fixes` (with offsets into `text`).
pub fn apply_fixes(text: &str, fixes: &[SentenceFix]) -> String {
    let hunks: Vec<Hunk> = fixes
        .iter()
        .map(|fix| Hunk {
            start: fix.start,
            end: fix.end,
            replacement: fix.replacement.clone(),
        })
        .collect();
    apply_hunks(text, &hunks)
}

/// Joins the fixes of two checks of one sentence: `first` are the fixes of `original`,
/// `second` the fixes of the sentence after `first`. Each fix of the result keeps the reason
/// of the change it comes from.
///
/// Returns `None` when the joined change does not pass the guards: then only `first` counts.
pub fn combine(
    original: &str,
    first: &[SentenceFix],
    second: &[SentenceFix],
    max_edit_ratio: f64,
) -> Option<Outcome> {
    let corrected = apply_fixes(original, first);
    let fixed = apply_fixes(&corrected, second);
    let hunks = to_hunks(original, &fixed);
    if hunks.is_empty() {
        return Some(Outcome::Correct);
    }
    if guard_fix(original, &fixed, &hunks, max_edit_ratio).is_some() {
        return None;
    }

    let as_changes = |text: &str, fixes: &[SentenceFix]| -> Vec<Change> {
        let chars: Vec<char> = text.chars().collect();
        fixes
            .iter()
            .filter(|fix| fix.end <= chars.len())
            .map(|fix| Change {
                old: chars[fix.start..fix.end].iter().collect(),
                new: fix.replacement.clone(),
                kind: fix.kind.clone(),
                why: fix.why.clone(),
            })
            .collect()
    };
    let changes = [as_changes(original, first), as_changes(&corrected, second)].concat();
    let kind = first
        .first()
        .map(|fix| fix.kind.as_str())
        .unwrap_or_default();
    let fixes = explained_fixes(original, hunks, &changes, kind, "");

    Some(if fixes.is_empty() {
        Outcome::Correct
    } else {
        Outcome::Fixed(fixes)
    })
}

/// Turns the diff hunks of `original` into fixes, each with the kind and the reason of the
/// change that it belongs to (see [`change_of`]). A hunk without a change gets `kind`, and
/// `why` only when it is the only hunk.
fn explained_fixes(
    original: &str,
    hunks: Vec<Hunk>,
    changes: &[Change],
    kind: &str,
    why: &str,
) -> Vec<SentenceFix> {
    let original_chars: Vec<char> = original.chars().collect();
    // The text that each hunk replaces before `anchor_insertion` adds a word to it: the
    // model's change does not always contain that word.
    let hunks: Vec<_> = hunks
        .into_iter()
        .map(|hunk| {
            let old: String = original_chars[hunk.start..hunk.end].iter().collect();
            let raw = (old, hunk.replacement.clone());
            (raw, anchor_insertion(original, hunk))
        })
        .filter(|(_, hunk)| hunk.start < hunk.end)
        .collect();
    let only_one = hunks.len() == 1;

    hunks
        .into_iter()
        .map(|((raw_old, raw_new), hunk)| {
            let old: String = original_chars[hunk.start..hunk.end].iter().collect();
            let change = change_of(&raw_old, &raw_new, changes)
                .or_else(|| change_of(&old, &hunk.replacement, changes));
            let (kind, why) = match change {
                Some(change) => (
                    non_empty_or(&change.kind, kind),
                    non_empty_or(change.why.trim(), why),
                ),
                // The reason of the sentence surely belongs to its only change. With more
                // changes, it can be the reason of another change.
                None if only_one => (kind.to_owned(), why.to_owned()),
                None => (kind.to_owned(), String::new()),
            };
            SentenceFix {
                start: hunk.start,
                end: hunk.end,
                replacement: hunk.replacement,
                kind,
                why,
            }
        })
        .collect()
}

fn non_empty_or(value: &str, fallback: &str) -> String {
    if value.is_empty() { fallback } else { value }.to_owned()
}

/// Replaces the placeholders in a part of a masked sentence. Unlike [`unmask`], the part
/// does not need to have all placeholders.
fn unmask_part(text: &str, originals: &[String]) -> String {
    originals
        .iter()
        .enumerate()
        .fold(text.to_owned(), |text, (i, original)| {
            text.replace(&format!("⟦{i}⟧"), original)
        })
}

/// The change of the model that a diff hunk belongs to: the hunk replaces `old` with `new`.
///
/// A change matches when its old words contain the old words of the hunk, and its new words
/// contain the new words of the hunk (whole tokens, case ignored). One change can cover
/// several hunks, for example a moved phrase. An exact match wins, then the shortest change.
pub fn change_of<'a>(old: &str, new: &str, changes: &'a [Change]) -> Option<&'a Change> {
    let words = |text: &str| -> Vec<String> {
        tokenize(text)
            .into_iter()
            .filter(|token| !token.trim().is_empty())
            .map(|token| token.to_lowercase())
            .collect()
    };
    let contains = |outer: &[String], inner: &[String]| {
        inner.is_empty() || outer.windows(inner.len()).any(|window| window == inner)
    };
    let (old, new) = (words(old), words(new));
    if old.is_empty() && new.is_empty() {
        return None;
    }

    let candidates: Vec<(&Change, Vec<String>, Vec<String>)> = changes
        .iter()
        .map(|change| (change, words(&change.old), words(&change.new)))
        .filter(|(_, change_old, change_new)| {
            contains(change_old, &old) && contains(change_new, &new)
        })
        .collect();

    candidates
        .iter()
        .find(|(_, change_old, change_new)| *change_old == old && *change_new == new)
        .or_else(|| {
            candidates
                .iter()
                .min_by_key(|(_, change_old, change_new)| change_old.len() + change_new.len())
        })
        .map(|(change, _, _)| *change)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::diff::{Hunk, apply_hunks};

    fn completion(fixes: Value) -> String {
        json!({ "choices": [{ "message": { "content": json!({ "fixes": fixes }).to_string() } }] })
            .to_string()
    }

    fn apply(sentence: &str, outcome: &Outcome) -> String {
        match outcome {
            Outcome::Fixed(fixes) => apply_hunks(
                sentence,
                &fixes
                    .iter()
                    .map(|f| Hunk {
                        start: f.start,
                        end: f.end,
                        replacement: f.replacement.clone(),
                    })
                    .collect::<Vec<_>>(),
            ),
            _ => sentence.to_owned(),
        }
    }

    /// The reasons of the fixes of `sentence` for one model fix.
    fn reasons(sentence: &str, fix: Value) -> Vec<(String, String, String)> {
        let fix: Fix = serde_json::from_value(fix).unwrap();
        let Outcome::Fixed(fixes) = evaluate(sentence, &mask(sentence), &fix, 1.0) else {
            panic!("not fixed");
        };
        let chars: Vec<char> = sentence.chars().collect();
        fixes
            .into_iter()
            .map(|f| (chars[f.start..f.end].iter().collect(), f.kind, f.why))
            .collect()
    }

    #[test]
    fn each_fix_gets_the_reason_of_its_own_change() {
        // The case from the suggestion log: the reason of the spelling fix was shown on the
        // two fixes of the moved phrase too.
        let sentence = "run a few times the tests job on the pr to ensure no flackiness.";
        let fix = json!({
            "id": 1,
            "text": "run the tests job a few times on the pr to ensure no flakiness.",
            "kind": "word",
            "why": "Corrected 'flackiness' to 'flakiness'.",
            "changes": [
                { "old": "run a few times the tests job", "new": "run the tests job a few times", "kind": "clarity", "why": "Better word order." },
                { "old": "flackiness", "new": "flakiness", "kind": "word", "why": "Spelling." },
            ],
        });

        let reasons = reasons(sentence, fix);

        assert_eq!(reasons.len(), 3);
        assert_eq!(reasons[0].1, "clarity");
        assert_eq!(reasons[0].2, "Better word order.");
        assert_eq!(reasons[1].1, "clarity");
        assert_eq!(reasons[1].2, "Better word order.");
        assert_eq!(
            reasons[2],
            (
                "flackiness".to_owned(),
                "word".to_owned(),
                "Spelling.".to_owned()
            )
        );
    }

    #[test]
    fn without_changes_only_a_single_fix_gets_the_reason_of_the_sentence() {
        let single = reasons(
            "She go home.",
            json!({ "id": 1, "text": "She goes home.", "kind": "grammar", "why": "Agreement." }),
        );
        assert_eq!(single[0].2, "Agreement.");

        let two = reasons(
            "She go home and teh cat sleeps.",
            json!({ "id": 1, "text": "She goes home and the cat sleeps.", "kind": "grammar", "why": "Agreement." }),
        );
        assert_eq!(two.len(), 2);
        assert!(
            two.iter()
                .all(|(_, kind, why)| kind == "grammar" && why.is_empty())
        );
    }

    #[test]
    fn a_change_matches_whole_words_only() {
        let change = |old: &str, new: &str| Change {
            old: old.to_owned(),
            new: new.to_owned(),
            kind: String::new(),
            why: format!("{old} -> {new}"),
        };
        let changes = [
            change("flackiness", "flakiness"),
            change("need book", "need a book"),
        ];

        // "a" is inside "flackiness", but not a word of it.
        assert_eq!(change_of("book", "a book", &changes), Some(&changes[1]));
        assert_eq!(change_of("a", "", &changes), None);
        assert_eq!(
            change_of("Flackiness", "flakiness", &changes),
            Some(&changes[0])
        );
        // An exact match wins over a longer change that also contains the hunk.
        let changes = [
            change("we was ready", "we were ready"),
            change("was", "were"),
        ];
        assert_eq!(change_of("was", "were", &changes), Some(&changes[1]));
    }

    #[test]
    fn placeholders_in_a_change_are_replaced() {
        let reasons = reasons(
            "Run `pnpm test` befor you push.",
            json!({
                "id": 1,
                "text": "Run ⟦0⟧ before you push.",
                "kind": "word",
                "why": "Spelling.",
                "changes": [{ "old": "⟦0⟧ befor", "new": "⟦0⟧ before", "kind": "word", "why": "Spelling of before." }],
            }),
        );
        assert_eq!(reasons[0].2, "Spelling of before.");
    }

    #[test]
    fn combine_keeps_the_reasons_of_both_checks() {
        let fix = |start, end, replacement: &str, why: &str| SentenceFix {
            start,
            end,
            replacement: replacement.to_owned(),
            kind: "grammar".to_owned(),
            why: why.to_owned(),
        };
        let original = "We was ready and she go home.";
        let first = [fix(3, 6, "were", "Plural subject.")];
        // Offsets in "We were ready and she go home."
        let second = [fix(22, 24, "went", "Past tense.")];

        let Some(Outcome::Fixed(fixes)) = combine(original, &first, &second, 0.35) else {
            panic!();
        };

        assert_eq!(
            apply_fixes(original, &fixes),
            "We were ready and she went home."
        );
        let reasons: Vec<&str> = fixes.iter().map(|fix| fix.why.as_str()).collect();
        assert_eq!(reasons, ["Plural subject.", "Past tense."]);
    }

    #[test]
    fn combine_rejects_a_joined_change_that_is_too_large() {
        let fix = |start, end, replacement: &str| SentenceFix {
            start,
            end,
            replacement: replacement.to_owned(),
            kind: "grammar".to_owned(),
            why: String::new(),
        };
        let original = "One two three four five six.";
        let first = [fix(0, 3, "Uno")];
        let second = [fix(4, 13, "dos tres"), fix(14, 18, "cuatro")];

        assert_eq!(combine(original, &first, &second, 0.35), None);
    }

    #[test]
    fn prepare_names_the_user_dictionary_words_of_the_batch() {
        let config = LlmConfig {
            user_words: std::sync::Arc::new(["flg".to_owned(), "notr".to_owned()].into()),
            ..LlmConfig::default()
        };
        let prepared = prepare(
            &config,
            Dialect::American,
            vec!["Add the flg now.".to_owned(), "No words here.".to_owned()],
            Some(crate::prompt::ECHO_NOTE),
        );

        let user = prepared.body["messages"][1]["content"].as_str().unwrap();
        assert_eq!(
            user,
            format!(
                "<s id=\"1\">Add the flg now.</s>\n<s id=\"2\">No words here.</s>\n\nThese words are correct; keep them unchanged: flg.\n\n{}",
                crate::prompt::ECHO_NOTE
            )
        );

        let without = prepare(
            &config,
            Dialect::American,
            vec!["No words.".to_owned()],
            None,
        );
        let user = without.body["messages"][1]["content"].as_str().unwrap();
        assert_eq!(user, "<s id=\"1\">No words.</s>");
    }

    #[test]
    fn prepare_masks_protected_spans() {
        let prepared = prepare(
            &LlmConfig::default(),
            Dialect::American,
            vec!["Run `cargo test` before you push.".to_owned()],
            None,
        );

        let user = prepared.body["messages"][1]["content"].as_str().unwrap();
        assert_eq!(user, "<s id=\"1\">Run ⟦0⟧ before you push.</s>");
    }

    #[test]
    fn optional_phrasing_uses_the_same_answer_but_is_ignored_when_off() {
        let sentence = "We made a party for her birthday.";
        let mut config = LlmConfig::default();
        let prepared = prepare(&config, Dialect::American, vec![sentence.to_owned()], None);
        let response = completion(
            json!([{"id":1,"text":"We threw a party for her birthday.","kind":"natural","why":"More natural collocation."}]),
        );
        assert_eq!(
            interpret(&prepared, &config, &response).unwrap(),
            [Outcome::Correct]
        );
        config.proofreading = true;
        let outcomes = interpret(&prepared, &config, &response).unwrap();
        assert_eq!(
            apply(sentence, &outcomes[0]),
            "We threw a party for her birthday."
        );
        assert!(
            matches!(&outcomes[0], Outcome::Fixed(fixes) if fixes.iter().all(|fix| fix.kind == PROOFREADING_KIND))
        );
    }

    #[test]
    fn grammar_wins_if_a_model_also_returns_a_style_change_for_the_same_sentence() {
        let config = LlmConfig {
            proofreading: true,
            ..LlmConfig::default()
        };
        let sentence = "She go to the office.";
        let prepared = prepare(&config, Dialect::American, vec![sentence.to_owned()], None);
        let response = completion(json!([
            {"id":1,"text":"She walks to the office.","kind":"natural"},
            {"id":1,"text":"She goes to the office.","kind":"grammar"}
        ]));
        let result = interpret(&prepared, &config, &response).unwrap();
        assert_eq!(apply(sentence, &result[0]), "She goes to the office.");
    }

    #[test]
    fn phrasing_guards_preserve_dictionary_words_numbers_negation_and_code() {
        let config = LlmConfig {
            proofreading: true,
            user_words: std::sync::Arc::new(["flg".to_owned()].into()),
            ..LlmConfig::default()
        };
        for (old, new, rejection) in [
            (
                "We made a flg for the party.",
                "We made a flag for the party.",
                Rejection::DictionaryWord,
            ),
            (
                "We made 2 photos of the building.",
                "We took 3 photos of the building.",
                Rejection::Numbers,
            ),
            (
                "We did not make a party.",
                "We threw a party.",
                Rejection::Negation,
            ),
            (
                "We made a party with `flg`.",
                "We threw a party with flg.",
                Rejection::Placeholders,
            ),
        ] {
            let prepared = prepare(&config, Dialect::American, vec![old.to_owned()], None);
            let response = completion(json!([{"id":1,"text":new,"kind":"natural"}]));
            assert_eq!(
                interpret(&prepared, &config, &response).unwrap(),
                [Outcome::Rejected(rejection)],
                "{old}"
            );
        }
    }

    #[test]
    fn optional_phrasing_never_reports_punctuation_or_capitalization_polish() {
        let config = LlmConfig {
            proofreading: true,
            ..LlmConfig::default()
        };
        for (old, new) in [
            ("We can meet tomorrow", "We can meet tomorrow."),
            ("we can meet tomorrow.", "We can meet tomorrow."),
        ] {
            let prepared = prepare(&config, Dialect::American, vec![old.to_owned()], None);
            let response = completion(json!([{"id":1,"text":new,"kind":"natural"}]));
            assert_eq!(
                interpret(&prepared, &config, &response).unwrap(),
                [Outcome::Correct]
            );
        }
    }

    #[test]
    fn interpret_maps_fixes_to_sentences() {
        let config = LlmConfig::default();
        let prepared = prepare(
            &config,
            Dialect::American,
            vec![
                "The site are down, see `status.md`.".to_owned(),
                "This one is fine.".to_owned(),
                "Yesterday I go home.".to_owned(),
            ],
            None,
        );
        let body = completion(json!([
            { "id": 3, "text": "Yesterday I went home.", "kind": "grammar", "why": "Past tense." },
            { "id": 1, "text": "The site is down, see ⟦0⟧.", "kind": "grammar", "why": "Agreement." },
            { "id": 1, "text": "Ignored second fix.", "kind": "grammar", "why": "" },
            { "id": 9, "text": "Unknown id.", "kind": "grammar", "why": "" },
        ]));

        let outcomes = interpret(&prepared, &config, &body).unwrap();

        assert_eq!(
            apply(&prepared.sentences[0], &outcomes[0]),
            "The site is down, see `status.md`."
        );
        assert_eq!(outcomes[1], Outcome::Correct);
        assert_eq!(
            apply(&prepared.sentences[2], &outcomes[2]),
            "Yesterday I went home."
        );
        assert_eq!(
            outcomes[2],
            Outcome::Fixed(vec![SentenceFix {
                start: 12,
                end: 14,
                replacement: "went".to_owned(),
                kind: "grammar".to_owned(),
                why: "Past tense.".to_owned(),
            }])
        );
    }

    #[test]
    fn damaged_placeholders_are_rejected() {
        let config = LlmConfig::default();
        let prepared = prepare(
            &config,
            Dialect::American,
            vec!["See https://x.dev now, it are good.".to_owned()],
            None,
        );
        let body = completion(
            json!([{ "id": 1, "text": "See the site now, it is good.", "kind": "grammar", "why": "" }]),
        );

        assert_eq!(
            interpret(&prepared, &config, &body).unwrap(),
            vec![Outcome::Rejected(Rejection::Placeholders)]
        );
    }

    #[test]
    fn echo_and_no_error_reasons() {
        let config = LlmConfig::default();
        let prepared = prepare(
            &config,
            Dialect::American,
            vec!["It is fine.".to_owned(), "It was good enough.".to_owned()],
            None,
        );
        let body = completion(json!([
            { "id": 1, "text": "It is  fine.", "kind": "grammar", "why": "Fixed." },
            { "id": 2, "text": "It was quite good.", "kind": "clarity", "why": "No changes needed." },
        ]));

        assert_eq!(
            interpret(&prepared, &config, &body).unwrap(),
            vec![Outcome::Echo, Outcome::Rejected(Rejection::SaysNoError)]
        );
    }

    #[test]
    fn unchanged_sentence_with_a_no_error_reason_is_correct() {
        let config = LlmConfig::default();
        let prepared = prepare(
            &config,
            Dialect::American,
            vec!["It is fine.".to_owned()],
            None,
        );
        let body = completion(
            json!([{ "id": 1, "text": "It is fine.", "kind": "grammar", "why": "The sentence is correct." }]),
        );

        assert_eq!(
            interpret(&prepared, &config, &body).unwrap(),
            vec![Outcome::Correct]
        );
    }
}
