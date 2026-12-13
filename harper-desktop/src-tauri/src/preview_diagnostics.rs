//! Correlation for preview input and its synchronous native writes. No source text is kept
//! here. The detailed trace uses the existing local suggestion-log setting.

use std::{cell::Cell, time::Instant};

#[derive(Debug)]
pub struct PreviewTrace {
    pub id: u64,
    pub opened: Instant,
    pub last_input: Option<u64>,
    pub pending_inputs: Vec<u64>,
}

impl Default for PreviewTrace {
    fn default() -> Self {
        Self {
            id: fastrand::u64(..),
            opened: Instant::now(),
            last_input: None,
            pending_inputs: Vec::new(),
        }
    }
}

impl PreviewTrace {
    pub fn press(&mut self) {
        let id = fastrand::u64(..);
        self.last_input = Some(id);
        if self.pending_inputs.len() == 32 {
            self.pending_inputs.remove(0);
        }
        self.pending_inputs.push(id);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize)]
pub struct PreviewApply {
    pub preview_id: u64,
    pub input_id: Option<u64>,
    pub apply_id: u64,
}

thread_local! { static CURRENT: Cell<Option<PreviewApply>> = const { Cell::new(None) }; }

pub fn current() -> Option<PreviewApply> {
    CURRENT.get()
}

/// Native writers run synchronously on the event-loop thread. Restore prior context even
/// if a writer panics, and never attach preview ids to unrelated single-word writes.
pub fn with_apply<T>(context: PreviewApply, action: impl FnOnce() -> T) -> T {
    struct Restore(Option<PreviewApply>);
    impl Drop for Restore {
        fn drop(&mut self) {
            CURRENT.set(self.0);
        }
    }
    let _restore = Restore(CURRENT.replace(Some(context)));
    action()
}

pub fn rect(rect: egui::Rect) -> serde_json::Value {
    serde_json::json!([rect.min.x, rect.min.y, rect.max.x, rect.max.y])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_context_is_scoped_and_restored_after_a_failure() {
        let context = PreviewApply {
            preview_id: 1,
            input_id: Some(2),
            apply_id: 3,
        };
        assert!(current().is_none());
        let _ = std::panic::catch_unwind(|| {
            with_apply(context, || {
                assert_eq!(current(), Some(context));
                panic!("writer failed");
            })
        });
        assert!(current().is_none());
    }
}
