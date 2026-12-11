//! Finds clicks on underlines without taking them from the app under the overlay.
//!
//! When the OS broker reports the mouse events of other apps, the overlay is click-through over
//! the underlines, so every press goes to the app: it places the text cursor, and a double-click
//! or a drag selects text. The highlighter follows the observed events and opens the popup of an
//! underline after a single click on it, without a drag.

use super::render_state::HitTarget;
use crate::os_broker::{MouseEvent, MouseEventKind};

/// The largest cursor movement, in points, from the press position that still counts as a click.
/// A longer movement while the button is down is a drag, for example to select text.
const DRAG_DISTANCE: f32 = 4.0;

/// Whether the overlay must take the mouse when the cursor is over `hit`.
///
/// The popup always takes the mouse. The underlines take it only when the broker cannot observe
/// the clicks of other apps (`passive_clicks` is false): then a click on an underline must reach
/// the overlay to open the popup.
pub fn takes_mouse(hit: HitTarget, passive_clicks: bool) -> bool {
    match hit {
        HitTarget::Popup | HitTarget::Proofreading(_) => true,
        HitTarget::Lint(_) => !passive_clicks,
        HitTarget::None => false,
    }
}

/// What a press that an overlay window received does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverlayPress {
    Nothing,
    /// Open the popup of this lint.
    SelectLint(usize),
    ClosePopup,
}

/// Gets what a press that an overlay window received does.
///
/// `hit` is the hit target at the cursor, and `closes_popup` tells whether a click there is
/// outside the open popup and its bounds are known. A left press on a lint opens its popup: the
/// lint took the mouse because the broker cannot observe clicks. With passive clicks the overlay
/// takes the mouse only over the popup, but the hit-test changes only at an OS poll, so a press
/// just after the cursor left the popup can still arrive here. The monitor does not see it, so
/// such a press outside the popup closes it here.
pub fn overlay_press(
    hit: HitTarget,
    left_button: bool,
    passive_clicks: bool,
    closes_popup: bool,
) -> OverlayPress {
    match hit {
        HitTarget::Lint(index) | HitTarget::Proofreading(index) if left_button => {
            OverlayPress::SelectLint(index)
        }
        HitTarget::None if passive_clicks && closes_popup => OverlayPress::ClosePopup,
        _ => OverlayPress::Nothing,
    }
}

/// What the overlay shows at the position of a mouse event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PopupView {
    /// The hit target at the event position.
    pub hit: HitTarget,
    /// The lint whose popup is open.
    pub popup_lint: Option<usize>,
}

/// What the overlay does after one observed mouse event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClickEffect {
    Nothing,
    ClosePopup,
    OpenPopup(usize),
}

/// What was under the cursor when the left button went down.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PressTarget {
    /// The popup area. The overlay did not take this press, so the app under it got it.
    Popup,
    /// An underline. `popup_was_open` is true when the popup of this underline was open, so the
    /// press closes it.
    Underline { popup_was_open: bool },
    /// Anything else.
    Other,
}

fn press_target(view: PopupView) -> PressTarget {
    match view.hit {
        HitTarget::Popup | HitTarget::Proofreading(_) => PressTarget::Popup,
        HitTarget::Lint(index) => PressTarget::Underline {
            popup_was_open: view.popup_lint == Some(index),
        },
        HitTarget::None => PressTarget::Other,
    }
}

/// A press of the left button that is not released yet.
#[derive(Debug, Clone, Copy, PartialEq)]
struct HeldPress {
    start: egui::Pos2,
    target: PressTarget,
    /// 1 for a single click, 2 for the second press of a double-click, and so on.
    click_count: u32,
    control_down: bool,
    /// Whether the cursor moved further than `DRAG_DISTANCE` from `start`.
    dragged: bool,
}

/// Gets the lint whose popup a released press opens, if any.
///
/// Only a single click without a drag and without Control, from an underline to an underline,
/// opens a popup. A double-click, a triple-click and a drag select text in the app, and a Control
/// click opens the app's context menu, so they open nothing. A click on an underline whose popup
/// was open only closes that popup.
fn popup_to_open(press: HeldPress, release_target: HitTarget) -> Option<usize> {
    let single_click = press.click_count == 1 && !press.dragged && !press.control_down;
    match (press.target, release_target) {
        (
            PressTarget::Underline {
                popup_was_open: false,
            },
            HitTarget::Lint(index),
        ) if single_click => Some(index),
        _ => None,
    }
}

/// Gets the next held press and the effect of one observed mouse event.
///
/// Every observed press closes an open popup: the monitor only reports events that went to
/// other apps, so the press was outside the popup.
fn next_state(
    held: Option<HeldPress>,
    event: MouseEvent,
    view: PopupView,
) -> (Option<HeldPress>, ClickEffect) {
    let close_on_press = if view.popup_lint.is_some() {
        ClickEffect::ClosePopup
    } else {
        ClickEffect::Nothing
    };
    let moved = |press: HeldPress| HeldPress {
        dragged: press.dragged || press.start.distance(event.position) > DRAG_DISTANCE,
        ..press
    };

    match event.kind {
        MouseEventKind::OtherDown => (held, close_on_press),
        MouseEventKind::LeftDown => (
            Some(HeldPress {
                start: event.position,
                target: press_target(view),
                click_count: event.click_count,
                control_down: event.control_down,
                dragged: false,
            }),
            close_on_press,
        ),
        MouseEventKind::LeftDragged => (held.map(moved), ClickEffect::Nothing),
        MouseEventKind::LeftUp => {
            let effect = held
                .map(moved)
                .and_then(|press| popup_to_open(press, view.hit))
                .map_or(ClickEffect::Nothing, ClickEffect::OpenPopup);
            (None, effect)
        }
    }
}

/// Follows the observed presses of the left button from event to event.
#[derive(Default)]
pub struct UnderlineClicks {
    held: Option<HeldPress>,
}

impl UnderlineClicks {
    pub fn new() -> Self {
        Self::default()
    }

    /// Handles one observed mouse event. `view` must describe the overlay at the event position
    /// after the effects of the earlier events.
    pub fn handle(&mut self, event: MouseEvent, view: PopupView) -> ClickEffect {
        let (held, effect) = next_state(self.held, event, view);
        self.held = held;
        effect
    }

    /// Forgets a held press, for example while the overlays are paused.
    pub fn forget(&mut self) {
        self.held = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ON_UNDERLINE: egui::Pos2 = egui::pos2(100.0, 100.0);
    const ON_OTHER_UNDERLINE: egui::Pos2 = egui::pos2(300.0, 100.0);
    const ON_POPUP: egui::Pos2 = egui::pos2(100.0, 200.0);
    const EMPTY: egui::Pos2 = egui::pos2(600.0, 600.0);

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

    /// The overlay as the window manager drives it: it applies each effect before the next event.
    struct Overlay {
        clicks: UnderlineClicks,
        popup_lint: Option<usize>,
    }

    impl Overlay {
        fn new(popup_lint: Option<usize>) -> Self {
            Self {
                clicks: UnderlineClicks::new(),
                popup_lint,
            }
        }

        fn send(
            &mut self,
            kind: MouseEventKind,
            position: egui::Pos2,
            click_count: u32,
            control_down: bool,
        ) -> ClickEffect {
            let event = MouseEvent {
                kind,
                position,
                click_count,
                control_down,
            };
            let view = PopupView {
                hit: hit_at(position),
                popup_lint: self.popup_lint,
            };
            let effect = self.clicks.handle(event, view);
            match effect {
                ClickEffect::Nothing => {}
                ClickEffect::ClosePopup => self.popup_lint = None,
                ClickEffect::OpenPopup(index) => self.popup_lint = Some(index),
            }
            effect
        }

        fn down(&mut self, position: egui::Pos2, click_count: u32) -> ClickEffect {
            self.send(MouseEventKind::LeftDown, position, click_count, false)
        }

        fn drag(&mut self, position: egui::Pos2) -> ClickEffect {
            self.send(MouseEventKind::LeftDragged, position, 0, false)
        }

        fn up(&mut self, position: egui::Pos2, click_count: u32) -> ClickEffect {
            self.send(MouseEventKind::LeftUp, position, click_count, false)
        }

        fn click(&mut self, position: egui::Pos2, click_count: u32) -> ClickEffect {
            self.down(position, click_count);
            self.up(position, click_count)
        }
    }

    fn press(target: PressTarget, click_count: u32) -> HeldPress {
        HeldPress {
            start: ON_UNDERLINE,
            target,
            click_count,
            control_down: false,
            dragged: false,
        }
    }

    const UNDERLINE: PressTarget = PressTarget::Underline {
        popup_was_open: false,
    };

    #[test]
    fn single_click_on_underline_opens_its_popup() {
        assert_eq!(
            popup_to_open(press(UNDERLINE, 1), HitTarget::Lint(3)),
            Some(3)
        );
    }

    #[test]
    fn double_click_and_triple_click_open_nothing() {
        for click_count in [2, 3] {
            assert_eq!(
                popup_to_open(press(UNDERLINE, click_count), HitTarget::Lint(0)),
                None
            );
        }
    }

    #[test]
    fn drag_from_underline_opens_nothing() {
        let dragged = HeldPress {
            dragged: true,
            ..press(UNDERLINE, 1)
        };
        assert_eq!(popup_to_open(dragged, HitTarget::Lint(0)), None);
    }

    #[test]
    fn control_click_opens_nothing() {
        let control_click = HeldPress {
            control_down: true,
            ..press(UNDERLINE, 1)
        };
        assert_eq!(popup_to_open(control_click, HitTarget::Lint(0)), None);
    }

    #[test]
    fn click_on_underline_with_open_popup_only_closes_it() {
        let target = PressTarget::Underline {
            popup_was_open: true,
        };
        assert_eq!(popup_to_open(press(target, 1), HitTarget::Lint(0)), None);
    }

    #[test]
    fn click_on_popup_area_or_elsewhere_opens_nothing() {
        for target in [PressTarget::Popup, PressTarget::Other] {
            assert_eq!(popup_to_open(press(target, 1), HitTarget::Lint(0)), None);
        }
    }

    #[test]
    fn release_outside_underline_opens_nothing() {
        assert_eq!(popup_to_open(press(UNDERLINE, 1), HitTarget::None), None);
        assert_eq!(popup_to_open(press(UNDERLINE, 1), HitTarget::Popup), None);
    }

    #[test]
    fn popup_opens_when_the_button_goes_up() {
        let mut overlay = Overlay::new(None);
        assert_eq!(overlay.down(ON_UNDERLINE, 1), ClickEffect::Nothing);
        assert_eq!(overlay.up(ON_UNDERLINE, 1), ClickEffect::OpenPopup(0));
    }

    #[test]
    fn small_movement_during_click_is_no_drag() {
        let mut overlay = Overlay::new(None);
        overlay.down(ON_UNDERLINE, 1);
        overlay.drag(ON_UNDERLINE + egui::vec2(2.0, 1.0));
        assert_eq!(
            overlay.up(ON_UNDERLINE + egui::vec2(3.0, 0.0), 1),
            ClickEffect::OpenPopup(0)
        );
    }

    #[test]
    fn drag_back_to_start_opens_nothing() {
        let mut overlay = Overlay::new(None);
        overlay.down(ON_UNDERLINE, 1);
        overlay.drag(ON_UNDERLINE + egui::vec2(15.0, 0.0));
        assert_eq!(overlay.up(ON_UNDERLINE, 1), ClickEffect::Nothing);
    }

    #[test]
    fn drag_to_other_underline_opens_nothing() {
        let mut overlay = Overlay::new(None);
        overlay.down(ON_UNDERLINE, 1);
        assert_eq!(overlay.up(ON_OTHER_UNDERLINE, 1), ClickEffect::Nothing);
    }

    #[test]
    fn double_click_opens_popup_after_first_click_and_closes_it_at_second_press() {
        let mut overlay = Overlay::new(None);
        assert_eq!(overlay.click(ON_UNDERLINE, 1), ClickEffect::OpenPopup(0));
        assert_eq!(overlay.down(ON_UNDERLINE, 2), ClickEffect::ClosePopup);
        assert_eq!(overlay.up(ON_UNDERLINE, 2), ClickEffect::Nothing);
        assert_eq!(overlay.click(ON_UNDERLINE, 3), ClickEffect::Nothing);
        assert_eq!(overlay.popup_lint, None);
    }

    #[test]
    fn click_on_underline_with_its_popup_open_closes_it_and_reopens_nothing() {
        let mut overlay = Overlay::new(Some(0));
        assert_eq!(overlay.down(ON_UNDERLINE, 1), ClickEffect::ClosePopup);
        assert_eq!(overlay.up(ON_UNDERLINE, 1), ClickEffect::Nothing);
        // The next single click opens it again.
        assert_eq!(overlay.click(ON_UNDERLINE, 1), ClickEffect::OpenPopup(0));
    }

    #[test]
    fn click_on_other_underline_with_popup_open_switches_popup() {
        let mut overlay = Overlay::new(Some(0));
        assert_eq!(overlay.down(ON_OTHER_UNDERLINE, 1), ClickEffect::ClosePopup);
        assert_eq!(overlay.up(ON_OTHER_UNDERLINE, 1), ClickEffect::OpenPopup(1));
    }

    #[test]
    fn click_elsewhere_closes_popup() {
        let mut overlay = Overlay::new(Some(0));
        assert_eq!(overlay.down(EMPTY, 1), ClickEffect::ClosePopup);
        assert_eq!(overlay.up(EMPTY, 1), ClickEffect::Nothing);
    }

    #[test]
    fn observed_press_in_popup_area_closes_popup_and_opens_nothing() {
        // The overlay did not take the press yet, so the app under the popup got it.
        let mut overlay = Overlay::new(Some(0));
        assert_eq!(overlay.down(ON_POPUP, 1), ClickEffect::ClosePopup);
        assert_eq!(overlay.up(ON_UNDERLINE, 1), ClickEffect::Nothing);
    }

    #[test]
    fn right_click_closes_popup_and_keeps_held_press() {
        let mut overlay = Overlay::new(Some(0));
        assert_eq!(
            overlay.send(MouseEventKind::OtherDown, EMPTY, 1, false),
            ClickEffect::ClosePopup
        );
        assert_eq!(
            overlay.send(MouseEventKind::OtherDown, EMPTY, 1, false),
            ClickEffect::Nothing
        );
        overlay.down(ON_UNDERLINE, 1);
        overlay.send(MouseEventKind::OtherDown, EMPTY, 1, false);
        assert_eq!(overlay.up(ON_UNDERLINE, 1), ClickEffect::OpenPopup(0));
    }

    #[test]
    fn control_click_on_underline_opens_nothing() {
        let mut overlay = Overlay::new(None);
        overlay.send(MouseEventKind::LeftDown, ON_UNDERLINE, 1, true);
        assert_eq!(
            overlay.send(MouseEventKind::LeftUp, ON_UNDERLINE, 1, true),
            ClickEffect::Nothing
        );
    }

    #[test]
    fn release_without_observed_press_opens_nothing() {
        let mut overlay = Overlay::new(None);
        assert_eq!(overlay.up(ON_UNDERLINE, 1), ClickEffect::Nothing);
        overlay.down(ON_UNDERLINE, 1);
        overlay.clicks.forget();
        assert_eq!(overlay.up(ON_UNDERLINE, 1), ClickEffect::Nothing);
    }

    #[test]
    fn overlay_press_on_lint_opens_its_popup() {
        for passive_clicks in [false, true] {
            assert_eq!(
                overlay_press(HitTarget::Lint(2), true, passive_clicks, false),
                OverlayPress::SelectLint(2)
            );
        }
        assert_eq!(
            overlay_press(HitTarget::Lint(2), false, false, false),
            OverlayPress::Nothing,
            "only the left button selects"
        );
    }

    #[test]
    fn overlay_press_outside_popup_closes_it_with_passive_clicks() {
        // The cursor left the popup, and the next poll has not turned off the hit-test yet.
        for left_button in [true, false] {
            assert_eq!(
                overlay_press(HitTarget::None, left_button, true, true),
                OverlayPress::ClosePopup
            );
        }
    }

    #[test]
    fn overlay_press_outside_popup_without_passive_clicks_is_left_to_the_counter() {
        assert_eq!(
            overlay_press(HitTarget::None, true, false, true),
            OverlayPress::Nothing
        );
    }

    #[test]
    fn overlay_press_on_popup_or_unknown_bounds_keeps_popup() {
        assert_eq!(
            overlay_press(HitTarget::Popup, true, true, false),
            OverlayPress::Nothing
        );
        // Bounds are unknown between a geometry change and the next frame: the press may be on
        // the popup.
        assert_eq!(
            overlay_press(HitTarget::None, true, true, false),
            OverlayPress::Nothing
        );
    }

    #[test]
    fn proofreading_pencil_consumes_the_click_and_opens_only_its_preview() {
        let hit = HitTarget::Proofreading(2);
        for passive in [false, true] {
            assert!(takes_mouse(hit, passive));
            assert_eq!(
                overlay_press(hit, true, passive, false),
                OverlayPress::SelectLint(2)
            );
        }
        assert_eq!(
            press_target(PopupView {
                hit,
                popup_lint: None
            }),
            PressTarget::Popup
        );
        assert_eq!(
            overlay_press(hit, false, true, false),
            OverlayPress::Nothing
        );
    }

    #[test]
    fn underlines_take_the_mouse_only_without_passive_clicks() {
        assert!(takes_mouse(HitTarget::Popup, true));
        assert!(takes_mouse(HitTarget::Popup, false));
        assert!(!takes_mouse(HitTarget::Lint(0), true));
        assert!(takes_mouse(HitTarget::Lint(0), false));
        assert!(!takes_mouse(HitTarget::None, true));
        assert!(!takes_mouse(HitTarget::None, false));
    }
}
