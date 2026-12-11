//! The events of the suggestion log. Each event is one JSON object on one line of the log file.
//! The summary script (`scripts/suggestion-log-summary.py`) reads these field names.

use std::time::Duration;

use harper_core::Span;
use harper_core::linting::{Lint, Suggestion};
use harper_llm::{LLM_ORIGIN_TAG, Outcome, SentenceFix};
use serde::Serialize;

use crate::llm_only::LintMode;

/// Where a suggestion comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    /// A Harper rule. The `rule` field has its name.
    Harper,
    /// The AI check (the local LLM).
    Llm,
}

impl Source {
    pub fn of_rule(rule: &str) -> Self {
        if rule == LLM_ORIGIN_TAG || rule == harper_llm::PROOFREADING_ORIGIN_TAG {
            Self::Llm
        } else {
            Self::Harper
        }
    }
}

/// A char range. Offsets count chars, not bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct CharSpan {
    pub start: usize,
    pub end: usize,
}

impl From<Span<char>> for CharSpan {
    fn from(span: Span<char>) -> Self {
        Self {
            start: span.start,
            end: span.end,
        }
    }
}

/// One suggestion as it was shown first. All events about a suggestion repeat these fields, so
/// that each line can be read alone.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SuggestionInfo {
    /// The bundle id of the app, or an empty string when it is not known.
    pub app: String,
    pub source: Source,
    /// The name of the Harper rule, or `LocalLlm` for the AI check.
    pub rule: String,
    /// The sentence around the underlined text.
    pub sentence: String,
    /// The underlined text in `sentence`.
    pub span: CharSpan,
    /// The underlined text.
    pub text: String,
    /// All suggestions, as the popup describes them (for example `Replace with: “the”`).
    pub suggestions: Vec<String>,
    /// The message of the lint. For the AI check, it has the model's reason.
    pub message: String,
    /// An AI fix that the overlay does not show, because a Harper lint overlaps it.
    pub hidden: bool,
}

/// How a suggestion was applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum How {
    Popup,
    FixAll,
}

/// Why a suggestion is not tracked anymore.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GoneReason {
    /// The user deleted the underlined text.
    Deleted,
    /// The text field became empty, for example because a chat message was sent.
    Cleared,
    /// An edit changed text outside the sentence, so the result cannot be compared.
    ChangedTooMuch,
}

/// A step of one "Fix all" click. `PreviewShown` comes first when the click has edits; each
/// other outcome ends the click.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FixAllOutcome {
    /// The popup shows the preview of the edits.
    PreviewShown,
    /// The user applied the preview, and the edits were written.
    Written,
    NothingToFix,
    /// The text changed while "Fix all" waited or while the preview was open, so nothing was
    /// written.
    TextChanged,
    /// The user closed the popup while "Fix all" waited.
    Cancelled,
    /// The user closed the preview (Escape or a click outside), so nothing was written.
    PreviewCancelled,
    /// Another "Fix all" request was waiting, so the click was ignored.
    Busy,
    WriteFailed,
}

/// One change of "Fix all".
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FixAllEdit {
    /// The changed chars in the text field, before the change.
    pub span: CharSpan,
    pub old_text: String,
    pub new_text: String,
}

/// The result of the AI check of one sentence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LlmResult {
    /// The model did not change the sentence.
    Correct,
    /// The model changed the sentence. `fixes` has the changes.
    Fixed,
    /// The model changed the sentence, but a guard rejected the change. No lint is shown.
    Rejected,
    /// The request failed. `error` has the reason.
    Failed,
}

/// One change that the model suggested in a sentence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LlmFix {
    /// The changed chars in the sentence.
    pub span: CharSpan,
    pub replacement: String,
    pub kind: String,
    pub why: String,
}

impl From<&SentenceFix> for LlmFix {
    fn from(fix: &SentenceFix) -> Self {
        Self {
            span: CharSpan {
                start: fix.start,
                end: fix.end,
            },
            replacement: fix.replacement.clone(),
            kind: fix.kind.clone(),
            why: fix.why.clone(),
        }
    }
}

/// One line of the log, without the time (see [`super::SuggestionLog`]).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    /// Detailed flow diagnostics. Payloads can contain full input and model responses.
    Flow {
        run: String,
        seq: u64,
        dropped_records: u64,
        stage: String,
        data: serde_json::Value,
    },
    /// A suggestion appeared for the first time.
    Shown(SuggestionInfo),
    /// The user applied a suggestion.
    Applied {
        #[serde(flatten)]
        suggestion: SuggestionInfo,
        /// The applied suggestion.
        applied: String,
        how: How,
    },
    Ignored(SuggestionInfo),
    AddedToDictionary {
        #[serde(flatten)]
        suggestion: SuggestionInfo,
        word: String,
    },
    /// The user turned off the rule (the `rule` field). For the AI check, this is "Turn off AI
    /// check".
    RuleDisabled(SuggestionInfo),
    /// One step of a "Fix all" click (see [`FixAllOutcome`]).
    FixAll {
        app: String,
        outcome: FixAllOutcome,
        edits: Vec<FixAllEdit>,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    /// The user changed the underlined text by hand to a text that is not a suggestion.
    FixedDifferently {
        #[serde(flatten)]
        suggestion: SuggestionInfo,
        /// The new text in place of the underlined text.
        new_text: String,
        new_sentence: String,
    },
    /// The user typed one of the suggestions by hand.
    AppliedManually {
        #[serde(flatten)]
        suggestion: SuggestionInfo,
        applied: String,
    },
    Gone {
        #[serde(flatten)]
        suggestion: SuggestionInfo,
        reason: GoneReason,
    },
    /// The AI check of one sentence.
    LlmCheck {
        sentence: String,
        result: LlmResult,
        /// The time of the request for the batch of the sentence, with the wait for the
        /// model server.
        duration_ms: u64,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        fixes: Vec<LlmFix>,
        #[serde(skip_serializing_if = "Option::is_none")]
        rejected: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
}

/// One event with its local time, as written to the log file.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Record {
    /// The local time in RFC 3339 format, with milliseconds and the UTC offset.
    pub time: String,
    /// PROTOTYPE: `llm_only` while the highlighter is in the LLM-only mode (see
    /// [`crate::llm_only`]). Not written in the normal mode.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<LintMode>,
    #[serde(flatten)]
    pub event: Event,
}

/// The text of a suggestion as the popup shows it.
pub fn suggestion_text(suggestion: &Suggestion) -> String {
    suggestion.to_string()
}

impl SuggestionInfo {
    /// The info of `lint` of the rule `rule` in the field text `chars`. `sentence` is the
    /// sentence around the lint (see [`super::sentence::sentence_around`]).
    pub fn new(
        app: &str,
        rule: &str,
        lint: &Lint,
        chars: &[char],
        sentence: Span<char>,
        hidden: bool,
    ) -> Self {
        let text = lint
            .span
            .try_get_content(chars)
            .map(|chars| chars.iter().collect())
            .unwrap_or_default();

        Self {
            app: app.to_owned(),
            source: Source::of_rule(rule),
            rule: rule.to_owned(),
            sentence: sentence
                .try_get_content(chars)
                .map(|chars| chars.iter().collect())
                .unwrap_or_default(),
            span: CharSpan {
                start: lint.span.start.saturating_sub(sentence.start),
                end: lint.span.end.saturating_sub(sentence.start),
            },
            text,
            suggestions: lint.suggestions.iter().map(suggestion_text).collect(),
            message: lint.message.clone(),
            hidden,
        }
    }
}

/// The `llm_check` events of one batch: one per sentence. `result` is the result of
/// [`harper_llm::LlmChecker::check_batch`] for `batch`.
pub fn llm_check_events(
    batch: &[String],
    result: &Result<Vec<Outcome>, String>,
    duration: Duration,
) -> Vec<Event> {
    let duration_ms = u64::try_from(duration.as_millis()).unwrap_or(u64::MAX);
    let event = |sentence: &String, result, fixes, rejected, error| Event::LlmCheck {
        sentence: sentence.clone(),
        result,
        duration_ms,
        fixes,
        rejected,
        error,
    };

    match result {
        Ok(outcomes) => batch
            .iter()
            .zip(outcomes)
            .map(|(sentence, outcome)| match outcome {
                Outcome::Correct | Outcome::Echo => {
                    event(sentence, LlmResult::Correct, Vec::new(), None, None)
                }
                Outcome::Fixed(fixes) => event(
                    sentence,
                    LlmResult::Fixed,
                    fixes.iter().map(LlmFix::from).collect(),
                    None,
                    None,
                ),
                Outcome::Rejected(rejection) => event(
                    sentence,
                    LlmResult::Rejected,
                    Vec::new(),
                    Some(format!("{rejection:?}")),
                    None,
                ),
            })
            .collect(),
        Err(error) => batch
            .iter()
            .map(|sentence| {
                event(
                    sentence,
                    LlmResult::Failed,
                    Vec::new(),
                    None,
                    Some(error.clone()),
                )
            })
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use harper_llm::guards::Rejection;
    use serde_json::{Value, json};

    fn info() -> SuggestionInfo {
        SuggestionInfo {
            app: "com.apple.TextEdit".to_owned(),
            source: Source::Harper,
            rule: "SpellCheck".to_owned(),
            sentence: "I saw teh cat.".to_owned(),
            span: CharSpan { start: 6, end: 9 },
            text: "teh".to_owned(),
            suggestions: vec!["Replace with: “the”".to_owned()],
            message: "Did you mean “the”?".to_owned(),
            hidden: false,
        }
    }

    fn to_json(event: Event) -> Value {
        serde_json::to_value(Record {
            time: "2026-12-08T10:00:00.000+01:00".to_owned(),
            mode: None,
            event,
        })
        .unwrap()
    }

    #[test]
    fn llm_only_mode_is_written_before_the_event() {
        let json = serde_json::to_value(Record {
            time: "2026-12-08T10:00:00.000+01:00".to_owned(),
            mode: Some(LintMode::LlmOnly),
            event: Event::Shown(info()),
        })
        .unwrap();

        assert_eq!(json["mode"], "llm_only");
        assert_eq!(json["event"], "shown");
        assert!(to_json(Event::Shown(info())).get("mode").is_none());
    }

    /// The keys of a JSON object, sorted.
    fn keys(value: &Value) -> Vec<String> {
        let mut keys: Vec<String> = value.as_object().unwrap().keys().cloned().collect();
        keys.sort();
        keys
    }

    const INFO_KEYS: [&str; 9] = [
        "app",
        "hidden",
        "message",
        "rule",
        "sentence",
        "source",
        "span",
        "suggestions",
        "text",
    ];

    /// The info keys, `event`, `time` and `extra`, sorted.
    fn info_keys(extra: &[&str]) -> Vec<String> {
        let mut keys: Vec<String> = INFO_KEYS
            .iter()
            .chain(extra)
            .chain(&["event", "time"])
            .map(|key| key.to_string())
            .collect();
        keys.sort();
        keys
    }

    #[test]
    fn shown_has_all_suggestion_fields() {
        let json = to_json(Event::Shown(info()));

        assert_eq!(keys(&json), info_keys(&[]));
        assert_eq!(json["event"], "shown");
        assert_eq!(json["time"], "2026-12-08T10:00:00.000+01:00");
        assert_eq!(json["source"], "harper");
        assert_eq!(json["span"], json!({ "start": 6, "end": 9 }));
        assert_eq!(json["suggestions"], json!(["Replace with: “the”"]));
        assert_eq!(json["hidden"], false);
    }

    #[test]
    fn applied_has_the_suggestion_and_how() {
        let json = to_json(Event::Applied {
            suggestion: info(),
            applied: "Replace with: “the”".to_owned(),
            how: How::FixAll,
        });

        assert_eq!(keys(&json), info_keys(&["applied", "how"]));
        assert_eq!(json["event"], "applied");
        assert_eq!(json["how"], "fix_all");
    }

    #[test]
    fn ignored_and_rule_disabled_have_the_suggestion_fields() {
        let json = to_json(Event::Ignored(info()));
        assert_eq!(keys(&json), info_keys(&[]));
        assert_eq!(json["event"], "ignored");

        let json = to_json(Event::RuleDisabled(info()));
        assert_eq!(keys(&json), info_keys(&[]));
        assert_eq!(json["event"], "rule_disabled");
        assert_eq!(json["rule"], "SpellCheck");
    }

    #[test]
    fn added_to_dictionary_has_the_word() {
        let json = to_json(Event::AddedToDictionary {
            suggestion: info(),
            word: "teh".to_owned(),
        });

        assert_eq!(keys(&json), info_keys(&["word"]));
        assert_eq!(json["event"], "added_to_dictionary");
        assert_eq!(json["word"], "teh");
    }

    #[test]
    fn fix_all_has_the_edits_or_the_reason() {
        let json = to_json(Event::FixAll {
            app: "com.tinyspeck.slackmacgap".to_owned(),
            outcome: FixAllOutcome::Written,
            edits: vec![FixAllEdit {
                span: CharSpan { start: 6, end: 9 },
                old_text: "teh".to_owned(),
                new_text: "the".to_owned(),
            }],
            error: None,
        });
        assert_eq!(keys(&json), ["app", "edits", "event", "outcome", "time"]);
        assert_eq!(json["event"], "fix_all");
        assert_eq!(json["outcome"], "written");
        assert_eq!(
            json["edits"],
            json!([{ "span": { "start": 6, "end": 9 }, "old_text": "teh", "new_text": "the" }])
        );

        let json = to_json(Event::FixAll {
            app: String::new(),
            outcome: FixAllOutcome::WriteFailed,
            edits: Vec::new(),
            error: Some("no access".to_owned()),
        });
        assert_eq!(json["outcome"], "write_failed");
        assert_eq!(json["error"], "no access");

        for (outcome, name) in [
            (FixAllOutcome::PreviewShown, "preview_shown"),
            (FixAllOutcome::PreviewCancelled, "preview_cancelled"),
        ] {
            let json = to_json(Event::FixAll {
                app: String::new(),
                outcome,
                edits: Vec::new(),
                error: None,
            });
            assert_eq!(json["outcome"], name);
        }
    }

    #[test]
    fn fixed_differently_has_the_new_text() {
        let json = to_json(Event::FixedDifferently {
            suggestion: info(),
            new_text: "a".to_owned(),
            new_sentence: "I saw a cat.".to_owned(),
        });

        assert_eq!(keys(&json), info_keys(&["new_sentence", "new_text"]));
        assert_eq!(json["event"], "fixed_differently");
        assert_eq!(json["new_text"], "a");
    }

    #[test]
    fn applied_manually_has_the_suggestion() {
        let json = to_json(Event::AppliedManually {
            suggestion: info(),
            applied: "Replace with: “the”".to_owned(),
        });

        assert_eq!(keys(&json), info_keys(&["applied"]));
        assert_eq!(json["event"], "applied_manually");
    }

    #[test]
    fn gone_has_the_reason() {
        let json = to_json(Event::Gone {
            suggestion: info(),
            reason: GoneReason::ChangedTooMuch,
        });

        assert_eq!(keys(&json), info_keys(&["reason"]));
        assert_eq!(json["event"], "gone");
        assert_eq!(json["reason"], "changed_too_much");
    }

    #[test]
    fn llm_check_events_have_one_event_per_sentence() {
        let batch = vec![
            "Yesterday we go home.".to_owned(),
            "She goes home.".to_owned(),
            "We was not there.".to_owned(),
        ];
        let outcomes = vec![
            Outcome::Fixed(vec![SentenceFix {
                start: 13,
                end: 15,
                replacement: "went".to_owned(),
                kind: "grammar".to_owned(),
                why: "Past tense.".to_owned(),
            }]),
            Outcome::Correct,
            Outcome::Rejected(Rejection::Negation),
        ];

        let events = llm_check_events(&batch, &Ok(outcomes), Duration::from_millis(1234));
        let json: Vec<Value> = events.into_iter().map(to_json).collect();

        assert_eq!(json.len(), 3);
        assert_eq!(json[0]["event"], "llm_check");
        assert_eq!(json[0]["result"], "fixed");
        assert_eq!(json[0]["duration_ms"], 1234);
        assert_eq!(
            json[0]["fixes"],
            json!([{ "span": { "start": 13, "end": 15 }, "replacement": "went", "kind": "grammar", "why": "Past tense." }])
        );
        assert_eq!(json[1]["result"], "correct");
        assert!(json[1].get("fixes").is_none());
        assert_eq!(json[2]["result"], "rejected");
        assert_eq!(json[2]["rejected"], "Negation");
        assert_eq!(
            keys(&json[2]),
            [
                "duration_ms",
                "event",
                "rejected",
                "result",
                "sentence",
                "time"
            ]
        );
    }

    #[test]
    fn failed_llm_check_has_the_error_for_each_sentence() {
        let batch = vec!["One sentence here.".to_owned(), "Two.".to_owned()];

        let events = llm_check_events(
            &batch,
            &Err("connection refused".to_owned()),
            Duration::from_millis(5),
        );
        let json: Vec<Value> = events.into_iter().map(to_json).collect();

        assert_eq!(json.len(), 2);
        assert!(json.iter().all(|event| event["result"] == "failed"));
        assert_eq!(json[1]["sentence"], "Two.");
        assert_eq!(json[1]["error"], "connection refused");
    }

    #[test]
    fn info_of_a_lint_has_the_span_in_the_sentence() {
        let text = "Hi there. I saw teh cat.";
        let chars: Vec<char> = text.chars().collect();
        let lint = Lint {
            span: Span::new(16, 19),
            suggestions: vec![Suggestion::ReplaceWith("the".chars().collect())],
            message: "Did you mean “the”?".to_owned(),
            ..Lint::default()
        };

        let info = SuggestionInfo::new("app", "LocalLlm", &lint, &chars, Span::new(10, 24), true);

        assert_eq!(info.sentence, "I saw teh cat.");
        assert_eq!(info.span, CharSpan { start: 6, end: 9 });
        assert_eq!(info.text, "teh");
        assert_eq!(info.source, Source::Llm);
        assert_eq!(info.suggestions, ["Replace with: “the”"]);
        assert!(info.hidden);
    }
    /// The keys of `event`, and the keys that only some events of its type have.
    fn key_sets(event: Event, optional: &[&str]) -> (Vec<String>, Vec<String>) {
        let all = keys(&to_json(event));
        let required = all
            .iter()
            .filter(|key| !optional.contains(&key.as_str()))
            .cloned()
            .collect();
        (required, all)
    }

    #[test]
    fn the_sample_log_of_the_summary_script_uses_the_event_fields() {
        let fix_all = Event::FixAll {
            app: String::new(),
            outcome: FixAllOutcome::WriteFailed,
            edits: Vec::new(),
            error: Some(String::new()),
        };
        let llm_check = Event::LlmCheck {
            sentence: String::new(),
            result: LlmResult::Fixed,
            duration_ms: 0,
            fixes: vec![LlmFix {
                span: CharSpan { start: 0, end: 0 },
                replacement: String::new(),
                kind: String::new(),
                why: String::new(),
            }],
            rejected: Some(String::new()),
            error: Some(String::new()),
        };
        let shapes = [
            ("shown", key_sets(Event::Shown(info()), &[])),
            (
                "applied",
                key_sets(
                    Event::Applied {
                        suggestion: info(),
                        applied: String::new(),
                        how: How::Popup,
                    },
                    &[],
                ),
            ),
            ("ignored", key_sets(Event::Ignored(info()), &[])),
            (
                "added_to_dictionary",
                key_sets(
                    Event::AddedToDictionary {
                        suggestion: info(),
                        word: String::new(),
                    },
                    &[],
                ),
            ),
            ("rule_disabled", key_sets(Event::RuleDisabled(info()), &[])),
            ("fix_all", key_sets(fix_all, &["error"])),
            (
                "fixed_differently",
                key_sets(
                    Event::FixedDifferently {
                        suggestion: info(),
                        new_text: String::new(),
                        new_sentence: String::new(),
                    },
                    &[],
                ),
            ),
            (
                "applied_manually",
                key_sets(
                    Event::AppliedManually {
                        suggestion: info(),
                        applied: String::new(),
                    },
                    &[],
                ),
            ),
            (
                "gone",
                key_sets(
                    Event::Gone {
                        suggestion: info(),
                        reason: GoneReason::Deleted,
                    },
                    &[],
                ),
            ),
            (
                "llm_check",
                key_sets(llm_check, &["fixes", "rejected", "error"]),
            ),
        ];
        let sample = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../scripts/testdata/suggestion-log/2026-12-08.jsonl"
        );

        let text = std::fs::read_to_string(sample).unwrap();
        let mut seen = std::collections::BTreeSet::new();
        for line in text.lines() {
            let value: Value = serde_json::from_str(line).unwrap();
            let name = value["event"].as_str().unwrap();
            let (_, (required, all)) = shapes
                .iter()
                .find(|(shape, _)| *shape == name)
                .unwrap_or_else(|| panic!("unknown event {name}"));
            let keys = keys(&value);
            assert!(
                required.iter().all(|key| keys.contains(key))
                    && keys.iter().all(|key| all.contains(key)),
                "{name}: {keys:?} is not within {required:?} and {all:?}"
            );
            seen.insert(name.to_owned());
        }
        // The sample has each event type.
        assert_eq!(seen.len(), shapes.len());
    }
}
