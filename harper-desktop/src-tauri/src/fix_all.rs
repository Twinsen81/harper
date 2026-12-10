//! PROTOTYPE: the pure logic of the "Fix all" action of the suggestion popup.
//!
//! "Fix all" fixes every visible error of one text field:
//! - For each LLM sentence with a visible error, all LLM fixes of that sentence are applied,
//!   also the fixes that [`crate::llm_worker::merge_llm_lints`] hides because a Harper lint
//!   overlaps them.
//! - A visible lint that no LLM fix covers is applied only when it has exactly one suggestion.
//! - When the AI check is off or not available, only the Harper lints with exactly one
//!   suggestion are applied.
//! - When a fix overlaps another fix, the LLM fix wins. Between two other lints, the lint with
//!   the lower priority value wins, then the earlier one.
//!
//! The chosen fixes are combined into one edit per line, so that one Undo in most apps reverts
//! a line. An edit never contains a line break: the keyboard write path types the replacement,
//! and a typed line break can send the message in a chat app.
//!
//! Before anything is written, the popup shows a preview of the edits (see [`preview`]): each
//! changed sentence in full, with the removed and the inserted text marked.
//!
//! The functions here do not use the UI or the Accessibility API.

use harper_core::Span;
use harper_core::linting::{Lint, Suggestion};
use harper_llm::LLM_ORIGIN_TAG;

use crate::suggestion_log::sentence_around;

/// A lint that the overlay shows in the text field, with the name of its rule.
#[derive(Debug, Clone, PartialEq)]
pub struct VisibleLint {
    pub rule_name: String,
    pub lint: Lint,
}

/// A sentence that the LLM check sends, and whether its result is in the cache.
#[derive(Debug, Clone, PartialEq)]
pub struct LlmSentence {
    pub span: Span<char>,
    pub text: String,
    pub checked: bool,
}

/// What the LLM check knows about the text.
#[derive(Debug, Clone, PartialEq)]
pub enum LlmState {
    /// The AI check is off, or the model is not available.
    Unavailable,
    /// The sentences of the text (see [`harper_llm::sentences`]) and all LLM lints of the
    /// checked sentences, before [`crate::llm_worker::merge_llm_lints`].
    Available {
        sentences: Vec<LlmSentence>,
        lints: Vec<Lint>,
    },
}

/// Replaces the characters in `span` with `text`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextEdit {
    pub span: Span<char>,
    pub text: String,
}

/// The edit of one line: the range from the first to the last fix of the line, with all its
/// fixes applied. `parts` are the single fixes, for editors that cannot take the combined edit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineEdit {
    pub combined: TextEdit,
    pub parts: Vec<TextEdit>,
}

/// The result of [`choose_fixes`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Choice {
    /// These sentences have a visible error and the LLM has not checked them yet.
    Wait(Vec<String>),
    /// The fixes to apply, sorted by position, without overlaps.
    Ready(Vec<TextEdit>),
}

/// Chooses the fixes for the visible lints of `text`. See the module documentation.
///
/// A visible error outside every LLM sentence (for example a short sentence or a code block)
/// follows the rule for lints that no LLM fix covers. A fix whose replaced text or new text has
/// a line break is not applied.
pub fn choose_fixes(text: &str, visible: &[VisibleLint], llm: &LlmState) -> Choice {
    let candidates: Vec<Candidate> = match llm {
        LlmState::Unavailable => visible
            .iter()
            .filter(|visible| visible.rule_name != LLM_ORIGIN_TAG)
            .filter_map(|visible| Candidate::single_suggestion(&visible.lint, false))
            .collect(),
        LlmState::Available { sentences, lints } => {
            let with_error: Vec<&LlmSentence> = sentences
                .iter()
                .filter(|sentence| {
                    visible
                        .iter()
                        .any(|visible| touches(sentence.span, visible.lint.span))
                })
                .collect();

            let missing = with_error.iter().filter(|sentence| !sentence.checked).fold(
                Vec::new(),
                |mut missing: Vec<String>, sentence| {
                    if !missing.contains(&sentence.text) {
                        missing.push(sentence.text.clone());
                    }
                    missing
                },
            );
            if !missing.is_empty() {
                return Choice::Wait(missing);
            }

            let llm_fixes = lints
                .iter()
                .filter(|lint| {
                    with_error
                        .iter()
                        .any(|sentence| contains(sentence.span, lint.span))
                })
                .filter_map(|lint| Candidate::single_suggestion(lint, true));
            let other_fixes = visible
                .iter()
                .filter_map(|visible| Candidate::single_suggestion(&visible.lint, false));

            llm_fixes.chain(other_fixes).collect()
        }
    };

    Choice::Ready(resolve_overlaps(text, candidates))
}

/// PROTOTYPE: the fixes of the popup in the LLM-only mode (see [`crate::llm_only`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LlmOnlyFixes {
    /// All fixes of the checked sentences, sorted by position, without overlaps.
    pub fixes: Vec<TextEdit>,
    /// The sentences that the LLM has not checked yet.
    pub missing: Vec<String>,
}

/// PROTOTYPE: the edits of the popup in the LLM-only mode, and the number of sentences that
/// the LLM still checks.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LlmOnlyEdits {
    pub edits: Vec<LineEdit>,
    pub checking: usize,
}

/// PROTOTYPE: chooses the fixes of the popup in the LLM-only mode. Unlike [`choose_fixes`], it
/// does not wait for the sentences that the LLM has not checked yet: it takes the fixes that
/// are ready and returns the other sentences in [`LlmOnlyFixes::missing`].
///
/// The fixes are all LLM fixes with exactly one suggestion: the LLM lints of `llm` and the
/// visible LLM lints. When the LLM is not available, only the visible LLM lints are fixed.
pub fn llm_only_fixes(text: &str, visible: &[VisibleLint], llm: &LlmState) -> LlmOnlyFixes {
    let visible = visible
        .iter()
        .filter(|visible| visible.rule_name == LLM_ORIGIN_TAG)
        .map(|visible| &visible.lint);
    let (lints, missing): (Vec<&Lint>, Vec<String>) = match llm {
        LlmState::Unavailable => (visible.collect(), Vec::new()),
        LlmState::Available { sentences, lints } => (
            lints.iter().chain(visible).collect(),
            sentences.iter().filter(|sentence| !sentence.checked).fold(
                Vec::new(),
                |mut missing, sentence| {
                    if !missing.contains(&sentence.text) {
                        missing.push(sentence.text.clone());
                    }
                    missing
                },
            ),
        ),
    };
    let candidates = lints
        .into_iter()
        .filter_map(|lint| Candidate::single_suggestion(lint, true))
        .collect();

    LlmOnlyFixes {
        fixes: resolve_overlaps(text, candidates),
        missing,
    }
}

/// Combines the sorted fixes of each line into one edit. The text between two fixes of a line
/// is kept in the combined replacement.
pub fn line_edits(text: &str, fixes: &[TextEdit]) -> Vec<LineEdit> {
    let chars: Vec<char> = text.chars().collect();

    let lines = fixes
        .iter()
        .fold(Vec::new(), |mut lines: Vec<Vec<TextEdit>>, fix| {
            let same_line = lines
                .last()
                .and_then(|line| line.last())
                .is_some_and(|last| {
                    !chars[last.span.end..fix.span.start]
                        .iter()
                        .copied()
                        .any(is_line_break)
                });
            if same_line {
                lines.last_mut().unwrap().push(fix.clone());
            } else {
                lines.push(vec![fix.clone()]);
            }
            lines
        });

    lines
        .into_iter()
        .map(|parts| {
            let span = Span::new(parts[0].span.start, parts[parts.len() - 1].span.end);
            let (mut combined, cursor) = parts.iter().fold(
                (String::new(), span.start),
                |(mut combined, cursor), part| {
                    combined.extend(&chars[cursor..part.span.start]);
                    combined.push_str(&part.text);
                    (combined, part.span.end)
                },
            );
            combined.extend(&chars[cursor..span.end]);

            LineEdit {
                combined: TextEdit {
                    span,
                    text: combined,
                },
                parts,
            }
        })
        .collect()
}

/// Applies one edit to `text`.
pub fn apply_edit(text: &str, edit: &TextEdit) -> String {
    let chars: Vec<char> = text.chars().collect();

    chars[..edit.span.start]
        .iter()
        .copied()
        .chain(edit.text.chars())
        .chain(chars[edit.span.end..].iter().copied())
        .collect()
}

/// One part of a sentence in the "Fix all" preview.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreviewPart {
    /// Text that the edits keep.
    Same(String),
    /// Text that the edits remove.
    Removed(String),
    /// Text that the edits insert.
    Inserted(String),
}

/// The changed sentences of `text` with the changes of `edits` marked, in text order.
///
/// `edits` are the line edits of [`line_edits`]: the preview uses their single fixes, which
/// give the same text as the combined edits. A sentence is shown in full (see
/// [`sentence_around`]); sentences without a change are not shown. Fixes whose sentences overlap
/// share one entry. Removed and inserted text is reduced to the words that change: a fix that
/// replaces "However" with "However," shows only the inserted comma.
pub fn preview(text: &str, edits: &[LineEdit]) -> Vec<Vec<PreviewPart>> {
    let chars: Vec<char> = text.chars().collect();
    // The fixes are sorted and do not overlap. A fix that breaks this is left out, so that the
    // preview never panics.
    let fixes = edits.iter().flat_map(|edit| &edit.parts).fold(
        Vec::new(),
        |mut fixes: Vec<&TextEdit>, fix| {
            let in_order = fixes
                .last()
                .is_none_or(|last| last.span.end <= fix.span.start);
            if in_order && fix.span.start <= fix.span.end && fix.span.end <= chars.len() {
                fixes.push(fix);
            }
            fixes
        },
    );

    let sentences = fixes.into_iter().fold(
        Vec::new(),
        |mut sentences: Vec<(Span<char>, Vec<&TextEdit>)>, fix| {
            let sentence = sentence_around(&chars, fix.span);
            match sentences.last_mut() {
                Some((span, fixes)) if sentence.start < span.end || sentence == *span => {
                    span.end = span.end.max(sentence.end);
                    fixes.push(fix);
                }
                _ => sentences.push((sentence, vec![fix])),
            }
            sentences
        },
    );

    sentences
        .into_iter()
        .map(|(span, fixes)| {
            let (mut parts, cursor) =
                fixes
                    .into_iter()
                    .fold((Vec::new(), span.start), |(mut parts, cursor), fix| {
                        let same = chars[cursor..fix.span.start].iter().collect();
                        push_part(&mut parts, PreviewPart::Same(same));
                        for part in changed_parts(&chars[fix.span.start..fix.span.end], &fix.text) {
                            push_part(&mut parts, part);
                        }
                        (parts, fix.span.end)
                    });
            push_part(
                &mut parts,
                PreviewPart::Same(chars[cursor..span.end].iter().collect()),
            );
            parts
        })
        .collect()
}

/// The parts of one fix that replaces `old` with `new`: the words at the start and at the end
/// that both texts have stay [`PreviewPart::Same`].
fn changed_parts(old: &[char], new: &str) -> [PreviewPart; 4] {
    let new: Vec<char> = new.chars().collect();
    let start = common_word_start(old, &new);
    let reversed = |chars: &[char]| chars[start..].iter().rev().copied().collect::<Vec<char>>();
    let end = common_word_start(&reversed(old), &reversed(&new));
    let text = |chars: &[char]| chars.iter().collect::<String>();

    [
        PreviewPart::Same(text(&old[..start])),
        PreviewPart::Removed(text(&old[start..old.len() - end])),
        PreviewPart::Inserted(text(&new[start..new.len() - end])),
        PreviewPart::Same(text(&old[old.len() - end..])),
    ]
}

/// The length of the longest common start of `a` and `b` that ends between two words in both,
/// so that a changed word is shown whole.
fn common_word_start(a: &[char], b: &[char]) -> usize {
    let common = a.iter().zip(b).take_while(|(a, b)| a == b).count();

    (0..=common)
        .rev()
        .find(|&len| is_word_boundary(a, len) && is_word_boundary(b, len))
        .unwrap_or(0)
}

/// Whether the position `index` of `chars` is not inside a word.
fn is_word_boundary(chars: &[char], index: usize) -> bool {
    index == 0
        || index == chars.len()
        || !(chars[index - 1].is_alphanumeric() && chars[index].is_alphanumeric())
}

/// Adds `part` to `parts`. An empty part is dropped, and a part of the same kind as the last
/// part is joined to it.
fn push_part(parts: &mut Vec<PreviewPart>, part: PreviewPart) {
    let text = match &part {
        PreviewPart::Same(text) | PreviewPart::Removed(text) | PreviewPart::Inserted(text) => text,
    };
    if text.is_empty() {
        return;
    }

    match (parts.last_mut(), part) {
        (Some(PreviewPart::Same(last)), PreviewPart::Same(text))
        | (Some(PreviewPart::Removed(last)), PreviewPart::Removed(text))
        | (Some(PreviewPart::Inserted(last)), PreviewPart::Inserted(text)) => last.push_str(&text),
        (_, part) => parts.push(part),
    }
}

/// A possible fix and its rank: lower ranks win when two fixes overlap.
struct Candidate {
    /// The span of the lint. An `InsertAfter` edit is empty at its end, but it fixes this text.
    lint_span: Span<char>,
    edit: TextEdit,
    /// `false` for LLM fixes, so they sort first. Then the lint priority, then the position.
    rank: (bool, u8, usize, usize),
}

impl Candidate {
    /// The fix of a lint with exactly one suggestion.
    fn single_suggestion(lint: &Lint, is_llm: bool) -> Option<Self> {
        let [suggestion] = lint.suggestions.as_slice() else {
            return None;
        };
        let edit = suggestion_edit(lint.span, suggestion);
        let rank = (!is_llm, lint.priority, edit.span.start, edit.span.end);

        Some(Self {
            lint_span: lint.span,
            edit,
            rank,
        })
    }

    /// Whether the two candidates fix the same text: their lints overlap (like the display
    /// merge in [`crate::llm_worker::merge_llm_lints`]) or their edits change the same text.
    fn conflicts_with(&self, other: &Self) -> bool {
        self.lint_span.overlaps_with(other.lint_span) || conflicts(self.edit.span, other.edit.span)
    }
}

/// The edit that `suggestion` makes on the lint at `span`.
pub fn suggestion_edit(span: Span<char>, suggestion: &Suggestion) -> TextEdit {
    match suggestion {
        Suggestion::ReplaceWith(text) => TextEdit {
            span,
            text: text.iter().collect(),
        },
        Suggestion::Remove => TextEdit {
            span,
            text: String::new(),
        },
        Suggestion::InsertAfter(text) => TextEdit {
            span: Span::new(span.end, span.end),
            text: text.iter().collect(),
        },
    }
}

/// Keeps the best candidate of each group of overlapping candidates and returns the kept edits
/// sorted by position. Identical edits (for example a visible LLM lint and the same lint from
/// the LLM list) overlap, so they are applied once.
fn resolve_overlaps(text: &str, mut candidates: Vec<Candidate>) -> Vec<TextEdit> {
    let chars: Vec<char> = text.chars().collect();
    candidates.sort_by_key(|candidate| candidate.rank);

    let mut kept: Vec<TextEdit> = candidates
        .into_iter()
        .filter(|candidate| is_safe(&chars, &candidate.edit))
        .fold(Vec::new(), |mut kept: Vec<Candidate>, candidate| {
            if !kept.iter().any(|other| other.conflicts_with(&candidate)) {
                kept.push(candidate);
            }
            kept
        })
        .into_iter()
        .map(|candidate| candidate.edit)
        .collect();

    kept.sort_by_key(|edit| (edit.span.start, edit.span.end));
    kept
}

/// Whether the edit fits in the text and has no line break in its range or its new text.
fn is_safe(chars: &[char], edit: &TextEdit) -> bool {
    edit.span.start <= edit.span.end
        && edit.span.end <= chars.len()
        && !chars[edit.span.start..edit.span.end]
            .iter()
            .copied()
            .any(is_line_break)
        && !edit.text.chars().any(is_line_break)
}

/// Whether two edits change the same text. An empty span is an insertion: it conflicts with an
/// insertion at the same place and with an edit that contains its place, but not with an edit
/// that starts or ends at its place.
fn conflicts(a: Span<char>, b: Span<char>) -> bool {
    match (a.is_empty(), b.is_empty()) {
        (true, true) => a.start == b.start,
        (true, false) => b.start < a.start && a.start < b.end,
        (false, true) => a.start < b.start && b.start < a.end,
        (false, false) => a.start < b.end && b.start < a.end,
    }
}

/// Whether a visible lint at `lint` is part of the sentence at `sentence`.
fn touches(sentence: Span<char>, lint: Span<char>) -> bool {
    if lint.is_empty() {
        sentence.start <= lint.start && lint.start <= sentence.end
    } else {
        lint.start < sentence.end && sentence.start < lint.end
    }
}

/// Whether the sentence at `sentence` contains the whole lint at `lint`.
fn contains(sentence: Span<char>, lint: Span<char>) -> bool {
    sentence.start <= lint.start && lint.end <= sentence.end
}

/// Line separators that editors expose in AXValue.
fn is_line_break(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The span of the `nth` occurrence (from 0) of `word` in `text`, in characters.
    fn span_of(text: &str, word: &str, nth: usize) -> Span<char> {
        let (byte, _) = text.match_indices(word).nth(nth).unwrap();
        let start = text[..byte].chars().count();
        Span::new(start, start + word.chars().count())
    }

    fn replace(text: &str) -> Suggestion {
        Suggestion::ReplaceWith(text.chars().collect())
    }

    fn lint(span: Span<char>, suggestions: Vec<Suggestion>) -> Lint {
        Lint {
            span,
            suggestions,
            ..Lint::default()
        }
    }

    fn harper(span: Span<char>, suggestions: Vec<Suggestion>) -> VisibleLint {
        VisibleLint {
            rule_name: "SpellCheck".to_owned(),
            lint: lint(span, suggestions),
        }
    }

    fn visible_llm(span: Span<char>, replacement: &str) -> VisibleLint {
        VisibleLint {
            rule_name: LLM_ORIGIN_TAG.to_owned(),
            lint: llm(span, replacement),
        }
    }

    fn llm(span: Span<char>, replacement: &str) -> Lint {
        Lint {
            priority: 200,
            ..lint(span, vec![replace(replacement)])
        }
    }

    /// One sentence that covers the whole text.
    fn whole(text: &str, checked: bool) -> Vec<LlmSentence> {
        vec![LlmSentence {
            span: Span::new(0, text.chars().count()),
            text: text.to_owned(),
            checked,
        }]
    }

    fn ready(choice: Choice) -> Vec<TextEdit> {
        match choice {
            Choice::Ready(edits) => edits,
            Choice::Wait(missing) => panic!("waits for {missing:?}"),
        }
    }

    /// Applies the sorted, non-overlapping edits from the last to the first.
    fn apply_all(text: &str, edits: &[TextEdit]) -> String {
        edits
            .iter()
            .rev()
            .fold(text.to_owned(), |text, edit| apply_edit(&text, edit))
    }

    fn fixed(text: &str, visible: &[VisibleLint], llm: &LlmState) -> String {
        apply_all(text, &ready(choose_fixes(text, visible, llm)))
    }

    const TEXT: &str = "Yesterday I goed to the stor.";

    #[test]
    fn hidden_llm_spelling_fix_replaces_harper_lint() {
        // Harper suggests several words for "stor"; the LLM fix is hidden behind Harper's lint.
        let visible = [harper(
            span_of(TEXT, "stor", 0),
            vec![replace("store"), replace("star"), replace("story")],
        )];
        let llm_state = LlmState::Available {
            sentences: whole(TEXT, true),
            lints: vec![
                llm(span_of(TEXT, "goed", 0), "went"),
                llm(span_of(TEXT, "stor", 0), "store"),
            ],
        };

        assert_eq!(
            fixed(TEXT, &visible, &llm_state),
            "Yesterday I went to the store."
        );
    }

    #[test]
    fn single_suggestion_harper_lint_without_llm_fix_is_applied() {
        let visible = [harper(span_of(TEXT, "goed", 0), vec![replace("went")])];
        let llm_state = LlmState::Available {
            sentences: whole(TEXT, true),
            lints: Vec::new(),
        };

        assert_eq!(
            fixed(TEXT, &visible, &llm_state),
            "Yesterday I went to the stor."
        );
    }

    #[test]
    fn multi_suggestion_harper_lint_in_checked_sentence_is_not_applied() {
        let visible = [
            harper(span_of(TEXT, "goed", 0), vec![replace("went")]),
            harper(
                span_of(TEXT, "stor", 0),
                vec![replace("store"), replace("star")],
            ),
        ];
        let llm_state = LlmState::Available {
            sentences: whole(TEXT, true),
            lints: Vec::new(),
        };

        assert_eq!(
            fixed(TEXT, &visible, &llm_state),
            "Yesterday I went to the stor."
        );
    }

    #[test]
    fn llm_fixes_of_sentence_without_visible_error_are_not_applied() {
        let text = "We goed home. They buyed bread.";
        let first = Span::new(0, 13);
        let second = Span::new(14, 31);
        let visible = [visible_llm(span_of(text, "goed", 0), "went")];
        let llm_state = LlmState::Available {
            sentences: vec![
                LlmSentence {
                    span: first,
                    text: "We goed home.".to_owned(),
                    checked: true,
                },
                LlmSentence {
                    span: second,
                    text: "They buyed bread.".to_owned(),
                    checked: true,
                },
            ],
            lints: vec![
                llm(span_of(text, "goed", 0), "went"),
                llm(span_of(text, "buyed", 0), "bought"),
            ],
        };

        assert_eq!(
            fixed(text, &visible, &llm_state),
            "We went home. They buyed bread."
        );
    }

    #[test]
    fn unavailable_llm_gives_only_single_suggestion_harper_lints() {
        let visible = [
            harper(span_of(TEXT, "goed", 0), vec![replace("went")]),
            harper(
                span_of(TEXT, "stor", 0),
                vec![replace("store"), replace("star")],
            ),
            visible_llm(span_of(TEXT, "Yesterday", 0), "Today"),
        ];

        assert_eq!(
            fixed(TEXT, &visible, &LlmState::Unavailable),
            "Yesterday I went to the stor."
        );
    }

    #[test]
    fn harper_and_llm_overlap_gives_one_edit_with_llm_text() {
        let goed = span_of(TEXT, "goed", 0);
        let visible = [harper(goed, vec![replace("goes")])];
        let llm_state = LlmState::Available {
            sentences: whole(TEXT, true),
            lints: vec![llm(Span::new(goed.start - 2, goed.end), "I went")],
        };

        let edits = ready(choose_fixes(TEXT, &visible, &llm_state));

        assert_eq!(
            edits,
            vec![TextEdit {
                span: Span::new(goed.start - 2, goed.end),
                text: "I went".to_owned(),
            }]
        );
    }

    const REPEATED: &str = "We saw the the cat.";

    #[test]
    fn overlapping_harper_lints_give_one_edit() {
        let first = span_of(REPEATED, "the the", 0);
        let second = span_of(REPEATED, "the ", 1);
        let mut low = harper(second, vec![Suggestion::Remove]);
        low.lint.priority = 10;
        let high = harper(first, vec![replace("the")]);

        let edits = ready(choose_fixes(REPEATED, &[high, low], &LlmState::Unavailable));

        assert_eq!(
            edits,
            vec![TextEdit {
                span: second,
                text: String::new()
            }]
        );
        assert_eq!(apply_all(REPEATED, &edits), "We saw the cat.");
    }

    #[test]
    fn overlapping_harper_lints_with_same_priority_keep_the_earlier_one() {
        let first = span_of(REPEATED, "the the", 0);
        let second = span_of(REPEATED, "the ", 1);
        let visible = [
            harper(second, vec![Suggestion::Remove]),
            harper(first, vec![replace("the")]),
        ];

        assert_eq!(
            ready(choose_fixes(REPEATED, &visible, &LlmState::Unavailable)),
            vec![TextEdit {
                span: first,
                text: "the".to_owned()
            }]
        );
    }

    #[test]
    fn remove_and_insert_after_are_applied() {
        let text = "However we left the the house.";
        let visible = [
            harper(
                span_of(text, "However", 0),
                vec![Suggestion::InsertAfter(vec![','])],
            ),
            harper(span_of(text, "the ", 1), vec![Suggestion::Remove]),
        ];

        assert_eq!(
            fixed(text, &visible, &LlmState::Unavailable),
            "However, we left the house."
        );
    }

    #[test]
    fn llm_fix_wins_over_harper_insert_after_on_the_same_word() {
        // DiscourseMarkers inserts a comma after "However"; the LLM replaces the word with
        // "However," (`anchor_insertion` anchors an inserted comma to the word before it).
        let text = "However we left early.";
        let however = span_of(text, "However", 0);
        let visible = [harper(however, vec![Suggestion::InsertAfter(vec![','])])];
        let llm_state = LlmState::Available {
            sentences: whole(text, true),
            lints: vec![llm(however, "However,")],
        };

        let edits = ready(choose_fixes(text, &visible, &llm_state));

        assert_eq!(
            edits,
            vec![TextEdit {
                span: however,
                text: "However,".to_owned(),
            }]
        );
        assert_eq!(apply_all(text, &edits), "However, we left early.");
    }

    #[test]
    fn llm_fix_wins_over_harper_oxford_comma() {
        let text = "We bought apples, pears and plums.";
        let pears = span_of(text, "pears", 0);
        let visible = [harper(pears, vec![Suggestion::InsertAfter(vec![','])])];
        let llm_state = LlmState::Available {
            sentences: whole(text, true),
            lints: vec![llm(pears, "pears,")],
        };

        assert_eq!(
            fixed(text, &visible, &llm_state),
            "We bought apples, pears, and plums."
        );
    }

    #[test]
    fn insertion_at_the_start_of_a_replacement_is_kept() {
        let text = "However the the plan";
        let visible = [
            harper(
                span_of(text, "However", 0),
                vec![Suggestion::InsertAfter(vec![','])],
            ),
            harper(Span::new(7, 11), vec![Suggestion::Remove]),
        ];

        assert_eq!(
            fixed(text, &visible, &LlmState::Unavailable),
            "However, the plan"
        );
    }

    #[test]
    fn error_outside_llm_sentences_follows_harper_rule() {
        let text = "Hi teh.\nYesterday I goed to the stor.";
        let sentence = span_of(text, "Yesterday I goed to the stor.", 0);
        let visible = [
            harper(span_of(text, "teh", 0), vec![replace("the")]),
            harper(span_of(text, "Hi", 0), vec![replace("Hey"), replace("He")]),
            visible_llm(span_of(text, "goed", 0), "went"),
        ];
        let llm_state = LlmState::Available {
            sentences: vec![LlmSentence {
                span: sentence,
                text: "Yesterday I goed to the stor.".to_owned(),
                checked: true,
            }],
            lints: vec![llm(span_of(text, "goed", 0), "went")],
        };

        assert_eq!(
            fixed(text, &visible, &llm_state),
            "Hi the.\nYesterday I went to the stor."
        );
    }

    #[test]
    fn unchecked_sentence_with_visible_error_waits() {
        let text = "We goed home. They buyed bread.";
        let visible = [harper(span_of(text, "buyed", 0), vec![replace("bought")])];
        let llm_state = LlmState::Available {
            sentences: vec![
                LlmSentence {
                    span: Span::new(0, 13),
                    text: "We goed home.".to_owned(),
                    checked: false,
                },
                LlmSentence {
                    span: Span::new(14, 31),
                    text: "They buyed bread.".to_owned(),
                    checked: false,
                },
            ],
            lints: Vec::new(),
        };

        assert_eq!(
            choose_fixes(text, &visible, &llm_state),
            Choice::Wait(vec!["They buyed bread.".to_owned()])
        );
    }

    #[test]
    fn fix_with_line_break_is_not_applied() {
        let text = "One two\nthree four";
        let visible = [
            harper(Span::new(4, 9), vec![replace("2 3")]),
            harper(Span::new(0, 3), vec![replace("1\n")]),
            harper(span_of(text, "four", 0), vec![replace("4")]),
        ];

        assert_eq!(
            fixed(text, &visible, &LlmState::Unavailable),
            "One two\nthree 4"
        );
    }

    #[test]
    fn fixes_on_one_line_give_one_edit_equal_to_all_fixes() {
        let text = "Yesterday I goed to the stor and buyed aples.";
        let fixes = vec![
            TextEdit {
                span: span_of(text, "goed", 0),
                text: "went".to_owned(),
            },
            TextEdit {
                span: span_of(text, "stor", 0),
                text: "store".to_owned(),
            },
            TextEdit {
                span: span_of(text, "aples", 0),
                text: "apples".to_owned(),
            },
        ];

        let edits = line_edits(text, &fixes);

        assert_eq!(edits.len(), 1);
        assert_eq!(edits[0].parts, fixes);
        assert_eq!(
            edits[0].combined,
            TextEdit {
                span: Span::new(12, 44),
                text: "went to the store and buyed apples".to_owned(),
            }
        );
        assert_eq!(
            apply_edit(text, &edits[0].combined),
            apply_all(text, &fixes)
        );
    }

    #[test]
    fn fixes_on_two_lines_give_two_edits_and_keep_line_breaks() {
        for line_break in ["\n", "\r\n", "\u{2028}", "\u{2029}"] {
            let text = format!("We goed home{line_break}and buyed bread{line_break}ok");
            let fixes = vec![
                TextEdit {
                    span: span_of(&text, "goed", 0),
                    text: "went".to_owned(),
                },
                TextEdit {
                    span: span_of(&text, "home", 0),
                    text: "home.".to_owned(),
                },
                TextEdit {
                    span: span_of(&text, "buyed", 0),
                    text: "bought".to_owned(),
                },
            ];

            let edits = line_edits(&text, &fixes);

            assert_eq!(edits.len(), 2, "{line_break:?}");
            let chars: Vec<char> = text.chars().collect();
            for edit in &edits {
                let range: String = chars[edit.combined.span.start..edit.combined.span.end]
                    .iter()
                    .collect();
                assert!(!range.chars().any(is_line_break));
                assert!(!edit.combined.text.chars().any(is_line_break));
            }

            let combined: Vec<TextEdit> = edits.iter().map(|edit| edit.combined.clone()).collect();
            let result = apply_all(&text, &combined);
            assert_eq!(result, apply_all(&text, &fixes));
            assert_eq!(
                result,
                format!("We went home.{line_break}and bought bread{line_break}ok")
            );
        }
    }

    #[test]
    fn end_to_start_steps_give_the_same_text_as_all_fixes() {
        let text = "a goed b\nc buyed d\ne stor f";
        let fixes = ready(choose_fixes(
            text,
            &[
                harper(span_of(text, "goed", 0), vec![replace("went")]),
                harper(span_of(text, "buyed", 0), vec![replace("bought")]),
                harper(span_of(text, "stor", 0), vec![replace("store")]),
                harper(span_of(text, "a", 0), vec![replace("A")]),
            ],
            &LlmState::Unavailable,
        ));
        let edits = line_edits(text, &fixes);

        // Each step works on the text that the later steps left; the earlier offsets stay valid.
        let mut snapshot = text.to_owned();
        for edit in edits.iter().rev() {
            let original: String = snapshot
                .chars()
                .skip(edit.combined.span.start)
                .take(edit.combined.span.len())
                .collect();
            let expected: String = text
                .chars()
                .skip(edit.combined.span.start)
                .take(edit.combined.span.len())
                .collect();
            assert_eq!(original, expected);
            snapshot = apply_edit(&snapshot, &edit.combined);
        }

        assert_eq!(snapshot, "A went b\nc bought d\ne store f");
        assert_eq!(snapshot, apply_all(text, &fixes));
    }

    #[test]
    fn emoji_before_a_fix_keeps_character_offsets() {
        let text = "\u{1F600} we goed \u{1F389} and buyed";
        let fixes = ready(choose_fixes(
            text,
            &[
                harper(span_of(text, "goed", 0), vec![replace("went")]),
                harper(span_of(text, "buyed", 0), vec![replace("bought")]),
            ],
            &LlmState::Unavailable,
        ));
        let edits = line_edits(text, &fixes);

        assert_eq!(edits.len(), 1);
        assert_eq!(edits[0].combined.span.start, 5);
        assert_eq!(edits[0].combined.text, "went \u{1F389} and bought");
        assert_eq!(
            apply_edit(text, &edits[0].combined),
            "\u{1F600} we went \u{1F389} and bought"
        );
    }

    #[test]
    fn no_fixes_give_no_edits() {
        assert!(line_edits(TEXT, &[]).is_empty());
        assert_eq!(
            choose_fixes(TEXT, &[], &LlmState::Unavailable),
            Choice::Ready(Vec::new())
        );
    }

    fn same(text: &str) -> PreviewPart {
        PreviewPart::Same(text.to_owned())
    }

    fn removed(text: &str) -> PreviewPart {
        PreviewPart::Removed(text.to_owned())
    }

    fn inserted(text: &str) -> PreviewPart {
        PreviewPart::Inserted(text.to_owned())
    }

    fn edit(span: Span<char>, text: &str) -> TextEdit {
        TextEdit {
            span,
            text: text.to_owned(),
        }
    }

    /// The preview of `fixes` (sorted, without overlaps) in `text`.
    fn preview_of(text: &str, fixes: &[TextEdit]) -> Vec<Vec<PreviewPart>> {
        preview(text, &line_edits(text, fixes))
    }

    /// The sentence as the preview shows it after the edits.
    fn after(parts: &[PreviewPart]) -> String {
        parts
            .iter()
            .filter_map(|part| match part {
                PreviewPart::Same(text) | PreviewPart::Inserted(text) => Some(text.as_str()),
                PreviewPart::Removed(_) => None,
            })
            .collect()
    }

    /// The sentence as the preview shows it before the edits.
    fn before(parts: &[PreviewPart]) -> String {
        parts
            .iter()
            .filter_map(|part| match part {
                PreviewPart::Same(text) | PreviewPart::Removed(text) => Some(text.as_str()),
                PreviewPart::Inserted(_) => None,
            })
            .collect()
    }

    #[test]
    fn preview_marks_a_replaced_word() {
        let text = "Hi there. Yesterday I goed home. Bye.";

        assert_eq!(
            preview_of(text, &[edit(span_of(text, "goed", 0), "went")]),
            [vec![
                same("Yesterday I "),
                removed("goed"),
                inserted("went"),
                same(" home."),
            ]]
        );
    }

    #[test]
    fn preview_marks_an_insertion() {
        let text = "However we left early.";
        let however = span_of(text, "However", 0);
        let insert_after = suggestion_edit(however, &Suggestion::InsertAfter(vec![',']));

        assert_eq!(
            preview_of(text, &[insert_after]),
            [vec![
                same("However"),
                inserted(","),
                same(" we left early.")
            ]]
        );
    }

    #[test]
    fn preview_marks_a_deletion() {
        let text = "We saw the the cat.";

        assert_eq!(
            preview_of(text, &[edit(span_of(text, "the ", 1), "")]),
            [vec![same("We saw the "), removed("the "), same("cat.")]]
        );
    }

    #[test]
    fn preview_shows_only_the_changed_words_of_a_wider_fix() {
        // The LLM anchors an inserted comma to the word before it.
        let text = "However we left. I goed home.";
        let fixes = [
            edit(span_of(text, "However", 0), "However,"),
            edit(span_of(text, "I goed", 0), "I went"),
        ];

        assert_eq!(
            preview_of(text, &fixes),
            [
                vec![same("However"), inserted(","), same(" we left.")],
                vec![
                    same("I "),
                    removed("goed"),
                    inserted("went"),
                    same(" home.")
                ],
            ]
        );
    }

    #[test]
    fn preview_shows_a_changed_word_whole() {
        let text = "We went to the stor.";

        assert_eq!(
            preview_of(text, &[edit(span_of(text, "stor", 0), "store")]),
            [vec![
                same("We went to the "),
                removed("stor"),
                inserted("store"),
                same("."),
            ]]
        );
    }

    #[test]
    fn preview_shows_two_fixes_of_one_sentence_in_one_entry() {
        let text = "Yesterday I goed to the stor. It was closed.";
        let fixes = [
            edit(span_of(text, "goed", 0), "went"),
            edit(span_of(text, "stor", 0), "store"),
        ];

        assert_eq!(
            preview_of(text, &fixes),
            [vec![
                same("Yesterday I "),
                removed("goed"),
                inserted("went"),
                same(" to the "),
                removed("stor"),
                inserted("store"),
                same("."),
            ]]
        );
    }

    #[test]
    fn preview_shows_fixes_on_two_lines_as_two_sentences() {
        let text = "Hello,\nwe goed home\nand buyed bread\nBye";
        let fixes = [
            edit(span_of(text, "goed", 0), "went"),
            edit(span_of(text, "buyed", 0), "bought"),
        ];

        let sentences = preview_of(text, &fixes);

        assert_eq!(
            sentences,
            [
                vec![
                    same("we "),
                    removed("goed"),
                    inserted("went"),
                    same(" home")
                ],
                vec![
                    same("and "),
                    removed("buyed"),
                    inserted("bought"),
                    same(" bread")
                ],
            ]
        );
    }

    #[test]
    fn preview_leaves_out_sentences_without_a_change() {
        let text = "One is fine. Two has teh error. Three is fine.";

        let sentences = preview_of(text, &[edit(span_of(text, "teh", 0), "the")]);

        assert_eq!(sentences.len(), 1);
        assert_eq!(before(&sentences[0]), "Two has teh error.");
        assert_eq!(after(&sentences[0]), "Two has the error.");
    }

    #[test]
    fn preview_joins_sentences_that_one_fix_spans() {
        let text = "We left. then we came back. Bye.";
        let fixes = [edit(Span::new(7, 13), ", then")];

        let sentences = preview_of(text, &fixes);

        assert_eq!(sentences.len(), 1);
        assert_eq!(before(&sentences[0]), "We left. then we came back.");
        assert_eq!(after(&sentences[0]), "We left, then we came back.");
    }

    #[test]
    fn preview_gives_the_text_that_the_written_edits_give() {
        let text = "a goed b. c d.\nWe saw the the cat and buyed aples\n\u{1F600} However we stor";
        let fixes = ready(choose_fixes(
            text,
            &[
                harper(span_of(text, "goed", 0), vec![replace("went")]),
                harper(span_of(text, "the ", 1), vec![Suggestion::Remove]),
                harper(span_of(text, "buyed", 0), vec![replace("bought")]),
                harper(span_of(text, "aples", 0), vec![replace("apples")]),
                harper(
                    span_of(text, "However", 0),
                    vec![Suggestion::InsertAfter(vec![','])],
                ),
                harper(span_of(text, "stor", 0), vec![replace("store")]),
            ],
            &LlmState::Unavailable,
        ));
        let edits = line_edits(text, &fixes);
        let combined: Vec<TextEdit> = edits.iter().map(|edit| edit.combined.clone()).collect();
        let written = apply_all(text, &combined);

        // Each shown sentence, with its changes applied, is in the written text in its place.
        let sentences = preview(text, &edits);
        let shown = sentences.iter().fold(text.to_owned(), |shown, sentence| {
            shown.replacen(&before(sentence), &after(sentence), 1)
        });

        assert_eq!(sentences.len(), 3);
        assert_eq!(shown, written);
        assert_eq!(
            written,
            "a went b. c d.\nWe saw the cat and bought apples\n\u{1F600} However, we store"
        );
    }

    #[test]
    fn preview_without_edits_is_empty() {
        assert!(preview(TEXT, &[]).is_empty());
    }

    #[test]
    fn preview_leaves_out_edits_outside_the_text() {
        let text = "We goed.";
        let fixes = vec![
            edit(span_of(text, "goed", 0), "went"),
            edit(Span::new(5, 40), "x"),
        ];
        let edits = vec![LineEdit {
            combined: edit(Span::new(3, 40), "x"),
            parts: fixes,
        }];

        assert_eq!(
            preview(text, &edits),
            [vec![
                same("We "),
                removed("goed"),
                inserted("went"),
                same(".")
            ]]
        );
    }

    const TWO_SENTENCES: &str = "Yesterday I goed home. Then we eated dinner together.";

    /// The two sentences of [`TWO_SENTENCES`], the second one `checked` or not.
    fn two_sentences(second_checked: bool) -> Vec<LlmSentence> {
        let first = "Yesterday I goed home.";
        let second = "Then we eated dinner together.";
        vec![
            LlmSentence {
                span: span_of(TWO_SENTENCES, first, 0),
                text: first.to_owned(),
                checked: true,
            },
            LlmSentence {
                span: span_of(TWO_SENTENCES, second, 0),
                text: second.to_owned(),
                checked: second_checked,
            },
        ]
    }

    #[test]
    fn llm_only_fixes_take_all_ready_fixes_without_waiting() {
        let goed = span_of(TWO_SENTENCES, "goed", 0);
        let llm_state = LlmState::Available {
            sentences: two_sentences(false),
            lints: vec![llm(goed, "went")],
        };

        let fixes = llm_only_fixes(TWO_SENTENCES, &[visible_llm(goed, "went")], &llm_state);

        assert_eq!(fixes.fixes, [edit(goed, "went")]);
        assert_eq!(fixes.missing, ["Then we eated dinner together."]);
    }

    #[test]
    fn llm_only_fixes_include_fixes_that_arrived_after_the_click() {
        let goed = span_of(TWO_SENTENCES, "goed", 0);
        let eated = span_of(TWO_SENTENCES, "eated", 0);
        let llm_state = LlmState::Available {
            sentences: two_sentences(true),
            lints: vec![llm(goed, "went"), llm(eated, "ate")],
        };

        let fixes = llm_only_fixes(TWO_SENTENCES, &[visible_llm(goed, "went")], &llm_state);

        assert_eq!(fixes.fixes, [edit(goed, "went"), edit(eated, "ate")]);
        assert!(fixes.missing.is_empty());
        assert_eq!(
            apply_all(TWO_SENTENCES, &fixes.fixes),
            "Yesterday I went home. Then we ate dinner together."
        );
    }

    #[test]
    fn llm_only_fixes_without_the_llm_fix_the_visible_llm_lints() {
        let goed = span_of(TWO_SENTENCES, "goed", 0);
        let visible = [
            visible_llm(goed, "went"),
            harper(span_of(TWO_SENTENCES, "eated", 0), vec![replace("ate")]),
        ];

        let fixes = llm_only_fixes(TWO_SENTENCES, &visible, &LlmState::Unavailable);

        assert_eq!(fixes.fixes, [edit(goed, "went")]);
        assert!(fixes.missing.is_empty());
    }

    #[test]
    fn llm_only_fixes_skip_lints_with_several_suggestions() {
        let goed = span_of(TWO_SENTENCES, "goed", 0);
        let llm_state = LlmState::Available {
            sentences: two_sentences(true),
            lints: vec![lint(goed, vec![replace("went"), replace("go")])],
        };

        assert_eq!(
            llm_only_fixes(TWO_SENTENCES, &[], &llm_state),
            LlmOnlyFixes::default()
        );
    }
}
