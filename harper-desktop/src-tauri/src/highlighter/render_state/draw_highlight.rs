//! Draws lint highlights without owning popup selection or application state.

use harper_core::linting::Lint;

use super::rect_bounds;
use crate::lint_kind_color::underline_color;
use crate::rect::Rect;

/// Draws the always-visible lint marker without making the renderer responsible for popup state.
/// PROTOTYPE: in the LLM-only mode (`llm_only`), every marker has the same color.
pub fn draw_highlight(
    ui: &mut egui::Ui,
    rect: &Rect,
    lint: &Lint,
    llm_only: bool,
    clip: Option<egui::Rect>,
) {
    let rect_bounds = rect_bounds(rect);
    let clip = clip.map_or(ui.clip_rect(), |clip| ui.clip_rect().intersect(clip));
    let painter = ui.painter().with_clip_rect(clip);
    if harper_llm::is_proofreading(lint) {
        ui.interact(
            rect_bounds.intersect(clip),
            egui::Id::new(("phrasing-pencil", lint.span.start, lint.span.end)),
            egui::Sense::hover(),
        )
        .on_hover_text("More natural phrasing. Click to preview.");
        let center = rect_bounds.center();
        painter.circle_filled(
            center,
            rect_bounds.width() / 2.0,
            egui::Color32::from_rgb(204, 111, 12),
        );
        let white = egui::Stroke::new(1.5_f32, egui::Color32::WHITE);
        painter.line_segment(
            [
                center + egui::vec2(-2.8, 2.8),
                center + egui::vec2(2.8, -2.8),
            ],
            white,
        );
        painter.line_segment(
            [
                center + egui::vec2(1.7, -3.8),
                center + egui::vec2(3.8, -1.7),
            ],
            white,
        );
        painter.line_segment(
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

    painter.rect_filled(rect_bounds, 0.0, fill_color);
    painter.rect_filled(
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrolling_clips_the_fill_and_original_underline_without_moving_it() {
        let context = egui::Context::default();
        let text_rect = Rect::new(90.0, 90.0, 80.0, 30.0);
        // The bottom of the word is below the viewport. The underline must stay at y=118,
        // where the clip hides it, rather than moving to the viewport's bottom at y=110.
        let clip = egui::Rect::from_min_max(egui::pos2(100.0, 100.0), egui::pos2(150.0, 110.0));
        let output = context.run_ui(Default::default(), |ui| {
            draw_highlight(ui, &text_rect, &Lint::default(), true, Some(clip));
        });
        let rectangles: Vec<_> = output
            .shapes
            .iter()
            .filter_map(|shape| {
                if let egui::Shape::Rect(rect) = &shape.shape {
                    Some((shape.clip_rect, rect.rect))
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(rectangles.len(), 2);
        assert!(
            rectangles
                .iter()
                .all(|(actual_clip, _)| *actual_clip == clip)
        );
        assert_eq!(rectangles[0].1, rect_bounds(&text_rect));
        assert_eq!(rectangles[1].1.min.y, 118.0);
    }

    #[test]
    fn phrasing_badge_uses_the_same_viewport_clip_as_underlines() {
        let context = egui::Context::default();
        let clip = egui::Rect::from_min_max(egui::pos2(100.0, 100.0), egui::pos2(120.0, 110.0));
        let lint = Lint {
            message: "[Proofread] More natural phrasing.".to_owned(),
            ..Default::default()
        };
        let output = context.run_ui(Default::default(), |ui| {
            draw_highlight(
                ui,
                &Rect::new(90.0, 90.0, 16.0, 16.0),
                &lint,
                true,
                Some(clip),
            );
        });
        let circles: Vec<_> = output
            .shapes
            .iter()
            .filter(|shape| matches!(shape.shape, egui::Shape::Circle(_)))
            .collect();
        assert_eq!(circles.len(), 1);
        assert_eq!(circles[0].clip_rect, clip);
    }
}
