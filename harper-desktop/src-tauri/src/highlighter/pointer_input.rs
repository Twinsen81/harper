//! A click-through overlay can receive a button event without a preceding CursorMoved.
//! egui-winit drops that button when its stored pointer position is None. Synchronize its
//! position from the same global cursor sample used by native hit-testing before the button.
//! These are internal adapter events, not generated OS input.

use winit::{dpi::PhysicalPosition, event::WindowEvent};

/// Returns the adapter response and the window-local cursor position used for synchronization.
pub fn forward<T>(
    event: &WindowEvent,
    cursor: Option<egui::Pos2>,
    window: egui::Rect,
    pixels_per_point: f32,
    mut send: impl FnMut(&WindowEvent) -> T,
) -> (T, Option<[f32; 2]>) {
    let position = cursor.filter(|pos| pos.is_finite()).and_then(|pos| {
        (pixels_per_point.is_finite() && pixels_per_point > 0.0).then(|| {
            let local = pos - window.min;
            (
                [local.x, local.y],
                PhysicalPosition::new(
                    f64::from(local.x * pixels_per_point),
                    f64::from(local.y * pixels_per_point),
                ),
            )
        })
    });
    let synchronized = if let WindowEvent::MouseInput { device_id, .. } = event
        && let Some((local, position)) = position
    {
        send(&WindowEvent::CursorMoved {
            device_id: *device_id,
            position,
        });
        Some(local)
    } else {
        None
    };
    (send(event), synchronized)
}

/// Text-free evidence that the native event became an egui button event, rather than only
/// evidence that the native overlay received it. `consumed` alone does not establish that.
#[derive(Debug, serde::Serialize)]
pub struct Routing {
    pub consumed: bool,
    pub pointer_known_before: bool,
    pub synchronized_position: Option<[f32; 2]>,
    pub primary_buttons_queued: usize,
}

#[cfg(test)]
mod tests {
    use super::*;
    use winit::event::{DeviceId, ElementState, MouseButton};

    #[test]
    fn a_button_without_prior_motion_gets_a_position_before_press_and_release() {
        let window = egui::Rect::from_min_size(egui::pos2(0.0, 37.0), egui::vec2(1920.0, 1080.0));
        // The reported native clicks had no egui pointer position and generated no buttons.
        let mut pointer = None;
        let mut buttons = Vec::new();
        for state in [ElementState::Pressed, ElementState::Released] {
            let button = WindowEvent::MouseInput {
                device_id: DeviceId::dummy(),
                state,
                button: MouseButton::Left,
            };
            let (_, synchronized) = forward(
                &button,
                Some(egui::pos2(595.7, 972.4)),
                window,
                2.0,
                |event| match event {
                    WindowEvent::CursorMoved { position, .. } => pointer = Some(*position),
                    WindowEvent::MouseInput { state, .. } => {
                        if let Some(position) = pointer {
                            buttons.push((*state, position));
                        }
                    }
                    _ => unreachable!(),
                },
            );
            assert_eq!(synchronized, Some([595.7, 935.4]));
            // A native CursorLeft can clear egui-winit's cached position between events too.
            pointer = None;
        }
        assert_eq!(buttons.len(), 2);
        assert_eq!(buttons[0].0, ElementState::Pressed);
        assert_eq!(buttons[1].0, ElementState::Released);
        assert_eq!(
            buttons[0].1,
            PhysicalPosition::new(1191.4_f32 as f64, 1870.8_f32 as f64)
        );
    }

    #[test]
    fn external_monitor_origins_and_scales_use_window_local_physical_pixels() {
        let event = WindowEvent::MouseInput {
            device_id: DeviceId::dummy(),
            state: ElementState::Released,
            button: MouseButton::Left,
        };
        for (origin, cursor, scale) in [
            (egui::pos2(1920.0, 0.0), egui::pos2(2020.0, 200.0), 1.0),
            (
                egui::pos2(-1440.0, -900.0),
                egui::pos2(-1340.0, -700.0),
                2.0,
            ),
        ] {
            let mut events = Vec::new();
            let (_, synchronized) = forward(
                &event,
                Some(cursor),
                egui::Rect::from_min_size(origin, egui::vec2(1440.0, 900.0)),
                scale,
                |event| {
                    if let WindowEvent::CursorMoved { position, .. } = event {
                        events.push(*position);
                    }
                },
            );
            assert_eq!(synchronized, Some([100.0, 200.0]));
            assert_eq!(
                events,
                vec![PhysicalPosition::new(
                    100.0 * f64::from(scale),
                    200.0 * f64::from(scale)
                )]
            );
        }
    }

    #[test]
    fn unknown_positions_and_non_button_events_pass_through_once() {
        let button = WindowEvent::MouseInput {
            device_id: DeviceId::dummy(),
            state: ElementState::Pressed,
            button: MouseButton::Left,
        };
        for cursor in [None, Some(egui::pos2(f32::NAN, 1.0))] {
            let mut sent = 0;
            let (_, synchronized) =
                forward(&button, cursor, egui::Rect::EVERYTHING, 1.0, |_| sent += 1);
            assert_eq!(sent, 1);
            assert!(synchronized.is_none());
        }
        let mut sent = 0;
        forward(
            &WindowEvent::Focused(false),
            Some(egui::pos2(10.0, 10.0)),
            egui::Rect::NOTHING,
            1.0,
            |_| sent += 1,
        );
        assert_eq!(sent, 1);
    }
}
