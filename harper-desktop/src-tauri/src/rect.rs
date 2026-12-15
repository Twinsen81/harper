use std::rc::Rc;

use crate::color::Color;
use crate::fix_all::LineEdit;
use harper_core::linting::{Lint, Suggestion};

/// PROTOTYPE: writes the edits of "Fix all" into the text element of a lint. The edits are
/// sorted by position and relative to the text that the lint was found in. All lints of one
/// element share the writer. Returns the reason when the write failed.
pub type FixAllWriter = Rc<dyn Fn(&[LineEdit]) -> Result<(), String>>;

#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Rect {
    pub fn new(x: f64, y: f64, width: f64, height: f64) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// Constructs a copy of the Rect, with the given amount of padding around the original.
    pub fn with_padding(&self, n: f64) -> Self {
        Self {
            x: self.x - n,
            y: self.y - n,
            width: self.width + 2.0 * n,
            height: self.height + 2.0 * n,
        }
    }

    /// Similar to [`Self::with_padding`], but preconfigured to a value that is forgiving to the
    /// user.
    pub fn with_friendly_padding(&self) -> Self {
        self.with_padding(2.0)
    }

    /// The visible overlap in screen coordinates. Touching edges have no drawable area.
    pub fn intersection(self, other: Self) -> Option<Self> {
        let left = self.x.max(other.x);
        let top = self.y.max(other.y);
        let right = (self.x + self.width).min(other.x + other.width);
        let bottom = (self.y + self.height).min(other.y + other.height);
        (right > left && bottom > top).then(|| Self::new(left, top, right - left, bottom - top))
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ColoredRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub color: Color,
}

/// A Harper lint paired with the screen-space rectangle where it should be rendered.
///
/// Harper owns the lint details and accessibility owns the geometry; this type keeps both pieces
/// together without duplicating lint fields into highlighter-specific strings.
#[derive(Debug, Clone, PartialEq)]
pub struct PositionedLint {
    pub rect: Rect,
    pub lint: Lint,
}

/// A Harper lint paired with geometry, source context, and an OS-specific suggestion action.
///
/// The highlighter owns rendering and interaction, but the OS broker is the only layer that knows how
/// to mutate the underlying text element. Storing a one-shot callback here keeps those responsibilities
/// connected without teaching rendering code about Accessibility APIs.
pub struct ActionableLint {
    pub rect: Rect,
    /// The editor's visible bounds. Preserve the full text rectangle so clipping cannot move
    /// an underline from below the viewport onto its bottom edge.
    pub clip_rect: Option<Rect>,
    pub rule_name: String,
    pub lint: Lint,
    pub source_text: String,
    apply_suggestion: Option<Box<dyn FnOnce(Suggestion)>>,
    fix_all_writer: Option<FixAllWriter>,
}

impl PositionedLint {
    pub fn new(rect: Rect, lint: Lint) -> Self {
        Self { rect, lint }
    }
}

impl ActionableLint {
    pub fn new(
        rect: Rect,
        rule_name: String,
        lint: Lint,
        source_text: String,
        apply_suggestion: impl FnOnce(Suggestion) + 'static,
    ) -> Self {
        Self {
            rect,
            clip_rect: None,
            rule_name,
            lint,
            source_text,
            apply_suggestion: Some(Box::new(apply_suggestion)),
            fix_all_writer: None,
        }
    }

    pub fn with_clip_rect(mut self, clip_rect: Option<Rect>) -> Self {
        self.clip_rect = clip_rect;
        self
    }

    pub fn visible_rect(&self) -> Option<Rect> {
        match self.clip_rect {
            Some(clip) => self.rect.intersection(clip),
            None => Some(self.rect),
        }
    }

    /// PROTOTYPE: adds the writer for "Fix all". Without it, the popup has no "Fix all" row.
    pub fn with_fix_all_writer(mut self, writer: FixAllWriter) -> Self {
        self.fix_all_writer = Some(writer);
        self
    }

    pub fn fix_all_writer(&self) -> Option<FixAllWriter> {
        self.fix_all_writer.clone()
    }

    pub fn apply_suggestion(&mut self, suggestion: Suggestion) {
        if let Some(apply_suggestion) = self.apply_suggestion.take() {
            apply_suggestion(suggestion);
        }
    }
}

impl ColoredRect {
    pub fn new(x: f64, y: f64, width: f64, height: f64, color: Color) -> Self {
        Self {
            x,
            y,
            width,
            height,
            color,
        }
    }
}
