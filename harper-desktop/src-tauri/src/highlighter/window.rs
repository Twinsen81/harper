use std::num::NonZeroU32;
use std::sync::Arc;
use std::time::Duration;

use egui_wgpu::wgpu::PresentMode;
use egui_wgpu::winit::Painter;
use egui_wgpu::{RendererOptions, WgpuConfiguration, WgpuSetup};
use winit::dpi::{Position, Size};
use winit::event::WindowEvent;
use winit::event_loop::ActiveEventLoop;
use winit::monitor::MonitorHandle;
use winit::window::{Window as WinitWindow, WindowButtons, WindowId, WindowLevel};

use super::Error;
use super::render_state::RenderState;

/// What macOS reports about whether an overlay window is shown.
///
/// The occlusion state is not part of it: a window that is covered, or that is on a sleeping
/// display, is still ordered in, and ordering it front again does not change that.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OnScreenState {
    /// False after the window was ordered out.
    pub ordered_in: bool,
    /// False when the window is on a Space that is not on screen now.
    pub on_active_space: bool,
    /// False when WindowServer keeps the window off screen (`kCGWindowIsOnscreen`), also when
    /// AppKit reports it as ordered in and on the active Space. True when WindowServer does not
    /// report the window: it leaves out some ordered-out windows, and `ordered_in` covers them.
    pub window_server_on_screen: bool,
}

/// Whether WindowServer has the window with this number on screen (`kCGWindowIsOnscreen`).
///
/// It asks for this one window only. `None` when WindowServer does not report the window.
#[cfg(target_os = "macos")]
fn window_server_on_screen(window_number: u32) -> Option<bool> {
    use core_foundation::array::CFArray;
    use core_foundation::base::{CFType, TCFType};
    use core_foundation::boolean::CFBoolean;
    use core_foundation::dictionary::CFDictionary;
    use core_foundation::number::CFNumber;
    use core_foundation::string::CFString;
    use core_graphics::window::{
        copy_window_info, kCGWindowIsOnscreen, kCGWindowListOptionIncludingWindow, kCGWindowNumber,
    };

    let infos = copy_window_info(kCGWindowListOptionIncludingWindow, window_number)?;
    // SAFETY: CGWindowListCopyWindowInfo returns an array of CFDictionary values with CFString
    // keys. The get rule retains the array again, so both wrappers release it once.
    let infos = unsafe {
        CFArray::<CFDictionary<CFString, CFType>>::wrap_under_get_rule(infos.as_concrete_TypeRef())
    };
    // SAFETY: The keys are static CFString constants of CoreGraphics.
    let (number_key, on_screen_key) = unsafe {
        (
            CFString::wrap_under_get_rule(kCGWindowNumber),
            CFString::wrap_under_get_rule(kCGWindowIsOnscreen),
        )
    };
    let info = infos.iter().find(|info| {
        info.find(&number_key)
            .and_then(|number| number.downcast::<CFNumber>())
            .and_then(|number| number.to_i64())
            == Some(i64::from(window_number))
    })?;
    // WindowServer leaves the key out for a window that is not on screen.
    Some(
        info.find(&on_screen_key)
            .and_then(|on_screen| on_screen.downcast::<CFBoolean>())
            .is_some_and(bool::from),
    )
}

/// A transparent click-through overlay window for one monitor.
///
/// `Window` owns the native winit window plus egui/wgpu integration required to render into it. It
/// deliberately does not own highlighter drawing decisions; those are supplied by `RenderState`
/// during each redraw.
///
/// Each window owns its own egui context. A painter only receives the texture updates (such as
/// font atlas changes) from passes run on its own window, so windows that share one context end
/// up drawing with incomplete textures.
pub struct Window {
    inner: Arc<WinitWindow>,
    egui_state: egui_winit::State,
    painter: Painter,
    viewport_id: egui::ViewportId,
    /// The monitor that the window was made for.
    monitor: MonitorHandle,
}

/// Returns the monitor's position and size in the units that place a window exactly on it.
///
/// On macOS, these are logical points, the unit of the global screen coordinates. winit on macOS
/// converts physical values with the scale factor of the main screen when it creates a window, and
/// with the window's scale factor later. Neither is always this monitor's scale factor, so physical
/// values can put the window on the wrong monitor when the monitors have different scale factors.
#[cfg(target_os = "macos")]
fn monitor_bounds(monitor: &MonitorHandle) -> (Position, Size) {
    let scale_factor = monitor.scale_factor();

    (
        Position::Logical(monitor.position().to_logical(scale_factor)),
        Size::Logical(monitor.size().to_logical(scale_factor)),
    )
}

/// Returns the monitor's position and size in the units that place a window exactly on it.
#[cfg(not(target_os = "macos"))]
fn monitor_bounds(monitor: &MonitorHandle) -> (Position, Size) {
    (
        Position::Physical(monitor.position()),
        Size::Physical(monitor.size()),
    )
}

impl Window {
    pub async fn new(
        event_loop: &ActiveEventLoop,
        monitor: MonitorHandle,
        visible: bool,
        theme: egui::Theme,
    ) -> Result<Self, Error> {
        let context = super::fonts::context();
        context.set_theme(theme);
        let (position, size) = monitor_bounds(&monitor);
        let attributes = WinitWindow::default_attributes()
            .with_title("Harper")
            .with_inner_size(size)
            .with_position(position)
            .with_resizable(false)
            .with_enabled_buttons(WindowButtons::empty())
            .with_decorations(false)
            .with_transparent(true)
            .with_window_level(WindowLevel::AlwaysOnTop)
            .with_visible(visible)
            .with_active(false);

        // DWM blur-behind alone leaves the Win32 redirection surface opaque white, hiding the
        // transparent wgpu swapchain. Skipping the redirection bitmap lets its alpha composite.
        #[cfg(target_os = "windows")]
        let attributes = {
            use winit::platform::windows::WindowAttributesExtWindows;
            attributes.with_no_redirection_bitmap(true)
        };

        let window = Arc::new(event_loop.create_window(attributes)?);

        window.set_outer_position(position);
        let _ = window.request_inner_size(size);
        window.set_cursor_hittest(false)?;
        let viewport_id = egui::ViewportId::from_hash_of(window.id());

        let egui_state = egui_winit::State::new(
            context.clone(),
            viewport_id,
            event_loop,
            Some(window.scale_factor() as f32),
            window.theme(),
            None,
        );

        let mut painter = Painter::new(
            context,
            WgpuConfiguration {
                present_mode: PresentMode::Fifo,
                wgpu_setup: WgpuSetup::from_display_handle(event_loop.owned_display_handle()),
                ..Default::default()
            },
            true,
            RendererOptions::default(),
        )
        .await;
        painter
            .set_window(viewport_id, Some(window.clone()))
            .await?;
        window.request_redraw();

        let window = Self {
            inner: window,
            egui_state,
            painter,
            viewport_id,
            monitor,
        };
        #[cfg(target_os = "macos")]
        window.join_all_spaces();

        Ok(window)
    }

    pub fn id(&self) -> WindowId {
        self.inner.id()
    }

    /// The monitor that the window was made for.
    pub fn monitor(&self) -> &MonitorHandle {
        &self.monitor
    }

    /// The monitor that the window is on now, if winit knows it.
    pub fn current_monitor(&self) -> Option<MonitorHandle> {
        self.inner.current_monitor()
    }

    /// Moves and sizes the window to cover the monitor it was made for again.
    pub fn move_to_monitor(&self) {
        let (position, size) = monitor_bounds(&self.monitor);
        self.inner.set_outer_position(position);
        let _ = self.inner.request_inner_size(size);
    }

    pub fn request_redraw(&self) {
        self.inner.request_redraw();
    }

    /// Selects the light or dark egui style and popup palette for the next frames.
    ///
    /// This fixed theme replaces egui's own system theme detection, so every window uses the
    /// appearance that the window manager reads.
    pub fn set_theme(&self, theme: egui::Theme) {
        self.egui_state.egui_ctx().set_theme(theme);
    }

    /// The AppKit window behind the winit window.
    #[cfg(target_os = "macos")]
    fn ns_window(&self) -> objc2::rc::Retained<objc2_app_kit::NSWindow> {
        use objc2_app_kit::NSView;
        use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

        let handle = self.inner.window_handle().expect("overlay window handle");
        let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
            unreachable!("macOS overlay must have an AppKit window handle");
        };
        // SAFETY: Winit owns this live NSView, and overlay lifecycle operations run on the main
        // event-loop thread. Keep the window handle alive while accessing the view and its window.
        let view = unsafe { handle.ns_view.cast::<NSView>().as_ref() };
        view.window().expect("overlay view must belong to a window")
    }

    /// Shows the window on every Space, also next to full-screen apps, and keeps it out of
    /// Mission Control and the window cycle.
    ///
    /// Without this, the window stays on the Space where it was made, and macOS hides it when the
    /// Space of its monitor changes. The collection behavior does not make the window key, so the
    /// focus stays in the app under it.
    #[cfg(target_os = "macos")]
    fn join_all_spaces(&self) {
        use objc2_app_kit::NSWindowCollectionBehavior;

        self.ns_window().setCollectionBehavior(
            NSWindowCollectionBehavior::CanJoinAllSpaces
                | NSWindowCollectionBehavior::Stationary
                | NSWindowCollectionBehavior::FullScreenAuxiliary
                | NSWindowCollectionBehavior::IgnoresCycle,
        );
    }

    /// Restore overlays without making them key or interrupting typing in the underlying app.
    #[cfg(target_os = "macos")]
    pub fn set_visible(&self, visible: bool) {
        let window = self.ns_window();
        if visible {
            window.orderFrontRegardless();
        } else {
            window.orderOut(None);
        }
    }

    #[cfg(not(target_os = "macos"))]
    pub fn set_visible(&self, visible: bool) {
        self.inner.set_visible(visible);
    }

    /// Whether macOS shows the window now. macOS can order out a window, or leave it on another
    /// Space, when the displays sleep and wake, and the window stays hidden until it is ordered
    /// front again.
    #[cfg(target_os = "macos")]
    pub fn on_screen_state(&self) -> OnScreenState {
        let window = self.ns_window();
        let window_server_on_screen = u32::try_from(window.windowNumber())
            .ok()
            .and_then(window_server_on_screen)
            .unwrap_or(true);
        OnScreenState {
            ordered_in: window.isVisible(),
            on_active_space: window.isOnActiveSpace(),
            window_server_on_screen,
        }
    }

    /// Other platforms do not report this check: the window counts as shown.
    #[cfg(not(target_os = "macos"))]
    pub fn on_screen_state(&self) -> OnScreenState {
        OnScreenState {
            ordered_in: true,
            on_active_space: true,
            window_server_on_screen: true,
        }
    }

    /// Controls whether the transparent overlay can receive pointer events.
    ///
    /// Highlight windows are click-through by default so the underlying app remains usable. The
    /// window manager temporarily enables hit-testing when global cursor polling shows the pointer
    /// is over an interactive highlight or popup.
    pub fn set_cursor_hittest(&self, enabled: bool) -> Result<(), Error> {
        self.inner.set_cursor_hittest(enabled)?;

        Ok(())
    }

    /// Synchronizes button positions even while macOS gives this click-through window no
    /// cursor-motion events. Reports the actual adapter queue, not only its consumed flag.
    pub fn handle_event(
        &mut self,
        event: &WindowEvent,
        cursor: Option<egui::Pos2>,
    ) -> super::pointer_input::Routing {
        let pointer_known_before = self.egui_state.is_pointer_in_window();
        let start = self.egui_state.egui_input().events.len();
        let rect = if cursor.is_some() {
            self.screen_rect()
        } else {
            egui::Rect::NOTHING
        };
        let pixels_per_point =
            egui_winit::pixels_per_point(self.egui_state.egui_ctx(), &self.inner);
        let (response, synchronized_position) =
            super::pointer_input::forward(event, cursor, rect, pixels_per_point, |event| {
                self.egui_state.on_window_event(&self.inner, event)
            });
        let primary_buttons_queued = self.egui_state.egui_input().events[start..]
            .iter()
            .filter(|event| {
                matches!(
                    event,
                    egui::Event::PointerButton {
                        button: egui::PointerButton::Primary,
                        ..
                    }
                )
            })
            .count();

        // RedrawRequested is already being serviced. Egui marks it as repaint-worthy too;
        // forwarding that response would perpetually submit frames even with no UI changes.
        if response.repaint && !matches!(event, WindowEvent::RedrawRequested) {
            self.inner.request_redraw();
        }

        if let WindowEvent::Resized(size) = event
            && let (Some(width), Some(height)) =
                (NonZeroU32::new(size.width), NonZeroU32::new(size.height))
        {
            self.painter
                .on_window_resized(self.viewport_id, width, height);
            self.inner.request_redraw();
        }
        super::pointer_input::Routing {
            consumed: response.consumed,
            pointer_known_before,
            synchronized_position,
            primary_buttons_queued,
        }
    }

    /// The window's bounds in the screen coordinates that lints and the cursor use.
    ///
    /// On platforms that cannot report where the window is, this assumes the window is at the
    /// screen's origin.
    pub fn screen_rect(&self) -> egui::Rect {
        let pixels_per_point =
            egui_winit::pixels_per_point(self.egui_state.egui_ctx(), &self.inner);

        egui_winit::inner_rect_in_points(&self.inner, pixels_per_point).unwrap_or_else(|| {
            let size = self.inner.inner_size();
            egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(size.width as f32, size.height as f32) / pixels_per_point,
            )
        })
    }

    /// Draws `render_state` into this window, which is `screen_rects[index]`.
    ///
    /// Returns egui's next repaint delay for this viewport. `Duration::MAX` means there is no
    /// scheduled repaint; input and OS invalidation can still request a frame independently.
    pub fn render(
        &mut self,
        render_state: &mut RenderState,
        screen_rects: &[egui::Rect],
        index: usize,
    ) -> Duration {
        let context = self.egui_state.egui_ctx().clone();
        let input = self.egui_state.take_egui_input(&self.inner);
        let output = context.run_ui(input, |ui| {
            render_state.render(ui, screen_rects, index);
        });

        let repaint_delay = output
            .viewport_output
            .get(&self.viewport_id)
            .map_or(Duration::MAX, |viewport| viewport.repaint_delay);

        self.egui_state
            .handle_platform_output(&self.inner, output.platform_output);

        let clipped_primitives = context.tessellate(output.shapes, output.pixels_per_point);
        self.painter.paint_and_update_textures(
            self.viewport_id,
            output.pixels_per_point,
            [0.0, 0.0, 0.0, 0.0],
            &clipped_primitives,
            &output.textures_delta,
            Vec::new(),
        );

        repaint_delay
    }
}
