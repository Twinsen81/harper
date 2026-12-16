use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use winit::application::ApplicationHandler;
use winit::event::{ElementState, MouseButton, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
#[cfg(target_os = "macos")]
use winit::platform::macos::{ActivationPolicy, EventLoopBuilderExtMacOS};
use winit::window::WindowId;

use super::AddToDictionary;
use super::DisableRule;
use super::Error;
use super::IgnoreLint;
use super::LlmOnlyHooks;
use super::OpenSettings;
use super::RefreshConfig;
use super::ReportAction;
use super::StartFixAll;
use super::render_state::{HitTarget, RenderState};
use super::underline_clicks::{
    ClickEffect, OverlayPress, PopupView, UnderlineClicks, overlay_press, takes_mouse,
};
use super::window::{OnScreenState, Window};
use crate::os_broker::{LintText, MouseEvent, MouseEventKind, OsBroker};
use crate::rect::ActionableLint;

const OS_POLL_INTERVAL: Duration = Duration::from_millis(16);
const CONFIG_POLL_INTERVAL: Duration = Duration::from_secs(1);
const OVERLAY_RESUME_CHECK_INTERVAL: Duration = Duration::from_millis(500);

/// Owns the winit event loop and the overlay windows created for each monitor.
///
/// `WindowManager` is intentionally separate from `Highlighter` because winit event-loop ownership
/// is a process-level concern. It also keeps monitor enumeration, native window lifecycle, and event
/// dispatch out of the public highlighter API.
pub struct WindowManager {
    event_loop: EventLoop<()>,
    rects: Vec<ActionableLint>,
    os_broker: Box<dyn OsBroker>,
    lint_text: LintText,
    ignore_lint: IgnoreLint,
    add_to_dictionary: AddToDictionary,
    disable_rule: DisableRule,
    refresh_config: RefreshConfig,
    open_settings: OpenSettings,
    start_fix_all: StartFixAll,
    report_action: ReportAction,
    llm_only: LlmOnlyHooks,
}

pub struct WindowManagerCallbacks {
    pub lint_text: LintText,
    pub ignore_lint: IgnoreLint,
    pub add_to_dictionary: AddToDictionary,
    pub disable_rule: DisableRule,
    pub refresh_config: RefreshConfig,
    pub open_settings: OpenSettings,
    pub start_fix_all: StartFixAll,
    pub report_action: ReportAction,
    /// PROTOTYPE: the hooks of the LLM-only mode.
    pub llm_only: LlmOnlyHooks,
}

impl WindowManager {
    /// Creates the event loop before windows exist because winit requires window creation to happen
    /// from inside that loop's lifecycle callbacks.
    pub fn new(
        os_broker: Box<dyn OsBroker>,
        callbacks: WindowManagerCallbacks,
    ) -> Result<Self, Error> {
        let mut event_loop_builder = EventLoop::builder();

        #[cfg(target_os = "macos")]
        event_loop_builder
            .with_activation_policy(ActivationPolicy::Accessory)
            .with_default_menu(false);

        Ok(Self {
            event_loop: event_loop_builder.build()?,
            rects: Vec::new(),
            os_broker,
            lint_text: callbacks.lint_text,
            ignore_lint: callbacks.ignore_lint,
            add_to_dictionary: callbacks.add_to_dictionary,
            disable_rule: callbacks.disable_rule,
            refresh_config: callbacks.refresh_config,
            open_settings: callbacks.open_settings,
            start_fix_all: callbacks.start_fix_all,
            report_action: callbacks.report_action,
            llm_only: callbacks.llm_only,
        })
    }

    /// Seeds externally supplied lint rectangles before the event loop takes ownership of rendering.
    pub fn set_rects(&mut self, rects: Vec<ActionableLint>) {
        self.rects = rects;
    }

    /// Transfers ownership into winit's application handler because `run_app` owns the process-level
    /// event loop until the overlay exits.
    pub fn run_window_for_each_monitor(self) -> Result<(), Error> {
        let mut app = WindowManagerApp::new(
            self.rects,
            self.os_broker,
            WindowManagerCallbacks {
                lint_text: self.lint_text,
                ignore_lint: self.ignore_lint,
                add_to_dictionary: self.add_to_dictionary,
                disable_rule: self.disable_rule,
                refresh_config: self.refresh_config,
                open_settings: self.open_settings,
                start_fix_all: self.start_fix_all,
                report_action: self.report_action,
                llm_only: self.llm_only,
            },
        );

        // Polling and repaint deadlines wake the loop; unchanged overlays need no presentation.
        self.event_loop.set_control_flow(ControlFlow::Wait);
        let result = self.event_loop.run_app(&mut app);

        if let Some(error) = app.error {
            return Err(error);
        }

        result.map_err(Error::from)
    }
}

/// Pending egui repaint deadlines, independent of accessibility polling and native input redraws.
/// Each deadline is consumed once; a rendered frame replaces it with its new repaint request.
#[derive(Default)]
struct RepaintSchedule {
    deadlines: HashMap<WindowId, Instant>,
}

impl RepaintSchedule {
    /// Keeps the earliest request for a window. `Duration::MAX` means no repaint is requested.
    fn request(&mut self, window: WindowId, now: Instant, delay: Duration) {
        if delay == Duration::MAX {
            return;
        }
        if let Some(deadline) = now.checked_add(delay) {
            self.deadlines
                .entry(window)
                .and_modify(|pending| *pending = (*pending).min(deadline))
                .or_insert(deadline);
        }
    }

    fn cancel(&mut self, window: WindowId) {
        self.deadlines.remove(&window);
    }

    /// Consumes an expired deadline so requesting a redraw does not itself keep waking the loop.
    fn take_due(&mut self, window: WindowId, now: Instant) -> bool {
        if self
            .deadlines
            .get(&window)
            .is_some_and(|deadline| *deadline <= now)
        {
            self.cancel(window);
            true
        } else {
            false
        }
    }

    fn next_deadline(&self) -> Option<Instant> {
        self.deadlines.values().copied().min()
    }
}

/// The last value of a polled input state, such as a click count or a key state, to find changes
/// between two polls.
struct PolledInput<T> {
    last: Option<T>,
}

impl<T: Copy + PartialEq> PolledInput<T> {
    fn new() -> Self {
        Self { last: None }
    }

    /// Stores `value` and tells whether it differs from the stored value of the previous poll.
    ///
    /// The first value after `new` or `forget` is only a baseline, so input from before that poll
    /// is not reported. `None` means the value is unknown and also clears the baseline. Values are
    /// compared for inequality only, so a counter that wraps still reports a change.
    fn changed(&mut self, value: Option<T>) -> bool {
        let changed = self.last.zip(value).is_some_and(|(last, now)| last != now);
        self.last = value;
        changed
    }

    /// Clears the baseline, for example while overlays are paused and input must be ignored.
    fn forget(&mut self) {
        self.last = None;
    }
}

/// The input state that the OS broker reports in one poll.
#[derive(Debug, Clone, Copy)]
struct InputSample {
    mouse_down_count: Option<u32>,
    escape_down: bool,
    cursor: Option<egui::Pos2>,
}

/// Finds clicks and Escape presses that go to other apps, between two polls.
struct OutsideInput {
    /// Mouse button presses anywhere on the screen, to close the popup after a click outside it.
    mouse_downs: PolledInput<u32>,
    /// The Escape key state, to close the popup when the key goes down.
    escape_key: PolledInput<bool>,
}

impl OutsideInput {
    fn new() -> Self {
        Self {
            mouse_downs: PolledInput::new(),
            escape_key: PolledInput::new(),
        }
    }

    /// Stores the input of one poll and tells whether the popup must close.
    ///
    /// `sample` is `None` while the overlays are paused: input then must not close a popup after
    /// the pause, so the baselines are cleared. The popup closes when one is open and Escape went
    /// down, or when a mouse button went down and `click_closes_popup` accepts the cursor position.
    fn closes_popup(
        &mut self,
        sample: Option<InputSample>,
        has_popup: bool,
        click_closes_popup: impl FnOnce(egui::Pos2) -> bool,
    ) -> bool {
        let Some(sample) = sample else {
            self.mouse_downs.forget();
            self.escape_key.forget();
            return false;
        };

        let clicked = self.mouse_downs.changed(sample.mouse_down_count);
        let escape_pressed =
            self.escape_key.changed(Some(sample.escape_down)) && sample.escape_down;

        has_popup && (escape_pressed || (clicked && sample.cursor.is_some_and(click_closes_popup)))
    }
}

/// Whether an overlay window that must be shown is hidden by macOS and must be ordered front
/// again: it was ordered out, it is on a Space that is not on screen, or WindowServer keeps it off
/// screen while AppKit reports it as shown.
fn must_order_front(must_show: bool, state: OnScreenState) -> bool {
    must_show && !(state.ordered_in && state.on_active_space && state.window_server_on_screen)
}

/// What to do with an overlay window after a check of its on-screen state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reshow {
    Nothing,
    /// Order the window front again. `log` is true only for the first check that finds the
    /// window hidden, so a window that stays hidden does not write a log line every second.
    OrderFront {
        log: bool,
    },
}

/// The overlay windows that a check found hidden by macOS, and not yet on screen again.
#[derive(Default)]
struct HiddenWindows {
    reported: HashSet<WindowId>,
}

impl HiddenWindows {
    /// Stores the result of one check of `window` and tells what to do with it.
    fn check(&mut self, window: WindowId, must_show: bool, state: OnScreenState) -> Reshow {
        if must_order_front(must_show, state) {
            Reshow::OrderFront {
                log: self.reported.insert(window),
            }
        } else {
            self.reported.remove(&window);
            Reshow::Nothing
        }
    }
}

struct WindowManagerApp {
    windows: Vec<Window>,
    render_state: RenderState,
    os_broker: Box<dyn OsBroker>,
    lint_text: LintText,
    last_config_poll: Instant,
    next_os_poll: Instant,
    repaints: RepaintSchedule,
    refresh_config: RefreshConfig,
    hovered_lint: Option<usize>,
    cursor_hittest_enabled: bool,
    /// Clicks and Escape presses outside the popup, which close it.
    outside_input: OutsideInput,
    /// Clicks on underlines that went to the app, which open the popup.
    underline_clicks: UnderlineClicks,
    /// Whether the OS broker reports the mouse events of other apps. Updated at each OS poll.
    passive_clicks: bool,
    occluded_windows: HashSet<WindowId>,
    /// Windows that macOS ordered out or left on another Space, which are ordered front again.
    hidden_windows: HiddenWindows,
    overlays_paused: bool,
    overlays_hidden: bool,
    /// The system appearance that the windows draw with, read on the event-loop thread.
    theme: egui::Theme,
    error: Option<Error>,
}

impl WindowManagerApp {
    /// Builds the mutable application state consumed by winit callbacks after `WindowManager` gives
    /// up direct control of the event loop.
    fn new(
        rects: Vec<ActionableLint>,
        os_broker: Box<dyn OsBroker>,
        callbacks: WindowManagerCallbacks,
    ) -> Self {
        Self {
            windows: Vec::new(),
            render_state: RenderState::new(
                rects,
                callbacks.ignore_lint,
                callbacks.add_to_dictionary,
                callbacks.disable_rule,
                callbacks.open_settings,
                callbacks.start_fix_all,
                callbacks.report_action,
            )
            .with_llm_only(callbacks.llm_only),
            os_broker,
            lint_text: callbacks.lint_text,
            last_config_poll: Instant::now(),
            next_os_poll: Instant::now(),
            repaints: RepaintSchedule::default(),
            refresh_config: callbacks.refresh_config,
            hovered_lint: None,
            cursor_hittest_enabled: false,
            outside_input: OutsideInput::new(),
            underline_clicks: UnderlineClicks::new(),
            passive_clicks: false,
            occluded_windows: HashSet::new(),
            hidden_windows: HiddenWindows::default(),
            overlays_paused: false,
            overlays_hidden: false,
            theme: egui::Theme::Light,
            error: None,
        }
    }

    /// Follows the system appearance while the app runs: when it changes, the windows switch to
    /// the matching egui style and popup palette and draw again.
    fn update_theme(&mut self) {
        let theme = system_theme();
        if theme == self.theme {
            return;
        }

        self.theme = theme;
        for window in &self.windows {
            window.set_theme(theme);
        }
        self.request_redraws();
    }

    /// Refreshes lint geometry from the OS broker inside the event loop so repaint requests happen on
    /// the same thread that owns the overlay windows.
    fn read_rect_updates(&mut self) {
        if let Some(lints) = self.os_broker.get_boxes(self.lint_text.as_mut())
            && self.render_state.set_lints(lints)
        {
            self.request_redraws();
        }
    }

    fn request_redraws(&self) {
        for window in &self.windows {
            if self.can_render_window(window.id()) {
                window.request_redraw();
            }
        }
    }

    /// Whether to suspend overlay OS reads and rendering because no overlay can be seen.
    /// Configuration synchronization remains active. An empty window list alone does not imply
    /// occlusion: windows may not have been created yet.
    fn should_pause_overlays(&self) -> bool {
        self.overlays_hidden
            || all_displays_asleep()
            || (!self.windows.is_empty()
                && self
                    .windows
                    .iter()
                    .all(|window| self.occluded_windows.contains(&window.id())))
    }

    /// Checks redraw eligibility using the pause state last refreshed in `about_to_wait` and the
    /// latest window occlusion events. Apply this both when requesting and consuming redraws:
    /// an already-queued redraw must not render an unavailable overlay.
    fn can_render_window(&self, window_id: WindowId) -> bool {
        !self.overlays_hidden
            && !self.overlays_paused
            && !self.occluded_windows.contains(&window_id)
    }

    fn update_overlay_visibility(&mut self) -> Result<(), Error> {
        let hidden = self.os_broker.should_hide_overlay();
        if hidden == self.overlays_hidden {
            return Ok(());
        }
        self.overlays_hidden = hidden;
        if hidden {
            self.repaints.deadlines.clear();
        }

        // Empty geometry also closes the popup. Do not resurrect an old selection or stale
        // highlights if the first accessibility read after restoring visibility fails.
        self.render_state.set_lints(Vec::new());
        self.hovered_lint = None;
        for window in &self.windows {
            // Restore visibility even if orderOut previously marked the window occluded. Waiting
            // for an unoccluded event before showing it would leave it permanently hidden.
            window.set_visible(!hidden);
            window.set_cursor_hittest(false)?;
        }
        self.cursor_hittest_enabled = false;
        Ok(())
    }

    fn refresh_config(&mut self) {
        (self.refresh_config)();
    }

    /// Orders front again each overlay window that must be shown but that macOS ordered out, left
    /// on another Space or keeps off screen, for example after the displays slept. Otherwise only a change of
    /// the highlighter's own hidden state shows the windows, so such a window would stay hidden
    /// until a restart.
    ///
    /// Nothing is shown while the overlays are hidden or all displays sleep. The occlusion events
    /// that follow the reorder let the window draw again.
    fn reshow_hidden_windows(&mut self) {
        let must_show = !self.overlays_hidden && !all_displays_asleep();
        for window in &self.windows {
            let state = window.on_screen_state();
            let Reshow::OrderFront { log } =
                self.hidden_windows.check(window.id(), must_show, state)
            else {
                continue;
            };
            if log {
                eprintln!(
                    "Ordering the overlay window of monitor {} front again: macOS hid it (ordered in: {}, on the active Space: {}, on screen in WindowServer: {})",
                    window
                        .monitor()
                        .name()
                        .unwrap_or_else(|| "without a name".to_string()),
                    state.ordered_in,
                    state.on_active_space,
                    state.window_server_on_screen
                );
            }
            window.set_visible(true);
        }
    }

    /// Matches the overlay windows to the monitors: creates a window for each monitor that has
    /// none, and moves a window back onto its monitor when macOS moved it to another display.
    ///
    /// macOS can leave sleeping displays out of the monitor list, so a highlighter that starts
    /// while the displays sleep (for example after an automatic restart) can start with no
    /// windows, and a monitor that was gone for a while can come back. Calling this again after
    /// the displays wake fixes both.
    ///
    /// Returns the errors of the windows that could not be created. Those monitors are tried
    /// again at the next call.
    fn sync_windows_with_monitors(&mut self, event_loop: &ActiveEventLoop) -> Vec<Error> {
        // Before the monitor query: no windows while the displays sleep (#3874), and fewer
        // queries while the display list can change.
        if all_displays_asleep() {
            return Vec::new();
        }
        // winit panics when a display disappears during the query (`expect("invalid display
        // ID")`). Skip this poll then; the panic hook has written the place to the log.
        let Ok(available) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            event_loop.available_monitors().collect::<Vec<_>>()
        })) else {
            return Vec::new();
        };

        // An empty snapshot can be transient during wake. With a nonempty snapshot, remove
        // windows whose display disappeared before selecting popup owners or creating windows.
        // macOS can move such a window onto a remaining display, overlapping its live overlay:
        // one context then paints the popup while the other receives every native click.
        if available.is_empty() {
            return Vec::new();
        }
        let assigned = self
            .windows
            .iter()
            .map(|window| window.monitor().clone())
            .collect::<Vec<_>>();
        let retired = obsolete_window_indices(&available, &assigned)
            .into_iter()
            .map(|index| self.windows[index].id())
            .collect::<Vec<_>>();
        if !retired.is_empty() {
            self.render_state.dismiss_popup();
            self.underline_clicks.forget();
            self.windows
                .retain(|window| !retired.contains(&window.id()));
            for id in retired {
                self.occluded_windows.remove(&id);
                self.repaints.cancel(id);
                eprintln!(
                    "Retired overlay {id:?}: its monitor disappeared or already has an overlay"
                );
            }
            self.request_redraws();
        }

        for window in &self.windows {
            let current = window.current_monitor();
            if must_move_back(current.as_ref(), window.monitor(), &available) {
                window.move_to_monitor();
                eprintln!("Moved an overlay window back onto its monitor");
            }
        }

        let covered = self
            .windows
            .iter()
            .map(|window| window.monitor().clone())
            .collect::<Vec<_>>();
        let mut errors = Vec::new();
        for monitor in monitors_without_window(&available, &covered) {
            match self.new_window(event_loop, monitor) {
                Ok(window) => {
                    self.windows.push(window);
                    eprintln!(
                        "Created an overlay window for a monitor; {} windows now",
                        self.windows.len()
                    );
                }
                Err(error) => errors.push(error),
            }
        }

        errors
    }

    fn new_window(
        &self,
        event_loop: &ActiveEventLoop,
        monitor: winit::monitor::MonitorHandle,
    ) -> Result<Window, Error> {
        let window = pollster::block_on(Window::new(
            event_loop,
            monitor,
            !self.overlays_hidden,
            self.theme,
        ))?;
        window.set_cursor_hittest(self.cursor_hittest_enabled)?;
        Ok(window)
    }

    /// Toggles native click-through behavior based on the cursor's current interactive Harper target,
    /// keeping editor clicks from being swallowed when the pointer is outside highlights and popups.
    /// With passive clicks only the popup takes the mouse, so clicks on underlines reach the app.
    fn update_cursor_hittest(&mut self, event_loop: &ActiveEventLoop) {
        let Some(cursor_pos) = self.os_broker.cursor_position() else {
            return;
        };

        let hit_target = self.render_state.hit_target_at_pos(cursor_pos);

        self.hovered_lint = match hit_target {
            HitTarget::Lint(index) | HitTarget::Proofreading(index) => Some(index),
            HitTarget::Popup | HitTarget::None => None,
        };

        let should_enable_hittest = takes_mouse(hit_target, self.passive_clicks);

        if self.cursor_hittest_enabled == should_enable_hittest {
            return;
        }

        for window in &self.windows {
            if let Err(error) = window.set_cursor_hittest(should_enable_hittest) {
                self.error = Some(error);
                event_loop.exit();
                return;
            }
        }

        self.cursor_hittest_enabled = should_enable_hittest;
    }

    /// Closes the popup after a click outside it or when Escape goes down. With passive clicks,
    /// also opens the popup of an underline after a single click on it.
    ///
    /// Outside the popup, and with passive clicks also over the lints, the overlay is
    /// click-through, so the click goes to the app under it and the window gets no event. The
    /// broker reports the click passively instead. Clicks on the popup are left to egui, and
    /// without passive clicks the clicks on lints are left to `select_hit_lint`.
    ///
    /// Call it at every OS poll, also while the overlays are paused, so that a pause clears the
    /// baselines.
    fn close_popup_on_outside_input(&mut self) {
        // Also while paused, so that old events do not wait in the queue.
        let mouse_events = self.os_broker.take_mouse_events();
        self.passive_clicks = mouse_events.is_some();
        if self.overlays_paused {
            self.underline_clicks.forget();
        } else {
            for event in mouse_events.into_iter().flatten() {
                self.handle_mouse_event(event);
            }
        }

        let sample = (!self.overlays_paused).then(|| InputSample {
            // The observed events already close the popup on a click, with the exact position.
            mouse_down_count: if self.passive_clicks {
                None
            } else {
                self.os_broker.mouse_down_count()
            },
            escape_down: self.os_broker.is_escape_key_down(),
            cursor: self.os_broker.cursor_position(),
        });
        let render_state = &self.render_state;
        let close = self
            .outside_input
            .closes_popup(sample, render_state.has_popup(), |pos| {
                render_state.click_closes_popup(pos)
            });
        if close {
            eprintln!("Popup closed by a click outside or by Escape");
            self.render_state.dismiss_popup();
            self.request_redraws();
        }
    }

    /// Applies one mouse event that went to another app: a press closes the popup, and a single
    /// click on an underline opens its popup.
    fn handle_mouse_event(&mut self, event: MouseEvent) {
        if matches!(
            event.kind,
            MouseEventKind::LeftDown | MouseEventKind::LeftUp
        ) {
            self.render_state.record_preview_input(
                "passive_monitor", event.kind == MouseEventKind::LeftDown, Some(event.position),
                serde_json::json!({"click_count": event.click_count, "control_down": event.control_down}),
            );
        }
        let view = PopupView {
            hit: self.render_state.hit_target_at_pos(event.position),
            popup_lint: self.render_state.popup_lint(),
        };
        match self.underline_clicks.handle(event, view) {
            ClickEffect::Nothing => return,
            ClickEffect::ClosePopup => {
                eprintln!("Popup closed by a click outside");
                self.render_state.dismiss_popup();
            }
            ClickEffect::OpenPopup(index) => self.render_state.set_highlighted_lint(Some(index)),
        }
        self.request_redraws();
    }

    /// Opens or replaces the popup only when the actual click target is a lint, leaving popup clicks
    /// for egui controls such as the close button.
    ///
    /// With passive clicks, a press that the overlay took outside the popup also closes the
    /// popup. Hit-testing changes only at an OS poll, so the overlay can still take a click just
    /// after the cursor left the popup, and the monitor does not see that click.
    fn handle_overlay_press(&mut self, left_button: bool) {
        let Some(cursor_pos) = self.os_broker.cursor_position() else {
            return;
        };

        match overlay_press(
            self.render_state.hit_target_at_pos(cursor_pos),
            left_button,
            self.passive_clicks,
            self.render_state.click_closes_popup(cursor_pos),
        ) {
            OverlayPress::Nothing => return,
            OverlayPress::SelectLint(index) => {
                self.render_state.set_highlighted_lint(Some(index));
            }
            OverlayPress::ClosePopup => {
                eprintln!("Popup closed by a click outside");
                self.render_state.dismiss_popup();
            }
        }
        self.request_redraws();
    }
}

impl ApplicationHandler for WindowManagerApp {
    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if let Err(error) = self.update_overlay_visibility() {
            self.error = Some(error);
            event_loop.exit();
            return;
        }

        let now = Instant::now();
        if now.duration_since(self.last_config_poll) >= CONFIG_POLL_INTERVAL {
            self.refresh_config();
            // `ThemeChanged` reports most appearance changes at once; this poll is the fallback.
            self.update_theme();
            // A monitor that was connected, or that woke up, after the start needs a window.
            // A failed window does not stop the other overlays: it is tried again next time.
            for error in self.sync_windows_with_monitors(event_loop) {
                eprintln!("Cannot create an overlay window, trying again later: {error}");
            }
            self.reshow_hidden_windows();
            self.last_config_poll = Instant::now();
        }

        if now >= self.next_os_poll {
            // Rendering while displays sleep can rapidly accumulate Metal drawables (#3874).
            // Pause OS reads and repaint deadlines, but keep configuration synchronization alive.
            let was_paused = self.overlays_paused;
            self.overlays_paused = self.should_pause_overlays();
            // Before the lint read: a changed lint display clears the popup bounds until the next
            // frame, and the click would be lost. Before the hit test, so a closed popup no longer
            // catches the cursor.
            self.close_popup_on_outside_input();
            let interval = if self.overlays_paused {
                self.repaints.deadlines.clear();
                OVERLAY_RESUME_CHECK_INTERVAL
            } else {
                self.read_rect_updates();
                if self.render_state.poll_fix_all() {
                    self.request_redraws();
                }
                self.update_cursor_hittest(event_loop);
                if was_paused {
                    // The pause ends when the displays wake: do not wait for the config poll.
                    self.reshow_hidden_windows();
                    self.request_redraws();
                }
                OS_POLL_INTERVAL
            };
            // Schedule after the work finishes: slow accessibility reads must not create a busy loop.
            self.next_os_poll = Instant::now() + interval;
        }

        let now = Instant::now();
        for window in &self.windows {
            if self.can_render_window(window.id()) && self.repaints.take_due(window.id(), now) {
                window.request_redraw();
            }
        }

        let mut wake_at = self
            .next_os_poll
            .min(self.last_config_poll + CONFIG_POLL_INTERVAL);
        if let Some(repaint_at) = self.repaints.next_deadline() {
            wake_at = wake_at.min(repaint_at);
        }
        event_loop.set_control_flow(ControlFlow::WaitUntil(wake_at));
    }

    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if !self.windows.is_empty() {
            return;
        }

        // Check before creating windows so overlays start hidden when the OS requires it.
        if let Err(error) = self.update_overlay_visibility() {
            self.error = Some(error);
            event_loop.exit();
            return;
        }

        self.theme = system_theme();
        let errors = self.sync_windows_with_monitors(event_loop);
        if start_failed(self.windows.len(), errors.len()) {
            self.error = errors.into_iter().next();
            event_loop.exit();
            return;
        }
        for error in errors {
            eprintln!("Cannot create an overlay window, trying again later: {error}");
        }
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        window_id: WindowId,
        event: WindowEvent,
    ) {
        if matches!(
            &event,
            WindowEvent::Resized(_)
                | WindowEvent::Moved(_)
                | WindowEvent::ScaleFactorChanged { .. }
        ) {
            // Old screen-space bounds must not intercept input before the new owner frame.
            self.render_state.invalidate_popup_bounds();
            self.request_redraws();
        }

        if let WindowEvent::Occluded(occluded) = &event {
            if *occluded {
                self.occluded_windows.insert(window_id);
                self.repaints.cancel(window_id);
            } else {
                self.occluded_windows.remove(&window_id);
                self.repaints
                    .request(window_id, Instant::now(), Duration::ZERO);
            }
            self.next_os_poll = Instant::now();
        }

        if matches!(&event, WindowEvent::ThemeChanged(_)) {
            self.update_theme();
        }

        // Ignore queued redraws while paused: no GPU work or new animation deadlines should
        // be created for an overlay that cannot be presented (#3874).
        if matches!(&event, WindowEvent::RedrawRequested) && !self.can_render_window(window_id) {
            return;
        }

        let overlay_pressed = match &event {
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                button,
                ..
            } => Some(*button == MouseButton::Left),
            _ => None,
        };
        let should_render = matches!(&event, WindowEvent::RedrawRequested);
        let screen_rects = if should_render {
            self.windows.iter().map(Window::screen_rect).collect()
        } else {
            Vec::new()
        };

        let input_cursor = matches!(&event, WindowEvent::MouseInput { .. })
            .then(|| self.os_broker.cursor_position())
            .flatten();
        let mut input_routing = None;
        let mut input_window_rect = None;
        if let Some((index, window)) = self
            .windows
            .iter_mut()
            .enumerate()
            .find(|(_, window)| window.id() == window_id)
        {
            if !self.overlays_hidden
                || matches!(
                    &event,
                    WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. }
                )
            {
                input_routing = Some(window.handle_event(&event, input_cursor));
            }

            if matches!(
                &event,
                WindowEvent::MouseInput {
                    button: MouseButton::Left,
                    ..
                }
            ) {
                input_window_rect = Some(window.screen_rect());
            }

            if should_render {
                self.repaints.cancel(window_id);
                let repaint_delay = window.render(&mut self.render_state, &screen_rects, index);
                self.repaints
                    .request(window_id, Instant::now(), repaint_delay);
            }
        }

        if let WindowEvent::MouseInput {
            state,
            button: MouseButton::Left,
            ..
        } = &event
        {
            self.render_state.record_preview_input(
                "native_overlay",
                *state == ElementState::Pressed,
                input_cursor,
                serde_json::json!({
                    "window": format!("{window_id:?}"),
                    "window_rect": input_window_rect.map(crate::preview_diagnostics::rect),
                    "egui_consumed": input_routing.as_ref().map(|routing| routing.consumed),
                    "adapter": input_routing,
                    "hidden": self.overlays_hidden, "paused": self.overlays_paused,
                    "cursor_hittest": self.cursor_hittest_enabled,
                    "occluded": self.occluded_windows.contains(&window_id),
                    "render_allowed": self.can_render_window(window_id),
                    "windows": self.windows.iter().map(|window| serde_json::json!({
                        "id": format!("{:?}", window.id()), "rect": crate::preview_diagnostics::rect(window.screen_rect()),
                    })).collect::<Vec<_>>(),
                }),
            );
        }

        if let Some(left_button) = overlay_pressed
            && !self.overlays_hidden
            && !self.overlays_paused
        {
            self.handle_overlay_press(left_button);
        }

        if matches!(&event, WindowEvent::CloseRequested) {
            event_loop.exit();
        }
    }
}

/// The monitors in `available` that have no overlay window yet. Call it only while a display is
/// awake: macOS can report an incomplete list while the displays sleep.
fn monitors_without_window<M: PartialEq + Clone>(available: &[M], covered: &[M]) -> Vec<M> {
    available
        .iter()
        .filter(|monitor| !covered.contains(monitor))
        .cloned()
        .collect()
}

/// Windows for absent displays must not stay on another display or take its popup input.
/// Also retire duplicate assignments, leaving exactly one window per connected monitor.
fn obsolete_window_indices<M: PartialEq>(available: &[M], assigned: &[M]) -> Vec<usize> {
    assigned
        .iter()
        .enumerate()
        .filter_map(|(index, monitor)| {
            (!available.contains(monitor) || assigned[..index].contains(monitor)).then_some(index)
        })
        .collect()
}

/// Whether a window must move back onto its `target` monitor: the monitor is in the list again,
/// but the window is on another display, for example because macOS moved it there while the
/// monitor was gone. An unknown current monitor is left alone.
fn must_move_back<M: PartialEq>(current: Option<&M>, target: &M, available: &[M]) -> bool {
    available.contains(target) && current.is_some_and(|current| current != target)
}

/// Whether the highlighter must stop at start: no window exists and creating one failed. With at
/// least one window, or with no monitor to cover yet (displays asleep), it keeps running and
/// tries the missing windows again at the next poll.
fn start_failed(windows: usize, failures: usize) -> bool {
    windows == 0 && failures > 0
}

/// Whether macOS reports no awake, drawable displays. Sleeping displays may disappear from the
/// active list, so an empty list also pauses rendering. On query failure, leave rendering enabled
/// rather than indefinitely hiding highlights.
#[cfg(target_os = "macos")]
fn all_displays_asleep() -> bool {
    use core_graphics::display::CGDisplay;

    CGDisplay::active_displays()
        .map(|displays| {
            displays
                .into_iter()
                .all(|id| CGDisplay::new(id).is_asleep())
        })
        .unwrap_or(false)
}

#[cfg(not(target_os = "macos"))]
fn all_displays_asleep() -> bool {
    false
}

/// Gets the theme of the system appearance.
#[cfg(target_os = "macos")]
fn system_theme() -> egui::Theme {
    crate::mac_broker::system_theme()
}

/// Other platforms do not report their appearance yet, so the popup stays light there.
#[cfg(not(target_os = "macos"))]
fn system_theme() -> egui::Theme {
    egui::Theme::Light
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disconnected_monitor_window_is_retired_before_its_replacement_takes_input() {
        // Two original displays, followed by a newly connected third display. macOS moves
        // the absent second display's overlay over a live window; retire that old context.
        assert_eq!(obsolete_window_indices(&[1, 3], &[1, 2, 3]), vec![1]);
        assert_eq!(obsolete_window_indices(&[3], &[1, 2, 3]), vec![0, 1]);
        assert!(obsolete_window_indices(&[1, 2], &[1, 2]).is_empty());
    }

    #[test]
    fn reconnecting_a_monitor_creates_one_overlay_instead_of_an_overlapping_old_window() {
        let assigned = [1, 2];
        let available = [1, 3];
        let retired = obsolete_window_indices(&available, &assigned);
        let kept = assigned
            .into_iter()
            .enumerate()
            .filter_map(|(index, monitor)| (!retired.contains(&index)).then_some(monitor))
            .collect::<Vec<_>>();
        assert_eq!(kept, vec![1]);
        assert_eq!(monitors_without_window(&available, &kept), vec![3]);
        assert_eq!(obsolete_window_indices(&[1, 3], &[1, 3, 3]), vec![2]);
    }

    #[test]
    fn startup_creates_a_window_for_each_monitor() {
        assert_eq!(monitors_without_window(&[1, 2], &[]), vec![1, 2]);
    }

    #[test]
    fn monitor_that_appears_later_gets_a_window() {
        // Started while the displays slept: no monitor, no window. After the wake both
        // monitors are back, and an external monitor connected later is added too.
        assert_eq!(monitors_without_window::<u32>(&[], &[]), Vec::<u32>::new());
        assert_eq!(monitors_without_window(&[1, 2], &[]), vec![1, 2]);
        assert_eq!(monitors_without_window(&[1, 2, 3], &[1, 2]), vec![3]);
    }

    #[test]
    fn covered_monitors_get_no_second_window() {
        assert!(monitors_without_window(&[1, 2], &[2, 1]).is_empty());
        // A window stays when its monitor leaves the list for a while.
        assert!(monitors_without_window(&[1], &[1, 2]).is_empty());
    }

    #[test]
    fn window_moves_back_when_its_monitor_returns() {
        // macOS moved the window of monitor 2 to monitor 1 while monitor 2 was gone.
        assert!(!must_move_back(Some(&1), &2, &[1]));
        assert!(must_move_back(Some(&1), &2, &[1, 2]));
    }

    #[test]
    fn window_on_its_own_monitor_stays() {
        assert!(!must_move_back(Some(&2), &2, &[1, 2]));
        assert!(!must_move_back(None, &2, &[1, 2]));
    }

    #[test]
    fn start_stops_only_when_no_window_could_be_made() {
        assert!(start_failed(0, 1));
        assert!(!start_failed(1, 1));
        // Displays asleep at start: no monitor, no error. The poll makes the windows later.
        assert!(!start_failed(0, 0));
    }

    const SHOWN: OnScreenState = OnScreenState {
        ordered_in: true,
        on_active_space: true,
        window_server_on_screen: true,
    };
    const ORDERED_OUT: OnScreenState = OnScreenState {
        ordered_in: false,
        on_active_space: true,
        window_server_on_screen: false,
    };
    const OTHER_SPACE: OnScreenState = OnScreenState {
        ordered_in: true,
        on_active_space: false,
        window_server_on_screen: false,
    };
    /// AppKit reports the window as shown, but WindowServer keeps it off screen.
    const OFF_SCREEN_IN_WINDOW_SERVER: OnScreenState = OnScreenState {
        ordered_in: true,
        on_active_space: true,
        window_server_on_screen: false,
    };

    #[test]
    fn hidden_window_is_ordered_front_when_it_must_show() {
        assert!(must_order_front(true, ORDERED_OUT));
        assert!(must_order_front(true, OTHER_SPACE));
        assert!(must_order_front(
            true,
            OnScreenState {
                ordered_in: false,
                on_active_space: false,
                window_server_on_screen: false,
            }
        ));
    }

    #[test]
    fn window_that_window_server_keeps_off_screen_is_ordered_front() {
        assert!(must_order_front(true, OFF_SCREEN_IN_WINDOW_SERVER));
        assert!(!must_order_front(false, OFF_SCREEN_IN_WINDOW_SERVER));
    }

    #[test]
    fn window_server_state_alone_does_not_hide_an_ordered_out_window() {
        // An ordered-out window that WindowServer still reports for a moment is hidden too.
        assert!(must_order_front(
            true,
            OnScreenState {
                ordered_in: false,
                on_active_space: true,
                window_server_on_screen: true,
            }
        ));
    }

    #[test]
    fn shown_window_is_left_alone() {
        assert!(!must_order_front(true, SHOWN));
    }

    #[test]
    fn window_that_must_stay_hidden_is_left_alone() {
        // The highlighter hid the overlays itself, or all displays sleep.
        assert!(!must_order_front(false, ORDERED_OUT));
        assert!(!must_order_front(false, OTHER_SPACE));
        assert!(!must_order_front(false, SHOWN));
    }

    #[test]
    fn window_server_off_screen_window_is_logged_once() {
        let mut hidden = HiddenWindows::default();
        let window = WindowId::from(1);
        assert_eq!(
            hidden.check(window, true, OFF_SCREEN_IN_WINDOW_SERVER),
            Reshow::OrderFront { log: true }
        );
        assert_eq!(
            hidden.check(window, true, OFF_SCREEN_IN_WINDOW_SERVER),
            Reshow::OrderFront { log: false }
        );
        assert_eq!(hidden.check(window, true, SHOWN), Reshow::Nothing);
    }

    #[test]
    fn window_that_stays_hidden_is_logged_once() {
        let mut hidden = HiddenWindows::default();
        let window = WindowId::from(1);
        assert_eq!(
            hidden.check(window, true, ORDERED_OUT),
            Reshow::OrderFront { log: true }
        );
        // The reorder did not help yet: try again each second, but without a new log line.
        assert_eq!(
            hidden.check(window, true, ORDERED_OUT),
            Reshow::OrderFront { log: false }
        );
        assert_eq!(
            hidden.check(window, true, OTHER_SPACE),
            Reshow::OrderFront { log: false }
        );
    }

    #[test]
    fn window_hidden_again_after_it_showed_is_logged_again() {
        let mut hidden = HiddenWindows::default();
        let window = WindowId::from(1);
        hidden.check(window, true, ORDERED_OUT);
        assert_eq!(hidden.check(window, true, SHOWN), Reshow::Nothing);
        assert_eq!(
            hidden.check(window, true, ORDERED_OUT),
            Reshow::OrderFront { log: true }
        );
    }

    #[test]
    fn each_window_is_logged_separately() {
        let mut hidden = HiddenWindows::default();
        let built_in = WindowId::from(1);
        let external = WindowId::from(2);
        assert_eq!(hidden.check(built_in, true, SHOWN), Reshow::Nothing);
        assert_eq!(
            hidden.check(external, true, ORDERED_OUT),
            Reshow::OrderFront { log: true }
        );
        assert_eq!(
            hidden.check(built_in, true, ORDERED_OUT),
            Reshow::OrderFront { log: true }
        );
    }

    #[test]
    fn hidden_overlays_reset_the_log_state() {
        let mut hidden = HiddenWindows::default();
        let window = WindowId::from(1);
        hidden.check(window, true, ORDERED_OUT);
        // The highlighter hides the overlays itself: nothing to do, and the next hide by macOS
        // after they show again gets its own log line.
        assert_eq!(hidden.check(window, false, ORDERED_OUT), Reshow::Nothing);
        assert_eq!(
            hidden.check(window, true, ORDERED_OUT),
            Reshow::OrderFront { log: true }
        );
    }

    #[test]
    fn first_polled_value_is_only_a_baseline() {
        let mut clicks = PolledInput::new();
        assert!(!clicks.changed(Some(7_u32)));
        assert!(!clicks.changed(Some(7)));
        assert!(clicks.changed(Some(8)));
        assert!(!clicks.changed(Some(8)));
    }

    #[test]
    fn several_clicks_between_polls_are_one_change() {
        let mut clicks = PolledInput::new();
        clicks.changed(Some(10_u32));
        assert!(clicks.changed(Some(13)));
        assert!(!clicks.changed(Some(13)));
    }

    #[test]
    fn wrapped_click_count_is_a_change() {
        let mut clicks = PolledInput::new();
        clicks.changed(Some(u32::MAX));
        assert!(clicks.changed(Some(u32::MAX.wrapping_add(1))));
    }

    #[test]
    fn forgotten_or_unknown_baseline_ignores_earlier_input() {
        let mut clicks = PolledInput::new();
        clicks.changed(Some(1_u32));
        clicks.forget();
        assert!(!clicks.changed(Some(5)));
        assert!(clicks.changed(Some(6)));

        assert!(!clicks.changed(None));
        assert!(!clicks.changed(Some(9)));
        assert!(clicks.changed(Some(10)));
    }

    #[test]
    fn unsupported_platform_never_reports_a_change() {
        let mut clicks = PolledInput::<u32>::new();
        for _ in 0..3 {
            assert!(!clicks.changed(None));
        }
    }

    #[test]
    fn key_state_change_reports_press_and_release() {
        let mut escape = PolledInput::new();
        assert!(!escape.changed(Some(true)), "a held key is no new press");
        assert!(escape.changed(Some(false)));
        assert!(escape.changed(Some(true)));
        assert!(!escape.changed(Some(true)));
    }

    const CURSOR: egui::Pos2 = egui::pos2(10.0, 20.0);

    fn sample(mouse_down_count: u32, escape_down: bool) -> Option<InputSample> {
        Some(InputSample {
            mouse_down_count: Some(mouse_down_count),
            escape_down,
            cursor: Some(CURSOR),
        })
    }

    /// An input tracker after one poll, so that the next poll can report a change.
    fn outside_input() -> OutsideInput {
        let mut input = OutsideInput::new();
        assert!(!input.closes_popup(sample(0, false), true, |_| true));
        input
    }

    #[test]
    fn click_outside_closes_popup_at_cursor_position() {
        let mut input = outside_input();
        let mut checked = None;
        assert!(input.closes_popup(sample(1, false), true, |pos| {
            checked = Some(pos);
            true
        }));
        assert_eq!(checked, Some(CURSOR));
    }

    #[test]
    fn click_on_popup_or_lint_keeps_popup() {
        let mut input = outside_input();
        assert!(!input.closes_popup(sample(1, false), true, |_| false));
    }

    #[test]
    fn click_at_unknown_cursor_position_keeps_popup() {
        let mut input = outside_input();
        let unknown_cursor = Some(InputSample {
            cursor: None,
            ..sample(1, false).unwrap()
        });
        assert!(!input.closes_popup(unknown_cursor, true, |_| true));
    }

    #[test]
    fn no_click_keeps_popup() {
        let mut input = outside_input();
        assert!(!input.closes_popup(sample(0, false), true, |_| true));
    }

    #[test]
    fn input_without_popup_closes_nothing() {
        let mut input = outside_input();
        assert!(!input.closes_popup(sample(1, true), false, |_| true));
        // The input became the baseline, so it does not close a popup that opens later.
        assert!(!input.closes_popup(sample(1, true), true, |_| true));
    }

    #[test]
    fn escape_press_closes_popup_but_release_does_not() {
        let mut input = outside_input();
        assert!(input.closes_popup(sample(0, true), true, |_| false));
        assert!(!input.closes_popup(sample(0, true), true, |_| false));
        assert!(!input.closes_popup(sample(0, false), true, |_| false));
    }

    #[test]
    fn input_during_pause_is_ignored_after_it() {
        let mut input = outside_input();
        assert!(!input.closes_popup(None, true, |_| true));
        // The click and the Escape press happened during the pause.
        assert!(!input.closes_popup(sample(1, true), true, |_| true));
        assert!(input.closes_popup(sample(2, true), true, |_| true));
    }

    #[test]
    fn idle_schedule_has_no_deadline() {
        let mut schedule = RepaintSchedule::default();
        let now = Instant::now();
        let window = WindowId::from(1);
        schedule.request(window, now, Duration::MAX);
        assert_eq!(schedule.next_deadline(), None);
        assert!(!schedule.take_due(window, now));
    }

    #[test]
    fn deadline_is_consumed_once_when_due() {
        let mut schedule = RepaintSchedule::default();
        let now = Instant::now();
        let window = WindowId::from(1);
        let deadline = now + OS_POLL_INTERVAL;
        schedule.request(window, now, OS_POLL_INTERVAL);
        assert_eq!(schedule.next_deadline(), Some(deadline));
        assert!(!schedule.take_due(window, now));
        assert!(schedule.take_due(window, deadline));
        assert!(!schedule.take_due(window, deadline));
        assert_eq!(schedule.next_deadline(), None);
    }

    #[test]
    fn immediate_repaint_does_not_persist() {
        let mut schedule = RepaintSchedule::default();
        let now = Instant::now();
        let window = WindowId::from(1);
        schedule.request(window, now, Duration::ZERO);
        assert!(schedule.take_due(window, now));
        assert_eq!(schedule.next_deadline(), None);
    }

    #[test]
    fn earliest_request_wins_without_losing_other_windows() {
        let mut schedule = RepaintSchedule::default();
        let now = Instant::now();
        let first = WindowId::from(1);
        let second = WindowId::from(2);
        schedule.request(first, now, Duration::from_millis(30));
        schedule.request(first, now, Duration::from_millis(10));
        schedule.request(first, now, Duration::from_millis(50));
        schedule.request(first, now, Duration::MAX);
        schedule.request(second, now, Duration::from_millis(20));
        assert_eq!(
            schedule.next_deadline(),
            Some(now + Duration::from_millis(10))
        );
        assert!(schedule.take_due(first, now + Duration::from_millis(10)));
        assert!(!schedule.take_due(second, now + Duration::from_millis(10)));
        assert_eq!(
            schedule.next_deadline(),
            Some(now + Duration::from_millis(20))
        );
    }

    #[test]
    fn input_redraw_can_replace_an_old_animation_deadline() {
        let mut schedule = RepaintSchedule::default();
        let now = Instant::now();
        let window = WindowId::from(1);
        schedule.request(window, now, OS_POLL_INTERVAL);
        // An input-triggered frame was rendered before its scheduled deadline and is now idle.
        schedule.cancel(window);
        schedule.request(window, now, Duration::MAX);
        assert_eq!(schedule.next_deadline(), None);
    }

    #[test]
    fn occlusion_cancels_only_that_windows_repaint() {
        let mut schedule = RepaintSchedule::default();
        let now = Instant::now();
        let hidden = WindowId::from(1);
        let visible = WindowId::from(2);
        schedule.request(hidden, now, Duration::ZERO);
        schedule.request(visible, now, OS_POLL_INTERVAL);
        schedule.cancel(hidden);
        assert!(!schedule.take_due(hidden, now));
        assert_eq!(schedule.next_deadline(), Some(now + OS_POLL_INTERVAL));
        assert!(schedule.take_due(visible, now + OS_POLL_INTERVAL));
    }
}
