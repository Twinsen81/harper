//! The fixed colors of the suggestion popup, in a light and a dark set.

/// The colors of the suggestion popup cards and their tooltips.
///
/// The light set copies the Chrome extension's popup. The dark set follows the extension's
/// `prefers-color-scheme: dark` styles, with these deliberate differences:
///
/// - Both buttons use one text color, `#e6edf3`. The extension uses `#ffffff` on Dismiss and
///   `#c9d1d9` on the other buttons.
/// - The tip body uses the muted text color, `#8b949e`, as the light set does. The extension uses
///   `#9aa4af`.
/// - The subtle text is `#7d8590`, darker than the extension's `#8b949e`, so the disable row still
///   changes color on hover. It keeps a contrast of at least 4.5:1.
/// - Inline code keeps the lint color tint of the light set, with a lower alpha, instead of the
///   extension's `#1f2d3d`.
///
/// The lint kind colors are the same in both sets.
#[derive(Debug, PartialEq)]
pub struct PopupPalette {
    pub tip_background: egui::Color32,
    pub popup_background: egui::Color32,
    pub popup_border: egui::Color32,
    pub popup_shadow: egui::Color32,
    pub divider: egui::Color32,
    /// Drawn over `popup_background` behind a hovered or selected row.
    pub hover_background: egui::Color32,
    pub text: egui::Color32,
    pub muted_text: egui::Color32,
    pub subtle_text: egui::Color32,
    pub dismiss_background: egui::Color32,
    pub button_background: egui::Color32,
    pub button_text: egui::Color32,
    /// Scales a button's fill on hover, like the CSS `brightness()` filter.
    pub button_hover_brightness: f32,
    /// The alpha of the lint color behind inline code in the lint message.
    pub code_background_alpha: u8,
    /// PROTOTYPE: behind the inserted text in the "Fix all" preview.
    pub inserted_background: egui::Color32,
}

pub const LIGHT: PopupPalette = PopupPalette {
    tip_background: egui::Color32::from_rgb(0xf6, 0xf8, 0xfa),
    popup_background: egui::Color32::from_rgb(0xff, 0xff, 0xff),
    popup_border: egui::Color32::from_rgb(0xd0, 0xd7, 0xde),
    popup_shadow: egui::Color32::from_rgba_unmultiplied_const(140, 149, 159, 77),
    divider: egui::Color32::from_rgb(0xea, 0xee, 0xf2),
    hover_background: egui::Color32::from_black_alpha(11),
    text: egui::Color32::from_rgb(0x1f, 0x23, 0x28),
    muted_text: egui::Color32::from_rgb(0x57, 0x60, 0x6a),
    subtle_text: egui::Color32::from_rgb(0x8b, 0x94, 0x9e),
    dismiss_background: egui::Color32::from_rgb(0xe5, 0xe5, 0xe5),
    button_background: egui::Color32::from_rgb(0xef, 0xef, 0xef),
    button_text: egui::Color32::from_rgb(0x00, 0x00, 0x00),
    button_hover_brightness: 0.92,
    code_background_alpha: 40,
    inserted_background: egui::Color32::from_rgb(0xac, 0xee, 0xbb),
};

pub const DARK: PopupPalette = PopupPalette {
    tip_background: egui::Color32::from_rgb(0x15, 0x1b, 0x23),
    popup_background: egui::Color32::from_rgb(0x0d, 0x11, 0x17),
    popup_border: egui::Color32::from_rgb(0x30, 0x36, 0x3d),
    popup_shadow: egui::Color32::from_rgba_unmultiplied_const(1, 4, 9, 217),
    divider: egui::Color32::from_rgb(0x30, 0x36, 0x3d),
    hover_background: egui::Color32::from_rgba_unmultiplied_const(255, 255, 255, 15),
    text: egui::Color32::from_rgb(0xe6, 0xed, 0xf3),
    muted_text: egui::Color32::from_rgb(0x8b, 0x94, 0x9e),
    subtle_text: egui::Color32::from_rgb(0x7d, 0x85, 0x90),
    dismiss_background: egui::Color32::from_rgb(0x4b, 0x4b, 0x4b),
    button_background: egui::Color32::from_rgb(0x21, 0x26, 0x2d),
    button_text: egui::Color32::from_rgb(0xe6, 0xed, 0xf3),
    button_hover_brightness: 1.15,
    // At 40, muted text on the yellow tint of Style lints is only 4.36:1.
    code_background_alpha: 28,
    inserted_background: egui::Color32::from_rgb(0x1a, 0x4a, 0x29),
};

impl PopupPalette {
    pub fn for_theme(theme: egui::Theme) -> &'static Self {
        match theme {
            egui::Theme::Light => &LIGHT,
            egui::Theme::Dark => &DARK,
        }
    }

    /// Gets the palette for the theme of `ctx`. The window manager sets that theme from the
    /// system appearance.
    pub fn of(ctx: &egui::Context) -> &'static Self {
        Self::for_theme(ctx.theme())
    }

    /// Gets the fill of a hovered button whose normal fill is `fill`.
    pub fn hovered_button(&self, fill: egui::Color32) -> egui::Color32 {
        brightness(fill, self.button_hover_brightness)
    }

    /// Gets the background of inline code in the message of a lint with the color `lint_color`.
    pub fn code_background(&self, lint_color: egui::Color32) -> egui::Color32 {
        let [r, g, b, _] = lint_color.to_array();

        egui::Color32::from_rgba_unmultiplied(r, g, b, self.code_background_alpha)
    }
}

/// Scales a color's channels, like the CSS `brightness()` filter.
fn brightness(color: egui::Color32, factor: f32) -> egui::Color32 {
    let [r, g, b, a] = color.to_array();
    let scale = |channel: u8| (f32::from(channel) * factor).round().clamp(0.0, 255.0) as u8;

    egui::Color32::from_rgba_premultiplied(scale(r), scale(g), scale(b), a)
}

#[cfg(test)]
mod tests {
    use harper_core::linting::LintKind;

    use super::super::lint_kind_color32;
    use super::*;

    /// The WCAG 2 minimum contrast ratio for normal text.
    const TEXT_CONTRAST: f32 = 4.5;
    /// The WCAG 2 minimum contrast ratio for user interface components and graphics.
    const NON_TEXT_CONTRAST: f32 = 3.0;

    /// The WCAG 2 relative luminance of an opaque color.
    fn relative_luminance(color: egui::Color32) -> f32 {
        let linear = |channel: u8| {
            let value = f32::from(channel) / 255.0;
            if value <= 0.04045 {
                value / 12.92
            } else {
                ((value + 0.055) / 1.055).powf(2.4)
            }
        };

        0.2126 * linear(color.r()) + 0.7152 * linear(color.g()) + 0.0722 * linear(color.b())
    }

    fn contrast_ratio(a: egui::Color32, b: egui::Color32) -> f32 {
        let (a, b) = (relative_luminance(a), relative_luminance(b));

        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    /// Draws the premultiplied `top` over the opaque `bottom`.
    fn over(top: egui::Color32, bottom: egui::Color32) -> egui::Color32 {
        let coverage = 1.0 - f32::from(top.a()) / 255.0;
        let blend =
            |top: u8, bottom: u8| (f32::from(top) + f32::from(bottom) * coverage).round() as u8;

        egui::Color32::from_rgb(
            blend(top.r(), bottom.r()),
            blend(top.g(), bottom.g()),
            blend(top.b(), bottom.b()),
        )
    }

    fn assert_contrast(
        name: &str,
        foreground: egui::Color32,
        background: egui::Color32,
        minimum: f32,
    ) {
        let ratio = contrast_ratio(foreground, background);
        assert!(
            ratio >= minimum,
            "{name}: contrast {ratio:.2}:1 is below {minimum}:1"
        );
    }

    #[test]
    fn brightness_darkens_opaque_colors() {
        assert_eq!(
            brightness(egui::Color32::from_rgb(100, 200, 0), 0.5),
            egui::Color32::from_rgb(50, 100, 0)
        );
    }

    #[test]
    fn brightness_lightens_and_clamps_opaque_colors() {
        assert_eq!(
            brightness(egui::Color32::from_rgb(100, 240, 0), 1.15),
            egui::Color32::from_rgb(115, 255, 0)
        );
    }

    #[test]
    fn theme_selects_palette() {
        assert_eq!(PopupPalette::for_theme(egui::Theme::Light), &LIGHT);
        assert_eq!(PopupPalette::for_theme(egui::Theme::Dark), &DARK);
    }

    #[test]
    fn palette_follows_context_theme() {
        let ctx = egui::Context::default();

        ctx.set_theme(egui::Theme::Dark);
        assert_eq!(PopupPalette::of(&ctx), &DARK);

        ctx.set_theme(egui::Theme::Light);
        assert_eq!(PopupPalette::of(&ctx), &LIGHT);
    }

    #[test]
    fn contrast_ratio_matches_wcag_examples() {
        assert!((contrast_ratio(egui::Color32::BLACK, egui::Color32::WHITE) - 21.0).abs() < 0.01);
        assert_eq!(
            contrast_ratio(egui::Color32::WHITE, egui::Color32::WHITE),
            1.0
        );
    }

    #[test]
    fn text_is_readable_in_both_palettes() {
        for palette in [&LIGHT, &DARK] {
            let hovered = over(palette.hover_background, palette.popup_background);
            for (name, background) in [
                ("card", palette.popup_background),
                ("tip", palette.tip_background),
                ("hovered row", hovered),
            ] {
                assert_contrast(
                    &format!("text on {name}"),
                    palette.text,
                    background,
                    TEXT_CONTRAST,
                );
                assert_contrast(
                    &format!("muted text on {name}"),
                    palette.muted_text,
                    background,
                    TEXT_CONTRAST,
                );
            }
        }
    }

    /// Every lint kind. The match fails to compile when Harper adds a kind, so the list stays
    /// complete.
    fn all_lint_kinds() -> [LintKind; 21] {
        match LintKind::default() {
            LintKind::Agreement
            | LintKind::BoundaryError
            | LintKind::Capitalization
            | LintKind::Eggcorn
            | LintKind::Enhancement
            | LintKind::Formatting
            | LintKind::Grammar
            | LintKind::Malapropism
            | LintKind::Miscellaneous
            | LintKind::Nonstandard
            | LintKind::Punctuation
            | LintKind::Readability
            | LintKind::Redundancy
            | LintKind::Regionalism
            | LintKind::Repetition
            | LintKind::Spelling
            | LintKind::Style
            | LintKind::Typo
            | LintKind::Usage
            | LintKind::WordChoice
            | LintKind::WordOrder => {}
        }

        [
            LintKind::Agreement,
            LintKind::BoundaryError,
            LintKind::Capitalization,
            LintKind::Eggcorn,
            LintKind::Enhancement,
            LintKind::Formatting,
            LintKind::Grammar,
            LintKind::Malapropism,
            LintKind::Miscellaneous,
            LintKind::Nonstandard,
            LintKind::Punctuation,
            LintKind::Readability,
            LintKind::Redundancy,
            LintKind::Regionalism,
            LintKind::Repetition,
            LintKind::Spelling,
            LintKind::Style,
            LintKind::Typo,
            LintKind::Usage,
            LintKind::WordChoice,
            LintKind::WordOrder,
        ]
    }

    #[test]
    fn inline_code_is_readable_for_every_lint_kind_in_both_palettes() {
        for palette in [&LIGHT, &DARK] {
            for lint_kind in all_lint_kinds() {
                let code_background = over(
                    palette.code_background(lint_kind_color32(lint_kind)),
                    palette.popup_background,
                );
                assert_contrast(
                    &format!("muted text on {lint_kind:?} inline code"),
                    palette.muted_text,
                    code_background,
                    TEXT_CONTRAST,
                );
            }
        }
    }

    #[test]
    fn button_content_is_readable_in_both_palettes() {
        for palette in [&LIGHT, &DARK] {
            for background in [palette.dismiss_background, palette.button_background] {
                let hovered = palette.hovered_button(background);
                assert_contrast(
                    "button text",
                    palette.button_text,
                    background,
                    TEXT_CONTRAST,
                );
                assert_contrast(
                    "hovered button text",
                    palette.button_text,
                    hovered,
                    TEXT_CONTRAST,
                );
            }
        }
    }

    #[test]
    fn inserted_text_of_the_fix_all_preview_is_readable() {
        for palette in [&LIGHT, &DARK] {
            assert_contrast(
                "text on inserted text",
                palette.text,
                palette.inserted_background,
                TEXT_CONTRAST,
            );
        }
    }

    #[test]
    fn dark_subtle_text_is_readable() {
        // The light palette keeps the Chrome extension's lighter subtle text.
        assert_contrast(
            "subtle text on card",
            DARK.subtle_text,
            DARK.popup_background,
            TEXT_CONTRAST,
        );
        assert_contrast(
            "subtle text on tip",
            DARK.subtle_text,
            DARK.tip_background,
            TEXT_CONTRAST,
        );
        assert_contrast(
            "chevron on hovered row",
            DARK.subtle_text,
            over(DARK.hover_background, DARK.popup_background),
            NON_TEXT_CONTRAST,
        );
    }
}
