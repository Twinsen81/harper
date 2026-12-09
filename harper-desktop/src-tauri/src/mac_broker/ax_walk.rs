//! An iterative Accessibility tree walk with limits.
//!
//! The recursive `accessibility::TreeWalker` uses one stack frame per tree level. A very deep or
//! cyclic Accessibility tree (for example while the display sleeps) overflowed the main thread
//! stack. This walk keeps its own stack on the heap, does not enter an element twice, and stops at
//! a maximum depth and a maximum number of elements.

use accessibility::attribute::AXUIElementAttributes;
use accessibility::ui_element::AXUIElement;
use core_foundation::base::{CFHash, TCFType};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// The limits of one tree walk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WalkLimits {
    /// The deepest level that is visited. The root is at depth 0.
    pub max_depth: usize,
    /// The maximum number of visited elements.
    pub max_elements: usize,
}

/// The limits for the Accessibility walks of the Desktop app. Normal text fields are much less
/// deep, and normal windows have much fewer elements.
pub const AX_WALK_LIMITS: WalkLimits = WalkLimits {
    max_depth: 256,
    max_elements: 20_000,
};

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
    /// The number of elements that were found again (a cycle or a shared child) and skipped.
    pub repeated: usize,
}

impl WalkReport {
    /// Returns true when a limit or a repeated element changed the walk.
    pub fn hit_limits(&self) -> bool {
        self.depth_limited || self.element_limited || self.repeated > 0
    }
}

/// Walks the tree at `root` depth first, in the same order as a recursive walk (parent first,
/// then the children in their order).
///
/// `children` returns the children of a node. `key` returns a hash of a node; nodes with the same
/// key are compared with `==`, so a hash collision does not skip a node. A node that was already
/// visited is skipped with its subtree.
pub fn walk_tree<N: PartialEq>(
    root: N,
    limits: WalkLimits,
    mut children: impl FnMut(&N) -> Vec<N>,
    key: impl Fn(&N) -> u64,
    mut visit: impl FnMut(&N) -> WalkFlow,
) -> WalkReport {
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

    report
}

/// Walks the Accessibility tree at `root` with [`AX_WALK_LIMITS`]. When the walk hits a limit,
/// it writes one line to stderr (at most one line per [`LIMIT_LOG_INTERVAL`] for all walks).
/// `site` names the walk in that line.
pub fn walk_ax_tree(
    root: &AXUIElement,
    site: &str,
    visit: impl FnMut(&AXUIElement) -> WalkFlow,
) -> WalkReport {
    let report = walk_tree(root.clone(), AX_WALK_LIMITS, ax_children, ax_hash, visit);

    if let Some(message) = limit_message(site, &report, AX_WALK_LIMITS)
        && claim_limit_log(Instant::now())
    {
        eprintln!("{message}");
    }

    report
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

/// The shortest time between two log lines about walk limits. The walks run every 16 ms, so a
/// line per walk would fill the log.
const LIMIT_LOG_INTERVAL: Duration = Duration::from_secs(60);

/// The time of the last log line about walk limits.
static LAST_LIMIT_LOG: Mutex<Option<Instant>> = Mutex::new(None);

/// Returns true and remembers `now` when a log line about walk limits is due.
fn claim_limit_log(now: Instant) -> bool {
    let Ok(mut last) = LAST_LIMIT_LOG.lock() else {
        return false;
    };
    let due = limit_log_due(*last, now);
    if due {
        *last = Some(now);
    }
    due
}

/// Returns whether a new log line is due after the last one at `last`.
fn limit_log_due(last: Option<Instant>, now: Instant) -> bool {
    last.is_none_or(|last| now.duration_since(last) >= LIMIT_LOG_INTERVAL)
}

/// The log line for a walk that hit a limit, or `None` when the walk was normal.
fn limit_message(site: &str, report: &WalkReport, limits: WalkLimits) -> Option<String> {
    report.hit_limits().then(|| {
        format!(
            "Accessibility walk ({site}) stopped at its limits: {} elements visited, depth limit {} reached: {}, element limit {} reached: {}, repeated elements skipped: {}",
            report.visited,
            limits.max_depth,
            report.depth_limited,
            limits.max_elements,
            report.element_limited,
            report.repeated,
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fake tree: node `n` has the children `tree[n]`.
    fn walk_fake(tree: &[Vec<u32>], limits: WalkLimits) -> (Vec<u32>, WalkReport) {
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

        let (visited, report) = walk_fake(&tree, AX_WALK_LIMITS);

        assert_eq!(visited.len(), AX_WALK_LIMITS.max_depth + 1);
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
    fn limit_log_is_due_once_per_interval() {
        let start = Instant::now();

        assert!(limit_log_due(None, start));
        assert!(!limit_log_due(Some(start), start));
        assert!(!limit_log_due(
            Some(start),
            start + LIMIT_LOG_INTERVAL - Duration::from_millis(1)
        ));
        assert!(limit_log_due(Some(start), start + LIMIT_LOG_INTERVAL));
    }
}
