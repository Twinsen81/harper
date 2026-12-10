//! An iterative Accessibility tree walk with limits.
//!
//! The recursive `accessibility::TreeWalker` uses one stack frame per tree level. A very deep or
//! cyclic Accessibility tree (for example while the display sleeps) overflowed the main thread
//! stack. This walk keeps its own stack on the heap, does not enter an element twice, and stops at
//! a maximum depth, a maximum number of elements and a time budget.

use accessibility::attribute::AXUIElementAttributes;
use accessibility::ui_element::AXUIElement;
use core_foundation::base::{CFHash, TCFType};
use std::cell::RefCell;
use std::collections::HashMap;
use std::time::{Duration, Instant};

/// The limits of one tree walk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WalkLimits {
    /// The deepest level that is visited. The root is at depth 0.
    pub max_depth: usize,
    /// The maximum number of visited elements.
    pub max_elements: usize,
    /// The walk stops when it runs longer than this. Each element costs at least two
    /// Accessibility calls, and the app (for example a Chrome renderer) must answer each call.
    pub time_budget: Duration,
}

/// The limits for a walk from the application element. Normal windows have much fewer elements.
const APPLICATION_WALK_LIMITS: WalkLimits = WalkLimits {
    max_depth: 256,
    max_elements: 20_000,
    time_budget: Duration::from_millis(50),
};

/// The limits for a walk from one element: the focused element, or a text element in the
/// activation check. Normal text fields and their containers have much fewer elements.
const ELEMENT_WALK_LIMITS: WalkLimits = WalkLimits {
    max_depth: 256,
    max_elements: 1_000,
    time_budget: Duration::from_millis(50),
};

/// The limits for the walk over the static texts in a text element (the bounds fallback for
/// Electron editors). A long text has one or more static texts per paragraph, and lints at the
/// end of the text need all of them. The walk runs once per read of the text, not once per lint.
const TEXT_DESCENDANT_WALK_LIMITS: WalkLimits = WalkLimits {
    max_depth: 256,
    max_elements: 20_000,
    time_budget: Duration::from_millis(200),
};

/// Where a walk starts. It selects the limits of the walk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WalkScope {
    /// The walk starts at the application element.
    Application,
    /// The walk starts at one element: the focused element, or a text element.
    Element,
    /// The walk collects the static texts in a text element.
    TextDescendants,
}

impl WalkScope {
    /// The limits of a walk with this scope.
    fn limits(self) -> WalkLimits {
        match self {
            Self::Application => APPLICATION_WALK_LIMITS,
            Self::Element => ELEMENT_WALK_LIMITS,
            Self::TextDescendants => TEXT_DESCENDANT_WALK_LIMITS,
        }
    }
}

/// What the walk does after a visit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WalkFlow {
    /// Visit the children of the element, then the remaining elements.
    Continue,
    /// Stop the walk.
    Exit,
}

/// The summary of one tree walk.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WalkReport {
    /// The number of visited elements.
    pub visited: usize,
    /// The walk skipped children below the maximum depth.
    pub depth_limited: bool,
    /// The walk stopped at the maximum number of elements.
    pub element_limited: bool,
    /// The walk stopped at the time budget.
    pub time_limited: bool,
    /// The number of elements that were found again (a cycle or a shared child) and skipped.
    pub repeated: usize,
    /// The time of the walk with the time of its visits. A visit can lint the text and run a
    /// nested walk (the static text fallback); the nested walk also has its own time.
    pub elapsed: Duration,
}

impl WalkReport {
    /// Returns true when a limit or a repeated element changed the walk.
    pub fn hit_limits(&self) -> bool {
        self.depth_limited || self.element_limited || self.time_limited || self.repeated > 0
    }
}

/// Walks the tree at `root` depth first, in the same order as a recursive walk (parent first,
/// then the children in their order).
///
/// `children` returns the children of a node. `key` returns a hash of a node; nodes with the same
/// key are compared with `==`, so a hash collision does not skip a node. A node that was already
/// visited is skipped with its subtree. `clock` gives the current time for the time budget.
pub fn walk_tree<N: PartialEq>(
    root: N,
    limits: WalkLimits,
    mut children: impl FnMut(&N) -> Vec<N>,
    key: impl Fn(&N) -> u64,
    mut visit: impl FnMut(&N) -> WalkFlow,
    clock: impl Fn() -> Instant,
) -> WalkReport {
    let started = clock();
    let mut report = WalkReport::default();
    let mut seen: HashMap<u64, Vec<N>> = HashMap::new();
    let mut stack = vec![(root, 0usize)];

    while let Some((node, depth)) = stack.pop() {
        let bucket = seen.entry(key(&node)).or_default();
        if bucket.contains(&node) {
            report.repeated += 1;
            continue;
        }

        if report.visited >= limits.max_elements {
            report.element_limited = true;
            break;
        }

        if clock().duration_since(started) >= limits.time_budget {
            report.time_limited = true;
            break;
        }

        report.visited += 1;
        if visit(&node) == WalkFlow::Exit {
            break;
        }

        let node_children = children(&node);
        if depth >= limits.max_depth {
            report.depth_limited |= !node_children.is_empty();
        } else {
            stack.extend(
                node_children
                    .into_iter()
                    .rev()
                    .map(|child| (child, depth + 1)),
            );
        }

        seen.entry(key(&node)).or_default().push(node);
    }

    report.elapsed = clock().duration_since(started);
    report
}

/// [`walk_tree`] with the limits of `scope`.
pub fn walk_tree_in_scope<N: PartialEq>(
    root: N,
    scope: WalkScope,
    children: impl FnMut(&N) -> Vec<N>,
    key: impl Fn(&N) -> u64,
    visit: impl FnMut(&N) -> WalkFlow,
    clock: impl Fn() -> Instant,
) -> WalkReport {
    walk_tree(root, scope.limits(), children, key, visit, clock)
}

/// Walks the Accessibility tree at `root` with the limits of `scope`, and adds the walk to the
/// walk totals of the current poll (see [`take_walk_totals`]). `site` names the walk in the log.
pub fn walk_ax_tree(
    root: &AXUIElement,
    scope: WalkScope,
    site: &str,
    visit: impl FnMut(&AXUIElement) -> WalkFlow,
) -> WalkReport {
    let report = walk_tree_in_scope(
        root.clone(),
        scope,
        ax_children,
        ax_hash,
        visit,
        Instant::now,
    );

    WALK_TOTALS.with_borrow_mut(|totals| totals.add(site, &report, scope.limits()));

    report
}

/// The sum of the Accessibility walks in one poll, or in one log interval.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WalkTotals {
    /// The number of walks.
    pub walks: usize,
    /// The number of visited elements in all walks.
    pub elements: usize,
    /// The most visited elements in one walk.
    pub max_elements: usize,
    /// The time of all walks with their visits (see [`WalkReport::elapsed`]). The time of a
    /// nested walk counts in its own walk and in the outer walk.
    pub time: Duration,
    /// The longest walk with its visits.
    pub max_time: Duration,
    /// The number of walks that hit a limit or skipped a repeated element.
    pub limited: usize,
    /// The log text of the last walk that hit a limit.
    pub last_limit: Option<String>,
}

impl WalkTotals {
    /// Adds one walk at `site` with `limits`.
    pub fn add(&mut self, site: &str, report: &WalkReport, limits: WalkLimits) {
        self.walks += 1;
        self.elements += report.visited;
        self.max_elements = self.max_elements.max(report.visited);
        self.time += report.elapsed;
        self.max_time = self.max_time.max(report.elapsed);
        if let Some(message) = limit_message(site, report, limits) {
            self.limited += 1;
            self.last_limit = Some(message);
        }
    }

    /// Adds the walks of `other`.
    pub fn merge(&mut self, other: WalkTotals) {
        self.walks += other.walks;
        self.elements += other.elements;
        self.max_elements = self.max_elements.max(other.max_elements);
        self.time += other.time;
        self.max_time = self.max_time.max(other.max_time);
        self.limited += other.limited;
        if other.last_limit.is_some() {
            self.last_limit = other.last_limit;
        }
    }
}

thread_local! {
    /// The walks since the last [`take_walk_totals`] call. All walks run on the highlighter's
    /// main thread, inside one poll, also the walks deep inside the text reads, so a return
    /// value would have to go through every text read. The owner is `MacBroker::read_boxes`: it
    /// is the only caller of [`take_walk_totals`], at the start and at the end of each poll.
    static WALK_TOTALS: RefCell<WalkTotals> = RefCell::default();
}

/// Returns the walks of this thread since the last call, and starts a new sum.
pub fn take_walk_totals() -> WalkTotals {
    WALK_TOTALS.take()
}

/// The children of an Accessibility element, or none when they cannot be read.
fn ax_children(element: &AXUIElement) -> Vec<AXUIElement> {
    element
        .children()
        .map(|children| children.iter().map(|child| child.clone()).collect())
        .unwrap_or_default()
}

/// The `CFHash` of an Accessibility element. Equal elements (`CFEqual`) have the same hash.
fn ax_hash(element: &AXUIElement) -> u64 {
    unsafe { CFHash(element.as_CFTypeRef()) as u64 }
}

/// The log line for a walk that hit a limit, or `None` when the walk was normal.
fn limit_message(site: &str, report: &WalkReport, limits: WalkLimits) -> Option<String> {
    report.hit_limits().then(|| {
        format!(
            "Accessibility walk ({site}) stopped at its limits: {} elements visited, walk time with visits {:.1} ms, depth limit {} reached: {}, element limit {} reached: {}, time limit {} ms reached: {}, repeated elements skipped: {}",
            report.visited,
            millis(report.elapsed),
            limits.max_depth,
            report.depth_limited,
            limits.max_elements,
            report.element_limited,
            limits.time_budget.as_millis(),
            report.time_limited,
            report.repeated,
        )
    })
}

/// A duration in milliseconds, for the log.
pub fn millis(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1000.0
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A clock that does not advance, so the time budget never stops a walk.
    fn frozen_clock() -> impl Fn() -> Instant {
        let start = Instant::now();
        move || start
    }

    /// A clock that advances by `step` on each call.
    fn stepping_clock(step: Duration) -> impl Fn() -> Instant {
        let start = Instant::now();
        let calls = std::cell::Cell::new(0u32);
        move || {
            let now = start + step * calls.get();
            calls.set(calls.get() + 1);
            now
        }
    }

    /// A fake tree: node `n` has the children `tree[n]`.
    fn walk_fake(tree: &[Vec<u32>], limits: WalkLimits) -> (Vec<u32>, WalkReport) {
        walk_fake_with_clock(tree, limits, frozen_clock())
    }

    fn walk_fake_with_clock(
        tree: &[Vec<u32>],
        limits: WalkLimits,
        clock: impl Fn() -> Instant,
    ) -> (Vec<u32>, WalkReport) {
        let mut visited = Vec::new();
        let report = walk_tree(
            0u32,
            limits,
            |node| tree.get(*node as usize).cloned().unwrap_or_default(),
            |node| u64::from(*node),
            |node| {
                visited.push(*node);
                WalkFlow::Continue
            },
            clock,
        );
        (visited, report)
    }

    /// A chain 0 -> 1 -> ... -> `len - 1`.
    fn chain(len: u32) -> Vec<Vec<u32>> {
        (0..len)
            .map(|node| {
                if node + 1 < len {
                    vec![node + 1]
                } else {
                    Vec::new()
                }
            })
            .collect()
    }

    const SMALL: WalkLimits = WalkLimits {
        max_depth: 10,
        max_elements: 100,
        time_budget: Duration::from_millis(50),
    };

    #[test]
    fn normal_tree_is_visited_in_recursive_order() {
        // 0 -> [1, 4], 1 -> [2, 3], 4 -> [5]
        let tree = [vec![1, 4], vec![2, 3], vec![], vec![], vec![5], vec![]];

        let (visited, report) = walk_fake(&tree, SMALL);

        assert_eq!(visited, vec![0, 1, 2, 3, 4, 5]);
        assert_eq!(
            report,
            WalkReport {
                visited: 6,
                ..WalkReport::default()
            }
        );
        assert_eq!(limit_message("test", &report, SMALL), None);
    }

    #[test]
    fn deep_chain_stops_at_max_depth() {
        let tree = chain(1_000_000);

        let (visited, report) = walk_fake(&tree, SMALL);

        assert_eq!(visited, (0..=10).collect::<Vec<_>>());
        assert!(report.depth_limited);
        assert!(!report.element_limited);
        assert_eq!(report.visited, 11);
    }

    #[test]
    fn deep_chain_with_default_limits_does_not_overflow() {
        let tree = chain(1_000_000);

        let (visited, report) = walk_fake(&tree, APPLICATION_WALK_LIMITS);

        assert_eq!(visited.len(), APPLICATION_WALK_LIMITS.max_depth + 1);
        assert!(report.depth_limited);
    }

    #[test]
    fn chain_at_max_depth_is_not_limited() {
        let tree = chain(11);

        let (visited, report) = walk_fake(&tree, SMALL);

        assert_eq!(visited.len(), 11);
        assert!(!report.hit_limits());
    }

    #[test]
    fn cycle_is_visited_once() {
        // 0 -> 1 -> 2 -> 0
        let tree = [vec![1], vec![2], vec![0]];

        let (visited, report) = walk_fake(&tree, SMALL);

        assert_eq!(visited, vec![0, 1, 2]);
        assert_eq!(report.repeated, 1);
        assert!(!report.depth_limited);
        assert!(!report.element_limited);
        assert!(report.hit_limits());
    }

    #[test]
    fn self_cycle_is_visited_once() {
        let tree = [vec![0, 0, 0]];

        let (visited, report) = walk_fake(&tree, SMALL);

        assert_eq!(visited, vec![0]);
        assert_eq!(report.repeated, 3);
    }

    #[test]
    fn wide_tree_stops_at_max_elements() {
        let tree = vec![(1..=1_000).collect::<Vec<u32>>()];

        let (visited, report) = walk_fake(&tree, SMALL);

        assert_eq!(visited, (0..100).collect::<Vec<_>>());
        assert!(report.element_limited);
        assert!(!report.depth_limited);
        assert_eq!(report.visited, 100);
    }

    #[test]
    fn wide_tree_below_max_elements_is_complete() {
        let tree = vec![(1..=99).collect::<Vec<u32>>()];

        let (visited, report) = walk_fake(&tree, SMALL);

        assert_eq!(visited.len(), 100);
        assert!(!report.hit_limits());
    }

    #[test]
    fn hash_collision_does_not_skip_a_node() {
        let tree = [vec![1, 2], vec![], vec![]];
        let mut visited = Vec::new();

        let report = walk_tree(
            0u32,
            SMALL,
            |node| tree[*node as usize].clone(),
            |_| 7,
            |node| {
                visited.push(*node);
                WalkFlow::Continue
            },
            frozen_clock(),
        );

        assert_eq!(visited, vec![0, 1, 2]);
        assert!(!report.hit_limits());
    }

    #[test]
    fn exit_stops_the_walk() {
        let tree = [vec![1, 2], vec![3], vec![], vec![]];
        let mut visited = Vec::new();

        let report = walk_tree(
            0u32,
            SMALL,
            |node| tree[*node as usize].clone(),
            |node| u64::from(*node),
            |node| {
                visited.push(*node);
                if *node == 3 {
                    WalkFlow::Exit
                } else {
                    WalkFlow::Continue
                }
            },
            frozen_clock(),
        );

        assert_eq!(visited, vec![0, 1, 3]);
        assert!(!report.hit_limits());
    }

    #[test]
    fn limit_message_is_one_line_for_deep_and_cyclic_trees() {
        let (_, deep) = walk_fake(&chain(1_000), SMALL);
        let (_, cyclic) = walk_fake(&[vec![1], vec![0]], SMALL);

        for report in [deep, cyclic] {
            let message = limit_message("test", &report, SMALL).expect("a log line");
            assert!(message.starts_with("Accessibility walk (test) stopped at its limits"));
            assert!(!message.contains('\n'));
        }
    }

    #[test]
    fn wide_tree_stops_at_the_time_budget() {
        let tree = vec![(1..=1_000).collect::<Vec<u32>>()];

        // The walk reads the clock once at the start and once before each visit, so with 10 ms
        // per call the 50 ms budget allows 4 visits.
        let (visited, report) =
            walk_fake_with_clock(&tree, SMALL, stepping_clock(Duration::from_millis(10)));

        assert_eq!(visited, vec![0, 1, 2, 3]);
        assert!(report.time_limited);
        assert!(!report.element_limited);
        assert!(report.hit_limits());
        assert_eq!(report.elapsed, Duration::from_millis(60));
    }

    #[test]
    fn fast_walk_is_not_time_limited() {
        let tree = vec![(1..=9).collect::<Vec<u32>>()];

        let (visited, report) =
            walk_fake_with_clock(&tree, SMALL, stepping_clock(Duration::from_millis(1)));

        assert_eq!(visited.len(), 10);
        assert!(!report.hit_limits());
        assert_eq!(report.elapsed, Duration::from_millis(11));
    }

    #[test]
    fn element_walk_limits_are_much_lower_than_application_walk_limits() {
        assert_eq!(WalkScope::Application.limits(), APPLICATION_WALK_LIMITS);
        assert_eq!(WalkScope::Element.limits(), ELEMENT_WALK_LIMITS);
        assert_eq!(
            WalkScope::TextDescendants.limits(),
            TEXT_DESCENDANT_WALK_LIMITS
        );
        const {
            assert!(ELEMENT_WALK_LIMITS.max_elements * 10 <= APPLICATION_WALK_LIMITS.max_elements);
        }
        // The text descendant walk runs once per text read, so it may take longer.
        for limits in [ELEMENT_WALK_LIMITS, APPLICATION_WALK_LIMITS] {
            assert!(limits.time_budget >= Duration::from_millis(20));
            assert!(limits.time_budget <= Duration::from_millis(50));
        }
    }

    #[test]
    fn time_limit_is_in_the_limit_message() {
        let tree = vec![(1..=1_000).collect::<Vec<u32>>()];
        let (_, report) =
            walk_fake_with_clock(&tree, SMALL, stepping_clock(Duration::from_millis(10)));

        let message = limit_message("test", &report, SMALL).expect("a log line");

        assert!(message.contains("4 elements visited, walk time with visits 60.0 ms"));
        assert!(message.contains("time limit 50 ms reached: true"));
    }

    #[test]
    fn walk_totals_add_and_merge_walks() {
        let (_, normal) = walk_fake(&[vec![1, 2], vec![], vec![]], SMALL);
        let (_, cyclic) = walk_fake(&[vec![1], vec![0]], SMALL);
        let mut first = WalkTotals::default();
        first.add("normal", &normal, SMALL);
        let mut second = WalkTotals::default();
        second.add("cyclic", &cyclic, SMALL);

        first.merge(second);

        assert_eq!(first.walks, 2);
        assert_eq!(first.elements, 5);
        assert_eq!(first.max_elements, 3);
        assert_eq!(first.limited, 1);
        assert!(
            first
                .last_limit
                .as_deref()
                .is_some_and(|line| line.starts_with("Accessibility walk (cyclic)"))
        );
    }

    #[test]
    fn walk_totals_are_taken_once() {
        take_walk_totals();
        WALK_TOTALS.with_borrow_mut(|totals| {
            totals.add("test", &WalkReport::default(), SMALL);
        });

        assert_eq!(take_walk_totals().walks, 1);
        assert_eq!(take_walk_totals(), WalkTotals::default());
    }
}
