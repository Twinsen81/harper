//! Optional local diagnostics supplied by an integration. No files are opened here.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::Serialize;
use serde_json::Value;

#[derive(Debug, Clone, Serialize)]
pub struct TraceEvent {
    pub stage: &'static str,
    pub check_id: Option<u64>,
    pub request_id: Option<u64>,
    pub data: Value,
}

/// Clones share ids. The enabled callback is checked before constructing event data, so
/// switching off the integration's log also stops collecting text and responses.
#[derive(Clone)]
pub struct Diagnostics {
    enabled: Arc<dyn Fn() -> bool + Send + Sync>,
    record: Arc<dyn Fn(TraceEvent) + Send + Sync>,
    next_id: Arc<AtomicU64>,
}

impl Diagnostics {
    pub fn new(
        enabled: impl Fn() -> bool + Send + Sync + 'static,
        record: impl Fn(TraceEvent) + Send + Sync + 'static,
    ) -> Self {
        Self {
            enabled: Arc::new(enabled),
            record: Arc::new(record),
            next_id: Arc::default(),
        }
    }

    pub fn id(&self) -> u64 {
        // Keep ids unique if logging is enabled while requests are already in flight.
        self.next_id.fetch_add(1, Ordering::Relaxed) + 1
    }

    pub fn emit(
        &self,
        stage: &'static str,
        check_id: Option<u64>,
        request_id: Option<u64>,
        data: impl FnOnce() -> Value,
    ) {
        if (self.enabled)() {
            (self.record)(TraceEvent {
                stage,
                check_id,
                request_id,
                data: data(),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled_diagnostics_do_not_collect_payloads() {
        let trace = Diagnostics::new(|| false, |_| panic!("must not record"));
        assert_eq!(trace.id(), 1);
        trace.emit("test", None, None, || panic!("must not build text"));
    }

    #[test]
    fn clones_share_ids() {
        let trace = Diagnostics::new(|| true, |_| {});
        assert_eq!(trace.id(), 1);
        assert_eq!(trace.clone().id(), 2);
    }
}
