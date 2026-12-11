//! PROTOTYPE: runs the local LLM check (see [`harper_llm`]) for the highlighter and for the
//! editor window ([`EditorLlmCheck`]).
//!
//! The highlighter calls [`LlmWorker::lints`] for each text on each frame. That call never
//! waits for the LLM:
//! - It returns the lints of the sentences that are already in the checker's cache.
//! - When the text has not changed for [`LlmSettings::idle_ms`], it sends the other sentences
//!   to the LLM on a background thread. The results show on a later frame.
//!
//! The lookup result is kept per text until the text, the settings, the cache or the ignored
//! lints change, so most frames do not build a [`Document`].

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use harper_core::linting::Lint;
use harper_core::spell::{Dictionary, MutableDictionary};
use harper_core::{Dialect, Document, IgnoredLints};
use harper_llm::{LLM_ORIGIN_TAG, LlmChecker, LlmConfig, batches, is_unreachable_error, sentences};
use serde::Serialize;
use serde_json::json;
use tokio::runtime::{Builder, Runtime};

use crate::config::{Config, LlmSettings};
use crate::fix_all::{LlmSentence, LlmState};
use crate::suggestion_log::{SuggestionLog, llm_check_events, text_id};

/// Shorter sentences are not sent: in chat apps they are mostly greetings and short answers.
const MIN_SENTENCE_CHARS: usize = 15;

/// After a failed request, no new requests are sent for this time.
const RETRY_DELAY: Duration = Duration::from_secs(10);

/// "Fix all" waits at most this time for the LLM. After it, the LLM counts as not available.
const FIX_ALL_TIMEOUT: Duration = Duration::from_secs(15);

/// Maximum number of recent text states. Only the least recently used entry is evicted.
///
/// Limit: the editor window sends each visible paragraph as its own text. With more than
/// this number of visible non-empty paragraphs, the texts are removed on each lint run, so
/// no text becomes idle and no LLM check starts.
const MAX_TEXTS: usize = 64;

pub struct LlmWorker {
    checker: LlmChecker,
    runtime: Runtime,
    texts: HashMap<String, TextState>,
    /// Increases when the ignored lints may have changed.
    ignored_epoch: u64,
    /// No requests are sent before this time.
    retry_after: Arc<Mutex<Option<Instant>>>,
    /// The number of failed requests since the start.
    failures: Arc<AtomicU64>,
    /// PROTOTYPE: the last finished request could not reach the server (see
    /// [`Self::is_reachable`]).
    unreachable: Arc<AtomicBool>,
    /// PROTOTYPE: the number of requests that could not reach the server since the start.
    unreachable_failures: Arc<AtomicU64>,
    /// The log of the `llm_check` events. Only the highlighter has one.
    log: Option<SuggestionLog>,
}

/// The LLM side of one "Fix all" request (see [`LlmWorker::fix_all_state`]).
pub struct FixAllCheck {
    started: Instant,
    failures_at_start: u64,
    /// The checker's generation at the last lookup.
    last_generation: Option<u64>,
}

struct TextState {
    /// When the highlighter first saw this exact text. The text is "idle" after `idle_ms`.
    first_seen: Instant,
    last_used: Instant,
    key: Option<LookupKey>,
    lints: Vec<Lint>,
    /// Sentences that are not in the cache and were not sent yet.
    missing: Vec<String>,
}

/// Everything that can change the lookup result for one text.
#[derive(PartialEq)]
struct LookupKey {
    generation: u64,
    ignored_epoch: u64,
    config: LlmConfig,
    dialect: Dialect,
    /// PROTOTYPE: with [`LlmSettings::llm_only`] on, the number of requests that could not
    /// reach the server. A new such failure starts a new lookup, so that the failed sentences
    /// are sent again after [`RETRY_DELAY`] without a change of the text. Otherwise `0`.
    unreachable_failures: u64,
}

impl LlmWorker {
    pub fn new() -> Self {
        Self {
            checker: LlmChecker::default(),
            runtime: Builder::new_multi_thread()
                .worker_threads(1)
                .thread_name("harper-llm")
                .enable_all()
                .build()
                .expect("failed to build the LLM runtime"),
            texts: HashMap::new(),
            ignored_epoch: 0,
            retry_after: Default::default(),
            failures: Default::default(),
            unreachable: Default::default(),
            unreachable_failures: Default::default(),
            log: None,
        }
    }

    /// PROTOTYPE: whether the last finished request reached the LLM server (see
    /// [`harper_llm::is_unreachable_error`]). A request that failed because of a bad answer
    /// counts as reached. It is `true` before the first request.
    pub fn is_reachable(&self) -> bool {
        !self.unreachable.load(Ordering::SeqCst)
    }

    /// Writes one `llm_check` event per checked sentence to `log` while the log is enabled.
    pub fn with_log(mut self, log: SuggestionLog) -> Self {
        let active = log.clone();
        let recorder = log.clone();
        self.checker = self
            .checker
            .with_diagnostics(harper_llm::diagnostics::Diagnostics::new(
                move || active.is_enabled(),
                move |event| {
                    let mut data = event.data;
                    if let Some(fields) = data.as_object_mut() {
                        fields.insert("check_id".to_owned(), json!(event.check_id));
                        fields.insert("request_id".to_owned(), json!(event.request_id));
                    }
                    recorder.trace(event.stage, || data);
                },
            ));
        log.trace("diagnostics_started", || json!({"schema": 1, "version": env!("CARGO_PKG_VERSION"), "pid": std::process::id()}));
        self.log = Some(log);
        self
    }

    /// Call this when the ignored lints change.
    pub fn invalidate(&mut self) {
        self.ignored_epoch += 1;
    }

    /// Returns the LLM lints for `text` that are ready now, and starts the check of
    /// the other sentences when the text is idle. `make_document` is called only when
    /// the lookup must run again.
    pub fn lints(
        &mut self,
        settings: &LlmSettings,
        dialect: Dialect,
        text: &str,
        ignored_lints: &IgnoredLints,
        make_document: impl FnOnce() -> Document,
    ) -> Vec<Lint> {
        if !settings.check.enabled {
            return Vec::new();
        }

        if self.texts.len() >= MAX_TEXTS && !self.texts.contains_key(text) {
            let oldest = self
                .texts
                .iter()
                .min_by_key(|(_, state)| state.last_used)
                .map(|(key, _)| key.clone());
            if let Some(oldest) = oldest {
                self.texts.remove(&oldest);
                if let Some(log) = &self.log {
                    log.trace(
                        "worker_text_cache_evicted",
                        || json!({"text_id": text_id(&oldest), "entries": self.texts.len()}),
                    );
                }
            }
        }

        let key = LookupKey {
            generation: self.checker.generation(),
            ignored_epoch: self.ignored_epoch,
            config: settings.check.clone(),
            dialect,
            unreachable_failures: if settings.llm_only {
                self.unreachable_failures.load(Ordering::SeqCst)
            } else {
                0
            },
        };

        let may_send = self.may_send();
        let state = match self.texts.get_mut(text) {
            Some(state) => state,
            None => self
                .texts
                .entry(text.to_owned())
                .or_insert_with(|| TextState {
                    first_seen: Instant::now(),
                    last_used: Instant::now(),
                    key: None,
                    lints: Vec::new(),
                    missing: Vec::new(),
                }),
        };
        state.last_used = Instant::now();

        if state.key.as_ref() != Some(&key) {
            let started = Instant::now();
            let document = make_document();
            let document_us = started.elapsed().as_micros();
            let lookup_started = Instant::now();
            let lookup = self.checker.lookup(&settings.check, dialect, &document);
            let lookup_us = lookup_started.elapsed().as_micros();
            let mut lints = lookup.lints;
            let before_ignored = lints.len();
            ignored_lints.remove_ignored(&mut lints, &document);
            let ignored_count = before_ignored - lints.len();
            let lints = crate::proofreading::group_lints(&document, lints);
            if let Some(log) = &self.log {
                log.trace("worker_lookup", || json!({
                    "text_id": text_id(text), "text_chars": text.chars().count(), "text_bytes": text.len(),
                    "document_us": document_us, "lookup_us": lookup_us,
                    "generation": key.generation, "idle_ms": settings.idle_ms,
                    "age_ms": state.first_seen.elapsed().as_millis(), "may_send": may_send,
                    "llm_only": settings.llm_only, "complete_sentences_only": settings.check.complete_sentences_only,
                    "min_words": settings.check.min_words, "missing_sentences": lookup.missing.len(),
                    "short_sentences_skipped": lookup.missing.iter().filter(|s| s.chars().count() < MIN_SENTENCE_CHARS).count(),
                    "lints": lints.len(), "ignored_lints": ignored_count,
                    "proofreading": settings.check.proofreading,
                }));
            }

            state.lints = lints;
            state.missing = lookup
                .missing
                .into_iter()
                .filter(|sentence| sentence.chars().count() >= MIN_SENTENCE_CHARS)
                .collect();
            state.key = Some(key);
        }

        let is_idle = state.first_seen.elapsed() >= Duration::from_millis(settings.idle_ms);
        // The sentences come back as `missing` only after a failed request and a new lookup.
        let missing = if is_idle && may_send {
            std::mem::take(&mut state.missing)
        } else {
            Vec::new()
        };
        let lints = state.lints.clone();

        if !missing.is_empty() {
            self.send(&settings.check, dialect, missing, "typing", Some(text));
        }

        lints
    }

    /// Starts the LLM side of one "Fix all" request.
    pub fn start_fix_all(&self) -> FixAllCheck {
        FixAllCheck {
            started: Instant::now(),
            failures_at_start: self.failures.load(Ordering::SeqCst),
            last_generation: None,
        }
    }

    /// Returns what the LLM check knows about the text of `make_document` for "Fix all": each
    /// sentence of the text (also the short ones that [`Self::lints`] does not send) with its
    /// cache status, and all LLM lints of the checked sentences without the ignored lints.
    ///
    /// The LLM is not available when the check is off, when a request failed shortly before
    /// the start or after it, or after [`FIX_ALL_TIMEOUT`]. Returns `None` when nothing changed
    /// since the last call for `check`: no new result is in the cache.
    pub fn fix_all_state(
        &self,
        check: &mut FixAllCheck,
        settings: &LlmSettings,
        dialect: Dialect,
        ignored_lints: &IgnoredLints,
        make_document: impl FnOnce() -> Document,
    ) -> Option<LlmState> {
        if !settings.check.enabled
            || !self.may_send()
            || self.failures.load(Ordering::SeqCst) != check.failures_at_start
            || check.started.elapsed() >= FIX_ALL_TIMEOUT
        {
            return Some(LlmState::Unavailable);
        }

        let generation = self.checker.generation();
        if check.last_generation == Some(generation) {
            return None;
        }
        check.last_generation = Some(generation);

        let document = make_document();
        let lookup = self.checker.lookup(&settings.check, dialect, &document);
        let mut lints = lookup.lints;
        ignored_lints.remove_ignored(&mut lints, &document);

        let sentences = sentences(&document, &settings.check)
            .into_iter()
            .map(|sentence| LlmSentence {
                checked: !lookup.missing.contains(&sentence.text),
                span: sentence.span,
                text: sentence.text,
            })
            .collect();

        Some(LlmState::Available { sentences, lints })
    }

    /// Sends `sentences` to the LLM at once: no idle wait and no minimum length, because the
    /// user asked for the check. Sentences that a request checks now are not sent again.
    pub fn check_now(&self, settings: &LlmSettings, dialect: Dialect, sentences: Vec<String>) {
        if settings.check.enabled && self.may_send() {
            self.send(&settings.check, dialect, sentences, "fix_all", None);
        }
    }

    /// Whether requests may be sent: no request failed in the last [`RETRY_DELAY`].
    fn may_send(&self) -> bool {
        self.retry_after
            .lock()
            .unwrap()
            .is_none_or(|time| Instant::now() >= time)
    }

    /// Checks the sentences on the background runtime. The results go to the checker's cache.
    fn send(
        &self,
        config: &LlmConfig,
        dialect: Dialect,
        sentences: Vec<String>,
        reason: &'static str,
        source: Option<&str>,
    ) {
        let claimed = self.checker.claim(config, dialect, sentences);
        if claimed.is_empty() {
            return;
        }
        let queued = Instant::now();
        let job_id = self.log.as_ref().and_then(|log| {
            log.trace("worker_scheduled", || {
                json!({
                    "reason": reason, "text_id": source.map(text_id), "sentences": claimed,
                    "input_chars": claimed.iter().map(|s| s.chars().count()).sum::<usize>(),
                })
            })
        });

        let checker = self.checker.clone();
        let retry_after = self.retry_after.clone();
        let failures = self.failures.clone();
        let unreachable = self.unreachable.clone();
        let unreachable_failures = self.unreachable_failures.clone();
        let config = config.clone();
        let log = self.log.clone();

        self.runtime.spawn(async move {
            for (batch_index, batch) in batches(&config, claimed).into_iter().enumerate() {
                let started = Instant::now();
                if let Some(log) = &log {
                    log.trace("worker_batch_started", || json!({"job_id": job_id, "batch_index": batch_index, "job_age_us": queued.elapsed().as_micros(), "sentences": batch}));
                }
                // Each failed batch is removed from the pending sentences, so it can be sent again.
                let result = checker.check_batch(&config, dialect, batch.clone()).await;
                let is_unreachable = result.as_ref().is_err_and(is_unreachable_error);
                let result = result.map_err(|error| format!("{error:#}"));
                if let Err(error) = &result {
                    // The error can quote the LLM answer, which holds the user's text.
                    eprintln!(
                        "LLM check failed: {}",
                        crate::log_text::without_quoted_text(error)
                    );
                    *retry_after.lock().unwrap() = Some(Instant::now() + RETRY_DELAY);
                    failures.fetch_add(1, Ordering::SeqCst);
                }
                if is_unreachable {
                    unreachable_failures.fetch_add(1, Ordering::SeqCst);
                }
                unreachable.store(is_unreachable, Ordering::SeqCst);
                // PROTOTYPE: the time includes the wait for the request slot of the checker.
                if let Some(log) = log.as_ref().filter(|log| log.is_enabled()) {
                    log.trace("worker_batch_finished", || json!({"job_id": job_id, "batch_index": batch_index, "duration_us": started.elapsed().as_micros(), "outcomes": result.as_ref().ok(), "error": result.as_ref().err()}));
                    log.write(llm_check_events(&batch, &result, started.elapsed()));
                }
            }
        });
    }
}

/// Adds the LLM lints to Harper's lints. An LLM lint that overlaps a Harper lint is dropped:
/// Harper's rules are more reliable, and two highlights on one word are hard to use.
/// Returns the dropped LLM lints (PROTOTYPE: for the suggestion log).
pub fn merge_llm_lints(
    organized_lints: &mut BTreeMap<String, Vec<Lint>>,
    llm_lints: Vec<Lint>,
) -> Vec<Lint> {
    let (phrasing, llm_lints): (Vec<_>, Vec<_>) =
        llm_lints.into_iter().partition(harper_llm::is_proofreading);
    let (kept, hidden): (Vec<Lint>, Vec<Lint>) = llm_lints.into_iter().partition(|llm_lint| {
        !organized_lints
            .values()
            .flatten()
            .any(|lint| lint.span.overlaps_with(llm_lint.span))
    });

    if !kept.is_empty() {
        organized_lints.insert(LLM_ORIGIN_TAG.to_owned(), kept);
    }
    let phrasing: Vec<_> = phrasing
        .into_iter()
        .filter(|suggestion| {
            !organized_lints
                .values()
                .flatten()
                .any(|lint| lint.span.overlaps_with(suggestion.span))
        })
        .collect();
    if !phrasing.is_empty() {
        organized_lints.insert(harper_llm::PROOFREADING_ORIGIN_TAG.to_owned(), phrasing);
    }
    hidden
}

/// Removes the LLM lints on a word of the user dictionary. The LLM can change the spelling of a
/// word that Harper does not know. Harper's spelling lint on that word hides the LLM lint (see
/// [`merge_llm_lints`]), but only until the user adds the word to the dictionary.
pub fn drop_user_dictionary_words(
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
            word.is_empty() || !user_dictionary.contains_word_str(word)
        })
        .collect()
}

/// PROTOTYPE: the LLM check of the editor window. The editor lints with harper.js in the web
/// view, so it gets the LLM lints from the `get_editor_llm_lints` Tauri command, which calls
/// [`Self::lints`].
///
/// It works like the highlighter: the call never waits for the LLM. The editor lints each
/// text again every second, so the results of a background check show on a later call.
pub struct EditorLlmCheck {
    /// Created at the first call with the check on, so that no runtime runs while it is off.
    worker: Option<LlmWorker>,
    /// The sorted hashes of the ignored lints of the last call. The worker keeps a lookup
    /// result until they change.
    last_ignored: Vec<u64>,
}

impl EditorLlmCheck {
    pub fn new() -> Self {
        Self {
            worker: None,
            last_ignored: Vec::new(),
        }
    }

    /// Returns the LLM lints for `text` that are ready now, and starts the check of the
    /// other sentences when the text is idle. The lints that the user ignored in the
    /// editor (`editor_ignored`) or in another app (the config) are removed.
    pub fn lints(
        &mut self,
        config: &Config,
        text: &str,
        editor_ignored: IgnoredLints,
    ) -> Vec<EditorLint> {
        if !config.llm.check.enabled {
            return Vec::new();
        }

        let worker = self.worker.get_or_insert_with(LlmWorker::new);

        let mut ignored = config.ignored_lints.clone();
        ignored.append(editor_ignored);

        let fingerprint = sorted_hashes(&ignored);
        if fingerprint != self.last_ignored {
            worker.invalidate();
            self.last_ignored = fingerprint;
        }

        // Same document as the highlighter, so that the context hashes of ignored lints match.
        // The pencil marker is an overlay feature. The built-in web editor has no marker UI.
        let mut settings = config.llm_settings();
        settings.check.proofreading = false;
        let lints = worker.lints(&settings, config.dialect, text, &ignored, || {
            Document::new_markdown_default(text, &config.create_dictionary())
        });

        let source: Vec<char> = text.chars().collect();
        lints
            .into_iter()
            .map(|lint| EditorLint::new(lint, &source))
            .collect()
    }
}

/// The context hashes of `ignored`, sorted. The serialized order of an `IgnoredLints` is not
/// stable: each new instance (for example, each deserialized one) has a random hash seed.
fn sorted_hashes(ignored: &IgnoredLints) -> Vec<u64> {
    let mut hashes: Vec<u64> = serde_json::to_value(ignored)
        .ok()
        .and_then(|value| {
            value["context_hashes"]
                .as_array()
                .map(|hashes| hashes.iter().filter_map(|hash| hash.as_u64()).collect())
        })
        .unwrap_or_default();
    hashes.sort_unstable();
    hashes
}

/// An LLM lint in the JSON format of a harper.js `Lint` (`Lint.from_json` in harper-wasm).
#[derive(Debug, Serialize)]
pub struct EditorLint {
    inner: Lint,
    /// Like JavaScript string indices, the span counts UTF-16 code units, not characters.
    span: Utf16Span,
    problem_text: String,
    language: &'static str,
}

#[derive(Debug, PartialEq, Serialize)]
struct Utf16Span {
    start: usize,
    end: usize,
}

impl EditorLint {
    fn new(lint: Lint, source: &[char]) -> Self {
        let utf16_index = |char_index: usize| -> usize {
            source[..char_index].iter().map(|c| c.len_utf16()).sum()
        };

        Self {
            span: Utf16Span {
                start: utf16_index(lint.span.start),
                end: utf16_index(lint.span.end),
            },
            problem_text: lint.span.get_content_string(source),
            // The editor and the document above parse the text as Markdown.
            language: "Markdown",
            inner: lint,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::atomic::{AtomicUsize, Ordering};

    use harper_core::Span;
    use harper_core::linting::Suggestion;

    use super::*;

    fn lint(start: usize, end: usize) -> Lint {
        Lint {
            span: Span::new(start, end),
            ..Lint::default()
        }
    }

    fn enabled_settings() -> LlmSettings {
        let mut settings = LlmSettings::default();
        settings.check.enabled = true;
        // Nothing listens on port 9 (discard) on a normal machine.
        settings.check.endpoint = "http://127.0.0.1:9/v1/chat/completions".to_owned();
        settings.idle_ms = 60_000;
        settings
    }

    fn user_dictionary(words: &[&str]) -> MutableDictionary {
        let mut dictionary = MutableDictionary::new();
        for word in words {
            dictionary.append_word_str(word, harper_core::DictWordMetadata::default());
        }
        dictionary
    }

    #[test]
    fn llm_lints_on_user_dictionary_words_are_dropped() {
        let text = "I met Zorblax and Zorblax today.";
        let lints = vec![lint(6, 13), lint(18, 25), lint(26, 31)];

        let kept = drop_user_dictionary_words(lints, text, &user_dictionary(&["Zorblax"]));

        let spans: Vec<_> = kept.iter().map(|lint| lint.span).collect();
        assert_eq!(spans, [Span::new(26, 31)]);
    }

    #[test]
    fn llm_lints_on_other_words_stay() {
        let text = "I met Zorblax today.";
        let lints = vec![lint(6, 13), lint(0, 13)];

        let kept = drop_user_dictionary_words(lints, text, &user_dictionary(&["Quintor"]));

        assert_eq!(kept.len(), 2);
    }

    #[test]
    fn merge_drops_llm_lints_that_overlap_harper_lints() {
        let mut organized = BTreeMap::from([("SpellCheck".to_owned(), vec![lint(0, 4)])]);

        let hidden = merge_llm_lints(&mut organized, vec![lint(2, 6), lint(10, 12)]);

        assert_eq!(organized[LLM_ORIGIN_TAG], vec![lint(10, 12)]);
        assert_eq!(organized["SpellCheck"], vec![lint(0, 4)]);
        assert_eq!(hidden, vec![lint(2, 6)]);
    }

    #[test]
    fn merge_adds_nothing_when_all_llm_lints_overlap() {
        let mut organized = BTreeMap::from([("SpellCheck".to_owned(), vec![lint(0, 4)])]);

        let hidden = merge_llm_lints(&mut organized, vec![lint(1, 2)]);

        assert!(!organized.contains_key(LLM_ORIGIN_TAG));
        assert_eq!(hidden, vec![lint(1, 2)]);
    }

    #[test]
    fn disabled_check_does_not_build_a_document() {
        let mut worker = LlmWorker::new();

        let lints = worker.lints(
            &LlmSettings::default(),
            Dialect::American,
            "Yesterday we go to the office.",
            &IgnoredLints::new(),
            || panic!("the document must not be built"),
        );

        assert!(lints.is_empty());
    }

    #[test]
    fn lookup_runs_again_only_when_something_changes() {
        let mut worker = LlmWorker::new();
        let settings = enabled_settings();
        let text = "Yesterday we go to the office and fix the build.";
        let builds = Cell::new(0);
        let run = |worker: &mut LlmWorker| {
            worker.lints(
                &settings,
                Dialect::American,
                text,
                &IgnoredLints::new(),
                || {
                    builds.set(builds.get() + 1);
                    Document::new_markdown_default_curated(text)
                },
            )
        };

        run(&mut worker);
        run(&mut worker);
        assert_eq!(builds.get(), 1);

        worker.invalidate();
        run(&mut worker);
        assert_eq!(builds.get(), 2);
    }

    #[test]
    fn text_that_is_not_idle_is_not_sent() {
        let mut worker = LlmWorker::new();
        let text = "Yesterday we go to the office and fix the build.";

        worker.lints(
            &enabled_settings(),
            Dialect::American,
            text,
            &IgnoredLints::new(),
            || Document::new_markdown_default_curated(text),
        );

        assert_eq!(worker.texts[text].missing, vec![text.to_owned()]);
    }

    #[test]
    fn short_sentences_are_not_sent() {
        let mut worker = LlmWorker::new();
        let text = "Yes we go now.";

        worker.lints(
            &enabled_settings(),
            Dialect::American,
            text,
            &IgnoredLints::new(),
            || Document::new_markdown_default_curated(text),
        );

        assert!(worker.texts[text].missing.is_empty());
    }

    #[test]
    fn busy_editing_evicts_one_old_text_and_keeps_recent_fields() {
        let mut worker = LlmWorker::new();
        let settings = enabled_settings();
        let texts: Vec<_> = (0..MAX_TEXTS + 1)
            .map(|i| format!("Sentence number {i} is here."))
            .collect();
        for text in &texts[..MAX_TEXTS] {
            worker.lints(
                &settings,
                Dialect::American,
                text,
                &IgnoredLints::new(),
                || Document::new_markdown_default_curated(text),
            );
        }
        worker.lints(
            &settings,
            Dialect::American,
            &texts[0],
            &IgnoredLints::new(),
            || panic!("recent field should reuse its lookup"),
        );
        let new = &texts[MAX_TEXTS];
        worker.lints(
            &settings,
            Dialect::American,
            new,
            &IgnoredLints::new(),
            || Document::new_markdown_default_curated(new),
        );
        assert_eq!(worker.texts.len(), MAX_TEXTS);
        assert!(worker.texts.contains_key(&texts[0]));
        assert!(!worker.texts.contains_key(&texts[1]));
        assert!(worker.texts.contains_key(new));
    }

    #[test]
    fn formatting_only_reads_and_returning_to_a_field_reuse_the_llm_result() {
        let text = "Yesterday we go to the office.";
        let (endpoint, requests) = mock_server("Yesterday we went to the office.");
        let mut settings = enabled_settings();
        settings.check.endpoint = endpoint;
        settings.check.second_pass = false;
        let mut worker = LlmWorker::new();
        worker.check_now(&settings, Dialect::American, vec![text.to_owned()]);
        let deadline = Instant::now() + Duration::from_secs(5);
        while worker.checker.generation() == 0 {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        let lints = worker.lints(
            &settings,
            Dialect::American,
            text,
            &IgnoredLints::new(),
            || Document::new_markdown_default_curated(text),
        );
        assert_eq!(lints.len(), 1);
        // Bold/italic changes in a native rich editor leave AXValue's plain text unchanged.
        for _ in 0..5 {
            assert_eq!(
                worker.lints(
                    &settings,
                    Dialect::American,
                    text,
                    &IgnoredLints::new(),
                    || panic!("formatting should not rebuild the document")
                ),
                lints
            );
        }
        let other = "An unrelated draft in another app.";
        worker.lints(
            &settings,
            Dialect::American,
            other,
            &IgnoredLints::new(),
            || Document::new_markdown_default_curated(other),
        );
        assert_eq!(
            worker.lints(
                &settings,
                Dialect::American,
                text,
                &IgnoredLints::new(),
                || panic!("return should use the existing result")
            ),
            lints
        );
        let padded = format!("\n\n  {text}\n\n");
        let moved = worker.lints(
            &settings,
            Dialect::American,
            &padded,
            &IgnoredLints::new(),
            || Document::new_markdown_default_curated(&padded),
        );
        assert_eq!(moved.len(), 1);
        assert_eq!(
            moved[0]
                .span
                .get_content_string(&padded.chars().collect::<Vec<_>>()),
            "go"
        );
        assert_eq!(requests.load(Ordering::SeqCst), 1);
    }

    /// Reads one HTTP request (headers and body).
    fn read_request(stream: &mut TcpStream) {
        let mut data = Vec::new();
        let mut buffer = [0; 4096];

        loop {
            let read = stream.read(&mut buffer).unwrap();
            data.extend_from_slice(&buffer[..read]);
            let text = String::from_utf8_lossy(&data);

            if let Some(header_end) = text.find("\r\n\r\n") {
                let length: usize = text[..header_end]
                    .lines()
                    .find_map(|line| {
                        line.to_lowercase()
                            .strip_prefix("content-length:")
                            .map(|value| value.trim().parse().unwrap())
                    })
                    .unwrap_or(0);
                if data.len() >= header_end + 4 + length {
                    return;
                }
            }
            if read == 0 {
                return;
            }
        }
    }

    /// Starts an HTTP server that answers each request with a completion that corrects the
    /// first sentence to `corrected`. Returns the endpoint and the number of received requests.
    fn mock_server(corrected: &str) -> (String, Arc<AtomicUsize>) {
        let fixes = serde_json::json!({ "fixes": [
            { "id": 1, "text": corrected, "kind": "grammar", "why": "Past tense." }
        ] });
        answering_server(&fixes.to_string())
    }

    /// Starts an HTTP server that answers each request with a completion with the message
    /// `content`. Returns the endpoint and the number of received requests.
    fn answering_server(content: &str) -> (String, Arc<AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = format!(
            "http://{}/v1/chat/completions",
            listener.local_addr().unwrap()
        );
        let body =
            serde_json::json!({ "choices": [{ "message": { "content": content } }] }).to_string();

        let requests = Arc::new(AtomicUsize::new(0));
        let received = requests.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                read_request(&mut stream);
                received.fetch_add(1, Ordering::SeqCst);
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(response.as_bytes()).unwrap();
            }
        });

        (endpoint, requests)
    }

    fn editor_config(enabled: bool, endpoint: String) -> Config {
        let mut config = Config::new();
        config.dialect = Dialect::American;
        config.llm.check.enabled = enabled;
        config.llm.check.endpoint = endpoint;
        config.llm.check.timeout_ms = 5_000;
        // These tests count the requests of the first check only.
        config.llm.check.second_pass = false;
        config.llm.idle_ms = 0;
        config
    }

    /// Calls [`EditorLlmCheck::lints`] like the editor does, until the background check
    /// gives lints (at most five seconds).
    fn lints_after_check(
        check: &mut EditorLlmCheck,
        config: &Config,
        text: &str,
    ) -> Vec<EditorLint> {
        let started = Instant::now();

        loop {
            let lints = check.lints(config, text, IgnoredLints::new());
            if !lints.is_empty() || started.elapsed() > Duration::from_secs(5) {
                return lints;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn editor_check_returns_the_llm_lint_of_an_idle_text() {
        let text = "Yesterday we go to the office.";
        let (endpoint, requests) = mock_server("Yesterday we went to the office.");
        let config = editor_config(true, endpoint);
        let mut check = EditorLlmCheck::new();

        let lints = lints_after_check(&mut check, &config, text);

        assert_eq!(lints.len(), 1);
        assert_eq!(lints[0].problem_text, "go");
        assert_eq!(lints[0].span, Utf16Span { start: 13, end: 15 });
        assert_eq!(
            lints[0].inner.suggestions,
            vec![Suggestion::ReplaceWith("went".chars().collect())]
        );
        assert_eq!(requests.load(Ordering::SeqCst), 1);

        let json = serde_json::to_value(&lints[0]).unwrap();
        assert_eq!(json["language"], "Markdown");
        assert_eq!(json["span"], serde_json::json!({ "start": 13, "end": 15 }));
        assert_eq!(json["inner"]["message"], "[LLM] Past tense.");
    }

    #[test]
    fn editor_check_hides_ignored_lints() {
        let text = "Yesterday we go to the office.";
        let (endpoint, _) = mock_server("Yesterday we went to the office.");
        let mut config = editor_config(true, endpoint);
        let mut check = EditorLlmCheck::new();
        let lints = lints_after_check(&mut check, &config, text);
        assert_eq!(lints.len(), 1);

        let mut ignored = IgnoredLints::new();
        ignored.ignore_lint(
            &lints[0].inner,
            &Document::new_markdown_default(text, &config.create_dictionary()),
        );

        // Ignored in the editor.
        assert!(check.lints(&config, text, ignored.clone()).is_empty());
        assert_eq!(check.lints(&config, text, IgnoredLints::new()).len(), 1);

        // Ignored in another app.
        config.ignored_lints = ignored;
        assert!(check.lints(&config, text, IgnoredLints::new()).is_empty());
    }

    #[test]
    fn editor_check_keeps_the_lookup_with_several_ignored_lints() {
        let mut ignored = IgnoredLints::new();
        // Large values like real context hashes, so that the hash set order is not trivial.
        for index in 1..=8_u64 {
            ignored.ignore_hash(index.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        }
        // The command gets this JSON from harper.js and deserializes it on each call.
        let json = serde_json::to_string(&ignored).unwrap();
        // Nothing listens on port 9 (discard), and the text never becomes idle.
        let mut config = editor_config(true, "http://127.0.0.1:9/v1/chat/completions".into());
        config.llm.idle_ms = 60_000;
        let mut check = EditorLlmCheck::new();
        let text = "Yesterday we go to the office.";

        for _ in 0..10 {
            check.lints(&config, text, serde_json::from_str(&json).unwrap());
        }
        assert_eq!(check.worker.as_ref().unwrap().ignored_epoch, 1);

        ignored.ignore_hash(9);
        check.lints(&config, text, ignored);
        assert_eq!(check.worker.as_ref().unwrap().ignored_epoch, 2);
    }

    #[test]
    fn editor_check_sends_nothing_when_the_check_is_off() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let config = editor_config(
            false,
            format!(
                "http://{}/v1/chat/completions",
                listener.local_addr().unwrap()
            ),
        );
        let mut check = EditorLlmCheck::new();

        for _ in 0..3 {
            let lints = check.lints(
                &config,
                "Yesterday we go to the office.",
                IgnoredLints::new(),
            );
            assert!(lints.is_empty());
        }

        std::thread::sleep(Duration::from_millis(200));
        assert!(listener.accept().is_err());
        // No runtime was started.
        assert!(check.worker.is_none());
    }

    /// Calls [`LlmWorker::fix_all_state`] until `done` accepts the state (at most five seconds).
    fn fix_all_state_until(
        worker: &LlmWorker,
        check: &mut FixAllCheck,
        settings: &LlmSettings,
        text: &str,
        done: impl Fn(&LlmState) -> bool,
    ) -> LlmState {
        let started = Instant::now();
        let mut last = None;

        loop {
            if let Some(state) = worker.fix_all_state(
                check,
                settings,
                Dialect::American,
                &IgnoredLints::new(),
                || Document::new_markdown_default_curated(text),
            ) {
                last = Some(state);
            }
            if last.as_ref().is_some_and(&done) || started.elapsed() > Duration::from_secs(5) {
                return last.expect("no state");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn is_checked(state: &LlmState) -> bool {
        matches!(
            state,
            LlmState::Available { sentences, .. } if sentences.iter().all(|s| s.checked)
        )
    }

    #[test]
    fn fix_all_sends_a_short_missing_sentence_at_once() {
        // Shorter than `MIN_SENTENCE_CHARS`, and the text is never idle.
        let text = "We goed home.";
        let (endpoint, requests) = mock_server("We went home.");
        let mut settings = enabled_settings();
        settings.check.endpoint = endpoint;
        settings.check.timeout_ms = 5_000;
        settings.check.second_pass = false;
        let worker = LlmWorker::new();
        let mut check = worker.start_fix_all();

        let state = fix_all_state_until(&worker, &mut check, &settings, text, |_| true);
        let LlmState::Available { sentences, lints } = state else {
            panic!("the LLM must be available");
        };
        assert_eq!(sentences.len(), 1);
        assert_eq!(sentences[0].text, text);
        assert!(!sentences[0].checked);
        assert!(lints.is_empty());

        worker.check_now(&settings, Dialect::American, vec![text.to_owned()]);
        let state = fix_all_state_until(&worker, &mut check, &settings, text, is_checked);

        let LlmState::Available { lints, .. } = state else {
            panic!("the LLM must be available");
        };
        assert_eq!(lints.len(), 1);
        assert_eq!(
            lints[0].suggestions,
            vec![Suggestion::ReplaceWith("went".chars().collect())]
        );
        assert_eq!(requests.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn fix_all_state_does_not_change_without_new_results() {
        let text = "Yesterday we go to the office.";
        let settings = enabled_settings();
        let worker = LlmWorker::new();
        let mut check = worker.start_fix_all();
        let run = |check: &mut FixAllCheck| {
            worker.fix_all_state(
                check,
                &settings,
                Dialect::American,
                &IgnoredLints::new(),
                || Document::new_markdown_default_curated(text),
            )
        };

        assert!(run(&mut check).is_some());
        assert!(run(&mut check).is_none());
    }

    #[test]
    fn fix_all_failure_makes_the_llm_unavailable() {
        let text = "We goed home.";
        // Nothing listens on port 9 (discard).
        let settings = enabled_settings();
        let worker = LlmWorker::new();
        let mut check = worker.start_fix_all();

        worker.check_now(&settings, Dialect::American, vec![text.to_owned()]);
        let state = fix_all_state_until(&worker, &mut check, &settings, text, |state| {
            *state == LlmState::Unavailable
        });

        assert_eq!(state, LlmState::Unavailable);
        // A new request also sees the recent failure.
        let mut check = worker.start_fix_all();
        assert_eq!(
            fix_all_state_until(&worker, &mut check, &settings, text, |_| true),
            LlmState::Unavailable
        );
    }

    /// Waits until `worker.is_reachable()` is `reachable` (at most five seconds).
    fn wait_for_reachable(worker: &LlmWorker, reachable: bool) -> bool {
        let started = Instant::now();
        while worker.is_reachable() != reachable && started.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(20));
        }
        worker.is_reachable()
    }

    #[test]
    fn a_failed_request_makes_the_server_unreachable() {
        // Nothing listens on port 9 (discard).
        let worker = LlmWorker::new();
        assert!(worker.is_reachable());

        worker.check_now(
            &enabled_settings(),
            Dialect::American,
            vec!["We goed home.".to_owned()],
        );

        assert!(!wait_for_reachable(&worker, false));
    }

    #[test]
    fn an_answered_request_makes_the_server_reachable_again() {
        let (endpoint, _) = mock_server("We went home.");
        let mut settings = enabled_settings();
        settings.check.endpoint = endpoint;
        settings.check.timeout_ms = 5_000;
        let worker = LlmWorker::new();
        worker.unreachable.store(true, Ordering::SeqCst);

        worker.check_now(
            &settings,
            Dialect::American,
            vec!["We goed home.".to_owned()],
        );

        assert!(wait_for_reachable(&worker, true));
    }

    #[test]
    fn a_bad_answer_keeps_the_server_reachable() {
        let (endpoint, requests) = answering_server("I cannot help with that.");
        let mut settings = enabled_settings();
        settings.check.endpoint = endpoint;
        settings.check.timeout_ms = 5_000;
        let worker = LlmWorker::new();

        worker.check_now(
            &settings,
            Dialect::American,
            vec!["We goed home.".to_owned()],
        );
        let started = Instant::now();
        while worker.failures.load(Ordering::SeqCst) == 0
            && started.elapsed() < Duration::from_secs(5)
        {
            std::thread::sleep(Duration::from_millis(20));
        }

        assert_eq!(requests.load(Ordering::SeqCst), 1);
        assert_eq!(worker.failures.load(Ordering::SeqCst), 1);
        assert!(worker.is_reachable());
        assert_eq!(worker.unreachable_failures.load(Ordering::SeqCst), 0);
    }

    /// Lints an idle text once, so that its sentence is sent to port 9 (nothing listens
    /// there), waits for the failure, and returns the sentences that the next lint finds
    /// missing, with [`LlmSettings::llm_only`] set to `llm_only`.
    fn missing_after_unreachable_failure(llm_only: bool) -> Vec<String> {
        let text = "Yesterday we go to the office and fix the build.";
        let mut settings = enabled_settings();
        settings.idle_ms = 0;
        settings.llm_only = llm_only;
        let mut worker = LlmWorker::new();
        let lint = |worker: &mut LlmWorker| {
            worker.lints(
                &settings,
                Dialect::American,
                text,
                &IgnoredLints::new(),
                || Document::new_markdown_default_curated(text),
            )
        };

        lint(&mut worker);
        assert!(
            worker.texts[text].missing.is_empty(),
            "the sentence was sent"
        );
        assert!(!wait_for_reachable(&worker, false));

        lint(&mut worker);
        worker.texts[text].missing.clone()
    }

    #[test]
    fn llm_only_sends_the_sentences_again_after_an_unreachable_server() {
        assert_eq!(
            missing_after_unreachable_failure(true),
            ["Yesterday we go to the office and fix the build."]
        );
    }

    #[test]
    fn without_llm_only_a_failed_sentence_waits_for_a_text_change_as_before() {
        assert!(missing_after_unreachable_failure(false).is_empty());
    }

    #[test]
    fn fix_all_with_the_check_off_is_unavailable() {
        let worker = LlmWorker::new();
        let mut check = worker.start_fix_all();

        let state = worker.fix_all_state(
            &mut check,
            &LlmSettings::default(),
            Dialect::American,
            &IgnoredLints::new(),
            || panic!("the document must not be built"),
        );

        assert_eq!(state, Some(LlmState::Unavailable));
    }

    /// A log in a new folder in the temporary directory, enabled.
    fn temp_log(name: &str) -> (SuggestionLog, std::path::PathBuf) {
        let folder = std::env::temp_dir()
            .join(format!("harper-llm-worker-tests-{}", std::process::id()))
            .join(name);
        let _ = std::fs::remove_dir_all(&folder);
        let log = SuggestionLog::start(folder.clone());
        log.set_enabled(true);
        (log, folder)
    }

    /// The JSON lines in the log files of `folder`, after the log wrote all queued events.
    fn all_logged_lines(log: &SuggestionLog, folder: &std::path::Path) -> Vec<serde_json::Value> {
        log.flush();
        std::fs::read_dir(folder)
            .map(|entries| {
                entries
                    .filter_map(Result::ok)
                    .flat_map(|entry| {
                        std::fs::read_to_string(entry.path())
                            .unwrap()
                            .lines()
                            .map(|line| serde_json::from_str(line).unwrap())
                            .collect::<Vec<_>>()
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    fn logged_lines(log: &SuggestionLog, folder: &std::path::Path) -> Vec<serde_json::Value> {
        all_logged_lines(log, folder)
            .into_iter()
            .filter(|line| line["event"] != "flow")
            .collect()
    }

    /// Polls `folder` until `count` lines are logged (at most five seconds).
    fn wait_for_lines(
        log: &SuggestionLog,
        folder: &std::path::Path,
        count: usize,
    ) -> Vec<serde_json::Value> {
        let started = Instant::now();
        loop {
            let lines = logged_lines(log, folder);
            if lines.len() >= count || started.elapsed() > Duration::from_secs(5) {
                return lines;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn a_fixed_sentence_is_logged_as_llm_check_with_its_time() {
        let text = "We goed home.";
        let (endpoint, _) = mock_server("We went home.");
        let mut settings = enabled_settings();
        settings.check.endpoint = endpoint;
        settings.check.timeout_ms = 5_000;
        let (log, folder) = temp_log("fixed");
        let worker = LlmWorker::new().with_log(log.clone());

        worker.check_now(&settings, Dialect::American, vec![text.to_owned()]);

        let lines = wait_for_lines(&log, &folder, 1);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0]["event"], "llm_check");
        assert_eq!(lines[0]["sentence"], text);
        assert_eq!(lines[0]["result"], "fixed");
        assert_eq!(lines[0]["fixes"][0]["replacement"], "went");
        assert_eq!(lines[0]["fixes"][0]["why"], "Past tense.");
        assert!(lines[0]["duration_ms"].is_u64());
        let flow = all_logged_lines(&log, &folder);
        let queued = flow
            .iter()
            .find(|line| line["stage"] == "request_queued")
            .unwrap();
        let finished = flow
            .iter()
            .find(|line| line["stage"] == "request_finished")
            .unwrap();
        assert_eq!(queued["data"]["request_id"], finished["data"]["request_id"]);
        assert!(queued["data"]["body"]["messages"].is_array());
        assert!(
            finished["data"]["response"]
                .as_str()
                .unwrap()
                .contains("We went home.")
        );
        assert!(finished["data"]["queue_us"].is_u64());
        assert!(finished["data"]["duration_us"].is_u64());
    }

    #[test]
    fn a_failed_request_is_logged_as_failed() {
        let text = "We goed home.";
        // Nothing listens on port 9 (discard).
        let settings = enabled_settings();
        let (log, folder) = temp_log("failed");
        let worker = LlmWorker::new().with_log(log.clone());

        worker.check_now(&settings, Dialect::American, vec![text.to_owned()]);

        let lines = wait_for_lines(&log, &folder, 1);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0]["result"], "failed");
        assert!(!lines[0]["error"].as_str().unwrap().is_empty());
    }

    #[test]
    fn a_disabled_log_gets_no_llm_check() {
        let (endpoint, requests) = mock_server("We went home.");
        let mut settings = enabled_settings();
        settings.check.endpoint = endpoint;
        settings.check.timeout_ms = 5_000;
        let (log, folder) = temp_log("disabled");
        log.set_enabled(false);
        let worker = LlmWorker::new().with_log(log.clone());

        worker.check_now(
            &settings,
            Dialect::American,
            vec!["We goed home.".to_owned()],
        );
        let started = Instant::now();
        while requests.load(Ordering::SeqCst) == 0 && started.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(20));
        }
        std::thread::sleep(Duration::from_millis(200));

        assert!(logged_lines(&log, &folder).is_empty());
        assert!(!folder.exists());
    }

    #[test]
    fn editor_lint_span_counts_utf16_code_units() {
        let source: Vec<char> = "\u{1F600} we go".chars().collect();

        let editor_lint = EditorLint::new(lint(5, 7), &source);

        assert_eq!(editor_lint.problem_text, "go");
        assert_eq!(editor_lint.span, Utf16Span { start: 6, end: 8 });
    }
}
