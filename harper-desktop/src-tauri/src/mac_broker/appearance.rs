//! Reads whether macOS uses the light or the dark appearance.

use objc2::MainThreadMarker;
use objc2_app_kit::{NSAppearance, NSAppearanceNameAqua, NSAppearanceNameDarkAqua, NSApplication};
use objc2_foundation::NSArray;

/// Gets the theme of the application's effective appearance, which follows the system setting.
///
/// AppKit needs the main thread, where the highlighter's event loop runs. On another thread, this
/// returns the light theme.
pub fn system_theme() -> egui::Theme {
    let Some(mtm) = MainThreadMarker::new() else {
        return egui::Theme::Light;
    };

    appearance_theme(&NSApplication::sharedApplication(mtm).effectiveAppearance())
}

/// Maps an appearance to the closer of the standard light and dark appearances, so variants such
/// as the high-contrast and vibrant appearances get the right theme.
fn appearance_theme(appearance: &NSAppearance) -> egui::Theme {
    // SAFETY: AppKit defines these constant strings for the whole life of the process.
    let (light, dark) = unsafe { (NSAppearanceNameAqua, NSAppearanceNameDarkAqua) };
    let best_match =
        appearance.bestMatchFromAppearancesWithNames(&NSArray::from_slice(&[light, dark]));

    match best_match {
        Some(name) if *name == *dark => egui::Theme::Dark,
        _ => egui::Theme::Light,
    }
}

#[cfg(test)]
mod tests {
    use objc2_app_kit::{
        NSAppearanceName, NSAppearanceNameAccessibilityHighContrastAqua,
        NSAppearanceNameAccessibilityHighContrastDarkAqua, NSAppearanceNameVibrantDark,
        NSAppearanceNameVibrantLight,
    };

    use super::*;

    fn theme_of(name: &NSAppearanceName) -> egui::Theme {
        let appearance = NSAppearance::appearanceNamed(name).expect("AppKit knows this appearance");

        appearance_theme(&appearance)
    }

    #[test]
    fn light_appearances_use_light_theme() {
        // SAFETY: AppKit defines these constant strings for the whole life of the process.
        let names = unsafe {
            [
                NSAppearanceNameAqua,
                NSAppearanceNameVibrantLight,
                NSAppearanceNameAccessibilityHighContrastAqua,
            ]
        };

        for name in names {
            assert_eq!(theme_of(name), egui::Theme::Light, "{name}");
        }
    }

    #[test]
    fn dark_appearances_use_dark_theme() {
        // SAFETY: AppKit defines these constant strings for the whole life of the process.
        let names = unsafe {
            [
                NSAppearanceNameDarkAqua,
                NSAppearanceNameVibrantDark,
                NSAppearanceNameAccessibilityHighContrastDarkAqua,
            ]
        };

        for name in names {
            assert_eq!(theme_of(name), egui::Theme::Dark, "{name}");
        }
    }
}
