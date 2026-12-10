//! Decides how much of the focused app the broker reads in one poll.
//!
//! Every Accessibility call must be answered by the app, and a web browser answers from its page
//! renderer. A walk over a whole web page on every poll makes heavy pages load slower. A web page
//! has text to check only when an editable text element has the focus, so the broker reads a
//! browser only then, and checks a browser without such a focus less often.

use accessibility_sys::pid_t;
use std::time::{Duration, Instant};

use super::ax_walk::WalkScope;

/// How often the broker reads a web browser whose focused element is not editable text. A
/// switch to another app is seen on the next poll; a focus change inside the browser is seen
/// after this interval at the latest.
pub const IDLE_BROWSER_POLL_INTERVAL: Duration = Duration::from_millis(500);

/// What the broker reads from the focused app in one poll.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusRead {
    /// Read no text: the app is a web browser, and its focused element is not editable text.
    Skip,
    /// Walk from the traversal root with the limits of the scope, and stop at the first text
    /// element that can be read. When the root is a text element, that is the root itself.
    Walk(WalkScope),
}

/// Decides what to read from the traversal root of the focused app.
///
/// `root_is_application` is true when the app did not report a focused element and the root is
/// the application element. `root_is_text` reads the role of the root; it is called only for web
/// browsers, because other apps walk from the root in both cases.
pub fn focus_read(
    browser: bool,
    root_is_application: bool,
    root_is_text: impl FnOnce() -> bool,
) -> FocusRead {
    if browser && (root_is_application || !root_is_text()) {
        FocusRead::Skip
    } else if root_is_application {
        FocusRead::Walk(WalkScope::Application)
    } else {
        FocusRead::Walk(WalkScope::Element)
    }
}

/// The bundle id prefixes of web browsers. A prefix also matches the beta, developer and
/// nightly builds, and the web app shims of Chrome.
const WEB_BROWSER_BUNDLE_ID_PREFIXES: &[&str] = &[
    "com.google.Chrome",
    "org.chromium.Chromium",
    "com.brave.Browser",
    "com.microsoft.edgemac",
    "company.thebrowser.Browser",
    "company.thebrowser.dia",
    "com.vivaldi.Vivaldi",
    "com.operasoftware.Opera",
    "com.apple.Safari",
    "org.mozilla.firefox",
    "org.mozilla.nightly",
];

/// Returns whether the app with `bundle_id` is a web browser. Apps that only embed a browser
/// engine (Slack, Linear, Conductor) are not web browsers: their windows are mostly the editor.
pub fn is_web_browser(bundle_id: &str) -> bool {
    WEB_BROWSER_BUNDLE_ID_PREFIXES
        .iter()
        .any(|prefix| bundle_id.starts_with(prefix))
}

/// The last read of a web browser whose focused element was not editable text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IdleFocus {
    /// The pid of the focused window at that read.
    pub pid: pid_t,
    /// The time of that read.
    pub read_at: Instant,
}

/// Returns whether a poll can skip the Accessibility read and return the result of the `idle`
/// read again: the same app has the focus, and the last read is less than
/// [`IDLE_BROWSER_POLL_INTERVAL`] old.
pub fn skip_read(idle: Option<IdleFocus>, focused_pid: pid_t, now: Instant) -> bool {
    idle.is_some_and(|idle| {
        idle.pid == focused_pid && now.duration_since(idle.read_at) < IDLE_BROWSER_POLL_INTERVAL
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHROME_PID: pid_t = 10;
    const SLACK_PID: pid_t = 20;

    fn not_called() -> bool {
        panic!("the role must not be read")
    }

    #[test]
    fn browser_with_text_focus_reads_only_the_focused_element() {
        assert_eq!(
            focus_read(true, false, || true),
            FocusRead::Walk(WalkScope::Element)
        );
    }

    #[test]
    fn browser_with_other_focus_reads_nothing() {
        assert_eq!(focus_read(true, false, || false), FocusRead::Skip);
    }

    #[test]
    fn browser_without_focused_element_does_not_walk_the_app() {
        assert_eq!(focus_read(true, true, not_called), FocusRead::Skip);
    }

    #[test]
    fn other_apps_walk_from_the_focused_element_without_a_role_read() {
        assert_eq!(
            focus_read(false, false, not_called),
            FocusRead::Walk(WalkScope::Element)
        );
    }

    #[test]
    fn other_apps_without_focused_element_walk_the_app() {
        assert_eq!(
            focus_read(false, true, not_called),
            FocusRead::Walk(WalkScope::Application)
        );
    }

    #[test]
    fn web_browsers_are_known_by_bundle_id() {
        for browser in [
            "com.google.Chrome",
            "com.google.Chrome.canary",
            "com.google.Chrome.app.abcdef",
            "org.chromium.Chromium",
            "com.brave.Browser",
            "com.microsoft.edgemac",
            "company.thebrowser.Browser",
            "com.apple.Safari",
            "com.apple.SafariTechnologyPreview",
            "org.mozilla.firefox",
            "org.mozilla.firefoxdeveloperedition",
        ] {
            assert!(is_web_browser(browser), "{browser}");
        }
    }

    #[test]
    fn editor_apps_are_not_web_browsers() {
        for app in [
            "com.tinyspeck.slackmacgap",
            "com.linear",
            "com.conductor.app",
            "com.apple.TextEdit",
            "com.apple.mail",
            "org.mozilla.thunderbird",
            "com.anthropic.claudefordesktop",
            "",
        ] {
            assert!(!is_web_browser(app), "{app}");
        }
    }

    #[test]
    fn idle_browser_is_read_again_after_the_interval() {
        let start = Instant::now();
        let idle = Some(IdleFocus {
            pid: CHROME_PID,
            read_at: start,
        });

        assert!(skip_read(idle, CHROME_PID, start));
        assert!(skip_read(
            idle,
            CHROME_PID,
            start + IDLE_BROWSER_POLL_INTERVAL - Duration::from_millis(1)
        ));
        assert!(!skip_read(
            idle,
            CHROME_PID,
            start + IDLE_BROWSER_POLL_INTERVAL
        ));
    }

    #[test]
    fn app_switch_is_read_at_once() {
        let start = Instant::now();
        let idle = Some(IdleFocus {
            pid: CHROME_PID,
            read_at: start,
        });

        assert!(!skip_read(idle, SLACK_PID, start));
    }

    #[test]
    fn no_idle_read_is_never_skipped() {
        assert!(!skip_read(None, CHROME_PID, Instant::now()));
    }
}
