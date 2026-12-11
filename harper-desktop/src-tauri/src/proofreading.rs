//! Optional phrasing suggestions. Keep them out of grammar actions and replace only changed
//! ranges, so the preview cannot remove formatting between changes.

use harper_core::{
    Document, Span, TokenStringExt,
    linting::{Lint, Suggestion},
};
use harper_llm::{diff::to_hunks, is_proofreading};

use crate::{
    fix_all::{LineEdit, TextEdit, line_edits},
    rect::Rect,
};

const MAX_CHUNK_CHARS: usize = 480;
const MAX_CHUNK_SENTENCES: usize = 3;
const BADGE_SIZE: f64 = 16.0;

/// A paragraph is split at sentence boundaries. A long individual sentence stays intact.
fn chunks(document: &Document) -> Vec<Span<char>> {
    let source = document.get_source();
    let mut groups: Vec<(Span<char>, usize)> = Vec::new();
    for tokens in document.iter_sentences() {
        let content: Vec<_> = tokens
            .iter()
            .filter(|token| !token.kind.is_whitespace() && !token.kind.is_paragraph_break())
            .collect();
        let (Some(first), Some(last)) = (content.first(), content.last()) else {
            continue;
        };
        if content.iter().any(|token| {
            token.kind.is_unlintable() && token.span.get_content(source).contains(&'\n')
        }) {
            continue;
        }
        let span = Span::new(first.span.start, last.span.end);
        if let Some((group, count)) = groups.last_mut()
            && *count < MAX_CHUNK_SENTENCES
            && span.end - group.start <= MAX_CHUNK_CHARS
            && !source[group.end..span.start]
                .iter()
                .any(|c| matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}'))
        {
            group.end = span.end;
            *count += 1;
        } else {
            groups.push((span, 1));
        }
    }
    groups.into_iter().map(|(span, _)| span).collect()
}

/// Combine sentence suggestions into small previews. Grammar errors take priority in a
/// chunk; after they are fixed its unchanged sentence results can be reused from the cache.
pub fn group_lints(document: &Document, lints: Vec<Lint>) -> Vec<Lint> {
    let (phrasing, mut grammar): (Vec<_>, Vec<_>) = lints.into_iter().partition(is_proofreading);
    if phrasing.is_empty() {
        return grammar;
    }
    let source = document.get_source();
    let mut grouped = Vec::new();
    for span in chunks(document) {
        if grammar.iter().any(|lint| lint.span.overlaps_with(span)) {
            continue;
        }
        let mut suggestions: Vec<_> = phrasing
            .iter()
            .filter(|lint| lint.span.start >= span.start && lint.span.end <= span.end)
            .collect();
        suggestions.sort_by_key(|lint| lint.span.start);
        let Some(first) = suggestions.first().map(|lint| (*lint).clone()) else {
            continue;
        };
        let mut replacement = source[span.start..span.end].to_vec();
        for lint in suggestions.into_iter().rev() {
            let Some(Suggestion::ReplaceWith(text)) = lint.suggestions.first() else {
                continue;
            };
            replacement.splice(
                lint.span.start - span.start..lint.span.end - span.start,
                text.iter().copied(),
            );
        }
        grouped.push(Lint {
            span,
            suggestions: vec![Suggestion::ReplaceWith(replacement)],
            ..first
        });
    }
    grammar.extend(grouped);
    grammar
}

/// Minimal edits for one preview, at positions in the complete field snapshot.
pub fn edits(text: &str, lint: &Lint) -> Vec<LineEdit> {
    let chars: Vec<_> = text.chars().collect();
    let Some(original) = lint.span.try_get_content(&chars) else {
        return Vec::new();
    };
    let Some(Suggestion::ReplaceWith(replacement)) = lint.suggestions.first() else {
        return Vec::new();
    };
    let hunks = to_hunks(
        &original.iter().collect::<String>(),
        &replacement.iter().collect::<String>(),
    );
    if hunks.iter().any(|hunk| {
        chars[lint.span.start + hunk.start..lint.span.start + hunk.end]
            .iter()
            .any(|c| matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}'))
            || hunk
                .replacement
                .contains(['\n', '\r', '\u{2028}', '\u{2029}'])
    }) {
        return Vec::new();
    }
    let fixes: Vec<_> = hunks
        .into_iter()
        .map(|hunk| TextEdit {
            span: Span::new(lint.span.start + hunk.start, lint.span.start + hunk.end),
            text: hunk.replacement,
        })
        .collect();
    line_edits(text, &fixes)
}

/// Place a marker after the last glyph of the chunk, never over the corrected words.
pub fn badge_rect(last_glyph: Rect) -> Rect {
    Rect::new(
        last_glyph.x + last_glyph.width + 4.0,
        last_glyph.y + (last_glyph.height - BADGE_SIZE) / 2.0,
        BADGE_SIZE,
        BADGE_SIZE,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn phrasing(text: &str, old: &str, new: &str) -> Lint {
        let start = text[..text.find(old).unwrap()].chars().count();
        Lint {
            span: Span::new(start, start + old.chars().count()),
            message: "[Proofread] Natural collocation.".to_owned(),
            suggestions: vec![Suggestion::ReplaceWith(new.chars().collect())],
            ..Lint::default()
        }
    }

    #[test]
    fn groups_a_short_paragraph_and_keeps_correct_sentences_as_context() {
        let text = "I did a photo. That was fun. We made a party.";
        let document = Document::new_plain_english_curated(text);
        let grouped = group_lints(
            &document,
            vec![
                phrasing(text, "I did a photo.", "I took a photo."),
                phrasing(text, "We made a party.", "We threw a party."),
            ],
        );
        assert_eq!(grouped.len(), 1);
        assert_eq!(grouped[0].span, Span::new(0, text.chars().count()));
        assert_eq!(
            grouped[0].suggestions[0],
            Suggestion::ReplaceWith(
                "I took a photo. That was fun. We threw a party."
                    .chars()
                    .collect()
            )
        );
        let edits = edits(text, &grouped[0]);
        assert_eq!(edits[0].parts.len(), 2);
        assert!(edits[0].parts.iter().all(|edit| edit.span.len() <= 4));
    }

    #[test]
    fn long_text_is_split_at_sentences_and_paragraph_boundaries() {
        let document = Document::new_plain_english_curated(
            "One sentence here. Two sentences here. Three sentences here. Four sentences here.\nA new paragraph here.",
        );
        let groups = chunks(&document);
        assert_eq!(groups.len(), 3);
        assert_eq!(
            groups[0].get_content_string(document.get_source()),
            "One sentence here. Two sentences here. Three sentences here."
        );
        assert_eq!(
            groups[1].get_content_string(document.get_source()),
            "Four sentences here."
        );
        assert_eq!(
            groups[2].get_content_string(document.get_source()),
            "A new paragraph here."
        );
        let text = format!(
            "{} ends here. {} ends here.",
            "A long sentence ".repeat(22),
            "A long sentence ".repeat(22)
        );
        assert_eq!(chunks(&Document::new_plain_english_curated(&text)).len(), 2);
    }

    #[test]
    fn grammar_errors_are_fixed_before_optional_phrasing_of_the_same_chunk() {
        let text = "I did a photo. She go home.";
        let document = Document::new_plain_english_curated(text);
        let mut grammar = phrasing(text, "go", "goes");
        grammar.message = "[LLM] Agreement.".to_owned();
        let grouped = group_lints(
            &document,
            vec![
                phrasing(text, "I did a photo.", "I took a photo."),
                grammar.clone(),
            ],
        );
        assert_eq!(grouped, [grammar]);
    }

    #[test]
    fn changed_ranges_leave_bold_text_links_mentions_and_emoji_alone() {
        let text = "🙂 I did a photo by **the bridge**, a link and @someone. We made a party.";
        let lint = phrasing(
            text,
            text,
            "🙂 I took a photo by **the bridge**, a link and @someone. We threw a party.",
        );
        let edits = edits(text, &lint);
        let parts: Vec<_> = edits.iter().flat_map(|line| &line.parts).collect();
        assert_eq!(parts.len(), 2);
        assert_eq!(
            parts[0]
                .span
                .get_content_string(&text.chars().collect::<Vec<_>>()),
            "did"
        );
        assert_eq!(
            parts[1]
                .span
                .get_content_string(&text.chars().collect::<Vec<_>>()),
            "made"
        );
    }

    #[test]
    fn preview_refuses_a_replacement_crossing_a_line_break() {
        let text = "We made\na party.";
        assert!(edits(text, &phrasing(text, text, "We held a gathering.")).is_empty());
    }

    #[test]
    fn badge_uses_the_last_glyph_and_global_coordinates_on_a_second_monitor() {
        let rect = badge_rect(Rect::new(-2000.0, -180.0, 7.0, 18.0));
        assert_eq!(rect, Rect::new(-1989.0, -179.0, 16.0, 16.0));
    }

    #[test]
    fn a_phrasing_marker_never_hides_a_grammar_error_from_either_checker() {
        let text = "I did a photo.";
        let style = phrasing(text, text, "I took a photo.");
        let grammar = Lint {
            span: Span::new(2, 5),
            message: "Grammar error.".to_owned(),
            ..Lint::default()
        };
        for rule_based in [false, true] {
            let mut shown = std::collections::BTreeMap::new();
            let mut llm = vec![style.clone()];
            if rule_based {
                shown.insert("Rule".to_owned(), vec![grammar.clone()]);
            } else {
                llm.push(grammar.clone());
            }
            assert!(crate::llm_worker::merge_llm_lints(&mut shown, llm).is_empty());
            assert_eq!(shown.values().flatten().collect::<Vec<_>>(), [&grammar]);
            assert!(!shown.contains_key(harper_llm::PROOFREADING_ORIGIN_TAG));
        }
    }

    #[test]
    fn grammar_fix_all_never_applies_a_phrasing_suggestion() {
        let text = "I did a photo.";
        let lint = phrasing(text, text, "I took a photo.");
        let visible = vec![crate::fix_all::VisibleLint {
            rule_name: harper_llm::PROOFREADING_ORIGIN_TAG.to_owned(),
            lint: lint.clone(),
        }];
        let llm = crate::fix_all::LlmState::Available {
            sentences: Vec::new(),
            lints: vec![lint],
        };
        assert_eq!(
            crate::fix_all::choose_fixes(text, &visible, &llm),
            crate::fix_all::Choice::Ready(Vec::new())
        );
        assert!(
            crate::fix_all::llm_only_fixes(text, &visible, &llm)
                .fixes
                .is_empty()
        );
    }
}
