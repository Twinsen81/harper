use std::collections::BTreeSet;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

/// User settings for the LLM check.
///
/// The serialized form uses camelCase keys, so it can come directly from an editor's
/// JSON settings (for example the `harper-ls.llm` object).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LlmConfig {
    /// The LLM check runs only when this is `true`.
    pub enabled: bool,
    /// The full URL of an OpenAI-compatible chat completions endpoint.
    pub endpoint: String,
    /// The model name. An empty string means "the model that the server has loaded".
    pub model: String,
    /// The timeout for one request, in milliseconds.
    pub timeout_ms: u64,
    /// Sentences with fewer words than this are not sent to the LLM.
    pub min_words: usize,
    /// The `reasoning_effort` request field. The default `"none"` turns off "thinking".
    /// In tests with LM Studio, thinking made requests 5 times slower (or caused timeouts)
    /// and did not improve the results. An empty string omits the field.
    pub reasoning_effort: String,
    /// The maximum number of sentences in one request. Margin's evaluation found 8 to be
    /// the best value: 15 lowered recall, 4 was slower and not better.
    pub batch_size: usize,
    /// The maximum number of characters of sentence text in one request.
    pub max_batch_chars: usize,
    /// When `true`, only sentences that end with `.`, `!` or `?` are checked.
    /// This skips the sentence that is being typed in an editor. Chat apps should set it
    /// to `false`, because chat messages often have no final period.
    pub complete_sentences_only: bool,
    /// A fix is rejected when it changes more than this share of the sentence's words
    /// (and more than one word). Case, apostrophe and small spelling corrections do not count
    /// as rewrites for this limit.
    pub max_edit_ratio: f64,
    /// Sends a strict JSON schema (`response_format`) with each request.
    /// Off by default: with LM Studio and Gemma 4 26B-A4B, the schema lowered recall
    /// on Margin's fixtures from 71% to 16%, because the model often answered with an
    /// empty list. The answer parser accepts JSON inside other text without the schema.
    pub structured_output: bool,
    /// Sends each sentence that the model fixed once more, as corrected, and adds the fixes
    /// of this second check. The model often finds only some errors of a sentence in one
    /// answer (for example a word order error, but not the misspelled word next to it).
    pub second_pass: bool,
    /// Also find clearly unnatural phrasing in the same request. Optional style suggestions
    /// stay separate from grammar corrections and never cause a second request by themselves.
    pub proofreading: bool,
    /// The words of the user dictionary, in lowercase. The request names the ones that its
    /// sentences contain, so that the model keeps them unchanged (see
    /// [`crate::prompt::KEEP_WORDS_NOTE`]). Not part of the settings: the integration sets it.
    #[serde(skip)]
    pub user_words: Arc<BTreeSet<String>>,
}

impl LlmConfig {
    /// The words of `sentence` that are in [`Self::user_words`], as written in the sentence,
    /// each once, in order.
    pub fn user_words_in(&self, sentence: &str) -> Vec<String> {
        if self.user_words.is_empty() {
            return Vec::new();
        }
        crate::diff::tokenize(sentence)
            .into_iter()
            .filter(|token| token.chars().any(char::is_alphanumeric))
            .filter(|token| self.user_words.contains(&token.to_lowercase()))
            .fold(Vec::new(), |mut words, token| {
                if !words.contains(&token) {
                    words.push(token);
                }
                words
            })
    }
}

impl Default for LlmConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            endpoint: "http://localhost:1234/v1/chat/completions".to_owned(),
            model: String::new(),
            timeout_ms: 60_000,
            min_words: 3,
            reasoning_effort: "none".to_owned(),
            batch_size: 8,
            max_batch_chars: 2400,
            complete_sentences_only: true,
            max_edit_ratio: 0.35,
            structured_output: false,
            second_pass: true,
            proofreading: false,
            user_words: Arc::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::LlmConfig;

    #[test]
    fn partial_json_keeps_defaults() {
        let config: LlmConfig =
            serde_json::from_str(r#"{ "enabled": true, "model": "google/gemma-4-26b-a4b" }"#)
                .unwrap();

        assert!(config.enabled);
        assert_eq!(config.model, "google/gemma-4-26b-a4b");
        assert_eq!(config.batch_size, 8);
        assert_eq!(config.reasoning_effort, "none");
        assert!(config.second_pass);
        assert!(!config.proofreading);
    }

    #[test]
    fn user_words_are_found_in_a_sentence_as_written() {
        let config = LlmConfig {
            user_words: std::sync::Arc::new(["flg".to_owned(), "notr".to_owned()].into()),
            ..LlmConfig::default()
        };

        assert_eq!(
            config.user_words_in("Add the flg to Notr, and the flg to the flag."),
            ["flg", "Notr"]
        );
        assert!(config.user_words_in("Nothing here.").is_empty());
        assert!(
            LlmConfig::default()
                .user_words_in("Add the flg.")
                .is_empty()
        );
    }

    #[test]
    fn user_words_are_not_read_from_json() {
        let config: LlmConfig =
            serde_json::from_str(r#"{ "enabled": true, "userWords": ["x"] }"#).unwrap();
        assert!(config.user_words.is_empty());
    }

    #[test]
    fn disabled_by_default() {
        assert!(!LlmConfig::default().enabled);
    }
}
