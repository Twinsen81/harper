//! Sends sentences of a [`Document`] to the LLM, caches the outcomes,
//! and converts them to Harper lints.
//!
//! The LLM is slow compared to Harper, so integrations call [`LlmChecker::lookup`]
//! on each lint run (it only reads the cache) and check the missing sentences
//! in the background with [`LlmChecker::check_batch`].

use std::collections::HashSet;
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use harper_core::linting::{Lint, LintKind, Suggestion};
use harper_core::{Dialect, Document, Span, Token, TokenStringExt};
use lru::LruCache;
use serde_json::{Value, json};
use tokio::sync::Semaphore;

use crate::LlmConfig;
use crate::check::{Outcome, PROOFREADING_KIND, apply_fixes, combine, interpret, prepare};
use crate::diagnostics::Diagnostics;
use crate::prompt::{ECHO_NOTE, PROMPT_VERSION, set_model_fields};

/// The maximum number of echoed sentences that are sent again, per batch.
const MAX_ECHO_RETRIES: usize = 4;

/// The origin tag (rule name) of LLM lints.
pub const LLM_ORIGIN_TAG: &str = "LocalLlm";
pub const PROOFREADING_ORIGIN_TAG: &str = "LocalLlmProofreading";

/// Proofreading lints carry a complete sentence for previewing, never a grammar underline.
pub fn is_proofreading(lint: &Lint) -> bool {
    lint.message.starts_with("[Proofread] ")
}

fn is_phrasing(outcome: &Outcome) -> bool {
    matches!(outcome, Outcome::Fixed(fixes) if !fixes.is_empty() && fixes.iter().all(|fix| fix.kind == PROOFREADING_KIND))
}

/// Lower values are more important. Harper's own lints use 127 by default,
/// so Harper wins when an LLM lint overlaps with one of them.
const LLM_LINT_PRIORITY: u8 = 200;

/// The number of cached sentence outcomes.
const CACHE_CAPACITY: usize = 5000;

/// A sentence of a document and its location.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sentence {
    pub span: Span<char>,
    pub text: String,
}

/// The cache key. Each part can change the answer.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct CacheKey {
    prompt_version: u32,
    endpoint: String,
    model: String,
    reasoning_effort: String,
    dialect: Dialect,
    sentence: String,
    /// The user dictionary words of the sentence: the request names them.
    user_words: Vec<String>,
    proofreading: bool,
}

impl CacheKey {
    fn new(config: &LlmConfig, dialect: Dialect, sentence: &str) -> Self {
        Self {
            prompt_version: PROMPT_VERSION,
            endpoint: config.endpoint.clone(),
            model: config.model.clone(),
            reasoning_effort: config.reasoning_effort.clone(),
            dialect,
            sentence: sentence.to_owned(),
            user_words: config.user_words_in(sentence),
            proofreading: config.proofreading,
        }
    }
}

/// The result of a cache lookup for a document.
#[derive(Debug, Default)]
pub struct Lookup {
    /// Lints for the sentences that are in the cache.
    pub lints: Vec<Lint>,
    /// The text of the sentences that are not in the cache yet.
    pub missing: Vec<String>,
}

/// Sends sentences to the LLM and caches the outcomes. Clones share the same cache.
#[derive(Clone)]
pub struct LlmChecker {
    client: reqwest::Client,
    cache: Arc<Mutex<LruCache<CacheKey, Arc<Outcome>>>>,
    /// Sentences that a background task is checking now.
    pending: Arc<Mutex<HashSet<CacheKey>>>,
    /// A local model usually handles one request at a time, so we send them one by one.
    request_slot: Arc<Semaphore>,
    /// Increases each time new outcomes are stored in the cache.
    generation: Arc<AtomicU64>,
    diagnostics: Option<Diagnostics>,
}

impl Default for LlmChecker {
    fn default() -> Self {
        Self {
            client: reqwest::Client::new(),
            cache: Arc::new(Mutex::new(LruCache::new(
                NonZeroUsize::new(CACHE_CAPACITY).unwrap(),
            ))),
            pending: Default::default(),
            request_slot: Arc::new(Semaphore::new(1)),
            generation: Default::default(),
            diagnostics: None,
        }
    }
}

impl LlmChecker {
    pub fn with_diagnostics(mut self, diagnostics: Diagnostics) -> Self {
        self.diagnostics = Some(diagnostics);
        self
    }

    fn trace_id(&self) -> Option<u64> {
        self.diagnostics.as_ref().map(Diagnostics::id)
    }

    fn trace(
        &self,
        stage: &'static str,
        check_id: Option<u64>,
        request_id: Option<u64>,
        data: impl FnOnce() -> Value,
    ) {
        if let Some(trace) = &self.diagnostics {
            trace.emit(stage, check_id, request_id, data);
        }
    }

    fn interpret_traced(
        &self,
        prepared: &crate::Prepared,
        config: &LlmConfig,
        body: &str,
        check_id: Option<u64>,
        pass: &str,
    ) -> Result<Vec<Outcome>> {
        let started = Instant::now();
        let result = interpret(prepared, config, body);
        self.trace("interpret", check_id, None, || {
            json!({
                "pass": pass, "duration_us": started.elapsed().as_micros(),
                "sentences": prepared.sentences, "outcomes": result.as_ref().ok(),
                "error": result.as_ref().err().map(ToString::to_string),
            })
        });
        result
    }

    fn prepare_traced(
        &self,
        config: &LlmConfig,
        dialect: Dialect,
        batch: Vec<String>,
        note: Option<&str>,
        check_id: Option<u64>,
        pass: &str,
    ) -> crate::Prepared {
        let started = Instant::now();
        let prepared = prepare(config, dialect, batch, note);
        self.trace("prepare", check_id, None, || json!({
            "pass": pass, "duration_us": started.elapsed().as_micros(),
            "input_chars": prepared.sentences.iter().map(|text| text.chars().count()).sum::<usize>(),
            "sentence_count": prepared.sentences.len(),
            "protected_spans": prepared.masked.iter().map(|masked| masked.originals.len()).sum::<usize>(),
        }));
        prepared
    }

    /// A number that increases each time [`Self::check_batch`] stores new outcomes.
    /// Callers can keep the result of [`Self::lookup`] until this number changes.
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    /// Gets the cached lints for `document` and the sentences that are not checked yet.
    /// This function does not send requests.
    pub fn lookup(&self, config: &LlmConfig, dialect: Dialect, document: &Document) -> Lookup {
        let started = Instant::now();
        let mut cache = self.cache.lock().unwrap();

        let sentences = sentences(document, config);
        let count = sentences.len();
        let lookup = sentences
            .into_iter()
            .fold(Lookup::default(), |mut lookup, sentence| {
                match cache.get(&CacheKey::new(config, dialect, &sentence.text)) {
                    Some(outcome) => lookup.lints.extend(outcome_to_lints(&sentence, outcome)),
                    None => lookup.missing.push(sentence.text),
                }
                lookup
            });
        let entries = cache.len();
        drop(cache);
        self.trace("cache_lookup", None, None, || {
            json!({
                "duration_us": started.elapsed().as_micros(), "sentences": count,
                "hits": count - lookup.missing.len(), "misses": lookup.missing.len(),
                "lints": lookup.lints.len(), "cache_entries": entries,
            })
        });
        lookup
    }

    /// Marks the sentences as pending and returns only the sentences
    /// that no other task is checking now.
    pub fn claim(
        &self,
        config: &LlmConfig,
        dialect: Dialect,
        sentences: Vec<String>,
    ) -> Vec<String> {
        let mut pending = self.pending.lock().unwrap();
        let requested = sentences.len();
        let claimed: Vec<String> = sentences
            .into_iter()
            .filter(|sentence| pending.insert(CacheKey::new(config, dialect, sentence)))
            .collect();
        let pending_count = pending.len();
        drop(pending);
        self.trace("claim", None, None, || json!({"requested": requested, "claimed": claimed.len(), "pending_sentences": pending_count}));
        claimed
    }

    /// Checks one batch (see [`batches`]), stores the outcomes in the cache and returns them
    /// in the order of `batch`. The sentences are not pending anymore after this call, also
    /// when it fails.
    ///
    /// With [`LlmConfig::second_pass`], the outcomes of the first check are stored at once,
    /// so that their lints show without waiting. The second check then replaces the outcomes
    /// that it changes. A sentence that the second check finds correct is stored as correct
    /// in its corrected form, so that the next check after "Fix all" needs no request.
    pub async fn check_batch(
        &self,
        config: &LlmConfig,
        dialect: Dialect,
        batch: Vec<String>,
    ) -> Result<Vec<Outcome>> {
        let started = Instant::now();
        let check_id = self.trace_id();
        self.trace(
            "check_started",
            check_id,
            None,
            || json!({"sentences": batch, "second_pass": config.second_pass}),
        );
        let keys: Vec<CacheKey> = batch
            .iter()
            .map(|sentence| CacheKey::new(config, dialect, sentence))
            .collect();

        let result = self.first_pass(config, dialect, &batch, check_id).await;

        {
            let mut pending = self.pending.lock().unwrap();
            for key in &keys {
                pending.remove(key);
            }
        }

        let outcomes = match result {
            Ok(outcomes) => outcomes,
            Err(error) => {
                self.trace("check_failed", check_id, None, || json!({"duration_us": started.elapsed().as_micros(), "error": error.to_string()}));
                return Err(error);
            }
        };
        // The model already considers a phrasing proposal grammatical and natural. Reuse it
        // after acceptance instead of asking for more stylistic variants of the same text.
        let phrased = batch.iter().zip(&outcomes).filter_map(|(text, outcome)| {
            if let Outcome::Fixed(fixes) = outcome
                && is_phrasing(outcome)
            {
                Some((
                    CacheKey::new(config, dialect, &apply_fixes(text, fixes)),
                    Outcome::Correct,
                ))
            } else {
                None
            }
        });
        self.store(
            keys.iter()
                .cloned()
                .zip(outcomes.iter().cloned())
                .chain(phrased),
        );
        if !config.second_pass {
            self.trace(
                "check_finished",
                check_id,
                None,
                || json!({"duration_us": started.elapsed().as_micros(), "outcomes": outcomes}),
            );
            return Ok(outcomes);
        }

        let (outcomes, confirmed) = self
            .second_pass(config, dialect, &batch, outcomes, check_id)
            .await;
        let confirmed = confirmed.into_iter().flat_map(|(sentence, outcome)| {
            let accepted = if let Outcome::Fixed(fixes) = &outcome
                && is_phrasing(&outcome)
            {
                Some((
                    CacheKey::new(config, dialect, &apply_fixes(&sentence, fixes)),
                    Outcome::Correct,
                ))
            } else {
                None
            };
            std::iter::once((CacheKey::new(config, dialect, &sentence), outcome)).chain(accepted)
        });
        self.store(
            keys.into_iter()
                .zip(outcomes.iter().cloned())
                .chain(confirmed),
        );

        self.trace(
            "check_finished",
            check_id,
            None,
            || json!({"duration_us": started.elapsed().as_micros(), "outcomes": outcomes}),
        );
        Ok(outcomes)
    }

    fn store(&self, outcomes: impl Iterator<Item = (CacheKey, Outcome)>) {
        let mut stored = 0;
        let entries;
        {
            let mut cache = self.cache.lock().unwrap();
            for (key, outcome) in outcomes {
                cache.put(key, Arc::new(outcome));
                stored += 1;
            }
            entries = cache.len();
        }
        self.generation.fetch_add(1, Ordering::Release);
        self.trace(
            "cache_store",
            None,
            None,
            || json!({"stored": stored, "cache_entries": entries, "generation": self.generation()}),
        );
    }

    /// Checks one batch without the cache and returns one outcome per sentence, with the
    /// second check when [`LlmConfig::second_pass`] is on.
    pub async fn check_sentences(
        &self,
        config: &LlmConfig,
        dialect: Dialect,
        batch: Vec<String>,
    ) -> Result<Vec<Outcome>> {
        let check_id = self.trace_id();
        let outcomes = self.first_pass(config, dialect, &batch, check_id).await?;
        if !config.second_pass {
            return Ok(outcomes);
        }
        Ok(self
            .second_pass(config, dialect, &batch, outcomes, check_id)
            .await
            .0)
    }

    /// The first check of a batch.
    ///
    /// Margin's echo retry: a sentence that the model flagged but returned unchanged is sent
    /// again, alone, with [`ECHO_NOTE`] (at most [`MAX_ECHO_RETRIES`] per batch). A second echo
    /// counts as correct. The returned outcomes never contain [`Outcome::Echo`].
    async fn first_pass(
        &self,
        config: &LlmConfig,
        dialect: Dialect,
        batch: &[String],
        check_id: Option<u64>,
    ) -> Result<Vec<Outcome>> {
        let prepared =
            self.prepare_traced(config, dialect, batch.to_vec(), None, check_id, "first");
        let body = self
            .complete_traced(config, &prepared.body, check_id, "first")
            .await?;
        let mut outcomes = self.interpret_traced(&prepared, config, &body, check_id, "first")?;

        let echoes: Vec<usize> = (0..outcomes.len())
            .filter(|&i| outcomes[i] == Outcome::Echo)
            .collect();

        for (retry, index) in echoes.into_iter().enumerate() {
            outcomes[index] = if retry < MAX_ECHO_RETRIES {
                self.retry_echo(config, dialect, &prepared.sentences[index], check_id)
                    .await?
            } else {
                Outcome::Correct
            };
        }

        Ok(outcomes)
    }

    /// The second check: the fixed sentences of `batch` are sent once more, as corrected, in
    /// one request. Returns the outcomes with the fixes of both checks, and the corrected
    /// sentences that the second check found correct. When the request fails, the outcomes
    /// of the first check stay.
    async fn second_pass(
        &self,
        config: &LlmConfig,
        dialect: Dialect,
        batch: &[String],
        mut outcomes: Vec<Outcome>,
        check_id: Option<u64>,
    ) -> (Vec<Outcome>, Vec<(String, Outcome)>) {
        let fixed: Vec<(usize, String)> = outcomes
            .iter()
            .enumerate()
            .filter_map(|(i, outcome)| match outcome {
                Outcome::Fixed(fixes) if !is_phrasing(outcome) => {
                    Some((i, apply_fixes(&batch[i], fixes)))
                }
                _ => None,
            })
            .collect();
        if fixed.is_empty() {
            return (outcomes, Vec::new());
        }

        let corrected: Vec<String> = fixed.iter().map(|(_, text)| text.clone()).collect();
        let prepared = self.prepare_traced(config, dialect, corrected, None, check_id, "second");
        let second = match self
            .complete_traced(config, &prepared.body, check_id, "second")
            .await
        {
            Ok(body) => self
                .interpret_traced(&prepared, config, &body, check_id, "second")
                .unwrap_or_default(),
            Err(_) => Vec::new(),
        };

        let mut confirmed = Vec::new();
        for ((index, corrected), outcome) in fixed.into_iter().zip(second) {
            if is_phrasing(&outcome) {
                // Grammar is complete. Keep the optional suggestion for the corrected text,
                // so applying grammar reveals it from the cache without another request.
                confirmed.push((corrected, outcome));
                continue;
            }
            match (&outcomes[index], outcome) {
                (Outcome::Fixed(first), Outcome::Fixed(more)) => {
                    if let Some(joined) =
                        combine(&batch[index], first, &more, config.max_edit_ratio)
                    {
                        outcomes[index] = joined;
                    } else {
                        self.trace(
                            "second_pass_rejected",
                            check_id,
                            None,
                            || json!({"sentence": batch[index], "first": first, "second": more}),
                        );
                    }
                }
                (_, Outcome::Correct | Outcome::Echo) => {
                    confirmed.push((corrected, Outcome::Correct))
                }
                _ => {}
            }
        }
        (outcomes, confirmed)
    }

    async fn retry_echo(
        &self,
        config: &LlmConfig,
        dialect: Dialect,
        sentence: &str,
        check_id: Option<u64>,
    ) -> Result<Outcome> {
        let prepared = self.prepare_traced(
            config,
            dialect,
            vec![sentence.to_owned()],
            Some(ECHO_NOTE),
            check_id,
            "echo_retry",
        );
        let body = self
            .complete_traced(config, &prepared.body, check_id, "echo_retry")
            .await?;
        let outcome = self
            .interpret_traced(&prepared, config, &body, check_id, "echo_retry")?
            .pop()
            .unwrap_or(Outcome::Correct);

        Ok(match outcome {
            Outcome::Echo => Outcome::Correct,
            other => other,
        })
    }

    /// Sends one minimal chat completions request, so that the model server loads the
    /// configured model before the first real check. The answer is not used.
    pub async fn warm_up(&self, config: &LlmConfig) -> Result<()> {
        self.complete_traced(config, &warm_up_body(config), None, "warm_up")
            .await?;
        Ok(())
    }

    /// Calls [`Self::warm_up`] and sends it again while the server cannot be reached
    /// (for example, while the model server is still starting at login), every `interval`,
    /// until `retry_for` has passed. Stops at the first success or at any other error.
    pub async fn warm_up_with_retry(
        &self,
        config: &LlmConfig,
        retry_for: Duration,
        interval: Duration,
    ) -> Result<()> {
        let deadline = Instant::now() + retry_for;

        loop {
            match self.warm_up(config).await {
                Err(error)
                    if is_connection_error(&error) && Instant::now() + interval < deadline =>
                {
                    tokio::time::sleep(interval).await;
                }
                result => return result,
            }
        }
    }

    /// Sends one chat completions request and returns the response body.
    pub async fn complete(&self, config: &LlmConfig, body: &Value) -> Result<String> {
        self.complete_traced(config, body, None, "external").await
    }

    async fn complete_traced(
        &self,
        config: &LlmConfig,
        body: &Value,
        check_id: Option<u64>,
        pass: &str,
    ) -> Result<String> {
        let queued = Instant::now();
        let request_id = self.trace_id();
        let serialized = body.to_string();
        let serialize_us = queued.elapsed().as_micros();
        let tracing = Instant::now();
        self.trace("request_queued", check_id, request_id, || json!({"pass": pass, "body": body, "request_bytes": serialized.len(), "timeout_ms": config.timeout_ms, "serialize_us": serialize_us}));
        let diagnostics_us = tracing.elapsed().as_micros();
        let waiting = Instant::now();
        let _slot = self.request_slot.acquire().await?;
        let started = Instant::now();
        let queue_us = waiting.elapsed().as_micros();
        self.trace(
            "request_started",
            check_id,
            request_id,
            || json!({"pass": pass, "queue_us": queue_us, "serialize_us": serialize_us, "diagnostics_us": diagnostics_us}),
        );

        let response = match self
            .client
            .post(&config.endpoint)
            .timeout(Duration::from_millis(config.timeout_ms))
            .header("Content-Type", "application/json")
            .body(serialized)
            .send()
            .await
        {
            Ok(response) => response,
            Err(error) => {
                self.trace("request_failed", check_id, request_id, || json!({"pass": pass, "queue_us": queue_us, "duration_us": started.elapsed().as_micros(), "connect": error.is_connect(), "timeout": error.is_timeout(), "body": error.is_body()}));
                return Err(error).with_context(|| {
                    format!("Unable to send the LLM request to {}", config.endpoint)
                });
            }
        };

        let status = response.status();
        let headers_us = started.elapsed().as_micros();
        let text = match response.text().await {
            Ok(text) => text,
            Err(error) => {
                self.trace("request_failed", check_id, request_id, || json!({"pass": pass, "status": status.as_u16(), "duration_us": started.elapsed().as_micros(), "timeout": error.is_timeout(), "body": error.is_body()}));
                return Err(error.into());
            }
        };
        self.trace("request_finished", check_id, request_id, || {
            let parsed = serde_json::from_str::<Value>(&text).ok();
            json!({"pass": pass, "queue_us": queue_us, "headers_us": headers_us,
                "serialize_us": serialize_us, "diagnostics_us": diagnostics_us,
                "duration_us": started.elapsed().as_micros(), "total_us": queued.elapsed().as_micros(),
                "status": status.as_u16(), "response_bytes": text.len(), "response_chars": text.chars().count(),
                "usage": parsed.as_ref().and_then(|value| value.get("usage")), "server_stats": parsed.as_ref().and_then(|value| value.get("stats")), "response": text})
        });

        if !status.is_success() {
            return Err(anyhow!("The LLM server returned {status}: {text}"));
        }

        Ok(text)
    }
}

/// The body of a warm-up request: a few words and one output token.
fn warm_up_body(config: &LlmConfig) -> Value {
    let mut body = json!({
        "temperature": 0,
        "stream": false,
        "max_tokens": 1,
        "messages": [{ "role": "user", "content": "Reply with OK." }],
    });

    set_model_fields(config, &mut body);

    body
}

/// Whether the request failed because no connection to the server was possible.
fn is_connection_error(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<reqwest::Error>()
            .is_some_and(reqwest::Error::is_connect)
    })
}

/// Whether the request failed because the server could not be reached: no connection was
/// possible, or the server did not answer in time. An error answer of the server or a model
/// answer that cannot be read is not such an error.
pub fn is_unreachable_error(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<reqwest::Error>()
            .is_some_and(|error| error.is_connect() || error.is_timeout())
    })
}

/// Splits sentences into request batches of at most [`LlmConfig::batch_size`] sentences
/// and [`LlmConfig::max_batch_chars`] characters. A longer sentence gets its own batch.
pub fn batches(config: &LlmConfig, sentences: Vec<String>) -> Vec<Vec<String>> {
    let batch_size = config.batch_size.max(1);

    sentences
        .into_iter()
        .fold(Vec::new(), |mut batches, sentence| {
            let fits = batches.last().is_some_and(|batch: &Vec<String>| {
                let chars: usize = batch.iter().map(|s| s.chars().count()).sum();
                batch.len() < batch_size
                    && chars + sentence.chars().count() <= config.max_batch_chars
            });

            if fits {
                batches.last_mut().unwrap().push(sentence);
            } else {
                batches.push(vec![sentence]);
            }
            batches
        })
}

/// Gets the sentences of a document that are worth an LLM request.
///
/// A sentence is skipped when it has fewer than [`LlmConfig::min_words`] words or contains
/// a code block. When [`LlmConfig::complete_sentences_only`] is set, a sentence must also
/// end with `.`, `!` or `?`.
pub fn sentences(document: &Document, config: &LlmConfig) -> Vec<Sentence> {
    let source = document.get_source();

    document
        .iter_sentences()
        .filter_map(|tokens| {
            let content: Vec<&Token> = tokens
                .iter()
                .filter(|token| !token.kind.is_whitespace() && !token.kind.is_paragraph_break())
                .collect();

            let is_complete = content
                .last()
                .is_some_and(|token| token.kind.is_sentence_terminator());
            // Inline code is unlintable too, but `mask` protects it. Block-level unlintable
            // content (a code block) has line breaks, and the whole sentence is skipped.
            let has_block_unlintable = content.iter().any(|token| {
                token.kind.is_unlintable() && token.span.get_content(source).contains(&'\n')
            });
            let word_count = content.iter().filter(|token| token.kind.is_word()).count();

            if (config.complete_sentences_only && !is_complete)
                || has_block_unlintable
                || word_count < config.min_words
            {
                return None;
            }

            let span = Span::new(content.first()?.span.start, content.last()?.span.end);

            Some(Sentence {
                span,
                text: span.get_content_string(source),
            })
        })
        .collect()
}

/// Converts the outcome for one sentence to lints with document positions.
pub fn outcome_to_lints(sentence: &Sentence, outcome: &Outcome) -> Vec<Lint> {
    let Outcome::Fixed(fixes) = outcome else {
        return Vec::new();
    };

    if is_phrasing(outcome) {
        return vec![Lint {
            span: sentence.span,
            lint_kind: LintKind::Readability,
            suggestions: vec![Suggestion::ReplaceWith(
                apply_fixes(&sentence.text, fixes).chars().collect(),
            )],
            message: format!(
                "[Proofread] {}",
                fixes
                    .iter()
                    .find(|fix| !fix.why.is_empty())
                    .map_or("More natural phrasing.", |fix| fix.why.as_str())
            ),
            priority: LLM_LINT_PRIORITY,
        }];
    }

    fixes
        .iter()
        .map(|fix| {
            let message = if fix.why.is_empty() && fix.replacement.is_empty() {
                "The AI check suggests removing this text.".to_owned()
            } else if fix.why.is_empty() {
                format!("The AI check suggests \"{}\".", fix.replacement)
            } else {
                fix.why.clone()
            };

            Lint {
                span: Span::new(
                    sentence.span.start + fix.start,
                    sentence.span.start + fix.end,
                ),
                lint_kind: lint_kind(&fix.kind),
                suggestions: vec![if fix.replacement.is_empty() {
                    Suggestion::Remove
                } else {
                    Suggestion::ReplaceWith(fix.replacement.chars().collect())
                }],
                message: format!("[LLM] {message}"),
                priority: LLM_LINT_PRIORITY,
            }
        })
        .collect()
}

fn lint_kind(kind: &str) -> LintKind {
    match kind {
        "word" => LintKind::WordChoice,
        "punctuation" => LintKind::Punctuation,
        "clarity" => LintKind::Readability,
        _ => LintKind::Grammar,
    }
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;

    fn completion(fixes: Value) -> String {
        json!({ "choices": [{ "message": { "content": json!({ "fixes": fixes }).to_string() } }] })
            .to_string()
    }

    fn texts(found: &[Sentence]) -> Vec<&str> {
        found.iter().map(|s| s.text.as_str()).collect()
    }

    #[test]
    fn complete_sentences_only_skips_the_last_unfinished_sentence() {
        let document = Document::new_plain_english_curated(
            "Yesterday I go to the store. Hi. I am still typing this",
        );

        let config = LlmConfig::default();
        assert_eq!(
            texts(&sentences(&document, &config)),
            vec!["Yesterday I go to the store."]
        );

        let chat = LlmConfig {
            complete_sentences_only: false,
            ..LlmConfig::default()
        };
        assert_eq!(
            texts(&sentences(&document, &chat)),
            vec!["Yesterday I go to the store.", "I am still typing this"]
        );
    }

    #[test]
    fn inline_code_is_kept_and_code_blocks_are_skipped() {
        let document = Document::new_markdown_default_curated(
            "Run `pnpm test` before you open a pull request.\n\n```\nlet x = 1;\nfoo();\nbar();\n```\n",
        );

        assert_eq!(
            texts(&sentences(&document, &LlmConfig::default())),
            vec!["Run `pnpm test` before you open a pull request."]
        );
    }

    #[test]
    fn sentence_spans_point_into_the_source() {
        let source = "Café 😀 is nice.  Yesterday I go to the store.";
        let document = Document::new_plain_english_curated(source);
        let chars: Vec<char> = source.chars().collect();

        for sentence in sentences(&document, &LlmConfig::default()) {
            assert_eq!(sentence.span.get_content_string(&chars), sentence.text);
        }
    }

    #[test]
    fn batches_respect_size_and_char_limits() {
        let config = LlmConfig {
            batch_size: 2,
            max_batch_chars: 10,
            ..LlmConfig::default()
        };
        let input = ["aaa", "bbb", "ccc", "dddddddddddd", "e"]
            .map(str::to_owned)
            .to_vec();

        assert_eq!(
            batches(&config, input),
            vec![
                vec!["aaa", "bbb"],
                vec!["ccc"],
                vec!["dddddddddddd"],
                vec!["e"]
            ]
        );
    }

    #[test]
    fn claim_returns_each_sentence_only_once() {
        let checker = LlmChecker::default();
        let config = LlmConfig::default();
        let claim = |s: &[&str]| {
            checker.claim(
                &config,
                Dialect::American,
                s.iter().map(|s| s.to_string()).collect(),
            )
        };

        assert_eq!(claim(&["A b c.", "D e f."]), vec!["A b c.", "D e f."]);
        assert_eq!(claim(&["A b c.", "G h i."]), vec!["G h i."]);
    }

    /// Reads one HTTP request (headers and body) and returns it as text.
    async fn read_request(stream: &mut tokio::net::TcpStream) -> String {
        let mut data = Vec::new();
        let mut buffer = [0; 4096];

        loop {
            let read = stream.read(&mut buffer).await.unwrap();
            data.extend_from_slice(&buffer[..read]);
            let text = String::from_utf8_lossy(&data).into_owned();

            if let Some(header_end) = text.find("\r\n\r\n") {
                let length: usize = text[..header_end]
                    .lines()
                    .find_map(|line| {
                        line.to_lowercase()
                            .strip_prefix("content-length:")
                            .map(|v| v.trim().parse().unwrap())
                    })
                    .unwrap_or(0);
                if data.len() >= header_end + 4 + length || read == 0 {
                    return text;
                }
            }
        }
    }

    /// Starts an HTTP server that answers with `bodies`, one per request, in order.
    /// Returns its URL and the received requests.
    async fn mock_server(bodies: Vec<String>) -> (String, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let received = requests.clone();

        tokio::spawn(async move {
            for body in bodies {
                let (mut stream, _) = listener.accept().await.unwrap();
                let request = read_request(&mut stream).await;
                received.lock().unwrap().push(request);
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(response.as_bytes()).await.unwrap();
            }
        });

        (format!("http://{address}/v1/chat/completions"), requests)
    }

    #[tokio::test]
    async fn diagnostics_keep_complete_requests_and_responses() {
        let response = json!({"choices": [{"message": {"content": "🙂 reply\n".repeat(4000)}}], "usage": {"completion_tokens": 42}}).to_string();
        let (endpoint, _) = mock_server(vec![response.clone()]).await;
        let records = Arc::new(Mutex::new(Vec::new()));
        let captured = records.clone();
        let checker = LlmChecker::default().with_diagnostics(Diagnostics::new(
            || true,
            move |event| captured.lock().unwrap().push(event),
        ));
        let body = json!({"messages": [{"role": "user", "content": "A long formatted draft\n".repeat(2000)}]});
        let config = LlmConfig {
            endpoint,
            ..LlmConfig::default()
        };
        assert_eq!(checker.complete(&config, &body).await.unwrap(), response);
        let records = records.lock().unwrap();
        let queued = records
            .iter()
            .find(|event| event.stage == "request_queued")
            .unwrap();
        let finished = records
            .iter()
            .find(|event| event.stage == "request_finished")
            .unwrap();
        assert_eq!(queued.data["body"], body);
        assert_eq!(finished.data["response"], response);
        assert_eq!(finished.data["usage"]["completion_tokens"], 42);
        assert_eq!(queued.request_id, finished.request_id);
        assert_eq!(finished.data["response_bytes"], response.len());
        assert!(finished.data["queue_us"].is_u64());
        assert!(finished.data["duration_us"].is_u64());
    }

    #[tokio::test]
    async fn diagnostics_link_guard_rejections_to_the_raw_reply() {
        let response = completion(
            json!([{"id": 1, "text": "I do not like it.", "kind": "grammar", "why": "Changed meaning."}]),
        );
        let (endpoint, _) = mock_server(vec![response]).await;
        let records = Arc::new(Mutex::new(Vec::new()));
        let captured = records.clone();
        let checker = LlmChecker::default().with_diagnostics(Diagnostics::new(
            || true,
            move |event| captured.lock().unwrap().push(event),
        ));
        let config = LlmConfig {
            endpoint,
            ..LlmConfig::default()
        };
        let outcomes = checker
            .check_batch(&config, Dialect::American, vec!["I like it.".to_owned()])
            .await
            .unwrap();
        assert_eq!(
            outcomes,
            [Outcome::Rejected(crate::guards::Rejection::Negation)]
        );
        let records = records.lock().unwrap();
        let response = records
            .iter()
            .find(|event| event.stage == "request_finished")
            .unwrap();
        let parsed = records
            .iter()
            .find(|event| event.stage == "interpret")
            .unwrap();
        assert_eq!(response.check_id, parsed.check_id);
        assert!(
            response.data["response"]
                .as_str()
                .unwrap()
                .contains("I do not like it.")
        );
        assert_eq!(parsed.data["outcomes"][0]["result"], "rejected");
        assert_eq!(parsed.data["outcomes"][0]["value"], "negation");
    }

    #[tokio::test]
    async fn diagnostics_record_queueing_before_the_request_gets_a_slot() {
        let (endpoint, _) = mock_server(vec!["{}".to_owned()]).await;
        let records = Arc::new(Mutex::new(Vec::new()));
        let captured = records.clone();
        let queued = Arc::new(tokio::sync::Notify::new());
        let notify = queued.clone();
        let checker = LlmChecker::default().with_diagnostics(Diagnostics::new(
            || true,
            move |event| {
                let is_queued = event.stage == "request_queued";
                captured.lock().unwrap().push(event);
                if is_queued {
                    notify.notify_one();
                }
            },
        ));
        let slot = checker.request_slot.acquire().await.unwrap();
        let sending = checker.clone();
        let config = LlmConfig {
            endpoint,
            ..LlmConfig::default()
        };
        let task =
            tokio::spawn(async move { sending.complete(&config, &json!({"messages": []})).await });
        tokio::time::timeout(Duration::from_secs(2), queued.notified())
            .await
            .unwrap();
        assert_eq!(
            records
                .lock()
                .unwrap()
                .iter()
                .map(|event| event.stage)
                .collect::<Vec<_>>(),
            ["request_queued"]
        );
        drop(slot);
        task.await.unwrap().unwrap();
        assert_eq!(
            records
                .lock()
                .unwrap()
                .iter()
                .map(|event| event.stage)
                .collect::<Vec<_>>(),
            ["request_queued", "request_started", "request_finished"]
        );
    }

    #[tokio::test]
    async fn echoed_sentence_is_sent_again_with_the_note() {
        let (endpoint, requests) = mock_server(vec![
            // The model flags sentence 1 but returns it unchanged.
            completion(json!([{ "id": 1, "text": "She go home.", "kind": "grammar", "why": "Agreement." }])),
            completion(json!([{ "id": 1, "text": "She goes home.", "kind": "grammar", "why": "Agreement." }])),
        ])
        .await;
        let config = LlmConfig {
            endpoint,
            ..LlmConfig::default()
        };

        let outcomes = LlmChecker::default()
            .check_sentences(&config, Dialect::American, vec!["She go home.".to_owned()])
            .await
            .unwrap();

        assert!(matches!(&outcomes[0], Outcome::Fixed(fixes) if fixes[0].replacement == "goes"));
        let requests = requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert!(!requests[0].contains("returned it unchanged"));
        assert!(requests[1].contains("returned it unchanged"));
    }

    #[tokio::test]
    async fn second_echo_counts_as_correct() {
        let echo = completion(
            json!([{ "id": 1, "text": "She goes home.", "kind": "grammar", "why": "Agreement." }]),
        );
        let (endpoint, _) = mock_server(vec![echo.clone(), echo]).await;
        let config = LlmConfig {
            endpoint,
            ..LlmConfig::default()
        };

        let outcomes = LlmChecker::default()
            .check_sentences(
                &config,
                Dialect::American,
                vec!["She goes home.".to_owned()],
            )
            .await
            .unwrap();

        assert_eq!(outcomes, vec![Outcome::Correct]);
    }

    #[tokio::test]
    async fn check_batch_fills_the_cache_and_lookup_returns_lints() {
        let (endpoint, requests) = mock_server(vec![
            completion(json!([
                { "id": 1, "text": "I went to work and yesterday I went home.", "kind": "grammar", "why": "Past tense." }
            ])),
            // The second check of the corrected sentence finds nothing more.
            completion(json!([])),
        ])
        .await;
        let config = LlmConfig {
            enabled: true,
            endpoint,
            ..LlmConfig::default()
        };
        let checker = LlmChecker::default();
        let source = "I went to work and yesterday I go home. Another sentence is here.";
        let document = Document::new_plain_english_curated(source);

        let before = checker.lookup(&config, Dialect::American, &document);
        assert!(before.lints.is_empty());
        assert_eq!(before.missing.len(), 2);

        assert_eq!(checker.generation(), 0);
        let claimed = checker.claim(&config, Dialect::American, before.missing);
        let mut outcomes = Vec::new();
        for batch in batches(&config, claimed) {
            let sentences = batch.len();
            let batch_outcomes = checker
                .check_batch(&config, Dialect::American, batch)
                .await
                .unwrap();
            assert_eq!(batch_outcomes.len(), sentences);
            outcomes.extend(batch_outcomes);
        }
        // One outcome per sentence, in the order of the batch.
        assert!(matches!(outcomes[0], Outcome::Fixed(_)));
        assert_eq!(outcomes[1], Outcome::Correct);

        let after = checker.lookup(&config, Dialect::American, &document);
        let chars: Vec<char> = source.chars().collect();
        // One store after each check.
        assert_eq!(checker.generation(), 2);
        assert_eq!(requests.lock().unwrap().len(), 2);
        assert!(requests.lock().unwrap()[1].contains("I went to work and yesterday I went home."));
        assert!(after.missing.is_empty());
        assert_eq!(after.lints.len(), 1);
        assert_eq!(after.lints[0].span.get_content_string(&chars), "go");
        assert_eq!(after.lints[0].message, "[LLM] Past tense.");
        assert!(checker.pending.lock().unwrap().is_empty());

        // The corrected text is known as correct: the check after "Fix all" sends nothing.
        let fixed = Document::new_plain_english_curated(
            "I went to work and yesterday I went home. Another sentence is here.",
        );
        let lookup = checker.lookup(&config, Dialect::American, &fixed);
        assert!(lookup.missing.is_empty());
        assert!(lookup.lints.is_empty());
    }

    #[tokio::test]
    async fn second_check_adds_the_errors_that_the_first_check_missed() {
        // The case from the suggestion log: the first answer moved the phrase, but did not
        // fix the misspelled word.
        let sentence = "Then create a PR with the fix, run a few times the tests job on the PR to ensure no flackiness.";
        let (endpoint, requests) = mock_server(vec![
            completion(json!([{
                "id": 1, "text": "Then create a PR with the fix, run the tests job a few times on the PR to ensure no flackiness.",
                "kind": "clarity", "why": "Word order.",
                "changes": [{ "old": "run a few times the tests job", "new": "run the tests job a few times", "kind": "clarity", "why": "Word order." }],
            }])),
            completion(json!([{
                "id": 1, "text": "Then create a PR with the fix, run the tests job a few times on the PR to ensure no flakiness.",
                "kind": "word", "why": "Spelling.",
                "changes": [{ "old": "flackiness", "new": "flakiness", "kind": "word", "why": "Spelling." }],
            }])),
        ])
        .await;
        let config = LlmConfig {
            enabled: true,
            endpoint,
            ..LlmConfig::default()
        };

        let outcomes = LlmChecker::default()
            .check_sentences(&config, Dialect::American, vec![sentence.to_owned()])
            .await
            .unwrap();

        let Outcome::Fixed(fixes) = &outcomes[0] else {
            panic!("{outcomes:?}");
        };
        assert_eq!(
            crate::check::apply_fixes(sentence, fixes),
            "Then create a PR with the fix, run the tests job a few times on the PR to ensure no flakiness."
        );
        let reasons: Vec<&str> = fixes.iter().map(|fix| fix.why.as_str()).collect();
        assert_eq!(reasons, ["Word order.", "Word order.", "Spelling."]);
        assert_eq!(requests.lock().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn without_the_second_check_one_request_is_sent() {
        let (endpoint, requests) = mock_server(vec![completion(json!([
            { "id": 1, "text": "She goes home.", "kind": "grammar", "why": "Agreement." }
        ]))])
        .await;
        let config = LlmConfig {
            enabled: true,
            endpoint,
            second_pass: false,
            ..LlmConfig::default()
        };

        let outcomes = LlmChecker::default()
            .check_sentences(&config, Dialect::American, vec!["She go home.".to_owned()])
            .await
            .unwrap();

        assert!(matches!(outcomes[0], Outcome::Fixed(_)));
        assert_eq!(requests.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn proofreading_is_cached_separately_and_never_starts_a_second_pass() {
        let (endpoint, requests) = mock_server(vec![completion(json!([
            {"id":1,"text":"We threw a party for her birthday.","kind":"natural","why":"Natural collocation."}
        ]))]).await;
        let config = LlmConfig {
            enabled: true,
            proofreading: true,
            endpoint,
            ..LlmConfig::default()
        };
        let checker = LlmChecker::default();
        let text = "We made a party for her birthday.";
        checker
            .check_batch(&config, Dialect::American, vec![text.to_owned()])
            .await
            .unwrap();
        assert_eq!(requests.lock().unwrap().len(), 1);
        let document = Document::new_plain_english_curated(text);
        let lookup = checker.lookup(&config, Dialect::American, &document);
        assert!(lookup.missing.is_empty());
        assert_eq!(lookup.lints.len(), 1);
        assert!(is_proofreading(&lookup.lints[0]));
        assert_eq!(lookup.lints[0].span, Span::new(0, text.chars().count()));
        assert!(
            checker
                .lookup(
                    &config,
                    Dialect::American,
                    &Document::new_plain_english_curated("We threw a party for her birthday.")
                )
                .missing
                .is_empty()
        );
        let mut off = config.clone();
        off.proofreading = false;
        assert_eq!(
            checker
                .lookup(&off, Dialect::American, &document)
                .missing
                .len(),
            1
        );
    }

    #[tokio::test]
    async fn grammar_second_pass_keeps_phrasing_cached_for_the_corrected_sentence() {
        let (endpoint, requests) = mock_server(vec![
            completion(
                json!([{"id":1,"text":"We made a party for her birthday.","kind":"grammar"}]),
            ),
            completion(
                json!([{"id":1,"text":"We threw a party for her birthday.","kind":"natural"}]),
            ),
        ])
        .await;
        let config = LlmConfig {
            enabled: true,
            proofreading: true,
            endpoint,
            ..LlmConfig::default()
        };
        let checker = LlmChecker::default();
        checker
            .check_batch(
                &config,
                Dialect::American,
                vec!["We makes a party for her birthday.".to_owned()],
            )
            .await
            .unwrap();
        assert_eq!(requests.lock().unwrap().len(), 2);
        let original = checker.lookup(
            &config,
            Dialect::American,
            &Document::new_plain_english_curated("We makes a party for her birthday."),
        );
        assert!(!is_proofreading(&original.lints[0]));
        let corrected = checker.lookup(
            &config,
            Dialect::American,
            &Document::new_plain_english_curated("We made a party for her birthday."),
        );
        assert!(corrected.missing.is_empty());
        assert!(is_proofreading(&corrected.lints[0]));
        assert!(
            checker
                .lookup(
                    &config,
                    Dialect::American,
                    &Document::new_plain_english_curated("We threw a party for her birthday.")
                )
                .missing
                .is_empty()
        );
    }

    #[tokio::test]
    async fn a_failed_second_check_keeps_the_first_fixes() {
        // The mock server answers only the first request.
        let (endpoint, _) = mock_server(vec![completion(json!([
            { "id": 1, "text": "She goes home.", "kind": "grammar", "why": "Agreement." }
        ]))])
        .await;
        let config = LlmConfig {
            enabled: true,
            endpoint,
            timeout_ms: 2_000,
            ..LlmConfig::default()
        };

        let outcomes = LlmChecker::default()
            .check_sentences(&config, Dialect::American, vec!["She go home.".to_owned()])
            .await
            .unwrap();

        let Outcome::Fixed(fixes) = &outcomes[0] else {
            panic!("{outcomes:?}");
        };
        assert_eq!(fixes[0].replacement, "goes");
    }

    #[tokio::test]
    async fn failed_check_is_not_cached_and_not_pending() {
        let config = LlmConfig {
            enabled: true,
            // Nothing listens on port 9 (discard) on a normal machine.
            endpoint: "http://127.0.0.1:9/v1/chat/completions".to_owned(),
            timeout_ms: 2_000,
            ..LlmConfig::default()
        };
        let checker = LlmChecker::default();
        let claimed = checker.claim(
            &config,
            Dialect::American,
            vec!["Yesterday I go home.".to_owned()],
        );

        assert!(
            checker
                .check_batch(&config, Dialect::American, claimed)
                .await
                .is_err()
        );
        assert!(checker.pending.lock().unwrap().is_empty());
        assert!(checker.cache.lock().unwrap().is_empty());
        assert_eq!(checker.generation(), 0);
    }

    /// Returns the JSON body of an HTTP request that [`read_request`] received.
    fn request_json(request: &str) -> Value {
        let (_, body) = request.split_once("\r\n\r\n").unwrap();
        serde_json::from_str(body).unwrap()
    }

    #[tokio::test]
    async fn warm_up_sends_one_small_request_with_the_model() {
        let (endpoint, requests) = mock_server(vec![completion(json!([]))]).await;
        let config = LlmConfig {
            enabled: true,
            endpoint,
            model: "google/gemma-4-12b".to_owned(),
            ..LlmConfig::default()
        };

        LlmChecker::default().warm_up(&config).await.unwrap();

        let requests = requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        assert!(requests[0].starts_with("POST /v1/chat/completions "));
        let body = request_json(&requests[0]);
        assert_eq!(body["model"], "google/gemma-4-12b");
        assert_eq!(body["reasoning_effort"], "none");
        assert_eq!(body["max_tokens"], 1);
        assert_eq!(body["messages"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn warm_up_body_omits_empty_optional_fields() {
        let config = LlmConfig {
            reasoning_effort: String::new(),
            ..LlmConfig::default()
        };

        let body = warm_up_body(&config);

        assert!(body.get("model").is_none());
        assert!(body.get("reasoning_effort").is_none());
    }

    #[tokio::test]
    async fn failed_warm_up_returns_an_error() {
        let config = LlmConfig {
            enabled: true,
            // Nothing listens on port 9 (discard) on a normal machine.
            endpoint: "http://127.0.0.1:9/v1/chat/completions".to_owned(),
            timeout_ms: 2_000,
            ..LlmConfig::default()
        };

        assert!(LlmChecker::default().warm_up(&config).await.is_err());
    }

    /// Returns an address where nothing listens now.
    fn free_address() -> std::net::SocketAddr {
        std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
    }

    #[tokio::test]
    async fn warm_up_retries_until_the_server_listens() {
        let address = free_address();
        let config = LlmConfig {
            enabled: true,
            endpoint: format!("http://{address}/v1/chat/completions"),
            ..LlmConfig::default()
        };

        let warm_up = tokio::spawn(async move {
            LlmChecker::default()
                .warm_up_with_retry(&config, Duration::from_secs(10), Duration::from_millis(50))
                .await
        });

        // The first attempts get "connection refused". Then the server starts.
        tokio::time::sleep(Duration::from_millis(300)).await;
        let listener = TcpListener::bind(address).await.unwrap();
        let (mut stream, _) = tokio::time::timeout(Duration::from_secs(5), listener.accept())
            .await
            .expect("the warm-up was not sent again after the connection error")
            .unwrap();
        let request = read_request(&mut stream).await;
        let body = completion(json!([]));
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(response.as_bytes()).await.unwrap();

        warm_up.await.unwrap().unwrap();
        assert_eq!(request_json(&request)["max_tokens"], 1);
        // A successful warm-up sends nothing more.
        let next = tokio::time::timeout(Duration::from_millis(300), listener.accept()).await;
        assert!(next.is_err());
    }

    #[tokio::test]
    async fn warm_up_does_not_retry_other_errors() {
        // The server accepts the connection but never answers, so the request times out.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let config = LlmConfig {
            enabled: true,
            endpoint: format!(
                "http://{}/v1/chat/completions",
                listener.local_addr().unwrap()
            ),
            timeout_ms: 200,
            ..LlmConfig::default()
        };

        let result = LlmChecker::default()
            .warm_up_with_retry(&config, Duration::from_secs(10), Duration::from_millis(50))
            .await;

        assert!(result.is_err());
        assert!(listener.accept().is_ok());
        assert!(listener.accept().is_err());
    }

    #[tokio::test]
    async fn warm_up_stops_retrying_after_the_time_limit() {
        let config = LlmConfig {
            enabled: true,
            endpoint: format!("http://{}/v1/chat/completions", free_address()),
            ..LlmConfig::default()
        };
        let started = Instant::now();

        let result = LlmChecker::default()
            .warm_up_with_retry(
                &config,
                Duration::from_millis(300),
                Duration::from_millis(50),
            )
            .await;

        let error = result.unwrap_err();
        assert!(is_connection_error(&error));
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[tokio::test]
    async fn refused_connection_and_timeout_mean_unreachable() {
        let refused = LlmConfig {
            enabled: true,
            endpoint: format!("http://{}/v1/chat/completions", free_address()),
            ..LlmConfig::default()
        };
        let error = LlmChecker::default().warm_up(&refused).await.unwrap_err();
        assert!(is_unreachable_error(&error));

        // The server accepts the connection but never answers.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let silent = LlmConfig {
            enabled: true,
            endpoint: format!(
                "http://{}/v1/chat/completions",
                listener.local_addr().unwrap()
            ),
            timeout_ms: 200,
            ..LlmConfig::default()
        };
        let error = LlmChecker::default().warm_up(&silent).await.unwrap_err();
        assert!(is_unreachable_error(&error));
    }

    #[test]
    fn bad_answers_do_not_mean_unreachable() {
        assert!(!is_unreachable_error(&anyhow!(
            "The LLM answer has no JSON object with fixes: Hello"
        )));
        assert!(!is_unreachable_error(&anyhow!(
            "The LLM server returned 500 Internal Server Error: model crashed"
        )));
    }
}
