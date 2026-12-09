//! Makes diagnostic messages safe for the highlighter log, which must not hold text from other
//! apps.

use std::panic::PanicHookInfo;

/// The longest message part that the log keeps, in characters.
const MAX_CHARS: usize = 160;

/// Returns the start of `message` before the first quote, backtick or `": "`.
///
/// Errors and panic messages put the text that they report after these marks: an LLM answer, the
/// text of a selection, or the string in which a slice failed. The result is at most
/// [`MAX_CHARS`] characters long.
pub fn without_quoted_text(message: &str) -> &str {
    let end = [
        message.find(['"', '\'', '`']),
        message.find(": "),
        message
            .char_indices()
            .nth(MAX_CHARS)
            .map(|(index, _)| index),
    ]
    .into_iter()
    .flatten()
    .min()
    .unwrap_or(message.len());

    message[..end].trim_end()
}

/// The log line for a panic: the thread, where it happened, and the start of its message without
/// the text that the message can contain.
pub fn panic_line(
    thread: Option<&str>,
    location: Option<(&str, u32)>,
    message: Option<&str>,
) -> String {
    let thread = thread.unwrap_or("an unnamed thread");
    let location = location.map_or_else(
        || "an unknown place".to_owned(),
        |(file, line)| format!("{file}:{line}"),
    );
    match message
        .map(without_quoted_text)
        .filter(|message| !message.is_empty())
    {
        Some(message) => format!("highlighter panicked in {thread} at {location}: {message}"),
        None => format!("highlighter panicked in {thread} at {location}"),
    }
}

/// Replaces the default panic message, which can contain text from other apps, with
/// [`panic_line`].
pub fn install_panic_hook() {
    std::panic::set_hook(Box::new(|info: &PanicHookInfo| {
        let location = info
            .location()
            .map(|location| (location.file(), location.line()));
        let thread = std::thread::current();
        eprintln!(
            "{}",
            panic_line(thread.name(), location, info.payload_as_str())
        );
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_message_stays() {
        assert_eq!(
            without_quoted_text("highlighter window creation failed"),
            "highlighter window creation failed"
        );
    }

    #[test]
    fn llm_answer_after_a_colon_is_left_out() {
        assert_eq!(
            without_quoted_text("The LLM answer has an unexpected form: I went to the shop"),
            "The LLM answer has an unexpected form"
        );
    }

    #[test]
    fn url_colon_is_not_a_cut() {
        assert_eq!(
            without_quoted_text(
                "Unable to send the LLM request to http://127.0.0.1:1234/v1: connection refused"
            ),
            "Unable to send the LLM request to http://127.0.0.1:1234/v1"
        );
    }

    #[test]
    fn quoted_selection_is_left_out() {
        assert_eq!(
            without_quoted_text("selection holds \"my secret\", expected \"my secrt\""),
            "selection holds"
        );
    }

    #[test]
    fn slice_panic_text_is_left_out() {
        assert_eq!(
            without_quoted_text(
                "byte index 5 is not a char boundary; it is inside 'é' (bytes 4..6) of `café au lait`"
            ),
            "byte index 5 is not a char boundary; it is inside"
        );
    }

    #[test]
    fn long_message_is_shortened_on_a_char_boundary() {
        let message = "é".repeat(MAX_CHARS + 20);

        assert_eq!(without_quoted_text(&message).chars().count(), MAX_CHARS);
    }

    #[test]
    fn panic_line_names_the_place_and_not_the_text() {
        assert_eq!(
            panic_line(
                Some("main"),
                Some(("src/highlighter/window.rs", 157)),
                Some("called `Option::unwrap()` on a `None` value")
            ),
            "highlighter panicked in main at src/highlighter/window.rs:157: called"
        );
        assert_eq!(
            panic_line(None, None, None),
            "highlighter panicked in an unnamed thread at an unknown place"
        );
    }
}
