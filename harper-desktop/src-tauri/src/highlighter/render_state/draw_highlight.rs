//! Draws lint highlights without owning popup selection or application state.

use harper_core::linting::Lint;

use super::rect_bounds;
use crate::lint_kind_color::underline_color;
use crate::rect::Rect;

/// Draws the always-visible lint marker without making the renderer responsible for popup state.
/// PROTOTYPE: in the LLM-only mode (`llm_only`), every marker has the same color.
pub fn draw_highlight(ui: &mut egui::Ui, rect: &Rect, lint: &Lint, llm_only: bool) {
    let rect_bounds = rect_bounds(rect);
    if harper_llm::is_proofreading(lint) {
        ui.interact(
            rect_bounds,
            egui::Id::new(("phrasing-pencil", lint.span.start, lint.span.end)),
            egui::Sense::hover(),
        )
        .on_hover_text("More natural phrasing. Click to preview.");
        let center = rect_bounds.center();
        ui.painter().circle_filled(
            center,
            rect_bounds.width() / 2.0,
            egui::Color32::from_rgb(204, 111, 12),
        );
        let white = egui::Stroke::new(1.5_f32, egui::Color32::WHITE);
        ui.painter().line_segment(
            [
                center + egui::vec2(-2.8, 2.8),
                center + egui::vec2(2.8, -2.8),
            ],
            white,
        );
        ui.painter().line_segment(
            [
                center + egui::vec2(1.7, -3.8),
                center + egui::vec2(3.8, -1.7),
            ],
            white,
        );
        ui.painter().line_segment(
            [
                center + egui::vec2(-3.2, 1.8),
                center + egui::vec2(-3.8, 3.8),
            ],
            white,
        );
        return;
    }
    let color = lint_color(lint, llm_only);
    let [r, g, b, _] = color.to_array();
    let fill_color = egui::Color32::from_rgba_unmultiplied(r, g, b, 24);
    let underline_color = egui::Color32::from_rgba_unmultiplied(r, g, b, 255);
    let underline_height = rect_bounds.height().min(2.0);

    ui.painter().rect_filled(rect_bounds, 0.0, fill_color);
    ui.painter().rect_filled(
        egui::Rect::from_min_max(
            egui::pos2(rect_bounds.left(), rect_bounds.bottom() - underline_height),
            rect_bounds.right_bottom(),
        ),
        0.0,
        underline_color,
    );
}

/// Maps Harper lint kinds to egui colors at the drawing boundary so shared color data stays UI-toolkit
/// agnostic.
fn lint_color(lint: &Lint, llm_only: bool) -> egui::Color32 {
    let color = underline_color(lint.lint_kind, llm_only);

    egui::Color32::from_rgb(color.r, color.g, color.b)
}
