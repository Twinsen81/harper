//! The pure part of the suggestion log: it turns what the highlighter sees and what the user
//! does into log events. It does not use the UI, the Accessibility API or the file system.
//!
//! - Each poll gives the text and the lints of one text field ([`Observation`]). A suggestion
//!   gives one `shown` event when it appears first. The same suggestion (same app, rule,
//!   sentence, place in the sentence and suggestions) does not give a second one.
//! - The tracker keeps the last text of each field and the suggestions in it. When the text of
//!   the same field changes, the suggestions move with the text. A suggestion leaves the screen
//!   when the focus moves to another field, but that is not a change of its field.
//! - An edit that touches the underlined text makes the suggestion pending. When the field is
//!   polled and its text has not changed for [`SETTLE_TIME`], the tracker compares the new text
//!   with the suggestions: `applied_manually`, `fixed_differently` or `gone`. The original text
//!   gives no event. The settle time starts again when the field comes back after
//!   [`AWAY_TIME`] without polls, so that the user can finish an edit after a switch to
//!   another app.
//! - Popup actions and "Fix all" ([`UserAction`]) end the tracking of their suggestions. For
//!   [`ENDED_TIME`] after the action, the same suggestions are not tracked again: the app can
//!   need some polls to show the written text, and the overlay can show the old lints until
//!   then. Without this, the written text would later give a second event for them, for
//!   example `fixed_differently` after a "Fix all" that applied two fixes in one sentence.
//! - Suggestions that disappear without an edit (for example after an edit of another word, or
//!   after a new LLM check) give no event. When the polls of its field do not contain such a
//!   suggestion for [`MISSING_TIME`], it is withdrawn: a later edit of its text, or an empty
//!   field, forgets it without an event. When the same lint comes back at its place, it is
//!   tracked again without a second `shown`. A new suggestion of the same rule at its place
//!   replaces a missing suggestion at once.

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::time::{Duration, Instant};

use harper_core::Span;
use harper_core::linting::{Lint, Suggestion};
use harper_llm::LLM_ORIGIN_TAG;

use super::event::{
    Event, FixAllEdit, FixAllOutcome, GoneReason, How, SuggestionInfo, suggestion_text,
};
use super::sentence::sentence_around;
use crate::fix_all::{LineEdit, TextEdit as FixEdit, suggestion_edit};
use crate::typing_hold::TextEdit;

/// A pending suggestion is compared when the text of its field has not changed for this time.
pub const SETTLE_TIME: Duration = Duration::from_secs(3);

/// An untouched suggestion that the polls of its field do not contain for this time is
/// withdrawn. It is longer than the typing hold and the settle time, so that an edit of a
/// suggestion that is hidden for a short time (while the user types next to it, or while the
/// LLM checks the sentence again) is still compared.
pub const MISSING_TIME: Duration = Duration::from_secs(6);

/// A field that has no poll for this time was not on screen. When it comes back, its settle
/// time and the missing time of its suggestions start again. It is longer than one read of a
/// long text.
pub const AWAY_TIME: Duration = Duration::from_secs(2);

/// A suggestion that an action ended is not tracked again for this time. It is longer than
/// the write of a long "Fix all" and the next LLM check of the written text.
pub const ENDED_TIME: Duration = Duration::from_secs(10);

/// The number of text fields that the tracker remembers. The oldest is forgotten first.
const MAX_FIELDS: usize = 32;

/// The number of suggestions that the tracker remembers per field.
const MAX_ITEMS_PER_FIELD: usize = 256;

/// The number of `shown` keys that the tracker remembers. After a restart of the highlighter,
/// or after this many other suggestions, a suggestion can give a second `shown` event.
const MAX_SHOWN_KEYS: usize = 4096;

/// One poll of one text field.
pub struct Observation<'a> {
    /// The id of the text field (see `mac_broker::field_ids`).
    pub field: u64,
    pub app: &'a str,
    pub text: &'a str,
    /// The lints that the overlay shows, by rule.
    pub lints: &'a BTreeMap<String, Vec<Lint>>,
    /// The LLM lints that the overlay does not show, because a Harper lint overlaps them.
    pub hidden: &'a [Lint],
}

/// A popup action that the highlighter reports. `source_text` is the text of the field when
/// the lint was found.
#[derive(Debug, Clone, PartialEq)]
pub enum UserAction {
    Diagnostic {
        stage: &'static str,
        data: serde_json::Value,
    },
    Applied {
        rule_name: String,
        lint: Lint,
        source_text: String,
        suggestion: Suggestion,
    },
    Ignored {
        rule_name: String,
        lint: Lint,
        source_text: String,
    },
    AddedToDictionary {
        rule_name: String,
        lint: Lint,
        source_text: String,
        word: String,
    },
    RuleDisabled {
        rule_name: String,
        lint: Lint,
        source_text: String,
    },
    FixAll {
        source_text: String,
        result: FixAllResult,
    },
}

/// A step of one "Fix all" click: the preview, or the end of the click.
#[derive(Debug, Clone, PartialEq)]
pub enum FixAllResult {
    /// The popup shows the preview of these edits. The click ends later.
    PreviewShown(Vec<LineEdit>),
    /// The user applied the preview.
    Written(Vec<LineEdit>),
    WriteFailed {
        edits: Vec<LineEdit>,
        error: String,
    },
    NothingToFix,
    TextChanged,
    Cancelled,
    /// The user closed the preview of these edits.
    PreviewCancelled(Vec<LineEdit>),
    Busy,
}

#[derive(Default)]
pub struct Tracker {
    /// The most recently observed field is the last one.
    fields: Vec<Field>,
    shown: ShownKeys,
    /// The suggestions that an action ended in the last [`ENDED_TIME`].
    ended: EndedKeys,
}

impl Tracker {
    /// Takes one poll of a text field and returns the new events: `shown` for new
    /// suggestions, and the results of the pending suggestions of this field when its text
    /// settled.
    pub fn observe(&mut self, observation: Observation, now: Instant) -> Vec<Event> {
        let (field, mut events) = field_by_id(
            &mut self.fields,
            observation.field,
            observation.app,
            observation.text,
            now,
        );
        if field.text != observation.text {
            events.extend(field.follow_text(observation.text, now));
        }

        events.extend(field.add_lints(&observation, &mut self.shown, &self.ended, now));
        field.withdraw_missing(now);
        if now.duration_since(field.changed_at) >= SETTLE_TIME {
            events.extend(field.resolve());
        }
        events
    }

    /// Takes one popup action and returns its events. The suggestions of the action are not
    /// tracked anymore, and the tracker applies the written edits to its copy of the text, so
    /// that the next poll does not see them as manual edits.
    pub fn action(&mut self, action: &UserAction, now: Instant) -> Vec<Event> {
        let events = self.action_events(action, now);
        for info in events.iter().filter_map(ended_suggestion) {
            self.ended.insert(suggestion_key(info), now);
        }
        events
    }

    fn action_events(&mut self, action: &UserAction, now: Instant) -> Vec<Event> {
        match action {
            UserAction::Diagnostic { .. } => Vec::new(),
            UserAction::Applied {
                rule_name,
                lint,
                source_text,
                suggestion,
            } => {
                let info = self.take_item(rule_name, lint, source_text);
                self.apply_edits(source_text, &[suggestion_edit(lint.span, suggestion)], now);
                vec![Event::Applied {
                    suggestion: info,
                    applied: suggestion_text(suggestion),
                    how: How::Popup,
                }]
            }
            UserAction::Ignored {
                rule_name,
                lint,
                source_text,
            } => vec![Event::Ignored(self.take_item(rule_name, lint, source_text))],
            UserAction::AddedToDictionary {
                rule_name,
                lint,
                source_text,
                word,
            } => vec![Event::AddedToDictionary {
                suggestion: self.take_item(rule_name, lint, source_text),
                word: word.clone(),
            }],
            UserAction::RuleDisabled {
                rule_name,
                lint,
                source_text,
            } => {
                let info = self.take_item(rule_name, lint, source_text);
                for field in &mut self.fields {
                    field.items.retain(|item| item.info.rule != *rule_name);
                }
                vec![Event::RuleDisabled(info)]
            }
            UserAction::FixAll {
                source_text,
                result,
            } => self.fix_all(source_text, result, now),
        }
    }

    /// Forgets all fields and suggestions, so that no text stays in memory.
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// The most recent field with the text `text`.
    fn field_with_text(&mut self, text: &str) -> Option<&mut Field> {
        self.fields
            .iter_mut()
            .rev()
            .find(|field| field.text == text)
    }

    /// Removes the item of `lint` from the field with the text `source_text` and returns its
    /// info. Without such an item, returns the info of the lint as it is now.
    fn take_item(&mut self, rule: &str, lint: &Lint, source_text: &str) -> SuggestionInfo {
        let field = self.field_with_text(source_text);
        let app = field
            .as_ref()
            .map(|field| field.app.clone())
            .unwrap_or_default();

        if let Some(field) = field
            && let Some(index) = field.items.iter().position(|item| item.is_at(rule, lint))
        {
            return field.items.remove(index).info;
        }

        let chars: Vec<char> = source_text.chars().collect();
        let sentence = sentence_around(&chars, lint.span);
        SuggestionInfo::new(&app, rule, lint, &chars, sentence, false)
    }

    /// Applies `edits` (relative to `source_text`, sorted, without overlaps) to the tracker's
    /// copy of the field with the text `source_text`. The items that the edits change are
    /// dropped without an event: an action replaced their text.
    fn apply_edits(&mut self, source_text: &str, edits: &[FixEdit], now: Instant) {
        let Some(field) = self
            .fields
            .iter_mut()
            .rev()
            .find(|field| field.text == source_text)
        else {
            return;
        };

        let ended = &mut self.ended;
        field.items.retain(|item| {
            let replaced = edits
                .iter()
                .any(|edit| overlaps(item.region, edit.span) || item.region == edit.span);
            if replaced {
                ended.insert(suggestion_key(&item.info), now);
            }
            !replaced
        });

        for edit in edits.iter().rev() {
            let chars: Vec<char> = field.text.chars().collect();
            if edit.span.end > chars.len() || edit.span.start > edit.span.end {
                continue;
            }
            let text: String = chars[..edit.span.start]
                .iter()
                .copied()
                .chain(edit.text.chars())
                .chain(chars[edit.span.end..].iter().copied())
                .collect();
            field.follow_known_edit(text);
        }
        field.changed_at = now;
    }

    fn fix_all(&mut self, source_text: &str, result: &FixAllResult, now: Instant) -> Vec<Event> {
        let app = self
            .field_with_text(source_text)
            .map(|field| field.app.clone())
            .unwrap_or_default();
        let chars: Vec<char> = source_text.chars().collect();
        let parts = |edits: &[LineEdit]| -> Vec<FixEdit> {
            edits.iter().flat_map(|edit| edit.parts.clone()).collect()
        };
        let summary = |outcome, edits: &[FixEdit], error: Option<&String>| Event::FixAll {
            app: app.clone(),
            outcome,
            edits: edits
                .iter()
                .map(|edit| FixAllEdit {
                    span: edit.span.into(),
                    old_text: edit
                        .span
                        .try_get_content(&chars)
                        .map(|chars| chars.iter().collect())
                        .unwrap_or_default(),
                    new_text: edit.text.clone(),
                })
                .collect(),
            error: error.cloned(),
        };

        match result {
            FixAllResult::PreviewShown(edits) => {
                vec![summary(FixAllOutcome::PreviewShown, &parts(edits), None)]
            }
            FixAllResult::Written(edits) => {
                let parts = parts(edits);
                let mut events = vec![summary(FixAllOutcome::Written, &parts, None)];
                if let Some(field) = self.field_with_text(source_text) {
                    events.extend(field.take_applied(&parts));
                }
                self.apply_edits(source_text, &parts, now);
                events
            }
            FixAllResult::WriteFailed { edits, error } => vec![summary(
                FixAllOutcome::WriteFailed,
                &parts(edits),
                Some(error),
            )],
            FixAllResult::NothingToFix => vec![summary(FixAllOutcome::NothingToFix, &[], None)],
            FixAllResult::TextChanged => vec![summary(FixAllOutcome::TextChanged, &[], None)],
            FixAllResult::Cancelled => vec![summary(FixAllOutcome::Cancelled, &[], None)],
            FixAllResult::PreviewCancelled(edits) => {
                vec![summary(
                    FixAllOutcome::PreviewCancelled,
                    &parts(edits),
                    None,
                )]
            }
            FixAllResult::Busy => vec![summary(FixAllOutcome::Busy, &[], None)],
        }
    }
}

/// The lints and the hidden lints of one poll.
type PolledLints = (BTreeMap<String, Vec<Lint>>, Vec<Lint>);

/// What the tracker knows about one text field.
struct Field {
    id: u64,
    app: String,
    /// The last text of the field.
    text: String,
    /// The start of the settle time: the last change of the text, or the poll when the field
    /// came back.
    changed_at: Instant,
    /// The last poll of the field.
    seen_at: Instant,
    /// The lints and hidden lints of the last poll. A poll with the same text and lints does
    /// not compare the lints with the items again.
    last_lints: Option<PolledLints>,
    items: Vec<Item>,
}

impl Field {
    fn new(id: u64, app: &str, text: &str, now: Instant) -> Self {
        Self {
            id,
            app: app.to_owned(),
            text: text.to_owned(),
            changed_at: now,
            seen_at: now,
            last_lints: None,
            items: Vec::new(),
        }
    }

    /// Starts the settle time and the missing times again when the field comes back after
    /// [`AWAY_TIME`] without polls.
    fn poll(&mut self, now: Instant) {
        if now.duration_since(self.seen_at) >= AWAY_TIME {
            self.changed_at = now;
            self.last_lints = None;
            for item in &mut self.items {
                item.missing_since = None;
            }
        }
        self.seen_at = now;
    }

    /// Moves the items to the new text of the field.
    ///
    /// An empty field (for example after a chat message was sent) ends all items at once: the
    /// pending items are compared with the last text, the items that are not on screen are
    /// forgotten, and the others are `gone`. The user can type the next text before the settle
    /// time. A new text that has (almost) nothing in common with the old one is new content,
    /// for example another chat channel in the same message field: its items are forgotten
    /// without events.
    fn follow_text(&mut self, text: &str, now: Instant) -> Vec<Event> {
        let edit = TextEdit::between(&self.text, text);
        let events = if text.trim().is_empty() {
            let mut events = self.resolve();
            events.extend(
                self.items
                    .drain(..)
                    .filter(|item| !item.is_missing())
                    .map(|item| Event::Gone {
                        suggestion: item.info,
                        reason: GoneReason::Cleared,
                    }),
            );
            events
        } else if is_new_content(&self.text, text, &edit) {
            self.items.clear();
            Vec::new()
        } else {
            self.follow_edit(&edit, text);
            Vec::new()
        };

        self.text = text.to_owned();
        self.changed_at = now;
        self.last_lints = None;
        events
    }

    /// Moves the items through an edit that an action wrote.
    fn follow_known_edit(&mut self, text: String) {
        let edit = TextEdit::between(&self.text, &text);
        self.follow_edit(&edit, &text);
        self.text = text;
        self.last_lints = None;
    }

    /// Moves the items through `edit`. `text` is the text after the edit. A withdrawn item
    /// that the edit touches is forgotten without an event.
    fn follow_edit(&mut self, edit: &TextEdit, text: &str) {
        let chars: Vec<char> = text.chars().collect();
        for item in &mut self.items {
            item.follow(edit, &chars);
        }
        self.items.retain(|item| !(item.touched && item.withdrawn));
    }

    /// Marks the untouched items that the poll does not contain as missing, adds an item for
    /// each lint that has none, and returns a `shown` event for each new suggestion. A new lint
    /// of the same rule on a missing item replaces that item without an event.
    fn add_lints(
        &mut self,
        observation: &Observation,
        shown: &mut ShownKeys,
        ended: &EndedKeys,
        now: Instant,
    ) -> Vec<Event> {
        let unchanged = self.last_lints.as_ref().is_some_and(|(lints, hidden)| {
            lints == observation.lints && hidden.as_slice() == observation.hidden
        });
        if unchanged {
            return Vec::new();
        }
        self.last_lints = Some((observation.lints.clone(), observation.hidden.to_vec()));

        let chars: Vec<char> = self.text.chars().collect();
        let visible = observation
            .lints
            .iter()
            .flat_map(|(rule, lints)| lints.iter().map(move |lint| (rule.as_str(), lint, false)));
        let hidden = observation
            .hidden
            .iter()
            .map(|lint| (LLM_ORIGIN_TAG, lint, true));
        let polled: Vec<(&str, &Lint, bool)> = visible
            .chain(hidden)
            .filter(|(_, lint, _)| lint.span.end <= chars.len())
            .collect();

        for item in self.items.iter_mut().filter(|item| !item.touched) {
            match polled.iter().find(|(rule, lint, _)| item.is_at(rule, lint)) {
                Some((_, _, is_hidden)) => {
                    item.missing_since = None;
                    item.withdrawn = false;
                    item.info.hidden = *is_hidden;
                }
                None => {
                    item.missing_since.get_or_insert(now);
                }
            }
        }

        let new: Vec<(&str, &Lint, bool)> = polled
            .into_iter()
            .filter(|(rule, lint, _)| !self.items.iter().any(|item| item.is_at(rule, lint)))
            .collect();
        self.items.retain(|item| {
            !item.is_missing()
                || !new.iter().any(|(rule, lint, _)| {
                    item.info.rule == *rule
                        && (overlaps(item.region, lint.span) || item.region == lint.span)
                })
        });

        let mut events = Vec::new();
        for (rule, lint, is_hidden) in new {
            if self.items.iter().any(|item| item.is_at(rule, lint)) {
                continue;
            }

            let sentence = sentence_around(&chars, lint.span);
            let info = SuggestionInfo::new(&self.app, rule, lint, &chars, sentence, is_hidden);
            if ended.contains(suggestion_key(&info), now) {
                continue;
            }
            if shown.insert(&info) {
                events.push(Event::Shown(info.clone()));
            }
            self.items.push(Item::new(info, lint, &chars, sentence));

            if self.items.len() > MAX_ITEMS_PER_FIELD
                && let Some(index) = self.items.iter().position(|item| !item.touched)
            {
                self.items.remove(index);
            }
        }
        events
    }

    /// Withdraws the untouched items that the polls did not contain for [`MISSING_TIME`].
    fn withdraw_missing(&mut self, now: Instant) {
        for item in &mut self.items {
            if item
                .missing_since
                .is_some_and(|since| now.duration_since(since) >= MISSING_TIME)
            {
                item.withdrawn = true;
            }
        }
    }

    /// Removes the items that one of `parts` applies, and returns an `applied` event for each.
    fn take_applied(&mut self, parts: &[FixEdit]) -> Vec<Event> {
        let mut events = Vec::new();
        self.items.retain(|item| {
            let applied = item.suggestions.iter().find(|suggestion| {
                !item.touched
                    && !item.withdrawn
                    && parts.contains(&suggestion_edit(item.region, suggestion))
            });
            match applied {
                Some(suggestion) => {
                    events.push(Event::Applied {
                        suggestion: item.info.clone(),
                        applied: suggestion_text(suggestion),
                        how: How::FixAll,
                    });
                    false
                }
                None => true,
            }
        });
        events
    }

    /// Compares each pending item with the text of the field. Returns the events and removes
    /// the resolved items.
    fn resolve(&mut self) -> Vec<Event> {
        if !self.items.iter().any(|item| item.touched) {
            return Vec::new();
        }

        let chars: Vec<char> = self.text.chars().collect();
        let mut events = Vec::new();
        let mut reset = false;
        self.items.retain_mut(|item| {
            if !item.touched {
                return true;
            }
            match item.resolve(&chars) {
                Resolution::Unchanged => {
                    item.reset();
                    reset = true;
                    true
                }
                Resolution::Drop => false,
                Resolution::Event(event) => {
                    events.push(*event);
                    false
                }
            }
        });
        if reset {
            // The next poll compares the lints with the reset items.
            self.last_lints = None;
        }
        events
    }
}

/// One tracked suggestion.
struct Item {
    info: SuggestionInfo,
    suggestions: Vec<Suggestion>,
    /// The sentence when the suggestion was shown.
    original_sentence: Vec<char>,
    /// The underlined text in `original_sentence`.
    original_lint: Span<char>,
    /// The part of `original_sentence` that `region` replaces.
    original_region: Span<char>,
    /// The underlined text in the field text. After an edit touched it, the changed region
    /// around it.
    region: Span<char>,
    /// The sentence in the field text.
    sentence: Span<char>,
    /// An edit touched the underlined text. The item waits for the text to settle.
    touched: bool,
    /// An edit that touched the underlined text also changed text outside the sentence.
    left_sentence: bool,
    /// The first poll that did not contain this untouched item, since it was last contained.
    missing_since: Option<Instant>,
    /// The polls did not contain this item for [`MISSING_TIME`]. An edit of its text gives no
    /// event.
    withdrawn: bool,
}

/// The result of the comparison of a pending item.
enum Resolution {
    /// The text is the original text again: keep tracking the item.
    Unchanged,
    /// Stop tracking the item without an event.
    Drop,
    Event(Box<Event>),
}

impl Item {
    fn new(info: SuggestionInfo, lint: &Lint, chars: &[char], sentence: Span<char>) -> Self {
        let original_lint = Span::new(
            lint.span.start - sentence.start,
            lint.span.end - sentence.start,
        );

        Self {
            info,
            suggestions: lint.suggestions.clone(),
            original_sentence: chars[sentence.start..sentence.end].to_vec(),
            original_lint,
            original_region: original_lint,
            region: lint.span,
            sentence,
            touched: false,
            left_sentence: false,
            missing_since: None,
            withdrawn: false,
        }
    }

    /// Whether the last polls did not contain this item.
    fn is_missing(&self) -> bool {
        self.missing_since.is_some() || self.withdrawn
    }

    /// Whether this untouched item is the suggestion of `lint` of the rule `rule`.
    fn is_at(&self, rule: &str, lint: &Lint) -> bool {
        !self.touched
            && self.info.rule == rule
            && self.region == lint.span
            && self.suggestions == lint.suggestions
    }

    /// Moves the item through `edit`. `new_chars` is the text after the edit.
    fn follow(&mut self, edit: &TextEdit, new_chars: &[char]) {
        let moved = edit
            .map_span(self.region)
            .filter(|_| !self.continues_insertion(edit, new_chars));

        match moved {
            Some(region) => self.region = region,
            None => {
                self.left_sentence |=
                    edit.start() < self.sentence.start || edit.old_end() > self.sentence.end;

                // The chars around the region that the edit replaced become part of it.
                let left = self.region.start.saturating_sub(edit.start());
                let right = edit.old_end().saturating_sub(self.region.end);
                self.original_region = Span::new(
                    self.original_region.start.saturating_sub(left),
                    (self.original_region.end + right).min(self.original_sentence.len()),
                );
                self.region = grown(self.region, edit);
                self.touched = true;
                self.missing_since = None;
            }
        }

        self.sentence = if edit.old_end() <= self.sentence.start {
            Span::new(
                self.sentence.start - edit.old_end() + edit.new_end(),
                self.sentence.end - edit.old_end() + edit.new_end(),
            )
        } else if edit.start() > self.sentence.end {
            self.sentence
        } else {
            grown(self.sentence, edit)
        };
    }

    /// Whether `edit` inserts the start of an `InsertAfter` suggestion right after the region.
    /// A separator inserted after a word does not touch the word, but a comma that the
    /// suggestion asks for is the fix.
    fn continues_insertion(&self, edit: &TextEdit, new_chars: &[char]) -> bool {
        if edit.start() != self.region.end || edit.old_end() != edit.start() {
            return false;
        }
        let Some(inserted) = new_chars.get(edit.start()..edit.new_end()) else {
            return false;
        };

        self.suggestions.iter().any(|suggestion| match suggestion {
            Suggestion::InsertAfter(text) => {
                !inserted.is_empty() && (text.starts_with(inserted) || inserted.starts_with(text))
            }
            _ => false,
        })
    }

    /// Compares the region with the original text and the suggestions.
    fn resolve(&self, chars: &[char]) -> Resolution {
        let gone = |reason| {
            Resolution::Event(Box::new(Event::Gone {
                suggestion: self.info.clone(),
                reason,
            }))
        };
        if self.left_sentence {
            return gone(GoneReason::ChangedTooMuch);
        }
        let (Some(now), Some(original)) = (
            self.region.try_get_content(chars),
            self.original_region
                .try_get_content(&self.original_sentence),
        ) else {
            return gone(GoneReason::ChangedTooMuch);
        };

        if now == original {
            return Resolution::Unchanged;
        }
        let now_text: String = now.iter().collect();
        if normalized(&now_text) == normalized(&original.iter().collect::<String>()) {
            return Resolution::Drop;
        }

        if let Some(suggestion) = self
            .suggestions
            .iter()
            .find(|suggestion| normalized(&now_text) == normalized(&self.expected(suggestion)))
        {
            return Resolution::Event(Box::new(Event::AppliedManually {
                suggestion: self.info.clone(),
                applied: suggestion_text(suggestion),
            }));
        }

        if normalized(&now_text).is_empty() {
            return gone(GoneReason::Deleted);
        }

        Resolution::Event(Box::new(Event::FixedDifferently {
            suggestion: self.info.clone(),
            new_text: now_text,
            new_sentence: self.sentence.get_content_string(chars),
        }))
    }

    /// The text of the region if the user had applied `suggestion` and changed nothing else.
    fn expected(&self, suggestion: &Suggestion) -> String {
        let edit = suggestion_edit(self.original_lint, suggestion);
        let region = self.original_region;

        self.original_sentence[region.start..edit.span.start]
            .iter()
            .copied()
            .chain(edit.text.chars())
            .chain(
                self.original_sentence[edit.span.end..region.end]
                    .iter()
                    .copied(),
            )
            .collect()
    }

    /// Makes the pending item an untouched item again. Its region has the original text.
    fn reset(&mut self) {
        let start = self.region.start + self.original_lint.start - self.original_region.start;
        self.region = Span::new(start, start + self.original_lint.len());
        self.original_region = self.original_lint;
        self.touched = false;
        self.left_sentence = false;
    }
}

/// The keys of the suggestions that were logged as `shown`, oldest first.
#[derive(Default)]
struct ShownKeys {
    keys: HashSet<u64>,
    order: VecDeque<u64>,
}

impl ShownKeys {
    /// Adds the key of `info`. Returns whether it is new.
    fn insert(&mut self, info: &SuggestionInfo) -> bool {
        let key = suggestion_key(info);
        if !self.keys.insert(key) {
            return false;
        }
        self.order.push_back(key);
        if self.order.len() > MAX_SHOWN_KEYS
            && let Some(oldest) = self.order.pop_front()
        {
            self.keys.remove(&oldest);
        }
        true
    }
}

/// The key of a suggestion: its app, rule, sentence, place in the sentence and suggestions.
fn suggestion_key(info: &SuggestionInfo) -> u64 {
    let mut hasher = DefaultHasher::new();
    (
        &info.app,
        &info.rule,
        &info.sentence,
        info.span.start,
        info.span.end,
        &info.suggestions,
    )
        .hash(&mut hasher);
    hasher.finish()
}

/// The suggestion that an action event ends, if any.
fn ended_suggestion(event: &Event) -> Option<&SuggestionInfo> {
    match event {
        Event::Applied { suggestion, .. } | Event::AddedToDictionary { suggestion, .. } => {
            Some(suggestion)
        }
        Event::Ignored(suggestion) | Event::RuleDisabled(suggestion) => Some(suggestion),
        _ => None,
    }
}

/// The keys of the suggestions that an action ended, with the time of the action. A key
/// counts for [`ENDED_TIME`].
#[derive(Default)]
struct EndedKeys {
    keys: Vec<(u64, Instant)>,
}

impl EndedKeys {
    fn insert(&mut self, key: u64, now: Instant) {
        self.keys
            .retain(|(old, at)| *old != key && now.duration_since(*at) < ENDED_TIME);
        self.keys.push((key, now));
    }

    fn contains(&self, key: u64, now: Instant) -> bool {
        self.keys
            .iter()
            .any(|(ended, at)| *ended == key && now.duration_since(*at) < ENDED_TIME)
    }
}

/// The field with the id `id` in `fields`, created when it is new. It becomes the most recent
/// field. When a new field makes the list too long, the oldest field is forgotten: the events
/// are the results of its pending items, compared with its last text.
fn field_by_id<'a>(
    fields: &'a mut Vec<Field>,
    id: u64,
    app: &str,
    text: &str,
    now: Instant,
) -> (&'a mut Field, Vec<Event>) {
    let field = match fields.iter().position(|field| field.id == id) {
        Some(index) => {
            let mut field = fields.remove(index);
            field.poll(now);
            field
        }
        None => Field::new(id, app, text, now),
    };
    fields.push(field);
    let events = if fields.len() > MAX_FIELDS {
        fields.remove(0).resolve()
    } else {
        Vec::new()
    };
    (fields.last_mut().unwrap(), events)
}

/// `span` after `edit`, grown to contain the changed chars.
fn grown(span: Span<char>, edit: &TextEdit) -> Span<char> {
    let end = if span.end >= edit.old_end() {
        span.end - edit.old_end() + edit.new_end()
    } else {
        edit.new_end()
    };
    Span::new(
        span.start.min(edit.start()),
        end.max(span.start.min(edit.start())),
    )
}

/// Whether two spans share a char.
fn overlaps(a: Span<char>, b: Span<char>) -> bool {
    a.start < b.end && b.start < a.end
}

/// Whether `new` replaces `old` with unrelated content: both are not empty, and the common
/// start and end are less than a quarter of the shorter text.
fn is_new_content(old: &str, new: &str, edit: &TextEdit) -> bool {
    let old_len = old.chars().count();
    let new_len = new.chars().count();
    let common = edit.start() + (old_len - edit.old_end());

    !old.trim().is_empty() && !new.trim().is_empty() && common * 4 < old_len.min(new_len)
}

/// The text with each run of whitespace as one space, without whitespace at the ends.
fn normalized(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::suggestion_log::event::{CharSpan, Source};

    /// A test session: one tracker and a clock.
    struct Session {
        tracker: Tracker,
        now: Instant,
    }

    impl Session {
        fn new() -> Self {
            Self {
                tracker: Tracker::default(),
                now: Instant::now(),
            }
        }

        /// One poll of the field `field` of the app "app".
        fn poll(&mut self, field: u64, text: &str, lints: &[(&str, Lint)]) -> Vec<Event> {
            self.poll_hidden(field, text, lints, &[])
        }

        fn poll_hidden(
            &mut self,
            field: u64,
            text: &str,
            lints: &[(&str, Lint)],
            hidden: &[Lint],
        ) -> Vec<Event> {
            let organized = lints.iter().fold(
                BTreeMap::new(),
                |mut organized: BTreeMap<String, Vec<Lint>>, (rule, lint)| {
                    organized
                        .entry(rule.to_string())
                        .or_default()
                        .push(lint.clone());
                    organized
                },
            );
            self.now += Duration::from_millis(16);
            self.tracker.observe(
                Observation {
                    field,
                    app: "app",
                    text,
                    lints: &organized,
                    hidden,
                },
                self.now,
            )
        }

        /// Types `steps` one after the other, with a short pause between them.
        fn type_steps(&mut self, field: u64, steps: &[&str]) -> Vec<Event> {
            steps
                .iter()
                .flat_map(|text| self.poll(field, text, &[]))
                .collect()
        }

        /// Polls `field` with `text` and `lints` every 100 ms, until `time` has passed.
        fn wait(
            &mut self,
            field: u64,
            text: &str,
            lints: &[(&str, Lint)],
            time: Duration,
        ) -> Vec<Event> {
            // With the 16 ms of each poll, one poll every 100 ms.
            let end = self.now + time;
            let mut events = Vec::new();
            while self.now < end {
                self.now += Duration::from_millis(84);
                events.extend(self.poll(field, text, lints));
            }
            events
        }

        /// Polls `field` without lints for the settle time.
        fn settle(&mut self, field: u64, text: &str) -> Vec<Event> {
            self.wait(field, text, &[], SETTLE_TIME)
        }

        fn action(&mut self, action: UserAction) -> Vec<Event> {
            self.tracker.action(&action, self.now)
        }
    }

    /// A lint on the `nth` (from 0) occurrence of `word` in `text`.
    fn lint_on(text: &str, word: &str, nth: usize, suggestions: &[Suggestion]) -> Lint {
        let (byte, _) = text.match_indices(word).nth(nth).unwrap();
        let start = text[..byte].chars().count();
        Lint {
            span: Span::new(start, start + word.chars().count()),
            suggestions: suggestions.to_vec(),
            message: format!("A message about “{word}”."),
            ..Lint::default()
        }
    }

    fn replace(text: &str) -> Suggestion {
        Suggestion::ReplaceWith(text.chars().collect())
    }

    const TEXT: &str = "I saw teh cat. We go home now.";

    fn teh() -> (&'static str, Lint) {
        (
            "SpellCheck",
            lint_on(TEXT, "teh", 0, &[replace("the"), replace("ten")]),
        )
    }

    /// The name of each event.
    fn names(events: &[Event]) -> Vec<&'static str> {
        events
            .iter()
            .map(|event| match event {
                Event::Shown(_) => "shown",
                Event::Applied { .. } => "applied",
                Event::Ignored(_) => "ignored",
                Event::AddedToDictionary { .. } => "added_to_dictionary",
                Event::RuleDisabled(_) => "rule_disabled",
                Event::FixAll { .. } => "fix_all",
                Event::FixedDifferently { .. } => "fixed_differently",
                Event::AppliedManually { .. } => "applied_manually",
                Event::Gone { .. } => "gone",
                Event::LlmCheck { .. } => "llm_check",
                Event::Flow { .. } => "flow",
            })
            .collect()
    }

    #[test]
    fn shown_is_logged_once_over_many_polls() {
        let mut session = Session::new();

        let events: Vec<Event> = (0..50)
            .flat_map(|_| session.poll(1, TEXT, &[teh()]))
            .collect();

        assert_eq!(names(&events), ["shown"]);
        let Event::Shown(info) = &events[0] else {
            unreachable!()
        };
        assert_eq!(info.app, "app");
        assert_eq!(info.source, Source::Harper);
        assert_eq!(info.rule, "SpellCheck");
        assert_eq!(info.sentence, "I saw teh cat.");
        assert_eq!(info.span, CharSpan { start: 6, end: 9 });
        assert_eq!(info.text, "teh");
        assert_eq!(
            info.suggestions,
            ["Replace with: “the”", "Replace with: “ten”"]
        );
        assert_eq!(info.message, "A message about “teh”.");
        assert!(!info.hidden);
    }

    #[test]
    fn shown_is_not_repeated_after_another_field_or_an_edit_in_another_sentence() {
        let mut session = Session::new();
        assert_eq!(names(&session.poll(1, TEXT, &[teh()])), ["shown"]);

        // Field A, then field B, then field A with the same text.
        let other = "Another field.";
        assert!(session.poll(2, other, &[]).is_empty());
        assert!(session.poll(1, TEXT, &[teh()]).is_empty());

        // An edit in the second sentence moves nothing before it.
        let edited = "I saw teh cat. We go home now!!";
        let lint = lint_on(edited, "teh", 0, &teh().1.suggestions);
        assert!(
            session
                .poll(1, edited, &[("SpellCheck", lint.clone())])
                .is_empty()
        );
        // An edit before the lint moves it.
        let edited = "Hi. I saw teh cat. We go home now!!";
        let lint = lint_on(edited, "teh", 0, &teh().1.suggestions);
        assert!(session.poll(1, edited, &[("SpellCheck", lint)]).is_empty());
        assert!(session.settle(1, edited).is_empty());
    }

    #[test]
    fn a_hidden_llm_fix_is_shown_as_hidden() {
        let mut session = Session::new();
        let llm = lint_on(TEXT, "teh", 0, &[replace("the")]);

        let events = session.poll_hidden(1, TEXT, &[teh()], &[llm]);

        assert_eq!(names(&events), ["shown", "shown"]);
        let Event::Shown(info) = &events[1] else {
            unreachable!()
        };
        assert_eq!(info.source, Source::Llm);
        assert_eq!(info.rule, LLM_ORIGIN_TAG);
        assert!(info.hidden);
    }

    #[test]
    fn a_focus_change_gives_no_gone_or_fixed_differently() {
        let mut session = Session::new();
        session.poll(1, TEXT, &[teh()]);

        // The focus moves to another field and app, and stays there.
        let events: Vec<Event> = (0..400)
            .flat_map(|_| session.poll(2, "Something else entirely", &[]))
            .collect();
        assert!(events.is_empty());

        // The focus comes back.
        assert!(session.poll(1, TEXT, &[teh()]).is_empty());
        assert!(session.settle(1, TEXT).is_empty());
    }

    #[test]
    fn typing_a_suggestion_key_by_key_gives_one_applied_manually_after_the_settle_time() {
        let mut session = Session::new();
        session.poll(1, TEXT, &[teh()]);

        let events = session.type_steps(
            1,
            &[
                "I saw te cat. We go home now.",
                "I saw t cat. We go home now.",
                "I saw th cat. We go home now.",
                "I saw the cat. We go home now.",
            ],
        );
        assert!(events.is_empty());

        // Nothing before the settle time.
        assert!(
            session
                .wait(
                    1,
                    "I saw the cat. We go home now.",
                    &[],
                    SETTLE_TIME - Duration::from_millis(300),
                )
                .is_empty()
        );

        let events = session.settle(1, "I saw the cat. We go home now.");
        assert_eq!(names(&events), ["applied_manually"]);
        let Event::AppliedManually {
            suggestion,
            applied,
        } = &events[0]
        else {
            unreachable!()
        };
        assert_eq!(applied, "Replace with: “the”");
        assert_eq!(suggestion.text, "teh");

        assert!(
            session
                .settle(1, "I saw the cat. We go home now.")
                .is_empty()
        );
    }

    #[test]
    fn other_text_gives_fixed_differently_with_that_text() {
        let mut session = Session::new();
        session.poll(1, TEXT, &[teh()]);

        session.type_steps(
            1,
            &[
                "I saw t cat. We go home now.",
                "I saw a cat. We go home now.",
            ],
        );
        let events = session.settle(1, "I saw a cat. We go home now.");

        assert_eq!(names(&events), ["fixed_differently"]);
        let Event::FixedDifferently {
            new_text,
            new_sentence,
            ..
        } = &events[0]
        else {
            unreachable!()
        };
        assert_eq!(new_text, "a");
        assert_eq!(new_sentence, "I saw a cat.");
    }

    #[test]
    fn a_deleted_word_is_gone() {
        let mut session = Session::new();
        session.poll(1, TEXT, &[teh()]);

        session.type_steps(1, &["I saw cat. We go home now."]);
        let events = session.settle(1, "I saw cat. We go home now.");

        assert_eq!(names(&events), ["gone"]);
        assert!(matches!(
            events[0],
            Event::Gone {
                reason: GoneReason::Deleted,
                ..
            }
        ));
    }

    #[test]
    fn a_typed_remove_suggestion_is_applied_manually() {
        let text = "We go the the store.";
        let lint = lint_on(text, "the ", 1, &[Suggestion::Remove]);
        let mut session = Session::new();
        session.poll(1, text, &[("RepeatedWords", lint)]);

        session.type_steps(1, &["We go the store."]);
        let events = session.settle(1, "We go the store.");

        assert_eq!(names(&events), ["applied_manually"]);
    }

    #[test]
    fn a_typed_insert_after_suggestion_is_applied_manually() {
        let text = "However we went home.";
        let lint = lint_on(
            text,
            "However",
            0,
            &[Suggestion::InsertAfter(",".chars().collect())],
        );
        let mut session = Session::new();
        session.poll(1, text, &[("Comma", lint)]);

        session.type_steps(1, &["However, we went home."]);
        let events = session.settle(1, "However, we went home.");

        assert_eq!(names(&events), ["applied_manually"]);
    }

    #[test]
    fn a_separator_after_an_underlined_word_does_not_touch_it() {
        let text = "I saw teh";
        let lint = lint_on(text, "teh", 0, &[replace("the")]);
        let mut session = Session::new();
        session.poll(1, text, &[("SpellCheck", lint)]);

        session.type_steps(1, &["I saw teh ", "I saw teh c", "I saw teh ca"]);

        assert!(session.settle(1, "I saw teh ca").is_empty());
    }

    #[test]
    fn an_edit_elsewhere_after_the_fix_does_not_change_the_result() {
        let mut session = Session::new();
        session.poll(1, TEXT, &[teh()]);

        session.type_steps(
            1,
            &[
                "I saw tha cat. We go home now.",
                "I saw the cat. We go home now.",
                "I saw the cat. We went home now.",
                "Hello. I saw the cat. We went home now.",
            ],
        );
        let events = session.settle(1, "Hello. I saw the cat. We went home now.");

        assert_eq!(names(&events), ["applied_manually"]);
    }

    #[test]
    fn the_same_word_typed_again_gives_nothing() {
        let mut session = Session::new();
        session.poll(1, TEXT, &[teh()]);

        session.type_steps(
            1,
            &[
                "I saw te cat. We go home now.",
                "I saw t cat. We go home now.",
                "I saw te cat. We go home now.",
                TEXT,
            ],
        );
        assert!(session.settle(1, TEXT).is_empty());

        // The suggestion is still tracked: a later fix is logged once.
        session.poll(1, TEXT, &[teh()]);
        session.type_steps(1, &["I saw the cat. We go home now."]);
        assert_eq!(
            names(&session.settle(1, "I saw the cat. We go home now.")),
            ["applied_manually"]
        );
    }

    #[test]
    fn a_cleared_field_makes_all_suggestions_gone() {
        let text = "We go the the store.";
        let repeated = lint_on(text, "the ", 1, &[Suggestion::Remove]);
        let go = lint_on(text, "go", 0, &[replace("went")]);
        let mut session = Session::new();
        session.poll(1, text, &[("RepeatedWords", repeated), ("LocalLlm", go)]);

        // The message is sent: the field is empty at once.
        let events = session.type_steps(1, &[""]);

        assert_eq!(names(&events), ["gone", "gone"]);
        assert!(events.iter().all(|event| matches!(
            event,
            Event::Gone {
                reason: GoneReason::Cleared,
                ..
            }
        )));

        // The next message, typed before the settle time, does not change the result.
        session.type_steps(1, &["H", "Hi", "Hi there"]);
        assert!(session.settle(1, "Hi there").is_empty());
    }

    #[test]
    fn an_edit_past_the_sentence_is_gone() {
        let mut session = Session::new();
        session.poll(1, TEXT, &[teh()]);

        // "teh cat. We" is replaced by one word.
        session.type_steps(1, &["I saw dogs go home now."]);
        let events = session.settle(1, "I saw dogs go home now.");

        assert_eq!(names(&events), ["gone"]);
        assert!(matches!(
            events[0],
            Event::Gone {
                reason: GoneReason::ChangedTooMuch,
                ..
            }
        ));
    }

    #[test]
    fn unrelated_new_content_gives_nothing() {
        let mut session = Session::new();
        session.poll(1, TEXT, &[teh()]);

        // Another chat channel in the same message field.
        session.type_steps(1, &["Lunch at noon tomorrow?"]);
        assert!(session.settle(1, "Lunch at noon tomorrow?").is_empty());

        // Back in the first channel: the suggestion is known.
        assert!(session.poll(1, TEXT, &[teh()]).is_empty());
    }

    #[test]
    fn char_offsets_work_after_an_emoji() {
        let text = "🎉 I saw teh cat.";
        let lint = lint_on(text, "teh", 0, &[replace("the")]);
        let mut session = Session::new();
        let events = session.poll(1, text, &[("SpellCheck", lint)]);
        let Event::Shown(info) = &events[0] else {
            unreachable!()
        };
        assert_eq!(info.text, "teh");
        assert_eq!(info.sentence, "🎉 I saw teh cat.");
        assert_eq!(info.span, CharSpan { start: 8, end: 11 });

        session.type_steps(1, &["🎉 I saw th cat.", "🎉 I saw the cat."]);
        assert_eq!(
            names(&session.settle(1, "🎉 I saw the cat.")),
            ["applied_manually"]
        );
    }

    #[test]
    fn popup_apply_gives_applied_and_no_applied_manually() {
        let mut session = Session::new();
        let (rule, lint) = teh();
        session.poll(1, TEXT, &[teh()]);

        let events = session.action(UserAction::Applied {
            rule_name: rule.to_owned(),
            lint,
            source_text: TEXT.to_owned(),
            suggestion: replace("the"),
        });
        assert_eq!(names(&events), ["applied"]);
        let Event::Applied {
            suggestion,
            applied,
            how,
        } = &events[0]
        else {
            unreachable!()
        };
        assert_eq!(suggestion.text, "teh");
        assert_eq!(applied, "Replace with: “the”");
        assert_eq!(*how, How::Popup);

        let fixed = "I saw the cat. We go home now.";
        assert!(session.poll(1, fixed, &[]).is_empty());
        assert!(session.settle(1, fixed).is_empty());
    }

    #[test]
    fn fix_all_gives_the_edits_and_applied_for_visible_and_hidden_suggestions() {
        let text = "I saw teh cat and we go home.";
        let teh = lint_on(text, "teh", 0, &[replace("the")]);
        let go_hidden = lint_on(text, "go", 0, &[replace("went")]);
        let go = lint_on(text, "go", 0, &[replace("go to"), replace("going")]);
        let mut session = Session::new();
        session.poll_hidden(
            1,
            text,
            &[("SpellCheck", teh.clone()), ("SomeRule", go)],
            &[go_hidden],
        );

        let part = |lint: &Lint, new: &str| FixEdit {
            span: lint.span,
            text: new.to_owned(),
        };
        let teh_part = part(&teh, "the");
        let go_part = part(&lint_on(text, "go", 0, &[]), "went");
        let edits = vec![LineEdit {
            combined: FixEdit {
                span: Span::new(teh_part.span.start, go_part.span.end),
                text: "the cat and we went".to_owned(),
            },
            parts: vec![teh_part, go_part],
        }];

        let events = session.action(UserAction::FixAll {
            source_text: text.to_owned(),
            result: FixAllResult::Written(edits),
        });

        assert_eq!(names(&events), ["fix_all", "applied", "applied"]);
        let Event::FixAll {
            outcome,
            edits,
            app,
            ..
        } = &events[0]
        else {
            unreachable!()
        };
        assert_eq!(*outcome, FixAllOutcome::Written);
        assert_eq!(app, "app");
        assert_eq!(
            edits,
            &[
                FixAllEdit {
                    span: CharSpan { start: 6, end: 9 },
                    old_text: "teh".to_owned(),
                    new_text: "the".to_owned(),
                },
                FixAllEdit {
                    span: CharSpan { start: 21, end: 23 },
                    old_text: "go".to_owned(),
                    new_text: "went".to_owned(),
                },
            ]
        );
        let applied: Vec<(&str, bool, How)> = events[1..]
            .iter()
            .map(|event| match event {
                Event::Applied {
                    suggestion, how, ..
                } => (suggestion.text.as_str(), suggestion.hidden, *how),
                _ => unreachable!(),
            })
            .collect();
        assert_eq!(
            applied,
            [("teh", false, How::FixAll), ("go", true, How::FixAll)]
        );

        // The written text is no manual edit. The other suggestion on "go" is dropped.
        let fixed = "I saw the cat and we went home.";
        assert!(session.poll(1, fixed, &[]).is_empty());
        assert!(session.settle(1, fixed).is_empty());
    }

    #[test]
    fn fix_all_of_two_fixes_in_one_sentence_gives_no_second_event_when_the_old_text_comes_back() {
        // The case from the log: "Fix all" moves "a few times" with two LLM fixes. The app shows
        // the written text only after some polls, and until then the overlay shows the old
        // lints on the old text.
        let text = "run a few times the tests job on the pr.";
        let remove = lint_on(text, " a few times", 0, &[Suggestion::Remove]);
        let insert = lint_on(text, "job", 0, &[replace("job a few times")]);
        let lints = [("LocalLlm", remove.clone()), ("LocalLlm", insert.clone())];
        let mut session = Session::new();
        assert_eq!(names(&session.poll(1, text, &lints)), ["shown", "shown"]);

        let parts = vec![
            FixEdit {
                span: remove.span,
                text: String::new(),
            },
            FixEdit {
                span: insert.span,
                text: "job a few times".to_owned(),
            },
        ];
        let edits = vec![LineEdit {
            combined: FixEdit {
                span: Span::new(remove.span.start, insert.span.end),
                text: " the tests job a few times".to_owned(),
            },
            parts,
        }];
        let events = session.action(UserAction::FixAll {
            source_text: text.to_owned(),
            result: FixAllResult::Written(edits),
        });
        assert_eq!(names(&events), ["fix_all", "applied", "applied"]);

        let fixed = "run the tests job a few times on the pr.";
        let mut later = session.wait(1, text, &lints, Duration::from_millis(300));
        later.extend(session.poll(1, fixed, &[]));
        later.extend(session.settle(1, fixed));
        assert!(later.is_empty(), "{:?}", names(&later));
    }

    #[test]
    fn a_suggestion_ended_by_an_action_is_tracked_again_after_the_ended_time() {
        let mut session = Session::new();
        let (rule, lint) = teh();
        session.poll(1, TEXT, &[teh()]);
        session.action(UserAction::Ignored {
            rule_name: rule.to_owned(),
            lint,
            source_text: TEXT.to_owned(),
        });

        assert!(session.wait(1, TEXT, &[teh()], ENDED_TIME / 2).is_empty());
        session.now += ENDED_TIME;
        session.poll(1, TEXT, &[teh()]);
        let edited = "I saw tha cat. We go home now.";
        session.poll(1, edited, &[]);
        assert_eq!(names(&session.settle(1, edited)), ["fixed_differently"]);
    }

    #[test]
    fn fix_all_without_a_write_gives_one_event_with_the_reason() {
        let results = [
            (FixAllResult::NothingToFix, FixAllOutcome::NothingToFix),
            (FixAllResult::TextChanged, FixAllOutcome::TextChanged),
            (FixAllResult::Cancelled, FixAllOutcome::Cancelled),
            (FixAllResult::Busy, FixAllOutcome::Busy),
            (
                FixAllResult::WriteFailed {
                    edits: Vec::new(),
                    error: "no access".to_owned(),
                },
                FixAllOutcome::WriteFailed,
            ),
        ];

        for (result, expected) in results {
            let mut session = Session::new();
            session.poll(1, TEXT, &[teh()]);

            let events = session.action(UserAction::FixAll {
                source_text: TEXT.to_owned(),
                result,
            });

            assert_eq!(names(&events), ["fix_all"]);
            let Event::FixAll { outcome, error, .. } = &events[0] else {
                unreachable!()
            };
            assert_eq!(*outcome, expected);
            assert_eq!(error.is_some(), expected == FixAllOutcome::WriteFailed);
        }
    }

    #[test]
    fn fix_all_preview_gives_the_edits_and_keeps_the_suggestions() {
        let teh_edit = FixEdit {
            span: teh().1.span,
            text: "the".to_owned(),
        };
        let edits = vec![LineEdit {
            combined: teh_edit.clone(),
            parts: vec![teh_edit],
        }];
        let results = [
            (
                FixAllResult::PreviewShown(edits.clone()),
                FixAllOutcome::PreviewShown,
            ),
            (
                FixAllResult::PreviewCancelled(edits),
                FixAllOutcome::PreviewCancelled,
            ),
        ];

        for (result, expected) in results {
            let mut session = Session::new();
            session.poll(1, TEXT, &[teh()]);

            let events = session.action(UserAction::FixAll {
                source_text: TEXT.to_owned(),
                result,
            });

            assert_eq!(names(&events), ["fix_all"]);
            let Event::FixAll { outcome, edits, .. } = &events[0] else {
                unreachable!()
            };
            assert_eq!(*outcome, expected);
            assert_eq!(
                edits,
                &[FixAllEdit {
                    span: CharSpan { start: 6, end: 9 },
                    old_text: "teh".to_owned(),
                    new_text: "the".to_owned(),
                }]
            );

            // Nothing was written: a later manual fix is still found.
            let fixed = "I saw the cat. We go home now.";
            session.poll(1, fixed, &[]);
            assert_eq!(names(&session.settle(1, fixed)), ["applied_manually"]);
        }
    }

    #[test]
    fn popup_actions_end_the_tracking() {
        let actions: [fn(String, Lint) -> UserAction; 3] = [
            |rule_name, lint| UserAction::Ignored {
                rule_name,
                lint,
                source_text: TEXT.to_owned(),
            },
            |rule_name, lint| UserAction::AddedToDictionary {
                rule_name,
                lint,
                source_text: TEXT.to_owned(),
                word: "teh".to_owned(),
            },
            |rule_name, lint| UserAction::RuleDisabled {
                rule_name,
                lint,
                source_text: TEXT.to_owned(),
            },
        ];

        for (action, expected) in
            actions
                .into_iter()
                .zip(["ignored", "added_to_dictionary", "rule_disabled"])
        {
            let mut session = Session::new();
            session.poll(1, TEXT, &[teh()]);
            let (rule, lint) = teh();

            let events = session.action(action(rule.to_owned(), lint));
            assert_eq!(names(&events), [expected]);
            let info = match &events[0] {
                Event::Ignored(info) | Event::RuleDisabled(info) => info,
                Event::AddedToDictionary { suggestion, word } => {
                    assert_eq!(word, "teh");
                    suggestion
                }
                _ => unreachable!(),
            };
            assert_eq!(info.rule, "SpellCheck");
            assert_eq!(info.app, "app");

            // A later edit of the word gives no event.
            session.type_steps(1, &["I saw cat. We go home now."]);
            assert!(session.settle(1, "I saw cat. We go home now.").is_empty());
        }
    }

    #[test]
    fn an_action_on_an_unknown_lint_uses_the_lint() {
        let mut tracker = Tracker::default();
        let (rule, lint) = teh();

        let events = tracker.action(
            &UserAction::Ignored {
                rule_name: rule.to_owned(),
                lint,
                source_text: TEXT.to_owned(),
            },
            Instant::now(),
        );

        let [Event::Ignored(info)] = events.as_slice() else {
            panic!("one ignored event expected");
        };
        assert_eq!(info.app, "");
        assert_eq!(info.sentence, "I saw teh cat.");
        assert_eq!(info.text, "teh");
    }

    #[test]
    fn an_edit_after_the_suggestion_disappeared_gives_nothing() {
        let text = "I saw a apple.";
        let lint = lint_on(text, "a", 1, &[replace("an")]);
        let mut session = Session::new();
        assert_eq!(names(&session.poll(1, text, &[("AnA", lint)])), ["shown"]);

        // "apple" becomes "pear": the suggestion on "a" is not shown anymore.
        session.type_steps(1, &["I saw a pear."]);
        assert!(
            session
                .wait(1, "I saw a pear.", &[], MISSING_TIME)
                .is_empty()
        );

        session.type_steps(1, &["I saw one pear."]);
        assert!(session.settle(1, "I saw one pear.").is_empty());
    }

    #[test]
    fn a_slow_llm_check_of_an_edited_sentence_keeps_the_suggestion() {
        let text = "We go home.";
        let mut session = Session::new();
        assert_eq!(
            names(&session.poll(
                1,
                text,
                &[(LLM_ORIGIN_TAG, lint_on(text, "go", 0, &[replace("went")]))]
            )),
            ["shown"]
        );

        // The user adds " now" to the sentence over 4 s. The LLM lint is not shown until the new check of the
        // sentence is done, 3.5 s later.
        let mut events = Vec::new();
        for typed in [
            "We go home .",
            "We go home n.",
            "We go home no.",
            "We go home now.",
        ] {
            events.extend(session.wait(1, typed, &[], Duration::from_secs(1)));
        }
        let edited = "We go home now.";
        events.extend(session.wait(1, edited, &[], Duration::from_millis(3500)));
        let moved = lint_on(edited, "go", 0, &[replace("went")]);
        events.extend(session.poll(1, edited, &[(LLM_ORIGIN_TAG, moved)]));
        assert!(events.is_empty(), "{:?}", names(&events));

        // The suggestion is tracked again: a fix by hand is logged.
        session.type_steps(1, &["We went home now."]);
        assert_eq!(
            names(&session.settle(1, "We went home now.")),
            ["applied_manually"]
        );
    }

    #[test]
    fn a_cleared_field_gives_no_gone_for_a_suggestion_that_is_not_on_screen() {
        let text = "I saw a apple.";
        let lint = lint_on(text, "a", 1, &[replace("an")]);
        let mut session = Session::new();
        session.poll(1, text, &[("AnA", lint)]);

        // "apple" becomes "pear", and the message is sent 1 s later.
        session.type_steps(1, &["I saw a pear."]);
        assert!(
            session
                .wait(1, "I saw a pear.", &[], Duration::from_secs(1))
                .is_empty()
        );

        assert!(session.type_steps(1, &[""]).is_empty());
    }

    #[test]
    fn a_pending_edit_settles_when_the_polls_are_slow() {
        let mut session = Session::new();
        session.poll(1, TEXT, &[teh()]);

        // A long text: each read takes 1.05 s.
        let fixed = "I saw the cat. We go home now.";
        let mut events = session.poll(1, fixed, &[]);
        for _ in 0..10 {
            session.now += Duration::from_millis(1050);
            events.extend(session.poll(1, fixed, &[]));
        }

        assert_eq!(names(&events), ["applied_manually"]);
    }

    #[test]
    fn a_suggestion_that_comes_back_before_the_missing_time_stays_tracked() {
        let mut session = Session::new();
        session.poll(1, TEXT, &[teh()]);

        // The lint is not shown for a short time, for example while the user types next to it.
        session.wait(1, TEXT, &[], MISSING_TIME - Duration::from_millis(500));
        session.poll(1, TEXT, &[teh()]);
        session.wait(1, TEXT, &[], MISSING_TIME - Duration::from_millis(500));

        session.type_steps(1, &["I saw the cat. We go home now."]);
        assert_eq!(
            names(&session.settle(1, "I saw the cat. We go home now.")),
            ["applied_manually"]
        );
    }

    #[test]
    fn a_new_suggestion_of_the_same_rule_replaces_the_old_one() {
        let text = "We go home.";
        let first = lint_on(text, "go", 0, &[replace("went")]);
        let second = lint_on(text, "go", 0, &[replace("are going")]);
        let mut session = Session::new();
        session.poll(1, text, &[(LLM_ORIGIN_TAG, first)]);

        // A new LLM check gives another suggestion at the same place.
        let events = session.poll(1, text, &[(LLM_ORIGIN_TAG, second)]);
        assert_eq!(names(&events), ["shown"]);

        session.type_steps(1, &["We are going home."]);
        let events = session.settle(1, "We are going home.");
        assert_eq!(names(&events), ["applied_manually"]);
        let Event::AppliedManually { applied, .. } = &events[0] else {
            unreachable!()
        };
        assert_eq!(applied, "Replace with: “are going”");
    }

    #[test]
    fn a_pending_edit_is_compared_only_when_its_field_is_polled_again() {
        let mut session = Session::new();
        session.poll(1, TEXT, &[teh()]);

        // The user deletes "eh" and switches to another app for longer than the settle time.
        session.type_steps(1, &["I saw t cat. We go home now."]);
        assert!(
            session
                .wait(2, "Another app", &[], SETTLE_TIME * 2)
                .is_empty()
        );

        // The user comes back and finishes the word.
        assert!(
            session
                .poll(1, "I saw t cat. We go home now.", &[])
                .is_empty()
        );
        session.type_steps(
            1,
            &[
                "I saw th cat. We go home now.",
                "I saw the cat. We go home now.",
            ],
        );
        assert_eq!(
            names(&session.settle(1, "I saw the cat. We go home now.")),
            ["applied_manually"]
        );
    }

    #[test]
    fn a_fix_right_before_the_field_is_cleared_is_applied_manually() {
        let mut session = Session::new();
        session.poll(1, TEXT, &[teh()]);

        // The user fixes the word and sends the message before the settle time.
        session.type_steps(1, &["I saw the cat. We go home now."]);
        let events = session.type_steps(1, &[""]);

        assert_eq!(names(&events), ["applied_manually"]);
    }

    #[test]
    fn a_hidden_suggestion_that_becomes_visible_is_not_hidden_anymore() {
        let mut session = Session::new();
        let llm = lint_on(TEXT, "teh", 0, &[replace("the")]);
        session.poll_hidden(1, TEXT, &[teh()], std::slice::from_ref(&llm));

        // The Harper lint is gone (for example after "add to dictionary"): the LLM lint shows.
        session.poll(1, TEXT, &[(LLM_ORIGIN_TAG, llm.clone())]);

        let events = session.action(UserAction::Applied {
            rule_name: LLM_ORIGIN_TAG.to_owned(),
            lint: llm,
            source_text: TEXT.to_owned(),
            suggestion: replace("the"),
        });
        let [Event::Applied { suggestion, .. }] = events.as_slice() else {
            panic!("one applied event expected");
        };
        assert!(!suggestion.hidden);
    }

    #[test]
    fn clear_forgets_everything() {
        let mut session = Session::new();
        session.poll(1, TEXT, &[teh()]);

        session.tracker.clear();

        assert_eq!(names(&session.poll(1, TEXT, &[teh()])), ["shown"]);
    }
}
