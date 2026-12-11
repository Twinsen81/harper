//! The cost of the Accessibility reads per app, for the log.
//!
//! The highlighter reads the focused app on every poll, and each Accessibility call must be
//! answered by that app (for Chrome, by its renderer). This log shows how much Harper asks per
//! app: one line per app per [`COST_LOG_INTERVAL`] at most.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use super::ax_walk::{WalkTotals, millis};

/// The shortest time between two log lines for one app. The polls run every 16 ms, so a line per
/// poll would fill the log.
const COST_LOG_INTERVAL: Duration = Duration::from_secs(60);

/// One poll of an app.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PollCost {
    /// The time of the poll.
    pub time: Duration,
    /// The poll skipped the Accessibility read (a web browser without an editable focused
    /// element, see [`super::focus_read::skip_read`]).
    pub skipped: bool,
}

/// The polls of one app since its last log line.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct AppCost {
    polls: usize,
    skipped: usize,
    time: Duration,
    max_time: Duration,
    walks: WalkTotals,
}

impl AppCost {
    fn add(&mut self, poll: PollCost, walks: WalkTotals) {
        self.polls += 1;
        self.skipped += usize::from(poll.skipped);
        self.time += poll.time;
        self.max_time = self.max_time.max(poll.time);
        self.walks.merge(walks);
    }

    /// The log line for these polls of `app` in `window`.
    fn line(&self, app: &str, window: Duration) -> String {
        let walks = &self.walks;
        let last_limit = walks
            .last_limit
            .as_deref()
            .map(|message| format!("; last: {message}"))
            .unwrap_or_default();

        format!(
            "Accessibility cost for {app} in the last {:.0} s: {} polls ({} without a read), poll time mean {:.2} ms, max {:.2} ms; {} walks, elements visited mean {:.1}, max {}, walk time with visits mean {:.2} ms, max {:.2} ms; {} walks hit a limit{last_limit}",
            window.as_secs_f64(),
            self.polls,
            self.skipped,
            mean_millis(self.time, self.polls),
            millis(self.max_time),
            walks.walks,
            mean(walks.elements, walks.walks),
            walks.max_elements,
            mean_millis(walks.time, walks.walks),
            millis(walks.max_time),
            walks.limited,
        )
    }
}

/// The polls of each app since its last log line. Only the broker owns it.
#[derive(Debug, Default)]
pub struct AxCostLog {
    /// The start of the current log interval and the polls in it, per bundle id.
    apps: HashMap<String, (Instant, AppCost)>,
}

impl AxCostLog {
    /// Whether a read diagnostic can be logged on this poll, without logging on every frame.
    pub fn diagnostic_due(&self, app: &str, now: Instant) -> bool {
        self.apps
            .get(app)
            .is_none_or(|(started, _)| line_due(*started, now))
    }

    /// Adds a poll of `app` with the walks in it, and returns the log line when the interval of
    /// the app is over. The line sums up the polls since the previous line of that app.
    pub fn record(
        &mut self,
        app: &str,
        poll: PollCost,
        walks: WalkTotals,
        now: Instant,
    ) -> Option<String> {
        let (started, cost) = self
            .apps
            .entry(app.to_owned())
            .or_insert_with(|| (now, AppCost::default()));
        cost.add(poll, walks);

        if !line_due(*started, now) {
            return None;
        }

        let line = cost.line(app, now.duration_since(*started));
        *started = now;
        *cost = AppCost::default();
        Some(line)
    }
}

/// Returns whether the log interval that started at `started` is over.
fn line_due(started: Instant, now: Instant) -> bool {
    now.duration_since(started) >= COST_LOG_INTERVAL
}

/// The mean of `count` values with the sum `total`, or 0 for no values.
fn mean(total: usize, count: usize) -> f64 {
    mean_f64(total as f64, count)
}

/// The mean of `count` durations with the sum `total`, in milliseconds.
fn mean_millis(total: Duration, count: usize) -> f64 {
    mean_f64(millis(total), count)
}

fn mean_f64(total: f64, count: usize) -> f64 {
    if count == 0 {
        0.0
    } else {
        total / count as f64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHROME: &str = "com.google.Chrome";
    const SLACK: &str = "com.tinyspeck.slackmacgap";

    fn poll(millis: u64) -> PollCost {
        PollCost {
            time: Duration::from_millis(millis),
            skipped: false,
        }
    }

    fn walks(elements: usize, millis: u64) -> WalkTotals {
        WalkTotals {
            walks: 1,
            elements,
            max_elements: elements,
            time: Duration::from_millis(millis),
            max_time: Duration::from_millis(millis),
            limited: 0,
            last_limit: None,
        }
    }

    #[test]
    fn line_is_due_once_per_interval() {
        let start = Instant::now();

        assert!(!line_due(start, start));
        assert!(!line_due(
            start,
            start + COST_LOG_INTERVAL - Duration::from_millis(1)
        ));
        assert!(line_due(start, start + COST_LOG_INTERVAL));
    }

    #[test]
    fn one_line_per_app_per_interval() {
        let start = Instant::now();
        let mut log = AxCostLog::default();

        assert_eq!(log.record(CHROME, poll(2), walks(3_000, 20), start), None);
        assert_eq!(
            log.record(
                CHROME,
                poll(4),
                walks(1_000, 10),
                start + Duration::from_secs(30)
            ),
            None
        );

        let line = log
            .record(
                CHROME,
                PollCost {
                    time: Duration::from_millis(3),
                    skipped: true,
                },
                WalkTotals::default(),
                start + COST_LOG_INTERVAL,
            )
            .expect("a line after the interval");

        assert_eq!(
            line,
            "Accessibility cost for com.google.Chrome in the last 60 s: 3 polls (1 without a read), poll time mean 3.00 ms, max 4.00 ms; 2 walks, elements visited mean 2000.0, max 3000, walk time with visits mean 15.00 ms, max 20.00 ms; 0 walks hit a limit"
        );
        assert_eq!(
            log.record(
                CHROME,
                poll(1),
                WalkTotals::default(),
                start + COST_LOG_INTERVAL + Duration::from_secs(1)
            ),
            None
        );
    }

    #[test]
    fn apps_have_separate_intervals() {
        let start = Instant::now();
        let mut log = AxCostLog::default();

        log.record(CHROME, poll(1), WalkTotals::default(), start);
        log.record(
            SLACK,
            poll(1),
            WalkTotals::default(),
            start + Duration::from_secs(30),
        );

        let chrome = log.record(
            CHROME,
            poll(1),
            WalkTotals::default(),
            start + COST_LOG_INTERVAL,
        );
        let slack = log.record(
            SLACK,
            poll(1),
            WalkTotals::default(),
            start + COST_LOG_INTERVAL,
        );

        assert!(chrome.is_some_and(|line| line.contains(CHROME)));
        assert_eq!(slack, None);
    }

    #[test]
    fn line_names_the_last_limited_walk() {
        let start = Instant::now();
        let mut log = AxCostLog::default();
        let limited = WalkTotals {
            limited: 1,
            last_limit: Some("Accessibility walk (focused element) stopped at its limits".into()),
            ..walks(1_000, 50)
        };

        log.record(CHROME, poll(60), limited, start);
        let line = log
            .record(
                CHROME,
                poll(1),
                WalkTotals::default(),
                start + COST_LOG_INTERVAL,
            )
            .expect("a line");

        assert!(line.ends_with(
            "1 walks hit a limit; last: Accessibility walk (focused element) stopped at its limits"
        ));
        assert!(!line.contains('\n'));
    }

    #[test]
    fn means_of_no_polls_are_zero() {
        assert_eq!(mean(0, 0), 0.0);
        assert_eq!(mean_millis(Duration::ZERO, 0), 0.0);
        assert_eq!(mean_millis(Duration::from_millis(30), 3), 10.0);
    }
}
