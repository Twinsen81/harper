use super::text_handler::{TextHandler, TextTarget, write_edits};
use accessibility::Error;
use accessibility::attribute::AXUIElementAttributes;
use accessibility::ui_element::AXUIElement;
use accessibility_sys::{
    AXUIElementCopyParameterizedAttributeValue, AXValueCreate, AXValueGetType, AXValueGetValue,
    AXValueRef, kAXBoundsForRangeParameterizedAttribute, kAXErrorIllegalArgument, kAXErrorNoValue,
    kAXErrorParameterizedAttributeUnsupported, kAXErrorSuccess, kAXValueTypeCFRange,
    kAXValueTypeCGRect,
};
use core::{ffi::c_void, mem::MaybeUninit};
use core_foundation::base::{CFRange, CFType, TCFType};
use core_foundation::string::CFString;
use objc2_foundation::NSRect;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;
use std::{
    cell::{Cell, OnceCell, RefCell},
    ptr,
};

use crate::os_broker::{ObservedText, TextObserver, TextReadMetrics};
use crate::rect::{ActionableLint, FixAllWriter, Rect};
use std::time::Instant;

use super::LintCallback;
use super::ax_walk::{WalkFlow, WalkScope, walk_ax_tree};
use super::field_ids::FieldIds;

/// PROTOTYPE: the observer of the linted text fields and the ids of the fields (see
/// [`crate::os_broker::OsBroker::set_text_observer`]).
pub struct TextObservation {
    pub observer: TextObserver,
    pub field_ids: FieldIds<AXUIElement>,
}

/// Outcome of asking macOS for the bounds of a text range.
pub enum TextRangeBoundsProbe {
    Success(Rect),
    Unavailable,
    InvalidRangeValue,
    AxError(i32),
}

impl TextRangeBoundsProbe {
    /// Returns true only when the probe produced non-zero text geometry.
    pub fn has_usable_text_metrics(self) -> bool {
        matches!(self, Self::Success(_))
    }
}

/// Converts a Core Foundation value to a Rust string when it is a `CFString`.
pub fn cf_type_to_string(value: &CFType) -> Option<String> {
    value
        .instance_of::<CFString>()
        .then(|| unsafe { CFString::wrap_under_get_rule(value.as_CFTypeRef() as _) }.to_string())
}

/// Probes `AXBoundsForRange` for a specific text range on an element.
pub fn probe_element_rect_for_text_range(
    element: &AXUIElement,
    start_index: isize,
    length: isize,
) -> TextRangeBoundsProbe {
    let range = CFRange {
        location: start_index,
        length,
    };

    let range_value_ref = unsafe {
        AXValueCreate(
            kAXValueTypeCFRange,
            &range as *const CFRange as *const c_void,
        )
    };

    if range_value_ref.is_null() {
        return TextRangeBoundsProbe::InvalidRangeValue;
    }

    let range_value = unsafe { CFType::wrap_under_create_rule(range_value_ref as _) };
    let attr = CFString::new(kAXBoundsForRangeParameterizedAttribute);
    let mut value = ptr::null();

    let error = unsafe {
        AXUIElementCopyParameterizedAttributeValue(
            element.as_concrete_TypeRef(),
            attr.as_concrete_TypeRef(),
            range_value.as_CFTypeRef(),
            &mut value,
        )
    };

    if error == kAXErrorNoValue || error == kAXErrorParameterizedAttributeUnsupported {
        return TextRangeBoundsProbe::Unavailable;
    }

    if error != kAXErrorSuccess {
        return TextRangeBoundsProbe::AxError(error);
    }

    if value.is_null() {
        return TextRangeBoundsProbe::Unavailable;
    }

    let value = unsafe { CFType::wrap_under_create_rule(value) };
    let ax_value = value.as_CFTypeRef() as AXValueRef;
    let value_type = unsafe { AXValueGetType(ax_value) };

    if value_type != kAXValueTypeCGRect {
        return TextRangeBoundsProbe::Unavailable;
    }

    let mut rect = MaybeUninit::<NSRect>::uninit();

    let ok = unsafe {
        AXValueGetValue(
            ax_value,
            kAXValueTypeCGRect,
            rect.as_mut_ptr() as *mut c_void,
        )
    };

    if !ok {
        return TextRangeBoundsProbe::Unavailable;
    }

    let rect = unsafe { rect.assume_init() };

    let rect = Rect {
        x: rect.origin.x,
        y: rect.origin.y,
        width: rect.size.width,
        height: rect.size.height,
    };

    if rect_has_usable_text_metrics(rect) {
        TextRangeBoundsProbe::Success(rect)
    } else {
        TextRangeBoundsProbe::Unavailable
    }
}

/// Returns whether a text rectangle has enough geometry to render a highlight.
fn rect_has_usable_text_metrics(rect: Rect) -> bool {
    rect.width > 0.0 && rect.height > 0.0
}

/// Collects lint rectangles while walking supported text elements in an AX tree.
pub struct RectCollector<'a> {
    rects: RefCell<Vec<ActionableLint>>,
    pid: i32,
    bundle_id: Arc<str>,
    handler: Arc<dyn TextHandler>,
    expected_rect_count: Cell<usize>,
    clipped_rect_count: Cell<usize>,
    text_chars: Cell<usize>,
    read_failed: Cell<bool>,
    /// The walk visited a supported text element (also when its text could not be read).
    saw_text_element: Cell<bool>,
    lint_text: RefCell<&'a mut LintCallback<'a>>,
    observation: Option<RefCell<&'a mut TextObservation>>,
}

impl RectCollector<'_> {
    /// Reads and lints one element of the walk when it is a supported text element. The walk
    /// stops after the first text element that could be read: it is the focused field, or the
    /// first field below the focused element.
    pub fn visit(&self, element: &AXUIElement) -> WalkFlow {
        if !is_supported_text_element(element) {
            return WalkFlow::Continue;
        }
        self.saw_text_element.set(true);

        let target = TextTarget {
            pid: self.pid,
            bundle_id: self.bundle_id.clone(),
            element: element.clone(),
        };
        let started = Instant::now();
        let Ok(string) = self.handler.read_text(&target) else {
            self.read_failed.set(true);
            return WalkFlow::Continue;
        };
        self.text_chars.set(string.chars().count());
        let read_us = started.elapsed().as_micros() as u64;

        let mut rects = self.rects.borrow_mut();
        let lint_started = Instant::now();
        let organized_lints = (self.lint_text.borrow_mut())(&string);
        let lint_us = lint_started.elapsed().as_micros() as u64;
        let observed_lints = self
            .observation
            .as_ref()
            .filter(|observer| (observer.borrow().observer.is_active)())
            .map(|_| organized_lints.clone());
        let fix_all_writer = fix_all_writer(&target, &string, &self.handler);
        let bounds_started = Instant::now();
        let bounds = TextRangeBounds::new(element, &string);
        let clip_rect = organized_lints
            .values()
            .any(|lints| !lints.is_empty())
            .then(|| super::visible_bounds::element_clip_rect(element))
            .flatten();

        for (rule_name, lints) in organized_lints {
            for lint in lints {
                self.expected_rect_count
                    .set(self.expected_rect_count.get() + 1);

                if clip_rect.is_some_and(|clip| clip.width == 0.0 || clip.height == 0.0) {
                    self.clipped_rect_count
                        .set(self.clipped_rect_count.get() + 1);
                    continue;
                }

                let rect = if harper_llm::is_proofreading(&lint) {
                    lint.span
                        .end
                        .checked_sub(1)
                        .and_then(|last| bounds.rect(last, 1))
                        .map(crate::proofreading::badge_rect)
                } else {
                    bounds.rect(lint.span.start, lint.span.len())
                };
                if let Some(rect) = rect {
                    if clip_rect.is_some_and(|clip| rect.intersection(clip).is_none()) {
                        self.clipped_rect_count
                            .set(self.clipped_rect_count.get() + 1);
                        continue;
                    }
                    let target = target.clone();
                    let source_text = string.clone();
                    let suggestion_source_text = string.clone();
                    let span = lint.span;
                    let handler = self.handler.clone();

                    rects.push(
                        ActionableLint::new(
                            rect,
                            rule_name.clone(),
                            lint,
                            source_text,
                            move |suggestion| {
                                if let Err(error) = handler.write_text(
                                    &target,
                                    &suggestion_source_text,
                                    span,
                                    &suggestion,
                                ) {
                                    eprintln!("Unable to apply suggestion: {error}");
                                }
                            },
                        )
                        .with_clip_rect(clip_rect)
                        .with_fix_all_writer(fix_all_writer.clone()),
                    );
                }
            }
        }

        if let Some(observation) = &self.observation {
            let mut observation = observation.borrow_mut();
            if let Some(lints) = &observed_lints {
                let field = observation.field_ids.id_of(element);
                (observation.observer.observe)(&ObservedText {
                    field,
                    app: &self.bundle_id,
                    text: &string,
                    lints,
                    rectangles: &rects,
                    metrics: TextReadMetrics {
                        read_us,
                        lint_us,
                        bounds_us: bounds_started.elapsed().as_micros() as u64,
                        direct_rectangles: bounds.direct.get(),
                        fallback_rectangles: bounds.fallback.get(),
                        static_text_nodes: bounds.static_texts.get().map_or(0, Vec::len),
                        clipped_rectangles: self.clipped_rect_count.get(),
                        visible_bounds: clip_rect,
                    },
                });
            } else {
                observation.field_ids.forget_all();
            }
        }

        WalkFlow::Exit
    }
}

impl<'a> RectCollector<'a> {
    pub fn new(
        lint_text: &'a mut LintCallback,
        pid: i32,
        bundle_id: Arc<str>,
        handler: Arc<dyn TextHandler>,
        observation: Option<&'a mut TextObservation>,
    ) -> Self {
        Self {
            pid,
            bundle_id,
            handler,
            rects: RefCell::new(Vec::new()),
            expected_rect_count: Cell::new(0),
            clipped_rect_count: Cell::new(0),
            text_chars: Cell::new(0),
            read_failed: Cell::new(false),
            saw_text_element: Cell::new(false),
            lint_text: RefCell::new(lint_text),
            observation: observation.map(RefCell::new),
        }
    }

    /// Returns whether the walk visited a supported text element.
    pub fn saw_text_element(&self) -> bool {
        self.saw_text_element.get()
    }

    /// Logs counts and the root's role, never the text or the suggestions.
    pub fn log_diagnostics(&self, root: &AXUIElement) {
        eprintln!(
            "Accessibility text for {}: root {}, text element {}, chars {}, lints {}, rectangles {}, clipped {}, read failed {}",
            self.bundle_id,
            root.role().map(|role| role.to_string()).unwrap_or_default(),
            self.saw_text_element.get(),
            self.text_chars.get(),
            self.expected_rect_count.get(),
            self.rects.borrow().len(),
            self.clipped_rect_count.get(),
            self.read_failed.get(),
        );
    }

    pub fn unwrap_rects(self) -> Option<Vec<ActionableLint>> {
        let rects = self.rects.into_inner();

        // After a successful text read, draw only rectangles verified in this read. Missing
        // range geometry is common for off-screen text. Retaining earlier rectangles here
        // would leave underlines at the last visible position while the document scrolls.
        if rects.is_empty() && self.read_failed.get() {
            None
        } else {
            Some(rects)
        }
    }
}

/// PROTOTYPE: the "Fix all" writer for the text element at `target` with the text `snapshot`.
/// It uses the same handler as the single suggestions.
fn fix_all_writer(
    target: &TextTarget,
    snapshot: &str,
    handler: &Arc<dyn TextHandler>,
) -> FixAllWriter {
    let target = target.clone();
    let snapshot = snapshot.to_owned();
    let handler = handler.clone();

    Rc::new(move |edits| {
        write_edits(handler.as_ref(), &target, &snapshot, edits).map_err(|error| {
            eprintln!("Unable to fix all: {error}");
            error.to_string()
        })
    })
}

/// Returns whether an accessibility element has a text role Harper can lint.
pub fn is_supported_text_element(el: &AXUIElement) -> bool {
    if let Ok(role) = el.role() {
        return is_supported_text_role(&role.to_string());
    }

    false
}

/// Returns whether an AX role represents editable text supported by the highlighter.
fn is_supported_text_role(role: &str) -> bool {
    matches!(role, "AXTextArea" | "AXTextField")
}

/// Finds the bounds of text ranges in one text element.
///
/// Chromium-based apps (e.g. Slack) report degenerate `AXBoundsForRange` rects on the editable
/// `AXTextArea` wrapper but expose usable bounds on the `AXStaticText` leaf nodes inside it. The
/// leaves are collected on the first range that needs them, and only once, so a read of the text
/// walks the element at most once and not once per lint.
pub struct TextRangeBounds<'a> {
    element: &'a AXUIElement,
    full_chars: Vec<char>,
    static_texts: OnceCell<Vec<(AXUIElement, Range<usize>)>>,
    direct: Cell<usize>,
    fallback: Cell<usize>,
}

impl<'a> TextRangeBounds<'a> {
    /// Creates the bounds finder for `element` with the text `full_text`.
    pub fn new(element: &'a AXUIElement, full_text: &str) -> Self {
        Self {
            element,
            full_chars: full_text.chars().collect(),
            static_texts: OnceCell::new(),
            direct: Cell::new(0),
            fallback: Cell::new(0),
        }
    }

    /// The bounds of `length` chars at `start_index`, from the element itself or from the
    /// static text that contains the range.
    pub fn rect(&self, start_index: usize, length: usize) -> Option<Rect> {
        let (start, units) = utf16_text_range(&self.full_chars, start_index, length)?;
        if let Ok(Some(rect)) = element_rect_for_text_range(self.element, start, units) {
            self.direct.set(self.direct.get() + 1);
            return Some(rect);
        }

        let rect = self
            .static_texts
            .get_or_init(|| static_texts(self.element, &self.full_chars))
            .iter()
            .filter(|(_, range)| start_index >= range.start && start_index + length <= range.end)
            .find_map(|(child, range)| {
                let (start, units) = utf16_text_range(
                    &self.full_chars[range.clone()],
                    start_index - range.start,
                    length,
                )?;
                element_rect_for_text_range(child, start, units)
                    .ok()
                    .flatten()
            });
        if rect.is_some() {
            self.fallback.set(self.fallback.get() + 1);
        }
        rect
    }
}

/// Harper spans count characters; macOS text ranges count UTF-16 code units.
fn utf16_text_range(chars: &[char], start: usize, length: usize) -> Option<(isize, isize)> {
    let end = start.checked_add(length)?;
    let text = chars.get(start..end)?;
    let units = |chars: &[char]| chars.iter().copied().map(char::len_utf16).sum::<usize>() as isize;
    Some((units(&chars[..start]), units(text)))
}

/// The non-empty `AXStaticText` descendants of `element`, located in `full_chars`.
fn static_texts(element: &AXUIElement, full_chars: &[char]) -> Vec<(AXUIElement, Range<usize>)> {
    let mut texts = Vec::new();
    walk_ax_tree(
        element,
        WalkScope::TextDescendants,
        "static text fallback",
        |child| {
            if let Some(text) = static_text(child) {
                texts.push((child.clone(), text));
            }
            WalkFlow::Continue
        },
    );

    locate_texts(full_chars, texts)
}

/// The text of `element` when it is a non-empty `AXStaticText`.
fn static_text(element: &AXUIElement) -> Option<String> {
    let role = element.role().ok()?;
    if role != "AXStaticText" {
        return None;
    }

    let value = element.value().ok()?;
    cf_type_to_string(&value).filter(|text| !text.is_empty())
}

/// Locates each text in `full_chars`, in order. Each text is searched after the end of the
/// previous located text, to absorb any separators the parent inserts between children. A text
/// that is not found is left out.
fn locate_texts<N>(full_chars: &[char], texts: Vec<(N, String)>) -> Vec<(N, Range<usize>)> {
    let mut cursor = 0usize;

    texts
        .into_iter()
        .filter_map(|(node, text)| {
            let chars: Vec<char> = text.chars().collect();
            let start = find_char_subslice(full_chars, &chars, cursor)?;
            cursor = start + chars.len();
            Some((node, start..cursor))
        })
        .collect()
}

/// Finds `needle` within `haystack` starting at char offset `from`.
fn find_char_subslice(haystack: &[char], needle: &[char], from: usize) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }

    let end = haystack.len() - needle.len();
    (from..=end).find(|&i| haystack[i..i + needle.len()] == *needle)
}

fn element_rect_for_text_range(
    element: &AXUIElement,
    start_index: isize,
    length: isize,
) -> Result<Option<Rect>, Error> {
    match probe_element_rect_for_text_range(element, start_index, length) {
        TextRangeBoundsProbe::Success(rect) => Ok(Some(rect)),
        TextRangeBoundsProbe::InvalidRangeValue => Err(Error::Ax(kAXErrorIllegalArgument)),
        TextRangeBoundsProbe::AxError(error) => Err(Error::Ax(error)),
        TextRangeBoundsProbe::Unavailable => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mac_broker::ax_walk::walk_tree_in_scope;
    use crate::rect::Rect;
    use std::time::{Duration, Instant};

    fn empty_collection(
        expected: usize,
        clipped: usize,
        failed: bool,
    ) -> Option<Vec<ActionableLint>> {
        let mut lint_text = |_: &str| Default::default();
        let collector = RectCollector::new(
            &mut lint_text,
            1,
            "test.app".into(),
            Arc::new(super::super::text_handler::RoutingTextHandler::default()),
            None,
        );
        collector.expected_rect_count.set(expected);
        collector.clipped_rect_count.set(clipped);
        collector.read_failed.set(failed);
        collector.unwrap_rects()
    }

    #[test]
    fn all_lints_scrolled_out_is_a_successful_empty_read() {
        assert!(empty_collection(2, 2, false).unwrap().is_empty());
        // Empty frames are real successful results and must clear ShownTarget's old lints.
        let mut shown = super::super::shown_target::ShownTarget::default();
        shown.decide(Some(1), Some(vec!["old underline"]));
        let read = empty_collection(2, 2, false).map(|_| Vec::<&str>::new());
        assert_eq!(shown.decide(Some(1), read), Some(Vec::new()));
    }

    #[test]
    fn missing_range_geometry_after_a_successful_read_clears_previous_lints() {
        assert!(empty_collection(2, 0, false).unwrap().is_empty());
        assert!(empty_collection(2, 1, false).unwrap().is_empty());
        // The reported Chrome case: four lints, two clipped and two without bounds. Neither
        // missing range may resurrect the previous two rectangles for the scrolled-out words.
        let mut shown = super::super::shown_target::ShownTarget::default();
        shown.decide(Some(1), Some(vec!["first run", "second run"]));
        let read = empty_collection(4, 2, false).map(|_| Vec::<&str>::new());
        assert_eq!(shown.decide(Some(1), read), Some(Vec::new()));
    }

    #[test]
    fn failed_text_read_still_retains_previous_lints() {
        assert!(empty_collection(2, 2, true).is_none());
        assert!(empty_collection(0, 0, false).unwrap().is_empty());
    }

    #[test]
    fn geometry_after_emoji_uses_utf16_offsets() {
        let chars: Vec<char> = "🙂 I saw teh cat".chars().collect();
        assert_eq!(utf16_text_range(&chars, 8, 3), Some((9, 3)));
        assert_eq!(utf16_text_range(&chars, 0, 1), Some((0, 2)));
    }

    #[test]
    fn static_text_geometry_uses_offsets_relative_to_the_child() {
        let chars: Vec<char> = "First line\n🙂 teh cat".chars().collect();
        let child = 11..chars.len();
        assert_eq!(utf16_text_range(&chars[child], 2, 3), Some((3, 3)));
    }

    #[test]
    fn invalid_geometry_ranges_are_rejected() {
        let chars: Vec<char> = "hello".chars().collect();
        assert_eq!(utf16_text_range(&chars, 4, 2), None);
        assert_eq!(utf16_text_range(&chars, usize::MAX, 1), None);
    }

    #[test]
    fn supported_text_roles_include_text_area_and_text_field() {
        assert!(is_supported_text_role("AXTextArea"));
        assert!(is_supported_text_role("AXTextField"));
    }

    #[test]
    fn supported_text_roles_reject_unrelated_roles() {
        assert!(!is_supported_text_role("AXButton"));
        assert!(!is_supported_text_role("AXStaticText"));
        assert!(!is_supported_text_role(""));
    }

    #[test]
    fn finds_char_subslice_respecting_offset() {
        let haystack: Vec<char> = "one\ntwo two".chars().collect();
        let needle: Vec<char> = "two".chars().collect();

        assert_eq!(find_char_subslice(&haystack, &needle, 0), Some(4));
        assert_eq!(find_char_subslice(&haystack, &needle, 5), Some(8));
        assert_eq!(find_char_subslice(&haystack, &needle, 9), None);
        assert_eq!(find_char_subslice(&haystack, &[], 0), None);
        assert_eq!(find_char_subslice(&[], &needle, 0), None);
    }

    /// A text element with `count` static texts ("word0", "word1", ...), separated by spaces in
    /// the full text, as in an Electron editor with one static text per paragraph.
    fn long_text(count: u32) -> (Vec<Vec<u32>>, String) {
        let tree = std::iter::once((1..=count).collect())
            .chain((1..=count).map(|_| Vec::new()))
            .collect();
        let full_text = (1..=count)
            .map(|node| format!("word{node}"))
            .collect::<Vec<_>>()
            .join(" ");
        (tree, full_text)
    }

    /// Collects the static texts of the fake text element (node 0) like [`static_texts`], with a
    /// clock that advances by `per_element` for each visited element.
    fn fake_static_texts(
        tree: &[Vec<u32>],
        full_text: &str,
        scope: WalkScope,
        per_element: Duration,
    ) -> (
        Vec<(u32, Range<usize>)>,
        crate::mac_broker::ax_walk::WalkReport,
    ) {
        let start = Instant::now();
        let calls = Cell::new(0u32);
        let mut texts = Vec::new();

        let report = walk_tree_in_scope(
            0u32,
            scope,
            |node| tree[*node as usize].clone(),
            |node| u64::from(*node),
            |node| {
                if *node > 0 {
                    texts.push((*node, format!("word{node}")));
                }
                WalkFlow::Continue
            },
            || {
                calls.set(calls.get() + 1);
                start + per_element * calls.get()
            },
        );

        let full_chars: Vec<char> = full_text.chars().collect();
        (locate_texts(&full_chars, texts), report)
    }

    #[test]
    fn static_text_fallback_finds_the_late_text_of_a_long_text() {
        let count = 3_000;
        let (tree, full_text) = long_text(count);

        // 0.05 ms per element: 3,001 elements take about 150 ms.
        let (texts, report) = fake_static_texts(
            &tree,
            &full_text,
            WalkScope::TextDescendants,
            Duration::from_micros(50),
        );

        assert!(!report.element_limited);
        assert!(!report.time_limited);
        assert_eq!(report.visited, count as usize + 1);
        assert_eq!(texts.len(), count as usize);
        let (last, range) = texts.last().expect("the last static text");
        assert_eq!(*last, count);
        let full_chars: Vec<char> = full_text.chars().collect();
        assert_eq!(
            full_chars[range.clone()].iter().collect::<String>(),
            format!("word{count}")
        );
        assert_eq!(range.end, full_chars.len());
    }

    #[test]
    fn element_limits_would_cut_the_static_text_fallback() {
        let (tree, full_text) = long_text(3_000);

        let (texts, report) = fake_static_texts(
            &tree,
            &full_text,
            WalkScope::Element,
            Duration::from_micros(50),
        );

        assert!(report.element_limited || report.time_limited);
        assert!(texts.len() < 1_000);
    }

    #[test]
    fn located_texts_skip_separators_and_missing_texts() {
        let full_chars: Vec<char> = "one\ntwo two".chars().collect();
        let texts = vec![
            (1, "one".to_string()),
            (2, "missing".to_string()),
            (3, "two".to_string()),
            (4, "two".to_string()),
        ];

        assert_eq!(
            locate_texts(&full_chars, texts),
            vec![(1, 0..3), (3, 4..7), (4, 8..11)]
        );
    }

    #[test]
    fn text_range_bounds_probe_requires_non_zero_geometry() {
        let usable = TextRangeBoundsProbe::Success(Rect {
            x: 10.0,
            y: 20.0,
            width: 1.0,
            height: 12.0,
        });
        let unavailable = TextRangeBoundsProbe::Unavailable;

        assert!(usable.has_usable_text_metrics());
        assert!(!unavailable.has_usable_text_metrics());
        assert!(rect_has_usable_text_metrics(Rect {
            x: 0.0,
            y: 0.0,
            width: 1.0,
            height: 1.0,
        }));
        assert!(!rect_has_usable_text_metrics(Rect {
            x: 0.0,
            y: 0.0,
            width: 0.0,
            height: 1.0,
        }));
    }
}
