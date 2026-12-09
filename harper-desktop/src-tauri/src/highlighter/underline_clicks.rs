//! Finds clicks on underlines without taking them from the app under the overlay.
//!
//! The overlay is click-through over the underlines, so every press goes to the app: it places
//! the text cursor, and a double-click or a drag selects text. The highlighter reads the state of
//! the left mouse button at each poll and opens the popup of an underline after a single click on
//! it, without a drag.

use std::time::{Duration, Instant};

use super::render_state::HitTarget;

/// The largest cursor movement, in points, from the press position that still counts as a click.
/// A longer movement while the button is down is a drag, for example to select text.
const DRAG_DISTANCE: f32 = 4.0;

/// The largest distance, in points, between two presses of a double-click or a triple-click.
const MULTI_CLICK_DISTANCE: f32 = 8.0;

/// The most presses that one poll handles. A counter that jumps further after a reset is not a
/// real burst of clicks.
const MAX_PRESSES_PER_POLL: u32 = 3;

/// The state of the left mouse button in one poll.
#[derive(Debug, Clone, Copy)]
pub struct LeftButtonSample {
    /// The number of presses since the system started. Only a change has a meaning.
    pub down_count: u32,
    pub is_down: bool,
    pub cursor: egui::Pos2,
    pub time: Instant,
}

/// What was under the cursor when the left button went down.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PressTarget {
    /// The popup. egui handles the click, because the overlay takes the mouse over the popup.
    Popup,
    /// An underline. `popup_was_open` is true when the popup of this underline was open, so the
    /// press closes it.
    Underline { popup_was_open: bool },
    /// Anything else.
    Other,
}

/// Gets the press target from the hit target at the press position, the lint whose popup is
/// open, and whether the overlay window received the press itself.
pub fn press_target(
    hit: HitTarget,
    popup_lint: Option<usize>,
    overlay_pressed: bool,
) -> PressTarget {
    match hit {
        _ if overlay_pressed => PressTarget::Popup,
        HitTarget::Popup => PressTarget::Popup,
        HitTarget::Lint(index) => PressTarget::Underline {
            popup_was_open: popup_lint == Some(index),
        },
        HitTarget::None => PressTarget::Other,
    }
}

/// One finished press of the left button.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Click {
    pub target: PressTarget,
    /// 1 for a single click, 2 for the second press of a double-click, and so on.
    pub click_count: u32,
    /// Whether the cursor moved further than `DRAG_DISTANCE` from the press position.
    pub dragged: bool,
}

/// Gets the lint whose popup a finished press opens, if any.
///
/// Only a single click without a drag, from an underline to an underline, opens a popup. A
/// double-click, a triple-click and a drag select text in the app, so they open nothing. A click on
/// an underline whose popup was open only closes that popup, and a click on the popup is left to
/// egui.
pub fn popup_to_open(click: Click, release_target: HitTarget) -> Option<usize> {
    let single_click = click.click_count == 1 && !click.dragged;
    match (click.target, release_target) {
        (
            PressTarget::Underline {
                popup_was_open: false,
            },
            HitTarget::Lint(index),
        ) if single_click => Some(index),
        _ => None,
    }
}

/// A press of the left button that is not released yet.
#[derive(Debug, Clone, Copy)]
struct HeldPress {
    start: egui::Pos2,
    click_count: u32,
    dragged: bool,
    target: PressTarget,
}

/// The last press, to count the presses of a double-click.
#[derive(Debug, Clone, Copy)]
struct LastPress {
    at: egui::Pos2,
    time: Instant,
    click_count: u32,
}

/// Follows the presses of the left button from poll to poll.
#[derive(Default)]
pub struct UnderlineClicks {
    last_down_count: Option<u32>,
    held: Option<HeldPress>,
    last_press: Option<LastPress>,
}

impl UnderlineClicks {
    pub fn new() -> Self {
        Self::default()
    }

    /// Stores the button state of one poll and gets the lint whose popup must open, if any.
    ///
    /// `sample` is `None` while the overlays are paused or the platform cannot read the button:
    /// the state is then cleared, so a press from before the pause opens nothing. The first
    /// sample after that is only a baseline. `target_at` gets the press target at a position, and
    /// `hit_at` the hit target at the release position.
    ///
    /// The release position is the cursor at the poll that finds the button up, because the button
    /// state has no position. A press and a release between two polls are a click at the cursor
    /// position of the poll.
    pub fn update(
        &mut self,
        sample: Option<LeftButtonSample>,
        double_click_interval: Duration,
        target_at: impl Fn(egui::Pos2) -> PressTarget,
        hit_at: impl Fn(egui::Pos2) -> HitTarget,
    ) -> Option<usize> {
        let Some(sample) = sample else {
            *self = Self::new();
            return None;
        };
        // The first sample is only the baseline.
        let last_down_count = self.last_down_count.replace(sample.down_count)?;
        let presses = sample
            .down_count
            .wrapping_sub(last_down_count)
            .min(MAX_PRESSES_PER_POLL);

        let mut open = None;
        if let Some(held) = self.held.take() {
            let held = HeldPress {
                dragged: held.dragged || is_drag(held.start, sample.cursor),
                ..held
            };
            if presses > 0 || !sample.is_down {
                open = release(held, hit_at(sample.cursor));
            } else {
                self.held = Some(held);
            }
        }

        for press in 1..=presses {
            let click_count =
                self.next_click_count(sample.cursor, sample.time, double_click_interval);
            self.last_press = Some(LastPress {
                at: sample.cursor,
                time: sample.time,
                click_count,
            });
            let held = HeldPress {
                start: sample.cursor,
                click_count,
                dragged: false,
                target: target_at(sample.cursor),
            };
            if press == presses && sample.is_down {
                self.held = Some(held);
            } else {
                open = release(held, hit_at(sample.cursor));
            }
        }

        open
    }

    /// Counts a press at `at` as the next press of a double-click when it is close to the last
    /// press in time and place.
    fn next_click_count(
        &self,
        at: egui::Pos2,
        time: Instant,
        double_click_interval: Duration,
    ) -> u32 {
        self.last_press
            .filter(|last| {
                time.saturating_duration_since(last.time) <= double_click_interval
                    && last.at.distance(at) <= MULTI_CLICK_DISTANCE
            })
            .map_or(1, |last| last.click_count.saturating_add(1))
    }
}

fn is_drag(start: egui::Pos2, now: egui::Pos2) -> bool {
    start.distance(now) > DRAG_DISTANCE
}

fn release(held: HeldPress, release_target: HitTarget) -> Option<usize> {
    popup_to_open(
        Click {
            target: held.target,
            click_count: held.click_count,
            dragged: held.dragged,
        },
        release_target,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const ON_UNDERLINE: egui::Pos2 = egui::pos2(100.0, 100.0);
    const ON_OTHER_UNDERLINE: egui::Pos2 = egui::pos2(300.0, 100.0);
    const ON_POPUP: egui::Pos2 = egui::pos2(100.0, 200.0);
    const EMPTY: egui::Pos2 = egui::pos2(600.0, 600.0);
    const INTERVAL: Duration = Duration::from_millis(500);
    const POLL: Duration = Duration::from_millis(16);

    fn hit_at(pos: egui::Pos2) -> HitTarget {
        if pos.distance(ON_UNDERLINE) < 20.0 {
            HitTarget::Lint(0)
        } else if pos.distance(ON_OTHER_UNDERLINE) < 20.0 {
            HitTarget::Lint(1)
        } else if pos.distance(ON_POPUP) < 20.0 {
            HitTarget::Popup
        } else {
            HitTarget::None
        }
    }

    /// The overlay as the window manager sees it, with the popup of `popup_lint` open.
    struct Overlay {
        clicks: UnderlineClicks,
        popup_lint: Option<usize>,
        down_count: u32,
        time: Instant,
    }

    impl Overlay {
        fn new(popup_lint: Option<usize>) -> Self {
            let mut overlay = Self {
                clicks: UnderlineClicks::new(),
                popup_lint,
                down_count: 0,
                time: Instant::now(),
            };
            assert_eq!(overlay.poll(false, EMPTY), None, "baseline");
            overlay
        }

        fn poll(&mut self, is_down: bool, cursor: egui::Pos2) -> Option<usize> {
            self.time += POLL;
            let popup_lint = self.popup_lint;
            self.clicks.update(
                Some(LeftButtonSample {
                    down_count: self.down_count,
                    is_down,
                    cursor,
                    time: self.time,
                }),
                INTERVAL,
                |pos| press_target(hit_at(pos), popup_lint, false),
                hit_at,
            )
        }

        fn press(&mut self, cursor: egui::Pos2) -> Option<usize> {
            self.down_count = self.down_count.wrapping_add(1);
            self.poll(true, cursor)
        }

        fn release(&mut self, cursor: egui::Pos2) -> Option<usize> {
            self.poll(false, cursor)
        }

        fn wait(&mut self, duration: Duration) {
            self.time += duration;
        }
    }

    #[test]
    fn single_click_on_underline_opens_its_popup() {
        assert_eq!(
            popup_to_open(
                Click {
                    target: PressTarget::Underline {
                        popup_was_open: false
                    },
                    click_count: 1,
                    dragged: false,
                },
                HitTarget::Lint(3),
            ),
            Some(3)
        );
    }

    #[test]
    fn double_click_and_triple_click_open_nothing() {
        for click_count in [2, 3] {
            let click = Click {
                target: PressTarget::Underline {
                    popup_was_open: false,
                },
                click_count,
                dragged: false,
            };
            assert_eq!(popup_to_open(click, HitTarget::Lint(0)), None);
        }
    }

    #[test]
    fn drag_from_underline_opens_nothing() {
        let click = Click {
            target: PressTarget::Underline {
                popup_was_open: false,
            },
            click_count: 1,
            dragged: true,
        };
        assert_eq!(popup_to_open(click, HitTarget::Lint(0)), None);
    }

    #[test]
    fn click_on_underline_with_open_popup_only_closes_it() {
        let click = Click {
            target: PressTarget::Underline {
                popup_was_open: true,
            },
            click_count: 1,
            dragged: false,
        };
        assert_eq!(popup_to_open(click, HitTarget::Lint(0)), None);
    }

    #[test]
    fn click_on_popup_or_elsewhere_opens_nothing() {
        for target in [PressTarget::Popup, PressTarget::Other] {
            let click = Click {
                target,
                click_count: 1,
                dragged: false,
            };
            assert_eq!(popup_to_open(click, HitTarget::Lint(0)), None);
        }
    }

    #[test]
    fn release_outside_underline_opens_nothing() {
        let click = Click {
            target: PressTarget::Underline {
                popup_was_open: false,
            },
            click_count: 1,
            dragged: false,
        };
        assert_eq!(popup_to_open(click, HitTarget::None), None);
        assert_eq!(popup_to_open(click, HitTarget::Popup), None);
    }

    #[test]
    fn press_target_follows_hit_target_and_open_popup() {
        assert_eq!(
            press_target(HitTarget::Lint(1), Some(0), false),
            PressTarget::Underline {
                popup_was_open: false
            }
        );
        assert_eq!(
            press_target(HitTarget::Lint(0), Some(0), false),
            PressTarget::Underline {
                popup_was_open: true
            }
        );
        assert_eq!(
            press_target(HitTarget::Popup, Some(0), false),
            PressTarget::Popup
        );
        assert_eq!(
            press_target(HitTarget::None, None, false),
            PressTarget::Other
        );
    }

    #[test]
    fn press_that_the_overlay_received_is_a_popup_press() {
        // The popup can close before the poll, for example after a suggestion was applied, and
        // leave an underline under the cursor.
        assert_eq!(
            press_target(HitTarget::Lint(0), None, true),
            PressTarget::Popup
        );
        assert_eq!(
            press_target(HitTarget::None, None, true),
            PressTarget::Popup
        );
    }

    #[test]
    fn popup_opens_when_the_button_goes_up() {
        let mut overlay = Overlay::new(None);
        assert_eq!(overlay.press(ON_UNDERLINE), None);
        assert_eq!(overlay.poll(true, ON_UNDERLINE), None);
        assert_eq!(overlay.release(ON_UNDERLINE), Some(0));
        assert_eq!(overlay.poll(false, ON_UNDERLINE), None, "only once");
    }

    #[test]
    fn click_between_two_polls_opens_popup() {
        let mut overlay = Overlay::new(None);
        overlay.down_count += 1;
        assert_eq!(overlay.release(ON_UNDERLINE), Some(0));
    }

    #[test]
    fn small_movement_during_click_is_no_drag() {
        let mut overlay = Overlay::new(None);
        overlay.press(ON_UNDERLINE);
        overlay.poll(true, ON_UNDERLINE + egui::vec2(2.0, 1.0));
        assert_eq!(
            overlay.release(ON_UNDERLINE + egui::vec2(3.0, 0.0)),
            Some(0)
        );
    }

    #[test]
    fn drag_back_to_start_opens_nothing() {
        let mut overlay = Overlay::new(None);
        overlay.press(ON_UNDERLINE);
        overlay.poll(true, ON_UNDERLINE + egui::vec2(15.0, 0.0));
        assert_eq!(overlay.release(ON_UNDERLINE), None);
    }

    #[test]
    fn drag_to_other_underline_opens_nothing() {
        let mut overlay = Overlay::new(None);
        overlay.press(ON_UNDERLINE);
        assert_eq!(overlay.release(ON_OTHER_UNDERLINE), None);
    }

    #[test]
    fn double_click_opens_popup_only_after_its_first_click() {
        let mut overlay = Overlay::new(None);
        overlay.press(ON_UNDERLINE);
        assert_eq!(overlay.release(ON_UNDERLINE), Some(0));
        // The window manager opened the popup. The second press closes it.
        overlay.popup_lint = Some(0);
        overlay.wait(Duration::from_millis(100));
        overlay.press(ON_UNDERLINE);
        overlay.popup_lint = None;
        assert_eq!(overlay.release(ON_UNDERLINE), None);
        // The third press of a triple-click.
        overlay.press(ON_UNDERLINE);
        assert_eq!(overlay.release(ON_UNDERLINE), None);
    }

    #[test]
    fn second_press_of_double_click_without_popup_opens_nothing() {
        let mut overlay = Overlay::new(None);
        overlay.press(ON_UNDERLINE);
        overlay.release(ON_UNDERLINE);
        overlay.press(ON_UNDERLINE);
        assert_eq!(overlay.release(ON_UNDERLINE), None);
    }

    #[test]
    fn slow_second_click_is_a_new_single_click() {
        let mut overlay = Overlay::new(None);
        overlay.press(ON_UNDERLINE);
        overlay.release(ON_UNDERLINE);
        overlay.wait(INTERVAL);
        overlay.press(ON_UNDERLINE);
        assert_eq!(overlay.release(ON_UNDERLINE), Some(0));
    }

    #[test]
    fn quick_click_at_other_place_is_a_new_single_click() {
        let mut overlay = Overlay::new(None);
        overlay.press(EMPTY);
        overlay.release(EMPTY);
        overlay.press(ON_UNDERLINE);
        assert_eq!(overlay.release(ON_UNDERLINE), Some(0));
    }

    #[test]
    fn two_clicks_between_two_polls_are_a_double_click() {
        let mut overlay = Overlay::new(None);
        overlay.down_count += 2;
        assert_eq!(overlay.release(ON_UNDERLINE), None);
    }

    #[test]
    fn click_on_underline_with_its_popup_open_closes_it_and_reopens_nothing() {
        let mut overlay = Overlay::new(Some(0));
        overlay.press(ON_UNDERLINE);
        // The window manager closed the popup at the press.
        overlay.popup_lint = None;
        assert_eq!(overlay.release(ON_UNDERLINE), None);
    }

    #[test]
    fn click_on_other_underline_with_popup_open_opens_its_popup() {
        let mut overlay = Overlay::new(Some(0));
        overlay.press(ON_OTHER_UNDERLINE);
        overlay.popup_lint = None;
        assert_eq!(overlay.release(ON_OTHER_UNDERLINE), Some(1));
    }

    #[test]
    fn click_on_popup_opens_nothing() {
        let mut overlay = Overlay::new(Some(0));
        overlay.press(ON_POPUP);
        assert_eq!(overlay.release(ON_POPUP), None);
    }

    #[test]
    fn press_held_at_the_baseline_opens_nothing() {
        let mut overlay = Overlay::new(None);
        overlay.clicks = UnderlineClicks::new();
        assert_eq!(overlay.poll(true, ON_UNDERLINE), None);
        assert_eq!(overlay.release(ON_UNDERLINE), None);
    }

    #[test]
    fn pause_forgets_a_held_press() {
        let mut overlay = Overlay::new(None);
        overlay.press(ON_UNDERLINE);
        let none = overlay
            .clicks
            .update(None, INTERVAL, |_| PressTarget::Other, hit_at);
        assert_eq!(none, None);
        assert_eq!(overlay.release(ON_UNDERLINE), None, "new baseline");
        overlay.press(ON_UNDERLINE);
        assert_eq!(overlay.release(ON_UNDERLINE), Some(0));
    }

    #[test]
    fn wrapped_press_count_is_a_press() {
        let mut overlay = Overlay::new(None);
        overlay.clicks = UnderlineClicks::new();
        overlay.down_count = u32::MAX;
        overlay.poll(false, EMPTY);
        overlay.press(ON_UNDERLINE);
        assert_eq!(overlay.down_count, 0);
        assert_eq!(overlay.release(ON_UNDERLINE), Some(0));
    }
}
