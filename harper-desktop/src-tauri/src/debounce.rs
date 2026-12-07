use crate::typing_hold::TextEdit;
use harper_core::linting::Lint;
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

#[derive(Default)]
pub(crate) struct DebounceState {
    last_observed_text: Option<String>,
    last_text_change: Option<Instant>,
    last_linted_text: Option<String>,
    /// The text that `last_lints` were linted from.
    last_lints_text: String,
    last_lints: BTreeMap<String, Vec<Lint>>,
}

impl DebounceState {
    pub(crate) fn status(&mut self, text: &str, debounce_ms: u64) -> DebounceStatus {
        if debounce_ms == 0 {
            return DebounceStatus::Ready;
        }

        let now = Instant::now();

        if self.last_observed_text.as_deref() != Some(text) {
            self.last_observed_text = Some(text.to_string());
            self.last_text_change = Some(now);
            self.last_linted_text = None;

            return DebounceStatus::Cached(self.cached_lints(text));
        }

        if self.last_linted_text.as_deref() == Some(text) {
            return DebounceStatus::Cached(self.cached_lints(text));
        }

        let Some(last_text_change) = self.last_text_change else {
            self.last_text_change = Some(now);
            return DebounceStatus::Cached(self.cached_lints(text));
        };

        if now.duration_since(last_text_change) < Duration::from_millis(debounce_ms) {
            return DebounceStatus::Cached(self.cached_lints(text));
        }

        DebounceStatus::Ready
    }

    pub(crate) fn store_lints(
        &mut self,
        text: &str,
        debounce_ms: u64,
        lints: &BTreeMap<String, Vec<Lint>>,
    ) {
        if debounce_ms == 0 {
            return;
        }

        self.last_linted_text = Some(text.to_string());
        self.last_lints_text = text.to_string();
        self.last_lints = lints.clone();
    }

    /// Makes the next [`Self::status`] of an unchanged text lint again, without the debounce
    /// delay. Call this when the linter, the dictionary or the ignored lints change.
    ///
    /// The last lints stay. Until the text is linted again, they are returned as cached lints,
    /// so the highlights do not disappear for one frame.
    pub fn invalidate(&mut self) {
        self.last_linted_text = None;
    }

    /// Returns the last lints, moved to the same words in `text`.
    ///
    /// Until the debounce delay ends, the cached lints belong to an older text. The lints
    /// after the edit move with their words, so they do not jump. The lints that touch the
    /// edit are dropped, because their words changed.
    fn cached_lints(&self, text: &str) -> BTreeMap<String, Vec<Lint>> {
        if self.last_lints_text == text {
            return self.last_lints.clone();
        }

        let edit = TextEdit::between(&self.last_lints_text, text);

        self.last_lints
            .iter()
            .map(|(rule_name, lints)| {
                let moved = lints
                    .iter()
                    .filter_map(|lint| {
                        edit.map_span(lint.span).map(|span| Lint {
                            span,
                            ..lint.clone()
                        })
                    })
                    .collect();
                (rule_name.clone(), moved)
            })
            .collect()
    }
}

pub(crate) enum DebounceStatus {
    Ready,
    Cached(BTreeMap<String, Vec<Lint>>),
}

#[cfg(test)]
mod tests {
    use super::*;
    use harper_core::Span;

    const DEBOUNCE_MS: u64 = 50;

    fn lints_at(spans: &[(usize, usize)]) -> BTreeMap<String, Vec<Lint>> {
        let lints = spans
            .iter()
            .map(|&(start, end)| Lint {
                span: Span::new(start, end),
                ..Default::default()
            })
            .collect();
        BTreeMap::from([("SpellCheck".to_owned(), lints)])
    }

    fn cached_spans(status: DebounceStatus) -> Vec<(usize, usize)> {
        let DebounceStatus::Cached(lints) = status else {
            panic!("expected cached lints");
        };
        lints
            .values()
            .flatten()
            .map(|lint| (lint.span.start, lint.span.end))
            .collect()
    }

    /// Returns a state that has linted `text` and stored lints at `spans`.
    fn linted(text: &str, spans: &[(usize, usize)]) -> DebounceState {
        let mut state = DebounceState::default();
        let _ = state.status(text, DEBOUNCE_MS);
        state.store_lints(text, DEBOUNCE_MS, &lints_at(spans));
        state
    }

    #[test]
    fn cached_lints_of_the_same_text_stay() {
        let mut state = linted("teh cat", &[(0, 3)]);

        assert_eq!(cached_spans(state.status("teh cat", DEBOUNCE_MS)), [(0, 3)]);
    }

    #[test]
    fn cached_lints_after_the_edit_move_with_their_words() {
        let mut state = linted("I ate teh cat", &[(6, 9)]);

        assert_eq!(
            cached_spans(state.status("I hate teh cat", DEBOUNCE_MS)),
            [(7, 10)]
        );
    }

    #[test]
    fn cached_lints_before_the_edit_stay() {
        let mut state = linted("teh cat", &[(0, 3)]);

        assert_eq!(
            cached_spans(state.status("teh cats", DEBOUNCE_MS)),
            [(0, 3)]
        );
    }

    #[test]
    fn cached_lints_before_a_typed_separator_stay() {
        for separator in [" ", ","] {
            let mut state = linted("Yesterdy", &[(0, 8)]);
            let text = format!("Yesterdy{separator}");

            assert_eq!(cached_spans(state.status(&text, DEBOUNCE_MS)), [(0, 8)]);
        }
    }

    #[test]
    fn cached_lints_after_a_typed_space_move() {
        let mut state = linted("word nxt", &[(5, 8)]);

        assert_eq!(
            cached_spans(state.status("word  nxt", DEBOUNCE_MS)),
            [(6, 9)]
        );
    }

    #[test]
    fn cached_lints_at_the_edit_are_dropped() {
        let mut state = linted("Yest we", &[(0, 4)]);

        assert!(cached_spans(state.status("Yeste we", DEBOUNCE_MS)).is_empty());
    }

    fn is_ready(status: DebounceStatus) -> bool {
        matches!(status, DebounceStatus::Ready)
    }

    #[test]
    fn linted_text_stays_cached() {
        let mut state = linted("teh cat", &[(0, 3)]);
        std::thread::sleep(Duration::from_millis(DEBOUNCE_MS + 10));

        assert!(!is_ready(state.status("teh cat", DEBOUNCE_MS)));
    }

    #[test]
    fn invalidated_text_is_linted_again_without_an_edit() {
        let mut state = linted("teh cat", &[(0, 3)]);
        std::thread::sleep(Duration::from_millis(DEBOUNCE_MS + 10));

        state.invalidate();

        assert!(is_ready(state.status("teh cat", DEBOUNCE_MS)));
    }

    #[test]
    fn invalidated_text_keeps_its_lints_until_the_debounce_delay_ends() {
        let mut state = linted("teh cat", &[(0, 3)]);

        state.invalidate();

        // A long delay, so that a slow test run cannot end it.
        let long_debounce_ms = 60_000;
        assert_eq!(
            cached_spans(state.status("teh cat", long_debounce_ms)),
            [(0, 3)]
        );
    }

    #[test]
    fn new_lints_replace_the_invalidated_lints() {
        let mut state = linted("teh cat", &[(0, 3)]);
        std::thread::sleep(Duration::from_millis(DEBOUNCE_MS + 10));

        state.invalidate();
        assert!(is_ready(state.status("teh cat", DEBOUNCE_MS)));
        state.store_lints("teh cat", DEBOUNCE_MS, &lints_at(&[]));

        assert!(cached_spans(state.status("teh cat", DEBOUNCE_MS)).is_empty());
    }

    #[test]
    fn cached_lints_of_another_text_are_dropped() {
        let mut state = linted("teh cat", &[(0, 3)]);

        assert!(cached_spans(state.status("A different field", DEBOUNCE_MS)).is_empty());
    }
}
