mod error;
mod fonts;
mod pointer_input;
mod render_state;
mod underline_clicks;
mod window;
mod window_manager;

use std::collections::BTreeMap;

pub use error::Error;
use window_manager::{WindowManager, WindowManagerCallbacks};

use harper_core::{Document, linting::Lint};

use crate::fix_all::{LineEdit, LlmOnlyEdits, VisibleLint};
use crate::os_broker::{LintText, OsBroker};
use crate::rect::ActionableLint;
use crate::suggestion_log::UserAction;

type IgnoreLint = Box<dyn FnMut(&Lint, &Document)>;
type AddToDictionary = Box<dyn FnMut(&str)>;
type DisableRule = Box<dyn FnMut(&str)>;
type RefreshConfig = Box<dyn FnMut()>;
type OpenSettings = Box<dyn FnMut()>;
/// PROTOTYPE: starts "Fix all" for a text and its visible lints.
type StartFixAll = Box<dyn FnMut(&str, Vec<VisibleLint>) -> PendingFixAll>;
/// PROTOTYPE: one "Fix all" request. Returns the edits when they are ready, or `None` while it
/// waits for the LLM. Call it again until it returns the edits.
pub type PendingFixAll = Box<dyn FnMut() -> Option<Vec<LineEdit>>>;
/// PROTOTYPE: reports a popup action to the suggestion log.
type ReportAction = Box<dyn FnMut(&UserAction)>;
/// PROTOTYPE: one preview of the popup in the LLM-only mode. Returns the edits when they
/// changed since the last call, or `None`. The first call always returns the edits.
pub type PendingLlmOnlyPreview = Box<dyn FnMut() -> Option<LlmOnlyEdits>>;
/// PROTOTYPE: starts the preview of all LLM fixes for a text and its visible lints.
type StartLlmOnlyPreview = Box<dyn FnMut(&str, Vec<VisibleLint>) -> PendingLlmOnlyPreview>;

/// PROTOTYPE: the hooks of the LLM-only mode (see [`crate::llm_only`]).
pub struct LlmOnlyHooks {
    /// Whether the highlighter is in the LLM-only mode now.
    pub is_active: Box<dyn Fn() -> bool>,
    pub start_preview: StartLlmOnlyPreview,
}

impl LlmOnlyHooks {
    /// Hooks for a highlighter that is never in the LLM-only mode.
    pub fn inactive() -> Self {
        Self {
            is_active: Box::new(|| false),
            start_preview: Box::new(|_, _| Box::new(|| Some(LlmOnlyEdits::default()))),
        }
    }
}

/// Public entry point for the screen highlighter system.
///
/// `Highlighter` delegates native window/event-loop work to the window manager. Keeping this as the
/// top-level type gives future callers one place to configure or update highlighter state without
/// depending on the windowing implementation.
pub struct Highlighter {
    window_manager: WindowManager,
}

impl Highlighter {
    // PROTOTYPE: `start_fix_all`, `report_action` and `llm_only` are the eighth to the tenth
    // arguments. Group the callbacks in one struct before merging.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        os_broker: impl OsBroker + 'static,
        lint_text: impl FnMut(&str) -> BTreeMap<String, Vec<Lint>> + 'static,
        ignore_lint: impl FnMut(&Lint, &Document) + 'static,
        add_to_dictionary: impl FnMut(&str) + 'static,
        disable_rule: impl FnMut(&str) + 'static,
        refresh_config: impl FnMut() + 'static,
        open_settings: impl FnMut() + 'static,
        start_fix_all: impl FnMut(&str, Vec<VisibleLint>) -> PendingFixAll + 'static,
        report_action: impl FnMut(&UserAction) + 'static,
        llm_only: LlmOnlyHooks,
    ) -> Result<Self, Error> {
        let lint_text: LintText = Box::new(lint_text);
        let ignore_lint: IgnoreLint = Box::new(ignore_lint);
        let add_to_dictionary: AddToDictionary = Box::new(add_to_dictionary);
        let disable_rule: DisableRule = Box::new(disable_rule);
        let refresh_config: RefreshConfig = Box::new(refresh_config);
        let open_settings: OpenSettings = Box::new(open_settings);
        let start_fix_all: StartFixAll = Box::new(start_fix_all);
        let report_action: ReportAction = Box::new(report_action);

        Ok(Self {
            window_manager: WindowManager::new(
                Box::new(os_broker),
                WindowManagerCallbacks {
                    lint_text,
                    ignore_lint,
                    add_to_dictionary,
                    disable_rule,
                    refresh_config,
                    open_settings,
                    start_fix_all,
                    report_action,
                    llm_only,
                },
            )?,
        })
    }

    pub fn run_window_for_each_monitor(self) -> Result<(), Error> {
        self.window_manager.run_window_for_each_monitor()
    }

    pub fn set_rects(&mut self, rects: Vec<ActionableLint>) {
        self.window_manager.set_rects(rects);
    }
}
