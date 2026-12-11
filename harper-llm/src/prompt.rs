//! The check prompt and the request body.
//!
//! The rules and the example are Margin's check prompt, version 3, JSON format
//! (`packages/core/src/prompts/check.ts`, MIT, see `THIRD_PARTY_NOTICES.md`).
//!
//! Margin also tells the model not to fix capitalization. The prompt keeps that rule, but
//! asks for "I" in place of a lowercase pronoun "i": with Harper's rules off, nothing else
//! fixes it.
//!
//! One change: Margin tells the model not to fix spelling. With that rule, Gemma 4 often
//! did not see the tense error in "Ystrday we go to the office", because it did not read
//! "Ystrday" as "Yesterday". Now the model also fixes misspelled words. Its spelling fixes
//! are not shown twice: integrations drop LLM lints that overlap Harper's lints.

use harper_core::Dialect;
use serde_json::{Value, json};

use crate::LlmConfig;

/// Change this on any change to the prompt bytes or to the request parameters.
/// It is part of every cache key, so old results become invalid.
pub const PROMPT_VERSION: u32 = 6;

/// Optional instructions, included in the existing grammar request.
const PROOFREADING_NOTE: &str = r#"
Optional natural-phrasing check: in the SAME answer, you may also suggest a change to a grammatically correct sentence ONLY when it has a clearly unnatural collocation or awkward word order. Use kind "natural" for these suggestions and their changes. Do not mix grammar errors and natural phrasing for the same sentence: grammar takes priority. Do not polish already natural English, prefer synonyms, shorten wording merely for brevity, expand contractions, change regional usage, or add punctuation. Preserve meaning, intent, names, technical terms, facts, numbers and negation. An empty list is better than a marginal suggestion. Never label spelling or grammar errors as "natural".
"#;

fn configured_system_prompt(config: &LlmConfig, dialect: Dialect) -> String {
    let prompt = system_prompt(dialect);
    if !config.proofreading {
        return prompt;
    }
    let prompt = prompt
        .replace(
            "- change a sentence that is already correct",
            "- change a sentence that is already correct and naturally phrased",
        )
        .replace(
            "- change word choice, tone, style or dialect",
            "- change tone, formality or dialect; prefer the smallest useful change",
        )
        .replace(
            "grammar|word|punctuation|clarity",
            "grammar|word|punctuation|clarity|natural",
        );
    format!("{prompt}\n{PROOFREADING_NOTE}")
}

fn dialect_name(dialect: Dialect) -> &'static str {
    match dialect {
        Dialect::American => "American",
        Dialect::British => "British",
        Dialect::Australian => "Australian",
        Dialect::Canadian => "Canadian",
        Dialect::Indian => "Indian",
    }
}

/// The system prompt.
pub fn system_prompt(dialect: Dialect) -> String {
    let dialect = dialect_name(dialect);

    format!(
        r#"You are a copy editor doing a minimal-edit proofread of {dialect} English.

You receive sentences as <s id="N">…</s>. Some may be correct.
Fix only clear errors:
- misspelled words
- grammar and agreement (subject–verb, pronoun, tense consistency)
- a wrong word that is still a real word (their/there, affect/effect)
- missing, repeated or extra words
- run-on sentences and comma splices
- punctuation that changes or hides the meaning
- a lowercase "i" as the pronoun (write "I", also in "i'm", "i've", "i'll", "i'd")
Do not:
- change a sentence that is already correct
- change word choice, tone, style or dialect
- touch placeholders like ⟦0⟧; keep each one exactly once, in order
- add or remove negation, numbers, names or facts
- change product names, proper nouns or technical terms
- fix other capitalization
- add optional punctuation: commas after introductory words or phrases, commas around "however" or "on the other hand", hyphens, or dashes in place of hyphens
- treat headings, list items, labels or short fragments as errors (don't add a final period or complete them)
Return only the sentences you changed, each as the full corrected sentence, with a kind and a reason of at most 12 words. Also list each separate change in the sentence in "changes": "old" is the exact original words that the change replaces, "new" is the words that replace them, and "why" is the reason for this change only, at most 8 words. If nothing needs fixing, return an empty list.

Answer with JSON only: {{"fixes":[{{"id":N,"text":"…","kind":"grammar|word|punctuation|clarity","why":"…","changes":[{{"old":"…","new":"…","kind":"grammar|word|punctuation|clarity","why":"…"}}]}}]}}

Example input:
<s id="1">The dogs barks at night.</s>
<s id="2">Open ⟦0⟧ to start.</s>
<s id="3">We was ready, the bus was late.</s>
Example output:
{{"fixes":[{{"id":1,"text":"The dogs bark at night.","kind":"grammar","why":"Plural subject takes a plural verb.","changes":[{{"old":"barks","new":"bark","kind":"grammar","why":"Plural subject takes a plural verb."}}]}},{{"id":3,"text":"We were ready, but the bus was late.","kind":"grammar","why":"Subject–verb agreement and a comma splice.","changes":[{{"old":"was ready","new":"were ready","kind":"grammar","why":"Plural subject takes \"were\"."}},{{"old":"ready, the","new":"ready, but the","kind":"punctuation","why":"Joins two clauses without a comma splice."}}]}}]}}"#
    )
}

/// The user prompt: one numbered sentence per line, with whitespace collapsed.
/// Ids start at 1.
pub fn user_prompt(masked_sentences: &[String]) -> String {
    masked_sentences
        .iter()
        .enumerate()
        .map(|(i, text)| {
            let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
            format!("<s id=\"{}\">{collapsed}</s>", i + 1)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The JSON schema of the answer.
fn answer_schema(proofreading: bool) -> Value {
    let mut schema = json!({
        "type": "object",
        "properties": {
            "fixes": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "id": { "type": "integer" },
                        "text": { "type": "string" },
                        "kind": { "type": "string", "enum": ["grammar", "word", "punctuation", "clarity"] },
                        "why": { "type": "string" },
                        "changes": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "old": { "type": "string" },
                                    "new": { "type": "string" },
                                    "kind": { "type": "string", "enum": ["grammar", "word", "punctuation", "clarity"] },
                                    "why": { "type": "string" },
                                },
                                "required": ["old", "new", "kind", "why"],
                                "additionalProperties": false,
                            },
                        },
                    },
                    "required": ["id", "text", "kind", "why", "changes"],
                    "additionalProperties": false,
                },
            },
        },
        "required": ["fixes"],
        "additionalProperties": false,
    });
    if proofreading {
        for path in [
            "/properties/fixes/items/properties/kind/enum",
            "/properties/fixes/items/properties/changes/items/properties/kind/enum",
        ] {
            schema
                .pointer_mut(path)
                .unwrap()
                .as_array_mut()
                .unwrap()
                .push(json!("natural"));
        }
    }
    schema
}

/// Added to the user prompt, with the words of the user dictionary that the sentences contain.
/// In tests with Gemma 4 12B, this kept all such words and found the same other errors as
/// without it, and it was not slower: the model writes fewer changes. Masking the words like
/// code (or marking them with tags) also kept them, but then the model could not fix "a" to
/// "an" before such a word or the verb after it ("The Jiras is open").
pub const KEEP_WORDS_NOTE: &str = "These words are correct; keep them unchanged:";

/// The note with the user dictionary words `words`, or `None` when there are none.
pub fn keep_words_note(words: &[String]) -> Option<String> {
    (!words.is_empty()).then(|| format!("{KEEP_WORDS_NOTE} {}.", words.join(", ")))
}

/// Added to the user prompt when a sentence is sent again, alone, because the model
/// flagged it but returned it unchanged. Margin's text.
pub const ECHO_NOTE: &str = "Note: you flagged this sentence as wrong earlier but returned it unchanged. If it has an error, return the corrected sentence with the error actually fixed. If it is correct, return no fixes.";

/// The body of a chat completions request for a batch of masked sentences.
/// `note` is added after the sentences (see [`ECHO_NOTE`]).
pub fn request_body(
    config: &LlmConfig,
    dialect: Dialect,
    masked_sentences: &[String],
    note: Option<&str>,
) -> Value {
    let sentences = user_prompt(masked_sentences);
    let user = match note {
        Some(note) => format!("{sentences}\n\n{note}"),
        None => sentences,
    };

    // Enough for every sentence to come back changed, with its reasons, its list of changes
    // and JSON overhead. Margin's smaller budget (characters / 4 * 1.4 + 150) cut off answers
    // for 8 sentences.
    let max_tokens = 512.max(user.chars().count() / 2 + 128 * masked_sentences.len() + 150);

    let mut body = json!({
        "temperature": 0,
        "stream": false,
        "max_tokens": max_tokens,
        "messages": [
            { "role": "system", "content": configured_system_prompt(config, dialect) },
            { "role": "user", "content": user },
        ],
    });

    if config.structured_output {
        body["response_format"] = json!({
            "type": "json_schema",
            "json_schema": { "name": "fixes", "strict": true, "schema": answer_schema(config.proofreading) },
        });
    }
    set_model_fields(config, &mut body);

    body
}

/// Sets the optional `model` and `reasoning_effort` request fields. An empty value omits
/// its field.
pub fn set_model_fields(config: &LlmConfig, body: &mut Value) {
    if !config.model.is_empty() {
        body["model"] = Value::String(config.model.clone());
    }
    if !config.reasoning_effort.is_empty() {
        body["reasoning_effort"] = Value::String(config.reasoning_effort.clone());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proofreading_is_optional_in_the_same_request_and_schema() {
        let mut config = LlmConfig::default();
        let baseline = request_body(&config, Dialect::American, &["A b c.".to_owned()], None);
        assert_eq!(
            baseline["messages"][0]["content"],
            system_prompt(Dialect::American)
        );
        config.proofreading = true;
        config.structured_output = true;
        let body = request_body(&config, Dialect::American, &["A b c.".to_owned()], None);
        assert_eq!(body["messages"].as_array().unwrap().len(), 2);
        assert!(
            body["messages"][0]["content"]
                .as_str()
                .unwrap()
                .contains("clearly unnatural collocation")
        );
        assert!(body["response_format"]["json_schema"]["schema"]["properties"]["fixes"]["items"]["properties"]["kind"]["enum"].as_array().unwrap().contains(&json!("natural")));
    }

    #[test]
    fn user_prompt_numbers_sentences_and_collapses_whitespace() {
        assert_eq!(
            user_prompt(&["One  two.".to_owned(), "Three\nfour.".to_owned()]),
            "<s id=\"1\">One two.</s>\n<s id=\"2\">Three four.</s>"
        );
    }

    #[test]
    fn system_prompt_names_the_dialect_and_has_the_example() {
        let prompt = system_prompt(Dialect::British);

        assert!(prompt.starts_with(
            "You are a copy editor doing a minimal-edit proofread of British English."
        ));
        assert!(prompt.contains(r#"{"fixes":[{"id":1,"text":"The dogs bark at night.""#));
    }

    #[test]
    fn request_body_sets_optional_fields() {
        let mut config = LlmConfig::default();
        let body = request_body(&config, Dialect::American, &["A b c.".to_owned()], None);
        assert!(body.get("model").is_none());
        assert!(body.get("response_format").is_none());
        assert_eq!(body["reasoning_effort"], "none");
        assert_eq!(body["temperature"], 0);
        assert_eq!(body["max_tokens"], 512);

        config.model = "google/gemma-4-26b-a4b".to_owned();
        config.reasoning_effort = String::new();
        config.structured_output = true;
        let body = request_body(&config, Dialect::American, &["A b c.".to_owned()], None);
        assert_eq!(body["model"], "google/gemma-4-26b-a4b");
        assert!(body.get("reasoning_effort").is_none());
        assert_eq!(body["response_format"]["type"], "json_schema");
    }

    #[test]
    fn keep_words_note_lists_the_words() {
        assert_eq!(
            keep_words_note(&["flg".to_owned(), "Notr".to_owned()]).as_deref(),
            Some("These words are correct; keep them unchanged: flg, Notr.")
        );
        assert_eq!(keep_words_note(&[]), None);
    }

    #[test]
    fn note_follows_the_sentences() {
        let body = request_body(
            &LlmConfig::default(),
            Dialect::American,
            &["A b c.".to_owned()],
            Some(ECHO_NOTE),
        );

        assert_eq!(
            body["messages"][1]["content"],
            format!("<s id=\"1\">A b c.</s>\n\n{ECHO_NOTE}")
        );
    }
}
