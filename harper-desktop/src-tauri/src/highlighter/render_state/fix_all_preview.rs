//! PROTOTYPE: renders the preview card of "Fix all": the changed sentences with the changes
//! marked. A click on the sentences applies them. Escape and a click outside the card close
//! it without changes (see `RenderState::dismiss_popup`).
//!
//! The card takes the place of both popup cards. It is anchored like the list card. Long
//! previews scroll; the title and the actions of the LLM-only mode stay visible.

use std::sync::Arc;

use super::palette::PopupPalette;
use super::popup_layout::popup_layout;
use super::render_lint_card::{
    BORDER_WIDTH, ButtonContent, CARD_HEIGHT, DIVIDER_WIDTH, card_frame, flyout_button, paint_text,
    single_line_galley,
};
use crate::fix_all::PreviewPart;
use crate::rect::Rect;

const PREVIEW_WIDTH: f32 = 340.0;
const PREVIEW_CARD_WIDTH: f32 = PREVIEW_WIDTH + 2.0 * BORDER_WIDTH;
const PADDING: f32 = 10.0;
const TITLE_HEIGHT: f32 = 30.0;
const SENTENCE_GAP: f32 = 8.0;
const SENTENCE_FONT_SIZE: f32 = 13.0;
/// The height of the card without the sentences: the borders, the title, the divider below
/// it, and the space above and below the sentences.
const FIXED_HEIGHT: f32 = 2.0 * BORDER_WIDTH + TITLE_HEIGHT + DIVIDER_WIDTH + 2.0 * PADDING;
/// The space around the sentences that a hover marks as clickable.
const HOVER_MARGIN: f32 = 4.0;

/// PROTOTYPE: the height of the row with the actions of the LLM-only mode.
const ACTIONS_ROW_HEIGHT: f32 = 32.0;
const CHECKING_FONT_SIZE: f32 = 12.0;

/// An action of the preview card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewAction {
    /// A click on the sentences: write all changes.
    Apply,
    /// PROTOTYPE: LLM-only mode: apply only the fix of the clicked underline.
    FixThisOnly,
    /// PROTOTYPE: LLM-only mode: add the clicked word to the user dictionary.
    AddToDictionary,
}

/// The measured sentences of a preview. Measure with the painter of the window that draws the
/// card, before the card is placed, so that the card has its real height in the first frame.
pub struct PreviewLayout {
    sentences: Vec<Arc<egui::Galley>>,
    /// PROTOTYPE: the extra content of the popup in the LLM-only mode.
    llm_only: Option<LlmOnlyContent>,
}

/// PROTOTYPE: the content of the preview card in the LLM-only mode, below the sentences.
struct LlmOnlyContent {
    /// The measured "Checking N more sentences..." line.
    checking: Option<Arc<egui::Galley>>,
    /// The label of the "Fix only" button.
    fix_this_only: Option<String>,
    /// The label of the "Add to dict" button.
    add_to_dictionary: Option<String>,
}

impl LlmOnlyContent {
    fn has_actions(&self) -> bool {
        self.fix_this_only.is_some() || self.add_to_dictionary.is_some()
    }

    /// The height of the checking line with the gap above it, and of the actions row with the
    /// divider above it.
    fn height(&self) -> f32 {
        let checking = self
            .checking
            .as_ref()
            .map_or(0.0, |galley| SENTENCE_GAP + galley.size().y);
        let actions = if self.has_actions() {
            DIVIDER_WIDTH + ACTIONS_ROW_HEIGHT
        } else {
            0.0
        };
        checking + actions
    }
}

impl PreviewLayout {
    pub fn new(painter: &egui::Painter, sentences: &[Vec<PreviewPart>]) -> Self {
        let palette = PopupPalette::of(painter.ctx());
        Self {
            sentences: sentences
                .iter()
                .map(|parts| painter.layout_job(sentence_job(parts, palette)))
                .collect(),
            llm_only: None,
        }
    }

    /// PROTOTYPE: adds the content of the LLM-only mode: the `checking` line below the
    /// sentences, and a row with "Fix only" (with the label `fix_this_only`) and "Add to dict"
    /// (with the label `add_to_dictionary`) below the sentences.
    pub fn with_llm_only(
        mut self,
        painter: &egui::Painter,
        checking: Option<&str>,
        fix_this_only: Option<&str>,
        add_to_dictionary: Option<&str>,
    ) -> Self {
        self.llm_only = Some(LlmOnlyContent {
            checking: checking.map(|text| {
                painter.layout(
                    text.to_owned(),
                    egui::FontId::proportional(CHECKING_FONT_SIZE),
                    egui::Color32::PLACEHOLDER,
                    PREVIEW_WIDTH - 2.0 * PADDING,
                )
            }),
            fix_this_only: fix_this_only.map(str::to_owned),
            add_to_dictionary: add_to_dictionary.map(str::to_owned),
        });
        self
    }

    /// The height of the content of the LLM-only mode, or `0` without it.
    fn llm_only_height(&self) -> f32 {
        self.llm_only.as_ref().map_or(0.0, LlmOnlyContent::height)
    }

    /// Whether a click on the sentences applies them: a preview in the LLM-only mode can wait
    /// for its first fix.
    fn can_apply(&self) -> bool {
        self.llm_only.is_none() || !self.sentences.is_empty()
    }

    /// The height of all sentences, with the gaps between them.
    fn sentences_height(&self) -> f32 {
        let gaps = self.sentences.len().saturating_sub(1) as f32 * SENTENCE_GAP;
        self.sentences
            .iter()
            .map(|galley| galley.size().y)
            .sum::<f32>()
            + gaps
    }

    /// The height of the card, at most [`CARD_HEIGHT`]. Sentences that do not fit scroll.
    fn card_height(&self) -> f32 {
        (FIXED_HEIGHT + self.sentences_height() + self.llm_only_height()).min(CARD_HEIGHT)
    }
}

/// The text of one sentence: kept text in the text color, removed text struck through in the
/// muted color, and inserted text on a highlight background.
fn sentence_job(parts: &[PreviewPart], palette: &PopupPalette) -> egui::text::LayoutJob {
    let font_id = egui::FontId::proportional(SENTENCE_FONT_SIZE);
    let mut job = egui::text::LayoutJob::default();
    job.wrap.max_width = PREVIEW_WIDTH - 2.0 * PADDING;

    for part in parts {
        let (text, format) = match part {
            PreviewPart::Same(text) => (
                text,
                egui::TextFormat::simple(font_id.clone(), palette.text),
            ),
            PreviewPart::Removed(text) => (
                text,
                egui::TextFormat {
                    strikethrough: egui::Stroke::new(1.0_f32, palette.muted_text),
                    ..egui::TextFormat::simple(font_id.clone(), palette.muted_text)
                },
            ),
            PreviewPart::Inserted(text) => (
                text,
                egui::TextFormat {
                    background: palette.inserted_background,
                    ..egui::TextFormat::simple(font_id.clone(), palette.text)
                },
            ),
        };
        job.append(text, 0.0, format);
    }
    job
}

/// The bounds of the preview card for the lint at `anchor`, inside `viewport`.
pub fn preview_rect(anchor: &Rect, viewport: egui::Rect, layout: &PreviewLayout) -> egui::Rect {
    popup_layout(
        anchor,
        viewport,
        egui::vec2(PREVIEW_CARD_WIDTH, layout.card_height()),
        egui::Vec2::ZERO,
        0.0,
    )
    .list
}

/// Renders the preview card at `rect` (see [`preview_rect`]) and returns the action the user
/// clicked, if any, and the drawn bounds of the card.
pub fn render_fix_all_preview(
    ui: &mut egui::Ui,
    rect: egui::Rect,
    layout: &PreviewLayout,
) -> (Option<PreviewAction>, egui::Rect) {
    let response = egui::Area::new(egui::Id::new("harper-fix-all-preview"))
        .order(egui::Order::Foreground)
        .fixed_pos(rect.min)
        .constrain(false)
        .show(ui.ctx(), |ui| {
            ui.set_max_size(rect.size());
            let palette = PopupPalette::of(ui.ctx());
            card_frame(palette)
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing = egui::Vec2::ZERO;
                    ui.set_width(PREVIEW_WIDTH);

                    render_title(ui, palette, layout.can_apply());
                    divider(ui, palette);
                    let apply = render_sentences(
                        ui,
                        layout,
                        rect.height() - FIXED_HEIGHT - layout.llm_only_height(),
                    );
                    let llm_only_action = layout
                        .llm_only
                        .as_ref()
                        .filter(|content| content.has_actions())
                        .and_then(|content| {
                            divider(ui, palette);
                            render_llm_only_actions(ui, palette, content)
                        });
                    apply.then_some(PreviewAction::Apply).or(llm_only_action)
                })
                .inner
        });

    (response.inner, response.response.rect)
}

/// The title. While the sentences can be applied, it tells how.
fn title(can_apply: bool) -> &'static str {
    if can_apply {
        "Fix all: click the text to apply"
    } else {
        "Fix all"
    }
}

fn render_title(ui: &mut egui::Ui, palette: &PopupPalette, can_apply: bool) {
    let (rect, _) = ui.allocate_exact_size(
        egui::vec2(PREVIEW_WIDTH, TITLE_HEIGHT),
        egui::Sense::hover(),
    );
    let label = single_line_galley(ui, title(can_apply), 13.0, PREVIEW_WIDTH - 2.0 * PADDING);
    paint_text(
        ui.painter(),
        rect.left() + PADDING,
        rect.center().y,
        label,
        palette.text,
    );
}

fn divider(ui: &mut egui::Ui, palette: &PopupPalette) {
    let (rect, _) = ui.allocate_exact_size(
        egui::vec2(PREVIEW_WIDTH, DIVIDER_WIDTH),
        egui::Sense::hover(),
    );
    ui.painter().hline(
        rect.x_range(),
        rect.center().y,
        egui::Stroke::new(DIVIDER_WIDTH, palette.divider),
    );
}

/// Draws the measured sentences in a scroll area of at most `max_height` points. Returns
/// whether the user clicked them while they can be applied. A hover marks them.
fn render_sentences(ui: &mut egui::Ui, layout: &PreviewLayout, max_height: f32) -> bool {
    let can_apply = layout.can_apply() && !layout.sentences.is_empty();
    ui.add_space(PADDING);
    let clicked = egui::ScrollArea::vertical()
        .id_salt("harper-fix-all-preview-sentences")
        .max_height(max_height.max(0.0))
        .show(ui, |ui| {
            let sense = if can_apply {
                egui::Sense::click()
            } else {
                egui::Sense::hover()
            };
            let (rect, response) =
                ui.allocate_exact_size(egui::vec2(PREVIEW_WIDTH, layout.sentences_height()), sense);
            let palette = PopupPalette::of(ui.ctx());
            if can_apply && response.hovered() {
                ui.painter().rect_filled(
                    rect.shrink2(egui::vec2(PADDING - HOVER_MARGIN, -HOVER_MARGIN)),
                    egui::CornerRadius::same(6),
                    palette.hover_background,
                );
            }

            let mut top = rect.top();
            for galley in &layout.sentences {
                ui.painter().galley(
                    egui::pos2(rect.left() + PADDING, top),
                    galley.clone(),
                    palette.text,
                );
                top += galley.size().y + SENTENCE_GAP;
            }
            can_apply && response.clicked()
        })
        .inner;
    // PROTOTYPE: the LLM-only mode shows how many sentences the LLM still checks.
    if let Some(galley) = layout
        .llm_only
        .as_ref()
        .and_then(|content| content.checking.as_ref())
    {
        ui.add_space(SENTENCE_GAP);
        let (rect, _) = ui.allocate_exact_size(
            egui::vec2(PREVIEW_WIDTH, galley.size().y),
            egui::Sense::hover(),
        );
        ui.painter().galley(
            rect.min + egui::vec2(PADDING, 0.0),
            galley.clone(),
            PopupPalette::of(ui.ctx()).muted_text,
        );
    }
    ui.add_space(PADDING);
    clicked
}

/// PROTOTYPE: draws "Fix only" and "Add to dict" side by side at the left end of
/// their row.
fn render_llm_only_actions(
    ui: &mut egui::Ui,
    palette: &PopupPalette,
    content: &LlmOnlyContent,
) -> Option<PreviewAction> {
    ui.allocate_ui_with_layout(
        egui::vec2(PREVIEW_WIDTH, ACTIONS_ROW_HEIGHT),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.set_min_size(egui::vec2(PREVIEW_WIDTH, ACTIONS_ROW_HEIGHT));
            ui.spacing_mut().item_spacing = egui::vec2(6.0, 0.0);
            ui.add_space(PADDING - 6.0);

            let fix_this_only = content.fix_this_only.as_deref().is_some_and(|label| {
                flyout_button(
                    ui,
                    ButtonContent::Text(label),
                    palette.button_background,
                    "Write only the fix of the clicked underline",
                )
                .clicked()
            });
            let add_to_dictionary = content.add_to_dictionary.as_deref().is_some_and(|label| {
                flyout_button(
                    ui,
                    ButtonContent::Text(label),
                    palette.button_background,
                    "Add the clicked word to the user dictionary",
                )
                .clicked()
            });

            if fix_this_only {
                Some(PreviewAction::FixThisOnly)
            } else if add_to_dictionary {
                Some(PreviewAction::AddToDictionary)
            } else {
                None
            }
        },
    )
    .inner
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sentences(count: usize) -> Vec<Vec<PreviewPart>> {
        (0..count)
            .map(|_| {
                vec![
                    PreviewPart::Same("Yesterday I ".to_owned()),
                    PreviewPart::Removed("goed".to_owned()),
                    PreviewPart::Inserted("went".to_owned()),
                    PreviewPart::Same(" home.".to_owned()),
                ]
            })
            .collect()
    }

    fn layout_of(count: usize) -> PreviewLayout {
        let context = egui::Context::default();
        let mut layout = None;
        let _ = context.run_ui(egui::RawInput::default(), |ui| {
            layout = Some(PreviewLayout::new(ui.painter(), &sentences(count)));
        });
        layout.unwrap()
    }

    #[test]
    fn sentence_job_marks_removed_and_inserted_text() {
        let job = sentence_job(&sentences(1)[0], &super::super::palette::LIGHT);

        assert_eq!(job.text, "Yesterday I goedwent home.");
        let removed = &job.sections[1].format;
        let inserted = &job.sections[2].format;
        assert_ne!(removed.strikethrough, egui::Stroke::NONE);
        assert_eq!(removed.color, super::super::palette::LIGHT.muted_text);
        assert_eq!(
            inserted.background,
            super::super::palette::LIGHT.inserted_background
        );
        assert_eq!(job.sections[0].format.strikethrough, egui::Stroke::NONE);
    }

    #[test]
    fn card_grows_with_the_sentences_up_to_the_card_height() {
        let one = layout_of(1).card_height();
        let two = layout_of(2).card_height();

        assert!(one > FIXED_HEIGHT);
        assert!(two > one);
        assert_eq!(layout_of(100).card_height(), CARD_HEIGHT);
    }

    /// `layout_of(count)` with the content of the LLM-only mode.
    fn llm_only_layout_of(
        count: usize,
        checking: Option<&str>,
        fix_this_only: Option<&str>,
        add_to_dictionary: Option<&str>,
    ) -> PreviewLayout {
        let context = egui::Context::default();
        let mut layout = None;
        let _ = context.run_ui(egui::RawInput::default(), |ui| {
            layout = Some(
                PreviewLayout::new(ui.painter(), &sentences(count)).with_llm_only(
                    ui.painter(),
                    checking,
                    fix_this_only,
                    add_to_dictionary,
                ),
            );
        });
        layout.unwrap()
    }

    #[test]
    fn llm_only_content_makes_the_card_taller() {
        let plain = layout_of(1).card_height();
        let actions =
            llm_only_layout_of(1, None, Some("Fix only: went"), Some("Add to dict: goed"));
        let checking = llm_only_layout_of(1, Some("Checking 2 more sentences..."), None, None);
        let both = llm_only_layout_of(
            1,
            Some("Checking 2 more sentences..."),
            Some("Fix only: went"),
            None,
        );

        assert_eq!(
            actions.card_height(),
            plain + DIVIDER_WIDTH + ACTIONS_ROW_HEIGHT
        );
        assert!(checking.card_height() > plain + SENTENCE_GAP);
        assert_eq!(
            both.card_height(),
            checking.card_height() + DIVIDER_WIDTH + ACTIONS_ROW_HEIGHT
        );
        assert_eq!(llm_only_layout_of(1, None, None, None).card_height(), plain);
    }

    #[test]
    fn the_title_tells_how_to_apply_only_when_the_sentences_can_be_applied() {
        assert_eq!(title(true), "Fix all: click the text to apply");
        assert_eq!(title(false), "Fix all");
    }

    #[test]
    fn llm_only_preview_without_fixes_cannot_be_applied() {
        assert!(layout_of(0).can_apply());
        assert!(llm_only_layout_of(1, None, None, None).can_apply());
        assert!(
            !llm_only_layout_of(0, Some("Checking 1 more sentence..."), None, None).can_apply()
        );
    }

    /// The width of the "Fix only" and "Add to dict" row with these labels, drawn with the
    /// overlay fonts.
    fn actions_row_width(fix_only: &str, add_to_dict: &str) -> f32 {
        let context = crate::highlighter::fonts::context();
        let content = LlmOnlyContent {
            checking: None,
            fix_this_only: Some(fix_only.to_owned()),
            add_to_dictionary: Some(add_to_dict.to_owned()),
        };
        let mut width = 0.0;
        let _ = context.run_ui(egui::RawInput::default(), |ui| {
            let row = ui.horizontal(|ui| {
                render_llm_only_actions(ui, &super::super::palette::LIGHT, &content);
            });
            width = row.response.rect.width();
        });
        width
    }

    #[test]
    fn the_two_longest_labels_fit_the_preview_side_by_side() {
        let source: String = "W".repeat(40);
        let lint = harper_core::linting::Lint {
            span: harper_core::Span::new(0, 40),
            suggestions: vec![harper_core::linting::Suggestion::ReplaceWith(
                "M".repeat(40).chars().collect(),
            )],
            ..Default::default()
        };
        let actions = crate::llm_only::popup_actions(&lint, &source);
        let (_, fix_only) = actions.fix_this_only.clone().unwrap();
        let add_to_dict = actions.dictionary_label().unwrap();

        let width = actions_row_width(&fix_only, &add_to_dict);

        assert!(
            width <= PREVIEW_WIDTH,
            "the row of {fix_only:?} and {add_to_dict:?} is {width} wide"
        );
    }

    #[test]
    fn preview_near_the_screen_bottom_opens_above_the_word() {
        let viewport = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1512.0, 982.0));
        let anchor = Rect::new(300.0, 940.0, 30.0, 20.0);

        let rect = preview_rect(&anchor, viewport, &layout_of(1));

        assert!(rect.bottom() <= 940.0);
        assert_eq!(rect.width(), PREVIEW_CARD_WIDTH);
    }
}
