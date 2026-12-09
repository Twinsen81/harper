//! Decides when the service starts a highlighter again after it exited by itself.

use std::time::{Duration, Instant};

/// The waits before the first, second and third restart in [`EXIT_WINDOW`].
pub const RESTART_DELAYS: [Duration; 3] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(5),
];

/// Exits older than this do not count against the restart limit.
pub const EXIT_WINDOW: Duration = Duration::from_secs(60);

/// The wait before the next start, or `None` when the highlighter exited too often.
/// `exits_in_window` counts this exit and the earlier exits in [`EXIT_WINDOW`].
pub fn restart_delay(exits_in_window: usize) -> Option<Duration> {
    exits_in_window
        .checked_sub(1)
        .and_then(|index| RESTART_DELAYS.get(index).copied())
}

/// What the service does after an exit that nobody asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitDecision {
    /// Start the highlighter again after `delay`. `attempt` counts the restarts in the window.
    Restart { delay: Duration, attempt: usize },
    /// Do not start it again: it exited `exits` times in [`EXIT_WINDOW`].
    GiveUp { exits: usize },
}

/// The recent exits of the highlighter and the time of the next automatic start.
///
/// A start or stop that the user asks for calls [`Restarts::reset`], so a stop from
/// "Toggle Service" or Quit is never followed by an automatic start.
#[derive(Debug, Default)]
pub struct Restarts {
    /// The times of the exits in [`EXIT_WINDOW`], oldest first.
    exits: Vec<Instant>,
    /// When the next automatic start is due.
    due_at: Option<Instant>,
}

impl Restarts {
    /// Records an exit that nobody asked for (also a start that failed) and decides what to do.
    pub fn exited(&mut self, now: Instant) -> ExitDecision {
        self.exits
            .retain(|exit| now.saturating_duration_since(*exit) < EXIT_WINDOW);
        self.exits.push(now);
        let exits = self.exits.len();

        match restart_delay(exits) {
            Some(delay) => {
                self.due_at = Some(now + delay);
                ExitDecision::Restart {
                    delay,
                    attempt: exits,
                }
            }
            None => {
                self.due_at = None;
                ExitDecision::GiveUp { exits }
            }
        }
    }

    /// Whether an automatic start is due at `now`. A due start is returned only once.
    pub fn take_due(&mut self, now: Instant) -> bool {
        if self.due_at.is_some_and(|due_at| due_at <= now) {
            self.due_at = None;
            true
        } else {
            false
        }
    }

    /// Forgets the exits and any automatic start, after a start or stop that the user asked for.
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECOND: Duration = Duration::from_secs(1);

    #[test]
    fn waits_grow_and_then_the_service_gives_up() {
        assert_eq!(restart_delay(0), None);
        assert_eq!(restart_delay(1), Some(SECOND));
        assert_eq!(restart_delay(2), Some(2 * SECOND));
        assert_eq!(restart_delay(3), Some(5 * SECOND));
        assert_eq!(restart_delay(4), None);
    }

    #[test]
    fn first_exit_restarts_after_one_second() {
        let start = Instant::now();
        let mut restarts = Restarts::default();

        assert_eq!(
            restarts.exited(start),
            ExitDecision::Restart {
                delay: SECOND,
                attempt: 1
            }
        );
        assert!(!restarts.take_due(start));
        assert!(!restarts.take_due(start + SECOND / 2));
        assert!(restarts.take_due(start + SECOND));
        // A due start is taken once.
        assert!(!restarts.take_due(start + 2 * SECOND));
    }

    #[test]
    fn fourth_exit_in_a_minute_gives_up() {
        let start = Instant::now();
        let mut restarts = Restarts::default();

        restarts.exited(start);
        restarts.exited(start + 2 * SECOND);
        assert_eq!(
            restarts.exited(start + 5 * SECOND),
            ExitDecision::Restart {
                delay: 5 * SECOND,
                attempt: 3
            }
        );
        assert_eq!(
            restarts.exited(start + 11 * SECOND),
            ExitDecision::GiveUp { exits: 4 }
        );
        assert!(!restarts.take_due(start + 60 * SECOND));
    }

    #[test]
    fn old_exits_do_not_count() {
        let start = Instant::now();
        let mut restarts = Restarts::default();

        restarts.exited(start);
        restarts.exited(start + SECOND);
        restarts.exited(start + 2 * SECOND);

        assert_eq!(
            restarts.exited(start + 2 * SECOND + EXIT_WINDOW),
            ExitDecision::Restart {
                delay: SECOND,
                attempt: 1
            }
        );
    }

    #[test]
    fn user_stop_cancels_the_restart() {
        let start = Instant::now();
        let mut restarts = Restarts::default();

        restarts.exited(start);
        restarts.reset();

        assert!(!restarts.take_due(start + 10 * SECOND));
    }

    #[test]
    fn user_start_after_giving_up_allows_new_restarts() {
        let start = Instant::now();
        let mut restarts = Restarts::default();
        for second in 0..4 {
            restarts.exited(start + second * SECOND);
        }

        restarts.reset();

        assert_eq!(
            restarts.exited(start + 5 * SECOND),
            ExitDecision::Restart {
                delay: SECOND,
                attempt: 1
            }
        );
    }
}
