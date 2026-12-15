mod draw_highlight;
mod fix_all_preview;
mod palette;
mod popup_layout;
mod render_lint_card;
mod tips;

use std::time::Instant;

use egui_commonmark::CommonMarkCache;
use harper_core::{Document, linting::LintKind};

use self::{
    draw_highlight::draw_highlight,
    fix_all_preview::{PreviewAction, PreviewLayout, preview_rect, render_fix_all_preview},
    popup_layout::{PopupLayout, approach},
    render_lint_card::{
        FIRST_ROW_OFFSET, FixAllRow, LintCardAction, TipLayout, popup_layout_for_lint,
        render_lint_card, row_count, sidebar_target,
    },
};
use super::{
    AddToDictionary, DisableRule, IgnoreLint, LlmOnlyHooks, OpenSettings, PendingFixAll,
    PendingLlmOnlyPreview, ReportAction, StartFixAll,
};
use crate::{
    fix_all::{LineEdit, PreviewPart, VisibleLint, preview},
    lint_kind_color::lint_kind_color,
    llm_only::{PopupActions, checking_label, popup_actions},
    rect::{ActionableLint, Rect},
    suggestion_log::{FixAllResult, UserAction},
};

/// A lint marker, popup, or empty overlay region found during cursor hit-testing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HitTarget {
    Lint(usize),
    /// A button, which consumes its click instead of moving the underlying editor's caret.
    Proofreading(usize),
    Popup,
    None,
}

/// Stores highlighter-specific drawing state and renders it into an egui frame.
///
/// `Window` owns the native window and GPU plumbing; `RenderState` owns the content we want to draw
/// into that plumbing. This keeps future highlight rectangles, styling, and animation state out of
/// the platform/rendering infrastructure.
pub struct RenderState {
    /// Last successful accessibility read, retained when a later read fails.
    last_lints: Option<Vec<ActionableLint>>,

    /// Index of the lint whose suggestion popup is currently visible.
    highlighted_lint: Option<usize>,

    /// Index of the suggestion row that the user hovered last in the visible popup.
    shown_suggestion: Option<usize>,

    /// The tip chosen when this popup opened. `None` is a retained decision not to show a tip,
    /// not a request to reroll on the next frame; `highlighted_lint` identifies the session.
    current_tip: Option<&'static str>,

    /// Actual card bounds from the owning window, translated into screen coordinates.
    rendered_popup: Option<PopupLayout>,

    /// The flyout card's drawn offset from the list card's top, in points.
    current_sidebar_position: f32,

    /// The flyout card's drawn height in the last frame of the visible popup, or `None` before
    /// its first frame. The layout places the flyout with this height.
    ///
    /// Unlike `rendered_popup`, geometry refreshes do not clear it, but every popup open and close
    /// does, so the height of one lint's card never limits another lint's card.
    flyout_height: Option<f32>,

    /// When `render` last ran, used to move the sidebar at a speed that follows real time.
    last_render: Option<Instant>,

    /// Cache for markdown-rendered lint messages so popup redraws do not repeatedly rebuild markdown
    /// resources from scratch.
    markdown_cache: CommonMarkCache,

    /// Called when the user dismisses a lint so app-level ignored-lint state can be updated.
    ignore_lint: IgnoreLint,

    /// Called when the user adds a spelling lint's source text to the local dictionary.
    add_to_dictionary: AddToDictionary,

    /// Called when the user disables the rule that produced the selected lint.
    disable_rule: DisableRule,

    open_settings: OpenSettings,

    /// PROTOTYPE: called when the user clicks "Fix all".
    start_fix_all: StartFixAll,

    /// PROTOTYPE: the "Fix all" request that waits for the LLM. It is not part of the popup
    /// session: new LLM lints can arrive during the wait and change the lint indices.
    fix_all: Option<FixAllSession>,

    /// PROTOTYPE: the edits of a finished "Fix all" request, which the popup shows in place of
    /// the lint cards until the user applies or closes them.
    fix_all_preview: Option<FixAllPreview>,

    /// PROTOTYPE: called for each popup action and each end of "Fix all", for the suggestion
    /// log.
    report_action: ReportAction,

    /// PROTOTYPE: the hooks of the LLM-only mode, or `None` for a highlighter without it.
    llm_only: Option<LlmOnlyHooks>,
}

/// PROTOTYPE: a "Fix all" request for the text field with the text `source_text`.
struct FixAllSession {
    source_text: String,
    pending: PendingFixAll,
}

/// PROTOTYPE: the "Fix all" preview of `edits` in the text field with the text `source_text`.
/// A click on the preview text writes exactly `edits`; `sentences` shows them.
struct FixAllPreview {
    trace: crate::preview_diagnostics::PreviewTrace,
    source_text: String,
    edits: Vec<LineEdit>,
    sentences: Vec<Vec<PreviewPart>>,
    /// LLM-only mode: the number of sentences that the LLM still checks.
    checking: usize,
    /// LLM-only mode: gives new edits while sentences are checked. `None` when all are done.
    live: Option<PendingLlmOnlyPreview>,
    /// LLM-only mode: the actions for the clicked underline. `None` in a "Fix all" preview.
    actions: Option<PopupActions>,
    /// Optional phrasing preview, applied independently of grammar corrections.
    proofreading: Option<harper_core::linting::Lint>,
}

impl RenderState {
    /// Creates render state through `set_lints` so initial lint data gets the same stale-popup guard
    /// used by later accessibility refreshes.
    pub fn new(
        rects: Vec<ActionableLint>,
        ignore_lint: IgnoreLint,
        add_to_dictionary: AddToDictionary,
        disable_rule: DisableRule,
        open_settings: OpenSettings,
        start_fix_all: StartFixAll,
        report_action: ReportAction,
    ) -> Self {
        let mut state = Self {
            last_lints: None,
            highlighted_lint: None,
            shown_suggestion: None,
            current_tip: None,
            rendered_popup: None,
            current_sidebar_position: FIRST_ROW_OFFSET,
            flyout_height: None,
            last_render: None,
            markdown_cache: CommonMarkCache::default(),
            ignore_lint,
            add_to_dictionary,
            disable_rule,
            open_settings,
            start_fix_all,
            fix_all: None,
            fix_all_preview: None,
            report_action,
            llm_only: None,
        };
        state.set_lints(rects);
        state
    }

    /// PROTOTYPE: adds the hooks of the LLM-only mode. Without them, the state never uses the
    /// LLM-only popup.
    pub fn with_llm_only(mut self, hooks: LlmOnlyHooks) -> Self {
        self.llm_only = Some(hooks);
        self
    }

    /// PROTOTYPE: whether the highlighter is in the LLM-only mode now.
    fn is_llm_only(&self) -> bool {
        self.llm_only
            .as_ref()
            .is_some_and(|hooks| (hooks.is_active)())
    }

    /// Text-free routing diagnostics also reach the highlighter log when suggestion logging
    /// is off. Detailed flow records use the existing local suggestion-log setting.
    fn emit_preview(&mut self, stage: &'static str, data: serde_json::Value) {
        eprintln!("Preview: {stage} {data}");
        (self.report_action)(&UserAction::Diagnostic { stage, data });
    }

    fn trace_preview(&mut self, stage: &'static str, extra: serde_json::Value) {
        let Some(preview) = &self.fix_all_preview else {
            return;
        };
        let mut data = serde_json::json!({
            "preview_id": preview.trace.id,
            "input_id": preview.trace.last_input,
            "age_ms": preview.trace.opened.elapsed().as_millis(),
            "text_id": crate::suggestion_log::text_id(&preview.source_text),
            "checking": preview.checking,
            "line_edits": preview.edits.len(),
            "sentences": preview.sentences.len(),
            "proofreading": preview.proofreading.is_some(),
            "anchor_index": self.highlighted_lint,
            "writer_available": self.lints().iter().any(|lint|
                lint.source_text == preview.source_text && lint.fix_all_writer().is_some()),
            "popup_rect": self.rendered_popup.map(|layout| crate::preview_diagnostics::rect(layout.list)),
        });
        if let Some(extra) = extra.as_object() {
            data.as_object_mut().unwrap().extend(extra.clone());
        }
        self.emit_preview(stage, data);
    }

    /// Records both native-overlay and passive-monitor button events, before hit-testing can
    /// close or replace the preview. Button releases retain the most recent press id.
    pub fn record_preview_input(
        &mut self,
        source: &'static str,
        pressed: bool,
        position: Option<egui::Pos2>,
        details: serde_json::Value,
    ) {
        let Some(preview) = &mut self.fix_all_preview else {
            return;
        };
        if pressed {
            preview.trace.press();
        }
        self.trace_preview(
            "preview_input",
            serde_json::json!({
                "source": source, "pressed": pressed,
                "position": position.map(|pos| [pos.x, pos.y]),
                "hit_target": position.map(|pos| format!("{:?}", self.hit_target_at_pos(pos))),
                "routing": details,
            }),
        );
    }

    /// Saves successful accessibility reads while retaining the previous lints after a failed read.
    ///
    /// Preserves the tip through geometry-only refreshes, but closes the popup if its index no
    /// longer refers to the same rule, span, and source text. Forget the shown suggestion when the
    /// refreshed lint has fewer rows. Conservatively closing on source changes prevents a popup
    /// (and its tip) from silently moving to another occurrence after an edit or lint reordering.
    ///
    /// Returns whether the display needs repainting. Compare data rather than callbacks: even an
    /// identical display must receive fresh suggestion actions targeting the latest OS element.
    pub fn set_lints(&mut self, mut lints: Vec<ActionableLint>) -> bool {
        lints.retain(|lint| lint.visible_rect().is_some());
        let changed = !same_lint_display(self.lints(), &lints);
        if changed {
            self.invalidate_popup_bounds();
        }
        let popup_before = (self.highlighted_lint, self.shown_suggestion);
        let preview_stale = self.fix_all_preview.as_ref().is_some_and(|preview| {
            !lints
                .iter()
                .any(|lint| lint.source_text == preview.source_text)
        });
        if preview_stale {
            self.trace_preview(
                "preview_closed",
                serde_json::json!({"reason": "source_changed_or_field_unavailable"}),
            );
        }
        if let Some(preview) = self.fix_all_preview.take_if(|_| preview_stale) {
            eprintln!("Fix all: the text changed, the preview is closed");
            (self.report_action)(&UserAction::FixAll {
                source_text: preview.source_text,
                result: FixAllResult::TextChanged,
            });
        }
        let same_lint = self.highlighted_lint.is_some_and(|index| {
            self.lints()
                .get(index)
                .zip(lints.get(index))
                .is_some_and(|(old, new)| {
                    old.rule_name == new.rule_name
                        && old.lint.span == new.lint.span
                        && old.source_text == new.source_text
                })
        });
        if !same_lint {
            match self.fix_all_lint_index(&lints) {
                Some(index) => self.highlighted_lint = Some(index),
                None => self.close_popup(),
            }
        }
        self.last_lints = Some(lints);

        let row_count = self
            .highlighted_lint
            .and_then(|index| self.lints().get(index))
            .map(|positioned_lint| row_count(&positioned_lint.lint));
        self.shown_suggestion = self
            .shown_suggestion
            .filter(|index| row_count.is_some_and(|row_count| *index < row_count));

        changed || popup_before != (self.highlighted_lint, self.shown_suggestion)
    }

    fn lints(&self) -> &[ActionableLint] {
        self.last_lints.as_deref().unwrap_or_default()
    }

    /// The rule name, the lint and the source text of the lint at `index`.
    fn lint_parts(&self, index: usize) -> Option<(String, harper_core::linting::Lint, String)> {
        self.lints().get(index).map(|actionable_lint| {
            (
                actionable_lint.rule_name.clone(),
                actionable_lint.lint.clone(),
                actionable_lint.source_text.clone(),
            )
        })
    }

    /// PROTOTYPE: while "Fix all" waits or shows its preview, the popup stays on the clicked
    /// lint when only its index changes, so that the working state or the preview stays visible.
    /// Returns the lint's index in `lints`.
    fn fix_all_lint_index(&self, lints: &[ActionableLint]) -> Option<usize> {
        let source_text = self
            .fix_all
            .as_ref()
            .map(|session| &session.source_text)
            .or(self
                .fix_all_preview
                .as_ref()
                .map(|preview| &preview.source_text))?;
        let old = self.lints().get(self.highlighted_lint?)?;
        if old.source_text != *source_text {
            return None;
        }

        lints.iter().position(|new| {
            new.rule_name == old.rule_name
                && new.lint.span == old.lint.span
                && new.source_text == old.source_text
        })
    }

    /// PROTOTYPE: the "Fix all" row of the popup of the lint at `index`, or `None` when its text
    /// element has no writer.
    fn fix_all_row(&self, index: usize) -> Option<FixAllRow> {
        let lint = self.lints().get(index)?;
        lint.fix_all_writer()?;

        Some(FixAllRow {
            count: self
                .lints()
                .iter()
                .filter(|other| other.source_text == lint.source_text)
                .count(),
            working: self
                .fix_all
                .as_ref()
                .is_some_and(|session| session.source_text == lint.source_text),
        })
    }

    /// PROTOTYPE: starts "Fix all" for the text field of the lint at `index` with all its
    /// visible lints, unless a request already waits. Shows the preview at once when the edits
    /// are ready.
    fn start_fix_all(&mut self, index: usize) {
        let Some(source_text) = self.lints().get(index).map(|lint| lint.source_text.clone()) else {
            return;
        };
        if self.fix_all.is_some() {
            eprintln!("Fix all: another request waits, the click is ignored");
            (self.report_action)(&UserAction::FixAll {
                source_text,
                result: FixAllResult::Busy,
            });
            return;
        }

        let visible = self.visible_lints(&source_text);
        let pending = (self.start_fix_all)(&source_text, visible);
        self.fix_all = Some(FixAllSession {
            source_text,
            pending,
        });
        self.poll_fix_all();
    }

    /// The lints of the latest read in the text field with the text `source_text`.
    fn visible_lints(&self, source_text: &str) -> Vec<VisibleLint> {
        self.lints()
            .iter()
            .filter(|lint| lint.source_text == source_text)
            .map(|lint| VisibleLint {
                rule_name: lint.rule_name.clone(),
                lint: lint.lint.clone(),
            })
            .collect()
    }

    /// PROTOTYPE: in the LLM-only mode, opens the preview of all LLM fixes of the text field of
    /// the lint at `index` in place of the lint cards. The preview shows the fixes that are
    /// ready; while the LLM checks other sentences, [`Self::poll_fix_all`] updates it.
    ///
    /// Without the LLM-only mode, without a writer, or without anything to fix, the popup shows
    /// the lint cards as before.
    fn start_llm_only_preview(&mut self, index: usize) {
        if self
            .lints()
            .get(index)
            .is_some_and(|lint| harper_llm::is_proofreading(&lint.lint))
        {
            self.start_proofreading_preview(index);
            return;
        }
        if !self.is_llm_only() {
            return;
        }
        let Some(lint) = self.lints().get(index) else {
            return;
        };
        if lint.fix_all_writer().is_none() {
            return;
        }
        let source_text = lint.source_text.clone();
        let actions = popup_actions(&lint.lint, &source_text);
        let visible = self.visible_lints(&source_text);
        let Some(hooks) = self.llm_only.as_mut() else {
            return;
        };

        let mut pending = (hooks.start_preview)(&source_text, visible);
        let first = pending().unwrap_or_default();
        if first.edits.is_empty() && first.checking == 0 {
            eprintln!("LLM only: nothing to fix, the lint card is shown");
            (self.report_action)(&UserAction::FixAll {
                source_text,
                result: FixAllResult::NothingToFix,
            });
            return;
        }

        eprintln!(
            "LLM only: showing the preview of {} edits, {} sentences wait",
            first.edits.len(),
            first.checking
        );
        (self.report_action)(&UserAction::FixAll {
            source_text: source_text.clone(),
            result: FixAllResult::PreviewShown(first.edits.clone()),
        });
        self.fix_all_preview = Some(FixAllPreview {
            trace: Default::default(),
            sentences: preview(&source_text, &first.edits),
            source_text,
            edits: first.edits,
            checking: first.checking,
            live: (first.checking > 0).then_some(pending),
            actions: Some(actions),
            proofreading: None,
        });
        self.trace_preview("preview_opened", serde_json::json!({}));
        self.invalidate_popup_bounds();
    }

    fn start_proofreading_preview(&mut self, index: usize) {
        let Some(lint) = self
            .lints()
            .get(index)
            .filter(|lint| lint.fix_all_writer().is_some())
        else {
            return;
        };
        let edits = crate::proofreading::edits(&lint.source_text, &lint.lint);
        if edits.is_empty() {
            return;
        }
        self.fix_all_preview = Some(FixAllPreview {
            trace: Default::default(),
            sentences: preview(&lint.source_text, &edits),
            source_text: lint.source_text.clone(),
            edits,
            checking: 0,
            live: None,
            actions: None,
            proofreading: Some(lint.lint.clone()),
        });
        self.trace_preview("preview_opened", serde_json::json!({}));
        self.invalidate_popup_bounds();
    }

    /// PROTOTYPE: updates the LLM-only preview with the new edits, when the LLM checked more
    /// sentences. Returns whether the display needs repainting.
    fn poll_llm_only_preview(&mut self) -> bool {
        let Some(preview) = self.fix_all_preview.as_mut() else {
            return false;
        };
        let Some(update) = preview.live.as_mut().and_then(|pending| pending()) else {
            return false;
        };
        if update.checking == 0 {
            preview.live = None;
        }
        if update.edits == preview.edits && update.checking == preview.checking {
            return false;
        }

        preview.sentences = crate::fix_all::preview(&preview.source_text, &update.edits);
        preview.edits = update.edits;
        preview.checking = update.checking;
        self.trace_preview("preview_updated", serde_json::json!({}));
        self.invalidate_popup_bounds();
        true
    }

    /// PROTOTYPE: asks the waiting "Fix all" request for its edits. When they are ready, the
    /// popup shows their preview, and nothing is written yet. Without edits, or when no lint of
    /// the latest read has the text of the request (the text changed, or the field is gone), the
    /// popup closes. When the popup moved to another text field, the request ends without a
    /// preview.
    ///
    /// Returns whether the display needs repainting.
    ///
    /// In the LLM-only mode, this also updates the preview (see [`Self::start_llm_only_preview`]).
    pub fn poll_fix_all(&mut self) -> bool {
        let preview_changed = self.poll_llm_only_preview();
        self.poll_fix_all_session() || preview_changed
    }

    fn poll_fix_all_session(&mut self) -> bool {
        let Some(session) = self.fix_all.as_mut() else {
            return false;
        };
        let Some(edits) = (session.pending)() else {
            return false;
        };
        let source_text = std::mem::take(&mut session.source_text);
        self.fix_all = None;

        let has_writer = self
            .lints()
            .iter()
            .find(|lint| lint.source_text == source_text)
            .and_then(ActionableLint::fix_all_writer)
            .is_some();
        let popup_on_text = self
            .highlighted_lint
            .and_then(|index| self.lints().get(index))
            .is_some_and(|lint| lint.source_text == source_text);
        let result = if !has_writer {
            eprintln!("Fix all: the text changed, nothing is written");
            FixAllResult::TextChanged
        } else if edits.is_empty() {
            eprintln!("Fix all: nothing to fix");
            FixAllResult::NothingToFix
        } else if !popup_on_text {
            eprintln!("Fix all: the popup moved to another text field, no preview");
            FixAllResult::Cancelled
        } else {
            eprintln!("Fix all: showing the preview of {} edits", edits.len());
            (self.report_action)(&UserAction::FixAll {
                source_text: source_text.clone(),
                result: FixAllResult::PreviewShown(edits.clone()),
            });
            self.fix_all_preview = Some(FixAllPreview {
                trace: Default::default(),
                sentences: preview(&source_text, &edits),
                source_text,
                edits,
                checking: 0,
                live: None,
                actions: None,
                proofreading: None,
            });
            self.trace_preview("preview_opened", serde_json::json!({}));
            self.invalidate_popup_bounds();
            return true;
        };
        (self.report_action)(&UserAction::FixAll {
            source_text,
            result,
        });

        if popup_on_text {
            self.close_popup();
        }
        true
    }

    /// PROTOTYPE: writes the edits of the "Fix all" preview into the text field and closes the
    /// popup. Nothing is written when no lint of the latest read has the text of the preview.
    fn apply_fix_all_preview(&mut self) {
        let Some(preview) = &self.fix_all_preview else {
            self.emit_preview(
                "preview_apply_blocked",
                serde_json::json!({"reason": "no_preview"}),
            );
            return;
        };
        let context = crate::preview_diagnostics::PreviewApply {
            preview_id: preview.trace.id,
            input_id: preview.trace.last_input,
            apply_id: fastrand::u64(..),
        };
        self.trace_preview(
            "preview_apply_requested",
            serde_json::json!({"apply_id": context.apply_id}),
        );
        if self
            .fix_all_preview
            .as_ref()
            .is_some_and(|preview| preview.checking > 0)
        {
            self.trace_preview(
                "preview_apply_blocked",
                serde_json::json!({"apply_id": context.apply_id, "reason": "waiting_for_llm"}),
            );
            return;
        }
        let Some(FixAllPreview {
            source_text,
            edits,
            proofreading,
            ..
        }) = self.fix_all_preview.take()
        else {
            return;
        };

        let writer = self
            .lints()
            .iter()
            .find(|lint| lint.source_text == source_text)
            .and_then(ActionableLint::fix_all_writer);
        let started = Instant::now();
        let write_result = match writer {
            Some(writer) => {
                eprintln!("Fix all: writing {} edits", edits.len());
                Some(crate::preview_diagnostics::with_apply(context, || {
                    writer(&edits)
                }))
            }
            None => None,
        };
        self.emit_preview("preview_apply_finished", serde_json::json!({
            "preview_id": context.preview_id, "input_id": context.input_id, "apply_id": context.apply_id,
            "duration_us": started.elapsed().as_micros(), "line_edits": edits.len(),
            "outcome": match &write_result { Some(Ok(())) => "written", Some(Err(_)) => "write_failed", None => "no_current_writer" },
            "error": write_result.as_ref().and_then(|result| result.as_ref().err()),
        }));
        let result = match write_result {
            Some(result) => match result {
                Ok(()) => {
                    if let Some(lint) = proofreading
                        && let Some(suggestion) = lint.suggestions.first().cloned()
                    {
                        (self.report_action)(&UserAction::Applied {
                            rule_name: harper_llm::PROOFREADING_ORIGIN_TAG.to_owned(),
                            lint,
                            source_text,
                            suggestion,
                        });
                        self.close_popup();
                        return;
                    }
                    FixAllResult::Written(edits)
                }
                Err(error) => FixAllResult::WriteFailed { edits, error },
            },
            None => {
                eprintln!("Fix all: the text changed, nothing is written");
                FixAllResult::TextChanged
            }
        };
        (self.report_action)(&UserAction::FixAll {
            source_text,
            result,
        });

        self.close_popup();
    }

    /// PROTOTYPE: closes the "Fix all" preview, if one is open, without writing.
    fn cancel_fix_all_preview(&mut self) {
        self.trace_preview(
            "preview_closed",
            serde_json::json!({"reason": "popup_closed_or_replaced"}),
        );
        if let Some(preview) = self.fix_all_preview.take() {
            if preview.proofreading.is_some() {
                return;
            }
            eprintln!("Fix all: the preview is closed, nothing is written");
            (self.report_action)(&UserAction::FixAll {
                source_text: preview.source_text,
                result: FixAllResult::PreviewCancelled(preview.edits),
            });
        }
    }

    /// Updates which lint owns the suggestion popup without exposing render-state internals.
    ///
    /// Window/input code decides what the user interacted with, while `RenderState` owns the popup
    /// selection. Filtering invalid indexes here keeps stale cursor state from selecting a lint that
    /// disappeared after the latest accessibility read.
    ///
    /// Like the Chrome extension, each new selection starts again from the first suggestion row
    /// and makes one tip decision. Clicking the already-open lint does not reroll its tip.
    pub fn set_highlighted_lint(&mut self, highlighted_lint: Option<usize>) {
        self.open_popup(highlighted_lint, || {
            tips::choose_tip(&mut fastrand::Rng::new())
        });
    }

    /// Applies a popup transition, invoking the supplied selector only for a new valid session.
    fn open_popup(
        &mut self,
        highlighted_lint: Option<usize>,
        choose_tip: impl FnOnce() -> Option<&'static str>,
    ) {
        let highlighted_lint = highlighted_lint.filter(|index| *index < self.lints().len());
        if highlighted_lint.is_none() {
            self.close_popup();
            return;
        }
        let new_session = self.highlighted_lint != highlighted_lint;
        if new_session {
            self.cancel_fix_all_preview();
            self.current_tip = choose_tip();
        }
        self.invalidate_popup_bounds();
        self.highlighted_lint = highlighted_lint;
        self.shown_suggestion = None;
        self.current_sidebar_position = FIRST_ROW_OFFSET;
        self.flyout_height = None;
        self.last_render = None;
        if new_session && let Some(index) = highlighted_lint {
            self.start_llm_only_preview(index);
        }
    }

    /// Clears all popup-session state, including a selected tip, for every close path.
    /// PROTOTYPE: this also closes the "Fix all" preview without writing.
    pub fn close_popup(&mut self) {
        self.cancel_fix_all_preview();
        self.invalidate_popup_bounds();
        self.highlighted_lint = None;
        self.shown_suggestion = None;
        self.current_tip = None;
        self.current_sidebar_position = FIRST_ROW_OFFSET;
        self.flyout_height = None;
    }

    /// Closes the popup at the user's request: the close button, Escape, or a click outside.
    /// PROTOTYPE: this also cancels a waiting "Fix all" request and closes the "Fix all"
    /// preview without writing.
    pub fn dismiss_popup(&mut self) {
        if let Some(session) = self.fix_all.take() {
            eprintln!("Fix all: cancelled");
            (self.report_action)(&UserAction::FixAll {
                source_text: session.source_text,
                result: FixAllResult::Cancelled,
            });
        }
        self.close_popup();
    }

    /// Whether a lint's suggestion popup is open.
    pub fn has_popup(&self) -> bool {
        self.highlighted_lint.is_some()
    }

    /// The index of the lint whose suggestion popup is open.
    pub fn popup_lint(&self) -> Option<usize> {
        self.highlighted_lint
    }

    /// Whether a click at `pos` must close the popup: a popup is open, its drawn bounds are
    /// known, and the click is outside the popup and outside every lint.
    ///
    /// Bounds are unknown between a geometry change and the next frame, so a click then does not
    /// count as outside. A click on a lint is left to the lint selection, which opens that lint's
    /// popup.
    pub fn click_closes_popup(&self, pos: egui::Pos2) -> bool {
        self.has_popup()
            && self.popup_layout().is_some()
            && self.hit_target_at_pos(pos) == HitTarget::None
    }

    /// Checks if a given position touches a hit target.
    pub fn hit_target_at_pos(&self, pos: egui::Pos2) -> HitTarget {
        if self
            .popup_layout()
            .is_some_and(|layout| layout.contains(pos))
        {
            return HitTarget::Popup;
        }

        self.lints()
            .iter()
            .position(|positioned_lint| {
                let padded = rect_bounds(&positioned_lint.rect.with_friendly_padding());
                let hit = positioned_lint
                    .clip_rect
                    .map_or(padded, |clip| padded.intersect(rect_bounds(&clip)));
                hit.contains(pos)
            })
            .map_or(HitTarget::None, |index| {
                if harper_llm::is_proofreading(&self.lints()[index].lint) {
                    HitTarget::Proofreading(index)
                } else {
                    HitTarget::Lint(index)
                }
            })
    }

    /// Invalidates native hit regions before changed geometry is painted.
    pub fn invalidate_popup_bounds(&mut self) {
        if self.rendered_popup.is_some() {
            self.trace_preview("preview_bounds_invalidated", serde_json::json!({}));
        }
        self.rendered_popup = None;
    }

    /// Returns the visible card bounds from the most recent owner frame, not maximum layout sizes.
    pub fn popup_layout(&self) -> Option<PopupLayout> {
        self.rendered_popup
    }

    /// Runs the popup action `action` on the lint at `index`.
    fn handle_action(&mut self, index: usize, action: LintCardAction) {
        match action {
            LintCardAction::Close => self.dismiss_popup(),
            LintCardAction::OpenSettings => {
                (self.open_settings)();
                self.close_popup();
            }
            LintCardAction::HoverSuggestion(suggestion) => {
                self.shown_suggestion = Some(suggestion);
            }
            LintCardAction::ApplySuggestion(suggestion) => {
                eprintln!("Popup: apply suggestion");
                if let Some(actionable_lint) = self
                    .last_lints
                    .as_mut()
                    .and_then(|lints| lints.get_mut(index))
                {
                    (self.report_action)(&UserAction::Applied {
                        rule_name: actionable_lint.rule_name.clone(),
                        lint: actionable_lint.lint.clone(),
                        source_text: actionable_lint.source_text.clone(),
                        suggestion: suggestion.clone(),
                    });
                    actionable_lint.apply_suggestion(suggestion);
                }

                self.close_popup();
            }
            LintCardAction::FixAll => {
                eprintln!("Popup: fix all");
                self.start_fix_all(index);
            }
            LintCardAction::IgnoreLint => {
                if let Some((rule_name, lint, source_text)) = self.lint_parts(index) {
                    let document = Document::new_markdown_default_curated(&source_text);
                    (self.ignore_lint)(&lint, &document);
                    (self.report_action)(&UserAction::Ignored {
                        rule_name,
                        lint,
                        source_text,
                    });
                }

                self.close_popup();
            }
            LintCardAction::AddToDictionary => {
                if let Some((rule_name, lint, source_text)) = self.lint_parts(index) {
                    let document = Document::new_markdown_default_curated(&source_text);
                    let word = lint.get_str(document.get_source());
                    (self.add_to_dictionary)(&word);
                    (self.report_action)(&UserAction::AddedToDictionary {
                        rule_name,
                        lint,
                        source_text,
                        word,
                    });
                }

                self.close_popup();
            }
            LintCardAction::DisableRule => {
                if let Some((rule_name, lint, source_text)) = self.lint_parts(index) {
                    (self.disable_rule)(&rule_name);
                    (self.report_action)(&UserAction::RuleDisabled {
                        rule_name,
                        lint,
                        source_text,
                    });
                }

                self.close_popup();
            }
        }
    }

    /// PROTOTYPE: draws the "Fix all" preview in place of the lint cards of the lint at `index`,
    /// and runs the button that the user clicked.
    ///
    /// Like a new popup, the first frame of a preview is discarded when egui can run a second
    /// pass, so that a click never hits a button that the user has not seen yet.
    fn render_fix_all_preview(&mut self, ui: &mut egui::Ui, index: usize, window_rect: egui::Rect) {
        let Some(preview) = &self.fix_all_preview else {
            return;
        };
        let mut layout = PreviewLayout::new(ui.painter(), &preview.sentences);
        if let Some(actions) = &preview.actions {
            layout = layout.with_llm_only(
                ui.painter(),
                checking_label(preview.checking).as_deref(),
                actions
                    .fix_this_only
                    .as_ref()
                    .map(|(_, label)| label.as_str()),
                actions.dictionary_label().as_deref(),
            );
        }
        let rect = preview_rect(
            &to_window_space(&self.lints()[index].visible_rect().unwrap(), window_rect),
            egui::Rect::from_min_size(egui::Pos2::ZERO, window_rect.size()),
            &layout,
        );

        let first_frame = self.rendered_popup.is_none();
        let (action, drawn, hit) = render_fix_all_preview(ui, rect, &layout);
        self.rendered_popup = Some(PopupLayout {
            list: drawn.translate(window_rect.min.to_vec2()),
            flyout: egui::Rect::NOTHING,
        });
        if first_frame {
            ui.ctx().request_discard("the Fix all preview appeared");
        }
        let discarded = ui.ctx().will_discard();
        // Egui may replay the same input during a discarded sizing pass. Keep the physical
        // press ids until the final pass, and log each pass's decision rather than guessing
        // that a native click became a UI action.
        let events: Vec<_> = ui.input(|input| {
            input
                .events
                .iter()
                .filter_map(|event| {
                    if let egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        ..
                    } = event
                    {
                        Some(
                            serde_json::json!({"position": [pos.x, pos.y], "pressed": pressed,
                    "in_sentences": hit.rect.intersect(hit.clip_rect).contains(*pos)}),
                        )
                    } else {
                        None
                    }
                })
                .collect()
        });
        if !events.is_empty() || action.is_some() {
            let inputs = self.fix_all_preview.as_mut().map(|preview| {
                if discarded {
                    preview.trace.pending_inputs.clone()
                } else {
                    std::mem::take(&mut preview.trace.pending_inputs)
                }
            });
            self.trace_preview("preview_render_input", serde_json::json!({
                "events": events, "input_ids": inputs,
                "window_rect": crate::preview_diagnostics::rect(window_rect),
                "sentence_rect": crate::preview_diagnostics::rect(hit.rect),
                "clip_rect": crate::preview_diagnostics::rect(hit.clip_rect),
                "enabled": hit.enabled, "hovered": hit.hovered,
                "contains_pointer": hit.contains_pointer, "pointer_down_on": hit.pointer_down_on,
                "response_clicked": hit.clicked, "candidate_action": action.map(|action| format!("{action:?}")),
                "first_frame": first_frame, "discarded": discarded,
                "decision": if discarded { "frame_discarded" }
                    else if action.is_some() { "dispatch_action" }
                    else if !hit.enabled { "waiting_for_llm_or_no_changes" }
                    else { "no_action" },
            }));
        }
        if discarded {
            return;
        }

        match action {
            Some(action) => self.run_preview_action(index, action),
            None => return,
        }
        ui.ctx().request_repaint();
    }

    /// PROTOTYPE: runs the button `action` of the preview of the lint at `index`.
    fn run_preview_action(&mut self, index: usize, action: PreviewAction) {
        self.trace_preview(
            "preview_action",
            serde_json::json!({"action": format!("{action:?}")}),
        );
        match action {
            PreviewAction::Apply => {
                eprintln!("Popup: apply the Fix all preview");
                self.apply_fix_all_preview();
            }
            PreviewAction::FixThisOnly => {
                let suggestion = self
                    .fix_all_preview
                    .as_ref()
                    .and_then(|preview| preview.actions.as_ref())
                    .and_then(|actions| actions.fix_this_only.clone());
                match suggestion {
                    Some((suggestion, _)) => {
                        self.handle_action(index, LintCardAction::ApplySuggestion(suggestion));
                    }
                    None => self.close_popup(),
                }
            }
            PreviewAction::AddToDictionary => {
                let word = self
                    .fix_all_preview
                    .as_ref()
                    .and_then(|preview| preview.actions.as_ref())
                    .and_then(|actions| actions.dictionary_word.clone());
                if let (Some(word), Some((rule_name, lint, source_text))) =
                    (word, self.lint_parts(index))
                {
                    eprintln!("Popup: add to dictionary");
                    (self.add_to_dictionary)(&word);
                    (self.report_action)(&UserAction::AddedToDictionary {
                        rule_name,
                        lint,
                        source_text,
                        word,
                    });
                }
                self.close_popup();
            }
        }
    }

    /// Draws highlights and the active popup from the same state used by hit-testing so visible
    /// regions and clickable regions do not drift apart.
    ///
    /// Each monitor has its own window. `screen_rects` holds the bounds of every window, in the
    /// screen coordinates that lints and hit-testing use, and `window` is the index of the one being
    /// drawn. Lints are moved into that window's coordinates, and only one window draws the popup.
    ///
    /// Only the popup's owning window advances the sidebar animation and requests further frames.
    /// Once it reaches its target, an unchanged popup needs no ongoing repaint.
    pub fn render(&mut self, ui: &mut egui::Ui, screen_rects: &[egui::Rect], window: usize) {
        let window_rect = screen_rects[window];
        let llm_only = self.is_llm_only();
        for positioned_lint in self.lints() {
            draw_highlight(
                ui,
                &to_window_space(&positioned_lint.rect, window_rect),
                &positioned_lint.lint,
                llm_only,
                positioned_lint
                    .clip_rect
                    .map(|clip| rect_bounds(&to_window_space(&clip, window_rect))),
            );
        }

        if let Some(index) = self.highlighted_lint
            && let Some(positioned_lint) = self.lints().get(index)
            && popup_window(screen_rects, &positioned_lint.visible_rect().unwrap()) == Some(window)
        {
            if self.fix_all_preview.is_some() {
                self.render_fix_all_preview(ui, index, window_rect);
                return;
            }

            // Only this window's fonts and DPI may determine popup measurements.
            let tip_layout = self
                .current_tip
                .map(|tip| TipLayout::new(ui.painter(), tip));
            let target = sidebar_target(&self.lints()[index].lint, self.shown_suggestion);
            let now = Instant::now();
            let dt = self
                .last_render
                .map_or(0.0, |last| (now - last).as_secs_f32());
            self.last_render = Some(now);
            self.current_sidebar_position = approach(self.current_sidebar_position, target, dt);

            let positioned_lint = &self.lints()[index];
            let rect = to_window_space(&positioned_lint.visible_rect().unwrap(), window_rect);
            let fix_all = self.fix_all_row(index);
            let layout = popup_layout_for_lint(
                &rect,
                egui::Rect::from_min_size(egui::Pos2::ZERO, window_rect.size()),
                &positioned_lint.lint,
                fix_all.is_some(),
                self.current_sidebar_position,
                tip_layout.as_ref().map_or(0.0, TipLayout::height),
                self.flyout_height,
            );
            let lint = positioned_lint.lint.clone();
            let source_text = positioned_lint.source_text.clone();
            let popup_before = (self.highlighted_lint, self.shown_suggestion);
            let fix_all_before = self.fix_all.is_some();
            let is_llm_lint = positioned_lint.rule_name == harper_llm::LLM_ORIGIN_TAG;
            let flyout_height_before = self.flyout_height;

            let (action, rendered) = render_lint_card(
                ui,
                layout,
                &lint,
                is_llm_lint,
                &source_text,
                self.shown_suggestion,
                fix_all,
                tip_layout.as_ref(),
                &mut self.markdown_cache,
            );
            // Save before actions: closing must not resurrect the just-painted bounds.
            self.rendered_popup = Some(PopupLayout {
                list: rendered.list.translate(window_rect.min.to_vec2()),
                flyout: rendered.flyout.translate(window_rect.min.to_vec2()),
            });
            self.flyout_height = Some(rendered.flyout.height());
            // This pass placed the flyout with an old or unknown height. Ask egui to discard it and
            // run a second pass with the drawn height, so the misplaced card is never shown.
            // egui gives the second pass no input events, and the user never saw these cards, so
            // the discarded pass applies no action. The second pass reports hover again.
            let flyout_resized = self.flyout_height != flyout_height_before;
            if flyout_resized {
                ui.ctx().request_discard("the flyout card height changed");
            }
            let discarded = ui.ctx().will_discard();
            let action = if discarded { None } else { action };
            if let Some(action) = action {
                self.handle_action(index, action);
            }

            // Actions happen after painting. Draw their result (including a cleared popup) on the
            // next frame, and keep the custom flyout animation alive only until it reaches target.
            // When egui cannot run a second pass, a new drawn flyout height needs one more frame to
            // place the flyout with it.
            let animating = self.highlighted_lint.is_some_and(|index| {
                self.current_sidebar_position
                    != sidebar_target(&self.lints()[index].lint, self.shown_suggestion)
            });
            if animating
                || (flyout_resized && !discarded)
                || popup_before != (self.highlighted_lint, self.shown_suggestion)
                || fix_all_before != self.fix_all.is_some()
                // PROTOTYPE: the click on "Fix all" showed the preview at once.
                || self.fix_all_preview.is_some()
            {
                ui.ctx().request_repaint();
            }
        }
    }
}

/// Compares the ordered, display-relevant lint data without comparing OS suggestion callbacks.
/// Source text and rule identity also affect popup validity even when rectangles have not moved.
fn same_lint_display(old: &[ActionableLint], new: &[ActionableLint]) -> bool {
    old.len() == new.len()
        && old.iter().zip(new).all(|(old, new)| {
            old.rect == new.rect
                && old.clip_rect == new.clip_rect
                && old.lint == new.lint
                && old.rule_name == new.rule_name
                && old.source_text == new.source_text
        })
}

/// Converts accessibility rectangles into egui rectangles so rendering and hit-testing use the same
/// screen-space geometry.
fn rect_bounds(rect: &Rect) -> egui::Rect {
    egui::Rect::from_min_size(
        egui::pos2(rect.x as f32, rect.y as f32),
        egui::vec2(rect.width as f32, rect.height as f32),
    )
}

/// Moves a screen-space rectangle into the coordinates of the window at `window_rect`, whose
/// top-left corner egui draws at the origin.
fn to_window_space(rect: &Rect, window_rect: egui::Rect) -> Rect {
    Rect::new(
        rect.x - window_rect.min.x as f64,
        rect.y - window_rect.min.y as f64,
        rect.width,
        rect.height,
    )
}

/// Picks the index of the window that draws the popup for the lint at `lint_rect`: the window that
/// contains the lint's center, or the nearest window when the center is outside all of them.
///
/// Exactly one window lays out and draws both cards within its viewport. When the center is on
/// the edge between two windows, the first one is picked.
fn popup_window(screen_rects: &[egui::Rect], lint_rect: &Rect) -> Option<usize> {
    let center = rect_bounds(lint_rect).center();

    screen_rects
        .iter()
        .map(|screen_rect| screen_rect.distance_sq_to_pos(center))
        .enumerate()
        .min_by(|(_, a), (_, b)| a.total_cmp(b))
        .map(|(index, _)| index)
}

fn lint_kind_color32(lint_kind: LintKind) -> egui::Color32 {
    let color = lint_kind_color(lint_kind);

    egui::Color32::from_rgb(color.r, color.g, color.b)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fix_all::{LineEdit, LlmOnlyEdits, TextEdit};
    use harper_core::{
        Span,
        linting::{Lint, Suggestion},
    };
    use std::{
        cell::{Cell, RefCell},
        rc::Rc,
        time::Duration,
    };

    fn lint_at(x: f64) -> ActionableLint {
        ActionableLint::new(
            Rect::new(x, 100.0, 40.0, 20.0),
            "ExampleRule".to_owned(),
            Lint {
                span: Span::new(0, 3),
                message: "Example message".to_owned(),
                suggestions: vec![
                    Suggestion::Remove,
                    Suggestion::ReplaceWith("the".chars().collect()),
                ],
                ..Lint::default()
            },
            "teh word".to_owned(),
            |_| {},
        )
    }

    fn state(lints: Vec<ActionableLint>) -> RenderState {
        RenderState::new(
            lints,
            Box::new(|_, _| {}),
            Box::new(|_| {}),
            Box::new(|_| {}),
            Box::new(|| {}),
            Box::new(|_, _| Box::new(|| Some(Vec::new()))),
            Box::new(|_| {}),
        )
    }

    fn paint_frame(
        state: &mut RenderState,
        context: &egui::Context,
        window: usize,
        events: Vec<egui::Event>,
    ) -> Duration {
        // Advance the custom animation deterministically without sleeping in tests.
        state.last_render = Some(Instant::now() - Duration::from_millis(16));
        let output = context.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    SCREENS[window].size(),
                )),
                events,
                ..Default::default()
            },
            |ui| state.render(ui, &SCREENS, window),
        );
        output.viewport_output[&egui::ViewportId::ROOT].repaint_delay
    }

    #[test]
    fn unchanged_empty_lints_do_not_repaint() {
        let mut state = state(Vec::new());
        assert!(!state.set_lints(Vec::new()));
    }

    #[test]
    fn scrolled_out_lint_clears_the_popup_and_cannot_intercept_toolbar_clicks() {
        let viewport = Rect::new(0.0, 150.0, 1000.0, 600.0);
        let mut state = state(vec![lint_at(100.0)]);
        state.open_popup(Some(0), || None);
        assert!(state.has_popup());

        // The text-range coordinates moved into the browser toolbar. They are valid AX
        // coordinates but outside the clipped editor frame.
        let mut lint = lint_at(100.0).with_clip_rect(Some(viewport));
        lint.rect = Rect::new(100.0, 100.0, 40.0, 20.0);
        assert!(state.set_lints(vec![lint]));
        assert!(state.lints().is_empty());
        assert!(!state.has_popup());
        assert_eq!(
            state.hit_target_at_pos(egui::pos2(110.0, 119.0)),
            HitTarget::None
        );

        // Returning to the same text must restore the marker without another LLM check.
        let mut lint = lint_at(100.0).with_clip_rect(Some(viewport));
        lint.rect.y = 160.0;
        state.set_lints(vec![lint]);
        assert_eq!(
            state.hit_target_at_pos(egui::pos2(110.0, 165.0)),
            HitTarget::Lint(0)
        );
    }

    #[test]
    fn partly_visible_lint_has_no_click_padding_outside_the_editor() {
        let clip = Rect::new(110.0, 110.0, 20.0, 20.0);
        let lint = lint_at(100.0).with_clip_rect(Some(clip));
        let state = state(vec![lint]);
        assert_eq!(
            state.hit_target_at_pos(egui::pos2(115.0, 115.0)),
            HitTarget::Lint(0)
        );
        for pos in [
            egui::pos2(109.0, 115.0),
            egui::pos2(131.0, 115.0),
            egui::pos2(115.0, 109.0),
        ] {
            assert_eq!(state.hit_target_at_pos(pos), HitTarget::None);
        }
    }

    #[test]
    fn identical_lints_do_not_repaint_or_close_popup() {
        let mut state = state(vec![lint_at(100.0)]);
        state.open_popup(Some(0), || Some("Keep this tip"));
        assert!(!state.set_lints(vec![lint_at(100.0)]));
        assert_eq!(state.highlighted_lint, Some(0));
        assert_eq!(state.current_tip, Some("Keep this tip"));
    }

    #[test]
    fn changed_lint_data_repaints() {
        let changes: [fn(&mut ActionableLint); 12] = [
            |lint| lint.clip_rect = Some(Rect::new(0.0, 0.0, 200.0, 200.0)),
            |lint| lint.rect.x += 1.0,
            |lint| lint.rect.y += 1.0,
            |lint| lint.rect.width += 1.0,
            |lint| lint.rect.height += 1.0,
            |lint| lint.rule_name.push('!'),
            |lint| lint.source_text.push('!'),
            |lint| lint.lint.message.push('!'),
            |lint| lint.lint.span = Span::new(4, 8),
            |lint| lint.lint.lint_kind = LintKind::Spelling,
            |lint| lint.lint.suggestions.clear(),
            |lint| lint.lint.priority = 1,
        ];
        for change in changes {
            let mut state = state(vec![lint_at(100.0)]);
            let mut changed = lint_at(100.0);
            change(&mut changed);
            assert!(state.set_lints(vec![changed]));
        }
    }

    #[test]
    fn adding_removing_and_reordering_lints_repaints() {
        let mut state = state(Vec::new());
        assert!(state.set_lints(vec![lint_at(100.0)]));
        assert!(state.set_lints(vec![lint_at(100.0), lint_at(200.0)]));
        assert!(state.set_lints(vec![lint_at(200.0), lint_at(100.0)]));
        assert!(state.set_lints(vec![lint_at(100.0)]));
        assert!(state.set_lints(Vec::new()));
        assert!(!state.set_lints(Vec::new()));
    }

    #[test]
    fn unchanged_display_still_replaces_suggestion_callback() {
        let applied = Rc::new(Cell::new(false));
        let mut state = state(vec![lint_at(100.0)]);
        let lint = lint_at(100.0);
        let callback_applied = applied.clone();
        let updated = ActionableLint::new(
            lint.rect,
            lint.rule_name,
            lint.lint,
            lint.source_text,
            move |_| callback_applied.set(true),
        );
        assert!(!state.set_lints(vec![updated]));
        state.last_lints.as_mut().unwrap()[0].apply_suggestion(Suggestion::Remove);
        assert!(applied.get());
    }

    #[test]
    fn moving_lint_preserves_popup_but_repaints() {
        let mut state = state(vec![lint_at(100.0)]);
        state.open_popup(Some(0), || None);
        assert!(state.set_lints(vec![lint_at(200.0)]));
        assert_eq!(state.highlighted_lint, Some(0));
    }

    #[test]
    fn changed_source_closes_popup_and_repaints() {
        let mut state = state(vec![lint_at(100.0)]);
        state.open_popup(Some(0), || None);
        let mut changed = lint_at(100.0);
        changed.source_text.push('!');
        assert!(state.set_lints(vec![changed]));
        assert_eq!(state.highlighted_lint, None);
    }

    #[test]
    fn removed_lint_closes_popup_and_repaints() {
        let mut state = state(vec![lint_at(100.0)]);
        state.open_popup(Some(0), || None);
        assert!(state.set_lints(Vec::new()));
        assert_eq!(state.highlighted_lint, None);
    }

    #[test]
    fn removed_suggestion_clears_selected_row_and_repaints() {
        let mut state = state(vec![lint_at(100.0)]);
        state.open_popup(Some(0), || None);
        state.shown_suggestion = Some(1);
        let mut changed = lint_at(100.0);
        changed.lint.suggestions.pop();
        assert!(state.set_lints(vec![changed]));
        assert_eq!(state.highlighted_lint, Some(0));
        assert_eq!(state.shown_suggestion, None);
    }

    #[test]
    fn static_overlay_stops_requesting_frames() {
        let context = egui::Context::default();
        let mut state = state(vec![lint_at(100.0)]);
        for _ in 0..5 {
            paint_frame(&mut state, &context, 0, Vec::new());
        }
        assert_eq!(
            paint_frame(&mut state, &context, 0, Vec::new()),
            Duration::MAX
        );
    }

    #[test]
    fn sidebar_animation_requests_frames_then_stops() {
        let context = egui::Context::default();
        let mut state = state(vec![lint_at(100.0)]);
        state.open_popup(Some(0), || None);
        for _ in 0..30 {
            paint_frame(&mut state, &context, 0, Vec::new());
        }
        state.shown_suggestion = Some(1);
        assert_eq!(
            paint_frame(&mut state, &context, 0, Vec::new()),
            Duration::ZERO
        );
        for _ in 0..100 {
            paint_frame(&mut state, &context, 0, Vec::new());
        }
        assert_eq!(
            state.current_sidebar_position,
            sidebar_target(&state.lints()[0].lint, Some(1))
        );
        assert_eq!(
            paint_frame(&mut state, &context, 0, Vec::new()),
            Duration::MAX
        );
    }

    #[test]
    fn popup_animation_does_not_repaint_other_monitors() {
        let context = egui::Context::default();
        let mut state = state(vec![lint_at(100.0)]);
        state.open_popup(Some(0), || None);
        state.shown_suggestion = Some(1);
        for _ in 0..5 {
            paint_frame(&mut state, &context, 1, Vec::new());
        }
        assert_eq!(state.current_sidebar_position, FIRST_ROW_OFFSET);
        assert_eq!(
            paint_frame(&mut state, &context, 1, Vec::new()),
            Duration::MAX
        );
    }

    #[test]
    fn applying_suggestion_requests_frame_to_clear_popup() {
        let context = egui::Context::default();
        let mut state = state(vec![lint_at(100.0)]);
        state.open_popup(Some(0), || None);
        for _ in 0..30 {
            paint_frame(&mut state, &context, 0, Vec::new());
        }
        let pos = state.popup_layout().unwrap().list.min + egui::vec2(80.0, 20.0);
        for pressed in [true, false] {
            let delay = paint_frame(
                &mut state,
                &context,
                0,
                vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
            );
            assert_eq!(delay, Duration::ZERO);
        }
        assert_eq!(state.highlighted_lint, None);
        for _ in 0..30 {
            paint_frame(&mut state, &context, 0, Vec::new());
        }
        assert_eq!(
            paint_frame(&mut state, &context, 0, Vec::new()),
            Duration::MAX
        );
    }

    type Writes = Rc<RefCell<Vec<Vec<LineEdit>>>>;
    /// The edits that the next poll of the pending "Fix all" request returns.
    type Ready = Rc<RefCell<Option<Vec<LineEdit>>>>;
    /// The text and the number of visible lints of each started "Fix all" request.
    type Started = Rc<RefCell<Vec<(String, usize)>>>;

    /// `lint_at(x)` in the text field with the text `source`, with a "Fix all" writer that
    /// records its edits in `writes`.
    fn lint_in(x: f64, source: &str, writes: &Writes) -> ActionableLint {
        let mut lint = lint_at(x);
        lint.source_text = source.to_owned();
        let writes = writes.clone();
        lint.with_fix_all_writer(Rc::new(move |edits| {
            writes.borrow_mut().push(edits.to_vec());
            Ok(())
        }))
    }

    fn fix_all_state(lints: Vec<ActionableLint>, ready: &Ready, started: &Started) -> RenderState {
        let ready = ready.clone();
        let started = started.clone();
        RenderState::new(
            lints,
            Box::new(|_, _| {}),
            Box::new(|_| {}),
            Box::new(|_| {}),
            Box::new(|| {}),
            Box::new(move |text, visible| {
                started.borrow_mut().push((text.to_owned(), visible.len()));
                let ready = ready.clone();
                Box::new(move || ready.borrow_mut().take())
            }),
            Box::new(|_| {}),
        )
    }

    fn one_edit() -> Vec<LineEdit> {
        let edit = TextEdit {
            span: Span::new(0, 3),
            text: "the".to_owned(),
        };
        vec![LineEdit {
            combined: edit.clone(),
            parts: vec![edit],
        }]
    }

    #[test]
    fn click_on_fix_all_row_starts_the_working_state() {
        let writes = Writes::default();
        let ready = Ready::default();
        let started = Started::default();
        let lints = vec![
            lint_in(100.0, "teh word", &writes),
            lint_in(300.0, "teh word", &writes),
            lint_in(500.0, "another field", &writes),
        ];
        let context = egui::Context::default();
        let mut state = fix_all_state(lints, &ready, &started);
        state.open_popup(Some(0), || None);
        for _ in 0..30 {
            paint_frame(&mut state, &context, 0, Vec::new());
        }
        assert_eq!(
            state.fix_all_row(0),
            Some(FixAllRow {
                count: 2,
                working: false
            })
        );

        // The row below the two suggestion rows (30 points each).
        let pos = state.popup_layout().unwrap().list.min
            + egui::vec2(80.0, FIRST_ROW_OFFSET + 2.0 * 30.0 + 15.0);
        for pressed in [true, false] {
            let delay = paint_frame(
                &mut state,
                &context,
                0,
                vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
            );
            assert_eq!(delay, Duration::ZERO);
        }

        assert_eq!(*started.borrow(), [("teh word".to_owned(), 2)]);
        assert_eq!(
            state.fix_all_row(0),
            Some(FixAllRow {
                count: 2,
                working: true
            })
        );
        assert_eq!(state.highlighted_lint, Some(0));
        assert!(writes.borrow().is_empty());
        assert!(!state.poll_fix_all());
    }

    #[test]
    fn click_on_fix_all_row_with_ready_edits_draws_the_preview_next() {
        let writes = Writes::default();
        let ready = Ready::new(RefCell::new(Some(one_edit())));
        let context = egui::Context::default();
        let mut state = fix_all_state(
            vec![lint_in(100.0, "teh word", &writes)],
            &ready,
            &Started::default(),
        );
        state.open_popup(Some(0), || None);
        for _ in 0..30 {
            paint_frame(&mut state, &context, 0, Vec::new());
        }
        let row = state.popup_layout().unwrap().list.min
            + egui::vec2(80.0, FIRST_ROW_OFFSET + 2.0 * 30.0 + 15.0);

        paint_frame(&mut state, &context, 0, click_events(row, true));
        let delay = paint_frame(&mut state, &context, 0, click_events(row, false));

        assert!(state.fix_all_preview.is_some());
        assert_eq!(delay, Duration::ZERO);
        assert!(writes.borrow().is_empty());
    }

    #[test]
    fn ready_fix_all_shows_the_preview_and_apply_writes_once() {
        let writes = Writes::default();
        let ready = Ready::default();
        let started = Started::default();
        let mut state = fix_all_state(vec![lint_in(100.0, "teh word", &writes)], &ready, &started);
        state.open_popup(Some(0), || None);
        state.start_fix_all(0);
        assert!(state.has_popup());

        *ready.borrow_mut() = Some(one_edit());
        assert!(state.poll_fix_all());

        assert!(writes.borrow().is_empty());
        assert!(state.has_popup());
        assert!(state.fix_all.is_none());
        let preview = state.fix_all_preview.as_ref().unwrap();
        assert_eq!(preview.edits, one_edit());
        assert_eq!(
            preview.sentences,
            crate::fix_all::preview("teh word", &one_edit())
        );

        state.apply_fix_all_preview();

        assert_eq!(*writes.borrow(), [one_edit()]);
        assert!(!state.has_popup());
        assert!(state.fix_all_preview.is_none());
        assert!(!state.poll_fix_all());
        state.apply_fix_all_preview();
        assert_eq!(writes.borrow().len(), 1);
    }

    #[test]
    fn fix_all_that_is_ready_at_once_shows_the_preview_at_the_click() {
        let writes = Writes::default();
        let ready = Ready::new(RefCell::new(Some(one_edit())));
        let started = Started::default();
        let mut state = fix_all_state(vec![lint_in(100.0, "teh word", &writes)], &ready, &started);
        state.open_popup(Some(0), || None);

        state.start_fix_all(0);

        assert!(writes.borrow().is_empty());
        assert!(state.has_popup());
        assert!(state.fix_all_preview.is_some());
    }

    #[test]
    fn closed_preview_writes_nothing() {
        let close: [fn(&mut RenderState); 3] = [
            // Escape and a click outside dismiss the popup.
            RenderState::dismiss_popup,
            // A click on another underline.
            |state| state.open_popup(Some(1), || None),
            RenderState::close_popup,
        ];
        for close in close {
            let writes = Writes::default();
            let ready = Ready::new(RefCell::new(Some(one_edit())));
            let lints = vec![
                lint_in(100.0, "teh word", &writes),
                lint_in(300.0, "teh word", &writes),
            ];
            let mut state = fix_all_state(lints, &ready, &Started::default());
            state.open_popup(Some(0), || None);
            state.start_fix_all(0);

            close(&mut state);
            state.apply_fix_all_preview();

            assert!(writes.borrow().is_empty());
            assert!(state.fix_all_preview.is_none());
        }
    }

    #[test]
    fn changed_text_during_the_preview_closes_it_and_writes_nothing() {
        let writes = Writes::default();
        let new_writes = Writes::default();
        let ready = Ready::new(RefCell::new(Some(one_edit())));
        let mut state = fix_all_state(
            vec![lint_in(100.0, "teh word", &writes)],
            &ready,
            &Started::default(),
        );
        state.open_popup(Some(0), || None);
        state.start_fix_all(0);
        assert!(state.fix_all_preview.is_some());

        assert!(state.set_lints(vec![lint_in(100.0, "teh words", &new_writes)]));
        state.apply_fix_all_preview();

        assert!(state.fix_all_preview.is_none());
        assert!(!state.has_popup());
        assert!(writes.borrow().is_empty());
        assert!(new_writes.borrow().is_empty());
    }

    #[test]
    fn preview_follows_the_clicked_lint_when_new_lints_arrive() {
        let writes = Writes::default();
        let ready = Ready::new(RefCell::new(Some(one_edit())));
        let mut state = fix_all_state(
            vec![lint_in(100.0, "teh word", &writes)],
            &ready,
            &Started::default(),
        );
        state.open_popup(Some(0), || None);
        state.start_fix_all(0);

        let mut new_lint = lint_in(300.0, "teh word", &writes);
        new_lint.rule_name = "LocalLlm".to_owned();
        new_lint.lint.span = Span::new(4, 8);
        state.set_lints(vec![new_lint, lint_in(100.0, "teh word", &writes)]);

        assert_eq!(state.highlighted_lint, Some(1));
        assert!(state.fix_all_preview.is_some());
    }

    #[test]
    fn edits_that_are_ready_after_the_popup_moved_to_another_field_show_no_preview() {
        let writes = Writes::default();
        let ready = Ready::default();
        let lints = vec![
            lint_in(100.0, "teh word", &writes),
            lint_in(300.0, "another field", &writes),
        ];
        let mut state = fix_all_state(lints, &ready, &Started::default());
        state.open_popup(Some(0), || None);
        state.start_fix_all(0);
        state.open_popup(Some(1), || None);

        *ready.borrow_mut() = Some(one_edit());
        assert!(state.poll_fix_all());

        assert!(state.fix_all_preview.is_none());
        assert_eq!(state.highlighted_lint, Some(1));
        assert!(writes.borrow().is_empty());
    }

    /// Paints the preview of `one_edit()` in "teh word" until its bounds are known, with a
    /// writer that records its edits in `writes`.
    fn painted_preview(context: &egui::Context, writes: &Writes) -> RenderState {
        let ready = Ready::new(RefCell::new(Some(one_edit())));
        let mut state = fix_all_state(
            vec![lint_in(100.0, "teh word", writes)],
            &ready,
            &Started::default(),
        );
        state.open_popup(Some(0), || None);
        state.start_fix_all(0);
        for _ in 0..30 {
            paint_frame(&mut state, context, 0, Vec::new());
        }
        assert!(state.fix_all_preview.is_some());
        state
    }

    /// The primary button events of a click at `pos`.
    fn click_events(pos: egui::Pos2, pressed: bool) -> Vec<egui::Event> {
        vec![
            egui::Event::PointerMoved(pos),
            egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            },
        ]
    }

    fn click_at(state: &mut RenderState, context: &egui::Context, pos: egui::Pos2) {
        for pressed in [true, false] {
            paint_frame(state, context, 0, click_events(pos, pressed));
        }
    }

    /// A point on the first line of the sentences of the preview card at `card`.
    fn previewed_text(card: egui::Rect) -> egui::Pos2 {
        card.left_top() + egui::vec2(60.0, 15.0)
    }

    /// The frame above the clickable preview text.
    fn preview_border(card: egui::Rect) -> egui::Pos2 {
        card.left_top() + egui::vec2(60.0, 1.0)
    }

    type PreviewEvents = Rc<RefCell<Vec<(&'static str, serde_json::Value)>>>;

    fn capture_preview_diagnostics(state: &mut RenderState) -> PreviewEvents {
        let events = PreviewEvents::default();
        let captured = events.clone();
        state.report_action = Box::new(move |action| {
            if let UserAction::Diagnostic { stage, data } = action {
                captured.borrow_mut().push((stage, data.clone()));
            }
        });
        events
    }

    fn traced_click(state: &mut RenderState, context: &egui::Context, pos: egui::Pos2) {
        for pressed in [true, false] {
            state.record_preview_input(
                "native_overlay",
                pressed,
                Some(pos),
                serde_json::json!({"egui_consumed": true}),
            );
            paint_frame(state, context, 0, click_events(pos, pressed));
        }
    }

    #[test]
    fn preview_click_diagnostics_link_input_dispatch_and_native_writer() {
        let context = egui::Context::default();
        let writes = Writes::default();
        let mut state = painted_preview(&context, &writes);
        let writer_context = Rc::new(RefCell::new(None));
        let captured = writer_context.clone();
        state.last_lints = Some(vec![
            lint_in(100.0, "teh word", &writes).with_fix_all_writer(Rc::new(move |_| {
                *captured.borrow_mut() = crate::preview_diagnostics::current();
                Ok(())
            })),
        ]);
        let events = capture_preview_diagnostics(&mut state);
        let pos = previewed_text(state.popup_layout().unwrap().list);
        traced_click(&mut state, &context, pos);

        let events = events.borrow();
        let press = &events
            .iter()
            .find(|(stage, data)| *stage == "preview_input" && data["pressed"] == true)
            .unwrap()
            .1;
        let release = &events
            .iter()
            .find(|(stage, data)| *stage == "preview_input" && data["pressed"] == false)
            .unwrap()
            .1;
        let requested = &events
            .iter()
            .find(|(stage, _)| *stage == "preview_apply_requested")
            .unwrap()
            .1;
        let finished = &events
            .iter()
            .find(|(stage, _)| *stage == "preview_apply_finished")
            .unwrap()
            .1;
        assert_eq!(press["input_id"], release["input_id"]);
        assert_eq!(press["input_id"], requested["input_id"]);
        assert_eq!(press["preview_id"], requested["preview_id"]);
        assert_eq!(requested["apply_id"], finished["apply_id"]);
        assert_eq!(finished["outcome"], "written");
        assert_eq!(
            finished["apply_id"].as_u64(),
            writer_context.borrow().map(|value| value.apply_id)
        );
        assert!(
            events
                .iter()
                .any(|(stage, data)| *stage == "preview_render_input"
                    && data["candidate_action"] == "Apply"
                    && data["discarded"] == false)
        );
        assert!(crate::preview_diagnostics::current().is_none());
    }

    #[test]
    fn preview_click_while_checking_is_logged_without_a_write() {
        let context = egui::Context::default();
        let writes = Writes::default();
        let mut state = painted_preview(&context, &writes);
        let actions = popup_actions(&state.lints()[0].lint, "teh word");
        let preview = state.fix_all_preview.as_mut().unwrap();
        preview.actions = Some(actions);
        preview.checking = 1;
        state.invalidate_popup_bounds();
        for _ in 0..3 {
            paint_frame(&mut state, &context, 0, Vec::new());
        }
        let events = capture_preview_diagnostics(&mut state);
        let pos = previewed_text(state.popup_layout().unwrap().list);
        traced_click(&mut state, &context, pos);

        assert!(writes.borrow().is_empty());
        assert!(events.borrow().iter().any(|(stage, data)| {
            *stage == "preview_render_input"
                && data["enabled"] == false
                && data["checking"] == 1
                && data["events"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|event| event["in_sentences"] == true && event["pressed"] == false)
        }));
        // The defensive action guard must also explain a blocked programmatic dispatch.
        state.apply_fix_all_preview();
        assert!(
            events
                .borrow()
                .iter()
                .any(|(stage, data)| *stage == "preview_apply_blocked"
                    && data["reason"] == "waiting_for_llm")
        );
    }

    #[test]
    fn discarded_preview_input_is_logged_instead_of_silently_disappearing() {
        let context = egui::Context::default();
        let writes = Writes::default();
        let mut state = painted_preview(&context, &writes);
        let pos = previewed_text(state.popup_layout().unwrap().list);
        let events = capture_preview_diagnostics(&mut state);
        state.invalidate_popup_bounds();
        state.record_preview_input("native_overlay", true, Some(pos), serde_json::json!({}));
        let mut input = click_events(pos, true);
        input.extend(click_events(pos, false));
        paint_frame(&mut state, &context, 0, input);

        assert!(writes.borrow().is_empty());
        assert!(
            events
                .borrow()
                .iter()
                .any(|(stage, data)| *stage == "preview_render_input" && data["discarded"] == true)
        );
        assert!(
            !events
                .borrow()
                .iter()
                .any(|(stage, _)| *stage == "preview_apply_finished")
        );
    }

    #[test]
    fn preview_write_failure_has_a_correlated_outcome() {
        let context = egui::Context::default();
        let writes = Writes::default();
        let mut state = painted_preview(&context, &writes);
        state.last_lints = Some(vec![
            lint_in(100.0, "teh word", &writes)
                .with_fix_all_writer(Rc::new(|_| Err("selection did not match".to_owned()))),
        ]);
        let events = capture_preview_diagnostics(&mut state);
        let pos = previewed_text(state.popup_layout().unwrap().list);
        traced_click(&mut state, &context, pos);
        assert!(
            events
                .borrow()
                .iter()
                .any(|(stage, data)| *stage == "preview_apply_finished"
                    && data["outcome"] == "write_failed"
                    && data["error"] == "selection did not match")
        );
        assert!(crate::preview_diagnostics::current().is_none());
    }

    #[test]
    fn unchanged_preview_frames_do_not_generate_diagnostics() {
        let context = egui::Context::default();
        let mut state = painted_preview(&context, &Writes::default());
        let events = capture_preview_diagnostics(&mut state);
        for _ in 0..30 {
            paint_frame(&mut state, &context, 0, Vec::new());
        }
        assert!(events.borrow().is_empty());
    }

    #[test]
    fn preview_card_replaces_both_lint_cards() {
        let context = egui::Context::default();
        let state = painted_preview(&context, &Writes::default());

        let layout = state.popup_layout().unwrap();
        assert!(layout.list.width() > 300.0);
        assert!(!layout.flyout.is_positive());
        assert_eq!(
            state.hit_target_at_pos(layout.list.center()),
            HitTarget::Popup
        );
        assert!(state.click_closes_popup(EMPTY_SPOT));
    }

    #[test]
    fn click_on_the_previewed_text_writes_the_previewed_edits() {
        let context = egui::Context::default();
        let writes = Writes::default();
        let mut state = painted_preview(&context, &writes);
        let card = state.popup_layout().unwrap().list;

        click_at(&mut state, &context, previewed_text(card));

        assert_eq!(*writes.borrow(), [one_edit()]);
        assert!(!state.has_popup());
    }

    #[test]
    fn click_on_the_border_of_the_preview_does_nothing() {
        let context = egui::Context::default();
        let writes = Writes::default();
        let mut state = painted_preview(&context, &writes);
        let card = state.popup_layout().unwrap().list;

        click_at(&mut state, &context, preview_border(card));

        assert!(writes.borrow().is_empty());
        assert!(state.has_popup());
        assert!(state.fix_all_preview.is_some());
    }

    #[test]
    fn click_in_the_first_frame_of_the_preview_does_nothing() {
        let context = egui::Context::default();
        let writes = Writes::default();
        let mut state = painted_preview(&context, &writes);
        let apply = previewed_text(state.popup_layout().unwrap().list);

        // The preview appears again: its first frame must not take the click.
        state.invalidate_popup_bounds();
        let mut events = click_events(apply, true);
        events.extend(click_events(apply, false));
        paint_frame(&mut state, &context, 0, events);

        assert!(writes.borrow().is_empty());
        assert!(state.fix_all_preview.is_some());
    }

    #[test]
    fn changed_text_during_fix_all_writes_nothing() {
        let writes = Writes::default();
        let new_writes = Writes::default();
        let ready = Ready::default();
        let started = Started::default();
        let mut state = fix_all_state(vec![lint_in(100.0, "teh word", &writes)], &ready, &started);
        state.open_popup(Some(0), || None);
        state.start_fix_all(0);

        state.set_lints(vec![lint_in(100.0, "teh words", &new_writes)]);
        *ready.borrow_mut() = Some(one_edit());
        assert!(state.poll_fix_all());

        assert!(writes.borrow().is_empty());
        assert!(new_writes.borrow().is_empty());
        assert!(state.fix_all.is_none());
    }

    #[test]
    fn popup_follows_the_clicked_lint_while_fix_all_waits() {
        let writes = Writes::default();
        let ready = Ready::default();
        let started = Started::default();
        let mut state = fix_all_state(vec![lint_in(100.0, "teh word", &writes)], &ready, &started);
        state.open_popup(Some(0), || None);
        state.start_fix_all(0);

        // A new LLM lint arrives before the clicked lint.
        let mut new_lint = lint_in(300.0, "teh word", &writes);
        new_lint.rule_name = "LocalLlm".to_owned();
        new_lint.lint.span = Span::new(4, 8);
        state.set_lints(vec![new_lint, lint_in(100.0, "teh word", &writes)]);

        assert_eq!(state.highlighted_lint, Some(1));
        assert_eq!(state.fix_all_row(1).map(|row| row.working), Some(true));
    }

    #[test]
    fn dismissed_popup_cancels_fix_all() {
        let writes = Writes::default();
        let ready = Ready::default();
        let started = Started::default();
        let mut state = fix_all_state(vec![lint_in(100.0, "teh word", &writes)], &ready, &started);
        state.open_popup(Some(0), || None);
        state.start_fix_all(0);

        state.dismiss_popup();
        *ready.borrow_mut() = Some(one_edit());

        assert!(!state.poll_fix_all());
        assert!(writes.borrow().is_empty());
        assert!(!state.has_popup());
    }

    type Reported = Rc<RefCell<Vec<UserAction>>>;

    /// A state whose "Fix all" requests return the edits in `ready`, and that records each
    /// reported action in `reported`.
    fn reporting_state(
        lints: Vec<ActionableLint>,
        ready: &Ready,
        reported: &Reported,
    ) -> RenderState {
        let ready = ready.clone();
        let reported = reported.clone();
        RenderState::new(
            lints,
            Box::new(|_, _| {}),
            Box::new(|_| {}),
            Box::new(|_| {}),
            Box::new(|| {}),
            Box::new(move |_, _| {
                let ready = ready.clone();
                Box::new(move || ready.borrow_mut().take())
            }),
            Box::new(move |action| {
                if !matches!(action, UserAction::Diagnostic { .. }) {
                    reported.borrow_mut().push(action.clone());
                }
            }),
        )
    }

    #[test]
    fn each_popup_action_is_reported_once_with_its_lint() {
        let lint = lint_at(100.0);
        let (rule_name, source_text) = (lint.rule_name.clone(), lint.source_text.clone());
        let the = Suggestion::ReplaceWith("the".chars().collect());
        let cases = [
            (
                LintCardAction::ApplySuggestion(the.clone()),
                UserAction::Applied {
                    rule_name: rule_name.clone(),
                    lint: lint.lint.clone(),
                    source_text: source_text.clone(),
                    suggestion: the,
                },
            ),
            (
                LintCardAction::IgnoreLint,
                UserAction::Ignored {
                    rule_name: rule_name.clone(),
                    lint: lint.lint.clone(),
                    source_text: source_text.clone(),
                },
            ),
            (
                LintCardAction::AddToDictionary,
                UserAction::AddedToDictionary {
                    rule_name: rule_name.clone(),
                    lint: lint.lint.clone(),
                    source_text: source_text.clone(),
                    word: "teh".to_owned(),
                },
            ),
            (
                LintCardAction::DisableRule,
                UserAction::RuleDisabled {
                    rule_name,
                    lint: lint.lint.clone(),
                    source_text,
                },
            ),
        ];

        for (action, expected) in cases {
            let reported = Reported::default();
            let mut state = reporting_state(vec![lint_at(100.0)], &Ready::default(), &reported);
            state.open_popup(Some(0), || None);

            state.handle_action(0, action);

            assert_eq!(*reported.borrow(), [expected]);
            assert!(!state.has_popup());
        }
    }

    #[test]
    fn popup_actions_without_a_change_are_not_reported() {
        let reported = Reported::default();
        let mut state = reporting_state(vec![lint_at(100.0)], &Ready::default(), &reported);
        state.open_popup(Some(0), || None);

        state.handle_action(0, LintCardAction::HoverSuggestion(1));
        state.handle_action(0, LintCardAction::OpenSettings);
        state.open_popup(Some(0), || None);
        state.handle_action(0, LintCardAction::Close);

        assert!(reported.borrow().is_empty());
    }

    /// Starts "Fix all" on a lint in "teh word" whose writer returns `write`, runs `then`, and
    /// returns the reported actions.
    fn fix_all_reports(
        ready: Option<Vec<LineEdit>>,
        write: Result<(), String>,
        then: impl FnOnce(&mut RenderState, &Ready),
    ) -> Vec<UserAction> {
        let writes = Writes::default();
        let mut lint = lint_in(100.0, "teh word", &writes);
        let writer_writes = writes.clone();
        lint = lint.with_fix_all_writer(Rc::new(move |edits| {
            writer_writes.borrow_mut().push(edits.to_vec());
            write.clone()
        }));
        let ready_now = Ready::new(RefCell::new(ready));
        let reported = Reported::default();
        let mut state = reporting_state(vec![lint], &ready_now, &reported);
        state.open_popup(Some(0), || None);

        state.start_fix_all(0);
        then(&mut state, &ready_now);

        reported.take()
    }

    fn fix_all_action(result: FixAllResult) -> UserAction {
        UserAction::FixAll {
            source_text: "teh word".to_owned(),
            result,
        }
    }

    #[test]
    fn applied_preview_is_reported_with_its_edits() {
        let reported = fix_all_reports(Some(one_edit()), Ok(()), |state, _| {
            state.apply_fix_all_preview()
        });

        assert_eq!(
            reported,
            [
                fix_all_action(FixAllResult::PreviewShown(one_edit())),
                fix_all_action(FixAllResult::Written(one_edit()))
            ]
        );
    }

    #[test]
    fn failed_fix_all_write_is_reported_with_the_error() {
        let reported =
            fix_all_reports(Some(one_edit()), Err("no access".to_owned()), |state, _| {
                state.apply_fix_all_preview()
            });

        assert_eq!(
            reported,
            [
                fix_all_action(FixAllResult::PreviewShown(one_edit())),
                fix_all_action(FixAllResult::WriteFailed {
                    edits: one_edit(),
                    error: "no access".to_owned()
                })
            ]
        );
    }

    #[test]
    fn cancelled_preview_is_reported_with_its_edits() {
        let reported = fix_all_reports(Some(one_edit()), Ok(()), |state, _| state.dismiss_popup());

        assert_eq!(
            reported,
            [
                fix_all_action(FixAllResult::PreviewShown(one_edit())),
                fix_all_action(FixAllResult::PreviewCancelled(one_edit()))
            ]
        );
    }

    #[test]
    fn text_change_during_the_preview_is_reported_once() {
        let reported = fix_all_reports(Some(one_edit()), Ok(()), |state, _| {
            state.set_lints(vec![lint_in(100.0, "teh words", &Writes::default())]);
            state.dismiss_popup();
        });

        assert_eq!(
            reported,
            [
                fix_all_action(FixAllResult::PreviewShown(one_edit())),
                fix_all_action(FixAllResult::TextChanged)
            ]
        );
    }

    #[test]
    fn fix_all_without_edits_is_reported_as_nothing_to_fix() {
        let reported = fix_all_reports(Some(Vec::new()), Ok(()), |_, _| {});

        assert_eq!(reported, [fix_all_action(FixAllResult::NothingToFix)]);
    }

    #[test]
    fn fix_all_after_a_text_change_is_reported_as_text_changed() {
        let reported = fix_all_reports(None, Ok(()), |state, ready| {
            state.set_lints(vec![lint_in(100.0, "teh words", &Writes::default())]);
            *ready.borrow_mut() = Some(one_edit());
            state.poll_fix_all();
        });

        assert_eq!(reported, [fix_all_action(FixAllResult::TextChanged)]);
    }

    #[test]
    fn cancelled_and_busy_fix_all_are_reported() {
        let reported = fix_all_reports(None, Ok(()), |state, _| state.dismiss_popup());
        assert_eq!(reported, [fix_all_action(FixAllResult::Cancelled)]);

        let reported = fix_all_reports(None, Ok(()), |state, _| state.start_fix_all(0));
        assert_eq!(reported, [fix_all_action(FixAllResult::Busy)]);
    }

    /// The fixes that the next polls of an LLM-only preview return, in order.
    type Updates = Rc<RefCell<std::collections::VecDeque<LlmOnlyEdits>>>;
    type Applied = Rc<RefCell<Vec<Suggestion>>>;
    type Words = Rc<RefCell<Vec<String>>>;

    /// An LLM lint on "teh" in "teh word" with the fix "the", a writer that records its edits
    /// in `writes`, and a suggestion callback that records the applied suggestion in `applied`.
    fn llm_lint(writes: &Writes, applied: &Applied) -> ActionableLint {
        let applied = applied.clone();
        let writes = writes.clone();
        ActionableLint::new(
            Rect::new(100.0, 100.0, 40.0, 20.0),
            harper_llm::LLM_ORIGIN_TAG.to_owned(),
            Lint {
                span: Span::new(0, 3),
                message: "[LLM] Spelling.".to_owned(),
                suggestions: vec![Suggestion::ReplaceWith("the".chars().collect())],
                ..Lint::default()
            },
            "teh word".to_owned(),
            move |suggestion| applied.borrow_mut().push(suggestion),
        )
        .with_fix_all_writer(Rc::new(move |edits| {
            writes.borrow_mut().push(edits.to_vec());
            Ok(())
        }))
    }

    /// A state in the LLM-only mode when `active`. Its previews return the fixes in `updates`,
    /// it records the words added to the dictionary in `words` and the reported actions in
    /// `reported`.
    fn llm_only_state(
        lints: Vec<ActionableLint>,
        active: bool,
        updates: &Updates,
        words: &Words,
        reported: &Reported,
    ) -> RenderState {
        let updates = updates.clone();
        let words = words.clone();
        let reported = reported.clone();
        RenderState::new(
            lints,
            Box::new(|_, _| {}),
            Box::new(move |word| words.borrow_mut().push(word.to_owned())),
            Box::new(|_| {}),
            Box::new(|| {}),
            Box::new(|_, _| Box::new(|| None)),
            Box::new(move |action| {
                if !matches!(action, UserAction::Diagnostic { .. }) {
                    reported.borrow_mut().push(action.clone());
                }
            }),
        )
        .with_llm_only(LlmOnlyHooks {
            is_active: Box::new(move || active),
            start_preview: Box::new(move |text, visible| {
                assert_eq!(text, "teh word");
                assert_eq!(visible.len(), 1);
                let updates = updates.clone();
                Box::new(move || updates.borrow_mut().pop_front())
            }),
        })
    }

    fn ready_edits(edits: Vec<LineEdit>, checking: usize) -> Updates {
        Rc::new(RefCell::new(
            [LlmOnlyEdits { edits, checking }].into_iter().collect(),
        ))
    }

    #[test]
    fn proofreading_pencil_opens_an_independent_preview_and_writes_only_changed_words() {
        let writes = Writes::default();
        let written = writes.clone();
        let reported = Reported::default();
        let lint = ActionableLint::new(
            Rect::new(300.0, 100.0, 16.0, 16.0),
            harper_llm::PROOFREADING_ORIGIN_TAG.to_owned(),
            Lint {
                span: Span::new(0, 14),
                message: "[Proofread] Natural collocation.".to_owned(),
                suggestions: vec![Suggestion::ReplaceWith("I took a photo.".chars().collect())],
                ..Lint::default()
            },
            "I did a photo.".to_owned(),
            |_| panic!("a rewrite must use minimal range edits"),
        )
        .with_fix_all_writer(Rc::new(move |edits| {
            written.borrow_mut().push(edits.to_vec());
            Ok(())
        }));
        // The pencil also works when the LLM-only grammar experiment is off.
        let mut state = llm_only_state(
            vec![lint],
            false,
            &Updates::default(),
            &Words::default(),
            &reported,
        );
        assert_eq!(
            state.hit_target_at_pos(egui::pos2(308.0, 108.0)),
            HitTarget::Proofreading(0)
        );
        state.set_highlighted_lint(Some(0));
        let preview = state.fix_all_preview.as_ref().unwrap();
        assert!(preview.proofreading.is_some());
        assert!(preview.actions.is_none());
        assert!(writes.borrow().is_empty());
        state.run_preview_action(0, PreviewAction::Apply);
        assert_eq!(writes.borrow().len(), 1);
        assert_eq!(
            writes.borrow()[0][0].parts[0],
            crate::fix_all::TextEdit {
                span: Span::new(2, 5),
                text: "took".to_owned()
            }
        );
        assert!(
            matches!(&reported.borrow()[0], UserAction::Applied { rule_name, .. } if rule_name == harper_llm::PROOFREADING_ORIGIN_TAG)
        );
        assert!(!state.has_popup());
    }

    #[test]
    fn proofreading_preview_closes_without_writing_after_a_text_change() {
        let writes = Writes::default();
        let written = writes.clone();
        let lint = ActionableLint::new(
            Rect::new(300.0, 100.0, 16.0, 16.0),
            harper_llm::PROOFREADING_ORIGIN_TAG.to_owned(),
            Lint {
                span: Span::new(0, 14),
                message: "[Proofread] Natural collocation.".to_owned(),
                suggestions: vec![Suggestion::ReplaceWith("I took a photo.".chars().collect())],
                ..Lint::default()
            },
            "I did a photo.".to_owned(),
            |_| {},
        )
        .with_fix_all_writer(Rc::new(move |edits| {
            written.borrow_mut().push(edits.to_vec());
            Ok(())
        }));
        let mut state = llm_only_state(
            vec![lint],
            false,
            &Updates::default(),
            &Words::default(),
            &Reported::default(),
        );
        state.set_highlighted_lint(Some(0));
        state.set_lints(Vec::new());
        state.apply_fix_all_preview();
        assert!(writes.borrow().is_empty());
        assert!(!state.has_popup());
    }

    #[test]
    fn llm_only_click_opens_the_preview_with_the_two_actions_at_once() {
        let reported = Reported::default();
        let mut state = llm_only_state(
            vec![llm_lint(&Writes::default(), &Applied::default())],
            true,
            &ready_edits(one_edit(), 0),
            &Words::default(),
            &reported,
        );

        state.set_highlighted_lint(Some(0));

        let preview = state.fix_all_preview.as_ref().unwrap();
        assert_eq!(preview.edits, one_edit());
        assert_eq!(preview.checking, 0);
        assert!(preview.live.is_none());
        assert_eq!(
            preview.actions,
            Some(PopupActions {
                fix_this_only: Some((
                    Suggestion::ReplaceWith("the".chars().collect()),
                    "Fix only: the".to_owned()
                )),
                dictionary_word: Some("teh".to_owned()),
            })
        );
        assert_eq!(
            *reported.borrow(),
            [fix_all_action(FixAllResult::PreviewShown(one_edit()))]
        );
    }

    #[test]
    fn without_the_llm_only_mode_the_click_shows_the_lint_card() {
        let reported = Reported::default();
        let mut state = llm_only_state(
            vec![llm_lint(&Writes::default(), &Applied::default())],
            false,
            &ready_edits(one_edit(), 0),
            &Words::default(),
            &reported,
        );

        state.set_highlighted_lint(Some(0));

        assert!(state.has_popup());
        assert!(state.fix_all_preview.is_none());
        assert!(reported.borrow().is_empty());
    }

    #[test]
    fn llm_only_apply_writes_all_fixes() {
        let writes = Writes::default();
        let applied = Applied::default();
        let mut state = llm_only_state(
            vec![llm_lint(&writes, &applied)],
            true,
            &ready_edits(one_edit(), 0),
            &Words::default(),
            &Reported::default(),
        );
        state.set_highlighted_lint(Some(0));

        state.run_preview_action(0, PreviewAction::Apply);

        assert_eq!(*writes.borrow(), [one_edit()]);
        assert!(applied.borrow().is_empty());
        assert!(!state.has_popup());
    }

    #[test]
    fn llm_only_fix_this_only_applies_the_clicked_fix_only() {
        let writes = Writes::default();
        let applied = Applied::default();
        let reported = Reported::default();
        let mut state = llm_only_state(
            vec![llm_lint(&writes, &applied)],
            true,
            &ready_edits(one_edit(), 0),
            &Words::default(),
            &reported,
        );
        state.set_highlighted_lint(Some(0));

        state.run_preview_action(0, PreviewAction::FixThisOnly);

        assert_eq!(
            *applied.borrow(),
            [Suggestion::ReplaceWith("the".chars().collect())]
        );
        assert!(writes.borrow().is_empty());
        assert!(!state.has_popup());
        assert!(matches!(reported.borrow()[1], UserAction::Applied { .. }));
        assert_eq!(
            reported.borrow()[2],
            fix_all_action(FixAllResult::PreviewCancelled(one_edit()))
        );
    }

    #[test]
    fn llm_only_add_to_dictionary_adds_the_clicked_word() {
        let writes = Writes::default();
        let words = Words::default();
        let reported = Reported::default();
        let mut state = llm_only_state(
            vec![llm_lint(&writes, &Applied::default())],
            true,
            &ready_edits(one_edit(), 0),
            &words,
            &reported,
        );
        state.set_highlighted_lint(Some(0));

        state.run_preview_action(0, PreviewAction::AddToDictionary);

        assert_eq!(*words.borrow(), ["teh"]);
        assert!(writes.borrow().is_empty());
        assert!(!state.has_popup());
        assert!(matches!(
            &reported.borrow()[1],
            UserAction::AddedToDictionary { word, .. } if word == "teh"
        ));
    }

    #[test]
    fn llm_only_preview_closed_by_escape_or_a_text_change_writes_nothing() {
        let close: [fn(&mut RenderState, &Writes); 2] = [
            |state, _| state.dismiss_popup(),
            |state, writes| {
                state.set_lints(vec![lint_in(100.0, "teh words", writes)]);
            },
        ];
        for close in close {
            let writes = Writes::default();
            let mut state = llm_only_state(
                vec![llm_lint(&writes, &Applied::default())],
                true,
                &ready_edits(one_edit(), 0),
                &Words::default(),
                &Reported::default(),
            );
            state.set_highlighted_lint(Some(0));

            close(&mut state, &writes);
            state.apply_fix_all_preview();

            assert!(writes.borrow().is_empty());
            assert!(state.fix_all_preview.is_none());
        }
    }

    #[test]
    fn llm_only_preview_waits_for_all_sentences_then_one_click_writes_every_fix() {
        let writes = Writes::default();
        let updates = ready_edits(one_edit(), 1);
        let mut state = llm_only_state(
            vec![llm_lint(&writes, &Applied::default())],
            true,
            &updates,
            &Words::default(),
            &Reported::default(),
        );
        state.set_highlighted_lint(Some(0));
        state.run_preview_action(0, PreviewAction::Apply);
        assert!(writes.borrow().is_empty());
        assert_eq!(state.fix_all_preview.as_ref().unwrap().checking, 1);

        let all_edits = crate::fix_all::line_edits(
            "teh word",
            &[
                crate::fix_all::TextEdit {
                    span: Span::new(0, 3),
                    text: "the".to_owned(),
                },
                crate::fix_all::TextEdit {
                    span: Span::new(4, 8),
                    text: "words".to_owned(),
                },
            ],
        );
        updates.borrow_mut().push_back(LlmOnlyEdits {
            edits: all_edits.clone(),
            checking: 0,
        });
        assert!(state.poll_fix_all());
        state.run_preview_action(0, PreviewAction::Apply);
        assert_eq!(*writes.borrow(), [all_edits]);
        assert!(state.fix_all_preview.is_none());
    }

    #[test]
    fn llm_only_preview_shows_new_fixes_when_waiting_sentences_are_checked() {
        let updates = ready_edits(Vec::new(), 2);
        let mut state = llm_only_state(
            vec![llm_lint(&Writes::default(), &Applied::default())],
            true,
            &updates,
            &Words::default(),
            &Reported::default(),
        );
        state.set_highlighted_lint(Some(0));
        assert_eq!(state.fix_all_preview.as_ref().unwrap().checking, 2);
        // No new result yet.
        assert!(!state.poll_fix_all());

        updates.borrow_mut().push_back(LlmOnlyEdits {
            edits: one_edit(),
            checking: 0,
        });
        assert!(state.poll_fix_all());

        let preview = state.fix_all_preview.as_ref().unwrap();
        assert_eq!(preview.edits, one_edit());
        assert_eq!(
            preview.sentences,
            crate::fix_all::preview("teh word", &one_edit())
        );
        assert_eq!(preview.checking, 0);
        assert!(preview.live.is_none());
        assert!(state.popup_layout().is_none());
        assert!(!state.poll_fix_all());
    }

    #[test]
    fn llm_only_click_without_fixes_shows_the_lint_card() {
        let reported = Reported::default();
        let mut state = llm_only_state(
            vec![llm_lint(&Writes::default(), &Applied::default())],
            true,
            &ready_edits(Vec::new(), 0),
            &Words::default(),
            &reported,
        );

        state.set_highlighted_lint(Some(0));

        assert!(state.has_popup());
        assert!(state.fix_all_preview.is_none());
        assert_eq!(
            *reported.borrow(),
            [fix_all_action(FixAllResult::NothingToFix)]
        );
    }

    #[test]
    fn click_on_fix_this_only_in_the_painted_llm_only_preview() {
        let context = egui::Context::default();
        let applied = Applied::default();
        let mut state = llm_only_state(
            vec![llm_lint(&Writes::default(), &applied)],
            true,
            &ready_edits(one_edit(), 1),
            &Words::default(),
            &Reported::default(),
        );
        state.set_highlighted_lint(Some(0));
        for _ in 0..30 {
            paint_frame(&mut state, &context, 0, Vec::new());
        }
        let card = state.popup_layout().unwrap().list;

        // The actions row (32 points) is at the bottom of the card.
        click_at(
            &mut state,
            &context,
            card.left_bottom() + egui::vec2(40.0, -17.0),
        );

        assert_eq!(
            *applied.borrow(),
            [Suggestion::ReplaceWith("the".chars().collect())]
        );
        assert!(!state.has_popup());
    }

    #[test]
    fn lint_without_writer_has_no_fix_all_row() {
        let state = state(vec![lint_at(100.0)]);
        assert_eq!(state.fix_all_row(0), None);
    }

    #[test]
    fn fix_all_row_makes_the_list_one_row_taller() {
        let state = painted_popup(vec![lint_at(100.0)]);
        let without = state.popup_layout().unwrap().list.height();

        let writes = Writes::default();
        let with = painted_popup_of(fix_all_state(
            vec![lint_in(100.0, "teh word", &writes)],
            &Ready::default(),
            &Started::default(),
        ))
        .popup_layout()
        .unwrap()
        .list
        .height();

        assert_eq!(with, without + 30.0);
    }

    /// A point on the built-in display far from `lint_at(100.0)` and from its popup.
    const EMPTY_SPOT: egui::Pos2 = egui::pos2(1400.0, 900.0);

    /// Opens the popup of the first lint and paints it until its bounds are known.
    fn painted_popup(lints: Vec<ActionableLint>) -> RenderState {
        painted_popup_of(state(lints))
    }

    fn painted_popup_of(mut state: RenderState) -> RenderState {
        let context = egui::Context::default();
        state.open_popup(Some(0), || None);
        for _ in 0..5 {
            paint_frame(&mut state, &context, 0, Vec::new());
        }
        assert!(state.popup_layout().is_some());
        state
    }

    #[test]
    fn click_outside_painted_popup_closes_it() {
        let state = painted_popup(vec![lint_at(100.0)]);
        assert_eq!(state.hit_target_at_pos(EMPTY_SPOT), HitTarget::None);
        assert!(state.click_closes_popup(EMPTY_SPOT));
    }

    #[test]
    fn click_inside_popup_keeps_it() {
        let state = painted_popup(vec![lint_at(100.0)]);
        let layout = state.popup_layout().unwrap();
        for pos in [layout.list.center(), layout.flyout.center()] {
            assert_eq!(state.hit_target_at_pos(pos), HitTarget::Popup);
            assert!(!state.click_closes_popup(pos));
        }
    }

    #[test]
    fn click_on_lint_is_left_to_lint_selection() {
        let mut other = lint_near_bottom();
        other.rect.x = 1200.0;
        let state = painted_popup(vec![lint_at(100.0), other]);
        let on_other = egui::pos2(1210.0, 950.0);
        let on_own = egui::pos2(110.0, 110.0);
        assert_eq!(state.hit_target_at_pos(on_other), HitTarget::Lint(1));
        assert_eq!(state.hit_target_at_pos(on_own), HitTarget::Lint(0));
        assert!(!state.click_closes_popup(on_other));
        assert!(!state.click_closes_popup(on_own));
    }

    #[test]
    fn click_while_popup_bounds_are_unknown_keeps_popup() {
        let mut state = state(vec![lint_at(100.0)]);
        state.open_popup(Some(0), || None);
        assert!(!state.click_closes_popup(EMPTY_SPOT));

        let mut state = painted_popup(vec![lint_at(100.0)]);
        state.invalidate_popup_bounds();
        assert!(!state.click_closes_popup(EMPTY_SPOT));
        assert!(state.has_popup());
    }

    #[test]
    fn click_without_popup_closes_nothing() {
        let mut state = painted_popup(vec![lint_at(100.0)]);
        state.close_popup();
        assert!(!state.has_popup());
        assert!(!state.click_closes_popup(EMPTY_SPOT));
    }

    /// A lint near the bottom of the built-in display, like a word in a chat's message field.
    fn lint_near_bottom() -> ActionableLint {
        let mut lint = lint_at(100.0);
        lint.rect.y = 940.0;
        lint
    }

    #[test]
    fn flyout_near_screen_bottom_is_drawn_next_to_list() {
        let context = egui::Context::default();
        let mut state = state(vec![lint_near_bottom()]);
        state.open_popup(Some(0), || None);
        for _ in 0..5 {
            paint_frame(&mut state, &context, 0, Vec::new());
        }

        // The drawn flyout is taller than the list, so it ends at the list's bottom edge. With the
        // maximum card height, it would end hundreds of points higher.
        let layout = state.popup_layout().unwrap();
        assert!(layout.flyout.height() > layout.list.height());
        assert!(
            layout.list.bottom() <= 940.0,
            "the list opens above the word"
        );
        assert_eq!(layout.flyout.height(), state.flyout_height.unwrap());
        assert_eq!(layout.flyout.bottom(), layout.list.bottom());
    }

    /// Checks that the drawn flyout of a popup above the word ends at the list's bottom edge.
    fn assert_flyout_next_to_list(state: &RenderState) {
        let layout = state.popup_layout().unwrap();
        assert!(layout.flyout.height() > layout.list.height());
        assert_eq!(layout.flyout.bottom(), layout.list.bottom());
    }

    #[test]
    fn first_frame_of_popup_draws_flyout_next_to_list() {
        let context = egui::Context::default();
        let mut state = state(vec![lint_near_bottom()]);
        state.open_popup(Some(0), || None);

        paint_frame(&mut state, &context, 0, Vec::new());

        assert_flyout_next_to_list(&state);
    }

    #[test]
    fn switching_popups_draws_flyout_next_to_list_in_first_frame() {
        let context = egui::Context::default();
        let mut other = lint_near_bottom();
        other.rect.x = 600.0;
        let mut state = state(vec![lint_near_bottom(), other]);
        state.open_popup(Some(0), || None);
        // egui's own animations, such as the card fade-in, request frames for a short time.
        for _ in 0..40 {
            paint_frame(&mut state, &context, 0, Vec::new());
        }
        assert_eq!(
            paint_frame(&mut state, &context, 0, Vec::new()),
            Duration::MAX
        );

        state.open_popup(Some(1), || None);
        paint_frame(&mut state, &context, 0, Vec::new());

        assert_eq!(state.popup_layout().unwrap().list.left(), 600.0);
        assert_flyout_next_to_list(&state);
    }

    #[test]
    fn without_second_pass_new_flyout_height_requests_one_frame() {
        let context = egui::Context::default();
        context.options_mut(|options| options.max_passes = 1.try_into().unwrap());
        let mut other = lint_near_bottom();
        other.rect.x = 600.0;
        let mut state = state(vec![lint_near_bottom(), other]);
        state.open_popup(Some(0), || None);
        for _ in 0..40 {
            paint_frame(&mut state, &context, 0, Vec::new());
        }
        assert_eq!(
            paint_frame(&mut state, &context, 0, Vec::new()),
            Duration::MAX
        );

        state.open_popup(Some(1), || None);
        assert_eq!(
            paint_frame(&mut state, &context, 0, Vec::new()),
            Duration::ZERO
        );
        paint_frame(&mut state, &context, 0, Vec::new());
        assert_flyout_next_to_list(&state);
        assert_eq!(
            paint_frame(&mut state, &context, 0, Vec::new()),
            Duration::MAX
        );
    }

    #[test]
    fn discarded_pass_applies_no_action() {
        let applied = Rc::new(Cell::new(0));
        let callback_applied = applied.clone();
        let lint = lint_near_bottom();
        let lint = ActionableLint::new(
            lint.rect,
            lint.rule_name,
            lint.lint,
            lint.source_text,
            move |_| callback_applied.set(callback_applied.get() + 1),
        );
        let context = egui::Context::default();
        let mut state = state(vec![lint]);
        state.open_popup(Some(0), || None);
        for _ in 0..30 {
            paint_frame(&mut state, &context, 0, Vec::new());
        }
        let pos = state.popup_layout().unwrap().list.min + egui::vec2(80.0, 20.0);
        let click = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };

        // A click in the first frame of a new popup hits cards that the user has not seen yet.
        state.close_popup();
        state.open_popup(Some(0), || None);
        paint_frame(
            &mut state,
            &context,
            0,
            vec![egui::Event::PointerMoved(pos), click(true), click(false)],
        );
        assert_eq!(applied.get(), 0);
        assert_eq!(state.highlighted_lint, Some(0));

        for _ in 0..30 {
            paint_frame(&mut state, &context, 0, Vec::new());
        }
        assert_eq!(applied.get(), 0);
        for pressed in [true, false] {
            paint_frame(&mut state, &context, 0, vec![click(pressed)]);
        }
        assert_eq!(applied.get(), 1);
        assert_eq!(state.highlighted_lint, None);
    }

    #[test]
    fn next_popup_does_not_keep_previous_flyout_height() {
        let long = || {
            let mut lint = lint_at(300.0);
            lint.lint.message =
                "This explanation is long enough to wrap over many lines. ".repeat(6);
            lint
        };
        let context = egui::Context::default();
        let mut fresh = state(vec![lint_at(100.0), long()]);
        fresh.open_popup(Some(1), || None);
        paint_frame(&mut fresh, &context, 0, Vec::new());
        let long_height = fresh.popup_layout().unwrap().flyout.height();

        let context = egui::Context::default();
        let mut state = state(vec![lint_at(100.0), long()]);
        state.open_popup(Some(0), || None);
        for _ in 0..5 {
            paint_frame(&mut state, &context, 0, Vec::new());
        }
        let short_height = state.popup_layout().unwrap().flyout.height();
        state.open_popup(Some(1), || None);
        paint_frame(&mut state, &context, 0, Vec::new());

        assert!(long_height > short_height);
        assert_eq!(state.popup_layout().unwrap().flyout.height(), long_height);
    }

    #[test]
    fn opening_or_closing_popup_forgets_flyout_height() {
        let context = egui::Context::default();
        let mut state = state(vec![lint_at(100.0), lint_at(300.0)]);
        state.open_popup(Some(0), || None);
        paint_frame(&mut state, &context, 0, Vec::new());
        assert!(state.flyout_height.is_some());

        state.open_popup(Some(1), || None);
        assert_eq!(state.flyout_height, None);

        paint_frame(&mut state, &context, 0, Vec::new());
        assert!(state.flyout_height.is_some());
        state.close_popup();
        assert_eq!(state.flyout_height, None);
    }

    /// A built-in display at the origin, with an external display to its left and above it.
    const BUILT_IN: egui::Rect =
        egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1512.0, 982.0));
    const EXTERNAL: egui::Rect =
        egui::Rect::from_min_max(egui::pos2(-3008.0, -392.0), egui::pos2(0.0, 1300.0));
    const SCREENS: [egui::Rect; 2] = [BUILT_IN, EXTERNAL];

    #[test]
    fn to_window_space_moves_rect_by_window_origin() {
        let rect = Rect::new(-2900.0, -300.0, 30.0, 12.0);

        assert_eq!(
            to_window_space(&rect, EXTERNAL),
            Rect::new(108.0, 92.0, 30.0, 12.0)
        );
        assert_eq!(to_window_space(&rect, BUILT_IN), rect);
    }

    #[test]
    fn popup_with_tip_uses_window_coordinates_and_preserves_hit_test_size() {
        let rect = Rect::new(-2900.0, -300.0, 30.0, 12.0);
        let lint = harper_core::linting::Lint::default();

        for tip_height in [0.0, 80.0] {
            let screen_layout = popup_layout_for_lint(
                &rect,
                EXTERNAL,
                &lint,
                false,
                FIRST_ROW_OFFSET,
                tip_height,
                None,
            );
            let window_layout = popup_layout_for_lint(
                &to_window_space(&rect, EXTERNAL),
                egui::Rect::from_min_size(egui::Pos2::ZERO, EXTERNAL.size()),
                &lint,
                false,
                FIRST_ROW_OFFSET,
                tip_height,
                None,
            );

            assert_eq!(
                window_layout.list,
                screen_layout.list.translate(-EXTERNAL.min.to_vec2())
            );
            assert_eq!(
                window_layout.flyout,
                screen_layout.flyout.translate(-EXTERNAL.min.to_vec2())
            );
        }
    }

    #[test]
    fn popup_window_contains_lint() {
        let on_built_in = Rect::new(100.0, 100.0, 30.0, 12.0);
        let on_external = Rect::new(-2900.0, -300.0, 30.0, 12.0);

        assert_eq!(popup_window(&SCREENS, &on_built_in), Some(0));
        assert_eq!(popup_window(&SCREENS, &on_external), Some(1));
    }

    #[test]
    fn popup_window_is_nearest_when_lint_center_is_off_screen() {
        let below_built_in = Rect::new(100.0, 975.0, 30.0, 20.0);
        let left_of_external = Rect::new(-3030.0, 100.0, 30.0, 12.0);

        assert_eq!(popup_window(&SCREENS, &below_built_in), Some(0));
        assert_eq!(popup_window(&SCREENS, &left_of_external), Some(1));
        assert_eq!(popup_window(&[BUILT_IN], &left_of_external), Some(0));
    }

    #[test]
    fn popup_window_picks_one_window_for_lint_on_shared_edge() {
        let on_edge = Rect::new(-15.0, 100.0, 30.0, 12.0);

        assert_eq!(popup_window(&SCREENS, &on_edge), Some(0));
        assert_eq!(popup_window(&[EXTERNAL, BUILT_IN], &on_edge), Some(0));
    }
}
