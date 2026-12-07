//! Evaluates the LLM check against Margin's synthetic fixtures (MIT, see `THIRD_PARTY_NOTICES.md`).
//!
//! It uses the real pipeline: the fixtures become one Markdown document (one paragraph per item),
//! Harper splits it into sentences, and the sentences go to the model in batches.
//! The scoring follows Margin's `score.ts`.
//!
//! With `--languagetool`, it scores a local LanguageTool server instead of the LLM. Each item goes
//! to the server's `/v2/check` endpoint as plain text in one request, and the first replacement
//! of each match is applied. The server is not part of Harper; start it separately.
//!
//! Usage:
//!
//! ```sh
//! cargo run --release -p harper-llm --example eval -- \
//!     --model google/gemma-4-26b-a4b [--endpoint URL] [--batch 8] [--complete-only] [--structured-output] [--verbose]
//! cargo run --release -p harper-llm --example eval -- \
//!     --languagetool [--endpoint http://localhost:8081/v2/check] [--language en-US] [--verbose]
//! ```

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use harper_core::linting::{LintGroup, Linter, Suggestion};
use harper_core::spell::FstDictionary;
use harper_core::{Dialect, Document, Span};
use harper_llm::checker::outcome_to_lints;
use harper_llm::diff::{Hunk, apply_hunks};
use harper_llm::{LlmChecker, LlmConfig, Outcome, batches, sentences};
use serde::Deserialize;

const LANGUAGETOOL_ENDPOINT: &str = "http://localhost:8081/v2/check";

#[derive(Debug, Deserialize)]
struct Fixtures {
    items: Vec<Item>,
}

#[derive(Debug, Clone, Deserialize)]
struct Item {
    id: String,
    text: String,
    #[serde(default)]
    accept: Vec<String>,
    #[serde(default)]
    debatable: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Score {
    Correct,
    Wrong,
    Missed,
    Untouched,
    FalsePositive,
}

enum Checker {
    Llm(LlmConfig),
    LanguageTool { endpoint: String, language: String },
}

struct Args {
    checker: Checker,
    verbose: bool,
}

/// The result of one checker over all items.
struct Run {
    /// The checker's name in the "Harper or ..." line.
    name: &'static str,
    /// The corrected text of each item, in item order.
    outputs: Vec<String>,
    /// An extra note for each item in the report, in item order. Empty for no note.
    notes: Vec<String>,
    /// Lines before the scores: the checker and the requests.
    header: Vec<String>,
    /// Lines after the scores: rejected fixes and the time.
    footer: Vec<String>,
}

fn parse_args() -> Result<Args> {
    let mut config = LlmConfig {
        enabled: true,
        timeout_ms: 300_000,
        complete_sentences_only: false,
        ..LlmConfig::default()
    };
    let mut verbose = false;
    let mut languagetool = false;
    let mut endpoint = None;
    let mut language = None;
    // The LLM options given, to reject them in the LanguageTool mode.
    let mut llm_options = Vec::new();
    let mut args = std::env::args().skip(1);

    while let Some(arg) = args.next() {
        if matches!(
            arg.as_str(),
            "--model"
                | "--batch"
                | "--reasoning-effort"
                | "--complete-only"
                | "--structured-output"
        ) {
            llm_options.push(arg.clone());
        }
        let mut value = || args.next().with_context(|| format!("{arg} needs a value"));
        match arg.as_str() {
            "--model" => config.model = value()?,
            "--endpoint" => endpoint = Some(value()?),
            "--batch" => config.batch_size = value()?.parse()?,
            "--reasoning-effort" => config.reasoning_effort = value()?,
            "--complete-only" => config.complete_sentences_only = true,
            "--verbose" => verbose = true,
            "--structured-output" => config.structured_output = true,
            "--languagetool" => languagetool = true,
            "--language" => language = Some(value()?),
            other => bail!("Unknown argument: {other}"),
        }
    }

    let checker = if languagetool {
        if !llm_options.is_empty() {
            bail!(
                "{} only apply to the LLM, not to --languagetool",
                llm_options.join(", ")
            );
        }
        Checker::LanguageTool {
            endpoint: endpoint.unwrap_or_else(|| LANGUAGETOOL_ENDPOINT.to_owned()),
            language: language.unwrap_or_else(|| "en-US".to_owned()),
        }
    } else {
        if language.is_some() {
            bail!("--language only applies to --languagetool");
        }
        if let Some(endpoint) = endpoint {
            config.endpoint = endpoint;
        }
        Checker::Llm(config)
    };

    Ok(Args { checker, verbose })
}

fn load(name: &str) -> Result<Vec<Item>> {
    let path = format!("{}/eval/fixtures/{name}.json", env!("CARGO_MANIFEST_DIR"));
    let text = std::fs::read_to_string(&path).with_context(|| format!("Unable to read {path}"))?;
    Ok(serde_json::from_str::<Fixtures>(&text)?.items)
}

fn normalize(text: &str) -> String {
    text.replace(['‘', '’'], "'")
        .replace(['“', '”'], "\"")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn score(item: &Item, output: &str) -> Score {
    let changed = normalize(output) != normalize(&item.text);
    match (item.accept.is_empty(), changed) {
        (true, true) => Score::FalsePositive,
        (true, false) => Score::Untouched,
        (false, false) => Score::Missed,
        (false, true)
            if item
                .accept
                .iter()
                .any(|a| normalize(a) == normalize(output)) =>
        {
            Score::Correct
        }
        (false, true) => Score::Wrong,
    }
}

/// The middle value after sorting, or zero for no values.
fn median(times: &[Duration]) -> Duration {
    let mut sorted = times.to_vec();
    sorted.sort();
    sorted.get(sorted.len() / 2).copied().unwrap_or_default()
}

async fn run_llm(
    config: &LlmConfig,
    dialect: Dialect,
    items: &[Item],
    ranges: &[Span<char>],
    document: &Document,
) -> Run {
    let found = sentences(document, config);

    let checker = LlmChecker::default();
    let mut lints = Vec::new();
    let mut rejected: BTreeMap<String, usize> = BTreeMap::new();
    let mut request_times: Vec<Duration> = Vec::new();
    let mut failed_batches = 0;

    let texts: Vec<String> = found.iter().map(|s| s.text.clone()).collect();
    let started = Instant::now();
    let mut offset = 0;

    for batch in batches(config, texts) {
        let batch_sentences = &found[offset..offset + batch.len()];
        offset += batch.len();

        let request_started = Instant::now();
        let result = checker.check_sentences(config, dialect, batch).await;
        request_times.push(request_started.elapsed());

        match result {
            Ok(outcomes) => {
                for (sentence, outcome) in batch_sentences.iter().zip(&outcomes) {
                    if let Outcome::Rejected(reason) = outcome {
                        *rejected.entry(format!("{reason:?}")).or_default() += 1;
                    }
                    lints.extend(outcome_to_lints(sentence, outcome));
                }
            }
            Err(error) => {
                failed_batches += 1;
                eprintln!("Batch failed: {error:#}");
            }
        }
        eprint!("\r{offset}/{} sentences", found.len());
    }
    eprintln!();
    let total_time = started.elapsed();

    let outputs = items
        .iter()
        .zip(ranges)
        .map(|(item, range)| {
            let hunks: Vec<Hunk> = lints
                .iter()
                .filter(|lint| lint.span.start >= range.start && lint.span.end <= range.end)
                .map(|lint| Hunk {
                    start: lint.span.start - range.start,
                    end: lint.span.end - range.start,
                    replacement: match &lint.suggestions[0] {
                        Suggestion::ReplaceWith(chars) => chars.iter().collect(),
                        _ => String::new(),
                    },
                })
                .collect();
            apply_hunks(&item.text, &hunks)
        })
        .collect();

    let first = request_times.first().copied().unwrap_or_default();
    let header = vec![
        format!(
            "model:            {}",
            if config.model.is_empty() {
                "(loaded model)"
            } else {
                &config.model
            }
        ),
        format!("batch size:       {}", config.batch_size),
        format!("schema:           {}", config.structured_output),
        format!(
            "sentences sent:   {} in {} requests ({failed_batches} failed)",
            found.len(),
            request_times.len()
        ),
    ];
    let footer = vec![
        format!("rejected fixes:   {rejected:?}"),
        format!(
            "time:             {:.1} s total, {:.2} s median per batch (with echo retries)",
            total_time.as_secs_f64(),
            median(&request_times).as_secs_f64()
        ),
        format!(
            "                  {:.2} s first request (with a model load if not loaded), {:.2} s per sentence",
            first.as_secs_f64(),
            total_time.as_secs_f64() / found.len().max(1) as f64
        ),
    ];

    Run {
        name: "LLM",
        outputs,
        notes: vec![String::new(); items.len()],
        header,
        footer,
    }
}

#[derive(Debug, Deserialize)]
struct LtResponse {
    matches: Vec<LtMatch>,
}

#[derive(Debug, Deserialize)]
struct LtMatch {
    /// In UTF-16 code units (Java string offsets).
    offset: usize,
    /// In UTF-16 code units.
    length: usize,
    replacements: Vec<LtReplacement>,
    rule: LtRule,
}

#[derive(Debug, Deserialize)]
struct LtReplacement {
    value: String,
}

#[derive(Debug, Deserialize)]
struct LtRule {
    id: String,
}

/// The edits of one LanguageTool answer.
#[derive(Debug, Default, PartialEq, Eq)]
struct LtEdits {
    hunks: Vec<Hunk>,
    /// Matches without a replacement. They change nothing.
    without_replacement: usize,
    /// Matches that overlap an earlier match. They are not applied.
    overlapping: usize,
}

/// Converts a UTF-16 offset in `text` to a char offset.
fn utf16_to_char(text: &str, utf16_offset: usize) -> usize {
    let mut units = 0;
    text.chars()
        .take_while(|c| {
            units += c.len_utf16();
            units <= utf16_offset
        })
        .count()
}

/// Turns the first replacement of each match into a hunk with char offsets.
fn languagetool_edits(text: &str, matches: &[LtMatch]) -> LtEdits {
    let mut sorted: Vec<&LtMatch> = matches.iter().collect();
    sorted.sort_by_key(|m| m.offset);

    let mut edits = LtEdits::default();
    let mut end_of_last = 0;
    for m in sorted {
        let Some(replacement) = m.replacements.first() else {
            edits.without_replacement += 1;
            continue;
        };
        let start = utf16_to_char(text, m.offset);
        if !edits.hunks.is_empty() && start < end_of_last {
            edits.overlapping += 1;
            continue;
        }
        let end = utf16_to_char(text, m.offset + m.length);
        end_of_last = end;
        edits.hunks.push(Hunk {
            start,
            end,
            replacement: replacement.value.clone(),
        });
    }
    edits
}

async fn run_languagetool(endpoint: &str, language: &str, items: &[Item]) -> Run {
    let client = reqwest::Client::new();
    let mut outputs = Vec::new();
    let mut notes = Vec::new();
    let mut request_times: Vec<Duration> = Vec::new();
    let (mut failed, mut matches, mut applied, mut without_replacement, mut overlapping) =
        (0, 0, 0, 0, 0);

    let started = Instant::now();
    for (index, item) in items.iter().enumerate() {
        let request_started = Instant::now();
        let result = async {
            let body = client
                .post(endpoint)
                .form(&[("language", language), ("text", item.text.as_str())])
                .send()
                .await?
                .error_for_status()?
                .text()
                .await?;
            Ok::<_, anyhow::Error>(serde_json::from_str::<LtResponse>(&body)?)
        }
        .await;
        request_times.push(request_started.elapsed());

        match result {
            Ok(response) => {
                let edits = languagetool_edits(&item.text, &response.matches);
                matches += response.matches.len();
                applied += edits.hunks.len();
                without_replacement += edits.without_replacement;
                overlapping += edits.overlapping;
                outputs.push(apply_hunks(&item.text, &edits.hunks));
                let rules: Vec<&str> = response
                    .matches
                    .iter()
                    .map(|m| m.rule.id.as_str())
                    .collect();
                notes.push(if rules.is_empty() {
                    String::new()
                } else {
                    format!("[{}] ", rules.join(", "))
                });
            }
            Err(error) => {
                failed += 1;
                eprintln!("Request for {} failed: {error:#}", item.id);
                outputs.push(item.text.clone());
                notes.push("[request failed] ".to_owned());
            }
        }
        eprint!("\r{}/{} items", index + 1, items.len());
    }
    eprintln!();
    let total_time = started.elapsed();
    let first = request_times.first().copied().unwrap_or_default();

    let header = vec![
        format!("checker:          LanguageTool at {endpoint}, language {language}"),
        format!(
            "items sent:       {} in {} requests ({failed} failed)",
            items.len(),
            request_times.len()
        ),
        format!(
            "matches:          {matches} ({applied} applied, {without_replacement} without a replacement, {overlapping} overlapping)"
        ),
    ];
    let footer = vec![format!(
        "time:             {:.2} s total, {:.1} ms median per request, {:.1} ms first request",
        total_time.as_secs_f64(),
        median(&request_times).as_secs_f64() * 1000.0,
        first.as_secs_f64() * 1000.0
    )];

    Run {
        name: "LanguageTool",
        outputs,
        notes,
        header,
        footer,
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let Args { checker, verbose } = parse_args()?;
    let dialect = Dialect::American;

    let items: Vec<Item> = ["errors", "clean", "markdown"]
        .into_iter()
        .map(load)
        .collect::<Result<Vec<_>>>()?
        .concat();

    // One Markdown paragraph per item, as in Margin's `layout`.
    let mut text = String::new();
    let mut ranges: Vec<Span<char>> = Vec::new();
    for item in &items {
        let start = text.chars().count();
        text.push_str(&item.text);
        ranges.push(Span::new(start, start + item.text.chars().count()));
        text.push_str("\n\n");
    }

    let document = Document::new_markdown_default_curated(&text);

    let mut harper = LintGroup::new_curated(FstDictionary::curated(), dialect);
    let harper_lints = harper.lint(&document);

    let run = match &checker {
        Checker::Llm(config) => run_llm(config, dialect, &items, &ranges, &document).await,
        Checker::LanguageTool { endpoint, language } => {
            run_languagetool(endpoint, language, &items).await
        }
    };

    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    let (mut errors, mut clean, mut harper_flagged, mut combined) = (0, 0, 0, 0);
    let mut report = Vec::new();

    for (((item, range), output), note) in
        items.iter().zip(&ranges).zip(&run.outputs).zip(&run.notes)
    {
        let result = score(item, output);
        let flagged_by_harper = harper_lints
            .iter()
            .any(|lint| lint.span.start >= range.start && lint.span.end <= range.end);

        if !matches!(result, Score::Correct | Score::Untouched) || verbose {
            report.push(format!(
                "{:<14} {:<5} {}{}{}\n               -> {}",
                format!("{result:?}"),
                item.id,
                if item.debatable { "(debatable) " } else { "" },
                note,
                item.text,
                output
            ));
        }

        if item.debatable {
            continue;
        }
        *counts.entry(score_name(result)).or_default() += 1;
        if item.accept.is_empty() {
            clean += 1;
        } else {
            errors += 1;
            harper_flagged += usize::from(flagged_by_harper);
            combined += usize::from(flagged_by_harper || result == Score::Correct);
        }
    }

    let count = |name: &str| counts.get(name).copied().unwrap_or(0);
    let (correct, wrong, false_positives) =
        (count("correct"), count("wrong"), count("false-positive"));
    let changes = correct + wrong + false_positives;
    let precision = if changes > 0 {
        correct as f64 / changes as f64
    } else {
        1.0
    };
    let recall = correct as f64 / errors.max(1) as f64;
    let f05 = if precision + recall > 0.0 {
        1.25 * precision * recall / (0.25 * precision + recall)
    } else {
        0.0
    };

    println!("{}", report.join("\n"));
    println!();
    for line in &run.header {
        println!("{line}");
    }
    println!(
        "items:            {errors} with an error, {clean} correct (debatable items excluded)"
    );
    println!("correct fixes:    {correct}");
    println!("wrong fixes:      {wrong}");
    println!("missed:           {}", count("missed"));
    println!("false positives:  {false_positives} of {clean} correct items");
    println!("precision:        {:.1}%", precision * 100.0);
    println!("recall:           {:.1}%", recall * 100.0);
    println!("F0.5:             {:.3}", f05);
    println!(
        "Harper flags:     {harper_flagged} of {errors} errors; Harper or {}: {:.1}%",
        run.name,
        combined as f64 / errors.max(1) as f64 * 100.0
    );
    for line in &run.footer {
        println!("{line}");
    }

    Ok(())
}

fn score_name(score: Score) -> &'static str {
    match score {
        Score::Correct => "correct",
        Score::Wrong => "wrong",
        Score::Missed => "missed",
        Score::Untouched => "untouched",
        Score::FalsePositive => "false-positive",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lt_match(offset: usize, length: usize, replacements: &[&str]) -> LtMatch {
        LtMatch {
            offset,
            length,
            replacements: replacements
                .iter()
                .map(|value| LtReplacement {
                    value: (*value).to_owned(),
                })
                .collect(),
            rule: LtRule {
                id: "TEST".to_owned(),
            },
        }
    }

    #[test]
    fn utf16_offsets_after_an_emoji() {
        let text = "😀 teh cat";
        // The emoji is two UTF-16 units and one char.
        assert_eq!(utf16_to_char(text, 0), 0);
        assert_eq!(utf16_to_char(text, 2), 1);
        assert_eq!(utf16_to_char(text, 3), 2);
        assert_eq!(utf16_to_char(text, 6), 5);
        assert_eq!(utf16_to_char(text, 10), 9);
    }

    #[test]
    fn applies_the_first_replacement_at_char_offsets() {
        let text = "😀 teh cat sat";
        let edits = languagetool_edits(text, &[lt_match(3, 3, &["the", "tea"])]);
        assert_eq!(edits.without_replacement, 0);
        assert_eq!(apply_hunks(text, &edits.hunks), "😀 the cat sat");
    }

    #[test]
    fn match_without_replacement_changes_nothing() {
        let text = "We was late.";
        let edits = languagetool_edits(text, &[lt_match(3, 3, &[])]);
        assert!(edits.hunks.is_empty());
        assert_eq!(edits.without_replacement, 1);
    }

    #[test]
    fn overlapping_match_is_skipped() {
        let text = "He go to there house.";
        let edits = languagetool_edits(
            text,
            &[
                lt_match(9, 11, &["their house"]),
                lt_match(3, 2, &["goes"]),
                lt_match(15, 5, &["home"]),
            ],
        );
        assert_eq!(edits.overlapping, 1);
        assert_eq!(apply_hunks(text, &edits.hunks), "He goes to their house.");
    }

    #[test]
    fn response_parses() {
        let body = r#"{"matches":[{"offset":3,"length":3,"replacements":[{"value":"were"}],"rule":{"id":"X","description":"d"},"message":"m"}],"language":{"code":"en-US"}}"#;
        let response: LtResponse = serde_json::from_str(body).unwrap();
        assert_eq!(response.matches.len(), 1);
        assert_eq!(response.matches[0].replacements[0].value, "were");
    }
}
