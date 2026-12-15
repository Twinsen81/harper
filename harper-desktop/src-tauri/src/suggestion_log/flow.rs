//! Text changes and sampled read costs. Unchanged frames never repeat the full text.

use std::collections::{HashMap, hash_map::DefaultHasher};
use std::hash::{Hash, Hasher};
use std::time::{Duration, Instant};

use serde_json::json;

use super::SuggestionLog;
use crate::os_broker::{ObservedText, TextReadMetrics};

/// A content id for joining field reads, worker lookups and correction writes within a run.
pub fn text_id(text: &str) -> String {
    let mut hash = DefaultHasher::new();
    text.hash(&mut hash);
    format!("{:016x}", hash.finish())
}

#[derive(Default)]
pub struct FieldTrace {
    fields: HashMap<(String, u64), FieldState>,
}

struct FieldState {
    text: String,
    text_id: String,
    lint_state: Option<u64>,
    sampled_at: Instant,
    polls: usize,
    totals: TextReadMetrics,
    max_read_us: u64,
    max_lint_us: u64,
    max_bounds_us: u64,
}

impl FieldTrace {
    pub fn observe(&mut self, log: &SuggestionLog, observed: &ObservedText, now: Instant) {
        if !log.is_enabled() {
            self.fields.clear();
            return;
        }
        let key = (observed.app.to_owned(), observed.field);
        if self.fields.len() >= 64 && !self.fields.contains_key(&key) {
            self.fields.clear();
        }
        let state = self.fields.entry(key).or_insert_with(|| {
            let id = text_id(observed.text);
            log.trace("field_snapshot", || json!({
                "app": observed.app, "field": observed.field, "text_id": id,
                "text": observed.text, "chars": observed.text.chars().count(),
                "utf16_units": observed.text.encode_utf16().count(), "bytes": observed.text.len(),
            }));
            FieldState {
                text: observed.text.to_owned(),
                text_id: id,
                lint_state: None,
                sampled_at: now,
                polls: 0,
                totals: TextReadMetrics::default(),
                max_read_us: 0,
                max_lint_us: 0,
                max_bounds_us: 0,
            }
        });
        if state.text != observed.text {
            let id = text_id(observed.text);
            let (prefix, removed, inserted) = text_delta(&state.text, observed.text);
            log.trace("field_edit", || json!({
                "app": observed.app, "field": observed.field, "previous_text_id": state.text_id,
                "text_id": id, "prefix_chars": prefix, "removed": removed, "inserted": inserted,
                "chars": observed.text.chars().count(), "utf16_units": observed.text.encode_utf16().count(),
                "bytes": observed.text.len(),
            }));
            state.text = observed.text.to_owned();
            state.text_id = id;
        }

        // Only the lint spans and geometry availability trigger a state record. Scrolling
        // does not repeat hundreds of rectangles on every frame.
        let mut signature = DefaultHasher::new();
        state.text_id.hash(&mut signature);
        observed.rectangles.len().hash(&mut signature);
        observed.metrics.static_text_nodes.hash(&mut signature);
        observed.metrics.clipped_rectangles.hash(&mut signature);
        for (rule, lints) in observed.lints {
            rule.hash(&mut signature);
            for lint in lints {
                lint.span.start.hash(&mut signature);
                lint.span.end.hash(&mut signature);
            }
        }
        let signature = signature.finish();
        if state.lint_state.as_ref() != Some(&signature) {
            log.trace("field_lints", || json!({
                "app": observed.app, "field": observed.field, "text_id": state.text_id, "lints": observed.lints.iter().flat_map(|(rule, lints)| lints.iter().map(move |lint| json!({"rule": rule, "start": lint.span.start, "end": lint.span.end}))).collect::<Vec<_>>(),
                "rectangles": observed.rectangles.iter().map(|lint| json!({"start": lint.lint.span.start, "end": lint.lint.span.end, "rect": lint.rect, "clip_rect": lint.clip_rect})).collect::<Vec<_>>(),
                "geometry": observed.metrics,
            }));
            state.lint_state = Some(signature);
        }
        let metrics = observed.metrics;
        state.polls += 1;
        state.totals.read_us += metrics.read_us;
        state.totals.lint_us += metrics.lint_us;
        state.totals.bounds_us += metrics.bounds_us;
        state.max_read_us = state.max_read_us.max(metrics.read_us);
        state.max_lint_us = state.max_lint_us.max(metrics.lint_us);
        state.max_bounds_us = state.max_bounds_us.max(metrics.bounds_us);
        if now.duration_since(state.sampled_at) >= Duration::from_secs(1) {
            log.trace("field_metrics", || {
                json!({
                    "app": observed.app, "field": observed.field, "text_id": state.text_id,
                    "chars": observed.text.chars().count(), "polls": state.polls,
                    "window_us": now.duration_since(state.sampled_at).as_micros(),
                    "total_read_us": state.totals.read_us, "total_lint_us": state.totals.lint_us,
                    "total_bounds_us": state.totals.bounds_us, "max_read_us": state.max_read_us,
                    "max_lint_us": state.max_lint_us, "max_bounds_us": state.max_bounds_us,
                    "lints": observed.lints.values().map(Vec::len).sum::<usize>(),
                    "rectangles": observed.rectangles.len(), "geometry": observed.metrics,
                })
            });
            state.sampled_at = now;
            state.polls = 0;
            state.totals = TextReadMetrics::default();
            state.max_read_us = 0;
            state.max_lint_us = 0;
            state.max_bounds_us = 0;
        }
    }
}

/// Exact character-based delta, including rich-editor line separators and emoji.
fn text_delta(old: &str, new: &str) -> (usize, String, String) {
    let prefix = old
        .chars()
        .zip(new.chars())
        .take_while(|(a, b)| a == b)
        .count();
    let old_len = old.chars().count();
    let new_len = new.chars().count();
    let suffix = old
        .chars()
        .rev()
        .take(old_len - prefix)
        .zip(new.chars().rev().take(new_len - prefix))
        .take_while(|(a, b)| a == b)
        .count();
    (
        prefix,
        old.chars()
            .skip(prefix)
            .take(old_len - prefix - suffix)
            .collect(),
        new.chars()
            .skip(prefix)
            .take(new_len - prefix - suffix)
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unchanged_frames_are_deduplicated_and_sampled() {
        let folder =
            std::env::temp_dir().join(format!("harper-flow-test-{:016x}", fastrand::u64(..)));
        let log = SuggestionLog::start(folder.clone());
        log.set_enabled(true);
        let text = "Long formatted text 🙂\n".repeat(2000);
        let lints = Default::default();
        let observed = ObservedText {
            field: 1,
            app: "com.linear",
            text: &text,
            lints: &lints,
            rectangles: &[],
            metrics: TextReadMetrics {
                read_us: 100,
                lint_us: 200,
                bounds_us: 300,
                ..Default::default()
            },
        };
        let mut trace = FieldTrace::default();
        let now = Instant::now();
        for _ in 0..10 {
            trace.observe(&log, &observed, now);
        }
        trace.observe(&log, &observed, now + Duration::from_secs(1));
        log.flush();
        let content = std::fs::read_dir(&folder)
            .unwrap()
            .flat_map(|entry| {
                std::fs::read_to_string(entry.unwrap().path())
                    .unwrap()
                    .lines()
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        let events: Vec<serde_json::Value> = content
            .iter()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(
            events
                .iter()
                .map(|event| event["stage"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["field_snapshot", "field_lints", "field_metrics"]
        );
        assert_eq!(events[0]["data"]["text"], text);
        assert_eq!(events[2]["data"]["polls"], 11);
        assert_eq!(events[2]["data"]["total_bounds_us"], 3300);
    }

    #[test]
    fn text_deltas_reconstruct_unicode_and_line_break_edits() {
        for (old, new) in [
            ("🙂 a\nwrong", "🙂 a\nright"),
            ("same", "same"),
            ("", "hello"),
            ("hello", ""),
            ("abc", "abbc"),
            ("a\u{2029}b", "a\nb"),
        ] {
            let (prefix, removed, inserted) = text_delta(old, new);
            let actual: String = old
                .chars()
                .take(prefix)
                .chain(inserted.chars())
                .chain(old.chars().skip(prefix + removed.chars().count()))
                .collect();
            assert_eq!(actual, new);
        }
    }
}
