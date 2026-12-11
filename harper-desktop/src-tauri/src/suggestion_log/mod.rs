//! PROTOTYPE: a local log of the suggestions of the highlighter and of the user's actions, to
//! find wrong suggestions of the AI check and of Harper's rules. The setting
//! `LlmSettings::suggestion_log` turns it on; it is off by default.
//!
//! - [`tracker`] turns polls and popup actions into events. It is pure.
//! - [`writer`] writes the events as JSON Lines, one file per local day, on a background
//!   thread. [`cleanup`] chooses the files that are older than 30 days.
//!
//! The log has the user's text in plain text. It stays on this computer.

mod cleanup;
mod event;
mod flow;
#[cfg(target_os = "macos")]
mod resources;
mod sentence;
mod tracker;
mod writer;

pub use event::llm_check_events;
pub use flow::{FieldTrace, text_id};
pub use sentence::sentence_around;
pub use tracker::{FixAllResult, Observation, Tracker, UserAction};
pub use writer::SuggestionLog;
